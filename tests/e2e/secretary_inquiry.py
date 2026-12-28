"""C3/V08. Confirm one inquiry under a revocable, secretary-only reply permission."""
import contextlib
from pathlib import Path
import tempfile

from roadmap_lab import Lab
from terminal_lab import Terminal


def answer(api, request, me):
    assert "dialogue" in str(me)
    assert "卡在哪儿" in str(request)
    assert "看板 v" in str(request)
    assert "转交 0 号" in str(request)
    assert "secretary_context" not in str(request["tools"])
    return dict(action="reply", text="awaiting-test-data")


def exercise(home):
    lab = Lab(home)
    with contextlib.ExitStack() as stack:
        api = lab.account(stack, "lead", "8167", "pi")
        api.workflow = answer
        stack.enter_context(lab.serve())
        lab.new_project("a")
        lab.spawn(api.owner)
        lab.write(action="join", agent=api.owner, harness="pi")
        lab.write(action="leader", agent=api.owner)
        lab.profile("lead")
        lab.batch([dict(agent=api.owner, profile_id="lead", revision=1)])
        board = lab.board()
        sec = lab.api("secretary", action="status")
        lab.api("secretary", action="access", project="a", enabled=True, instance=board["instance"],
                version=sec["version"])

        def messages():
            return lab.api("conversation", action="messages", project="a")["messages"]

        sender = lab.api("contacts", role="secretary")["contacts"][0]["address"]
        recipient = lab.api("contacts", id=api.owner)["contacts"][0]["address"]

        def permission():
            return lab.api("direct", action="policy.preview", project="a",
                           to=recipient, **{"from": sender})["current"]

        def open_contact():
            tty.keys("C-d")
            tty.wait("联系人")
            tty.type(api.owner)
            tty.keys("Enter")
            tty.wait("仅此人")

        tty = Terminal(lab)
        with tty.open("zh", 108, 33):
            tty.project_view()
            open_contact()
            tty.keys("C-f")
            tty.wait("允许回复秘书新发的经确认的代问", also=("直至撤销", "无文件权限"))
            assert permission() is None
            tty.keys("y")
            tty.wait("已允许")
            grant = permission()
            assert grant["from"] == sender and grant["deadline_ms"] is None
            tty.keys("Escape")
            tty.wait("试试")
            tty.type("最近登录老出错，先看看谁在管")
            tty.keys("Enter")
            tty.wait("现任负责人", also=["Seat8167"])
            tty.type("问他卡在哪儿了")
            tty.keys("Enter")
            tty.wait("仅发送这条问题", also=["Seat8167", "转交 0 号"])
            tty.keys("n")
            tty.wait("问他卡在哪儿了", absent=("仅发送这条问题",))
            assert not messages() and not api.calls
            tty.keys("Enter")
            tty.wait("仅发送这条问题")
            tty.keys("y")
            tty.wait("等待回复")
            tty.wait("awaiting-test-data", also=["负责人答复", "Seat8167"], timeout=45)
            assert permission() == grant
            open_contact()
            tty.keys("C-x")
            tty.wait("立即撤销空闲回复", also=("已发生的回执保留",))
            tty.keys("y")
            tty.wait("已撤销")
            assert permission() is None
        timeline = messages()
        assert len(timeline) == 3
        assert len({m["matter_id"] for m in timeline}) == 1
        assert timeline[-1]["body"]["reply_to"] == timeline[0]["message_id"]
        assert timeline[-1]["body"]["observed_ms"] >= timeline[0]["created_ms"]
        assert timeline[-1]["body"]["author"]["address"]["id"] == api.owner
        assert api.checked == 1 and not api.error
        assert board == lab.board()
        assert not lab.api("direct", action="list")["items"]
        print("Preview declined, confirmed once, one authenticated Pi reply, then revoked. Thread and board preserved.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="inquiry-") as folder:
        exercise(Path(folder))
