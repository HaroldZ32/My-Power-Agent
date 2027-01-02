"""Check W26 one-claim decisions against W24/W25 observations for experiment D.

Stdin and stdout only. Preserve the separately recorded pre-claim links. Neither
the host logs nor the original manager receipts belong in the resulting report.
"""
from argparse import ArgumentParser
import json
import sys

from attempt_usage import ORDER_ID
from paired_evidence import fields, hex_id, identifiers, number, report, require, unique_keys
from schedule_replay import replay


def _same(a, b):
    # JSON booleans and numbers compare equal in Python. A receipt must retain
    # the original types as well as the complete proposed effect.
    return json.dumps(a, sort_keys=True, allow_nan=False) == json.dumps(b, sort_keys=True, allow_nan=False)


def _head(plan, head, candidate):
    for key in ("project", "instance", "owner"):
        require(type(head[key]) is str and head[key])
    require(ORDER_ID.fullmatch(head["order"]) and hex_id(head["key"], (64,)))
    require(head["source"] is None or hex_id(head["source"], (64,)))
    require(number(head["version"], 1) and number(candidate["version"], 1))
    require(all(candidate[k] == head[k] for k in ("project", "order", "version")))
    board = plan["boards"][head["project"]]
    require(board["instance"] == head["instance"] and number(board["version"], 1))


def _cross(plan, turn, grant):
    require(plan["next"] in ("local_delegation", "next_claim"))
    require("move_once" not in turn and len(turn["heads"]) == 2)
    first, chosen = turn["heads"]
    require(turn["actual"] == chosen["key"] and first["project"] != chosen["project"])
    pair = plan["candidate"]
    require(first["owner"] == chosen["owner"] == pair["owner"])
    require(grant["status"] == "active" and hex_id(grant["review_id"], (32,)))
    require(grant["effect"] == "manager_may_prefer_either_new_head_once")
    require(number(grant["expires_ms"], 1))
    scope = grant["scope"]
    require(scope["strategy"] == "shared_heads_once" and _same(scope["claims"], 1))
    require(scope["owner"] == pair["owner"] and scope["manager"] == plan["agent"])
    require(_same(scope["epoch"], plan["epoch"]))
    require(scope["instances"] == sorted([first["instance"], chosen["instance"]]))
    projects = {p["instance"]: p for p in scope["projects"]}
    require(len(projects) == len(scope["projects"]) == 2)
    for head, request in ((first, pair["deferred"]), (chosen, pair["preferred"])):
        _head(plan, head, request)
        require(request["phase"] == "ready" and request["instance"] == head["instance"])
        project = projects[head["instance"]]
        for key in ("project", "appointment", "leader", "leader_term"):
            require(type(project[key]) is str and project[key] and project[key] == request[key])
    return chosen


def _move(plan, turn):
    require(plan["next"] == "next_project_claim")
    first, chosen = turn["heads"][0], turn["move_once"]
    candidate = plan["candidate"]
    # replay() also checks that this replacement was not an original head.
    require(first["order"] == candidate["before"] and first["owner"] != chosen["owner"])
    require(candidate["owner"] == chosen["owner"] and turn["actual"] == chosen["key"])
    _head(plan, chosen, candidate)
    return chosen


def _check(plan, receipt, page, usage, grant, window):
    require(plan["status"] == "suggestion" and plan["choice"] in ("move_once", "cross_once"))
    require(hex_id(plan["proposal_id"], (32,)) and hex_id(receipt["attempt"], (32,)))
    require(number(plan["epoch"], 1) and type(plan["agent"]) is str and plan["agent"])
    require(not {"attempt", "mode", "version", "applied_ms"}.intersection(plan))
    cross = plan["choice"] == "cross_once"
    applied = receipt["applied_ms"]
    require(number(applied, 1) and number(plan["reviewed_ms"], 1))
    if "expires_ms" in plan:
        require(number(plan["expires_ms"], 1) and applied < plan["expires_ms"])
    if window is not None:
        require(window[0] <= plan["reviewed_ms"] and applied <= window[1])

    # Let the existing recorder reader validate the history and W24 claim
    # binding. Its retrospective ranking cannot establish a manager decision.
    history = replay(page, usage=usage)
    attempt = receipt["attempt"]
    turns = [t for t in page["turns"] if t["attempt"] == attempt]
    if not turns:
        return "missing_turn"
    turn, = turns
    claim, = [c for c in history["usage"]["claims"] if c["attempt"] == attempt]
    if claim["join"] != "matched":
        return "claim_" + claim["join"]
    row, = [r for r in usage["attempts"] if r["attempt"] == attempt]
    require(plan["reviewed_ms"] <= turn["at_ms"] <= row["run_started_ms"] <= row["started_ms"] <= applied)
    require(all(t is None or applied <= t for t in (row["ended_ms"], row["run_ended_ms"])))
    if cross:
        if grant is None:
            return "missing_grant"
        chosen = _cross(plan, turn, grant)
        require(applied < grant["expires_ms"])
    else:
        require(grant is None)
        chosen = _move(plan, turn)
    # Shift::applied receives b.version, not the order revision. The latter
    # is checked independently by replay() through the immutable claim_key.
    version = plan["boards"][chosen["project"]]["version"]
    expected = dict(plan, status="applied", next="leader", attempt=attempt,
                    mode="automatic_cross_once" if cross else "automatic_once",
                    applied_ms=applied, version=version + 1)
    require(_same(receipt, expected))
    return "matched"


