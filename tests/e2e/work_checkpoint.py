"""Real Pi, local protocol fixture. A draft never commits a work result."""
import argparse
from contextlib import closing, ExitStack
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from roadmap_lab import Lab, nonce
from run_tool_profiles import RunTools


def work_actions(request):
    tools = [t.get("function", t) for t in request["tools"]]
    work, = [t for t in tools if t["name"].endswith("project_work")]
    return work["parameters"]["properties"]["action"]["enum"]


def receipt(turn):
    if isinstance(turn, list):
        turn, = turn
    if isinstance(turn, dict):
        turn = turn["text"]
    return json.loads(turn)


def reject_old_recovery(db, binary):
    # The old daemon gets a separate mailbox, never the running lab.
    with tempfile.TemporaryDirectory(prefix="draft-fence-") as temp:
        root = Path(temp)
        state, memory, data = [root / name for name in ("state", "memory", "data")]
        for entry in (state, memory, data):
            entry.mkdir(mode=0o700)
        with closing(sqlite3.connect(state / "mailbox.sqlite3")) as copy:
            db.backup(copy)

        def snapshot():
            return {f.name: hashlib.sha256(f.read_bytes()).digest()
                    for f in state.glob("mailbox.sqlite3*")}

        before = snapshot()
        for action in ("storage-migrate", "serve"):
            result = subprocess.run([binary, "--state-dir", state, action], cwd=root,
                                    env=dict(PATH=os.environ["PATH"], HOME=temp, MPA_DATA_DIR=str(data),
                                             AGENT_MEMORY_DIR=str(memory), MPA_HOST_MODE="off"),
                                    capture_output=True, timeout=5, text=True)
            assert result.returncode and "unsupported_storage_format" in result.stderr, action
            assert before == snapshot(), action
        print("Writer 63 refused both migration and recovery with pending bytes", flush=True)


def collect_unpinned(lab, first, second, previous):
    def snapshots(action, **kw):
        return lab.api("snapshots", project="a", action=action, **kw)

    # Simulate a crash with a staged ref but no publication or receipt.
    # Only the disposable retention timestamps move, never the host clock.
    uid = snapshots("list")["uid"]
    repo = lab.root / "data" / "snapshots" / (uid + ".git")
    orphan, unstaged = nonce(), nonce()
    ref = "refs/mpa/snapshots/"

    def git(*args):
        return subprocess.check_output(["git", "--git-dir", repo, *args], env=lab.env,
                                       cwd=lab.home, timeout=10, text=True)

    git("update-ref", ref + orphan, ref + first)
    with closing(sqlite3.connect(lab.root / "state/mailbox.sqlite3")) as db:
        with db:
            db.execute("""INSERT INTO snapshot_operations
                SELECT ?,uid,?,input,json_set(intent,'$.id',?),'writing',updated_ms
                FROM snapshot_operations WHERE id=?""", (orphan, nonce(), orphan, first))
            # A reservation can also be interrupted before any Git ref exists.
            db.execute("""INSERT INTO snapshot_operations
                SELECT ?,uid,?,input,json_set(intent,'$.id',?),'quarantined',updated_ms
                FROM snapshot_operations WHERE id=?""", (unstaged, nonce(), unstaged, first))
        assert db.execute("SELECT min_writer FROM mpa_format WHERE slot=1").fetchone()[0] >= 64
        if previous:
            reject_old_recovery(db, previous)
        assert orphan in snapshots("reconcile")["completed"]
        assert db.execute("SELECT state FROM snapshot_operations WHERE id=?", (orphan,)).fetchone() == ("quarantined",)
        assert not db.execute("SELECT 1 FROM snapshots WHERE id=?", (orphan,)).fetchone()
        assert not snapshots("preview_gc")["ids"]
        with db:
            db.execute("UPDATE snapshot_operations SET updated_ms=0 WHERE id IN (?,?,?)",
                       (second, orphan, unstaged))
        plan = snapshots("preview_gc")
        assert set(plan["ids"]) == {orphan, unstaged}
        assert snapshots("gc", uid=uid, token=plan["token"])["ids"] == plan["ids"]

        # Interrupt the final ledger transaction after Git removed the ref.
        with db:
            db.execute("UPDATE snapshot_operations SET updated_ms=0 WHERE id=?", (first,))
            db.execute("""CREATE TRIGGER stop_collection BEFORE UPDATE OF state ON snapshot_operations
                WHEN NEW.state='collected' BEGIN SELECT RAISE(ABORT,'interrupted'); END""")
        try:
            plan = snapshots("preview_gc")
            assert plan["ids"] == [first]
            lab.request("snapshots", dict(project="a", action="gc", uid=uid, token=plan["token"]), code=500)
        finally:
            db.execute("DROP TRIGGER stop_collection")
        assert db.execute("SELECT state,request_id FROM snapshot_operations WHERE id=?",
                          (first,)).fetchone() == ("collecting", "collected:checkpoint:" + first)
        refs = git("for-each-ref", "--format=%(refname)", ref).splitlines()
        assert all(ref + key not in refs for key in (first, orphan, unstaged)) and ref + second in refs


