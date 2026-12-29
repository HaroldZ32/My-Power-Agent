"""V06 and V26. Resolve a live contention with and without a scoped Manager."""
import argparse
from contextlib import ExitStack
from pathlib import Path
import tempfile

from manager_coordination import BUSY, LEAD, MGR, competing, task, view
from personal_pointer import click
from personal_tools import Chat, say, turns
from plan_lab import approve, dispatched, pending, proposed, send, wait_for_dispatch
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def lookup(api, messages, names):
    prompt = str(messages)
    assert not any(word in prompt for word in ["Confidential", "do not forward", "Independent B"])
    if "can_advance" in prompt:
        assert "running" in prompt and "ready" in prompt and BUSY in prompt
        return "TWO-REQUESTS"
    return "chat_lookup", dict(view="coordination")


def exercise(lab):
    def reject(*_):
        raise AssertionError("no manager call expected")

    with ExitStack() as stack:
        api = lab.account(stack, "desk", "0", "pi")
        api.RequestHandlerClass = Chat
        api.prompts, api.script = [], lookup
        manager, alternate, resume = stack.enter_context(competing(lab, reject))
        lab.service("secretary", "desk")
        api.owner = lab.api("secretary", action="status")["agent_id"]
        api.tool = "chat_coordination"
        assert view(lab)["status"] == "user" and not view(lab)["conflicts"]
        full = lab.api("director", action="coordination.owner")
        row, = full["conflicts"]
        assert not row["manager_in_scope"] and row["agent"] == BUSY
        before = lab.board("b")
        with Terminal(lab).open("zh", 126, 42) as tty:
            say(tty, "两个项目里谁被同时占用了？")
            tty.wait("跨项目争用人", also=("允许一次", "仅本次"), absent=("15 分钟",), timeout=30)
            tty.keys("1", "Enter")
            tty.wait("TWO-REQUESTS", absent=("正在回复",), timeout=30)
            api.script = proposed
            send(api, tty, "先让他忙完，排期保持不变。", action="wait")
            req = pending(lab, tty)
            tty.wait("按优先级", also=(BUSY, "执行中"))
            assert approve(lab, api, tty, req)["result"]["status"] == "waiting"
            send(api, tty, "看看能不能把 b 里不用等他的工作提到前面。", project="b", action="move")
            req = pending(lab, tty)
            tty.wait("Independent B", also=("Check B", "调序", LEAD))
            assert lab.board("b") == before and not manager.calls
            tty.keys("n")
            tty.wait("已拒绝")
            assert lab.board("b") == before
            tty.keys("C-k")
            tty.type("work")
            tty.keys("Enter")
            tty.wait("C 协调")
            click(tty, "C 协调")
            tty.wait("无有效总经理", also=("跨项目争用", "Enter 办理"))
            click(tty, "Enter 办理")
            tty.wait("协调选项", also=("等待", "调序", "补员"), absent=("请总经理核对",))
            click(tty, "调序 b")
            tty.wait("在途任务不变", also=("Independent B", "Check B"))
            tty.keys("n")
            tty.wait("C 协调", absent=("在途任务不变",))
            assert lab.board("b") == before
            tty.keys("Escape")
            tty.wait("TWO-REQUESTS", also=("一对一",), absent=("C 协调",))
            send(api, tty, "按 member 账号帮 b 补个人分担，优先用闲人。", project="b", action="staff", profile="member")
            staff = pending(lab, tty)
            tty.wait("增援一人", also=("不改优先级", "member"))
            addition, = staff["effect"]["people"]
            assert addition["id"] not in [BUSY, LEAD]
            assert approve(lab, api, tty, staff)["result"]["joined"] == 1
            assert addition["id"] in lab.board("b")["seats"]
            assert lab.board("b")["orders"][1]["owner"] == BUSY
            send(api, tty, "先给我审核，批准后再让 b 里另一个人先做能做的。", project="b", action="move")
            req = pending(lab, tty)
            old = req["effect"]["review"]
            task(lab, "b", "Unrelated hold", hold=True)
            lab.request("director", dict(action="coordination.move", request_id=nonce(),
                                          problem=row["problem"], review_id=old["review_id"]), code=409)
            tty.keys("1", "Enter")
            tty.wait("旧版已失效", timeout=20)
            replacement, = turns(lab)["pending"]
            assert replacement["id"] != req["id"] and replacement["replaces"] == req["id"]
            assert lab.board("b")["orders"][1]["owner"] == BUSY
            receipt = approve(lab, api, tty, replacement)
            assert receipt["result"]["order"] == alternate and receipt["result"]["status"] == "applied"
            assert receipt["result"]["priority_changed"] is False
            assert receipt["completed"][0]["review_id"] == replacement["effect"]["review"]["review_id"]
            result = lab.board("b")
            assert result["orders"][1]["id"] == alternate and result["priority"] == before["priority"]
            assert not manager.calls and lab.board()["orders"][0]["state"] == "RUNNING"
            assert not turns(lab)["pending"]
            lab.write("b", action="automatic", on=False)
            resume.set()
            lab.until(lab.board, lambda b: b["orders"][0]["state"] == "SUBMITTED")
            print("V9 contention without manager, permission, wait, refuse, pointer, one extra seat, stale approval, move", api.posts)


