"""M60 V7/V8: Secretary open matters across failed proposals, restarts, model switches, and history recall."""
import contextlib
import json
from pathlib import Path
import tempfile

from model_discovery_chat import setup_empty_catalog
from personal_tools import model_input, say, turns
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def exercise(lab):
    state = {"matter_id": None, "first_turn": None}

    def script(api, messages, names):
        inp = model_input(messages)
        tools = [m["content"] for m in messages if m["role"] == "tool"]
        if api.case == "fail_hire":
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "unavailable", data
                assert data["reason"] == "no_compatible_profile", data
                assert data["matter_id"].startswith("CM-"), data
                state["matter_id"] = data["matter_id"]
                state["first_turn"] = inp["personal_turn"]
                return "HIRE-FAILED-RECORDED"
            return "chat_staffing", dict(
                mode="hire", project="alpha", count=1, harness="pi", model="fixture/glm-5.9-missing"
            )
        if api.case == "smalltalk":
            om = inp["open_matters"]
            assert len(om["open"]) == 1 and om["open"][0]["matter_id"] == state["matter_id"], om
            return "SMALLTALK-NO-MATTER"
        if api.case == "follow_after_interruption":
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "verified", data
                assert data["kind"] == "open_matter", data
                assert data["matter"]["matter_id"] == state["matter_id"], data
                assert data["matter"]["last_reason"] == "no_compatible_profile", data
                return "FOLLOW-FOUND-OPEN-MATTER"
            return "chat_follow", dict(action="status")
        if api.case == "after_restart_and_model_switch":
            om = inp["open_matters"]
            assert len(om["open"]) == 1 and om["open"][0]["matter_id"] == state["matter_id"], om
            assert om["open"][0]["constraints"]["harness"] == "pi", om
            assert om["open"][0]["last_reason"] == "no_compatible_profile", om
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "verified", data
                assert data["total"] == 1, data
                assert data["items"][0]["turn"] == state["first_turn"], data
                assert data["items"][0]["reply"] is None, data
                assert data["items"][0]["reply_withheld"] == "verifiable_references_only", data
                return "RECOVERED-AND-RECALLED"
            return "chat_lookup", dict(view="history", turn=state["first_turn"])
        if api.case == "dismiss_matter":
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "verified" and data["status"] == "cancelled", data
                return "MATTER-DISMISSED"
            return "chat_follow", dict(action="dismiss", matter_id=state["matter_id"], revision=1)
        if api.case == "verify_cleared":
            om = inp["open_matters"]
            assert om["open"] == [], om
            return "ALL-CLEAR"
        raise AssertionError(api.case)

    with contextlib.ExitStack() as stack:
        api = setup_empty_catalog(lab, stack, script)
        # Create project alpha with a leader and no saved profiles so staffing fails cleanly with no_compatible_profile.
        lab.new_project("alpha")
        lab.spawn("8941")
        lab.write("alpha", action="join", agent="8941", harness="pi")
        lab.write("alpha", action="leader", agent="8941")

        with Terminal(lab).open("zh", 120, 36) as tty:
            # 1. Failed staffing proposal creates a durable open matter.
            api.case = "fail_hire"
            say(tty, "给 alpha 新招一个用 Pi、GLM5.3 Flash 的人")
            tty.wait("HIRE-FAILED-RECORDED", absent=("正在回复", "读取许可"), timeout=45)

            # 2. Unrelated small talk creates no new open matter and keeps the failed one visible.
            api.case = "smalltalk"
            say(tty, "今天天气不错")
            tty.wait("SMALLTALK-NO-MATTER", absent=("正在回复", "读取许可"), timeout=45)

            # 3. Follow-up status resolves the unapproved open matter instead of returning no_plan.
            api.case = "follow_after_interruption"
            say(tty, "刚才那件事卡在哪了？")
            tty.wait("FOLLOW-FOUND-OPEN-MATTER", absent=("正在回复", "读取许可"), timeout=45)

        # 4. Restart daemon AND switch secretary model (new session) + stop memory daemon gracefully.
        api.process.terminate()
        api.process.wait(timeout=15)
        with lab.serve():
            status = lab.api("models", action="service.list")
            req = dict(version=status["version"], changes=[dict(
                agent="secretary", harness="pi", model="fixture/glm-5.3"
            )])
            preview = lab.api("models", action="service.preview", **req)
            lab.api("models", action="service.apply", request_id=nonce(), preview=preview["preview"], **req)

            with Terminal(lab).open("zh", 120, 36) as tty:
                api.case = "after_restart_and_model_switch"
                say(tty, "重启后看看上次没办成的事")
                tty.wait("RECOVERED-AND-RECALLED", absent=("正在回复", "读取许可"), timeout=45)

                api.case = "dismiss_matter"
                say(tty, "那件事先取消吧")
                tty.wait("MATTER-DISMISSED", absent=("正在回复", "读取许可"), timeout=45)

                api.case = "verify_cleared"
                say(tty, "还有未结事项吗")
                tty.wait("ALL-CLEAR", absent=("正在回复", "读取许可"), timeout=45)

            assert not turns(lab)["pending"]
            listed = lab.api("models", action="list")
            assert listed["profiles"] == [] and listed["defaults"] == []
            print("M60 V7/V8 open matters across interruption, restart, model switch, history recall & dismiss OK",
                  api.posts, "Pi chat posts")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="m60-open-matters-") as home:
        exercise(Lab(Path(home)))
