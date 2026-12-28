"""V20 read-only excerpt assistants over a real Pi model and MCP transport."""
from contextlib import closing, ExitStack
import json
from pathlib import Path
import select
import socket
import sqlite3
import tempfile
import threading

from roadmap_lab import Lab
from run_tool_profiles import RunTools


class Readers(RunTools):
    def do_POST(self):
        try:
            super().do_POST()
        except ConnectionError:
            if not self.server.cancel:
                raise

    def route(self, api, req):
        response = super().route(api, req)
        if "isolated-helper-finding" not in response:
            return response
        api.accepted.set()
        if api.cancel:
            # Wait until the revoked tool-free host has actually disconnected.
            if select.select([self.connection], [], [], 25)[0]:
                try:
                    assert not self.connection.recv(1, socket.MSG_PEEK)
                except ConnectionResetError:
                    pass
                api.exited.set()
        else:
            api.stop.wait(api.delay)
        return response.replace("isolated-helper-finding", f"verified fact {api.helper_turns}")


def step(api, request, turns):
    if len(turns) > 1:
        last = str(turns[-1])
        if "repeat_same_request_id" in last:
            assert "running" in last and "ticket" in last and "source_ref" not in last
            api.waits += 1
        else:
            assert "completed" in last and f"verified fact {api.index}" in last
            api.index += 1
    if api.index == 4:
        return dict(action="submit", evidence="Three separate excerpt findings checked")
    return "project_context", dict(action="reader", question=f"unique-helper-turn fact {api.index}",
                                    request_id=f"same-reader-{api.index}",
                                    source=dict(action="file", path="README.md"))


def exercise(start_run, attempt, short, cancel):
    with tempfile.TemporaryDirectory(prefix="readers-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        api = lab.account(stack, "reader", "8167", "pi")
        api.RequestHandlerClass = Readers
        api.required, api.script = "project_context", step
        api.helper_turns, api.index, api.waits = 0, 1, 0
        api.stop, api.accepted, api.exited = threading.Event(), threading.Event(), threading.Event()
        api.cancel, api.delay = cancel, 1 if short else 125
        item = start_run(lab, stack, api)
        assert api.accepted.wait(25), api.error
        if cancel:
            lab.write(action="cancel", id=item["id"])
            assert api.exited.wait(28), "Cancelled reader still connected"
        expected = "CANCELLED" if cancel else "SUBMITTED"
        lab.until(lab.board, lambda b: b["orders"][0]["state"] == expected and not b["active_runs"],
                  timeout=3 * api.delay + 70)
        row = attempt(lab)
        path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(path, uri=True)) as db:
            saved = db.execute("SELECT receipt->>'status',body->>'answer' FROM work_interactions "
                               "WHERE kind='assistant' ORDER BY rowid").fetchall()
            facts = db.execute("SELECT count(*) FROM order_checkpoints").fetchone()[0]
            assert db.execute("SELECT count(*) FROM order_dispatch").fetchone() == (1,)
            assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (1,)
            assert db.execute("SELECT count(*) FROM chat_requests").fetchone() == (0,)
        elapsed = (row["ended_ms"] - row["started_ms"]) / 1000
        assert not api.error, api.error
        if cancel:
            assert row["state"] == "cancelled" and facts == 0 and api.helper_turns == 1
            assert len(saved) == 1 and saved[0][1] is None and saved[0][0] != "completed"
        else:
            assert row["state"] == "completed" and facts == api.helper_turns == 3
            assert saved == [("completed", f"verified fact {i}") for i in range(1, 4)]
            if not short:
                assert elapsed >= 375 and api.waits >= 6
                assert row["heartbeat_ms"] - row["started_ms"] >= 359000
        print(json.dumps(dict(state=row["state"], elapsed_seconds=elapsed, helpers=api.helper_turns,
                              waiting_receipts=api.waits, verified_checkpoints=facts)), flush=True)
        return api.posts, [row["started_ms"] * 1_000_000, row["ended_ms"] * 1_000_000]


def readers(start_run, attempt, short):
    results = [exercise(start_run, attempt, short, cancel) for cancel in (True, False)]
    print("AUTONOMY " + json.dumps(dict(user_actions=3, roots=2, runs=2, dispatches=2, approvals=0,
        model_requests=sum(n for n, _ in results), intervals=[span for _, span in results])), flush=True)
