"""G3 · real v0.7 state, old choice client, review fencing and duplicate approval."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path
import tempfile

from empty_catalog_hiring import cred_files
from model_discovery_chat import setup_empty_catalog
from model_handover import doctor
from personal_tools import model_input, say, turns
from roadmap_lab import BINS
from terminal_lab import Terminal
from workbench_upgrade import CURRENT_MAILBOX_WRITER, UpgradeLab, check_writer_upgrade, readonly, writer


def exercise(lab, old, stack):
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.7.0"
    lab.roots(lab.home / "primary")
    lead = "8952"

    def script(api, messages, names):
        if api.case == "legacy":
            return "V070-OLD-HISTORY"
        cont = model_input(messages).get("continuation") or {}
        if cont.get("state") == "done":
            return "V070-RECONCILED"
        args = dict(mode="hire", project="alpha", count=1, harness="pi")
        if opt := cont.get("selected_option"):
            assert opt["selection"] == "fixture/model-09"
            return "chat_staffing", dict(args, candidate_ref=opt["candidate_ref"],
                                         choice_list_version=cont["list_version"])
        return "chat_staffing", dict(args, choose_model=True)

    api = setup_empty_catalog(lab, stack, script, tuple(f"model-{i:02d}" for i in range(1, 13)), bins=old)
    lab.spawn(lead, old)
    lab.new_project("alpha")
    lab.write("alpha", action="join", agent=lead, harness="pi", model="fixture/model-01")
    lab.write("alpha", action="leader", agent=lead)
    api.case = "legacy"
    with Terminal(lab).open("zh", 120, 38, bins=old) as tty:
        say(tty, "记住升级前的这条对话")
        tty.wait("V070-OLD-HISTORY", absent=("正在回复",), timeout=40)
    original = lab.root
    pause = doctor(lab, "--pause")["maintenance"]
    assert api.process.wait(timeout=25) == 0
    assert writer(original / "state/mailbox.sqlite3") == 54
    bundle = lab.home / "v070-backup"
    digest = doctor(lab, "--backup", bundle)["sha256"]
    doctor(lab, "--resume", pause["id"])
    for label, bins, expected in (("original", old, 54), ("current", BINS, CURRENT_MAILBOX_WRITER)):
        lab.select(bins)
        lab.roots(lab.home / ("check-" + label))
        dest = lab.home / ("restored-" + label)
        assert doctor(lab, "--verify-backup", bundle, "--digest", digest)["verified"]
        args = ("--restore", bundle, "--into", dest, "--digest", digest)
        result = doctor(lab, *args)
        assert result["phase"] == "isolated" and result == doctor(lab, *args)
        state = dest / "copy/state"
        assert not list((state / "credentials").glob("agent-*.json"))
        assert writer(state / "mailbox.sqlite3") == expected
        with readonly(state / "mailbox.sqlite3") as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert db.execute("SELECT COUNT(*) FROM personal_turns WHERE body->>'answer'='V070-OLD-HISTORY'").fetchone() == (1,)
    lab.roots(original)
    check = lab.cli("agent-channel", "storage-migrate")
    assert check["writable"] and check["counts"] == lab.cli("agent-channel", "storage-migrate")["counts"]
    assert check["counts"]["chat_progress_facts"] == 0
    check_writer_upgrade(lab, old)
    api.case = "current"
    with lab.serve(), Terminal(lab).open("zh", 120, 38) as tty:
        tty.wait("V070-OLD-HISTORY")
        before = cred_files(lab)
        say(tty, "给 alpha 招一人，模型我来选")
        tty.wait("下一页 (8–12 / 12)", timeout=40)
        first, = turns(lab)["pending"]
        tty.keys("8", "Enter")
        tty.wait("上一页 (1–7 / 12)", timeout=20)
        second, = turns(lab)["pending"]
        assert first["list_version"] != second["list_version"]
        tty.keys("Escape")
        tty.wait("已暂缓")
    # Resume with a released client after a daemon restart, using only the
    # choices on the actual page. Choosing a model never approves the hire.
    with lab.serve(), Terminal(lab).open("zh", 120, 38, bins=old) as tty:
        tty.keys("C-o")
        tty.wait("model-09", also=("上一页",), timeout=20)
        tty.keys("2", "Enter")
        tty.wait("方案核对", also=("model-09",), timeout=40)
        plan, = turns(lab)["pending"]
        assert plan["kind"] == "plan" and plan["effect"]["create_profiles"][0]["model"] == "fixture/model-09"
        req = dict(action="personal.decide", id=plan["id"], revision=plan["revision"], decision="approve")
        assert "upgrade_client_to_review_plan" in str(lab.request("secretary", req, code=409))
        assert "stale_review" in str(lab.request("secretary", dict(req, review_id="obsolete"), code=409))
        assert cred_files(lab) == before and not lab.api("models", action="list")["profiles"]
        assert set(lab.board("alpha")["seats"]) == {lead}
    with lab.serve():
        req["review_id"] = plan["review_id"]
        with ThreadPoolExecutor(2) as pool:
            results = list(pool.map(lambda _: lab.api("secretary", **req), range(2)))
        assert all(reply["id"] == plan["id"] for reply in results)
        settled = lab.until(lambda: turns(lab), lambda page: page["items"][-1]["status"] == "done", timeout=40)
        assert settled["items"][-1]["answer"] == "V070-RECONCILED"
        assert not settled["pending"] and len(cred_files(lab)) == len(before) + 1
        assert len(lab.board("alpha")["seats"]) == 2
        assert len(lab.api("models", action="list")["profiles"]) == 1
        assert lab.api("secretary", **req)["replay"]
    print("G3 v0.7 upgrade, two restores, old paged choice, stale review and concurrent approval OK")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="g3-") as home, ExitStack() as stack:
        exercise(UpgradeLab(Path(home)), args.legacy_bin_dir.resolve(), stack)
