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
                (60, 61, 60, "o2", "completed", "private"), (70, 69, 70, "o1", "completed", "submit_once"),
                (80, 87, 82, "o2", "completed", "submit_once")]:
            run = f"private-{start}"
            db.execute("INSERT INTO work_runs VALUES(?,'o2',?,?,'w')", (run, start, end))
            receipt = dict(run=run, order_id=order, created_ms=at,
                           ticket="private", outcome={"reason": "private"}, status=status)
            if mode:
                receipt["submission_mode"] = mode
            db.execute("INSERT INTO work_interactions VALUES(?,'confirm',?,?)",
                       (run, json.dumps(receipt), at))
        db.execute("INSERT INTO work_interactions SELECT * FROM work_interactions WHERE run='private-80'")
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
            (None, "invalid", None, None, None),
            (None, "invalid", 7, None, None)])

    def stage_fixture(self):
        db = sqlite3.connect(self.observation_fixture())
        self.addCleanup(db.close)
        db.executescript("""
            ALTER TABLE work_runs ADD COLUMN project;
            ALTER TABLE work_runs ADD COLUMN result;
            ALTER TABLE work_log ADD COLUMN project;
            ALTER TABLE work_log ADD COLUMN request_id;
            ALTER TABLE work_log ADD COLUMN response;
            CREATE TABLE project_instances(project,uid);
            INSERT INTO project_instances VALUES ('p','u'),('q','u2');
            CREATE TABLE snapshot_runs(run,uid,claim,phase,output);
            CREATE TABLE snapshot_compositions(uid,id,plan,detail,output);
        """)
        expected = {"original": (None, None)}

        def compose(key, members, *, uid="u", verifier="w"):
            plan = dict(target="o1", leader="l", verifier=verifier, members=members)
            db.execute("INSERT INTO snapshot_compositions VALUES(?,?,?,?,?)",
                       (uid, key, json.dumps(plan), '{"check_id":"o3"}', "snapshot"))

        source = dict(order_id="o2", owner="w", run="m", version=4, base="base", snapshot_id="built", commit=None)
        compose("c", [source])
        # Even colliding composition ids cannot move a verification between instances.
        compose("c", [source], uid="u2")
        compose("other", [dict(source, run="m2")])

        def record(run, order, claim, request=None, *, stage=None, path=None, project="p", uid="u",
                   state="SUBMITTED", result=None, ended=True, error=None, copies=1, logged=7,
                   owner=None, capture=None):
            start = 10 + len(expected) * 10
            expected[run] = (stage, path)
            owner = owner or ("l" if order == "o1" else "w")
            db.execute("INSERT INTO work_runs VALUES(?,?,?,?,?,?,?)",
                       (run, order, start, start + 7 if ended else None, owner, project, json.dumps(result)))
            claim = {"instance": uid, "input": "snapshot", **claim}
            db.execute("INSERT INTO run_environments VALUES(?,?,'{}')", (run, json.dumps(claim)))
            if result is not None:
                sealed = dict(uid=uid, order_id=order, order_version=claim["order_version"],
                              base=claim["input"], input=claim["input"], write_paths=claim.get("write_paths", []))
                sealed.update(capture or {})
                db.execute("INSERT INTO snapshot_runs VALUES(?,?,?,'cleaned',?)",
                           (run, uid, json.dumps(sealed), result["snapshot_id"]))
            if request:
                response = dict(id=order, state=state)
                if error:
                    response["error"] = error
                for index in range(copies):
                    db.execute("INSERT INTO work_log VALUES(?,?,?,?,?,?,?)",
                               (start + index, owner, json.dumps(request), start + logged, project,
                                "internal:finish-" + run, json.dumps(response)))

        def verify():
            db.commit()
            runs = sample(self.lab)["runs"]
            self.assertNotIn("private", json.dumps(runs))
            self.assertNotIn("a" * 32, json.dumps(runs))
            self.assertEqual(len(runs), len(expected))
            for (run, pair), row in zip(expected.items(), runs):
                with self.subTest(run=run):
                    self.assertEqual((row["stage"], row["review_path"]), pair)

        return record, verify, compose

    def test_requested_requires_a_successful_unambiguous_planning_finish(self):
        record, verify, _ = self.stage_fixture()
        claim = dict(reviews={})
        plan = dict(action="wait", actions=[dict(action="create", owner="w", write_paths=["private"])],
                    single_review=dict(checks="private", verifier="w"))

        def wait(run, request=plan, stage="leader_plan", state="WAITING", **options):
            record(run, "o1", claim, request, stage=stage, state=state, **options)

        wait("plan", path="requested")
        wait("failed", state="FAILED")
        wait("error", error="private")
        wait("unfinished", ended=False)
        wait("no-create", dict(plan, actions=[]), stage=None)
        wait("integrate", dict(plan, integrate={}), stage="leader_integrate")
        wait("empty", dict(plan, single_review={}))
        wait("wrong-verifier", dict(plan, single_review=dict(checks="private", verifier="l")))
        wait("duplicate", copies=2, stage=None)
        wait("before-start", logged=-1, stage=None)
        wait("recreated", uid="retired", stage=None)
        array = dict(plan, single_review=dict(checks=["private", "x"], verifier="w"))
        wait("array-failed", array, state="FAILED")
        wait("array-independent", dict(array, independent=True))
        wait("array-options", dict(array, options=[]))
        wait("array-extra", dict(array, single_review=dict(array["single_review"], extra=True)))
        verify()

    def test_requested_checks_preserve_items_and_count_utf8_bytes_including_newlines(self):
        record, verify, _ = self.stage_fixture()

        def plan(run, checks, path=None):
            request = dict(action="wait", actions=[dict(action="create", owner="w", write_paths=["private"])],
                           single_review=dict(checks=checks, verifier="w"))
            record(run, "o1", dict(reviews={}), request, stage="leader_plan", state="WAITING", path=path)

        plan("scalar-limit", "界" * 1365 + "x", "requested")
        plan("array-limit", ["界" * 1364, "界"], "requested")
        plan("one", ["private"], "requested")
        plan("repeated", ["private", "private", "x"], "requested")
        plan("literal-escape", r"private\u0000", "requested")
        plan("scalar-over", "界" * 1365 + "xx")
        plan("separator-over", ["界" * 1364, "界x"])
        plan("padding-over", ["界" * 1364, "界 "])
        for index, checks in enumerate([
                None, False, 42, {}, "", "\t\n", "\u3000", "private\0x", [],
                ["private", ""], ["\t", "private"], ["private", "x\0y"],
                ["private", None], [False], [42], [{}], [["private"]]]):
            plan(f"invalid-{index}", checks)
        verify()

    def test_review_path_uses_the_exact_inputs_and_successful_finish(self):
        record, verify, _ = self.stage_fixture()
        for suffix, project, uid in [("", "p", "u"), ("2", "q", "u2")]:
            record("m" + suffix, "o2", dict(write_paths=["private"], input="base", order_version=2),
                   project=project, uid=uid, stage="member_implement", result=dict(action="submit", snapshot_id="built"))
            record("v" + suffix, "o3", dict(order_version=2), project=project, uid=uid, stage="member_verify",
                   result=dict(action="submit", snapshot_id="verified", passed=True))
        record("old", "o3", {}, uid="retired")
        record("meeting", "o3", dict(meeting={}))
        record("root", "o3", dict(reviews={}))
        member = dict(action="accept", id="o2", review_ref="a" * 32)
        check = dict(action="accept", id="o3", review_ref="b" * 32)
        implicit = dict(action="accept", id="o3")
        seen = dict(owner="w", version=3, snapshot_id="verified", commit=None)

        def submit(run, actions, *, joint=False, delivery=None, composition="c", implementation="m",
                   verification="v", stage="leader_submit", refs=None, **options):
            m = dict(run=implementation, state="SUBMITTED" if joint else "ACCEPTED",
                     owner="w", version=3 if joint else 4, snapshot_id="built", commit=None)
            v = {"run": verification, "state": "SUBMITTED", **(delivery or {})}
            claim = dict(reviews=dict(o2=m, o3=v))
            request = dict(action="submit", actions=actions, integration_id=composition)
            if actions is None:
                del request["actions"]
            if refs is not None:
                request["review_refs"] = refs
            record(run, "o1", claim, request, stage=stage, **options)

        submit("standard", [check], path="standard")
        submit("mapped", [implicit], refs={"o3": check["review_ref"]}, path="standard")
        submit("wrong-mapping", [check], refs={"o3": member["review_ref"]})
        submit("mapped-null", [implicit], refs={"o3": None}, delivery=seen)
        submit("claim-bound", [implicit], delivery=seen, path="standard")
        prior = dict(seen, state="ACCEPTED", version=4)
        submit("previously-accepted", [], delivery=prior, path="standard")
        submit("previously-accepted-no-actions", None, delivery=prior, path="standard")
        submit("previously-accepted-failed", [], delivery=prior, state="FAILED")
        submit("previously-accepted-wrong-instance", [], delivery=prior, verification="v2")
        submit("previously-accepted-wrong-version", [], delivery=dict(prior, version=3))
        submit("previously-accepted-other-output", [], delivery=dict(prior, snapshot_id="another"))
        submit("previously-accepted-twice", [check], delivery=prior)
        submit("previously-accepted-not-joint", [member, check], delivery=prior, joint=True)
        submit("changed", [implicit], delivery=dict(seen, version=4))
        submit("missing", [implicit])
        submit("explicit-null", [dict(implicit, review_ref=None)], delivery=seen)
        submit("blank", [dict(implicit, review_ref=" ")])
        submit("wrong", [member])
        submit("extra", [check, member])
        submit("absent", [])
        submit("scalar", ["private"])
        submit("other-member", [check], composition="other", implementation="m2")
        for other in ("v2", "old", "meeting", "root", "unbound"):
            submit("other-" + other, [check], verification=other)
        both = [member, check]
        submit("joint", both, joint=True, path="single_review")
        submit("joint-mapped", [member, implicit], refs={"o3": check["review_ref"]}, joint=True)
        submit("failed", both, joint=True, state="FAILED")
        submit("duplicate", [member, member], joint=True)
        submit("stale", both, joint=True, implementation="old")
        submit("logged-twice", both, joint=True, copies=2, stage=None)
        for index, ref in enumerate(["", " ", member["review_ref"], member["review_ref"] + " "]):
            submit(f"bad-ref-{index}", [member, dict(check, review_ref=ref)], joint=True)
        record("bad-review", "o1", dict(reviews=dict(o2="private", o3=dict(run="v", state="SUBMITTED"))),
               dict(action="submit", actions=both, integration_id="c"), stage="leader_submit")
        verify()

    def test_standard_checks_the_entire_frozen_selection(self):
        record, verify, compose = self.stage_fixture()

        def member(run, order, owner, *, writable=True, version=2, base="base", initial=None, **options):
            claim = dict(input=initial or base, order_version=version)
            if writable:
                claim["write_paths"] = ["private"]
            output = run + "-sealed"
            capture = {"base": base, **options.pop("capture", {})}
            record(run, order, claim, owner=owner, capture=capture, stage="member_implement" if writable else None,
                   result=dict(action="submit", snapshot_id=output), **options)
            return dict(order_id=order, owner=owner, run=run, base=base,
                        version=version + 2, snapshot_id=output, commit=None)

        a = member("a", "o2", "w")
        b = member("b", "o4", "x", version=6, base=a["snapshot_id"], initial="prior-draft")
        doc = member("doc", "o5", "x", writable=False)
        foreign = member("foreign", "o4", "x", project="q", uid="u2")
        broken = member("broken", "o4", "x", capture=dict(input="different"))
        wrong_version = member("old-version", "o4", "x", capture=dict(order_version=3))
        record("v", "o3", dict(order_version=2), stage="member_verify",
               result=dict(action="submit", snapshot_id="verified", passed=True))

        def submit(key, selection, *, expected=None, prior=False, implicit=False, joint=False,
                   changes=None, omit=None):
            compose(key, selection)
            reviews = {}
            for item in selection:
                if isinstance(item, dict):
                    reviews[item["order_id"]] = dict(state="ACCEPTED", **{
                        k: item[k] for k in ("owner", "run", "version", "snapshot_id", "commit")})
            reviews["o3"] = dict(run="v", state="ACCEPTED" if prior else "SUBMITTED", owner="w",
                                 version=4 if prior else 3, snapshot_id="verified", commit=None)
            check = dict(action="accept", id="o3")
            if not implicit:
                check["review_ref"] = "b" * 32
            actions = [] if prior else [check]
            if joint:
                child = selection[0]["order_id"]
                reviews[child]["state"] = "SUBMITTED"
                reviews[child]["version"] -= 1
                actions.append(dict(action="accept", id=child, review_ref="a" * 32))
            for order, fields in (changes or {}).items():
                reviews[order].update(fields)
            if omit:
                del reviews[omit]
            request = dict(action="submit", integration_id=key, actions=actions)
            record(key, "o1", dict(reviews=reviews), request, stage="leader_submit", path=expected)

        submit("multiple", [a, b], expected="standard")
        submit("claimed", [a, b], implicit=True, expected="standard")
        submit("already-checked", [a, b], prior=True, expected="standard")
        submit("with-material", [doc, a, b], expected="standard")
        submit("material-only", [doc])
        submit("missing-material", [doc, a], omit="o5")
        submit("changed-material", [doc, a], changes={"o5": dict(snapshot_id="different")})
        submit("not-single", [a, b], joint=True)
        submit("different-verifier", [b], joint=True)
        submit("empty", [])
        submit("missing-last", [a, b], omit="o4")
        submit("unaccepted", [a, b], changes={"o4": dict(state="SUBMITTED", version=7)})
        submit("different-run", [a, b], changes={"o4": dict(run="a")})
        submit("different-owner", [a, b], changes={"o4": dict(owner="w")})
        submit("different-version", [a, b], changes={"o4": dict(version=9)})
        submit("different-output", [a, b], changes={"o4": dict(snapshot_id="different")})
        for name, invalid in [
                ("duplicate", a), ("scalar", "private"), ("cross-project", foreign),
                ("different-input", broken), ("different-claim", wrong_version),
                ("wrong-owner", dict(b, owner="w")), ("wrong-base", dict(b, base="base")),
                ("wrong-version", dict(b, version=9)), ("wrong-output", dict(b, snapshot_id="other")),
                ("same-as-check", dict(b, order_id="o3"))]:
            submit(name, [a, invalid])
        verify()


if __name__ == "__main__":
    unittest.main()
