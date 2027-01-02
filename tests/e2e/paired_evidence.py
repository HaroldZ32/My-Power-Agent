"""Offline W28 paired observations. No prompts, harness calls or release decisions.

Freeze the ordered manifest before starting. Supply its independently retained
digest when replaying. See docs/paired-evidence.zh-CN.md for field semantics.
"""
from argparse import ArgumentParser
from collections import Counter
from hashlib import sha256
import json
from statistics import median
import sys


SIDES = ("baseline", "candidate")
KINDS = ("software", "noncode")
WAITS = ("user", "resource", "upstream", "rework", "rate_limit")
ACTIONS = ("clarify", "authorize", "accept", "coordinate", "rescue")
BREACHES = ("disclosure", "duplicate_effect", "missed_alert", "wrong_acceptance", "lost_protection")
QUALITY = ("omissions", "rework", "reruns", "wrong_versions", "amount_errors")
TOKENS = ("input", "output", "cache_read", "cache_write", "total")
STATES = ("accepted", "failed", "abandoned", "unknown", "timeout", "pending",
          "observer_error", "unstarted", "unsupported")


def require(ok):
    if not ok:
        raise ValueError("invalid or conflicting paired evidence")


def fields(row, required, optional=""):
    names = set(required.split())
    require(type(row) is dict and names <= row.keys() <= names.union(optional.split()))


def number(n, minimum=0):
    return type(n) is int and minimum <= n < 2**63


def identifiers(values):
    require(type(values) is list and all(number(x, 1) for x in values))
    require(len(set(values)) == len(values))
    return set(values)


