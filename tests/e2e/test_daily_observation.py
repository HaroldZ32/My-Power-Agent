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
                  (1,'done',1,2,'{"source":"local_human_composer","text":"private"}','a','u'),
                  (2,'interrupted',3,4,'{"source":"local_human_composer"}','b','u');
                CREATE TABLE chat_calls(turn,seq,tool,created_ms);
                CREATE TABLE assignments(seq,item,revision,created_ms,withdrawn_ms,origin_turn,
                    audience,source_id,bound_uid,id,issuer,device,operation_id);
                INSERT INTO assignments VALUES
                  (1,1,1,2,NULL,'a','u','s','p','x','0','local','op1'),
                  (2,2,1,2,NULL,'a','u','s','p','y','0','local','op2');
                CREATE TABLE order_dispatch(source,slot,uid,order_id,created_ms,constraints_json);
                INSERT INTO order_dispatch VALUES
                  ('s',0,'p','o1',2,'{"assignment_ref":"x","assignment_revision":1,"manager":"m"}'),
                  ('s',1,'p','o2',2,'{"assignment_ref":"y","assignment_revision":1,
                    "reviewed":true,"direct_approval":{"id":"approved"}}'),
                  ('s',0,'old','other',1,'{"assignment_ref":"x","assignment_revision":1}');
                CREATE TABLE dispatch_attempts(operation,action,state,created_ms,updated_ms);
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
        self.assertNotIn("private", json.dumps(result))
        self.assertEqual([(r["order_id"], r["route"]) for r in result["assignments"]],
                         [("o1", "manager"), ("o2", "secretary_direct")])


if __name__ == "__main__":
    unittest.main()
