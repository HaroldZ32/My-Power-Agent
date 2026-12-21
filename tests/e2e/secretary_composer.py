"""Real terminal, disposable projects, and Pi streaming only to a loopback fixture."""
import contextlib
import json
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from harness_profiles import Model, pi_events
from roadmap_lab import BINS, Lab


class Terminal:
    def __init__(self, lab):
        self.lab = lab
        self.args = ["tmux", "-S", str(lab.home / "terminal.sock"), "-f", "/dev/null"]

    def run(self, *args, data=None, check=True):
        return subprocess.run([*self.args, *args], cwd=self.lab.home, env=self.lab.env,
                              capture_output=True, text=True, timeout=6, check=check, input=data).stdout

    @contextlib.contextmanager
    def open(self, lang="en", width=86, height=24, legacy=False):
        self.run("new-session", "-d", "-x", str(width), "-y", str(height),
                 str(BINS / "mpa"), "--lang", lang, *(["--legacy"] if legacy else []))
        try:
            self.wait("Workspace" if legacy else ("对话" if lang == "zh" else "Chat" if width < 43 else "Conversation"))
            yield self
        finally:
            self.run("kill-server", check=False)

    def keys(self, *keys):
        self.run("send-keys", *keys)

    def type(self, text):
        self.run("send-keys", "-l", "--", text)

    def paste(self, text):
        self.run("load-buffer", "-", data=text)
        self.run("paste-buffer", "-p", "-d")

    def wait(self, label, timeout=12):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            view = self.run("capture-pane", "-p")
            if label in view:
                return view
            time.sleep(.05)
        raise AssertionError((label, view[-1400:]))


class Incremental(Model):
    def do_POST(self):
        api = self.server
        assert self.headers.get("Authorization") == "Bearer " + api.secret
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        tool = next((r for r in data["messages"] if r["role"] == "tool"), None)
        if tool is None:
            name = next(t["function"]["name"] for t in data["tools"]
                        if t["function"]["name"].endswith("whoami"))
            reply = pi_events(name, "")
        else:
            assert api.owner in str(tool["content"])
            api.checked += 1
            reply = pi_events(None, "streamed-fragment")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(reply.encode())))
        self.end_headers()
        first, rest = reply.split("\n\n", 1)
        self.wfile.write((first + "\n\n").encode())
        self.wfile.flush()
        if tool:
            api.release.wait(25)
        with contextlib.suppress(ConnectionError):
            self.wfile.write(rest.encode())


def run(lab):
    tty = Terminal(lab)
    with contextlib.ExitStack() as stack:
        api = lab.account(stack, "secretary", "0", "pi")
        api.RequestHandlerClass = Incremental
        api.release = threading.Event()
        stack.callback(api.release.set)
        with lab.serve() as daemon:
            with tty.open("zh", 32, 12):
                tty.wait("/new")
                tty.type("qPriL9中文")
                tty.wait("qPriL9中文")
                tty.keys("Enter")
                tty.wait("添加项目")
                tty.keys("Escape")
                tty.wait("qPriL9中文")
            with tty.open(legacy=True):
                tty.wait("Workspace")
            lab.new_project("a")
            api.owner = lab.api("secretary", action="status")["agent_id"]
            lab.profile("secretary")
            lab.service("secretary", "secretary")

            def messages():
                return lab.api("conversation", project="a", action="messages")["messages"]

            with tty.open():
                tty.type("/chat")
                tty.keys("Enter")
                tty.wait("Shared message")
                tty.paste("first line\n第二行 q R P L /start")
                tty.wait("第二行")
                tty.keys("C-n")
                tty.type("last")
                tty.keys("BTab")
                tty.wait("Preferences")
                tty.keys("Tab")
                tty.wait("last")
                assert not messages()
                tty.keys("Enter")
                tty.wait("Y Confirm")
                tty.keys("n")
                tty.wait("last")
                assert not messages()
                tty.keys("Enter", "Y")
                lab.until(lambda: dict(rows=messages()), lambda result: bool(result["rows"]))
                content = "first line\n第二行 q R P L /start\nlast"
                assert [r["body"]["text"] for r in messages() if r["kind"] == "user"] == [content]
                assert not lab.board()["automatic"]
                tty.wait("Try")
                tty.keys("Up")
                tty.wait("last")
                tty.keys("Down")
                tty.wait("Try")
                tty.type("/ask")
                tty.keys("Enter")
                tty.wait("Send to model")
                tty.type("answer using a stream")
                tty.keys("Enter")
                tty.wait("Charges may apply")
                tty.keys("Y")
                tty.wait("streamed-fragment", timeout=45)
                assert api.checked == 1
                assert "streamed-fragment" not in json.dumps(messages())
                tty.keys("Escape")
                lab.until(lambda: dict(rows=messages()), lambda result: "service_interrupted" in json.dumps(result["rows"]), timeout=15)
                api.release.set()
                assert "streamed-fragment" not in json.dumps(messages())
                print("Narrow CJK, multiline paste, timeline and history, Pi whoami, live delta and interrupt OK")
            lab.new_project("b")
            with tty.open():
                tty.wait("All projects")
                tty.type("local draft")
                tty.keys("Enter")
                tty.wait("Choose action")
                tty.keys("Enter")
                tty.wait("local draft")
                tty.keys("C-p")
                tty.wait("Choose action")
                tty.keys("Down", "Enter")
                view = tty.wait("Try")
                assert "local draft" not in view
                tty.keys("Up")
                assert "first line" not in tty.wait("Try")
                assert not lab.api("conversation", project="b", action="messages")["messages"]
                print("Explicit project choice and isolated drafts OK")
                tty.type("keep my draft")
                tty.wait("keep my draft")
                daemon.terminate()
                daemon.wait(10)
                tty.wait("Disconnected")
                tty.type(" offline")
                tty.wait("keep my draft offline")
                with lab.serve():
                    lab.api("conversation", project="b", action="chat", text="from another terminal",
                            use_host=False, request_id="external")
                    tty.keys("C-r")
                    view = tty.wait("from another terminal")
                    assert view.count("from another terminal") == 1 and "keep my draft offline" in view
                    tty.keys("C-r")
                    tty.wait("Refreshed")
                    assert len([m for m in lab.api("conversation", project="b", action="messages")["messages"]
                                if m["kind"] == "user"]) == 1
                    print("Daemon restart, cursor replay and offline draft OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-d1-") as tmp:
        run(Lab(Path(tmp)))
