"""M84 opt-in, operator-driven home delivery on one real disposable team.

Run once per source and staffing mode. Give an independent generator only
visible facts and intent. Check each fresh message against those facts before
sending the exact turn. Never run this against production state. The fixture
expects three trial seats, an independent verifier, one local-only change in
answer.py (integer 42), then rework adding an int annotation and acceptance.
It supplies no dialogue, model answers, decisions, retries or work controls.

The input is one JSON command at a time. "view" captures the screen, "check"
records a submission, "finish" verifies acceptance, and "stop" reports an
incomplete run. An object holds either a list of UI keys under keys, or a
reviewed turn with source, intended, judgment and turn. Use reply with the
pending question ID for a question answer. Keep the private report outside
the checkout. A failed verification retains its trace and exits nonzero.
"""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

from harness_profiles import BINS, REPO
from home_delivery import observe, prepare, verify_artifact
from order_dispatch import sandbox
from project_protocol import MANAGER, records
from roadmap_lab import nonce
from terminal_lab import Terminal


def evidence(lab):
    board = lab.board()
    return dict(
        state=observe(lab), instance=board["instance"], leader=board["leader"],
        seats=board["seats"], hosts=board["runtime_observations"],
        orders=board["orders"],
        attempts=records(lab, """SELECT a.run,a.order_id,a.owner,a.identity,a.round,a.input_version,
            a.host_group,a.state,a.started_ms,a.ended_ms,w.result->>'action',w.result->>'_changed_paths'
            FROM order_attempts a JOIN work_runs w ON w.id=a.run AND w.order_id=a.order_id
            AND w.owner=a.owner AND w.project='a' WHERE a.uid=? ORDER BY a.started_ms""", board["instance"]),
        origin=records(lab, """SELECT x.id,x.revision,i.evidence,d.order_id,d.constraints_json
            FROM order_dispatch d JOIN dispatch_items i USING(source,slot,uid)
            JOIN dispatch_call_items m ON m.source_id=i.source AND m.item=i.slot+1
              AND m.operation_id=i.evidence AND m.protocol=3
            JOIN assignments x ON x.id=m.assignment_ref AND x.operation_id=i.evidence
              AND x.source_id=m.source_id AND x.item=m.item AND x.bound_uid=i.uid
              AND x.withdrawn_ms IS NULL AND x.revision=d.constraints_json->>'assignment_revision'
            JOIN dispatch_actions a ON a.operation=i.evidence AND a.action='root' AND a.uid=i.uid
              AND a.slot=i.slot AND a.source=i.source
            JOIN dispatch_attempts t ON t.operation=a.operation AND t.action=a.action AND t.attempt=a.attempt
              AND t.state='completed' AND t.receipt->>'goal'=d.order_id
            WHERE d.uid=? AND i.constraints_json=d.constraints_json""", board["instance"]),
        advances=records(lab, """SELECT dedup,version,state FROM assignment_outbox
            WHERE kind='advance' ORDER BY dedup"""),
        events=records(lab, """SELECT e.order_id,e.object,e.version,e.audience,e.state,
            e.visible_ref,e.ack_ms FROM order_events e
            WHERE e.uid=? AND e.kind='root_submitted' ORDER BY e.seq""", board["instance"]),
        cards=records(lab, """SELECT id,state,body->>'tool',body->>'$.effect.action',
            body->>'review_id',coalesce(decision->>'$.execution.review_id',decision->>'review_id'),
            decision->>'decision',decision->>'$.execution.choice'
            FROM chat_requests ORDER BY seq"""),
        turns=records(lab, """SELECT seq,status,body->>'answer' FROM personal_turns ORDER BY seq"""))


