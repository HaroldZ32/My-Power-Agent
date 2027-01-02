"""Real Pi and authenticated MCP over loopback. Only --long crosses 300 seconds."""
import argparse
from contextlib import ExitStack
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import threading
import time

from harness_profiles import pi_chunk
from roadmap_lab import Lab, nonce
from run_tool_profiles import RunTools
from work_checkpoint import receipt
from work_native_test import data


def observation(lab):
    row, = data(lab, """SELECT run,owner,state,started_ms,ended_ms,host_group,heartbeat_ms,
        progress_ms,checkpoint,waiting_for,
        (SELECT count(*) FROM order_checkpoints) AS checkpoints,
        (SELECT count(*) FROM work_runs) AS runs,
        (SELECT count(*) FROM run_command_activity) AS commands,
        (SELECT count(*) FROM work_interactions WHERE kind='progress') AS reports,
        (SELECT count(*) FROM chat_requests) AS approvals
        FROM order_attempts""")
    assert row["runs"] == 1 and row["host_group"] > 1 and row["waiting_for"] is None
    assert row["commands"] == row["reports"] == row["approvals"] == 0
    return row


class Streaming(RunTools):
    @staticmethod
    def route(api, req):
        reply = RunTools.route(api, req)
        if api.posts != 1:
            return reply
        # Include the prefix in the fixture's Content-Length. Only send the
        # first tool call (whoami) after the whole prefix has been consumed.
        assert api.checked == 0 and req["stream"]
        return "".join(pi_chunk(dict(reasoning_content=nonce())) for _ in range(api.frames)) + reply

    def write_events(self, reply):
        api = self.server
        if api.posts != 1:
            return super().write_events(reply)
        started = time.monotonic()
        try:
            *frames, tail = reply.split(b"\n\n", api.frames)
            assert len(frames) == api.frames
            for n, frame in enumerate(frames, 1):
                self.wfile.write(frame + b"\n\n")
                self.wfile.flush()
                if api.stop.wait(max(0, started + n * api.interval - time.monotonic())):
                    return
            api.elapsed = time.monotonic() - started
            api.live = observation(api.lab)
            assert api.live["state"] == "running" and api.live["ended_ms"] is None
            assert api.live["progress_ms"] is None and api.live["checkpoint"] is None
            assert api.live["checkpoints"] == 0 and api.posts == 1
            if api.long:
                assert api.live["heartbeat_ms"] - api.live["started_ms"] >= 299_000
            print(json.dumps(dict(stream_seconds=round(api.elapsed, 3), frames=api.frames,
                                  checkpoints=0, tool_calls=0)), flush=True)
            self.wfile.write(tail)
        except (AssertionError, OSError, TypeError, ValueError) as exc:
            api.error = f"stream: {type(exc).__name__} at line {exc.__traceback__.tb_lineno}"
        finally:
            api.streamed.set()


def exercise(long):
    with tempfile.TemporaryDirectory(prefix="pi-stream-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        api = lab.account(stack, "reader", "8167", "pi")
        version = subprocess.check_output([lab.env["MPA_PI_BIN"], "--version"], env=lab.env,
                                          cwd=folder, text=True, timeout=15).strip()
        assert version, "Pi version unavailable"
        api.lab, api.long = lab, long
        api.frames, api.interval = (21, 15) if long else (3, 1)
        api.stop, api.streamed = threading.Event(), threading.Event()
        api.required, api.post_limit = "project_work", 6
        api.RequestHandlerClass = Streaming
        path, source = nonce(), nonce()
        result = dict(action="submit", evidence=nonce())

        def steps(api, req, turns):
            answer = receipt(turns[-1])
            if len(turns) == 1:
                assert answer["agent_id"] == api.live["owner"] == api.owner
                assert observation(lab)["checkpoints"] == 0
                return "project_candidate", dict(action="file", path=path)
            if len(turns) == 2:
                item, = answer["data"]["items"]
                assert item["text"] == source
                api.opened = observation(lab)
                assert api.opened["checkpoints"] == 1 and api.opened["progress_ms"]
                return "project_work", dict(action="preview", result=result)
            if len(turns) == 3:
                assert answer["status"] == "preflight"
                return "project_work", dict(action="confirm", request_id=nonce(), result=result,
                                            review_id=answer["review_id"])
            assert len(turns) == 4 and answer["status"] == "accepted"
            return dict(action="wait", note=nonce())

        api.script = steps
        stack.enter_context(lab.serve())
        stack.callback(api.stop.set)
        lab.new_project("a", {path: source})
        lab.spawn(api.owner)
        lab.profile("reader")
        lab.write(action="join", agent=api.owner, harness="pi", profile_id="reader", revision=1)
        lab.write(action="leader", agent=api.owner)
        duration = api.frames * api.interval
        print(json.dumps(dict(pi=version, planned_seconds=duration)), flush=True)
        lab.write(action="create", scope=nonce(), outcome=nonce(), acceptance=nonce(),
                  dispatch_intent="execute", work_kind="read_only")
        lab.until(lambda: api.streamed.wait(.5), bool, timeout=duration + 35)
        board = lab.until(lab.board, lambda b: not b["active_runs"] and b["orders"][0]["state"]
                          in ("SUBMITTED", "WAITING", "FAILED", "CANCELLED"), timeout=35)
        order, = board["orders"]
        assert not api.error, api.error
        assert order["state"] == "SUBMITTED" and order["result"] == result["evidence"]
        final = observation(lab)
        assert api.posts == 5 and api.checked == 4
        assert final["state"] == "completed" and final["ended_ms"] and final["checkpoints"] == 1
        for key in ("run", "host_group", "owner"):
            assert api.live[key] == api.opened[key] == final[key]
        blob = hashlib.sha256(source.encode()).hexdigest()
        expected = "tool:" + hashlib.sha256(("candidate:" + blob).encode()).hexdigest()
        assert api.opened["checkpoint"] == final["checkpoint"] == expected
        assert api.opened["progress_ms"] == final["progress_ms"]
        first_ms = final["progress_ms"] - final["started_ms"]
        assert api.elapsed >= duration and first_ms >= 1000 * duration
        print(json.dumps(dict(pi=version, first_checkpoint_ms=first_ms, state=order["state"],
                              checkpoints=1, requests=api.posts, runs=1, approvals=0)), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--long", action="store_true", help="315 s of real streamed Pi generation")
    mode.add_argument("--short", action="store_true", help="3 s protocol smoke (default)")
    if not __debug__:
        parser.error("requires assertions enabled")
    exercise(parser.parse_args().long)
