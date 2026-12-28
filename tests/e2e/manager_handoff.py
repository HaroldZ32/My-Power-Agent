"""Exercise the human, secretary and manager boundaries over real Pi transports."""
from contextlib import ExitStack, closing
from pathlib import Path
import json
import sqlite3
import tempfile
import threading

from model_discovery_chat import setup_empty_catalog
from personal_tools import model_input, say, setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

MANAGER, LEADER, MEMBER = "8531", "8532", "8533"
SPEC = dict(outcome="Review the team plan", scope="Leader organizes independent verification",
            acceptance="Test the export separately", verification="Offline browser")


def initial(lab, stack):
    def answer(api, request, identity):
        prompt = json.dumps(request["messages"], ensure_ascii=False)
        assert "SECRETARY-INVENTED" not in prompt
        assert "other-project-SECRET" not in prompt
        if getattr(api, "replay", None):
            gate = api.replay
            assert "优先测试重试" in prompt
            reply = lab.api("secretary", action="personal.decide", id=gate["id"],
                            revision=gate["revision"], review_id=gate["review_id"], decision="approve")
            assert reply["state"] == "executing" and reply["replay"]
            api.replay = None
        return api.advice

    manager = lab.account(stack, "director", MANAGER, "pi")
    manager.workflow = answer
    manager.advice = SPEC
    api = setup(lab, stack, proposed)
    lab.profile("director")
    lab.service("manager", "director")
    lab.api("models", action="default.set", harness="pi", profile_id="desk", revision=1,
            version=lab.api("models", action="list")["version"], request_id=nonce())
    for p in ("a", "other"):
        lab.new_project(p)
    for agent in (MANAGER, LEADER, MEMBER):
        lab.spawn(agent)
    for agent in (LEADER, MEMBER):
        lab.write("a", action="join", agent=agent, harness="pi", profile_id="desk", revision=1)
    lab.write("a", action="leader", agent=LEADER)
    lab.write("other", action="join", agent=LEADER, harness="pi", profile_id="desk", revision=1)
    lab.write("other", action="leader", agent=LEADER)
    lab.write("other", action="create", outcome="other-project-SECRET", scope="report", acceptance="checked")
    lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["a"],
            level=1, expires_ms=4102444800000)
    return manager, api


def proceed(lab, tty, first, label):
    tty.wait(label, also=("仅批准本版",))
    tty.keys("1", "Enter")
    page = lab.until(lambda: turns(lab), lambda p: (p["pending"] and p["pending"][0]["id"] != first["id"])
                     or p["items"][-1]["status"] in ("done", "interrupted"), timeout=35)
    assert page["pending"], (page["items"][-1].get("reason"), lab.api(
        "secretary", action="personal.request", id=first["id"]).get("state"))
    second, = page["pending"]
    assert second["review_id"] != first["review_id"]
    return second


