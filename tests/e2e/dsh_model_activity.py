"""Real DSH ACP and authenticated MCP, with a disposable loopback SSE provider."""
import argparse
from contextlib import ExitStack
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import threading
import time

from harness_profiles import send_event
from pi_model_activity import observation
from roadmap_lab import Lab, nonce
from run_tool_profiles import RunTools
from work_checkpoint import receipt


def block(event, **payload):
    return send_event(event, dict(type=event, index=0, **payload))


class DshStreaming(RunTools):
    @staticmethod
    def route(api, req):
        reply = RunTools.route(api, req)
        if api.posts > 2:
            return reply
        assert req["stream"] and api.checked == api.posts - 1
        names = [t["name"] for t in req["tools"]]
        for tool in ("whoami", "project_candidate", "project_work"):
            assert any(name.endswith(tool) for name in names), tool

        # DSH emits ACP updates on committed messages, not on each provider
        # delta. Commit one real message before the deadline, then withhold
        # the candidate tool until the second observation.
        head, *events = reply.rstrip("\n").split("\n\n")
        kind = api.delta_kind
        prefix = block("content_block_start", content_block={"type": kind, kind: ""})
        frames = "".join(block("content_block_delta", delta={"type": kind + "_delta", kind: nonce()})
                         for _ in range(api.frames[api.posts - 1]))
        tail = block("content_block_stop")
        for event in events:
            payload = json.loads(event.split("\ndata: ", 1)[1])
            if "index" in payload:
                assert payload["index"] == 0
                payload["index"] = 1
            tail += send_event(payload["type"], payload)
        return head + "\n\n" + prefix + frames + tail

    def write_events(self, reply):
        api = self.server
        post = api.posts
        if post > 2:
            return super().write_events(reply)
        try:
            count = api.frames[post - 1]
            message, start, *frames, tail = reply.split(b"\n\n", count + 2)
            assert len(frames) == count
            started = time.monotonic()
            if post == 1:
                api.started = started
            self.wfile.write(message + b"\n\n" + start + b"\n\n")
            for n, frame in enumerate(frames, 1):
                self.wfile.write(frame + b"\n\n")
                self.wfile.flush()
                if api.stop.wait(max(0, started + n * api.interval - time.monotonic())):
                    return
            api.elapsed = time.monotonic() - api.started
            live = observation(api.lab)
            assert live["state"] == "running" and live["ended_ms"] is None
            assert live["progress_ms"] is None and live["checkpoint"] is None
            assert live["checkpoints"] == 0 and api.posts == post
            if post == 1:
                api.live = live
            else:
                assert all(live[k] == api.live[k] for k in ("run", "owner", "host_group"))
                if api.long:
                    assert live["heartbeat_ms"] - live["started_ms"] >= 299_000
            print(json.dumps(dict(seconds=round(api.elapsed, 3), frames=count,
                                  checkpoints=0, tool_calls=post - 1)), flush=True)
            self.wfile.write(tail)
        except (AssertionError, OSError, TypeError, ValueError) as exc:
            api.error = f"stream {post}: {type(exc).__name__} at line {exc.__traceback__.tb_lineno}"
        finally:
            if post == 2 or api.error:
                api.streamed.set()


def read_candidate(api, req, turns):
    answer = receipt(turns[-1])
    if len(turns) == 1:
        assert answer["agent_id"] == api.live["owner"] == api.owner
        assert observation(api.lab)["checkpoints"] == 0
        return "project_candidate", dict(action="file", path=api.path)
    assert len(turns) == 2
    item, = answer["data"]["items"]
    assert item["text"] == api.source
    api.opened = observation(api.lab)
    assert api.opened["checkpoints"] == 1 and api.opened["progress_ms"]
    return dict(action="submit", evidence=api.evidence)


def exercise(long, text=False):
    with tempfile.TemporaryDirectory(prefix="dsh-stream-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        api = lab.account(stack, "reader", "8168", "dsh")
        version = subprocess.check_output([lab.env["MPA_DSH_BIN"], "--version"], env=lab.env,
                                          cwd=folder, text=True, timeout=15).strip()
        assert version, "DSH version unavailable"
        api.lab, api.long = lab, long
        api.frames, api.interval = ((16, 5), 15) if long else ((2, 1), 1)
        api.stop, api.streamed = threading.Event(), threading.Event()
        api.delta_kind = "text" if text else "thinking"
        api.required, api.post_limit = "project_candidate", 4
        api.path, api.source, api.evidence = nonce(), nonce(), nonce()
        api.script, api.RequestHandlerClass = read_candidate, DshStreaming
        stack.enter_context(lab.serve())
        stack.callback(api.stop.set)
        lab.new_project("a", {api.path: api.source})
        lab.spawn(api.owner)
        lab.profile("reader", model="deepseek-official/deepseek-v4-flash")
        lab.write(action="join", agent=api.owner, harness="dsh", profile_id="reader", revision=1)
        lab.write(action="leader", agent=api.owner)
        duration = sum(api.frames) * api.interval
        print(json.dumps(dict(dsh=version, planned_seconds=duration, delta=api.delta_kind)), flush=True)
        lab.write(action="create", scope=nonce(), outcome=nonce(), acceptance=nonce(),
                  dispatch_intent="execute", work_kind="read_only")
        lab.until(lambda: api.streamed.wait(.5), bool, timeout=duration + 35)
        board = lab.until(lab.board, lambda b: not b["active_runs"] and b["orders"][0]["state"]
                          in ("SUBMITTED", "WAITING", "FAILED", "CANCELLED"), timeout=35)
        order, = board["orders"]
        assert not api.error, api.error
        assert order["state"] == "SUBMITTED" and order["result"] == api.evidence
        final = observation(lab)
        assert api.posts == 3 and api.checked == 2
        assert final["state"] == "completed" and final["ended_ms"] and final["checkpoints"] == 1
        for key in ("run", "host_group", "owner"):
            assert api.live[key] == api.opened[key] == final[key]
        blob = hashlib.sha256(api.source.encode()).hexdigest()
        expected = "tool:" + hashlib.sha256(("candidate:" + blob).encode()).hexdigest()
        assert api.opened["checkpoint"] == final["checkpoint"] == expected
        assert api.opened["progress_ms"] == final["progress_ms"]
        first_ms = final["progress_ms"] - final["started_ms"]
        assert api.elapsed >= duration and first_ms >= 1000 * duration
        print(json.dumps(dict(dsh=version, delta=api.delta_kind, first_checkpoint_ms=first_ms,
                              state=order["state"], checkpoints=1, requests=api.posts, runs=1,
                              whoami=True, candidate_read=True, approvals=0)), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--long", action="store_true", help="315 s across two DSH messages")
    mode.add_argument("--short", action="store_true", help="3 s protocol smoke (default)")
    parser.add_argument("--text", action="store_true", help="stream text instead of thinking deltas")
    if not __debug__:
        parser.error("requires assertions enabled")
    args = parser.parse_args()
    exercise(args.long, args.text)
