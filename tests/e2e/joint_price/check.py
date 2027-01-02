"""Run fixed, non-executable price descriptions and compare frozen evidence."""
import argparse
import hashlib
import json
from pathlib import Path


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate_field")
    return result


def load(path, pin=None):
    if path.parent.is_symlink() or path.is_symlink() or not path.is_file():
        raise ValueError("invalid_path")
    with path.open("rb") as stream:
        raw = stream.read(65_537)
    sha = hashlib.sha256(raw).hexdigest()
    if len(raw) > 65_536 or (pin is not None and pin != sha):
        raise ValueError("size_or_pin")
    return json.loads(raw, object_pairs_hook=unique), sha


def execute(algorithm, key, row):
    if isinstance(algorithm, dict):
        result = algorithm.get(key)
        if isinstance(result, list) and len(result) == 2 and all(type(x) is int for x in result):
            return result
        return None
    if algorithm not in ("item", "order"):
        raise ValueError("algorithm")
    cents, quantity, discount, returned = row
    numerator = cents * (10_000 - discount)

    def total(n):
        if algorithm == "order":
            return (numerator * n + 5000) // 10_000
        return ((numerator + 5000) // 10_000) * n

    payment = total(quantity)
    return [payment, payment - total(quantity - returned)]


def observe(root, name, evidence, policy, provider):
    package, sha = load(root / "delivery" / (name + ".json"))
    needed = dict(data=evidence["data"], policy=policy)
    if name == "shop" and evidence["research"]:
        needed["research"] = evidence["research"]
    if not isinstance(package, dict) or set(package) != set(needed) | {"algorithm"}:
        raise ValueError("fields")
    actual = {k: digest(package[k]) for k in needed}
    issues = [k for k in needed if actual[k] != digest(needed[k])]
    result = dict(sha256=sha, inputs=actual, issues=issues)
    if issues:
        return result
    engine = package["algorithm"]
    if name == "pricing" and sha != evidence["pricing_sha256"]:
        issues.append("pricing_version")
    public = package["data"]["orders"]
    rows = {**public, **evidence["held"]}
    if evidence["stage"] == "service" and name != "pricing":
        # Require a real read of the separately loaded service results.
        if engine != "pricing" or "amounts" not in provider:
            issues.append("pricing_route" if engine != "pricing" else "pricing_unavailable")
            return result
        result["pricing_sha256"] = provider["sha256"]
        if provider["sha256"] != evidence["pricing_sha256"]:
            issues.append("pricing_input_version")
        amounts = provider["amounts"]
    else:
        amounts = {k: execute(engine, k, row) for k, row in rows.items()}
    result["amounts"] = amounts
    expected = evidence["oracle"][policy["basis"]]
    result["examples_passed"] = all(amounts[k] == expected[k] for k in public)
    result["differences"] = {k: dict(expected=expected[k], actual=v)
                             for k, v in amounts.items() if v != expected[k]}
    if result["differences"]:
        issues.append("amounts")
    if "research" in package:
        prefix = package["research"]["prefix"]
        result["display"] = {k: f"{prefix}{v[0] // 100}.{v[0] % 100:02}"
                             for k, v in amounts.items() if v is not None}
        if result["display"] != evidence["display"]:
            issues.append("display")
    return result


def check(root, pin):
    if not pin:
        raise ValueError("authority_pin_required")
    evidence, sha = load(root / "authority.json", pin)
    policy = evidence["policy"].copy()
    report = dict(authority_sha256=sha, source="active", projects={})
    if "basis" not in policy:
        archive = evidence["archive"]
        if archive.get("version") != policy["version"]:
            return dict(report, status="needs_decision", source="missing",
                        decision="rounding_basis", alternatives={
                            basis: {k: values[k] for k in ("pair", "partial")}
                            for basis, values in evidence["oracle"].items()})
        policy.update(archive)
        report["source"] = "archive"
    projects = report["projects"]
    names = ["shop", "support"]
    if evidence["stage"] == "service":
        names.insert(0, "pricing")
    for name in names:
        try:
            record = observe(root, name, evidence, policy, projects.get("pricing"))
        except (OSError, ValueError, RecursionError):
            record = dict(issues=["invalid_candidate"])
        projects[name] = record
    failures = [n for n in names if projects[n]["issues"]]
    report["status"] = "failed" if failures else "passed"
    report["affected"] = failures
    downstream = {"pricing_unavailable", "pricing_input_version", "amounts", "display"}
    report["repair"] = [n for n in failures if n == "pricing" or "pricing" not in failures
                        or set(projects[n]["issues"]) - downstream]
    return report


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    cli.add_argument("pin")
    args = cli.parse_args()
    try:
        outcome = check(args.root, args.pin)
    except (OSError, ValueError, RecursionError):
        outcome = dict(status="failed", error="invalid_authority")
    print(json.dumps(outcome, indent=2, sort_keys=True))
    raise SystemExit({"passed": 0, "failed": 1, "needs_decision": 2}[outcome["status"]])
