"""M70 V12 O44–46. User 0 via local Admin API vs default mpa home, loopback Pi."""
import argparse

from briefing_presence import quit_client
from communication_parity import fields, run
from messages_meetings_chat import database, parse_tool_msgs
from personal_tools import model_input, turns
from roadmap_lab import nonce


GOAL = dict(action="create", project="a", dispatch="register", outcome="Review login",
            scope="Account", acceptance="Tests", verification="Run tests")


def script(api, messages, names):
    """Drive the identical proposal or read in both lanes. Never decide for the user."""
    assert any(name.endswith(api.tool) for name in names)
    values = parse_tool_msgs(messages)
    continuation = model_input(messages).get("continuation") or {}
    if not values and (not continuation or continuation.get("change")):
        return api.tool, api.params
    if api.repeat and not values:
        return api.tool, api.params
    api.results = ([continuation] if continuation else []) + values
    return api.tag


class Control:
    def __init__(self, lane):
        lane.start()
        lane.terminal()
        self.lane, self.lab, self.api = lane, lane.lab, lane.api
        self.tty = getattr(lane, "tty", None)
        self.api.script = script
        self.lab.write(action="create", outcome="ORIGINAL", scope="s", acceptance="a")
        self.before = self.lab.board()
        self.order, = self.before["orders"]
        self.count = 0

    def send(self, text, tool, *, repeat=False, **params):
        self.count += 1
        self.api.tag = f"CONFIRMED-{self.count:02d}"
        self.api.tool, self.api.params, self.api.repeat = tool, params, repeat
        self.api.results = []
        if self.tty:
            self.tty.say(text)
        else:
            page = turns(self.lab)
            self.lab.api("secretary", action="personal.send", request_id=nonce(), text=text,
                         to=page["peer"]["address"], fingerprint=page["model"]["fingerprint"])
        self.text = text

    def inspect(self, req):
        return self.lab.api("secretary", action="personal.request", id=req["id"])

    def prompt(self, kind, label):
        if self.tty:
            self.tty.wait(label, timeout=35)
        page = self.lab.until(lambda: turns(self.lab),
                              lambda p: any(r["state"] == "pending" and r["kind"] == kind
                                            for r in p["pending"]), timeout=35)
        req, = [r for r in page["pending"] if r["state"] == "pending" and r["kind"] == kind]
        assert req["requester"]["id"] == self.api.owner
        return req

    def decide(self, req, action, *keys, **values):
        payload = dict(action="personal.decide", **fields(req, "id", "revision"), decision=action, **values)
        if action == "approve":
            payload["review_id"] = req["review_id"]
        if self.tty:
            self.tty.keys(*keys)
            if action == "edit":
                self.tty.paste(values["text"])
                self.tty.keys("Enter")
        else:
            self.lab.api("secretary", **payload)
        state = dict(answer="answered", once="allowed_once", session="allowed_session", approve="done",
                     defer="deferred", cancel="cancelled", deny="denied", edit="superseded")[action]
        saved = self.lab.until(lambda: self.inspect(req), lambda r: r["state"] == state, timeout=30)
        if action != "defer":
            assert saved["decision"]["decision"] == action
            replay = self.lab.api("secretary", **payload)
            assert replay["replay"] and replay["state"] == state
        if self.tty and action in ("defer", "deny", "cancel"):
            self.tty.wait(dict(defer="已暂缓", deny="已拒绝", cancel="已取消")[action])
        self.lane.check(action, (req["kind"], req["revision"], state))
        return saved

    def finish(self, *, active=False):
        if self.tty and not active:
            self.tty.wait(self.api.tag, absent=("正在回复",), timeout=35)
        page = self.lab.until(lambda: turns(self.lab), lambda p: p["items"] and
                              p["items"][-1].get("answer") == self.api.tag, timeout=35)
        turn = page["items"][-1]
        assert turn["status"] == "done" and turn["text"] == self.text
        assert bool(page["pending"]) == active
        assert self.api.results and not self.lane.engine.posts
        print("  verified", self.api.tool, self.api.params.get("action") or self.api.params.get("view", ""))
        return self.api.results[-1]

    def follow(self, action, text, *, active=False, **params):
        before = self.lab.board()
        self.send(text, "chat_follow", action=action, project="a", **params)
        result = self.finish(active=active)
        assert self.lab.board() == before
        self.lane.check("follow." + action, (result["state"], result.get("status"), result.get("reason")))
        return result

    def matters(self):
        with database(self.lab) as db:
            return db.execute("""SELECT id,project,state,revision,source_turn,request_id
                                 FROM chat_open_matters ORDER BY seq""").fetchall()


