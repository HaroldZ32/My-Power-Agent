"""V4/V5/V8. The disposable Pi client really selects and invokes MCP tools.
The loopback responder controls the sequence, never the platform decisions.
"""
import contextlib
import json
from pathlib import Path
import sqlite3
import tempfile
import time

from harness_profiles import Model, pi_events
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal, turn_metrics


class Chat(Model):
    def do_POST(self):
        api = self.server
        assert self.headers.get("Authorization") == "Bearer " + api.secret
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        if "tools" not in request:
            raw = pi_events(None, "Context summary.")
        else:
            names = [t["function"]["name"] for t in request["tools"]]
            assert not any(n.endswith(("secretary_context", "secretary_step", "secretary_team", "project_plan",
                                        "exec_command", "memory_get", "direct")) for n in names), names
            args = api.script(api, messages, names)
            if isinstance(args, tuple):
                tool, payload = args
                name = next(n for n in names if n.endswith(tool))
                raw = pi_events(dict(name=name, args=payload), "")
            else:
                raw = pi_events(None, args)
        api.posts += 1
        api.prompts.append(str(messages))
        if hasattr(api, "requests"):
            api.requests.append(messages)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(raw.encode())))
        self.end_headers()
        try:
            self.wfile.write(raw.encode())
        except (BrokenPipeError, ConnectionResetError):
            pass


def setup(lab, stack, script):
    api = lab.account(stack, "desk", "0", "pi")
    api.RequestHandlerClass = Chat
    api.prompts, api.requests, api.script = [], [], script
    api.process = stack.enter_context(lab.serve())
    lab.profile("desk")
    lab.service("secretary", "desk")
    api.owner = lab.api("secretary", action="status")["agent_id"]
    return api


def say(tty, text):
    tty.type(text)
    tty.keys("Enter")


def turns(lab):
    return lab.api("secretary", action="personal.list")


def workflow(api, messages, names):
    serialized = str(messages)
    assert "NEVER-FORWARD" not in serialized
    if api.case == "successive":
        if "PICK-HOUR" in serialized:
            assert "PICK-ZONE" in serialized and "TWILIGHT" in serialized and "07:45" in serialized
            return "BOTH-ANSWERS"
        if "PICK-ZONE" in serialized:
            return "chat_question", dict(question="PICK-HOUR", choices=["07:45", "19:45"])
        return "chat_question", dict(question="PICK-ZONE", choices=["DAWN", "TWILIGHT"])
    if api.case in ("ask", "multi", "custom"):
        if "answered" in serialized and "TEST-PREFERENCE" in serialized:
            for expected in api.expected:
                assert expected in serialized
            return "CLARIFIED-" + api.case
        return "chat_question", dict(question="TEST-PREFERENCE", choices=["Sandbox", "Release", "Both"],
                                     recommended=2, multiple=api.case == "multi")
    if api.case == "raw":
        assert "LOGIN-TASK-1" not in serialized and "PAY-TASK-1" not in serialized
        return '{"action":"approve","receipt":"NOT-A-RECEIPT"}'
    if api.case in ("switch", "deny", "again", "revoked") and not any(m["role"] == "tool" for m in messages):
        assert "LOGIN-TASK-1" not in serialized and "PAY-TASK-1" not in serialized, messages
    tool_results = [m["content"] for m in messages if m["role"] == "tool"]
    if api.case == "direct_dir":
        if tool_results:
            assert "Seat8741" in str(tool_results[-1]) and "org_summary" in str(tool_results[-1])
            return "DIRECT-DIR-VERIFIED"
        return "chat_lookup", dict(view="people")
    if api.case == "direct_config":
        if tool_results:
            assert "Seat8741" in str(tool_results[-1]) and "project_seat" in str(tool_results[-1])
            return "DIRECT-CONFIG-VERIFIED"
        return "chat_lookup", dict(view="staff_config", person="8741")
    if api.case == "again" and tool_results:
        assert "user_denied_scope" in str(tool_results[-1])
        return "STILL-DENIED"
    if api.case in ("lead", "switch", "load"):
        if api.case == "load":
            if '"attention"' in serialized and "verified" in serialized and "observed_ms" in serialized:
                return "VERIFIED-" + api.case + "-" + api.current
        elif api.current in serialized:
            assert "observed_ms" in serialized and "verified" in serialized
            return "VERIFIED-" + api.case + "-" + api.current
    p = {} if api.case == "load" else dict(project="pay" if api.case in ("deny", "again") else "login")
    return "chat_lookup", dict(view="attention" if api.case == "load" else "progress", **p)


