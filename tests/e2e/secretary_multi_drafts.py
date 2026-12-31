"""M69 F2. Legacy project console, local drafts and real credential receipts."""
from contextlib import closing
from pathlib import Path
import json
import sqlite3
import tempfile

from repair_recovery import disable_memory, disabled
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def ref(d):
    return dict(draft_id=d["draft_id"], revision=d["revision"])


def choice(d):
    return dict(selected_id=d["draft_id"], selected_revision=d["revision"])


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
        disable_memory(lab)
        lab.new_project("a")
        for agent in ("6511", "6512"):
            lab.spawn(agent)
        if not lab.board()["enabled"]:
            lab.write(action="enable")
        lab.write(action="join", agent="6511", harness="codex")
        lab.write(action="leader", agent="6511")
        lab.api("models", action="create", profile_id="office", name="office",
                harness="codex", model="X", version=lab.api("models", action="list")["version"],
                request_id=nonce())
        before = lab.board()
        scope = dict(action="draft", project="a", expected_instance=before["instance"])

        def call(step, **args):
            return lab.api("secretary", **scope, step=step, **args)

        def reject(step, code=409, **args):
            lab.request("secretary", dict(scope, step=step, request_id=nonce(), **args), code=code)

        assert "secretary.drafts.multiple.v1" in lab.api("secretary", action="status")["capabilities"]
        with Terminal(lab).open("zh", 110, 32) as tty:
            tty.project_view()
            tty.say("给这个工程加个用 Codex 的工程成员，模型用 X。")
            tty.wait("Ctrl+Y 核对", also=("暂缓草案",))
            first = call("current")
            tty.say("换成 Pi，其他不动。")
            tty.wait("没有匹配的配置")
            revised = call("current")
            assert first["draft_id"] == revised["draft_id"]
            tty.say("另起草案 我想新建一个工程成员，叫 June，用 Codex，模型用 X。")
            tty.wait("Ctrl+Y 核对", also=("June",))
            second = call("current")
            assert first["draft_id"] != second["draft_id"]
            tty.say("暂缓草案")
            tty.wait("已暂缓草案 · 2", also=("June", "继续草案 1"))
            assert call("current")["result"] is None
        reject("apply", **ref(second), review_id=second["review_id"])
        reject("select", selected_id=second["draft_id"], selected_revision=0)
        reject("select", code=400)
        assert lab.board()["seats"] == before["seats"]
        token = lab.pair("observer")
        lab.request("secretary", dict(scope, step="list"), token=token, code=401)
        lab.request("secretary", dict(scope, step="select", **choice(second)), token=token, code=401)
        page = call("list")
        assert [ref(d) for d in page["items"]] == [ref(second), ref(revised)]
    with lab.serve() as daemon:
        assert disabled(lab) and call("list") == page
        with Terminal(lab).open("zh", 110, 32) as tty:
            tty.project_view()
            tty.say("继续草案")
            tty.wait("已暂缓草案 · 2", also=("June", "继续草案 1"))
            assert call("current")["result"] is None
            tty.say("继续草案 2")
            tty.wait("没有匹配的配置", absent=("已暂缓草案 · 2",))
            tty.say("撤回上一步")
            tty.wait("Ctrl+Y 核对")
            resumed = call("current")
            assert resumed["draft_id"] == first["draft_id"] and resumed["preview"]["added"] == ["6512"]
            assert resumed["revision"] > revised["revision"] and resumed["review_id"] != first["review_id"]
            tty.say("列出草案")
            tty.wait("已暂缓草案 · 1", also=("June", "当前草案自动暂缓"))
            tty.keys("C-y")
            tty.wait("Ctrl+Y 核对", absent=("Y 确认", "当前草案自动暂缓"))
            assert call("current") == resumed
            tty.say("列出草案")
            tty.wait("已暂缓草案 · 1", also=("June", "当前草案自动暂缓"))
            tty.say("继续草案 1")
            tty.wait("Ctrl+Y 核对", also=("June",), absent=("当前草案自动暂缓",))
        now = call("current")
        assert now["draft_id"] == second["draft_id"] and now["review_id"] != second["review_id"]
        reject("new", text="加一名工程成员")
        reject("apply", **ref(now), review_id=second["review_id"])
        reject("select", **ref(first), **choice(resumed))
        assert call("current") == now
        approve = dict(request_id=nonce(), review_id=now["review_id"], **ref(now))
        created = call("apply", **approve)
        assert created["status"] == "created" and len(created["steps"]) == 1
        agent = created["created"]["id"]
        creds = lab.root / "state" / "credentials" / f"agent-{agent}.json"
        inode = creds.stat().st_ino
        defer = dict(request_id=nonce(), **ref(created))
        assert call("defer", **defer) == call("defer", **defer)
        lab.new_project("b")
        other = dict(scope, project="b", expected_instance=lab.board("b")["instance"])
        assert not lab.api("secretary", **other, step="list")["items"]
        lab.request("secretary", dict(other, step="select", request_id=nonce(), **choice(created)), code=409)
        select = dict(request_id=nonce(), **choice(created))
        ready = call("select", **select)
        assert ready["preview"]["added"] == [agent] and ready["steps"] == created["steps"]
        assert call("apply", **approve) == created and call("select", **select) == ready
        assert call("current") == ready and creds.stat().st_ino == inode
        assert [ref(d) for d in call("list")["items"]] == [ref(resumed)]
        assert lab.board()["seats"] == before["seats"]
        pause = lab.cli("mpa", "doctor", "--pause")["maintenance"]
        assert pause["phase"] == "paused" and daemon.wait(timeout=25) == 0
    archive, dest = lab.home / "archive", lab.home / "isolated"
    backup = lab.cli("mpa", "doctor", "--backup", archive)
    manifest = json.loads((archive / "manifest.json").read_bytes())
    assert manifest["source"]["optional_draft_counts"]["secretary_deferred_drafts"] == 1
    assert "secretary_deferred_drafts" not in manifest["source"]["counts"]
    restore = lab.cli("mpa", "doctor", "--restore", archive, "--into", dest, "--digest", backup["sha256"])
    assert restore["phase"] == "isolated"
    mailbox = dest / "copy/state/mailbox.sqlite3"
    with closing(sqlite3.connect(mailbox.as_uri() + "?mode=ro&immutable=1", uri=True)) as db:
        assert db.execute("SELECT min_writer FROM mpa_format").fetchone() == (63,)
        assert db.execute("SELECT id,revision FROM secretary_deferred_drafts").fetchall() == [
            (resumed["draft_id"], resumed["revision"])]
        assert db.execute("SELECT id,revision FROM secretary_drafts").fetchall() == [
            (ready["draft_id"], ready["revision"])]
    print("F2 local multi-draft selection, restart, undo, scope, issuance replay and isolated restore passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="drafts-", dir="/tmp") as tmp:
        exercise(Lab(Path(tmp)))
