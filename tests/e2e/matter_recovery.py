"""M71 fault injection. Real Pi transports, private daemon and loopback providers.

Only the manager-result inbox write simulates a provider receipt. No admin
client or model can supply a manager result or launch recovery jobs.
"""
import argparse
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import tempfile
import threading
import time

from manager_handoff import initial, MANAGER
from personal_tools import model_input, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


DATE = dict(outcome="Show the current date", scope="Clock", acceptance="Correct local day",
            verification="Test the date change")
USER = "给 a 工程登记一个目标，让 Agent 能看到当前日期，以后好做计划任务。"


def send(lab, text):
    page = turns(lab)
    return lab.api("secretary", action="personal.send", request_id=nonce(), text=text,
                   to=page["peer"]["address"], fingerprint=page["model"]["fingerprint"])


def wait(lab, status, timeout=45):
    return lab.until(lambda: turns(lab), lambda p: p["items"] and p["items"][-1]["status"] == status,
                     timeout=timeout)["items"][-1]


def restart(lab, stack, api, *, crash=False):
    if crash:
        # The process belongs to this disposable lab. Do not drain callbacks.
        api.process.kill()
    else:
        api.process.terminate()
    api.process.wait(15)
    api.process = stack.enter_context(lab.serve())


def loop(lab):
    rebuilding, release = threading.Event(), threading.Event()

    def script(api, messages, names):
        data = model_input(messages)
        if data.get("recovery"):
            assert data["checked_scopes"] and data["recovery"]["previous_attempt"] == "secretary_no_progress_loop"
            if api.escape:
                rebuilding.set()
                assert release.wait(35)
                return "RECOVERED-FROM-EVIDENCE"
        return "chat_lookup", dict(view="history", query=f"absent-item-{api.posts}")

    with ExitStack() as stack:
        api = setup(lab, stack, script)
        api.escape = True
        send(lab, "查我们的历史记录，有没有最近的故障报告？")
        try:
            assert rebuilding.wait(35)
            for lang, label in (("zh", "正在接续原事项"), ("en", "Resuming the original request")):
                with Terminal(lab).open(lang, 58, 22) as tty:
                    tty.wait(label, also=("Esc",))
            assert turns(lab)["items"][-1]["progress"]["rebuilt"] is True
        finally:
            release.set()
        first = wait(lab, "done")
        assert first["starts"] == 2 and first["answer"] == "RECOVERED-FROM-EVIDENCE"
        api.escape = False
        send(lab, "查一下昨天未完成的报告。")
        stopped = wait(lab, "interrupted")
        assert stopped["starts"] == 2 and stopped["progress"]["stage"] == "reported"
        assert stopped["reason"] == "secretary_no_progress_loop"
        before = api.posts
        restart(lab, stack, api)
        page = turns(lab)
        assert not page["pending"] and page["items"][-1]["status"] == "interrupted"
        with Terminal(lab).open("zh", 58, 22) as tty:
            tty.wait("已停止循环", absent=("Esc 中断",))
        assert before == api.posts
        print("V3 changing empty queries, one rebuild per turn, recovery then escalation, no replay",
              dict(starts=[first["starts"], stopped["starts"]], provider_posts=before), flush=True)


def read_before_goal(lab, api):
    """Drive both crash cases through 100 real cursor calls in the first Pi host."""
    identity = turns(lab)["peer"]["address"]["identity"]
    path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=rw"
    with closing(sqlite3.connect(path, uri=True)) as db, db:
        db.executemany("""INSERT INTO personal_turns
            (identity,request_id,digest,status,body,created_ms,updated_ms,seen_ms)
            VALUES(?,?,?,'done',?,?,?,?)""", [
            (identity, f"fixture-{n}", "test", json.dumps(dict(prompt=f"entry {n}", answer="ok")), n, n, n)
            for n in range(1, 1001)
        ])
    after = api.script
    api.seen = set()

    def read(api, messages, names):
        # Keep just the current frame instead of 100 full prefix copies.
        api.prompts.clear()
        api.requests.clear()
        last = next((m for m in reversed(messages) if m["role"] == "tool"), None)
        if not last:
            data = model_input(messages)
            assert not api.seen and data["user"] == USER
            assert "authorized business views directly" in data["read_guidance"]
            return "chat_lookup", dict(view="history")
        page = json.loads(last["content"])
        assert page["state"] == "verified" and len(page["items"]) == 10
        keys = {item["turn"] for item in page["items"]}
        assert len(keys) == 10 and api.seen.isdisjoint(keys)
        api.seen.update(keys)
        if len(api.seen) < 1000:
            return "chat_lookup", dict(view="history", cursor=page["cursor"])
        assert len(api.seen) == 1000 and not page.get("cursor")
        api.script = after
        return "chat_goal", dict(project="a", action="create", dispatch="register", **DATE)

    api.script = read


