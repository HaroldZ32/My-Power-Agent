"""Opt-in real private handoff, isolated Codex profiles, no scripted model.

Supply one freshly generated, independently reviewed request to have the
manager plan staffing for empty project a. No order or file change is allowed.
Dismissal is an explicit admin action at the persisted send fence.
"""
import argparse
import json
import os
import shutil
import time
from contextlib import ExitStack
from pathlib import Path

from assignment_intake import observe
from harness_profiles import REPO
from order_dispatch import sandbox
from project_protocol import LEADER, MANAGER, records
from terminal_lab import Terminal


def observe_plan(lab):
    state = observe(lab, 0)
    state.update(
        attempts=records(lab, """SELECT a.manager,a.manager_epoch,a.sent_ms,a.revoked_ms,
            a.receipt,h.phase,h.permit_ms,h.process_ref IS NOT NULL,h.exit_evidence
            FROM assignment_attempts a JOIN assignment_hosts h USING(attempt_id)
            ORDER BY a.created_ms"""),
        notices=records(lab, """SELECT state,receipt->>'inbox' FROM assignment_outbox
                          WHERE kind='notify'"""))
    return state


def no_work(lab, state):
    for key in ("dispatch_items", "order_dispatch", "work_runs"):
        assert state["effects"][key] == 0, state
    assert not lab.board()["orders"]
    assert not state["decisions"], state


def run(args):
    codex = shutil.which("codex")
    if not codex:
        raise SystemExit("Codex executable not found")
    with ExitStack() as stack:
        fd = os.open(args.report, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        log = stack.enter_context(os.fdopen(fd, "w", encoding="utf-8"))
        lab = sandbox(stack)
        lab.env.update(MPA_CODEX_BIN=codex,
                       MPA_CODEX_SOURCE_HOME=str(args.product_home.resolve()),
                       MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))

        def record(**data):
            print(json.dumps(data, ensure_ascii=False), file=log, flush=True)

        def status():
            return lab.api("secretary", action="status")["version"]

        def alerts():
            return lab.api("secretary", action="personal.list")["assignment_alerts"]

        files = {"answer.py": "value = 0\n", "check.py": "import answer\nassert answer.value == 42\n"}
        with lab.serve():
            lab.new_project("a", files)
            if not lab.board()["enabled"]:
                lab.write(action="enable")
            assert not lab.board().get("leader")
            lab.api("secretary", action="access", version=status(), project="a",
                    instance=lab.board()["instance"], enabled=True)
            lab.spawn(MANAGER)
            for role in (["secretary"] if args.mode == "offline" else ["secretary", "manager"]):
                lab.api("secretary", action="profile", role=role, version=status(),
                        profile=dict(harness="codex", model=args.model))
            lab.api("director", action="appoint", agent=MANAGER, epoch=0, projects=["a"], level=2)
            with Terminal(lab).open("zh", width=136, height=44) as tty:
                line = input("Reviewed independently generated line > ")
                if not line.isprintable() or not line.strip() or line != line.strip() or line.startswith("/"):
                    raise ValueError("one printable line required")
                start = time.monotonic()
                tty.say(line)
                dismissed = False
                previous = None
                while True:
                    state = observe_plan(lab)
                    elapsed = time.monotonic() - start
                    if state != previous:
                        record(elapsed=elapsed, **state)
                        previous = state
                    no_work(lab, state)
                    attempts = state["attempts"]
                    if elapsed >= 90 or len(attempts) > 1:
                        raise AssertionError(state)
                    if attempts and args.mode == "dismiss" and not dismissed and attempts[0][2]:
                        assert attempts[0][4] is None
                        lab.api("director", action="dismiss", epoch=attempts[0][1])
                        dismissed = True
                        record(dismissed_at=time.monotonic()-start)
                    if state["turns"] and state["turns"][0][1] in ("done", "interrupted"):
                        assert state["turns"][0][1] == "done" and state["turns"][0][4] == line, state
                        assert len(state["assignments"]) == 1, state
                        if args.mode == "offline" and state["notices"] == [("done", 1)]:
                            assert not attempts
                            break
                        if attempts and attempts[0][5] == "released":
                            break
                        if state["assignments"][0][9] == "done" and not state["effects"]["assignment_plans"]:
                            raise AssertionError(state)
                    time.sleep(.08)
                if args.mode == "offline":
                    tty.wait("经理暂不可用")
                record(screen=tty.run("capture-pane", "-p"))
            if args.mode == "offline":
                notice = alerts()
                assert len(notice) == 1
            else:
                manager, _, sent, revoked, receipt, _, permit, process, exit_proof = attempts[0]
                assert manager == MANAGER and permit <= sent and process and exit_proof
                if args.mode == "dismiss":
                    assert dismissed and revoked and receipt is None
                else:
                    assert not revoked and json.loads(receipt)["manager"] == MANAGER
        with lab.serve():
            view = lab.api("secretary", action="personal.assignments")["items"][0]
            record(restarted=view)
            if args.mode == "offline":
                assert alerts() == notice
            elif args.mode == "accept":
                assert view["state"] == "accepted_by_manager" and view["blocked"] == "missing_leader"
                lab.spawn(LEADER)
                lab.write(action="join", agent=LEADER, harness="codex")
                lab.write(action="leader", agent=LEADER)
            else:
                assert view["assigned_to"] is None
        with lab.serve():
            final = observe_plan(lab)
            record(final=final)
            no_work(lab, final)
            assert final["attempts"] == attempts
            assert final["notices"] == state["notices"]
            assert all((lab.home / "input-a" / name).read_text() == text for name, text in files.items())
            print(args.mode, round(elapsed, 3), view["state"], final["effects"], final["calls"])


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("accept", "offline", "dismiss"))
    parser.add_argument("--product-home", type=Path, required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--report", type=Path, required=True)
    run(parser.parse_args())
