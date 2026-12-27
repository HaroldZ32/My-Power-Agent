"""One explicit delegation, six independently reviewed operations via Pi and loopback."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from assignment_chat import LEAD, DEV, TWIN, seats
from goal_chat import REPORT
from personal_tools import model_input, setup, turns
from roadmap_lab import Lab
from terminal_lab import Terminal

STEPS = [
    ("chat_assignment", dict(action="leader", project="a", person=DEV)),
    ("chat_person", dict(action="leave", project="a", person=LEAD)),
    ("chat_staffing", dict(mode="transfer", project="a", people=[TWIN], profile="engineering")),
    ("chat_goal", dict(REPORT, project="a", dispatch="register")),
    ("chat_assignment", dict(action="appoint", person=LEAD, projects=["a"], until="2098-07-01", level=1)),
    ("chat_model_config", dict(action="service_set", service_role="manager", profile="engineering")),
]
HIRES = [
    ("chat_staffing", dict(mode="hire", count=1, profile="engineering")),
    ("chat_staffing", dict(mode="hire", count=1, profile="engineering", project="a")),
]
TASK = ("把 a 的负责人交给 Seat8952，原负责人 Seat8951 退出 a，再把 Seat8953 调入 a 用 engineering，"
        "给 a 建个登录失败测试的目标草稿。最后让 Seat8951 当总经理管 a，"
        "任期到 2098-07-01、只给建议，给总经理配 engineering 模型。")


def script(api, messages, names):
    data = model_input(messages)
    assert data["user"] == api.task and "For other completed steps" not in data["instructions"]
    assert "next unfinished step" in data["instructions"]
    done = [ev for ev in data["turn_evidence"] if ev["state"] == "done"]
    current = data["continuation"] or {}
    if current.get("state") == "done":
        done.append(current)
    assert all(item["confirmed"] for item in done)
    actions = [item["completed_action"] for item in done]
    expected = [args.get("action", args.get("mode")) for _, args in api.steps]
    assert actions == expected[:len(done)], (actions, expected)
    if actions == ["hire", "hire"]:
        assert done[0]["created"] == 1 and done[0]["joined"] == 0
        assert current["result"]["created"] == 1 and current["result"]["joined"] == 1
    errors = [msg["content"] for msg in messages if msg["role"] == "tool"]
    if errors:
        assert api.guard and api.guard in str(errors[-1]), str(errors[-1])[:180]
        return "BLOCKED"
    if len(done) == len(api.steps):
        return "ALL-DONE"
    tool, params = api.steps[len(done)]
    assert tool in str(names)
    return tool, params


def drive(lab, steps, task, guard="", deny=False):
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        api = setup(lab, stack, script)
        api.steps, api.task, api.guard = steps, task, guard
        lab.profile("engineering")
        seats(lab)
        lab.spawn(TWIN)
        with Terminal(lab).open("zh", 134, 44) as tty:
            tty.paste(task)
            tty.keys("Enter")
            reviews = []
            for index, (tool, args) in enumerate(steps[:len(steps) - bool(guard)], 1):
                page = lab.until(lambda: turns(lab), lambda p: p["pending"] and
                                 p["pending"][0]["revision"] == index, timeout=25)
                req, = page["pending"]
                print(index, tool, req["kind"])
                tty.wait("方案核对", also=("仅批准本版", "拒绝"), timeout=15)
                assert req["kind"] == "plan" and req["tool"] == tool and req["input"] == args
                assert not req.get("replaces")
                if reviews:
                    assert req["turn"] == reviews[0]["turn"]
                    previous = reviews[-1]
                    assert req["review_id"] != previous["review_id"]
                    stale = dict(action="personal.decide", id=req["id"], revision=index,
                                 decision="approve", review_id=previous["review_id"])
                    assert "stale_review" in str(lab.request("secretary", stale, code=409))
                    replay = lab.api("secretary", action="personal.decide", id=previous["id"],
                                     revision=previous["revision"], decision="approve")
                    assert replay["state"] == "done" and replay["replay"]
                    assert turns(lab)["pending"][0]["id"] == req["id"]
                board = lab.board()
                approved = [r["input"].get("action", r["input"].get("mode")) for r in reviews]
                assert len(board["orders"]) == approved.count("create")
                assert board["leader"] == (DEV if "leader" in approved else LEAD)
                assert (LEAD in board["seats"]) == ("leave" not in approved)
                assert (TWIN in board["seats"]) == ("transfer" in approved)
                manager = lab.api("director", action="manager")
                assert (manager["agent"] == LEAD if "appoint" in approved else not manager["agent"])
                if deny and index == len(steps):
                    tty.keys("n")
                    tty.wait("已拒绝")
                    assert not turns(lab)["pending"] and lab.board() == board
                    assert api.posts == index
                    return
                reviews.append(req)
                tty.keys("1", "Enter")
            tty.wait("BLOCKED" if guard else "ALL-DONE", absent=("正在回复",), timeout=25)
            assert not turns(lab)["pending"] and engine.posts == 0
            for req in reviews:
                item = lab.api("secretary", action="personal.request", id=req["id"])
                assert item["state"] == "done" and item["receipt"]["confirmed"]
            assert api.posts == len(steps) + 1
            if steps == HIRES:
                manager, developer = (req["effect"]["people"][0]["id"] for req in reviews)
                assert manager != developer and set(lab.board()["seats"]) == {LEAD, DEV, developer}
            elif any(r["tool"] == "chat_goal" for r in reviews):
                order, = lab.board()["orders"]
                assert order["outcome"] == REPORT["outcome"]
            else:
                assert not lab.board()["orders"] and TWIN not in lab.board()["seats"]


def main():
    for args in [
        (STEPS, TASK),
        (STEPS[:2], TASK, "", True),
        (HIRES, "先帮我单独招个新人准备管事，再给项目 a 招一个开发，都用 engineering。"),
        ([STEPS[0], STEPS[2]], "只把 a 的负责人换成 Seat8952。", "blocked_by_turn_intent"),
        ([STEPS[0], ("chat_staffing", dict(mode="hire", count=1, project="a", choose_model=True))],
         "请只把 a 的负责人换成 Seat8952。", "blocked_by_turn_intent"),
        (STEPS[:4] + [STEPS[3]], TASK, "already_completed"),
    ]:
        with tempfile.TemporaryDirectory(prefix="handover-") as root:
            drive(Lab(Path(root)), *args)
    print("PASS multistep handover, per-step review, replay, rejection and scope guards")


if __name__ == "__main__":
    main()