def run(lab):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        with Terminal(lab).open("zh", 144, 48) as tty:
            api.tool = "chat_goal"
            send(api, tty, "给 a 登记一个草稿目标，先别开工。", project="a", action="create", dispatch="register",
                 outcome="SECRETARY-INVENTED", scope="SECRETARY-INVENTED", acceptance="x", verification="y")
            draft = pending(lab, tty)
            assert draft["effect"]["action"] == "consult_manager"
            assert not lab.board()["orders"] and not manager.posts
            assert "cost_bound" not in draft["envelope"]
            tty.keys("2", "Enter")
            tty.paste("优先测试重试")
            tty.keys("Enter")
            tty.wait("你的修改", also=("优先测试重试",), timeout=35)
            amended, = turns(lab)["pending"]
            assert amended["effect"]["context"]["change"] == "优先测试重试"
            manager.replay = amended
            second = proceed(lab, tty, amended, "请总经理拟方案")
            assert manager.replay is None and second["effect"]["dispatch"] == "register"
            tty.wait("总经理建议", also=(SPEC["outcome"],))
            assert manager.checked == 1 and not lab.board()["orders"]
            approved = approve(lab, api, tty, second)
            assert approved["result"]["goal"] == lab.board()["orders"][0]["id"]
            assert lab.board()["orders"][0]["scope"] == SPEC["scope"]
            print("Manager-authored work specification, two separate decisions", flush=True)

            api.tool = "chat_staffing"
            manager.advice = dict(positions=["Independent QA"], people=[], alternatives=[],
                                  reason="Keep testing independent", impact="One new hire")
            send(api, tty, "a 这摊人手紧，补一位吧。", mode="hire", count=1, project="a",
                 position="SECRETARY-INVENTED", profile="desk", harness="pi")
            gate = pending(lab, tty)
            second = proceed(lab, tty, gate, "请总经理拟方案")
            tty.wait("总经理建议", also=("Independent QA",))
            assert manager.checked == 2
            assert len(lab.board()["seats"]) == 2
            assert second["effect"]["people"][0]["position"] == "Independent QA"
            assert approve(lab, api, tty, second)["result"]["joined"] == 1
            assert len(lab.board()["seats"]) == 3
            lab.api("secretary", action="personal.decide", id=gate["id"], revision=gate["revision"],
                    decision="approve")
            assert manager.checked == 2 and len(lab.board()["seats"]) == 3
            print("Staffing suggestion bound to a reviewed manager reply; no duplicate calls", flush=True)

            send(api, tty, "这次就你帮我物色一个做界面的，先给我瞅瞅。", mode="hire", count=1,
                 project="a", profile="desk", harness="pi", secretary_selection=True, position="UI")
            second = pending(lab, tty)
            assert second["revision"] == 1 and second["effect"]["people"][0]["position"] == "UI"
            tty.wait("按你的指定由秘书提名", also=("UI",))
            assert second["effect"]["coordination"]["source"] == "user" and manager.checked == 2
            tty.keys("3", "Enter")
            tty.wait("已拒绝")
            assert len(lab.board()["seats"]) == 3
            print("User-directed staffing needs only one complete review", flush=True)
            assert approved["result"]["state"] == "DRAFT"
            # Keep the Leader paused while testing child allocation.
            lab.write("a", action="automatic", on=False)
            lab.write("a", action="publish", id=approved["result"]["goal"])
            manager.advice = dict(owner=MEMBER, outcome="Check retries", scope="Export",
                                  acceptance="No duplicate rows")
            api.tool = "chat_order"
            send(api, tty, "导出先拆一步，安排个人测重试。", project="a", action="create",
                 parent=approved["result"]["goal"],
                 outcome="SECRETARY-INVENTED", scope="secretary scope", acceptance="secretary acceptance")
            gate = pending(lab, tty)
            parent = gate["effect"]["context"]["selected_order"]
            assert parent["id"] == approved["result"]["goal"]
            assert parent["acceptance"] == lab.board()["orders"][0]["acceptance"]
            assert SPEC["acceptance"] in parent["acceptance"]
            second = proceed(lab, tty, gate, "请总经理拟方案")
            tty.wait("总经理建议", also=("Check retries",))
            assert second["input"]["owner"] == MEMBER and manager.checked == 3
            lab.api("director", action="dismiss", epoch=1)
            tty.keys("1", "Enter")
            lab.until(lambda: turns(lab), lambda p: not p["pending"], timeout=15)
            assert len(lab.board()["orders"]) == 1 and manager.checked == 3
            print("Dismissal between proposal and approval invalidates the allocation", flush=True)


