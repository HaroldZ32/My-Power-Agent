"""Exercise the saved-model CLI and old/new TUIs without using an operator account."""
import argparse
import json
import os
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import subprocess
import tempfile
import threading
import time


class Samples(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, body))
        out = json.dumps({"results": [{"index": 1, "relevance_score": 0.1},
                                      {"index": 0, "relevance_score": 1}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)


def check(root, server, client, mode, samples, current):
    state = root / "state"
    state.mkdir(mode=0o700)
    env = dict(HOME=str(root), PATH=os.environ["PATH"], MPA_HOST_MODE="off",
               AGENT_CHANNEL_STATE_DIR=str(state), AGENT_MEMORY_DIR=str(root / "memory"),
               MPA_DATA_DIR=str(root / "data"))
    cfg = state / "memory-config.json"
    cfg.write_text(json.dumps({"rerank": {
        "base_url": f"http://127.0.0.1:{samples.server_port}/v1",
        "enabled": True, "model": "fixture/score",
    }}))
    cfg.chmod(0o600)
    saved = cfg.read_bytes()
    samples.calls.clear()
    args = [mode] if mode == "serve" else [mode, "--listen", "127.0.0.1:0"]
    with subprocess.Popen([server / "agent-channel", *args], cwd=root, env=env,
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as daemon:
        try:
            deadline = time.monotonic() + 10
            while not (state / "admin.sock").is_socket():
                if daemon.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("fixture did not start")
                time.sleep(0.01)
            def run(*cmd):
                return subprocess.check_output(cmd, cwd=root, env=env,
                                               stdin=subprocess.DEVNULL, timeout=15)

            report = json.loads(run(client / "agent-memory-tui", "--check"))
            assert report["config"]["rerank"]["model"] == "fixture/score"
            caps = report["config"].get("capabilities", [])
            assert ("model_discovery" in caps) == (current == client == server)
            assert not samples.calls
            if mode == "serve":
                output = run(client / "mpa", "memory", "test")
                assert b"fixture/score" in output
                assert len(samples.calls) == 1
                route, body = samples.calls[0]
                assert route == "/v1/rerank" and body["documents"] == ["apple", "train"]
            assert saved == cfg.read_bytes()
        finally:
            daemon.terminate()
            daemon.wait(10)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--legacy-bin-dir", required=True, type=Path)
    parser.add_argument("--bin-dir", default=Path("target/release"), type=Path)
    args = parser.parse_args()
    old, new = args.legacy_bin_dir.resolve(), args.bin_dir.resolve()
    with ThreadingHTTPServer(("127.0.0.1", 0), Samples) as samples:
        samples.calls = []
        thread = threading.Thread(target=samples.serve_forever, daemon=True)
        thread.start()
        try:
            for mode in ("serve", "admin-serve"):
                for server, client in [(new, old), (old, new), (new, new)]:
                    with tempfile.TemporaryDirectory() as root:
                        check(Path(root), server, client, mode, samples, new)
                        print(mode, "server", "new" if server == new else "v0.2.0",
                              "client", "new" if client == new else "v0.2.0", "passed")
        finally:
            samples.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
