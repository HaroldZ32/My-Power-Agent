"""V12: compare manual and default-home order workflows in separate disposable labs.

Real Pi transport, scripted loopback choices. For each reviewable action, replay
a wrong review and revision, restart with plans disabled, deny the original plan,
revoke a fresh plan, then approve and replay a third one. See verification-orders-m70.
"""
import contextlib
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from baseline_r01_r12 import model_input, parse_tool_msgs
from personal_tools import say, setup, turns
from plan_lab import approve, proposed, send
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def make_idle_git_project(lab, name="idle-proj"):
    env = dict(
        lab.env,
        GIT_AUTHOR_NAME="Fixture",
        GIT_COMMITTER_NAME="Fixture",
        GIT_AUTHOR_EMAIL="test@example.invalid",
        GIT_COMMITTER_EMAIL="test@example.invalid",
    )
    source = lab.home / f"git-{name}"
    (source / "src").mkdir(parents=True)
    (source / "src/main.txt").write_text("hello\n")
    for args in [
        ["init", "-q", "-b", "develop"],
        ["add", "src/main.txt"],
        ["commit", "-qm", "init"],
    ]:
        subprocess.run(["git", *args], cwd=source, env=env, check=True, timeout=10)
    lab.cli(
        "mpa_project",
        "--no-auto-launch",
        "--json",
        "new",
        "--name",
        name,
        "--location",
        str(source),
    )


def stop_open_grant(lab, project="alpha"):
    b = lab.board(project)
    grants = lab.work(
        project, action="grant.list", expected_instance=b["instance"]
    )["grants"]
    for g in grants:
        if g.get("closed_ms") is None:
            lab.work(
                project,
                action="grant.stop",
                grant_id=g["grant_id"],
                expected_instance=b["instance"],
                request_id=nonce(),
            )


def issue_grant(lab, goal_id, max_calls=1, children="scope", project="alpha"):
    stop_open_grant(lab, project)
    b = lab.board(project)
    deadline_ms = int((time.time() + 300) * 1000)
    prev = lab.work(
        project,
        action="grant.preview",
        expected_instance=b["instance"],
        goal=goal_id,
        max_calls=max_calls,
        deadline_ms=deadline_ms,
        children=children,
        meetings=False,
    )
    return lab.work(
        project,
        action="grant.apply",
        expected_instance=b["instance"],
        goal=goal_id,
        max_calls=max_calls,
        deadline_ms=deadline_ms,
        children=children,
        meetings=False,
        review_id=prev["review_id"],
        request_id=nonce(),
    )["grant_id"]


def park_root_waiting(lab, r1, project="alpha"):
    b = lab.board(project)
    r_row = next(o for o in b["orders"] if o["id"] == r1)
    if r_row["state"] == "READY":
        issue_grant(lab, r1, max_calls=1, children="none", project=project)
        lab.until(
            lambda: {"b": lab.board(project)},
            lambda w: any(
                o["id"] == r1 and o["state"] == "WAITING"
                for o in w["b"]["orders"]
            )
            and not w["b"]["active_runs"],
        )
        stop_open_grant(lab, project)


def capture(lab):
    board = lab.board("alpha")
    return {
        "alpha": board,
        "idle-proj": lab.board("idle-proj"),
        "questions": lab.request("projects/alpha/questions")["questions"],
        "grants": lab.work("alpha", action="grant.list", expected_instance=board["instance"])["grants"],
    }


def comparable(snapshot, ids):
    # Names are fixed by the fixture, not inferred from the order titles returned
    # by either path. Keep order links, queue ordering, version numbers, worker
    # evidence, decision text, scope and budget. Local IDs and times will differ.
    aliases = {ids[k]: k for k in ("r1", "r2", "s1", "s2", "active_gid") if ids[k]}
    opaque = {"run", "delivery_run", "snapshot", "snapshot_id", "snapshot_base", "appointment",
              "checkpoint", "root_revision", "instance", "question_id", "scope_id", "grant_id",
              "request_id", "submission_id"}

    def stable(value, key=None):
        if isinstance(value, list):
            return [stable(item) for item in value]
        if isinstance(value, dict):
            return {k: stable(v, k) for k, v in value.items()}
        if value in aliases:
            return aliases[value]
        if value is not None and key and (key.endswith("_ms") or key in opaque
                                         or (key == "id" and str(value).startswith("Q-"))):
            return "<generated>"
        return value

    def board(name):
        return {k: snapshot[name][k] for k in ("project", "version", "enabled", "priority",
                                               "automatic", "leader", "orders", "active_runs")}

    grants = []
    for grant in snapshot["grants"]:
        row = {k: grant[k] for k in ("goal", "grant_id", "state", "leader", "grantor", "max_calls",
                                     "remaining", "meetings", "children", "write_paths", "in_flight")}
        row["approved"] = sorted(aliases[k] for k in grant["approved"])
        row["claims"] = [(c["kind"], aliases[c["target"]]) for c in grant["claims"]]
        grants.append(row)
    return stable(dict(alpha=board("alpha"), idle=board("idle-proj"), grants=grants,
                       questions=snapshot["questions"]))


def check_answer_delivery(lab, project, board, reply):
    # The work-board leader is an on-demand seat. Only a resident project
    # leader takes precedence over the original asker in answer_question_tx.
    with sqlite3.connect(lab.root / "state/mailbox.sqlite3") as db:
        resident, asker = db.execute(
            "SELECT p.leader_id,q.asked_by FROM projects p JOIN human_questions q "
            "ON p.name=q.project_name WHERE p.name=? AND q.id=?",
            (project, "HQ-LIVE-01")).fetchone()
        recipients = db.execute("SELECT recipient FROM messages WHERE submission=?",
                                (reply["submission_id"],)).fetchall()
    assert board["leader"] == "8601" and resident is None and asker == "8602"
    assert recipients == [(asker,)] and reply["delivered_to"] == asker and not reply.get("git_grant")


