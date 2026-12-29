"""H3. Upgrade real v0.2.2 state, resume a partial migration, transfer and restore."""
import argparse
from contextlib import closing, ExitStack
import hashlib
import json
from pathlib import Path
import shutil
import sqlite3
import sys
import tempfile
import threading
import time

from model_handover import credentials, doctor, get, open_meeting, transfer, whoami
from model_meeting import LEAD, MGR, OPS, change, order
from roadmap_lab import BINS, Lab, Local, nonce, REPO
from terminal_lab import Terminal

CURRENT_MAILBOX_WRITER = 58


def readonly(path):
    return closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=1))


class UpgradeLab(Lab):
    def select(self, bins):
        self.bins = bins
        script = bins / "plugins/pi/host.mjs"
        if bins == BINS and not script.is_file():
            script = REPO / "plugins/pi/host.mjs"
        assert script.is_file(), script
        self.env.update(AGENT_CHANNEL_BIN=str(bins / "agent-channel"), MPA_PI_HOST_SCRIPT=str(script),
                        MPA_PI_EXTENSION_SCRIPT=str(script.parent / "extensions/agent-channel.js"))

    def invoke(self, *args, bins=None, **kwargs):
        return super().invoke(*args, bins=bins or self.bins, **kwargs)


def capture(lab, stack, old):
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.2.2"
    lab.env.update(TERM="xterm-256color")
    primary = lab.home / "primary"
    lab.roots(primary)
    state = primary / "state"
    state.mkdir(parents=True, mode=0o700)
    config = state / "memory-config.json"
    legacy = dict(enabled=False, provider="custom", model="legacy-chat",
                  base_url="http://127.0.0.1:1/v1", max_tokens=1792,
                  extra_body={"thinking": {"type": "disabled"}})
    config.write_text(json.dumps(dict(llm=legacy)))
    config.chmod(0o600)
    held, release = threading.Event(), threading.Event()
    for key in ("left", "right"):
        lab.account(stack, key, LEAD, "pi")

    def respond(api, request, identity):
        if "meeting" in str(identity):
            held.set()
            assert release.wait(40)
            return dict(action="ready")
        assert api.owner == LEAD
        return dict(action="submit", evidence="Before upgrade")

    for api in lab.apis.values():
        api.workflow = respond
    checkpoint = lab.home / "pending.sqlite3"
    with lab.serve(old) as daemon:
        assert "protocol" not in lab.request("config")["config"]["llm"]
        with Terminal(lab).open("en", 104, 28, args=["memory"], ready="Model Config") as tty:
            tty.keys("Down", "Down", "Down", "Enter")
            tty.wait("Upgrade the daemon")
        lab.new_project("a")
        uid = lab.board()["instance"]
        label = "a-member-" + uid
        member = str(int(hashlib.sha256(label.encode()).hexdigest()[:12], 16) + 1)
        lab.apis["right"].owner = member
        for actor, name, key in [(LEAD, "Custom Lead", "left"), (member, label, "right")]:
            lab.invoke("mpa_agent", "--no-auto-launch", "spawn", "--name", name, "--id", actor)
            lab.profile(key)
            lab.write(action="join", harness="pi", **change(actor, key))
            path = state / "credentials" / f"agent-{actor}.json"
            env = dict(lab.env, AGENT_CHANNEL_ID=actor, AGENT_CHANNEL_TOKEN=json.loads(path.read_text())["token"])
            req = dict(op="memory_add", tier="l1", title="Legacy", content="Preserve this note", request_id=nonce())
            assert lab.cli("agent-channel", "call", json.dumps(req), env=env)["ok"]
        lab.write(action="leader", agent=LEAD)
        secret = credentials(lab)
        token = lab.pair("before", "meeting_decide")
        report = lab.write(action="create", scope="Report", outcome="Document evidence", acceptance="Review")
        lab.write(action="automatic", on=True)
        lab.until(lab.board, lambda b: order(b, report["id"])["state"] == "SUBMITTED")
        lab.write(action="automatic", on=False)
        meeting = open_meeting(lab, "pending")
        try:
            lab.write(action="automatic", on=True)
            m = lab.until(lambda: get(lab, meeting), lambda c: held.is_set(), timeout=35)
            lab.write(action="automatic", on=False)
            actor, run = m["active"][0]["owner"], m["active"][0]["run"]
            replacement = "left" if actor == member else "right"
            plan, batch, receipt = lab.batch([change(actor, replacement)])
            assert plan["effects"][0]["after_run"] == run
            before = lab.board()
            assert before["pending_after"][actor] == run
            # Capture the exact in-flight transaction boundary. Let the old host
            # shut down normally before testing recovery on the isolated copy.
            with readonly(state / "mailbox.sqlite3") as src, closing(sqlite3.connect(checkpoint)) as dst:
                src.backup(dst)
        finally:
            release.set()
        lab.until(lambda: get(lab, meeting), lambda c: not c["active"])
        pause = doctor(lab, "--pause")["maintenance"]
        assert daemon.wait(20) == 0 and pause["phase"] == "paused"
    bundle = lab.home / "compatible"
    backup = doctor(lab, "--backup", bundle)
    assert doctor(lab, "--verify-backup", bundle, "--digest", backup["sha256"]) == backup
    doctor(lab, "--resume", pause["id"])
    assert "protocol" not in json.loads(config.read_text())["llm"]
    previous = lab.home / "before"
    ignore = shutil.ignore_patterns("*.sock", "mailbox.sqlite3*")
    shutil.copytree(primary, previous, ignore=ignore)
    shutil.copy2(checkpoint, previous / "state/mailbox.sqlite3")
    primary.rename(lab.home / "original")
    shutil.copytree(previous, primary)
    assert lab.cli("agent-channel", "storage-check")["databases"][0]["min_writer"] == 29
    print("v0.2.2 writer 29, two private sources, pending seat, open meeting and submitted report", flush=True)
    return dict(digest=backup["sha256"], member=member, label=label, before=before, report=report["id"], meeting=meeting,
                actor=actor, run=run, batch=batch, receipt=receipt, replacement=replacement,
                secret=secret, token=token, legacy=legacy)


