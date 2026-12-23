"""Real Pi manager and Leader against two isolated loopback accounts."""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
import threading
import time

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

MANAGER, LEADER, WORKER, RESERVE = "7921", "7922", "7923", "7924"


def base(lab, stack):
    lab.env.update(TERM="xterm-256color")
    manager = lab.account(stack, "adviser", MANAGER, "pi")
    leader = lab.account(stack, "lead", LEADER, "pi")
    return manager, leader


def setup(lab):
    lab.new_project("a")
    for agent in [MANAGER, LEADER, WORKER, RESERVE]:
        lab.spawn(agent)
    lab.profile("adviser")
    lab.profile("lead")
    lab.write(action="join", agent=LEADER, harness="pi", profile_id="lead", revision=1)
    lab.write(action="leader", agent=LEADER)
    lab.write(action="join", agent=WORKER, harness="pi")
    lab.service("manager", "adviser")
    lab.api("director", action="appoint", agent=MANAGER, epoch=0, level=1,
            projects=["a"], expires_ms=4102444800000)
    return dict(action="staffing", project="a", expected_instance=lab.board()["instance"])


def exercise(lab, revoke):
    waiting, respond = threading.Event(), threading.Event()

    def worker(server, request, _result):
        prompt = json.dumps(request["messages"])
        assert "Coverage" in prompt
        if server.checked == 1:
            return dict(action="staffing.request", role="tester", count=1,
                        priority="normal", reason="Second platform")
        assert server.checked == 2 and "staffing_result" in prompt and "filled" in prompt
        return dict(action="submit", evidence="Reviewed both platforms")

    def selection(server, request, _result):
        prompt = json.dumps(request["messages"])
        assert "Second platform" in prompt and RESERVE in prompt
        assert "source_ref" not in prompt and "private-lead" not in prompt and "Unrelated" not in prompt
        assert server.checked == 1
        waiting.set()
        assert respond.wait(50)
        return dict(members=[RESERVE])

    with ExitStack() as stack:
        manager, leader = base(lab, stack)
        leader.workflow, manager.workflow = worker, selection
        with lab.serve():
            params = setup(lab)

            def staff(step, **data):
                return lab.api("secretary", step=step, **params, **data)

            def approve(plan):
                preview = staff("preview", plan=plan)
                request = dict(plan=plan, request_id=nonce(), review_id=preview["review_id"])
                done = staff("apply", **request)
                assert done == staff("apply", **request)
                return done

            assert staff("delegations")["active"] is None
            lab.write(action="create", outcome="Unrelated", scope="audit", acceptance="No work yet")
            selected = lab.write(action="create", outcome="Coverage", scope="test", acceptance="Both platforms")
            deadline = int(time.time() * 1000) + 3600000
            permission = approve(dict(kind="delegate", agent=MANAGER, epoch=1, roles=["tester"],
                                      pool=[dict(agent=RESERVE, harness="pi")], max_people=1,
                                      max_calls=1, deadline_ms=deadline))
            assert not manager.calls and not leader.calls
            g = dict(expected_instance=params["expected_instance"], goal=selected["id"], children="scope",
                     meetings=False, deadline_ms=deadline, max_calls=4)
            review = lab.work(action="grant.preview", **g)
            lab.work(action="grant.apply", request_id=nonce(), review_id=review["review_id"], **g)
            try:
                def pending():
                    data = staff("delegations")
                    return dict(done=waiting.is_set(), ledger=data, orders=lab.board()["orders"])

                first = lab.until(pending, lambda d: d["done"] or
                                  d["ledger"]["decisions"] and d["ledger"]["decisions"][0]["state"] == "manual", 50)
                assert first["done"], first["ledger"]["decisions"]
                audit = first["ledger"]
                assert audit["active"]["calls_used"] == 1 and audit["decisions"][0]["state"] == "unknown"
                assert RESERVE not in lab.board()["seats"]
                if revoke:
                    stop = approve(dict(kind="delegate.stop", delegation_id=permission["delegation_id"]))
                    assert stop["state"] == "revoked"
            finally:
                respond.set()
            receipt = lab.until(lambda: staff("delegations"), lambda r: r["decisions"][0]["state"] != "unknown")
            if revoke:
                assert receipt["decisions"][0]["state"] == "manual" and receipt["history"][0]["state"] == "revoked"
                b = lab.board()
                assert RESERVE not in b["seats"] and b["staffing_needs"] and leader.checked == 1
            else:
                assert receipt["decisions"][0]["state"] == "added", receipt["decisions"]
                assert receipt["history"][0]["state"] == "exhausted"
                b = lab.until(lab.board, lambda b: b["orders"][1]["state"] == "SUBMITTED")
                assert RESERVE in b["seats"] and not b["staffing_needs"] and leader.checked == 2
                assert receipt["decisions"][0]["added"] == [RESERVE]
            assert b["orders"][0]["state"] == "READY" and b["leader"] == LEADER and not b["automatic"]
            assert manager.checked == 1 and not manager.error and not leader.error
        with lab.serve():
            assert staff("delegations")["decisions"] == receipt["decisions"]
            assert lab.board()["seats"] == b["seats"]
            assert manager.checked == 1 and not lab.board()["automatic"]
        print("Pi Leader + manager ·", "revoked in flight" if revoke else "automatic fill", "one charge, restart OK")


def terminal(lab):
    with ExitStack() as stack:
        manager, leader = base(lab, stack)
        with lab.serve():
            params = setup(lab)

            def current():
                return lab.api("secretary", step="delegations", **params)["active"]

            with Terminal(lab).open("en", 94, 34) as tty:
                tty.project_view()
                tty.type("/delegate")
                tty.keys("Enter")
                tty.wait("Off · reviewed by you")
                tty.keys("n")
                tty.wait("Select idle workers")
                tty.keys("m")
                tty.wait("Choose a model")
                tty.keys("Enter")
                tty.wait("+ @" + RESERVE)
                tty.keys("3")
                for key, label, count in [("p", "People limit", "1"), ("c", "Manager calls", "2"),
                                          ("t", "Minutes within", "30")]:
                    tty.keys(key)
                    tty.wait(label)
                    tty.type(count)
                    tty.keys("Enter")
                tty.keys("Enter")
                view = tty.wait("Approve staffing delegation")
                assert "Test" in view and "Manager calls 0/2" in view and RESERVE in view, view
                assert not current()
                tty.keys("Y")
                tty.wait("Delegation approved")
                assert current()["roles"] == ["tester"] and current()["max_people"] == 1
                tty.keys("Enter")
                tty.wait("Active · x")
            assert RESERVE not in lab.board()["seats"] and not manager.calls and not leader.calls
        with lab.serve():
            with Terminal(lab).open("zh", 32, 12) as tty:
                tty.project_view()
                tty.type("/delegate")
                tty.keys("Enter")
                tty.wait("已启用")
                tty.keys("x")
                tty.wait("撤销补员委托")
                assert current()
                tty.keys("Escape")
                tty.wait("已启用")
                tty.keys("x")
                tty.wait("撤销补员委托")
                tty.keys("Y")
                tty.wait("已撤销")
                assert not current()
                tty.keys("Enter")
                tty.wait("未启用")
            assert RESERVE not in lab.board()["seats"] and not lab.board()["automatic"]
            assert not manager.calls and not leader.calls
        print("EN + 中文 32x12 · explicit pool, roles, budgets, restart and reviewed revocation OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-delegate-") as home:
        terminal(Lab(Path(home)))
    for revoke in (False, True):
        with tempfile.TemporaryDirectory(prefix="mpa-ds-") as home:
            exercise(Lab(Path(home)), revoke)
