"""V1. Real terminal, Pi and disposable loopback model. No live credentials."""
import argparse
import contextlib
import json
from pathlib import Path
import tempfile
import threading

from harness_profiles import Model, pi_events
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


class Greeting(Model):
    def do_POST(self):
        api = self.server
        assert self.headers.get("Authorization") == "Bearer " + api.secret
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = str(data["messages"])
        assert "NEVER-FORWARD" not in messages and "Seat8561" not in messages
        api.posts += 1
        if api.posts == 1:
            assert "你好，秘书" in messages
            answer = "GREET-751"
        else:
            assert "GREET-751" in messages and "你好，秘书" in messages and "刚才说了什么" in messages
            answer = "RECALL-751"
        reply = pi_events(None, answer).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)


def exercise(lab, projects, baseline):
    tty = Terminal(lab)
    with contextlib.ExitStack() as stack:
        api = lab.account(stack, "desk", "0", "pi")
        api.RequestHandlerClass = Greeting
        stack.enter_context(lab.serve())
        lab.spawn("8561")
        lab.profile("desk")
        lab.service("secretary", "desk")
        lab.api("secretary", action="track", request_id=nonce(), text="NEVER-FORWARD-MATTER")
        for project in projects:
            lab.new_project(project)
            lab.api("conversation", action="chat", project=project, request_id=nonce(),
                    text="NEVER-FORWARD-SHARED", use_host=False)
        def shared():
            return [lab.api("conversation", action="messages", project=project)["messages"]
                    for project in projects]
        before = shared()
        with tty.open("zh", 112, 30):
            tty.type("你好，秘书")
            tty.keys("Enter")
            if baseline:
                label = ["添加项目", "仅本机处理", "选择操作"][len(projects)]
                tty.wait(label, timeout=4)
                assert api.posts == 0
                print("0.5.0", len(projects), "projects, blocked by", label)
                return
            tty.wait("GREET-751", timeout=45, also=("秘书", "一对一"))
            if projects:
                tty.wait("GREET-751", absent=("正在回复", "排队中"))
                tty.keys("C-l")
                tty.wait("仅收起本会话", absent=("GREET-751",))
                tty.keys("C-r")
                tty.wait("已刷新", absent=("GREET-751",))
            tty.type("刚才说了什么")
            tty.keys("Enter")
            tty.wait("RECALL-751", timeout=45, absent=("正在回复", "排队中"))
            tty.type("/history")
            tty.keys("Enter")
            tty.wait("已恢复会话历史", also=("GREET-751", "RECALL-751"))
            assert api.posts == 2 and shared() == before
            print("V1", len(projects), "projects, 2 Enter, 2 model calls, no extra choices or sharing")


def missing_model(lab):
    tty = Terminal(lab)
    with lab.serve() as daemon:
        with tty.open("zh", 86, 24):
            tty.type("这条消息留在本地")
            tty.keys("Enter")
            tty.wait("原稿已保留", also=("选择秘书模型", "这条消息留在本地"))
            assert not lab.api("secretary", action="personal.list")["items"]
            assert not lab.api("conversation", action="messages")["messages"]
            daemon.terminate()
            daemon.wait(10)
            tty.wait("Ctrl+R 重连")
            tty.keys("Enter")
            tty.wait("已离线", also=("这条消息留在本地",))
            print("V1 no model and disconnected, local draft intact, no posts")


def interrupt(lab):
    from secretary_composer import Incremental
    tty = Terminal(lab)
    with contextlib.ExitStack() as stack:
        api = lab.account(stack, "private", "0", "pi")
        api.RequestHandlerClass = Incremental
        api.release = threading.Event()
        stack.callback(api.release.set)
        stack.enter_context(lab.serve())
        lab.profile("private")
        lab.service("secretary", "private")
        api.owner = lab.api("secretary", action="status")["agent_id"]
        def history():
            return lab.api("secretary", action="personal.list")
        with tty.open("zh", 92, 28):
            tty.type("请慢慢解释")
            tty.keys("Enter")
            tty.wait("streamed-fragment", timeout=45)
            tty.type("保留草稿")
            tty.keys("Escape")
            tty.wait("已停止", also=("已中断", "保留草稿"), absent=("streamed-fragment",))
            api.release.set()
            turns = history()["items"]
            assert len(turns) == 1 and turns[0]["status"] == "interrupted"
            assert turns[0]["reason"] == "service_interrupted"
            assert "streamed-fragment" not in str(turns)
            assert not lab.api("conversation", action="messages")["messages"]
            print("V1 private Pi whoami, transient delta, Esc interrupt, draft intact")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--baseline", action="store_true")
    mode.add_argument("--offline", action="store_true", help="smoke-test the default home without a host")
    args = parser.parse_args()
    if args.offline:
        with tempfile.TemporaryDirectory(prefix="v1-") as directory:
            missing_model(Lab(Path(directory)))
        raise SystemExit(0)
    if not args.baseline:
        for case in (missing_model, interrupt):
            with tempfile.TemporaryDirectory(prefix="v1-") as directory:
                case(Lab(Path(directory)))
    for n in range(3):
        with tempfile.TemporaryDirectory(prefix="v1-") as directory:
            exercise(Lab(Path(directory)), "ab"[:n], args.baseline)
