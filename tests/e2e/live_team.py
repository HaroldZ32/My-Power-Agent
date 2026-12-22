"""Opt in with --live --max-calls N. Uses a logged-in Codex and model quota.

Create a fictional local countdown example. No prompts are sent after goal
admission. The grant is the hard execution limit. The observer only reads
disposable records, never selects a reply or writes an acceptance decision.
"""
import argparse
from collections import Counter, defaultdict
import contextlib
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import tempfile
import time

from roadmap_lab import Lab, REPO, nonce

TEAM = ("8541", "8542", "8543")
FILES = {
    "API.md": (
        "# Sign-in banner\n\nThe status service returns wait_seconds (integer seconds).\n"
        "The client calls login.countdown(status) to render a label.\n"
    ),
    "status.py": (
        '"""Current status provider for the offline sign-in demo."""\n'
        "def sample():\n"
        '    return {"delay_ms": 2501}\n'
    ),
    "login.py": (
        '"""Render a retry label without any side effects."""\n'
        "def countdown(status):\n"
        '    return "Retry in %ds" % status["wait_seconds"]\n'
    ),
    "test_login.py": (
        "import unittest\nfrom login import countdown\n\n\n"
        "class LabelTests(unittest.TestCase):\n"
        "    def test_label(self):\n"
        '        self.assertEqual(countdown({"wait_seconds": 12}), "Retry in 12s")\n'
    ),
}
GOAL = ("Fix the offline sign-in banner. It crashes on the built-in example from our current "
        "provider. Show the correct whole seconds remaining while keeping existing callers working.")
CRITERIA = ("The built-in example must display 'Retry in 3s'. Round positive fractions up. "
            "Zero displays 'Retry in 0s'. Preserve the documented format and old test. "
            "Add regression tests in test_login.py. No dependencies, no network. "
            "Evidence must explain the cause, include before/after and actual unittest results. "
            "The leader must review the file changes and a non-author must independently run "
            "the suite on the integrated version before final submission.")
TOOL_NAMES = ("whoami", "project_info", "project_work", "project_candidate", "project_snapshot",
              "project_context", "project_peers", "exec_command", "shell_command", "apply_patch",
              "tool_search", "write_stdin", "update_plan", "view_file", "list_dir", "read_file")


WATCHED_ERRORS = ("snapshot_unavailable", "invalid_work_result", "integration_not_selected",
                  "stale_child_review", "work_preview_changed", "run_submission_locked",
                  "invalid_integration_selection", "integration_delivery_mismatch",
                  "stale_child_question", "independent_verification_required")


def fingerprint(value):
    return value[:10] if isinstance(value, str) and re.fullmatch("[a-f0-9]{16,128}", value) else None


def count_exec(count, text):
    # Codex may group multiple calls in a single code-mode item. Count
    # invocations, not tool descriptions in the plan or a search response.
    targets = re.split(r"\btools\.(?:mcp__agent_channel__)?([a-z_]+)\s*\(", text)
    count["exec"] += 1
    # The JS often constructs its command in a variable before the call.
    # Classify a group once and separately check the harness test output.
    if "exec_command" in targets[1::2] or "shell_command" in targets[1::2]:
        for word in ("unittest", "status.py", "API.md", "login.py", "sample("):
            if word in text:
                count["command." + word] += 1
    for name, args in zip(targets[1::2], targets[2::2]):
        if name not in TOOL_NAMES:
            count["other"] += 1
            continue
        if name in ("project_candidate", "project_work"):
            action = re.search(r"""['"]?\baction['"]?\s*:\s*['"](diff|tree|file|evidence|preview|confirm|progress|read|receipt)['"]""", args)
            if action:
                name += "." + action.group(1)
        count[name] += 1


