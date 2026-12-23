"""Disposable project, local-only draft turns and a real terminal."""
import json
from pathlib import Path
import tempfile

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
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

        def call(step, **params):
            return lab.api("secretary", step=step, **scope, **params)

        def edit(raw, d=None):
            ref = dict(draft_id=d["draft_id"], revision=d["revision"]) if d else {}
            return call("edit", request_id=nonce(), text=raw, **ref)

        def approve(d):
            fields = dict(draft_id=d["draft_id"], revision=d["revision"],
                          request_id=nonce(), review_id=d["review_id"])
            result = call("apply", **fields)
            assert result == call("apply", **fields) == call("receipt", request_id=fields["request_id"])
            return result

        assert "secretary.drafts.v1" in lab.api("secretary", action="status")["capabilities"]
        assert edit("先看看谁能接，不要加人。")["reason"] == "read_only"
        assert call("current")["result"] is None
        token = lab.pair("observer")
        lab.request("conversation", {**scope, "step": "current"}, token=token, code=400)
        lab.request("secretary", {**scope, "step": "current"}, token=token, code=401)
        tty = Terminal(lab)
        with tty.open("zh", 88, 25):
            tty.project_view()
            tty.paste("给这个工程加个用 Codex 的工程成员，模型用 X。")
            tty.keys("Enter")
            tty.wait("Ctrl+Y 核对")
            assert call("current")["preview"]["added"] == ["6512"]
            tty.type("换成 Pi，其他不动。")
            tty.keys("Enter")
            tty.wait("没有匹配的配置")
            tty.type("撤回上一步")
            tty.keys("Enter")
            tty.wait("Ctrl+Y 核对")
            tty.keys("C-y")
            tty.wait("Y 确认")
            tty.keys("Enter", "Escape")
            tty.wait("Ctrl+Y 核对")
            assert lab.board()["seats"] == before["seats"]
        with tty.open("zh", 80, 24):
            tty.project_view()
            tty.wait("Ctrl+Y 核对")
            tty.keys("C-y")
            tty.wait("Y 确认")
            tty.keys("Y")
            tty.wait("已完成")
            assert lab.board()["seats"]["6512"]["profile_id"] == "office"
        made = edit("我想新建一个工程成员，叫 June，用 Codex，模型用 X。")
        assert made["preview"]["kind"] == "person"
        agent = made["preview"]["agent"]
        creds = lab.root / "state" / "credentials" / f"agent-{agent}.json"
        assert not creds.exists()
        created = approve(made)
        assert created["status"] == "created" and agent not in lab.board()["seats"]
        assert creds.stat().st_mode & 0o777 == 0o600
        assert not any(key in json.dumps(created) for key in ("credentials", "token", "private-"))
        inode = creds.stat().st_ino
    with lab.serve():
        current = call("current")
        assert current == created
        for new in ("6513", "6514"):
            lab.spawn(new)
        lab.request("secretary", dict(scope, step="edit", request_id=nonce(),
                    text="加两名成员", draft_id=current["draft_id"], revision=current["revision"]), code=409)
        assert call("current") == created
        ready = edit("继续", current)
        assert ready["preview"]["added"] == [agent]
        result = approve(ready)
        assert len(result["steps"]) == 2 and result["status"] == "done"
        assert creds.stat().st_ino == inode
        after = lab.board()
        assert all(after[k] == before[k] for k in ("leader", "automatic", "orders"))
        assert after["seats"]["6511"] == before["seats"]["6511"]
        assert edit("June 在忙什么？")["people"][0]["id"] == agent
        assert edit("取消", edit("用 Pi 加名成员"))["status"] == "cancelled"
        assert after["seats"] == lab.board()["seats"]
        many = edit("新建两名工程成员，用 Codex，模型用 X。")
        assert many["status"] == "review" and many["preview"]["kind"] == "people", many.get("reason")
        contacts = many["preview"]["people"]
        assert len({p["name"] for p in contacts}) == len({p["id"] for p in contacts}) == 2
        added = approve(many)
        assert added["status"] == "created"
        assert {p["id"] for p in added["created_people"]} == {p["id"] for p in contacts}
        assert after["seats"] == lab.board()["seats"]
        grouped = approve(edit("继续", added))
        assert set(grouped["receipt"]["added"]) == {p["id"] for p in contacts}
        print("Scoped draft, keyboard review, restart, identity, replay, privacy, batch and cancellation OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="draft-", dir="/tmp") as tmp:
        exercise(Lab(Path(tmp)))