def control(lab, project, args, board):
    """Apply the independent user-0 input, without reading a secretary plan."""
    action = args["action"]
    if action == "answer_question":
        reply = lab.request(f"projects/{project}/questions/{args['question_id']}/answer",
                            dict(answer=args["answer_text"], expected_instance=board["instance"]))
        check_answer_delivery(lab, project, board, reply)
    elif action in ("grant.pause", "grant.stop"):
        req = dict(args, expected_instance=board["instance"])
        if action == "grant.pause":
            req["deadline_ms"] = int((time.time() + 3600) * 1000)
            req["review_id"] = lab.work(project, **dict(req, action="grant.preview"))["review_id"]
        reply = lab.work(project, request_id=nonce(), **req)
        assert reply["state"] == ("paused_queue" if action == "grant.pause" else "revoked")
        assert not reply["in_flight"]
    else:
        reply = lab.write(project, **args)
    assert reply["ok"]
    if "id" in args:
        assert reply["id"] == args["id"]
    if "version" in reply:
        assert reply["version"] == lab.board(project)["version"]
    return reply.get("id")


def decision(plan):
    return dict(action="personal.decide", id=plan["id"], revision=plan["revision"],
                review_id=plan["review_id"], decision="approve")


def saved(lab, plan):
    return lab.api("secretary", action="personal.request", id=plan["id"])


def pending(lab, project, args, board):
    plan, = turns(lab)["pending"]
    assert plan["kind"] == "plan" and plan["tool"] == "chat_order"
    effect = plan["effect"]
    assert effect["action"] == args["action"].replace(".", "_")
    target = effect["target"]
    assert target["project"] == project and target["instance"] == board["instance"]
    assert target["version"] == board["version"]
    for key, value in args.items():
        assert effect["input"][key] == value, (key, effect["input"], args)
    if "id" in args:
        assert effect["work_order"]["id"] == args["id"]
    if args["action"] == "answer_question":
        assert effect["input"]["grant_git_once"] is None and effect["input"]["grant_git_branch"] is None
    return plan


def disabled_discovery():
    """Text imitating a successful write cannot substitute for an unadvertised tool."""
    def script(api, _messages, names):
        assert all(any(n.endswith(tool) for n in names) for tool in ("chat_lookup", "chat_question"))
        assert not any(n.endswith(("chat_goal", "chat_order", "chat_follow")) for n in names)
        return '{"tool":"chat_order","action":"clear_queue","status":"CANCELLED","receipt":"UNTRUSTED-TEXT"}'

    with tempfile.TemporaryDirectory(prefix="mpa-no-plans-") as root, contextlib.ExitStack() as stack:
        lab = Lab(Path(root), review_reads=True)
        lab.env["MPA_CHAT_PLANS"] = "off"
        api = setup(lab, stack, script)
        lab.new_project("alpha")
        lab.spawn("8601")
        lab.write("alpha", action="join", agent="8601", harness="pi")
        lab.write("alpha", action="leader", agent="8601")
        lab.write("alpha", action="create", outcome="Keep this order", scope="test", acceptance="verify")
        before = lab.board("alpha")
        with Terminal(lab).open("zh", 118, 36) as tty:
            say(tty, "把 alpha 排队的工单都撤了")
            tty.wait("UNTRUSTED-TEXT", absent=("仅批准本版", "平台回执", "正在回复"), timeout=35)
        page = turns(lab)
        turn, = page["items"]
        assert api.posts == 1 and not turn.get("calls") and not turn.get("business")
        assert not page["pending"] and lab.board("alpha") == before
        print("No plan tools or fallback writes while MPA_CHAT_PLANS=off", flush=True)



def disabled_approval(lab, stack, api, req):
    """Shut off plans after showing a real approval, then retry that exact decision."""
    api.process.terminate()
    api.process.wait(15)
    lab.env["MPA_CHAT_PLANS"] = "off"
    with lab.serve():
        assert saved(lab, req)["state"] == "pending"
        error = lab.request("secretary", decision(req), code=400)
        assert error["error"] == "chat_plans_disabled"
        assert saved(lab, req)["state"] == "pending"
    del lab.env["MPA_CHAT_PLANS"]
    api.process = stack.enter_context(lab.serve())


def check_rejections(lab, stack, api, tty, propose, before, read=None):
    if read is None:
        def read():
            return capture(lab)

    for action in ("deny", "revoke"):
        req = propose()
        approve = decision(req)
        for changed, expected in ((dict(review_id="obsolete"), "stale_review"),
                                  (dict(revision=req["revision"] + 1), "stale_chat_request")):
            assert lab.request("secretary", dict(approve, **changed), code=409)["error"] == expected
            assert saved(lab, req)["state"] == "pending" and read() == before
        if action == "deny":
            disabled_approval(lab, stack, api, req)
            assert read() == before
            tty.keys("3", "Enter")
            denied = lab.until(lambda: saved(lab, req), lambda r: r["state"] == "denied", timeout=15)
            tty.wait("本次申请未获批准", absent=("正在回复", "仅批准本版"), timeout=25)
            tty.keys("C-r")
            tty.wait("●", also=("秘书",), absent=("Ctrl+R 重连",))
            assert denied["state"] == denied["receipt"]["unified_state"] == "denied"
            assert not denied["receipt"].get("completed")
            expected = "request_id_conflict"
        else:
            tty.keys("Escape")
            tty.wait("已暂缓", absent=("仅批准本版",))
            say(tty, "/revoke")
            tty.wait("已撤权")
            revoked = saved(lab, req)
            assert revoked["state"] == "revoked" and not (revoked.get("receipt") or {}).get("completed")
            expected = "inactive_chat_request"
        assert lab.request("secretary", approve, code=409)["error"] == expected
        assert not turns(lab)["pending"] and read() == before


