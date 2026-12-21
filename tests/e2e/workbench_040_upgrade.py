"""H4. Exercise a genuine v0.3.0 mailbox and its v0.4.0 upgrade on loopback."""
import argparse
from contextlib import closing, ExitStack
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import sys
import tempfile
import threading

from harness_profiles import MODELS, endpoint, login
from model_handover import credentials, doctor, get, open_meeting, whoami
from model_meeting import DEV, LEAD, change, order
from roadmap_lab import BINS, nonce
from workbench_upgrade import UpgradeLab, managed_upgrade, readonly, writer


class Workbench(UpgradeLab):
    def import_login(self, key):
        kind = {"agy": "agy-gemini", "pi": "pi"}[self.apis[key].kind]
        # The two Pi logins deliberately have the same display alias.
        return self.cli("mpa", "models", "source", "import", kind, "daily",
                        str(self.home / ("private-" + key)))["source_ref"]

    def models(self, bins, data=None):
        args = [] if data is None else [json.dumps(data)]
        raw = self.invoke("mpa", "models", *args, bins=bins)
        assert not any(api.secret.encode() in raw for api in self.apis.values())
        return json.loads(raw)

    def intake(self, step, **params):
        return self.api("secretary", action="intake", step=step, **params)


def setup(lab, stack, old):
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.3.0"
    lab.roots(lab.home / "primary")
    for key, owner in (("left", LEAD), ("right", DEV)):
        lab.account(stack, key, owner, "pi")
    api = lab.apis["native"] = stack.enter_context(endpoint("agy", 2))
    login(lab.home / "private-native", api)
    lab.refs["native"] = lab.import_login("native")
    assert lab.refs["left"]["source_id"] != lab.refs["right"]["source_id"]


def legacy_team(lab, old):
    lab.spawn(LEAD, old)
    for key in lab.refs:
        assert "effort" not in lab.profile(key)
    # This legacy standalone ID must not be split into model and effort.
    lab.api("models", action="create", version=lab.models(old)["version"], request_id=nonce(),
            profile_id="alternate", name="Alternate", harness="agy", model="independent-low",
            source_ref=lab.refs["native"])
    lab.service("manager", "native")
    source = lab.home / "input"
    source.mkdir()
    (source / "README.md").write_text("Disposable project\n")
    draft = lab.intake("start", request_id=nonce(), text="Add tests", project="a", goal="Login coverage",
                       acceptance="Unit and workflow", write_paths=["tests"], location=str(source))
    saved = lab.intake("approve", draft_id=draft["draft_id"], revision=draft["revision"],
                       review_id=draft["review_id"], request_id=nonce())
    receipts = []
    team = [dict(harness="pi", **change(agent, key)) for agent, key in [(LEAD, "left"), (DEV, "right")]]
    for plan in [dict(kind="person", agent=DEV, name="Robin"), dict(kind="team", leader=LEAD, add=team)]:
        req = dict(action="staffing", step="preview", project="a", expected_instance=saved["instance"],
                   draft_id=saved["draft_id"], revision=saved["revision"], plan=plan)
        preview = lab.api("secretary", **req)
        req.update(step="apply", request_id=nonce(), review_id=preview["review_id"])
        receipts.append((req, lab.api("secretary", **req)))
        saved = lab.intake("get", draft_id=saved["draft_id"])
    assert [s["action"] for s in saved["steps"]] == ["import", "person", "team"]
    assert saved["next"] == "goal"
    return saved, receipts


def edit(version, revision, name="Daily", **params):
    return dict(action="edit", version=version, request_id=nonce(), profile_id="left", revision=revision,
                name=name, harness="pi", model=MODELS["pi"], **params)


def mixed_clients(lab, old):
    catalog = lab.models(old)
    assert "runtime.effort.v1" in catalog["capabilities"], catalog["capabilities"]
    explicit = lab.models(BINS, edit(catalog["version"], 1, effort="high"))
    assert explicit["effort"] == "high" and explicit["source_ref"] == lab.refs["left"]
    # A pre-effort client sends a rename without an effort or a source.
    kept = lab.models(old, edit(lab.models(old)["version"], 2, name="Legacy rename"))
    assert kept["name"] == "Legacy rename" and kept["revision"] == 3
    assert kept["effort"] == "high" and kept["source_ref"] == lab.refs["left"]
    before = lab.models(old)
    changed = edit(before["version"], 3, source_ref=lab.refs["right"])
    assert b"reselect_effort" in lab.invoke("mpa", "models", json.dumps(changed), bins=old, fail=True)
    assert lab.models(old) == before
    print("Old client · rename retained high and the source, unreviewed source switch refused", flush=True)