def writer(path):
    with readonly(path) as db:
        return db.execute("SELECT min_writer FROM mpa_format WHERE slot=1").fetchone()[0]


def check_writer_upgrade(lab, old):
    box = lab.root / "state/mailbox.sqlite3"
    assert writer(box) == CURRENT_MAILBOX_WRITER
    assert not lab.cli("agent-channel", "storage-check", bins=old)["writable"]
    for cmd in ("storage-migrate", "serve"):
        error = lab.invoke("agent-channel", cmd, bins=old, fail=True, timeout=12)
        assert b"unsupported_storage_format" in error, cmd
    assert writer(box) == CURRENT_MAILBOX_WRITER


def retired_grant(lab, **request):
    reply = lab.request("projects/a/work", request, code=400)
    assert reply["error"] == "goal_execution_grants_retired_upgrade_client"


def migrate(lab, old):
    box = lab.root / "state/mailbox.sqlite3"
    memory = lab.root / "memory/agents" / LEAD / "memory.sqlite3"
    assert writer(box) == 29 and writer(memory) == 2
    # Force an interruption after the mailbox has committed. SQLite may reject
    # a read-to-write upgrade immediately, before a polling parent can kill it.
    with closing(sqlite3.connect(memory)) as locked:
        locked.execute("BEGIN IMMEDIATE")
        error = lab.invoke("agent-channel", "storage-migrate", fail=True, timeout=20)
        assert b"memory storage error: database is locked" in error, error[:160]
        locked.rollback()
    assert writer(memory) == 2
    check_writer_upgrade(lab, old)
    assert writer(memory) == 2
    first = lab.cli("agent-channel", "storage-migrate")
    second = lab.cli("agent-channel", "storage-migrate")
    assert first["writable"] and first["counts"] == second["counts"]
    assert writer(box) == CURRENT_MAILBOX_WRITER and writer(memory) == 3
    print(f"Stopped migration after mailbox 29→{writer(box)}, old writer refused, resumed memory 2→3 twice", flush=True)


