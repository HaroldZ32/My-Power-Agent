"""B6. Simulated old, uninstalled, stalled and oversized catalogs. No inference."""
import json
import os
from pathlib import Path
import sys
import tempfile
import time

from roadmap_lab import Lab, Local


STUB = r"""
import json
import os
from pathlib import Path
import sys
import time

folder = Path(__file__).parent
mode = (folder / "mode").read_text()
assert not any(k in os.environ for k in ("AGENT_CHANNEL_TOKEN", "MPA_SESSION_NONCE"))
if sys.argv[1:] == ["--version"]:
    print("codex-cli 0.1.0")
    sys.exit(0)
assert sys.argv[1:] == ["app-server"]
for raw in sys.stdin:
    message = json.loads(raw)
    method = message["method"]
    with (folder / "methods").open("a") as stream:
        stream.write(method + "\n")
    if method == "initialize":
        print(json.dumps(dict(id=1, result={})), flush=True)
    elif method == "initialized":
        continue
    elif method == "model/list":
        if mode == "hang":
            (folder / "pid").write_text(str(os.getpid()))
            time.sleep(90)
        elif mode == "oversize":
            data = [dict(id=f"choice-{n}") for n in range(320)]
            print(json.dumps(dict(id=2, result=dict(data=data))), flush=True)
        else:
            print(json.dumps(dict(id=2, error=dict(code=-32601))), flush=True)
    else:
        raise AssertionError(method)
"""


def query(lab):
    connection = Local(str(lab.root / "state/admin.sock"))
    try:
        connection.connect()
        connection.sock.settimeout(28)
        connection.request("POST", "/api/v1/models", json.dumps(dict(action="discover", harness="codex")),
                           {"Content-Type": "application/json"})
        result = connection.getresponse()
        assert result.status == 200
        return json.loads(result.read())
    finally:
        connection.close()


def exercise(lab):
    stub = lab.home / "codex"
    source = lab.home / "source"
    source.mkdir()
    stub.write_text("#!" + sys.executable + "\n" + STUB)
    stub.chmod(0o700)
    mode = lab.home / "mode"
    mode.write_text("old")
    lab.env.update(MPA_CODEX_BIN=str(stub), MPA_PI_BIN=str(lab.home / "not-installed"),
                   MPA_CODEX_SOURCE_HOME=str(source), MPA_HOST_MODE="off")
    with lab.serve():
        before = lab.api("models", action="list")
        assert lab.api("models", action="discover", harness="pi")["reason"] == "host_not_installed"
        old = query(lab)
        assert old["scope"] == "unsupported" and old["host_version"] == "0.1.0"
        (source / "config.toml").write_text('model = "configured"\nmodel_provider = "unit"\n')
        current = query(lab)
        assert current["scope"] == "current_only"
        assert [v["selection"] for v in current["models"]] == ["configured"]
        mode.write_text("hang")
        start = time.monotonic()
        timeout = query(lab)
        assert timeout["reason"] == "discovery_timeout" and timeout["scope"] == "unavailable"
        assert time.monotonic() - start < 25
        pid = int((lab.home / "pid").read_text())
        end = time.monotonic() + 4
        while True:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            assert time.monotonic() < end, "probe survived timeout"
            time.sleep(.05)
        mode.write_text("oversize")
        result = query(lab)
        assert result["truncated"] and result["scope"] == "partial" and len(result["models"]) == 256
        assert result["models"][0]["selection"] == "configured"
        assert lab.api("models", action="list") == before
        assert (lab.home / "methods").read_text().splitlines() == ["initialize", "initialized", "model/list"] * 4
        print("Stub · missing, unsupported, current only, timeout reaped, refreshed and truncated to 256")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="fallback-") as root:
        exercise(Lab(Path(root)))
