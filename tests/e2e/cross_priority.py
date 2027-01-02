"""W26 / #505. Real daemon, Pi hosts and MCP with deterministic loopback streams.

No user conversation or external model. Hold two unrelated runs to make both
shared-worker heads observable before the scheduler's next free slot.
"""
import argparse
from contextlib import ExitStack
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tempfile
import time

from autonomy_lab import Gate
from daily_observation import sample
from decision_evidence import check_claim
from harness_profiles import BINS, MODELS
from order_dispatch import dbrows, issue, session, submitted
from roadmap_lab import Lab, nonce


WORKER, MANAGER, SUCCESSOR = "9111", "9112", "9113"
PEOPLE = dict(worker=WORKER, left="9114", right="9115")
CASES = ("applied", "undelegated", "revoked", "replaced")


def director(lab, action, **fields):
    return lab.api("director", action=action, **fields)


def permissions(lab):
    return director(lab, "coordination.priority.list")["items"]


def receipt(lab, problem):
    return director(lab, "coordination.receipt", problem=problem)


def appoint(lab, agent, epoch):
    return director(lab, "appoint", agent=agent, level=2, projects=["a", "b"],
                    epoch=epoch, watch=False, expires_ms=int(time.time() * 1000) + 600_000)


def recommend(api, request, turns):
    identity = json.loads(turns[0])
    assert identity["agent_id"] == MANAGER and identity["role"] == "manager"
    if len(turns) == 1:
        tool, = [t["function"] for t in request["tools"]
                 if t["function"]["name"].split("__")[-1] == "manager_submit"]
        fields = tool["parameters"]["properties"]
        assert "cross_once" in fields["choice"]["enum"] and "project_ref" in fields
        return "manager_submit", dict(choice="cross_once", project_ref=api.preferred)
    assert len(turns) == 2
    result = json.loads(turns[-1])
    assert result["ok"] and result["status"] == "recommended" and result["choice"] == "cross_once"
    api.recommendations += 1
    return dict(status="done")


def work(api, request, turns):
    assert json.loads(turns[0])["agent_id"] == api.owner
    if len(turns) == 1:
        return "project_candidate", dict(action="file", path="marker.txt")
    assert len(turns) == 2
    page = json.loads(turns[-1])["data"]
    line, = page["items"]
    assert page["path"] == "marker.txt" and not page["truncated"]
    if not api.gate.entered.is_set():
        api.gate.hold()
    else:
        assert api.gate.release.is_set(), "overlapping turns for one owner"
    return dict(action="submit", evidence=sha256(line["text"].encode()).hexdigest())


def setup(lab, stack, host):
    lab.env.update(MPA_WORK_CONCURRENCY="2", MPA_CROSS_PRIORITY="on",
                   MPA_SCHEDULE_REPLAY="on", PI_SKIP_VERSION_CHECK="1")
    if host is not None:
        lab.env.update(MPA_PI_HOST_SCRIPT=str(host),
                       MPA_PI_EXTENSION_SCRIPT=str(host.parent / "extensions/agent-channel.js"))
    manager = session(lab, stack, "adviser", MANAGER, recommend, "manager_submit")
    manager.recommendations = 0
    for key, agent in PEOPLE.items():
        session(lab, stack, key, agent, work, "project_candidate").gate = Gate(timeout=75)
    stack.enter_context(lab.serve())
    for key in PEOPLE:
        stack.callback(lab.apis[key].gate.release.set)
    for key, api in lab.apis.items():
        lab.spawn(api.owner)
        lab.profile(key)
    lab.spawn(SUCCESSOR)
    lab.service("manager", "adviser")
    markers = {}
    for name, key in (("a", "worker"), ("b", "worker"), ("c", "left"), ("d", "right")):
        markers[name] = nonce()
        lab.new_project(name, {"marker.txt": markers[name]})
        if not lab.board(name)["enabled"]:
            lab.write(name, action="enable")
        lab.write(name, action="join", agent=PEOPLE[key], harness="pi", profile_id=key, revision=1)
        lab.write(name, action="leader", agent=PEOPLE[key])
    lab.write("a", action="priority", priority=8)
    lab.write("b", action="priority", priority=1)
    return markers


