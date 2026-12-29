"""Build V25 input through an unchanged v0.7.1 or M71 daemon and real Pi.

Only disposable loopback sources and temporary project roots are used. Preserve
the old wire shapes here even when the current application removes them.
Opaque markers carry structured tool frames, providing no conversation evidence.
"""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
import time

from autonomy_lab import HostTrace
from matter_recovery import restart
from model_handover import doctor
from personal_tools import model_input, setup, turns
from roadmap_lab import nonce
from workbench_upgrade import UpgradeLab, readonly, writer


class LegacyLab(UpgradeLab):
    def select(self, bins):
        # Support both release archives and isolated cargo builds. An old
        # daemon must never borrow a host script from the candidate checkout.
        script = bins / "plugins/pi/host.mjs"
        if not script.is_file() and bins.parts[-2:] == ("target", "release"):
            script = bins.parent.parent / "plugins/pi/host.mjs"
        extension = script.parent / "extensions/agent-channel.js"
        assert script.is_file() and extension.is_file(), script
        self.bins = bins
        self.env.update(AGENT_CHANNEL_BIN=str(bins / "agent-channel"),
                        MPA_PI_HOST_SCRIPT=str(script), MPA_PI_EXTENSION_SCRIPT=str(extension))

    def serve(self, bins=None):
        return super().serve(bins or self.bins)

    def spawn(self, agent, bins=None):
        return super().spawn(agent, bins or self.bins)


def capture(lab, old, stack, expected_writer=None):
    """Return a paused, verified backup and stable references for comparison."""
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.7.1"
    lab.roots(lab.home / "legacy")

    def proposed(api, messages, names):
        # Model choices here are explicit protocol inputs to the old writer.
        assert any(name.endswith(api.tool) for name in names)
        cont = model_input(messages).get("continuation") or {}
        if any(m["role"] == "tool" for m in messages) or cont.get("state") == "done":
            return nonce()
        return api.tool, api.params

    manager = lab.account(stack, "director", "8691", "pi")
    spec = dict(outcome=nonce(), scope=nonce(), acceptance=nonce(), verification=nonce())
    manager.workflow = lambda *_: spec
    lab.env["MPA_SECRETARY_REVIEW_READS"] = "1"
    api = setup(lab, stack, proposed)
    lab.env.pop("MPA_SECRETARY_REVIEW_READS")
    manager_calls = stack.enter_context(HostTrace(manager))
    secretary_calls = stack.enter_context(HostTrace(api))
    version = writer(lab.root / "state/mailbox.sqlite3")
    assert version in (54, 55), version
    if expected_writer is not None:
        assert version == expected_writer, (version, expected_writer)
    lab.profile("director")
    lab.service("manager", "director")
    for agent in ("8691", "8692"):
        lab.request("orchestrator/agents/spawn", dict(id=agent, name=nonce()), code=201)
    for project in ("a", "paused"):
        lab.new_project(project)
        lab.write(project, action="join", agent="8692", harness="pi", profile_id="desk", revision=1)
        lab.write(project, action="leader", agent="8692")
    old_order = dict(action="create", outcome=nonce(), scope=nonce(), acceptance=nonce())
    lab.write("paused", **old_order)
    lab.api("projects/paused/pause")
    for flags in ({}, {}, {"hold": True}, {"approval": True}):
        lab.write(**old_order, **flags)
    cancelled = lab.write(**old_order)["id"]
    lab.write(action="cancel", id=cancelled)
    before = lab.board()
    cfg = dict(expected_instance=before["instance"], goal=before["orders"][2]["id"],
               children="none", meetings=False, max_calls=3,
               deadline_ms=int(time.time() * 1000) + 3_600_000)
    preview = lab.work(action="grant.preview", **cfg)
    grant = lab.work(action="grant.apply", request_id=nonce(), review_id=preview["review_id"], **cfg)
    assert grant["state"] == "active"
    lab.api("director", action="appoint", epoch=0, agent="8691", projects=["a"],
            level=2, expires_ms=4102444800000, advice_calls=1)
    page = turns(lab)
    lab.api("secretary", action="personal.budget", request_id=nonce(), turns=12,
            to=page["peer"]["address"], expected=page["budget"])

    def submit():
        current = turns(lab)
        request = dict(action="personal.send", request_id=nonce(), text=nonce(),
                       to=current["peer"]["address"], fingerprint=current["model"]["fingerprint"])
        lab.api("secretary", **request)
        return request

    def wait(key, state):
        def reached(page):
            if not page["items"] or page["items"][-1]["request_id"] != key:
                return False
            turn = page["items"][-1]
            if turn["status"] in ("done", "interrupted"):
                assert turn["status"] == state, (turn["status"], turn.get("reason"), state)
            return turn["status"] == state
        return lab.until(lambda: turns(lab), reached, timeout=45)

    # Both old writers require an identified project before billing the
    # appointed manager. Anchor it through a one-use verified scope read.
    api.tool, api.params = "chat_lookup", dict(project="a", view="progress")
    first = submit()
    permission, = wait(first["request_id"], "waiting")["pending"]
    assert permission["kind"] == "permission" and permission["resource"]["project"] == "a"
    api.tool = "chat_goal"
    api.params = dict(project="a", action="create", dispatch="register", **spec)
    granted = lab.api("secretary", action="personal.decide", id=permission["id"],
                      revision=permission["revision"], decision="once")
    assert granted["state"] == "allowed_once"
    # A one-use read supplies no delegation. Both writers must present
    # the manager's result for explicit review before creating the draft.
    review, = lab.until(lambda: turns(lab), lambda p: p["pending"] and
                        p["pending"][0]["state"] == "pending" and
                        p["pending"][0]["effect"]["action"] == "create",
                        timeout=20)["pending"]
    assert review["kind"] == "plan" and review["turn"] == first["request_id"]
    lab.api("secretary", action="personal.decide", id=review["id"], revision=review["revision"],
            review_id=review["review_id"], decision="approve")
    done = wait(first["request_id"], "done")["items"][-1]
    draft = done["business"]["result"]["goal"]
    policy = lab.api("director", action="manager")["policy"]
    assert policy["advice_used"] == policy["advice_calls"] == manager_calls.accepted == 1
    waiting = None
    if version == 55:
        # Only writer 55 supports a parked order wait. Its wait requires
        # the default business read policy, applied to a new turn on boot.
        restart(lab, stack, api)
        api.tool = "chat_follow"
        api.params = dict(action="status", request=done["business"]["id"], wait_for_change=True)
        waiting = submit()["request_id"]
        parked = wait(waiting, "waiting")["items"][-1]
        assert parked["progress"]["wait"]["order"]["order_id"] == draft
    decisions = {}
    for decision, state in (("cancel", "cancelled"), ("deny", "denied"), (None, "pending")):
        api.tool = "chat_goal"
        api.params = dict(project="a", action="create", dispatch="register", **spec)
        api.params["outcome"] = nonce()
        key = submit()["request_id"]
        plan, = wait(key, "waiting")["pending"]
        if decision:
            lab.api("secretary", action="personal.decide", id=plan["id"],
                    revision=plan["revision"], decision=decision)
            assert wait(key, "interrupted")["items"][-1]["reason"] == state
        decisions[plan["id"]] = state
    page = turns(lab)
    lab.api("secretary", action="personal.budget", request_id=nonce(), turns=0,
            to=page["peer"]["address"], expected=page["budget"])
    assert turns(lab)["budget"]["remaining"] == 0
    boards = {p: lab.board(p) for p in ("a", "paused")}
    assert boards["paused"]["status"] == "paused" and not boards["a"]["automatic"]
    orders = boards["a"]["orders"]
    assert [o["state"] for o in orders] == ["READY", "READY", "LOCKED", "LOCKED", "CANCELLED", "DRAFT"]
    assert orders[2]["hold"] and orders[3]["approval"] and orders[5]["id"] == draft
    assert not any(o["run"] for b in boards.values() for o in b["orders"])
    pause = doctor(lab, "--pause")["maintenance"]
    assert api.process.wait(timeout=25) == 0 and pause["phase"] == "paused"
    bundle = lab.home / "legacy-backup"
    digest = doctor(lab, "--backup", bundle)["sha256"]
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest)["verified"]
    assert manager_calls.accepted == 1
    return dict(writer=version, bins=old, boards=boards, bundle=bundle, digest=digest, pause=pause["id"],
                decisions=decisions, waiting=waiting, grant=grant["grant_id"], first=first, draft=draft,
                metrics=dict(model_requests=manager_calls.posts + secretary_calls.posts,
                             approvals=2, dispatches=manager_calls.accepted, runs=0,
                             roots=sum(not o.get("parent") for b in boards.values() for o in b["orders"])))