def recover_goal(lab):
    """Exercise the actual MCP bridge. Only the two model replies are scripted."""
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        # Native model names are opaque on the default login. A suffix alone
        # cannot establish support for a separate reasoning level.
        native = dict(harness="agy", model="gemini-4-carbon-high", effort="high")
        config = lab.api("models", action="service.list")
        versions = lab.api("models", action="list")
        for request in (
            dict(action="service.preview", changes=[dict(agent="manager", **native)],
                 version=config["version"]),
            dict(action="create", profile_id="bad-level", name="bad-level", request_id=nonce(),
                 version=versions["version"], **native),
        ):
            failure = lab.request("models", request, code=400)
            assert failure["error"] == "agy_effort_requires_gemini", failure["error"]
        assert lab.api("models", action="service.list")["seats"] == config["seats"]
        assert lab.api("models", action="list")["version"] == versions["version"]
        lab.api("director", action="appoint", epoch=1, agent=MANAGER, projects=["a"],
                level=1, expires_ms=4102444800000, advice_calls=4)
        goal = dict(action="create", project="a", dispatch="queue", goal="Local date",
                    work_kind="change", write_paths=["src"], **SPEC)
        # Never let the manager choose permissions, even on a failed attempt.
        manager.advice = dict(SPEC, write_paths=["."])
        api.tool = "chat_goal"
        with Terminal(lab).open("zh", 144, 48) as tty:
            send(api, tty, "给 a 做个时钟，改动放在 src 里。", **goal)
            page = lab.until(lambda: turns(lab), lambda p: p["items"] and
                             p["items"][-1]["status"] == "interrupted", timeout=30)
            assert page["items"][-1]["reason"] == "invalid_manager_advice", page["items"][-1].get("reason")
            assert manager.checked == 1 and not lab.board()["orders"]
            manager.advice = SPEC
            seen = []

            def follow(api, messages, names):
                data = model_input(messages)
                seen.append(data.get("prior_failure"))
                calls = [m for m in messages if m["role"] == "tool"]
                if not calls:
                    return "chat_model_config", dict(action="service_set", service_role="manager",
                                                     harness="pi", model="fixture/bench")
                if len(calls) == 1:
                    return "chat_goal", goal
                return "EXPLAINED"

            api.script = follow
            say(tty, "？怎么失败了，什么情况")
            tty.wait("EXPLAINED", timeout=30)
            assert seen and all(f and f["reason"] == "invalid_manager_advice"
                                and not f["project_action_executed"] for f in seen)
            page = turns(lab)
            assert [c["state"] for c in page["items"][-1]["calls"]] == ["blocked_by_turn_intent"] * 2
            assert not page["pending"] and manager.checked == 1
            assert lab.api("director", action="manager")["policy"]["advice_used"] == 1
            api.script = proposed
            send(api, tty, "让 a 接着把时钟做完，改动范围仍是 src。", **goal)
            tty.wait("src", also=("方案核对",), absent=("/run",), timeout=35)
            plan = pending(lab, tty)
            assert plan["effect"]["order"]["outcome"] == SPEC["outcome"]
            assert not lab.board()["orders"] and manager.checked == 2
            before = api.posts
            tty.keys("1", "Enter")
            tty.wait("平台回执", timeout=20)
            saved = lab.until(lambda: lab.api("secretary", action="personal.request", id=plan["id"]),
                              lambda card: card["state"] == "done", timeout=30)
            assert saved["state"] == "done" and saved["review_id"] == plan["review_id"]
            receipt = saved["receipt"]
            assert receipt["revision"] == plan["revision"]
            assert receipt["result"]["queue_only"] and not receipt["result"]["read_only"]
            turn = turns(lab)["items"][-1]
            assert turn["status"] == "done" and turn["starts"] == 1 and api.posts == before
            order, = lab.board()["orders"]
            assert order["write_paths"] == ["src"] and order["state"] == "READY"
            assert not lab.board()["automatic"]
            print("Failure explanation stayed read-only. Reviewed change queued exactly once.", flush=True)


def choose_runtime(lab):
    chosen = {}

    def script(api, messages, names):
        cont = model_input(messages).get("continuation") or {}
        if cont.get("state") == "done":
            return "HIRE-VERIFIED"
        args = dict(mode="hire", project="a", count=1, harness="pi", account="desk")
        if cont.get("selected_option"):
            opt = cont["selected_option"]
            chosen["model"] = opt["selection"]
            return "chat_staffing", dict(**args, candidate_ref=opt["candidate_ref"],
                                         choice_list_version=cont["list_version"])
        return "chat_staffing", dict(**args, choose_model=True)

    with ExitStack() as stack:
        manager = lab.account(stack, "director", MANAGER, "pi")
        manager.workflow = lambda *_: dict(positions=["Independent QA"], people=[], alternatives=[],
                                          reason="Separate roles", impact="One new hire")
        setup_empty_catalog(lab, stack, script)
        lab.profile("director")
        lab.service("manager", "director")
        lab.new_project("a")
        lab.spawn(MANAGER)
        lab.spawn(LEADER)
        lab.write("a", action="join", agent=LEADER, harness="pi")
        lab.write("a", action="leader", agent=LEADER)
        lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["a"],
                level=1, expires_ms=4102444800000)
        with Terminal(lab).open("zh", 144, 48) as tty:
            say(tty, "给 a 招个人，模型我来选")
            tty.wait("请选择模型", timeout=35)
            assert not manager.checked
            tty.keys("2", "Enter")
            tty.wait("请总经理拟方案", timeout=35)
            gate, = turns(lab)["pending"]
            assert not manager.checked and gate["input"]["candidate_ref"]
            second = proceed(lab, tty, gate, "请总经理拟方案")
            tty.wait("总经理建议", also=("Independent QA",))
            assert manager.checked == 1
            assert second["effect"]["create_profiles"][0]["model"] == chosen["model"]
            assert len(lab.board()["seats"]) == len(lab.api("models", action="list")["profiles"]) == 1
            tty.keys("1", "Enter")
            tty.wait("HIRE-VERIFIED", timeout=35)
            assert len(lab.board()["seats"]) == len(lab.api("models", action="list")["profiles"]) == 2
            assert manager.checked == 1
            print("Model choice before manager dispatch; reviewed runtime preserved", flush=True)



