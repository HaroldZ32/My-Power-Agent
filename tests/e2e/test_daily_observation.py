"""Counter semantics only. No model or daemon is started."""
import json
import os
from pathlib import Path
from types import SimpleNamespace
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

from daily_observation import pi_sessions, pi_usage, sample


class Usage(unittest.TestCase):
    def setUp(self):
        lab = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(lab.cleanup)
        self.lab = Path(lab.name)

    def session(self, name, sid, *events):
        path = self.lab / name
        items = [dict(type="session", id=sid)] + [
            dict(type="message", id=key,
                 message=dict(role="assistant", model="a", provider="b", usage=counts,
                              content=[{"type": "text", "text": "excluded"}]))
            for key, counts in events]
        path.write_text("".join(json.dumps(item) + "\n" for item in items))
        return path

    def test_distinct_sessions_missing_counts_and_copies(self):
        first = self.session("one", "1", ("a", {"input": 5, "output": 0}))
        second = self.session("two", "2", ("a", {"input": 7, "cacheRead": False}), ("b", None))
        self.assertEqual(pi_usage([]), [])
        [row] = pi_usage([first, second, first])
        self.assertEqual(row["messages"], 3)
        self.assertEqual(row["observed"], dict(input=12, output=0, cacheRead=None,
                                               cacheWrite=None, totalTokens=None))
        self.assertEqual(row["coverage"], dict(input=2, output=1, cacheRead=0,
                                               cacheWrite=0, totalTokens=0))
        self.assertNotIn("excluded", json.dumps(row))

    def test_ambiguous_observations_do_not_count_as_success(self):
        first = self.session("a", "1", ("a", {"output": 6}))
        second = self.session("b", "1", ("a", {"output": 7}))
        with self.assertRaises(ValueError):
            pi_usage([first, second])
        for malformed in [False, 0.0]:
            zero = self.session("zero", "2", ("a", {"cacheRead": 0}))
            other = self.session("other", "2", ("a", {"cacheRead": malformed}))
            for copies in [[zero, other], [other, zero]]:
                with self.assertRaises(ValueError):
                    pi_usage(copies)
        with self.assertRaises(ValueError):
            pi_usage([self.session("c", None, ("a", {"output": 6}))])
        malformed = self.lab / "invalid"
        for item in [dict(type="message", message=None), dict(type="session"),
                     dict(type="message", message=dict(role="assistant"))]:
            malformed.write_text(json.dumps(item))
            with self.assertRaises(ValueError):
                pi_usage([malformed])

    def test_root_and_directory_symlinks_are_checked_before_connecting(self):
        root = self.lab / "lab"
        root.mkdir()
        (self.lab / "mailbox.sqlite3").touch()
        state = root / "state"
        state.symlink_to(self.lab, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "escapes"):
            sample(root)
        state.unlink()
        state.mkdir()
        (state / "mailbox.sqlite3").touch()
        (root / "data").symlink_to(self.lab, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "escapes"):
            sample(root)
        with self.assertRaisesRegex(ValueError, "user home"):
            sample(Path.home())
        with patch.object(Path, "home", return_value=self.lab):
            with self.assertRaisesRegex(ValueError, "user home"):
                sample(root)
        with patch("pwd.getpwuid", return_value=SimpleNamespace(pw_dir=str(self.lab))):
            with self.assertRaisesRegex(ValueError, "user home"):
                sample(root)
        (root / "data").unlink()
        (root / "real").mkdir()
        (root / "data").symlink_to(root / "real", target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "aliases"):
            sample(root)

    def test_only_pi_session_files_in_the_work_runtime_count(self):
        hosts = self.lab / "data/work-hosts"
        directory = hosts / "project/000f/runtime/pi/project/agent/member/sessions/nested"
        directory.mkdir(parents=True)
        path = directory / "run.jsonl"
        self.session("one", "1", ("a", {"input": 9})).rename(path)
        (hosts / "other.jsonl").write_text("invalid")
        (directory / "dir.jsonl").mkdir()
        (directory / "other.jsonl").symlink_to(hosts / "other.jsonl")
        noise = hosts / "project/000f/workspace/runtime/pi/project/agent/member/sessions/noise.jsonl"
        noise.parent.mkdir(parents=True)
        noise.write_text("invalid")
        self.assertEqual(list(pi_sessions(Path(os.path.relpath(hosts)))), [path.resolve()])
        self.assertEqual(pi_usage(pi_sessions(hosts))[0]["observed"]["input"], 9)
        alternate = hosts / "p/112/model-sources/source/2/runtime/pi/p/agent/captain/sessions/run.jsonl"
        alternate.parent.mkdir(parents=True)
        self.session("two", "2", ("b", {"input": 7})).rename(alternate)
        self.assertEqual(pi_usage(pi_sessions(hosts))[0]["observed"]["input"], 16)
        path.write_text(path.read_text().replace('"provider": "b"', '"provider": []'))
        with self.assertRaisesRegex(ValueError, "provider"):
            pi_usage(pi_sessions(hosts))

    def observation_fixture(self):
        state = self.lab / "state"
        state.mkdir()
        mailbox = state / "mailbox.sqlite3"
        db = sqlite3.connect(mailbox)
        try:
            db.executescript("""
                CREATE TABLE mpa_format(slot,min_writer);
                INSERT INTO mpa_format VALUES(1,63);
                CREATE TABLE personal_turns(seq,status,created_ms,updated_ms,body,request_id,identity);
                INSERT INTO personal_turns VALUES
                  (1,'done',1,2,'{"source":"local_human_composer","text":"private","session":"s"}','a','u'),
                  (2,'interrupted',3,4,'{"source":"local_human_composer","session":"s"}','b','u'),
                  (3,'done',5,6,'{"parent_turn":"a","session":"s"}','c','u'),
                  (4,'done',7,8,'{"parent_turn":"c","session":"s"}','d','u'),
                  (5,'done',9,10,'{"parent_turn":"a","session":"s"}','e','v'),
                  (6,'done',11,12,'{"parent_turn":"a","session":"t"}','f','u'),
                  (7,'done',13,14,'{"parent_turn":"a"}','g','u');
                CREATE TABLE chat_calls(turn,seq,tool,created_ms,session);
                INSERT INTO chat_calls VALUES ('a',1,'x',1,'s'), ('c',2,'y',5,'s'),
                  ('d',3,'z',7,'s'), ('e',4,'private',9,'s'), ('f',5,'private',11,'t'),
                  ('c',6,'private',6,'t'),('b',7,'next',3,'s'),('g',8,'private',14,'s');
                CREATE TABLE assignments(seq,item,revision,created_ms,withdrawn_ms,origin_turn,
                    audience,source_id,bound_uid,id,issuer,device,operation_id);
                INSERT INTO assignments VALUES
                  (1,1,1,2,NULL,'a','u','s','p','x','0','local','op1'),
                  (2,2,1,2,NULL,'a','u','s','p','y','0','local','op2'),
                  (3,3,2,2,NULL,'c','u','s','p','z','0','local','op3'),
                  (4,1,1,2,NULL,'a','u','d','p','v','0','remote','op4'),
                  (5,1,1,2,NULL,'e','v','e','p','w','0','local','op5');
                CREATE TABLE order_dispatch(source,slot,uid,order_id,created_ms,constraints_json);
                INSERT INTO order_dispatch VALUES
                  ('s',0,'p','o1',2,'{"assignment_ref":"x","assignment_revision":1,"manager":"m"}'),
                  ('s',1,'p','o2',2,'{"assignment_ref":"y","assignment_revision":1,
                    "reviewed":true,"direct_approval":{"id":"approved"}}'),
                  ('s',0,'old','other',1,'{"assignment_ref":"x","assignment_revision":1}'),
                  ('s',1,'p','other',1,'{"assignment_ref":"z","assignment_revision":2}'),
                  ('s',2,'p','other',1,'{"assignment_ref":"z","assignment_revision":1}');
                CREATE TABLE dispatch_attempts(operation,action,state,created_ms,updated_ms);
                INSERT INTO dispatch_attempts VALUES ('op3','a','b',4,6),
                  ('op4','private','a',4,6),('op5','private','a',4,6);
                CREATE TABLE assignment_attempts(assignment_id,purpose,revision,generation,
                    lease_epoch,created_ms,sent_ms,revoked_ms,receipt);
                INSERT INTO assignment_attempts VALUES
                  ('x','manager_plan',1,1,1,4,NULL,5,NULL),
                  ('x','manager_plan',1,2,2,6,7,NULL,
                    '{"accepted":true,"accepted_ms":8,"gap":"unanswered","questions":["private"]}'),
                  ('y','private',1,1,1,8,NULL,NULL,NULL);
                CREATE TABLE work_boards(body);
                CREATE TABLE work_runs(id,order_id,started_ms,ended_ms,owner);
                CREATE TABLE order_attempts(run,order_id,owner,round,state,progress_ms,retry_ms,waiting_for);
                CREATE TABLE run_environments(run,claim,host);
                CREATE TABLE work_log(seq,actor,request,created_ms);
                CREATE TABLE order_events(seq,order_id,kind,state,created_ms,ack_ms,audience);
                INSERT INTO work_boards VALUES
                  ('{"orders":[{"id":"o1","parent":null,"version":3,"state":"ACCEPTED","result":"private"},
                     {"id":"o2","parent":"o1","version":1,"state":"WAITING","result":"private"}]}');
                INSERT INTO work_runs VALUES('r','o1',9,15,'w');
                INSERT INTO order_attempts VALUES
                  ('r','o1','w',1,'completed',11,NULL,NULL),
                  ('r','o1','private',2,'private',12,NULL,NULL);
                INSERT INTO run_environments VALUES
                  ('r','{"harness":"pi","requested_model":"a","secret":"private"}','{"version":"1","path":"private"}');
                INSERT INTO work_log VALUES
                  (1,'0','{"id":"o1","action":"accept","note":"private"}',16),
                  (2,'w','{"id":"private","action":"accept"}',14);
                INSERT INTO order_events VALUES
                  (1,'o1','root_submitted','withheld',15,NULL,'human:0'),
                  (2,'o1','root_submitted','private',16,NULL,'agent:w');
            """)
        finally:
            db.close()
        return mailbox

    def test_unissued_turns_and_item_bound_routes_are_preserved(self):
        mailbox = self.observation_fixture()
        before = mailbox.read_bytes()
        result = sample(self.lab)
        self.assertEqual(mailbox.read_bytes(), before)
        self.assertEqual(len(result["turns"]), 2)
        self.assertEqual([(r["turn"], r["call_turn"]) for r in result["calls"]],
                         [(1, 1), (1, 3), (1, 4), (2, 2)])
        self.assertEqual([(o["state"], o["parent"]) for o in result["orders"]],
                         [("ACCEPTED", None), ("WAITING", "o1")])
        self.assertEqual([(r["harness"], r["progress_ms"]) for r in result["runs"]], [("pi", 11)])
        self.assertEqual([r["action"] for r in result["reviews"]], ["accept"])
        self.assertEqual([n["state"] for n in result["notices"]], ["withheld"])
        self.assertEqual([(r["assignment"], r["revoked_ms"], r["sent_ms"], r["accepted_ms"],
                           r["gap"]) for r in result["manager_plans"]],
                         [(1, 5, None, None, None), (1, None, 7, 8, "unanswered")])
        self.assertNotIn("private", json.dumps(result))
        self.assertEqual([r["assignment"] for r in result["attempts"]], [3])
        self.assertEqual([(r["turn"], r["order_id"], r["route"]) for r in result["assignments"]],
                         [(1, "o1", "manager"), (1, "o2", "secretary_direct"), (1, None, None)])
        [run] = result["runs"]
        self.assertEqual((run["receipt_status"], run["stage"], run["duration_ms"]),
                         ("unsupported", None, 6))

    def test_only_bound_confirmations_count_and_elapsed_times_use_run_boundaries(self):
        db = sqlite3.connect(self.observation_fixture())
        self.addCleanup(db.close)
        db.executescript("""
            CREATE TABLE work_interactions(run,kind,receipt,created_ms);
            INSERT INTO work_interactions VALUES ('r','progress','{"text":"private"}',11);
        """)
        for start, end, at, order, status, mode in [
                (20, 28, 25, "o2", "completed", None), (30, None, 30, "o2", "accepted", "submit_once"),
                (40, 49, 42, "o2", "failed", "submit_once"), (50, 59, 60, "o2", "completed", None),
                (60, 61, 60, "o2", "completed", "private"), (70, 69, 70, "o1", "completed", "submit_once")]:
            run = f"private-{start}"
            db.execute("INSERT INTO work_runs VALUES(?,'o2',?,?,'w')", (run, start, end))
            receipt = dict(run=run, order_id=order, created_ms=at,
                           ticket="private", outcome={"reason": "private"}, status=status)
            if mode:
                receipt["submission_mode"] = mode
            db.execute("INSERT INTO work_interactions VALUES(?,'confirm',?,?)",
                       (run, json.dumps(receipt), at))
        db.commit()
        runs = sample(self.lab)["runs"]
        self.assertNotIn("private", json.dumps(runs))
        self.assertEqual([(r["submission_mode"], r["receipt_status"], r["duration_ms"],
                           r["to_confirm_ms"], r["after_confirm_ms"]) for r in runs], [
            (None, "unconfirmed", 6, None, None),
            ("confirm", "completed", 8, 5, 3),
            ("submit_once", "accepted", None, 0, None),
            ("submit_once", "failed", 9, 2, 7),
            ("confirm", "completed", 9, None, None),
            (None, "invalid", 1, None, None),
            (None, "invalid", None, None, None)])

    def test_review_path_uses_the_exact_inputs_and_successful_finish(self):
        db = sqlite3.connect(self.observation_fixture())
        self.addCleanup(db.close)
        db.executescript("""
            ALTER TABLE work_runs ADD COLUMN project;
            ALTER TABLE work_log ADD COLUMN project;
            ALTER TABLE work_log ADD COLUMN request_id;
            ALTER TABLE work_log ADD COLUMN response;
            CREATE TABLE snapshot_compositions(uid,id,plan,detail,output);
            INSERT INTO snapshot_compositions VALUES ('u','c',
              '{"target":"o1","leader":"l","verifier":"w","members":[{"order_id":"o2","run":"m"}]}',
              '{"check_id":"o3"}','snapshot');
        """)

        def record(start, run, order, claim, request=None, state="SUBMITTED"):
            owner = "l" if order == "o1" else "w"
            db.execute("INSERT INTO work_runs VALUES(?,?,?,?,?,'p')",
                       (run, order, start, start + 7, owner))
            claim = dict(instance="u", input="snapshot", **claim)
            db.execute("INSERT INTO run_environments VALUES(?,?,'{}')", (run, json.dumps(claim)))
            if request:
                db.execute("INSERT INTO work_log VALUES(?,?,?,?, 'p',?,?)",
                           (start, owner, json.dumps(request), start + 7, "internal:finish-" + run,
                            json.dumps(dict(id=order, state=state))))

        record(20, "plan", "o1", dict(reviews={}),
               dict(action="wait", actions=[dict(action="create")],
                    single_review=dict(checks="private", verifier="w")), "WAITING")
        record(30, "m", "o2", dict(write_paths=["private"]))
        record(40, "integrate", "o1", dict(reviews={}), dict(action="wait", integrate={}), "WAITING")
        record(50, "v", "o3", {})
        actions = [dict(action="accept", id=order, review_ref="private-" + order)
                   for order in ("o2", "o3")]
        submit = dict(action="submit", actions=actions, integration_id="c")
        inputs = dict(reviews=dict(o2=dict(run="m", state="ACCEPTED"),
                                   o3=dict(run="v", state="SUBMITTED")))
        record(60, "standard", "o1", inputs, dict(submit, actions=actions[1:]))
        inputs["reviews"]["o2"]["state"] = "SUBMITTED"
        record(70, "joint", "o1", inputs, submit)
        record(80, "failed", "o1", inputs, submit, "FAILED")
        record(90, "duplicate", "o1", inputs, dict(submit, actions=[actions[0]] * 2))
        copied = [actions[0], dict(actions[1], review_ref=actions[0]["review_ref"])]
        record(100, "copied", "o1", inputs, dict(submit, actions=copied))
        inputs["reviews"]["o3"]["run"] = "other"
        record(110, "unbound", "o1", inputs, submit)
        inputs["reviews"]["o3"]["run"] = "v"
        inputs["reviews"]["o2"]["run"] = "old"
        record(120, "stale", "o1", inputs, submit)
        db.commit()
        runs = sample(self.lab)["runs"]
        self.assertNotIn("private", json.dumps(runs))
        self.assertEqual([(r["stage"], r["review_path"]) for r in runs], [
            (None, None), ("leader_plan", "requested"), ("member_implement", None),
            ("leader_integrate", None), ("member_verify", None),
            ("leader_submit", "standard"), ("leader_submit", "single_review"),
        ] + [("leader_submit", None)] * 5)


if __name__ == "__main__":
    unittest.main()