def verify_team(lab, args, data, limits, operation):
    seats = data["seats"]
    assert len(seats) == 3 and data["leader"] == limits["leader"]
    if args.team == "new":
        consent = limits["appointment_consent"]
        [(people, approved, leader)] = records(lab, """SELECT body->>'$.effect.people',decision->>'approved_seats',
            decision->>'$.execution.leader_seat' FROM chat_requests
            WHERE id=? AND state='done' AND body->>'assignment_ref'=? AND body->>'assignment_revision'=?
            AND body->>'review_id'=? AND decision->>'$.execution.review_id'=body->>'review_id'
            AND decision->>'$.execution.operation_id'=? AND decision->>'id'=id
            AND decision->>'$.execution.choice'='execute' AND decision->>'decision'='approve'""",
            consent["request"], limits["assignment_ref"], limits["assignment_revision"], consent["review_id"], operation)
        people = json.loads(people)
        assert len(people) == 3 and {p["id"] for p in people} == set(seats)
        assert sorted(json.loads(approved)) == sorted(p["seat_ref"] for p in people)
        for p in people:
            assert (p["seat_ref"] == leader) == (p["id"] == data["leader"])
            assert p["role"] == ("leader" if p["id"] == data["leader"] else "member")
            binding = p["runtime"]["binding"]
            seat = seats[p["id"]]
            assert all(binding[k] == seat[k] for k in ("profile_id", "revision"))
            assert all(p["runtime"][k] == seat[k] for k in ("harness", "model", "effort"))
    else:
        assert not limits.get("appointment_consent")
        people = []
    for agent, seat in seats.items():
        actual = data["hosts"][agent]
        assert seat["profile_id"] == actual["profile_id"] == "trial"
        assert seat["revision"] == actual["profile_revision"] == 1
        assert seat["harness"] == actual["harness"] == "codex"
        assert seat["model"] == actual["requested"] == actual["actual"] == args.model
        assert seat["effort"] == actual["requested_effort"] == actual["sent_effort"] == args.effort
        assert actual["effort_status"] == "verified" and actual["effort"] == args.effort
        assert any(run == actual["run"] and owner == agent for run, _, owner, *_ in data["attempts"])
    return people


def submission(lab, uid, mode, candidate, orders, attempts, files, annotated):
    """Tie the accepted independent check and the changed bytes to this exact submission."""
    root = candidate["id"]
    hashes = verify_artifact(lab, mode, candidate, files, annotated=annotated)
    if mode == "git":
        ref = target = candidate["commit"]
        check, = [o for o in orders.values() if o.get("parent") == root
                  and o["state"] == "ACCEPTED" and (o.get("git_check") or {}).get("commit") == ref]
        proof = check["git_check"]
        author = orders[proof["target"]]
        assert author["commit"] == ref and author["delivery_run"] == proof["run"]
        assert author["version"] == proof["version"] and author["owner"] == proof["author"]
        assert check["owner"] == proof["verifier"]
    else:
        ref = candidate["snapshot_id"]
        group = candidate["integration"]
        assert group["state"] == "ready" and group["submission_version"] == candidate["version"]
        check = orders[group["check_id"]]
        proof = group["verification"]
        assert (proof["order_id"], proof["owner"], proof["run"]) == (
            check["id"], check["owner"], check["delivery_run"])
        target = group["snapshot_id"]
        assert target == check["snapshot_base"] == proof["snapshot_id"]
        assert check["integration_check"]["composition"] == group["id"]
        for snapshot in {ref, target, check["snapshot_id"]}:
            assert records(lab, "SELECT root FROM snapshots WHERE uid=? AND id=?",
                           uid, snapshot) == [(proof["root"],)]
        assert verify_artifact(lab, mode, dict(snapshot_id=target), files, annotated=annotated) == hashes
        author, = [o for o in orders.values() if o.get("parent") == root and o["state"] == "ACCEPTED"
                   and o["owner"] in proof["authors"] and o.get("snapshot_id") and
                   records(lab, "SELECT root FROM snapshots WHERE uid=? AND id=?",
                           uid, o["snapshot_id"]) == [(proof["root"],)]]
    assert author["state"] == "ACCEPTED" and author["parent"] == root
    assert check["state"] == "ACCEPTED" and check["parent"] == root and check["result"]
    assert proof["passed"] is True and proof["independent"] is True
    assert len({author["owner"], check["owner"], candidate["owner"]}) == 3
    for order in (author, check, candidate):
        attempt, = [r for r in attempts if r[0] == order["delivery_run"]]
        assert tuple(attempt[1:3]) == (order["id"], order["owner"])
        assert attempt[7] == "completed" and attempt[10] == "submit"
        assert json.loads(attempt[11] or "[]") == (["answer.py"] if order is author else [])
    return dict(ref=ref, target=target, hashes=hashes, author_run=author["delivery_run"],
                verifier=check["owner"], verification=check["id"], verification_run=check["delivery_run"])


def submission_receipt(lab, mode, candidate, event, result):
    """Read the human-visible receipt for this notification, including any verified candidate."""
    items = lab.api("secretary", action="personal.list")["items"]
    current, = [item["order_receipt"] for item in items
                if item.get("request_id") == event[5] and "order_receipt" in item]
    assert current["order_id"] == candidate["id"] and current["status"] == "current"
    assert current["revision"] == candidate["version"]
    link = current["submission"]
    assert link["run"] == candidate["delivery_run"]
    if mode == "snapshot":
        assert link["snapshot"] == result["ref"]
        assert link["verified_candidate"] == dict(
            snapshot=result["target"], same_tree_as_output=True,
            root=candidate["integration"]["verification"]["root"])
    else:
        assert link["commit"] == result["target"] and "verified_candidate" not in link
    return link


