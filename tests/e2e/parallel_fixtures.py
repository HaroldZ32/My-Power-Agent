"""Bounded, process-isolated runner for team_matrix.sh's loopback scenarios."""
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from time import monotonic


def read_queue(data):
    fields = iter(data.split(b"\0"))
    for count in fields:
        if not count:
            break
        yield [os.fsdecode(next(fields)) for _ in range(int(count))]


def run(args, log):
    name, *params = args
    env = os.environ.copy()
    effort = name == "real_subagent_effort"
    if effort:
        env["MPA_TEST_HOST"], = params
        cmd = ["cargo", "test", "--locked", "--release", "--test", "host_effort",
               "--", "--ignored", "--exact", name, "--nocapture"]
    else:
        cmd = [sys.executable, "-B", f"tests/e2e/{name}.py", *params]
    start = monotonic()
    with log.open("wb") as output:
        status = subprocess.run(cmd, env=env, stdin=subprocess.DEVNULL,
                                stdout=output, stderr=subprocess.STDOUT).returncode
    if not status and effort:
        # libtest also succeeds when the filter did not match a test.
        with log.open("rb") as output:
            if not any(line.startswith(b"test result: ok. 1 passed;") for line in output):
                status = 1
    return dict(case=args, status=status, seconds=round(monotonic() - start, 2))


def main(suite):
    jobs = int(os.getenv("MPA_E2E_JOBS", min(4, os.cpu_count() or 1)))
    if not 1 <= jobs <= 16:
        raise SystemExit("MPA_E2E_JOBS must be between 1 and 16")
    cases = list(read_queue(sys.stdin.buffer.read()))
    if not cases:
        raise SystemExit("No scenarios selected")
    print(f"{suite}: {len(cases)} isolated checks, up to {jobs} at a time", flush=True)
    start = monotonic()
    results = []
    with tempfile.TemporaryDirectory(prefix="mpa-logs-") as root, ThreadPoolExecutor(jobs) as pool:
        pending = {}
        for index, args in enumerate(cases):
            if args[0] == "--not-run":
                _, reason, name, *params = args
                results.append(dict(case=[name, *params], status=None, not_run=reason))
                print(f"NOT RUN {name} ({reason})", flush=True)
                continue
            log = Path(root) / str(index)
            pending[pool.submit(run, args, log)] = log
        for task in as_completed(pending):
            item = task.result()
            results.append(item)
            print(f"[{len(results)}/{len(cases)}] {'FAIL' if item['status'] else 'PASS'} "
                  f"{' '.join(item['case'])} ({item['seconds']}s)")
            print(pending[task].read_text(errors="replace"), end="", flush=True)
    elapsed = round(monotonic() - start, 2)
    if path := os.getenv("MPA_E2E_REPORT"):
        # Each run has a separate receipt. Never replace first-run evidence.
        with Path(path).open("x") as report:
            json.dump(dict(suite=suite, jobs=jobs, elapsed=elapsed, results=results), report, indent=2)
    failed = [" ".join(i["case"]) for i in results if i["status"]]
    unrun = sum("not_run" in item for item in results)
    if failed or unrun:
        summary = f"{len(failed)}/{len(results)} failed, {unrun} not run"
        raise SystemExit(summary + (": " + ", ".join(failed) if failed else ""))
    print(f"Passed {len(results)} checks ({suite}) in {elapsed}s")


if __name__ == "__main__":
    main(sys.argv[1])