def per_matter_advice(lab):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.api("director", action="dismiss", epoch=1)
        with Terminal(lab).open("zh", 144, 48) as tty:
            api.tool = "chat_assignment"
            send(api, tty, "任命 8531 为总经理，负责 a 七天，授权他安排工作。", action="appoint",
                 person=MANAGER, projects=["a"], days=7, level=2)
            appointment = pending(lab, tty)
            tty.wait("每项授权委托最多自动咨询一次", also=("允许对后续事项进行咨询",))
            assert appointment["effect"]["policy"]["advice_per_matter"] is True
            assert not manager.checked
            approve(lab, api, tty, appointment)
            api.tool = "chat_goal"
            for n in range(1, 6):
                manager.advice = dict(SPEC, outcome=f"Export pass {n}")
                send(api, tty, f"给 a 登记一个新的导出目标，第 {n} 批。", project="a", action="create",
                     dispatch="register", outcome=f"Reports {n}", scope="export", acceptance="x", verification="y")
                tty.wait("REPORTED-" + str(n + 1), timeout=35)
                policy = lab.api("director", action="manager")["policy"]
                assert policy["advice_per_matter"] and "advice_calls" not in policy
                assert manager.checked == policy["advice_used"] == n and not turns(lab)["pending"]
                assert len(lab.board()["orders"]) == n
            print("Per-request review, five distinct instructions, five paid calls and five drafts", flush=True)


def delegated_advice(lab):
    """One decision per actual change, never an approval by the secretary."""
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        with Terminal(lab).open("zh", 144, 48) as tty:
            api.tool = "chat_assignment"
            send(api, tty, "总经理继续管 a 七天，人员和目标可以直接找他商量两次。", action="appoint",
                 person=MANAGER, projects=["a"], days=7, level=1, advice_calls=2)
            appointment = pending(lab, tty)
            tty.wait("任内自动咨询总经理最多 2 次")
            assert not manager.checked
            approve(lab, api, tty, appointment)
            assert lab.api("director", action="manager")["policy"]["advice_calls"] == 2

            api.tool = "chat_staffing"
            manager.advice = dict(positions=["Independent QA"], people=[], alternatives=[],
                                  reason="Independent review", impact="One opening")
            args = dict(mode="hire", count=1, project="a", position="SECRETARY-INVENTED",
                        profile="desk", harness="pi")
            send(api, tty, "给 a 再补一个人，具体让总经理安排。", **args)
            tty.wait("总经理建议", also=("Independent QA", "任内咨询已用 1/2"), timeout=35)
            plan = pending(lab, tty)
            assert manager.checked == 1 and len(lab.board()["seats"]) == 2
            audit = lab.api("secretary", action="personal.request", id=plan["effect"]["coordination"]["request"])
            assert audit["state"] == "done" and audit["decision"]["decision"] == "manager_advice"
            assert audit["decision"]["epoch"] == 2
            assert approve(lab, api, tty, plan)["result"]["joined"] == 1
            assert MANAGER not in lab.board()["seats"] and lab.board()["leader"] == LEADER
            assert len(lab.board()["seats"]) == 3 and manager.checked == 1

            # Even an authorized project must not pull another project's brief
            # into the manager's context without a human review.
            send(api, tty, "给 a 增员一位，也给 other 安排一次检查。", **args)
            gate = pending(lab, tty)
            assert gate["effect"]["action"] == "consult_manager" and manager.checked == 1
            tty.keys("3", "Enter")
            tty.wait("已拒绝")

            api.tool, manager.advice = "chat_goal", SPEC
            send(api, tty, "给 a 登记报表导出目标。", project="a", action="create", dispatch="register",
                 outcome="SECRETARY-INVENTED", scope="SECRETARY-INVENTED", acceptance="x", verification="y")
            tty.wait("总经理建议", also=(SPEC["outcome"], "任内咨询已用 2/2"), timeout=35)
            plan = pending(lab, tty)
            assert not lab.board()["orders"] and manager.checked == 2
            tty.keys("3", "Enter")
            tty.wait("已拒绝")
            assert not lab.board()["orders"]

            api.tool = "chat_assignment"
            send(api, tty, "把总经理的等级调到可排队，别的都保留。", action="appoint",
                 person=MANAGER, level=2)
            changed = pending(lab, tty)
            tty.wait("已用 2 · 剩余 0")
            assert changed["effect"]["policy"]["advice_used"] == 2
            approve(lab, api, tty, changed)
            assert lab.api("director", action="manager")["policy"]["advice_used"] == 2
            api.tool = "chat_staffing"
            send(api, tty, "给 a 再补一位吧。", **args)
            gate = pending(lab, tty)
            assert gate["effect"]["coordination"]["source"] == "secretary" and manager.checked == 2
            assert gate["effect"]["create"] == 1 and gate["revision"] == 1
            tty.keys("3", "Enter")
            tty.wait("已拒绝")
            print("Two in-term consultations, only concrete changes require decisions. Mixed scope and exhausted allowance stop before dispatch.", flush=True)


