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


def slow_reply(lab, api, raw, before, scope, *, stall):
    """Cross the former UI cutoff with one real Pi turn on loopback."""
    seen, release = threading.Event(), threading.Event()

    def hold(_server, _request, _result):
        seen.set()
        release.wait(360)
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
            if stall:
                tty.keys("Down", "Down", "Enter")
                tty.wait("只可拟办", also=("/local", "Y 确认"))
            else:
                tty.keys("Down", "Enter")
                tty.wait("只可拟办", also=("仅本次。", "Y 确认"))
            checked = api.checked
            start = time.monotonic()
            tty.keys("Y")
            assert seen.wait(20), api.error
            calls = api.calls, api.posts
            assert api.checked == checked + 1 and not api.error
            # The service probes at 120s. A healthy single request must
            # still own this turn past the original 150s console deadline.
            time.sleep(155)
            tty.wait("正在生成", also=("Esc 中断",), absent=("请求超时", "结果未知"))
            assert (api.calls, api.posts) == calls
            assert lab.api("secretary", **scope, step="current")["status"] == "cancelled"
            if not stall:
                release.set()
                tty.wait("Ctrl+Y 核对", timeout=35)
                current = lab.api("secretary", **scope, step="current")
                assert current["origin"] == "interpreted" and current["preview"]["added"] == ["6782"]
                tty.say("取消")
                lab.until(lambda: lab.api("secretary", **scope, step="current"),
                          lambda d: d["status"] == "cancelled")
                assert lab.board()["seats"] == before["seats"]
                assert lab.board()["orders"] == before["orders"]
                assert (api.calls, api.posts) == calls and not api.error
                print(f"Slow reply after {time.monotonic() - start:.1f}s · one proposal, no resend")
                return
            # No progress even after a second probe. The service owns the
            # five-minute stall window, including cancellation and cleanup.
            time.sleep(130)
            tty.wait("结果未知", timeout=60, also=("服务已接收", "不会自动重发"))
            elapsed = time.monotonic() - start
            assert 295 <= elapsed <= 345, elapsed
            for _ in range(2):
                tty.keys("Escape")
                tty.wait(raw, absent=("结果未知", "不会自动重发"))
                tty.keys("Enter")
                tty.wait("不会自动重发")
                assert (api.calls, api.posts) == calls
            tty.keys("Escape")
            tty.wait(raw, absent=("不会自动重发",))
            tty.say("呀")
            tty.wait("选择操作", also=("仅本次", "本工程本次会话允许"))
            assert (api.calls, api.posts) == calls and not api.error
            assert lab.board()["seats"] == before["seats"]
            assert lab.board()["orders"] == before["orders"]
            assert lab.api("secretary", **scope, step="current")["status"] == "cancelled"
            print(f"Timeout after {elapsed:.1f}s · original text retained, two receipt checks, no resend")
    finally:
        release.set()


def check(lab, stack, stall, slow):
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
            tty.wait("只可拟办", also=("仅本次。", "Y 确认"))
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
        if stall or slow:
            slow_reply(lab, api, raw, before, scope, stall=stall)
    print("Utterance-only opt-in, isolated Pi identity, cancellation and replay OK")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    timing = parser.add_mutually_exclusive_group()
    timing.add_argument("--slow", action="store_true", help="Complete a slow reply after the 150s UI cutoff")
    timing.add_argument("--stall", action="store_true", help="Wait for the real 300s no-progress deadline")
    args = parser.parse_args()
    with contextlib.ExitStack() as active:
        tmp = active.enter_context(tempfile.TemporaryDirectory(prefix="intent-"))
        check(Lab(Path(tmp)), active, args.stall, args.slow)