def compatible(lab, context, old):
    with lab.serve():
        board = lab.board()
        assert board["instance"] == context["before"]["instance"] and not board["automatic"]
        assert not board.get("pending_after")
        assert board["seats"][context["actor"]]["profile_id"] == context["replacement"]
        assert lab.work(**context["batch"]) == context["receipt"]
        assert order(board, context["report"])["state"] == "SUBMITTED"
        assert order(board, context["report"])["result"] == "Before upgrade"
        m = get(lab, context["meeting"])
        assert not m["active"] and m["phase"] != "CLOSED"
        retired_grant(lab, action="grant.list", expected_instance=board["instance"])
        with readonly(lab.root / "state/mailbox.sqlite3") as db:
            assert not db.execute("SELECT 1 FROM goal_grants").fetchone()
        people = {p["id"]: p for p in lab.api("people", action="list")["people"]}
        lead, member = people[LEAD], people[context["member"]]
        assert lead["origin"] == "custom" and lead["display_name"] == "Custom Lead"
        assert member["origin"] == "generated" and member["display_name"] != context["label"]
        config = lab.request("config")["config"]["llm"]
        assert config["protocol"] == "chat_completions" and config["output_policy"] == "max_tokens"
        assert config["extra_body_set"] and "extra_body" not in config
        assert all(config[k] == v for k, v in context["legacy"].items() if k != "extra_body")
        file = lab.root / "state/memory-config.json"
        assert json.loads(file.read_text())["llm"]["extra_body"] == context["legacy"]["extra_body"]
        # Legacy forms must not clear an explicit protocol or quietly revert it to Chat.
        conn = Local(str(lab.root / "state/admin.sock"))
        conn.request("PUT", "/api/v1/config", json.dumps(dict(llm=dict(protocol="responses"))),
                     {"Content-Type": "application/json"})
        response = conn.getresponse()
        assert response.status == 200, response.read()[:160]
        response.close()
        conn.close()
        saved = file.read_bytes()
        with Terminal(lab).open("en", 108, 30, args=["memory"], ready="Model Config", bins=old) as tty:
            tty.keys("Down", "Enter", "s")
            tty.wait("Save failed")
        assert file.read_bytes() == saved
        assert lab.request("config")["config"]["llm"]["protocol"] == "responses"
        assert whoami(lab, context["secret"])["agent_id"] == LEAD
        context["display"] = member["display_name"]
        print("Old names, config, pending switch, unaccepted report, meeting and credentials recovered", flush=True)


def pause(lab, context):
    with lab.serve() as proc:
        uid = context["before"]["instance"]
        lab.spawn(MGR)
        lab.spawn(OPS)
        lab.service("manager", "left")
        lab.api("director", action="appoint", agent=MGR, epoch=0, projects=["a"],
                level=1, expires_ms=4102444800000)
        until = int(time.time() * 1000) + 600000
        staff = dict(action="staffing", project="a", expected_instance=uid)
        plan = dict(kind="delegate", agent=MGR, epoch=1, roles=["tester"],
                    pool=[dict(agent=OPS, harness="pi")])
        legacy = dict(plan, max_people=1, max_calls=1, deadline_ms=until)
        rejected = lab.request("secretary", dict(staff, step="preview", plan=legacy), code=400)
        assert rejected["error"] == "invalid_staffing_fields"
        review = lab.api("secretary", step="preview", plan=plan, **staff)
        delegation = lab.api("secretary", step="apply", request_id=nonce(), plan=plan,
                             review_id=review["review_id"], **staff)
        context["delegation"] = delegation["delegation_id"]
        task = lab.write(action="create", scope="Held", hold=True, outcome="Do not start", acceptance="Wait")
        cfg = dict(expected_instance=uid, goal=task["id"], children="none", max_calls=3,
                   meetings=False, deadline_ms=until)
        # v0.2.2 predates grants. Only a real later release can create one
        # for the transfer check in team_050_upgrade.py.
        retired_grant(lab, action="grant.preview", **cfg)
        retired_grant(lab, action="grant.apply", request_id=nonce(), review_id=nonce(), **cfg)
        context["held"] = task["id"]
        assert order(lab.board(), context["held"])["hold"]
        context["pause"] = doctor(lab, "--pause")["maintenance"]
        assert proc.wait(25) == 0 and context["pause"]["phase"] == "paused"