def stop_consultation(lab):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        started, release = threading.Event(), threading.Event()

        def hold(*_):
            started.set()
            release.wait(timeout=30)
            return SPEC

        class CancellableReply(manager.RequestHandlerClass):
            def do_POST(self):
                try:
                    super().do_POST()
                except (BrokenPipeError, ConnectionResetError):
                    # Esc can close the loopback socket before the held reply.
                    if not started.is_set():
                        raise

        manager.RequestHandlerClass = CancellableReply
        manager.workflow = hold
        lab.api("director", action="appoint", epoch=1, agent=MANAGER, projects=["a"],
                level=1, expires_ms=4102444800000, advice_calls=1)
        with Terminal(lab).open("zh", 144, 48) as tty:
            api.tool = "chat_staffing"
            send(api, tty, "Hire one QA engineer for a, no paid reply", mode="hire",
                 count=1, project="a", profile="desk", harness="pi")
            gate = pending(lab, tty)
            assert gate["effect"]["action"] == "consult_manager" and not manager.checked
            tty.keys("3", "Enter")
            tty.wait("已拒绝")
            api.tool = "chat_goal"
            try:
                send(api, tty, "给 a 登记一个新的导出目标。", project="a", action="create",
                     dispatch="register", outcome="Reports", scope="export", acceptance="x", verification="y")
                assert started.wait(timeout=35)
                tty.wait("总经理拟案中", also=("Esc 中断",))
                live, = turns(lab)["pending"]
                assert live["state"] == "executing" and live["decision"]["call"] == 1
                tty.keys("Escape")
                lab.until(lambda: turns(lab), lambda page: not page["pending"] and
                          page["items"][-1]["status"] == "interrupted", timeout=10)
            finally:
                release.set()
            assert lab.api("secretary", action="personal.request", id=live["id"])["state"] == "cancelled"
            assert lab.api("director", action="manager")["policy"]["advice_used"] == 1
            assert not lab.board()["orders"] and manager.checked == 1
            print("Reply hold, Esc stops the running manager with no project writes", flush=True)


def long_secretary_turn(lab):
    # Reproduce the old 24-call cutoff with the same business views and
    # distinct queries. A direct assignment must go straight to one plan.
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        views = [dict(project="a", view=v) for v in ("progress", "attention", "delegations", "reports")]
        # Give each lookup a real matching record. Varying the query on
        # an empty result set is a stall, even when every input is unique.
        identity = turns(lab)["peer"]["address"]["identity"]
        db_path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=rw"
        with closing(sqlite3.connect(db_path, uri=True)) as db, db:
            for n in range(21):
                prompt = f"earlier-request-{n:02}"
                db.execute("""INSERT INTO personal_turns
                           (identity,request_id,digest,status,body,created_ms,updated_ms,seen_ms)
                           VALUES(?,?,?,'done',?,?,?,?)""",
                           (identity, nonce(), "fixture", json.dumps(dict(prompt=prompt, answer="ok")), n, n, n))
                views.append(dict(view="history", query=prompt))

        def script(api, messages, names):
            if (model_input(messages).get("continuation") or {}).get("state") == "done":
                return "REPORTED-1"
            if views:
                return "chat_lookup", views.pop(0)
            return "chat_goal", dict(project="a", action="create", dispatch="register",
                                     secretary_selection=True, **SPEC)

        api.script = script
        api.number = 1
        with Terminal(lab).open("zh", 144, 48) as tty:
            say(tty, "请秘书核对 a 的项目记录，登记一个测试草稿。")
            tty.wait("执行计划", also=("创建目标", SPEC["outcome"], SPEC["verification"]), timeout=60)
            plan = pending(lab, tty)
            turn = turns(lab)["items"][-1]
            assert turn["starts"] == 1 and not manager.checked and not lab.board()["orders"]
            assert plan["revision"] == 1 and plan["effect"]["action"] == "create"
            assert sum(c["state"] == "verified" for c in turn["calls"]) == 25
            assert approve(lab, api, tty, plan)["result"]["state"] == "DRAFT"
            assert len(lab.board()["orders"]) == 1 and not turns(lab)["pending"]
            print("25 direct reads, one secretary plan, one draft and automatic follow-up", flush=True)


