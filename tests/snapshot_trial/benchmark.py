"""Compare two trial stores using only generated data in fresh temporary directories."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import argparse
import json
import os
from pathlib import Path
import platform
import random
import shutil
import statistics
import subprocess
import tempfile
import threading
import time

from backends import BareGit, Files
from snapshots import Store, scan, tree


def usage(root):
    """Logical file bytes and allocated bytes (including directories)."""
    logical = 0
    allocated = root.stat().st_blocks * 512
    for parent, dirs, names in os.walk(root):
        files = set(names)
        for name in dirs + names:
            stat = os.lstat(os.path.join(parent, name))
            if name in files:
                logical += stat.st_size
            allocated += stat.st_blocks * 512
    return logical, allocated


@contextmanager
def sampler(root, samples):
    stop = threading.Event()

    def watch():
        while not stop.wait(0.01):
            result = subprocess.run(
                ["du", "-s", "-B1", str(root)], capture_output=True, timeout=30,
            )
            # A concurrent rename of a private staging directory can race du.
            if not result.returncode:
                samples.append(int(result.stdout.split()[0]))

    with ThreadPoolExecutor(1) as pool:
        future = pool.submit(watch)
        try:
            yield
        finally:
            stop.set()
            future.result()


def measure(root, phases, phase, fn, sampling):
    logical, initial = usage(root)
    peaks = [initial]
    if sampling:
        with sampler(root, peaks):
            result = fn()
        _, after = usage(root)
        phases[phase] = {"peak_bytes": max(*peaks, after), "samples": len(peaks) - 1}
    else:
        start = time.perf_counter_ns()
        result = fn()
        duration = time.perf_counter_ns() - start
        final, after = usage(root)
        phases[phase] = {
            "ms": round(duration / 1_000_000, 1), "new_bytes": final - logical,
            "disk_delta": after - initial, "disk_bytes": after,
        }
    return result


def fixture(source, count, binary_size):
    source.mkdir()
    rng = random.Random(17)
    for i in range(count):
        path = source / f"src/{i // 100:03}/{i:05}.txt"
        if i % 100 == 0:
            path.parent.mkdir(parents=True)
        path.write_text(f"{i} " + rng.randbytes(64).hex() + "\n")
    (source / "binary").write_bytes(random.Random(71).randbytes(binary_size))
    (source / "tool").write_bytes(b"#!/bin/sh\nexit 0\n")
    (source / "tool").chmod(0o755)
    (source / "empty").mkdir()
    (source / "src/link").symlink_to("../tool")


def exercise(parent, backend, small, sampling):
    phases = {}
    count, length = (300, 256 * 1024) if small else (10_000, 8 * 1024 * 1024)
    with tempfile.TemporaryDirectory(prefix="snapshot-trial-", dir=parent) as tmp:
        source, work = Path(tmp) / "input", Path(tmp) / "work"
        fixture(source, count, length)
        work.mkdir()

        def run(phase, fn):
            return measure(work, phases, phase, fn, sampling)

        def initialize():
            store = Store(work / "private", "fixture", backend)
            return store, store.capture(source)

        store, base = run("initial", initialize)
        assert tree(*scan(source))[0] == base.root
        changes = []
        for i in (0, count // 2, count - 1):
            rel = f"src/{i // 100:03}/{i:05}.txt"
            (source / rel).write_text(f"three edits {i}\n")
            changes.append(rel)
        edits = run("three_edits", lambda: store.capture(source))
        assert store.diff(base, edits) == changes
        if not sampling:
            assert phases["three_edits"]["new_bytes"] < length
        replicas = [work / f"clone-{i}" for i in range(4)]

        def parallel():
            with ThreadPoolExecutor(4) as pool:
                list(pool.map(lambda dest: store.restore(edits, dest), replicas))

        run("four_restores", parallel)
        for replica in replicas:
            assert tree(*scan(replica))[0] == edits.root
            assert not (replica / "binary").samefile(source / "binary")
            shutil.rmtree(replica)
        with (source / "binary").open("r+b") as stream:
            stream.seek(length // 2)
            stream.write(random.Random(72).randbytes(4096))
        patch = run("binary_patch", lambda: store.capture(source))
        assert store.diff(edits, patch) == ["binary"]
        (source / "binary").write_bytes(random.Random(73).randbytes(length))
        final = run("binary_rewrite", lambda: store.capture(source))
        assert store.diff(patch, final) == ["binary"]
        assert tree(*scan(source))[0] == final.root
        saved = [base, final]
        preview = store.preview(saved, final.created_ms + 1)
        assert preview.remove == {edits.id, patch.id}
        run("collection", lambda: store.collect(preview, saved))
        for ref in saved:
            out = work / ref.id
            store.restore(ref, out)
            assert tree(*scan(out))[0] == ref.root
            shutil.rmtree(out)
        return phases, [ref.root for ref in (base, edits, patch, final)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, choices=range(1, 10), default=3)
    parser.add_argument("--small", action="store_true", help="quick 300-file smoke test")
    parser.add_argument("--scratch", type=Path, default=Path("target"),
                        help="parent of the disposable fixture directories")
    args = parser.parse_args()
    args.scratch.mkdir(mode=0o700, parents=True, exist_ok=True)
    results = {
        "python": platform.python_version(), "platform": platform.system(),
        "git": subprocess.check_output(["git", "--version"], text=True).strip(),
        "block_size": os.statvfs(args.scratch).f_frsize,
        "files": 300 if args.small else 10000,
        "binary_bytes": 256 * 1024 if args.small else 8 * 1024 * 1024,
        "rounds": args.rounds,
    }
    variants = (BareGit, Files)
    records = {variant.__name__: [] for variant in variants}
    # Reverse the order on alternate passes. Keep disk sampling out of timings.
    for i in range(args.rounds + 1):
        for variant in variants if i % 2 == 0 else reversed(variants):
            phases, digests = exercise(args.scratch, variant, args.small, i == args.rounds)
            assert digests == results.setdefault("roots", digests)
            records[variant.__name__].append(phases)
    for name, passes in records.items():
        samples = passes.pop()
        results[name] = {
            phase: {
                **{metric: statistics.median(p[phase][metric] for p in passes)
                   for metric in passes[0][phase]},
                **samples[phase],
            } for phase in samples
        }
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("This check requires Python assertions")
    main()
