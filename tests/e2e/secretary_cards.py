"""Review a live project in a terminal while another client changes its queue."""
from pathlib import Path
import tempfile

from roadmap_lab import Lab
from secretary_composer import Terminal


def exercise(lab):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off")
    with lab.serve():
        lab.new_project("a")
        for key in ["8101", "8102"]:
            lab.spawn(key)
            lab.write(action="join", agent=key, harness="pi")
        lab.write(action="leader", agent="8101")
        instance = lab.board()["instance"]
        grant = lab.api("secretary", action="access", project="a", version=0,
                        instance=instance, enabled=True)

        def messages():
            return lab.api("conversation", action="messages", project="a")["messages"]

        with Terminal(lab).open("zh", 94, 28) as tty:
            tty.project_view()
            tty.type("谁有空？")
            tty.keys("Enter")
            people = tty.wait("2 人，含 1 位负责人", also=("#8101", "#8102", "Ctrl+O 打开团队"))
            assert people.count("未结 0") == 2 and not messages()

        with Terminal(lab).open("zh", 94, 28) as tty:
            tty.project_view()
            tty.type("给登录补测试")
            tty.keys("Enter")
            view = tty.wait("新建目标")
            assert "8101" in view and "验收" in view and not messages()
            tty.keys("Escape")
            tty.wait("给登录补测试", absent=("新建目标", "action_review_changed"))
            assert not lab.board()["orders"]
            tty.keys("Enter")
            tty.wait("新建目标")
            # A second client acts between review and confirmation.
            other = lab.write(action="create", outcome="并发任务", scope="docs", acceptance="checks")
            tty.keys("Y")
            assert "queued  0 → 1" in tty.wait("action_review_changed")
            assert not messages()
            tty.keys("Escape")
            tty.wait("给登录补测试", absent=("新建目标", "action_review_changed"))
            tty.keys("Enter")
            tty.wait("1 张就绪")
            tty.keys("Y")
            # The summary leaves the new receipt visible. Open all goals
            # to verify both the original queue and the second client's edit.
            tty.wait("目标 2 · Ctrl+G")
            tty.keys("C-g")
            details = tty.wait("已排队", also=("Enter / Esc 关闭", "给登录补测试", "并发任务"))
            assert "给登录补测试" in details and "并发任务" in details
            tty.keys("Escape")
            board = lab.until(lab.board, lambda current: len(current["orders"]) == 2, timeout=5)
            # The placeholder is also visible underneath the goals dialog.
            # Both dialogs contain the executor status and the same close hint.
            tty.wait("试试", absent=("Enter / Esc 关闭",))
            assert not board["automatic"]
            assert board["orders"][0]["id"] == other["id"]
            user = [m for m in messages() if m["kind"] == "user"]
            assert len(user) == 1 and user[0]["body"]["text"] == "给登录补测试"
            tty.type("登录做到哪了？")
            tty.keys("Enter")
            tty.wait("Enter / Esc 关闭", also=("执行器关闭", "Ctrl+O 打开关联工作"))
            tty.keys("Escape")
            # The same progress reply opens the exact task without changing
            # the queue or starting execution on the way back.
            tty.wait("Ctrl+O 打开关联工作", absent=("Enter / Esc 关闭",))
            tty.keys("C-o")
            tty.wait("打开工单")
            target = board["orders"][1]["id"]
            tty.paste(target)
            tty.wait("/ " + target)
            tty.keys("Enter")
            assert target in tty.wait("工单详情")
            tty.keys("Escape")
            tty.wait("Ctrl+O 打开关联工作", absent=("工单详情",))
            assert board == lab.board()
            tty.type("开工")
            tty.wait("开工")
            tty.keys("Enter")
            shared = messages()
            tty.wait("a · 项目队列", also=("恢复新领取", "草稿和暂缓的工单继续保持锁定",
                                          "2 张就绪", "执行器关闭", "确认后向项目读者共享原话", "Y 确认"))
            tty.keys("n")
            tty.wait("开工", absent=("Y 确认", "恢复新领取"))
            assert lab.board() == board and messages() == shared
            assert lab.api("secretary", action="status")["version"] == grant["version"]
        with Terminal(lab).open() as tty:
            tty.project_view()
            tty.type("/private")
            tty.keys("Enter")
            tty.wait("Local only")
            tty.type("local-note")
            tty.keys("Enter")
            tty.wait("Save only on this machine")
            tty.keys("Y")
            tty.wait("Try")
            assert "local-note" not in str(messages())
            assert "local-note" in str(lab.api("secretary", action="messages", project="a"))
    print("Reviewed create, stale confirmation, evidence, execution impact, cancellation and local note OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="cards-") as home:
        exercise(Lab(Path(home)))