def snapshot(lab, daemon, label):
    pause = doctor(lab, "--pause")["maintenance"]
    assert pause["phase"] == "paused" and daemon.wait(timeout=25) == 0
    bundle = lab.home / label
    backup = doctor(lab, "--backup", bundle)
    manifest = (bundle / "manifest.json").read_bytes()
    digest = hashlib.sha256(manifest).hexdigest()
    assert digest == backup["sha256"] and not any(a.secret.encode() in manifest for a in lab.apis.values())
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest) == backup
    doctor(lab, "--resume", pause["id"])
    return bundle, digest


def capture(lab, stack, old):
    setup(lab, stack, old)
    held, release = threading.Event(), threading.Event()

    def respond(api, request, identity):
        if "meeting" in str(identity):
            held.set()
            assert release.wait(40)
            return dict(action="ready")
        assert api.owner == LEAD
        active = next(o for o in lab.board()["orders"] if o.get("run"))
        if active["scope"] == "Delegation":
            # Keep the subtask unclaimed even when the old scheduler runs the meeting.
            task = dict(action="create", owner=DEV, scope="Pending", hold=True,
                        outcome="Check the report", acceptance="Reviewed")
            return dict(action="wait", note="Await review", actions=[task])
        return dict(action="submit", evidence="v0.3.0 report")

    for api in lab.apis.values():
        api.workflow = respond
    checkpoint = lab.home / "pending.sqlite3"
    primary = lab.root
    box = primary / "state/mailbox.sqlite3"
    with lab.serve(old) as daemon:
        saved, receipts = legacy_team(lab, old)
        old_catalog = lab.models(BINS)
        assert "runtime.effort.v1" not in old_catalog["capabilities"]
        req = edit(old_catalog["version"], 1, effort="high")
        error = lab.invoke("mpa", "models", json.dumps(req), bins=BINS, fail=True)
        assert b"invalid_model_setting" in error, error[:120]
        assert lab.models(BINS) == old_catalog
        print("v0.3.0 service rejected an unsupported new-client edit without changing any profile", flush=True)
        report = lab.write(action="create", scope="Report", outcome="Document evidence", acceptance="Review")
        parent = lab.write(action="create", scope="Delegation", outcome="Assign review", acceptance="Checked")
        lab.write(action="automatic", on=True)
        lab.until(lab.board, lambda b: order(b, report["id"])["state"] == "SUBMITTED", timeout=45)
        board = lab.until(lab.board, lambda b: order(b, parent["id"])["state"] == "WAITING", timeout=45)
        lab.write(action="automatic", on=False)
        child, = [o for o in board["orders"] if o.get("parent") == parent["id"]]
        assert child["owner"] == DEV and child["blockers"] == ["manual"]
        assert not lab.work(action="run.history", order_id=child["id"])["items"]
        identity = next(p["identity"] for p in lab.api("people", action="list")["people"] if p["id"] == DEV)
        run = order(board, report["id"])["delivery_run"]
        original = lab.work(action="run.history", run=run)["items"][0]
        assert original["claim"]["source_ref"] == lab.refs["left"]
        assert "requested_effort" not in original["claim"] and "sent_effort" not in original["session"]
        meeting = open_meeting(lab, "pending")
        try:
            lab.write(action="automatic", on=True)
            current = lab.until(lambda: get(lab, meeting), lambda m: held.is_set() and m["active"], timeout=40)
            lab.write(action="automatic", on=False)
            active, = current["active"]
            actor = active["owner"]
            replacement = "left" if actor == DEV else "right"
            plan, batch, receipt = lab.batch([change(actor, replacement)])
            assert plan["effects"][0]["after_run"] == active["run"]
            before = lab.board()
            assert before["pending_after"][actor] == active["run"]
            assert before["pending_runtimes"][actor]["source_ref"] == lab.refs[replacement]
            assert before["seats"][actor]["source_ref"] != lab.refs[replacement]
            # Capture the in-flight row atomically. Drain the real service before
            # taking the separate compatible backup used for the rollback drill.
            with readonly(box) as src, closing(sqlite3.connect(checkpoint)) as dst:
                src.backup(dst)
        finally:
            release.set()
        lab.until(lambda: get(lab, meeting), lambda m: not m["active"], timeout=35)
        secret = credentials(lab)
        backup = snapshot(lab, daemon, "compatible")
    original_dir = lab.home / "original"
    primary.rename(original_dir)
    shutil.copytree(original_dir, primary, ignore=shutil.ignore_patterns("*.sock", "mailbox.sqlite3*"))
    shutil.copy2(checkpoint, box)
    assert writer(box) == 35 and lab.cli("agent-channel", "storage-check")["writable"]
    print("v0.3.0 writer 35 · saved pending switch, open meeting, submitted report and three intake steps", flush=True)
    return dict(draft=saved, receipts=receipts, meeting=meeting, before=before, run=run, original=original,
                actor=actor, replacement=replacement, batch=batch, receipt=receipt, secret=secret,
                child=child["id"], identity=identity,
                backup=backup, report=report["id"], phase=current["phase"], defaults=old_catalog["defaults"],
                participants=[cell["agent"] for cell in current["cells"]])