def exercise(previous=None):
    with tempfile.TemporaryDirectory(prefix="draft-") as folder, ExitStack() as stack:
        lab = Lab(Path(folder))
        lead = lab.account(stack, "lead", "8191", "pi")
        worker = lab.account(stack, "worker", "8192", "pi")
        print(subprocess.check_output(["pi", "--version"], env=lab.env, cwd=folder,
                                      text=True, timeout=15).strip(), flush=True)
        for api in (lead, worker):
            api.RequestHandlerClass = RunTools
            api.required = "project_work"
        source, draft, final = nonce(), nonce(), nonce()
        result = dict(action="submit", evidence=nonce())
        path = "report.csv"

        def member(api, req, turns):
            n = len(turns)
            if n == 1:
                assert "checkpoint" in work_actions(req)
                return "write", dict(path=path, content=draft)
            if n == 2:
                return "project_work", dict(action="checkpoint", request_id="first")
            if n == 3:
                saved = receipt(turns[-1])
                assert saved["status"] == "saved"
                api.original = saved
                api.file = saved["file_checkpoint"]
                assert api.file["changed"] == 1
                return "write", dict(path=path, content=final)
            if n == 4:
                return "project_work", dict(action="checkpoint", request_id="first")
            if n == 5:
                assert receipt(turns[-1])["file_checkpoint"] == api.file
                return "project_work", dict(action="checkpoint", request_id="second")
            if n == 6:
                second = receipt(turns[-1])["file_checkpoint"]
                collect_unpinned(lab, api.file["draft"], second["draft"], previous)
                return "write", dict(path=path, content=draft)
            if n == 7:
                return "project_work", dict(action="checkpoint", request_id="again")
            if n == 8:
                new = receipt(turns[-1])["file_checkpoint"]
                assert new["root"] == api.file["root"] and new["draft"] != api.file["draft"]
                api.file = new
                return "project_work", dict(action="checkpoint", request_id="first")
            if n == 9:
                assert receipt(turns[-1]) == api.original
                prior = api.original["file_checkpoint"]["draft"]
                assert lab.api("snapshots", project="a", action="reconcile")["completed"] == [prior]
                restored = lab.api("snapshots", project="a", action="verify", id=api.file["draft"])
                assert restored["root"] == api.file["root"]
                return "write", dict(path=path, content=final)
            if n == 10:
                return "project_work", dict(action="preview", result=result)
            if n == 11:
                preview = receipt(turns[-1])
                assert preview["status"] == "preflight"
                return "project_work", dict(action="confirm", request_id="end", result=result,
                                            review_id=preview["review_id"])
            assert n == 12 and receipt(turns[-1])["status"] == "accepted"
            return dict(action="wait", note=nonce())

        def leader(api, req, turns):
            assert "checkpoint" not in work_actions(req)
            orders = lab.board()["orders"]
            if len(orders) == 1:
                return dict(action="wait", note=nonce(), actions=[
                    dict(action="create", owner=worker.owner, outcome=nonce(), acceptance=nonce(),
                         scope=nonce(), write_paths=[path])])
            return dict(action="wait", note=nonce())

        worker.script = member
        lead.script = leader
        stack.enter_context(lab.serve())
        lab.new_project("a", {path: source})
        for agent, profile in ((lead.owner, "lead"), (worker.owner, "worker")):
            lab.profile(profile)
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi", profile_id=profile, revision=1)
        lab.write(action="leader", agent=lead.owner)
        lab.write(action="create", outcome=nonce(), scope=nonce(), acceptance=nonce(),
                  dispatch_intent="execute", write_paths=[path])
        board = lab.until(lab.board, lambda b: any(o["state"] == "FAILED" for o in b["orders"])
                          or len(b["orders"]) == 2 and b["orders"][1]["state"] == "SUBMITTED", 45)
        assert len(board["orders"]) == 2, board["orders"][0]["state"]
        child = board["orders"][1]
        assert child["state"] == "SUBMITTED" and child["result"] == result["evidence"], child["state"]
        history, = lab.work(action="run.history", order_id=child["id"])["items"]
        saved = history["attempt"]["file_checkpoint"]
        assert saved["pinned"] is False and saved["draft"] == worker.file["draft"]
        assert saved["root"] == worker.file["root"] and saved["input"] == history["claim"]["input"]
        assert saved["draft"] != child["snapshot_id"]
        for key, text in [(saved["draft"], draft), (child["snapshot_id"], final)]:
            view = lab.api("snapshots", action="restore", project="a", id=key, request_id=nonce())
            assert (Path(view["path"]) / path).read_text() == text
        assert (lab.home / "input-a" / path).read_text() == source
        print("Scoped discovery, checkpoint replay, orphan GC, resave, restore and final result passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--writer-63", type=Path, help="previous agent-channel executable")
    writer = parser.parse_args().writer_63
    exercise(writer.resolve(strict=True) if writer else None)
