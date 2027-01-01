"""M85: upgrade real workbench decisions and reconcile the backup point.

Use writer 62 and candidate 63. The only user operations are structured
requests against local temporary daemons. No harness or model is started.
"""

import argparse
import json
from pathlib import Path
import secrets
import subprocess
import tempfile

from roadmap_lab import nonce
from writer_rehearsal import Rehearsal, digest, notices, read, refused, writer


def create(lab):
    agent = str(secrets.randbelow(10**12) + 100000)
    lab.request("orchestrator/agents/spawn", dict(id=agent, name=nonce()), code=201)
    lab.new_project("a")
    lab.write(action="join", agent=agent, harness="pi")
    lab.write(action="leader", agent=agent)
    instance = lab.board()["instance"]
    policy = lab.api("secretary", action="access", project="a", instance=instance, version=0, enabled=True)
    cases = {}
    for key, approve in [("declined", False), ("held", True), ("waiting", None)]:
        op = dict(kind="create", work_kind="read_only", outcome=nonce(),
                  dispatch="execute" if approve is None else "hold")
        req = dict(action="work.submit", requires="conversation.actions.v2", project="a",
                   expected_instance=instance, expected_policy_version=policy["version"],
                   operation=op, request_id=nonce())
        if approve is not None:
            op["review"] = "before_dispatch"
            card = lab.api("conversation", **dict(req, action="work.preview"))
            assert card["requires_confirm"]
            req.update(approve=approve, **{k: card[k] for k in ("operation_id", "review_id", "revision")})
        reply = lab.api("conversation", **req)
        assert reply["status"] == ("done" if key == "held" else key), (key, reply["status"])
        if approve is not None:
            assert reply["operation_id"] == req["operation_id"] and reply["approved"] is approve
        else:
            assert reply["blocked"] == "project_execution_authorization_required"
        cases[key] = (req, reply)
    assert len({r["operation_id"] for _, r in cases.values()}) == 3
    return cases


def audit(lab, candidate, cases, *, issued=False):
    before = digest(lab.mailbox)
    report = lab.doctor(candidate, "--assignments")
    assert report == lab.doctor(candidate, "--assignments")
    assert digest(lab.mailbox) == before
    decisions = {r["operation"]: r for r in report["decisions"]}
    expected = dict(declined="closed", held="receipt_only",
                    waiting="receipt_only" if issued else "continue_or_withdraw")
    assert len(decisions) == 3
    for group in ("operations", "decisions", "workbench"):
        assert len(report[group]) == len(decisions)
        assert {row["operation"] for row in report[group]} == set(decisions)
    for key, (_, receipt) in cases.items():
        row = decisions[receipt["operation_id"]]
        assert row["uid"] == receipt["instance"]
        assert row["order_id"] == receipt.get("order_id")
        assert row["disposition"]["status"] == expected[key], (key, row["disposition"])
    n = 2 if issued else 1
    expected_orders = {(r["instance"], r["order_id"]) for _, r in cases.values() if r.get("order_id")}
    assert len(expected_orders) == n
    for group in ("roots", "orders", "attempts"):
        assert len(report[group]) == n
        assert {(r["uid"], r["order_id"]) for r in report[group]} == expected_orders
    for attempt in report["attempts"]:
        row = decisions[attempt["operation"]]
        assert attempt["state"] == "completed" and attempt["action"] == "root"
        assert (attempt["uid"], attempt["order_id"]) == (row["uid"], row["order_id"])
    assert not report["without_operation"] and not report["runs"]
    with read(lab.mailbox) as db:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert db.execute("PRAGMA foreign_key_check").fetchall() == []
        # Capture the actual appointment terms and blocked notices, not
        # just the headcount or the current display name of a project.
        seats = {}
        for name, uid, data in db.execute("""
            SELECT b.project,i.uid,b.body FROM work_boards b
            JOIN project_instances i ON i.project=b.project"""):
            board = json.loads(data)
            leader = board["leader"]
            assert leader and board["appointments"][leader]
            seats[name] = (uid, leader, board["appointments"][leader])
        blocked = notices(db)
        assert blocked == ([cases["waiting"][1]["order_id"]] if issued else [])
    assert {b["instance"] for b in report["boards"]} == {r[0] for r in seats.values()}
    imports = report["snapshots"]
    assert len(imports) == len(seats) and all(r["matched"] for r in imports)
    assert {r["uid"] for r in imports} == {r[0] for r in seats.values()}
    data = {key: report[key] for key in ("operations", "decisions", "workbench", "attempts", "roots")}
    return dict(data, snapshots=imports, seats=seats, blocked=blocked)


def replay(lab, cases):
    for req, receipt in cases.values():
        assert lab.api("conversation", **req) == receipt
        assert lab.api("conversation", action="receipt", project="a", request_id=req["request_id"]) == receipt