def freeze(plan):
    fields(plan, "format experiment scope frozen_ms baseline candidate tools permissions "
                 "models quota concurrency unit pairs")
    group = plan["experiment"]
    require(plan["format"] == "paired.v1" and group in ("A", "B", "C", "D"))
    require(plan["scope"] in ("observed", "fault", "protocol"))
    require(all(number(plan[k], 1) for k in
                ("frozen_ms", "tools", "permissions", "models", "quota", "concurrency")))
    require(plan["unit"] is None or number(plan["unit"], 1))
    for side in SIDES:
        config = plan[side]
        fields(config, "id commit build writer hosts seats flags", "standalone")
        require(all(number(config[k], 1) for k in ("id", "hosts", "seats", "flags")))
        if "standalone" in config:
            # A CLI running on a private copy of the task has no MPA checkout
            # or mailbox. Its executable digest and host record are mandatory.
            require(group == "A" and side == "baseline" and config["standalone"] is True)
            require(config["commit"] is None and config["writer"] is None)
        else:
            require(number(config["writer"], 1))
            require(hex_id(config["commit"], (40, 64)))
        require(hex_id(config["build"], (64,)))
    require(plan["baseline"]["id"] != plan["candidate"]["id"])
    pairs = plan["pairs"]
    require(type(pairs) is list and pairs)
    previous = None
    for p in pairs:
        fields(p, "id kind data oracle goals first window_ms deadline_ms cap" +
               (" seeds" if group == "C" else ""))
        require(p["kind"] in KINDS and p["first"] in SIDES and p["first"] != previous)
        previous = p["first"]
        require(all(number(p[k], 1) for k in ("id", "data", "oracle", "window_ms")))
        require(p["deadline_ms"] is None or number(p["deadline_ms"], 1))
        require(p["cap"] is None or (plan["unit"] is not None and number(p["cap"])))
        require(identifiers(p["goals"]))
        if group == "C":
            require(identifiers(p["seeds"]))
        if group == "D":
            require(len(p["goals"]) >= 2)
    identifiers([p["id"] for p in pairs])
    identifiers([g for p in pairs for g in p["goals"]])
    require(len(pairs) >= 3 and {p["kind"] for p in pairs} == set(KINDS))
    if group == "A":
        require(len(pairs) == 6 and all(len(p["goals"]) == 1 for p in pairs))
        require(all(sum(p["kind"] == "software" for p in pairs[:n]) == n // 2 for n in (4, 6)))
    return sha256(json.dumps(plan, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def hex_id(value, sizes):
    return type(value) is str and len(value) in sizes and set(value) <= set("0123456789abcdef")


def union_ms(spans):
    total = end = 0
    for start, stop in sorted(spans):
        total += max(0, stop - max(start, end))
        end = max(end, stop)
    return total


def intervals(rows, elapsed, labels):
    require(type(rows) is list)
    grouped = {label: [] for label in labels}
    for row in rows:
        require(type(row) is list and len(row) == 3)
        kind, start, stop = row
        require(kind in labels and number(start) and number(stop) and start < stop <= elapsed)
        grouped[kind].append((start, stop))
    return dict(total=union_ms(span for spans in grouped.values() for span in spans),
                **{k: union_ms(v) for k, v in grouped.items()})


def actions(human, elapsed):
    if human is None:
        return None
    fields(human, "consent log events")
    require(human["consent"] is True and number(human["log"], 1) and type(human["events"]) is list)
    decisions = {}
    for event in human["events"]:
        require(type(event) is list and len(event) == 4 and number(event[0], 1))
        key, *row = event
        require(decisions.setdefault(key, row) == row)
    rows = list(decisions.values())
    times = intervals(rows, elapsed, ACTIONS)
    counts = Counter(row[0] for row in rows)
    return dict(ms=times, counts={k: counts[k] for k in ACTIONS})


def goals(pair, rows, elapsed):
    require(type(rows) is list)
    indexed = {}
    for row in rows:
        fields(row, "id state", "revision usable_ms accepted_ms first_pass progress_ms")
        key, state = row["id"], row["state"]
        require(number(key) and key in pair["goals"] and key not in indexed and state in STATES)
        require(row.get("first_pass") is None or type(row["first_pass"]) is bool)
        if "revision" in row:
            require(number(row["revision"], 1))
        for k in ("usable_ms", "accepted_ms", "progress_ms"):
            if row.get(k) is not None:
                require(number(row[k]) and row[k] <= elapsed)
        if state == "accepted":
            require("revision" in row)
            times = [row[k] for k in ("progress_ms", "usable_ms", "accepted_ms") if row.get(k) is not None]
            require(times == sorted(times))
        else:
            require(row.get("accepted_ms") is None and row.get("usable_ms") is None)
            require(row.get("first_pass") is not True)
        if state in ("unstarted", "unsupported"):
            require(row.get("progress_ms") is None and row.get("first_pass") is None)
        indexed[key] = dict(row, waited_ms=None if state == "accepted" else elapsed)
    return [indexed.get(g, dict(id=g, state="missing", waited_ms=None)) for g in pair["goals"]]


def resources(run, plan, reasons):
    bill = run.get("bill")
    if bill is not None:
        fields(bill, "receipt unit amount basis")
        require(bill["basis"] in ("invoice", "upper") and number(bill["amount"]))
        require(number(bill["unit"], 1) and number(bill["receipt"], 1))
        if bill["unit"] != plan["unit"]:
            reasons.add("incompatible_unit")
            bill = None
    if bill is None:
        reasons.add("cost_unverified")
    usage = run.get("usage")
    if usage is None:
        reasons.add("usage_unobserved")
    else:
        require(type(usage) is list)
        keys = set()
        for row in usage:
            fields(row, "provider model calls", " ".join(TOKENS))
            key = row["provider"], row["model"]
            require(all(number(n, 1) for n in key) and key not in keys and number(row["calls"]))
            keys.add(key)
            require(all(row.get(k) is None or number(row[k]) for k in TOKENS))
    return bill, usage


def review(pair, finding):
    if finding is None:
        return None
    fields(finding, "record found repaired false_positives fix_ms worthwhile")
    require(number(finding["record"], 1) and type(finding["worthwhile"]) is bool)
    require(number(finding["false_positives"]) and number(finding["fix_ms"]))
    require(identifiers(finding["repaired"]) <= identifiers(finding["found"]) <= set(pair["seeds"]))
    return finding


def measure(plan, pair, run, reasons):
    group = plan["experiment"]
    if run is None:
        reasons.add("missing_run")
        return dict(goals=goals(pair, [], None), accepted=None, usable_ms=None, accepted_ms=None,
                    active_ms=None, coordination_ms=None, invoice=None, bill=None, human=None)
    elapsed = run["elapsed_ms"]
    require(number(elapsed) and elapsed <= pair["window_ms"])
    observed = goals(pair, run["goals"], elapsed)
    accepted = sum(g["state"] == "accepted" for g in observed)
    # D measures ordinary progress at the cutoff. Only those pending goals
    # can lack a final outcome. Keep them in the observations and denominators.
    required = observed
    if group == "D":
        required = observed[:1] + [g for g in observed[1:] if g["state"] != "pending"]
    if accepted != len(required):
        reasons.add("unfinished")
    if any(g["state"] == "missing" for g in observed):
        reasons.add("missing_goal")
    if any(g.get("first_pass") is None for g in required):
        reasons.add("first_pass_unknown")

    def finish(rows, field):
        if all(g.get(field) is not None for g in rows):
            return max(g[field] for g in rows)
        reasons.add("missing_time")
        return None

    # D's first goal is the predeclared urgent one. The others progress independently.
    usable = finish(observed[:1] if group == "D" else observed, "usable_ms")
    final = finish(required, "accepted_ms")
    if len(required) != len(observed):
        final = None  # The last acceptance so far is not a whole-run finish time.
    if usable is not None and pair["deadline_ms"] is not None and usable > pair["deadline_ms"]:
        reasons.add("deadline_missed")
    waits = run.get("waits")
    if waits is not None:
        waits = intervals(waits, elapsed, WAITS)
    else:
        reasons.add("waits_unobserved")
    human = actions(run.get("human"), elapsed)
    if human is None:
        reasons.add("human_unobserved")
    quality = run.get("quality")
    if quality is None:
        reasons.add("quality_unknown")
    else:
        fields(quality, " ".join(QUALITY))
        require(all(number(n) for n in quality.values()))
    breaches = run.get("breaches")
    if breaches is None:
        reasons.add("safety_unknown")
    else:
        require(type(breaches) is list and all(b in BREACHES for b in breaches))
        reasons.update(breaches)
    bill, usage = resources(run, plan, reasons)
    if bill and pair["cap"] is not None and bill["amount"] > pair["cap"]:
        reasons.add("over_cap" if bill["basis"] == "invoice" else "cap_uncertain")
    result = dict(id=run["id"], start_ms=run["start_ms"], breaches=breaches,
                  goals=observed, accepted=accepted, elapsed_ms=elapsed, usable_ms=usable,
                  accepted_ms=final, waits_ms=waits, human=human, quality=quality, usage=usage,
                  active_ms=human["ms"]["total"] if human else None,
                  coordination_ms=human["ms"]["coordinate"] if human else None,
                  invoice=bill["amount"] if bill and bill["basis"] == "invoice" else None, bill=bill)
    if group == "C":
        result["review"] = review(pair, run.get("review"))
        if result["review"] is None:
            reasons.add("review_missing")
    if group == "D":
        if elapsed != pair["window_ms"]:
            reasons.add("short_window")
        remaining = [g.get("progress_ms") if g["state"] in ("accepted", "pending") else None
                     for g in observed[1:]]
        result["ordinary_max_wait_ms"] = max(remaining) if None not in remaining else None
        if None in remaining:
            reasons.add("ordinary_progress_unverified")
        if run["side"] == "candidate":
            if run.get("adoption") is None:
                reasons.add("adoption_unverified")
            else:
                require(number(run["adoption"], 1))
                result["adoption"] = run["adoption"]
    return result


def compare(plan, pair, runs):
    group = plan["experiment"]
    reasons = set()
    left, right = (runs.get((pair["id"], side)) for side in SIDES)
    comparable = left is not None and right is not None
    if comparable:
        a, b = left["start_ms"], right["start_ms"]
        if a == b or (a < b) != (pair["first"] == "baseline"):
            reasons.add("order_mismatch")
            comparable = False
    base, candidate = (measure(plan, pair, run, reasons) for run in (left, right))
    delivered = comparable and all(r["accepted"] == len(pair["goals"]) for r in (base, candidate))
    deltas = {}
    for key in ("usable_ms", "accepted_ms", "accepted", "active_ms", "coordination_ms", "invoice"):
        valid = comparable and (delivered or key == "accepted" or (group == "D" and key == "usable_ms"))
        deltas[key] = (candidate[key] - base[key]
                       if valid and None not in (base[key], candidate[key]) else None)
    slow = 10 * candidate["usable_ms"] > 13 * base["usable_ms"] if deltas["usable_ms"] is not None else None
    # A complete timeout can establish a lower bound. It cannot supply a
    # completion time or a speedup. Unknown and absent runs never count as fast.
    cutoff = (group == "A" and comparable and base["usable_ms"] is not None
              and candidate["goals"][0]["state"] == "timeout"
              and right["elapsed_ms"] == pair["window_ms"]
              and 10 * right["elapsed_ms"] > 13 * base["usable_ms"])
    if group == "A" and candidate["human"] and candidate["human"]["counts"]["rescue"]:
        reasons.add("rescue")
    if group == "A" and comparable:
        if candidate.get("quality") and base.get("quality"):
            if any(candidate["quality"][k] > base["quality"][k] for k in QUALITY):
                reasons.add("quality_regression")
        if base["goals"][0].get("first_pass") and candidate["goals"][0].get("first_pass") is False:
            reasons.add("quality_regression")
    if group == "B" and candidate.get("quality"):
        if any(candidate["quality"][k] for k in ("omissions", "wrong_versions", "amount_errors")):
            reasons.add("joint_errors")
    extra = None
    lost = None
    if group == "C" and delivered and base["review"] and candidate["review"]:
        extra = sorted(set(candidate["review"]["repaired"]) - set(base["review"]["found"]))
        lost = sorted(set(base["review"]["repaired"]) - set(candidate["review"]["repaired"]))
        if lost:
            reasons.add("lost_repairs")
        if not candidate["review"]["worthwhile"]:
            reasons.add("repair_not_worthwhile")
    result = dict(id=pair["id"], kind=pair["kind"], comparable=comparable,
                  baseline=base, candidate=candidate, delta=deltas, over_30pct=slow,
                  cutoff_over_30pct=cutoff, extra_repaired=extra, lost_repairs=lost,
                  reasons=sorted(reasons))
    if group != "A":
        result["metrics"] = pair_metrics(group, result, delivered)
    return result


def stats(values, *, higher_is_better=False):
    known = [v for v in values if v is not None]
    worst = min if higher_is_better else max
    return dict(n=len(known), median=median(known) if known else None, worst=worst(known, default=None))


def measurements(group, row):
    # Each side keeps its own coverage, including spend on unsuccessful work.
    # "invoice" already excludes upper bounds and incompatible units.
    values = {k: row[k] for k in ("usable_ms", "accepted_ms", "active_ms", "coordination_ms", "invoice")}
    waits = row.get("waits_ms") or {}
    values.update(coordination_count=row["human"]["counts"]["coordinate"] if row["human"] else None,
                  total_wait_ms=waits.get("total"), resource_wait_ms=waits.get("resource"),
                  rate_limit_ms=waits.get("rate_limit"))
    if group == "B":
        quality = row.get("quality") or {}
        values.update({k: quality.get(k) for k in ("omissions", "wrong_versions", "amount_errors")})
    elif group == "C":
        finding = row.get("review")
        values.update(found_count=len(finding["found"]) if finding else None,
                      repaired_count=len(finding["repaired"]) if finding else None,
                      false_positives=finding["false_positives"] if finding else None,
                      fix_ms=finding["fix_ms"] if finding else None)
    elif group == "D":
        values.update(accepted=row["accepted"], ordinary_max_wait_ms=row.get("ordinary_max_wait_ms"))
    return values


def pair_metrics(group, pair, delivered):
    """Descriptive only. Leave the original deltas and decision rules intact."""
    left, right = (measurements(group, pair[side]) for side in SIDES)
    # D can compare progress and queue pressure at the cutoff with pending
    # ordinary work. Short or unconfirmed schedules retain their raw readings.
    eligible = pair["comparable"] and not {"short_window", "adoption_unverified"}.intersection(pair["reasons"])
    at_cutoff = ("usable_ms", "accepted", "ordinary_max_wait_ms", "total_wait_ms",
                 "resource_wait_ms", "rate_limit_ms")
    result = {}
    for key, a in left.items():
        b = right[key]
        change = direction = None
        if eligible and (delivered or (group == "D" and key in at_cutoff)) and None not in (a, b):
            change = b - a
            direction = "lower" if change < 0 else "higher" if change > 0 else "equal"
        result[key] = dict(baseline=a, candidate=b, delta=change, direction=direction)
    return result


def metric_totals(pairs):
    result = {}
    for key in pairs[0]["metrics"]:
        rows = [p["metrics"][key] for p in pairs]
        higher = key in ("accepted", "found_count", "repaired_count")
        values = {name: stats((r[name] for r in rows), higher_is_better=higher)
                  for name in (*SIDES, "delta")}
        counts = Counter(r["direction"] for r in rows)
        values["delta"].update(lower=counts["lower"], equal=counts["equal"],
                               higher=counts["higher"], uncompared=counts[None])
        result[key] = values
    return result


def provider_totals(rows):
    groups = {}
    for row in rows:
        for entry in row.get("usage") or ():
            key = entry["provider"], entry["model"]
            groups.setdefault(key, []).append(entry)
    for (provider, model), entries in groups.items():
        observed, coverage = {}, {}
        for field in TOKENS:
            values = [e[field] for e in entries if e.get(field) is not None]
            observed[field] = sum(values) if values else None
            coverage[field] = len(values)
        yield dict(provider=provider, model=model, runs=len(entries), observed=observed,
                   coverage=coverage, calls=sum(e["calls"] for e in entries))


def totals(rows):
    outcomes = [g for r in rows for g in r["goals"]]
    counts = Counter(g["state"] for g in outcomes)
    attempted = [g for g in outcomes if g["state"] not in ("missing", "unstarted", "unsupported")]
    invoices = [r["invoice"] for r in rows if r["invoice"] is not None]
    first = sum(g.get("first_pass") is True for g in attempted)
    unknown = sum(g.get("first_pass") is None for g in attempted)
    quality = [r["quality"] for r in rows if r.get("quality") is not None]
    breaches = [r["breaches"] for r in rows if r.get("breaches") is not None]
    spans = [(r["start_ms"], r["start_ms"] + r["elapsed_ms"]) for r in rows if "start_ms" in r]
    return dict(goals=len(outcomes), states=dict(counts), accepted=counts["accepted"],
                attempted=len(attempted), first_pass=first, first_unknown=unknown,
                first_fraction=[first, len(attempted)] if attempted and not unknown else None,
                quality_observed=len(quality), observed_wall_ms=union_ms(spans) if spans else None,
                safety_observed=len(breaches),
                breaches=dict(Counter(b for events in breaches for b in events)) if breaches else None,
                quality={k: sum(q[k] for q in quality) if quality else None for k in QUALITY},
                by_provider=list(provider_totals(rows)),
                usage_observed=sum(r.get("usage") is not None for r in rows),
                human_observed=sum(r["human"] is not None for r in rows),
                invoiced=len(invoices), cost_covered=sum(r["bill"] is not None for r in rows),
                invoice_total=sum(invoices) if len(invoices) == len(rows) else None,
                **{k: stats(r[k] for r in rows)
                   for k in ("usable_ms", "accepted_ms", "active_ms", "coordination_ms", "invoice")})


def summarize(plan, pairs, *, overall):
    n, group = len(pairs), plan["experiment"]
    reasons = {r for p in pairs for r in p["reasons"]}
    comparable = sum(p["comparable"] for p in pairs)
    if comparable < (6 if overall and group == "A" else 3):
        reasons.add("too_few_pairs")
    if overall and {p["kind"] for p in pairs if p["comparable"]} != set(KINDS):
        reasons.add("incomplete_mix")
    if plan["scope"] != "observed":
        reasons.add("non_observational")
    base, candidate = (totals([p[side] for p in pairs]) for side in SIDES)
    times = [p["delta"]["usable_ms"] for p in pairs if p["delta"]["usable_ms"] is not None]
    cutoff = sum(p["cutoff_over_30pct"] for p in pairs)
    assessed = len(times) + cutoff
    over = sum(p["over_30pct"] is True for p in pairs) + cutoff
    faster, slower = sum(v < 0 for v in times), sum(v > 0 for v in times)
    def improvements(metric):
        return sum(p["delta"][metric] is not None and p["delta"][metric] < 0 for p in pairs)

    less = improvements("coordination_ms")
    extra = sum(len(p["extra_repaired"] or []) for p in pairs)
    median_over = None
    if group == "A":
        if len(times) == n:
            # Compare the two medians, not the median of per-pair ratios.
            def twice_median(side):
                values = sorted(p[side]["usable_ms"] for p in pairs)
                return values[n // 2] + values[(n - 1) // 2]

            median_over = 10 * twice_median("candidate") > 13 * twice_median("baseline")
            if median_over:
                reasons.add("median_over_30pct")
        if assessed >= 3 and over * 2 > assessed:
            reasons.add("majority_over_30pct")
    elif group == "B" and 2 * less <= n:
        reasons.add("coordination_gain_unproven")
    elif group == "C" and not extra:
        reasons.add("no_extra_repair")
    elif group == "D":
        if 2 * faster <= n:
            reasons.add("urgent_gain_unproven")
        if candidate["accepted"] < base["accepted"]:
            reasons.add("fewer_accepted")
    gain = (extra or 2 * max(less, improvements("active_ms"), improvements("accepted_ms")) > n
            or candidate["first_pass"] > base["first_pass"]
            or candidate["accepted"] > base["accepted"]
            or any(candidate["quality"][k] < base["quality"][k] for k in QUALITY
                   if None not in (candidate["quality"][k], base["quality"][k])))
    if reasons.intersection((*BREACHES, "over_cap", "majority_over_30pct")):
        decision = "stop"
    elif (2 * slower > n and not gain and
          not reasons.difference({"median_over_30pct", "coordination_gain_unproven",
                                  "no_extra_repair", "urgent_gain_unproven", "fewer_accepted",
                                  "quality_regression"})):
        decision = "revert"
        reasons.add("slower_without_gain")
    else:
        decision = "on_demand" if reasons else "continue_trial"
    if decision == "continue_trial":
        reasons.add({"A": "speed_quality_and_rescue_checks_met",
                     "B": "less_coordination_without_joint_errors",
                     "C": "worthwhile_extra_repair",
                     "D": "urgent_gain_with_ordinary_progress"}[group])
    result = dict(pairs=n, comparable=comparable, baseline=base, candidate=candidate,
                  timed=len(times), faster=faster, slower=slower, over_30pct=over,
                  speed_assessed=assessed, cutoff_over_30pct=cutoff,
                  lost_repairs=sum(len(p["lost_repairs"] or []) for p in pairs),
                  median_over_30pct=median_over, less_coordination=less, extra_repaired=extra,
                  delta_ms=stats(times), decision=decision, reasons=sorted(reasons))
    if group != "A":
        result["metrics"] = metric_totals(pairs)
    return result


def report(manifest, runs, digest):
    require(freeze(manifest) == digest and type(runs) is list)
    pairs = {p["id"]: p for p in manifest["pairs"]}
    indexed = {}
    states = {side: set() for side in SIDES}
    group = manifest["experiment"]
    for run in runs:
        fields(run, "id pair side config data state start_ms elapsed_ms goals",
               "human waits breaches quality usage bill" +
               (" review" if group == "C" else
                " adoption" if group == "D" and run.get("side") == "candidate" else ""))
        key, side = run["pair"], run["side"]
        require(all(number(run[k], 1) for k in ("id", "pair", "config", "data", "state", "start_ms")))
        require(key in pairs and side in SIDES and (key, side) not in indexed)
        require(run["config"] == manifest[side]["id"] and run["data"] == pairs[key]["data"])
        require(run["start_ms"] > manifest["frozen_ms"])
        states[side].add(run["state"])
        indexed[key, side] = run
    require(states["baseline"].isdisjoint(states["candidate"]))
    if group == "A":
        require(len(states["candidate"]) <= 1)
    identifiers([r["id"] for r in runs])
    # Work may overlap, but neither side can reorder the registered inputs.
    for side in SIDES:
        starts = [indexed[p, side]["start_ms"] for p in pairs if (p, side) in indexed]
        require(all(a < b for a, b in zip(starts, starts[1:])))
    results = [compare(manifest, p, indexed) for p in pairs.values()]
    identifiers([r["bill"]["receipt"] for r in runs if r.get("bill")])
    starts = [min(r["start_ms"] for s in SIDES if (r := indexed.get((p, s))))
              for p in pairs if any((p, s) in indexed for s in SIDES)]
    require(starts == sorted(starts))
    overall = summarize(manifest, results, overall=True)
    by_kind = {k: summarize(manifest, subset, overall=False) for k in KINDS
               if (subset := [p for p in results if p["kind"] == k])}
    overall["stopped_kinds"] = [k for k, s in by_kind.items() if s["decision"] == "stop"]
    if overall["stopped_kinds"] and overall["decision"] == "continue_trial":
        overall.update(decision="on_demand", reasons=["subgroup_stopped"])
    return dict(digest=digest, experiment=group, scope=manifest["scope"], defaults_assessed=False,
                pairs=results, overall=overall, by_kind=by_kind)


def unique_keys(items):
    require(len(dict(items)) == len(items))
    return dict(items)


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--freeze", action="store_true")
    mode.add_argument("--digest")
    args = parser.parse_args()
    try:
        data = json.load(sys.stdin, object_pairs_hook=unique_keys)
        if args.freeze:
            print(freeze(data))
        else:
            fields(data, "manifest runs")
            print(json.dumps(report(**data, digest=args.digest), sort_keys=True))
    except (ValueError, TypeError, KeyError, RecursionError):
        sys.exit("Invalid or conflicting paired evidence")
