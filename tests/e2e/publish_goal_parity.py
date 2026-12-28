"""O02. Publishing one draft preserves a project stop and the other draft."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from personal_tools import setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab
from terminal_lab import Terminal


def state(lab, ids):
    b = lab.board()
    assert [o["id"] for o in b["orders"]] == ids
    assert not b["active_runs"] and b["stopped"]
    assert all(o["dispatch_blocker"]=="project_stopped" for o in b["orders"])
    fields = ("outcome", "scope", "acceptance", "owner", "state", "hold", "version", "write_paths")
    rows = [[o.get(k) for k in fields] for o in b["orders"]]
    # The two isolated projects allocate independent IDs. Verify the exact
    # title in each project before comparing the two snapshots.
    assert rows[1][0] == f"Investigate · {ids[0]}"
    rows[1][0] = "Investigate · <first order>"
    return b["version"], rows


def exercise(home):
    with tempfile.TemporaryDirectory(prefix="publish-") as root, ExitStack() as stack:
        lab = Lab(Path(root))
        api = setup(lab, stack, proposed)
        api.tool = "chat_goal"
        lab.new_project("a")
        lab.spawn("8491")
        lab.write(action="join", agent="8491", harness="pi")
        lab.write(action="leader", agent="8491")
        lab.write(action="automatic",on=False)
        other = lab.write(action="create", outcome="Other", scope="app", acceptance="report", dispatch_intent="draft")["id"]
        # A title can end in another real order ID. Only a complete displayed
        # choice or the ID itself may select that other order.
        title = f"Investigate · {other}"
        ids = [other, lab.write(action="create", outcome=title, scope="app", acceptance="report", dispatch_intent="draft")["id"]]
        before = state(lab, ids)
        if home:
            with Terminal(lab).open("zh", 124, 40) as tty:
                for deny in (True, False):
                    send(api, tty, f"把 a 里的 {title} 草稿发布到队列。", action="publish", project="a", goal=title)
                    req = pending(lab, tty)
                    assert req["effect"]["input"]["id"] == ids[1] and state(lab, ids) == before
                    if deny:
                        tty.keys("n")
                        tty.wait("已拒绝")
                        assert not turns(lab)["pending"] and state(lab, ids) == before
                    else:
                        receipt = approve(lab, api, tty, req)
                        assert receipt["result"]["goal"] == ids[1] and receipt["result"]["state"] == "READY"
                        assert not receipt["result"]["claimed"]
        else:
            lab.write(action="publish", id=ids[1])
        after = state(lab, ids)
        assert after[1][0] == before[1][0] and after[1][1][4] == "READY"
        return before, after


if __name__ == "__main__":
    assert exercise(False) == exercise(True)
    print("O02 top-level publish: same two order records, project stop preserved, no claim")
