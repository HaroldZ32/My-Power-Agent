"""M68 E5. Real home TUI and isolated Pi loopback, shared tracking only."""
from contextlib import ExitStack
from pathlib import Path
import tempfile

from group_plans_chat import parse_tool_msgs
from personal_tools import model_input, say, setup, turns
from plan_lab import approve, proposed, send
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def script(api, messages, names):
    assert "chat_briefing" in str(names)
    if api.tool == "chat_briefing":
        return proposed(api, messages, names)
    seen = parse_tool_msgs(messages)
    item = seen[-1] if seen else model_input(messages).get("continuation") or {}
    if not item:
        return api.tool, api.params
    assert "OTHER-TRACKING" not in str(item)
    api.result = item
    return f"VERIFIED-{api.number}"


def exercise(lab):
    with ExitStack() as stack:
        api = setup(lab, stack, script)
        lab.new_project("alpha")
        lab.new_project("beta")
        secretary = lambda action, **args: lab.api("secretary", action=action, **args)
        secretary("access", version=secretary("status")["version"], project="alpha",
                  instance=lab.board("alpha")["instance"], enabled=True)
        secretary("track", project="beta", request_id=nonce(), text="OTHER-TRACKING")
        before = lab.board("alpha")

        with Terminal(lab).open("zh", 120, 38) as tty:
            def plan(prompt, **args):
                api.tool = "chat_briefing"
                send(api, tty, prompt, project="alpha", **args)
                tty.wait("方案核对", also=("修改方案", "拒绝"), timeout=35)
                req, = turns(lab)["pending"]
                assert req["effect"]["target"]["instance"] == before["instance"]
                return req

            req = plan("给 alpha 开启上线简报", action="set", enabled=True)
            assert not secretary("briefing.settings", project="alpha")["enabled"]
            tty.keys("n")
            tty.wait("已拒绝", absent=("正在回复",), timeout=30)
            assert not secretary("briefing.settings", project="alpha")["enabled"]
            req = plan("给 alpha 启用上线简报", action="set", enabled=True)
            assert approve(lab, api, tty, req)["result"]["after"]["enabled"]

            req = plan("给 alpha 订阅东八区上午八点的日报", action="subscribe", kind="daily",
                       minute=480, timezone="UTC+08:00", enabled=True)
            tty.wait("08:00 UTC+08:00")
            assert approve(lab, api, tty, req)["result"]["after"]["minute"] == 480
            req = plan("在 alpha 共享跟踪发票，私下备注 PRIVATE-DETAIL", action="track", text="发票")
            tty.wait("批准本版并将所列内容共享到项目", also=("共享内容",))
            assert not secretary("matters", project="alpha")["matters"]
            created = approve(lab, api, tty, req)["result"]
            assert "PRIVATE-DETAIL" not in str(secretary("messages", project="alpha"))
            matter = created["matter_id"]

            api.tool = "chat_lookup"
            send(api, tty, "查看 alpha 共享跟踪和订阅", view="tracking", project="alpha")
            tty.wait("读取许可", also=("共享跟踪事项",), timeout=30)
            tty.keys("1", "Enter")
            tty.wait(f"VERIFIED-{api.number}", absent=("正在回复",), timeout=35)
            assert api.result["items"][0]["matter_id"] == matter and api.result["total"] == 1
            assert api.result["subscriptions"][0]["minute"] == 480
            req = plan("将 alpha 的发票跟踪修改为报销", action="revise", matter_id=matter, text="报销")
            secretary("revise", project="alpha", request_id=nonce(), matter_id=matter, revision=1, text="税票")
            tty.keys("1", "Enter")
            tty.wait("旧版已失效", also=("税票",), timeout=30)
            replacement, = turns(lab)["pending"]
            assert replacement["id"] != req["id"]
            assert secretary("matters", project="alpha")["matters"][0]["goal"] == "税票"
            assert approve(lab, api, tty, replacement)["result"]["after"]["revision"] == 3
            req = plan("取消 alpha 报销跟踪", action="cancel", matter_id=matter, revision=3)
            assert approve(lab, api, tty, req)["result"]["after"]["state"] == "cancelled"
            api.tool = "chat_follow"
            send(api, tty, "核对刚刚的跟踪回执", action="status", request=req["id"])
            tty.wait(f"VERIFIED-{api.number}", absent=("正在回复",), timeout=35)
            assert api.result["live_status"]["changed"] is False
            assert lab.board("alpha") == before
            assert secretary("matters", project="beta")["matters"][0]["state"] == "review"
            print("M68 E5 briefing settings, subscriptions, share consent, scope, drift and receipt passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-e5-") as root:
        exercise(Lab(Path(root)))
