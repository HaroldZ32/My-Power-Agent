"""Local-only source review in a real terminal and a second stale client."""
from pathlib import Path
import tempfile

from roadmap_lab import Lab
from secretary_composer import Terminal


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    source = lab.home / "source"
    source.mkdir()
    (source / "README").write_text("hello")
    (source / ".env").write_text("local-only-content")
    def intake(step, **req):
        return lab.api("secretary", action="intake", step=step, **req)
    with lab.serve():
        lab.new_project("a")
        with Terminal(lab).open("zh", 104, 30) as tty:
            tty.project_view()
            tty.paste(f"接入 {source}，补登录")
            tty.keys("Enter")
            # The directory already gives us a proposed name. Review it,
            # then replace it locally before accepting the draft.
            tty.wait("Y 接入", also=("source  ·  v", "补登录"))
            assert intake("list")["drafts"][0]["project"] == source.name
            tty.keys("n")
            tty.wait("项目名")
            tty.keys(*(["BSpace"] * len(source.name)))
            tty.type("plain")
            tty.keys("Enter")
            view = tty.wait("Y 接入", also=("plain  ·  v",), absent=("项目名",))
            assert ".env" in view and "README" in view and "只读" in view
            assert "local-only-content" not in view and not (source / ".git").exists()
            tty.keys("w")
            tty.wait("相对路径")
            tty.paste("src,tests")
            tty.keys("Enter")
            tty.wait("src, tests")
            d = intake("list")["drafts"][0]
            changed = intake("edit", draft_id=d["draft_id"], request_id="elsewhere",
                             revision=d["revision"], goal="新目标")
            tty.keys("Y")
            tty.wait("stale_intake_review")
            tty.keys("F5")
            assert "补登录" in tty.wait("新目标")
            assert not changed.get("instance") and not lab.board()["orders"]
            tty.keys("Escape")
            tty.wait("对话")
        assert not lab.api("conversation", action="messages", project="a")["messages"]
    with lab.serve():
        with Terminal(lab).open("en", 88, 26) as tty:
            tty.type("/drafts")
            tty.keys("Enter")
            tty.wait("Local drafts")
            tty.keys("Enter")
            tty.wait("Y Import")
            tty.keys("Y")
            tty.wait("Next · choose a team")
            b = lab.board("plain")
            assert not b["orders"] and not b["automatic"] and not b["seats"]
            tty.keys("x")
            tty.wait("Created resources stay")
            tty.keys("Y")
            tty.wait("Cancelled.")
            assert lab.board("plain")["instance"] == b["instance"]
        with Terminal(lab).open("zh", 32, 12) as tty:
            tty.type("/new")
            tty.keys("Enter")
            tty.wait("项目名")
            tty.type("fresh")
            tty.keys("Enter")
            tty.wait("文件夹绝对路径")
            tty.paste(str(lab.home / "fresh"))
            tty.keys("Enter")
            tty.wait("Y 接入")
            assert not (lab.home / "fresh").exists()
            tty.keys("Y")
            tty.wait("已接入")
            assert (lab.home / "fresh").is_dir() and not (lab.home / "fresh" / ".git").exists()
    print("Intake · private paths, concurrent edits, restart, cancellation and new directory OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="intake-") as home:
        exercise(Lab(Path(home)))
