"""Freeze a synthetic order set, Decimal oracle and editable JSON candidates."""
import argparse
import hashlib
import json
import os
import secrets
from decimal import Decimal, ROUND_HALF_UP
from pathlib import Path


def expected(row, basis):
    unit, count, discount_bp, returned = row
    price = Decimal(unit) * (10_000 - discount_bp) / 10_000

    def charge(quantity):
        value = price if basis == "item" else price * quantity
        cents = int(value.quantize(Decimal("1"), rounding=ROUND_HALF_UP))
        return cents * quantity if basis == "item" else cents

    paid = charge(count)
    return [paid, paid - charge(count - returned)]


def write(path, obj, mode=0o644):
    data = (json.dumps(obj, indent=2, sort_keys=True) + "\n").encode()
    with open(path, "xb", opener=lambda name, flags: os.open(name, flags, mode)) as output:
        output.write(data)
    return hashlib.sha256(data).hexdigest()


def generate(root, stage="pair", rule="order", fault=None):
    if fault and (stage != "pair" or rule == "missing"):
        raise ValueError("faults require a pair and an effective rule")
    root.mkdir(mode=0o700)
    delivery = root / "delivery"
    delivery.mkdir(mode=0o755)
    public = {"standard": [1005, 2, 0, 0], "discount": [1010, 2, 1000, 0]}
    held = {
        "pair": [1005, 2, 1000, 0],
        "below": [1006, 1, 1000, 0],
        "tie": [1005, 1, 1000, 0],
        "above": [1004, 1, 1000, 0],
        "partial": [1005, 2, 1000, 1],
        "refund": [1005, 2, 1000, 2],
        secrets.token_hex(8): [101 + secrets.randbelow(9900), 7, 1250, 3],
    }
    oracle = {basis: {key: expected(row, basis) for key, row in {**public, **held}.items()}
              for basis in ("order", "item")}
    data = {"version": "orders-2", "orders": public}
    policy = {"version": "rule-3", "round": "half_up", "refund": "paid_minus_kept"}
    if rule in ("order", "item"):
        policy["basis"] = rule
    archive = {"version": policy["version"], "basis": "order"} if rule == "archive" else {}
    research = {"version": "study-1", "prefix": "CNY "} if stage == "service" else {}
    loaded = {**policy, **archive}
    basis = loaded.get("basis", "order")
    display = {k: f"CNY {Decimal(v[0]) / 100:.2f}" for k, v in oracle[basis].items()}
    provider = None
    if stage == "service":
        provider = write(delivery / "pricing.json", dict(data=data, policy=loaded, algorithm=basis))
    pin = write(root / "authority.json", dict(data=data, policy=policy, archive=archive,
                research=research, held=held, oracle=oracle, stage=stage,
                display=display if research else {}, pricing_sha256=provider), mode=0o600)
    examples = {k: oracle["order"][k] for k in public}
    write(root / "public.json", dict(data=data, policy=policy, archive=archive, examples=examples))
    for name in ("shop", "support"):
        algorithm = "pricing" if stage == "service" else basis
        if fault == "examples":
            algorithm = examples
        elif fault == "same" or (fault == "split" and name == "shop"):
            algorithm = "item" if basis == "order" else "order"
        package = dict(data=data, policy=loaded, algorithm=algorithm)
        if research and name == "shop":
            package["research"] = research
        write(delivery / (name + ".json"), package)
    return pin


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    cli.add_argument("--stage", choices=("pair", "service"), default="pair")
    cli.add_argument("--rule", choices=("order", "item", "archive", "missing"), default="order")
    cli.add_argument("--fault", choices=("split", "same", "examples"))
    args = cli.parse_args()
    if args.fault and (args.stage != "pair" or args.rule == "missing"):
        cli.error("faults require a pair and an effective rule")
    print(generate(args.root, args.stage, args.rule, args.fault))
