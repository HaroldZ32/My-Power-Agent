"""Opt-in secretary understanding with a real Pi SDK and loopback-only login."""
import argparse
import contextlib
import json
from pathlib import Path
import sys
import tempfile
import threading
import time

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def slow_reply(lab, api, raw, before, scope):
    """Allow the service to reach its real timeout without any paid provider."""
    seen, release = threading.Event(), threading.Event()

    def hold(_server, _request, _result):
        seen.set()
        release.wait(165)
        return dict(action="add", count=1)

    # The intentionally late response can reach the socket after Pi closes it.
    previous_error = api.handle_error

    def on_error(request, address):
        if release.is_set() and isinstance(sys.exc_info()[1], (BrokenPipeError, ConnectionResetError)):
            return
        previous_error(request, address)

    api.handle_error = on_error
    api.workflow = hold
    try:
        with Terminal(lab).open("zh", 95, 27) as tty:
            tty.project_view()
            tty.type(raw)
            tty.keys("Enter")
            tty.wait("选择操作", also=("仅本次", "本工程本次会话允许"))
            tty.keys("Down", "Enter")
            tty.wait("可能收费", also=("仅本次。", "Y 确认"))
            start = time.monotonic()
            tty.keys("Y")
            assert seen.wait(20), api.error
            calls = api.calls
            assert api.checked and not api.error
            tty.wait("结果未知", timeout=150)
            elapsed = time.monotonic() - start
            assert 110 <= elapsed <= 150, elapsed
            for _ in range(2):
                tty.keys("Escape")
                tty.wait(raw, absent=("结果未知", "不会自动重发"))
                tty.keys("Enter")
                tty.wait("不会自动重发")
                assert api.calls == calls
            tty.keys("Escape")
            tty.wait(raw, absent=("不会自动重发",))
            assert lab.board()["seats"] == before["seats"]
            assert lab.board()["orders"] == before["orders"]
            assert lab.api("secretary", **scope, step="current")["status"] == "cancelled"
            print(f"Timeout after {elapsed:.1f}s · original text retained, two receipt checks, no resend")
    finally:
        release.set()


