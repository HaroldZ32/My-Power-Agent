"""Compare operation metadata only. Does not launch a scenario, terminal or model."""
import argparse
from collections import defaultdict
import csv
import hashlib
import json
from pathlib import Path

BASELINE = "8043ec699e7129e37070b96ee3a65233f8aa861b2972566fdebba54073867d87"


def manifest():
    with Path(__file__).with_name("m71_actions.tsv").open(encoding="utf-8") as stream:
        rows = list(csv.DictReader(stream, delimiter="\t"))
    expected = {}
    for row in rows:
        op = row["operation"]
        if op in expected or row["path"] not in ("review", "direct", "retired"):
            raise ValueError(f"invalid or duplicate operation {op}")
        expected[op] = (row["path"], set(row["cases"].split(",")), set(row["codes"].split(",")))
    return expected


def compare(expected, report, *, baseline=False):
    cases = {name for _, names, _ in expected.values() for name in names}
    observed, denied, unlisted = set(), set(), set()
    errors = [f"failed {name}" for name in report["failures"]]
    for name in sorted(cases.symmetric_difference(report["cases"])):
        errors.append(f"unexpected or missing case {name}")
    for name, checks in report["cases"].items():
        marks = defaultdict(set)
        for code, tool, selector, check in checks:
            op = tool if not selector else f"{tool}.{selector}"
            marks[op, code].add(check)
        for (op, code), checks in marks.items():
            if "denied_replay" in checks:
                denied.add((name, op))
            if "both" in checks and not {"review", "replay"} <= checks:
                errors.append(f"{name} {op}: incomplete review pair")
                continue
            if not checks.intersection({"both", "direct_replay"}):
                continue
            if op not in expected:
                unlisted.add(op)
                if "direct_replay" in checks:
                    errors.append(f"{name} {op}: unlisted direct receipt")
                continue
            route, assigned, codes = expected[op]
            if code not in codes:
                errors.append(f"{name} {op}: unknown code {code}")
            if not baseline and route == "retired":
                errors.append(f"{name} {op}: retired operation executed")
            if "direct_replay" in checks and (baseline or route != "direct"):
                errors.append(f"{name} {op}: unexpected direct receipt")
            if name not in assigned:
                unlisted.add(f"{name} {op}")
                continue
            needed = "direct_replay" if route == "direct" and not baseline else "both"
            if needed in checks:
                observed.add((name, op, code))

    # Preserve the original case membership and both O31 codes. Never pool a
    # review and an execution from different requests or different scenarios.
    wanted = {(case, op, code) for op, (route, names, codes) in expected.items()
              if baseline or route != "retired" for case in names for code in codes}
    missing = sorted({f"{case} {op} {code}" for case, op, code in wanted - observed})
    if baseline and (unlisted or sorted(report["paired"]) != sorted(expected)):
        errors.append("M71 action set changed")
    covered = {op for _, op, _ in observed}
    return dict(cases=len(report["cases"]), observed_operations=len(covered),
                observed_memberships=len({(case, op) for case, op, _ in observed}),
                denied_replays=len(denied), missing=missing, errors=sorted(errors),
                extra=sorted(unlisted))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--baseline", type=Path, help="M71 approved summary.json")
    p.add_argument("--candidate", type=Path, help="fresh full action matrix summary.json")
    args = p.parse_args()
    if not (args.baseline or args.candidate):
        p.error("specify --baseline or --candidate")
    expected = manifest()
    for label, source in vars(args).items():
        if source is None:
            continue
        raw = source.read_bytes()
        if label == "baseline" and hashlib.sha256(raw).hexdigest() != BASELINE:
            p.error("unexpected M71 summary digest")
        result = compare(expected, json.loads(raw), baseline=label == "baseline")
        print(json.dumps({label: result}, indent=2))
        if result["missing"] or result["errors"]:
            raise SystemExit(1)


if __name__ == "__main__":
    main()