def migrate(lab, old):
    lab.select(BINS)
    box = lab.root / "state/mailbox.sqlite3"
    before = lab.cli("agent-channel", "storage-check")
    assert before["writable"] and before["databases"][0]["min_writer"] == 35
    with closing(sqlite3.connect(box)) as lock:
        lock.execute("BEGIN IMMEDIATE")
        error = lab.invoke("agent-channel", "storage-migrate", fail=True, timeout=20)
        assert b"database is locked" in error, error[:160]
        lock.rollback()
    assert writer(box) == 35
    first = lab.cli("agent-channel", "storage-migrate")
    second = lab.cli("agent-channel", "storage-migrate")
    assert first["writable"] and first["counts"] == second["counts"] == before["counts"]
    current = writer(box)
    assert current >= 38 and not lab.cli("agent-channel", "storage-check", bins=old)["writable"]
    for cmd in ("storage-migrate", "serve"):
        error = lab.invoke("agent-channel", cmd, bins=old, fail=True, timeout=10)
        assert b"unsupported_storage_format" in error, error[:120]
    assert writer(box) == current
    print(f"Interrupted writer 35 upgrade, retried twice to {current}, old migration and daemon refused", flush=True)
    return current


def verify_profiles(lab, ctx, changed):
    catalog = lab.models(BINS)
    profiles = {p["profile_id"]: p for p in catalog["profiles"]}
    assert catalog["defaults"] == ctx["defaults"]
    alternate = profiles.pop("alternate")
    assert alternate["model"] == "independent-low" and alternate.get("effort") is None
    assert alternate["source_ref"] == lab.refs["native"]
    assert set(profiles) == set(lab.refs)
    for key, ref in lab.refs.items():
        profile = profiles[key]
        assert profile["source_ref"] == ref and profile["model"] == MODELS[profile["harness"]]
        assert profile.get("effort") == ("high" if changed and key == "left" else None)
        assert profile["revision"] == (3 if changed and key == "left" else 1)
        info, = [s for s in catalog["sources"] if s["source_ref"] == ref]
        assert info["alias"] == "daily" and info["available"]
    manager = lab.api("models", action="service.list")["seats"]["manager"]
    assert manager["source_ref"] == lab.refs["native"] and manager["model"] == "gemini-3.1-pro-low"
    assert manager.get("effort") is None and manager["revision"] == 1


