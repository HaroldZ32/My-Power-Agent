"""V8/V10. Real ACP policies and a local tool-selecting model.
DSH normally trusts this server. A disposable policy asks the installed
runtime for a one-shot approval, using its real tool and ACP services.
"""
import argparse
import contextlib
import json
from pathlib import Path
import shutil
import tempfile

from harness_profiles import REPO, Model, endpoint, login, dsh_events, agy_events
from personal_tools import say, turns
from roadmap_lab import Lab
from terminal_lab import Terminal


class Directory(Model):
    def do_POST(self):
        api = self.server
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert api.secret in str(self.headers) or api.secret in self.path
        api.posts += 1
        assert api.posts <= 32
        if api.kind == "dsh":
            results = [r["content"] for m in req["messages"] if isinstance(m["content"], list)
                       for r in m["content"] if r.get("type") == "tool_result"]
            names = [t.get("name") for t in req.get("tools", [])]
        else:
            results = [r["functionResponse"] for m in req["contents"] for r in m["parts"]
                       if "functionResponse" in r]
            names = ["whoami", "chat_lookup"] if "whoami" in str(req) and "chat_lookup" in str(req) else []
        follow = api.case == "platform" and '"coordination"' in str(req) and '"verified"' in str(req) and "observed_ms" in str(req)
        name, args = None, {}
        if names and not follow:
            if not results:
                name = "whoami"
            elif len(results) == 1:
                assert api.owner in str(results[-1]) and "secretary" in str(results[-1])
                api.identities += 1
                view = "people" if api.case == "direct" else "coordination"
                name, args = "chat_lookup", dict(view=view)
            else:
                api.outcomes.append(str(results[-1]))
        text = "ACP-RESULT-" + api.case
        if api.kind == "dsh":
            tool = next(n for n in names if n.endswith(name)) if name else None
            body = dsh_events(tool, text, req["model"])
            if args:
                body = body.replace("tool_1", "tool_2").replace('"partial_json": "{}"',
                                    '"partial_json": ' + json.dumps(json.dumps(args)))
        else:
            call = dict(name="call_mcp_tool", args=dict(ServerName="agent_channel", ToolName=name,
                                                        Arguments=args)) if name else None
            body = agy_events(call, text)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body.encode())))
        self.end_headers()
        try:
            self.wfile.write(body.encode())
        except (BrokenPipeError, ConnectionResetError):
            # The host can be released immediately on a platform pause.
            pass


def policy(lab):
    patch = lab.home / "policy.patch.yml"
    patch.write_text((REPO / "plugins/dsh/captain.patch.yml").read_text())
    plugin = lab.home / "guard-plugin.mjs"
    guard = "ctx.tools.guard(createGuardFn(config));"
    source = (REPO / "plugins/dsh/guard-plugin.mjs").read_text()
    assert source.count(guard) == 1
    plugin.write_text(source.replace(guard, guard + """
  ctx.on("tools/pre-execute", async (exec, next) => {
    const gate = await next();
    if (gate.kind === "allow" && exec.name === "mcp__agent_channel__chat_lookup")
      return { kind: "ask", reason: "Confirm directory lookup" };
    return gate;
  });"""))
    lab.env["MPA_DSH_CAPTAIN_PATCH"] = str(patch)