def unknown(lab):
    # A host accepted the prompt. No tool or confirmed business receipt
    # exists, so even a second restart must not resend it.
    accepted, release = threading.Event(), threading.Event()

    def hold(api, messages, names):
        accepted.set()
        release.wait(35)
        return "REPLY-LOST"

    with ExitStack() as stack:
        api = setup(lab, stack, hold)
        try:
            send(lab, USER)
            assert accepted.wait(35)
            restart(lab, stack, api, crash=True)
        finally:
            release.set()
        turn = wait(lab, "interrupted")
        assert turn["reason"] == "personal_result_unknown" and turn["starts"] == 1
        assert turn["progress"]["dispatch"]["phase"] == "sent"
        restart(lab, stack, api)
        for lang, label in (("zh", "可能已计费"), ("en", "provider bill")):
            with Terminal(lab).open(lang, 58, 22) as tty:
                tty.wait(label, also=(turn["request_id"],), absent=("REPLY-LOST",))
        assert wait(lab, "interrupted")["request_id"] == turn["request_id"]
        assert api.posts == 1 and not turns(lab)["pending"]
        print("V6 original provider prompt accepted, no receipt, two restarts, posts=1, replays=0")


def missing(lab):
    consult(lab, missing_reply=True)


def consult(lab, missing_reply=False):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.api("director", action="appoint", epoch=1, agent=MANAGER, projects=["a"],
                level=2, expires_ms=4102444800000, advice_per_matter=True)
        accepted, release = threading.Event(), threading.Event()

        def hold(*_):
            accepted.set()
            release.wait(35)
            return DATE

        class Accepted(manager.RequestHandlerClass):
            def do_POST(self):
                try:
                    super().do_POST()
                except (BrokenPipeError, ConnectionResetError):
                    if not accepted.is_set():
                        raise

        manager.RequestHandlerClass = Accepted
        manager.workflow = hold
        api.number, api.tool = 1, "chat_goal"
        read_before_goal(lab, api)
        try:
            send(lab, USER)
            assert accepted.wait(150) and len(api.seen) == 1000
            pending, = turns(lab)["pending"]
            assert pending["decision"]["call"] == 1 and manager.checked == 1
            assert not lab.board()["orders"]
            posts = api.posts
            restart(lab, stack, api, crash=True)
        finally:
            release.set()
        active = wait(lab, "waiting")
        assert active["progress"]["stage"] == "reconcile" and active["progress"]["wait"]["id"] == pending["id"]
        assert manager.checked == 1 and api.posts == posts and not lab.board()["orders"]
        for lang, labels in (
            ("zh", ("等待总经理原答复", "秒后核对", "Esc 中断")),
            ("en", ("Waiting for manager reply", "recheck in", "Esc to stop")),
        ):
            with Terminal(lab).open(lang, 58, 22) as tty:
                tty.wait(labels[0], also=labels[1:])
        assert manager.checked == 1 and api.posts == posts
        if missing_reply:
            restart(lab, stack, api)
            assert wait(lab, "waiting")["progress"]["wait"]["check_ms"] == active["progress"]["wait"]["check_ms"]
            stopped = wait(lab, "interrupted", timeout=90)
            assert stopped["reason"] == "manager_result_unknown"
            assert not lab.board()["orders"] and manager.checked == 1 and api.posts == posts
            assert lab.api("director", action="manager")["policy"]["advice_used"] == 1
            with Terminal(lab).open("zh", 58, 22) as tty:
                tty.wait("待核对", also=("总经理答复未知", pending["id"]))
            print("V5/V6 missing manager reply, original deadline retained, charges=1, replays=0, goals=0")
            return
        # Simulate a verified provider receipt reaching the original durable
        # inbox after startup, without its notification. The existing deadline
        # must wake the owner. No daemon API accepts this test-only injection.
        path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=rw"
        with closing(sqlite3.connect(path, uri=True)) as db, db:
            body, = db.execute("SELECT body FROM chat_plan_steps WHERE request=? AND step='manager_sent'",
                               (pending["id"],)).fetchone()
            sent = json.loads(body)
            assert sent["operation"] == pending["id"] and sent["review_id"] == pending["review_id"]
            reply = dict(operation=sent["operation"], attempt=sent["attempt"], revision=sent["revision"],
                         review_id=sent["review_id"], advice=DATE)
            db.execute("INSERT INTO chat_plan_steps VALUES(?,'manager_result',?,?)",
                       (sent["operation"], json.dumps(reply), int(time.time() * 1000)))
        done = wait(lab, "done", timeout=100)
        assert done["business"]["confirmed"] and done["starts"] == 2
        assert not turns(lab)["pending"] and manager.checked == 1
        assert lab.api("director", action="manager")["policy"]["advice_used"] == 1
        order, = lab.board()["orders"]
        assert order["state"] == "DRAFT" and order["outcome"] == DATE["outcome"]
        assert done["business"]["result"]["goal"] == order["id"]
        before = api.posts
        restart(lab, stack, api)
        assert len(lab.board()["orders"]) == 1 and api.posts == before and manager.checked == 1
        print("V1/V5/V6 100 pages, manager accepted, daemon killed, dropped notification, reconciled original receipt",
              dict(approvals=0, manager_calls=1, charges=1, drafts=1, starts=done["starts"],
                   secretary_posts=api.posts), flush=True)