def check_claim(*, suggestion=None, receipt=None, page=None, usage=None, grant=None, window=None):
    """Check only adoption. A matched claim need not have produced usable work."""
    try:
        if receipt is None:
            return "missing_receipt"
        if receipt["status"] in ("suggestion", "stale"):
            require(not {"attempt", "mode", "applied_ms"}.intersection(receipt))
            return "not_applied"
        require(receipt["status"] == "applied")
        if suggestion is None or page is None or usage is None:
            return "incomplete"
        return _check(suggestion, receipt, page, usage, grant, window)
    except KeyError:
        return "incomplete"
    except (TypeError, ValueError, IndexError, AttributeError):
        return "conflict"


def _index(rows, required, optional):
    require(type(rows) is list)
    for row in rows:
        fields(row, required, optional)
    identifiers([r["adoption"] for r in rows])
    return {r["adoption"]: r for r in rows}


def audit(manifest, runs, digest, before=None, after=None):
    """Join separate observations without adding raw identifiers to paired.v1."""
    require(manifest["experiment"] == "D")
    report(manifest, runs, digest)  # Validate even references that will lose credit.
    candidates = {r["pair"]: r for r in runs if r["side"] == "candidate"}
    references = identifiers([r["adoption"] for r in candidates.values() if r.get("adoption") is not None])
    links = _index([] if before is None else before, "adoption pair run state origin", "suggestion")
    proofs = _index([] if after is None else after, "adoption", "receipt page usage grant")
    require(links.keys() <= references and proofs.keys() <= references)
    for key, link in links.items():
        require(all(number(link[n], 1) for n in ("pair", "run", "state")))
        run = candidates[link["pair"]]
        require((key, link["run"], link["state"]) == (run["adoption"], run["id"], run["state"]))
        require(link["origin"] in ("observed", "protocol", "fault", "loopback_fixture"))

    # W28 windows may overlap. No renumbering can make a proposal, grant
    # or actual attempt reusable in another pair, even with another run ID.
    seen = {}
    checks, credited = [], set()
    for pair in manifest["pairs"]:
        run = candidates.get(pair["id"])
        key = run.get("adoption") if run else None
        link, proof = links.get(key, {}), proofs.get(key, {})
        for record in (link.get("suggestion"), proof.get("receipt"), proof.get("grant")):
            if record is not None:
                require(type(record) is dict)
                for field in ("attempt", "proposal_id", "review_id"):
                    if record.get(field) is not None:
                        identity = field, record[field]
                        require(seen.setdefault(identity, key) == key)
        if run is None:
            status = "missing_run"
        elif key is None:
            status = "missing_reference"
        elif not link:
            status = "missing_link"
        else:
            status = check_claim(suggestion=link.get("suggestion"), receipt=proof.get("receipt"),
                                 page=proof.get("page"), usage=proof.get("usage"), grant=proof.get("grant"),
                                 window=(run["start_ms"], run["start_ms"] + run["elapsed_ms"]))
        origin = link.get("origin")
        if status == "matched" and origin == manifest["scope"] == "observed":
            credited.add(key)
        checks.append(dict(pair=pair["id"], origin=origin, status=status, credited=key in credited))

    # Keep every goal, failure, timing and stop condition. An unsupported
    # adoption loses only its reference, so the ordinary D guard still applies.
    checked = [r.copy() for r in runs]
    for row in checked:
        if row.get("adoption") not in credited:
            row.pop("adoption", None)
    return dict(checks=checks, paired=report(manifest, checked, digest))


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--digest", required=True, help="previously frozen paired.v1 manifest SHA-256")
    args = parser.parse_args()
    try:
        data = json.load(sys.stdin, object_pairs_hook=unique_keys)
        fields(data, "manifest runs", "before after")
        print(json.dumps(audit(**data, digest=args.digest), sort_keys=True, allow_nan=False))
    except (TypeError, ValueError, KeyError, AttributeError, IndexError, RecursionError):
        sys.exit("Invalid or conflicting decision evidence")