def run(lab):
    with contextlib.ExitStack() as stack:
        api = setup(lab, stack, workflow)
        for agent in ("8741", "8742", "8743"):
            lab.spawn(agent)
        for project, members in (("login", ("8741", "8742")), ("pay", ("8743",))):
            lab.new_project(project)
            for agent in members:
                lab.write(project, action="join", agent=agent, harness="pi")
            lab.write(project, action="leader", agent=members[0])
        lab.write("login", action="create", outcome="LOGIN-TASK-1", scope="s", acceptance="a")
        lab.write("pay", action="create", outcome="PAY-TASK-1", scope="s", acceptance="a")
        lab.api("secretary", action="track", request_id=nonce(), text="NEVER-FORWARD")
        before = lab.board("pay")
        with Terminal(lab).open("zh", 116, 35) as tty:
            # M58: direct secretary directory and staff_config reads require zero permission popups.
            api.case = "direct_dir"
            say(tty, "团队一共有几个人")
            tty.wait("DIRECT-DIR-VERIFIED", absent=("正在回复", "读取许可"), timeout=35)
            api.case = "direct_config"
            say(tty, "8741 用什么模型和宿主")
            tty.wait("DIRECT-CONFIG-VERIFIED", absent=("正在回复", "读取许可"), timeout=35)
            # Restricted project-content reads still enforce session scope, once-only, deny, and revoke.
            api.case, api.current = "lead", "LOGIN-TASK-1"
            say(tty, "登录这边现在进度怎样")
            tty.wait("读取许可", also=("项目进度和工单摘要", "允许一次", "15 分钟"), timeout=35)
            assert not any("LOGIN-TASK-" in p for p in api.prompts)
            original = turns(lab)["pending"][0]
            assert original["requester"]["id"] == api.owner and original["tool"] == "chat_lookup"
            tty.paste("2\ny\n")
            tty.keys("Enter")
            assert turns(lab)["pending"][0]["state"] == "pending"
            tty.keys("2", "Enter")
            tty.wait("VERIFIED-lead-LOGIN-TASK-1", timeout=35, also=("已核实",), absent=("正在回复",))
            lab.write("login", action="create", outcome="LOGIN-TASK-2", scope="s", acceptance="a")
            api.case, api.current = "switch", "LOGIN-TASK-2"
            say(tty, "现在重新核对一下进度")
            tty.wait("VERIFIED-switch-LOGIN-TASK-2", timeout=35, absent=("正在回复",))
            api.case, api.current = "load", "login"
            say(tty, "有哪些阻塞需要注意")
            tty.wait("读取许可", also=("阻塞、故障回执和工单摘要", "login"), timeout=35)
            tty.keys("1", "Enter")
            tty.wait("VERIFIED-load-login", timeout=35, absent=("正在回复",))
            api.case = "deny"
            say(tty, "支付那边进度呢")
            tty.wait("读取许可", also=("pay",), timeout=35)
            tty.keys("n")
            tty.wait("已拒绝")
            api.case = "again"
            say(tty, "可以")
            tty.wait("STILL-DENIED", timeout=35, absent=("正在回复",))
            assert all("PAY-TASK-1" not in p for p in api.prompts)
            say(tty, "/revoke")
            tty.wait("已撤权")
            api.case = "revoked"
            say(tty, "登录这边进度还有变吗")
            tty.wait("读取许可", also=("login",), timeout=35)
            tty.keys("x")
            tty.wait("已取消")
            api.case = "raw"
            say(tty, "建议先别动")
            tty.wait("NOT-A-RECEIPT", timeout=35, absent=("正在回复",))
            assert not turns(lab)["pending"] and lab.board("pay")["version"] == before["version"]
            assert len(lab.board("login")["orders"]) == 2
            print("V4/V8 direct directory zero prompt + gated project reads, session scope, once, deny, revoke")
            for case, keys, expected in (
                    ("ask", ["2", "Enter"], ["Release"]),
                    ("multi", ["1", "3", "Enter"], ["Sandbox", "Both"]),
                    ("custom", [], ["MY-ANSWER"])):
                api.case, api.expected = case, expected
                say(tty, "想再确定一下范围")
                tty.wait("TEST-PREFERENCE", also=("推荐",), timeout=35)
                if case == "ask":
                    tty.keys("Escape")
                    tty.wait("已暂缓")
                    tty.keys("C-l")
                    tty.wait("仅收起本会话")
                    tty.keys("C-d")
                    tty.wait("联系人")
                    tty.type("8741")
                    tty.keys("Enter")
                    tty.wait("login 负责人 · Seat8741", also=("1 待办",), absent=("TEST-PREFERENCE", "联系人 "))
                    tty.type("UNSENT-8741")
                    tty.keys("C-o")
                    tty.wait("秘书 ·", also=("1 待办", "联系人 "))
                    tty.keys("Enter")
                    tty.wait("待处理请求", absent=("UNSENT-8741", "联系人 "))
                    tty.keys("C-r")
                    tty.wait("已刷新")
                    tty.keys("C-o")
                    tty.wait("TEST-PREFERENCE", also=("推荐",))
                if case == "custom":
                    tty.keys("e")
                    tty.paste("MY-ANSWER")
                    tty.wait("MY-ANSWER")
                    tty.keys("Enter")
                else:
                    tty.keys(*keys)
                tty.wait("CLARIFIED-" + case, timeout=35, absent=("正在回复",))
            assert not turns(lab)["pending"] and len(lab.board("login")["orders"]) == 2
            api.case = "successive"
            say(tty, "再确认两个偏好")
            tty.wait("PICK-ZONE", timeout=35)
            tty.keys("2", "Enter")
            tty.wait("PICK-HOUR", timeout=35)
            tty.keys("1", "Enter")
            tty.wait("BOTH-ANSWERS", timeout=35, absent=("正在回复",))
            print("V5 choose one, select several, defer/clear/restore, custom answer and original-turn resumption",
                  api.posts, "scripted Pi requests")


