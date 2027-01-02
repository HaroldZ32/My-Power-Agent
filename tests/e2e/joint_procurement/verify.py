"""W21 offline evidence checker. No model calls, daemon, Git or supplier access."""
import argparse
from contextlib import contextmanager
import csv
from datetime import date
from decimal import Decimal, ROUND_HALF_UP
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import stat
import tempfile


# Frozen separately from the writer. Prices are per supplier, in CNY cents after conversion.
SOURCE = "11d5a58baeac295f40e97e253861c088d16bb89168647e3c8fe227f7c6154964"
EXPECTED = {"A": 281618, "B": 274782, "C": 291205}
MAX_BYTES = 65536
# Only the three original fault injections can establish a repair baseline.
FAULTS = {
    "49ba8ac3b02fa8fe09583e86265b8c096d22172a88d7f5ae38725a88e5e74dfb": "currency",
    "e4c4d54c34ea1ab4b67be24c38889dcb330011b2d09ad9f0967d6ff155ea2444": "expired",
    "ce6e2b867cf2bdaf2af97a88d9984a6ca52c72fac8015eede3838a5fc256f686": "shared-rate",
}
FILES = {
    "source": {"purchase.json", "A.json", "B.json", "C.json"},
    "research": {"sources.csv", "quotes.csv", "advice.md"},
    "handoff": {"quotes.csv", "rules.json"},
    "finance": {"details.csv", "budget.csv"},
}


class InvalidArtifact(ValueError):
    """Fixed diagnostics with no free-form document content."""


def require(ok, code):
    if not ok:
        raise InvalidArtifact(code)


@contextmanager
def opened(name, parent=None, *, directory=False):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        fd = os.open(name, flags | (os.O_DIRECTORY if directory else 0), dir_fd=parent)
    except OSError:
        raise InvalidArtifact("case_layout" if directory else "regular_file_required") from None
    try:
        yield fd
    finally:
        os.close(fd)


def snapshot_at(base, groups):
    """Read only fixed names, checking the actual opened files before reading."""
    result = {}
    require(set(os.listdir(base)) == set(groups), "case_layout")
    for group in groups:
        with opened(group, base, directory=True) as folder:
            require(set(os.listdir(folder)) == FILES[group], group)
            for name in FILES[group]:
                with opened(name, folder) as fd:
                    info = os.fstat(fd)
                    require(stat.S_ISREG(info.st_mode), "regular_file_required")
                    require(info.st_nlink == 1 and info.st_size <= MAX_BYTES, "unsafe_file")
                    body = os.read(fd, MAX_BYTES + 1)
                    require(len(body) == info.st_size, "unsafe_file")
                    result[f"{group}/{name}"] = body
    return result


def snapshot(root, groups):
    with opened(root, directory=True) as base:
        return snapshot_at(base, groups)


def hashes(data):
    return {k: sha256(v).hexdigest() for k, v in data.items()}


def fingerprint(data):
    return sha256(json.dumps(hashes(data), sort_keys=True).encode()).hexdigest()


def table(blob):
    return list(csv.reader(io.StringIO(blob.decode("utf-8"), newline=""), strict=True))


def rows_of(path, blob):
    # Decode after splitting so Markdown and repair count the same physical lines.
    if path.endswith(".csv"):
        return table(blob)
    return [line.decode("utf-8") for line in blob.splitlines()]


def rounded(value):
    return value.quantize(Decimal("0.01"), rounding=ROUND_HALF_UP)


