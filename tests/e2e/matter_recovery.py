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
    def script(api, messages, names):
        data = model_input(messages)
        if data.get("recovery"):
            assert data["checked_scopes"] and data["recovery"]["previous_attempt"] == "secretary_no_progress_loop"
            if api.escape:
                return "RECOVERED-FROM-EVIDENCE"
        return "chat_lookup", dict(view="history", query=f"absent-item-{api.posts}")

    with ExitStack() as stack:
        api = setup(lab, stack, script)
        api.escape = True
        send(lab, "查我们的历史记录，有没有最近的故障报告？")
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
        assert before == api.posts
        print("V3 changing empty queries, one rebuild per turn, recovery then escalation, no replay",
              dict(starts=[first["starts"], stopped["starts"]], provider_posts=before), flush=True)


def consult(lab):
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
        api.params = dict(project="a", action="create", dispatch="register", **DATE)
        try:
            send(lab, USER)
            assert accepted.wait(35)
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
        # Simulate a verified provider receipt reaching the original durable
        # inbox after startup, without its notification. The existing deadline
        # must wake the owner. No daemon API accepts this test-only injection.
        path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=rw"
        with closing(sqlite3.connect(path, uri=True)) as db, db:
            body, = db.execute("SELECT body FROM chat_plan_steps WHERE request=? AND step='manager_sent'",
                               (pending["id"],)).fetchone()
            sent = json.loads(body)
            assert sent["operation"] == pending["id"] and sent["review_id"] == pending["review_id"]
            reply = dict(operation=sent["operation"], revision=sent["revision"],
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
        print("V5/V6 manager accepted, daemon killed, dropped notification, reconciled original receipt",
              dict(approvals=0, manager_calls=1, charges=1, drafts=1, starts=done["starts"]), flush=True)


def direct(lab):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.api("director", action="dismiss", epoch=1)
        started, release = threading.Event(), threading.Event()

        launches = []

        def hold(api, messages, names):
            data = model_input(messages)
            launches.append(2 if data.get("continuation") else 1)
            if data.get("continuation"):
                assert data["continuation"]["confirmed"]
                started.set()
                release.wait(35)
                return "UNDELIVERED"
            return "chat_goal", dict(project="a", action="create", dispatch="register", **DATE)

        api.script = hold
        send(lab, USER)
        wait(lab, "waiting")
        request, = turns(lab)["pending"]
        posts = api.posts
        restart(lab, stack, api)
        same, = turns(lab)["pending"]
        assert same["id"] == request["id"] and same["review_id"] == request["review_id"]
        assert posts == api.posts and not lab.board()["orders"]
        try:
            decision = dict(action="personal.decide", id=request["id"], revision=request["revision"],
                            review_id=request["review_id"], decision="approve")
            lab.api("secretary", **decision)
            assert started.wait(35)
            order, = lab.board()["orders"]
            assert launches == [1, 2]
            restart(lab, stack, api, crash=True)
        finally:
            release.set()
        done = wait(lab, "done")
        assert done["progress"]["local_report"] and done["business"]["result"]["goal"] == order["id"]
        assert lab.api("secretary", **decision)["replay"]
        assert not turns(lab)["pending"] and len(lab.board()["orders"]) == 1 and manager.checked == 0
        with Terminal(lab).open("zh", 108, 34) as tty:
            tty.wait("平台回执", timeout=25)
        assert launches == [1, 2]
        print("V5/V6 restart before approval and lost final reply, original local receipt",
              dict(approvals=1, manager_calls=0, drafts=1, starts=done["starts"]), flush=True)


def budget(lab):
    order(lab, capped=True)


def order(lab, capped=False):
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
        restart(lab, stack, api)
        lab.write(action="create", scope="other", acceptance="other", outcome="Unrelated work")
        assert wait(lab, "waiting")["starts"] == 1 and api.posts == before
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
        print("V5 order wait, restart, unrelated work ignored, one event-driven continuation",
              dict(parked_posts=0, resumed_posts=1, starts=done["starts"]), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("case", choices=["loop", "consult", "direct", "order", "budget", "all"], nargs="?", default="all")
    args = parser.parse_args()
    for case in (loop, direct, consult, order, budget):
        if args.case in ("all", case.__name__):
            with tempfile.TemporaryDirectory(prefix="mpa-m71-") as root:
                lab = Lab(Path(root))
                lab.env["MPA_CHAT_RECOVERY"] = "on"
                case(lab)
