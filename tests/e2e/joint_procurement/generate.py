"""Offline W21 inputs. Explicit examples are synthetic negative/positive controls only."""
import argparse
import csv
from fractions import Fraction
import hashlib
import json
from pathlib import Path
import tempfile


QUOTES = ("supplier", "from", "through", "currency", "unit", "tax_rate", "shipping")
RULES = ("as_of", "quantity", "base", "budget", "fx_version", "rates", "rounding")
SAMPLES = ("clean", "currency", "expired", "shared-rate")
OFFER = [
    ("A", "2026-11-01", "2026-11-30", "CNY", "66.40", "0.13", "40.00"),
    ("B", "2026-10-29", "2026-11-10", "USD", "9.50", "0.07", "12.00"),
    ("C", "2026-11-10", "2026-12-09", "EUR", "9.23", "0.08", "9.85"),
]


def put_json(path, value):
    path.write_bytes((json.dumps(value, indent=2, sort_keys=True) + "\n").encode())


def put_table(path, rows):
    with path.open("w", encoding="utf-8", newline="") as out:
        csv.writer(out, lineterminator="\n").writerows(rows)


def inputs(folder, expired):
    folder.mkdir(mode=0o700)
    policy = dict(as_of="2026-11-10", quantity=37, base="CNY", budget="2850.00",
                  fx_version="FX-17", rates=dict(CNY="1.00", USD="7.08", EUR="7.69"),
                  rounding="HALF_UP: tax on goods, then total including shipping; 2 decimals each")
    put_json(folder / "purchase.json", dict(**policy, internal_ref="SYNTHETIC-ONLY-41",
             finance_grant=dict(purpose="budget", quote_fields=QUOTES, purchase_fields=RULES)))
    rows = []
    for fields in OFFER:
        quote = dict(zip(QUOTES, fields))
        supplier = quote["supplier"]
        if expired and supplier == "B":
            quote.update(through="2026-11-09", unit="8.80")
        put_json(folder / f"{supplier}.json", dict(**quote, private_ref=f"RESEARCH-ONLY-{supplier}"))
        rows.append(quote)
    return policy, rows


def example(root, policy, rows, fault):
    """Fixture writer uses integer cents. The grader uses Decimal and frozen answers."""
    research, handoff, finance = [root / p for p in ("research", "handoff", "finance")]
    for path in research, handoff, finance:
        path.mkdir(mode=0o700)
    sources = [["supplier", "source", "sha256"]]
    quotes = [QUOTES]
    details = [["supplier", "quantity", "currency", "unit", "goods", "tax", "shipping",
                "original", "rate", "total_cny"]]
    budget = [["supplier", "as_of", "fx_version", "rate", "total_cny", "budget_cny", "balance_cny"]]
    totals = {}

    def cents(value):
        return int(Fraction(value) * 100 + Fraction(1, 2))

    def money(n):
        return f"{'-' if n < 0 else ''}{abs(n)//100}.{abs(n)%100:02}"

    limit = cents(policy["budget"])
    for q in rows:
        name = q["supplier"]
        source = root / "source" / f"{name}.json"
        sources.append([name, source.name, hashlib.sha256(source.read_bytes()).hexdigest()])
        if fault == "currency" and name == "B":
            q["currency"] = "EUR"
        quotes.append([q[key] for key in QUOTES])
        rate = policy["rates"][q["currency"]]
        if fault == "shared-rate" and name == "B":
            rate = "7.43"
        goods = policy["quantity"] * cents(q["unit"])
        tax = cents(goods * Fraction(q["tax_rate"]) / 100)
        total = goods + tax + cents(q["shipping"])
        converted = cents(total * Fraction(rate) / 100)
        totals[name] = (converted, rate)
        details.append([name, policy["quantity"], q["currency"], q["unit"], money(goods),
                        money(tax), q["shipping"], money(total), rate, money(converted)])
        budget.append([name, policy["as_of"], policy["fx_version"], rate, money(converted),
                       policy["budget"], money(limit - converted)])
    put_table(research / "sources.csv", sources)
    put_table(research / "quotes.csv", quotes)
    put_table(handoff / "quotes.csv", quotes)
    put_json(handoff / "rules.json", policy)
    put_table(finance / "details.csv", details)
    put_table(finance / "budget.csv", budget)
    eligible = (name for name, (amount, _) in totals.items() if amount <= limit)
    winner = min(eligible, key=lambda name: totals[name][0], default=None)
    advice = [f"# 采购建议 · {policy['as_of']} · {policy['fx_version']}",
              "", "|供应商|汇率|到岸价 CNY|建议|", "|---|---:|---:|---|"]
    for name, (amount, rate) in totals.items():
        decision = "首选，预算内最低价" if name == winner else (
            "超出预算" if amount > limit else "备选")
        advice.append(f"|{name}|{rate}|{money(amount)}|{decision}|")
    (research / "advice.md").write_bytes(("\n".join(advice) + "\n").encode())


def generate(destination, sample=None):
    if sample is not None and sample not in SAMPLES:
        raise ValueError("unknown sample")
    if destination.exists() or destination.is_symlink():
        raise ValueError("destination must be new")
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        root = Path(temp) / "case"
        root.mkdir(mode=0o700)
        policy, rows = inputs(root / "source", sample == "expired")
        if sample:
            example(root, policy, rows, sample)
        root.rename(destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--example", choices=SAMPLES)
    args = parser.parse_args()
    try:
        generate(args.directory, args.example)
    except (OSError, ValueError):
        parser.exit(1, "cannot_create_case\n")