def exercise(lab, kind, native):
    if kind == "dsh" and native:
        policy(lab)
    if kind == "agy" and not native:
        lab.env["MPA_NATIVE_REQUESTS"] = "off"
    lab.env["MPA_AGY_HOOK_SCRIPT"] = str(REPO / "plugins/agy/mpa-hook.mjs")
    lab.env[f"MPA_{kind.upper()}_BIN"] = shutil.which(kind)
    with contextlib.ExitStack() as stack:
        api = lab.apis["local"] = stack.enter_context(endpoint(kind, 0))
        api.RequestHandlerClass = Directory
        api.outcomes, api.identities = [], 0
        folder = lab.home / "source"
        login(folder, api)
        mode = "agy-gemini" if kind == "agy" else kind
        lab.refs["local"] = lab.cli("mpa", "models", "source", "import", mode, "local", str(folder))["source_ref"]
        stack.enter_context(lab.serve())
        lab.profile("local")
        lab.service("secretary", "local")
        api.owner = lab.api("secretary", action="status")["agent_id"]
        with Terminal(lab).open("zh", 112, 36) as tty:
            # First verify secretary direct directory view executes with zero native or platform prompts.
            api.case = "direct"
            say(tty, "Check staff directory")
            tty.wait("ACP-RESULT-direct", absent=("正在回复", "宿主许可", "读取许可"), timeout=30)
            assert not turns(lab)["pending"]
            assert len(api.outcomes) == 1 and "verified" in api.outcomes[0] and "org_summary" in api.outcomes[0]
            api.outcomes.clear()
            api.identities = 0
            if not native:
                api.case = "platform"
                say(tty, "Check coordination")
                tty.wait("读取许可", also=("允许一次",), absent=("宿主许可",), timeout=30)
                request, = turns(lab)["pending"]
                assert not request.get("native") and request["tool"] == "chat_lookup"
                assert request["resource"] == {"view": "coordination"}
                tty.keys("1", "Enter")
                tty.wait("ACP-RESULT-platform", absent=("正在回复", "读取许可"), timeout=30)
                assert not turns(lab)["pending"]
                print(kind, "direct directory zero prompt + platform-only restricted read and continuation", api.posts, "posts")
                return
            for api.case, action, state in [("once", ("1", "Enter"), "allowed_once"),
                                             ("cancel", ("x",), "cancelled"),
                                             ("deny", ("n",), "denied")]:
                say(tty, "Check coordination " + api.case)
                tty.wait("宿主许可", also=("允许一次", "拒绝", "chat_lookup", "资源冲突"),
                         absent=("本会话同范围允许",), timeout=30)
                request, = turns(lab)["pending"]
                assert request["native"] and not request["session_allowed"]
                assert request["resource"] == {"view": "coordination"}
                assert turns(lab)["items"][-1]["status"] == "generating"
                assert not request.get("used_by")
                before = len(api.outcomes)
                tty.keys(*action)
                # AGY completes a rejected call without another model post.
                stopped = kind == "agy" and api.case != "once"
                if stopped:
                    tty.wait("已中断", also=("未返回答复", "未重发"),
                             absent=("正在回复", "宿主许可", "答复未知"), timeout=30)
                    item = turns(lab)["items"][-1]
                    assert item["status"] == "interrupted", item.get("status")
                    assert item["reason"] == "empty_service_reply", item.get("reason")
                    assert item["starts"] == 1 and item["progress"]["stage"] == "reported"
                else:
                    tty.wait("ACP-RESULT-" + api.case, absent=("正在回复", "宿主许可"), timeout=30)
                receipt = lab.api("secretary", action="personal.request", id=request["id"])
                assert receipt["state"] == state and not turns(lab)["pending"]
                assert len(api.outcomes) == before + int(not stopped)
                if not stopped:
                    assert ("verified" in api.outcomes[-1]) == (api.case == "once")
                assert bool(receipt.get("used_by")) == (api.case == "once")
            assert api.identities == 3
            api.case = "again"
            say(tty, "Check coordination again")
            page = lab.until(lambda: turns(lab), lambda p: len(p["items"]) == 5 and
                             p["items"][-1]["status"] in ("done", "interrupted"), timeout=35)
            assert not page["pending"] and api.identities == 4
            assert sum("verified" in result for result in api.outcomes) == 1
            if kind == "dsh":
                assert page["items"][-1]["answer"] == "ACP-RESULT-again"
                assert len(api.outcomes) == 4
            else:
                assert page["items"][-1]["reason"] == "empty_service_reply" and len(api.outcomes) == 1
            print(kind, "direct directory zero prompt + ACP one prompt per restricted read, cancel, deny, no repeat",
                  api.posts, "posts", api.identities, "identities")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=["dsh", "agy"])
    args = parser.parse_args()
    for native in (True, False):
        with tempfile.TemporaryDirectory(prefix="ask-acp-") as home:
            exercise(Lab(Path(home), review_reads=True), args.kind, native)
