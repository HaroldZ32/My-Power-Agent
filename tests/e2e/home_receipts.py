"""Opt-in A79 protocol check. Run with release binaries, tmux and Pi installed.

Each case has a disposable home, daemon and local socket relay. A barrier
holds the provider request without generating a reply. Opaque random payloads
exercise transport only. Real answer and tool checks are a separate trial.
"""
import argparse
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import secrets
import select
import socket
import socketserver
import tempfile
import threading
from time import monotonic

from project_protocol import records
from roadmap_lab import Lab
from terminal_lab import Terminal


ACK = "收到了，你可以继续说。"
EMPTY = "│发消息给秘书…"


def read_request(client):
    data = bytearray()
    while b"\r\n\r\n" not in data:
        part = client.recv(65536)
        if not part:
            raise EOFError
        data.extend(part)
    head, body = bytes(data).split(b"\r\n\r\n", 1)
    length = next((int(line.split(b":", 1)[1]) for line in head.lower().splitlines()
                   if line.startswith(b"content-length:")), 0)
    while len(body) < length:
        part = client.recv(65536)
        if not part:
            raise EOFError
        body += part
    request = json.loads(body) if length and b"/api/v1/secretary " in head else {}
    return head, body, request


class Relay(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True

    def __init__(self, lab, mode):
        self.lab = lab
        self.mode = mode
        self.release = threading.Event()
        self.hold_list = False
        self.list_blocked = threading.Event()
        self.model_blocked = threading.Event()
        self.drop = threading.Event()
        self.attempts = []
        self.fault = None
        self.timings = {}
        super().__init__(str(lab.home / "relay.sock"), Connection)

    def rows(self):
        return records(self.lab, "SELECT request_id,body->>'text',status FROM personal_turns ORDER BY seq")


class Connection(socketserver.BaseRequestHandler):
    def handle(self):
        relay = self.server
        client = self.request
        try:
            head, body, request = read_request(client)
            action = request.get("action")
            fault = relay.fault
            if action == "personal.send":
                relay.attempts.append(request.copy())
                relay.timings[request["text"]] = [monotonic(), request["request_id"]]
                if fault == "unknown":
                    return
                if fault == "reject":
                    # Exercise the daemon's real model-fingerprint check.
                    request["fingerprint"] = "z" * len(request["fingerprint"])
                    changed = json.dumps(request, ensure_ascii=False, separators=(",", ":")).encode()
                    assert len(changed) == len(body)
                    body = changed
            if action == "personal.receipt" and fault == "lost":
                return
            with socket.socket(socket.AF_UNIX) as server:
                server.connect(str(relay.lab.home / "state/admin.sock"))
                server.sendall(head + b"\r\n\r\n" + body)
                if action == "personal.list" and relay.hold_list:
                    relay.list_blocked.set()
                    relay.release.wait()
                    return
                while not relay.release.is_set():
                    for reader in select.select([server, client], [], [], 1)[0]:
                        data = reader.recv(65536)
                        if not data:
                            return
                        if reader is server and action == "personal.send":
                            if fault == "lost":
                                relay.drop.set()
                                return
                            times = relay.timings[request["text"]]
                            if len(times) == 2:
                                times.append(monotonic())
                        (client if reader is server else server).sendall(data)
        except (OSError, EOFError):
            # The terminal closes subscriptions and may abandon a delayed read.
            return


@contextmanager
def fixture(mode):
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="m79-"))
        lab = Lab(Path(home))
        api = lab.account(stack, "desk", "0", "pi")

        class Hold(BaseHTTPRequestHandler):
            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                relay.model_blocked.set()
                relay.release.wait()

        api.RequestHandlerClass = Hold
        stack.enter_context(lab.serve())
        lab.profile("desk")
        lab.service("secretary", "desk")
        relay = stack.enter_context(Relay(lab, mode))
        threading.Thread(target=relay.serve_forever, daemon=True).start()
        stack.callback(relay.shutdown)
        stack.callback(relay.release.set)
        lab.env["MPA_ADMIN_SOCKET"] = relay.server_address
        yield relay


def measure(relay):
    samples = []
    markers = [secrets.token_hex(8) for _ in range(20)]
    print(relay.mode, "load", os.getloadavg(), "ms: editor, submit, response, draw", flush=True)
    with Terminal(relay.lab).open("zh", 112, 46) as tty:
        relay.hold_list = relay.mode == "blocked"
        for index, marker in enumerate(markers):
            tty.type(marker)
            tty.wait(marker, timeout=2)
            start = monotonic()
            tty.keys("Enter")
            editable = None
            while monotonic() - start < 2:
                frame = tty.run("capture-pane", "-p")
                # A shortcut under the editor may repeat the active text.
                transcript, empty, _ = frame.partition(EMPTY)
                if empty and marker in transcript:
                    editable = editable or monotonic()
                    if ACK in transcript.partition(marker)[2]:
                        drawn = monotonic()
                        break
            else:
                raise AssertionError((relay.mode, index, "missing receipt", frame))
            sent, _, response = relay.timings[marker]
            times = [1000 * (t - start) for t in (editable, sent, response, drawn)]
            samples.append(times)
            print(index, [round(v, 2) for v in times], flush=True)
            if index == 0 and relay.hold_list:
                assert relay.model_blocked.wait(6) and relay.list_blocked.wait(3)
        rows = relay.rows()
        assert len(relay.attempts) == len(rows) == len({r[0] for r in rows}) == 20
        assert [(k, s) for k, s, _ in rows] == [(relay.timings[m][1], m) for m in markers]
        assert all(status in ("queued", "generating") for _, _, status in rows)
    p95 = [sorted(column)[18] for column in zip(*samples)]
    print(relay.mode, "P95", [round(v, 2) for v in p95], flush=True)
    assert p95[0] <= 100 and p95[3] <= 500