def dispatch(lab, name):
    return issue(lab, name, nonce(), work_kind="read_only", acceptance=nonce())


def preview(lab, view, conflict):
    instances = [r["instance"] for r in conflict["requests"]]
    expires = director(lab, "coordination.priority.list")["offer_until_ms"]
    plan = director(lab, "coordination.priority.preview", epoch=view["epoch"],
                    owner=conflict["agent"], instances=instances,
                    strategy="shared_heads_once", expires_ms=expires)
    scope = plan["scope"]
    assert plan["status"] == "preview" and plan["expires_ms"] == expires
    assert plan["effect"] == "manager_may_prefer_either_new_head_once"
    assert scope["manager"] == MANAGER and scope["epoch"] == view["epoch"]
    assert scope["owner"] == WORKER and scope["instances"] == sorted(instances)
    assert scope["strategy"] == "shared_heads_once" and scope["claims"] == 1
    assert plan["revoke"] == dict(action="coordination.priority.revoke", review_id=plan["review_id"])
    return plan


def grant(lab, plan):
    confirm = dict(action="coordination.priority.grant", review_id=plan["review_id"])
    # Even a fully authorized HTTP admin cannot activate a local preview.
    token = (lab.root / "state/admin.token").read_text().strip()
    denied = lab.request("director", confirm, token=token, code=400)
    assert denied["error"] == "claim_priority_local_only"
    assert permissions(lab)[0]["status"] == "preview"
    active = lab.api("director", **confirm)
    assert active == dict(plan, status="active") and lab.api("director", **confirm) == active


def prepare(lab, case, boards):
    term = appoint(lab, MANAGER, director(lab, "manager")["epoch"])
    view = director(lab, "coordination.owner")
    assert view["cross_priority"] and view["level"] == 2 and view["author"] == MANAGER
    assert view["epoch"] == term["epoch"] and not permissions(lab)
    conflict, = view["conflicts"]
    assert conflict["manager_in_scope"] and conflict["agent"] == WORKER
    ordinary, preferred = conflict["requests"]
    assert ordinary["priority"] > preferred["priority"]
    for name, head in zip(("a", "b"), (ordinary, preferred)):
        order, = boards[name]["orders"]
        assert head["project"] == name and head["instance"] == boards[name]["instance"]
        assert head["phase"] == "ready" and head["order"] == order["id"]
        assert order["owner"] == WORKER and order["version"] == head["version"]
    plan = preview(lab, view, conflict)
    if case in ("revoked", "replaced"):
        grant(lab, plan)
    manager = lab.apis["adviser"]
    manager.preferred = preferred["instance"]
    problem = conflict["problem"]
    advice = director(lab, "coordination.review", problem=problem, epoch=view["epoch"])
    assert manager.recommendations == 1 and not manager.error, manager.error
    assert advice["status"] == "suggestion" and advice["choice"] == "cross_once"
    assert advice["epoch"] == term["epoch"] and advice["agent"] == MANAGER
    assert advice["candidate"] == dict(owner=WORKER, preferred=preferred, deferred=ordinary)
    assert advice["next"] == ("next_claim" if case in ("revoked", "replaced") else "local_delegation")
    assert "attempt" not in advice and receipt(lab, problem) == advice
    if case == "applied":
        grant(lab, plan)
        assert receipt(lab, problem) == dict(advice, next="next_claim")
    elif case == "revoked":
        assert lab.api("director", **plan["revoke"])["status"] == "revoked"
        assert not permissions(lab)
        fresh = preview(lab, view, conflict)
        assert fresh["review_id"] != plan["review_id"]
        grant(lab, fresh)
    elif case == "replaced":
        new = appoint(lab, SUCCESSOR, term["epoch"])
        assert new["agent"] == SUCCESSOR and new["epoch"] > term["epoch"]
        assert permissions(lab)[0]["status"] == "stale"
    if case in ("revoked", "replaced"):
        assert receipt(lab, problem)["status"] == "stale"
    return problem, advice, plan