def rebound(lab, context):
    with lab.serve():
        board = lab.board()
        uid = context["before"]["instance"]
        members = [LEAD, context["member"]]
        assert board["instance"] == uid and board["display_names"][members[1]] == context["display"]
        assert board["runtime_errors"] == {a: "model_source_unavailable" for a in members}
        assert not board.get("goal_execution") and not board["automatic"]
        retired_grant(lab, action="grant.list", expected_instance=uid)
        assert order(board, context["held"])["hold"] and not board["active_runs"]
        with readonly(lab.root / "state/mailbox.sqlite3") as db:
            assert not db.execute("SELECT 1 FROM goal_grants").fetchone()
            assert not db.execute("SELECT 1 FROM work_runs WHERE order_id=?", (context["held"],)).fetchone()
        ledger = lab.api("secretary", action="staffing", step="delegations", project="a", expected_instance=uid)
        assert not ledger["active"]
        previous, = ledger["history"]
        assert previous["state"] == "transferred" and previous["delegation_id"] == context["delegation"]
        assert whoami(lab, context["secret"], fail=True)["error"] == "unauthorized"
        assert whoami(lab, credentials(lab))["agent_id"] == LEAD
        lab.request("conversation", dict(action="messages", project="a", after=0), token=context["token"], code=401)
        assert order(board, context["report"])["state"] == "SUBMITTED"
        assert get(lab, context["meeting"])["phase"] != "CLOSED"
        for key in lab.apis:
            old = lab.refs[key]
            lab.refs[key] = lab.import_login(key)
            assert old["source_id"] != lab.refs[key]["source_id"]
            lab.profile(key, 1)
        assert lab.board()["runtime_errors"] == board["runtime_errors"]
        lab.batch([dict(agent=a, profile_id=board["seats"][a]["profile_id"], revision=2) for a in members])
        assert not lab.board().get("runtime_errors") and not lab.board().get("goal_execution")
        print("Two old sources blocked until rebind, grants refused, delegation retired, old credentials refused", flush=True)


def restore_legacy(lab, context, old):
    # Rebind paths through the old release's isolated restore. Neither the
    # retired source nor the upgraded recipient is opened by the old writer.
    root = lab.home / "legacy-drill"
    lab.select(old)
    lab.roots(lab.home / "legacy-check")
    lab.env["MPA_HOST_MODE"] = "off"
    bundle = lab.home / "compatible"
    check = doctor(lab, "--verify-backup", bundle, "--digest", context["digest"])
    assert check["sha256"] == context["digest"]
    args = ("--restore", bundle, "--into", root, "--digest", check["sha256"])
    result = doctor(lab, *args)
    assert result["phase"] == "isolated" and result == doctor(lab, *args)
    assert doctor(lab, "--restore-status", root)["id"] == result["id"]
    lab.roots(root / "copy")
    path = lab.root / "state/mailbox.sqlite3"
    assert writer(path) == 29 and writer(lab.root / "memory/agents" / LEAD / "memory.sqlite3") == 2
    with readonly(path) as db:
        assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
        b = json.loads(db.execute("SELECT body FROM work_boards WHERE project='a'").fetchone()[0])
        assert not b["automatic"] and order(b, context["report"])["state"] == "SUBMITTED"
        assert b["seats"][context["actor"]]["profile_id"] == context["replacement"]
        rows = db.execute("SELECT body FROM requirement_meetings WHERE uid=?", (context["before"]["instance"],))
        assert any(json.loads(row[0])["phase"] != "CLOSED" for row in rows)
    lab.invoke("agent-channel", "serve", fail=True, timeout=10)
    print("v0.2.2 verified the compatible backup and restored it in isolation with writes blocked", flush=True)


