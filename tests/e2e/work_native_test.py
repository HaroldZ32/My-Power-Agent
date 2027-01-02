"""Linux V20: one silent Pi command survives probes, a second obeys cancellation."""
from contextlib import closing, ExitStack
import json
import os
from pathlib import Path
import select
import sqlite3
import tempfile
import threading
import time

from roadmap_lab import Lab
from run_tool_profiles import RunTools


# No output between launch and completion. A fresh independent calculation per
# second leaves CPU ticks to observe, without competing with the build workers.
CHECK = """import time
deadline = time.monotonic() + {seconds}
while time.monotonic() < deadline:
    assert sum(i*i for i in range(120000)) == 119999*120000*239999//6
    time.sleep(1)
print("verified_native")
"""


def data(lab, sql, *params):
    path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(path, uri=True)) as db:
        db.row_factory = sqlite3.Row
        return [dict(r) for r in db.execute(sql, params)]


def member(api, req, turns):
    if len(turns) == 1:
        api.accepted.set()
        # Bound the test command in the disposable harness, independent of
        # the daemon being exercised. Do not provide synthetic checkpoints.
        return "bash", dict(command="python3 -B check.py", timeout=450)
    assert "verified_native" in str(turns[-1])
    return dict(action="submit", evidence="The independent calculation passed.")


def native_pidfd(host):
    """Pin this fixture's foreground command only. No signals are sent."""
    for task in Path(f"/proc/{host}").glob("task/*/children"):
        for pid in map(int, task.read_text().split()):
            proc = Path(f"/proc/{pid}")
            try:
                fd = os.pidfd_open(pid)
            except ProcessLookupError:
                continue
            try:
                if (proc / "comm").read_text().strip() == "python3":
                    info = (proc / "stat").read_text().rsplit(")", 1)[1].split()
                    if int(info[1]) == host and int(info[2]) == pid:
                        return fd
            except FileNotFoundError:
                pass
            os.close(fd)
    return None


def exercise(cancel, short=False):
    with tempfile.TemporaryDirectory(prefix="native-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        lead = lab.account(stack, "lead", "8147", "pi")
        worker = lab.account(stack, "worker", "8148", "pi")
        for api in (lead, worker):
            api.RequestHandlerClass = RunTools
            api.required = "project_work"
        worker.accepted = threading.Event()
        worker.script = member

        def leader(api, req, turns):
            orders = lab.board()["orders"]
            if len(orders) == 1:
                return dict(action="wait", note="Test delegated", actions=[
                    dict(action="create", owner=worker.owner, outcome="test", acceptance="test result",
                         scope="check", write_paths=["reports/test.txt"])])
            if cancel:
                assert orders[1]["state"] == "CANCELLED"
                return dict(action="wait", note="Stopped after cancellation.")
            assert orders[1]["state"] == "SUBMITTED"
            return dict(action="submit", evidence="Calculation verified", actions=[
                dict(action="accept", id=orders[1]["id"], note="Verified the calculation")])

        lead.script = leader
        stack.enter_context(lab.serve())
        duration = 135 if short else 375
        lab.new_project("a", {"check.py": CHECK.format(seconds=duration)})
        for agent, profile in ((lead.owner, "lead"), (worker.owner, "worker")):
            lab.profile(profile)
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi", profile_id=profile, revision=1)
        lab.write(action="leader", agent=lead.owner)
        lab.write(action="create", outcome="test", scope="module", acceptance="test result",
                  dispatch_intent="execute", write_paths=["reports/test.txt"])
        assert worker.accepted.wait(35), (lead.error, worker.error)
        item = lab.board()["orders"][1]["id"]

        def attempt():
            row, = data(lab, """SELECT state,started_ms,ended_ms,heartbeat_ms,progress_ms,
                waiting_for,host_group FROM order_attempts WHERE order_id=?""", item)
            return row

        host = attempt()["host_group"]
        fd = lab.until(lambda: native_pidfd(host), lambda f: f is not None, timeout=15)
        stack.callback(os.close, fd)
        if cancel:
            lab.write(action="cancel", id=item)
            assert select.select([fd], [], [], 25)[0], "Native test survived cancellation"
        else:
            assert not select.select([fd], [], [], 126 if short else 310)[0], "Native test was stopped early"
            row = attempt()
            assert row["state"] == "running" and row["waiting_for"] == "active_command"
            assert row["heartbeat_ms"] - row["started_ms"] >= (119000 if short else 299000)
            assert row["progress_ms"] is None
            history = lab.work(action="run.history", order_id=item)["items"]
            assert len(history) == 1 and history[0]["host"]
            assert history[0]["attempt"]["diagnostic"] == (None if short else "active_command_without_checkpoint")
            observed = history[0]["attempt"]["last_active_command_ms"]
            assert observed == row["heartbeat_ms"]
            print("Native command activity retained", observed, flush=True)
            assert select.select([fd], [], [], 120)[0], "Native test never finished"
        board = lab.until(lab.board, lambda b: len(b["orders"]) == 2 and not b["active_runs"]
                          and b["orders"][0]["state"] == ("WAITING" if cancel else "SUBMITTED"))
        row = attempt()
        elapsed = (row["ended_ms"] - row["started_ms"]) / 1000
        if cancel:
            assert row["state"] == "cancelled" and board["orders"][1]["state"] == "CANCELLED"
        else:
            assert row["state"] == "completed" and elapsed >= duration
            finished, = lab.work(action="run.history", order_id=item)["items"]
            assert finished["attempt"]["last_active_command_ms"] >= observed
            assert finished["attempt"]["last_active_command_ms"] <= row["ended_ms"]
            assert "last_active_command_ms" not in finished["host"]
        assert not lead.error and not worker.error
        runs = data(lab, "SELECT started_ms,ended_ms FROM work_runs")
        assert len(runs) == 3 and len(data(lab, "SELECT 1 FROM work_runs WHERE order_id=?", item)) == 1
        assert not data(lab, "SELECT 1 FROM chat_requests")
        dispatches = len(data(lab, "SELECT 1 FROM order_dispatch"))
        assert dispatches == 1, dispatches  # The child inherits the root dispatch.
        print(json.dumps(dict(mode="cancel" if cancel else "silent", elapsed_seconds=elapsed,
                              state=row["state"], native_exited=True, runs=len(runs))), flush=True)
        return dict(user_actions=2 if cancel else 1, roots=1, runs=len(runs), approvals=0,
                    dispatches=dispatches, model_requests=lead.posts + worker.posts,
                    intervals=[[r["started_ms"] * 1_000_000, r["ended_ms"] * 1_000_000] for r in runs])


def native_test(short=False):
    results = [exercise(cancel, short) for cancel in (True, False)]
    counts = {k: sum(r[k] for r in results) for k in results[0] if k != "intervals"}
    counts["intervals"] = [span for r in results for span in r["intervals"]]
    print("AUTONOMY " + json.dumps(counts), flush=True)
