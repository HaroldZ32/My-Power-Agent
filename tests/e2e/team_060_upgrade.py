"""M62 V11 (F1/F2): Upgrade and isolated backup/restore from real v0.6.0 (writer 53) to M71 (writer 55)."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import sys
import tempfile

from model_discovery_chat import write_pi_source
from model_handover import doctor
from harness_profiles import endpoint
from personal_tools import Chat, model_input, say, turns
import shutil
from roadmap_lab import BINS, nonce
from terminal_lab import Terminal
from workbench_upgrade import UpgradeLab, managed_upgrade, readonly, writer

LEAD, DEV = "8611", "8612"
HISTORY_MARK = "V060-HISTORY-MARKER-9271"


def seed_v060(lab, old, stack):
    """Create realistic v0.6.0 (writer 53) personal-chat, direct-seat, budget, failed-call, and deferred-decision state."""
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.6.0"
    lab.roots(lab.home / "primary")
    state = {"deferred_id": None, "first_turn": None}

    def script_v060(api, messages, names):
        inp = model_input(messages)
        tools = [m["content"] for m in messages if m["role"] == "tool"]
        if api.case == "plain":
            state["first_turn"] = inp["personal_turn"]
            return "V060-PLAIN-REPLY"
        if api.case == "fail_staffing":
            if tools:
                return "V060-FAILED-STAFFING-REPLY"
            return "chat_staffing", dict(mode="hire", project="alpha", count=1, harness="pi")
        if api.case == "defer_question":
            return "chat_question", dict(
                question="Keep deferred across v0.6.0 upgrade?",
                choices=["Keep A", "Keep B"],
                allow_text=False,
            )
        raise AssertionError(api.case)

    tool = shutil.which("pi")
    assert tool, "pi binary required"
    lab.env["MPA_PI_BIN"] = tool
    api = lab.apis["desk"] = stack.enter_context(endpoint("pi", 0))
    api.RequestHandlerClass = Chat
    api.prompts, api.requests, api.script = [], [], script_v060
    model_ids = ("glm-5.3-flash", "glm-5.3", "glm-5.4")
    folder = lab.home / "private-desk"
    write_pi_source(folder, api, model_ids)
    ambient = lab.home / "ambient-pi"
    write_pi_source(ambient, api, model_ids)
    lab.env["MPA_PI_SOURCE_AGENT_DIR"] = str(ambient)
    ref = lab.cli("mpa", "models", "source", "import", "pi", "desk", str(folder), bins=old)["source_ref"]
    lab.refs["desk"] = ref
    api.process = stack.enter_context(lab.serve(old))
    status = lab.api("models", action="service.list")
    req = dict(version=status["version"], changes=[dict(
        agent="secretary", harness="pi", model="fixture/" + model_ids[-1]
    )])
    preview = lab.api("models", action="service.preview", **req)
    lab.api("models", action="service.apply", request_id=nonce(), preview=preview["preview"], **req)
    listed = lab.api("models", action="list")
    assert not listed["profiles"] and not listed["defaults"], listed
    api.owner = lab.api("secretary", action="status")["agent_id"]
    # Create alpha with direct seats (NO profile_id binding) so upgrade proves old seats aren't forced to bind profiles!
    lab.new_project("alpha")
    for agent in (LEAD, DEV):
        lab.spawn(agent, old)
        lab.write("alpha", action="join", agent=agent, harness="pi", model="fixture/glm-5.3")
    lab.write("alpha", action="leader", agent=LEAD)
    alpha_before = lab.board("alpha")
    assert all(not s.get("profile_id") for s in alpha_before["seats"].values()), alpha_before["seats"]

    # Create a second project beta that we will later delete & recreate after upgrade to test instance isolation.
    lab.new_project("beta")
    lab.write("beta", action="join", agent=DEV, harness="pi", model="fixture/glm-5.3")
    lab.write("beta", action="leader", agent=DEV)
    beta_uid_before = lab.board("beta")["instance"]

    # Configure durable chat budget cap in v0.6.0.
    page = lab.api("secretary", action="personal.list")
    lab.api("secretary", action="personal.budget", request_id=nonce(),
            to=page["peer"]["address"], expected=page["budget"], turns=50)

    with Terminal(lab).open("zh", 118, 36, bins=old) as tty:
        api.case = "plain"
        say(tty, f"记录一条旧版对话 {HISTORY_MARK}")
        tty.wait("V060-PLAIN-REPLY", absent=("正在回复",), timeout=45)

        api.case = "fail_staffing"
        say(tty, "给 alpha 招一个 Pi 成员")
        tty.wait("V060-FAILED-STAFFING-REPLY", absent=("正在回复",), timeout=45)

        api.case = "defer_question"
        say(tty, "发一个暂缓决定")
        tty.wait("Keep deferred across v0.6.0 upgrade?", timeout=45)
        pending = turns(lab)["pending"]
        assert len(pending) == 1 and pending[0]["kind"] == "question"
        state["deferred_id"] = pending[0]["id"]
        tty.keys("Escape")
        tty.wait("Ctrl+O", absent=("Keep deferred across v0.6.0 upgrade?",), timeout=15)
        assert turns(lab)["pending"][0]["state"] == "deferred"

    # Pause v0.6.0 daemon and capture a verified pre-upgrade backup bundle.
    pause = doctor(lab, "--pause")["maintenance"]
    assert api.process.wait(timeout=25) == 0 and pause["phase"] == "paused"
    box = lab.root / "state/mailbox.sqlite3"
    assert writer(box) == 53
    bundle = lab.home / "v060-backup"
    image = doctor(lab, "--backup", bundle)
    digest = image["sha256"]
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest) == image
    print("v0.6.0 writer 53 paused and backed up (direct seats, history, failed call, deferred question, budget)",
          flush=True)
    return dict(
        alpha=alpha_before,
        beta_uid=beta_uid_before,
        deferred_id=state["deferred_id"],
        first_turn=state["first_turn"],
        pause=pause,
        bundle=bundle,
        digest=digest,
        api=api,
    )


def restore_isolated(lab, bins, ctx, label, expected_writer):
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
    # Credentials and model sources stay separate from backup bundles.
    assert not any((state / "credentials").glob("agent-*.json"))
    assert not any((state / "model-sources").glob("*"))
    box = state / "mailbox.sqlite3"
    assert writer(box) == expected_writer
    with readonly(box) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert db.execute("SELECT count(*) FROM personal_turns").fetchone()[0] >= 3
        assert db.execute("SELECT state FROM chat_requests WHERE id=?", (ctx["deferred_id"],)).fetchone() == ("deferred",)
        cap, started = db.execute("SELECT turns,started FROM chat_budgets").fetchone()
        assert cap == 50 and 0 < started < cap
        if expected_writer >= 55:
            assert db.execute("SELECT count(*) FROM chat_progress_facts").fetchone() == (0,)
        if expected_writer >= 54:
            # Upgrading v0.6.0 must NOT fabricate open matters from old failed calls!
            assert db.execute("SELECT count(*) FROM chat_open_matters").fetchone() == (0,)
    assert b"maintenance_active" in lab.invoke("agent-channel", "serve", fail=True, timeout=10)
    print(f"v0.6.0 bundle restored cleanly in isolation with {label} bins (writer {expected_writer})", flush=True)


def verify_upgraded(lab, old, ctx, stack):
    # Direct seats untouched (not forced to bind profiles), old history readable,
    # old failed call NOT turned into executable open matter, old deferred decision intact,
    # and recreated same-named project isolated by instance UID.
    def script_v070(api, messages, names):
        inp = model_input(messages)
        tools = [m["content"] for m in messages if m["role"] == "tool"]
        if api.case == "check_upgraded_state":
            # No fabricated open matters from v0.6.0 failed calls!
            assert inp["open_matters"]["open"] == [], inp["open_matters"]
            if len(tools) == 0:
                return "chat_lookup", dict(view="history", query=HISTORY_MARK)
            if len(tools) == 1:
                h = json.loads(tools[0])
                assert h["state"] == "verified" and h["total"] == 1, h
                assert h["items"][0]["turn"] == ctx["first_turn"], h
                return "chat_lookup", dict(view="staff_config", project="alpha")
            cfg = json.loads(tools[-1])
            assert cfg["state"] == "verified", cfg
            # Both direct seats preserved without forcing profile bindings!
            seats = {
                it["person_id"]: it
                for it in cfg["items"]
                if it["scope_kind"] == "project_seat" and it["project"] == "alpha"
            }
            assert LEAD in seats and DEV in seats, cfg["items"]
            for aid in (LEAD, DEV):
                assert seats[aid]["configured"]["model"] == "fixture/glm-5.3", seats[aid]
                assert seats[aid]["configured"]["profile_revision"] is None, seats[aid]
            return "UPGRADE-V070-VERIFIED"
        raise AssertionError(api.case)

    ctx["api"].script = script_v070
    with lab.serve():
        # Verify boards, direct seats, deferred decision, budget, and zero profiles preserved.
        alpha_after = lab.board("alpha")
        assert alpha_after["instance"] == ctx["alpha"]["instance"]
        assert alpha_after["seats"] == ctx["alpha"]["seats"]
        assert all(not s.get("profile_id") for s in alpha_after["seats"].values())
        assert lab.api("models", action="list")["profiles"] == []
        page = turns(lab)
        assert len(page["pending"]) == 1 and page["pending"][0]["id"] == ctx["deferred_id"]
        assert page["pending"][0]["state"] == "deferred"
        assert page["budget"]["turns"] == 50 and page["budget"]["started"] > 0

        # Old v0.6.0 client can still connect cleanly in read-only/compatible view.
        with Terminal(lab).open("zh", 118, 36, bins=old) as old_tty:
            old_tty.wait("V060-PLAIN-REPLY", timeout=20)

        # New v0.7.0 client reads old history and direct-seat staff_config with 0 permission prompts!
        with Terminal(lab).open("zh", 118, 36, bins=BINS) as tty:
            ctx["api"].case = "check_upgraded_state"
            say(tty, "核对一下升级后的历史和 alpha 配置")
            tty.wait("UPGRADE-V070-VERIFIED", absent=("正在回复", "读取许可"), timeout=45)

        # Delete & recreate same-named project beta -> verify new UID is strictly isolated from old UID.
        lab.invoke("mpa_project", "delete", "--name", "beta", "--force")
        shutil.rmtree(lab.home / "input-beta")
        lab.new_project("beta")
        beta_uid_after = lab.board("beta")["instance"]
        assert beta_uid_after != ctx["beta_uid"]
        # Old instance UID must fail stale-instance checks on the recreated project.
        err = lab.invoke(
            "mpa_project", "--no-auto-launch", "--json", "work", "--name", "beta",
            json.dumps(dict(action="grant.list", expected_instance=ctx["beta_uid"])),
            fail=True,
        )
        assert b"stale_project_instance" in err, err[:240]
        print("v0.7.0 verified direct seats, history recall, 0 fabricated matters, old client & recreated-project isolation",
              flush=True)


def exercise(lab, old, stack):
    ctx = seed_v060(lab, old, stack)
    primary = lab.root
    restore_isolated(lab, old, ctx, "v060", 53)
    lab.roots(primary)
    doctor(lab, "--resume", ctx["pause"]["id"])
    lab.select(BINS)
    # Idempotent upgrade 53 -> 55.
    r1 = lab.cli("agent-channel", "storage-migrate")
    r2 = lab.cli("agent-channel", "storage-migrate")
    assert r1["writable"] and r1["counts"] == r2["counts"]
    assert r1["counts"]["chat_open_matters"] == 0
    box = primary / "state/mailbox.sqlite3"
    assert writer(box) == 55
    # Old v0.6.0 binary MUST be rejected as writer after upgrade to 55!
    assert not lab.cli("agent-channel", "storage-check", bins=old)["writable"]
    for cmd in ("storage-migrate", "serve"):
        lab.invoke("agent-channel", cmd, bins=old, fail=True, timeout=12)
    verify_upgraded(lab, old, ctx, stack)
    # Restore the pre-upgrade v0.6.0 backup with the current binary.
    restore_isolated(lab, BINS, ctx, "m71-from-v060", 55)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    args = parser.parse_args()
    old = args.legacy_bin_dir.resolve()
    with tempfile.TemporaryDirectory(prefix="team-060-upgrade-") as home, ExitStack() as stack:
        exercise(UpgradeLab(Path(home)), old, stack)
    if sys.platform.startswith("linux"):
        with tempfile.TemporaryDirectory(prefix="managed-060-") as home:
            managed_upgrade(Path(home), old, "0.6.0")