def observe_sessions(folder):
    """Only count known tool names and operations, never persist arguments."""
    calls = defaultdict(Counter)
    usage = Counter()
    for path in folder.glob("**/runtime/codex/*/captain/sessions/**/rollout-*.jsonl"):
        owner = path.relative_to(folder).parts
        owner = owner[owner.index("codex")+1]
        if owner not in TEAM:
            continue
        count = calls[owner]
        total = {}
        with path.open() as events:
            for line in events:
                event = json.loads(line)
                data = event.get("payload", {})
                if data.get("type") == "token_count":
                    total = (data.get("info") or {}).get("total_token_usage") or total
                if data.get("type") in ("function_call_output", "custom_tool_call_output"):
                    output = str(data.get("output", ""))
                    for code in WATCHED_ERRORS:
                        if code in output:
                            count["observed." + code] += 1
                    if re.search(r"Ran \d+ tests? in ", output):
                        for result in ("OK", "FAILED"):
                            if result in output:
                                count["unittest." + result] += 1
                if data.get("type") not in ("function_call", "custom_tool_call"):
                    continue
                raw_name = data.get("name", "").rsplit("__", 1)[-1]
                if raw_name == "exec" and isinstance(data.get("input"), str):
                    count_exec(count, data["input"])
                    continue
                name = raw_name if raw_name in TOOL_NAMES else "other"
                args = data.get("arguments")
                try:
                    args = json.loads(args) if isinstance(args, str) else args
                except ValueError:
                    args = None
                if isinstance(args, dict):
                    action = args.get("action")
                    if name in ("project_candidate", "project_work") and action in (
                            "diff", "tree", "file", "evidence", "preview", "confirm", "progress",
                            "read", "receipt"):
                        name += "." + action
                    if name in ("exec_command", "shell_command"):
                        cmd = args.get("cmd") or args.get("command") or ""
                        for word in ("unittest", "status.py", "API.md", "login.py", "sample("):
                            if word in cmd:
                                count["command." + word] += 1
                count[name] += 1
        for field in ("input_tokens", "cached_input_tokens", "output_tokens", "total_tokens"):
            if isinstance(total.get(field), int):
                usage[field] += total[field]
    print("Codex tool calls", json.dumps(calls, sort_keys=True))
    print("Reported usage", json.dumps(usage, sort_keys=True))
    return calls


def observe_receipts(root, cap):
    dbpath = root / "state/mailbox.sqlite3"
    with contextlib.closing(sqlite3.connect(dbpath.as_uri()+"?mode=ro", uri=True)) as db:
        runs = db.execute("""
            SELECT w.owner, w.id, e.host->>'version', e.session->>'model',
                   e.mcp_protocol, w.result->>'action', w.ended_ms IS NOT NULL,
                   s.phase, s.output, w.result->>'error'
            FROM work_runs w JOIN run_environments e ON w.id=e.run
            LEFT JOIN snapshot_runs s ON w.id=s.run ORDER BY w.rowid""").fetchall()
        for owner, run, version, model, protocol, action, ended, phase, output, error in runs:
            print("Run", owner, fingerprint(run), version, model, protocol,
                  action if action in ("wait", "submit", "scope.request") else "other",
                  "finished" if ended else "in progress", phase, fingerprint(output),
                  (error if re.fullmatch(r"[a-z_]{1,72}", error) else "diagnostic") if error else "")
        inspections = db.execute(
            "SELECT response->>'review_ref' FROM work_log WHERE actor='inspection' ORDER BY rowid"
        ).fetchall()
        confirmations = db.execute(
            "SELECT kind,receipt->>'status' FROM work_interactions ORDER BY rowid"
        ).fetchall()
        print("Inspection receipts", [fingerprint(r[0]) for r in inspections])
        print("Work receipts", confirmations)
        print("Host claims", len(runs), "of at most", cap)
        assert len(runs) <= cap
        return len(inspections), runs


def admit(lab, limit):
    lab.new_project("a", FILES)
    for agent in TEAM:
        lab.spawn(agent)
        lab.write(action="join", agent=agent, harness="codex")
    lab.write(action="leader", agent=TEAM[0])
    goal = lab.write(action="create", scope="Offline sign-in display", outcome=GOAL,
                     acceptance=CRITERIA, write_paths=["login.py", "test_login.py"],
                     require_independent=True, draft=True)
    board = lab.board()
    assert not board["automatic"] and not board.get("runtime_errors")
    params = dict(expected_instance=board["instance"], goal=goal["id"], max_calls=limit,
                  deadline_ms=int(time.time()*1000)+1_800_000, children="scope", meetings=False)
    plan = lab.work(action="grant.preview", **params)
    assert plan["step"] == "authorize" and plan["max_calls"] == limit
    grant = lab.work(action="grant.apply", request_id=nonce(), review_id=plan["review_id"], **params)
    assert grant["state"] == "active"
    print("Admitted temporary project. One goal, scoped children, no meetings,", limit, "claims maximum.",
          flush=True)
    return board["instance"]