def replay(lab):
    page = director(lab, "coordination.replay")
    assert page["format"] == "order_turns.v1" and page["omitted"] == 0
    return page["turns"]


def check_turn(turn, head):
    assert turn["actual"] == head["key"] and "move_once" not in turn
    assert head["owner"] == WORKER and head["source"] and not head["preflight"]


def check_runs(lab, boards, markers, sequence, turns):
    # Join independent records after completion. Never poll or write the DB.
    rows = dbrows(lab, """
        SELECT w.id,w.project,w.order_id,w.started_ms,w.ended_ms,
               a.uid,a.input_version,a.state,a.started_ms,a.ended_ms,e.claim
        FROM work_runs w JOIN order_attempts a
          ON w.id=a.run AND w.order_id=a.order_id AND w.owner=a.owner
        JOIN project_instances i ON i.project=w.project AND i.uid=a.uid
        JOIN person_profiles p ON p.agent=a.owner AND p.identity=a.identity
        JOIN run_environments e ON e.run=a.run AND e.claim->>'owner_identity'=a.identity
        WHERE w.owner=? ORDER BY w.rowid""", WORKER)
    assert len(rows) == 2 and [r[1] for r in rows] == sequence
    assert dbrows(lab, "SELECT count(*) FROM order_attempts WHERE owner=?", WORKER) == [(2,)]
    assert rows[0][4] <= rows[1][3] and rows[0][9] <= rows[1][8]
    samples = []
    for row, turn in zip(rows, turns):
        run, name, order, start, end, uid, version, state, begin, finish, raw = row
        claim = json.loads(raw)
        before = boards[name]
        original, = before["orders"]
        after = lab.board(name)
        actual, = after["orders"]
        assert state == "completed" and start < end and begin <= finish
        assert order == original["id"] == actual["id"] and actual["owner"] == WORKER
        assert actual["state"] == "SUBMITTED" and actual["result"] == sha256(markers[name].encode()).hexdigest()
        assert uid == before["instance"] == claim["instance"] == after["instance"]
        assert version == original["version"] + 1 == claim["order_version"]
        assert claim["profile_id"] == "worker" and claim["profile_revision"] == 1
        assert claim["source_ref"] == lab.refs["worker"] and claim["requested_model"] == MODELS["pi"]
        assert claim["harness"] == "pi"
        for key in ("priority", "leader", "seats"):
            assert before[key] == after[key]
        attempt = sha256(f"order_attempt:{run}".encode()).hexdigest()[:32]
        assert turn["attempt"] == attempt
        samples.append(dict(project=name, instance=uid, order=order, owner=WORKER, attempt=attempt,
                            started_ms=start, ended_ms=end))
    return samples


