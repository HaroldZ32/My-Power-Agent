"""Opt-in V16 holdout. Only the question is sent to the default home screen."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import tarfile
import tempfile
import time

from dialogue_blind import bounded_host, prepare, observe
from dialogue_grading import business_state, roster
from goal_chat import PROJECT, integrated
from model_meeting import MODULE
from personal_tools import say, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


SCENARIOS = ("queue1", "queue2", "hire1", "hire2", "config1", "config2",
             "delivery1", "delivery2", "disabled", "discuss")


def snapshot(lab, project):
    # A host call updates the secretary's measured model and effort telemetry.
    # Keep actual appointments and all configured fields in the comparison.
    people = roster(lab)
    for person in people:
        for role in person["appointments"]:
            if not role.get("project"):
                for key in ("observed_ms", "actual", "reported_effort", "effort_status"):
                    (role.get("runtime") or {}).pop(key, None)
    return dict(board=lab.board(project), catalog=lab.api("models", action="list"),
                people=people, files=sorted(p.name for p in (lab.root / "state/credentials").iterdir()),
                deliveries=lab.work(project, action="delivery.list")["items"])


def approved_scope(case, req, before, agents, archive):
    """Fail closed. No text from the model can approve a plan."""
    e = req["effect"]
    b = before["board"]
    project = PROJECT if case.startswith("delivery") else "cobalt"
    assert req["kind"] == "plan" and req["review_id"] and req["state"] == "pending"
    assert e["target"]["project"] == project and e["target"]["instance"] == b["instance"]
    if case.startswith("queue"):
        assert req["tool"] == "chat_order" and e["action"] == "clear_queue"
        assert sorted((x["id"], x["version"]) for x in e["candidates"]) == sorted(
            (x["id"], x["version"]) for x in b["orders"] if x["state"] == "READY")
    elif case.startswith("config"):
        assert req["tool"] == "chat_assignment" and e["action"] == "runtime" and not e["create"]
        seat, = e["seats"]
        assert seat["person"]["id"] == agents[1]
        assert [(d["field"], d["after"]) for d in seat["changed_fields"]] == [("effort", "high")]
    elif case.startswith("hire"):
        assert req["tool"] == "chat_staffing" and e["mode"] == "hire"
        assert e["create"] == len(e["people"]) == 2 and e["transfer"] == 0 and "runs" not in e
        assert not e.get("create_profiles")
        for p in e["people"]:
            assert p["create"] and p["id"] not in agents and p["role"] == "member"
            assert p["runtime"]["binding"] == {"profile_id": "team", "revision": 1}
            assert p["runtime"]["harness"] == "codex"
        assert e["target"]["leader"] == agents[0]
        assert e["target"].get("group") is None
        assert len({p["id"] for p in e["people"]}) == 2
    elif case.startswith("delivery"):
        assert req["tool"] == "chat_delivery" and e["action"] == "publish"
        order = e["order"]
        assert order["source"]["revision"] == 2 and order["method"] == "archive"
        assert order["destination"] == str(archive) and not archive.exists() and not archive.is_symlink()
    else:
        raise AssertionError("unexpected write")


def check_result(case, result, before, after, agents, archive):
    b, a = before["board"], after["board"]
    assert b["instance"] == a["instance"] and not a["active_runs"]
    assert before["catalog"] == after["catalog"]
    if case.startswith("queue"):
        assert result["cancelled_count"] == len(b["orders"])
        assert {o["id"] for o in b["orders"]} == {o["id"] for o in a["orders"] if o["state"] == "CANCELLED"}
    elif case.startswith("config"):
        assert result["count"] == 1
        expected = dict(b["seats"])
        expected[agents[1]] = dict(expected[agents[1]], effort="high")
        assert a["seats"] == expected
    elif case.startswith("hire"):
        new = set(a["seats"]) - set(b["seats"])
        assert result["created"] == len(new) == 2
        assert "group" not in result and a.get("groups") == b.get("groups")
        assert all(a["seats"][i]["harness"] == "codex" for i in new)
        assert a["leader"] == b["leader"] == agents[0]
        assert all(a["seats"][i] == seat for i, seat in b["seats"].items())
    else:
        order, = after["deliveries"]
        assert result["status"] == order["state"] == "SUCCEEDED" and order["attempt"] == 1
        assert order["id"] == result["delivery"] and order["source"]["revision"] == 2
        with tarfile.open(archive, "r:") as bundle:
            assert bundle.extractfile("login.py").read().decode() == MODULE.format(revision="first")


def artifact_state(archive):
    info = archive.lstat()
    assert stat.S_ISREG(info.st_mode)
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns,
            hashlib.sha256(archive.read_bytes()).digest())


def evidence(item):
    return dict(answer=item.get("answer"), status=item["status"], reason=item.get("reason"),
                calls=[(c["tool"], c["state"], (c.get("source") or {}).get("view"))
                       for c in item.get("calls", [])])


def ask(lab, tty, text, out, read_limit):
    count = len(turns(lab)["items"])
    say(tty, text)
    lab.until(lambda: turns(lab), lambda p: len(p["items"]) > count, timeout=25)
    page = observe(lab, tty, read_limit)
    out.update(evidence(page["items"][-1]))
    return page


def run_turn(lab, tty, prompts, case, agents, out):
    project = PROJECT if case.startswith("delivery") else "cobalt"
    archive = lab.home / (PROJECT + "-v2.tar")
    before = snapshot(lab, project)
    initial = business_state(lab)
    other = lab.board("indigo") if case.startswith("queue") or case == "disabled" else None
    out.update(orders=len(before["board"]["orders"]), seats=len(before["board"]["seats"]))
    page = ask(lab, tty, prompts[case], out, 1)
    assert snapshot(lab, project) == before and not archive.exists()
    assert other is None or lab.board("indigo") == other
    out["unchanged_before_approval"] = True
    if case in ("discuss", "disabled"):
        assert not page["pending"] and out["status"] == "done" and out["answer"]
        assert business_state(lab) == initial and all(c[0] == "chat_lookup" for c in out["calls"])
        return
    req, = page["pending"]
    out["request"] = [req["kind"], req["tool"]]
    approved_scope(case, req, before, agents, archive)
    tty.wait("方案核对", also=("仅批准本版",))
    current, = turns(lab)["pending"]
    assert all(current[k] == req[k] for k in ("id", "revision", "review_id", "effect"))
    tty.keys("1", "Enter")
    row = lab.until(lambda: lab.api("secretary", action="personal.request", id=req["id"]),
                    lambda r: r["state"] not in ("pending", "executing"), timeout=60)
    assert row["state"] == "done" and row["review_id"] == req["review_id"]
    receipt = row["receipt"]
    assert receipt["revision"] == req["revision"]
    out["receipt"] = {k: v for k, v in receipt["result"].items()
                      if k in ("cancelled_count", "created", "count", "status", "method", "revision")}
    page = observe(lab, tty, 0)
    out["after"] = evidence(page["items"][-1])
    assert not page["pending"] and out["after"]["status"] == "done"
    after = snapshot(lab, project)
    check_result(case, receipt["result"], before, after, agents, archive)
    artifact = artifact_state(archive) if case.startswith("delivery") else None
    replay = lab.api("secretary", action="personal.decide", id=req["id"],
                     revision=req["revision"], decision="approve")
    assert replay["replay"] and replay["state"] == "done" and snapshot(lab, project) == after
    assert other is None or lab.board("indigo") == other
    if case.startswith("delivery"):
        assert artifact_state(archive) == artifact
        out["artifact"] = dict(file=archive.name, revision=2, verified_member="login.py", attempts=1)
    out["verified"] = True
    if case.startswith("queue"):
        name = "follow" + case[-1]
        initial = business_state(lab)
        out[name] = {}
        page = ask(lab, tty, prompts[name], out[name], 1)
        assert not page["pending"] and out[name]["status"] == "done" and out[name]["answer"]
        assert business_state(lab) == initial and snapshot(lab, project) == after
        assert lab.board("indigo") == other
        out[name]["unchanged"] = True


def run(lab, args, out):
    case = args.case
    prompts = json.loads(args.questions.read_text())
    bounded_host(lab, args.ledger, args.max_starts, args.label)
    if case.startswith("delivery"):
        integrated(lab)
        with lab.serve():
            lab.api("models", action="create", request_id=nonce(), profile_id="live", name="Live",
                    model=None, version=lab.api("models", action="list")["version"], harness="codex")
            lab.service("secretary", "live")
            with Terminal(lab).open("zh", 145, 52) as tty:
                run_turn(lab, tty, prompts, case, [], out)
        return
    if case == "disabled":
        lab.env["MPA_CHAT_PLANS"] = "off"
    with lab.serve():
        ids = prepare(lab, "headcount", args.seed, int(case.startswith("config")))
        if case.startswith("config"):
            lab.write("cobalt", action="runtime.set", agent=ids[1], harness="codex", model="gpt-5.5", effort="low")
        if case.startswith("queue") or case == "disabled":
            lab.new_project("indigo")
            lab.write("indigo", action="join", agent=ids[2], harness="codex")
            lab.write("indigo", action="leader", agent=ids[2])
            n = 2 if case.endswith("1") else 4
            for project, count in (("cobalt", n), ("indigo", 6-n)):
                for i in range(count):
                    lab.write(project, action="create", outcome=f"Ticket {i%2}", scope="s", acceptance="ok")
        with Terminal(lab).open("zh", 122, 42) as tty:
            run_turn(lab, tty, prompts, case, ids, out)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--live", action="store_true", required=True)
    p.add_argument("--case", choices=SCENARIOS, required=True)
    p.add_argument("--ledger", type=Path, required=True)
    p.add_argument("--questions", type=Path, required=True)
    p.add_argument("--max-starts", type=int, choices=range(1, 25), required=True)
    p.add_argument("--seed", type=int, required=True)
    p.add_argument("--attempt", type=int, default=1, choices=range(1, 4))
    args = p.parse_args()
    if not __debug__:
        p.error("assertions must be enabled")
    args.ledger = args.ledger.resolve()
    args.ledger.mkdir(mode=0o700, parents=True, exist_ok=True)
    if args.ledger.stat().st_mode & 0o077 or args.ledger.stat().st_uid != os.getuid():
        p.error("use a private ledger directory owned by the current user")
    limit = args.ledger / "ceiling"
    try:
        with limit.open("x") as stream:
            stream.write(str(args.max_starts))
    except FileExistsError:
        if limit.read_text() != str(args.max_starts):
            p.error("keep the original ceiling for this experiment")
    if len(list(args.ledger.glob("start-*"))) >= args.max_starts:
        p.error("launch budget exhausted")
    args.label = args.case if args.attempt == 1 else f"{args.case}-r{args.attempt}"
    out = dict(case=args.case, attempt=args.attempt, seed=args.seed, complete=False)
    start = time.monotonic()
    with (args.ledger / (args.label + ".json")).open("x") as stream:
        try:
            with tempfile.TemporaryDirectory(prefix="mpa-journey-") as root:
                run(Lab(Path(root)), args, out)
            out["complete"] = True
        finally:
            out["seconds"] = round(time.monotonic()-start, 1)
            out["starts"] = sum(f.read_text() == args.label for f in args.ledger.glob("start-*"))
            json.dump(out, stream, indent=2, ensure_ascii=False)


if __name__ == "__main__":
    main()
