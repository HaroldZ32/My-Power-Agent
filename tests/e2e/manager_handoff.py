"""Exercise the human, secretary and manager boundaries over real Pi transports."""
from contextlib import ExitStack
from pathlib import Path
import json
import tempfile

from model_discovery_chat import setup_empty_catalog
from personal_tools import model_input, say, setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

MANAGER, LEADER, MEMBER = "8531", "8532", "8533"
SPEC = dict(outcome="Review the team plan", scope="Leader organizes independent verification",
            acceptance="Test the two sides separately", verification="Offline browser")


def initial(lab, stack):
    def answer(api, request, identity):
        prompt = json.dumps(request["messages"], ensure_ascii=False)
        assert "SECRETARY-INVENTED" not in prompt
        assert "other-project-SECRET" not in prompt
        if getattr(api, "replay", None):
            gate = api.replay
            assert "优先测试换色" in prompt
            reply = lab.api("secretary", action="personal.decide", id=gate["id"],
                            revision=gate["revision"], review_id=gate["review_id"], decision="approve")
            assert reply["state"] == "executing" and reply["replay"]
            api.replay = None
        return api.advice

    manager = lab.account(stack, "director", MANAGER, "pi")
    manager.workflow = answer
    manager.advice = SPEC
    api = setup(lab, stack, proposed)
    lab.profile("director")
    lab.service("manager", "director")
    lab.api("models", action="default.set", harness="pi", profile_id="desk", revision=1,
            version=lab.api("models", action="list")["version"], request_id=nonce())
    for p in ("a", "other"):
        lab.new_project(p)
    for agent in (MANAGER, LEADER, MEMBER):
        lab.spawn(agent)
    for agent in (LEADER, MEMBER):
        lab.write("a", action="join", agent=agent, harness="pi", profile_id="desk", revision=1)
    lab.write("a", action="leader", agent=LEADER)
    lab.write("other", action="join", agent=LEADER, harness="pi", profile_id="desk", revision=1)
    lab.write("other", action="leader", agent=LEADER)
    lab.write("other", action="create", outcome="other-project-SECRET", scope="report", acceptance="checked")
    lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["a"],
            level=1, expires_ms=4102444800000)
    return manager, api


def proceed(lab, tty, first, label):
    tty.wait(label, also=("仅批准本版",))
    tty.keys("1", "Enter")
    page = lab.until(lambda: turns(lab), lambda p: (p["pending"] and p["pending"][0]["id"] != first["id"])
                     or p["items"][-1]["status"] in ("done", "interrupted"), timeout=35)
    assert page["pending"], (page["items"][-1].get("reason"), lab.api(
        "secretary", action="personal.request", id=first["id"]).get("state"))
    second, = page["pending"]
    assert second["review_id"] != first["review_id"]
    return second


