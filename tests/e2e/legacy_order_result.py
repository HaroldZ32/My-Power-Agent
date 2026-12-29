"""V25. Interrupt M71 between a genuine root result and its parked follow-up."""
import argparse
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import tempfile

from autonomy_legacy import LegacyLab
from matter_recovery import send, wait
from matter_upgrade import migrate
from workbench_upgrade import readonly
from order_results import BINS, LEADER, REPLACEMENT, cards, issue, script
from personal_tools import model_input, setup, turns

FOLLOW = "等 a 工单有新状态了就通知我。"
EVIDENCE = "README-CHECKED-before-upgrade"
QUESTION = "Which format should I submit?"


def sample(lab, stack, old, scenario):
    lab.select(old)
    with_child = scenario in ("child", "parallel")

    def respond(api, messages, names):
        data = model_input(messages)
        if data.get("user") == FOLLOW:
            return "chat_follow", dict(action="status", request=api.request, wait_for_change=True)
        return script(api, messages, names)

    leader = lab.account(stack, "lead", LEADER, "pi")
    def workflow(*_):
        if scenario == "submitted":
            return dict(action="submit", evidence=EVIDENCE)
        # Identical text in a free-text question, a choice-enabled question,
        # and an internal yield. Only structured work state can tell them apart.
        reply = dict(action="wait", note=QUESTION)
        if scenario in ("question", "parallel"):
            reply["options"] = []
        if with_child:
            reply["actions"] = [dict(action="create", owner=REPLACEMENT, outcome="Check README",
                                     scope="reference", acceptance="Report findings", hold=True)]
        return reply

    leader.workflow = workflow
    api = setup(lab, stack, respond)
    api.legacy = True
    lab.profile("lead")
    lab.new_project("a")
    lab.spawn(LEADER)
    lab.write(action="join", agent=LEADER, harness="pi", profile_id="lead", revision=1)
    lab.write(action="leader", agent=LEADER)
    if with_child:
        lab.spawn(REPLACEMENT)
        lab.write(action="join", agent=REPLACEMENT, harness="pi", profile_id="lead", revision=1)
    goal, approvals = issue(lab, True)
    api.request = turns(lab)["items"][-1]["business"]["id"]
    send(lab, FOLLOW)
    parked = wait(lab, "waiting")
    assert parked["progress"]["wait"]["order"]["order_id"] == goal
    assert not lab.board()["automatic"] and leader.posts == 0
    box = lab.root / "state/mailbox.sqlite3"
    with closing(sqlite3.connect(box, isolation_level=None)) as db:
        assert db.execute("SELECT min_writer FROM mpa_format").fetchone() == (55,)
        # Fail only M71's continuation write. The board transaction and every
        # other write use the real old program. Do not fabricate a result.
        db.execute("""CREATE TRIGGER interrupt_wait BEFORE UPDATE ON personal_turns
            WHEN OLD.status='waiting' AND OLD.body->>'$.progress.wake'='order'
            BEGIN SELECT RAISE(ABORT,'interrupted delivery'); END""")
        try:
            lab.write(action="automatic", on=True)
            expected = "SUBMITTED" if scenario == "submitted" else "WAITING"
            lab.until(lambda: lab.board()["orders"][0]["state"], lambda s: s == expected, timeout=40)
            # M71 commits the order before asynchronously creating its work
            # memory database. Interrupt only the parked delivery, including
            # when capture was legitimately skipped and no file is expected.
            [(run,)] = db.execute("""SELECT id FROM work_runs WHERE project='a' AND order_id=?
                                     AND owner=? AND ended_ms IS NOT NULL""", (goal, LEADER)).fetchall()
            capture = lab.until(lambda: lab.work(action="run.capture", run=run),
                                lambda receipt: receipt["state"] not in ("pending", "collecting"), timeout=40)
            assert capture["state"] in ("saved", "skipped"), capture["state"]
            assert capture["run"] == run and capture["final"]["state"] == expected
            api.process.kill()
            api.process.wait(timeout=10)
        finally:
            db.execute("DROP TRIGGER interrupt_wait")
        assert db.execute("SELECT status FROM personal_turns WHERE request_id=?",
                          (parked["request_id"],)).fetchone() == ("waiting",)
        assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (1,)
        original = json.loads(db.execute("SELECT body FROM work_boards WHERE project='a'").fetchone()[0])
        order, *children = original["orders"]
        assert len(children) == int(with_child)
        if with_child:
            assert children[0]["parent"] == goal and children[0]["hold"]
        if scenario != "submitted":
            q, = order["questions"]
            assert q["question"] == QUESTION
            if scenario in ("question", "parallel"):
                assert q["options"]["choices"] == []
            else:
                assert q.get("options") is None
            assert q["id"] == order["question_id"] and q["version"] == order["version"]
    print("M71 parked, one root result", expected, api.posts, leader.posts, "capture", capture["state"], flush=True)
    return goal, approvals, order


