"""Hold the terminal's next review board read while other clients keep writing."""
from contextlib import contextmanager
from json import loads
from select import select
import socket
from socketserver import BaseRequestHandler, ThreadingUnixStreamServer
from threading import Event, Thread

from home_receipts import read_request


class Connection(BaseRequestHandler):
    def handle(self):
        gate, client = self.server, self.request
        client.settimeout(12)
        try:
            head, body, _ = read_request(client)
            if head.startswith(gate.board) and loads(body).get("action") == "list":
                gate.reads += 1
                if gate.armed.is_set():
                    gate.armed.clear()
                    gate.blocked.set()
                    if not gate.release.wait(8):
                        return
            with socket.socket(socket.AF_UNIX) as service:
                service.settimeout(12)
                service.connect(gate.target)
                service.sendall(head + b"\r\n\r\n" + body)
                peers = {client: service, service: client}
                while not gate.stopped.is_set():
                    for reader in select(list(peers), [], [], .2)[0]:
                        data = reader.recv(65536)
                        if not data:
                            return
                        peers[reader].sendall(data)
        except (EOFError, BrokenPipeError, ConnectionResetError):
            # Daemon probes and subscriptions can close without a reply.
            pass


@contextmanager
def handoff_gate(lab, project):
    with ThreadingUnixStreamServer(str(lab.home / "handoff.sock"), Connection) as gate:
        gate.board = f"POST /api/v1/projects/{project}/work ".encode()
        gate.target = str(lab.home / "state/admin.sock")
        gate.reads = 0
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
