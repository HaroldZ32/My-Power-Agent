"""M77 V20–V22. Real Pi, private daemons and authenticated work checkpoints.

V20 --faults injects recoverable 503s before, during and beyond the old hour boundary.
Without an explicit --case only the short V20 protocol runs.
Only --legacy uses M71's explicit queue switch.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import os
import signal
from contextlib import closing, ExitStack
import json
from pathlib import Path
import re
import sqlite3
import tempfile
import threading
import time

from roadmap_lab import Lab, nonce
from harness_profiles import pi_chunk
from run_tool_profiles import RunTools


def checkpoint(api, request, turns):
    previous = str(turns[-1]).replace("\\", "")
    result = dict(action="submit", evidence="Checked each batch in the isolated reader.")
    if "preflight" in previous:
        review = re.search(r"""review_id["']\s*:\s*["']([a-f0-9]+)""", previous)
        assert review
        return "project_work", dict(action="confirm", request_id="seal", result=result,
                                    review_id=review.group(1))
    if "accepted" in previous:
        assert "ticket" in previous
        api.received.set()
        return dict(action="wait", note="must never override the confirmed submission")
    if getattr(api, "checking_alias", False):
        assert "verified-sample-0." in previous
        api.checking_alias = False
        return "project_work", dict(action="preview", result=result)
    if len(turns) == 1:
        assert "agent_id" in previous
        api.started = time.monotonic()
    elif not api.legacy and len(turns) % 2 == 0:
        assert f"verified-sample-{api.acknowledged}." in previous
        return "project_work", dict(action="progress", request_id=f"batch-{api.acknowledged}",
                                    text=f"Completed controlled test batch {api.acknowledged}")
    else:
        assert "recorded" in previous
        api.acknowledged += 1
        remaining = api.duration - (time.monotonic() - api.started)
        if remaining > 0:
            api.stop.wait(min(remaining, api.interval))
        if time.monotonic() - api.started >= api.duration:
            if not api.legacy:
                api.checking_alias = True
                return "project_candidate", dict(action="file", path="alias.txt", limit=1)
            return "project_work", dict(action="preview", result=result)
    if not api.legacy:
        return "project_candidate", dict(action="file",path=f"sample-{api.acknowledged}.txt")
    return "project_work", dict(action="progress", request_id=f"batch-{len(turns)}",
                                text=f"Completed controlled test batch {len(turns)}")


def start_run(lab, stack, api, legacy=False):
    api.process = stack.enter_context(lab.serve())
    stack.callback(api.stop.set)
    lab.new_project("a", getattr(api, "samples", None))
    lab.spawn(api.owner)
    if getattr(api, "renewal_faults", False):
        lab.spawn("8168")
    lab.write(action="join", agent=api.owner, harness="pi")
    lab.write(action="leader", agent=api.owner)
    lab.profile("reader")
    lab.batch([dict(agent=api.owner, profile_id="reader", revision=1)])
    cfg = {} if legacy else dict(dispatch_intent="execute", work_kind="read_only")
    item = lab.write(action="create", scope="read", outcome="Inspect assigned source",
                     acceptance="Record every completed batch", **cfg)
    if legacy:
        lab.write(action="automatic", on=True)
    return item


def local_results(lab, kind, accepted=()):
    """Check one durable local receipt per Run, including across a restart."""
    from order_results import cards

    path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(path, uri=True)) as db:
        runs = dict(db.execute("SELECT id,order_id FROM work_runs WHERE ended_ms IS NOT NULL"))

        def events():
            return db.execute("""SELECT kind,state,order_id,object,version,visible_ref
                                 FROM order_events WHERE kind GLOB 'root_*' ORDER BY seq""").fetchall()

        rows = lab.until(events, lambda values: len(values) >= len(runs) and all(
            row[1] not in ("pending", "visible") for row in values), timeout=25)
        assert runs and len(rows) == len(runs)
        assert {target: root for _, _, root, target, _, _ in rows} == runs
        count, = db.execute("SELECT count(*) FROM personal_turns WHERE body->>'source'='order_result'").fetchone()
        assert count == len(runs)
    page = {card["request_id"]: card for card in cards(lab)}
    assert len(page) == len(rows)
    for event, state, root, run, version, key in rows:
        assert event == kind and state == ("accepted" if root in accepted else "acked")
        card = page[key]
        # A manual work order cannot borrow a private model session.
        assert card["status"] == "done" and not card.get("starts") and not card.get("answer")
        receipt = card["order_receipt"]
        if root in accepted:
            assert receipt["status"] == "accepted" and "evidence" not in receipt
            continue
        assert receipt["status"] == "current" and receipt["result_ref"] == dict(
            kind=kind, order_id=root, object=run, revision=version)
        if kind == "root_reconcile":
            assert receipt["reconcile_required"] and "question" not in receipt and "failure" not in receipt
        else:
            assert receipt["submission"]["run"] == run
    return set(page)


