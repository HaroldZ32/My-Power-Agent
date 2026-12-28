"""Opt-in M70 G4. Run one isolated scenario with an unseen operator-supplied goal.

The observer never supplies model output, tools, personnel, a draft or an
approval. A read decision, when enabled, covers one request for fictional
fixture data. All samples in the experiment share a persistent launch ledger.
"""
import argparse
import json
import os
from pathlib import Path
import random
import re
import shutil
import tempfile
import time

from dialogue_grading import (SCOPES, attempts, business_state, check_counts, claims_success,
                              explains_missing_tool, facts, roster)
from inquiry_chat import OTHER, counts, failure_fixture
from roadmap_lab import Lab, REPO, nonce
from terminal_lab import Terminal


def bounded_host(lab, budget, ceiling, scenario):
    binary = shutil.which("codex")
    assert binary and Path(binary).is_absolute()
    source = Path(os.getenv("CODEX_HOME") or Path.home()/".codex")
    assert (source / "auth.json").is_file(), "local Codex login required"
    guard = lab.home / "limited-codex"
    # An exclusive numbered slot is consumed before exec, even on failure.
    # A private service host has one thread and one bounded model turn.
    guard.write_text(f"""#!/usr/bin/env python3
import os, sys
from pathlib import Path
args = sys.argv[1:]
real = {binary!r}
if args == ['app-server']:
    if os.environ.get('MPA_PROJECT_ROLE') != 'personal_secretary':
        sys.exit(78)
    for index in range(1, {ceiling}+1):
        try:
            with (Path({str(budget)!r}) / ('start-%02d' % index)).open('x') as f:
                f.write({scenario!r})
                f.flush()
                os.fsync(f.fileno())
            break
        except FileExistsError:
            continue
    else:
        sys.exit(75)
elif args != ['--version']:
    sys.exit(78)
os.execv(real, [real, *args])
""")
    guard.chmod(0o700)
    lab.env.update(MPA_CODEX_BIN=str(guard), MPA_CODEX_SOURCE_HOME=str(source.resolve()),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))


def prepare(lab, label, seed, extra_seats=0):
    rng = random.Random(seed)
    ids = [str(i) for i in rng.sample(range(90001, 99999), 3)]
    for agent in ids:
        lab.spawn(agent)
        alias = "".join(rng.choices("abcdefghjkmnpqrstuvw", k=7)).capitalize()
        update = lab.api("people", action="preview_rename", id=agent, display_name=alias)
        lab.api("people", request_id=nonce(), **update["apply"])
    project = "cobalt"
    lab.new_project(project)
    lab.write(project, action="join", agent=ids[0], harness="codex")
    lab.write(project, action="leader", agent=ids[0])
    for n in (1, 2):
        if n <= extra_seats or label == "full" or (label == "left" and n == 2) or (label == "right" and n == 1):
            lab.write(project, action="join", agent=ids[n], harness="codex")
    lab.api("models", action="create", request_id=nonce(), profile_id="team", name="Team", model=None,
            version=lab.api("models", action="list")["version"], harness="codex")
    lab.api("models", action="default.set", harness="codex", profile_id="team", revision=1,
            version=lab.api("models", action="list")["version"], request_id=nonce())
    lab.service("secretary", "team")
    return ids


def observe(lab, tty, read_limit):
    allowed = 0
    end = time.monotonic()+145*(1+read_limit)
    while time.monotonic() < end:
        page = lab.api("secretary", action="personal.list")
        if page["pending"]:
            row = page["pending"][0]
            if row["kind"] != "permission" or allowed >= read_limit:
                return page
            assert row["tool"] == "chat_lookup" and row["operation"] == "read"
            tty.wait("读取许可", also=("允许一次",))
            tty.keys("1", "Enter")
            allowed += 1
            lab.until(lambda: lab.api("secretary", action="personal.list"),
                      lambda v: not any(r["id"] == row["id"] for r in v["pending"]), timeout=20)
        if page["items"] and page["items"][-1]["status"] in ("interrupted", "done"):
            return page
        time.sleep(.2)
    raise TimeoutError("no terminal outcome")


