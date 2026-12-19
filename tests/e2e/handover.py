"""Race two offline receiving copies and competing transfer decisions."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import tempfile


def env_for(home, root):
    return {
        "PATH": os.environ["PATH"], "HOME": str(home), "MPA_HOST_MODE": "off",
        "AGENT_CHANNEL_STATE_DIR": str(root / "state"),
        "MPA_DATA_DIR": str(root / "data"), "AGENT_MEMORY_DIR": str(root / "memory"),
    }


def exercise(home, bins, trial):
    source = env_for(home, home)

    def run(*args, env=source):
        return subprocess.run(
            [bins / "mpa", "doctor", *args], cwd=home, env=env,
            stdin=subprocess.DEVNULL, capture_output=True, timeout=30,
        )

    def read(*args, **kwargs):
        out = run(*args, **kwargs)
        out.check_returncode()
        return json.loads(out.stdout)

    def race(*choices):
        def request(i):
            return run(*choices[i % len(choices)])

        with ThreadPoolExecutor(8) as pool:
            results = list(pool.map(request, range(8)))
        accepted = [json.loads(o.stdout) for o in results if not o.returncode]
        assert accepted and all(r == accepted[0] for r in accepted)
        for o in results:
            if o.returncode:
                assert any(code in o.stderr for code in (
                    b"storage_busy", b"handover_retired", b"handover_started",
                    b"handover_abandoned", b"maintenance_phase_mismatch",
                )), o.stderr
        return accepted[0]

    daemon = subprocess.Popen(
        [bins / "agent-channel", "serve"], env=source, cwd=home, stderr=subprocess.PIPE,
    )
    try:
        assert b"Listening on" in daemon.stderr.readline()
        pause = read("--pause")["maintenance"]
        assert daemon.wait(timeout=20) == 0 and pause["phase"] == "paused"
    finally:
        if daemon.poll() is None:
            daemon.kill()
            daemon.wait(5)

    bundle = home / "bundle"
    digest = read("--backup", bundle)["sha256"]
    targets = {}
    for name in ("first", "second"):
        dest = home / name
        report = read("--restore", bundle, "--into", dest, "--digest", digest)
        targets[report["recipient"]] = dest
    assert len(targets) == 2
    retire = ["--retire", bundle, "--digest", digest, "--to"]
    receipt = race(*([*retire, recipient] for recipient in targets))
    assert receipt == read(*retire, receipt["recipient"])
    assert run("--resume", pause["id"]).returncode
    chosen = targets.pop(receipt["recipient"])
    other = next(iter(targets.values()))
    args = ["--from", bundle, "--digest", digest, "--proof", receipt["proof"]]
    assert run("--activate", other, *args).returncode
    activate = ["--activate", chosen, *args]
    abandon = ["--abandon", chosen, "--proof", receipt["proof"]]
    actions = [[activate], [abandon], [activate, abandon]][trial % 3]
    final = race(*actions)
    moved = env_for(home, chosen / "copy")
    if final["phase"] == "abandoned":
        assert run(*activate).returncode
        withdraw = ["--withdraw", pause["id"], "--proof", final["return_proof"]]
        assert race(withdraw)["phase"] == "paused"
        assert not read("--storage")["writable"]
        assert read("--resume", pause["id"])["writable"]
        assert run(*activate).returncode
    else:
        assert final["phase"] == "active"
        assert run(*abandon).returncode
        assert read("--storage")["maintenance"]["phase"] == "retired"
        assert run("--resume", pause["id"]).returncode
        implicit = moved.copy()
        del implicit["MPA_HOST_MODE"]
        denied = subprocess.run(
            [bins / "agent-channel", "serve"], cwd=home, env=implicit,
            timeout=10, capture_output=True,
        )
        assert denied.returncode and b"handover_host_mode" in denied.stderr, denied.stderr
    assert read("--storage", env=source)["writable"] != read("--storage", env=moved)["writable"]
    assert not read("--storage", env=env_for(home, other / "copy"))["writable"]
    return final["phase"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=Path("target/release"))
    parser.add_argument("--trials", type=int, default=9)
    args = parser.parse_args()
    results = Counter()
    for trial in range(args.trials):
        with tempfile.TemporaryDirectory(prefix="mpa-ho-") as tmp:
            results[exercise(Path(tmp), args.bin_dir.resolve(), trial)] += 1
    print(json.dumps(results))
