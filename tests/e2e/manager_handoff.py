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


def pause_claims(lab, project="a"):
    # The desk and manager accounts are real Pi hosts. Neither is a worker
    # fixture. Keep the dispatched orders available for inspection until the
    # separate execution scenarios exercise worker claims and receipts.
    if "stopped" in lab.board(project):
        lab.write(project, action="automatic", on=False)
        assert lab.board(project)["stopped"]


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
    protocol = lab.board("other").get("dispatch_protocol")
    hold = dict(dispatch_protocol=protocol, dispatch_intent="hold") if protocol == "order.dispatch.v1" else {}
    lab.write("other", action="create", outcome="other-project-SECRET",
              scope="report", acceptance="checked", **hold)
    lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["a"],
            level=1, expires_ms=4102444800000)
    return manager, api


def run(lab):
    """Only concrete appointments get a review. Replaying one is harmless."""
    from manager_routing import Dispatch
    with ExitStack() as stack:
        d = Dispatch(lab, stack)
        d.appoint()
        order = d.task("请给 a 登记一个草稿目标，先别开工。", route="manager",
                       args=dict(project="a", action="create", dispatch="register", outcome="Export"))
        assert order["state"] == "DRAFT" and d.trace.accepted == 1
        d.manager.advice = dict(positions=["Independent QA"], people=[], alternatives=[],
                                reason="Keep testing independent", impact="One new hire")
        d.send("请给 a 工程补一位测试。", tool="chat_staffing", args=dict(mode="hire", count=1,
               project="a", position="SECRETARY-INVENTED", profile="desk", harness="pi"))
        _, (review,) = d.wait()
        assert d.trace.accepted == 2 and len(lab.board()["seats"]) == 2
        assert review["effect"]["people"][0]["position"] == "Independent QA"
        assert review["effect"]["personnel_changes"]
        receipt = d.decide(review, "approve")
        assert receipt["receipt"]["result"]["joined"] == 1
        d.wait()
        assert d.trace.accepted == 2 and len(lab.board()["seats"]) == 3
        d.send("请秘书给 a 工程物色一个做界面的，先给我瞅瞅。", tool="chat_staffing",
               args=dict(mode="hire",count=1,project="a",profile="desk",harness="pi",
                         secretary_selection=True,position="UI"))
        _, (second,) = d.wait()
        assert second["revision"] == 1 and second["effect"]["people"][0]["position"] == "UI"
        assert second["effect"]["coordination"]["source"] == "user" and d.trace.accepted == 2
        d.decide(second, "deny")
        assert len(lab.board()["seats"]) == 3
        print("Reviewed appointment, denied selection and draft retained across retries", flush=True)
        d.manager.advice = dict(positions=["Development"], people=[], alternatives=[],
                                reason="Team full", impact="One new hire")
        d.send("请给 a 工程补一位开发。", tool="chat_staffing",
               args=dict(mode="fill", count=1, project="a", profile="desk", harness="pi"))
        _, (fill,) = d.wait()
        assert fill["effect"]["create"] == 1 and d.trace.accepted == 3
        d.decide(fill, "deny")
        assert len(lab.board()["seats"]) == 3 and d.trace.accepted == 3
        print("Filling a shortage needs a real appointment decision",flush=True)


