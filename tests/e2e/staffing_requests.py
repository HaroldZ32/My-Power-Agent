"""Exercise an active Leader request in Pi, terminal follow-up and recovery."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile
import threading

from roadmap_lab import Lab
from terminal_lab import Terminal

LEADER, MEMBER, OTHER = "7891", "7892", "7893"


def exercise(lab):
    lab.env["TERM"] = "xterm-256color"
    closing, resume = threading.Event(), threading.Event()

    def workflow(server, request, _result):
        prompt = json.dumps(request["messages"])
        if server.checked == 1:
            assert "staffing.request" in prompt
            return dict(action="staffing.request", role="tester", count=2,
                        priority="high", reason="Cover both platforms")
        if server.checked == 2:
            assert "independent" in prompt
            closing.set()
            assert resume.wait(60), "terminal never reached the closing step"
            return dict(action="submit", evidence="unrelated evidence")
        assert server.checked == 3 and "staffing_result" in prompt and "declined" in prompt
        return dict(action="submit", evidence="Replanned with the available team")

    with ExitStack() as stack:
        api = lab.account(stack, "lead", LEADER, "pi")
        api.workflow = workflow
        with lab.serve():
            lab.new_project("a")
            for agent in [LEADER, MEMBER, OTHER]:
                lab.spawn(agent)
            lab.profile("lead")
            lab.write(action="join", agent=LEADER, harness="pi", profile_id="lead", revision=1)
            lab.write(action="leader", agent=LEADER)
            lab.write(action="create", outcome="Coverage", scope="testing", acceptance="Report")
            lab.write(action="automatic", on=True)
            first = lab.until(lab.board, lambda b: b.get("staffing_needs") or b["orders"][0]["state"] == "FAILED")
            assert first["staffing_needs"] and first["staffing_needs"][0]["remaining"] == 2, (api.calls, api.checked, first["orders"][0]["note"], first["orders"][0]["result"])
            lab.write(action="create", outcome="independent", scope="audit", acceptance="Report")
            try:
                assert closing.wait(40), api.error
                with Terminal(lab).open("en", 92, 29) as tty:
                    tty.project_view()
                    tty.wait("Cover both platforms")
                    tty.type("/staff")
                    tty.keys("Enter")
                    view = tty.wait("Staffing requests")
                    assert "tester" in view and "2/2" in view
                    tty.keys("Enter")
                    tty.wait("Add members")
                    tty.keys("m")
                    tty.wait("Choose a model")
                    tty.keys("Enter")
                    tty.wait("Member @")
                    tty.keys("Enter")
                    tty.wait("Finishing runs")
                    tty.keys("Y")
                    assert len(lab.board()["seats"]) == 1
                    resume.set()
                    tty.wait("Still needed after this change 1", timeout=35)
                    assert len(lab.board()["seats"]) == 1
                    tty.keys("Y")
                    tty.wait("Receipt")
                    assert lab.board()["staffing_needs"][0]["remaining"] == 1
                    assert len(lab.board()["seats"]) == 2
                    assert api.checked == 2
            finally:
                resume.set()
            lab.write(action="automatic", on=False)
        with lab.serve():
            with Terminal(lab).open("zh", 32, 12) as tty:
                tty.project_view()
                tty.type("/staff")
                tty.keys("Enter")
                tty.wait("缺员申请")
                tty.keys("x")
                tty.wait("Y 确认")
                assert lab.board()["staffing_needs"][0]["remaining"] == 1
                tty.keys("Y")
                tty.wait("执行回执")
                board = lab.board()
                assert not board["staffing_needs"] and not board["automatic"]
                assert board["orders"][0]["staffing_result"]["state"] == "declined"
            lab.write(action="automatic", on=True)
            completed = lab.until(lab.board, lambda b: b["orders"][0]["state"] in ["SUBMITTED", "FAILED"])
            assert completed["orders"][0]["state"] == "SUBMITTED"
            assert api.checked == 3 and not api.error
            assert len(completed["seats"]) == 2
        print("Staffing · Pi whoami, event-driven review, partial join, narrow decline and restart OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="staff-") as home:
        exercise(Lab(Path(home)))
