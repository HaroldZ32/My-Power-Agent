"""V09, one opt-in default-terminal handoff to a real, isolated Codex team.

A separate generator sees the project's facts and provides a new single line.
The operator checks the line and intended facts before sending it. The fixture
has no automatic start, review, retry or fallback action after the keyboard
input. Use --manager for a new assignment with independent verification.
The original chat_goal scenario remains available for historical builds. An incomplete run fails and preserves its structured trace.
"""
import argparse
import ast
import hashlib
from contextlib import ExitStack
import json
from pathlib import Path
import shutil
import subprocess
import sys
import time

from harness_profiles import BINS, REPO
from order_dispatch import AUTHOR, LEAD, PEER, sandbox
from project_protocol import MANAGER, records
from roadmap_lab import nonce
from terminal_lab import Terminal


def prepare(lab, mode, model, bins=BINS, *, existing_team=True, effort=None):
    files = {"answer.py": "value = 0\n",
             "check.py": "import answer\nassert answer.value == 42\nprint('verified')\n"}
    git = mode == "git"
    source = lab.home / ("source-a" if git else "input-a")
    if git:
        source.mkdir()
        for name, body in files.items():
            (source / name).write_text(body)
        for args in (["init", "-q", "-b", "develop"], ["add", "."], ["commit", "-qm", "input"]):
            subprocess.run(["git", *args], cwd=source, env=lab.env, check=True, timeout=10)
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "a", "--location", str(source), bins=bins)
    else:
        lab.new_project("a", files)
        files["README.md"] = (source / "README.md").read_text()
    if not lab.board()["enabled"]:
        lab.write(action="enable")
    lab.api("models", action="create", request_id=nonce(), version=lab.api("models", action="list")["version"],
            name="trial", profile_id="trial", harness="codex", model=model,
            **({"effort": effort} if effort else {}))
    if existing_team:
        for agent in (LEAD, AUTHOR, PEER):
            lab.spawn(agent, bins=bins)
            lab.write(action="join", agent=agent, harness="codex", profile_id="trial", revision=1)
        lab.write(action="leader", agent=LEAD)
    lab.api("secretary", action="access", version=lab.api("secretary", action="status")["version"],
            project="a", instance=lab.board()["instance"], enabled=True)
    lab.api("secretary", action="profile", version=lab.api("secretary", action="status")["version"],
            role="secretary", profile=dict(harness="codex", model=model))
    board = lab.board()
    assert not board.get("stopped", False) and not board["orders"]
    return source, files


def observe(lab):
    board = lab.board()
    return dict(turns=records(lab, """SELECT status,body->>'reason',body->>'starts',body->>'$.progress.failure_code'
                 FROM personal_turns WHERE body->>'resume_id' IS NULL ORDER BY seq"""),
                calls=records(lab, "SELECT tool,result->>'state',result->>'reason' FROM chat_calls ORDER BY seq"),
                decisions=records(lab, "SELECT kind,state FROM chat_requests ORDER BY seq"),
                orders=[(o["id"], o["state"], o.get("owner")) for o in board["orders"]],
                runs=records(lab, "SELECT owner,order_id,ended_ms IS NOT NULL FROM work_runs ORDER BY started_ms"),
                dispatches=records(lab, "SELECT order_id FROM order_dispatch"),
                events=records(lab, "SELECT kind,state,visible_ref IS NOT NULL FROM order_events"),
                reports=records(lab, """SELECT t.status,t.body->>'starts',length(t.body->>'answer')>0
                    FROM order_events e JOIN personal_turns t ON t.request_id=e.visible_ref
                    AND t.body->>'result_event'=e.seq WHERE e.kind='root_submitted' ORDER BY e.seq"""))