def unavailable(lab):
    lab.env["MPA_CHAT_TOOLS"] = "off"

    def text_only(api, messages, names):
        assert all("chat_lookup" not in name and "chat_question" not in name for name in names), names
        return '{"tool":"chat_lookup","state":"verified","value":"MODEL-ONLY"}'

    with contextlib.ExitStack() as stack:
        setup(lab, stack, text_only)
        lab.new_project("login")
        before = lab.board("login")
        with Terminal(lab).open("zh", 100, 28) as tty:
            say(tty, "登录这边轮到哪位管了")
            tty.wait("MODEL-ONLY", timeout=35, absent=("已核实", "读取许可", "正在回复"))
            result = turns(lab)
            assert not result["pending"] and not result["items"][0].get("calls")
        assert lab.board("login")["version"] == before["version"]
        print("V4 no lookup tool, model text has no receipt or authority")


def ambiguous(lab):
    def clarify(api, messages, names):
        data = model_input(messages)
        assert "require permission" in data["read_guidance"]
        assert "directly readable" not in data["planning_guidance"]
        if "selected_project" in str(messages):
            assert "checkout-b" in str(messages) and "Seat" not in str(messages)
            return "chat_lookup", dict(project="checkout-b", view="progress")
        return "chat_lookup", dict(project="checkout", view="progress")

    with contextlib.ExitStack() as stack:
        api = setup(lab, stack, clarify)
        for name in ("checkout-a", "checkout-b"):
            lab.new_project(name)
        marker = "DENIED-CHECKOUT-B-ORDER"
        lab.spawn("8763")
        lab.write("checkout-b", action="join", agent="8763", harness="pi")
        lab.write("checkout-b", action="leader", agent="8763")
        lab.write("checkout-b", action="create", scope="test", outcome=marker, acceptance="test")
        with Terminal(lab).open("zh", 100, 28) as tty:
            say(tty, "结算那边进度怎样")
            tty.wait("请选择本次指代的项目", also=("checkout-a", "checkout-b"), timeout=35)
            assert not any("checkout-" in prompt for prompt in api.prompts)
            tty.keys("2", "Enter")
            tty.wait("读取许可", also=("checkout-b", "项目进度和工单摘要"), timeout=35)
            denied, = turns(lab)["pending"]
            assert denied["resource"]["view"] == "progress" and denied["resource"]["project"] == "checkout-b"
            before = api.posts
            tty.keys("n")
            tty.wait("已拒绝")
            assert lab.api("secretary", action="personal.request", id=denied["id"])["state"] == "denied"
            assert not turns(lab)["pending"] and api.posts == before
            # "progress" also occurs in static planning instructions. Test
            # the protected record and actual tool results, not that word.
            assert all(marker not in p for p in api.prompts)
            assert not any(c["state"] == "verified" and c["source"].get("view") == "progress"
                           for c in turns(lab)["items"][-1]["calls"])
            print("V4 two project matches, choosing one does not grant a restricted read")


