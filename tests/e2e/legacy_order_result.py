"""V25. Interrupt M71 between a genuine root submission and its parked follow-up."""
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
from order_results import BINS, LEADER, cards, issue, script
from personal_tools import model_input, setup, turns

FOLLOW = "等 a 工单有新状态了就通知我。"
EVIDENCE = "README-CHECKED-before-upgrade"


def sample(lab, stack, old):
    lab.select(old)

    def respond(api, messages, names):
        data = model_input(messages)
        if data.get("user") == FOLLOW:
            return "chat_follow", dict(action="status", request=api.request, wait_for_change=True)
        return script(api, messages, names)

    leader = lab.account(stack, "lead", LEADER, "pi")
    leader.workflow = lambda *_: dict(action="submit", evidence=EVIDENCE)
    api = setup(lab, stack, respond)
    api.legacy = True
    lab.profile("lead")
    lab.new_project("a")
    lab.spawn(LEADER)
    lab.write(action="join", agent=LEADER, harness="pi", profile_id="lead", revision=1)
    lab.write(action="leader", agent=LEADER)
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
        # other write use the real old program. Do not fabricate a submit.
        db.execute("""CREATE TRIGGER interrupt_wait BEFORE UPDATE ON personal_turns
            WHEN OLD.status='waiting' AND OLD.body->>'$.progress.wake'='order'
            BEGIN SELECT RAISE(ABORT,'interrupted delivery'); END""")
        try:
            lab.write(action="automatic", on=True)
            lab.until(lambda: lab.board()["orders"][0]["state"], lambda s: s == "SUBMITTED", timeout=40)
            api.process.kill()
            api.process.wait(timeout=10)
        finally:
            db.execute("DROP TRIGGER interrupt_wait")
        assert db.execute("SELECT status FROM personal_turns WHERE request_id=?",
                          (parked["request_id"],)).fetchone() == ("waiting",)
        assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (1,)
    print("M71 parked, root submitted once", api.posts, leader.posts, flush=True)
    return goal, approvals


def check_variants(lab, box):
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
        "already_read": """UPDATE personal_turns SET body=json_set(body,'$.order_receipt',
            json_object('instance',(SELECT uid FROM project_instances WHERE project='a'),
                        'order_id',(SELECT body->>'$.orders[0].id' FROM work_boards WHERE project='a'),
                        'version',(SELECT body->>'$.orders[0].version' FROM work_boards WHERE project='a'),
                        'status','SUBMITTED')) WHERE status='done'""",
    }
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
                assert outcomes()[1][0] == ("interrupted" if change else "done"), name
                rows = db.execute("SELECT kind FROM order_events WHERE kind GLOB 'root_*'").fetchall()
                assert rows == ([("root_submitted",)] if not change else []), (name, rows)
            with closing(sqlite3.connect(box)) as dest:
                source.backup(dest)
            print("V25 validated", name, flush=True)


def exercise(lab, old):
    with ExitStack() as stack:
        goal, approvals = sample(lab, stack, old)
        requests = sum(a.posts for a in lab.apis.values())
        lab.select(BINS)
        box = lab.root / "state/mailbox.sqlite3"
        check_variants(lab, box)
        migrate(lab, box, dict(writer=55, bins=old))
        for restart in range(2):
            with lab.serve():
                lab.until(lambda: cards(lab), lambda rows: len(rows) == 1, timeout=10)
                card, = cards(lab)
                result = card["order_receipt"]
                assert card["status"] == "done" and result["order_id"] == goal
                assert EVIDENCE in result["evidence"] and result["kind"] == "root_submitted"
                assert not card.get("answer")
                assert sum(a.posts for a in lab.apis.values()) == requests
                new, = lab.board()["orders"]
                assert new["state"] == "SUBMITTED" and new["id"] == goal
                if not restart:
                    first = card["request_id"]
                assert card["request_id"] == first
        # Count the single historical assignment with its manual start,
        # status follow-up and optional approval. Neither restart adds work.
        print("AUTONOMY " + json.dumps(dict(
            user_actions=3 + approvals, model_requests=requests, dispatches=1,
            approvals=approvals, roots=1, runs=1, notifications=1, intervals=[])))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--case", choices=["V25"], required=True)
    p.add_argument("--legacy-bin-dir", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="v25-park-") as root:
        exercise(LegacyLab(Path(root)), args.legacy_bin_dir.resolve())