def direct(lab):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.api("director", action="dismiss", epoch=1)
        started, release = threading.Event(), threading.Event()

        def hold(api, messages, names):
            assert model_input(messages)["continuation"]["confirmed"]
            started.set()
            release.wait(35)
            return "UNDELIVERED"

        api.script = hold
        read_before_goal(lab, api)
        send(lab, USER)
        waiting = wait(lab, "waiting", timeout=150)
        assert waiting["starts"] == 1 and len(api.seen) == 1000
        request, = turns(lab)["pending"]
        posts = api.posts
        restart(lab, stack, api)
        same, = turns(lab)["pending"]
        assert same["id"] == request["id"] and same["review_id"] == request["review_id"]
        assert posts == api.posts and not lab.board()["orders"]
        for lang, label in (("zh", "等待你审核完整方案"), ("en", "Review the plan")):
            with Terminal(lab).open(lang, 58, 22, ready="MPA") as tty:
                tty.keys("Escape")
                tty.wait(label, also=("Ctrl+O",))
                tty.keys("C-o")
                tty.wait("创建目标" if lang == "zh" else "Create goal")
            pending, = turns(lab)["pending"]
            assert pending["id"] == request["id"] and posts == api.posts
        try:
            decision = dict(action="personal.decide", id=request["id"], revision=request["revision"],
                            review_id=request["review_id"], decision="approve")
            lab.api("secretary", **decision)
            assert started.wait(35)
            order, = lab.board()["orders"]
            assert turns(lab)["items"][-1]["starts"] == 2
            restart(lab, stack, api, crash=True)
        finally:
            release.set()
        done = wait(lab, "done")
        assert done["progress"]["local_report"] and done["business"]["result"]["goal"] == order["id"]
        assert lab.api("secretary", **decision)["replay"]
        assert not turns(lab)["pending"] and len(lab.board()["orders"]) == 1 and manager.checked == 0
        with Terminal(lab).open("zh", 108, 34) as tty:
            tty.wait("平台回执", also=("已找回原回执", order["id"]), timeout=25)
        with Terminal(lab).open("en", 58, 22) as tty:
            tty.wait("Original receipt recovered")
        assert done["starts"] == 2
        print("V1/V5/V6 100 pages, restart before approval and lost final reply, original local receipt",
              dict(approvals=1, manager_calls=0, drafts=1, starts=done["starts"],
                   secretary_posts=api.posts), flush=True)


def budget(lab):
    order(lab, capped=True)


def cancel(lab):
    order(lab, stop=True)


def disabled(lab):
    order(lab, disable=True)


