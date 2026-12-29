"""G3. Scripted Pi loopback, real default console, tools, runs and files.

The local model fixture supplies the tool calls. New work runs on dispatch.
Hiring, acceptance and delivery use the terminal's human decisions.
"""
import argparse
import json
from contextlib import ExitStack
from pathlib import Path
import subprocess
import tempfile

from autonomy_lab import Gate
from first_project import PROJECT, login_workflow
from harness_profiles import Model
from model_meeting import CHECK, CHECKS, MODULE
from personal_chat import pick
from personal_tools import Chat, model_input, say, setup, turns
from plan_lab import approve, dispatched, pending, proposed, send
from roadmap_lab import BINS, nonce
from terminal_lab import Terminal
from model_handover import doctor
from workbench_upgrade import CURRENT_MAILBOX_WRITER, UpgradeLab, check_writer_upgrade, readonly, writer

BASE = """revision = 'original'
def attempt(account, device, now, success=False):
    return 'ok' if success else 'retry'
"""
FOUND = "QA-EVIDENCE-5: fifth invalid login returns retry"
SUMMARY = "LEADER-REPORT: lock missing after five failures"
ONLY = "KEEP-IN-QA-CHAT"


def secretary(api, messages, names):
    wire = str(messages)
    assert ONLY not in wire and api.home not in wire
    payload = model_input(messages)
    if "order_report" in payload:
        report = payload["order_report"]
        assert report["project"] == PROJECT and report["kind"] == "root_submitted"
        assert report["status"] == "current" and report["evidence"]
        assert {"history", "continuation", "user"}.isdisjoint(payload)
        assert not any("chat_" in name for name in names)
        return "SUBMITTED-" + report["order_id"]
    cont = payload.get("continuation") or {}
    cont_wire = json.dumps(cont, ensure_ascii=False)
    tools_wire = "\n".join(str(m["content"]) for m in messages if m["role"] == "tool")
    if api.stage == "hello":
        return "HELLO-LOGIN"
    if api.stage == "follow":
        assert "HELLO-LOGIN" in wire
        return "CHECK-REPEATED-INPUT"
    if api.stage == "intake":
        if '"candidates"' in tools_wire and '"verified"' in tools_wire:
            # Read only the candidate returned by this conversation. The
            # model fixture cannot use a name from the test observer.
            data = tools_wire.split('"people":', 1)[1].lstrip()
            people, _ = json.JSONDecoder().raw_decode(data)
            person, = people
            return "chat_staffing", dict(mode="mixed", project=PROJECT, count=3, people=[person["name"]],
                                         leader="first_hire", positions=["测试", "负责人", "开发"])
        if '"imported"' in cont_wire:
            assert "joined" not in cont_wire
            return "chat_lookup", dict(view="candidates", project=PROJECT)
    if api.stage == "repair" and cont.get("state") != "done":
        # A secretary with business reads receives the verified report
        # on the current tool call. The individual tester still needs the
        # one-use approvals exercised in ask_tester.
        if "submitted_evidence" not in tools_wire:
            return "chat_lookup", dict(view="reports", project=PROJECT)
        assert FOUND in tools_wire and SUMMARY in tools_wire and "observed_ms" in tools_wire
        assert '"verified"' in tools_wire
        return api.tool, api.params
    if api.stage == "load":
        assert SUMMARY not in wire and FOUND not in wire
        if '"verified"' in tools_wire and "observed_ms" in tools_wire:
            return "PAY-TEAM-CHECKED"
        return "chat_lookup", dict(view="team_load", project="pay")
    if api.stage == "question":
        if cont.get("state") == "answered":
            assert "Directory" in cont_wire
            return "CHOICE-SAVED"
        return "chat_question", dict(question="Choose a delivery format", choices=["Archive", "Directory"])
    return proposed(api, messages, names)


