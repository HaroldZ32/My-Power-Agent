"""H1/H2. Exercise real terminal paths with disposable local accounts."""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from roadmap_lab import Lab, MODELS
from terminal_lab import Terminal


def primary(lab, stack):
    lab.env["TERM"] = "xterm-256color"
    MODELS["codex"] = "gpt-5.5"
    api = lab.account(stack, "studio", "8582", "codex")
    with lab.serve():
        lab.new_project("a")
        for agent in ("8581", "8582"):
            lab.spawn(agent)
        lab.write(action="join", agent="8581", harness="codex")
        lab.write(action="leader", agent="8581")
        base = lab.board()
        assert not lab.api("models", action="list")["profiles"]

        def draft():
            return lab.api("secretary", action="draft", step="current", project="a",
                           expected_instance=base["instance"])

        def view(kind):
            def matches(d):
                if d.get("status") == "choose":
                    raise AssertionError((kind, d.get("reason")))
                return d.get("status") == "review" and d["preview"]["kind"] == kind
            return lab.until(draft, matches)

        with Terminal(lab).open("zh", 104, 32) as tty:
            tty.paste("给这个工程加个用 Codex 的工程成员，模型用 gpt-5.5，effort 选 high。")
            tty.keys("Enter")
            proposed = view("profile")
            runtime = proposed["preview"]["runtime"]
            assert runtime["source_ref"] == lab.refs["studio"] and runtime["effort"] == "high"
            assert "high" in tty.wait("单独保存新实例")
            assert not lab.api("models", action="list")["profiles"]
            tty.type("就按这个办。")
            tty.keys("Enter")
            tty.wait("Y 确认")
            assert not lab.api("models", action="list")["profiles"]
            tty.keys("Y")
            tty.wait("已单独保存实例")
            assert lab.board()["seats"] == base["seats"]
            tty.keys("C-y")
            team = view("team")
            assert team["preview"]["added"] == ["8582"] and team["preview"]["leader"] == "8581"
            tty.wait("Ctrl+Y 核对")
            tty.keys("C-y")
            tty.wait("Y 确认")
            tty.keys("Y")
            tty.wait("已完成")
            assert lab.board()["seats"]["8582"] == runtime
            assert len(lab.api("models", action="list")["profiles"]) == 1
            tty.type("我想新建一个工程成员，叫 June，用 Codex，模型用 gpt-5.5，强度 high。")
            tty.keys("Enter")
            identity = view("person")
            generated = identity["preview"]["agent"]
            assert generated.isdigit() and generated not in lab.board()["seats"]
            tty.wait("Ctrl+Y 核对")
            tty.keys("C-y")
            tty.wait("Y 确认")
            tty.keys("Y")
            tty.wait("未入组")
            assert generated not in lab.board()["seats"]
        with Terminal(lab).open("zh", 90, 30) as tty:
            tty.wait("未入组")
            tty.keys("C-y")
            assert view("team")["preview"]["added"] == [generated]
            tty.wait("Ctrl+Y 核对")
            tty.keys("C-y")
            assert "June" in tty.wait("Y 确认")
            tty.keys("Y")
            tty.wait("已完成")
        final = lab.board()
        assert final["seats"][generated] == runtime
        assert final["leader"] == "8581" and final["seats"]["8581"] == base["seats"]["8581"]
        assert not final["automatic"] and not final["orders"] and api.calls == 0
        assert api.secret not in json.dumps(draft())
        print("H1 · one discovered login, two independent confirmations, zero clarifications, "
              "resume identity, no order, grant or inference")


if __name__ == "__main__":
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-journey-"))
        primary(Lab(Path(home)), stack)