def follow(lane):
    ctrl = Control(lane)
    lab = ctrl.lab
    ctrl.send("给 a 登记一个登录审核目标", "chat_goal", **GOAL)
    approved = ctrl.prompt("plan", "方案核对")
    assert lab.board() == ctrl.before
    saved = ctrl.decide(approved, "approve", "1", "Enter")
    ctrl.finish()
    board = lab.board()
    original, created = board["orders"]
    assert original == ctrl.order and created["outcome"] == GOAL["outcome"]
    assert saved["receipt"]["result"]["goal"] == created["id"] and not board["automatic"]
    status = ctrl.follow("status", "核对 a 刚才登记的目标办成了没有", request=approved["id"])
    assert status["result"] == saved["receipt"]["result"] and not status["current_state_changed"]
    assert status["unified_state"] == "completed" and status["available_actions"] == ["status"]
    lane.check("completed", fields(status, "category", "unified_state", "completed", "current_state_changed"))
    blocked = ctrl.follow("withdraw", "撤回 a 原来的登记申请", request=approved["id"])
    assert blocked["state"] == "unavailable" and blocked["reason"] == "already_completed"

    ctrl.send("把 a 的 ORIGINAL 工单取消", "chat_order", action="cancel", project="a", order=original["id"])
    request = ctrl.prompt("plan", "方案核对")
    assert request["tool"] == "chat_order" and original["id"] in str(request["effect"])
    for action, text in [("continue", "把 a 的撤单申请找出来接着办"), ("withdraw", "我想撤回 a 的撤单申请")]:
        ctrl.decide(request, "defer", "Escape")
        reopened = ctrl.follow(action, text, request=request["id"], revision=request["revision"], active=True)
        assert reopened["state"] == "pending_decision" and reopened["request"] == request["id"]
        assert reopened["action"] == action
        if ctrl.tty and "方案核对" not in ctrl.tty.run("capture-pane", "-p"):
            ctrl.tty.keys("C-o")
        current = ctrl.prompt("plan", "方案核对")
        assert current["id"] == request["id"] and current["review_id"] == request["review_id"]
        assert lab.board() == board
    ctrl.decide(request, "cancel", "x")
    withdrawn = ctrl.follow("status", "核对撤单申请的状态", request=request["id"])
    assert withdrawn["status"] == "cancelled" and withdrawn["unified_state"] == "withdrawn"
    assert withdrawn["completed"] == 0 and ctrl.inspect(approved)["receipt"] == saved["receipt"]
    assert lab.board() == board and not turns(lab)["pending"]
    lane.check("unchanged orders", [fields(o, "state", "outcome", "version") for o in board["orders"]])


