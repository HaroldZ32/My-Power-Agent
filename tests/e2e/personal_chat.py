"""V2–V3. A delayed real Pi host, independent drafts and explicit chat receipts."""
import contextlib
from pathlib import Path
import tempfile
import threading

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def rename(lab, agent, name):
    review = lab.api("people", action="preview_rename", id=agent, display_name=name)
    lab.api("people", request_id=nonce(), **review["apply"])


def pick(tty, key, caption):
    tty.keys("C-d")
    tty.wait("联系人")
    tty.type(key)
    tty.keys("Enter")
    return tty.wait(caption, absent=("联系人 ",))


def exercise(lab):
    with contextlib.ExitStack() as stack:
        ready, release = threading.Event(), threading.Event()
        account = lab.account(stack, "local", "8541", "pi")
        calls = []

        def slow(api, req, me):
            assert "personal" in str(me)
            messages = str(req["messages"])
            assert all(word not in messages for word in ("OTHER-DRAFT", "OLD-MAIL", "SECRETARY-DRAFT"))
            calls.append(messages)
            if len(calls) == 1:
                assert "ONE-8541" in messages
                ready.set()
                assert release.wait(25)
                return "LATE-8541"
            assert "LATE-8541" in messages and "REPEAT-8541" in messages
            return "FOLLOWED-8541"

        account.workflow = slow
        stack.enter_context(lab.serve())
        lab.profile("local")
        for agent in ("8541", "8542"):
            lab.spawn(agent)
            rename(lab, agent, "Alex")
        old = lab.api("contacts", id="8541")["contacts"][0]["address"]
        lab.api("direct", action="send", request_id=nonce(), to=[old], text="OLD-MAIL")
        with Terminal(lab).open("zh", 115, 32) as tty:
            tty.type("SECRETARY-DRAFT")
            tty.keys("C-d")
            menu = tty.wait("Alex #8541", also=("Alex #8542", "联系人", "秘书"))
            assert menu.count("本人 · Alex") == 2
            tty.type("8541")
            tty.keys("Enter")
            tty.wait("本人 · Alex #8541", absent=("SECRETARY-DRAFT", "OLD-MAIL"))
            tty.type("ONE-8541")
            tty.keys("Enter")
            tty.wait("local · pi")
            tty.keys("Enter")
            tty.wait("仅对新消息生效", also=("任职",))
            assert account.posts == 0
            tty.keys("y")
            tty.wait("已保存对话模型", also=("ONE-8541",))
            tty.keys("Enter")
            tty.wait("正在回复", timeout=15)
            if not ready.wait(15):
                raise AssertionError(tty.run("capture-pane", "-p"))
            tty.type("CONTACT-DRAFT")
            pick(tty, "8542", "本人 · Alex #8542")
            tty.type("OTHER-DRAFT")
            release.set()
            tty.wait("OTHER-DRAFT", absent=("LATE-8541", "CONTACT-DRAFT"))
            lab.until(lambda: lab.api("secretary", action="personal.list", to=old)["items"][0],
                      lambda row: row.get("answer"), timeout=15)
            tty.keys("C-d")
            tty.wait("● 1 本人 · Alex #8541")
            tty.keys("Enter")
            tty.wait("SECRETARY-DRAFT", absent=("LATE-8541", "OTHER-DRAFT", "CONTACT-DRAFT"))
            rename(lab, "8541", "Renamed")
            pick(tty, "8541", "本人 · Renamed #8541")
            tty.wait("LATE-8541", also=("CONTACT-DRAFT",))
            tty.keys("C-l")
            tty.wait("仅收起本会话", absent=("LATE-8541",))
            pick(tty, "8542", "本人 · Alex #8542")
            tty.wait("OTHER-DRAFT", absent=("CONTACT-DRAFT", "LATE-8541"))
            pick(tty, "8541", "本人 · Renamed #8541")
            tty.wait("CONTACT-DRAFT", absent=("LATE-8541",))
            tty.keys(*(["BSpace"] * len("CONTACT-DRAFT")))
            tty.type("REPEAT-8541")
            tty.keys("Enter")
            tty.wait("FOLLOWED-8541", timeout=30, absent=("正在回复", "LATE-8541"))
            tty.type("/history")
            tty.keys("Enter")
            tty.wait("LATE-8541", also=("FOLLOWED-8541",))
            tty.keys("Escape")
            tty.wait("SECRETARY-DRAFT", absent=("FOLLOWED-8541",))
            assert len(calls) == 2 and account.checked == 2
            print("V2/V3 Pi whoami twice, rename, disjoint drafts, delayed reply, clear, history, no legacy wake")


def roles(lab):
    with contextlib.ExitStack() as stack:
        account = lab.account(stack, "general", "8543", "pi")
        responses = ["FIRST-8543", "SECOND-8543"]

        def check(api, req, me):
            user = str(req["messages"])
            assert "personal" in str(me) and "WRONG-RECIPIENT" not in user
            assert "REMOTE-ID-1" in user
            if len(responses) == 1:
                assert "FIRST-8543" in user and "REMOTE-ID-2" in user
            return responses.pop(0)

        account.workflow = check
        with lab.serve():
            lab.profile("general")
            for agent in ("8543", "8544"):
                lab.spawn(agent)
            for project in ("blue", "orange"):
                lab.new_project(project)
                for agent in ("8543", "8544"):
                    lab.write(project, action="join", agent=agent, harness="pi", model="fixture/seat")
                lab.write(project, action="leader", agent="8543")
            with Terminal(lab).open("zh", 115, 32) as tty:
                pick(tty, "blue", "blue 负责人 · Seat8543")
                tty.wait("/profile 选择个人对话模型", absent=("fixture/seat",))
                tty.type("/org-chat")
                tty.keys("Enter")
                tty.wait("general · pi")
                tty.keys("Enter")
                tty.wait("未单独配置的所有人")
                tty.keys("Y")
                tty.wait("已保存对话模型", also=("fixture/bench",))
                tty.type("REMOTE-ID-1")
                tty.keys("Enter")
                tty.wait("FIRST-8543", timeout=35, absent=("正在回复",))
                tty.type("WRONG-RECIPIENT")
                lab.write("blue", action="leader", agent="8544")
                tty.keys("Enter")
                tty.wait("contact_changed")
                tty.keys("Escape")
                tty.wait("WRONG-RECIPIENT", absent=("Enter / Esc 关闭",))
                pick(tty, "blue", "blue 负责人 · Seat8544")
                tty.wait("发", absent=("WRONG-RECIPIENT", "FIRST-8543"))
                assert account.checked == 1
        with lab.serve(), Terminal(lab).open("zh", 115, 32) as tty:
            pick(tty, "orange", "orange 负责人 · Seat8543")
            tty.wait("FIRST-8543")
            tty.type("REMOTE-ID-2")
            tty.keys("Enter")
            tty.wait("SECOND-8543", timeout=35, absent=("正在回复",))
            assert not responses and account.checked == 2
            print("V2 two appointments, no implicit seat, organization default, stale leader rejected, restart")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-v2-") as root:
        exercise(Lab(Path(root)))
    with tempfile.TemporaryDirectory(prefix="mpa-v2-roles-") as root:
        roles(Lab(Path(root)))