def order(lab, capped=False, stop=False, disable=False):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.api("director", action="dismiss", epoch=1)

        def script(api, messages, names):
            data = model_input(messages)
            if data["user"] == USER:
                if (data.get("continuation") or {}).get("confirmed"):
                    return "REGISTERED"
                return "chat_goal", dict(project="a", action="create", dispatch="register", **DATE)
            if data.get("order_receipt"):
                result = data["order_receipt"]
                assert result["request"] == api.source and result["order_id"] == api.goal
                assert result["status"] != "DRAFT"
                return "ORDER-CHANGED"
            return "chat_follow", dict(action="status", request=api.source, wait_for_change=True)

        api.script = script
        send(lab, USER)
        wait(lab, "waiting")
        request, = turns(lab)["pending"]
        api.source = request["id"]
        lab.api("secretary", action="personal.decide", id=api.source, revision=request["revision"],
                review_id=request["review_id"], decision="approve")
        done = wait(lab, "done")
        api.goal = done["business"]["result"]["goal"]
        if capped:
            page = turns(lab)
            lab.api("secretary", action="personal.budget", request_id=nonce(),
                    to=page["peer"]["address"], expected=page["budget"], turns=1)
        send(lab, "等 a 工单有新状态了就通知我。")
        parked = wait(lab, "waiting")
        assert parked["progress"]["wait"]["order"]["order_id"] == api.goal
        assert parked["starts"] == 1 and not turns(lab)["pending"]
        before = api.posts
        if disable:
            lab.env["MPA_CHAT_RECOVERY"] = "off"
            restart(lab, stack, api)
            assert wait(lab, "interrupted")["reason"] == "order_wait_disabled"
            lab.write(action="publish", id=api.goal)
            lab.env.pop("MPA_CHAT_RECOVERY")
            restart(lab, stack, api)
            assert wait(lab, "interrupted")["starts"] == 1 and api.posts == before
            print("V5 recovery switched off, no stale order wake after re-enabling")
            return
        restart(lab, stack, api)
        for lang, label in (("zh", "有变化后自动接续"), ("en", "Resume on change")):
            with Terminal(lab).open(lang, 58, 22) as tty:
                tty.wait(label, also=(api.goal, "Esc", "DRAFT"))
        lab.write(action="create", scope="other", acceptance="other", outcome="Unrelated work")
        assert wait(lab, "waiting")["starts"] == 1 and api.posts == before
        if stop:
            with Terminal(lab).open("zh", 58, 22) as tty:
                tty.wait("Esc 停止等待", also=(api.goal,))
                tty.keys("Escape")
                tty.wait("已停止", absent=("停止等待",))
            stopped = wait(lab, "interrupted")
            assert stopped["reason"] == "cancelled"
            lab.write(action="publish", id=api.goal)
            restart(lab, stack, api)
            assert wait(lab, "interrupted")["starts"] == 1 and api.posts == before
            print("V4/V9 Esc stopped order wait across publication and restart, no new calls")
            return
        lab.write(action="publish", id=api.goal)
        done = wait(lab, "done", timeout=25)
        if capped:
            assert done["order_receipt"]["resume_skipped"] == "chat_budget_exhausted"
            assert done["starts"] == 1 and api.posts == before
            for lang, label in (("en", "Order update"), ("zh", "工单有变化")):
                with Terminal(lab).open(lang, 58, 22) as tty:
                    tty.wait(label, also=(api.goal, done["order_receipt"]["status"], "/budget"))
            assert api.posts == before
            print("V5/V8 local order receipt visible after budget exhaustion, no paid continuation")
            return
        assert done["answer"] == "ORDER-CHANGED" and done["starts"] == 2
        assert api.posts == before + 1 and not manager.checked
        assert not lab.board()["automatic"]
        with Terminal(lab).open("zh", 58, 22) as tty:
            tty.wait("工单有变化", also=(api.goal, "ORDER-CHANGED"))
        print("V5 order wait, restart, unrelated work ignored, one event-driven continuation",
              dict(parked_posts=0, resumed_posts=1, starts=done["starts"]), flush=True)


if __name__ == "__main__":
    cases = (loop, direct, consult, order, budget, cancel, disabled, unknown, missing)
    parser = argparse.ArgumentParser()
    parser.add_argument("case", choices=[c.__name__ for c in cases] + ["all"], nargs="?", default="all")
    args = parser.parse_args()
    for case in cases:
        if args.case in ("all", case.__name__):
            with tempfile.TemporaryDirectory(prefix="mpa-m71-") as root:
                case(Lab(Path(root)))