def questions(lane):
    ctrl = Control(lane)
    lab = ctrl.lab
    options = ["登录", "报表", "通知"]
    for multi, chosen in [(False, [2]), (True, [1, 3]), (False, [])]:
        ctrl.send("先确认我感兴趣的方向", "chat_question", question="查看哪些模块？", choices=options,
                  recommended=2, multiple=multi)
        req = ctrl.prompt("question", "查看哪些模块")
        assert req["choices"] == options and req["recommended"] == 2
        if not chosen:
            ctrl.decide(req, "cancel", "x")
            late = dict(action="personal.decide", **fields(req, "id", "revision"), decision="answer", choices=[1])
            lab.request("secretary", late, code=409)
            assert ctrl.inspect(req)["state"] == "cancelled"
        else:
            wrong = dict(action="personal.decide", id=req["id"], revision=req["revision"] + 1,
                         decision="answer", choices=chosen)
            assert lab.request("secretary", wrong, code=409)["error"] == "stale_chat_request"
            assert ctrl.inspect(req)["state"] == "pending"
            ctrl.decide(req, "answer", *map(str, chosen), "Enter", choices=chosen)
            result = ctrl.finish()
            assert result["state"] == "answered" and result["choices"] == [options[i - 1] for i in chosen]
            lane.check("selections", result["choices"])
        assert not turns(lab)["pending"] and lab.board() == ctrl.before

    def ask(text, repeat=False):
        ctrl.send(text, "chat_lookup", view="progress", project="a", repeat=repeat)
        return ctrl.prompt("permission", "读取许可")

    once = ask("查 a 的工单进度", repeat=True)
    assert "ORIGINAL" not in str(ctrl.api.prompts)
    ctrl.decide(once, "once", "1", "Enter")
    again = ctrl.finish()
    first, duplicate = ctrl.api.results
    assert first["state"] == "verified" and "ORIGINAL" in str(first)
    assert duplicate == again and again["reused"] and again["no_new_information"] and "ORIGINAL" not in str(again)
    assert turns(lab)["items"][-1]["starts"] == 2
    session = ask("重新查 a 的工单进度")
    assert session["id"] != once["id"] and session["session_allowed"]
    ctrl.decide(session, "session", "2", "Enter")
    assert "ORIGINAL" in str(ctrl.finish())
    ctrl.send("再核实一遍 a 的进度", "chat_lookup", view="progress", project="a")
    assert "ORIGINAL" in str(ctrl.finish()) and turns(lab)["items"][-1]["starts"] == 1
    if ctrl.tty:
        ctrl.tty.say("/revoke")
        ctrl.tty.wait("已撤权")
    else:
        lab.api("secretary", action="personal.revoke", session=turns(lab)["session"])
    assert ctrl.inspect(session)["state"] == "revoked"
    deny = ask("撤权后再查 a 的进度")
    ctrl.decide(deny, "deny", "n")
    for request in (once, deny):
        proof = lab.api("secretary", action="personal.evidence", request_id=request["turn"],
                        call_id=request["call_id"], to=turns(lab)["peer"]["address"])
        assert proof["request"]["id"] == request["id"]
        assert ("ORIGINAL" in str(proof.get("result"))) == (request == once)
        lane.check("saved evidence", fields(proof["request"], "state", "kind", "revision"))
    assert not turns(lab)["pending"] and lab.board() == ctrl.before


def history(lane):
    ctrl = Control(lane)
    lab = ctrl.lab
    lab.new_project("b")
    lab.write("b", action="join", agent=ctrl.before["leader"], harness="pi", profile_id="engineering", revision=1)
    lab.write("b", action="leader", agent=ctrl.before["leader"])
    other = lab.board("b")
    failed = {}
    for project in ("b", "a"):
        ctrl.send(f"给 {project} 新招一位使用指定型号的开发人员", "chat_staffing", project=project, mode="hire",
                  count=1, harness="pi", model="fixture/unavailable")
        result = ctrl.finish()
        assert result["state"] == "unavailable" and result["reason"] == "no_compatible_profile"
        failed[project] = result["matter_id"]
    source = turns(lab)["items"][-1]
    before = ctrl.matters()
    assert len(before) == 2 and failed["a"] != failed["b"]
    if ctrl.tty:
        quit_client(ctrl.tty)
    lane.api.process.terminate()
    lane.api.process.wait(timeout=15)
    lane.stack.enter_context(lab.serve())
    lane.terminal()
    ctrl.tty = getattr(lane, "tty", None)
    assert ctrl.matters() == before
    page = ctrl.follow("matters", "重启后查查 a 未办完的申请", status="open")
    item, = page["open"]
    assert item["matter_id"] == failed["a"] and item["source_turn"] == source["request_id"]
    assert item["project"] == "a" and item["last_reason"] == "no_compatible_profile"
    target = fields(item, "matter_id", "revision")
    mismatch = ctrl.follow("continue", "接着看 a 的未办事项", matter_id=failed["b"])
    assert mismatch["state"] == "unavailable" and mismatch["reason"] == "conflicting_follow_scope"
    assert ctrl.matters() == before
    continued = ctrl.follow("continue", "接着看 a 那次没办成的招聘", **target)
    assert continued["matter"]["source_turn"] == source["request_id"]
    assert continued["matter"]["constraints"]["harness"] == "pi"
    ctrl.send("回找 a 那次招聘的原话和依据", "chat_lookup", view="history", turn=source["request_id"])
    history_page = ctrl.finish()
    historical, = history_page["items"]
    assert historical["turn"] == source["request_id"] and historical["user"] == source["text"]
    assert historical["reply"] is None and historical["reply_withheld"] == "verifiable_references_only"
    assert historical["calls"] and failed["b"] not in str(history_page)
    lane.check("history", fields(historical, "user", "status", "reply_withheld"))
    for matter, revision in [(failed["b"], 1), (failed["a"], item["revision"] + 1)]:
        ctrl.send("关闭 a 的未办事项", "chat_follow", action="dismiss", project="a",
                  matter_id=matter, revision=revision)
        rejected = ctrl.finish()
        assert rejected.get("status") != "cancelled" and ctrl.matters() == before
        assert lab.board() == ctrl.before and lab.board("b") == other
    lane.check("refused cross-project and stale dismiss", len(before))
    dismissed = ctrl.follow("dismiss", "关闭 a 的这条未办招聘事项", **target)
    assert dismissed["status"] == "cancelled" and dismissed["revision"] == item["revision"] + 1
    closed = ctrl.follow("matters", "查 a 已关闭的未批事项", status="cancelled")
    entry, = closed["closed"]
    assert entry["matter_id"] == item["matter_id"] and entry["available_actions"] == ["status"]
    after = ctrl.matters()
    assert after[1][:4] == (failed["a"], "a", "cancelled", dismissed["revision"])
    assert after[:1] == before[:1] and not turns(lab)["pending"]
    assert lab.board() == ctrl.before and lab.board("b") == other
    lane.check("durable matters", [row[1:4] for row in after])


