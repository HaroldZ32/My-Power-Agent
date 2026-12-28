"""Real default composer, real Pi, synthetic model. No external model usage."""
import argparse
import contextlib
import json
import tempfile
from pathlib import Path

from harness_profiles import Model, pi_events
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


class Dialogue(Model):
    def do_POST(self):
        api = self.server
        api.posts += 1
        assert self.headers.get("Authorization") == "Bearer " + api.secret
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = data["messages"]
        assert "DO-NOT-SHARE" not in str(messages)
        replies = [m["content"] for m in messages if m["role"] == "tool"]
        name = next(t["function"]["name"] for t in data["tools"]
                    if t["function"]["name"].endswith("secretary_team"))
        api.calls += 1
        if api.calls > 6:
            assert "project_query" in str(messages) and not replies
            api.checked += 1
            result = pi_events(None, f"ANSWER-{api.checked:02}")
        elif not replies:
            assert "project_query" in str(messages)
            result = pi_events(dict(name=name, args={"view": "roster"}), "")
        elif len(replies) == 1:
            assert "Seat8211" in str(replies[0]) and "identity" not in str(replies[0])
            result = pi_events(dict(name=name, args={"view": "progress"}), "")
        else:
            assert "observed_ms" in str(replies[-1]) and "progress" in str(replies[-1])
            api.checked += 1
            if api.checked == 1:
                answer = "FIRST-FACT Seat8211"
            else:
                assert "FIRST-FACT" in str(messages)
                answer = json.dumps(dict(answer="TWO-PROPOSALS", suggestions=[
                    "添加两个成员", "交办 核实登录重试次数并补一条回归用例"]), ensure_ascii=False)
            result = pi_events(None, answer)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(result.encode())))
        self.end_headers()
        self.wfile.write(result.encode())


def exercise(lab):
    tty = Terminal(lab)
    with contextlib.ExitStack() as stack:
        api = lab.account(stack, "desk", "0", "pi")
        api.RequestHandlerClass = Dialogue
        api.calls = api.checked = 0
        stack.enter_context(lab.serve())
        lab.new_project("a")
        lab.spawn("8211")
        lab.write(action="join", agent="8211", harness="pi")
        lab.spawn("8212")
        lab.write(action="join", agent="8212", harness="pi")
        lab.write(action="leader", agent="8211")
        lab.profile("desk")
        lab.service("secretary", "desk")
        previous = lab.api("secretary", action="status")
        lab.api("secretary", action="access", project="a", version=previous["version"],
                instance=lab.board()["instance"], enabled=True)
        policy = lab.api("secretary", action="status")
        api.owner = policy["agent_id"]
        before = lab.board()
        lab.api("conversation", action="private", project="a", text="DO-NOT-SHARE",
                expected_instance=before["instance"], request_id=nonce())

        # Count completed inputs and decisions. Cursor moves and dismissing
        # a local notice do not send a new instruction.
        actions = 0

        def respond(*keys):
            nonlocal actions
            actions += 1
            tty.keys(*keys)

        def say(text):
            tty.type(text)
            respond("Enter")

        with tty.open("zh", 112, 36):
            tty.project_view()
            say("最近登录老出错，先看看谁在管")
            tty.wait("现任负责人", also=("Seat8211",))
            assert api.calls == 0
            say("这边最近轮到谁值班啦")
            tty.wait("仅本机处理")
            assert api.calls == 0
            tty.keys("Down", "Down", "Down")
            tty.wait("与秘书对话并查项目")
            tty.keys("Enter")
            tty.wait("项目共享历史", also=("pi", "/local"))
            assert api.calls == 0
            respond("Y")
            tty.wait("FIRST-FACT", timeout=45, also=("试试",))
            say("能给我两个处理思路嘛")
            tty.wait("TWO-PROPOSALS", timeout=45, also=("尚未执行",))
            assert (api.calls, api.checked) == (6, 2)
            assert lab.board() == before
            say("只办第二件")
            tty.wait("只保留所选草稿", also=("核实登录重试次数",))
            assert lab.board() == before
            tty.keys("Enter")
            tty.wait("新建目标", also=("核实登录重试次数",))
            respond("n")
            assert lab.board() == before
            tty.keys(*(["BSpace"] * 40))
            say("先不做")
            tty.wait("没有办理新操作")
            tty.keys("Enter")
            say("那给他加个测试")
            tty.wait("测试用例，还是加一名测试人员", also=("自填答案",))
            respond("1", "Enter")
            tty.wait("给出运行方法", also=("Y 确认",))
            respond("n")
            assert lab.board() == before
            say("加一个测试")
            tty.wait("测试用例，还是加一名测试人员")
            tty.keys("e")
            tty.paste("验证密码输入长度限制")
            respond("Enter")
            tty.wait("验证密码输入长度限制", also=("Y 确认",))
            respond("n")
            assert lab.board() == before
            for turn in range(3, 23):
                say(f"那再聊聊第 {turn} 种情况好吗")
                tty.wait(f"ANSWER-{turn:02}", timeout=35, also=("试试",))
                assert api.checked == turn and api.calls == turn + 4
            say("关闭会话授权")
            tty.wait("已关闭会话授权")
            tty.keys("Enter")
            say("能再解释一遍刚才的原因嘛")
            tty.wait("仅本机处理")
            assert api.calls == api.posts == 26
        assert lab.board() == before and lab.api("secretary", action="status") == policy
        assert not lab.work(action="run.history")["items"]
        print("V07 Pi dialogue, 22 turns, four tool reads, scoped choices and revocation, zero writes")
        print("AUTONOMY " + json.dumps(dict(user_actions=actions, model_requests=api.posts, dispatches=0, approvals=0, roots=0, runs=0)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V07"], default="V07")
    parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="c2-") as folder:
        exercise(Lab(Path(folder)))