def check(lab, stack, stall):
    lab.env["TERM"] = "xterm-256color"
    api = lab.account(stack, "local", "unused", "pi")
    api.reply = json.dumps(dict(action="add", count=1))
    raw = "咱们缺位搭档，想来一位搭把手"
    with lab.serve():
        lab.new_project("a")
        lab.spawn("6781")
        lab.spawn("6782")
        if not lab.board()["enabled"]:
            lab.write(action="enable")
        lab.write(action="join", agent="6781", harness="pi")
        lab.write(action="leader", agent="6781")
        lab.profile("local")
        lab.service("secretary", "local")
        status = lab.api("secretary", action="status")
        api.owner = status["agent_id"]
        assert "secretary.interpret.v1" in status["capabilities"]
        before = lab.board()
        scope = dict(action="draft", project="a", expected_instance=before["instance"])
        paid = dict(**scope, text=raw, permit="utterance_only", step="interpret",
                    expected_policy_version=status["version"], request_id=nonce())
        token = lab.pair("viewer")
        lab.request("secretary", paid, token=token, code=401)
        # A failed policy check never reserves a turn. Retiring that key
        # must also fence off a delayed request that arrives after recovery.
        stale = dict(paid, request_id=nonce(), expected_policy_version=status["version"] + 1)
        lab.request("secretary", stale, code=409)
        recover = dict(scope, step="recover_interpretation", request_id=stale["request_id"])
        missing = lab.api("secretary", **recover)
        assert missing["status"] == "unreserved" and missing["instance"] == before["instance"]
        assert lab.api("secretary", **recover) == missing
        lab.request("secretary", dict(paid, request_id=stale["request_id"]), code=409)
        assert api.calls == 0
        tty = Terminal(lab)
        with tty.open("zh", 90, 26):
            tty.project_view()
            tty.type(raw)
            tty.keys("Enter")
            tty.wait("选择操作", also=("仅本次", "本工程本次会话允许"))
            tty.keys("Down", "Enter")
            tty.wait("可能收费", also=("仅本次。", "Y 确认"))
            tty.keys("Escape")
            tty.wait(raw, absent=("Y 确认", "选择操作", "仅本次。"))
            assert api.calls == 0
            tty.keys("Enter")
            tty.wait("选择操作", also=("仅本次", "本工程本次会话允许"))
            tty.keys("Down", "Down", "Enter")
            tty.wait("/local", also=("仅向秘书模型发送本轮原话", "Y 确认"))
            tty.keys("Y")
            tty.wait("Ctrl+Y 核对", timeout=35)
            assert api.checked and not api.error
            current = lab.api("secretary", **scope, step="current")
            assert current["origin"] == "interpreted" and current["preview"]["added"] == ["6782"]
            assert lab.board()["seats"] == before["seats"]
            tty.type("取消")
            tty.keys("Enter")
            lab.until(lambda: lab.api("secretary", **scope, step="current"),
                      lambda d: d["status"] == "cancelled")
            # The same session still has permission. A path next to CJK
            # punctuation or a forwarded message must remain editable locally.
            calls = api.calls
            for private in ("请查看：/home/demo/private.txt", "转发：请过目"):
                tty.paste(private)
                tty.wait(private)
                tty.keys("Enter")
                tty.wait("原稿留在本机")
                tty.keys("Escape")
                tty.wait(private, absent=("原稿留在本机",))
                assert api.calls == calls
                assert lab.api("secretary", **scope, step="current")["status"] == "cancelled"
                tty.keys(*(["BSpace"] * len(private)))
            tty.type("/local")
            tty.keys("Enter")
            tty.wait("已关闭会话授权")
            tty.keys("Escape")
            tty.wait("Enter 发送", absent=("已关闭会话授权",))
            tty.type(raw)
            tty.keys("Enter")
            tty.wait("选择操作", also=("仅本次", "本工程本次会话允许"))
            tty.keys("Escape")
        api.reply = json.dumps(dict(action="add", count=1, grant="all", request_id="forged"))
        invalid = lab.api("secretary", **paid)
        assert invalid["reason"] == "not_understood"
        calls = api.calls
        assert lab.api("secretary", **paid) == invalid and calls == api.calls
        gate, seen = threading.Event(), threading.Event()

        def hold(_server, request, _result):
            seen.set()
            gate.wait(12)
            return dict(action="add", count=1)

        api.workflow = hold
        with contextlib.ExitStack() as release:
            from concurrent.futures import ThreadPoolExecutor
            executor = release.enter_context(ThreadPoolExecutor(1))
            release.callback(gate.set)
            paid["request_id"] = nonce()
            response = executor.submit(lab.api, "secretary", **paid)
            assert seen.wait(16), api.error
            pending = lab.api("secretary", **dict(recover, request_id=paid["request_id"]))
            assert pending["status"] == "unknown"
            interrupted = lab.api("secretary", **scope, step="interrupt", request_id=paid["request_id"])
            gate.set()
            assert interrupted["status"] == "interrupted" and response.result(timeout=20) == interrupted
        assert lab.board()["seats"] == before["seats"] and lab.board()["orders"] == before["orders"]
    with lab.serve():
        assert lab.api("secretary", **paid) == interrupted
        assert lab.api("secretary", **scope, step="current")["status"] == "cancelled"
        if stall:
            slow_reply(lab, api, raw, before, scope)
    print("Utterance-only opt-in, isolated Pi identity, cancellation and replay OK")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stall", action="store_true", help="Wait for the real 120-second turn timeout")
    args = parser.parse_args()
    with contextlib.ExitStack() as active:
        tmp = active.enter_context(tempfile.TemporaryDirectory(prefix="intent-"))
        check(Lab(Path(tmp)), active, args.stall)
