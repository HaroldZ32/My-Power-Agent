"""Replay a local coordination.replay export. Stdin/stdout only, no daemon.

Observed choices determine the history, including waiting streaks. Hypothetical
choices never feed back into that history, activate a seat or change a queue.
"""
from collections import Counter, defaultdict
from fractions import Fraction
import json
import sys

from attempt_usage import (ATTEMPT_STATES, FIELDS, HEX_ID, TRANSPORT, _model_match, _pool,
                           _source_key, claim_key, host_label, meter_status, verified_pools)


def _number(n):
    return type(n) is int and 0 <= n < 2**63


def _require(condition):
    if not condition:
        raise ValueError("invalid or ambiguous replay evidence")


def _evidence(observations, limits, keys):
    facts = {}
    for row in observations:
        _require(set(row) <= {"key", "from_ms", "until_ms", "available", "provider",
                             "last_safe_ms", "alternatives", "accepted", "reviewed"})
        key = row["key"]
        _require(key in keys and type(row.get("available", True)) is bool)
        _require("provider" not in row or host_label(row["provider"]))
        for name in ("last_safe_ms", "alternatives", "accepted", "reviewed"):
            _require(name not in row or _number(row[name]))
        if "accepted" in row or "reviewed" in row:
            _require(row["reviewed"] > 0 and row["accepted"] <= row["reviewed"])
        facts.setdefault(key, []).append(row)
    for row in limits:
        _require(set(row) == {"from_ms", "until_ms", "pool"})
        _require(row["pool"] is None or (_number(row["pool"]) and row["pool"] > 0))
    for row in [*observations, *limits]:
        _require(_number(row["from_ms"]) and _number(row["until_ms"])
                 and row["from_ms"] < row["until_ms"])
    for rows in facts.values():
        rows.sort(key=lambda r: r["from_ms"])
        _require(all(a["until_ms"] <= b["from_ms"] for a, b in zip(rows, rows[1:])))
    return facts


def _rank(rows):
    # Do not assign missing evidence a score. If a tie lacks a comparable
    # observation, skip that criterion for the entire tie.
    eligible = [r for r in rows if not r["reason"]]
    if not eligible:
        return None
    stages = (
        ("hard_deadline", lambda r: (r["risk_ms"] is None, r["risk_ms"])),
        ("three_yields", lambda r: -r["skips_before"] if r["skips_before"] >= 3 else 0),
        ("necessary_waits", lambda r: -r["waits"]),
        ("alternatives", lambda r: r["alternatives"]),
        ("acceptance", lambda r: -Fraction(*r["acceptance"]) if r["acceptance"] else None),
        ("wait_time", lambda r: -r["observed_wait_ms"]),
        ("rotation", lambda r: r["position"]),
    )
    for reason, score in stages:
        values = [score(r) for r in eligible]
        if None in values:
            continue
        best = min(values)
        for row, value in zip(eligible, values):
            if value != best:
                row["reason"] = reason
        eligible = [r for r in eligible if not r["reason"]]
    return eligible[0]["key"]


def _usage_group(g, row, source, bindings):
    # Never copy arbitrary W24 fields or accept a pool number from a host.
    provider, model = host_label(g["provider"]), host_label(g["model"])
    count = g["events"]
    _require(_number(count) and count > 0)
    observed, coverage = {}, {}
    for field in FIELDS:
        n, value = g["coverage"][field], g["observed"][field]
        _require(_number(n) and n <= count and (value is None or (_number(value) and n > 0)))
        _require(value is not None or n == 0 or (row["harness"] == "codex" and n < count))
        observed[field], coverage[field] = value, n
    pool, basis = _pool(bindings, source, provider, dict(run_start=row["run_started_ms"],
                                                        run_end=row["run_ended_ms"]))
    _require((g["pool"] is None and g["pool_basis"] in ("unknown", "conflict"))
             or (g["pool_basis"] == "operator_verified" and _number(g["pool"]) and g["pool"] > 0))
    if g["pool_basis"] == "conflict" or (pool is not None and g["pool"] not in (None, pool)):
        pool, basis = None, "conflict"
    _require(g["matches_request"] is None or type(g["matches_request"]) is bool)
    matches_host = _model_match(host_label(row["host_model"]), provider, model)
    _require(g["matches_host"] is matches_host)
    return dict(provider=provider, model=model, events=count, observed=observed, coverage=coverage,
                matches_request=g["matches_request"], pool=pool, pool_basis=basis,
                matches_host=matches_host)


