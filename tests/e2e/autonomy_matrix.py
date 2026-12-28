"""Run one M72–M78 scenario and preserve its evidence in a fresh directory.

Child stdout may contain a single 'AUTONOMY ' line followed by a metrics
object. Raw process output, arguments, model data and logins are never copied
into the report. A successful scenario is only part of the acceptance record.
"""
import argparse
import json
from pathlib import Path
import subprocess
import time


ROOT = Path(__file__).resolve().parents[2]
BASELINE = "9eea83d6adfa1e5710e3ef0aaa9cf7c97a3742a2"
CASES = tuple(f"V{i:02}" for i in range(1, 29))
COUNTS = ("user_actions", "model_requests", "dispatches", "approvals",
          "roots", "runs", "notifications")
# Host measurements can be summed over COUNTS. Do not manufacture zeroes
# for staffing-only observations that these harnesses did not collect.
OBSERVATIONS = COUNTS + ("denials", "reviewed_joins", "declined_needs", "mandates")
OWNERS = ((3, "fix/dispatch-replay"), (6, "feature/manager-routing"),
          (8, "feature/chat-without-quotas"), (12, "feature/order-dispatch"),
          (15, "feature/team-meetings"), (19, "feature/order-notifications"),
          (22, "feature/agent-liveness"), (24, "feature/home-exit-language"),
          (28, "feature/autonomous-team-integration"))


def metrics(data):
    """Keep unknown counts separate from observed zero, reject arbitrary data."""
    if not isinstance(data, dict) or data.keys() - {*OBSERVATIONS, "intervals"}:
        raise ValueError("unsupported evidence fields")
    result = {k: data.get(k) for k in OBSERVATIONS}
    for key, value in result.items():
        if value is not None and (type(value) is not int or value < 0):
            raise ValueError("invalid counter " + key)
    intervals = data.get("intervals")
    if intervals is not None and (not isinstance(intervals, list) or any(
            not isinstance(pair, list) or len(pair) != 2 or
            any(type(v) is not int for v in pair) or not 0 <= pair[0] < pair[1]
            for pair in intervals)):
        raise ValueError("expected [start_ns, end_ns] intervals")
    return dict(result, intervals=intervals)


def revision():
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()
    return dict(candidate=git("rev-parse", "HEAD"), dirty=bool(git("status", "--porcelain")))


def run(args):
    folder = args.report
    folder.mkdir(mode=0o700, parents=True)
    owner = next(name for stop, name in OWNERS if int(args.case[1:]) <= stop)
    record = dict(case=args.case, owner=owner, baseline=BASELINE, **revision(),
                  kind=args.kind, input=args.input, preconditions=args.preconditions,
                  expected=args.expected, actual=None, uncovered=args.uncovered,
                  evidence=args.evidence, metrics=metrics({}), acceptance="pending")

    def save(name):
        with (folder / name).open("x", encoding="utf-8") as output:
            json.dump(record, output, ensure_ascii=False, indent=2)
            output.write("\n")

    save("started.json")
    start = time.monotonic()
    status = 1
    invalid = seen = False
    try:
        with subprocess.Popen(args.command, cwd=ROOT, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, text=True, errors="replace") as child:
            for line in child.stdout:
                if not line.startswith("AUTONOMY "):
                    print(line, end="", flush=True)
                    continue
                try:
                    if seen:
                        raise ValueError("duplicate evidence line")
                    seen = True
                    record["metrics"] = metrics(json.loads(line.removeprefix("AUTONOMY ")))
                except ValueError:
                    invalid = True
            status = child.wait()
        if invalid:
            record["actual"] = "invalid_metrics"
        else:
            record["actual"] = "script_passed" if status == 0 else "script_failed"
    finally:
        record["seconds"] = round(time.monotonic() - start, 3)
        record["exit_code"] = status
        if record["actual"] is None:
            record["actual"] = "interrupted"
        if invalid or status:
            record["acceptance"] = "failed"
        save(args.case + ".json")
    return status or int(invalid)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True, choices=CASES)
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--kind", required=True, choices=("baseline", "rust", "offline", "loopback", "live"))
    for field in ("input", "preconditions", "expected", "evidence", "uncovered"):
        parser.add_argument("--" + field, help="Reviewed, non-sensitive description or evidence path")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    if args.command[:1] != ["--"] or len(args.command) < 2:
        parser.error("supply -- followed by a scenario command")
    args.command = args.command[1:]
    return run(args)


if __name__ == "__main__":
    raise SystemExit(main())