def decisions(lab, uid, root, prior):
    rows = records(lab, """SELECT body->>'$.effect.action',body->>'$.effect.order.version',
        body->>'$.effect.order.delivery_run',body->>'$.effect.order.id',body->>'$.effect.target.instance',
        body->>'review_id',decision->>'review_id',decision->>'decision',state
        FROM chat_requests WHERE body->>'tool'='chat_goal' ORDER BY seq""")
    assert len(rows) == len(prior)
    for action, event, row in zip(("rework", "accept"), prior, rows):
        run, version, _ = event["event"]
        assert row[:5] == (action, version, run, root, uid)
        assert row[5] and row[5] == row[6] and row[7:] == ("approve", "done")


def checkpoint(lab, args, source, files, data, prior, *, final):
    """Compare the actual issued object, two versioned receipts and the submitted bytes."""
    (assignment, revision, operation, root, raw), = data["origin"]
    limits = json.loads(raw)
    assert (assignment, revision) == (limits["assignment_ref"], limits["assignment_revision"])
    assert data["state"]["dispatches"] == [(root,)]
    spec = limits["create"]
    assert spec["delivery"] == "local_only" and spec["require_independent"] is True
    assert spec["write_scope"]["allow"] == ["answer.py"]
    assert spec["project_ref"] == data["instance"]
    assert records(lab, "SELECT count(*) FROM assignments") == [(1,)]
    assert records(lab, "SELECT count(*) FROM delivery_publications") == [(0,)]
    assert records(lab, "SELECT count(*) FROM git_grants") == [(0,)]
    assert {p.name for p in source.iterdir() if p.name != ".git"} == set(files)
    for name, original in files.items():
        path = source / name
        assert not path.is_symlink() and path.is_file() and path.read_bytes() == original.encode()
    assert len(data["attempts"]) == len(data["state"]["runs"])
    for run, order, owner, identity, _, _, group, _, started, ended, action, changed in data["attempts"]:
        assert run and identity and group and group > 1 and started <= ended
        assert (owner, order, True) in data["state"]["runs"]
        assert action and set(json.loads(changed or "[]")) <= {"answer.py"}
    people = verify_team(lab, args, data, limits, operation)
    orders = {o["id"]: o for o in data["orders"]}
    candidate = orders[root]
    assert candidate["owner"] == data["leader"]
    assert candidate["state"] == ("ACCEPTED" if final else "SUBMITTED")
    assert not any(o["id"] != root and not o.get("parent") for o in orders.values())
    if prior:
        assert prior[0]["origin"] == (assignment, revision, operation, root)
        assert prior[0]["advances"] == data["advances"]
    assert len(data["events"]) == (2 if final else len(prior) + 1)
    for i, (order, run, version, audience, state, visible, ack) in enumerate(data["events"]):
        assert order == root and audience == "human:0" and visible and ack
        if i < len(prior):
            assert (run, version, visible) == prior[i]["event"]
            assert state == ("superseded" if i == 0 else "accepted")
        else:
            assert state == "acked" and run == candidate["delivery_run"]
            assert version == (candidate.get("report_version") or candidate["version"])
            assert any(attempt[0] == run and attempt[1] == root for attempt in data["attempts"])
    decisions(lab, data["instance"], root, prior)
    if final:
        assert len(prior) == 2
        latest = prior[-1]
        assert candidate["delivery_run"] == latest["event"][0]
        if args.mode == "snapshot":
            assert records(lab, """SELECT head,receipt->>'order_id',receipt->>'delivery_run',receipt->>'local_only'
                FROM snapshot_projects p JOIN snapshot_versions v USING(uid,revision)
                WHERE uid=? AND revision=2 AND v.snapshot_id=head""",
                data["instance"]) == [(latest["target"], root, candidate["delivery_run"], 1)]
        else:
            assert candidate["commit"] == latest["target"]
        assert verify_artifact(lab, args.mode, candidate, files, annotated=True) == latest["hashes"]
        return dict(accepted=root, versions=[check["event"][1] for check in prior], target=latest["target"])

    if args.mode == "snapshot":
        assert records(lab, "SELECT revision,head=baseline FROM snapshot_projects WHERE uid=?",
                       data["instance"]) == [(1, 1)]
    assert len(data["state"]["reports"]) == len(data["events"])
    assert data["state"]["reports"][-1] == ("done", 1, 1)
    result = submission(lab, data["instance"], args.mode, candidate, orders, data["attempts"], files, bool(prior))
    event = data["events"][-1]
    result["submission"] = submission_receipt(lab, args.mode, candidate, event, result)
    if prior:
        first, = prior
        for field in ("ref", "target", "author_run", "verification_run"):
            assert first[field] != result[field]
        assert first["hashes"]["answer.py"] != result["hashes"]["answer.py"]
        assert first["event"][0] != event[1] and first["event"][1] < event[2]
        assert first["event"][2] != event[5]
    return dict(origin=(assignment, revision, operation, root), advances=data["advances"],
                event=(event[1], event[2], event[5]), people=people, **result)