def long_input(relay):
    def opaque(size):
        return "".join(chr(0x4E00 + secrets.randbelow(0x5200)) for _ in range(size))

    def received(*expected):
        # Wait for the socket replies without sending another key to the PTY.
        relay.lab.until(lambda: sum(len(t) == 3 for t in relay.timings.copy().values()),
                        lambda n: n >= len(expected), timeout=10)
        rows = relay.rows()
        assert [body for _, body, _ in rows] == list(expected)
        assert [(r["request_id"], r["text"]) for r in relay.attempts] == [
            (key, body) for key, body, _ in rows]

    with Terminal(relay.lab).open("zh", 112, 46) as tty:
        raw = opaque(347)
        assert len(raw.encode()) == 1041  # byte 1024 starts a new UTF-8 character
        tty.type(raw)
        tty.keys("Enter")
        received(raw)
        tty.wait(ACK, also=(EMPTY,))

        # Cross two read boundaries and keep cursor edits out of the payload.
        edited = opaque(690)
        tty.type(edited)
        tty.keys("Left", "BSpace", "Enter")
        edited = edited[:-2] + edited[-1]
        received(raw, edited)

        # Pasted controls stay inert and sending still requires explicit review.
        pasted = opaque(347)
        tty.paste(pasted[:341] + "\x03" + pasted[341:])
        tty.keys("Enter")
        tty.wait("本次发送的原话")
        assert len(relay.attempts) == 2
        tty.keys("y")
        received(raw, edited, pasted)
        print("Long UTF-8 typing, cursor edits and reviewed paste received once each", flush=True)


def resume(tty, relay, expected):
    tty.keys("F4")
    tty.wait("原样发送", timeout=2)
    tty.keys("y")
    end = monotonic() + 4
    while monotonic() < end:
        if tty.run("capture-pane", "-p").count(ACK) == len(expected):
            break
    else:
        raise AssertionError("missing receipt after resume")
    rows = relay.rows()
    assert [text for _, text, _ in rows] == expected
    assert len({key for key, _, _ in rows}) == len(rows)


def fault_case(relay):
    first = secrets.token_hex(8)
    markers = [first, first, secrets.token_hex(8)]
    start = monotonic()
    mode = relay.fault = relay.mode
    with Terminal(relay.lab).open("zh", 120, 46) as tty:
        relay.hold_list = mode == "lost"
        for marker in markers:
            tty.say(marker)
        if mode == "lost":
            assert relay.drop.wait(3)
        status = "拒收" if mode == "reject" else "结果待核实"
        frame = tty.wait("本机排队", timeout=3, also=(status, markers[2]))
        assert ACK not in frame
        assert len(relay.attempts) == 1 and len(relay.rows()) == int(mode == "lost")
        print(mode, "paused", round(monotonic() - start, 3), flush=True)
        if mode == "reject":
            tty.keys("F5")
            tty.wait("丢弃这条消息", timeout=2)
            tty.keys("y")
            tty.wait("本机暂停", timeout=2)
            assert len(relay.attempts) == 1 and not relay.rows()
            relay.fault = None
            resume(tty, relay, markers[1:])
        elif mode == "unknown":
            relay.fault = None
            resume(tty, relay, markers)
            assert relay.attempts[0] == relay.attempts[1]
    if mode == "lost":
        relay.fault = None
        relay.hold_list = False
        with Terminal(relay.lab).open("zh", 120, 46) as tty:
            tty.wait("本机暂停", timeout=3, also=(ACK,))
            assert len(relay.attempts) == 1 and len(relay.rows()) == 1
            resume(tty, relay, markers)
    assert len(relay.attempts) == (4 if mode == "unknown" else 3)
    print(mode, "resumed", len(relay.attempts), len(relay.rows()), round(monotonic() - start, 3), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    cases = ["reject", "unknown", "lost", "normal", "blocked", "long-input"]
    parser.add_argument("--case", choices=cases, action="append")
    for case in parser.parse_args().case or cases:
        with fixture(case) as active:
            if case == "long-input":
                long_input(active)
            elif case in ("normal", "blocked"):
                measure(active)
            else:
                fault_case(active)
