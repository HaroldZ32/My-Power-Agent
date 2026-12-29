"""V19. Explicitly answer a live root question from Home without a model proposal."""
import argparse
import json
from contextlib import ExitStack, closing
from pathlib import Path
import sqlite3
import tempfile

from autonomy_lab import HostTrace
from autonomy_matrix import COUNTS
from order_results import LEADER, cards, current, issue, script
from personal_tools import setup, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


def exercise(lab, mode):
    question = "Which format should I submit?"

    def workflow(server, *_):
        if server.checked == 1 or mode == "stale" and server.checked == 2:
            request = dict(action="wait", note=question)
            if mode != "text":
                request.update(options=["JSON", "TOML"], recommended=1, multiple=mode == "multiple")
            return request
        return dict(action="submit", evidence="README-CHECKED-2")

    with ExitStack() as stack:
        lead = lab.account(stack, "lead", LEADER, "pi")
        lead.workflow = workflow
        work = stack.enter_context(HostTrace(lead))
        desk = setup(lab, stack, script)
        desk.legacy = False
        lab.profile("lead")
        lab.new_project("a")
        lab.spawn(LEADER)
        lab.write(action="join", agent=LEADER, harness="pi", profile_id="lead", revision=1)
        lab.write(action="leader", agent=LEADER)
        goal, approvals = issue(lab, False)
        original = current(lab, 1)["order_receipt"]
        assert original["kind"] == "root_question" and original["status"] == "current"
        assert original["order_id"] == goal and approvals == 0 and desk.posts == 2
        db = stack.enter_context(closing(sqlite3.connect(
            (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro", uri=True)))

        def answers():
            return db.execute("""SELECT request->>'question_id' FROM work_log
                WHERE project='a' AND actor='0' AND request->>'action'='answer'""").fetchall()

        def observed():
            runs = db.execute("SELECT order_id,started_ms,ended_ms FROM work_runs").fetchall()
            # Answering retires the question. Its original visible delivery
            # still counts, including when a second terminal answered it.
            notices = db.execute("SELECT e.order_id,e.visible_ref FROM order_events e "
                                 "JOIN personal_turns t ON t.request_id=e.visible_ref "
                                 "WHERE e.kind LIKE 'root_%' AND t.body->>'source'='order_result'").fetchall()
            assert len(notices) == (1 if mode == "revoked" else 2)
            assert len(runs) == work.accepted and all(o == goal and s < e for o, s, e in runs)
            assert len(notices) == len({ref for order, ref in notices if order == goal and ref})
            dispatches, = db.execute("SELECT count(*) FROM order_dispatch WHERE source IS NOT NULL").fetchone()
            assert dispatches == 1 and len(lab.board()["orders"]) == 1
            # One handoff, dismiss an unanswered form and attempt a reply.
            # The stale and revoked cases each include a second device action.
            return dict(user_actions=3 + int(mode in {"stale", "revoked"}), approvals=approvals,
                        dispatches=dispatches, roots=1, runs=len(runs), notifications=len(notices),
                        model_requests=work.posts + desk.posts)

        en = mode == "choice"
        with Terminal(lab).open("en" if en else "zh", 110, 34) as tty:
            tty.wait(question, also=(goal, "/answer"))
            impact = "Returns this order to the queue" if en else "原工单按原有权限恢复排队"
            tty.say("/answer")
            tty.wait(impact, also=(goal, question))
            # A recommendation and an unqualified Enter are not a decision.
            tty.keys("Enter", "Escape")
            tty.wait("No answer sent" if en else "暂不答复")
            assert not answers() and lead.checked == 1 and desk.posts == 2
            tty.say("/answer")
            tty.wait(impact, also=(goal, question))
            if mode == "text":
                tty.keys("e")
                tty.paste("Use CSV, example=7")
                tty.wait("Use CSV, example=7")
            else:
                tty.wait("TOML", also=("JSON",))
                tty.keys("2")
                if mode == "multiple":
                    tty.keys("1")
            if mode == "stale":
                # Another terminal answers while this picker is open. Even an
                # identical new question cannot inherit the old selection.
                lab.write(action="answer", id=goal, question_id=original["object"], note="XML")
                newer = current(lab, 2)["order_receipt"]
                assert newer["kind"] == "root_question" and newer["object"] != original["object"]
                tty.keys("Enter")
                tty.wait("已有新修订", absent=(impact,))
                assert answers() == [(original["object"],)]
                order, = lab.board()["orders"]
                assert order["question_id"] == newer["object"] and order["state"] == "WAITING"
                assert lead.checked == 2 and desk.posts == 3
                return observed()
            if mode == "revoked":
                assert lab.api("secretary", action="personal.revoke", session=turns(lab)["session"])["revoked"]
                tty.keys("Enter")
                tty.wait("报告已不可用", absent=("/answer",))
                assert not answers() and lead.checked == 1 and desk.posts == 2
                assert lab.board()["orders"][0]["state"] == "WAITING"
                return observed()
            tty.keys("Enter", "Enter")
            done = current(lab, 2)["order_receipt"]
            assert done["kind"] == "root_submitted" and done["order_id"] == goal
            tty.wait("README-CHECKED-2", absent=("/answer",), timeout=20)
        assert answers() == [(original["object"],)]
        order, = lab.board()["orders"]
        expected = {"text": "Use CSV, example=7", "choice": "TOML", "multiple": "JSON\nTOML"}
        assert order["questions"][-1]["answer"] == expected[mode]
        assert order["questions"][-1]["answered_by"] == "0"
        assert lead.checked == 2 and desk.posts == 3
        assert cards(lab)[0]["order_receipt"]["status"] == "superseded"
        assert not turns(lab)["pending"]
        assert db.execute("SELECT count(*) FROM chat_requests WHERE body->>'tool'='chat_order'").fetchone() == (0,)
        return observed()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V19"], default="V19")
    modes = ["text", "choice", "multiple", "revoked", "stale"]
    parser.add_argument("--mode", choices=modes)
    args = parser.parse_args()
    outcomes = []
    for scenario in ([args.mode] if args.mode else modes):
        with tempfile.TemporaryDirectory(prefix="answer-") as home:
            outcomes.append(exercise(Lab(Path(home)), scenario))
        print("V19 Home root question", scenario, "passed", outcomes[-1], flush=True)
    print("AUTONOMY " + json.dumps({k: sum(row[k] for row in outcomes) for k in COUNTS}))