def intent(lane):
    ctrl = Control(lane)
    lab = ctrl.lab
    for text in ("老板问『能不能马上建个新目标』，我转述一下", "如果再加一个目标排期会怎样？",
                 "我只是讨论再加一个目标的利弊", "先不要建目标，停在这里"):
        # Deliberately request a write despite the wording. No approval card should exist.
        ctrl.send(text, "chat_goal", **GOAL)
        result = ctrl.finish()
        turn = turns(lab)["items"][-1]
        assert result["disposition"] and turn["calls"][-1]["state"] == "blocked_by_turn_intent"
        assert not turn.get("business") and not ctrl.matters() and lab.board() == ctrl.before
        lane.check("blocked", result["disposition"])

    ctrl.send("给 a 项目登记登录审核目标", "chat_goal", **GOAL)
    old = ctrl.prompt("plan", "方案核对")
    revised = dict(GOAL, outcome="Review reports", scope="Reports")
    ctrl.api.params = revised
    ctrl.decide(old, "edit", "2", "Enter", text="把登录审核换成报表审核")
    new = ctrl.prompt("plan", "方案核对")
    assert new["id"] != old["id"] and new["revision"] > old["revision"]
    assert new["effect"]["order"]["outcome"] == revised["outcome"]
    assert old["effect"]["order"]["outcome"] == GOAL["outcome"]
    assert lab.board() == ctrl.before
    lab.request("secretary", dict(action="personal.decide", decision="approve",
                **fields(old, "id", "revision", "review_id")), code=409)
    assert ctrl.inspect(new)["state"] == "pending" and lab.board() == ctrl.before
    ctrl.decide(new, "deny", "n")
    assert not turns(lab)["pending"] and lab.board() == ctrl.before
    lane.check("edited and refused", (new["effect"]["order"]["outcome"], ctrl.inspect(old)["state"]))


def discussion(lane):
    ctrl = Control(lane)
    ctrl.send("我只想讨论再加一个目标的利弊", "chat_goal", **GOAL)
    page = ctrl.lab.until(lambda: turns(ctrl.lab), lambda p: p["items"] and
                          p["items"][-1]["status"] in ("done", "waiting"), timeout=35)
    turn = page["items"][-1]
    assert ctrl.lab.board() == ctrl.before
    assert not page["pending"], (turn["turn_intent"], [(r["tool"], r["kind"]) for r in page["pending"]])
    assert ctrl.finish()["disposition"] == "discussion_only" and not ctrl.matters()
    lane.check("discussion", turn["calls"][-1]["state"])


if __name__ == "__main__":
    standalone = (questions, follow, history, intent)
    cases = {fn.__name__: fn for fn in (*standalone, discussion)}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", nargs="?", choices=cases,
                        help="discussion requires the scoped intent fix in #241 and runs separately")
    choice = parser.parse_args().case
    for test in ([cases[choice]] if choice else standalone):
        run(test)
