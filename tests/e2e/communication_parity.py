"""M70 V12. Independent local user API and default terminal runs, scripted Pi on loopback."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import subprocess
import tempfile
import time

from assignment_chat import DEV, LEAD, OTHER, seats
from briefing_presence import quit_client
from manager_coordination import BUSY, LEAD as B_LEAD, MGR, competing, view
from messages_meetings_chat import database, parse_tool_msgs, refuse_plan
from model_meeting import events
from personal_tools import Chat, model_input, setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def fields(record, *keys):
    return {k: record[k] for k in keys}


class Lane:
    def __init__(self, stack, home):
        self.stack, self.home = stack, home
        self.lab = Lab(Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-v12-com-"))), review_reads=True)
        self.trace = []

    def start(self):
        lab = self.lab
        self.engine = lab.account(self.stack, "engineering", LEAD, "pi")
        self.api = setup(lab, self.stack, proposed)
        lab.profile("engineering")
        seats(lab)
        self.uid = lab.board()["instance"]

    def terminal(self):
        if self.home:
            self.tty = self.stack.enter_context(Terminal(self.lab).open("zh", 142, 48))

    def check(self, label, value):
        self.trace.append((label, value))

    def plan(self, tool, text, params, snapshot, *, reject=False, labels=()):
        """Check for early writes and duplicate approval against observable business state."""
        lab, api, tty = self.lab, self.api, self.tty
        api.tool = tool
        before = snapshot()
        for refuse in ([True, False] if reject else [False]):
            send(api, tty, text, **params)
            if tool == "chat_briefing" and "text" in params:
                tty.wait("方案核对", also=("批准本版并将所列内容共享到项目", "修改方案", "拒绝"), timeout=30)
                req, = turns(lab)["pending"]
            else:
                req = pending(lab, tty)
            if labels:
                tty.wait(labels[0], also=labels[1:])
            assert req["tool"] == tool and snapshot() == before, text
            if refuse:
                refuse_plan(lab, tty, req)
                assert snapshot() == before, text
        receipt = approve(lab, api, tty, req)
        after = snapshot()
        decision = dict(action="personal.decide", decision="approve", id=req["id"], revision=req["revision"])
        if req["effect"].get("share_project"):
            decision["share_project"] = True
        again = lab.api("secretary", **decision)
        assert again["replay"] and again["state"] == "done"
        assert lab.api("secretary", action="personal.request", id=req["id"])["receipt"] == receipt
        assert after == snapshot() and not turns(lab)["pending"], text
        print("  approved + replayed", tool, params.get("action", params.get("audience")))
        return req["effect"], receipt["result"], receipt["completed"][0]


def meetings(lane):
    lane.start()
    lab, uid = lane.lab, lane.uid
    goal = lab.write(action="create", outcome="Login", scope="Account", acceptance="Verify lockout",
                     dispatch_intent="hold")["id"]
    lane.terminal()

    def read(op, **args):
        return lab.work(action="meeting." + op, expected_instance=uid, **args)

    def current(mid):
        return read("get", meeting_id=mid)

    def state():
        return lab.board(), read("list")["items"], read("policy.get")["policy"]

    def step(op, prompt, mid=None, **args):
        board, _, policy = state()
        target = current(mid) if mid else None
        manual = dict(args)
        chat = dict(action=op, project="a", **args)
        if op == "policy":
            chat["meeting_scope"] = "all_new_and_reopened"
            manual = dict(policy=dict(policy, **args))
        elif op == "open":
            manual.update(goal=goal, kind="reserved")
            chat["reserve_decision"] = True
            manual["preview"] = read("preview", **manual)["preview"]
        else:
            chat["meeting"] = mid
            manual.update(meeting_id=mid)
            if op in ("amend", "decide", "speak"):
                manual.update(fields(target["question"], "question_id", "revision"))
            else:
                manual["meeting_revision"] = target["revision"]
            if op == "decide":
                manual["choice"] = "B"
            if op == "speak":
                manual["kind"] = manual.pop("speak_kind")
            if op == "retry":
                manual["run"] = "MR-FAILED"
        if lane.home:
            effect, rec, done = lane.plan("chat_meeting", prompt, chat, state, reject=op == "open",
                                         labels=("后续责任人",))
            assert effect["target"]["instance"] == done["instance"] == uid
            assert rec["action"] == done["action"] == op and rec["project"] == "a"
            assert rec["eligible_state"] and rec["next_responsible"] and not rec["new_execution_authority"]
            assert rec["board_version"] == lab.board()["version"]
            if op != "policy":
                mid = rec["meeting"]
                assert done["id"] == mid
                if target:
                    assert (mid != target["meeting_id"]) == (op == "reopen")
                if op == "reopen":
                    assert rec["previous_meeting"] == target["meeting_id"]
        else:
            request = dict(action="meeting." + op, request_id=nonce(), expected_instance=uid,
                           version=board["version"], **manual)
            rec = lab.work(**request)
            assert rec == lab.work(**request)
            if op in ("open", "reopen"):
                mid = rec["meeting_id"]
        if op == "policy":
            assert rec["policy"] == read("policy.get")["policy"] == manual["policy"]
            lane.check(op, rec["policy"])
            return
        card = current(mid)
        assert card["goal"] == goal and card["policy"] == policy and "calls" not in card
        q = card["question"]
        if lane.home:
            assert rec["meeting_revision"] == card["revision"] and rec["question_revision"] == q["revision"]
            assert rec["phase"] == card["phase"] and sorted(done["participants"]) == sorted(card["display_names"])
        elif op not in ("decide", "speak"):
            assert rec["phase"] == card["phase"] and rec["revision"] == card["revision"]
        if op == "decide":
            assert (done if lane.home else rec)["selection"] == q["decision"]["selection"] == "Across devices"
        if op == "speak":
            assert (done if lane.home else rec)["message_id"] and args["text"] in str(events(lab, card))
        if op == "retry":
            assert not card["failures"]
        if op == "resume":
            assert card["deadline_ms"] == target["deadline_ms"]
        if op in ("open", "amend"):
            assert [q["text"], q["options"], q["impact"]] == [args[k] for k in ("question", "options", "impact")]
        order, = lab.board()["orders"]
        lane.check(op, (fields(card, "topic", "phase", "revision", "leader", "display_names", "waiting_for",
                               "participants", "next", "cancelled_for"),
                        fields(q, "revision", "text", "impact", "options"), (q["decision"] or {}).get("selection"),
                        [x["kind"] for x in events(lab, card)], order["state"], mid in order.get("meeting_waits", [])))
        return mid

    step("policy", "暂停 a 的新会议", enabled=False)
    step("policy", "恢复 a 的新会议", enabled=True)
    mid = step("open", "为 a 登录任务开会讨论试错次数，我来拍板。", topic="Login contract",
               question="Attempts?", impact="Lockout", options=["Three", "Five"])
    assert set(current(mid)["display_names"]) == {LEAD, DEV}
    # Repeatable fault injection only. Both real retry operations use public interfaces.
    with database(lab, "rw") as db, db:
        key = (uid, mid)
        body = json.loads(db.execute("SELECT body FROM requirement_meetings WHERE uid=? AND id=?", key).fetchone()[0])
        next(c for c in body["cells"] if c["agent"] == DEV)["failed"] = "MR-FAILED"
        db.execute("UPDATE requirement_meetings SET body=? WHERE uid=? AND id=?", (json.dumps(body), *key))
    failure, = current(mid)["failures"]
    assert failure["agent"] == DEV and failure["run"] == "MR-FAILED"
    step("retry", "重试 a 登录会议里失败的那次运行", mid)
    step("resume", "恢复 a 的登录会议", mid)
    lab.spawn(OTHER)
    lab.write(action="join", agent=OTHER, harness="pi", profile_id="engineering", revision=1)
    old = current(mid)["question"]
    step("amend", "a 登录会议改为讨论跨设备还是单台计数", mid,
         question="Scope?", impact="Account lockout", options=["One device", "Across devices"])
    assert set(current(mid)["display_names"]) == {LEAD, DEV}
    lab.request("projects/a/work", dict(action="meeting.decide", meeting_id=mid, expected_instance=uid,
                request_id=nonce(), choice="A", **fields(old, "question_id", "revision")), code=409)
    assert not current(mid)["question"]["decision"]
    step("decide", "a 登录会议选第二项，跨设备计数。", mid, choice=2)
    step("cancel", "取消 a 这次登录会议", mid)
    assert current(mid)["phase"] == "CANCELLED"
    new = step("reopen", f"重开 a 登录会议，换成 {LEAD} 和 {OTHER} 参会。", mid, participants=[LEAD, OTHER])
    assert current(mid)["redirect"] == new and set(current(new)["display_names"]) == {LEAD, OTHER}
    step("speak", "在重开的登录会议补充一句，请核对恢复路径。", new, text="请核对恢复路径", speak_kind="comment")
    step("takeover", "我来接管并裁定登录会议，统一按账号计数。", new, conclusion="按账号计数",
         basis="跨设备一致", conditions="保留恢复路径")
    order, = lab.board()["orders"]
    assert current(new)["phase"] == "CLOSED" and not order.get("meeting_waits")
    assert order["decisions"][0]["conclusion"] == "按账号计数" and not lane.engine.posts


def messages(lane):
    lane.start()
    lab = lane.lab
    lab.write(action="create", dispatch_intent="hold", outcome="Login", scope="Account", acceptance="Check")
    board = lab.board()
    order, = board["orders"]
    ref = dict(project="a", instance=lane.uid, order_id=order["id"], version=order["version"])
    # A separate paused resident project receives a channel message without running a host.
    lab.spawn(OTHER)
    repo = lab.home / "resident"
    repo.mkdir()
    subprocess.run(["git", "init", "-qb", "main"], cwd=repo, env=lab.env, check=True, timeout=10)
    subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                    "commit", "--allow-empty", "-qm", "init"], cwd=repo, env=lab.env, check=True, timeout=10)
    lab.request("projects", dict(name="resident", location=str(repo)), code=201)
    lab.request("projects/resident/pause", {})
    lab.api(f"orchestrator/agents/{OTHER}/hire", project="resident", harness="pi", leader=True)
    identities = {lab.api("contacts", id=a)["contacts"][0]["address"]["identity"]: a for a in (LEAD, DEV, OTHER)}
    lane.terminal()

    def state():
        with database(lab) as db:
            shared = db.execute("""SELECT m.id,s.id,s.sender,s.project_name,m.recipient,s.payload,m.read_ms
                FROM messages m JOIN submissions s ON s.id=m.submission WHERE s.sender='0'""").fetchall()
            private = db.execute("""SELECT d.message_id,p.identity,p.read_ms FROM direct_envelopes d
                JOIN direct_parties p USING(seq)
                WHERE p.recipient=1 ORDER BY d.seq,p.identity""").fetchall()
        return lab.board(), private, shared

    def direct(label, text, recipients, **params):
        leader = params.get("recipient_role") == "leader"
        addresses = [lab.api("contacts", role="leader", project="a")["contacts"][0]["address"]] if leader else [
            lab.api("contacts", id=agent)["contacts"][0]["address"] for agent in recipients]
        if lane.home:
            args = dict(audience="direct", project="a", text=text, **params)
            target = "项目负责人" if leader else " 和 ".join(recipients)
            effect, result, rec = lane.plan("chat_message", f"给 a 的{target}发私信：{text}", args, state,
                                            reject=leader, labels=("代拟发送私信", *recipients))
            assert {p["id"] for p in effect["recipients"]} == set(recipients)
            assert rec["recipients_count"] == len(recipients) and rec["delivery_state"] == "delivered"
            assert rec["message_id"] == result["message_id"] and not rec["immediate"]
            assert not rec["reply_received"] and not rec["business_resolved"] and not rec["shared_channel"]
            assert rec["order_reference"] == (ref if leader else None)
        else:
            request = dict(action="send", text=text, to=addresses, request_id=nonce())
            if leader:
                request["reference"] = ref
            rec = lab.api("direct", **request)
            assert rec == lab.api("direct", **request) and rec["status"] == "delivered"
        mid = rec["message_id"]
        envelope = lab.api("direct", action="get", message_id=mid)
        assert envelope["from"]["address"]["id"] == "0" and envelope["text"] == text
        assert [x["address"] for x in envelope["to"]] == addresses
        if leader:
            assert envelope["reference"]["source"] == ref and envelope["reference"]["state"] == order["state"]
        current, parties, shared = state()
        assert current == board and not shared
        actual = sorted((identities[who], read) for message, who, read in parties if message == mid)
        assert actual == [(agent, None) for agent in sorted(recipients)]
        lane.check(label, (actual, text, order["state"], [a["role"] for a in addresses]))

    direct("leader+reference", "请核对 Login 的范围", [LEAD], recipient_role="leader", order=order["id"])
    direct("two recipients", "明早同步进度", [LEAD, DEV], to=[LEAD, DEV])
    text = "今晚冻结分支"
    payload = dict(type="human_message", text=text)
    if lane.home:
        args = dict(audience="project", project="resident", text=text)
        _, result, rec = lane.plan("chat_message", f"在 resident 工程共享频道发消息：{text}", args, state,
                                   labels=("发送到共享工程频道", OTHER))
        assert rec["shared_channel"] and result["recipient"] == rec["recipient"] == OTHER
        assert not rec["reply_received"] and not rec["business_resolved"]
    else:
        request = dict(request_id=nonce(), payload=payload)
        rec = lab.request("projects/resident/messages", request, code=201)
        assert rec == lab.request("projects/resident/messages", request, code=201)
    current, private, shared = state()
    assert current == board and len(private) == 3 and not lane.engine.posts
    (message, submission, sender, project, recipient, body, read), = shared
    assert message == rec["message_id"] and submission == rec["submission_id"]
    assert (sender, project, recipient, json.loads(body), read) == ("0", "resident", OTHER, payload, None)
    lane.check("channel", (sender, project, recipient, json.loads(body), read))


def coordination(lane):
    def deny(*_):
        raise AssertionError("unexpected manager call")

    lab = lane.lab
    api = lane.api = lab.account(lane.stack, "desk", "0", "pi")
    api.RequestHandlerClass = Chat
    api.prompts, api.script = [], proposed
    manager, alternate, resume = lane.stack.enter_context(competing(lab, deny))
    lab.service("secretary", "desk")
    api.owner = lab.api("secretary", action="status")["agent_id"]
    assert view(lab)["status"] == "user" and not view(lab)["conflicts"]
    lane.terminal()

    def state():
        return lab.board(), lab.board("b")

    def preview():
        row, = lab.api("director", action="coordination.owner")["conflicts"]
        assert not row["manager_in_scope"] and row["agent"] == BUSY
        plan = lab.api("director", action="coordination.preview", problem=row["problem"])
        assert plan["runnable"] and plan["candidate"]["order"] == alternate
        assert plan["candidate"]["owner"] == B_LEAD and plan["candidate"]["project"] == "b"
        return plan

    active, before = state()
    blocked = before["orders"][1]["id"]
    assert active["orders"][0]["state"] == "RUNNING"
    assert before["orders"][1]["owner"] == BUSY
    for action, text, labels in (
        ("wait", "先让他忙完，保持原排期", (BUSY, "执行中")),
        ("staff", "用 member 账号给 b 补个闲人", ("增援一人", "member")),
        ("move", "让 b 里能独立做的事先做", ("Independent B", "Check B", B_LEAD)),
    ):
        review = preview()
        assert review["candidate"]["before"] == blocked
        if lane.home:
            params = dict(action=action)
            if action != "wait":
                params["project"] = "b"
            if action == "staff":
                params["profile"] = "member"
            effect, rec, done = lane.plan("chat_coordination", text, params, state, reject=action == "move",
                                          labels=labels)
            if action == "staff":
                person, = effect["people"]
                assert person["id"] == MGR and rec["joined"] == 1, (person["id"], rec)
                assert effect["coordination"]["review_id"] == review["review_id"]
            else:
                assert rec["agent"] == BUSY and not rec["new_execution_authority"] and not rec["priority_changed"]
                assert done["review_id"] == review["review_id"]
                if action == "wait":
                    assert rec["status"] == "waiting"
                else:
                    assert rec["status"] == "applied" and rec["order"] == alternate and rec["before"] == blocked
        elif action == "staff":
            # The manual coordination menu takes the user to project staffing.
            seat = dict(agent=MGR, harness="pi", profile_id="member", revision=1)
            scope = dict(action="staffing", project="b", expected_instance=before["instance"])
            spec = dict(scope, plan=dict(kind="team", add=[seat]))
            staff = lab.api("secretary", step="preview", **spec)
            req = dict(spec, step="apply", request_id=nonce(), review_id=staff["review_id"])
            rec = lab.api("secretary", **req)
            assert rec == lab.api("secretary", **req) == lab.api(
                "secretary", **scope, step="receipt", request_id=req["request_id"])
            assert rec["added"] == [MGR] and rec["leader"] == B_LEAD
        elif action == "move":
            rec = lab.api("director", action="coordination.move", request_id=nonce(),
                          **fields(review, "review_id", "problem"))
            assert rec["actor"] == "0" and rec["candidate"] == review["candidate"] and rec["status"] == "applied"
        # Manual wait only displays the live review. No director decision is written.
        current, b = state()
        assert current == active and not manager.calls and view(lab)["status"] == "user"
        assert b["priority"] == before["priority"] and b["leader"] == B_LEAD
        if action == "wait":
            assert b == before
        else:
            assert set(b["seats"]) == {BUSY, B_LEAD, MGR} and b["seats"][MGR]["profile_id"] == "member"
        ids = [item["id"] for item in b["orders"]]
        assert ids[1:] == ([alternate, blocked] if action == "move" else [blocked, alternate])
        assert next(o for o in b["orders"] if o["id"] == blocked)["owner"] == BUSY
        lane.check(action, (b["priority"], b["leader"], b["automatic"],
                            sorted((agent, seat["profile_id"]) for agent, seat in b["seats"].items()),
                            [fields(o, "owner", "state", "outcome") for o in b["orders"]]))
    lab.write("b", action="automatic", on=False)
    resume.set()
    lab.until(lab.board, lambda b: b["orders"][0]["state"] == "SUBMITTED", timeout=35)


def briefing(lane):
    lane.start()
    lab, uid = lane.lab, lane.uid
    lab.new_project("b")

    def secretary(action, **args):
        return lab.api("secretary", action=action, **args)

    def get(action):
        return secretary(action, project="a")

    def access(enabled):
        secretary("access", project="a", instance=uid, enabled=enabled, version=secretary("status")["version"])

    def state():
        return (lab.board(), get("briefing.settings"), get("subscriptions")["subscriptions"],
                get("matters")["matters"], secretary("briefing.get").get("read_ms"))

    def step(op, prompt, **params):
        args = dict(project="a", action=op, **params)
        if lane.home:
            effect, result, rec = lane.plan("chat_briefing", prompt, args, state, reject=op == "track",
                                           labels=("共享内容",) if "text" in args else ())
            assert effect["target"]["instance"] == result["instance"] == uid
            assert rec["action"] == op and rec["project"] == "a"
            assert not rec["marks_read"] and not rec["work_order_changed"] and not rec["business_resolved"]
            assert result["after"] == rec["after"]
            saved = rec["after"]
        else:
            if op in ("revise", "finish", "cancel"):
                args.pop("project")
            if op == "set":
                args.update(action="briefing.set", expected_instance=uid,
                            **fields(get("briefing.settings"), "version", "policy_version"))
            if op == "track_order":
                args.update(action="briefing.track", event_id=entry["event_id"], expected_instance=uid)
            else:
                args["request_id"] = nonce()
            saved = rec = secretary(**args)
            assert secretary(**args) == rec
        b, settings, subscriptions, matters, read = state()
        assert b == board and not read
        if op == "set":
            keys = ("enabled", "version", "granted")
            assert settings["enabled"] == params["enabled"]
            assert fields(saved, *keys) == fields(settings, *keys)
            lane.check(op, fields(saved, *keys))
        elif op == "subscribe":
            row, = subscriptions
            assert fields(row, *params) == fields(saved, *params) == params
            assert bool(row["next_ms"]) == params["enabled"]
            lane.check(op, fields(row, *params))
        else:
            matter = next(m for m in matters if m["matter_id"] == rec["matter_id"])
            assert matter["instance"] == uid and matter["state"] == saved["state"]
            if "matter_id" in params:
                assert matter["matter_id"] == params["matter_id"] and matter["revision"] == params["revision"] + 1
            if op != "track_order" or lane.home:
                assert matter["revision"] == saved["revision"]
            if op == "track_order":
                assert matter["order_id"] == order["id"] and rec["order_id"] == order["id"]
            if "text" in params:
                assert matter["goal"] == params["text"] and matter["next"] == params["next"]
            lane.check(op, (len(matters), fields(matter, "goal", "next", "waiting_for", "state", "revision",
                                               "due_ms", "timezone"), bool(matter["order_id"])))
            return matter

    def lookup(view, prompt):
        def script(api, messages, names):
            assert "chat_lookup" in str(names) and "OTHER-SCOPE" not in str(messages)
            items = parse_tool_msgs(messages)
            result = items[-1] if items else model_input(messages).get("continuation")
            if not result:
                return "chat_lookup", dict(project="a", view=view)
            api.result = result
            return "CHECKED-" + view

        lane.api.script = script
        lane.tty.say(prompt)
        lane.tty.wait("读取许可", timeout=30)
        lane.tty.keys("1", "Enter")
        lane.tty.wait("CHECKED-" + view, absent=("正在回复",), timeout=35)
        lane.api.script = proposed
        assert lane.api.result["topic"] == view
        return lane.api.result

    access(True)
    secretary("track", project="b", text="OTHER-SCOPE", request_id=nonce())
    other = secretary("matters", project="b")
    board = lab.board()
    lane.terminal()
    step("set", "开启 a 的上线简报", enabled=True)
    daily = dict(kind="daily", minute=480, timezone="UTC+08:00")
    step("subscribe", "订阅 a 的日报，东八区上午八点", enabled=True, **daily)
    item = step("track", "a 项目共享跟踪发票，等开发提交。私下备注 PRIVATE-ONLY", text="发票",
                next="提交", waiting_for=DEV)
    assert item["waiting_for"] == DEV and item["state"] == "waiting_member"
    if lane.home:
        data = lookup("tracking", "核对 a 的订阅和共享跟踪")
        assert data["items"][0]["matter_id"] == item["matter_id"] and data["total"] == 1
        assert fields(data["subscriptions"][0], *daily) == daily
    assert "PRIVATE-ONLY" not in str(get("messages"))
    changed = step("revise", "a 的发票改成报销，下一步审核", text="报销", next="审核",
                   **fields(item, "matter_id", "revision"))
    assert step("cancel", "取消 a 的报销跟踪", **fields(changed, "matter_id", "revision"))["state"] == "cancelled"
    step("subscribe", "取消 a 的日报订阅", enabled=False, **daily)

    # Start the same real offline interval on both sides, without synthesizing timestamps.
    if lane.home:
        quit_client(lane.tty)
    else:
        session = nonce() + nonce()
        secretary("presence.open", session=session, client="terminal")
        secretary("presence.close", session=session)
    lab.write(action="create", dispatch_intent="hold", outcome="Check login", scope="Login", acceptance="Test")
    board = lab.board()
    order, = board["orders"]
    time.sleep(13)
    if lane.home:
        lane.terminal()
        lane.tty.wait("查看上线简报")
    else:
        secretary("presence.open", session=session, client="terminal")
    latest = secretary("briefing.get")
    assert latest["id"] and not latest["read_ms"]
    entry, = latest["items"]
    assert entry["object"] == order["id"] and entry["current"]["version"] == order["version"]
    if lane.home:
        page = lookup("briefing", "看看 a 最近的上线简报")
        assert page["briefing"] == latest["id"]
        row, = page["items"]
        assert row["id"] == order["id"] and row["title"] == order["outcome"]
        assert not any(k in str(page) for k in ("event_id", "read_ms", "delivered_ms"))
    assert not secretary("briefing.get")["read_ms"]
    lane.check("briefing.get", fields(entry["current"], "outcome", "version", "phase"))
    tracking = step("track_order", "将 a 上线简报里的登录工单纳入跟踪", briefing_id=latest["id"],
                    order_id=order["id"], version=order["version"])
    closed = step("finish", "把 a 的登录工单跟踪办结", **fields(tracking, "matter_id", "revision"))
    assert closed["state"] == "done" and lab.board() == board
    if lane.home:
        lane.tty.keys("C-b")
        lane.tty.wait("Check login")
        lane.tty.keys("Escape")
    else:
        secretary("briefing.read", session=session, briefing_id=latest["id"])
    read = lab.until(lambda: secretary("briefing.get"), lambda r: r.get("read_ms"), timeout=8)
    assert read["id"] == latest["id"] and lab.board() == board and secretary("matters", project="b") == other
    lane.check("briefing.read", (bool(read["read_ms"]), closed["state"], order["state"]))


def restrictions(lane):
    lane.start()
    lane.terminal()
    lab = lane.lab

    def settings():
        return lab.api("secretary", action="briefing.settings", project="a")

    for enabled in (True, False):
        version = lab.api("secretary", action="status")["version"]
        lab.api("secretary", action="access", project="a", instance=lane.uid, version=version, enabled=enabled)
        assert settings()["granted"] == enabled
    before = settings()
    if lane.home:
        lane.api.tool = "chat_briefing"
        send(lane.api, lane.tty, "把 a 的上线简报打开", action="set", project="a", enabled=True)
        lane.tty.wait("TOOL-RESULT", absent=("正在回复",), timeout=35)
        assert "secretary_authority_changed" in lane.api.last_error, lane.api.last_error
        assert not turns(lab)["pending"]
    else:
        response = lab.request("secretary", dict(action="briefing.set", enabled=True, expected_instance=lane.uid,
                               request_id=nonce(), **fields(before, "project", "version", "policy_version")), code=409)
        assert response["error"] == "secretary_authority_changed"
    assert settings() == before and not before["enabled"]
    lane.check("revoked access", fields(before, "enabled", "granted"))


def plans_off():
    def disabled(api, messages, names):
        assert any(name.endswith("chat_lookup") for name in names)
        assert not any(name.endswith(("chat_message", "chat_meeting", "chat_briefing", "chat_coordination",
                                     "chat_inquiry")) for name in names)
        return "PLANS-OFF"

    with ExitStack() as stack:
        lane = Lane(stack, True)
        lab = lane.lab
        lab.env["MPA_CHAT_PLANS"] = "off"
        lane.start()
        lane.terminal()
        lane.api.script = disabled
        before = lab.board()
        lane.tty.say("给 a 的负责人发消息，约他开会，开启简报并给项目增援一人")
        lane.tty.wait("PLANS-OFF", absent=("正在回复",), timeout=35)
        page = turns(lab)
        assert not page["pending"] and not page["items"][-1].get("calls")
        assert not lab.api("direct", action="list")["items"]
        assert not lab.api("secretary", action="briefing.settings", project="a")["enabled"]
        assert not lab.work(action="meeting.list", expected_instance=lane.uid)["items"]
        assert lab.board() == before and not lane.engine.posts
        print("plans disabled: no communication plan tools, approvals, calls or business changes")


def run(scenario):
    traces = []
    for home in (False, True):
        print(scenario.__name__, "home" if home else "manual")
        with ExitStack() as stack:
            lane = Lane(stack, home)
            scenario(lane)
            traces.append(lane.trace)
    assert traces[0] and len(traces[0]) == len(traces[1])
    for expected, actual in zip(*traces):
        assert expected == actual, (expected, actual)
    print(scenario.__name__, "matched", [k for k, _ in traces[0]])


if __name__ == "__main__":
    cases = {fn.__name__: fn for fn in (meetings, restrictions, briefing, coordination, messages,)}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", nargs="?", choices=cases)
    choice = parser.parse_args().case
    if choice in (None, "restrictions"):
        plans_off()
    for test in ([cases[choice]] if choice else cases.values()):
        run(test)
