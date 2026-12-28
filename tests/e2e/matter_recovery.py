"""M76/M77 fault injection. Real Pi transports, private daemon and loopback providers.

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
from workbench_upgrade import readonly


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
        print("V21 changing empty queries, one rebuild per turn, recovery then escalation, no replay",
              dict(starts=[first["starts"], stopped["starts"]], provider_posts=before), flush=True)


def read_before_goal(lab, api, instruction=USER):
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
            assert not api.seen and data["user"] == instruction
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
        for lang, label in (("zh", "原始回执"), ("en", "original receipt")):
            with Terminal(lab).open(lang, 58, 22) as tty:
                tty.wait(label, also=(turn["request_id"],), absent=("REPLY-LOST",))
        assert wait(lab, "interrupted")["request_id"] == turn["request_id"]
        assert api.posts == 1 and not turns(lab)["pending"]
        print("V22 original provider prompt accepted, no receipt, two restarts, posts=1, replays=0")


def manager_dispatch(lab, request, expected):
    """Inspect the original attempt, including attempts retired by recovery."""
    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        records = db.execute("""SELECT a.operation,a.attempt,p.attempt,p.state
                              FROM dispatch_actions a JOIN dispatch_attempts p USING(action,operation)
                              WHERE a.action='manager'""").fetchall()
        assert records == [(request, request, request, expected)], records
        assert db.execute("SELECT count(*) FROM order_events WHERE kind GLOB 'root_*'").fetchone() == (0,)
    assert not any(t.get("source") == "order_result" for t in turns(lab)["items"])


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
            assert manager.checked == 1
            manager_dispatch(lab, pending["id"], "sent")
            assert not lab.board()["orders"]
            posts = api.posts
            restart(lab, stack, api, crash=True)
        finally:
            release.set()
        active = wait(lab, "waiting")
        manager_dispatch(lab, pending["id"], "unknown")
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
            manager_dispatch(lab, pending["id"], "unknown")
            with Terminal(lab).open("zh", 58, 22) as tty:
                tty.wait("待核对", also=("总经理答复未知", pending["id"]))
            print("V22 missing manager reply, original deadline retained, attempts=1, replays=0, goals=0")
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
        manager_dispatch(lab, pending["id"], "completed")
        order, = lab.board()["orders"]
        assert order["state"] == "DRAFT" and order["outcome"] == DATE["outcome"]
        assert done["business"]["result"]["goal"] == order["id"]
        before = api.posts
        restart(lab, stack, api)
        assert len(lab.board()["orders"]) == 1 and api.posts == before and manager.checked == 1
        manager_dispatch(lab, pending["id"], "completed")
        print("V22 100 pages, manager accepted, daemon killed, dropped notification, reconciled original receipt",
              dict(approvals=0, manager_calls=1, attempts=1, drafts=1, starts=done["starts"],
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
        instruction = USER + " 先给我审核，批准后再办。"
        read_before_goal(lab, api, instruction)
        send(lab, instruction)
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
        print("V22 100 pages, restart before approval and lost final reply, original local receipt",
              dict(approvals=1, manager_calls=0, drafts=1, starts=done["starts"],
                   secretary_posts=api.posts), flush=True)


def hold_reply(lab):
    order(lab, hold=True)


def cancel(lab):
    order(lab, stop=True)


def disabled(lab):
    order(lab, disable=True)


def order(lab, hold=False, stop=False, disable=False):
    """A status request returns immediately. Draft changes never arm a follow-up."""
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.api("director", action="dismiss", epoch=1)
        instruction = USER + " 先给我审核，批准后再办。" + (" 仅投递，不要回复。" if hold else "")

        def script(api, messages, names):
            data = model_input(messages)
            if data["user"] == instruction:
                if (data.get("continuation") or {}).get("confirmed"):
                    return "REGISTERED"
                return "chat_goal", dict(project="a", action="create", dispatch="register", **DATE)
            results = [m["content"] for m in messages if m["role"] == "tool"]
            if results:
                assert api.source in str(results[-1]) and "verified" in str(results[-1])
                return "CHECKED-ONCE"
            return "chat_follow", dict(action="status", request=api.source)

        api.script = script
        send(lab, instruction)
        wait(lab, "waiting")
        request, = turns(lab)["pending"]
        api.source = request["id"]
        lab.api("secretary", action="personal.decide", id=api.source, revision=request["revision"],
                review_id=request["review_id"], decision="approve")
        done = wait(lab, "done")
        goal = done["business"]["result"]["goal"]
        if hold:
            assert done["starts"] == 1
        send(lab, "现在核对一下 a 工程上次的登记回执。")
        checked = wait(lab, "done")
        assert checked["answer"] == "CHECKED-ONCE" and checked["starts"] == 1
        assert not checked["progress"].get("wake") and not turns(lab)["pending"]
        before = api.posts
        if disable:
            lab.env["MPA_CHAT_RECOVERY"] = "off"
        restart(lab, stack, api)
        if stop:
            lab.write(action="cancel", id=goal, note="Withdraw draft")
        lab.env.pop("MPA_CHAT_RECOVERY", None)
        restart(lab, stack, api)
        assert wait(lab, "done")["request_id"] == checked["request_id"]
        assert api.posts == before and not manager.checked
        assert len(lab.board()["orders"]) == 1
        assert not any(t.get("source") == "order_result" for t in turns(lab)["items"])
        print("V16 draft receipt verified immediately and retained across two restarts",
              dict(additional_posts=api.posts - before, starts=checked["starts"]), flush=True)


if __name__ == "__main__":
    cases = (loop, direct, consult, order, hold_reply, cancel, disabled, unknown, missing)
    parser = argparse.ArgumentParser()
    parser.add_argument("case", choices=[c.__name__ for c in cases] + ["all"], nargs="?", default="all")
    args = parser.parse_args()
    for case in cases:
        if args.case in ("all", case.__name__):
            with tempfile.TemporaryDirectory(prefix="mpa-recovery-") as root:
                case(Lab(Path(root)))
