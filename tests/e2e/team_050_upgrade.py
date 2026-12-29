"""J6 and V12. Upgrade and restore real 0.4.0 and 0.5.0 releases in isolation."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from model_handover import doctor, transfer
from roadmap_lab import BINS, nonce
from terminal_lab import Terminal
from workbench_upgrade import (CURRENT_MAILBOX_WRITER, UpgradeLab, check_writer_upgrade, managed_upgrade,
                               readonly, retired_grant, writer)

LEAD, DEV, SENDER, READER = "8561", "8562", "8563", "8564"
NOTE = "fixturepineapple"
PRIVATE = "fixture-private-mailbox"
REPORT = "fixture-visible-report"


def channel(lab, who, **request):
    path = lab.root / "state/credentials" / f"agent-{who}.json"
    env = dict(lab.env, AGENT_CHANNEL_ID=who, AGENT_CHANNEL_TOKEN=json.loads(path.read_text())["token"])
    result = lab.cli("agent-channel", "call", json.dumps(request), env=env)
    assert result["ok"], result.get("error")
    return result


def create_work(lab, old, stack, version):
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == f"mpa {version}".encode()
    lab.roots(lab.home / "primary")
    lead = lab.account(stack, "lead", LEAD, "pi")
    dev = lab.account(stack, "dev", DEV, "pi")

    def fixture(api, req, _identity):
        if api is lead:
            return dict(action="wait", note="Waiting for handoff", actions=[
                dict(action="create", owner=DEV, outcome="Record interval", scope="interval",
                     acceptance="Write 600", write_paths=["interval.txt"])])
        if len([m for m in req["messages"] if m["role"] == "tool"]) == 1:
            return dict(tool="write", args=dict(path="interval.txt", content="600\n"))
        return dict(action="submit", evidence="Legacy version with 600 seconds")

    lead.workflow = dev.workflow = fixture
    with lab.serve(old):
        lab.new_project("a", {"interval.txt": "0\n"})
        for key, api in lab.apis.items():
            lab.profile(key)
            lab.spawn(api.owner, old)
            lab.write(action="join", agent=api.owner, harness="pi", profile_id=key, revision=1)
        lab.write(action="leader", agent=LEAD)
        uid = lab.board()["instance"]
        lab.api("secretary", action="access", project="a", enabled=True, instance=uid,
                version=lab.api("secretary", action="status")["version"])
        subscription = dict(action="subscribe", project="a", kind="blocked", enabled=True,
                            timezone="UTC+08:00", minute=540, request_id=nonce())
        receipt = lab.api("secretary", **subscription)
        legacy_pair = lab.pair("legacy")
        lab.write(action="create", scope="later", outcome="Still pending", acceptance="Review", hold=True)
        goal = lab.write(action="create", scope="interval", outcome="Update interval", acceptance="600 seconds",
                         write_paths=["interval.txt"])
        cfg = dict(expected_instance=uid, goal=goal["id"], max_calls=2, children="scope",
                   deadline_ms=int(time.time()*1000)+1_800_000, meetings=False)
        review = lab.work(action="grant.preview", **cfg)
        request = dict(action="grant.apply", request_id=nonce(), review_id=review["review_id"], **cfg)
        grant = lab.work(**request)
        b = lab.until(lab.board, lambda b: len(b["orders"]) == 3
                      and b["orders"][2]["state"] == "SUBMITTED" and not b["active_runs"], timeout=50)
        assert b["orders"][2]["snapshot_id"] and not b["automatic"]
        spent, = lab.work(action="grant.list", expected_instance=uid)["grants"]
        assert spent["state"] == "exhausted" and spent["remaining"] == 0
        # Only a real old writer can issue the second grant. Its unused
        # authority must never follow the project to the receiving machine.
        held = lab.write(action="create", scope="Held", hold=True, outcome="Do not start", acceptance="Wait")
        transfer_cfg = dict(cfg, goal=held["id"], children="none", max_calls=3)
        preview = lab.work(action="grant.preview", **transfer_cfg)
        active = lab.work(action="grant.apply", request_id=nonce(), review_id=preview["review_id"], **transfer_cfg)
        assert active["state"] == "active" and active["remaining"] == 3
        b = lab.board()
        assert not b["active_runs"] and b["orders"][-1]["hold"]
        memory = channel(lab, DEV, op="memory_add", tier="l1", content=NOTE,
                         title="Private example", request_id=nonce())
        assert memory
    print(f"v{version} created held work, a pending candidate, exhausted and unused goal grants", flush=True)
    return dict(board=b, request=request, grant=grant, active=active, pair=legacy_pair,
                subscription=subscription, receipt=receipt)


def verify_grants(db, ctx, transferred=False):
    uid = ctx["board"]["instance"]
    states = db.execute("SELECT id,goal,state,body->>'remaining' FROM goal_grants WHERE uid=? ORDER BY rowid",
                        (uid,)).fetchall()
    active = ctx["active"]
    assert states == [(ctx["grant"]["grant_id"], ctx["request"]["goal"], "exhausted", 0),
                      (active["grant_id"], active["goal"], "transferred" if transferred else "active", 3)]
    assert db.execute("SELECT id,order_id FROM work_runs ORDER BY id").fetchall() == ctx["runs"]


def legacy_mail(lab, old, ctx, version, original_writer):
    lab.env["MPA_HOST_MODE"] = "off"
    with lab.serve(old) as daemon:
        repo = lab.home / "resident"
        for args in [["init", "-q", "-b", "develop", str(repo)],
                     ["-C", str(repo), "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                      "commit", "-qm", "fixture", "--allow-empty"]]:
            subprocess.run(["git", *args], env=lab.env, cwd=lab.home, check=True, timeout=10)
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", "reports", "--location", str(repo))
        for agent in (SENDER, READER):
            lab.spawn(agent, old)
            lab.api(f"orchestrator/agents/{agent}/hire", project_name="reports", harness="pi",
                    is_leader=agent == SENDER)
        ctx["mail"] = dict(op="send", to=READER, request_id=nonce(), payload=PRIVATE)
        ctx["message"] = channel(lab, SENDER, **ctx["mail"])
        ctx["report"] = channel(lab, SENDER, op="send", to="0", request_id=nonce(), payload=REPORT)
        ctx["people"] = {p["id"]: p["identity"] for p in lab.api("people", action="list")["people"]}
        ctx["messages"] = lab.until(lambda: lab.api("secretary", action="messages", project="reports"),
                                    lambda m: REPORT in str(m), timeout=15)["messages"]
        assert PRIVATE not in str(ctx["messages"])
        ctx["subscriptions"] = lab.api("secretary", action="subscriptions", project="a")
        assert any(s["enabled"] for s in ctx["subscriptions"]["subscriptions"])
        # New client with old daemon must still open without new capabilities.
        with Terminal(lab).open("en", 100, 30, bins=BINS) as tty:
            tty.wait("Conversation")
            tty.type("UPGRADE-DRAFT-ONLY")
            tty.keys("Enter")
            tty.wait("Upgrade daemon for private chat", also=("UPGRADE-DRAFT-ONLY", "draft kept"))
            assert lab.api("secretary", action="messages", project="reports")["messages"] == ctx["messages"]
        ctx["pause"] = doctor(lab, "--pause")["maintenance"]
        assert daemon.wait(22) == 0 and ctx["pause"]["phase"] == "paused"
    ctx["bundle"] = lab.home / "old-backup"
    image = doctor(lab, "--backup", ctx["bundle"])
    ctx["digest"] = image["sha256"]
    assert doctor(lab, "--verify-backup", ctx["bundle"], "--digest", ctx["digest"]) == image
    box = lab.root / "state/mailbox.sqlite3"
    assert writer(box) == original_writer
    with readonly(box) as db:
        ctx["runs"] = db.execute("SELECT id,order_id FROM work_runs ORDER BY id").fetchall()
        assert sorted(key for _, key in ctx["runs"]) == sorted(o["id"] for o in ctx["board"]["orders"][1:3])
    print(f"v{version} writer {original_writer} paused, legacy mail, report, subscription and private memory backed up", flush=True)


def verify_project(lab, old, ctx):
    original = ctx["board"]
    uid = original["instance"]
    b = lab.board()
    assert b["instance"] == uid and b["leader"] == LEAD and b["seats"] == original["seats"]
    for before, after in zip(original["orders"], b["orders"], strict=True):
        assert "assistant_limit" not in after
        expected = dict(before)
        expected.pop("assistant_limit", None)
        if before["state"] == "SUBMITTED":
            expected["report_version"] = before["version"]
        if before["id"] == original["orders"][0]["id"]:
            expected.update(dispatch_intent="historical", dispatch_blocker="historical_hold")
        else:
            # Children inherit the root's original finite authorization.
            assert (before.get("parent") or before["id"]) in (ctx["request"]["goal"], ctx["active"]["goal"])
            expected.update(dispatch_intent="reconcile", dispatch_blocker="pending_reconciliation")
        if before["state"] == "WAITING" and before["note"]:
            q, = after["questions"]
            assert q["id"] == after["question_id"] and q["question"] == before["note"]
            assert q["asked_by"] == before["owner"] and not q["answer"] and q["asked_ms"] is None
            expected.update(questions=[q], question_id=q["id"])
        assert expected == after, {k for k in expected.keys() | after.keys() if expected.get(k) != after.get(k)}
    assert b["orders"][0]["hold"]
    old_board = lab.cli("mpa_project", "--no-auto-launch", "--json", "work", "--name", "a",
                        json.dumps(dict(action="list")), bins=old)
    assert old_board["orders"] == b["orders"]
    with Terminal(lab).open("en", 112, 32, bins=old) as tty:
        tty.wait("Conversation")
    assert lab.work(**ctx["request"]) == ctx["grant"]
    retired_grant(lab, action="grant.list", expected_instance=uid)
    retired_grant(lab, **dict(ctx["request"], request_id=nonce()))
    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        verify_grants(db, ctx)
    assert not lab.board().get("goal_execution") and not lab.board()["automatic"]
    assert lab.api("secretary", **ctx["subscription"]) == ctx["receipt"]
    assert lab.api("secretary", action="subscriptions", project="a") == ctx["subscriptions"]
    people = {p["id"]: p["identity"] for p in lab.api("people", action="list")["people"]}
    assert all(people[k] == v for k, v in ctx["people"].items())
    for agent in (LEAD, DEV, SENDER, READER):
        target = lab.api("contacts", id=agent)["contacts"][0]["address"]
        assert target["identity"] == people[agent]
        assert lab.api("direct", action="policy.get", to=target)["version"] == 0
    assert channel(lab, SENDER, **ctx["mail"]) == ctx["message"]
    item, = channel(lab, READER, op="receive", wait_ms=0)["messages"]
    assert item["payload"] == PRIVATE and item["id"] == ctx["message"]["messages"][0]["id"]
    assert item["sender"] == SENDER
    rows = lab.api("secretary", action="messages", project="reports")["messages"]
    assert rows == ctx["messages"] and REPORT in str(rows) and PRIVATE not in str(rows)
    mine = channel(lab, DEV, op="memory_search", query=NOTE, scopes=["l1"])
    assert NOTE in str(mine["hits"])
    assert NOTE not in str(channel(lab, LEAD, op="memory_search", query=NOTE, scopes=["l1"])["hits"])
    setting = lab.api("secretary", action="briefing.settings", project="a")
    assert not setting["enabled"] and setting["granted"]
    lab.request("conversation", dict(action="briefing.get", project="a"), token=ctx["pair"], code=403)
    lab.api("secretary", action="briefing.set", project="a", enabled=True, expected_instance=uid,
            version=setting["version"], policy_version=setting["policy_version"], request_id=nonce())
    lab.api("secretary", action="track", request_id=nonce(), project="a", text="Review marker")
    sources = lab.api("secretary", action="briefing.sources")
    assert sources["items"]
    for page in [sources, lab.api("secretary", action="work.answer", project="a", topic="progress", instance=uid),
                 lab.api("secretary", action="work.overview", project="a", view="orders", instance=uid)]:
        assert PRIVATE not in str(page) and NOTE not in str(page)
    assert lab.board()["orders"] == b["orders"]
    assert not lab.board()["active_runs"]
    print("Both clients read the same orders, no added permissions, private and report histories separate",
          flush=True)


def restore(lab, bins, ctx, label, expected):
    lab.select(bins)
    lab.roots(lab.home / ("check-" + label))
    dest = lab.home / ("restore-" + label)
    bundle, digest = ctx["bundle"], ctx["digest"]
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest)["sha256"] == digest
    args = ("--restore", bundle, "--into", dest, "--digest", digest)
    result = doctor(lab, *args)
    assert result["phase"] == "isolated" and doctor(lab, *args) == result
    lab.roots(dest / "copy")
    state = lab.root / "state"
    assert not any((state / "credentials").glob("agent-*.json"))
    assert not any((state / "model-sources").glob("*"))
    box = state / "mailbox.sqlite3"
    assert writer(box) == expected
    with readonly(box) as db:
        assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
        verify_grants(db, ctx)
        assert db.execute("SELECT count(*) FROM submissions WHERE payload LIKE '%UPGRADE-DRAFT-ONLY%'").fetchone() == (0,)
        if expected >= 48:
            assert db.execute("SELECT count(*) FROM personal_turns").fetchone() == (0,)
        board = json.loads(db.execute("SELECT body FROM work_boards WHERE project='a'").fetchone()[0])
        child = board["orders"][2]
        assert child["state"] == "SUBMITTED" and child["owner"] == DEV
        assert child["snapshot_id"] == ctx["board"]["orders"][2]["snapshot_id"]
        private = db.execute("SELECT sender,destination,project_name,payload FROM submissions WHERE request_id=?",
                             (ctx["mail"]["request_id"],)).fetchone()
        assert private[:3] == (SENDER, READER, "reports") and PRIVATE in private[3]
    with readonly(lab.root / "memory/agents" / DEV / "memory.sqlite3") as db:
        assert db.execute("SELECT content FROM memories WHERE agent_id=? AND title='Private example'",
                          (DEV,)).fetchone() == (NOTE,)
    assert b"maintenance_active" in lab.invoke("agent-channel", "serve", fail=True, timeout=10)
    print("Original bundle restored in isolation, writer", expected, flush=True)


def exercise(lab, old, stack, version="0.4.0"):
    original_writer = {"0.4.0": 38, "0.5.0": 47}[version]
    ctx = create_work(lab, old, stack, version)
    legacy_mail(lab, old, ctx, version, original_writer)
    primary = lab.root
    restore(lab, old, ctx, "old", original_writer)
    lab.roots(primary)
    doctor(lab, "--resume", ctx["pause"]["id"])
    lab.select(BINS)
    first = lab.cli("agent-channel", "storage-migrate")
    second = lab.cli("agent-channel", "storage-migrate")
    assert first["writable"] and second["writable"] and first["counts"] == second["counts"]
    check_writer_upgrade(lab, old)
    with lab.serve() as daemon:
        verify_project(lab, old, ctx)
        pause = doctor(lab, "--pause")["maintenance"]
        assert daemon.wait(22) == 0 and pause["phase"] == "paused"
    secret = json.loads((primary / "state/credentials" / f"agent-{LEAD}.json").read_text())
    transfer(lab, dict(secret=secret, token=ctx["pair"], pause=pause))
    with lab.serve():
        board = lab.board()
        assert board["instance"] == ctx["board"]["instance"] and not board.get("goal_execution")
        assert not board["active_runs"] and board["orders"][-1]["hold"]
        with readonly(lab.root / "state/mailbox.sqlite3") as db:
            verify_grants(db, ctx, transferred=True)
    restore(lab, BINS, ctx, "new", CURRENT_MAILBOX_WRITER)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    parser.add_argument("--version", choices=["0.4.0", "0.5.0"], default="0.4.0")
    args = parser.parse_args()
    old = args.legacy_bin_dir.resolve()
    with tempfile.TemporaryDirectory(prefix="team-upgrade-") as home, ExitStack() as stack:
        exercise(UpgradeLab(Path(home)), old, stack, args.version)
    if sys.platform.startswith("linux"):
        with tempfile.TemporaryDirectory(prefix="managed-") as home:
            managed_upgrade(Path(home), old, args.version)
