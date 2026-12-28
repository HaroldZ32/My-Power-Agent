"""Drive reviewed actions through the real console. Model choices are scripted."""
from personal_tools import model_input, say, turns


def proposed(api, messages, names):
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