def onboarding(lab, api, tty, source):
    for api.stage, line, reply in [
            ("hello", "今天先聊聊，登录老是出错，你会怎么查？", "HELLO-LOGIN"),
            ("follow", "能举个例子吗？", "CHECK-REPEATED-INPUT")]:
        say(tty, line)
        tty.wait(reply, also=("一对一",), absent=("正在回复", "读取许可", "方案核对"), timeout=35)
    assert not turns(lab)["pending"] and api.posts == 2
    api.stage, api.tool = "person", "chat_staffing"
    send(api, tty, "先招个测试同事，项目回头再定。", mode="hire", count=1, position="测试")
    review = pending(lab, tty)
    tty.wait("无项目", also=("测试", "engineering"))
    api.qa, = review["effect"]["people"]
    assert approve(lab, api, tty, review)["result"]["created"] == 1
    api.stage, api.tool = "intake", "chat_import"
    send(api, tty, f"把 “{source}” 接进来做登录项目，刚招的人也加上，再招一位带队的和一位开发。",
         project=PROJECT)
    req = pending(lab, tty)
    tty.wait("本机接入", also=("只读", "不启动执行", str(source)))
    tty.keys("1", "Enter")
    tty.wait("新建 2", also=("任命负责人", "开发", "测试"), absent=("读取许可",), timeout=35)
    assert lab.api("secretary", action="personal.request", id=req["id"])["state"] == "done"
    assert not lab.board(PROJECT)["seats"]
    req = pending(lab, tty)
    qa, leader, dev = req["effect"]["people"]
    assert qa["id"] == api.qa["id"] and not qa["create"] and leader["create"] and dev["create"]
    assert approve(lab, api, tty, req)["result"]["created"] == 2
    board = lab.board(PROJECT)
    assert set(board["seats"]) == {p["id"] for p in (qa, leader, dev)}
    assert board["leader"] == leader["id"] and not board["automatic"] and not board["orders"]
    print("G3 opened chat, two turns, one standalone tester, imported, appointed a new lead and developer")
    return qa, leader, dev


def check_report(lab, tty, root, owners):
    answer = "SUBMITTED-" + root["id"]
    tty.wait(answer, absent=("正在回复",), timeout=40)
    page = turns(lab)
    report, = [t for t in page["items"] if t.get("source") == "order_result" and t["answer"] == answer]
    assert report["status"] == "done" and not page["pending"]
    uid = lab.board(PROJECT)["instance"]
    with readonly(lab.root / "state/mailbox.sqlite3") as db:
        events = db.execute("SELECT object,version,state,visible_ref FROM order_events "
                            "WHERE uid=? AND kind='root_submitted' AND order_id=?",
                            (uid, root["id"])).fetchall()
        assert events == [(root["delivery_run"], root["report_version"], "acked", report["request_id"])]
        runs = db.execute("SELECT owner,ended_ms FROM order_attempts WHERE uid=? AND (order_id=? OR order_id IN "
                          "(SELECT value->>'id' FROM work_boards,json_each(body,'$.orders') "
                          "WHERE project=? AND value->>'parent'=?)) ORDER BY started_ms,rowid",
                          (uid, root["id"], PROJECT, root["id"])).fetchall()
        assert [owner for owner, _ in runs] == owners and all(end for _, end in runs)


def investigate(lab, api, tty, engine, lead, qa):
    def work(server, request, _):
        active, = [o for o in lab.board(PROJECT)["orders"] if o.get("run")]
        assert not active.get("write_paths") and active["owner"] == server.owner
        tools = [m["content"] for m in request["messages"] if m["role"] == "tool"]
        if server.owner == qa:
            tools_offered = {t["function"]["name"] for t in request["tools"]}
            assert "read" in tools_offered and tools_offered.isdisjoint({"write", "edit", "bash"})
            if len(tools) == 1:
                return dict(tool="read", args=dict(path="attempts.txt"))
            assert str(tools[-1]).count("retry") >= 5
            server.owner = lead
            return dict(action="submit", evidence=FOUND)
        assert server.owner == lead
        children = [o for o in lab.board(PROJECT)["orders"] if o.get("parent") == active["id"]]
        if not children:
            server.owner = qa
            child = dict(action="create", owner=qa, outcome="Test repeated invalid logins",
                         scope="Read only", acceptance="Observe the fifth failure")
            return dict(action="wait", note="Observe five attempts", actions=[child])
        child, = children
        assert child["result"] == FOUND
        return dict(action="submit", evidence=SUMMARY,
                    actions=[dict(action="accept", id=child["id"], note="Review the fifth failure")])

    engine.owner, engine.workflow = lead, work
    api.stage, api.tool = "investigate", "chat_goal"
    prompt = "先查哪种输入会失败，别改代码。"
    send(api, tty, prompt, project=PROJECT, action="create", work_kind="read_only",
         outcome="Login report", scope="Read only", acceptance="Track repeated invalid passwords",
         verification="Observe fifth failed login")
    req = dispatched(lab, prompt)
    assert req["effect"]["dispatch"] == "execute" and req["effect"]["order"]["work_kind"] == "read_only"
    observed = lab.until(lambda: lab.board(PROJECT), lambda b: b["orders"][0]["state"] == "SUBMITTED",
                         timeout=75)
    first, child = observed["orders"]
    assert first["id"] == req["receipt"]["result"]["goal"] and child["parent"] == first["id"]
    assert first["result"] == SUMMARY and child["result"] == FOUND and child["state"] == "ACCEPTED"
    assert not child.get("write_paths") and not first.get("write_paths")
    check_report(lab, tty, first, [lead, qa, lead])
    print("G3 investigation, three read-only runs, observed five failures, two current reports")