def stored_state(order):
    # User 0's board renders a READY order as LOCKED while blockers remain.
    # Compare the board label and all blockers separately in comparable().
    if order["state"] == "LOCKED":
        assert order["blockers"]
        return "READY"
    return order["state"]


def check_receipt(lab, plan, project, args, before, after):
    receipt = saved(lab, plan)["receipt"]
    assert receipt["confirmed"] and receipt["unified_state"] == "completed"
    assert receipt["review_id"] == plan["review_id"] and receipt["revision"] == plan["revision"]
    step, = receipt["completed"]
    result = receipt["result"]
    action = args["action"]
    board = after[project]
    assert step["instance"] == board["instance"]
    for row in (step, result):
        assert row["project"] == project and row["action"] == action.replace(".", "_")
        assert row["board_version"] == board["version"]
    assert result["version"] == board["version"]
    if action == "answer_question":
        assert result["question_id"] == args["question_id"] and result["status"] == "answered"
        check_answer_delivery(lab, project, board, result)
    elif action in ("grant.pause", "grant.stop"):
        if action == "grant.pause":
            assert result["goal"] == args["goal"] and result["grant_state"] == "paused_queue"
        else:
            assert result["grant_id"] == args["grant_id"] and result["grant_state"] == "revoked"
    if "id" in args or action == "create":
        oid = result["order_id"]
        if action == "create":
            assert oid not in [o["id"] for o in before["orders"]]
        else:
            assert oid == args["id"]
        order = next(o for o in board["orders"] if o["id"] == oid)
        assert step["order_id"] == oid and result["state"] == stored_state(order)
        assert result["order_version"] == order["version"]
        if action == "scope.decide":
            assert result["scope_id"] == args["scope_id"] and result["approved"] == args["approve"]
        else:
            assert result["queue_position"] == board["orders"].index(order) + 1
            assert result["before_state"] == next((stored_state(o) for o in before["orders"] if o["id"] == oid), None)
            for key in ("hold", "approval", "owner"):
                assert result[key] == order[key]
    elif action != "answer_question":
        for key in ("enabled", "priority", "automatic"):
            assert result[key] == board[key]
    replay = lab.api("secretary", **decision(plan))
    assert replay["replay"] and replay["result"] == result and replay["completed"] == receipt["completed"]
    assert saved(lab, plan)["receipt"] == receipt and capture(lab) == after
    return result.get("order_id")