def check_variants(lab, box, scenario):
    # Every variant starts with a distinct copy of the same real paused
    # continuation. Only online recovery may populate the delivery queue.
    variants = {
        "eligible": None,
        "expired": "UPDATE personal_turns SET body=json_set(body,'$.progress.wait.expires_ms',0)",
        "cancelled": "UPDATE personal_turns SET body=json_set(body,'$.cancelling',json('true'))",
        "replaced": "UPDATE chat_sessions SET session=session || '-new'",
        "stale": "UPDATE personal_turns SET body=json_set(body,'$.progress.wait.revision',99999)",
        "other": "UPDATE personal_turns SET body=json_set(body,'$.progress.wait.order.instance','other')",
        "unconfirmed": "UPDATE chat_requests SET receipt=json_set(receipt,'$.confirmed',json('false'))",
    }
    # A committed M71 receipt is already visible, even before it is read.
    # Neither case should be republished or have its seen marker changed.
    for name, seen in [("already_read", "1234"), ("still_unread", "NULL")]:
        variants[name] = f"""UPDATE personal_turns SET seen_ms={seen},body=json_set(body,'$.order_receipt',
            json_object('instance',(SELECT uid FROM project_instances WHERE project='a'),
                        'order_id',(SELECT body->>'$.orders[0].id' FROM work_boards WHERE project='a'),
                        'version',(SELECT body->>'$.orders[0].version' FROM work_boards WHERE project='a'),
                        'status',(SELECT body->>'$.orders[0].state' FROM work_boards WHERE project='a')))
                        WHERE status='done'"""
    if scenario != "submitted":
        variants.update({
            "no_follow": """UPDATE chat_calls SET args=json_set(args,'$.wait_for_change',json('false'))
                WHERE tool='chat_follow'""",
            "other_author": """UPDATE work_boards SET body=json_set(body,'$.orders[0].questions[0].asked_by','8699')
                WHERE project='a'""",
            "old_question": """UPDATE work_boards SET body=json_set(body,'$.orders[0].questions[0].version',1)
                WHERE project='a'""",
            "answered": """UPDATE work_boards SET body=json_set(body,'$.orders[0].questions[0].answer','Later')
                WHERE project='a'""",
        })
    # Keep the original absolute hub path. The daemon is stopped for all
    # variants and the private, in-memory backup never leaves this process.
    with closing(sqlite3.connect(":memory:")) as source:
        with readonly(box) as old:
            old.backup(source)
        for name, change in variants.items():
            if change:
                with closing(sqlite3.connect(box)) as dest, dest:
                    assert dest.execute(change).rowcount
            for _ in range(2):
                assert lab.cli("agent-channel", "storage-migrate")["writable"]
                with readonly(box) as db:
                    rows = db.execute("SELECT kind,state FROM order_events WHERE kind GLOB 'root_*'").fetchall()
                    assert rows == [], (name, rows)
            with lab.serve(), readonly(box) as db:
                def outcomes():
                    return db.execute("SELECT status FROM personal_turns ORDER BY seq LIMIT 2").fetchall()
                lab.until(outcomes, lambda states: len(states) == 2 and states[1][0] != "waiting", timeout=10)
                eligible = change is None and scenario != "child"
                assert outcomes()[1][0] == ("done" if eligible else "interrupted"), (name, outcomes())
                rows = db.execute("SELECT kind FROM order_events WHERE kind GLOB 'root_*'").fetchall()
                kind = "root_submitted" if scenario == "submitted" else "root_question"
                assert rows == ([(kind,)] if eligible else []), (name, rows)
                if name in ("already_read", "still_unread"):
                    markers = db.execute("SELECT seen_ms FROM personal_turns WHERE body->>'order_receipt' IS NOT NULL")
                    assert markers.fetchall() == [(1234 if name == "already_read" else None,)]
            with closing(sqlite3.connect(box)) as dest:
                source.backup(dest)
            print("V25 validated", name, flush=True)


def exercise(lab, old, scenario):
    with ExitStack() as stack:
        goal, approvals, order = sample(lab, stack, old, scenario)
        requests = sum(a.posts for a in lab.apis.values())
        lab.select(BINS)
        box = lab.root / "state/mailbox.sqlite3"
        check_variants(lab, box, scenario)
        migrate(lab, box, dict(writer=55, bins=old))
        for restart in range(2):
            with lab.serve():
                if scenario == "child":
                    lab.until(lambda: turns(lab)["items"][1]["status"], lambda s: s == "interrupted",
                              timeout=10)
                    assert not cards(lab) and sum(a.posts for a in lab.apis.values()) == requests
                    root, child = lab.board()["orders"]
                    assert root["state"] == "WAITING" and root["id"] == goal
                    assert child["parent"] == goal and child["hold"]
                    continue
                lab.until(lambda: cards(lab), lambda rows: len(rows) == 1, timeout=10)
                card, = cards(lab)
                result = card["order_receipt"]
                assert card["status"] == "done" and result["order_id"] == goal
                if scenario != "submitted":
                    assert result["kind"] == "root_question" and result["question"] == QUESTION
                    assert result["object"] == order["question_id"] and result["revision"] == order["version"]
                    if scenario != "plain":
                        assert result["options"]["choices"] == []
                else:
                    assert EVIDENCE in result["evidence"] and result["kind"] == "root_submitted"
                assert not card.get("answer")
                assert card["seen_ms"] is None
                assert sum(a.posts for a in lab.apis.values()) == requests
                new = lab.board()["orders"][0]
                assert new["state"] == order["state"] and new["id"] == goal
                if not restart:
                    first = card["request_id"]
                assert card["request_id"] == first
        # Count the single historical assignment with its manual start,
        # status follow-up and optional approval. Neither restart adds work.
        print("AUTONOMY " + json.dumps(dict(
            user_actions=3 + approvals, model_requests=requests, dispatches=1,
            approvals=approvals, roots=1, runs=1, notifications=int(scenario != "child"), intervals=[])))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--case", choices=["V25"], required=True)
    p.add_argument("--result", choices=["submitted", "question", "plain", "child", "parallel"],
                   default="submitted")
    p.add_argument("--legacy-bin-dir", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="v25-park-") as root:
        exercise(LegacyLab(Path(root)), args.legacy_bin_dir.resolve(), args.result)