def project_mandate(lab):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.spawn("8534")
        lab.api("director", action="appoint", epoch=1, agent=MANAGER, projects=["a"],
                level=2, expires_ms=4102444800000, advice_calls=4)
        with Terminal(lab).open("zh", 144, 48) as tty:
            api.tool = "chat_staffing"
            manager.advice = dict(positions=["Independent QA"], people=["8534"], alternatives=[],
                                  reason="Independent review", impact="One idle colleague")
            send(api, tty, "给 a 调一位空闲测试，让总经理安排。", mode="transfer", count=1,
                 project="a", profile="desk", harness="pi")
            tty.wait("REPORTED-1", timeout=35)
            page = turns(lab)
            assert not page["pending"] and manager.checked == 1
            assert "8534" in lab.board()["seats"] and lab.board()["leader"] == LEADER
            assert page["items"][-1]["continuation"]["result"]["managed_by"]["agent"] == MANAGER
            print("Manager transferred an idle member, no review or restart", flush=True)
            manager.advice = SPEC
            api.tool = "chat_goal"
            send(api, tty, "给 a 登记一个新的导出目标。", project="a", action="create",
                 dispatch="register", outcome="Reports", scope="export", acceptance="x", verification="y")
            tty.wait("REPORTED-2", timeout=35)
            assert not turns(lab)["pending"] and manager.checked == 2
            order, = lab.board()["orders"]
            assert order["outcome"] == SPEC["outcome"] and order["state"] == "DRAFT"
            print("Scoped manager goal recorded once and resumed", flush=True)
            api.tool = "chat_staffing"
            manager.advice = dict(positions=["Development"], people=[], alternatives=[],
                                  reason="Team full", impact="One new hire")
            send(api, tty, "给 a 补一位开发。", mode="fill", count=1,
                 project="a", profile="desk", harness="pi")
            tty.wait("总经理建议", also=("Development",), timeout=35)
            plan = pending(lab, tty)
            assert plan["effect"]["create"] == 1 and len(lab.board()["seats"]) == 3
            tty.keys("3", "Enter")
            tty.wait("已拒绝")
            assert len(lab.board()["seats"]) == 3 and manager.checked == 3
            print("New identities require a complete human review", flush=True)

            # With no secretary_selection flag, an explicit owner must
            # still be preserved even if the manager would choose someone else.
            # Keep the Leader paused while testing child allocation.
            lab.write("a", action="automatic", on=False)
            lab.write("a", action="publish", id=order["id"])
            api.tool = "chat_order"
            manager.advice = dict(owner="8534", outcome="Another task", scope="Reports", acceptance="OK")
            send(api, tty, "给 a 拆一个子单，指派给 " + MEMBER, action="create", project="a",
                 parent=order["id"], owner=MEMBER, outcome="Check CSV", scope="Report", acceptance="OK")
            plan = pending(lab, tty)
            assert plan["effect"]["input"]["owner"] == MEMBER and manager.checked == 3
            assert plan["revision"] == 1 and len(lab.board()["orders"]) == 1
            approve(lab, api, tty, plan)
            child, = [x for x in lab.board()["orders"] if x.get("parent") == order["id"]]
            assert child["owner"] == MEMBER
            send(api, tty, "把 a 的子单改派给 8534", action="reassign", project="a",
                 order=child["id"], owner="8534", note="QA")
            plan = pending(lab, tty)
            assert plan["effect"]["input"]["owner"] == "8534" and manager.checked == 3
            tty.keys("3", "Enter")
            tty.wait("已拒绝")
            assert next(x for x in lab.board()["orders"] if x["id"] == child["id"])["owner"] == MEMBER
            print("Explicit order owners stay in one reviewed plan on create and reassign", flush=True)



SPAWN = "给 MPA 项目发个需求，spawn 新 Agent 时可以直接配 Harness 和模型，不非得用默认实例。"
PROJECT = "My-Power-Agent"