def watch(lab, log, start, *, manager=False):
    previous = None
    while time.monotonic() - start < 230:
        state = observe(lab)
        if manager:
            state["manager"] = records(lab, """SELECT state,receipt->>'$.ticket.manager',
                   receipt->>'$.ticket.agent',receipt->>'$.ticket.assignment_revision'
                   FROM dispatch_attempts WHERE action='manager' ORDER BY created_ms""")
            state["assignments"] = records(lab, """SELECT revision,needs_appointment,
                   authority->>'capability' FROM assignments ORDER BY seq""")
            state["advancing"] = records(lab, """SELECT kind,error FROM assignment_outbox
                   WHERE state='pending' AND kind='advance'""")
        if state != previous:
            print(json.dumps(dict(elapsed=round(time.monotonic()-start, 2), **state)), file=log, flush=True)
            print(round(time.monotonic()-start, 2), state["turns"], state["orders"], len(state["runs"]),
                  state["decisions"], state["events"], state["calls"][-3:], flush=True)
            previous = state
        if state["decisions"] or any(t[0] == "interrupted" for t in state["turns"]):
            raise AssertionError("handoff requires an unexpected decision or is interrupted")
        if manager and any(e for _, e in state["advancing"]):
            raise AssertionError("failed assignment advance")
        if state["turns"] and state["turns"][0][0] == "done" and not state["dispatches"]:
            if not manager:
                raise AssertionError("turn completed without dispatch")
            # The original turn ends at registration. Re-read after checking
            # the outbox and attempt, since the root can commit between reads.
            waiting = any(m[0] in ("sent", "reserved") for m in state["manager"])
            if not state["advancing"] and not waiting and not records(lab, """SELECT 1 FROM dispatch_actions
                    WHERE action IN ('manager','root') AND EXISTS(SELECT 1 FROM dispatch_attempts t
                      WHERE t.action=dispatch_actions.action AND t.attempt=dispatch_actions.attempt
                        AND t.state IN ('reserved','sent','completed'))"""):
                raise AssertionError("turn completed without an active handoff")
            if any(m[0] in ("cancelled", "unknown") for m in state["manager"]):
                raise AssertionError("manager decision unavailable")
        if state["orders"] and state["orders"][0][1] in ("CANCELLED", "FAILED"):
            raise AssertionError("root did not complete")
        if any(k.startswith("root_") and k != "root_submitted" for k, _, _ in state["events"]):
            raise AssertionError("task needs further input or recovery before delivery")
        if not manager and state["dispatches"] and (not state["turns"] or state["turns"][0][0] != "done"):
            # observe() spans several reads. Re-read the turn after the commit.
            assert records(lab, """SELECT status FROM personal_turns WHERE body->>'result_event' IS NULL
                                   AND body->>'resume_id' IS NULL""") == [("done",)], "host held after dispatch"
        if any(k == "root_submitted" and visible and status == "acked"
               for k, status, visible in state["events"]) and state["reports"] == [("done", 1, 1)]:
            return state
        time.sleep(.5)
    raise AssertionError("observation budget reached before final submission report")


def verify_artifact(lab, mode, candidate, files, *, annotated=False):
    """Read the submitted tree independently. Never execute the submitted code."""
    if mode == "git":
        [(repo,)] = records(lab, "SELECT hub_git_path FROM projects WHERE name='a'")
        ref = candidate["commit"]
        assert len(ref) in (40, 64) and all(c in "0123456789abcdef" for c in ref)
    else:
        repo = lab.root / "data" / "snapshots" / (lab.board()["instance"] + ".git")
        ref = "refs/mpa/snapshots/" + candidate["snapshot_id"]

    def git(*args):
        return subprocess.check_output(["git", "--git-dir", str(repo), *args],
                                       env=lab.env, timeout=8)

    def read(name):
        return git("show", ref + ":" + name)

    if mode == "git":
        entries = git("ls-tree", "-rz", ref).decode().rstrip("\0").split("\0")
        assert {e.split("\t", 1)[1] for e in entries} == set(files)
        assert all(e.startswith("100644 blob ") for e in entries)
        data = {name: read(name) for name in files}
    else:
        meta = json.loads(read("snapshot.json"))
        assert meta["id"] == candidate["snapshot_id"]
        _, entries = json.loads(read("trees/" + meta["root"]))
        assert len(entries) == len(files) and {e[0] for e in entries} == set(files)
        data = {}
        for name, kind, key in entries:
            assert kind == "f"
            data[name] = read("objects/" + key[:2] + "/" + key[2:])
    for name, original in files.items():
        if name != "answer.py":
            assert data[name] == original.encode()
    assignment, = ast.parse(data["answer.py"]).body
    if annotated:
        assert isinstance(assignment, ast.AnnAssign) and assignment.simple
        assert isinstance(assignment.annotation, ast.Name) and assignment.annotation.id == "int"
        target = assignment.target
    else:
        assert isinstance(assignment, ast.Assign) and len(assignment.targets) == 1
        target = assignment.targets[0]
    assert isinstance(target, ast.Name) and target.id == "value"
    value = ast.literal_eval(assignment.value)
    assert type(value) is int and value == 42
    return {name: hashlib.sha256(body).hexdigest() for name, body in data.items()}


def upgrade(lab, legacy, mode, model):
    """No model source is mounted during seeding or migration."""
    legacy = legacy.resolve(strict=True)
    if legacy.samefile(BINS):
        raise ValueError("an older build is required")
    lab.env["AGENT_CHANNEL_BIN"] = str(legacy / "agent-channel")
    with lab.serve(legacy):
        fixture = prepare(lab, mode, model, legacy)
        before = lab.board()
    lab.env["AGENT_CHANNEL_BIN"] = str(BINS / "agent-channel")
    sql = "SELECT min_writer FROM mpa_format WHERE slot=1"
    [(old,)] = records(lab, sql)
    assert old in (54, 55, 56, 57)
    migrated = lab.cli("agent-channel", "storage-migrate")
    assert migrated["writable"] and records(lab, sql) == [(63,)]
    return fixture, before, old


