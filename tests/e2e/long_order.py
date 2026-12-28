"""V12. Real Pi, a long-running team, one failed member, rework and old orders.

The --short switch is for checking the harness. Only the default exercise
asserts a measured span longer than an hour. No daemon clock is changed.
"""
import argparse
from contextlib import ExitStack, closing
import json
import sqlite3
import threading
import time

from order_dispatch import LEAD, AUTHOR, PEER, dbrows, issue, project, sandbox, session
from work_liveness import checkpoint

ARCHIVE = 1025


def seed(lab):
    """Install a closed history in the stopped, disposable mailbox only."""
    with lab.serve():
        for key, api in lab.apis.items():
            lab.profile(key)
            lab.spawn(api.owner)
        project(lab, "a", [LEAD, AUTHOR, PEER])
        lab.write(action="create", outcome="Historical fixture", acceptance="read",
                  scope="history", draft=True, dispatch_intent="draft")
    with closing(sqlite3.connect(lab.root / "state/mailbox.sqlite3")) as db, db:
        (body,) = db.execute("SELECT body FROM work_boards WHERE project='a'").fetchone()
        data = json.loads(body)
        template, = data["orders"]
        assert template["state"] == "DRAFT"
        data["orders"].extend(dict(template, id=f"WO-prior-{i}", state="ACCEPTED")
                              for i in range(ARCHIVE))
        db.execute("UPDATE work_boards SET body=? WHERE project='a'", (json.dumps(data),))


def exercise(short):
    with ExitStack() as stack:
        lab = sandbox(stack)
        injected, rework = threading.Event(), threading.Event()

        def current_orders():
            # Observe the daemon only. Every decision below goes back through
            # the authenticated, role-scoped Pi session for that assignment.
            return [o for o in lab.board()["orders"]
                    if o["state"] != "DRAFT" and not o["id"].startswith("WO-prior-")]

        def respond(api, request, turns):
            if api.owner == AUTHOR:
                if len(current_orders()) == 4 and not injected.is_set():
                    injected.set()
                    return dict(action="submit", evidence="")
                return dict(action="submit", evidence="Observed the assigned test case.")
            orders = current_orders()
            actions = []
            if len(orders) > 1:
                item = orders[-1]
                if item["state"] == "FAILED":
                    return dict(action="wait", note="Repeat with verified evidence",
                                actions=[dict(action="retry", id=item["id"])])
                assert item["state"] == "SUBMITTED", item["state"]
                if len(orders) == 3 and not rework.is_set():
                    rework.set()
                    return dict(action="wait", note="Review after revision",
                                actions=[dict(action="rework", id=item["id"],
                                              note="Supply the revised check.")])
                actions.append(dict(action="accept", id=item["id"], note="Evidence reviewed"))
            if len(orders) == 8:
                return dict(action="submit", actions=actions, evidence="All seven checks completed.")
            owner = PEER if len(orders) == 6 else AUTHOR
            actions.append(dict(action="create", owner=owner, scope=f"check-{len(orders)}",
                                outcome="Verify the assigned case", acceptance="Report observations"))
            return dict(action="wait", actions=actions, note="Collect evidence")

        session(lab, stack, "lead", LEAD, respond)
        session(lab, stack, "author", AUTHOR, respond)
        peer = session(lab, stack, "peer", PEER, checkpoint)
        peer.duration, peer.interval = (2, 1) if short else (3661, 150)
        peer.stop, peer.received, peer.acknowledged = threading.Event(), threading.Event(), 0
        seed(lab)
        stack.enter_context(lab.serve())
        stack.callback(peer.stop.set)
        root = issue(lab, "a", "Verify batches and record all findings", work_kind="read_only")
        end = time.monotonic() + peer.duration + 300
        previous = None
        while time.monotonic() < end:
            assert all(not api.error for api in lab.apis.values()), "provider fixture failed"
            state, = dbrows(lab, """SELECT o.value->>'state', (SELECT count(*) FROM work_runs),
                                    (SELECT count(*) FROM work_runs WHERE ended_ms IS NULL)
                                    FROM work_boards b,json_each(b.body,'$.orders') o
                                    WHERE project='a' AND o.value->>'id'=?""", root)
            if state != previous:
                print("root, attempts, active", state, flush=True)
                previous = state
            if state[0] in ("SUBMITTED", "FAILED", "CANCELLED") and state[2] == 0:
                break
            time.sleep(1 if short or not peer.acknowledged or peer.received.is_set() else 10)
        else:
            raise AssertionError("root did not complete")
        orders = current_orders()
        assert orders[0]["id"] == root and orders[0]["state"] == "SUBMITTED"
        assert len(orders) == 8 and all(o["state"] == "ACCEPTED" for o in orders[1:])
        assert injected.is_set() and rework.is_set() and peer.received.is_set()
        assert all(api.checked for api in lab.apis.values())
        assert dbrows(lab, "SELECT count(*) FROM order_attempts WHERE state='failed'") == [(1,)]
        assert dbrows(lab, "SELECT count(*) FROM chat_requests") == [(0,)]
        assert dbrows(lab, "SELECT count(*) FROM order_dispatch WHERE intent='execute'") == [(1,)]
        assert dbrows(lab, """SELECT count(*) FROM work_boards b,json_each(b.body,'$.orders') o
                              WHERE o.value->>'id' GLOB 'WO-prior-*'
                              AND o.value->>'state'='ACCEPTED'""") == [(ARCHIVE,)]
        history = dbrows(lab, "SELECT order_id,owner,started_ms,ended_ms FROM work_runs ORDER BY started_ms")
        assert len(history) > 12 and all(row[3] for row in history)
        assert sum(row[0] == orders[2]["id"] for row in history) == 2
        assert sum(row[0] == orders[3]["id"] for row in history) == 2
        assert {row[1] for row in history} == {LEAD, AUTHOR, PEER}
        elapsed = max(row[3] for row in history) - min(row[2] for row in history)
        print("elapsed_ms", elapsed, "checkpoints", peer.acknowledged, "archived", ARCHIVE)
        if not short:
            assert elapsed > 3_600_000 and peer.acknowledged > 20
        return dict(user_actions=1, roots=1, dispatches=1, approvals=0, runs=len(history),
                    model_requests=sum(api.posts for api in lab.apis.values()),
                    intervals=[[r[2] * 1_000_000, r[3] * 1_000_000] for r in history])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True, choices=["V12"])
    parser.add_argument("--short", action="store_true")
    options = parser.parse_args()
    print("AUTONOMY " + json.dumps(exercise(options.short)))
