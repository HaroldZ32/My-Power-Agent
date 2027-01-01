"""Counter semantics only. No model or daemon is started."""
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

from daily_observation import pi_usage, sample


class Usage(unittest.TestCase):
    def setUp(self):
        lab = tempfile.TemporaryDirectory()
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

    def test_unissued_turns_and_item_bound_routes_are_preserved(self):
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
                  (2,'interrupted',3,4,'{"source":"local_human_composer"}','b','u'),
                  (3,'done',5,6,'{"parent_turn":"a","session":"s"}','c','u'),
                  (4,'done',7,8,'{"parent_turn":"c","session":"s"}','d','u'),
                  (5,'done',9,10,'{"parent_turn":"a","session":"s"}','e','v'),
                  (6,'done',11,12,'{"parent_turn":"a","session":"t"}','f','u');
                CREATE TABLE chat_calls(turn,seq,tool,created_ms,session);
                INSERT INTO chat_calls VALUES ('a',1,'x',1,'s'), ('c',2,'y',5,'s'),
                  ('d',3,'z',7,'s'), ('e',4,'private',9,'s'), ('f',5,'private',11,'t'),
                  ('c',6,'private',6,'t');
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
            """)
        finally:
            db.close()
        before = mailbox.read_bytes()
        result = sample(self.lab)
        self.assertEqual(mailbox.read_bytes(), before)
        self.assertEqual(len(result["turns"]), 2)
        self.assertEqual([(r["turn"], r["call_turn"]) for r in result["calls"]],
                         [(1, 1), (1, 3), (1, 4)])
        self.assertEqual([(r["assignment"], r["revoked_ms"], r["sent_ms"], r["accepted_ms"],
                           r["gap"]) for r in result["manager_plans"]],
                         [(1, 5, None, None, None), (1, None, 7, 8, "unanswered")])
        self.assertNotIn("private", json.dumps(result))
        self.assertEqual([r["assignment"] for r in result["attempts"]], [3])
        self.assertEqual([(r["turn"], r["order_id"], r["route"]) for r in result["assignments"]],
                         [(1, "o1", "manager"), (1, "o2", "secretary_direct"), (1, None, None)])


if __name__ == "__main__":
    unittest.main()
