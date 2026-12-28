"""J3. Real Pi on loopback, disposable authenticated peers and two terminals."""
from contextlib import ExitStack
import json
from pathlib import Path
import socket
import tempfile
import time

from briefing_presence import quit_client
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def direct(lab, sender, recipient, body):
    address = lab.api("contacts", id=recipient)["contacts"][0]["address"]
    credentials = lab.home / "state" / "credentials" / ("agent-" + sender + ".json")
    req = dict(json.loads(credentials.read_text()), op="direct",
               request=dict(action="send", to=[address], request_id=nonce(), text=body))
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(5)
        conn.connect(str(lab.home / "state" / "channel.sock"))
        conn.sendall((json.dumps(req) + "\n").encode())
        with conn.makefile() as stream:
            answer = json.loads(stream.readline())
            assert answer["ok"], answer.get("error")
            return answer["message_id"]


def run(lab, stack):
    lead = lab.account(stack, "lead", "8393", "pi")
    dev = lab.account(stack, "dev", "8394", "pi")
    first = Terminal(lab)
    second = Terminal(lab)
    second.args[2] = str(lab.home / "second.sock")
    blocked = []

    def respond(api, req, _me):
        assert "private-marker" not in str(req)
        if api is dev:
            if not blocked:
                blocked.append(True)
                return dict(action="wait", note="Which sample?")
            tools = [m for m in req["messages"] if m.get("role") == "tool"]
            if len(tools) == 1:
                return dict(tool="bash", args=dict(command="python3 -B check.py"))
            assert "sample verified" in str(tools[-1])
            return dict(action="submit", evidence="sample verified")
        children = [o for o in lab.board()["orders"] if o.get("parent")]
        if not children:
            return dict(action="wait", note="Delegate", actions=[
                dict(action="create", owner=dev.owner, scope="check", outcome="Check sample",
                     acceptance="Run check.py", write_paths=["reports/sample.txt"])])
        child, = children
        if child["state"] == "WAITING":
            return dict(action="wait", note="Recheck", actions=[
                dict(action="answer", id=child["id"], note="Use the built-in sample")])
        assert child["state"] == "SUBMITTED"
        return dict(action="submit", evidence="Sample accepted by leader", actions=[
            dict(action="accept", id=child["id"], note="Sample result confirmed")])

    lead.workflow = dev.workflow = respond
    with lab.serve():
        lab.new_project("a", {"check.py": "assert 60 * 10 == 600\nprint('sample verified')\n"})
        for api, name in [(lead, "lead"), (dev, "dev")]:
            lab.profile(name)
            lab.spawn(api.owner)
            lab.write(action="join", agent=api.owner, harness="pi", profile_id=name, revision=1)
        lab.spawn("8395")
        lab.write(action="join", agent="8395", harness="pi")
        lab.write(action="leader", agent=lead.owner)
        lab.api("secretary", action="access", project="a", enabled=True,
                instance=lab.board()["instance"], version=lab.api("secretary", action="status")["version"])
        with first.open("zh", 110, 33):
            first.project_view()
            first.type("开启上线简报")
            first.keys("Enter")
            first.wait("保留 30 天")
            first.keys("n")
            first.wait("本机工作台", absent=("保留 30 天",))
            assert not lab.api("secretary", action="briefing.settings", project="a")["enabled"]
            first.type("开启上线简报")
            first.keys("Enter")
            first.wait("保留 30 天")
            first.keys("y")
            first.wait("上线简报已开启")
            quit_client(first)

        departed = time.monotonic()
        direct(lab, dev.owner, "8395", "private-marker-peer")
        direct(lab, "8395", dev.owner, "private-marker-answer")
        direct(lab, "8395", "0", "private-marker-owner")
        lab.write(action="create", outcome="Verify interval", scope="sample", acceptance="Run check.py",
                  write_paths=["reports/sample.txt"])
        lab.write(action="automatic", on=True)
        b = lab.until(lab.board, lambda b: b["orders"][0]["state"] == "SUBMITTED" and not b["active_runs"])
        assert b["orders"][1]["state"] == "ACCEPTED" and blocked
        assert b["orders"][1]["questions"][-1]["answer"] == "Use the built-in sample"
        lab.write(action="automatic", on=False)
        time.sleep(max(0, 13 - (time.monotonic() - departed)))
        print("One child question resolved, work submitted; restarting", flush=True)

    with lab.serve(), first.open("zh", 116, 37), second.open("zh", 116, 37):
        before = lab.board()
        latest = lambda: lab.api("secretary", action="briefing.get")
        b = lab.until(latest, lambda v: v.get("delivered_ms"), timeout=8)
        assert b["read_ms"] is None and "private-marker" not in str(b)
        assert sorted(item["category"] for item in b["items"]) == ["complete", "decision", "unread"]
        # Check both unread badges before either terminal marks the shared
        # briefing read. A draft edit forces a redraw alongside the F6 alert.
        for tty in (first, second):
            tty.wait("查看上线简报", also=["待你验收"])
            tty.type("probe")
            tty.wait("probe", also=["查看上线简报", "待你验收"])
            tty.keys(*(["BSpace"] * 5))
        assert latest()["read_ms"] is None
        for tty in (first, second):
            tty.project_view()
            tty.type("我不在的时候发生了什么")
            tty.keys("Enter")
            frame = tty.wait(b["id"], also=["等你决定", "已完成", "Verify interval", "Check sample"])
            tty.keys("PageDown", "PageDown", "PageDown")
            frame += tty.wait("未读提醒")
            assert "private-marker" not in frame and "Which sample?" not in frame
            tty.keys("Escape")
        assert latest()["read_ms"] and before == lab.board()
        first.type("简报第1条")
        first.keys("Enter")
        first.wait("本机追问", also=["Verify interval"])
        for _ in range(2):
            first.type("盯一下")
            first.keys("Enter")
            first.wait("沿用已有跟踪", also=["Verify interval"])
            first.keys("y")
            first.wait("已纳入项目跟踪", absent=("沿用已有跟踪",))
        assert len(lab.api("secretary", action="matters", project="a")["matters"]) == 1
        assert before == lab.board()
        first.keys("Escape")
        first.wait("本机工作台", also=["/help"])
        first.type("办理第1条")
        first.keys("Enter")
        first.wait("Verify interval", also=["选择操作"])
        assert lab.board() == before
        first.keys("Enter")
        first.wait("验收通过", also=["退回修改"])
        first.keys("Enter")
        first.wait("验收意见")
        first.type("核对样例通过")
        first.keys("Enter")
        first.wait("确认验收本次交付")
        assert lab.board() == before
        first.keys("y")
        lab.until(lab.board, lambda v: v["orders"][0]["state"] == "ACCEPTED", timeout=8)
        updated = latest()
        assert b["id"] == updated["id"] and not any(x["category"] == "decision" for x in updated["items"])
        assert lab.api("direct", action="inbox")["pending"] == 1
        assert lead.checked and dev.checked
        print("One briefing. Sent, read, followed up, decided. Peer and user messages private. Calls",
              lead.checked, dev.checked)


if __name__ == "__main__":
    with ExitStack() as stack:
        run(Lab(Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="briefing-")))), stack)