def replay_lost_dispatch(lab, prompt):
    """The terminal went away before the Manager replied. Lose the first
    receipt body after commit, then replay the exact operation on a new host.
    """
    from dispatch_replay import read_rows
    from roadmap_lab import Local

    def completed():
        return read_rows(lab, """SELECT request_id, status FROM personal_turns
                         WHERE body->>'source'='local_human_composer' ORDER BY seq""")

    rows = lab.until(completed, lambda rows: rows and rows[0][1] in ("done", "interrupted"), timeout=45)
    (key, status), = rows
    assert status == "done"
    order, = lab.board(PROJECT)["orders"]
    with closing(Local(str(lab.root / "state/admin.sock"))) as connection:
        connection.request("POST", "/api/v1/secretary",
                           json.dumps(dict(action="personal.receipt", request_id=key)),
                           {"Content-Type": "application/json"})
        with connection.getresponse() as reply:
            assert reply.status == 200
            # Intentionally discard the entire receipt before parsing a byte.
    retry = dict(action="personal.send", request_id=key, text=prompt, fingerprint="changed-host")
    replay = lab.api("secretary", **retry)
    assert replay["replay"] and replay["status"] == "done"
    assert replay["continuation"]["result"]["goal"] == order["id"]
    assert replay["starts"] == 1 and not replay["progress"].get("wake")
    changed = lab.request("secretary", dict(retry, text=prompt + " 另外扩大到 tests 和 docs。"), code=409)
    assert "request_id_conflict" in str(changed)
    assert completed() == rows


