"""M77 V21 and M76 V19. Real Pi and real time with two private loopback responders.

Runs in about five minutes. Neither provider returns a final response.
Only the streaming one sends transient text while the host is still up.
"""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
import threading
import time

from harness_profiles import Model, pi_events
from matter_recovery import restart, send
from personal_tools import setup, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


class Unfinished(Model):
    def do_POST(self):
        api = self.server
        assert self.headers.get("Authorization") == "Bearer " + api.secret
        assert json.loads(self.rfile.read(int(self.headers["Content-Length"])))["tools"]
        api.posts += 1
        api.accepted.set()
        if not api.stream:
            api.release.wait(355)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        first, _ = pi_events(None, "still thinking ").split("\n\n", 1)
        try:
            while not api.release.is_set():
                self.wfile.write((first + "\n\n").encode())
                self.wfile.flush()
                api.frames += 1
                api.release.wait(12)
        except ConnectionError:
            pass  # The daemon stops the host when the attempt expires.


def exercise(stream):
    mode = "stream" if stream else "silent"
    with tempfile.TemporaryDirectory(prefix="mpa-silence-") as tmp, ExitStack() as stack:
        lab = Lab(Path(tmp))
        api = setup(lab, stack, None)
        api.RequestHandlerClass = Unfinished
        api.stream, api.frames = stream, 0
        api.accepted, api.release = threading.Event(), threading.Event()
        stack.callback(api.release.set)
        with Terminal(lab).open("en", 84, 26) as tty:
            start = time.monotonic()
            issuing = send(lab, "Summarize the previous turn without changing anything.")
            assert api.accepted.wait(30)
            tty.wait("Slow response", timeout=145, also=("Esc to interrupt",))
            slow = time.monotonic() - start
            live = turns(lab)["items"][-1]
            assert 119 <= slow < 150 and live["status"] == "generating"
            assert live["progress"]["version"] == 0 and live["starts"] == api.posts == 1
            print(mode, "slow response at", round(slow, 1), "s", flush=True)
            tty.wait("Check the original receipt", timeout=215, also=("not resent",),
                     absent=("still thinking",))
            elapsed = time.monotonic() - start
            api.release.set()
            stopped = turns(lab)["items"][-1]
            progress = stopped["progress"]
            assert 299 <= elapsed < 330 and stopped["status"] == "interrupted"
            assert stopped["reason"] == "personal_result_unknown" and stopped["starts"] == 1
            assert progress["version"] == 0 and api.posts == 1
            if stream:
                assert api.frames >= 23
                assert progress["last_activity_ms"] - progress["dispatch"]["sent_ms"] > 220_000
        for _ in range(2):
            restart(lab, stack, api)
            original, = turns(lab)["items"]
            assert original["request_id"] == issuing["request_id"] and original["status"] == "interrupted"
            assert original["starts"] == api.posts == 1 and original.get("source") != "order_result"
            assert not original["progress"].get("wake") and "still thinking" not in str(original)
        print(mode, "stopped at", round(elapsed, 1), "s,", api.frames, "frames, no replay", flush=True)


if __name__ == "__main__":
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(exercise, (False, True)))
