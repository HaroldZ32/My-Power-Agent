"""Real console + Playwright smoke test against an ephemeral loopback daemon.

Requires tmux and a Playwright Chromium installation. No real account,
workspace, bearer token or model is used. See docs/meetings.zh-CN.md.
"""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time
from types import SimpleNamespace

from terminal_lab import Terminal


def quit_terminal(tty, key):
    tty.run("set-window-option", "remain-on-exit", "on")
    tty.keys(key)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        status = tty.run("display-message", "-p", "#{pane_dead_status}").strip()
        if status:
            assert status == "0", status
            return
        time.sleep(.05)
    raise AssertionError(tty.run("capture-pane", "-p")[-1000:])


def open_from_terminal(root, bins, env, read_cards):
    tty = Terminal(SimpleNamespace(home=root, env=env))
    with tty.open("en", 76, 24, bins=bins):
        tty.project_view()
        tty.keys("/")
        tty.wait("Tasks and evidence")
        tty.type("tasks")
        tty.keys("Enter")
        tty.wait("Tasks  1/1")
        tty.keys("Enter")
        tty.wait("Task details")
        tty.keys("End", "Enter")
        tty.wait("Activity")
        for confirm in ("n", "y"):
            tty.keys("Enter")
            # Choosing a discussion must not release this user's hold.
            tty.wait("Discuss this goal", also=("Release hold",))
            tty.type("discuss")
            tty.keys("Enter")
            tty.wait("Topic")
            for value in ["跨设备登录", "锁定多久？", "解锁边界测试", "十分钟|三十分钟", "", "771 772", "reserved"]:
                if value:
                    tty.type(value)
                tty.keys("Enter")
            tty.wait("User decision reserved")
            assert not read_cards()
            tty.keys(confirm)
            tty.wait("0/2" if confirm == "y" else "Activity")
        quit_terminal(tty, "C-c")
    cards = read_cards()
    assert len(cards) == 1 and cards[0]["question"]["options"] == ["十分钟", "三十分钟"]
    print("Terminal preview, cancel and open once OK")
    return cards[0]


def terminal(root, bins, env):
    tty = Terminal(SimpleNamespace(home=root, env=env))
    for language, label, word, width, height in [
        ("en", "Requirement meetings", "Progress and summary", 48, 16),
        ("zh", "需求会议", "进度与汇总", 32, 12),
    ]:
        with tty.open(language, width, height, bins=bins):
            tty.project_view()
            tty.keys("/")
            tty.type("meeting")
            tty.wait(label)
            tty.keys("Enter")
            tty.wait("Meeting room" if language == "en" else "会议室")
            tty.wait("0/2")
            tty.type("/No-match-774")
            tty.keys("Enter")
            tty.wait("No matching" if language == "en" else "暂无匹配会议")
            tty.keys("x")
            tty.wait("0/2")
            tty.type("/772")
            tty.keys("Enter")
            tty.wait("/ 772")
            tty.keys("Enter")
            tty.wait(word)
            tty.keys("Enter")
            tty.wait("0/2")
            tty.keys("Enter", "Escape")
            tty.wait("Conversation" if language == "en" else "对话")
            quit_terminal(tty, "C-c")
            print(f"{width}x{height} · {label} · {word} · 0/2")


def exercise(root, bins, no_browser):
    env = dict(PATH=os.environ["PATH"], HOME=str(root), TERM="xterm-256color", LANG="C.UTF-8",
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
               AGENT_CHANNEL_STATE_DIR=str(root / "state"), AGENT_MEMORY_DIR=str(root / "memory"),
               MPA_DATA_DIR=str(root / "data"), MPA_HOST_MODE="off", MPA_PI_BIN=shutil.which("true"))
    for key in ("NODE_PATH", "PLAYWRIGHT_BROWSERS_PATH", "PLAYWRIGHT_HOST_PLATFORM_OVERRIDE"):
        if key in os.environ:
            env[key] = os.environ[key]

    def run(*cmd):
        return subprocess.run(cmd, cwd=root, env=env, stdin=subprocess.DEVNULL, check=True,
                              stdout=subprocess.PIPE, timeout=20).stdout

    def cli(*args):
        return json.loads(run(bins / "mpa_project", "--no-auto-launch", "--json", *args))

    def work(**request):
        return cli("work", "--name", "login", json.dumps(request))

    def write(**request):
        version = work(action="list")["version"]
        return work(version=version, request_id=f"setup-{version}", **request)

    run("git", "init", "-q", "-b", "develop", "repo")
    run("git", "-C", "repo", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
        "commit", "-qm", "sample", "--allow-empty")
    with subprocess.Popen([bins / "agent-channel", "serve", "--admin-http", "127.0.0.1:0"],
                          cwd=root, env=env, stdin=subprocess.DEVNULL, stderr=subprocess.PIPE,
                          stdout=subprocess.DEVNULL) as daemon:
        try:
            deadline = time.monotonic() + 15
            while True:
                assert daemon.poll() is None and time.monotonic() < deadline
                line = daemon.stderr.readline().decode()
                if line.startswith("Listening on"):
                    url = re.search(r"admin_http=(http://127.0.0.1:\d+)", line).group(1)
                    break
            cli("new", "--name", "login", "--location", root / "repo")
            write(action="enable")
            for agent in ["771", "772"]:
                run(bins / "mpa_agent", "--no-auto-launch", "spawn", "--name", f"Seat{agent}",
                    "--id", agent)
                write(action="join", agent=agent, harness="pi")
            write(action="leader", agent="771")
            goal = write(action="create", scope="login", outcome="Login rate limits",
                         acceptance="Check retry at unlock time", dispatch_intent="hold", hold=True)
            instance = work(action="list")["instance"]

            def read_cards():
                return work(action="meeting.list", expected_instance=instance, goal=goal["id"])["items"]

            card = open_from_terminal(root, bins, env, read_cards)
            terminal(root, bins, env)
            if not no_browser:
                script = Path(__file__).with_name("meeting_browser.cjs").resolve()
                context = dict(url=url, card=card, socket=str(root / "state" / "admin.sock"))
                subprocess.run(["node", script], input=json.dumps(context).encode(), cwd=root,
                               env=env, check=True, timeout=125)
        finally:
            daemon.terminate()
            daemon.wait(10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--no-browser", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="meeting-ui-") as folder:
        exercise(Path(folder), Path(os.environ.get("MPA_E2E_BIN_DIR", "target/release")).resolve(), args.no_browser)