def transfer_and_revocation(lab):
    """A free candidate still needs an appointment. Check both office epochs."""
    from manager_routing import Dispatch
    with ExitStack() as stack:
        d = Dispatch(lab, stack)
        active = d.appoint()
        candidate = "8534"
        lab.spawn(candidate)
        d.manager.advice = dict(positions=["Independent QA"], people=[candidate], alternatives=[],
                                reason="Independent review", impact="One idle colleague")
        d.send("给 a 调一位空闲测试，让总经理安排。", tool="chat_staffing",
               args=dict(mode="transfer", count=1, project="a", profile="desk", harness="pi"))
        _, (transfer,) = d.wait()
        change, = transfer["effect"]["personnel_changes"]
        assert change["id"] == candidate and change["before"] is None
        assert change["after"]["role"] == "member" and candidate not in lab.board()["seats"]
        assert transfer["effect"]["coordination"]["binding"]["dispatcher"] == MANAGER
        assert d.trace.accepted == 1
        d.decide(transfer, "approve")
        d.wait()
        assert candidate in lab.board()["seats"] and lab.board()["leader"] == LEADER
        assert d.trace.accepted == 1
        print("Idle colleague joined exactly once after reviewing the actual roster difference",flush=True)

        d.manager.advice = SPEC
        order = d.task("给 a 登记一个新的导出目标。", route="manager",
                       args=dict(project="a", action="create", dispatch="register", **SPEC))
        assert order["outcome"] == SPEC["outcome"] and order["state"] == "DRAFT"
        lab.write("a", action="publish", id=order["id"])
        d.manager.advice = dict(owner=MEMBER, outcome="Check retries", schedule="First")
        d.send("请给 a 的导出任务拆一步，安排个人测重试，先给我看方案。", tool="chat_order",
               args=dict(action="create",project="a",parent=order["id"],outcome="Check retries",
                         scope="Export",acceptance="No duplicate rows"))
        _, (allocation,) = d.wait()
        assert allocation["input"]["owner"] == MEMBER and d.trace.accepted == 3
        assert "personnel_changes" not in allocation["effect"]
        before = lab.board()
        lab.api("director", action="dismiss", epoch=active["epoch"])
        lab.api("secretary", action="personal.decide", id=allocation["id"], revision=allocation["revision"],
                review_id=allocation["review_id"], decision="approve")
        lab.until(lambda: turns(lab), lambda p: not p["pending"],timeout=20)
        assert lab.board() == before and d.trace.accepted == 3
        print("Dismissal before the requested review blocked the old allocation",flush=True)