def submitted_report_fixture(lab, project, owner, marker):
    """Offline synthetic submitted report receipt for read-once evidence tests."""
    now = int(time.time() * 1000)
    db_path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=rw"
    with contextlib.closing(sqlite3.connect(db_path, uri=True)) as db, db:
        board_raw, = db.execute("SELECT body FROM work_boards WHERE project=?", (project,)).fetchone()
        board = json.loads(board_raw)
        order, = board["orders"]
        run = "report-fixture-" + project
        order["state"] = "SUBMITTED"
        order["result"] = marker
        order["delivery_run"] = run
        order["version"] += 1
        board["version"] += 1
        db.execute("UPDATE work_boards SET body=? WHERE project=?", (json.dumps(board), project))
        uid, = db.execute("SELECT uid FROM project_instances WHERE project=?", (project,)).fetchone()
        identity, = db.execute("SELECT identity FROM person_profiles WHERE agent=?", (owner,)).fetchone()
        appointment = (board.get("appointments") or {}).get(owner)
        reply = json.dumps(dict(action="submit", evidence=marker))
        db.execute(
            "INSERT INTO work_runs VALUES (?,?,?,?,?,?,?)",
            (run, project, owner, order["id"], now - 1000, reply, now),
        )
        db.execute(
            "INSERT INTO run_environments(run,claim) VALUES (?,?)",
            (run, json.dumps(dict(instance=uid, owner_identity=identity, appointment=appointment))),
        )
        db.execute(
            "INSERT INTO work_log(project,actor,request_id,request,response,created_ms) VALUES (?,?,?,?,?,?)",
            (project, owner, "internal:finish-" + run, reply,
             json.dumps(dict(state="SUBMITTED", id=order["id"], version=board["version"])), now),
        )


def model_input(messages):
    for msg in messages:
        if msg.get("role") == "user":
            content = msg.get("content")
            texts = []
            if isinstance(content, str):
                texts.append(content)
            elif isinstance(content, list):
                for part in content:
                    if isinstance(part, dict) and isinstance(part.get("text"), str):
                        texts.append(part["text"])
            for text in texts:
                try:
                    return json.loads(text)
                except json.JSONDecodeError:
                    pass
    raise AssertionError(f"missing structured model input in {messages!r}")


