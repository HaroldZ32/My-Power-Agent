"""V1/V8. Turn limits apply to the person, including paid continuations."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from personal_tools import say, setup, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


def model(api, messages, _names):
    assert "NOT-SENT" not in str(messages)
    if api.posts == 0:
        return "chat_lookup", {"view": "progress", "project": "alpha"}
    if api.posts == 1:
        assert "verified" in str(messages) and "observed_ms" in str(messages)
        return "PROGRESS-RECEIPT"
    if "verified" in str(messages) and "org_summary" in str(messages):
        return "DIRECTORY-DIRECT"
    return "chat_lookup", {"view": "people"}


def limit(tty):
    say(tty, "/budget")
    tty.wait("接下来最多 1 轮", also=("暂停新轮次",))
    tty.keys("Enter")
    tty.wait("替换此人的上限", also=("可能计费", "秘书"))
    tty.keys("Y")
    tty.wait("对话上限已保存", also=("剩余轮次 1",))


def exercise(lab):
    with ExitStack() as stack:
        api = setup(lab, stack, model)
        lab.new_project("alpha")
        with Terminal(lab).open("zh", 124, 38) as tty:
            limit(tty)
            say(tty, "请核对项目进度")
            tty.wait("读取许可", also=("允许一次", "alpha"), timeout=30)
            waiting, = turns(lab)["pending"]
            tty.keys("1", "Enter")
            tty.wait("对话轮次已用完", also=("/budget",))
            tty.keys("Escape")
            tty.wait("待处理请求", absent=("对话轮次已用完", "允许一次"))
            pending, = turns(lab)["pending"]
            assert waiting["id"] == pending["id"] and not pending.get("decision")
            assert turns(lab)["budget"]["started"] == api.posts == 1
            limit(tty)
            tty.keys("C-o")
            tty.wait("读取许可", also=("允许一次",))
            tty.keys("1", "Enter")
            tty.wait("PROGRESS-RECEIPT", also=("剩余轮次 0",), absent=("正在回复",), timeout=30)
            item, = turns(lab)["items"]
            assert api.posts == 2 and item["starts"] == 2
        api.process.terminate()
        api.process.wait(15)
        stack.enter_context(lab.serve())
        with Terminal(lab).open("zh", 124, 38) as tty:
            tty.wait("剩余轮次 0")
            say(tty, "NOT-SENT")
            tty.wait("对话轮次已用完", also=("原稿已保留", "NOT-SENT"))
            assert len(turns(lab)["items"]) == 1 and api.posts == 2
            tty.keys("C-k")
            tty.type("budget")
            tty.keys("Enter")
            tty.wait("接下来最多 1 轮")
            tty.type("移除")
            tty.wait("移除累计轮次上限", absent=("接下来最多 1 轮",))
            tty.keys("Enter")
            tty.wait("替换此人的上限", also=("移除累计轮次上限",))
            tty.keys("Y")
            tty.wait("对话上限已保存", also=("NOT-SENT",), absent=("剩余轮次 0",))
            assert turns(lab)["budget"]["turns"] is None and api.posts == 2
            # Direct secretary directory lookup executes with zero permission popups and 1 host start.
            tty.keys(*(["BSpace"] * len("NOT-SENT")))
            say(tty, "请核对人员目录")
            tty.wait("DIRECTORY-DIRECT", absent=("正在回复", "读取许可"), timeout=30)
            assert not turns(lab)["pending"]
            assert turns(lab)["items"][-1]["starts"] == 1
        print("V1/V8 restricted read held at limit, one funded continuation, direct directory zero prompt", api.posts)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="turn-limit-") as home:
        exercise(Lab(Path(home), review_reads=True))
