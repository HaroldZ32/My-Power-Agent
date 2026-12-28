"""M71 · upgrade a real v0.7.1 appointment, exhausted advice and open review."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from manager_handoff import initial, MANAGER
from matter_recovery import DATE, USER, send, wait
from model_handover import doctor
from personal_tools import turns
from roadmap_lab import BINS, nonce
from workbench_upgrade import UpgradeLab, readonly, writer


class MatterLab(UpgradeLab):
    def serve(self, bins=None):
        return super().serve(bins or self.bins)

    def spawn(self, agent, bins=None):
        return super().spawn(agent, bins or self.bins)


def exercise(lab, old, stack):
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.7.1"
    original = lab.home / "legacy"
    lab.roots(original)
    manager, api = initial(lab, stack)
    lab.api("director", action="appoint", epoch=1, agent=MANAGER, projects=["a"],
            level=2, expires_ms=4102444800000, advice_calls=1)
    page = turns(lab)
    lab.api("secretary", action="personal.budget", request_id=nonce(),
            to=page["peer"]["address"], expected=page["budget"], turns=6)
    api.number, api.tool = 1, "chat_goal"
    api.params = dict(project="a", action="create", dispatch="register", **DATE)
    manager.advice = DATE
    send(lab, USER)
    # v0.7.1 pays for advice but still requires a separate goal approval.
    page = lab.until(lambda: turns(lab), lambda p: p["pending"] and p["pending"][0]["state"] == "pending"
                     and p["pending"][0]["effect"]["action"] != "consult_manager", timeout=30)
    plan, = page["pending"]
    assert manager.checked == 1 and not lab.board()["orders"]
    lab.api("secretary", action="personal.decide", id=plan["id"], revision=plan["revision"],
            review_id=plan["review_id"], decision="approve")
    done = wait(lab, "done")
    assert done["business"]["confirmed"] and manager.checked == 1
    policy = lab.api("director", action="manager")["policy"]
    assert policy["advice_calls"] == policy["advice_used"] == 1
    assert "advice_per_matter" not in policy
    for index in (2, 3):
        api.params["outcome"] = f"Deadline {index}"
        send(lab, f"再给 a 工程登记第 {index} 个目标。")
        wait(lab, "waiting")
        request, = turns(lab)["pending"]
        if index == 2:
            lab.api("secretary", action="personal.decide", id=request["id"],
                    revision=request["revision"], decision="cancel")
            cancelled = wait(lab, "interrupted")
            assert cancelled["reason"] == "cancelled"
    prior = turns(lab)
    assert prior["budget"]["started"] == 4 and manager.checked == 1
    before = api.posts
    pause = doctor(lab, "--pause")["maintenance"]
    assert api.process.wait(timeout=25) == 0
    bundle = lab.home / "backup"
    digest = doctor(lab, "--backup", bundle)["sha256"]
    doctor(lab, "--resume", pause["id"])
    assert writer(original / "state/mailbox.sqlite3") == 54
    lab.select(BINS)
    lab.roots(lab.home / "check")
    dest = lab.home / "isolated"
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest)["verified"]
    result = doctor(lab, "--restore", bundle, "--into", dest, "--digest", digest)
    assert result["phase"] == "isolated"
    restored = dest / "copy/state/mailbox.sqlite3"
    assert writer(restored) == 57
    with readonly(restored) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        saved, = db.execute("SELECT policy FROM director_manager").fetchone()
        assert json.loads(saved)["advice_used"] == 1
        assert db.execute("SELECT COUNT(*) FROM chat_progress_facts").fetchone() == (0,)
        assert db.execute("SELECT turns, started FROM chat_budgets").fetchone() == (6, 4)
        assert db.execute("SELECT COUNT(*) FROM direct_reply_scopes").fetchone() == (0,)
        assert db.execute("SELECT state FROM chat_requests WHERE id=?", (request["id"],)).fetchone() == ("pending",)
    lab.roots(original)
    migration = lab.cli("agent-channel", "storage-migrate")
    assert migration["writable"] and migration["counts"]["chat_progress_facts"] == 0
    assert not lab.cli("agent-channel", "storage-check", bins=old)["writable"]
    for _ in range(2):
        with lab.serve():
            current = turns(lab)
            held, = current["pending"]
            assert held["id"] == request["id"] and held["review_id"] == request["review_id"]
            assert "budget" not in current
            assert lab.api("director", action="manager")["policy"] == policy
            assert [t["status"] for t in current["items"]] == ["done", "interrupted", "waiting"]
            assert all("progress" not in t for t in current["items"])
            assert len(lab.board()["orders"]) == 1 and api.posts == before and manager.checked == 1
    print("V6/V8 v0.7.1 writer 54 → 57, restore and two starts, same open review, cancellation,"
          " one draft, advice 1/1, historical setting archived, replays=0")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="m71-upgrade-") as home, ExitStack() as stack:
        exercise(MatterLab(Path(home)), args.legacy_bin_dir.resolve(), stack)
