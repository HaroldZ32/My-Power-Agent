"""M77 V21 and M76 V19. Real Pi and real time with two private loopback responders.

The full run takes about five minutes. --probe-only stops on authenticated
traffic and explicit interruption. It does not exercise the watchdog timers.
Only the streaming one sends transient text while the host is still up.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
import threading
import time

from harness_profiles import Model, pi_events
from matter_recovery import restart, transport_probe
from personal_tools import model_input, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


class Unfinished(Model):
    def do_POST(self):
        api = self.server
        assert self.headers.get("Authorization") == "Bearer " + api.secret
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        payload = model_input(request["messages"])
        assert request["tools"] and payload["dispatch_protocol"] == 2 and payload["user"] == api.marker
        api.posts += 1
        if not api.stream:
            api.accepted.set()
            api.release.wait(355)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        first, _ = pi_events(None, api.transient).split("\n\n", 1)
        try:
            while not api.release.is_set():
                self.wfile.write((first + "\n\n").encode())
                self.wfile.flush()
                api.frames += 1
                api.accepted.set()
                api.release.wait(12)
        except ConnectionError:
            pass  # The daemon stops the host when the attempt expires.


def exercise(stream, probe_only=False):
    mode = "stream" if stream else "silent"
    with tempfile.TemporaryDirectory(prefix="mpa-silence-") as tmp, ExitStack() as stack:
        lab = Lab(Path(tmp))
        api = setup(lab, stack, None)
        api.RequestHandlerClass = Unfinished
        api.marker, api.transient = nonce(), nonce()
        api.stream, api.frames = stream, 0
        api.accepted, api.release = threading.Event(), threading.Event()
        stack.callback(api.release.set)
        with Terminal(lab).open("en", 84, 26) as tty:
            start = time.monotonic()
            issuing = transport_probe(lab, api.marker)
            assert api.accepted.wait(30), "Pi did not send the authenticated v2 request"
            if not probe_only:
                tty.wait("Slow response", timeout=145, also=("Esc to interrupt",))
                slow = time.monotonic() - start
                assert 119 <= slow < 150
                print(mode, "slow response at", round(slow, 1), "s", flush=True)
            live, = turns(lab)["items"]
            assert live["request_id"] == issuing["request_id"] and live["status"] == "generating"
            assert live["progress"]["version"] == 0 and live["starts"] == api.posts == 1
            assert (api.frames > 0) == stream
            if probe_only:
                lab.api("secretary", action="personal.interrupt", request_id=issuing["request_id"])
                stopped = lab.until(lambda: turns(lab)["items"][-1],
                                    lambda t: t["status"] == "interrupted", timeout=15)
                assert stopped["reason"] == "service_interrupted"
            else:
                tty.wait("Check the original receipt", timeout=215, also=("not resent",),
                         absent=(api.transient,))
                elapsed = time.monotonic() - start
                stopped = turns(lab)["items"][-1]
                assert 299 <= elapsed < 330 and stopped["status"] == "interrupted"
                assert stopped["reason"] == "personal_result_unknown"
            api.release.set()
            progress = stopped["progress"]
            assert stopped["request_id"] == issuing["request_id"] and stopped["starts"] == 1
            assert progress["version"] == 0 and api.posts == 1
            if stream and not probe_only:
                assert api.frames >= 23
                assert progress["last_activity_ms"] - progress["dispatch"]["sent_ms"] > 220_000
        for _ in range(2):
            restart(lab, stack, api)
            original, = turns(lab)["items"]
            assert original["request_id"] == issuing["request_id"] and original["status"] == "interrupted"
            assert original["starts"] == api.posts == 1 and original.get("source") != "order_result"
            assert not original["progress"].get("wake") and api.transient not in str(original)
        result = "explicit interrupt, watchdog untested" if probe_only else f"watchdog after {elapsed:.1f}s"
        print(mode, result, api.frames, "frames, no replay after two restarts", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe-only", action="store_true")
    args = parser.parse_args()
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(exercise, (False, True), (args.probe_only, args.probe_only)))