def long_run(lab, duration, legacy, faults=False):
    with ExitStack() as stack:
        api = lab.account(stack, "reader", "8167", "pi")
        api.RequestHandlerClass = RunTools
        api.required, api.script = "project_work", checkpoint
        api.duration = duration
        api.legacy = legacy
        api.interval = 150 if duration > 3600 else 1
        if not legacy:
            # Each claimed batch must open distinct, immutable input. Public
            # progress receipts alone no longer renew an attempt.
            api.samples = {f"sample-{n}.txt":f"verified-sample-{n}.\n"
                           for n in range(int(duration/api.interval) + 4)}
            api.samples["alias.txt"] = api.samples["sample-0.txt"]
            api.post_limit = 90
        api.stop, api.received = threading.Event(), threading.Event()
        api.acknowledged = 0
        if faults:
            from work_renewal import configure, verify
            api.renewal_faults = True
            configure(lab, api, attempt)
        item = start_run(lab, stack, api, legacy)
        start = time.monotonic()
        deadline = start + duration + 90
        phase = ""
        while time.monotonic() < deadline:
            board = lab.board()
            state = board["orders"][0]["state"]
            assert not api.error, api.error
            if phase != state:
                print("V20", round(time.monotonic() - start, 2), state, flush=True)
                phase = state
            if state in ("FAILED", "SUBMITTED", "WAITING", "CANCELLED"):
                break
            if api.received.is_set():
                api.stop.wait(.1)
            else:
                api.received.wait(15 if duration > 3600 else .25)
        dbpath = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(dbpath, uri=True)) as db:
            runs = db.execute("SELECT id,started_ms,ended_ms FROM work_runs WHERE order_id=?",
                              [item["id"]]).fetchall()
            assert len(runs) == 1 and runs[0][2] is not None, runs
            run, begin, end = runs[0]
            counts = dict(db.execute("SELECT kind,count(*) FROM work_interactions WHERE run=? GROUP BY kind",
                                     [run]))
            observed = dict(run=run, elapsed_seconds=(end - begin) / 1000, state=phase, **counts)
            approvals, = db.execute("SELECT count(*) FROM chat_requests").fetchone()
            assert approvals == 0
            dispatches = None
            if legacy and duration == 3 and db.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='order_attempts'").fetchone():
                # The old manual switch promotes a queued order on the current
                # writer. It must have the same claim fence as explicit intake.
                row, = db.execute("""SELECT a.state,a.heartbeat_ms,d.intent FROM order_attempts a
                    JOIN order_dispatch d ON d.uid=a.uid AND d.order_id=a.order_id
                    WHERE a.run=? AND a.order_id=?""", [run,item["id"]]).fetchall()
                assert row[0] == "completed" and row[1] and row[2] == "execute", row
                dispatches, = db.execute("SELECT count(*) FROM order_dispatch").fetchone()
                assert dispatches == 1
                observed.update(legacy_attempt=row[0])
            if not legacy:
                dispatches, = db.execute("SELECT count(*) FROM order_dispatch").fetchone()
                assert dispatches == 1
                row = db.execute("""SELECT state,heartbeat_ms,progress_ms FROM order_attempts
                    WHERE run=? AND ended_ms IS NOT NULL""", [run]).fetchone()
                assert row and row[0] == "completed" and row[1] and row[2], row
                assert db.execute("SELECT count(*) FROM order_checkpoints WHERE run=?",
                                  [run]).fetchone() == (api.acknowledged,)
                observed.update(heartbeat_ms=row[1], progress_ms=row[2])
                if duration > 3600:
                    assert max(row[1:]) - begin > 3600000
        print("V20", json.dumps(observed), flush=True)
        if legacy and duration > 3600:
            assert 3595 <= observed["elapsed_seconds"] < duration and phase == "FAILED", observed
            assert counts.get("confirm", 0) == 0
        else:
            assert observed["elapsed_seconds"] >= duration and phase == "SUBMITTED", observed
            assert counts["progress"] == api.acknowledged and counts["confirm"] == 1
            assert board["orders"][0]["result"] == "Checked each batch in the isolated reader."
        notices = None if legacy else len(local_results(lab, "root_submitted"))
        if faults:
            verify(lab, api, run, item["id"], notices)
        print("AUTONOMY " + json.dumps(dict(user_actions=2 if legacy else 1, notifications=notices,
            model_requests=api.posts, roots=len(board["orders"]), runs=len(runs),
            approvals=approvals, dispatches=dispatches,
            intervals=[[begin * 1_000_000, end * 1_000_000]])), flush=True)