def verify_project(lab, ctx):
    board = lab.board()
    assert board["instance"] == ctx["before"]["instance"] and not board["automatic"]
    assert not board.get("pending_after") and not board.get("pending_runtimes")
    assert not board.get("runtime_errors") and not board.get("goal_execution")
    for agent, prior in ctx["before"]["seats"].items():
        expected = ctx["replacement"] if agent == ctx["actor"] else prior["profile_id"]
        seat = board["seats"][agent]
        assert seat["profile_id"] == expected and seat["source_ref"] == lab.refs[expected]
        assert seat["model"] == MODELS["pi"] and seat["revision"] == 1 and seat.get("effort") is None
    report = order(board, ctx["report"])
    assert report["state"] == "SUBMITTED" and report["result"] == "v0.3.0 report"
    original = lab.work(action="run.history", run=ctx["run"])["items"][0]
    for field in ("claim", "session"):
        assert original[field] == ctx["original"][field]
    current = get(lab, ctx["meeting"])
    assert not current["active"] and current["phase"] == ctx["phase"] != "CLOSED"
    assert [cell["agent"] for cell in current["cells"]] == ctx["participants"]
    saved = ctx["draft"]
    draft = lab.intake("get", draft_id=saved["draft_id"])
    assert draft["steps"] == saved["steps"] and draft["revision"] == saved["revision"]
    assert draft["next"] == "goal" and set(board["seats"]) == {LEAD, DEV}
    for req, receipt in ctx["receipts"]:
        assert lab.api("secretary", **req) == receipt
    assert whoami(lab, ctx["secret"])["agent_id"] == LEAD
    assert lab.work(**ctx["batch"]) == ctx["receipt"]
    assert lab.board()["version"] == board["version"]


def verify_child(lab, ctx, assigned):
    board = lab.board()
    assert not board["automatic"] and not board.get("goal_execution") and not board["active_runs"]
    child = order(board, ctx["child"])
    assert child["owner"] == DEV and not child["hold"]
    assert child["owner_verified"] is assigned
    assert child["state"] == ("READY" if assigned else "LOCKED")
    assert child["blockers"] == ([] if assigned else ["invalid_owner"])
    assert not lab.work(action="run.history", order_id=ctx["child"])["items"]
    card = lab.api("secretary", action="work.overview", view="order", project="a",
                   instance=ctx["before"]["instance"], order_id=ctx["child"])["order"]
    assert card["owner_verified"] is assigned
    name = ctx["before"]["display_names"][DEV]
    assert name and board["display_names"][DEV] == name
    posts = [api.posts for api in lab.apis.values()]
    status = lab.invoke("mpa", "--lang", "en", "-p", "a", "status").decode()
    assert [api.posts for api in lab.apis.values()] == posts, "status contacted a model"
    # The roster still names the member. Check the specific order line separately.
    assert f"Member {name} #{DEV}" in status
    row, = [line for line in status.splitlines() if line.startswith(ctx["child"] + " ")]
    if assigned:
        assert card["person"]["agent_id"] == DEV and card["person"]["identity"] == ctx["identity"]
        assert f"{name} #{DEV}" in row and "Identity unverified" not in row, row
    else:
        assert card["person"] is None
        assert f"Historical ID #{DEV} · Identity unverified" in row and name not in row, row


def finish_draft(lab, ctx):
    draft = ctx["draft"]
    plan = dict(kind="goal", draft=True, outcome="Login coverage", acceptance="Unit and workflow",
                write_paths=["tests"])
    req = dict(action="staffing", step="preview", project="a", expected_instance=draft["instance"],
               draft_id=draft["draft_id"], revision=draft["revision"], plan=plan)
    preview = lab.api("secretary", **req)
    req.update(step="apply", request_id=nonce(), review_id=preview["review_id"])
    receipt = lab.api("secretary", **req)
    done = lab.intake("get", draft_id=draft["draft_id"])
    assert done["next"] == "done" and done["steps"][:-1] == draft["steps"]
    assert done["steps"][-1]["action"] == "goal"
    assert order(lab.board(), done["order"])["state"] == "DRAFT"
    assert lab.api("secretary", **req) == receipt
    assert len(lab.board()["orders"]) == len(ctx["before"]["orders"]) + 1
    print("Resumed the original intake, applied the final step once and replayed its receipt", flush=True)