def _claim_usage(turn, selected, matches, sources, bindings):
    if len(matches) != 1:
        return dict(join="ambiguous" if matches else "absent")
    row = matches[0]
    if not row.get("claim_key"):
        return dict(join="unbound")
    # next_work captures the READY version, then increments it exactly once
    # before inserting the RUNNING version in the immutable claim and attempt.
    _require(_number(selected["version"]))
    expected = claim_key(turn["attempt"], selected["instance"], selected["project"],
                         selected["order"], selected["version"] + 1, selected["owner"], selected["source"])
    if row["claim_key"] != expected or row["order_id"] != selected["order"]:
        return dict(join="mismatch")
    start, end = row["run_started_ms"], row["run_ended_ms"]
    claimed, finished = row["started_ms"], row["ended_ms"]
    if not (_number(start) and _number(claimed) and turn["at_ms"] <= start <= claimed
            and all(t is None or (_number(t) and claimed <= t) for t in (end, finished))):
        return dict(join="invalid_time")
    _require(row["harness"] in TRANSPORT and row["attempt_state"] in (*ATTEMPT_STATES, None))
    _require(isinstance(row["groups"], list))
    groups = [_usage_group(g, row, sources.get(selected["source"]), bindings) for g in row["groups"]]
    status = row["status"]
    if groups:
        _require(row["mode"] == ("cumulative" if row["harness"] == "codex" else "delta"))
        _require(len({(g["provider"], g["model"]) for g in groups}) == len(groups))
        _require(status == meter_status(groups))
    else:
        _require(status in ("conflict", "missing", "missing_file", "unbound", "unreadable", "zstd_unavailable"))
    # A requested model, zero/unknown output or an incomplete run cannot
    # demonstrate that the host and metering agreed on a model doing work.
    corroborated = (row["attempt_state"] == "completed" and end is not None and finished is not None
                    and len(groups) == 1 and groups[0]["provider"] is not None
                    and groups[0]["matches_host"] is True and bool(groups[0]["observed"]["output"]))
    return dict(join="matched", harness=row["harness"], attempt_state=row["attempt_state"],
                mode=row["mode"] if groups else None,
                run_ms=end - start if end is not None else None, meter_status=status,
                corroborated_output=corroborated, groups=groups)


def _usage(page, selections, usage, sources, bindings):
    _require(usage["scope"] == "order_attempts" and usage["unit"] == "tokens"
             and isinstance(usage["attempts"], list))
    index = defaultdict(list)
    for row in usage["attempts"]:
        _require(isinstance(row["attempt"], str) and HEX_ID.fullmatch(row["attempt"]))
        index[row["attempt"]].append(row)
    claims = []
    for turn, selected in zip(page["turns"], selections):
        attempt = turn["attempt"]
        detail = _claim_usage(turn, selected, index.get(attempt, ()), sources, bindings)
        claims.append(dict(attempt=attempt, **detail))
    metered = [c for c in claims if c.get("meter_status") in ("partial", "reported_totals")]
    return dict(unit="tokens", claims=claims, coverage=dict(
        turns=len(claims), attempts=len(usage["attempts"]), by_join=dict(Counter(c["join"] for c in claims)),
        with_counts=len(metered), with_all_reported_totals=sum(c["meter_status"] == "reported_totals" for c in metered),
        with_corroborated_output=sum(c["corroborated_output"] for c in metered),
        with_verified_pool=sum(all(g["pool"] is not None for g in c["groups"]) for c in metered)))


