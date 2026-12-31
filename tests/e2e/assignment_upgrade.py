"""Check a previous writer (60, 61 or 62) against a real writer-63 mailbox.

Run from the repository root with the path of the previous agent-channel.
The test never opens a configured user mailbox or starts a host.
"""
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile


def verify(previous, current):
    with tempfile.TemporaryDirectory(prefix="mpa-upgrade-") as temp:
        root = Path(temp)
        state, memory, data = [root / name for name in ("state", "memory", "data")]
        for directory in [state, memory, data]:
            directory.mkdir(mode=0o700)
        db = state / "mailbox.sqlite3"
        with sqlite3.connect(db) as conn:
            conn.executescript(Path("tests/fixtures/m16-mailbox.sql").read_text())
            hub = data / "workspaces/app/hub.git"
            subprocess.run(["git", "init", "--bare", "-q", hub], check=True)
            conn.execute("UPDATE projects SET hub_git_path=?", (str(hub),))
        conn.close()

        def run(binary, mode):
            return subprocess.run(
                [binary, "--state-dir", state, mode],
                env=dict(PATH=os.environ["PATH"], HOME=temp, MPA_DATA_DIR=str(data),
                         AGENT_MEMORY_DIR=str(memory), MPA_HOST_MODE="off"),
                timeout=5, capture_output=True, text=True,
            )

        for binary, writer in [(previous, None), (current, 63)]:
            result = run(binary, "storage-migrate")
            assert result.returncode == 0, result.stderr
            report = json.loads(result.stdout)
            actual = report["databases"][0]["min_writer"]
            if writer is None:
                assert actual in (60, 61, 62), actual
                prior = actual
            else:
                assert actual == writer, actual
            print("migrated to", actual)

        def snapshot():
            return {file.name: hashlib.sha256(file.read_bytes()).hexdigest()
                    for file in state.glob("mailbox.sqlite3*")}

        before = snapshot()
        check = run(previous, "storage-check")
        assert check.returncode == 0, check.stderr
        assert json.loads(check.stdout)["writable"] is False
        assert before == snapshot()
        for mode in ["storage-migrate", "serve"]:
            refused = run(previous, mode)
            assert refused.returncode != 0 and "unsupported_storage_format" in refused.stderr, refused.stderr
            assert before == snapshot(), mode
            print(mode, f"refused by writer {prior} with unchanged mailbox")
        assert run(current, "storage-check").returncode == 0


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(), Path("target/release/agent-channel").resolve())