def managed_upgrade(home, old, version="0.2.2"):
    """Upgrade a real Linux installation and restore its automatic backup with both releases."""
    old_writer, old_memory = {"0.2.2": (29, 2), "0.3.0": (35, 3), "0.4.0": (38, 3),
                              "0.5.0": (47, 3), "0.6.0": (53, 3)}[version]
    lab = Lab(home)
    installed = home / ".local/bin"
    state = home / "state"
    lab.env.update(AGENT_CHANNEL_BIN=str(installed / "agent-channel"), MPA_HOST_MODE="off", MPA_LANG="en")
    lab.invoke("mpa", "install", "--no-plugins", bins=old)
    assert lab.invoke("mpa", "--version", bins=installed).strip() == f"mpa {version}".encode()
    lab.invoke("mpa", "memory", "status", bins=installed)
    try:
        lab.spawn(LEAD, bins=installed)
        account = credentials(lab)
        env = dict(lab.env, AGENT_CHANNEL_ID=LEAD, AGENT_CHANNEL_TOKEN=account["token"])
        req = dict(op="memory_add", tier="l1", title="Carry", content="Retained across install", request_id=nonce())
        assert lab.cli("agent-channel", "call", json.dumps(req), env=env, bins=installed)["ok"]
        box = state / "mailbox.sqlite3"
        memory = home / "memory/agents" / LEAD / "memory.sqlite3"
        pid = state / "daemon.pid"
        initial = pid.read_text()
        assert writer(box) == old_writer and writer(memory) == old_memory
        report = lab.invoke("mpa", "install", "--no-plugins", timeout=90)
        assert b"Verified backup" in report and pid.read_text() != initial, report[:240]
        assert lab.invoke("mpa", "--version", bins=installed) == lab.invoke("mpa", "--version")
        assert credentials(lab) == account and whoami(lab, account)["agent_id"] == LEAD
        query = json.dumps(dict(op="memory_search", query="Retained", scopes=["l1"]))
        hits = lab.cli("agent-channel", "call", query, env=env, bins=installed)["hits"]
        assert len(hits) == 1 and "Retained across install" in str(hits[0])
        assert writer(memory) == 3
        backup, = home.glob("mpa-before-upgrade-*")
        digest = hashlib.sha256((backup / "manifest.json").read_bytes()).hexdigest()
        assert doctor(lab, "--verify-backup", backup, "--digest", digest)["sha256"] == digest
        current = pid.read_text()
        assert b"Verified backup" not in lab.invoke("mpa", "install", "--no-plugins")
        assert pid.read_text() == current
        assert writer(box) == CURRENT_MAILBOX_WRITER
    finally:
        lab.invoke("mpa", "doctor", "--pause", bins=installed, timeout=90)

    for name, bins, mailbox_version, memory_version in [
        ("original", old, old_writer, old_memory), ("upgraded", installed, CURRENT_MAILBOX_WRITER, 3)
    ]:
        lab.roots(home / ("check-" + name))
        lab.env["AGENT_CHANNEL_BIN"] = str(bins / "agent-channel")
        restored = home / ("copy-" + name)
        verified = lab.cli("mpa", "doctor", "--verify-backup", backup, "--digest", digest, bins=bins)
        assert verified["verified"] and verified["sha256"] == digest
        args = ("mpa", "doctor", "--restore", backup, "--into", restored, "--digest", digest)
        result = lab.cli(*args, bins=bins, timeout=90)
        assert result["phase"] == "isolated"
        copy = restored / "copy"
        assert writer(copy / "state/mailbox.sqlite3") == mailbox_version
        restored_memory = copy / "memory/agents" / LEAD / "memory.sqlite3"
        assert writer(restored_memory) == memory_version
        with readonly(restored_memory) as db:
            rows = db.execute("SELECT agent_id,content FROM memories WHERE title='Carry'").fetchall()
            assert rows == [(LEAD, req["content"])]
    print(f"Linux · v{version} upgraded, identity retained, repeat kept PID, both releases restored the backup",
          flush=True)


def exercise(lab, stack, old):
    context = capture(lab, stack, old)
    lab.select(BINS)
    migrate(lab, old)
    compatible(lab, context, old)
    pause(lab, context)
    transfer(lab, context)
    rebound(lab, context)
    restore_legacy(lab, context, old)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    legacy_bins = parser.parse_args().legacy_bin_dir.resolve()
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="upgrade-"))
        exercise(UpgradeLab(Path(home)), stack, legacy_bins)
    if sys.platform.startswith("linux"):
        with tempfile.TemporaryDirectory(prefix="managed-") as home:
            managed_upgrade(Path(home), legacy_bins)
