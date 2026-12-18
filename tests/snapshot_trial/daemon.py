"""Run the trial corpus through an actual daemon with disposable storage."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import random
import shutil
import sqlite3
import subprocess
import tempfile
import time

from benchmark import fixture, measure
from snapshots import scan, tree

EXPECTED = [
    "c1085d8d61ee191ae7c30433662672b08b1c25a189a54f1dd140684937eec7f0",
    "169873aff15709c2abe3c0851decc613ebf9fde9168b7c915c6c7216163e0956",
    "9d84ae1d4ffeb429f7acbdf191478460e314040941510cbcb0c1cd4f4a3da570",
    "cee6bce447931815cf80f7076d3fd9912632afb555c71179618afccaab038e7d",
]


def exercise(root, binaries, small, snapshot_project):
    state, data, source = (root / name for name in ("state", "data", "source"))
    env = {
        # TMPDIR may be inside a developer checkout.
        "GIT_CEILING_DIRECTORIES": str(root),
        "PATH": os.environ["PATH"], "HOME": str(root),
        "AGENT_CHANNEL_STATE_DIR": str(state), "AGENT_MEMORY_DIR": str(root / "memory"),
        "MPA_DATA_DIR": str(data), "MPA_HOST_MODE": "off",
        "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
    }

    @contextmanager
    def serving():
        with subprocess.Popen(
            [binaries / "agent-channel", "serve"], cwd=root, env=env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
        ) as daemon:
            try:
                end = time.monotonic() + 20
                while not (state / "admin.sock").is_socket():
                    if time.monotonic() >= end or daemon.poll() is not None:
                        raise RuntimeError("daemon startup failed")
                    time.sleep(0.02)
                yield
            finally:
                if daemon.poll() is None:
                    daemon.terminate()
                    try:
                        daemon.wait(10)
                    except subprocess.TimeoutExpired:
                        daemon.kill()
                        raise

    def cli(*args):
        return json.loads(subprocess.check_output(
            [binaries / "mpa_project", "--no-auto-launch", "--json", *args],
            cwd=root, env=env, timeout=200, stdin=subprocess.DEVNULL,
        ))

    def snap(action, **args):
        return cli("snapshots", json.dumps(dict(action=action, project="trial", **args)))

    phases = {}
    count, length = (300, 256 * 1024) if small else (10_000, 8 * 1024 * 1024)
    fixture(source, count, length)
    private = data / "snapshots"

    def run(phase, fn):
        return measure(private, phases, phase, fn, False)

    def capture(phase):
        before = snap("preview")
        assert not before["issues"], before["issues"]
        assert before["excluded"] == ([] if snapshot_project else [".git"])
        return run(phase, lambda: snap(
            "capture", request_id=phase, uid=before["uid"], expected_root=before["root"],
        ))

    def check(path, record):
        # Independent Python decoder checks the daemon's restored bytes.
        assert tree(*scan(path))[0] == record["root"]
        assert path.is_relative_to(private / "views")
        shutil.rmtree(path)

    with serving():
        if snapshot_project:
            before = snap("preview_import", location=str(source))
            assert not before["issues"] and not before["excluded"]
            private.mkdir(parents=True, exist_ok=True, mode=0o700)
            request = dict(request_id="initial", location=str(source), digest=before["digest"])
            created = run("initial", lambda: snap("import", **request))
            assert snap("import", **request) == created
            base = created["snapshot"]
            assert base["root"] == before["root"]
            assert not (source / ".git").exists()
        else:
            cli("new", "--name", "trial", "--location", source)
            base = capture("initial")
        changed = []
        for i in (0, count // 2, count - 1):
            rel = f"src/{i // 100:03}/{i:05}.txt"
            (source / rel).write_text(f"three edits {i}\n")
            changed.append(rel)
        edits = capture("three_edits")
        assert phases["three_edits"]["new_bytes"] < length
        assert snap("diff", **{"from": base["id"], "to": edits["id"]})["changes"] == changed

        def restore(i):
            return Path(snap("restore", id=edits["id"], request_id=str(i))["path"])

        with ThreadPoolExecutor(4) as pool:
            outputs = run("restore_four", lambda: list(pool.map(restore, range(4))))
        for path in outputs:
            check(path, edits)

        with (source / "binary").open("r+b") as f:
            f.seek(length // 2)
            f.write(random.Random(72).randbytes(4096))
        patch = capture("patch_binary")
        (source / "binary").write_bytes(random.Random(73).randbytes(length))
        final = capture("replace_binary")
        roots = [s["root"] for s in (base, edits, patch, final)]
        if not small:
            assert roots == EXPECTED, roots
        for record in [edits, patch]:
            snap("release", id=record["id"])
        assert snap("preview_gc")["ids"] == []

    # Age the synthetic records offline, without adding a clock override to the server.
    with closing(sqlite3.connect(state / "mailbox.sqlite3")) as db:
        with db:
            db.execute("UPDATE snapshot_operations SET updated_ms=1")
    with serving():
        plan = snap("preview_gc")
        assert sorted(plan["ids"]) == sorted([edits["id"], patch["id"]])
        run("collect", lambda: snap("gc", uid=plan["uid"], token=plan["token"]))
        for kept in [base, final]:
            check(Path(snap("restore", id=kept["id"], request_id="kept")["path"]), kept)
    print(json.dumps({"phases": phases, "roots": roots}, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=Path("target/release"))
    parser.add_argument("--small", action="store_true")
    parser.add_argument("--snapshot-project", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa-trial-") as tmp:
        exercise(Path(tmp).resolve(), args.bin_dir.resolve(), args.small, args.snapshot_project)
