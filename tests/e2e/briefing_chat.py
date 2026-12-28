"""V9. A personal, project-scoped briefing and local follow-up actions."""
from contextlib import ExitStack
from pathlib import Path
import tempfile
import time

from assignment_chat import LEAD, DEV, seats
from briefing_followups import direct
from briefing_presence import quit_client
from personal_pointer import click
from personal_tools import setup, say, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def answer(api, messages, names):
    prompt = str(messages)
    assert "HIDDEN-DIRECT" not in prompt and "SECOND-PROJECT" not in prompt, prompt
    if "Inspect layout" in prompt:
        assert "verified" in prompt and "observed_ms" in prompt
        assert not any(k in prompt for k in ["read_ms", "delivered_ms", "event_id"])
        return "PROJECT-ONLY"
    return "chat_lookup", dict(view="briefing", project="a")


def exercise(lab):
    with ExitStack() as stack:
        lab.account(stack, "engineering", LEAD, "pi")
        api = setup(lab, stack, answer)
        lab.profile("engineering")
        seats(lab)
        lab.new_project("b")
        for project in ["a", "b"]:
            status = lab.api("secretary", action="status")
            lab.api("secretary", action="access", project=project, enabled=True,
                    instance=lab.board(project)["instance"], version=status["version"])
            view = lab.api("secretary", action="briefing.settings", project=project)
            lab.api("secretary", action="briefing.set", project=project, enabled=True,
                    expected_instance=view["instance"], version=view["version"],
                    policy_version=view["policy_version"], request_id=nonce())
        with Terminal(lab).open("zh", 112, 34) as tty:
            tty.keys("C-b")
            tty.wait("暂无上线简报")
            quit_client(tty)
        direct(lab, DEV, "0", "HIDDEN-DIRECT")
        lab.api("secretary", action="track", project="b", request_id=nonce(), text="SECOND-PROJECT")
        lab.write(action="create", scope="layout", outcome="Inspect layout", acceptance="Verified")
        before = lab.board()
        time.sleep(13)
        recent = lambda: lab.api("secretary", action="briefing.get")
        tracked = lambda: lab.api("secretary", action="matters", project="a")["matters"]
        with Terminal(lab).open("zh", 120, 36) as tty:
            tty.wait("查看上线简报")
            say(tty, "帮我看看 a 的上线简报。")
            tty.wait("读取许可", also=("本项目最近上线简报中的工单",), timeout=32)
            assert "Inspect layout" not in str(api.prompts)
            tty.keys("1", "Enter")
            tty.wait("PROJECT-ONLY", timeout=32, absent=("正在回复",))
            assert not recent()["read_ms"] and not turns(lab)["pending"]
            tty.type("保留我的草稿")
            tty.keys("C-b")
            tty.wait("Inspect layout", also=("SECOND-PROJECT", "未读私信"))
            click(tty, "Enter 办理")
            tty.wait("简报事项", also=("办理", "跟踪"))
            tty.keys("Escape")
            tty.wait("保留我的草稿")
            assert recent()["read_ms"] and not tracked()
            for confirm in ["n", "y"]:
                tty.keys("C-b", "Enter")
                tty.wait("简报事项")
                click(tty, "跟踪 ·")
                tty.wait("沿用已有跟踪", also=("Inspect layout",))
                tty.keys(confirm)
                if confirm == "y":
                    tty.wait("已纳入项目跟踪")
                tty.wait("保留我的草稿", absent=("沿用已有跟踪", "处理中"))
                assert len(tracked()) == int(confirm == "y")
            tty.keys("C-b", "Enter")
            tty.wait("简报事项")
            tty.type("追问")
            tty.keys("Enter")
            tty.wait("本机追问", also=("Inspect layout",))
            tty.keys("Escape")
            tty.wait("保留我的草稿")
            tty.keys("C-k")
            tty.type("work")
            tty.keys("Enter")
            tty.wait("待我处理")
            tty.keys("C-b", "Enter")
            tty.wait("简报事项", also=("Inspect layout",))
            tty.keys("Escape")
            assert lab.board() == before and lab.api("direct", action="inbox")["pending"] == 1
            print("Briefing isolated to a, no private text. Later, cancel, track, ask and draft restored", api.posts)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-bf-") as root:
        exercise(Lab(Path(root), review_reads=True))