def ask_tester(lab, api, tty, engine):
    def member(server, messages, names):
        assert "chat_staffing" not in str(names)
        wire = str(messages)
        assert SUMMARY not in wire and "HELLO-LOGIN" not in wire
        if "submitted_evidence" in wire:
            assert FOUND in wire and "verified" in wire and "observed_ms" in wire
            return "QA-RECHECKED" if "实际结果" in wire else "QA-CONFIRMED-FIFTH"
        if "实际结果" in wire:
            return "chat_lookup", dict(view="reports")
        return "chat_lookup", dict(view="reports", project=PROJECT)

    pick(tty, api.qa["name"], "本人 · " + api.qa["name"])
    engine.RequestHandlerClass = Chat
    engine.prompts, engine.script = [], member
    say(tty, "你刚才验证了什么？ " + ONLY)
    tty.wait("已提交工作报告和作者", also=("允许一次", "768"), absent=("本会话同范围允许",), timeout=35)
    tty.keys("1", "Enter")
    tty.wait("QA-CONFIRMED-FIFTH", also=("已核实",), absent=("正在回复",), timeout=35)
    assert ONLY in str(engine.prompts)
    # A later question can resolve the project again, without resending
    # the previous restricted answer or granting a standing read.
    previous = list(engine.prompts)
    say(tty, "刚才那个项目，你看到的实际结果呢？")
    tty.wait("已提交工作报告和作者", also=("允许一次", PROJECT), absent=("本会话同范围允许",), timeout=35)
    assert FOUND not in engine.prompts[-1] and ONLY not in engine.prompts[-1]
    assert len(engine.prompts) == len(previous) + 1
    tty.keys("1", "Enter")
    tty.wait("QA-RECHECKED", absent=("正在回复",), timeout=35)
    engine.RequestHandlerClass = Model
    tty.keys("Escape")
    tty.wait("秘书 ·", absent=(ONLY, "本人 ·"))
    print("G3 tester read one personal work report, no leader or private secretary content")


def repair(lab, api, tty, engine, leader, dev, qa):
    api.stage, api.tool = "review", "chat_goal"
    send(api, tty, "登录排查的结论我认可。", project=PROJECT, action="accept", note="Report reviewed")
    req = pending(lab, tty)
    tty.wait("验收成果", also=(SUMMARY,))
    assert approve(lab, api, tty, req)["result"]["state"] == "ACCEPTED"
    # The worker may arrive before the terminal receives the new root ID.
    # Hold its first authenticated request while verifying the actual receipt.
    gate = Gate()

    def first_request(server, request, identity):
        gate.hold()
        assert server.workflow is not first_request
        return server.workflow(server, request, identity)

    before = engine.checked
    engine.owner, engine.workflow = leader, first_request
    api.stage = "repair"
    prompt = "按刚才的报告修一下，连错五次锁十分钟，补个测试。"
    paths = ["login.py", "verify_login.py"]
    try:
        send(api, tty, prompt, project=PROJECT, action="create", work_kind="change",
             outcome="Implement lockout", scope="Login and regression test", write_paths=paths,
             acceptance="Lock for ten minutes after five failures", verification=CHECKS, require_independent=True)
        req = dispatched(lab, prompt)
        turn, = [t for t in turns(lab)["items"] if t["request_id"] == req["turn"]]
        assert turn["starts"] == 1 and [c["tool"] for c in turn["calls"]] == ["chat_lookup", "chat_goal"]
        assert turn["calls"][0]["state"] == "verified"
        spec = req["effect"]["input"]
        assert spec["require_independent"] and spec["write_paths"] == paths and "exact unlock" in spec["acceptance"]
        goal = req["receipt"]["result"]["goal"]
        assert gate.entered.wait(40)
        _, _, root = lab.board(PROJECT)["orders"]
        assert root["id"] == goal and root["run"] and root["owner"] == leader
        stages, evidence = login_workflow(lab, engine, goal, leader, dev, qa, add_checks=True)
    finally:
        gate.release.set()
    order = lab.until(lambda: lab.board(PROJECT)["orders"][2], lambda o: o["state"] == "SUBMITTED", timeout=90)
    assert order["id"] == goal and order["result"] == evidence and len(stages) == 5
    assert engine.checked - before == 8 and not engine.error
    check_report(lab, tty, order, [leader, dev, leader, qa, leader])
    print("G3 authorized shared evidence, two files, five runs, independent verification", stages)