def direct_move(lab, managed, *, change_demand=False):
    def reject(*_):
        raise AssertionError("no manager call expected")

    with ExitStack() as stack:
        api = lab.account(stack, "desk", "0", "pi")
        api.RequestHandlerClass = Chat
        api.prompts, api.script = [], proposed
        manager, alternate, resume = stack.enter_context(competing(lab, reject))
        lab.service("secretary", "desk")
        api.owner = lab.api("secretary", action="status")["agent_id"]
        api.tool = "chat_coordination"
        if managed:
            def schedule(_api, request, _identity):
                prompt = str(request["messages"])
                assert alternate in prompt
                for private in ["Confidential A", "do not forward", "private-member"]:
                    assert private not in prompt, private
                if change_demand:
                    lab.write("a", action="priority", priority=10)
                return dict(schedule="Advance the verified ready order")

            manager.workflow = schedule
            lab.api("director", action="appoint", agent=MGR, projects=["b"], epoch=0,
                    level=2, watch=False, contact=False, expires_ms=4102444800000)
        before = lab.board("b")
        active = lab.board()["orders"][0]
        assert before["orders"][1]["owner"] == BUSY and active["state"] == "RUNNING"
        with Terminal(lab).open("zh", 126, 42) as tty:
            if not change_demand:
                # Even a model proposing an otherwise valid move cannot
                # change a queue the human explicitly asked to preserve.
                for keep in ("请让 b 保持原排期。", "Please keep the current queue in project b unchanged."):
                    send(api, tty, keep, project="b", action="move")
                    turn, pending_requests = wait_for_dispatch(lab, lambda t: t["text"] == keep, timeout=30)
                    assert not pending_requests and turn["status"] == "done"
                    assert lab.board("b") == before and not manager.checked, keep
            prompt = "现在让 b 里另一个人先做能做的。"
            if not managed:
                prompt = "a 项目保持原排期。" + prompt
            send(api, tty, prompt, project="b", action="move")
            if change_demand:
                # B is unchanged. The shared worker's other project changed
                # its priority between the consultation and the reply.
                page = lab.until(lambda: turns(lab), lambda p: manager.checked and p["items"] and (
                    p["items"][-1]["status"] in ("done", "interrupted")
                    or any(r["state"] == "pending" for r in p["pending"])), timeout=40)
                assert manager.checked == 1 and lab.board()["priority"] == 10
                assert lab.board("b") == before
                assert page["items"][-1]["status"] != "done" or page["pending"]
                print("V06 stale cross-project recommendation did not advance the queue")
                return
            request = dispatched(lab, prompt, api.tool, "move")
            receipt = request["receipt"]
            assert receipt["result"]["order"] == alternate and receipt["result"]["status"] == "applied"
            assert receipt["result"]["priority_changed"] is False
            result = lab.board("b")
            assert result["orders"][1]["id"] == alternate
            assert result["seats"] == before["seats"] and result["priority"] == before["priority"]
            assert sorted(o["id"] for o in result["orders"]) == sorted(o["id"] for o in before["orders"])
            running = lab.board()["orders"][0]
            assert running["id"] == active["id"] and running["state"] == "RUNNING"
            assert not turns(lab)["pending"]
            assert manager.checked == int(managed) and not manager.error, (manager.checked, manager.error)
            assert request["decision"]["decision"] == ("manager_execute" if managed else "dispatch")
            lab.write("b", action="automatic", on=False)
            resume.set()
            lab.until(lab.board, lambda b: b["orders"][0]["state"] == "SUBMITTED")
            print("V06 coordination with existing members, no personnel write or approval", "managed", managed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=("V06", "V26"),
                        help="V06 delegated moves, V26 owner review and compatibility. Run both by default.")
    selected = parser.parse_args().case
    if selected in (None, "V06"):
        with tempfile.TemporaryDirectory(prefix="mpa-stale-co-") as folder:
            direct_move(Lab(Path(folder), review_reads=True), True, change_demand=True)
        for with_manager in (True, False):
            with tempfile.TemporaryDirectory(prefix="mpa-direct-co-") as folder:
                direct_move(Lab(Path(folder), review_reads=True), with_manager)
    if selected in (None, "V26"):
        with tempfile.TemporaryDirectory(prefix="mpa-co-") as folder:
            exercise(Lab(Path(folder), review_reads=True))