def rehearse(lab, old, candidate):
    binary = candidate / "agent-channel"
    with lab.daemon(old / "agent-channel") as live:
        original = create(lab)
        replay(lab, original)
        pause = lab.doctor(old, "--pause")["maintenance"]
        assert live.wait(timeout=10) == 0 and pause["phase"] == "paused"
    assert writer(lab.mailbox) == 62
    bundle = lab.home / "before"
    sha = lab.doctor(old, "--backup", bundle)["sha256"]
    assert lab.doctor(old, "--verify-backup", bundle, "--digest", sha)["verified"]
    previous = audit(lab, candidate, original)
    assert lab.doctor(old, "--resume", pause["id"])["writable"]
    lab.storage(binary, "storage-migrate")
    assert writer(lab.mailbox) == 63
    refused(lab, old / "agent-channel")
    assert audit(lab, candidate, original) == previous

    # Only the original, live installation receives the new execution grant.
    # The old rejected decision stays rejected. The held root stays held.
    with lab.daemon(binary):
        replay(lab, original)
        lab.write(action="automatic", on=True)
        req, waiting = original["waiting"]
        saved = lab.api("conversation", action="receipt", project="a", request_id=req["request_id"])
        assert saved["status"] == "done" and saved["operation_id"] == waiting["operation_id"]
        assert saved["order_id"] != original["held"][1]["order_id"]
        current = dict(original, waiting=(req, saved))
        replay(lab, current)
        orders = {row["id"]: row for row in lab.board()["orders"]}
        assert orders[original["held"][1]["order_id"]]["hold"]
        assert len(orders) == 2
        # Preserve effects that will be absent from the restored copy.
        lab.api("secretary", action="subscribe", project="a", request_id=nonce(), kind="blocked", enabled=True)
        lab.write(action="hold", id=saved["order_id"])
        lab.new_project("late")
        agent = str(secrets.randbelow(10**12) + 2 * 10**12)
        lab.request("orchestrator/agents/spawn", dict(id=agent, name=nonce()), code=201)
        lab.write("late", action="join", agent=agent, harness="pi")
        lab.write("late", action="leader", agent=agent)
        late = lab.board("late")["instance"]
    after = audit(lab, candidate, current, issued=True)
    assert set(previous["seats"]) == {"a"} and set(after["seats"]) == {"a", "late"}
    assert after["seats"]["a"] == previous["seats"]["a"]
    assert after["seats"]["late"][:2] == (late, agent)
    with lab.daemon(binary):
        replay(lab, current)
    assert audit(lab, candidate, current, issued=True) == after

    # Restoring the old bundle cannot prove the later issuance did not
    # happen. Match by operation, keep the copy isolated, never re-submit.
    dest = lab.home / "restore"
    args = ("--restore", bundle, "--into", dest, "--digest", sha)
    report = lab.doctor(candidate, *args)
    assert report["phase"] == "isolated" and lab.doctor(candidate, *args) == report
    lab.roots(dest / "copy")
    assert writer(lab.mailbox) == 63
    # A working client must not be able to start the backup and silently
    # re-issue the pending operation. Exercise the real maintenance lock.
    before = digest(lab.mailbox)
    status = lab.storage(binary)
    assert not status["writable"] and status["maintenance"]["phase"] == "isolated"
    assert status["maintenance"]["id"] == report["id"]
    for action in ("serve", "admin-serve", "storage-migrate"):
        result = subprocess.run(
            [binary, "--state-dir", lab.root / "state", action],
            cwd=lab.home, env=lab.environment(binary), stdin=subprocess.DEVNULL,
            capture_output=True, timeout=10,
        )
        assert result.returncode and b"maintenance_active" in result.stderr, action
        assert digest(lab.mailbox) == before
    restored = audit(lab, candidate, original)
    assert restored == previous
    missing = {r["uid"] for r in after["snapshots"]} - {r["uid"] for r in restored["snapshots"]}
    assert missing == {late} and "late" not in restored["seats"]
    assert not restored["blocked"] and after["blocked"] == [saved["order_id"]]
    issued = {row["operation"]: row["order_id"] for row in after["decisions"]}
    changed = [row["operation"] for row in restored["decisions"]
               if issued[row["operation"]] != row["order_id"]]
    assert changed == [waiting["operation_id"]]
    print("62 -> 63, three original operations, one post-backup issuance, "
          "one new snapshot, appointment and notice, one declined, "
          "no duplicate or execution, restore stays isolated")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--previous", type=Path, required=True, help="Writer 62 binary directory")
    parser.add_argument("--candidate", type=Path, required=True, help="Writer 63 binary directory")
    args = parser.parse_args()
    if not __debug__:
        parser.error("run with Python assertions enabled")
    with tempfile.TemporaryDirectory(prefix="mpa-recovery-") as tmp:
        rehearse(Rehearsal(Path(tmp)), args.previous.resolve(strict=True), args.candidate.resolve(strict=True))


if __name__ == "__main__":
    main()
