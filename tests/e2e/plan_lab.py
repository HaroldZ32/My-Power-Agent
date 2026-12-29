"""Drive reviewed actions through the real console. Model choices are scripted."""
from contextlib import closing
import sqlite3

from personal_tools import model_input, say, turns


def proposed(api, messages, names):
    data = model_input(messages)
    if "order_report" in data:
        assert all(key not in data for key in ("history", "continuation", "user"))
        assert not any("chat_" in name for name in names)
        return "REPORT-" + data["order_report"]["kind"]
    assert api.tool in str(names)
    tool = [m for m in messages if m["role"] == "tool"]
    if tool:
        api.last_error = str(tool[-1]["content"])[:500]
        return "TOOL-RESULT " + api.last_error
    cont = model_input(messages).get("continuation") or {}
    if cont.get("state") == "done" and cont.get("result") is not None:
        return "REPORTED-" + str(api.number)
    if cont.get("state") == "answered" and hasattr(api, "clarified"):
        return api.tool, api.clarified
    return api.tool, api.params


def send(api, tty, utterance, **params):
    api.number = getattr(api, "number", 0) + 1
    api.params = params
    say(tty, utterance)


def dispatch_settled(turn, pending):
    if not turn or turn["status"] != "waiting":
        return bool(turn) and turn["status"] in ("done", "interrupted")
    # A direct dispatch briefly leaves its turn waiting on the executor.
    # Only that exact in-flight request may postpone the approval assertion.
    if len(pending) != 1:
        return True
    request, = pending
    decision = (request.get("decision") or {}).get("decision")
    consulting = (decision == "manager_advice"
                  and (request.get("effect") or {}).get("action") == "consult_manager")
    return not (request["kind"] == "plan" and request["state"] == "executing"
                and request["turn"] == turn["request_id"] and request["id"] == turn["waiting"]
                and (consulting or decision in ("dispatch", "manager_execute")))


def wait_for_dispatch(lab, matches, timeout):
    def snapshot():
        page = turns(lab)
        turn = next((t for t in reversed(page["items"]) if matches(t)), None)
        return turn, page["pending"]

    return lab.until(snapshot, lambda pair: dispatch_settled(*pair), timeout=timeout)


def dispatched(lab, prompt, tool="chat_goal", action="create"):
    """Require an actual delegated write, with no user decision or fake approval."""
    turn, requests = wait_for_dispatch(lab, lambda t: t.get("text") == prompt, timeout=55)
    assert not requests and turn["status"] == "done", (
        turn["status"], turn.get("reason"), [p["kind"] for p in requests])
    path = lab.root / "state/mailbox.sqlite3"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as conn:
        (request, decision), = conn.execute("""SELECT id,decision->>'decision' FROM chat_requests
            WHERE turn=? AND state='done' AND body->>'tool'=? AND body->>'$.effect.action'=?""",
            (turn["request_id"], tool, action))
    assert decision in ("dispatch", "manager_execute"), decision
    plan = lab.api("secretary", action="personal.request", id=request)
    assert plan["effect"]["action"] == action and plan["state"] == "done"
    assert plan["receipt"]["confirmed"] and plan["receipt"]["result"]["action"] == action
    return plan


def pending(lab, tty):
    tty.wait("方案核对", also=("批准本版", "修改方案", "拒绝", "结果将告知秘书"), timeout=30)
    request, = turns(lab)["pending"]
    assert request["kind"] == "plan"
    assert {"paid_runs", "cost_bound"}.isdisjoint(request["envelope"])
    return request


def approve(lab, api, tty, req):
    tty.keys("1", "Enter")
    tty.wait("平台回执", timeout=20)
    tty.wait("REPORTED-" + str(api.number), absent=("正在回复",), timeout=30)
    result = lab.api("secretary", action="personal.request", id=req["id"])
    assert result["state"] == "done" and result["review_id"] == req["review_id"]
    assert result["receipt"]["revision"] == req["revision"]
    return result["receipt"]
