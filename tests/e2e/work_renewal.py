"""Opt-in V20 transport faults. Only Pi itself holds the scoped Run capability."""
import json
import time

from project_protocol import channel
from run_tool_profiles import RunTools


class Recoverable(RunTools):
    """Once per boundary, lose the provider response after a durable checkpoint."""

    def do_POST(self):
        api = self.server
        if not api.inject:
            return super().do_POST()
        try:
            req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert api.secret in str(self.headers)
            assert "project_work" in str(req["tools"])
            latest = [m["content"] for m in req["messages"] if m["role"] == "tool"][-1]
            saved = payload(latest)
            assert saved["request_id"] == api.inject and saved["status"] == "recorded"
            api.posts += 1
            assert api.posts < api.post_limit
            api.outage = saved, time.monotonic()
            api.inject = None
            body = b'{"error":{"message":"Service temporarily unavailable","type":"server_error"}}'
            self.send_response(503)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        except (AssertionError, KeyError, ValueError, IndexError, TypeError) as exc:
            api.error = f"fault injection: {type(exc).__name__}"
            self.send_error(400)


def payload(turn):
    if isinstance(turn, list):
        turn, = [part["text"] for part in turn if part.get("type") == "text"]
    if isinstance(turn, str):
        turn = json.loads(turn)
    assert isinstance(turn, dict)
    return turn


def reject_unscoped(lab, owner, run):
    # Positive control on each ordinary, disposable channel first. Neither the
    # roster identity of the owner nor another identity is the live Pi attempt.
    for actor in [owner, "8168"]:
        assert channel(lab, actor, "whoami")["agent_id"] == actor
        denied = channel(lab, actor, "project_work", fail=True, run=run, action="progress",
                         request_id="outside-" + actor, text="outside")
        assert denied["error"] == "unknown_operation"


def configure(lab, api, attempt):
    api.inject, api.outage, api.recoveries = None, None, []
    api.RequestHandlerClass = Recoverable
    steps = sequence(lab, api, attempt)

    def on_turn(api, request, turns):
        try:
            reply = steps.send(None if len(turns) == 1 else payload(turns[-1]))
        except (IndexError, TypeError, OSError) as exc:
            raise AssertionError(type(exc).__name__) from None
        if isinstance(reply, tuple) or reply["action"] == "wait":
            return reply
        return "project_work", reply

    api.script = on_turn


def sequence(lab, api, attempt):
    # 26 immutable reads and receipts, 3*(503 + replay + conflict + ticket),
    # 6 finish steps, whoami and one terminal response = 72 provider POSTs.
    # Space checkpoints past the 120 s probe but inside the 300 s stall.
    long = api.duration > 3600
    times = [*range(0, 3600, 150), 3605, 3660] if long else [0, 1, 2, 3]
    boundaries = {0, 1800, 3605} if long else {0, 1, 2}
    started = time.monotonic()
    run = group = None
    for n, due in enumerate(times):
        assert not api.stop.wait(max(0, started + due - time.monotonic()))
        sampled = yield "project_candidate", dict(action="file",path=f"sample-{n}.txt")
        assert f"verified-sample-{n}." in str(sampled)
        progress = dict(action="progress", request_id=f"batch-{n}", text=f"batch-{n}")
        if due in boundaries:
            api.inject = progress["request_id"]
        recorded = yield progress
        assert recorded["status"] == "recorded" and recorded["request_id"] == progress["request_id"]
        assert recorded["text"] == progress["text"] and recorded["ticket"]
        run = run or recorded["run"]
        assert run and run == recorded["run"]
        api.acknowledged += 1
        if due not in boundaries:
            continue
        assert not api.inject and api.outage
        earlier, fault_time = api.outage
        api.outage = None
        delay = time.monotonic() - fault_time
        assert recorded == earlier and delay > .1
        assert (yield progress) == recorded
        assert (yield dict(progress, text="changed"))["error"] == "request_id_conflict"
        assert (yield dict(action="receipt", ticket=recorded["ticket"])) == recorded
        current = attempt(lab)
        group = group or current["host_group"]
        assert group and current["host_group"] == group and current["state"] == "running"
        reject_unscoped(lab, api.owner, run)
        age = recorded["created_ms"] - current["started_ms"]
        heartbeat = current["heartbeat_ms"] - current["started_ms"]
        if long and due > 3600:
            assert age > 3600000 and heartbeat > 3300000
        api.recoveries.append(age)
        print("V20", json.dumps(dict(mode="faults", short=not long, run=run, pi_group=group,
              elapsed_ms=age, heartbeat_ms_since_start=heartbeat, http_status=503,
              retry_seconds=round(delay, 3), replay=True, conflicting_retry_denied=True,
              ticket_checked=True, unscoped_denials=2)), flush=True)

    result = dict(action="submit", evidence="Checked each batch in the isolated reader.")
    review = yield dict(action="preview", result=result)
    assert review["status"] == "preflight"
    seal = dict(action="confirm", request_id="seal", result=result, review_id=review["review_id"])
    stale = yield dict(seal, result=dict(result, evidence="changed"))
    assert stale["error"] == "work_preview_changed"
    accepted = yield seal
    assert accepted["status"] == "accepted" and accepted["run"] == run and accepted["ticket"]
    assert accepted["request_id"] == "seal"
    assert (yield seal) == accepted
    assert (yield dict(action="receipt", ticket=accepted["ticket"])) == accepted
    late = yield dict(action="progress", request_id="late", text="late")
    assert late["error"] == "run_submission_locked"
    api.sealed = accepted
    api.received.set()
    yield dict(action="wait", note="must never override the confirmed submission")


def verify(lab, api, run, root, notices):
    assert len(api.recoveries) == 3 and api.received.is_set() and notices == 1
    assert api.acknowledged == (26 if api.duration > 3600 else 4)
    assert api.posts == 2 * api.acknowledged + 20
    assert api.sealed["run"] == run and api.sealed["order_id"] == root
    receipt = lab.work(action="run.receipt", ticket=api.sealed["ticket"])
    for key in ("ticket", "run", "order_id", "request_id", "created_ms"):
        assert receipt[key] == api.sealed[key], key
    assert receipt["status"] == "completed" and receipt["outcome"]["state"] == "SUBMITTED"
    assert receipt["ended_ms"] >= receipt["created_ms"]
    reject_unscoped(lab, api.owner, run)
    print("V20", json.dumps(dict(mode="faults", run=run, short=api.duration < 3600,
          recovered=len(api.recoveries), posts=api.posts, verified_final_receipts=1,
          stale_review_denied=True, late_progress_denied=True, notifications=notices)), flush=True)
