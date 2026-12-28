"""Read a prior, scoped tool result after revocation without another model call."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile

from hiring_chat import files
from personal_pointer import click
from personal_tools import model_input, setup, say, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


def model(api, messages, names):
    tools_wire = "\n".join(str(m["content"]) for m in messages if m["role"] == "tool")
    cont_wire = json.dumps(model_input(messages).get("continuation") or {}, ensure_ascii=False)
    if api.case == "direct":
        if "observed_ms" in tools_wire and "verified" in tools_wire:
            assert "Seat8746" in tools_wire
            return "DIRECTORY-DIRECT"
        return "chat_lookup", dict(view="people")
    if "observed_ms" in cont_wire and "verified" in cont_wire:
        assert "RECEIPT-TASK-8746" in cont_wire
        return "EVIDENCE-CHECKED"
    return "chat_lookup", dict(view="progress", project="alpha")


def exercise(lab):
    with ExitStack() as stack:
        api = setup(lab, stack, model)
        lab.spawn("8746")
        lab.new_project("alpha")
        lab.write("alpha", action="join", agent="8746", harness="pi")
        lab.write("alpha", action="leader", agent="8746")
        lab.write("alpha", action="create", outcome="RECEIPT-TASK-8746", scope="s", acceptance="a")
        with Terminal(lab).open("zh", 130, 47) as tty:
            # Direct secretary directory lookup needs zero permission popups and still stores an inspectable receipt.
            api.case = "direct"
            say(tty, "请核实人员名单")
            tty.wait("DIRECTORY-DIRECT", absent=("正在回复", "读取许可"), timeout=35)
            click(tty, "回执")
            tty.wait("回执记录", also=("人员姓名、职位与可调入情况", "请核实人员名单"))
            click(tty, "chat_lookup", last=True)
            tty.wait("只读回执", also=("Seat8746", "已保存结果", "输入版本"))
            click(tty, "Esc", last=True)
            tty.wait("DIRECTORY-DIRECT", absent=("只读回执",))
            direct_posts = api.posts
            # Restricted project-content lookup still prompts, records allow-once/deny receipts, and enforces revoke.
            api.case = "progress"
            say(tty, "请核实项目进度")
            tty.wait("读取许可", also=("允许一次", "alpha"), timeout=35)
            tty.keys("1", "Enter")
            tty.wait("EVIDENCE-CHECKED", absent=("正在回复", "读取许可"), timeout=35)
            say(tty, "/revoke")
            tty.wait("已撤权")
            before = turns(lab)
            turn = before["items"][-1]
            lookup = dict(action="personal.evidence", to=turn["to"], request_id=turn["request_id"],
                          call_id=turn["calls"][-1]["call_id"])
            saved = lab.api("secretary", **lookup)
            assert "RECEIPT-TASK-8746" in str(saved["result"])
            click(tty, "回执")
            tty.wait("回执记录", also=("项目进度和工单摘要", "请核实项目进度"))
            click(tty, "请核实项目进度", last=True)
            tty.wait("只读回执", also=("RECEIPT-TASK-8746", "已保存结果", "当时决定", "允许一次", "输入版本"))
            click(tty, "Esc", last=True)
            tty.wait("EVIDENCE-CHECKED", absent=("只读回执",))
            assert turns(lab) == before and api.posts == direct_posts + 2
            say(tty, "请再次核实进度")
            tty.wait("读取许可", timeout=35)
            tty.keys("n")
            tty.wait("已拒绝", absent=("读取许可",))
            say(tty, "/receipts")
            tty.wait("回执记录", also=("请再次核实进度", "chat_lookup"))
            tty.keys("Enter")
            tty.wait("只读回执", also=("已拒绝", "当时决定"), absent=("RECEIPT-TASK-8746",))
            assert not turns(lab)["pending"] and api.posts == direct_posts + 3
            tty.keys("Escape")
            tty.wait("EVIDENCE-CHECKED", absent=("只读回执",))
        # New facts and disabled chat must not trigger or replace the saved read.
        lab.write("alpha", action="create", outcome="RECEIPT-TASK-8747", scope="s", acceptance="a")
        api.process.terminate()
        api.process.wait(10)
        lab.env["MPA_PERSONAL_CHAT"] = "off"
        with lab.serve(), Terminal(lab).open("en", 42, 16) as tty:
            tty.keys("C-k")
            tty.type("receipts")
            tty.wait("Read-only receipts")
            tty.keys("Enter")
            tty.wait("Receipts ", also=("chat_lookup",))
            tty.type("请核实项目进度")
            tty.keys("Enter")
            frame = tty.wait("Read-only receipt", also=("↑↓ Read",))
            # tmux can accept several keystrokes between redraws. Wait
            # for each scroll so a narrow viewport cannot skip the title.
            for _ in range(25):
                assert "RECEIPT-TASK-8747" not in frame
                if "RECEIPT-TASK-8746" in frame:
                    break
                tty.keys("Down")
                frame = lab.until(lambda: tty.run("capture-pane", "-p"),
                                  lambda view: view != frame and "↑↓ Read" in view, timeout=4)
            assert "RECEIPT-TASK-8746" in frame and "RECEIPT-TASK-8747" not in frame, frame
            assert lab.api("secretary", **lookup) == saved
            assert api.posts == direct_posts + 3
        print("V4/V8 direct directory receipt, restricted read after revoke/restart, denied receipt withheld data", api.posts)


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
        exercise(Lab(Path(home), review_reads=True))
