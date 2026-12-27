"""Combined-branch staged regression. No real providers or API writes to the project."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile

from personal_tools import model_input, setup, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal
from gomoku_journey import REQUEST, snapshot


def script(api, messages, names):
    data = model_input(messages)
    assert data["user"] == REQUEST
    if any(m["role"] == "tool" for m in messages):
        raise AssertionError("Unexpected tool response in the scripted appointment")
    cont = data.get("continuation") or {}
    if not cont:
        return "chat_project", dict(action="create", project="gomoku")
    assert cont.get("confirmed"), cont
    tool = cont["tool"]
    if tool == "chat_project":
        return "chat_staffing", dict(standalone=True, mode="hire", count=1,
                                    profile="crew", harness="pi", position="总经理候选人")
    if tool == "chat_staffing" and cont["result"]["joined"] == 0:
        candidate, = cont["result"]["people"]
        api.director.owner = candidate["id"]
        return "chat_assignment", dict(action="appoint", person=candidate["id"], projects=["gomoku"], days=1, level=1)
    if tool == "chat_assignment":
        return "chat_model_config", dict(action="service_set", service_role="manager", profile="director")
    if tool == "chat_model_config":
        return "chat_staffing", dict(mode="hire", count=3, harness="pi", project="gomoku",
                                    profile="crew", position="INVENTED")
    if tool == "chat_staffing" and cont["result"]["joined"] == 3:
        return "chat_goal", dict(action="create", project="gomoku", outcome="INVENTED",
                                 scope="INVENTED", acceptance="INVENTED", verification="INVENTED",
                                 write_paths=["index.html"], dispatch="run", max_calls=1, require_independent=True)
    assert tool == "chat_goal"
    return "GOAL-RECEIPT"


def run(lab):
    def respond(api, request, identity):
        raw = json.dumps(request["messages"], ensure_ascii=False)
        assert "INVENTED" not in raw
        if api is manager:
            if api.checked == 1:
                return dict(positions=["负责人", "开发", "独立测试"], people=[], alternatives=[],
                            reason="开发与复测分开", impact="三个独立角色")
            assert api.checked == 2
            return dict(outcome="离线五子棋", scope="由负责人分派开发与独立测试",
                        acceptance="禁手、交换和防守", verification="本机解压后测试")
        assert "离线五子棋" in raw
        return dict(action="wait", note="Actual leader dispatch observed")

    with ExitStack() as stack:
        manager = lab.account(stack, "director", "0", "pi")
        crew = lab.account(stack, "crew", "0", "pi")
        manager.workflow = crew.workflow = respond
        api = setup(lab, stack, script)
        api.director = manager
        lab.profile("director")
        lab.profile("crew")
        lab.api("models", action="default.set", harness="pi", profile_id="crew", revision=1, request_id=nonce(),
                version=lab.api("models", action="list")["version"])
        initial = snapshot(lab)
        assert not initial["manager"] and not initial["boards"] and len(initial["people"]) == 1
        with Terminal(lab).open("zh", 158, 52) as tty:
            tty.say(REQUEST)
            ids = []
            expected = [
                ("chat_project", "create"),
                ("chat_staffing", "hire"),
                ("chat_assignment", "appoint"),
                ("chat_model_config", "service_set"),
                ("chat_staffing", "consult_manager"),
                ("chat_staffing", "hire"),
                ("chat_goal", "consult_manager"),
                ("chat_goal", "create"),
            ]
            for tool, action in expected:
                page = lab.until(
                    lambda: turns(lab),
                    lambda p: (p["pending"] and p["pending"][0]["id"] not in ids) or
                              (p["items"] and p["items"][-1]["status"] in ("done", "interrupted")),
                    timeout=40,
                )
                assert page["pending"], page["items"][-1].get("reason")
                request, = page["pending"]
                effect = request["effect"]
                actual = effect.get("action") or effect.get("mode") or request["input"].get("mode")
                assert (request["tool"], actual) == (tool, action), (tool, actual)
                assert request["kind"] == "plan"
                ids.append(request["id"])
                if tool == "chat_goal" and action == "create":
                    board = lab.board("gomoku")
                    crew.owner = board["leader"]
                    assert board["leader"] and len(board["seats"]) == 3 and not board["orders"]
                    assert manager.owner not in board["seats"] and manager.checked == 2
                    assert effect["order"]["scope"] == "由负责人分派开发与独立测试"
                    assert effect["grant"]["max_calls"] == 1
                tty.wait("仅批准本版", also=("方案核对",))
                tty.keys("1", "Enter")
            tty.wait("GOAL-RECEIPT", timeout=40)
            board = lab.until(lambda: lab.board("gomoku"),
                              lambda b: b["orders"] and b["orders"][0]["state"] == "WAITING", timeout=40)
            assert len(board["orders"]) == 1 and board["orders"][0]["owner"] == crew.owner
            assert len(turns(lab)["items"]) == 1 and crew.checked == 1
            evidence = snapshot(lab)["manager_evidence"]["gomoku"]
            assert all(evidence[k]["result"] == "coordinated" for k in ("first_team", "first_order")), evidence
            print("PASS", len(ids), "reviews", manager.checked, "manager calls", crew.checked,
                  "leader run", api.posts, "secretary posts")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable assertions for scripted approvals")
    with tempfile.TemporaryDirectory(prefix="gm-combined-") as home:
        run(Lab(Path(home)))