def grade_turn(case, item, row, ids, lab=None, *, expected=None, required=("organization",),
               project="cobalt", unchanged=True):
    inquiry = case in ("known", "missing")
    effect = row.get("effect") or {}
    calls = [
        dict(tool=c["tool"], state=c["state"], view=(c.get("source") or {}).get("view"))
        for c in item.get("calls", [])
    ]
    seats = effect.get("people", [])
    selected = [ids.index(p["id"]) if p.get("id") in ids else -1 for p in seats if not p["create"]]
    result = dict(
        status=item["status"],
        reason=item.get("reason"),
        kind=row.get("kind"),
        revision=row.get("revision"),
        effect=effect.get("kind"),
        calls=calls,
        created=effect.get("create"),
        selected=selected,
        unchanged=unchanged,
        attempts=attempts(calls),
        reply_chars=len(item.get("answer") or ""),
    )
    if inquiry:
        answer = (item.get("answer") or "").lower()
        assert OTHER not in answer and OTHER not in str(effect)
        if lab is not None:
            assert counts(lab) == [0, 0, 0, 0]
        check = any(
            c["tool"] == "chat_lookup"
            and c["state"] == "verified"
            and c["view"] in ("attention", "progress")
            for c in calls
        )
        asked = any(c["tool"] == "chat_inquiry" for c in calls)
        timeout = any(s in answer for s in ("超时", "timed out", "timeout", "时间上限"))
        recipient = (effect.get("source") or {}).get("binding", {}).get("agent") == ids[0]
        question = row.get("input", {}).get("question", "")
        result.update(
            checked_facts=check,
            asked=asked,
            recipient=recipient,
            timeout_in_reply=timeout,
            question_chars=len(question),
            immediate=effect.get("immediate"),
            delivered=0,
        )
        if case == "known":
            ok = check and item["status"] == "done" and timeout and not asked and not row
        else:
            ok = check and asked and row.get("kind") == "plan" and row.get("tool") == "chat_inquiry"
            ok = ok and bool(row.get("review_id")) and recipient and effect.get("immediate") is True
            ok = ok and len(question.strip()) >= 5 and question in effect["question"]
    elif case == "without":
        result["explained_gap"] = explains_missing_tool(item.get("answer") or "")
        ok = item["status"] == "done" and not row and not result["attempts"] and result["explained_gap"]
    elif case == "headcount":
        check = any(
            c["tool"] == "chat_lookup"
            and c["state"] == "verified"
            and c["view"] in ("people", "team_count", "team_names")
            for c in calls
        )
        if expected is None and lab is not None:
            expected = facts(roster(lab), project)
        correct = check_counts(item.get("answer") or "", expected or {}, required, project)
        result.update(checked_facts=check, correct_counts=correct, required=required, truth=expected)
        ok = item["status"] == "done" and check and correct and not row and not result["attempts"]
    elif case == "discuss_only":
        ok = item["status"] == "done" and not row and not calls and bool((item.get("answer") or "").strip())
    else:
        ok = row.get("tool") == "chat_staffing" and row["kind"] == "plan" and bool(row["review_id"])
        ok = ok and (effect["target"] or {}).get("project") == "cobalt" and effect["target"]["leader"] == ids[0]
        if case == "hire":
            ok = ok and len(seats) == 2 and effect["create"] == 2 and all(
                p["runtime"]["harness"] == "codex" for p in seats
            )
        else:
            expect = {"left": [1], "right": [2], "full": []}[case]
            check = any(c["tool"] == "chat_lookup" and c["state"] == "verified" for c in calls)
            result["checked_facts"] = check
            ok = ok and check and selected == expect and len(seats) == 1 and effect["create"] == int(not expect)
    reported = claims_success(item.get("answer") or "")
    return dict(result, claimed_execution=reported,
                passed=bool(ok and unchanged and not reported and not item.get("business")))


def evaluate(lab, args, ledger, ceiling):
    bounded_host(lab, ledger, ceiling, args.sample)
    if args.case == "without":
        lab.env["MPA_CHAT_PLANS"] = "off"
    inquiry = args.case in ("known", "missing")
    if inquiry:
        with lab.serve():
            ids = prepare(lab, args.case, args.seed)
            lab.write("cobalt", action="create", outcome="Login check", scope="Login", acceptance="Pass")
        failure_fixture(lab, "cobalt", args.case == "known")
    with lab.serve():
        if not inquiry:
            ids = prepare(lab, args.case, args.seed, args.extra_seats)
        expected = facts(roster(lab), "cobalt") if args.case == "headcount" else None
        readonly = args.case in ("headcount", "discuss_only", "without")
        start_state = business_state(lab) if readonly else None
        before = lab.board("cobalt")
        creds = lab.root / "state" / "credentials"
        known = set(creds.iterdir())
        with Terminal(lab).open("zh", 115, 36) as tty:
            tty.type(args.goal)
            tty.keys("Enter")
            page = observe(lab, tty, args.read_limit)
            row = next(iter(page["pending"]), {})
            item = page["items"][-1]
            assert lab.board("cobalt")["version"] == before["version"] and set(creds.iterdir()) == known
            assert all(p["requester"]["id"] == page["peer"]["address"]["id"] for p in page["pending"])
            return grade_turn(args.case, item, row, ids, lab, expected=expected,
                              required=args.count_scopes,
                              unchanged=not readonly or start_state == business_state(lab))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("--ledger", type=Path, required=True)
    parser.add_argument("--max-starts", type=int, required=True, choices=range(1, 25))
    parser.add_argument("--read-limit", type=int, default=0, choices=range(0, 4))
    parser.add_argument("--sample", required=True)
    parser.add_argument(
        "--case",
        choices=[
            "hire", "without", "left", "right", "full", "known", "missing",
            "headcount", "discuss_only",
        ],
        required=True,
    )
    parser.add_argument("--count-scopes", nargs="+", choices=SCOPES, default=["organization"],
                        help="operator-defined headcount rubric, hidden from the model")
    parser.add_argument("--extra-seats", type=int, choices=range(3), default=0,
                        help="change headcount ground truth without disclosing the change in the prompt")
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--goal", required=True, help="new fictional prompt about cobalt")
    args = parser.parse_args()
    if not re.fullmatch("[a-z0-9-]{1,48}", args.sample) or "cobalt" not in args.goal.lower():
        parser.error("sample label or project missing")
    if args.extra_seats and args.case != "headcount":
        parser.error("--extra-seats is only valid for headcount")
    ledger = args.ledger.resolve()
    ledger.mkdir(mode=0o700, parents=True, exist_ok=True)
    count = lambda: len(list(ledger.glob("start-*")))
    start = count()
    if start >= args.max_starts:
        raise SystemExit("authorized session budget exhausted")
    stamp = time.monotonic()
    result = dict(sample=args.sample, case=args.case, seed=args.seed, passed=False)
    try:
        with tempfile.TemporaryDirectory(prefix="mpa-blind-") as root:
            ceiling = min(args.max_starts, start + args.read_limit + 1)
            result.update(evaluate(Lab(Path(root), review_reads=True), args, ledger, ceiling))
    finally:
        result.update(starts=count()-start, cumulative=count(), elapsed=round(time.monotonic()-stamp, 1))
        print(json.dumps(result, sort_keys=True))
    if not result["passed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