def other_project(lab, api, tty):
    pay = lab.home / "pay"
    pay.mkdir()
    (pay / "README.md").write_text("Payment project\n")
    before = lab.board(PROJECT)
    api.stage, api.tool = "pay", "chat_import"
    send(api, tty, f"再接入支付项目 “{pay}”。")
    approve(lab, api, tty, pending(lab, tty))
    api.stage = "load"
    say(tty, "先别动登录项目，支付那边现在谁有空？")
    tty.wait("PAY-TEAM-CHECKED", also=("已核实",), absent=("正在回复", "读取许可"), timeout=35)
    assert not turns(lab)["pending"]
    assert lab.board(PROJECT) == before and not lab.board("pay")["seats"]
    api.stage = "question"
    say(tty, "这版交付前问我一下格式。")
    tty.wait("Choose a delivery format", also=("Directory", "Archive"), timeout=35)
    tty.keys("Escape")
    tty.wait("已暂缓")
    r, = turns(lab)["pending"]
    assert r["kind"] == "question" and r["state"] == "deferred"
    return r["id"]


def deliver(lab, api, tty, source, pending_id):
    r, = turns(lab)["pending"]
    assert r["id"] == pending_id
    tty.keys("C-o")
    tty.wait("Choose a delivery format", also=("Directory", "Archive"))
    tty.keys("2", "Enter")
    tty.wait("CHOICE-SAVED", absent=("正在回复",), timeout=35)
    assert lab.board(PROJECT)["orders"][2]["state"] == "SUBMITTED"
    assert not lab.work(PROJECT, action="delivery.list")["items"]
    api.stage, api.tool = "accept", "chat_goal"
    send(api, tty, "验收登录的修复和独立测试。", project=PROJECT, action="accept", note="Meets contract")
    req = pending(lab, tty)
    tty.wait("验证人", also=("项目基线", "Verified login module"))
    assert approve(lab, api, tty, req)["result"]["approved_revision"] == 2
    api.stage, api.tool = "deliver", "chat_delivery"
    target = lab.home / (PROJECT + "-v2")
    send(api, tty, "把刚才验收的登录版交到新目录。", project=PROJECT, method="directory", action="publish")
    req = pending(lab, tty)
    assert req["effect"]["order"]["destination"] == str(target) and not target.exists()
    tty.wait("立即交付", also=(target.name, "不合并、不部署"))
    assert approve(lab, api, tty, req)["result"]["status"] == "SUCCEEDED"
    assert (source / "login.py").read_text() == BASE and not (source / "verify_login.py").exists()
    assert (target / "login.py").read_text() == MODULE.format(revision="first")
    assert (target / "verify_login.py").read_text() == CHECK
    result = subprocess.run(["python3", "-B", "verify_login.py"], cwd=target, env=lab.env, check=True,
                            capture_output=True, text=True, timeout=10)
    assert "login contract passed first" in result.stdout
    assert not turns(lab)["pending"] and ONLY not in str(api.prompts)
    order, = lab.work(PROJECT, action="delivery.list")["items"]
    assert order["state"] == "SUCCEEDED" and order["attempt"] == 1 and order["source"]["revision"] == 2