def run(args):
    with ExitStack() as stack:
        log = stack.enter_context(args.report.open("x", encoding="utf-8"))
        args.report.chmod(0o600)
        lab = sandbox(stack)
        if args.legacy_bin_dir:
            (source, files), before, old = upgrade(lab, args.legacy_bin_dir, args.mode, args.model)
        lab.env.update(MPA_CODEX_BIN=shutil.which("codex"), MPA_CODEX_SOURCE_HOME=str(args.product_home.resolve()),
                       MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
        stack.enter_context(lab.serve())
        if args.legacy_bin_dir:
            after = lab.board()
            assert not after["stopped"]
            for key in ("instance", "leader", "automatic", "enabled", "orders"):
                assert after[key] == before[key], key
            initial = observe(lab)
            assert not any(initial.values()), initial
            print(json.dumps(dict(old_writer=old, writer=63, before_input=initial)), file=log, flush=True)
        else:
            source, files = prepare(lab, args.mode, args.model)
        if args.manager:
            lab.spawn(MANAGER)
            lab.api("secretary", action="profile", role="manager",
                    profile=dict(harness="codex", model=args.model),
                    version=lab.api("secretary", action="status")["version"])
            lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["a"], level=2)
        with Terminal(lab).open("en", width=112, height=36) as tty:
            text = input("Reviewed, independently generated turn > ")
            if not text.strip() or text != text.strip() or text.startswith("/") or not text.isprintable():
                raise ValueError("a single printable line is required")
            start = time.monotonic()
            tty.say(text)
            state = watch(lab, log, start, manager=args.manager)
            [root] = state["dispatches"]
            calls = [c[0] for c in state["calls"]]
            if args.manager:
                assert calls.count("assignment_create") == 1 and "chat_goal" not in calls
                assert state["assignments"] == [(1, 0, "manager_dispatch")]
                assert state["manager"] == [("completed", MANAGER, LEAD, 1)]
                assert not records(lab, "SELECT 1 FROM assignment_plans")
                assert records(lab, """SELECT a.revision FROM assignments a
                          JOIN dispatch_call_items m ON m.assignment_ref=a.id AND m.source_id=a.source_id
                          JOIN order_dispatch d ON d.source=m.source_id AND d.slot=m.item-1 AND d.uid=a.bound_uid
                          WHERE m.operation_id=a.operation_id AND m.protocol=3
                            AND d.constraints_json->>'assignment_revision'=a.revision
                            AND d.constraints_json->>'assignment_ref'=a.id""") == [(1,)]
            else:
                assert calls.count("chat_goal") == 1 and calls[-1] == "chat_goal"
            assert state["turns"][0][0] == "done" and state["turns"][0][2] == 1
            assert state["orders"][0][:2] == (root[0], "SUBMITTED")
            assert len(state["orders"]) >= 2 and all(row[1] == "ACCEPTED" for row in state["orders"][1:])
            assert len(state["runs"]) >= 3 and all(row[2] for row in state["runs"])
            assert sum(k == "root_submitted" for k, _, _ in state["events"]) == 1
            [(constraints,)] = records(lab, "SELECT constraints_json FROM order_dispatch")
            creation = json.loads(constraints)["create"]
            if args.manager:
                assert creation["require_independent"] is True
                assert len({row[0] for row in state["runs"]}) >= 3
                replies = records(lab, """SELECT body->>'answer' FROM personal_turns
                        WHERE body->>'resume_id' IS NULL ORDER BY seq""")
                print(json.dumps(dict(replies=replies), ensure_ascii=False), file=log, flush=True)
            assert creation["delivery"] == "local_only"
            assert creation["write_scope"]["allow"] == ["answer.py"]
            assert records(lab, "SELECT count(*) FROM delivery_publications") == [(0,)]
            assert records(lab, "SELECT count(*) FROM git_grants") == [(0,)]
            candidate = lab.board()["orders"][0]
            assert candidate["commit"] if args.mode == "git" else candidate["snapshot_id"]
            assert all((source / k).read_text() == v for k, v in files.items())
            digests = verify_artifact(lab, args.mode, candidate, files)
            print(json.dumps(dict(artifact=digests, mode=args.mode)), file=log, flush=True)
            print("Submitted and reported exactly once. Original source unchanged.", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("--reviewed", action="store_true", required=True)
    parser.add_argument("--product-home", type=Path, required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--mode", choices=["git", "snapshot"], required=True)
    parser.add_argument("--manager", action="store_true",
                        help="verify assignment-backed manager dispatch with an independent verifier")
    parser.add_argument("--legacy-bin-dir", type=Path,
                        help="create the disposable project with an older build, then migrate before startup")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if not __debug__ or not sys.stdin.isatty():
        parser.error("run interactively with assertions enabled")
    run(args)