class Faults(RunTools):
    """The fault starts only after a real authenticated whoami reply."""

    def do_POST(self):
        api = self.server
        if not api.posts or api.mode == "lookup":
            try:
                return super().do_POST()
            except ConnectionError:
                return
        try:
            req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert api.secret in str(self.headers)
            assert "project_work" in str(req["tools"])
            assert api.owner in str([m for m in req["messages"] if m["role"] == "tool"])
            api.posts += 1
            api.accepted.set()
            if api.mode == "limit":
                api.retry_at.append(time.monotonic())
                body = json.dumps(dict(error=dict(message="429 Rate limit exceeded",
                                                  type="rate_limit_error"))).encode()
                self.send_response(429)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            # A repeated nonempty delta is real generation. An empty SSE
            # update only keeps the transport open.
            content = "" if api.mode == "keepalive" else nonce()
            pulse = pi_chunk(dict(role="assistant", content=content)).encode()
            while not api.stop.is_set():
                self.wfile.write(pulse)
                self.wfile.flush()
                api.frames += 1
                api.stop.wait(12)
        except ConnectionError:
            pass
        except (AssertionError, KeyError, ValueError) as err:
            api.error = type(err).__name__


def repeated_lookup(api, request, turns):
    assert "agent_id" in str(turns[0])
    api.accepted.set()
    if len(turns) > 1:
        assert "assigned_order" in str(turns[-1])
        api.stop.wait(15)
    return "project_work", dict(action="read")


def attempt(lab):
    path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(path, uri=True)) as db:
        db.row_factory = sqlite3.Row
        rows = list(db.execute("""SELECT state,started_ms,ended_ms,heartbeat_ms,progress_ms,
            waiting_for,host_group FROM order_attempts"""))
        assert len(rows) == 1, len(rows)
        return dict(rows[0])


def read_then_submit(api, request, turns):
    if len(turns) == 1:
        return "project_work", dict(action="read")
    assert len(turns) == 2 and "assigned_order" in str(turns[-1])
    return dict(action="submit", evidence="Verified the assigned source.")