def retry_integration(home):
    """Interrupt an actual snapshot composition, then replay its original selection."""
    from first_project import PROJECT, login_workflow
    from model_meeting import CHECK, DEV, QA

    with tempfile.TemporaryDirectory(prefix="mpa-retry-") as root, contextlib.ExitStack() as stack:
        lab = Lab(Path(root), review_reads=True)
        lead = "8601"
        engine = lab.account(stack, "engineering", lead, "pi")
        api = setup(lab, stack, proposed)
        lab.profile("engineering")
        lab.new_project(PROJECT, {"verify_login.py": CHECK, "login.py": "# stub"})
        for agent in (lead, DEV, QA):
            lab.spawn(agent)
            lab.write(PROJECT, action="join", agent=agent, harness="pi", profile_id="engineering", revision=1)
        lab.write(PROJECT, action="leader", agent=lead)
        goal = lab.write(PROJECT, action="create", outcome="Implement lockout", scope="Login only",
                         acceptance="Verify independently", write_paths=["login.py"], require_independent=True)["id"]
        stages, evidence = login_workflow(lab, engine, goal, lead, DEV, QA)
        db = stack.enter_context(contextlib.closing(sqlite3.connect(lab.root / "state/mailbox.sqlite3")))
        # Block only the claim, so we can take the private refs offline without
        # disturbing the independent worker's earlier submission or its review.
        db.execute("""CREATE TRIGGER pause_build BEFORE UPDATE OF state ON snapshot_compositions
                    WHEN new.state='building' BEGIN SELECT RAISE(ABORT,'test interruption'); END""")
        grant = issue_grant(lab, goal, max_calls=5, project=PROJECT)

        def board():
            return lab.board(PROJECT)

        queued = lab.until(board, lambda b: (b["orders"][0].get("integration") or {}).get("state") == "queued"
                           and not b["active_runs"], timeout=60)
        iid = queued["orders"][0]["integration"]["id"]
        api.process.terminate()
        api.process.wait(15)
        db.execute("DROP TRIGGER pause_build")
        repo = lab.home / "data/snapshots" / (queued["instance"] + ".git")
        refs, saved_refs = repo / "refs/mpa/snapshots", repo / "interrupted"
        refs.rename(saved_refs)
        try:
            api.process = stack.enter_context(lab.serve())
            lab.until(board, lambda b: b["orders"][0]["integration"]["state"] == "failed", timeout=30)
        finally:
            saved_refs.rename(refs)

        def inspect():
            return lab.work(PROJECT, action="integration.get", id=iid)

        def current():
            return board(), inspect(), lab.work(PROJECT, action="grant.list", expected_instance=queued["instance"])

        before, failed, grants = current()
        assert failed["step"] == 0 and failed["detail"]["reason"] and failed["plan"]["target"] == goal
        assert failed["plan"]["selected"] == [before["orders"][1]["id"]]
        assert grants["grants"][0]["grant_id"] == grant and grants["grants"][0]["remaining"] == 2
        if home:
            api.tool = "chat_order"
            with Terminal(lab).open("zh", 128, 40) as tty:
                def propose():
                    send(api, tty, "重试 my-app 登录模块之前失败的集成", project=PROJECT,
                         action="integration_retry", integration_id=iid)
                    tty.wait("重试失败集成任务", also=("仅批准本版",), timeout=35)
                    plan, = turns(lab)["pending"]
                    effect = plan["effect"]
                    assert plan["tool"] == "chat_order" and effect["action"] == "integration_retry"
                    assert effect["target"]["instance"] == queued["instance"]
                    assert effect["work_order"]["id"] == goal
                    assert effect["input"] == dict(action="integration.retry", id=iid)
                    assert effect["integration"]["reason"] == failed["detail"]["reason"]
                    assert current() == (before, failed, grants)
                    return plan

                check_rejections(lab, stack, api, tty, propose, (before, failed, grants), current)
                plan = propose()
                result = approve(lab, api, tty, plan)["result"]
                assert result["integration_id"] == iid and result["integration_state"] == "queued"
                assert result["order_id"] == goal and result["board_version"] == before["version"] + 1
        else:
            result = lab.write(PROJECT, action="integration.retry", id=iid)
            assert result["id"] == iid and result["state"] == "queued"
            assert result["version"] == before["version"] + 1
        # A failed composition closes its grant. Retrying only queues the exact
        # selection. Even replaying approval must not spend the unused two calls.
        waiting, pending_job, closed = current()
        assert pending_job["plan"] == failed["plan"] and pending_job["state"] == "queued"
        assert closed["grants"] == grants["grants"] and closed["grants"][0]["state"] == "failed"
        if home:
            replay = lab.api("secretary", **decision(plan))
            assert replay["replay"] and replay["result"] == result and current() == (waiting, pending_job, closed)
        renewed = issue_grant(lab, goal, max_calls=2, project=PROJECT)
        lab.until(board, lambda b: b["orders"][0]["state"] == "SUBMITTED" and not b["active_runs"], timeout=60)
        after, done, budget = current()
        assert budget["grants"][0]["grant_id"] == renewed and budget["grants"][1] == grants["grants"][0]
        assert done["plan"] == failed["plan"] and done["step"] == 1 and done["state"] == "ready"
        assert after["orders"][0]["result"] == evidence and len(stages) == 5
        assert budget["grants"][0]["remaining"] == 0
        assert db.execute("SELECT count(*) FROM snapshots WHERE purpose='integration'").fetchone() == (1,)
        return [(b["version"], [(o["outcome"], o["state"], o["version"], o["owner"], o["result"])
                                for o in b["orders"]]) for b in (before, waiting, after)]