def restore(lab, ctx, backup, bins, expected, changed):
    bundle, digest = backup
    lab.select(bins)
    lab.env["MPA_HOST_MODE"] = "off"
    lab.roots(lab.home / "verify")
    root = lab.home / ("new" if changed else "old")
    error = lab.invoke("mpa", "doctor", "--verify-backup", bundle, "--digest", "0" * 64, fail=True)
    assert b"backup_digest_mismatch" in error, error[:120]
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest)["sha256"] == digest
    args = ("--restore", bundle, "--into", root, "--digest", digest)
    result = doctor(lab, *args)
    assert result["phase"] == "isolated" and result == doctor(lab, *args)
    assert doctor(lab, "--restore-status", root)["id"] == result["id"]
    lab.roots(root / "copy")
    state = lab.root / "state"
    assert not any((state / "credentials").glob("agent-*.json"))
    assert not any((state / "model-sources").glob("*"))
    box = state / "mailbox.sqlite3"
    assert writer(box) == expected
    with readonly(box) as db:
        assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
        board = json.loads(db.execute("SELECT body FROM work_boards WHERE project='a'").fetchone()[0])
        assert not board["automatic"] and order(board, ctx["report"])["state"] == "SUBMITTED"
        child = order(board, ctx["child"])
        assert child["owner"] == DEV and child["state"] == "READY"
        assignment = board.get("assignments", {}).get(ctx["child"])
        if changed:
            assert not child["hold"] and assignment["identity"] == ctx["identity"]
        else:
            assert child["hold"] and assignment is None
        assert board["seats"][ctx["actor"]]["source_ref"] == lab.refs[ctx["replacement"]]
        uid = ctx["draft"]["instance"]
        meeting, = db.execute("SELECT body FROM requirement_meetings WHERE uid=?", (uid,)).fetchall()
        assert json.loads(meeting[0])["phase"] != "CLOSED"
        steps = db.execute("SELECT kind FROM staffing_steps WHERE uid=? ORDER BY rowid", (uid,))
        assert [r[0] for r in steps] == ["person", "team"] + (["goal"] if changed else [])
        profile = json.loads(db.execute(
            "SELECT body FROM model_profiles WHERE id='left' ORDER BY revision DESC LIMIT 1").fetchone()[0])
        assert profile.get("effort") == ("high" if changed else None)
        assert profile["source_ref"] == lab.refs["left"]
    refused = lab.invoke("agent-channel", "serve", fail=True, timeout=10)
    assert b"maintenance_active" in refused, refused[:120]
    print(f"Verified backup and isolated restore on writer {expected}, service remained blocked", flush=True)


def fresh_defaults(lab, ctx, expected):
    lab.select(BINS)
    lab.roots(lab.home / "fresh")
    lab.env["MPA_HOST_MODE"] = "on"
    lab.refs["left"] = lab.import_login("left")
    with lab.serve():
        catalog = lab.models(BINS)
        assert not catalog["profiles"] and catalog["defaults"] == ctx["defaults"]
        assert not lab.intake("list")["drafts"]
        lab.new_project("a")
        lab.spawn(LEAD)
        lab.profile("left")
        lab.write(action="join", harness="pi", **change(LEAD, "left"))
        lab.write(action="leader", agent=LEAD)
        board = lab.board()
        assert not board["automatic"] and board["seats"][LEAD].get("effort") is None
        result = lab.write(action="create", scope="Fresh", outcome="Document evidence", acceptance="Review")
        lab.write(action="automatic", on=True)
        board = lab.until(lab.board, lambda b: order(b, result["id"])["state"] == "SUBMITTED", timeout=45)
        lab.write(action="automatic", on=False)
        run = order(board, result["id"])["delivery_run"]
        attempt = lab.work(action="run.history", run=run)["items"][0]
        assert attempt["claim"]["requested_model"] == ctx["original"]["claim"]["requested_model"]
        assert attempt["session"]["model"] == ctx["original"]["session"]["model"]
        assert attempt["claim"].get("requested_effort") is None and attempt["session"].get("sent_effort") is None
    assert writer(lab.root / "state/mailbox.sqlite3") == expected
    print("Blank mailbox · same default profile behavior, no automatic execution or explicit effort", flush=True)


