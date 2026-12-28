"""Public, isolated manager regressions for V02, V04, V06 and V09."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
from threading import Event

from autonomy_lab import HostTrace
from manager_handoff import MANAGER
from manager_routing import records
from order_dispatch import LEAD, project, sandbox, session
from personal_tools import model_input, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def intake_reuse():
    """Reusing the candidate's number and name must not reuse their approval."""
    with tempfile.TemporaryDirectory(prefix="manager-intake-") as home:
        lab = Lab(Path(home))
        with lab.serve():
            lab.new_project("demo")
            member = "8962"
            candidates = [LEAD, member]
            for agent in candidates:
                lab.spawn(agent)
            lab.api("secretary", action="configure", version=0, policy=dict(
                roots={"demo": str(lab.home / "input-demo")},
                team=[dict(agent=agent, harness="pi") for agent in candidates],
                allow=["create", "team"]))
            request = dict(action="send", request_id=nonce(), text="接管 demo，让团队补登录测试")
            pending = lab.api("secretary", **request)
            assert pending["status"] == "confirm"
            leader, colleague = pending["personnel_changes"]
            assert leader["after"]["role"] == "leader" and leader["id"] == LEAD
            assert colleague["after"]["role"] == "member" and colleague["id"] == member
            before = lab.board("demo")
            lab.invoke("mpa_agent", "--no-auto-launch", "kill", "--id", member, "--confirm-id", member)
            lab.spawn(member)
            current, = [p for p in lab.api("people", action="list")["people"] if p["id"] == member]
            assert current["identity"] != colleague["after"]["identity"]
            decision = dict(action="confirm", version=pending["version"],
                            operation_id=pending["operation_id"], approve=True)
            rejected = lab.request("secretary", decision, code=409)
            assert "secretary_team_member_changed" in str(rejected)
            assert lab.board("demo") == before and not before["orders"] and not before["seats"]
            assert lab.api("secretary", **request) == pending
            print("V06 intake preserved the reviewed candidate and rejected a recycled number", flush=True)
            print("AUTONOMY " + json.dumps(dict(user_actions=3, model_requests=0, dispatches=0,
                  approvals=0, roots=0, runs=0)), flush=True)


def overlap():
    """The first read-only result commits inside the second manager consultation."""
    with ExitStack() as stack:
        lab = sandbox(stack)
        text = "给 a 项目派两项独立任务，分别检查 answer.py 和 check.py，只读调查并各交一份报告。"
        items = []
        release = Event()

        def secretary(api, messages, names):
            data = model_input(messages)
            if data.get("order_report"):
                return "REPORT"
            assert data["user"] == text
            if any(m["role"] == "tool" for m in messages) or len(items) == 2:
                return "RECEIPT"
            if items:
                assert data["continuation"]["state"] == "done"
            topic = ("answer.py", "check.py")[len(items)]
            items.append(topic)
            return "chat_goal", dict(action="create", project="a", item=len(items),
                                     outcome="Inspect " + topic, work_kind="read_only",
                                     scope=topic, acceptance="Report", verification="Read the file",
                                     dispatch="execute")

        def inspect(api, request, tools):
            assert api.owner == LEAD and "mpa_git_sync" not in str(request["tools"])
            active, = [o for o in lab.board()["orders"] if o["state"] == "RUNNING"]
            topic = active["scope"]
            assert topic in ("answer.py", "check.py") and active["outcome"] == "Inspect " + topic
            if len(tools) == 1:
                return "project_candidate", dict(action="file", path=topic)
            assert ("value = 0" if topic == "answer.py" else "peer verified") in str(tools[-1])
            # The first worker cannot submit until the second authenticated
            # consultation has begun, even if the worker wins the initial race.
            assert release.wait(30), "second consultation never reached the manager"
            return dict(action="submit", evidence="Read " + topic)

        def advise(api, request, identity):
            assert text in json.dumps(request["messages"], ensure_ascii=False)
            if len(items) == 2:
                previous = lab.board()
                assert len(previous["orders"]) == 1 and previous["orders"][0]["state"] != "SUBMITTED"
                release.set()
                current = lab.until(lab.board, lambda b: b["orders"][0]["state"] == "SUBMITTED", timeout=25)
                assert current["version"] > previous["version"]
                print("V02 manager in flight", previous["version"], current["version"], flush=True)
            return dict(outcome="Inspect " + items[-1], recipient=LEAD)

        session(lab, stack, "lead", LEAD, inspect)
        manager = lab.account(stack, "director", MANAGER, "pi")
        manager.workflow = advise
        trace = stack.enter_context(HostTrace(manager))
        setup(lab, stack, secretary)
        stack.callback(release.set)
        for key, agent in [("lead", LEAD), ("director", MANAGER)]:
            lab.profile(key)
            lab.spawn(agent)
        lab.service("manager", "director")
        project(lab, "a", [LEAD])
        lab.api("director", action="appoint", epoch=0, agent=MANAGER, level=2, projects=["a"])
        with Terminal(lab).open("zh", 144, 48) as tty:
            tty.say(text)
            page = lab.until(lambda: turns(lab), lambda p: any(
                t.get("text") == text and t["status"] in ("done", "interrupted") for t in p["items"]
            ) or any(r["state"] == "pending" for r in p["pending"]), timeout=65)
            turn, = [t for t in page["items"] if t.get("text") == text]
            assert not page["pending"] and turn["status"] == "done", (turn["status"], turn.get("reason"))
            assert len(items) == trace.accepted == 2 and release.is_set()
            board = lab.until(lab.board, lambda b: len(b["orders"]) == 2 and not b["active_runs"]
                              and all(o["state"] == "SUBMITTED" for o in b["orders"]), timeout=45)
        orders = board["orders"]
        assert [o["result"] for o in orders] == ["Read answer.py", "Read check.py"]
        assert all(o["owner"] == LEAD and not o.get("write_paths") for o in orders)
        slots = records(lab, "SELECT source,slot,order_id FROM order_dispatch WHERE source IS NOT NULL ORDER BY slot")
        assert len(slots) == 2 and slots[0][0] == slots[1][0]
        assert [(s, i) for _, s, i in slots] == list(enumerate(o["id"] for o in orders))
        assert records(lab, "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'") == [(2,)]
        assert records(lab, "SELECT count(*) FROM order_attempts WHERE state='completed'") == [(2,)]
        assert records(lab, """SELECT count(*) FROM chat_requests
                        WHERE state='pending' OR decision->>'decision'='approve'""") == [(0,)]
        print("AUTONOMY " + json.dumps(dict(user_actions=1, model_requests=sum(a.posts for a in lab.apis.values()),
              dispatches=trace.accepted, approvals=0, roots=2, runs=2)), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V02", "V06"], required=True)
    if parser.parse_args().case == "V02":
        overlap()
    else:
        intake_reuse()