def registration_and_cancellation(truth, home):
    """O01 / O14 / O12 on an independent queue with two same-titled orders."""
    with tempfile.TemporaryDirectory(prefix="mpa-goals-") as root, contextlib.ExitStack() as stack:
        lab = Lab(Path(root), review_reads=True)
        engine = lab.account(stack, "lead", "8601", "pi")
        engine.workflow = lambda *_: dict(action="wait", note="needs review")
        api = setup(lab, stack, proposed)
        lab.profile("lead")
        make_idle_git_project(lab)
        lab.new_project("alpha")
        for agent in ("8601", "8602"):
            lab.spawn(agent)
            lab.write("alpha", action="join", agent=agent, harness="pi", profile_id="lead", revision=1)
        lab.write("alpha", action="leader", agent="8601")
        ids = dict(r1=None, active_gid=None)
        for key, title in (("r2", "Cancel only me"), ("s1", "Repeated"), ("s2", "Repeated")):
            ids[key] = lab.write("alpha", action="create", outcome=title, scope="README", acceptance="ok")["id"]
        tty = stack.enter_context(Terminal(lab).open("zh", 128, 40)) if home else None

        def compare(label):
            state = comparable(capture(lab), ids)
            if home:
                assert state == truth.pop(label), label
            else:
                truth[label] = state

        def reviewed(prompt, hint, tool, params, expected):
            before = capture(lab)
            api.tool = tool

            def propose():
                send(api, tty, prompt, project="alpha", **params)
                tty.wait(hint, also=("仅批准本版",), timeout=35)
                plan, = turns(lab)["pending"]
                assert plan["kind"] == "plan" and plan["tool"] == tool
                effect = plan["effect"]
                assert effect["action"] == params["action"]
                target = effect["target"]
                assert target["project"] == "alpha" and target["instance"] == before["alpha"]["instance"]
                assert target["version"] == before["alpha"]["version"]
                actual = effect["budget"] if params["action"] == "run" else effect["input"]
                for key, value in expected.items():
                    assert actual[key] == value, (key, actual, expected)
                assert capture(lab) == before
                return plan

            check_rejections(lab, stack, api, tty, propose, before)
            plan = propose()
            receipt = approve(lab, api, tty, plan)
            step, = receipt["completed"]
            result = receipt["result"]
            assert receipt["confirmed"] and receipt["unified_state"] == "completed"
            assert step["instance"] == before["alpha"]["instance"]
            for row in (step, result):
                assert row["project"] == "alpha" and row["action"] == params["action"]
            if params["action"] == "run":
                assert result["goal"] == ids["r1"] and result["state"] == "READY" and not result["claimed"]
                assert result["execution"] == "goal" and result["remaining"] == 1
                assert step["grant_id"] and result["deadline_ms"] == plan["effect"]["budget"]["deadline_ms"]
                wait_for_worker()
            after = capture(lab)
            replay = lab.api("secretary", **decision(plan))
            assert replay["replay"] and replay["completed"] == [step] and replay["result"] == result
            assert saved(lab, plan)["receipt"] == receipt and capture(lab) == after
            print(tool, params["action"], "refusal, stale review, revocation and replay OK", flush=True)
            return step, result

        def wait_for_worker():
            lab.until(lambda: lab.board("alpha"), lambda b: not b["active_runs"] and any(
                o["id"] == ids["r1"] and o["state"] == "WAITING" for o in b["orders"]))

        compare("initial")
        create = dict(action="create", outcome="Check login", scope="form", draft=True,
                      acceptance="list failures\nVerification · 验证  empty user", write_paths=[])
        if home:
            step, result = reviewed(
                "在 alpha 登记登录排查草稿，先别开工", "已登记草稿", "chat_goal",
                dict(action="create", dispatch="register", outcome="Check login", scope="form",
                     acceptance="list failures", verification="empty user"), create)
            assert result["state"] == "DRAFT" and not result["claimed"] and result["execution"] == "unchanged"
            assert step["id"] == result["goal"]
            ids["r1"] = result["goal"]
        else:
            ids["r1"] = lab.write("alpha", **create)["id"]
        assert engine.checked == 0
        compare("registered")

        if home:
            step, _ = reviewed(
                "启动 alpha 那张登录排查，最多一次，五分钟内", "单目标", "chat_goal",
                dict(action="run", goal="Check login", max_calls=1, minutes=5, children="none"),
                dict(action="grant.preview", goal=ids["r1"], max_calls=1, children="none", meetings=False))
            ids["active_gid"] = step["grant_id"]
        else:
            ids["active_gid"] = issue_grant(lab, ids["r1"], max_calls=1, children="none")
            wait_for_worker()
        grant, = capture(lab)["grants"]
        assert engine.checked == 1 and grant["grant_id"] == ids["active_gid"]
        assert grant["goal"] == ids["r1"] and grant["remaining"] == 0 and len(grant["claims"]) == 1
        compare("ran once")

        single = dict(action="cancel", id=ids["r2"])
        if home:
            _, result = reviewed(
                "帮我把 alpha 的 Cancel only me 那单撤了", "取消工单", "chat_order",
                dict(action="cancel", order=ids["r2"]), single)
            assert result["order_id"] == ids["r2"] and result["before_state"] == "READY"
            assert result["state"] == "CANCELLED" and result["board_version"] == lab.board("alpha")["version"]
        else:
            assert lab.write("alpha", **single)["id"] == ids["r2"]
        compare("cancelled one")

        batch = dict(action="cancel.batch", orders=[dict(id=ids[k], version=1) for k in ("s1", "s2")])
        if home:
            _, result = reviewed(
                "把 alpha 还排队没开的全撤掉", "清空排队工单", "chat_order",
                dict(action="clear_queue"), batch)
            assert not result["failed_count"] and not result["next_batch_required"]
            assert result["board_version"] == lab.board("alpha")["version"]
        else:
            result = lab.write("alpha", **batch)
        assert result["cancelled_count"] == 2
        assert [o["id"] for o in result["cancelled"]] == [ids["s1"], ids["s2"]]
        assert all(o["before_state"] == "READY" and o["state"] == "CANCELLED" for o in result["cancelled"])
        compare("cleared two")
        assert engine.checked == 1


def scripted_order(obs, messages, names):
    """A scripted Pi proposal, kept separate from the manual user-0 input."""
    assert any(n.endswith("chat_order") for n in names)
    mode = obs["mode"]
    cont = model_input(messages).get("continuation") or {}
    replies = parse_tool_msgs(messages)
    if mode == "publish_dup":
        if replies:
            obs["dup_publish_reason"] = replies[-1].get("reason")
            return "C5-PUBLISH-DUP-REJECTED"
        return "chat_order", dict(action="publish", project="alpha", order=obs["s1"])
    if mode == "lookup_and_stop_grant":
        if not cont and not replies:
            return "chat_lookup", dict(project="alpha", view="grants")
        if cont.get("topic") == "grants" and not replies:
            obs["grants_seen"] = cont
            return "chat_order", dict(action="grant_stop", project="alpha", grant_id=obs["active_gid"])
    if cont or replies:
        # Never report the fixture's success token for a rejected tool call.
        if cont.get("state") != "done" or not cont.get("result"):
            return "UNEXPECTED-TOOL-RESULT"
        if mode in ("create_sub1", "create_sub2"):
            obs["s1" if mode == "create_sub1" else "s2"] = cont["result"]["order_id"]
        return obs["done_token"]

    first, second = obs["s1"], obs["s2"]
    if mode == "enable_idle":
        return "chat_order", dict(action="enable", project="idle-proj")
    inputs = {
        "create_sub1": dict(action="create", parent=obs["r1"], owner="8602", outcome="SUB-LIVE-01",
                            scope="README.md", acceptance="unit", write_paths=["README.md"],
                            draft=True, hold=True, approval=True),
        "publish_sub1": dict(action="publish", order=first),
        "release_sub1": dict(action="release", order=first),
        "approve_sub1": dict(action="approve", order=first),
        "move_sub1": dict(action="move", order=first, position=1),
        "revise_sub1": dict(action="revise", order=first, acceptance="unit+e2e"),
        "reassign_sub1": dict(action="reassign", order=first, owner="8603"),
        "answer_sub1": dict(action="answer", order=first, choices=[1]),
        "answer_hq": dict(action="answer_question", question_id="HQ-LIVE-01", answer="同意按阶段冻结合约"),
        "rework_sub1": dict(action="rework", order=first, note="add v2 check"),
        "accept_sub1": dict(action="accept", order=first, note="accepted v2"),
        "create_sub2": dict(action="create", parent=obs["r1"], owner="8602", outcome="SUB-LIVE-02",
                            scope="README.md-part2", acceptance="scope check", write_paths=["README.md"]),
        "retry_sub2": dict(action="retry", order=second),
        "scope_sub2": dict(action="scope_decide", order=second, approve=True, extend_goal=True,
                           note="expand to spec.md"),
        "priority_75": dict(action="priority", priority=75),
        "hold_s2": dict(action="hold", order=second),
        "auto_on": dict(action="automatic", automatic=True),
        "grant_pause": dict(action="grant_pause", order=obs["r1"], max_calls=5, minutes=60, children="none"),
    }
    return "chat_order", dict(project="alpha", **inputs[mode])


