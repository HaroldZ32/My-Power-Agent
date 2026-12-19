"""Exercise offline backups on disposable state. Requires Unix file limits."""

import argparse
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import resource
import signal
import subprocess
import tempfile
import time


def limit_output():
    signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
    resource.setrlimit(resource.RLIMIT_FSIZE, (2 << 20, 2 << 20))


def exercise(home, bins):
    data = home / "data"
    env = {
        "PATH": os.environ["PATH"], "HOME": str(home), "MPA_HOST_MODE": "off",
        "AGENT_CHANNEL_STATE_DIR": str(home / "state"),
        "MPA_DATA_DIR": str(data), "AGENT_MEMORY_DIR": str(data / "memory"),
    }
    doctor = [bins / "mpa", "doctor"]

    def run(*args, **options):
        return subprocess.run(
            [*doctor, *args], cwd=home, env=env, capture_output=True,
            stdin=subprocess.DEVNULL, timeout=60, **options,
        )

    def report(*args):
        return json.loads(run(*args, check=True).stdout)

    daemon = subprocess.Popen(
        [bins / "agent-channel", "serve"], env=env, cwd=home, stderr=subprocess.PIPE,
    )
    try:
        assert b"Listening on" in daemon.stderr.readline()
        paused = report("--pause")
        assert daemon.wait(timeout=20) == 0 and paused["maintenance"]["phase"] == "paused"
    finally:
        if daemon.poll() is None:
            daemon.kill()
            daemon.wait(5)

    workspace = data / "workspaces" / "manual" / "agents" / "802"
    workspace.mkdir(parents=True)
    retained = data / "snapshots" / "runs" / ("a" * 32) / ("c" * 32)
    retained.mkdir(parents=True)
    (retained / "change").write_text("local only")
    binary = workspace / "00-binary"
    binary.write_bytes(bytes(range(256)) * 32768)
    for i in range(10000):
        (workspace / f"sample{i:05d}").write_text(f"test line {i}\n")
    for i in range(257):
        (workspace / f"sample{i:05d}").write_text(f"change {i}\n")

    # Bound output size without filling the machine's disk.
    dest = home / "quota"
    limited = run("--backup", dest, preexec_fn=limit_output)
    assert limited.returncode and not dest.exists() and not list(home.glob(".mpa-backup-*"))

    def interrupt(kill):
        target = home / ("killed" if kill else "mutation")
        worker = subprocess.Popen(
            [*doctor, "--backup", target], cwd=home, env=env,
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
        )
        try:
            end = time.monotonic() + 20
            while True:
                stages = list(home.glob(".mpa-backup-*/payload"))
                if stages and stages[0].stat().st_size > 3000000:
                    break
                assert time.monotonic() < end and worker.poll() is None
                time.sleep(.001)
            if kill:
                worker.kill()
            else:
                # Change a region already streamed to the payload.
                with binary.open("r+b") as stream:
                    stream.write(b"edited")
            _, err = worker.communicate(timeout=60)
            assert worker.returncode and not target.exists()
            if kill:
                assert run("--verify-backup", stages[0].parent).returncode
                stages[0].parent.rename(home / "interrupted")
            else:
                assert b"backup_source_changed" in err
                assert not list(home.glob(".mpa-backup-*"))
        finally:
            if worker.poll() is None:
                worker.kill()
                worker.wait(5)

    interrupt(True)
    interrupt(False)
    assert report("--storage") == paused
    target = home / "complete"
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        started = time.monotonic()
        results = list(pool.map(lambda _: run("--backup", target), range(8)))
        elapsed = time.monotonic() - started
    assert sum(p.returncode == 0 for p in results) == 1
    backup = next(json.loads(p.stdout) for p in results if not p.returncode)
    started = time.monotonic()
    assert backup == report("--verify-backup", target, "--digest", backup["sha256"])
    verified = time.monotonic() - started
    entries = json.loads((target / "manifest.json").read_bytes())["entries"]
    record = next(e for e in entries if e["path"].endswith("/00-binary"))
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    assert record["node"]["sha256"] == digest
    assert sum("/sample" in e["path"] for e in entries) == 10000
    assert sum(e["path"].endswith("/change") for e in entries) == 1
    assert report("--storage") == paused
    assert report("--resume", paused["maintenance"]["id"])["writable"]
    return {
        "entries": len(entries), "payload_bytes": backup["bytes"],
        "package_bytes": sum(p.stat().st_size for p in target.iterdir()),
        "concurrent_backup_ms": round(elapsed * 1000),
        "verify_ms": round(verified * 1000), "binary_sha256": digest,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=Path("target/release"))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mpa-bk-") as tmp:
        print(json.dumps(exercise(Path(tmp), args.bin_dir.resolve()), indent=2))