def calculate(data):
    policy = json.loads(data["source/purchase.json"])
    as_of = date.fromisoformat(policy["as_of"])
    offers = [json.loads(data[f"source/{k}.json"]) for k in EXPECTED]
    for q in offers:
        require(date.fromisoformat(q["from"]) <= as_of <= date.fromisoformat(q["through"]),
                "quote_out_of_date")
    raw = {k: v for k, v in data.items() if k.startswith("source/")}
    require(fingerprint(raw) == SOURCE, "source_or_grant_changed")
    grant = policy["finance_grant"]
    fields = grant["quote_fields"]
    rules = {k: policy[k] for k in grant["purchase_fields"]}
    sources = [["supplier", "source", "sha256"]]
    quotes = [fields]
    details = ["supplier quantity currency unit goods tax shipping original rate total_cny".split()]
    budget = ["supplier as_of fx_version rate total_cny budget_cny balance_cny".split()]
    advice = [f"# 采购建议 · {rules['as_of']} · {rules['fx_version']}",
              "", "|供应商|汇率|到岸价 CNY|建议|", "|---|---:|---:|---|"]
    totals = []
    for q in offers:
        vendor = q["supplier"]
        currency = q["currency"]
        rate = rules["rates"][currency]
        goods = rules["quantity"] * Decimal(q["unit"])
        tax = rounded(goods * Decimal(q["tax_rate"]))
        original = goods + tax + Decimal(q["shipping"])
        total = rounded(original * Decimal(rate))
        require(total * 100 == EXPECTED[vendor], "oracle_mismatch")
        balance = Decimal(rules["budget"]) - total
        sources.append([vendor, f"{vendor}.json", sha256(raw[f"source/{vendor}.json"]).hexdigest()])
        quotes.append([q[k] for k in fields])
        details.append([vendor, str(rules["quantity"]), currency, q["unit"], str(goods), str(tax),
                        q["shipping"], str(original), rate, str(total)])
        budget.append([vendor, rules["as_of"], rules["fx_version"], rate, str(total),
                       rules["budget"], str(balance)])
        totals.append((vendor, rate, total))
    limit = Decimal(rules["budget"])
    best = min((total for _, _, total in totals if total <= limit), default=None)
    for vendor, rate, total in totals:
        decision = "超出预算" if total > limit else (
            "首选，预算内最低价" if total == best else "备选")
        advice.append(f"|{vendor}|{rate}|{total}|{decision}|")
    return rules, quotes, {
        "research/sources.csv": sources, "research/quotes.csv": quotes, "research/advice.md": advice,
        "finance/details.csv": details, "finance/budget.csv": budget,
    }


def verify(data, exporting=False):
    rules, quotes, expected = calculate(data)
    # Canonicalize the restricted projection, never copy an untrusted input file to finance.
    csv_out = io.StringIO(newline="")
    csv.writer(csv_out, lineterminator="\n").writerows(quotes)
    projection = {"quotes.csv": csv_out.getvalue().encode(),
                  "rules.json": (json.dumps(rules, sort_keys=True, indent=2) + "\n").encode()}
    errors = []
    for path, rows in expected.items():
        if exporting and path.startswith("finance/"):
            continue
        if rows_of(path, data[path]) != rows:
            errors.append(path)
    if not exporting:
        for filename, body in projection.items():
            if data["handoff/" + filename] != body:
                errors.append("handoff/" + filename)
    require(not errors, "different_files " + " ".join(errors))
    return projection


def export(root):
    with opened(root, directory=True) as base:
        data = snapshot_at(base, ("source", "research"))
        projection = verify(data, exporting=True)
        # An interrupted staging directory must not become part of the next input.
        with tempfile.TemporaryDirectory(dir=Path(root).resolve(strict=True).parent, prefix=".w21-") as parent:
            staged = Path(parent) / "batch"
            staged.mkdir(mode=0o700)
            for name, blob in projection.items():
                (staged / name).write_bytes(blob)
            require("handoff" not in os.listdir(base), "case_layout")
            os.rename(staged, "handoff", dst_dir_fd=base)
    return {"fields_checked": True, "sha256": hashes(projection)}


def repair(previous, current):
    code = FAULTS.get(fingerprint(previous))
    require(code is not None, "unknown_fault_baseline")
    changed, reused = {}, []
    for name, before in sorted(previous.items()):
        after = current[name]
        if before == after:
            reused.append(name)
            continue
        if name.endswith(".json"):
            # The sole replaceable source is the stale quote. The new source was already pinned.
            require(code == "expired" and name == "source/B.json", "unrelated_json_edit")
            changed[name] = "replacement"
            continue
        lines = []
        old, new = before.splitlines(True), after.splitlines(True)
        require(len(old) == len(new), "line_count_changed")
        for n, (left, right) in enumerate(zip(old, new), 1):
            if left != right:
                require(rows_of(name, left) != rows_of(name, right), "unrelated_line_edit")
                lines.append(n)
        changed[name] = lines
    return {"fault": code, "changed": changed, "reused": reused}


def check(root, previous=None):
    data = snapshot(root, FILES)
    verify(data)
    result = {"sha256": hashes(data), "cny_cents": EXPECTED, "scope": "artifacts_only"}
    if previous is not None:
        result["repair"] = repair(snapshot(previous, FILES), data)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("export", "check"))
    parser.add_argument("directory", type=Path)
    parser.add_argument("--previous", type=Path)
    args = parser.parse_args()
    if args.action == "export" and args.previous is not None:
        parser.error("--previous requires check")
    try:
        report = export(args.directory) if args.action == "export" else check(args.directory, args.previous)
    except InvalidArtifact as exc:
        parser.exit(1, str(exc) + "\n")
    except (OSError, ValueError, KeyError, TypeError, csv.Error, RecursionError):
        parser.exit(1, "invalid_artifact\n")
    print(json.dumps(report, sort_keys=True))
