"""Read a prior, scoped tool result after revocation without another model call."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile

from hiring_chat import files
from personal_pointer import click
from personal_tools import setup, say, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


def model(api, messages, names):
    if "observed_ms" in str(messages) and "verified" in str(messages):
        assert "Seat8746" in str(messages)
        return "EVIDENCE-CHECKED"
    return "chat_lookup", dict(view="people")


def exercise(lab):
    with ExitStack() as stack:
        api = setup(lab, stack, model)
        lab.spawn("8746")
        with Terminal(lab).open("zh", 130, 47) as tty:
            say(tty, "请核实人员名单")
            tty.wait("读取许可", also=("允许一次",), timeout=35)
            tty.keys("1", "Enter")
            tty.wait("EVIDENCE-CHECKED", absent=("正在回复", "读取许可"), timeout=35)
            say(tty, "/revoke")
            tty.wait("已撤权")
            before = turns(lab)
            click(tty, "回执")
            tty.wait("回执记录", also=("人员姓名、职位与可调入情况", "请核实人员名单"))
            click(tty, "chat_lookup", last=True)
            tty.wait("只读回执", also=("Seat8746", "已保存结果", "当时决定", "允许一次", "输入版本"))
            click(tty, "Esc", last=True)
            tty.wait("EVIDENCE-CHECKED", absent=("只读回执",))
            assert turns(lab) == before and api.posts == 2
            say(tty, "请再次核实")
            tty.wait("读取许可", timeout=35)
            tty.keys("n")
            tty.wait("已拒绝", absent=("读取许可",))
            say(tty, "/receipts")
            tty.wait("回执记录", also=("请再次核实", "chat_lookup"))
            tty.keys("Enter")
            tty.wait("只读回执", also=("已拒绝", "当时决定"), absent=("Seat8746",))
            assert not turns(lab)["pending"] and api.posts == 3
            tty.keys("Escape")
            tty.wait("EVIDENCE-CHECKED", absent=("只读回执",))
        # New facts and disabled chat must not trigger or replace the saved read.
        lab.spawn("8747")
        api.process.terminate()
        api.process.wait(10)
        lab.env["MPA_PERSONAL_CHAT"] = "off"
        with lab.serve(), Terminal(lab).open("en", 42, 16) as tty:
            tty.keys("C-k")
            tty.type("receipts")
            tty.wait("Read-only receipts")
            tty.keys("Enter")
            tty.wait("Receipts ", also=("chat_lookup",))
            tty.type("请核实人员名单")
            tty.keys("Enter")
            tty.wait("Read-only receipt")
            seen = ""
            for _ in range(15):
                seen += tty.run("capture-pane", "-p")
                tty.keys("Down")
            seen += tty.run("capture-pane", "-p")
            assert "Seat8746" in seen and "Seat8747" not in seen, seen[-2000:]
            assert api.posts == 3
        print("V4/V8 read authorized receipt after revoke and restart, denied receipt withheld data, no new posts", api.posts)


def text_only(lab):
    """V9. Even a plausible reply cannot stand in for a service-issued decision."""
    examples = (
        "先别办，停在这里。",
        "同事说「现在就招两个人」，我只是在转述。",
        "如果下个月补一个人，排期可能怎样变化？",
    )

    def reply(api, messages, names):
        assert examples[api.posts] in str(messages)
        assert any(name.endswith("chat_staffing") for name in names)
        # The response is inert text even though a planning tool is available.
        return json.dumps(dict(receipt=f"TEXT-ONLY-{api.posts}", tool="chat_staffing",
                               action="approve", state="done", count=2))

    with ExitStack() as stack:
        api = setup(lab, stack, reply)
        lab.new_project("login")
        before, credentials = lab.board("login"), files(lab)
        with Terminal(lab).open("zh", 120, 32) as tty:
            for i, raw in enumerate(examples):
                say(tty, raw)
                tty.wait(f"TEXT-ONLY-{i}", timeout=35, absent=("方案核对", "正在回复", "仅批准本版"))
                thread = turns(lab)
                message = thread["items"][-1]
                assert message["text"] == raw and not thread["pending"]
                assert not message.get("calls") and not message.get("business")
                assert files(lab) == credentials and lab.board("login") == before
            click(tty, "回执")
            tty.wait("本会话暂无工具调用和决定", absent=("只读回执", "回执记录"))
            assert api.posts == len(examples)
        print("V9 wait, quote and conditional, model text created no receipt or side effect", api.posts)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="receipt-text-") as home:
        text_only(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="private-evidence-") as home:
        exercise(Lab(Path(home)))
