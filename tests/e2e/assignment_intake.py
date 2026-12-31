"""Opt-in real M79 private intake, with independently generated turns.

The operator checks the intended facts separately before each input. Only
the verbatim line reaches the home terminal. Compare the actual displayed
answer and each affected reference with those facts. This driver never
supplies a reply, approves a request, or retries an incomplete conversation.
"""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import sys
import time

from harness_profiles import REPO
from home_delivery import prepare
from order_dispatch import sandbox
from project_protocol import records
from terminal_lab import Terminal


def observe(lab, after):
    return dict(
        turns=records(lab, """SELECT seq,status,body->>'reason',body->>'answer',body->>'text'
                      FROM personal_turns WHERE seq>? ORDER BY seq""", after),
        calls=records(lab, """SELECT c.tool,c.result->>'state',c.result->>'reason'
                      FROM chat_calls c JOIN personal_turns t ON t.request_id=c.turn
                      WHERE t.seq>? ORDER BY c.seq""", after),
        decisions=records(lab, "SELECT kind,state FROM chat_requests"),
        assignments=records(lab, """SELECT a.id,a.operation_id,r.revision,r.kind,r.intent,
                             r.project,r.goal,r.constraints_json,r.paused,b.state,b.version
                             FROM assignments a JOIN assignment_revisions r
                             ON a.id=r.assignment_id AND a.revision=r.revision
                             LEFT JOIN assignment_outbox b ON b.assignment_id=a.id AND b.kind='advance'
                             ORDER BY a.seq"""),
        mappings=records(lab, """SELECT assignment_ref,operation_id FROM dispatch_call_items
                          WHERE protocol=3 ORDER BY rowid"""),
        effects={name: records(lab, f"SELECT count(*) FROM {name}")[0][0] for name in (
            "assignment_plans", "assignment_attempts", "dispatch_items", "order_dispatch",
            "work_runs", "chat_open_matters", "secretary_matters")},
    )


def check(previous, state, change):
    assert not state["decisions"] and not any(state["effects"].values()), state
    assignments = state["assignments"]
    assert sorted((a[0], a[1]) for a in assignments) == sorted(state["mappings"])
    assert all(a[9] == "done" and a[10] >= a[2] for a in assignments)
    before = {row[0]: row for row in previous["assignments"]}
    assert before.keys() <= {a[0] for a in assignments}
    changed = []
    for row in assignments:
        if row[0] in before:
            old = before[row[0]]
            assert row[1] == old[1]
            if row[2] == old[2]:
                assert row == old
                continue
            assert row[2] == old[2] + 1
        else:
            assert row[2] == 1
        changed.append(row[3])
    assert sorted(changed) == sorted(change), (changed, change)


def run(args):
    codex = shutil.which("codex")
    if not codex:
        raise SystemExit("Codex executable not found on PATH")
    with ExitStack() as stack:
        fd = os.open(args.report, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        log = stack.enter_context(os.fdopen(fd, "w", encoding="utf-8"))
        lab = sandbox(stack)
        lab.env.update(MPA_CODEX_BIN=codex,
                       MPA_CODEX_SOURCE_HOME=str(args.product_home.resolve()),
                       MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
        stack.enter_context(lab.serve())
        prepare(lab, "snapshot", args.model)
        previous = observe(lab, 0)
        after = 0
        for step, change in enumerate((["create", "create"], ["revise"], ["withdraw"]), 1):
            # Closing and reopening the terminal must not discard the context.
            with Terminal(lab).open(args.language, width=134, height=46) as tty:
                text = input(f"Turn {step}, reviewed independently generated line > ")
                if not text.strip() or text != text.strip() or not text.isprintable() or text.startswith("/"):
                    raise ValueError("a single printable line is required")
                start = time.monotonic()
                tty.say(text)
                while True:
                    state = observe(lab, after)
                    elapsed = time.monotonic() - start
                    turns = state["turns"]
                    if elapsed >= 60 or state["decisions"] or any(state["effects"].values()):
                        break
                    if turns and (turns[0][1] == "interrupted" or (
                            turns[0][1] == "done" and all(r[9] == "done" for r in state["assignments"]))):
                        break
                    time.sleep(.1)
                print(json.dumps(dict(step=step, elapsed=elapsed, **state), ensure_ascii=False),
                      file=log, flush=True)
                print(round(elapsed, 3), state, flush=True)
                assert elapsed < 60 and len(turns) == 1
                after, status, _, answer, actual = turns[0]
                assert status == "done" and actual == text and answer
                check(previous, state, change)
                view = lab.api("secretary", action="personal.assignments")
                assert {a["assignment_ref"] for a in view["items"]} == {
                    a[0] for a in state["assignments"] if a[3] != "withdraw"}
                print(tty.run("capture-pane", "-p"), file=log, flush=True)
                previous = state


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("--reviewed", action="store_true", required=True)
    parser.add_argument("--product-home", type=Path, required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--language", choices=["zh", "en"], default="zh")
    parser.add_argument("--report", type=Path, required=True)
    if not __debug__ or not sys.stdin.isatty():
        parser.error("run interactively with assertions enabled")
    run(parser.parse_args())