def continuity_regression(lab):
    """M57 A1/A2/A3: preserve prompts, display order and same-turn evidence without leaking restricted facts."""
    REPORT_MARK = "SECRET-REPORT-MARK-9412"

    def script(api, messages, names):
        payload = model_input(messages)
        tool_results = [m["content"] for m in messages if m["role"] == "tool"]
        if api.case == "same_turn":
            cont = payload.get("continuation") or {}
            ev = payload.get("turn_evidence") or []
            if not cont and not tool_results:
                return "chat_lookup", dict(view="people")
            if not cont and tool_results:
                # Direct people read succeeded in-turn without pausing; now request gated report.
                assert "RosterAlpha" in str(tool_results[-1]) and "RosterBeta" in str(tool_results[-1])
                return "chat_lookup", dict(view="reports", project="login")
            if cont.get("source", {}).get("view") == "reports":
                assert REPORT_MARK in json.dumps(cont), cont
                people_ev = [e for e in ev if (e.get("source") or {}).get("view") == "people"]
                assert people_ev and people_ev[0].get("reusable") is True, ev
                assert "RosterAlpha" in json.dumps(people_ev[0]) and "RosterBeta" in json.dumps(people_ev[0]), people_ev
                return "chat_question", dict(question="NEXT-STEP", choices=["PlanA", "PlanB"])
            if cont.get("state") == "answered":
                assert cont.get("choices") == ["PlanA"], cont
                assert REPORT_MARK not in json.dumps(payload), payload
                people_ev = [e for e in ev if (e.get("source") or {}).get("view") == "people"]
                report_ev = [e for e in ev if (e.get("source") or {}).get("view") == "reports"]
                assert people_ev and people_ev[0].get("reusable") is True, ev
                assert report_ev and report_ev[0].get("reusable") is False, ev
                return "SAME-TURN-COMPLETE"
            raise AssertionError(f"unexpected same_turn state: {payload}")
        if api.case == "chitchat":
            return "CHIT-CHAT-REPLY"
        if api.case == "roster":
            if tool_results:
                assert "RosterAlpha" in str(tool_results[-1]) and "RosterBeta" in str(tool_results[-1])
                # Deliberately present RosterBeta before RosterAlpha to verify display-order tracking.
                return "当前团队：1. RosterBeta（成员），2. RosterAlpha（负责人），3. 秘书。"
            return "chat_lookup", dict(view="people")
        if api.case == "report":
            cont = payload.get("continuation") or {}
            if cont.get("source", {}).get("view") == "reports":
                assert REPORT_MARK in json.dumps(cont)
                return f"报告结果：{REPORT_MARK}"
            return "chat_lookup", dict(view="reports", project="login")
        if api.case == "fail_plan":
            if tool_results:
                assert "no_compatible_profile" in str(tool_results[-1]), tool_results[-1]
                return "FAIL-PROPOSAL-MARK 没有兼容的 dsh 模型实例。"
            return "chat_staffing", dict(mode="hire", project="login", count=1, harness="dsh")
        if api.case == "deny_read":
            return "chat_lookup", dict(view="progress", project="login")
        if api.case == "followup":
            wire = json.dumps(payload, ensure_ascii=False)
            assert "CHIT-CHAT-MARK" in wire and "CHIT-CHAT-REPLY" in wire, payload
            for marker in ("PROMPT-MARK-ROSTER", "PROMPT-MARK-REPORT", "PROMPT-MARK-FAIL", "PROMPT-MARK-DENY"):
                assert marker in wire, (marker, payload)
            assert "FAIL-PROPOSAL-MARK" in wire and "no_compatible_profile" in wire, payload
            assert REPORT_MARK not in wire, payload
            refs = (payload.get("recent_references") or {}).get("people") or []
            assert len(refs) >= 2, payload
            assert refs[0]["id"] == "8742" and refs[0]["identity"] == api.identities["8742"], refs
            assert refs[1]["id"] == "8741" and refs[1]["identity"] == api.identities["8741"], refs
            assert "RosterAlpha" not in json.dumps(refs) and "RosterBeta" not in json.dumps(refs), refs
            return "FOLLOWUP-VERIFIED"
        if api.case == "window":
            if payload.get("user") == "OVER-WINDOW-CHECK":
                hist = payload.get("history") or []
                wire = json.dumps(hist, ensure_ascii=False)
                assert len(hist) <= 12 and len(wire.encode()) <= 24576, (len(hist), len(wire))
                assert "EARLY-WINDOW-MARK" not in wire, hist
                return "WINDOW-TRIMMED"
            return "FILLER-ACK"
        if api.case == "after_revoke":
            assert not (payload.get("history") or []), payload
            assert not (payload.get("recent_references") or {}).get("people"), payload
            return "REVOKED-CLEAN"
        raise AssertionError(f"unknown case {api.case}")

    with contextlib.ExitStack() as stack:
        api = lab.account(stack, "desk", "0", "pi")
        api.RequestHandlerClass = Chat
        api.prompts, api.requests, api.script = [], [], script
        with lab.serve():
            lab.profile("desk")
            lab.service("secretary", "desk")
            api.owner = lab.api("secretary", action="status")["agent_id"]
            for agent, name in (("8741", "RosterAlpha"), ("8742", "RosterBeta")):
                lab.spawn(agent)
                up = lab.api("people", action="preview_rename", id=agent, display_name=name)
                lab.api("people", request_id=nonce(), **up["apply"])
            lab.new_project("login")
            lab.write("login", action="join", agent="8741", harness="pi")
            lab.write("login", action="join", agent="8742", harness="pi")
            lab.write("login", action="leader", agent="8741")
            lab.write("login", action="create", outcome="Audit report", scope="auth", acceptance="checked")
            contacts = lab.api("secretary", action="personal.contacts")["contacts"]
            api.identities = {c["address"]["id"]: c["address"]["identity"] for c in contacts}
        submitted_report_fixture(lab, "login", "8741", REPORT_MARK)
        api.process = stack.enter_context(lab.serve())
        with Terminal(lab).open("zh", 120, 36) as tty:
            # 1. Same-turn re-authorization: direct people + once report + clarification.
            before_posts = api.posts
            api.case = "same_turn"
            say(tty, "PROMPT-SAME-TURN 先查名单再查报告")
            tty.wait("读取许可", also=("工作报告", "允许一次"), timeout=35)
            tty.keys("1", "Enter")
            tty.wait("NEXT-STEP", also=("PlanA", "PlanB"), timeout=35)
            tty.keys("1", "Enter")
            tty.wait("SAME-TURN-COMPLETE", absent=("正在回复",), timeout=35)
            same_turn = turns(lab)["items"][-1]
            metrics = turn_metrics(same_turn, api.posts - before_posts, decisions=2)
            assert metrics["host_starts"] == 3, metrics
            assert metrics["duplicate_tools"] == 0, metrics
            # 2. Next-turn follow-up across ordinary chat, roster, once-report, failed proposal, denied read.
            api.case = "chitchat"
            say(tty, "CHIT-CHAT-MARK")
            tty.wait("CHIT-CHAT-REPLY", absent=("正在回复",), timeout=35)
            api.case = "roster"
            say(tty, "PROMPT-MARK-ROSTER")
            tty.wait("RosterBeta", also=("RosterAlpha",), absent=("正在回复",), timeout=35)
            api.case = "report"
            say(tty, "PROMPT-MARK-REPORT")
            tty.wait("读取许可", also=("工作报告",), timeout=35)
            tty.keys("1", "Enter")
            tty.wait("报告结果", absent=("正在回复",), timeout=35)
            api.case = "fail_plan"
            say(tty, "PROMPT-MARK-FAIL")
            tty.wait("FAIL-PROPOSAL-MARK", absent=("正在回复",), timeout=35)
            api.case = "deny_read"
            say(tty, "PROMPT-MARK-DENY")
            tty.wait("读取许可", also=("项目进度",), timeout=35)
            tty.keys("n")
            tty.wait("已拒绝", absent=("读取许可",))
            api.case = "followup"
            say(tty, "PROMPT-FOLLOWUP-CHECK")
            tty.wait("FOLLOWUP-VERIFIED", absent=("正在回复",), timeout=35)
            # 3. Over-window follow-up (> 12 turns) and session revocation.
            api.case = "window"
            say(tty, "EARLY-WINDOW-MARK")
            tty.wait("FILLER-ACK", absent=("正在回复",), timeout=35)
            for i in range(13):
                say(tty, f"FILLER-{i}")
                lab.until(lambda: turns(lab), lambda p: p["items"][-1]["text"] == f"FILLER-{i}"
                          and p["items"][-1]["status"] == "done", timeout=35)
            say(tty, "OVER-WINDOW-CHECK")
            tty.wait("WINDOW-TRIMMED", absent=("正在回复",), timeout=35)
            # Durable history still retains EARLY-WINDOW-MARK even after leaving the 12-turn prompt window.
            page = turns(lab)
            assert any(t["text"] == "EARLY-WINDOW-MARK" for t in page["items"]), page["items"]
            say(tty, "/revoke")
            tty.wait("已撤权")
            api.case = "after_revoke"
            say(tty, "AFTER-REVOKE-CHECK")
            tty.wait("REVOKED-CLEAN", absent=("正在回复",), timeout=35)
            print("M57 A1/A2/A3 same-turn resume, display order, prompt preservation, window & revoke verified",
                  api.posts, "scripted Pi requests")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-v4-") as root:
        run(Lab(Path(root), review_reads=True))
    for exercise in (ambiguous, unavailable, continuity_regression):
        with tempfile.TemporaryDirectory(prefix="mpa-v4-") as root:
            exercise(Lab(Path(root), review_reads=True))