def verify_restore(lab, original):
    """Restore with its matching old program, without authorizing new work."""
    lab.select(original["bins"])
    lab.roots(lab.home / "check")
    dest = lab.home / "rollback"
    restore = ("--restore", original["bundle"], "--into", dest, "--digest", original["digest"])
    result = doctor(lab, *restore)
    assert result["phase"] == "isolated" and doctor(lab, *restore) == result
    restored = dest / "copy/state/mailbox.sqlite3"
    assert writer(restored) == original["writer"]
    with readonly(restored) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        for project, board in original["boards"].items():
            saved, = db.execute("SELECT body FROM work_boards WHERE project=?", (project,)).fetchone()
            assert db.execute("SELECT uid FROM project_instances WHERE project=?",
                              (project,)).fetchone() == (board["instance"],)
            assert db.execute("SELECT status FROM projects WHERE name=?",
                              (project,)).fetchone() == (board["status"],)
            data = json.loads(saved)
            assert data["automatic"] == board["automatic"]
            assert [(o["id"], o["state"], o["hold"], o["approval"]) for o in data["orders"]] == [
                (o["id"], "READY" if o["state"] == "LOCKED" else o["state"], o["hold"], o["approval"])
                for o in board["orders"]
            ]
        policy = json.loads(db.execute("SELECT policy FROM director_manager").fetchone()[0])
        assert policy["advice_calls"] == policy["advice_used"] == 1
        assert db.execute("SELECT state FROM goal_grants WHERE id=?",
                          (original["grant"],)).fetchone() == ("active",)
        assert db.execute("SELECT COUNT(*) FROM work_runs").fetchone() == (0,)
        assert db.execute("SELECT turns FROM chat_budgets ORDER BY seq DESC LIMIT 1").fetchone() == (0,)
        for key, state in original["decisions"].items():
            assert db.execute("SELECT state FROM chat_requests WHERE id=?", (key,)).fetchone() == (state,)
        if original["waiting"]:
            assert db.execute("SELECT status FROM personal_turns WHERE request_id=?",
                              (original["waiting"],)).fetchone() == ("waiting",)
    lab.roots(dest / "copy")
    lab.invoke("agent-channel", "serve", fail=True, timeout=10)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="v25-") as home, ExitStack() as stack:
        lab = LegacyLab(Path(home))
        sample = capture(lab, args.legacy_bin_dir.resolve(), stack)
        verify_restore(lab, sample)
        print("V25 legacy fixture, writer", sample["writer"], "backup and isolated restore verified")
        print("AUTONOMY " + json.dumps(sample["metrics"]))
