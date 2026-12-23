"""V10. Real Codex app-server, disposable profile and a loopback Responses stream."""
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from harness_profiles import Model, codex_events
from personal_tools import say, turns
from roadmap_lab import Lab, REPO
from terminal_lab import Terminal


class Questions(Model):
    def do_POST(self):
        api = self.server
        assert self.headers.get("Authorization") == "Bearer " + api.secret
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        tools = {t.get("name") for t in req["tools"]}
        namespace = next((t["name"] for t in req["tools"] if t.get("name") == "message_user"
                          and any(f.get("name") == "request_user_input" for f in t["tools"])), None)
        assert not tools.intersection({"shell", "exec_command", "write_file", "spawn_agent"})
        api.posts += 1
        call = "fixture-questions"
        result = next((item for item in req["input"] if item["type"] == "function_call_output"
                       and item["call_id"] == call), None)
        if result is not None:
            api.outputs.append(result["output"])
            if getattr(api, "disabled", False):
                assert "unavailable" in str(result["output"]) and "answers" not in str(result["output"])
                raw = codex_events(None, "NO-NATIVE-INPUT")
            else:
                raw = codex_events(None, "CODEX-RETURN-" + str(len(api.outputs)))
        elif "request_user_input" not in tools and not namespace:
            raw = codex_events(None, "NO-NATIVE-INPUT")
        else:
            question = dict(id="pack", header="Package", question="Which package?",
                            options=[dict(label="One", description="First delivery"),
                                     dict(label="Two", description="Second delivery")])
            extra = dict(id="size", header="Format", question="Which format?",
                         options=[dict(label="Small", description="Short"),
                                  dict(label="Large", description="Long")])
            item = dict(type="function_call", name="request_user_input", id="fc_form", call_id=call,
                        arguments=json.dumps({"questions": [question, extra]}), status="completed")
            if namespace:
                item["namespace"] = namespace
            raw = codex_events(item, "")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(raw.encode())))
        self.end_headers()
        self.wfile.write(raw.encode())


def exercise(lab, disabled):
    lab.env["MPA_CODEX_HOOK_SCRIPT"] = str(REPO / "plugins/codex/hooks/mpa-hook.mjs")
    if disabled:
        lab.env["MPA_NATIVE_REQUESTS"] = "off"
    with ExitStack() as stack:
        api = lab.account(stack, "desk", "0", "codex")
        api.RequestHandlerClass, api.outputs, api.disabled = Questions, [], disabled
        stack.enter_context(lab.serve())
        lab.profile("desk")
        lab.service("secretary", "desk")
        with Terminal(lab).open("zh", 110, 33) as tty:
            say(tty, "QuestionTest")
            if disabled:
                tty.wait("NO-NATIVE-INPUT", absent=("正在回复",), timeout=25)
                assert api.posts == 1 + len(api.outputs) and not turns(lab)["pending"]
                print("Codex native input disabled, no prompts", api.posts, "posts")
                return
            tty.wait("Which package?", also=("宿主提问", "First delivery", "Second delivery"), timeout=25)
            first, = turns(lab)["pending"]
            assert first["native"] and not first["session_allowed"]
            tty.keys("2", "Enter")
            tty.wait("Which format?", also=("Short", "Long"))
            tty.keys("1", "Enter")
            tty.wait("CODEX-RETURN-1", absent=("正在回复",), timeout=25)
            assert len(api.outputs) == 1 and api.posts == 2 and not turns(lab)["pending"]
            print("Codex answer", api.outputs[0])
            result = json.loads(api.outputs[0])
            assert result["answers"] == {"pack": {"answers": ["Two"]}, "size": {"answers": ["Small"]}}
            say(tty, "CustomAnswer")
            tty.wait("Which package?", timeout=25)
            tty.keys("1", "Enter")
            tty.wait("Which format?", also=("自填答案",))
            tty.keys("e")
            tty.type("Just the chart")
            tty.keys("Enter")
            tty.wait("CODEX-RETURN-2", absent=("正在回复",), timeout=25)
            assert json.loads(api.outputs[1])["answers"]["size"] == {"answers": ["Just the chart"]}
            say(tty, "CancelTest")
            tty.wait("Which package?", timeout=25)
            tty.keys("x")
            tty.wait("未发送答案", absent=("正在回复", "宿主提问 ·"), timeout=25)
            item = turns(lab)["items"][-1]
            assert item["status"] == "interrupted" and item["reason"] == "native_input_cancelled"
            assert api.posts == 5 and len(api.outputs) == 2 and not turns(lab)["pending"]
            print("Codex cancellation interrupted the turn. No additional post or empty answer.")


if __name__ == "__main__":
    for disabled in (False, True):
        with tempfile.TemporaryDirectory(prefix="mpa-native-") as root:
            exercise(Lab(Path(root)), disabled)