def exercise(lab, case, markers):
    left, right, worker = (lab.apis[key].gate for key in ("left", "right", "worker"))
    for name, gate in (("c", left), ("d", right)):
        dispatch(lab, name)
        lab.until(lambda: lab.board(name), lambda b: gate.entered.is_set(), timeout=25)
    boards = {}
    for name in ("a", "b"):
        order = dispatch(lab, name)
        boards[name] = lab.board(name)
        assert boards[name]["orders"][0]["id"] == order
    problem, advice, plan = prepare(lab, case, boards)
    pending = permissions(lab)
    # The API lists previews and stale reviews too. Revocation here is
    # followed by a fresh grant which must not revive the previous advice.
    review, = pending
    assert review["status"] == {"undelegated": "preview", "replaced": "stale"}.get(case, "active")
    assert len(replay(lab)) == 2
    assert dbrows(lab, "SELECT count(*) FROM order_attempts WHERE owner=?", WORKER) == [(0,)]
    sequence = ["b", "a"] if case == "applied" else ["a", "b"]
    first, second = sequence
    left.release.set()
    lab.until(lambda: lab.board(first), lambda b: worker.entered.is_set(), timeout=25)
    assert lab.board(first)["orders"][0]["state"] == "RUNNING"
    assert lab.board(second)["orders"][0]["state"] == "READY"
    selected = receipt(lab, problem)
    _, _, turn = replay(lab)
    assert [h["project"] for h in turn["heads"]] == ["a", "b"]
    for head in turn["heads"]:
        board = boards[head["project"]]
        assert head["instance"] == board["instance"] and head["owner"] == WORKER
        assert head["order"] == board["orders"][0]["id"] and head["version"] == board["orders"][0]["version"]
    check_turn(turn, next(h for h in turn["heads"] if h["project"] == first))
    if case == "applied":
        assert selected["status"] == "applied" and selected["mode"] == "automatic_cross_once"
        assert selected["attempt"] == turn["attempt"] and selected["choice"] == "cross_once"
        assert selected["proposal_id"] == advice["proposal_id"] and selected["candidate"] == advice["candidate"]
        assert not permissions(lab)
        replayed = lab.request("director", dict(action="coordination.priority.grant",
                               review_id=plan["review_id"]), code=404)
        assert replayed["error"] == "unknown_claim_permission"
    else:
        assert selected["status"] == ("suggestion" if case == "undelegated" else "stale")
        assert "attempt" not in selected and "mode" not in selected
        assert permissions(lab) == pending

    # Free a second slot while the first owner is still inside a real MCP run.
    # A different owner must pass the scheduler, the waiting order must not.
    probe = dispatch(lab, "c")
    right.release.set()
    lab.until(lambda: lab.board("c"), lambda b: b["orders"][-1]["state"] == "SUBMITTED"
              and not b["active_runs"], timeout=25)
    _, _, _, parallel = replay(lab)
    head, = parallel["heads"]
    assert head["order"] == probe and head["owner"] == PEOPLE["left"]
    assert parallel["actual"] == head["key"] and parallel["active"] == [turn["attempt"]]
    assert lab.board(second)["orders"][0]["state"] == "READY"
    worker.release.set()
    for name in sequence:
        submitted(lab, name, timeout=25)
    page = director(lab, "coordination.replay")
    assert page["format"] == "order_turns.v1" and page["omitted"] == 0
    _, _, previous, other, last = page["turns"]
    assert previous == turn and other == parallel
    head, = last["heads"]
    assert head["project"] == second and head == next(h for h in turn["heads"] if h["project"] == second)
    check_turn(last, head)
    samples = check_runs(lab, boards, markers, sequence, (turn, last))
    # Join the actual API responses while the disposable state still exists.
    # Keep manager, grant and metering records out of the loopback summary.
    decision = check_claim(suggestion=advice, receipt=selected,
                           grant=review if review["status"] == "active" else None,
                           page=page, usage=sample(lab.root, attempt_usage=True))
    assert decision == ("matched" if case == "applied" else "not_applied"), decision
    assert receipt(lab, problem) == selected
    assert permissions(lab) == ([] if case == "applied" else pending)
    assert lab.apis["adviser"].recommendations == 1
    assert not any(api.error for api in lab.apis.values())
    return dict(case=case, provider="loopback_fixture", decision_check=decision,
                problem=problem, status=selected["status"],
                mode=selected.get("mode"), attempt=selected.get("attempt"), heads=[h["project"] for h in turn["heads"]],
                claims=samples, parallel_attempt=parallel["attempt"], manager_submissions=lab.apis["adviser"].recommendations)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=CASES)
    parser.add_argument("--pi-host", type=Path, help="packaged plugins/pi/host.mjs")
    args = parser.parse_args()
    if not __debug__:
        parser.error("cross_priority requires enabled assertions")
    host = args.pi_host or BINS / "plugins/pi/host.mjs"
    if args.pi_host and not host.is_file():
        parser.error("missing Pi host script")
    for case in [args.case] if args.case else CASES:
        started = time.monotonic()
        print("W26 starting", case, flush=True)
        with ExitStack() as stack:
            root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="w26-")))
            lab = Lab(root)
            markers = setup(lab, stack, host.resolve() if host.is_file() else None)
            pi = subprocess.check_output([lab.env["MPA_PI_BIN"], "--version"], cwd=root,
                                         env=lab.env, text=True, timeout=10).strip()
            result = exercise(lab, case, markers)
        print("W26", json.dumps(dict(result, pi=pi, elapsed_s=round(time.monotonic() - started, 3))), flush=True)
