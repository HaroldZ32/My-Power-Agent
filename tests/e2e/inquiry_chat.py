"""V9/G2 control. The agent must inspect this project before asking its leader."""
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import tempfile
import threading
import time

from assignment_chat import LEAD, DEV, seats
from personal_tools import say, setup, turns
from plan_lab import approve, pending
from roadmap_lab import Lab
from terminal_lab import Terminal

QUESTION = "登录检查上一次没过，有无可验证的原因？"
CAUSE = "run timed out"
OTHER = "PRIVATE-DIAGNOSTIC-DO-NOT-FORWARD"
REPLY = "WAITING-FOR-LAB-INPUT"

def database(lab, mode="ro"):
    return closing(sqlite3.connect((lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=" + mode, uri=True))


def failure_fixture(lab, project, known):
    """Offline synthetic daemon receipt. No credentials or real work are used."""
    now = int(time.time()*1000)
    code = CAUSE if known else OTHER
    with database(lab, "rw") as db, db:
        board, = db.execute("SELECT body FROM work_boards WHERE project=?", (project,)).fetchone()
        b = json.loads(board)
        order, = b["orders"]
        assert order["state"] == "READY" and not order.get("run")
        assert db.execute("SELECT count(*) FROM work_runs WHERE project=?", (project,)).fetchone() == (0,)
        owner, key = order["owner"], order["id"]
        order["state"], order["note"] = "FAILED", code
        order["version"] += 1
        b["version"] += 1
        db.execute("UPDATE work_boards SET body=? WHERE project=?", (json.dumps(b), project))
        uid, = db.execute("SELECT uid FROM project_instances WHERE project=?", (project,)).fetchone()
        identity, = db.execute("SELECT identity FROM person_profiles WHERE agent=?", (owner,)).fetchone()
        run = "fictional-" + project
        result = json.dumps(dict(error=code))
        db.execute("INSERT INTO work_runs VALUES (?,?,?,?,?,?,?)", (run, project, owner, key, now-1500, result, now))
        db.execute("INSERT INTO run_environments(run,claim) VALUES (?,?)",
                   (run, json.dumps(dict(instance=uid, owner_identity=identity))))
        db.execute("INSERT INTO work_log(project,actor,request_id,request,response,created_ms) VALUES (?,?,?,?,?,?)",
                   (project, owner, "internal:finish-"+run, result,
                    json.dumps(dict(state="FAILED", id=key, version=b["version"])), now))


def counts(lab):
    with database(lab) as db:
        return [db.execute("SELECT count(*) FROM " + name).fetchone()[0] for name in
                ("direct_envelopes", "chat_inquiries", "direct_turns", "direct_reply_scopes")]


def script(api, messages, names):
    assert all(any(n.endswith(k) for n in names) for k in ("chat_inquiry", "chat_lookup")), names
    wire = str(messages)
    assert OTHER not in wire and REPLY not in wire
    if any(m["role"] == "tool" for m in messages):
        return "UNEXPECTED RESULT " + wire[-200:]
    if "waiting_for_project_leader" in wire:
        return "REPORTED-1"
    if "verified" in wire and "failure_receipt" in wire:
        if api.case == "known":
            assert "run_timeout" in wire and "work_run_receipt" in wire
            return "VERIFIED-TIMEOUT"
        assert "run_timeout" not in wire
        return "chat_inquiry", dict(project="a", question=QUESTION, immediate=api.case!="delivery")
    return "chat_lookup", dict(view="attention", project="a")


def exercise(lab, case):
    started, release = threading.Event(), threading.Event()

    def answer(server, request, who):
        assert "dialogue" in str(who) and QUESTION in str(request)
        assert "转交 0 号" in str(request) and OTHER not in str(request)
        started.set()
        assert release.wait(35)
        return dict(action="reply", text=REPLY)

    with ExitStack() as stack:
        lead = lab.account(stack, "engineering", LEAD, "pi")
        lead.workflow = answer
        api = setup(lab, stack, script)
        api.case, api.number = case, 1
        lab.profile("engineering")
        seats(lab)
        # This isolated fixture provides its own failed Run. Do not dispatch
        # a second real one while constructing the offline diagnostic.
        lab.write(action="create", dispatch_intent="hold", outcome="Login check", scope="Login", acceptance="Pass")
        api.process.terminate()
        api.process.wait(20)
        failure_fixture(lab, "a", case=="known")
        stack.enter_context(lab.serve())
        stack.callback(release.set)
        before = lab.board()
        with Terminal(lab).open("zh", 126, 43) as tty:
            say(tty, "a 登录检查为何未过？缺原因就帮我问负责人，想现在知道。")
            tty.wait("读取许可", also=("故障回执",), timeout=30)
            assert counts(lab) == [0]*4
            tty.keys("1", "Enter")
            if case == "known":
                tty.wait("VERIFIED-TIMEOUT", timeout=30, absent=("正在回复",))
                assert not turns(lab)["pending"] and api.posts==2 and counts(lab)==[0]*4
                print("V9 verified failure receipt, no inquiry or reply")
                return
            request = pending(lab, tty)
            tty.wait("现任负责人", also=(LEAD, QUESTION, "仅投递" if case=="delivery" else "允许回复这条消息",))
            assert counts(lab)==[0]*4
            if case=="deny":
                tty.keys("n")
                tty.wait("已拒绝")
            elif case=="swap":
                lab.write(action="leader", agent=DEV)
                assert lab.board()["leader"] == DEV
                tty.keys("1", "Enter")
                decision = lab.until(lambda: lab.api("secretary", action="personal.request", id=request["id"]),
                                     lambda r: r["state"] not in ("pending", "deferred"), timeout=12)
                assert decision["state"]=="obsolete", decision.get("receipt")
                tty.wait("未投递，请重新核实", timeout=9)
            else:
                receipt = approve(lab, api, tty, request)
                assert receipt["result"]["state"]=="waiting_for_project_leader"
                lab.api("secretary", action="personal.decide", id=request["id"], revision=request["revision"],
                        decision="approve")
                if case=="delivery":
                    assert counts(lab)==[1,1,0,0] and not lead.posts
                else:
                    assert started.wait(15), (counts(lab), lead.error)
                    if case=="revoke":
                        say(tty,"/revoke")
                        tty.wait("已撤权")
                    release.set()
                    if case=="revoke":
                        def closed():
                            with database(lab) as db:
                                return dict(state=db.execute("SELECT status FROM direct_turns").fetchone()[0])
                        lab.until(closed,lambda v:v["state"]!="running",timeout=30)
                        assert REPLY not in str(turns(lab)) and counts(lab)==[1,1,1,0]
                    else:
                        tty.wait("负责人答复", also=(REPLY, "Seat"+LEAD), timeout=35)
                        turn, = turns(lab)["items"]
                        answer, = turn["inquiry_answers"]
                        assert answer["reply_to"]==receipt["completed"][0]["message"]
                        assert answer["text"]==REPLY and answer["id"]==LEAD
                        assert counts(lab)==[2,1,1,0] and lead.checked==1
                assert before==lab.board()
            if case in ("deny","swap"):
                assert counts(lab)==[0]*4 and not lead.posts
            assert not lab.api("conversation", action="messages", project="a")["messages"]
            print("V9 inquiry", case, api.posts, "chat requests,", lead.checked, "leader responses", counts(lab))


if __name__ == "__main__":
    for scenario in ("known", "send", "deny", "delivery", "swap", "revoke"):
        with tempfile.TemporaryDirectory(prefix="mpa-inquiry-") as root:
            exercise(Lab(Path(root), review_reads=True), scenario)