def recover_goal(lab):
    """Exercise the actual MCP bridge. Only the two model replies are scripted."""
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        pause_claims(lab)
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
                level=2, expires_ms=4102444800000)
        goal = dict(action="create", project="a", dispatch="execute", goal="Local date",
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
            assert "advice_used" not in lab.api("director", action="manager")["policy"]
            api.script = proposed
            send(api, tty, "让 a 接着把时钟做完，改动范围仍是 src。", **goal)
            lab.until(lambda: turns(lab), lambda p: p["items"][-1]["status"]=="done" and
                      p["items"][-1]["text"].startswith("让 a"), timeout=35)
            assert not turns(lab)["pending"] and manager.checked == 2
            order, = lab.board()["orders"]
            assert order["write_paths"] == ["src"] and order["state"] == "READY"
            assert not lab.board()["automatic"]
            print("Failure explanation stayed read-only. The requested change queued exactly once.", flush=True)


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
            second = pending(lab, tty)
            assert second["effect"]["personnel_changes"]
            tty.wait("提案人", also=(f"总经理 #{MANAGER}", "Independent QA"))
            assert manager.checked == 1
            assert second["effect"]["create_profiles"][0]["model"] == chosen["model"]
            assert len(lab.board()["seats"]) == len(lab.api("models", action="list")["profiles"]) == 1
            tty.keys("1", "Enter")
            tty.wait("HIRE-VERIFIED", timeout=35)
            assert len(lab.board()["seats"]) == len(lab.api("models", action="list")["profiles"]) == 2
            assert manager.checked == 1
            print("Model choice before manager dispatch; reviewed runtime preserved", flush=True)



def ongoing_dispatch(lab):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        lab.api("director", action="dismiss", epoch=1)
        with Terminal(lab).open("zh", 144, 48) as tty:
            api.tool = "chat_assignment"
            send(api, tty, "任命 8531 为总经理，负责 a 七天，授权他安排工作。", action="appoint",
                 person=MANAGER, projects=["a"], days=7, level=2)
            appointment = pending(lab, tty)
            tty.wait("总经理可在上述项目内直接派单")
            assert appointment["effect"]["policy"]["level"]==2
            assert not manager.checked
            approve(lab, api, tty, appointment)
            api.tool = "chat_goal"
            for n in range(1, 6):
                manager.advice = dict(SPEC, outcome=f"Export pass {n}")
                send(api, tty, f"给 a 登记一个新的导出目标，第 {n} 批。", project="a", action="create",
                     dispatch="register", outcome=f"Reports {n}", scope="export", acceptance="x", verification="y")
                tty.wait("REPORTED-" + str(n + 1), timeout=35)
                policy = lab.api("director", action="manager")["policy"]
                assert not set(policy).intersection(("advice_per_matter","advice_calls","advice_used"))
                assert manager.checked == n and not turns(lab)["pending"]
                assert len(lab.board()["orders"]) == n
            print("One appointment followed by five distinct instructions and five drafts", flush=True)


def delegated_advice(lab):
    """One decision per actual change, never an approval by the secretary."""
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        with Terminal(lab).open("zh", 144, 48) as tty:
            api.tool = "chat_assignment"
            send(api, tty, "总经理继续担任 a 的顾问七天。", action="appoint",
                 person=MANAGER, projects=["a"], days=7, level=1)
            appointment = pending(lab, tty)
            tty.wait("L1")
            assert not manager.checked
            approve(lab, api, tty, appointment)
            assert lab.api("director", action="manager")["policy"]["level"] == 1

            api.tool = "chat_staffing"
            manager.advice = dict(positions=["Independent QA"], people=[], alternatives=[],
                                  reason="Independent review", impact="One opening")
            args = dict(mode="hire", count=1, project="a", position="SECRETARY-INVENTED",
                        profile="desk", harness="pi")
            send(api, tty, "给 a 再补一个人，具体让总经理安排。", **args)
            tty.wait("提案人", also=(f"总经理 #{MANAGER}", "Independent QA"), timeout=35)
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

            api.tool = "chat_goal"
            send(api, tty, "给 a 登记报表导出目标。", project="a", action="create", dispatch="register",
                 outcome="Export")
            lab.until(lab.board, lambda b:len(b["orders"])==1)
            assert manager.checked == 1 and not turns(lab)["pending"]
            print("Advisor recommended membership, mixed scope stopped and scheduling stayed with the Leader", flush=True)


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
                level=2, expires_ms=4102444800000)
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
                frame = tty.wait("总经理拟案中", also=("Esc 中断", "Ctrl+O"))
                live, = turns(lab)["pending"]
                assert live["state"] == "executing" and live["decision"]["decision"] == "manager_advice"
                tty.keys("C-o")
                detail = tty.wait("继续在后台咨询", also=("中断咨询",))
                assert "待处理请求" not in frame and "总经理进度" in frame
                assert "总经理拟案中" in detail
                for label in ("方案核对", "未批方案", "待批", "另行核对", "仅批准本版"):
                    assert label not in detail, label
                tty.keys("1", "Enter")
                tty.wait("总经理拟案中", also=("Esc 中断",), absent=("中断咨询",))
                tty.keys("Escape")
                lab.until(lambda: turns(lab), lambda page: not page["pending"] and
                          page["items"][-1]["status"] == "interrupted", timeout=10)
            finally:
                release.set()
            assert lab.api("secretary", action="personal.request", id=live["id"])["state"] == "cancelled"
            assert "advice_used" not in lab.api("director", action="manager")["policy"]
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
            if any("chat_goal" in str(m) for m in messages if m["role"] == "tool"):
                return "DRAFT-NOT-CREATED"
            return "chat_goal", dict(project="a", action="create", dispatch="register", **SPEC)

        api.script = script
        api.number = 1
        with Terminal(lab).open("zh", 144, 48) as tty:
            say(tty, "请秘书核对 a 的项目记录，登记一个测试草稿。")
            tty.wait("REPORTED-1",timeout=60)
            page=turns(lab)
            turn=page["items"][-1]
            assert not manager.checked and not page["pending"]
            assert sum(c["state"] == "verified" for c in turn["calls"]) == 25
            order,=lab.board()["orders"]
            assert order["state"]=="DRAFT"
            print("25 direct reads and a single automatic draft",flush=True)


def project_mandate(lab):
    from manager_routing import Dispatch, personnel
    with ExitStack() as stack:
        d=Dispatch(lab,stack)
        personnel(d)
        print("Existing members can receive and exchange tasks without a new appointment",flush=True)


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
    first = dict(project=PROJECT, action="create",
                 dispatch="register" if registration else "queue" if baseline else "execute",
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
                level=2, expires_ms=4102444800000, **(dict(advice_calls=4) if baseline else {}))
        if ordinary:
            pause_claims(lab, PROJECT)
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
    with tempfile.TemporaryDirectory(prefix="mpa-transfer-review-") as home:
        transfer_and_revocation(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-project-mandate-") as home:
        project_mandate(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-recover-goal-") as home:
        recover_goal(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-stop-manager-") as home:
        stop_consultation(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-per-matter-") as home:
        ongoing_dispatch(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-allowance-") as home:
        delegated_advice(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-manager-model-") as home:
        choose_runtime(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-handoff-") as home:
        run(Lab(Path(home)))
