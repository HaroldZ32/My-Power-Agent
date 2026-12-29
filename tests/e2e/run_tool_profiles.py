"""Work tools over real CLI transports and isolated, local model streams."""
import argparse
import contextlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading

from harness_profiles import (Model, MODELS, REPO, agy_events, codex_events, dsh_events,
                              endpoint, login, pi_events)
from roadmap_lab import Lab


class RunTools(Model):
    def do_POST(self):
        api = self.server
        try:
            req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert api.secret in str(self.headers) or api.secret in self.path
            api.posts += 1
            assert api.posts < getattr(api, "post_limit", 48)
            reply = self.route(api, req)
        except (AssertionError, ValueError, KeyError, StopIteration) as e:
            trace = e.__traceback__
            while trace.tb_next:
                trace = trace.tb_next
            api.error = f"{type(e).__name__} at {trace.tb_frame.f_code.co_name} line {trace.tb_lineno}"
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(reply.encode())))
        self.end_headers()
        self.write_events(reply.encode())

    def write_events(self, reply):
        self.wfile.write(reply)

    @staticmethod
    def route(api, req):
        kind = api.kind
        tools = req.get("tools", [])
        assistant = api.required == "project_context" and "unique-helper-turn" in str(req) and "Isolated a" in str(req) and "Read-only reader" in str(req)
        if assistant:
            assert not any(tool in str(tools) for tool in ["agent_channel__", "agent_channel_exec", "project_work", "whoami"])
            api.helper_turns += 1
            tools = []
        if kind == "codex":
            for item in req.get("input", []):
                if item.get("type") == "tool_search_output":
                    tools.extend(item.get("tools", []))
            if not assistant and api.required not in str(tools) and any(t.get("type") == "tool_search" for t in tools):
                return codex_events("tool_search", "").replace("whoami", api.required + " whoami")
            turns = [i["output"] for i in req.get("input", []) if i.get("type") == "function_call_output"]
        elif kind == "dsh":
            turns = [r["content"] for m in req["messages"] if isinstance(m["content"], list)
                     for r in m["content"] if r.get("type") == "tool_result"]
        elif kind == "pi":
            turns = [m["content"] for m in req["messages"] if m["role"] == "tool"]
        else:
            turns = [p["functionResponse"] for m in req["contents"] for p in m["parts"]
                     if "functionResponse" in p]
        tool, args, text = None, {}, "Fixture"
        if assistant:
            text = "isolated-helper-finding"
        elif tools:
            advertised = str(req) if kind == "agy" else str(tools)
            assert "whoami" in advertised and api.required in advertised, "missing tool"
            if not turns:
                tool = "whoami"
            else:
                assert "agent_id" in str(turns[0]) and api.owner in str(turns[0]), "wrong owner"
                api.checked += 1
                next_step = api.script(api, req, turns)
                if isinstance(next_step, tuple):
                    tool, args = next_step
                else:
                    text = json.dumps(next_step)
        index = len(turns) + 1
        if kind == "agy":
            call = dict(name="call_mcp_tool", args=dict(ServerName="agent_channel", ToolName=tool,
                                                        Arguments=args)) if tool else None
            return agy_events(call, text)
        if kind == "codex":
            if tool:
                n = len(turns)
                call = dict(type="function_call", id=f"fc_{n}", call_id=f"call_{n}", name=tool,
                            namespace="mcp__agent_channel", arguments=json.dumps(args), status="completed")
                return codex_events(call, "")
            return codex_events(None, text)
        names = [t.get("name") or t.get("function", {}).get("name", "") for t in tools]
        name = next(n for n in names if n.endswith(tool)) if tool else None
        if kind == "pi":
            return pi_events(dict(name=name, args=args) if name else None, text).replace(
                '"id": "call_2"', f'"id": "call_{index}"')
        body = dsh_events(name, text, req["model"])
        if args:
            body = body.replace("tool_1", f"tool_{index}").replace('"partial_json": "{}"',
                        '"partial_json": ' + json.dumps(json.dumps(args)))
        return body


def exercise(home, kind, required="project_candidate", script=None, expected_helpers=None):
    lab = Lab(home)
    cli = shutil.which(kind)
    assert cli, kind
    lab.env.update(MPA_AGY_HOOK_SCRIPT=str(REPO / "plugins/agy/mpa-hook.mjs"),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
    lab.env[f"MPA_{kind.upper()}_BIN"] = cli
    print(subprocess.check_output([cli, "--version"], env=lab.env, cwd=home, timeout=20).decode().strip(),
          flush=True)
    with contextlib.ExitStack() as stack:
        api = lab.apis["reader"] = stack.enter_context(endpoint(kind, 0))
        api.RequestHandlerClass = RunTools
        api.denied = 0
        api.barrier = threading.Barrier(1)
        folder = home / "private-reader"
        login(folder, api)
        mode = "agy-gemini" if kind == "agy" else kind
        lab.refs["reader"] = lab.cli("mpa", "models", "source", "import", mode, "reader",
                                     str(folder))["source_ref"]
        stack.enter_context(lab.serve())
        lab.new_project("a")
        lab.spawn("8161")
        lab.write(action="join", agent="8161", harness=kind)
        lab.write(action="leader", agent="8161")
        # DSH's excerpt-only ACP session advertises the native V4 ID.
        selection = "deepseek-official/deepseek-v4-flash" if expected_helpers and kind == "dsh" else None
        lab.profile("reader", model=selection)
        lab.batch([dict(agent="8161", profile_id="reader", revision=1)])
        api.script, api.required, api.owner = script or candidate, required, "8161"
        api.helper_turns = 0
        lab.write(action="create", scope="read", outcome="Inspect assigned source", acceptance="read",
                  dispatch_intent="execute", work_kind="read_only")
        board = lab.until(lab.board, lambda b: api.error or b["orders"][0]["state"] in
                           ("SUBMITTED", "FAILED", "WAITING"))
        assert not api.error, api.error
        assert board["orders"][0]["state"] == "SUBMITTED", board["orders"][0]["note"]
        if required == "project_work":
            assert api.sealed and board["orders"][0]["result"] == "interactive-only"
        assert api.checked >= 3, api.checked
        if expected_helpers is not None:
            assert api.helper_turns == expected_helpers, api.helper_turns
        print(kind, "authenticated whoami,", required, "permitted and denied", "helper calls", api.helper_turns, "requests", api.posts, flush=True)


def candidate(api, req, turns):
    if len(turns) == 1:
        return "project_candidate", dict(action="file", path="README.md")
    if len(turns) == 2:
        assert "Isolated a" in str(turns[-1]), str(turns[-1])[:220]
        return "project_candidate", dict(action="file", order_id="other-goal", path="README.md")
    assert "candidate_not_in_run" in str(turns[-1])
    return dict(action="submit", evidence="inspected pinned source and denied foreign source")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    with tempfile.TemporaryDirectory(prefix="work-") as work:
        exercise(Path(work), parser.parse_args().kind)