def restore_chat(lab, process, pending_id):
    # Check the upgraded writer's own backup while a human decision is
    # outstanding. The copy stays isolated. Only the source can continue.
    pause = doctor(lab, "--pause")["maintenance"]
    assert process.wait(22) == 0 and pause["phase"] == "paused"
    original = lab.root
    bundle = lab.home / "private-backup"
    image = doctor(lab, "--backup", bundle)
    digest = image["sha256"]
    assert doctor(lab, "--verify-backup", bundle, "--digest", digest) == image
    dest = lab.home / "private-restore"
    lab.roots(lab.home / "verify")
    args = ("--restore", bundle, "--into", dest, "--digest", digest)
    result = doctor(lab, *args)
    assert result["phase"] == "isolated" and doctor(lab, *args) == result
    lab.roots(dest / "copy")
    state = lab.root / "state"
    assert not any((state / "credentials").glob("agent-*.json"))
    assert not any((state / "model-sources").glob("*"))
    box = state / "mailbox.sqlite3"
    assert writer(box) == CURRENT_MAILBOX_WRITER
    with readonly(original / "state/mailbox.sqlite3") as source, readonly(box) as copy:
        assert copy.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        for table in ["personal_turns", "chat_profiles", "chat_sessions", "chat_calls",
                      "chat_requests", "chat_plan_steps", "chat_inquiries", "chat_budgets",
                      "chat_open_matters", "dispatch_sources", "dispatch_items", "dispatch_actions",
                      "dispatch_attempts", "order_dispatch", "project_pauses", "order_attempts",
                      "order_checkpoints", "order_events", "work_runs"]:
            query = f"SELECT * FROM {table} ORDER BY rowid"
            assert source.execute(query).fetchall() == copy.execute(query).fetchall(), table
        query = "SELECT turn,digest FROM chat_progress_facts ORDER BY turn,digest"
        assert source.execute(query).fetchall() == copy.execute(query).fetchall()
        assert copy.execute("SELECT count(*) FROM chat_budgets").fetchone() == (0,)
        pending = copy.execute("SELECT state,decision,receipt FROM chat_requests WHERE id=?", (pending_id,))
        assert pending.fetchone() == ("deferred", None, None)
        assert copy.execute("SELECT count(*) FROM chat_requests WHERE state='done'").fetchone()[0] >= 7
        assert copy.execute("SELECT count(*) FROM chat_plan_steps").fetchone()[0] >= 3
        assert copy.execute("SELECT count(DISTINCT identity) FROM personal_turns").fetchone() == (2,)
        assert copy.execute("SELECT count(*) FROM personal_turns WHERE instr(body,?)>0", (ONLY,)).fetchone() == (1,)
        assert copy.execute("SELECT count(*) FROM submissions WHERE instr(payload,?)>0", (ONLY,)).fetchone() == (0,)
    assert b"maintenance_active" in lab.invoke("agent-channel", "serve", fail=True, timeout=10)
    lab.roots(original)
    doctor(lab, "--resume", pause["id"])
    print(f"V12 writer {CURRENT_MAILBOX_WRITER} backup restored in isolation, "
          "private turns, steps and deferred question preserved")


def journey(lab, old=None):
    box = lab.root / "state/mailbox.sqlite3"
    if old:
        lab.select(old)
        assert lab.invoke("mpa", "--version").strip() == b"mpa 0.5.0"
        with lab.serve(old):
            lab.api("secretary", action="status")
        assert writer(box) == 47
    lab.select(BINS)
    if old:
        assert lab.cli("agent-channel", "storage-migrate")["writable"]
        check_writer_upgrade(lab, old)
    with ExitStack() as stack:
        source = lab.home / ("input-" + PROJECT)
        source.mkdir()
        (source / "login.py").write_text(BASE)
        # User-supplied reproduction from before the investigation. In the
        # read-only run the agent has no shell to generate this itself.
        replay = "from login import attempt; [print(n+1, attempt('a', 0, 0)) for n in range(5)]"
        data = subprocess.run(["python3", "-B", "-c", replay], cwd=source, env=lab.env,
                              check=True, capture_output=True, text=True, timeout=10).stdout
        assert data.endswith("5 retry\n")
        (source / "attempts.txt").write_text(data)
        engine = lab.account(stack, "engineering", "0", "pi")
        api = setup(lab, stack, secretary)
        api.home = str(lab.home)
        lab.profile("engineering")
        lab.api("models", action="default.set", harness="pi", profile_id="engineering", revision=1,
                version=lab.api("models", action="list")["version"], request_id=nonce())
        with Terminal(lab).open("zh", 148, 57) as tty:
            if old:
                assert "budget" not in turns(lab) and api.posts == 0
            qa, lead, dev = onboarding(lab, api, tty, source)
            investigate(lab, api, tty, engine, lead["id"], qa["id"])
            ask_tester(lab, api, tty, engine)
            repair(lab, api, tty, engine, lead["id"], dev["id"], qa["id"])
            pending_id = other_project(lab, api, tty)
        if old:
            restore_chat(lab, api.process, pending_id)
        else:
            api.process.terminate()
            api.process.wait(15)
        stack.enter_context(lab.serve())
        with Terminal(lab).open("zh", 148, 57) as tty:
            deliver(lab, api, tty, source, pending_id)
        print("G3", "upgrade" if old else "new", "second project, restart, question, accepted and delivered v2",
              api.posts, "secretary posts,", engine.posts, "team posts, scripted Pi")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--legacy-bin-dir", type=Path)
    with tempfile.TemporaryDirectory(prefix="mpa-journey-") as home:
        journey(UpgradeLab(Path(home)), parser.parse_args().legacy_bin_dir)
