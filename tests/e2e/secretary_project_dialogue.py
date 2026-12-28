"""C1. Real terminal, read-only local projections and a real Pi on loopback."""
import contextlib
import json
import tempfile
from pathlib import Path

from harness_profiles import Model, pi_events
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


class TeamQuery(Model):
    def do_POST(self):
        api = self.server
        assert self.headers.get("Authorization") == "Bearer " + api.secret
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        replies = [r for r in data["messages"] if r["role"] == "tool"]
        api.calls += 1
        assert "Seat8199" not in str(data)
        if not replies:
            assert "Seat8101" not in str(data["messages"])
            name = next(t["function"]["name"] for t in data["tools"]
                        if t["function"]["name"].endswith("secretary_team"))
            reply = pi_events(dict(name=name, args={"view": "roster"}), "")
        else:
            body = str(replies[-1]["content"])
            assert all("Seat" + x in body for x in ["8101", "8102", "8103"]), body[:400]
            assert "Seat8104" not in body and "identity" not in body and "model" not in body
            api.checked += 1
            reply = pi_events(None, "three-current-appointments")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(reply.encode())))
        self.end_headers()
        self.wfile.write(reply.encode())


def run(lab):
    tty = Terminal(lab)
    with contextlib.ExitStack() as stack:
        api = lab.account(stack, "secretary", "0", "pi")
        api.RequestHandlerClass = TeamQuery
        api.calls = 0
        stack.enter_context(lab.serve())
        lab.new_project("a")
        for agent in ["8101", "8102", "8103", "8104"]:
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi")
        lab.write(action="leader", agent="8101")
        lab.write(action="leave", agent="8104")
        api.owner = lab.api("secretary", action="status")["agent_id"]

        def question(raw, *expected):
            tty.type(raw)
            tty.keys("Enter")
            screen = tty.wait(expected[0], also=expected[1:])
            assert "Seat8104" not in screen and "Seat8199" not in screen
            print(raw, *expected, flush=True)

        def assert_readonly(before, policy):
            assert lab.board() == before
            assert lab.api("secretary", action="status") == policy
            assert not lab.api("conversation", action="messages", project="a")["messages"]
            assert not lab.work(action="run.history")["items"]
            assert api.calls == 0

        # No model configured.
        before = lab.board()
        policy = lab.api("secretary", action="status")
        with tty.open("zh", 104, 31):
            tty.project_view()
            question("这个工程一共有几个人", "3 人，含 1 位负责人")
            question("分别是谁", "Seat8101", "Seat8102", "Seat8103")
            question("不算带队的呢", "2 人，不含负责人")
            question("先别动他们", "未变更")
        assert_readonly(before, policy)
        lab.profile("secretary")
        lab.service("secretary", "secretary")
        lab.new_project("b")
        lab.spawn("8199")
        lab.write("b", action="join", agent="8199", harness="pi")
        lab.write("b", action="leader", agent="8199")
        before = lab.board()
        policy = lab.api("secretary", action="status")
        with tty.open("zh", 104, 31):
            tty.project_view()
            tty.wait("试试")
            question("咱项目里有几个人？", "3 人，含 1 位负责人")
            question("谁有空？", "Seat8101", "Seat8102", "Seat8103", "未结")
            assert_readonly(before, policy)
            tty.type("/ask")
            tty.keys("Enter")
            tty.wait("发送给模型")
            tty.type("摊开花名册报一下今天的阵容")
            tty.keys("Enter")
            tty.wait("发送共享上下文和问题")
            tty.keys("Y")
            tty.wait("three-current-appointments", timeout=45, also=("试试",))
            assert api.checked == 1 and api.calls == 2
            print("Pi chose secretary_team on loopback and read only the current project.")
            lab.write(action="leader", agent="8102")
            lab.write(action="leave", agent="8101")
            question("这个工程一共有几个人", "2 人，含 1 位负责人")
            question("分别是谁", "Seat8102", "Seat8103")
            screen = tty.wait("Seat8102")
            assert "Seat8101" not in screen and api.calls == 2
            assert not lab.board()["orders"] and not lab.board()["active_runs"]
        device = lab.pair("read-only")
        lab.request("secretary", dict(action="work.answer", topic="team_count", project="a",
                                      instance=before["instance"]), token=device, code=401)
        lab.request("conversation", dict(action="chat", project="a", expected_instance=before["instance"],
                    expected_policy_version=policy["version"], team_read=True, use_host=True, text="roster",
                    request_id=nonce()), token=device, code=400)
        assert api.calls == 2


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="c1-") as tmp:
        run(Lab(Path(tmp)))
