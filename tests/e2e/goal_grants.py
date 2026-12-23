"""Exercise local goal selection, revocation, expiry and real Pi claims."""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
import threading
import time

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

LEADER, MEMBER = "7981", "7982"


def setup(lab, configured=False):
    lab.new_project("a")
    for agent in [LEADER, MEMBER]:
        lab.spawn(agent)
    params = {}
    if configured:
        lab.profile("leader")
        params = dict(profile_id="leader", revision=1)
    lab.write(action="join", agent=LEADER, harness="pi", **params)
    lab.write(action="join", agent=MEMBER, harness="pi")
    lab.write(action="leader", agent=LEADER)
    lab.write(action="create", outcome="Leave queued", scope="B", acceptance="Later")
    lab.write(action="create", outcome="Selected goal", scope="A", acceptance="Evidence", draft=True)
    return lab.board()


def history(lab, instance):
    return lab.work(action="grant.list", expected_instance=instance)["grants"]


def live(lab):
    lab.env.update(TERM="xterm-256color")
    claimed = threading.Event()
    finish = threading.Event()

    def workflow(server, request, _result):
        assert server.checked == 1
        assert "Selected goal" in json.dumps(request["messages"])
        claimed.set()
        assert finish.wait(60)
        return dict(action="submit", evidence="Selected report")

    with ExitStack() as stack:
        api = lab.account(stack, "leader", LEADER, "pi")
        api.workflow = workflow
        with lab.serve():
            b = setup(lab, True)
            uid = b["instance"]
            with Terminal(lab).open("en", 98, 32) as tty:
                tty.project_view()
                tty.type("/run")
                tty.keys("Enter")
                tty.wait("Run one goal")
                tty.keys("Down", "n")
                tty.wait("Max calls")
                tty.type("5")
                tty.keys("Enter", "t")
                tty.wait("Minutes")
                tty.type("30")
                tty.keys("Enter", "m", "Enter")
                tty.wait("Review goal grant", also=(
                    "Selected goal", "Max calls 5", "Meetings Yes", "Publish draft", "Leave queued",
                ))
                assert lab.board()["orders"][1]["state"] == "DRAFT"
                assert not api.calls and not history(lab, uid)
                try:
                    tty.keys("Y")
                    tty.wait("Grant receipt")
                    assert claimed.wait(30), api.error
                    tty.keys("Enter")
                    tty.wait("Grant history")
                    tty.wait("Remaining 4 / 5")
                    tty.keys("x")
                    tty.wait("Review stop")
                    assert history(lab, uid)[0]["state"] == "active"
                    tty.keys("Y")
                    tty.wait("Revoked")
                    g = history(lab, uid)[0]
                    assert g["state"] == "revoked" and len(g["in_flight"]) == 1
                finally:
                    finish.set()
                board = lab.until(lab.board, lambda v: v["orders"][1]["state"] in ("SUBMITTED", "FAILED"))
                assert board["orders"][1]["state"] == "SUBMITTED"
                assert board["orders"][0]["state"] == "READY" and not board["automatic"]
                record = lab.work(action="run.history", run=g["in_flight"][0])["items"][0]
                assert record["claim"]["grant_id"] == g["grant_id"]
                assert record["session"]["model"] == "fixture/bench" and record["mcp_protocol"]
        with lab.serve():
            g = history(lab, uid)[0]
            assert g["remaining"] == 4 and not g["in_flight"] and g["state"] == "revoked"
            assert lab.board()["orders"][0]["state"] == "READY" and not lab.board()["automatic"]
            assert api.checked == 1 and not api.error
        print("Pi goal · verified identity, chosen draft only, review, revoke and finish once OK")


def paused(lab):
    lab.env.update(MPA_HOST_MODE="off", TERM="xterm-256color")
    with lab.serve():
        board = setup(lab)
        uid = board["instance"]
        lab.write(action="automatic", on=True)
        with Terminal(lab).open("zh", 32, 12) as tty:
            tty.project_view()
            tty.paste("只运行这个目标")
            tty.keys("Enter")
            tty.wait("单目标执行")
            tty.keys("Down", "Enter")
            tty.wait("关闭项目自动执行")
            tty.keys("Y")
            tty.wait("授权回执")
            assert not lab.board()["automatic"] and not history(lab, uid)
            tty.keys("Enter")
            tty.wait("单目标执行")
            tty.keys("Enter")
            tty.wait("核对目标授权")
            lab.write(action="hold", id=board["orders"][0]["id"])
            tty.keys("Y")
            tty.wait("F5")
            assert not history(lab, uid)
            assert lab.board()["orders"][1]["state"] == "DRAFT"
        # Exercise the daemon deadline even with no new work or commands.
        query = dict(action="grant.preview", expected_instance=uid, goal=board["orders"][1]["id"],
                     deadline_ms=int(time.time()*1000)+2200, max_calls=2, children="none", meetings=False)
        preview = lab.work(**query)
        query.update(action="grant.apply", review_id=preview["review_id"], request_id=nonce())
        grant = lab.work(**query)
        assert grant["state"] == "active"
        lab.until(lambda: history(lab, uid)[0], lambda g: g["state"] == "expired", timeout=15)
        assert not lab.board().get("goal_execution")
        assert lab.work(**query) == grant
        assert history(lab, uid)[0]["remaining"] == 2
    print("32×12 · separate pause, stale confirmation, expiry and replay OK")


if __name__ == "__main__":
    for test in [live, paused]:
        with tempfile.TemporaryDirectory(prefix="grant-") as home:
            test(Lab(Path(home)))