def run(lab):
    with ExitStack() as stack:
        manager, api = initial(lab, stack)
        with Terminal(lab).open("zh", 144, 48) as tty:
            api.tool = "chat_goal"
            send(api, tty, "给 a 登记一个草稿目标，先别开工。", project="a", action="create", dispatch="register",
                 outcome="SECRETARY-INVENTED", scope="SECRETARY-INVENTED", acceptance="x", verification="y")
            draft = pending(lab, tty)
            assert draft["effect"]["action"] == "consult_manager"
            assert not lab.board()["orders"] and not manager.posts
            assert draft["envelope"]["cost_bound"]["paid_runs"]
            tty.keys("2", "Enter")
            tty.paste("优先测试换色")
            tty.keys("Enter")
            tty.wait("你的修改", also=("优先测试换色",), timeout=35)
            amended, = turns(lab)["pending"]
            assert amended["effect"]["context"]["change"] == "优先测试换色"
            manager.replay = amended
            second = proceed(lab, tty, amended, "请总经理拟方案")
            assert manager.replay is None and not second["envelope"]["cost_bound"]["paid_runs"]
            tty.wait("总经理建议", also=(SPEC["outcome"],))
            assert manager.checked == 1 and not lab.board()["orders"]
            approved = approve(lab, api, tty, second)
            assert approved["result"]["goal"] == lab.board()["orders"][0]["id"]
            assert lab.board()["orders"][0]["scope"] == SPEC["scope"]
            print("Manager-authored work specification, two separate decisions", flush=True)

            api.tool = "chat_staffing"
            manager.advice = dict(positions=["Independent QA"], people=[], alternatives=[],
                                  reason="Keep testing independent", impact="One new hire")
            send(api, tty, "a 这摊人手紧，补一位吧。", mode="hire", count=1, project="a",
                 position="SECRETARY-INVENTED", profile="desk", harness="pi")
            gate = pending(lab, tty)
            second = proceed(lab, tty, gate, "请总经理拟方案")
            tty.wait("总经理建议", also=("Independent QA",))
            assert manager.checked == 2
            assert len(lab.board()["seats"]) == 2
            assert second["effect"]["people"][0]["position"] == "Independent QA"
            assert approve(lab, api, tty, second)["result"]["joined"] == 1
            assert len(lab.board()["seats"]) == 3
            lab.api("secretary", action="personal.decide", id=gate["id"], revision=gate["revision"],
                    decision="approve")
            assert manager.checked == 2 and len(lab.board()["seats"]) == 3
            print("Staffing suggestion bound to a reviewed manager reply; no duplicate calls", flush=True)

            send(api, tty, "这次就你帮我物色一个做界面的，先给我瞅瞅。", mode="hire", count=1,
                 project="a", profile="desk", harness="pi", secretary_selection=True, position="UI")
            gate = pending(lab, tty)
            second = proceed(lab, tty, gate, "跳过总经理")
            tty.wait("按你的指定由秘书提名", also=("UI",))
            assert second["effect"]["coordination"]["source"] == "user" and manager.checked == 2
            tty.keys("3", "Enter")
            tty.wait("已拒绝")
            assert len(lab.board()["seats"]) == 3
            print("User-directed exception still requires a separate staffing decision", flush=True)
            assert approved["result"]["state"] == "DRAFT"
            # Separate setup for child selection. The draft itself was never runnable.
            lab.write("a", action="publish", id=approved["result"]["goal"])
            manager.advice = dict(owner=MEMBER, outcome="Check both colors", scope="Board",
                                  acceptance="Repeat after switching colors")
            api.tool = "chat_order"
            send(api, tty, "棋盘先拆一步，安排个人测换手。", project="a", action="create",
                 parent=approved["result"]["goal"], owner="SECRETARY-INVENTED",
                 outcome="SECRETARY-INVENTED", scope="secretary scope", acceptance="secretary acceptance")
            gate = pending(lab, tty)
            parent = gate["effect"]["context"]["selected_order"]
            assert parent["id"] == approved["result"]["goal"]
            assert parent["acceptance"] == lab.board()["orders"][0]["acceptance"]
            assert SPEC["acceptance"] in parent["acceptance"]
            second = proceed(lab, tty, gate, "请总经理拟方案")
            tty.wait("总经理建议", also=("Check both colors",))
            assert second["input"]["owner"] == MEMBER and manager.checked == 3
            lab.api("director", action="dismiss", epoch=1)
            tty.keys("1", "Enter")
            lab.until(lambda: turns(lab), lambda p: not p["pending"], timeout=15)
            assert len(lab.board()["orders"]) == 1 and manager.checked == 3
            print("Dismissal between proposal and approval invalidates the allocation", flush=True)


def choose_runtime(lab):
    chosen = {}

    def script(api, messages, names):
        cont = model_input(messages).get("continuation") or {}
        if cont.get("state") == "done":
            return "HIRE-VERIFIED"
        args = dict(mode="hire", project="a", count=1, harness="pi", account="desk")
        if cont.get("selected_option"):
            opt = cont["selected_option"]
            chosen["model"] = opt["selection"]
            return "chat_staffing", dict(**args, candidate_ref=opt["candidate_ref"],
                                         choice_list_version=cont["list_version"])
        return "chat_staffing", dict(**args, choose_model=True)

    with ExitStack() as stack:
        manager = lab.account(stack, "director", MANAGER, "pi")
        manager.workflow = lambda *_: dict(positions=["Independent QA"], people=[], alternatives=[],
                                          reason="Separate roles", impact="One new hire")
        setup_empty_catalog(lab, stack, script)
        lab.profile("director")
        lab.service("manager", "director")
        lab.new_project("a")
        lab.spawn(MANAGER)
        lab.spawn(LEADER)
        lab.write("a", action="join", agent=LEADER, harness="pi")
        lab.write("a", action="leader", agent=LEADER)
        lab.api("director", action="appoint", epoch=0, agent=MANAGER, projects=["a"],
                level=1, expires_ms=4102444800000)
        with Terminal(lab).open("zh", 144, 48) as tty:
            say(tty, "给 a 招个人，模型我来选")
            tty.wait("请选择模型", timeout=35)
            assert not manager.checked
            tty.keys("2", "Enter")
            tty.wait("请总经理拟方案", timeout=35)
            gate, = turns(lab)["pending"]
            assert not manager.checked and gate["input"]["candidate_ref"]
            second = proceed(lab, tty, gate, "请总经理拟方案")
            tty.wait("总经理建议", also=("Independent QA",))
            assert manager.checked == 1
            assert second["effect"]["create_profiles"][0]["model"] == chosen["model"]
            assert len(lab.board()["seats"]) == len(lab.api("models", action="list")["profiles"]) == 1
            tty.keys("1", "Enter")
            tty.wait("HIRE-VERIFIED", timeout=35)
            assert len(lab.board()["seats"]) == len(lab.api("models", action="list")["profiles"]) == 2
            assert manager.checked == 1
            print("Model choice before manager dispatch; reviewed runtime preserved", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-manager-model-") as home:
        choose_runtime(Lab(Path(home)))
    with tempfile.TemporaryDirectory(prefix="mpa-handoff-") as home:
        run(Lab(Path(home)))