def offline_upgrade(lab, old):
    # A cleanly stopped v0.3.0 service has no admin socket to pause and no
    # maintenance ID to resume. Verify the backup before any newer client runs.
    lab.select(old)
    lab.env["MPA_HOST_MODE"] = "off"
    lab.roots(lab.home / "offline")
    with lab.serve(old):
        lab.new_project("sample")
    box = lab.root / "state/mailbox.sqlite3"
    stopped = doctor(lab, "--storage")
    assert not stopped.get("maintenance") and writer(box) == 35
    bundle = lab.home / "offline-backup"
    backup = doctor(lab, "--backup", bundle)
    digest = hashlib.sha256((bundle / "manifest.json").read_bytes()).hexdigest()
    assert backup["verified"] is True and backup["sha256"] == digest
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest) == backup
    assert writer(box) == 35
    lab.select(BINS)
    lab.cli("agent-channel", "storage-migrate")
    migrated = lab.cli("agent-channel", "storage-check")
    assert writer(box) >= 38 and migrated["writable"]
    # 0.4.0 reports additional counters for drafts, groups and resident settings.
    assert stopped["counts"]["projects"] == 1
    assert stopped["counts"].items() <= migrated["counts"].items()
    assert all(migrated["counts"][k] == 0 for k in migrated["counts"].keys() - stopped["counts"].keys())
    lab.select(old)
    lab.roots(lab.home / "verify-offline")
    restored = lab.home / "offline-copy"
    result = doctor(lab, "--restore", bundle, "--into", restored, "--digest", digest)
    assert result["phase"] == "isolated"
    assert writer(restored / "copy/state/mailbox.sqlite3") == 35
    print("Stopped v0.3.0 · verified backup, offline migration and isolated restore without pause", flush=True)


def exercise(lab, stack, old):
    ctx = capture(lab, stack, old)
    current = migrate(lab, old)
    calls = [api.calls for api in lab.apis.values()]
    with lab.serve():
        verify_profiles(lab, ctx, changed=False)
        verify_project(lab, ctx)
        # Releasing a manual hold cannot prove who owns an old, never-claimed order.
        lab.write(action="release", id=ctx["child"])
        verify_child(lab, ctx, assigned=False)
        lab.write(action="reassign", id=ctx["child"], owner=DEV)
        verify_child(lab, ctx, assigned=True)
        mixed_clients(lab, old)
    with lab.serve() as daemon:
        verify_profiles(lab, ctx, changed=True)
        verify_project(lab, ctx)
        verify_child(lab, ctx, assigned=True)
        print("Unclaimed v0.3.0 subtask required explicit reassignment, retained across restart", flush=True)
        print("Restart · frozen AGY ID, distinct Pi sources, old receipts and run history preserved", flush=True)
        finish_draft(lab, ctx)
        backup = snapshot(lab, daemon, "upgraded")
    with lab.serve():
        # Explicit null is a reset. The backup and old profile revision must
        # retain the original high choice even after the live state changes.
        cleared = lab.models(BINS, edit(lab.models(BINS)["version"], 3, effort=None))
        assert cleared["revision"] == 4 and cleared.get("effort") is None
        assert cleared["source_ref"] == lab.refs["left"]
        prior = lab.api("models", action="get", profile_id="left", revision=3)["profile"]
        assert prior["effort"] == "high" and prior["source_ref"] == lab.refs["left"]
    assert not lab.apis["native"].calls and [api.calls for api in lab.apis.values()] == calls
    restore(lab, ctx, ctx["backup"], old, 35, changed=False)
    restore(lab, ctx, backup, BINS, current, changed=True)
    fresh_defaults(lab, ctx, current)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    legacy_bins = parser.parse_args().legacy_bin_dir.resolve()
    with tempfile.TemporaryDirectory(prefix="o4-", dir=os.getenv("MPA_E2E_TMPDIR")) as home:
        offline_upgrade(Workbench(Path(home)), legacy_bins)
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="h4-", dir=os.getenv("MPA_E2E_TMPDIR")))
        exercise(Workbench(Path(home)), stack, legacy_bins)
    if sys.platform.startswith("linux"):
        with tempfile.TemporaryDirectory(prefix="m4-", dir=os.getenv("MPA_E2E_TMPDIR")) as home:
            managed_upgrade(Path(home), legacy_bins, "0.3.0")
