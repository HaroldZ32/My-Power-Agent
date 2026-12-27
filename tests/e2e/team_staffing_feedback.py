"""Populated team shortcuts, explicit approval and the own/other version boundary."""
from pathlib import Path
import tempfile

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def check_work(lab):
    before = lab.board("studio")
    scope = dict(project="studio", expected_instance=before["instance"])
    for lang, width in [("zh", 110), ("en", 32)]:
        zh = lang == "zh"
        with Terminal(lab).open(lang, width, 32 if zh else 12) as tty:
            tty.paste("keep this?")
            tty.keys("Tab")
            tty.wait("全部工程" if zh else "Projects")
            tty.keys("Enter")
            tty.wait("工程概况" if zh else "Overview")
            tty.keys("t")
            page = tty.wait("团队  1/2" if zh else "Team  1/2")
            assert ("+ 增员" if zh else "+ Add") in page, page
            assert ("M 手选" if zh else "M Pick") in page, page
            tty.keys("+")
            tty.wait("给这个工程加一名成员" if zh else "Add a project member")
            tty.keys("Escape")
            tty.wait("团队  1/2" if zh else "Team  1/2")
            tty.keys("M")
            tty.wait("项目组队" if zh else "Project team")
            tty.keys("Escape")
            tty.wait("秘书对话" if zh else "Chat")
            tty.keys("Escape")
            tty.wait("团队  1/2" if zh else "Team  1/2")
            tty.keys("Escape")
            tty.wait("工程概况" if zh else "Overview")
            tty.keys("Escape")
            tty.wait("全部工程" if zh else "Projects")
            tty.keys("Escape")
            tty.wait("keep this?")
            assert lab.board("studio") == before
            assert not lab.api("conversation", action="messages", project="studio")["messages"]
            assert lab.api("secretary", action="draft", step="current", **scope)["result"] is None
            assert not lab.api("secretary", action="staffing", step="list", **scope)["history"]
    print("Work · populated team, Chinese and narrow English, both paths restore the unsent draft")


def check_receipt(lab, external):
    lang = "en" if external else "zh"
    before = lab.board("studio")
    assert before["version"] == 3
    with Terminal(lab).open(lang, 110, 36) as tty:
        tty.project_view()
        tty.type("/staff")
        tty.keys("Enter")
        # The panel title appears before the candidate list has loaded.
        tty.wait("Project team · studio" if external else "项目组队 · studio",
                 also=("@8913", "m Member" if external else "m 成员"),
                 absent=("Working…", "处理中…"))
        tty.keys("m")
        tty.wait("Choose a model" if external else "选择模型")
        tty.keys("Enter")
        tty.wait("+ Member @8913" if external else "+ 成员 @8913")
        tty.keys("Enter")
        review = tty.wait("Y Apply" if external else "Y 确认")
        assert lab.board("studio") == before
        tty.keys("Y")
        receipt = tty.wait("Receipt · studio" if external else "执行回执 · studio")
        board = lab.board("studio")
        assert board["version"] == 4 and set(board["seats"]) == {"8911", "8912", "8913"}
        if external:
            lab.write("studio", action="join", agent="8914", harness="pi")
        tty.keys("Enter")
        page = tty.wait("Project team · studio" if external else "项目组队 · studio")
        if external:
            assert "studio v4 → v5" in page and "Review the updated roster" in page, page
        else:
            assert "请重新核对人选" not in page and "v3 → v4" not in page, page
        for screen in (review, receipt, page):
            assert "ineligible" not in screen and "already_on_team" not in screen, screen
            assert ("On team" if external else "已在队") in screen, screen
        assert ("Added" if external else "已加入") in receipt
        assert not lab.board("studio")["automatic"] and not lab.board("studio")["orders"]
    print(f"{lang} /staff · v3 → v4 only after Y, external={external}, membership clearly shown")


def check_paging(lab):
    before = lab.board("studio")
    with Terminal(lab).open("en", 32, 12) as tty:
        tty.project_view()
        tty.type("/staff")
        tty.keys("Enter")
        page = tty.wait("Project team · studio", also=("Ready for a goal", "@8914", "PgUp/PgDn"))
        assert "Lily" not in page
        for key in ("PgUp/PgDn", "Enter Review", "Esc Back"):
            assert key in page, page
        tty.keys("PageDown", "PageDown")
        tty.wait("Lily")
        tty.keys("Home")
        tty.wait("Ready for a goal")
        tty.keys("m")
        tty.wait("Choose a model")
        tty.keys("Enter")
        tty.wait("+ Member @8914")
        tty.keys("Enter")
        assert "Esc Back" in tty.wait("Y Apply")
        tty.keys("Escape")
        tty.wait("Project team · studio")
        assert lab.board("studio") == before
    print("32×12 /staff · discover PgDn, find Lily, review and cancel without a write")


def exercise(external):
    with tempfile.TemporaryDirectory(prefix="mpa-t-") as home:
        lab = Lab(Path(home))
        lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
        with lab.serve():
            lab.new_project("studio")
            for agent in ("8911", "8912", "8913", "8914"):
                lab.spawn(agent)
            rename = lab.api("people", action="preview_rename", id="8913", display_name="Lily")["apply"]
            lab.api("people", request_id=nonce(), **rename)
            for agent in ("8911", "8912"):
                lab.write("studio", action="join", agent=agent, harness="pi")
            lab.write("studio", action="leader", agent="8911")
            if not external:
                check_work(lab)
            check_receipt(lab, external)
            if not external:
                check_paging(lab)


if __name__ == "__main__":
    exercise(False)
    exercise(True)
