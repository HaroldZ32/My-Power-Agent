"""F1. Two real Pi projects and a scoped manager on loopback model accounts."""
from contextlib import ExitStack, contextmanager
import json
from pathlib import Path
import tempfile
import threading
import time

from roadmap_lab import Lab
from terminal_lab import Terminal

BUSY, LEAD, MGR = "8521", "8522", "8523"


def appoint(lab, epoch, *, level=1, watch=False, contact=False):
    return lab.api("director", action="appoint", agent=MGR, projects=["a", "b"], epoch=epoch,
                   level=level, watch=watch, contact=contact, expires_ms=4102444800000)


def view(lab):
    return lab.api("director", action="coordination.list")


def conflict(lab):
    row, = view(lab)["conflicts"]
    assert row["agent"] == BUSY
    return row


def task(lab, project, label, **extra):
    return lab.write(project, action="create", scope="report", outcome=label, acceptance="checked", **extra)


@contextmanager
def competing(lab, advice):
    """Hold a real run so that the decision is tested against live demand."""
    leading, resume_lead = threading.Event(), threading.Event()
    working, resume_worker = threading.Event(), threading.Event()

    def respond(api, request, identity):
        prompt = json.dumps(request["messages"])
        if api is lab.apis["adviser"]:
            assert "resource_conflict" in prompt and "advance_other_ready_owner" in prompt
            for private in ["Confidential", "do not forward", "source_ref", "private-member"]:
                assert private not in prompt, private
            return advice(api, request, identity)
        if api is lab.apis["lead"]:
            if api.checked == 1:
                leading.set()
                assert resume_lead.wait(65)
                return dict(action="wait", note="do not forward", actions=[
                    dict(action="create", owner=BUSY, outcome="Check B", scope="report", acceptance="checked")])
            return dict(action="submit", evidence="B can progress independently")
        assert api is lab.apis["member"]
        if api.checked == 1:
            assert "Confidential A" in prompt
            working.set()
            assert resume_worker.wait(120)
            return dict(action="submit", evidence="Finished A")
        return dict(action="wait", note="Need a leader decision")

    lab.env.update(TERM="xterm-256color")
    with ExitStack() as stack:
        for key, agent in [("adviser", MGR), ("lead", LEAD), ("member", BUSY)]:
            lab.account(stack, key, agent, "pi").workflow = respond
        with lab.serve():
            try:
                for agent in [MGR, LEAD, BUSY]:
                    lab.spawn(agent)
                for key in lab.apis:
                    lab.profile(key)
                lab.service("manager", "adviser")
                for project, leader in [("a", BUSY), ("b", LEAD)]:
                    lab.new_project(project)
                    lab.write(project, action="join", agent=BUSY, harness="pi", profile_id="member", revision=1)
                    if project == "b":
                        lab.write(project, action="join", agent=LEAD, harness="pi", profile_id="lead", revision=1)
                    lab.write(project, action="leader", agent=leader)
                task(lab, "b", "Confidential B")
                lab.write("b", action="automatic", on=True)
                assert leading.wait(35)
                lab.write("a", action="priority", priority=8)
                task(lab, "a", "Confidential A")
                lab.write("a", action="automatic", on=True)
                resume_lead.set()
                assert working.wait(35)
                assert lab.board("b")["orders"][1]["owner"] == BUSY
                other = task(lab, "b", "Independent B")
                assert view(lab)["status"] == "user"
                yield lab.apis["adviser"], other["id"], resume_worker
            finally:
                resume_lead.set()
                resume_worker.set()


def recommend_move(api, request, identity):
    """Exercise the authenticated recommendation, then end the Pi turn."""
    calls = [m for m in request["messages"] if m["role"] == "tool"]
    assert calls[0]["content"] == identity
    if len(calls) == 1:
        name, = [t["function"]["name"] for t in request["tools"]
                 if t["function"]["name"].split("__")[-1] == "manager_submit"]
        return dict(tool=name, args=dict(choice="move"))
    assert len(calls) == 2
    receipt = json.loads(calls[-1]["content"])
    assert receipt["ok"] and receipt["status"] == "recommended" and receipt["choice"] == "move"
    api.recommendations = getattr(api, "recommendations", 0) + 1
    return dict(status="done")


def exercise(lab):
    with competing(lab, recommend_move) as (manager, alternate, resume):
        appoint(lab, 0, contact=True)
        initial = view(lab)
        row = conflict(lab)
        assert row["options"]["move"]["candidate"]["order"] == alternate
        assert initial["projects"][1]["counts"]["normal_wait"] == 1
        assert not manager.calls
        with Terminal(lab).open("zh", 122, 45) as tty:
            tty.desk()
            tty.type("/coordinate")
            tty.keys("Enter")
            tty.wait("跨项目争用", also=["等待", "调序", "补员", "正常等待", alternate,
                                    "排期依据看板和领取记录"],
                     absent=["可能消耗额度"])
            tty.keys("Enter")
            tty.wait("协调选项", also=["等待", "调序", "补员", "请总经理核对"])
            assert not manager.calls
            tty.type("请总经理核对")
            tty.keys("Enter")
            tty.wait("等待你确认", also=["排期依据看板和领取记录"], absent=["可能消耗额度"], timeout=25)
        assert manager.recommendations == 1 and manager.checked == 2
        reviewed = conflict(lab)["review"]
        assert reviewed["choice"] == "move" and reviewed["status"] == "pending"
        assert not reviewed.get("contact")
        loads, = [r["assignments"] for r in view(lab)["loads"] if r["agent"] == BUSY]
        assert {r["project"] for r in loads} == {"a", "b"}
        assert all(r["willingness"] == "unknown" and r["runtime"] == "unknown" for r in loads)
        assert lab.api("direct", action="inbox")["pending"] == 0
        appoint(lab, 1, watch=True)
        assert not view(lab)["contact"]
        watched = lab.until(lambda: conflict(lab), lambda r: (r["review"] or {}).get("choice"), timeout=40)
        assert watched["review"]["status"] == "pending" and not watched["review"].get("contact")
        assert lab.api("direct", action="inbox")["pending"] == 0
        assert manager.recommendations == 2 and manager.checked == 4
        task(lab, "b", "Unrelated hold", hold=True)
        time.sleep(1)
        assert conflict(lab)["problem"] == watched["problem"]
        assert manager.recommendations == 2 and manager.checked == 4 and not manager.error
        lab.api("director", action="dismiss", epoch=2)
        lab.write("b", action="automatic", on=False)
        resume.set()
        lab.until(lab.board, lambda b: b["orders"][0]["state"] == "SUBMITTED")
        assert view(lab)["next"] == "user_or_leader"
        print("Real Pi on loopback. Scoped two-project load, private inbox isolation, term change and two reviews.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="coordination-") as folder:
        exercise(Lab(Path(folder)))
