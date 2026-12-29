"""V26. Old single-goal execution writes have no effect over the Admin API.

For real historical records use autonomy_legacy.py with a previous writer.
"""
import argparse
import json
from pathlib import Path
import tempfile
import time

from roadmap_lab import Lab, nonce
from workbench_upgrade import readonly


def history(lab, instance):
    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        return db.execute("SELECT id,state FROM goal_grants WHERE uid=?", (instance,)).fetchall()


def retired(lab):
    with lab.serve():
        lab.new_project("a")
        for agent in ["7981", "7982"]:
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi")
        lab.write(action="leader", agent="7981")
        lab.write(action="create", outcome="Leave queued", scope="B", acceptance="Later")
        lab.write(action="create", outcome="Draft", scope="A", acceptance="Evidence",
                  dispatch_intent="draft")
        board = lab.board()
        uid = board["instance"]
        old = dict(expected_instance=uid, goal=board["orders"][1]["id"], max_calls=12,
                   deadline_ms=int(time.time() * 1000) + 3600000, children="all", meetings=True)
        for operation in ["list", "get", "preview", "apply", "pause", "stop", "resume", "cancel"]:
            res = lab.request("projects/a/work", dict(old, action="grant." + operation,
                              request_id=nonce()), code=400)
            assert res["error"] == "goal_execution_grants_retired_upgrade_client", res["error"]
        assert lab.board() == board and history(lab, uid) == []
    with lab.serve():
        assert lab.board() == board
        with readonly(lab.root / "state/mailbox.sqlite3") as db:
            assert not db.execute("SELECT 1 FROM work_runs").fetchone()
            assert not db.execute("SELECT 1 FROM work_log WHERE request->>'action' LIKE 'grant.%'").fetchone()
    print("AUTONOMY " + json.dumps(dict(user_actions=10, roots=2, dispatches=0,
                                        approvals=0, runs=0, model_requests=0)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=["V26"], default="V26")
    parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="retired-goal-") as root:
        retired(Lab(Path(root)))
