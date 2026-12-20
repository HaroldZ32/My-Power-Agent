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


if __name__ == "__main__":
    for revoke in (False, True):
        with tempfile.TemporaryDirectory(prefix="mpa-ds-") as home:
            exercise(Lab(Path(home)), revoke)
