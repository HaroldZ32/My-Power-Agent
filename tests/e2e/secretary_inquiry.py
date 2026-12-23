"""C3. Ask a leader from the default field, using a one-reply disposable grant."""
import contextlib
from pathlib import Path
import tempfile

from roadmap_lab import Lab, nonce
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

        tty = Terminal(lab)
        with tty.open("zh", 108, 33):
            tty.project_view()
            tty.keys("C-d")
            tty.wait("联系人")
            tty.type(api.owner)
            tty.keys("Enter")
            tty.wait("仅此人")
            tty.keys("C-f")
            tty.wait("经确认的秘书代问")
            tty.keys("y")
            tty.wait("已允许")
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
        timeline = messages()
        assert len(timeline) == 3
        assert len({m["matter_id"] for m in timeline}) == 1
        assert timeline[-1]["body"]["reply_to"] == timeline[0]["message_id"]
        assert timeline[-1]["body"]["observed_ms"] >= timeline[0]["created_ms"]
        assert timeline[-1]["body"]["author"]["address"]["id"] == api.owner
        assert api.checked == 1 and not api.error
        assert board == lab.board()
        assert not lab.api("direct", action="list")["items"]
        print("Preview declined, confirmed once, one authenticated Pi reply in the original thread. Board unchanged.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="inquiry-") as folder:
        exercise(Path(folder))