def exercise(truth, home):
    with tempfile.TemporaryDirectory(prefix="mpa-c5c6-") as root:
        lab = Lab(Path(root), review_reads=True)
        with contextlib.ExitStack() as stack:
            worker_mode = {"step": "question"}
            obs = {
                "mode": "enable_idle",
                "r1": None,
                "r2": None,
                "s1": None,
                "s2": None,
                "dup_publish_reason": None,
                "grants_seen": None,
                "active_gid": None,
            }

            def script(_api, messages, names):
                return scripted_order(obs, messages, names)

            lead_api = lab.account(stack, "lead_h", "8601", "pi")
            dev8602 = lab.account(stack, "dev8602_h", "8602", "pi")
            dev8603 = lab.account(stack, "dev8603_h", "8603", "pi")

            lead_api.workflow = lambda *_: dict(
                action="wait", note="awaiting child subtasks"
            )

            def dev_workflow(_api, _req, _me):
                step = worker_mode["step"]
                if step == "question":
                    return dict(
                        action="wait",
                        note="Which serialization format?",
                        options=["JSON", "TOML"],
                        multiple=False,
                    )
                if step == "submit_v1":
                    return dict(action="submit", evidence="home-v1")
                if step == "submit_v2":
                    return dict(action="submit", evidence="home-v2")
                if step == "fail":
                    return "NOT-VALID-JSON-CRASH"
                if step == "scope":
                    return dict(
                        action="scope.request",
                        reason="need spec.md",
                        write_paths=["spec.md"],
                    )
                return dict(action="wait", note="idle")

            dev8602.workflow = dev8603.workflow = dev_workflow
            api = setup(lab, stack, script)
            for k in ("lead_h", "dev8602_h", "dev8603_h"):
                lab.profile(k)

            make_idle_git_project(lab, "idle-proj")
            for aid in ("8601", "8602", "8603"):
                lab.spawn(aid)
            lab.new_project("alpha", {"spec.md": "spec\n"})
            lab.write(
                "alpha",
                action="join",
                agent="8601",
                harness="pi",
                profile_id="lead_h",
                revision=1,
            )
            lab.write(
                "alpha",
                action="join",
                agent="8602",
                harness="pi",
                profile_id="dev8602_h",
                revision=1,
            )
            lab.write(
                "alpha",
                action="join",
                agent="8603",
                harness="pi",
                profile_id="dev8603_h",
                revision=1,
            )
            lab.write("alpha", action="leader", agent="8601")

            obs["r1"] = lab.write(
                "alpha",
                action="create",
                outcome="ROOT-LIVE-01",
                scope="README.md",
                acceptance="verified",
                write_paths=["README.md"],
            )["id"]
            obs["r2"] = lab.write(
                "alpha",
                action="create",
                outcome="ROOT-HOLD-02",
                scope="README.md",
                acceptance="ok",
                hold=True,
            )["id"]

            # Seed one pending project question `HQ-LIVE-01` for O09 `answer_question`.
            with sqlite3.connect(lab.root / "state/mailbox.sqlite3") as conn:
                conn.execute(
                    "INSERT INTO human_questions(id,project_name,asked_by,kind,prompt,created_ms) "
                    "VALUES('HQ-LIVE-01','alpha','8602','decision','是否同意按阶段冻结合约？',1000)"
                )
                conn.commit()

            terminal = Terminal(lab).open("zh", 116, 36) if home else contextlib.nullcontext()
            with terminal as tty:
                def approve_plan(mode, prompt, title_hint, done_token, *, project="alpha", **args):
                    obs["mode"], obs["done_token"] = mode, done_token
                    before = capture(lab)

                    def propose():
                        say(tty, prompt)
                        if mode == "lookup_and_stop_grant":
                            tty.wait("读取许可", also=("alpha",), timeout=25)
                            tty.keys("1", "Enter")
                        tty.wait(title_hint, also=("仅批准本版",), timeout=30)
                        assert capture(lab) == before
                        return pending(lab, project, args, before[project])

                    if tty:
                        check_rejections(lab, stack, api, tty, propose, before)
                        plan = propose()
                    if mode == "move_sub1":
                        # A concurrent user reorders another goal on both paths.
                        lab.write("alpha", action="move", id=obs["r2"], position=1)
                        before = capture(lab)
                        if tty:
                            old = plan
                            tty.keys("1", "Enter")
                            tty.wait("前提已变", also=("仅批准本版",), timeout=30)
                            plan = pending(lab, project, args, before[project])
                            assert plan["id"] != old["id"] and plan["review_id"] != old["review_id"]
                            assert saved(lab, old)["state"] == "replaced" and capture(lab) == before

                    if tty:
                        tty.keys("1", "Enter")
                        tty.wait(done_token, absent=("正在回复",), timeout=30)
                        after = capture(lab)
                        oid = check_receipt(lab, plan, project, args, before[project], after)
                    else:
                        oid = control(lab, project, args, before[project])
                        after = capture(lab)
                    if args["action"] == "create":
                        key = "s1" if mode == "create_sub1" else "s2"
                        if tty:
                            assert obs[key] == oid
                        obs[key] = oid
                    for label, snapshot in (("before", before), ("after", after)):
                        state = comparable(snapshot, obs)
                        if tty:
                            expected = truth.pop((mode, label))
                            for k, value in state.items():
                                assert value == expected[k], (mode, label, k, value, expected[k])
                        else:
                            truth[mode, label] = state
                    if tty:
                        print(mode, "parity, refusal, stale review, revocation and replay OK", flush=True)


                # 1. O16 enable idle-proj
                approve_plan(
                    "enable_idle",
                    "启用 idle-proj 的工作队列",
                    "启用工程工作队列",
                    "C6-ENABLE-DONE",
                    project="idle-proj", action="enable",
                )
                assert lab.board("idle-proj")["enabled"] is True

                # 2. O01 create child subtask SUB-LIVE-01 (draft + hold + approval)
                approve_plan(
                    "create_sub1",
                    "在 alpha 的 ROOT-LIVE-01 下给 8602 创建草稿子单 SUB-LIVE-01",
                    "新建子单",
                    "C5-CREATE-SUB1-DONE",
                    action="create", parent=obs["r1"], owner="8602", outcome="SUB-LIVE-01",
                    scope="README.md", acceptance="unit", write_paths=["README.md"],
                    draft=True, hold=True, approval=True,
                )
                assert obs["s1"], obs

                # 3. O02 publish + duplicate publish rejection
                approve_plan(
                    "publish_sub1",
                    "把 SUB-LIVE-01 草稿发布进队列",
                    "发布草稿入列",
                    "C5-PUBLISH-DONE",
                    action="publish", id=obs["s1"],
                )
                if tty:
                    unchanged = capture(lab)
                    obs["mode"] = "publish_dup"
                    say(tty, "再次发布 SUB-LIVE-01")
                    tty.wait("C5-PUBLISH-DUP-REJECTED", absent=("正在回复",), timeout=25)
                    assert obs["dup_publish_reason"] == "order_not_draft", obs
                    assert capture(lab) == unchanged

                # 4. O07 release (keeps approval=True & automatic=False) + O10 approve
                approve_plan(
                    "release_sub1",
                    "解除 SUB-LIVE-01 的暂挂",
                    "解除工单暂挂",
                    "C5-RELEASE-DONE",
                    action="release", id=obs["s1"],
                )
                b_after_rel = lab.board("alpha")
                s1_rel = next(o for o in b_after_rel["orders"] if o["id"] == obs["s1"])
                assert s1_rel["hold"] is False and s1_rel["approval"] is True
                assert b_after_rel["automatic"] is False

                approve_plan(
                    "approve_sub1",
                    "放行 SUB-LIVE-01",
                    "放行待放行工单",
                    "C5-APPROVE-DONE",
                    action="approve", id=obs["s1"],
                )
                s1_appr = next(
                    o for o in lab.board("alpha")["orders"] if o["id"] == obs["s1"]
                )
                assert s1_appr["approval"] is False and s1_appr["hold"] is False

                # 5. O05 move with concurrent queue-order drift before approval -> replaced -> approve replacement!
                approve_plan(
                    "move_sub1",
                    "把 SUB-LIVE-01 调到队列第 1 位",
                    "调整队列顺序",
                    "C5-MOVE-DONE",
                    action="move", id=obs["s1"], position=1,
                )
                assert lab.board("alpha")["orders"][0]["id"] == obs["s1"]
                lab.write("alpha", action="move", id=obs["r2"], position=3)

                # 6. O18 revise + reassign (first refuse reassign -> owner stays 8602, then approve -> 8603)
                approve_plan(
                    "revise_sub1",
                    "修改 SUB-LIVE-01 的验收条件为 unit+e2e",
                    "修改工单内容",
                    "C5-REVISE-DONE",
                    action="revise", id=obs["s1"], outcome="SUB-LIVE-01", acceptance="unit+e2e",
                )
                approve_plan(
                    "reassign_sub1",
                    "确认把 SUB-LIVE-01 改派给 8603",
                    "改派子单负责人",
                    "C5-REASSIGN-DONE",
                    action="reassign", id=obs["s1"], owner="8603",
                )
                assert (
                    next(
                        o
                        for o in lab.board("alpha")["orders"]
                        if o["id"] == obs["s1"]
                    )["owner"]
                    == "8603"
                )

                # 7. O08 answer waiting order + O09 answer_question
                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "question"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s1"] and o["state"] == "WAITING"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "answer_sub1",
                    "答复 SUB-LIVE-01 选择第一项 JSON",
                    "答复等待工单",
                    "C5-ANSWER-DONE",
                    action="answer", id=obs["s1"], choices=[1],
                    question_id=next(o["question_id"] for o in lab.board("alpha")["orders"] if o["id"] == obs["s1"]),
                )
                approve_plan(
                    "answer_hq",
                    "正式答复项目问题 HQ-LIVE-01",
                    "正式答复项目问题",
                    "C5-HQ-DONE",
                    action="answer_question", question_id="HQ-LIVE-01", answer_text="同意按阶段冻结合约",
                )
                q_rows = lab.request("projects/alpha/questions")["questions"]
                assert any(
                    q["id"] == "HQ-LIVE-01" and q["status"] == "answered"
                    for q in q_rows
                ), q_rows

                # 8. O04 rework + O03 accept
                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "submit_v1"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s1"] and o["state"] == "SUBMITTED"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "rework_sub1",
                    "退回 SUB-LIVE-01 补充 v2 校验",
                    "退回工单返工",
                    "C5-REWORK-DONE",
                    action="rework", id=obs["s1"], note="add v2 check",
                )

                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "submit_v2"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s1"] and o["state"] == "SUBMITTED"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "accept_sub1",
                    "验收通过 SUB-LIVE-01",
                    "验收工单成果",
                    "C5-ACCEPT-DONE",
                    action="accept", id=obs["s1"], note="accepted v2",
                )

                # 9. SUB-LIVE-02: O11 retry FAILED + O19 scope_decide
                approve_plan(
                    "create_sub2",
                    "在 ROOT-LIVE-01 下给 8602 创建子单 SUB-LIVE-02",
                    "新建子单",
                    "C5-CREATE-SUB2-DONE",
                    action="create", parent=obs["r1"], owner="8602", outcome="SUB-LIVE-02",
                    scope="README.md-part2", acceptance="scope check", write_paths=["README.md"],
                )
                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "fail"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s2"] and o["state"] == "FAILED"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "retry_sub2",
                    "重试失败的 SUB-LIVE-02",
                    "重试失败工单",
                    "C5-RETRY-DONE",
                    action="retry", id=obs["s2"],
                )

                park_root_waiting(lab, obs["r1"])
                worker_mode["step"] = "scope"
                issue_grant(lab, obs["r1"], max_calls=1, children="scope")
                lab.until(
                    lambda: {"b": lab.board("alpha")},
                    lambda w: any(
                        o["id"] == obs["s2"]
                        and o["state"] == "WAITING"
                        and (o.get("scope_request") or {}).get("status") == "pending"
                        for o in w["b"]["orders"]
                    )
                    and not w["b"]["active_runs"],
                )
                stop_open_grant(lab)
                approve_plan(
                    "scope_sub2",
                    "批准 SUB-LIVE-02 扩展写入路径到 spec.md",
                    "裁决子单写入范围申请",
                    "C6-SCOPE-DONE",
                    action="scope.decide", id=obs["s2"], approve=True, extend_goal=True, note="expand to spec.md",
                    scope_id=next(o["scope_request"]["scope_id"] for o in lab.board("alpha")["orders"]
                                  if o["id"] == obs["s2"]),
                )

                # 10. O17 priority + hold s2 + automatic + O15 grant_pause + chat_lookup(view="grants") + grant_stop
                approve_plan(
                    "priority_75",
                    "把 alpha 调度优先级设为 75",
                    "修改项目调度优先级",
                    "C6-PRIORITY-DONE",
                    action="priority", priority=75,
                )
                approve_plan(
                    "hold_s2",
                    "暂挂 SUB-LIVE-02",
                    "暂挂就绪工单",
                    "C5-HOLD-S2-DONE",
                    action="hold", id=obs["s2"],
                )
                approve_plan(
                    "auto_on",
                    "开启 alpha 自动执行",
                    "切换项目自动执行",
                    "C6-AUTO-ON-DONE",
                    action="automatic", on=True,
                )
                assert lab.board("alpha")["automatic"] is True
                approve_plan(
                    "grant_pause",
                    "暂停 alpha 自动队列调度",
                    "暂停项目自动调度",
                    "C6-GRANT-PAUSE-DONE",
                    action="grant.pause", goal=obs["r1"], max_calls=5, children="none", meetings=False,
                )
                assert lab.board("alpha")["automatic"] is False

                # Issue active grant (while r1 is WAITING and children="none", so 0 runs execute),
                # read via chat_lookup(view="grants"), then stop via grant_stop!
                obs["active_gid"] = issue_grant(
                    lab, obs["r1"], max_calls=4, children="none"
                )
                approve_plan(
                    "lookup_and_stop_grant",
                    "查看 alpha 当前运行授权并停止该单目标授权",
                    "停止单目标执行授权",
                    "C6-GRANT-STOP-DONE",
                    action="grant.stop", grant_id=obs["active_gid"],
                )
                if tty:
                    assert obs["grants_seen"] and obs["grants_seen"]["total"] >= 1
                g_list = lab.work(
                    "alpha",
                    action="grant.list",
                    expected_instance=lab.board("alpha")["instance"],
                )["grants"]
                stopped_row = next(
                    g for g in g_list if g["grant_id"] == obs["active_gid"]
                )
                assert stopped_row["state"] == "revoked", stopped_row


def run():
    if not __debug__:
        raise SystemExit("Enable Python assertions to run the order checks")
    disabled_discovery()
    retry = retry_integration(home=False)
    retried = retry_integration(home=True)
    assert retry == retried
    print("integration_retry parity, original selection, separate grant and one verified build OK", flush=True)
    truth = {}
    registration_and_cancellation(truth, home=False)
    registration_and_cancellation(truth, home=True)
    assert not truth
    exercise(truth, home=False)
    assert len(truth) == 40
    exercise(truth, home=True)
    assert not truth
    print("PASS: V12 order and scheduling parity at 25 decisions", flush=True)


if __name__ == "__main__":
    run()
