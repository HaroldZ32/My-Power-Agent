"""V3 pointer-only navigation and decisions with a real Pi and loopback data."""
import contextlib
from pathlib import Path
import tempfile
import unicodedata

from personal_tools import model_input, setup, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


def locate(tty, needle, *, last=False):
    lines = tty.wait(needle).splitlines()
    pos = [i for i, line in enumerate(lines) if needle in line][-1 if last else 0]
    before = lines[pos].split(needle, 1)[0]
    width = sum(2 if unicodedata.east_asian_width(c) in "WF" else 1
                for c in before if not unicodedata.combining(c))
    return width + 1, pos + 1


def mouse(tty, xy, *, button=0, events="Mm"):
    x, y = xy
    raw = "".join(f"\033[<{button};{x};{y}{event}" for event in events)
    tty.run("send-keys", "-H", *(f"{b:02x}" for b in raw.encode()))


def click(tty, needle, *, last=False):
    mouse(tty, locate(tty, needle, last=last))


def responder(api, messages, names):
    if api.case == "ask":
        if "answered" in str(messages):
            assert "Mocha" in str(messages)
            return "PICKED-MOCHA"
        return "chat_question", dict(question="TEA-COFFEE", choices=["Tea", "Mocha"])
    if api.case == "permission":
        if (model_input(messages).get("continuation") or {}).get("observed_ms"):
            return "PROGRESS-RECEIVED"
        return "chat_lookup", dict(view="progress", project="lilac")
    assert "甲乙丙" in str(messages)
    return "HISTORY-ORIGINAL"


def exercise(lab):
    with contextlib.ExitStack() as stack:
        api = setup(lab, stack, responder)
        lab.spawn("8746")
        lab.new_project("lilac")
        with Terminal(lab).open("zh", 111, 32) as tty:
            api.case = "start"
            tty.paste("甲丙")
            click(tty, "丙")
            tty.type("乙")
            tty.wait("甲乙丙")
            click(tty, "发送")
            tty.wait("HISTORY-ORIGINAL", timeout=35, absent=("正在回复",))
            click(tty, "切换")
            click(tty, "Seat8746")
            tty.wait("个人对话", absent=("HISTORY-ORIGINAL", "联系人 "))
            click(tty, "切换")
            tty.wait("联系人 ")
            click(tty, "秘书", last=True)
            tty.wait("HISTORY-ORIGINAL", absent=("联系人 ",))
            api.case = "ask"
            tty.paste("请让我选一项")
            click(tty, "发送")
            tty.wait("TEA-COFFEE", timeout=35)
            # Neither pasted keys nor a press outside the foremost popup act.
            tty.paste("2\nY\n")
            click(tty, "清屏")
            click(tty, "确定", last=True)
            assert turns(lab)["pending"][0]["state"] == "pending"
            click(tty, "稍后", last=True)
            tty.wait("已暂缓")
            click(tty, "清屏")
            tty.wait("仅收起本会话", absent=("HISTORY-ORIGINAL",))
            click(tty, "待办")
            tty.wait("TEA-COFFEE", also=("Mocha",))
            click(tty, "Mocha")
            tty.wait("✓ Mocha")
            down = locate(tty, "确定", last=True)
            mouse(tty, down, events="M")
            tty.run("resize-window", "-x", "36", "-y", "14")
            tty.wait("确定", also=("Mocha",), absent=("Enter 确定",))
            mouse(tty, locate(tty, "确定", last=True), events="m")
            assert turns(lab)["pending"]
            tty.wait("✓ Mocha")
            click(tty, "确定", last=True)
            tty.wait("PICKED-MOCHA", timeout=35, absent=("正在回复", "HISTORY-ORIGINAL"))
            api.case = "permission"
            tty.paste("小组几人")
            click(tty, "发送")
            tty.wait("读取许可", also=("允许一次",), timeout=35)
            mouse(tty, locate(tty, "lilac"), button=65, events="M")
            click(tty, "允许一次")
            click(tty, "确定", last=True)
            tty.wait("PROGRESS-RECEIVED", timeout=35, absent=("正在回复",))
            assert not turns(lab)["pending"]
            tty.run("resize-window", "-x", "111", "-y", "32")
            tty.wait("秘书对话")
            click(tty, "历史")
            tty.wait("HISTORY-ORIGINAL", also=("PICKED-MOCHA", "PROGRESS-RECEIVED"))
            click(tty, "工作看板")
            tty.wait("全部工程")
            click(tty, "人员")
            tty.wait("Seat8746")
            click(tty, "配置")
            tty.wait("配置项")
            click(tty, "秘书对话")
            tty.wait("PROGRESS-RECEIVED")
            click(tty, "F8 复制")
            tty.wait("F8 恢复鼠标")
            tty.keys("F8")
            tty.wait("已启用鼠标")
            print("V3 Chinese cursor, recipient, defer, clear, pending, resize, answer, permission, "
                  "history, tabs by mouse. F8 copy and resume.", api.posts, "loopback requests")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-pointer-") as root:
        exercise(Lab(Path(root), review_reads=True))
