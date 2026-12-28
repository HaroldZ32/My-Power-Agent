"""M70 V12 O35. Manual inquiry / DM APIs vs home plans, real Pi on loopback only."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
import threading

from assignment_chat import DEV, LEAD
from inquiry_chat import CAUSE, OTHER, QUESTION, REPLY, counts, database, failure_fixture
from messages_meetings_chat import parse_tool_msgs
from personal_tools import model_input, setup, turns
from plan_lab import approve, pending
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


PRIVATE = "PRIVATE-MEMBER-REPLY"
ASK = "请核对登录检查的环境"


def script(api, messages, names):
    wire = str(messages)
    assert OTHER not in wire and PRIVATE not in wire
    tools = parse_tool_msgs(messages)
    cont = model_input(messages).get("continuation") or {}
    if api.follow:
        if not tools:
            return "chat_follow", dict(action="status", request=api.follow)
        api.live = tools[-1]["live_status"]
        return "FOLLOW-CHECKED"
    if cont.get("state") == "done":
        return "REPORTED-1"
    if api.case == "unchecked":
        if not tools:
            return "chat_inquiry", dict(project="a", question=QUESTION, immediate=True)
        api.block = tools[-1]
        return "UNCHECKED-BLOCKED"
    if api.case == "member":
        return "chat_message", dict(project="a", audience="direct", recipient=DEV,
                                    order=api.order, text=ASK, immediate=True)
    if not cont:
        return "chat_lookup", dict(view="attention", project="a")
    assert cont["state"] == "verified" and "failure_receipt" in str(cont)
    assert ("run_timeout" in str(cont)) == (api.case == "known")
    if api.case == "known":
        return "KNOWN-TIMEOUT"
    api.fact = cont
    return "chat_inquiry", dict(project="a", question=QUESTION, immediate=api.case == "reply")


def permission(lab, sender, recipient):
    """The manual API authorizes the next matching message before sending."""
    params = {"to": recipient, "from": sender, "project": "a"}
    preview = lab.api("direct", action="policy.preview", **params)
    assert preview["current"] is None and preview["harness"] == "pi"
    req = dict(action="policy.set", version=preview["version"], scope=preview["scope"],
               seconds=900, request_id=nonce(), **params)
    granted = lab.api("direct", **req)
    assert "remaining" not in granted and granted["deadline_ms"] > 0 and granted == lab.api("direct", **req)
    assert counts(lab) == [0, 0, 0, 1]


def manual(lab, case, board, sender, recipient):
    order, = board["orders"]
    if case == "member":
        path = "direct"
        reference = dict(project="a", instance=board["instance"], order_id=order["id"], version=order["version"])
        request = dict(action="send", request_id=nonce(), to=[recipient], text=ASK, reference=reference)
    else:
        path = "secretary"
        assert order["state"] == "FAILED" and order["note"] == (CAUSE if case == "known" else OTHER)
        if case == "known":
            return None
        params = dict(request_id=nonce(), project="a", expected_instance=board["instance"], text=QUESTION)
        preview = lab.api(path, action="inquiry.preview", **params)
        assert preview["status"] == "review" and "may_charge" not in preview and QUESTION in preview["question"]
        source = preview["source"]
        assert source["version"] == board["version"] and source["leader"]["address"] == recipient
        assert source["secretary"]["address"]["identity"] == sender["identity"]
        request = dict(action="inquiry.send", review_id=preview["review_id"], confirm=True, **params)
        if case == "unchecked":
            # The manual operator can preview a question without a previous chat lookup.
            return None
        if case == "swap":
            lab.write(action="leader", agent=DEV)
            assert lab.request(path, request, code=409)["error"] == "inquiry_review_changed"
            return None
    assert counts(lab) == [0] * 4
    if case in ("reply", "member"):
        permission(lab, sender, recipient)
    receipt = lab.api(path, **request)
    assert receipt == lab.api(path, **request)
    if case == "member":
        assert receipt["status"] == "delivered" and receipt["recipients"] == 1
        return receipt["message_id"]
    assert receipt["status"] == "waiting_member" and receipt["waiting_for"] == LEAD
    assert receipt["source"] == source and receipt["delivery"]["status"] == "delivered"
    return receipt["delivery"]["message_id"]


def home(lab, api, tty, case, board):
    if case == "unchecked":
        tty.say("请代问 a 负责人登录检查缺什么信息")
        tty.wait("UNCHECKED-BLOCKED", absent=("正在回复",), timeout=35)
        assert api.block["state"] == "unavailable" and api.block["reason"] == "verify_attention_or_progress_first"
        return None
    if case == "member":
        tty.say(f"给 a 的 {DEV} 发私信，引用登录检查工单：{ASK}，允许一次回复。")
    else:
        tty.say("a 登录检查为何未过？缺原因就帮我问负责人。" + ("请立即回复。" if case == "reply" else ""))
        tty.wait("读取许可", also=("故障回执",), timeout=35)
        assert counts(lab) == [0] * 4
        tty.keys("1", "Enter")
        if case == "known":
            tty.wait("KNOWN-TIMEOUT", absent=("正在回复",), timeout=35)
            return None
    req = pending(lab, tty)
    effect = req["effect"]
    immediate = case in ("reply", "member")
    assert effect["immediate"] == immediate and effect["target"]["instance"] == board["instance"]
    if case == "member":
        tty.wait("代拟发送私信", also=(DEV, ASK, "允许回复这条消息"))
        assert effect["recipients"][0]["id"] == DEV
    else:
        tty.wait("现任负责人", also=(LEAD, QUESTION, "允许回复这条消息" if immediate else "仅投递"))
        assert effect["lookup"] == api.fact["call_id"] and api.fact["version"] == board["version"]
        assert effect["source"]["leader"]["address"]["id"] == LEAD
    assert counts(lab) == [0] * 4 and lab.board() == board
    if case == "swap":
        lab.write(action="leader", agent=DEV)
        tty.keys("1", "Enter")
        tty.wait("未投递，请重新核实", timeout=25)
        assert lab.api("secretary", action="personal.request", id=req["id"])["state"] == "obsolete"
        return None
    receipt = approve(lab, api, tty, req)
    replay = lab.api("secretary", action="personal.decide", decision="approve", id=req["id"],
                     revision=req["revision"], review_id=req["review_id"])
    assert replay["replay"] and replay["result"] == receipt["result"]
    step, = receipt["completed"]
    assert step["instance"] == board["instance"] and step["immediate"] == immediate
    api.follow = req["id"]
    if case == "member":
        assert step["recipient"] == DEV and not step["business_resolved"] and not step["reply_received"]
        return step["message_id"]
    assert step["leader"] == LEAD and receipt["result"]["state"] == "waiting_for_project_leader"
    return step["message"]


def evidence(lab, mid, sender, recipient, case, home_lane):
    """One post-condition read, after the user-facing receipt. Never poll the mailbox."""
    with database(lab) as db:
        mail = db.execute("""SELECT d.message_id,d.thread_id,d.body,p.identity,p.read_ms
            FROM direct_envelopes d JOIN direct_parties p USING(seq) WHERE p.recipient=1 ORDER BY d.seq""").fetchall()
        turns_used = db.execute("""SELECT d.message_id,t.identity,t.version,t.body->>'finished'
            FROM direct_turns t JOIN direct_envelopes d USING(seq)""").fetchall()
        scopes = db.execute("""SELECT s.identity,d.message_id FROM direct_reply_scopes s
            LEFT JOIN direct_envelopes d ON d.seq=s.through_seq""").fetchall()
    replied = case in ("reply", "member")
    assert len(mail) == 1 + int(replied)
    message, thread, payload, identity, read = mail[0]
    sent = json.loads(payload)
    assert message == mid and identity == recipient["identity"] and (read is not None) == replied
    assert sent["from"]["address"]["identity"] == sender["identity"]
    assert [c["address"] for c in sent["to"]] == [recipient]
    assert (ASK if case == "member" else QUESTION) in sent["text"] and OTHER not in payload
    if replied:
        _, reply_thread, answer, target, _ = mail[1]
        reply = json.loads(answer)
        assert target == sender["identity"] and thread == reply_thread and reply["reply_to"] == mid
        assert reply["from"]["address"]["identity"] == identity
        assert reply["text"] == (PRIVATE if case == "member" else REPLY)
        assert turns_used == [(mid, identity, 0 if home_lane else 1, "replied")]
        assert scopes == ([] if home_lane else [(identity, mid)])
    else:
        assert not turns_used and not scopes
    return recipient["id"], sent["text"], read is not None, len(turns_used), len(mail)


def exercise(case, home_lane):
    started, release = threading.Event(), threading.Event()

    def answer(server, request, who):
        assert "dialogue" in str(who) and OTHER not in str(request)
        assert server.owner == (DEV if case == "member" else LEAD)
        assert (ASK if case == "member" else QUESTION) in str(request)
        started.set()
        assert release.wait(35)
        return dict(action="reply", text=PRIVATE if case == "member" else REPLY)

    with ExitStack() as stack:
        lab = Lab(Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-v12-ask-"))), review_reads=True)
        for key, agent in (("lead", LEAD), ("member", DEV)):
            lab.account(stack, key, agent, "pi").workflow = answer
        api = setup(lab, stack, script)
        api.case, api.follow, api.number = case, None, 1
        lab.new_project("a")
        for key, agent in (("lead", LEAD), ("member", DEV)):
            lab.profile(key)
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi", profile_id=key, revision=1)
        lab.write(action="leader", agent=LEAD)
        api.order = lab.write(action="create", outcome="Login check", scope="Login", acceptance="Pass")["id"]
        version = lab.api("secretary", action="status")["version"]
        lab.api("secretary", action="access", project="a", instance=lab.board()["instance"],
                enabled=True, version=version)
        if case != "member":
            api.process.terminate()
            api.process.wait(timeout=15)
            failure_fixture(lab, "a", case == "known")
            stack.enter_context(lab.serve())
        stack.callback(release.set)
        board = lab.board()
        contacts = lab.api("contacts", id=DEV if case == "member" else LEAD)
        recipient = contacts["contacts"][0]["address"]
        sender = contacts["me"]["address"] if case == "member" else lab.api(
            "contacts", role="secretary")["contacts"][0]["address"]
        if home_lane:
            tty = stack.enter_context(Terminal(lab).open("zh", 136, 45))
            mid = home(lab, api, tty, case, board)
        else:
            mid = manual(lab, case, board, sender, recipient)
        assert not turns(lab)["pending"] and bool(api.posts) == home_lane
        if case in ("known", "swap", "unchecked"):
            assert mid is None and counts(lab) == [0] * 4 and not started.is_set()
            after = lab.board()
            assert after["leader"] == (DEV if case == "swap" else LEAD)
            if case != "swap":
                assert after == board
            assert not lab.apis["lead"].posts and not lab.apis["member"].posts
            return case, after["leader"], [o["state"] for o in after["orders"]], counts(lab)
        replied = case in ("reply", "member")
        if replied:
            assert started.wait(25)
            assert counts(lab) == [1, int(home_lane), 1, int(not home_lane)]
            release.set()
            if case == "member":
                lab.until(lambda: lab.api("direct", action="inbox"), lambda r: r["pending"] == 1, timeout=35)
                item, = lab.api("direct", action="list", unread=True)["items"]
                assert item["text"] == PRIVATE and item["reply_to"] == mid and item["read_ms"] is None
                original = lab.api("direct", action="get", message_id=mid)
                assert original["reference"]["source"]["order_id"] == api.order
            elif home_lane:
                tty.wait("负责人答复", also=(REPLY, LEAD), timeout=35)
                response, = turns(lab)["items"][0]["inquiry_answers"]
                assert response["id"] == LEAD and response["reply_to"] == mid
            else:
                history = lab.until(lambda: lab.api("conversation", action="messages", project="a"),
                                    lambda r: len(r["messages"]) == 3, timeout=35)
                question, _, response = history["messages"]
                assert response["body"]["reply_to"] == question["message_id"] and REPLY in str(response)
                assert response["body"]["author"]["address"]["id"] == LEAD
        if home_lane:
            tty.say("核对刚才那条消息是否送达、是否收到答复")
            tty.wait("FOLLOW-CHECKED", absent=("正在回复",), timeout=35)
            live = api.live
            assert live["delivery_state"] == "delivered" and live["recipients_total"] == 1
            assert live["reply_received"] == replied and live["recipients_read"] == int(replied)
            if case == "member":
                assert live["reply_grant_used"] and live["reply_attempt_recorded"]
            assert not live["business_resolved"] and not turns(lab)["pending"]
            assert not lab.api("conversation", action="messages", project="a")["messages"]
        assert PRIVATE not in str(turns(lab)) and PRIVATE not in str(api.prompts)
        assert lab.board() == board and lab.apis["lead"].checked == int(case == "reply")
        assert lab.apis["member"].checked == int(case == "member")
        return evidence(lab, mid, sender, recipient, case, home_lane)


if __name__ == "__main__":
    scenarios = ("unchecked", "known", "delivery", "swap", "reply", "member")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", choices=scenarios, nargs="?")
    selected = parser.parse_args().case
    for name in ([selected] if selected else scenarios):
        print(name, "manual")
        expected = exercise(name, False)
        print(name, "home")
        actual = exercise(name, True)
        assert expected == actual, (expected, actual)
        print(name, "matched")
