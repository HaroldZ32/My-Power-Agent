"""Hold just the terminal's next director read during a cross-project refresh."""
from contextlib import contextmanager
from select import select
import socket
from socketserver import BaseRequestHandler, ThreadingUnixStreamServer
from threading import Event, Thread


class Relay(BaseRequestHandler):
    def handle(self):
        try:
            self.forward()
        except (ConnectionResetError, BrokenPipeError):
            # The terminal drops its live subscriptions on exit.
            pass

    def forward(self):
        client = self.request
        client.settimeout(12)
        with client.makefile("rb", buffering=0) as source:
            start = source.readline(1024)
        if not start:  # Daemon liveness probe.
            return
        gate = self.server
        if start.startswith(b"POST /api/v1/director ") and gate.armed.is_set():
            gate.armed.clear()
            gate.blocked.set()
            if not gate.release.wait(12):
                return
        # Pass through all traffic, including the original view event stream.
        with socket.socket(socket.AF_UNIX) as service:
            service.settimeout(12)
            service.connect(gate.target)
            service.sendall(start)
            peers = {client: service, service: client}
            while not gate.stopped.is_set():
                ready, _, _ = select(list(peers), [], [], .2)
                for sender in ready:
                    data = sender.recv(65536)
                    if not data:
                        return
                    peers[sender].sendall(data)


@contextmanager
def refresh_gate(lab):
    # Only the tmux pane uses this socket. The other client writes directly
    # to its own fixture daemon, so it cannot encounter the barrier.
    path = lab.home / "dialog.sock"
    with ThreadingUnixStreamServer(str(path), Relay) as gate:
        gate.target = str(lab.home / "state/admin.sock")
        gate.armed, gate.blocked, gate.release, gate.stopped = (Event() for _ in range(4))
        thread = Thread(target=gate.serve_forever, args=(.05,))
        thread.start()
        try:
            yield gate
        finally:
            gate.stopped.set()
            gate.release.set()
            gate.shutdown()
            thread.join()
