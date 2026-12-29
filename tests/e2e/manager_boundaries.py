"""Public, isolated manager regressions for V02–V06 and V09."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
from threading import Event

from autonomy_lab import HostTrace
from autonomy_legacy import LegacyLab
from manager_handoff import LEADER, MANAGER, pause_claims
from manager_routing import Dispatch, records
from order_dispatch import LEAD, project, sandbox, session
from personal_tools import model_input, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def review_devices():
    """An unsuccessful remote confirmation must leave the original decision open."""
    with tempfile.TemporaryDirectory(prefix="manager-device-") as home:
        lab = Lab(Path(home))
        with lab.serve():
            lab.new_project("a")
            for who in (LEAD, "8962"):
                lab.spawn(who)
                lab.write(action="join", agent=who, harness="pi")
            lab.write(action="leader", agent=LEAD)
            lab.write(action="automatic", on=False)
            lab.api("secretary", action="access", project="a", instance=lab.board()["instance"],
                    enabled=True, version=0)

            def pair(name, *permissions):
                return lab.api("conversation", action="pair", project="a", label=name,
                               permissions=["read", "confirm", *permissions])["token"]

            reviewer = pair("reviewer")
            first = pair("first", "create")
            second = pair("second", "create")
            for source, other in [(None, reviewer), (first, second)]:
                before = lab.board()
                request = dict(action="send", project="a", text="给 a 下单，修复导出，先给我审核，批准后再办。",
                               request_id=nonce())
                pending = lab.request("conversation", request, token=source)
                assert pending["status"] == "confirm"
                confirm = dict(action="confirm", project="a", operation_id=pending["operation_id"],
                               version=pending["version"], approve=True)
                lab.request("conversation", confirm, token=other, code=403)
                assert records(lab, """SELECT body->>'status',body->>'decision'
                               FROM secretary_requests WHERE op=?""", pending["operation_id"]) == [("confirm", None)]
                assert lab.request("conversation", request, token=source) == pending and lab.board() == before
                receipt = lab.request("conversation", confirm, token=source)
                assert receipt["status"] == "done" and lab.request("conversation", confirm, token=source) == receipt
                lab.request("conversation", confirm, token=other, code=403)
                orders = lab.board()["orders"]
                assert orders[-1]["id"] == receipt["order_id"] and len(orders) == len(before["orders"]) + 1
            print("V03 device denial kept both reviews pending for the original caller", flush=True)
            print("AUTONOMY " + json.dumps(dict(user_actions=6, model_requests=0, dispatches=0,
                  approvals=2, roots=2, runs=0)), flush=True)


def requested_review():
    """A human may reserve approval even for an ordinary assignment."""
    with tempfile.TemporaryDirectory(prefix="manager-review-") as home, ExitStack() as stack:
        lab = LegacyLab(Path(home))
        d = Dispatch(lab, stack)
        d.bind()
        d.appoint()
        before = lab.board()
        for route, instruction in [
            ("manager", "请给 a 工程派个任务修复导出"),
            ("manager_chat", "请给 a 工程派个任务修复导出"),
            ("leader", "请直接交给项目负责人修复 a 工程导出"),
        ]:
            d.send(instruction + "。先给我审核，批准后再办。", direct=route == "manager_chat")
            turn, pending = d.wait()
            assert turn["status"] == "waiting" and lab.board() == before, route
            card, = pending
            assert card["state"] == "pending" and card["effect"]["action"] == "create"
            assert card["effect"]["coordination"]["source"] == route
            d.decide(card, "deny")
            _, pending = d.wait()
            assert not pending and lab.board() == before

        policy = lab.api("secretary", action="access", project="a", enabled=True,
                         instance=before["instance"], version=lab.api("secretary", action="status")["version"])
        text = "给 a 下单，修复导出，先给我审核，批准后再办。"
        calls = d.trace.accepted
        request = dict(action="send", project="a", request_id=nonce(), text=text)
        pending = lab.api("secretary", **request)
        assert pending["status"] == "confirm" and lab.api("secretary", **request) == pending
        assert d.trace.accepted == calls and lab.board() == before
        decision = dict(action="confirm", operation_id=pending["operation_id"],
                        version=pending["version"], approve=True)
        done = lab.api("secretary", **decision)
        assert done["status"] == "done" and lab.api("secretary", **decision) == done
        assert d.trace.accepted == calls + 1 and len(lab.board()["orders"]) == 1

        # The local operator confirms the exact preview by its digest.
        # Replaying that decision must not require another confirmation.
        draft = dict(action="preview", project="a", request_id=nonce(), text=text,
                     expected_instance=before["instance"], expected_policy_version=policy["version"])
        view = lab.api("conversation", **draft)
        assert view["status"] == "review" and d.trace.accepted == calls + 1
        send = dict(draft, action="send", review_id=view["review_id"])
        receipt = lab.api("conversation", **send)
        assert receipt["status"] == "done" and lab.api("conversation", **send)["order_id"] == receipt["order_id"]
        assert [o["id"] for o in lab.board()["orders"]] == [done["order_id"], receipt["order_id"]]
        assert d.trace.accepted == calls + 2
        print("AUTONOMY " + json.dumps(dict(user_actions=10, model_requests=d.trace.posts + d.api.posts,
              dispatches=d.trace.accepted, approvals=2, roots=2, runs=0)), flush=True)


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


def local_constraints():
    """A preservation clause about one API is not a hold on either project."""
    with tempfile.TemporaryDirectory(prefix="manager-local-") as home, ExitStack() as stack:
        lab = LegacyLab(Path(home))
        d = Dispatch(lab, stack)
        projects = ["Harbor-X", "Pine-Y"]
        tasks = ["Add a tag option to render", "Add square millimetre conversion"]
        text = ("麻烦让两个团队各接一件，同时开工。Harbor-X 的 format.py 给 render 增加可选 tag。"
                "Pine-Y 的 sizes.py 请补个换算 square_mm(cm)，已有的 mm(cm) 别动。"
                "两边都要改好代码、补本地测试并跑过，各自做好就报给我。我只需要本地结果，别推送或发布。")
        issued = []

        def propose(api, messages, names):
            data = model_input(messages)
            assert data["user"] == text
            if len(issued) == len(projects) or any(m["role"] == "tool" for m in messages):
                return "RECEIPT"
            i = len(issued)
            issued.append(projects[i])
            d.manager.advice = dict(outcome=tasks[i], recipient=LEADER)
            return "chat_goal", dict(action="create", project=projects[i], item=i + 1,
                                     outcome=tasks[i], dispatch="execute")

        d.api.script = propose
        for name in projects:
            lab.new_project(name)
            lab.write(name, action="join", agent=LEADER, harness="pi", profile_id="desk", revision=1)
            lab.write(name, action="leader", agent=LEADER)
            # Leave these orders queued so the test can inspect both in one
            # frame without competing with worker claims.
            pause_claims(lab, name)
        lab.api("director", action="appoint", epoch=lab.api("director", action="manager")["epoch"],
                agent=MANAGER, projects=projects, level=2)
        with Terminal(lab).open("zh", 144, 48) as tty:
            tty.say(text)
            page = lab.until(lambda: turns(lab), lambda p: any(
                t.get("text") == text and t["status"] in ("done", "interrupted") for t in p["items"]
            ) or any(r["state"] == "pending" for r in p["pending"]), timeout=60)
            turn, = [t for t in page["items"] if t.get("text") == text]
            assert not page["pending"] and turn["status"] == "done", (
                turn["status"], [(r["kind"], r["state"], r.get("tool")) for r in page["pending"]],
                issued, d.trace.accepted)
            states = [c["state"] for c in turn.get("calls", [])]
            assert issued == projects and d.trace.accepted == 2, (issued, d.trace.accepted, states)
            # Dispatch also seeds a held order in an unrelated project.
            slots = records(lab, """SELECT d.slot,d.intent,d.order_id FROM order_dispatch d
                JOIN dispatch_sources s ON s.id=d.source AND s.sealed=1
                WHERE s.request=? ORDER BY d.slot""", turn["request_id"])
            assert records(lab, "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'") == [(0,)]
            roots = []
            for name in projects:
                root, = lab.board(name)["orders"]
                assert not root.get("hold") and root["owner"] == LEADER
                roots.append(root["id"])
                manager, = records(lab, """SELECT body->>'$.effect.context.user' FROM chat_requests
                    WHERE decision->>'decision'='manager_advice' AND body->>'$.effect.target.project'=?""", name)
                leader, = records(lab, """SELECT q.body->>'$.effect.dispatch_item.brief' FROM order_dispatch d
                    JOIN dispatch_actions a USING(uid,source,slot)
                    JOIN chat_requests q ON q.id=a.operation WHERE a.action='root' AND d.order_id=?""", root["id"])
                for brief, in (manager, leader):
                    assert "本地结果" in brief and "别推送或发布" in brief, (name, brief)
                    assert ("mm(cm) 别动" in brief) == (name == projects[1]), (name, brief)
            assert slots == [(i, "execute", key) for i, key in enumerate(roots)], slots
            print("AUTONOMY " + json.dumps(dict(user_actions=1, approvals=0, dispatches=2, roots=2,
                  model_requests=d.api.posts + d.trace.posts, runs=0)))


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
    scenarios = {"V02": overlap, "V03": review_devices, "V04": requested_review,
                 "V05": local_constraints, "V06": intake_reuse}
    parser.add_argument("--case", choices=scenarios, required=True)
    scenarios[parser.parse_args().case]()