def pending_delivery_experiment():
    """Crash after the submission transaction, before any card is visible."""
    from autonomy_lab import Gate
    from order_results import cards

    with tempfile.TemporaryDirectory(prefix="pending-delivery-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        api = lab.account(stack, "reader", "8167", "pi")
        api.RequestHandlerClass = RunTools
        api.required, api.stop = "project_work", threading.Event()
        gate = Gate(timeout=60)

        def hold(api, request, turns):
            if len(turns) == 1:
                gate.hold()
            return read_then_submit(api, request, turns)

        api.script = hold
        root = start_run(lab, stack, api)["id"]
        stack.callback(gate.release.set)
        assert gate.entered.wait(35), api.error
        db = stack.enter_context(closing(sqlite3.connect(lab.root / "state/mailbox.sqlite3",
                                                         isolation_level=None)))
        db.execute("""CREATE TRIGGER block_card BEFORE INSERT ON personal_turns
                      WHEN NEW.body->>'source'='order_result'
                      BEGIN SELECT RAISE(ABORT,'delivery interrupted'); END""")
        gate.release.set()
        lab.until(lab.board, lambda b: not b["active_runs"] and b["orders"][0]["state"] == "SUBMITTED",
                  timeout=40)
        assert api.posts == 3 and not api.error and not cards(lab)
        row = attempt(lab)
        assert row["state"] == "completed" and row["ended_ms"]
        run, = db.execute("SELECT id FROM work_runs WHERE order_id=? AND ended_ms IS NOT NULL",
                          (root,)).fetchone()
        assert db.execute("""SELECT state,object,visible_ref FROM order_events
                             WHERE order_id=? AND kind='root_submitted'""", (root,)).fetchall() == [
            ("pending", run, None)]
        api.process.kill()
        api.process.wait(15)
        # Remove the injected fault before the normal schema check on restart.
        db.execute("DROP TRIGGER block_card")
        api.process = stack.enter_context(lab.serve())
        restored = local_results(lab, "root_submitted")
        assert len(restored) == 1
        api.process.terminate()
        api.process.wait(15)
        stack.enter_context(lab.serve())
        assert local_results(lab, "root_submitted") == restored
        assert api.posts == 3 and not api.error and attempt(lab) == row
        assert db.execute("SELECT count(*) FROM order_dispatch").fetchone() == (1,)
        assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (1,)
        assert db.execute("SELECT count(*) FROM chat_requests").fetchone() == (0,)
        print(json.dumps(dict(mode="pending_delivery", restarts=2, requests=api.posts,
                              completed_runs=1, recovered_receipts=len(restored))), flush=True)
        return api.posts, [row["started_ms"] * 1_000_000, row["ended_ms"] * 1_000_000], len(restored)


def dependency_experiment():
    """A sleeping root holds no execution seat and wakes on acceptance."""
    with tempfile.TemporaryDirectory(prefix="waiting-run-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        api = lab.account(stack, "reader", "8167", "pi")
        api.RequestHandlerClass = RunTools
        api.required, api.stop = "project_work", threading.Event()

        def submitted(order):
            return lab.until(lab.board, lambda b: not b["active_runs"] and any(
                o["id"] == order and o["state"] == "SUBMITTED" for o in b["orders"]), timeout=40)

        api.script = read_then_submit
        first = start_run(lab, stack, api)["id"]
        submitted(first)
        create = dict(action="create", scope="read", acceptance="Check source", work_kind="read_only",
                      dispatch_intent="execute")
        waiting = lab.write(outcome="Depends on accepted source", depends_on=[first], **create)["id"]
        side = lab.write(outcome="Independent check", **create)["id"]
        submitted(side)
        delivered = local_results(lab, "root_submitted")
        assert len(delivered) == 2
        before = api.posts
        api.process.terminate()
        api.process.wait(15)
        stack.enter_context(lab.serve())
        board = lab.board()
        item, = [o for o in board["orders"] if o["id"] == waiting]
        assert not board["active_runs"] and f"dependency:{first}" in item["blockers"]
        assert api.posts == before and not lab.work(action="run.history", order_id=waiting)["items"]
        assert local_results(lab, "root_submitted") == delivered
        lab.write(action="accept", id=first, note="Reviewed and accepted the source")
        submitted(waiting)
        rows = lab.work(action="run.history")["items"]
        assert [row["order_id"] for row in rows] == [first, side, waiting]
        assert all(r["attempt"]["state"] == "completed" and r["owner"] == api.owner for r in rows)
        assert api.posts == 9 and not api.error, (api.posts, api.error)
        path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(path, uri=True)) as db:
            assert db.execute("SELECT count(*) FROM order_dispatch").fetchone() == (3,)
            assert db.execute("SELECT count(*) FROM chat_requests").fetchone() == (0,)
        print(json.dumps(dict(mode="dependency", requests=api.posts, blocked_runs=0,
                              independent_completions=1, resumed_runs=1)), flush=True)
        current = local_results(lab, "root_submitted", accepted={first})
        assert delivered < current and len(current) == 3
        intervals = [[r["started_ms"] * 1_000_000, r["ended_ms"] * 1_000_000] for r in rows]
        return api.posts, intervals, len(current)


def experiment(mode):
    with tempfile.TemporaryDirectory(prefix="mpa-run-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        api = lab.account(stack, "reader", "8167", "pi")
        api.RequestHandlerClass = Faults
        api.required, api.script = "project_work", repeated_lookup
        api.mode, api.frames, api.retry_at = mode, 0, []
        api.stop, api.accepted = threading.Event(), threading.Event()
        start_run(lab, stack, api)
        assert api.accepted.wait(35), api.error
        if mode == "crash":
            api.process.kill()
            api.process.wait(15)
            api.stop.set()
            api.process = stack.enter_context(lab.serve())
        elif mode == "exit":
            # Signal only the process spawned by this disposable daemon,
            # after checking group ownership under a pinned pidfd.
            pid = attempt(lab)["host_group"]
            assert pid and pid > 1
            fd = os.pidfd_open(pid)
            try:
                parent = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[1]
                assert int(parent) == api.process.pid and os.getpgid(pid) == pid
                signal.pidfd_send_signal(fd, signal.SIGKILL)
            finally:
                os.close(fd)
        timeout = {"keepalive": 300, "stream": 600, "lookup": 600}.get(mode)
        if timeout:
            # Two probes occur without holding or querying the board.
            api.stop.wait(251)
            live = attempt(lab)
            assert live["state"] == "running" and live["progress_ms"] is None
            assert live["heartbeat_ms"] - live["started_ms"] >= 239000
            # Allow a slow probe and scheduler jitter around the 300 s check.
            api.stop.wait(64)
            if timeout == 600:
                live = attempt(lab)
                assert live["state"] == "running" and live["progress_ms"] is None
                assert live["heartbeat_ms"] - live["started_ms"] >= 299000
                api.stop.wait(288)
        limit = time.monotonic() + 75
        while time.monotonic() < limit:
            row = attempt(lab)
            if row["ended_ms"]:
                break
            assert not api.error, api.error
            time.sleep(.3)
        api.stop.set()
        elapsed = (row["ended_ms"] - row["started_ms"]) / 1000 if row["ended_ms"] else None
        expected = "no_verified_progress" if timeout else {
            "limit": "provider_rate_limited", "exit": "host_lost",
            "crash": "delivery_unknown_verify_receipt"}[mode]
        observed = dict(mode=mode, elapsed_seconds=elapsed, state=row["state"],
                        reason=row["waiting_for"], requests=api.posts, frames=api.frames,
                        retry_seconds=[round(b-a, 2) for a, b in zip(api.retry_at, api.retry_at[1:])])
        print(json.dumps(observed), flush=True)
        assert row["state"] == "unknown" and row["waiting_for"] == expected, observed
        if timeout:
            assert timeout - 1 <= elapsed < timeout + 35 and row["progress_ms"] is None
            if mode == "lookup":
                assert api.posts >= 38
            else:
                assert api.frames >= timeout // 12 - 2
        if mode == "limit":
            delays = observed["retry_seconds"]
            assert delays and all(d > .1 for d in delays)
        before = api.posts
        api.process.terminate()
        api.process.wait(15)
        stack.enter_context(lab.serve())
        assert lab.board()["orders"][0]["state"] == "WAITING"
        assert api.posts == before and attempt(lab) == row
        assert not api.error, api.error
        path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(path, uri=True)) as db:
            assert db.execute("SELECT count(*) FROM order_dispatch").fetchone() == (1,)
            assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (1,)
            assert db.execute("SELECT count(*) FROM order_checkpoints").fetchone() == (0,)
            assert db.execute("SELECT count(*) FROM chat_requests").fetchone() == (0,)
        notices = local_results(lab, "root_reconcile")
        assert len(notices) == 1 and api.posts == before
        return before, [row["started_ms"] * 1_000_000, row["ended_ms"] * 1_000_000], len(notices)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V20", "V21", "V22"],
                        help="explicitly opt in to V20 (61 min), V21 (10 min) or V22")
    parser.add_argument("--legacy", action="store_true", help="old executable, reproduce interruption")
    parser.add_argument("--short", action="store_true", help="V20 protocol smoke only")
    parser.add_argument("--native", action="store_true", help="Linux V20 silent test and cancellation")
    parser.add_argument("--assistant", action="store_true", help="V20 long excerpt helpers and cancellation")
    parser.add_argument("--faults", action="store_true", help="V20: three recoverable Pi transport faults")
    args = parser.parse_args()
    if not __debug__:
        parser.error("requires assertions enabled")
    if args.case is None:
        args.case, args.short = "V20", True
    if args.faults and (args.legacy or args.native or args.assistant or args.case != "V20"):
        parser.error("--faults requires V20 with assertions enabled, optionally --short")
    if args.assistant:
        assert args.case == "V20" and not args.native and not args.legacy
        from work_readers import readers
        readers(start_run, attempt, args.short)
    elif args.native:
        assert args.case == "V20" and not args.legacy
        from work_native_test import native_test
        native_test(short=args.short)
    elif args.case == "V20":
        with tempfile.TemporaryDirectory(prefix="v20-") as folder:
            long_run(Lab(Path(folder)), 3 if args.short else 3660, args.legacy, args.faults)
    else:
        assert not args.legacy and not args.short
        modes = ["keepalive", "stream", "lookup", "exit", "limit"] if args.case == "V21" else ["crash"]
        with ThreadPoolExecutor(len(modes)) as pool:
            results = list(pool.map(experiment, modes))
        posts = sum(n for n, _, _ in results)
        intervals = [span for _, span, _ in results]
        notices = sum(count for _, _, count in results)
        actions = len(modes)
        if args.case == "V21":
            dependency_posts, dependency_intervals, dependency_notices = dependency_experiment()
            posts += dependency_posts
            notices += dependency_notices
            intervals.extend(dependency_intervals)
            actions += 4  # three assignments and the explicit upstream acceptance
        else:
            completed_posts, completed_span, recovered = pending_delivery_experiment()
            posts += completed_posts
            notices += recovered
            intervals.append(completed_span)
            actions += 1
        print("AUTONOMY " + json.dumps(dict(user_actions=actions, roots=len(intervals), runs=len(intervals),
            approvals=0, dispatches=len(intervals), notifications=notices,
            model_requests=posts, intervals=intervals)), flush=True)
