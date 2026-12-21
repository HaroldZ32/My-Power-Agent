"""Real console + Playwright smoke test against an ephemeral loopback daemon.

Requires pexpect and a Playwright Chromium installation. No real account,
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

import pexpect


def open_from_terminal(root, bins, env, read_cards):
    child = pexpect.spawn(str(bins / "mpa"), ["--lang", "en"], env=env, cwd=str(root),
                          encoding="utf-8", dimensions=(24, 76), timeout=12)
    try:
        child.expect_exact("Conversation")
        for confirm in ("n", "y"):
            child.send("/")
            child.expect_exact("Tasks and evidence")
            # Open the goal in Work and follow its reviewed project actions.
            child.send("tasks\r")
            child.expect_exact("Tasks  1/1")
            child.send("\r")
            child.expect_exact("Task details")
            child.send("\x1b[F\r")
            child.expect_exact("Activity")
            child.send("\r")
            # A runnable goal offers an independent, reviewed grant.
            # Select discussion explicitly and leave execution disabled.
            child.expect_exact("Run one goal")
            child.expect_exact("Discuss this goal")
            child.send("\x1b[B\r")
            child.expect_exact("Topic")
            for value in ["跨设备登录", "锁定多久？", "解锁边界测试", "十分钟|三十分钟", "", "771 772", ""]:
                child.send(value + "\r")
            child.expect_exact("Call budget")
            assert not read_cards()
            child.send(confirm)
            if confirm == "y":
                child.expect_exact("0/2")
        child.send("q")
        child.expect(pexpect.EOF)
    except (pexpect.TIMEOUT, pexpect.EOF) as err:
        raise AssertionError(f"open meeting: {child.before[-1000:]!r}") from err
    finally:
        child.close(force=True)
    cards = read_cards()
    assert len(cards) == 1 and cards[0]["question"]["options"] == ["十分钟", "三十分钟"]
    print("Terminal preview, cancel and open once OK")
    return cards[0]


def terminal(root, bins, env):
    # Drive the same menu on a narrow terminal in each language.
    for language, title, label, word, dimensions in [
        ("en", "Conversation", "Requirement meetings", "Progress and summary", (16, 48)),
        ("zh", "对话", "需求会议", "进度与汇总", (12, 32)),
    ]:
        child = pexpect.spawn(str(bins / "mpa"), ["--lang", language], env=env, cwd=str(root),
                              encoding="utf-8", dimensions=dimensions, timeout=10)
        def expect_label(label):
            # Ratatui positions individual full-width glyphs with ANSI cursor moves.
            child.expect(r"(?:\x1b\[[0-9;?]*[A-Za-z])*".join(map(re.escape, label)))

        try:
            expect_label(title)
            child.send("/")
            expect_label(label)
            child.send("meeting\r")
            expect_label("Meeting room" if language=="en" else "会议室")
            child.expect_exact("0/2")
            child.send("/No-match-774\r")
            expect_label("No matching" if language=="en" else "暂无匹配会议")
            child.send("x")
            child.expect_exact("0/2")
            child.send("/772\r")
            child.expect_exact("/ 772")
            child.send("\r")
            expect_label(word)
            child.send("\r")
            child.expect_exact("0/2")
            child.send("\r")
            child.send("\x1b")
            expect_label(title)
            child.send("\x03")
            child.expect(pexpect.EOF)
            print(f"{dimensions[1]}x{dimensions[0]} · {label} · {word} · 0/2")
        except (pexpect.TIMEOUT, pexpect.EOF) as err:
            raise AssertionError(f"{language} terminal: {child.before[-1600:]!r}") from err
        finally:
            child.close(force=True)


def exercise(root, bins, no_browser):
    env = dict(PATH=os.environ["PATH"], HOME=str(root), TERM="xterm-256color", LANG="C.UTF-8",
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
               AGENT_CHANNEL_STATE_DIR=str(root / "state"), AGENT_MEMORY_DIR=str(root / "memory"),
               MPA_DATA_DIR=str(root / "data"), MPA_HOST_MODE="off", MPA_PI_BIN=shutil.which("true"))
    for key in ("NODE_PATH", "PLAYWRIGHT_BROWSERS_PATH"):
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
                         acceptance="Check retry at unlock time")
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
