"""V08. A ready work queue and private replies share the last physical slot."""
import argparse
from contextlib import ExitStack
import json
from autonomy_lab import Gate
from direct_tool_profiles import reply
from order_dispatch import LEAD, OTHER, dbrows, issue, project, sandbox, session
from roadmap_lab import nonce


def exercise():
    with ExitStack() as stack:
        lab = sandbox(stack)
        lab.env["MPA_WORK_CONCURRENCY"] = "1"
        barrier = Gate()
        events = []

        def work(api, request, turns):
            assert api.owner == LEAD
            assert "private-question" not in str(request["messages"])
            if not events:
                barrier.hold()
            events.append("work")
            return dict(action="submit", evidence="independent work completed")

        def mail(api, request, tools):
            result = reply(api, request, tools)
            events.append("reply")
            return result

        session(lab, stack, "worker", LEAD, work)
        lab.account(stack, "reader", OTHER, "pi").workflow = mail
        stack.enter_context(lab.serve())
        for key, agent in (("worker", LEAD), ("reader", OTHER)):
            lab.profile(key)
            lab.spawn(agent)
        project(lab, "a", [LEAD])
        project(lab, "b", [OTHER])
        lab.write("a", action="priority", priority=100)
        contact = lab.api("contacts", id=OTHER)
        address = contact["contacts"][0]["address"]
        params = {"to": address, "from": contact["me"]["address"], "project": "b"}
        grant = lab.api("direct", action="policy.preview", **params)
        lab.api("direct", action="policy.set", version=grant["version"], scope=grant["scope"],
                request_id=nonce(), **params)
        try:
            issue(lab, "a", "first")
            assert barrier.entered.wait(25)
            for idx in range(3):
                issue(lab, "a", f"ready-{idx}")
                lab.api("direct", action="send", to=[address], text=f"private-question-{idx}", request_id=nonce())
            assert not events
            assert sum(o["state"] == "READY" for o in lab.board("a")["orders"]) == 3
        finally:
            barrier.release.set()
        lab.until(lambda: lab.board("a"), lambda b: all(o["state"] == "SUBMITTED" for o in b["orders"])
                  and lab.api("direct", action="inbox")["pending"] == 3, timeout=95)
        assert all(not api.error for api in lab.apis.values())
        replies = dbrows(lab, "SELECT created_ms FROM direct_turns ORDER BY rowid")
        work_spans = dbrows(lab, "SELECT started_ms,ended_ms FROM work_runs ORDER BY rowid")
        assert len(replies) == 3 and len(work_spans) == 4
        assert events == ["work", "reply"] * 3 + ["work"], events
        assert all(work_spans[i][1] <= t <= work_spans[i+1][0] for i, (t,) in enumerate(replies))
        assert dbrows(lab, "SELECT count(*) FROM chat_requests") == [(0,)]
        assert dbrows(lab, "SELECT count(*) FROM order_dispatch") == [(4,)]
        (reports,), = dbrows(lab, "SELECT count(*) FROM personal_turns WHERE body->>'source'='order_result'")
        print("Single-slot order", events, "work intervals", work_spans, "mail starts", replies)
        print("AUTONOMY " + json.dumps(dict(user_actions=8, model_requests=sum(api.posts for api in lab.apis.values()),
                                            approvals=0, roots=4, runs=len(work_spans), dispatches=4, notifications=reports,
                                            intervals=[[start*1000000, end*1000000] for start, end in work_spans])))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V08"], required=True)
    parser.parse_args()
    exercise()
