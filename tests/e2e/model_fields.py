"""Exercise the memory picker against read-only loopback catalogs in a real terminal."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import tempfile
import threading
import time

from roadmap_lab import Lab, Local
from terminal_lab import Terminal


class Catalog(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.requests.append(self.path)
        models = [dict(id="Alpha"), dict(id="Beta"), dict(id="Beta")]
        raw = json.dumps(dict(data=models)).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        self.server.requests.append("inference")
        self.send_error(400)


def exercise(lab, lang, server):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    targets = ["llm", "embedding", "rerank"]
    with lab.serve():
        conn = Local(str(lab.home / "state/admin.sock"))
        url = f"http://127.0.0.1:{server.server_port}"
        draft = {k: dict(base_url=f"{url}/{k}/v1", enabled=False, model="") for k in targets}
        conn.request("PUT", "/api/v1/config", json.dumps(draft), {"Content-Type": "application/json"})
        response = conn.getresponse()
        assert response.status == 200, response.read()[:250]
        conn.close()
        ready = "模型设置" if lang == "zh" else "Model Config"
        with Terminal(lab).open(lang, 32, 12, args=["memory"], ready=ready) as tty:
            tty.keys("a")
            for target, offset in zip(targets, (8, 9, 8)):
                tty.keys(*(["Down"] * offset), "Enter")
                tty.wait("自动发现已关闭" if lang == "zh" else "Auto discovery off")
                assert f"/{target}/v1/models" not in server.requests
                tty.keys("d")
                tty.wait("Alpha")
                tty.keys("Escape")
                tty.wait(ready)
                tty.keys("Enter")
                tty.wait("Alpha")
                tty.paste("bEt")
                tty.wait("1/2")
                tty.keys("Enter")
                tty.wait("Beta")
            assert all(not lab.request("config")["config"][k]["model"] for k in targets)
            tty.keys("s")
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                saved = lab.request("config")["config"]
                if all(saved[k]["model"] == "Beta" and not saved[k]["enabled"] for k in targets):
                    break
                time.sleep(.05)
            else:
                raise AssertionError(tty.run("capture-pane", "-p"))
        assert server.requests == [f"/{k}/v1/models" for k in targets], server.requests
    with lab.serve(), Terminal(lab).open(lang, 32, 12, args=["memory"], ready=ready) as tty:
        for offset in [8, 9, 8]:
            tty.keys(*(["Down"] * offset))
            tty.wait("Beta")
        assert all(lab.request("config")["config"][k]["model"] == "Beta" for k in targets)
    print(lang, "32x12 three disabled drafts, cancel, paste, save, restart, zero inference")


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), Catalog) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            for lang in ("en", "zh"):
                server.requests = []
                with tempfile.TemporaryDirectory(prefix="fields-") as home:
                    exercise(Lab(Path(home)), lang, server)
        finally:
            server.shutdown()
            thread.join(5)
