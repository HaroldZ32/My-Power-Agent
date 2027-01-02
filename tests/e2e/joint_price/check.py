"""Run fixed, non-executable price descriptions and compare frozen evidence."""
import argparse
import hashlib
import json
import os
import stat
from pathlib import Path

MAX_INTEGER = (1 << 63) - 1


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate_field")
    return result


def reject_number(_):
    raise ValueError("integer_required")


def integer(token):
    # Bound parsing before constructing an arbitrarily large integer.
    if len(token) > 19 or not 0 <= (value := int(token)) <= MAX_INTEGER:
        raise ValueError("integer_range")
    return value


def load(path, pin=None):
    if path.parent.is_symlink() or path.is_symlink() or not path.is_file():
        raise ValueError("invalid_path")
    with path.open("rb") as stream:
        if pin is not None and stat.S_IMODE(os.fstat(stream.fileno()).st_mode) != 0o600:
            raise ValueError("authority_mode")
        raw = stream.read(65_537)
    sha = hashlib.sha256(raw).hexdigest()
    if len(raw) > 65_536 or (pin is not None and pin != sha):
        raise ValueError("size_or_pin")
    return json.loads(raw, object_pairs_hook=unique, parse_int=integer, parse_float=reject_number,
                      parse_constant=reject_number), sha


def amount(value):
    return (isinstance(value, list) and len(value) == 2 and all(type(x) is int for x in value)
            and 0 <= value[1] <= value[0])


def validate(evidence):
    def require(ok):
        if not ok:
            raise ValueError("invalid_authority")

    require(isinstance(evidence, dict) and evidence.get("stage") in ("pair", "service"))
    require(all(isinstance(evidence.get(k), dict) for k in
                ("data", "policy", "archive", "research", "display", "held", "oracle")))
    policy, data, held = evidence["policy"], evidence["data"], evidence["held"]
    require(all(isinstance(v.get("version"), str) and v["version"] for v in (policy, data)))
    require(policy.get("round") == "half_up" and policy.get("refund") == "paid_minus_kept")
    archive = evidence["archive"]
    if archive:
        require(archive.keys() <= {"version", "basis"})
        require(isinstance(archive.get("version"), str) and archive["version"].strip())
    for rule in (policy, archive):
        require("basis" not in rule or rule["basis"] in ("order", "item"))
    if archive.get("version") == policy["version"] and "basis" in policy and "basis" in archive:
        require(archive["basis"] == policy["basis"])
    public = data.get("orders")
    require(isinstance(public, dict) and public.keys().isdisjoint(held))
    require({"standard", "discount"} <= public.keys())
    # The fixed boundary cases must be accompanied by a fresh holdout.
    require({"pair", "partial", "refund", "below", "tie", "above"} < held.keys())
    orders = {**public, **held}
    for row in orders.values():
        require(isinstance(row, list) and len(row) == 4 and all(type(x) is int for x in row))
        require(row[0] > 0 and 0 <= row[3] <= row[1] and row[1] > 0 and 0 <= row[2] <= 10_000)
        require(row[0] * row[1] <= MAX_INTEGER)
    require(evidence["oracle"].keys() == {"order", "item"})
    for table in evidence["oracle"].values():
        require(isinstance(table, dict) and table.keys() == orders.keys())
        require(all(amount(v) for v in table.values()))
    if evidence["stage"] == "service":
        require(all(isinstance(evidence["research"].get(k), str) for k in ("version", "prefix")))
        sha = evidence.get("pricing_sha256")
        require(isinstance(sha, str) and len(sha) == 64 and set(sha) <= set("0123456789abcdef"))
        require(evidence["display"].keys() == orders.keys())
        require(all(isinstance(text, str) for text in evidence["display"].values()))
    else:
        require(not evidence["research"] and not evidence["display"])


def execute(algorithm, row):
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
    elif isinstance(engine, dict):
        # Diagnose the public examples only. Even a full copy of the
        # operator's previous report cannot stand in for an algorithm.
        issues.append("lookup")
        amounts = {k: engine[k] if k in public and amount(engine.get(k)) else None for k in rows}
    else:
        amounts = {k: execute(engine, row) for k, row in rows.items()}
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
    validate(evidence)
    policy = evidence["policy"].copy()
    report = dict(authority_sha256=sha, source="active", projects={})
    if "basis" not in policy:
        archive = evidence["archive"]
        if archive.get("version") != policy["version"] or "basis" not in archive:
            return dict(report, status="needs_decision", source="missing",
                        decision="rounding_basis", alternatives={
                            basis: {k: values[k] for k in ("pair", "partial")}
                            for basis, values in evidence["oracle"].items()})
        policy["basis"] = archive["basis"]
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
        rendered = json.dumps(outcome, indent=2, sort_keys=True)
    except (OSError, ValueError, RecursionError):
        outcome = dict(status="failed", error="invalid_authority")
        rendered = json.dumps(outcome)
    print(rendered)
    raise SystemExit({"passed": 0, "failed": 1, "needs_decision": 2}[outcome["status"]])
