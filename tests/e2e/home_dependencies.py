"""V02. One Home instruction can order two projects by user acceptance."""
import argparse
from contextlib import ExitStack
import json

from autonomy_lab import HostTrace
from autonomous_journey import reports, talk
from manager_handoff import MANAGER
from order_dispatch import LEAD, OTHER, dbrows, project, sandbox, session
from personal_tools import model_input, setup, turns
from terminal_lab import Terminal

TEXT = "请先给 delta 项目下单，只读检查导出说明，验收后再给 omega 项目下单，只读检查导入说明。"


def exercise():
    with ExitStack() as stack:
        lab = sandbox(stack)
        teams = [("delta", LEAD, "Export"), ("omega", OTHER, "Import")]
        issued = []

        def secretary(api, messages, names):
            data = model_input(messages)
            if "order_report" in data:
                report = data["order_report"]
                assert not any("chat_" in name for name in names)
                assert report["kind"] == "root_submitted" and report["status"] == "current"
                return "Ready " + report["evidence"]
            assert data["user"] == TEXT
            part = len(issued)
            name, _, topic = teams[part]
            if part:
                ready = data.get("continuation", {}).get("dispatch_ready")
                assert ready and ready["state"] == "ACCEPTED" and ready["project"] == name
                assert ready["item"] == 2 and ready["after"] == 1
            issued.append(name)
            return "chat_goal", dict(action="create", project=name, item=part + 1, outcome=topic,
                                     work_kind="read_only", scope="README.md",
                                     acceptance="Report", verification="Read the file")

        def schedule(api, request, identity):
            assert len(issued) == api.checked
            name, leader, topic = teams[api.checked - 1]
            assert name == issued[-1] and name in str(request["messages"])
            return dict(outcome=topic, recipient=leader)

        def inspect(api, request, results):
            if len(results) == 1:
                return "project_candidate", dict(action="file", path="README.md")
            own = next(t for _, leader, t in teams if leader == api.owner)
            assert "SOURCE-" + own in str(results[-1])
            return dict(action="submit", evidence="REPORT-" + own)

        for name, leader, _ in teams:
            session(lab, stack, name, leader, inspect)
        manager = lab.account(stack, "director", MANAGER, "pi")
        manager.workflow = schedule
        director = stack.enter_context(HostTrace(manager))
        desk = setup(lab, stack, secretary)
        lab.profile("director")
        lab.service("manager", "director")
        lab.spawn(MANAGER)
        for name, leader, topic in teams:
            lab.profile(name)
            lab.spawn(leader)
            project(lab, name, [leader], files={"README.md": "SOURCE-" + topic})
        lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["delta", "omega"], level=2)
        with Terminal(lab).open("zh", 136, 42) as tty:
            first = talk(lab, tty, TEXT)
            previous = lab.board("delta")["orders"][0]["id"]
            assert first["starts"] == 1
            assert first["dispatch_wait"][0]["order"] == previous
            assert first["dispatch_wait"][0]["item"] == 2
            initial, = reports(lab, 1)
            assert initial["answer"] == "Ready REPORT-Export", initial["answer"]
            assert initial["order_receipt"]["order_id"] == previous
            assert lab.board("delta")["orders"][0]["state"] == "SUBMITTED"
            assert not lab.board("omega")["orders"] and issued == ["delta"]
            assert director.accepted == 1 and desk.posts == 2
            tty.say("/exit")
            lab.until(lambda: tty.run("list-sessions", check=False), lambda output: not output.strip(), timeout=12)
        # Acceptance while the second project is stopped must not start it.
        lab.write("omega", action="automatic", on=False)
        lab.write("delta", action="accept", id=previous, note="Checked the export.")

        def receipt():
            return lab.api("secretary", action="personal.receipt", request_id=first["request_id"])

        parked = receipt()
        assert parked["dispatch_wait"][0]["accepted"] and parked["status"] == "done"
        assert not lab.board("omega")["orders"] and director.accepted == 1 and desk.posts == 2
        lab.write("omega", action="automatic", on=True)
        final = lab.until(receipt, lambda t: t["starts"] == 2 and t["status"] == "done", timeout=45)
        assert not final.get("dispatch_wait") and not turns(lab)["pending"]
        cards = reports(lab, 2)
        assert len({c["request_id"] for c in cards}) == 2
        assert cards[0]["request_id"] == initial["request_id"]
        assert cards[0]["order_receipt"]["status"] == "accepted"
        assert not cards[0].get("answer")
        assert cards[1]["order_receipt"]["status"] == "current"
        assert cards[1]["order_receipt"]["order_id"] == lab.board("omega")["orders"][0]["id"]
        assert cards[1]["answer"] == "Ready REPORT-Import"
        assert issued == ["delta", "omega"] and director.accepted == 2 and desk.posts == 4
        assert [lab.board(n)["orders"][0]["state"] for n, *_ in teams] == ["ACCEPTED", "SUBMITTED"]
        assert dbrows(lab, "SELECT slot,intent FROM order_dispatch ORDER BY slot") == [(0, "execute"), (1, "execute")]
        assert dbrows(lab, "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'") == [(0,)]
        runs = dbrows(lab, "SELECT project,owner,started_ms,ended_ms FROM work_runs ORDER BY started_ms")
        assert [(p, a) for p, a, *_ in runs] == [(p, a) for p, a, _ in teams]
        assert runs[0][3] <= runs[1][2] and all(s < e for _, _, s, e in runs)
        assert not any(api.error for api in lab.apis.values())
        return dict(user_actions=5, model_requests=sum(api.posts for api in lab.apis.values()),
                    dispatches=director.accepted, approvals=0, roots=len(issued), runs=len(runs),
                    notifications=len(cards), intervals=[[s * 1_000_000, e * 1_000_000] for _, _, s, e in runs])


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V02"], required=True)
    parser.parse_args()
    print("AUTONOMY " + json.dumps(exercise()))