def dispatch_replay(lab, baseline=False, prompt=SPAWN, registration=False):
    """V01. An ordinary dispatch ends locally. A draft still permits an
    adversarial continuation on the same human instruction.
    """
    from autonomy_lab import Gate, HostTrace
    ordinary = not (baseline or registration)
    first = dict(project=PROJECT, action="create", dispatch="register" if registration else "queue",
                 goal="Spawn config", work_kind="change", write_paths=["src"], **SPEC)
    second = dict(reversed(list(dict(first, goal="Spawn harness selection",
                                     write_paths=["src", "tests", "docs"]).items())))
    prior = []

    def script(api, messages, names):
        if any(m["role"] == "tool" for m in messages):
            return "REPLAY-CHECKED"
        continuation = model_input(messages).get("continuation") or {}
        if continuation.get("state") == "done":
            presented = continuation["result"]
            if not prior or presented["goal"] != prior[-1]["goal"]:
                prior.append(presented)
            if len(prior) == 1:
                manager.advice = dict(SPEC, outcome="Spawn with harness and model", scope="src, tests, docs")
                return "chat_goal", second
            return "DUPLICATE-RECEIPT"
        return "chat_goal", first

    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.new_project(PROJECT)
        lab.write(PROJECT, action="join", agent=LEADER, harness="pi", profile_id="desk", revision=1)
        lab.write(PROJECT, action="leader", agent=LEADER)
        lab.api("director", action="appoint", epoch=1, agent=MANAGER, projects=[PROJECT],
                level=2, expires_ms=4102444800000, advice_calls=4)
        manager.advice = dict(SPEC, outcome="Spawn options", scope="src")
        api.script = script
        if ordinary:
            gate = Gate(timeout=45)
            stack.callback(gate.release.set)
            answer = manager.workflow

            def hold_dispatch(*args):
                gate.hold()
                return answer(*args)

            manager.workflow = hold_dispatch
        wire = stack.enter_context(HostTrace(manager))
        # Only a draft can still issue a continuation. Drop that changed
        # model response and check the original receipt after the retry.
        desk = stack.enter_context(HostTrace(api, drop_reply=2 if registration else None))
        reviews = []
        with ExitStack() as terminal:
            tty = terminal.enter_context(Terminal(lab).open("zh", 144, 48))
            say(tty, prompt)
            if ordinary:
                assert gate.entered.wait(35) and not lab.board(PROJECT)["orders"]
                terminal.close()
                gate.release.set()
                replay_lost_dispatch(lab, prompt)
            while True:
                page = lab.until(lambda: turns(lab), lambda p: p["items"] and (
                    p["items"][-1]["status"] in ("done", "interrupted")
                    or any(row["state"] == "pending" and row["id"] not in reviews
                           for row in p["pending"])), timeout=40)
                if page["items"][-1]["status"] in ("done", "interrupted"):
                    break
                request, = page["pending"]
                assert baseline and len(reviews) < 3, (request["effect"]["action"], request["revision"])
                tty.wait("仅批准本版", timeout=12)
                reviews.append(request["id"])
                tty.keys("1", "Enter")
            turn = page["items"][-1]
            orders = lab.board(PROJECT)["orders"]
            db_path = (lab.root / "state/mailbox.sqlite3").as_uri() + "?mode=ro"
            with closing(sqlite3.connect(db_path, uri=True)) as db:
                # A completed Run disappears from the board's active field.
                # Count persisted effects, including any very short attempt.
                runs, = db.execute("SELECT count(*) FROM work_runs").fetchone()
                notifications, = db.execute("""SELECT count(*) FROM personal_turns
                                              WHERE body->>'source'='order_result'""").fetchone()
                if first["dispatch"] in ("queue", "register"):
                    assert runs == notifications == 0
                if not baseline:
                    operations = db.execute("""SELECT id FROM chat_requests WHERE turn=?
                                            ORDER BY seq""", (turn["request_id"],)).fetchall()
                    assert len(operations) == 2
                    for (plan,) in operations:
                        card = lab.api("secretary", action="personal.request", id=plan)
                        result = lab.api("secretary", action="personal.decide", decision="approve",
                                         id=plan, revision=card["revision"], review_id=card["review_id"])
                        assert result["replay"] and result["result"]["goal"] == orders[0]["id"]
                        assert not result.get("resume")
                    assert lab.board(PROJECT)["orders"] == orders
                    receipts = db.execute("""SELECT result FROM chat_calls WHERE turn=? AND
                                             result->>'replay'=1""", (turn["request_id"],)).fetchall()
                    if registration:
                        (receipt,), = receipts
                        receipt = json.loads(receipt)
                        assert receipt["result"]["goal"] == orders[0]["id"]
                        assert receipt["scope_changes"]["write_paths"] == dict(
                            original=["src"], ignored=["src", "tests", "docs"])
                        assert any(event == "dropped" for event, *_ in desk.events())
                        assert orders[0]["state"] == "DRAFT"
                    else:
                        assert not receipts and not prior and desk.posts == 1 and turn["starts"] == 1
                        assert orders[0]["state"] != "DRAFT"
                    approvals, = db.execute("""SELECT count(*) FROM chat_requests WHERE turn=? AND
                                             decision->>'decision'='approve'""", (turn["request_id"],)).fetchone()
                    assert approvals == 0
                ledger = db.execute("""SELECT r.revision, r.body->>'$.effect.action', r.state,
                                      r.decision->>'decision', r.receipt->>'$.result.goal'
                                      FROM chat_requests r WHERE r.turn=? ORDER BY r.seq""",
                                    (turn["request_id"],)).fetchall()
                steps = db.execute("""SELECT s.step, count(*) FROM chat_plan_steps s
                                      JOIN chat_requests r ON s.request=r.id WHERE r.turn=?
                                      GROUP BY s.step ORDER BY s.step""",
                                   (turn["request_id"],)).fetchall()
            print("V01", dict(status=turn["status"], reason=turn.get("reason"),
                              manager_http_posts=wire.posts, manager_confirmed=wire.accepted,
                              manager_events=wire.events(), secretary_events=desk.events(),
                              ledger=ledger, steps=steps,
                              orders=[(o["id"], o["write_paths"]) for o in orders]), flush=True)
            print("AUTONOMY " + json.dumps(dict(user_actions=1+len(reviews),
                  model_requests=manager.posts+api.posts, dispatches=manager.checked,
                  approvals=len(reviews), roots=len(orders), runs=runs, notifications=notifications)),
                  flush=True)
            assert turn["status"] == "done" and not page["pending"]
            assert wire.accepted == manager.checked == dict(steps)["manager_sent"] == len(orders) == (2 if baseline else 1)
            assert orders[0]["write_paths"] == ["src"]
            assert [r[4] for r in ledger if r[4]] == [o["id"] for o in orders]
            if baseline:
                assert reviews and len(prior) == 2
            else:
                assert not reviews


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V01", "V02", "V03"])
    parser.add_argument("--baseline", action="store_true")
    parser.add_argument("--registration", action="store_true",
                        help="V01 control using the same request with a resumable draft")
    args = parser.parse_args()
    if args.registration and (args.case != "V01" or args.baseline):
        parser.error("--registration applies only to candidate V01")
    if args.case:
        with tempfile.TemporaryDirectory(prefix="mpa-replay-") as home:
            lab = Lab(Path(home))
            if args.case == "V01":
                dispatch_replay(lab, args.baseline, registration=args.registration)
            else:
                assert not args.baseline
                from dispatch_replay import device_races, independent_goals
                (independent_goals if args.case == "V02" else device_races)(lab)
        raise SystemExit(0)

    with tempfile.TemporaryDirectory(prefix="mpa-long-turn-") as home:
        long_secretary_turn(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-project-mandate-") as home:
        project_mandate(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-recover-goal-") as home:
        recover_goal(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-stop-manager-") as home:
        stop_consultation(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-per-matter-") as home:
        per_matter_advice(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-allowance-") as home:
        delegated_advice(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-manager-model-") as home:
        choose_runtime(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-handoff-") as home:
        run(Lab(Path(home)))