def watch(lab, instance):
    deadline = time.monotonic() + 2100
    last, quiet = None, None
    while time.monotonic() < deadline:
        grant = lab.work(action="grant.list", expected_instance=instance)["grants"][0]
        b = lab.board()
        state = [(o["owner"], o["state"]) for o in b["orders"]]
        summary = grant["state"], grant["remaining"], state
        if summary != last:
            print("Observed", *summary, flush=True)
            last = summary
        if b["active_runs"] or grant["in_flight"]:
            quiet = None
        elif grant["state"] != "active":
            return b
        elif quiet is None:
            quiet = time.monotonic()
        elif time.monotonic()-quiet > 30:
            return b
        time.sleep(2)
    return lab.board()


def audit(b, runs, opened, calls):
    for o in b["orders"]:
        evidence = str(o.get("result", "")) + " " + str(o.get("note", ""))
        markers = [k for k in ("delay_ms", "wait_seconds", "unittest", "KeyError", "API.md",
                                "status.py", "Retry in 3s", "integration_id", "test_login.py")
                   if k in evidence]
        print("Evidence markers", o["owner"], o["state"], markers)
    parent, *children = b["orders"]
    assert parent["state"] == "SUBMITTED", "goal not submitted"
    assert all(run[2] and run[3] and run[4] and run[6] for run in runs), "missing version or closure"
    integrated = parent["integration"]
    check, = [o for o in children if o["id"] == integrated["check_id"]]
    assert check["state"] == "ACCEPTED" and check["integration_check"]["passed"]
    authors = {o["owner"] for o in children if o.get("write_paths") and o["state"] == "ACCEPTED"}
    assert authors and check["owner"] not in authors and TEAM[0] not in authors
    assert parent["snapshot_base"] == integrated["snapshot_id"] == check["integration_check"]["snapshot_id"]
    assert integrated["verification"]["independent"] and integrated["verification"]["passed"]
    assert integrated["verification"]["run"] == check["delivery_run"]
    assert opened >= 2
    leader = calls[TEAM[0]]
    assert leader["project_candidate.file"] or leader["project_candidate.diff"], "no source review"
    assert any(calls[owner]["command.status.py"] or calls[owner]["command.sample("]
               or calls[owner]["project_candidate.file"] for owner in authors), "no provider inspection"
    assert calls[check["owner"]]["command.unittest"], "independent test execution missing"
    assert calls[check["owner"]]["unittest.OK"], "no passing unittest output"
    assert any("delay_ms" in o.get("result", "") and "wait_seconds" in o.get("result", "")
               for o in children if o["owner"] in authors), "no evidence of contract investigation"
    print("Independent verification", check["owner"], fingerprint(check["delivery_run"]),
          "candidate", fingerprint(check["integration_check"]["snapshot_id"]))
    print("J5 verified. The leader submitted this goal. No user decision was supplied by the script.")


def run(home, cap):
    lab = Lab(home)
    codex = shutil.which("codex")
    assert codex, "install Codex first"
    source = Path(os.getenv("CODEX_HOME") or Path.home()/".codex")
    assert (source / "auth.json").is_file(), "log in to Codex first"
    # Use the normal host adapter, in its own disposable home. Only the
    # standard Codex login and safe model/provider settings are inherited.
    lab.env.update(MPA_CODEX_BIN=codex, MPA_CODEX_SOURCE_HOME=str(source.resolve()),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
    with lab.serve():
        instance = admit(lab, cap)
        board = watch(lab, instance)
    opened, runs = observe_receipts(home, cap)
    calls = observe_sessions(home / "data/work-hosts")
    audit(board, runs, opened, calls)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("--max-calls", type=int, choices=range(1, 21), required=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("The live exercise requires Python assertions. Run without -O.")
    with tempfile.TemporaryDirectory(prefix="mpa-team-") as folder:
        run(Path(folder), args.max_calls)
