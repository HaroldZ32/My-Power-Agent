"""Offline recorder checks. All receipts, keystrokes and operators are fictitious."""
import io
import json
from contextlib import nullcontext, redirect_stdout
from pathlib import Path
import sqlite3
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

import gomoku_journey as journey


class EvidenceTest(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE director_entries(seq INTEGER PRIMARY KEY,project,author,epoch,version,status,reply,created_ms);
            CREATE TABLE work_log(seq INTEGER PRIMARY KEY,project,actor,request_id,request,response,created_ms);
            CREATE TABLE staffing_steps(uid,request_id,kind,state,body);
            CREATE TABLE staffing_decisions(uid,need_id,state,body);
            CREATE TABLE chat_requests(seq INTEGER PRIMARY KEY,id,kind,state,body);
            CREATE TABLE chat_plan_steps(request,body,created_ms);
        """)
        self.write(1, 2, dict(action="staffing.team", request_id="join"), dict(added=["9"]))
        self.write(2, 3, dict(action="create"), dict(id="WO-1"))

    def write(self, seq, version, request, response, actor="0", key=None):
        self.db.execute("INSERT INTO work_log VALUES(?,?,?,?,?,?,?)",
                        (seq, "board", actor, key or str(seq), json.dumps(request),
                         json.dumps(dict(response, version=version)), 100 * seq))

    def evidence(self):
        result = journey.manager_evidence(self.db, "board", "uid", dict(seats=["9"], orders=["WO-1"]))
        self.assertNotIn("PRIVATE", json.dumps(result))
        return result

    def check(self, team, order):
        result = self.evidence()
        self.assertEqual((result["first_team"]["result"], result["first_order"]["result"]), (team, order))

    def director(self, status, author="7", version=1):
        self.db.execute("INSERT INTO director_entries VALUES(NULL,'board',?,1,?,?,?,80)",
                        (author, version, status, json.dumps(dict(summary="PRIVATE", operation=dict(action="create")))))

    def consult(self, status="done", uid="uid", agent="7", epoch=2, version=1, kind="goal"):
        effect = dict(kind=kind, action="consult_manager", target=dict(project="board", instance=uid, version=version),
                      manager=dict(agent="7", epoch=2), text="PRIVATE")
        step = dict(kind="manager_advice", project="board", instance=uid, agent=agent, epoch=epoch, version=version)
        key = str(self.db.execute("SELECT count(*) FROM chat_requests").fetchone()[0])
        self.db.execute("INSERT INTO chat_requests VALUES(NULL,?,'plan',?,?)",
                        (key, status, json.dumps(dict(effect=effect))))
        self.db.execute("INSERT INTO chat_plan_steps VALUES(?,?,?)", (key, json.dumps(step), 80))
        return key

    def test_appointment_summary_unknown_and_wrong_project_do_not_prove_manager_work(self):
        self.director("approved", author="secretary")
        self.db.execute("""INSERT INTO staffing_steps VALUES
            ('uid','scope','manager_scope','done','{}'),('uid','charge','advice','unknown','{}'),
            ('another','remote','advice','done','{"suggestion":{"kind":"team"}}')""")
        self.db.execute("INSERT INTO staffing_decisions VALUES('uid','n','manual','{}')")
        self.check("no_evidence", "no_evidence")
        self.assertEqual(self.evidence()["recorded_states"], {"advice:unknown": 1, "delegation:manual": 1})

    def test_consultation_requires_completed_matching_receipt_and_original_instance(self):
        self.consult("executing")
        self.consult(uid="prior-incarnation")
        self.consult(agent="8")
        self.consult(epoch=3)
        self.db.execute("INSERT INTO chat_requests VALUES(NULL,'missing','plan','done',(SELECT body FROM chat_requests LIMIT 1))")
        self.check("no_evidence", "no_evidence")
        self.consult(version=2)
        self.check("not_proven_before", "reply_before")
        self.assertEqual([r["source"] for r in self.evidence()["replies"]], ["chat_plan_steps"])
        self.consult(version=0)
        self.check("reply_before", "reply_before")

    def test_old_input_or_late_reply_cannot_prove_prior_work(self):
        self.director("stale")
        self.director("report", version=3)
        self.check("not_proven_before", "not_proven_before")
        self.director("pending", version=2)
        self.check("not_proven_before", "reply_before")

    def test_home_coordination_needs_both_completed_card_and_matching_write(self):
        for kind in ("staffing", "order", "goal"):
            original = self.consult(kind=kind)
            effect = dict(kind=kind, target=dict(project="board", instance="uid"),
                          coordination=dict(source="manager", request=original))
            self.db.execute("INSERT INTO chat_requests VALUES(NULL,?,'plan','done',?)",
                            (kind, json.dumps(dict(effect=effect))))
        self.check("reply_before", "reply_before")
        self.db.execute("""UPDATE work_log SET request=json_set(request,'$.request_id','chat-staffing-team')
                           WHERE seq=1""")
        self.db.execute("UPDATE work_log SET request_id='chat-order-order-create' WHERE seq=2")
        self.check("coordinated", "coordinated")
        self.db.execute("UPDATE work_log SET request_id='chat-goal-goal' WHERE seq=2")
        self.check("coordinated", "coordinated")
        self.db.execute("UPDATE chat_requests SET state='pending' WHERE id='goal'")
        self.db.execute("""UPDATE chat_requests SET body=json_set(body,'$.effect.coordination.request','wrong')
                           WHERE id='staffing'""")
        self.check("reply_before", "reply_before")
        self.db.execute("UPDATE chat_plan_steps SET created_ms=300")
        self.check("not_proven_before", "not_proven_before")

    def test_applied_manager_proposal_has_link_to_user_approval(self):
        self.director("approved", version=2)
        self.db.execute("DELETE FROM work_log WHERE seq=2")
        self.write(2, 3, dict(operation=dict(action="create")),
                   dict(status="approved", author="7", seq=1, applied=dict(id="WO-1")), key="internal:decision-1")
        self.check("not_proven_before", "applied")
        self.assertEqual(self.evidence()["first_order"]["actor"], "0")

    def test_assignment_is_separate_from_goal_and_excludes_rolled_back_run(self):
        self.consult(version=3, kind="order")
        wait = dict(action="wait", actions=[dict(action="create", owner="8", outcome="PRIVATE")])
        self.write(3, 4, wait, dict(error="invalid"), actor="9", key="internal:finish-a")
        self.assertEqual(self.evidence()["first_assignment"]["result"], "not_reached")
        self.write(4, 5, wait, dict(state="WAITING"), actor="9", key="internal:finish-b")
        assignment = self.evidence()["first_assignment"]
        self.assertEqual((assignment["result"], assignment["seq"], assignment["actor"]), ("reply_before", 4, "9"))
        self.check("not_proven_before", "not_proven_before")

    def test_advice_requires_link_to_claim_it_was_used(self):
        advice = dict(agent="7", epoch=1, version=1, suggestion=dict(kind="team"), reason="PRIVATE")
        self.db.execute("INSERT INTO staffing_steps VALUES('uid','a','advice','done',?)", (json.dumps(advice),))
        self.check("reply_before", "reply_before")
        team = dict(manager="7", manager_epoch=1, advice_id="a")
        self.db.execute("INSERT INTO staffing_steps VALUES('uid','join','team','done',?)", (json.dumps(team),))
        self.check("applied", "reply_before")

    def test_delegated_addition_requires_matching_actor_and_work_receipt(self):
        decision = dict(agent="7", epoch=1, version=2)
        self.db.execute("INSERT INTO staffing_decisions VALUES('uid','n','added',?)", (json.dumps(decision),))
        self.db.execute("DELETE FROM work_log WHERE seq=1")
        self.write(1, 2, dict(action="staffing.delegated", epoch=1), dict(need_id="n"), actor="8")
        self.check("no_evidence", "no_evidence")
        self.db.execute("UPDATE work_log SET actor='7' WHERE seq=1")
        self.check("applied", "reply_before")

    def test_missing_receipt_and_not_reached_are_distinct(self):
        self.db.execute("DELETE FROM work_log")
        self.check("missing_receipt", "missing_receipt")
        empty = journey.manager_evidence(self.db, "board", "uid", {})
        self.assertEqual(empty["first_team"]["result"], "not_reached")
        self.assertEqual(empty["first_order"]["result"], "not_reached")


class RecorderTest(unittest.TestCase):
    def test_disposable_driver_sends_only_the_request_and_stops_at_deadline(self):
        initial = dict(boards={}, manager=None, people=["secretary"], reviews=[], manager_evidence={})
        for ready_at, expected_messages in [(3, 1), (61, 0)]:
            lab, tty = Mock(), Mock()
            lab.serve.return_value = nullcontext()
            lab.api.return_value = dict(version=1, agent_id="secretary")
            with tempfile.TemporaryDirectory() as folder, patch.object(journey, "cap"), \
                    patch.object(journey, "snapshot", return_value=initial), \
                    patch.object(journey, "Terminal") as terminal, redirect_stdout(io.StringIO()), \
                    patch.object(journey.time, "monotonic", side_effect=[0, 1, ready_at, 62, 63, 64]):
                terminal.return_value.open.return_value = nullcontext(tty)
                report = Path(folder)
                journey.run(lab, SimpleNamespace(report=report, max_starts=1, minutes=1))
                self.assertEqual(tty.method_calls, [call.say(journey.REQUEST)] * expected_messages)
                counts = journey.report_counts(report)
                self.assertEqual(counts["user_actions"], expected_messages)
                self.assertTrue(counts["ended"])

    def test_legacy_counts_and_read_only_checkpoint(self):
        events = [
            dict(kind="request", text="PRIVATE"),
            dict(kind="interaction", cards=[["plan"]], keys=["Down", "Enter"], screen="PRIVATE"),
            dict(kind="observation", state=dict(manager="7", boards=dict(board=dict(orders=["WO-1"])))),
            dict(kind="interaction", cards=[["permission"]], keys=["Escape"]),
            dict(kind="follow_up", text="PRIVATE"),
            dict(kind="interaction", cards=[], keys=["x"]),
            dict(kind="checkpoint", state=dict(manager=None, boards={}, reviews=[["permission", 1, "denied"]])),
        ]
        with tempfile.TemporaryDirectory() as folder:
            report = Path(folder)
            log = report / "events.jsonl"
            data = "".join(json.dumps(r) + "\n" for r in events).encode() + b'{"kind":"\xe4'
            log.write_bytes(data)
            for i, name in enumerate(["manager", "worker", "worker"]):
                (report / f"start-{i}").write_text(name)
            output = io.StringIO()
            with redirect_stdout(output), patch.object(sys, "argv", ["test", "--report-only", "--report", folder]), \
                    patch.object(journey, "cap", side_effect=AssertionError("reader must not start the host")):
                journey.main()
            self.assertEqual(log.read_bytes(), data)
            self.assertNotIn("PRIVATE", output.getvalue())
            result = json.loads(output.getvalue())
            self.assertEqual(result["user_actions"], 5)
            self.assertEqual(result["follow_ups"], 1)
            self.assertEqual(result["actions_counting_each_key"], 6)
            self.assertEqual(result["key_sequences"], dict(plan=1, permission=1, other=1))
            self.assertEqual(result["host_starts"], dict(manager=1, worker=2))
            self.assertEqual(result["reviews"], {"permission:denied": 1})
            self.assertTrue(result["manager_at_first_observed_order"])
            self.assertIsNone(result["manager_evidence"])
            self.assertFalse(result["ended"])
            log.write_bytes(data + b"\n")
            with self.assertRaises(UnicodeDecodeError):
                journey.report_counts(report)

    def test_text_requires_visible_empty_editor_on_only_pending_card(self):
        for kind, title, label in (("plan", "方案核对", "修改"), ("question", "提问", "自填")):
            tty = Mock()
            request = dict(kind=kind, revision=3)
            screen = f"╭ {title} · test #1 · v3 ─╮\n│{label} ›       │\n│Enter 提交   Esc 返回  │"
            for view in ("", screen.replace("v3", "v4"), screen.replace("提交", "确定"),
                         screen.replace("› ", "› pending"), screen.replace("›", "x")):
                tty.run.return_value = view
                self.assertFalse(journey.submit_card_text(tty, [request], "1"))
            tty.run.return_value = screen
            self.assertFalse(journey.submit_card_text(tty, [request, request], "1"))
            self.assertFalse(journey.submit_card_text(tty, [request], "1\n"))
            tty.paste.assert_not_called()
            tty.keys.assert_not_called()
            self.assertTrue(journey.submit_card_text(tty, [request], "修改一下"))
            tty.paste.assert_called_once_with("修改一下")
            tty.keys.assert_called_once_with("Enter")

    def test_card_text_is_recorded_against_review_not_as_a_followup(self):
        commands = io.StringIO("say 不应该发出\nanswer 新的建议\nquit\n")
        card = dict(kind="plan", tool="chat_goal", id="r", revision=2, state="pending")
        page = dict(items=[], pending=[card])
        events = []
        tty = Mock()
        with patch.object(journey, "turns", return_value=page), patch.object(sys, "stdin", commands), \
                patch.object(journey, "snapshot", return_value={"boards": {}}), \
                patch.object(journey.select, "select", return_value=([commands], [], [])), \
                patch.object(journey, "submit_card_text", return_value=True) as editor, \
                patch.object(journey.time, "monotonic", return_value=1), redirect_stdout(io.StringIO()):
            journey.watch(Mock(), tty, None, lambda kind, **kw: events.append(dict(kind=kind, **kw)), 5)
        editor.assert_called_once_with(tty, [card], "新的建议")
        tty.say.assert_not_called()
        self.assertEqual(events[-1]["labels"][0]["id"], "r")
        self.assertEqual(events[-1]["card_text"], "新的建议")
        summary = journey.summarize(events, [])
        self.assertEqual((summary["follow_ups"], summary["user_actions"]), (0, 1))

    def test_background_progress_preserves_card_context_without_saving_screen_or_answer(self):
        lab, tty = Mock(), Mock()
        board = dict(instance="uid", version=2, running=1, orders=[])
        initial = dict(boards={"board": board})
        changed = dict(boards={"board": dict(board, version=3, running=0)})
        lab.board.return_value = dict(instance="uid", version=3, active_runs=[])
        card = dict(kind="question", tool="chat_question", id="x", revision=3, state="pending",
                    choices=["是", "否"], input="PRIVATE")
        page = dict(items=[dict(answer="PRIVATE")], pending=[card])
        pages = [page, page, page, dict(items=[], pending=[]), dict(items=[], pending=[])]
        events = []
        commands = io.StringIO("keys Down Enter\nstatus\nkeys invalid\nsay 继续吧\nquit\n")
        ticks = iter(range(0, 1000, 6))
        with patch.object(journey, "turns", side_effect=pages), patch.object(sys, "stdin", commands), \
                patch.object(journey, "snapshot", side_effect=[initial, changed, changed, changed]), \
                patch.object(journey.select, "select", return_value=([commands], [], [])), \
                patch.object(journey.time, "monotonic", side_effect=ticks), \
                patch.object(journey, "report_counts", return_value={}), redirect_stdout(io.StringIO()):
            journey.watch(lab, tty, None, lambda kind, **kw: events.append(dict(kind=kind, **kw)), 500)
        self.assertEqual(tty.method_calls, [call.keys("Down", "Enter"), call.say("继续吧")])
        self.assertEqual([e["kind"] for e in events],
                         ["observation", "interaction", "progress", "checkpoint", "observation", "follow_up"])
        self.assertEqual(events[1]["labels"][0]["choices"], ["是", "否"])
        self.assertEqual(events[-1]["text"], "继续吧")
        self.assertNotIn("PRIVATE", json.dumps(events))
        self.assertEqual(journey.summarize(events, [])["user_actions"], 2)


if __name__ == "__main__":
    unittest.main()