def replay(page, *, pools=None, observations=(), limits=(), usage=None):
    _require(page["format"] == "order_turns.v1" and _number(page["omitted"]))
    bindings = verified_pools([] if pools is None else pools)
    sources = {_source_key(s): s for s, _ in bindings}
    keys = {h["key"] for t in page["turns"] for h in t["heads"]}
    keys.update(t["move_once"]["key"] for t in page["turns"] if "move_once" in t)
    facts = _evidence(observations, limits, keys)
    identities, claims, selections = {}, {}, []
    streak, hard_streak, decisions = {}, {}, []
    previous = 0
    for turn in page["turns"]:
        now, attempt, actual = turn["at_ms"], turn["attempt"], turn["actual"]
        _require(_number(now) and previous <= now and attempt not in claims)
        previous = now
        heads = {h["key"]: h for h in turn["heads"]}
        _require(0 < len(heads) == len(turn["heads"]) == len({h["instance"] for h in heads.values()}))
        # Keep the original queue heads as the comparison group. A scoped
        # manager preference changes the observed claim, never its baseline.
        shifted = turn.get("move_once")
        if shifted is not None:
            first = turn["heads"][0]
            _require(actual == shifted["key"] and actual not in heads
                     and shifted["instance"] == first["instance"] and shifted["project"] == first["project"]
                     and shifted["owner"] != first["owner"] and shifted["order"] != first["order"])
            selected = shifted
        else:
            _require(actual in heads)
            selected = heads[actual]
        selections.append(selected)
        # An appointment or seat change produces a new key in the recorder.
        # Never carry evidence or waiting time over a contradictory export.
        observed = {**heads, actual: selected}
        for key, h in observed.items():
            identity = tuple(h[k] for k in ("instance", "project", "order", "version", "owner", "source"))
            _require(identities.setdefault(key, identity) == identity)

        def current(key):
            return next((f for f in facts.get(key, ()) if f["from_ms"] <= now < f["until_ms"]), {})

        def pool(source, provider, start, until=None):
            if until is not None and now >= until:
                return None, "unknown"
            return _pool(bindings, sources.get(source), provider, {"run_start": start, "run_end": now})

        # Only previously captured claims with a single confirmed binding
        # throughout the interval can prove that another pool is independent.
        active = turn["active"]
        _require(active is None or isinstance(active, list))
        owners = {h["owner"] for h in observed.values()}
        busy = []
        for other in active or ():
            if other not in claims:
                busy.append(None)
                continue
            owner, *binding = claims[other]
            _require(owner not in owners)  # The scanner already excludes busy people.
            busy.append(pool(*binding)[0])
        claimed = current(actual)
        claims[attempt] = (selected["owner"], selected["source"],
                           claimed.get("provider"), now, claimed.get("until_ms"))
        rows = []
        next_streak = {}
        for index, (key, h) in enumerate(heads.items()):
            _require(type(h["preflight"]) is bool and _number(h["waits"]))
            f = current(key)
            group, basis = pool(h["source"], f.get("provider"), now)
            backoff = max((l["until_ms"] for l in limits if l["from_ms"] <= now < l["until_ms"]
                           and (group is None or l["pool"] in (None, group))), default=None)
            reason = None
            if h["preflight"]:
                reason = "preflight_required"
            elif not f.get("available", True):
                reason = "unavailable"
            elif basis == "conflict":
                reason = "conflicting_pool"
            elif backoff is not None:
                reason = "rate_limited"
            elif active is None or None in busy or (group is None and busy):
                reason = "unresolved_load"
            elif group in busy:
                reason = "shared_pool_busy"
            first, skips = streak.get(key, (now, 0))
            risk = f.get("last_safe_ms")
            risk = risk if risk is not None and risk <= now else None
            # Deadline risk changes rank, not eligibility. A candidate that
            # loses to a more urgent claim still yielded this turn.
            if reason:
                skips = 0
            if not reason and key != actual:
                next_streak[key] = (first, skips + 1)
            rows.append(dict(key=key, project=h["project"], order=h["order"], owner=h["owner"],
                             version=h["version"], position=index, reason=reason, pool=group,
                             backoff_until_ms=backoff, waits=h["waits"], risk_ms=risk,
                             alternatives=f.get("alternatives"), skips_before=skips,
                             observed_wait_ms=now-first if not reason else None,
                             acceptance=[f["accepted"], f["reviewed"]] if "accepted" in f else None))
        streak = next_streak
        suggested = _rank(rows)
        # Only a competing, stricter deadline can force this candidate to wait.
        hard_streak = {r["key"]: hard_streak.get(r["key"], 0) + 1 for r in rows
                       if r["key"] in streak and r["reason"] == "hard_deadline"}
        conflict = [r["key"] for r in rows if streak.get(r["key"], (0, 0))[1] == 3]
        reason = ("no_eligible_head" if suggested is None else
                  "manager_move_once" if shifted is not None else
                  "historical_rotation" if suggested != actual else None)
        decisions.append(dict(attempt=attempt, at_ms=now, valid_for="this_claim_only",
                              actual=actual, suggested=suggested, not_adopted=reason,
                              would_delay=actual if suggested and actual != suggested else None,
                              third_yield=conflict,
                              deadline_conflict=[k for k in conflict if hard_streak.get(k) == 3],
                              active=None if active is None else len(active),
                              candidates=rows))
        if shifted is not None:
            decisions[-1]["move_once"] = {k: selected[k] for k in ("project", "order", "version", "owner")}
    result = dict(mode="offline", balance=None, omitted=page["omitted"], decisions=decisions)
    # Post-claim measurements must never inform ranking or simulated load.
    if usage is not None:
        result["usage"] = _usage(page, selections, usage, sources, bindings)
    return result


if __name__ == "__main__":
    try:
        data = json.load(sys.stdin)
        result = replay(**data) if "page" in data else replay(data)
    except (ValueError, TypeError, KeyError, AttributeError):
        sys.exit("Invalid scheduling export or evidence")
    print(json.dumps(result, ensure_ascii=False, sort_keys=True))
