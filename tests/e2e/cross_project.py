"""H2. Shared member, scoped manager, an interruption, a shortage and a meeting."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
import json
from pathlib import Path
import sqlite3
import tempfile

from model_meeting import (DEV, LEAD, MGR, OPS, QA, automatic_reply, change,
                           events, memories, order, question_args)
from roadmap_lab import Lab, Local, nonce


def snapshot(lab):
    b = lab.board("b")
    history = lab.work("b", action="run.history", expected_instance=b["instance"])["items"]
    messages = lab.api("conversation", project="b", action="messages", after=0)["messages"]
    delivery = lab.work("b", action="delivery.list", expected_instance=b["instance"])
    return (b["stopped"], b["seats"], b["preferences"], b["orders"],
            history, messages, memories(lab, "b"), delivery)


def scope(lab, uid):
    def staff(step, code=200, **args):
        request = dict(action="staffing", project="a", step=step, expected_instance=uid, **args)
        return lab.request("secretary", request, code=code)

    def approve(plan):
        reviewed = staff("preview", plan=plan)
        result = staff("apply", plan=plan, review_id=reviewed["review_id"], request_id=nonce())
        assert staff("receipt", request_id=result["request_id"]) == result
        return result

    return staff, approve


def dispatch(lab, uid, orders):
    """Audit exact project-local intent and Run IDs across a lost response."""
    db = lab.root / "state/mailbox.sqlite3"
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
        roots = conn.execute("SELECT order_id,intent,created_ms FROM order_dispatch WHERE uid=? "
                             "ORDER BY order_id", (uid,)).fetchall()
        runs = conn.execute("SELECT order_id,run,ended_ms FROM order_attempts WHERE uid=? "
                            "ORDER BY started_ms,run", (uid,)).fetchall()
    assert {order: intent for order, intent, _ in roots} == orders
    assert len({run for _, run, _ in runs}) == len(runs)
    return roots, runs


def exercise(lab, stack):
    for name, actor in [("leader", LEAD), ("daily", DEV), ("other", DEV), ("test", QA),
                        ("manager", MGR), ("minutes", "pending")]:
        lab.account(stack, name, actor, "pi")
    meeting = {}
    turns = []

    def detail():
        return lab.work(action="meeting.get", **meeting)

    def respond(api, request, identity):
        prompt = json.dumps(request["messages"])
        if api is lab.apis["other"]:
            assert "B-only" in prompt and "A-only" not in prompt
            return dict(action="submit", evidence="B evidence")
        assert "B-only" not in prompt and "B evidence" not in prompt
        if "meeting" in str(identity):
            m = detail()
            active, = m["active"]
            assert active["owner"] == api.owner
            reply = automatic_reply(m, active["stage"], api.owner)
            if reply["action"] == "summary":
                reply["agent"] = DEV
            return reply
        if api is lab.apis["manager"]:
            turns.append("recommend")
            return dict(leader=LEAD, members=[DEV], alternatives=[OPS], reason="Familiar",
                        impact="Other work is scheduled")
        if api is lab.apis["test"]:
            assert "Check the duration" in prompt
            tools = [m["content"] for m in request["messages"] if m.get("role") == "tool"]
            if len(tools) == 1:
                return dict(tool="bash", args=dict(command="python3 -B verify.py"))
            assert "duration 600 seconds" in str(tools[-1])
            turns.append("tested")
            return dict(action="submit", evidence="10 minutes = 600 seconds")
        assert api is lab.apis["leader"] and "A-only" in prompt
        if "shortage" not in turns:
            turns.append("shortage")
            return dict(action="staffing.request", role="tester", count=1,
                        priority="high", reason="Need a second platform")
        assert "10 minutes" in prompt
        if "assigned" not in turns:
            assert "staffing_result" in prompt and "filled" in prompt
            turns.append("assigned")
            task = dict(action="create", owner=QA, scope="Login", outcome="Check the duration",
                        acceptance="Run verify.py and confirm 600 seconds", write_paths=["reports/duration.txt"])
            return dict(action="wait", actions=[task], note="Test with the new team member")
        child, = [o for o in lab.board()["orders"] if o.get("parent") == goal]
        assert child["owner"] == QA and child["result"] == "10 minutes = 600 seconds"
        turns.append("finish")
        approval = dict(action="accept", id=child["id"], note="Verified on second platform")
        return dict(action="submit", actions=[approval], evidence="Confirmed lock duration and staffing")

    for api in lab.apis.values():
        api.workflow = respond
    with lab.serve():
        lab.new_project("a", {"verify.py": "minutes = 10\nprint('duration', minutes * 60, 'seconds')\n"})
        lab.new_project("b")
        for agent in [LEAD, DEV, MGR, QA, OPS]:
            lab.spawn(agent)
        for key in lab.apis:
            lab.profile(key)
        lab.apis["minutes"].owner = lab.api("secretary", action="status")["agent_id"]
        lab.service("secretary", "minutes")
        lab.service("manager", "manager")
        lab.api("director", action="appoint", agent=MGR, projects=["a"], epoch=0, level=1,
                expires_ms=4102444800000)
        lab.write("b", action="join", harness="pi", **change(DEV, "other"))
        lab.write("b", action="leader", agent=DEV)
        lab.write("b", action="create", outcome="B-only", dispatch_intent="execute", acceptance="Report", scope="Research")
        lab.write("b", action="create", outcome="B-only next", scope="Later", acceptance="Review",
                  dispatch_intent="hold", hold=True)
        lab.until(lambda: lab.board("b"), lambda b: b["orders"][0]["state"] == "SUBMITTED")
        baseline = snapshot(lab)
        assert not baseline[0] and len(baseline[4]) == len(baseline[6]) == 1
        uid = lab.board()["instance"]
        staff, approve = scope(lab, uid)
        advice = dict(kind="advice", count=1, harness="pi", goal="A-only")
        suggested = approve(advice)
        assert suggested["status"] == "done" and not lab.board()["seats"], suggested["status"]
        assert approve(dict(kind="team", advice_id=suggested["request_id"]))["ready"]
        lab.batch([change(LEAD, "leader"), change(DEV, "daily")])
        assert snapshot(lab) == baseline
        held = lab.write(action="create", outcome="Out of scope", scope="Later", acceptance="Review",
                         dispatch_intent="hold", hold=True)["id"]
        # A legacy client cannot execute a held root by creating a privileged grant.
        for action in ("grant.preview", "grant.apply"):
            failure = lab.request("projects/a/work", dict(action=action, expected_instance=uid, goal=held,
                                  request_id=nonce(), max_calls=32, children="scope", meetings=True), code=400)
            assert failure["error"] == "goal_execution_grants_retired_upgrade_client"
        goal = lab.write(action="create", outcome="A-only", scope="Login", acceptance="Duration",
                         dispatch_intent="execute", write_paths=["reports/duration.txt"])["id"]
        intents = {goal: "execute", held: "hold"}
        b = lab.until(lab.board, lambda b: b.get("staffing_needs"), timeout=40)
        need, = b["staffing_needs"]
        assert order(b, goal)["staffing_waits"] and not b["stopped"]
        assert snapshot(lab) == baseline
        print("Manager advice, shared member, isolated B evidence, A-only shortage OK", flush=True)

        plan = dict(kind="team", need_id=need["id"], add=[dict(harness="pi", **change(QA, "test"))])
        old = staff("preview", plan=plan)
        rename = lab.api("people", action="preview_rename", id=QA, display_name="Reassigned Tester")
        lab.api("people", request_id=nonce(), **rename["apply"])
        failure = staff("apply", 409, plan=plan, review_id=old["review_id"], request_id=nonce())
        assert "stale_staffing_review" in str(failure)
        updated = staff("preview", plan=plan)
        source = lab.root / "state/model-sources" / lab.refs["test"]["source_id"] / "1"
        offline = source.with_name("offline")
        source.rename(offline)
        failure = staff("apply", 409, plan=plan, review_id=updated["review_id"], request_id=nonce())
        assert QA not in lab.board()["seats"] and not lab.apis["test"].calls
        offline.rename(source)
        assert snapshot(lab) == baseline
        spec = dict(goal=goal, topic="Login after five failures", impact="Unlock time test",
                    kind="reserved", question="How long is the lock?", options=["10 minutes", "30 minutes"])
        preview = lab.work(action="meeting.preview", expected_instance=uid, **spec)
        m = lab.write(action="meeting.open", preview=preview["preview"], **spec)
        meeting.update(expected_instance=uid, meeting_id=m["meeting_id"])
        waiting = lab.until(detail, lambda v: v["phase"] == "WAITING_USER", timeout=55)
        assert waiting["ready"] == waiting["opinions"] and waiting["ready"] >= 2
        both = order(lab.board(), goal)
        assert both["staffing_waits"] and both["meeting_waits"]
        print("Stale person, lost source, simultaneous staffing and decision holds OK", flush=True)
        accepted = staff("preview", plan=plan)
        req = dict(action="staffing", project="a", step="apply", expected_instance=uid,
                   plan=plan, review_id=accepted["review_id"], request_id=nonce())
        connection = Local(str(lab.root / "state/admin.sock"))
        connection.request("POST", "/api/v1/secretary", json.dumps(req),
                           {"Content-Type": "application/json"})
        response = connection.getresponse()
        assert response.status == 200
        # Lose the connection before reading the receipt. Recover from the journal after restart.
        response.close()
        connection.close()
        original, sent = dispatch(lab, uid, intents)
        assert sent and all(root == goal and end for root, _, end in sent)
        tokens = [lab.pair(label, "meeting_decide") for label in ("phone", "laptop")]
    with lab.serve():
        replay = lab.request("secretary", req)
        assert replay["added"] == [QA] and replay == staff("receipt", request_id=req["request_id"])
        assert detail()["question"] == waiting["question"]
        assert dispatch(lab, uid, intents) == (original, sent)
        pending = order(lab.board(), goal)
        assert not pending.get("staffing_waits") and pending["meeting_waits"] and not pending.get("run")
        assert snapshot(lab) == baseline
        decision = dict(action="meeting.decide", choice="A", **question_args(waiting))

        def decide(token):
            return lab.request("conversation", dict(decision, request_id=nonce()), token=token)

        with ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(decide, tokens))
        assert results[0] == results[1]
        conflict = lab.request("conversation", dict(decision, choice="B"), token=tokens[1], code=409)
        assert "meeting_decision_conflict" in str(conflict)
        closed = lab.until(detail, lambda v: v["phase"] == "CLOSED", timeout=40)
        receipt = closed["return_receipt"]
        assert receipt["selection"] == "10 minutes" and receipt["decided_by"] == "0"
        assert sum(r["kind"] == "decision" for r in events(lab, closed)) == 1
        assert dispatch(lab, uid, intents)[0] == original
        print("Lost reply, restart, one decision, exact dispatch preserved OK", flush=True)
        b = lab.until(lab.board, lambda v: order(v, goal)["state"] == "SUBMITTED", timeout=35)
        assert order(b, held)["state"] == "LOCKED" and order(b, held)["hold"] and not b["stopped"]
        assert turns == ["recommend", "shortage", "assigned", "tested", "finish"]
        assert lab.apis["test"].checked == 2
        child, = [o for o in b["orders"] if o.get("parent") == goal]
        final, runs = dispatch(lab, uid, intents)
        assert original == final and runs[:len(sent)] == sent
        assert [oid for oid, _, _ in runs[len(sent):]] == [goal, child["id"], goal]
        assert all(ended for _, _, ended in runs)
        lab.write(action="accept", id=goal, note="Duration verified")
        assert order(lab.board(), goal)["state"] == "ACCEPTED"
        assert snapshot(lab) == baseline and lab.apis["other"].checked == 1
        calls = lab.apis["manager"].calls
        lab.api("director", action="dismiss", epoch=1)
        assert not staff("list")["manager"]["available"]
        rejected = staff("preview", 409, plan=advice)
        assert "manager_unavailable" in str(rejected)
        fallback = staff("recommend", plan=dict(kind="recommend", members=1))
        assert fallback["people"] and lab.apis["manager"].calls == calls
        assert snapshot(lab) == baseline
        print("Accepted only A, manager term ended, local suggestions and B OK")


if __name__ == "__main__":
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="cross-"))
        exercise(Lab(Path(home)), stack)
