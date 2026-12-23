"""J4. Observe, confirm, delegate and revoke against live Pi scheduling."""
from pathlib import Path
import tempfile

from manager_coordination import BUSY, LEAD, appoint, competing, conflict, task, view
from roadmap_lab import Lab
from terminal_lab import Terminal


def request(lab):
    current = view(lab)
    row = conflict(lab)
    req = dict(problem=row["problem"], epoch=current["epoch"])
    decision = lab.api("director", action="coordination.review", **req)
    return req, decision


def queue(lab):
    board = lab.board("b")
    return board["version"], [o["id"] for o in board["orders"]]


def decide(lab, req, plan, *, yes=True, code=200):
    return lab.request("director", dict(action="coordination.decide", approve=yes,
                                       proposal_id=plan["proposal_id"], **req), code=code)


def check(lab, case):
    def advice(*_args):
        return dict(choice="move", ask=False)

    with competing(lab, advice) as (manager, alternate, resume):
        start, old = queue(lab)
        assert old[2] == alternate
        appoint(lab, 0, level=0)
        _, observed = request(lab)
        assert observed["status"] == "observation" and queue(lab) == (start, old)
        appoint(lab, 1, level=2 if case == "automatic" else 1)
        req, plan = request(lab)
        assert plan.get("candidate", {}).get("before") == old[1] and plan["candidate"]["order"] == alternate, plan
        assert manager.checked == 2
        if case == "automatic":
            assert plan["mode"] == "automatic" and plan["status"] == "applied"
            assert queue(lab) == (start+1, [old[0], alternate, old[1]])
            assert lab.api("director", action="coordination.receipt", problem=req["problem"])["mode"] == "automatic"
            assert conflict(lab)["review"]["status"] == "applied"
        else:
            assert plan["status"] == "pending" and queue(lab) == (start, old)
        if case == "confirmed":
            with Terminal(lab).open("zh", 120, 41) as tty:
                tty.desk()
                tty.paste("跨项目协调")
                tty.keys("Enter")
                tty.wait("等待你确认", also=[alternate])
                tty.keys("Enter")
                lab.until(lambda: dict(frame=tty.run("capture-pane", "-p")),
                          lambda v: "跨项目争用" not in v["frame"] and "本机工作台" in v["frame"], timeout=5)
                tty.paste("确认调序第1项")
                tty.wait("确认调序第1项")
                tty.keys("Enter")
                tty.wait("确认提前一项就绪工单", also=[old[1], alternate, LEAD])
                task(lab, "a", "An intervening board update", hold=True)
                tty.keys("y")
                tty.wait("未执行", also=["看板版本", "新提案"])
            assert queue(lab) == (start, old)
            decide(lab, req, plan, code=409)
            fresh = conflict(lab)["review"]
            assert fresh["proposal_id"] != plan["proposal_id"]
            applied = decide(lab, req, fresh)
            assert applied["mode"] == "confirmed" and applied == decide(lab, req, fresh)
            assert queue(lab) == (start+1, [old[0], alternate, old[1]])
        elif case == "revoked":
            lab.api("director", action="dismiss", epoch=req["epoch"])
            result = decide(lab, req, plan)
            assert result["status"] == "stale" and "epoch" in result["changed"]
            assert queue(lab) == (start, old)
            assert view(lab)["status"] == "user"
            status = lab.api("secretary", action="status")
            lab.api("secretary", action="profile", role="manager", profile=None, version=status["version"])
            current = lab.api("director", action="manager")
            appoint(lab, current["epoch"])
            _, missing = request(lab)
            assert missing["status"] == "unavailable" and missing["next"] == "user_or_leader"
            assert queue(lab) == (start, old) and manager.checked == 2
            lab.write("b", action="move", id=alternate, position=2)
            assert queue(lab) == (start+1, [old[0], alternate, old[1]])
        elif case == "reassigned":
            replacement = "8524"
            lab.spawn(replacement)
            lab.write("b", action="join", agent=replacement, harness="pi", profile_id="lead", revision=1)
            lab.write("b", action="leader", agent=replacement)
            after = queue(lab)
            result = decide(lab, req, plan)
            assert result["status"] == "stale" and "leaders" in result["changed"], result
            assert queue(lab) == after
            assert lab.board("b")["leader"] == replacement
            assert any(o["owner"] == replacement and o["state"] == "READY" for o in lab.board("b")["orders"])
            decide(lab, req, plan, code=409)
        # Hold B at a real decision. A must still be able to finish.
        lab.write("b", action="automatic", on=False)
        resume.set()
        lab.until(lab.board, lambda v: v["orders"][0]["state"] == "SUBMITTED")
        assert manager.checked == 2 and not manager.error
        assert lab.board("a")["orders"][0]["owner"] == BUSY
        print("J4", case, "verified. One observation, one manager choice, two real project hosts.")


if __name__ == "__main__":
    for scenario in ["confirmed", "automatic", "revoked", "reassigned"]:
        with tempfile.TemporaryDirectory(prefix="delegation-") as folder:
            check(Lab(Path(folder)), scenario)