KEYS = set("123456789") | {"Enter", "Escape", "Up", "Down", "Left", "Right", "PageUp", "PageDown",
                           "Tab", "C-o", "Y", "Space", "End", "Home"}


def interact(terminal, command, cards):
    if "keys" in command:
        assert set(command) == {"keys"}
        keys = command["keys"]
        if not isinstance(keys, list) or not keys or not all(isinstance(k, str) and k in KEYS for k in keys):
            print("Unsupported navigation. No input sent.", flush=True)
            return
        terminal.keys(*keys)
        return
    assert all(command.get(k) for k in ("source", "intended", "judgment"))
    message = command["turn"]
    assert message == message.strip() and message and not message.startswith("/")
    assert all(c.isprintable() or c == "\n" for c in message)
    if "reply" in command:
        assert any(c[0] == command["reply"] and c[1] in ("item_pending", "item_deferred") for c in cards)
        terminal.keys("e")
    else:
        assert not any(c[1] in ("pending", "item_pending") for c in cards)
    if "\n" in message:
        terminal.paste(message)
        terminal.keys("Enter")
    else:
        terminal.say(message)


def binary_digest(name):
    digest = hashlib.sha256()
    with (BINS / name).open("rb") as binary:
        while chunk := binary.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def run(args):
    path = args.report.resolve()
    if path.is_relative_to(REPO.resolve()):
        raise ValueError("Use a private report outside the repository")
    with ExitStack() as stack:
        log = stack.enter_context(os.fdopen(os.open(path, os.O_CREAT | os.O_WRONLY | os.O_EXCL, 0o600), "w"))

        def save(**fields):
            print(json.dumps(dict(t=time.monotonic(), **fields), ensure_ascii=False), file=log, flush=True)

        lab = sandbox(stack)
        lab.env.update(MPA_CODEX_BIN=shutil.which("codex"), MPA_CODEX_SOURCE_HOME=str(args.product_home.resolve()),
                       MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
        stack.enter_context(lab.serve())
        source, files = prepare(lab, args.mode, args.model, existing_team=args.team == "existing", effort=args.effort)
        lab.spawn(MANAGER)
        lab.api("secretary", action="profile", role="manager", profile=dict(harness="codex", model=args.model),
                version=lab.api("secretary", action="status")["version"])
        lab.api("secretary", action="personal.bind", scope="default", request_id=nonce(), version=0,
                binding={"profile_id": "trial", "revision": 1})
        lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["a"], level=2)
        assert len(lab.board()["seats"]) == (3 if args.team == "existing" else 0)
        tty = stack.enter_context(Terminal(lab).open("zh", width=148, height=51))
        save(mode=args.mode, team=args.team, manager=MANAGER, model=args.model, effort=args.effort,
             sha=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip(),
             binaries={name: binary_digest(name)
                       for name in ("mpa", "agent-channel")},
             original={k: hashlib.sha256(v.encode()).hexdigest() for k, v in files.items()})
        prior = []
        while True:
            frame = tty.run("capture-pane", "-p")
            data = evidence(lab)
            save(frame=frame, evidence=data)
            print(frame.rstrip(), flush=True)
            print(json.dumps(dict(orders=data["state"]["orders"], runs=data["state"]["runs"],
                                  events=data["events"], cards=[r[:4] for r in data["cards"]])), flush=True)
            command = json.loads(input("Evidence > "))
            if command == "stop":
                raise SystemExit("Trial incomplete")
            if command == "view":
                continue
            if command in ("check", "finish"):
                final = command == "finish"
                assert (len(prior) == 2 if final else len(prior) < 2)
                result = checkpoint(lab, args, source, files, data, prior, final=final)
                save(checkpoint=result)
                print(json.dumps(result, ensure_ascii=False), flush=True)
                if final:
                    return
                prior.append(result)
                continue
            assert isinstance(command, dict)
            save(input=command)
            interact(tty, command, data["cards"])
            time.sleep(.5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("--product-home", type=Path, required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--effort", required=True)
    parser.add_argument("--mode", choices=["git", "snapshot"], required=True)
    parser.add_argument("--team", choices=["new", "existing"], required=True)
    parser.add_argument("--report", type=Path, required=True)
    arguments = parser.parse_args()
    if not __debug__ or not sys.stdin.isatty():
        parser.error("run interactively with assertions enabled")
    run(arguments)
