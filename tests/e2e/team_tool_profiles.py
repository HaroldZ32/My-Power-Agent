"""Real service logins to test-only HTTP endpoints. No personal account needed."""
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
from roadmap_lab import Lab, nonce


class Services(Model):
    def do_POST(self):
        api = self.server
        try:
            req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert api.secret in str(self.headers) or api.secret in self.path
            api.posts += 1
            assert api.posts < 55
            reply = self.route(api, req)
        except (AssertionError, ValueError, KeyError, StopIteration) as e:
            api.error = type(e).__name__ + " at line " + str(e.__traceback__.tb_lineno)
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(reply.encode())))
        self.end_headers()
        self.wfile.write(reply.encode())

    @staticmethod
    def route(api, req):
        kind = api.kind
        tools = req.get("tools", [])
        if kind == "codex":
            for item in req.get("input", []):
                if item.get("type") == "tool_search_output":
                    tools.extend(item.get("tools", []))
            if "secretary_team" not in str(tools) and any(t.get("type") == "tool_search" for t in tools):
                return codex_events("tool_search", "").replace("whoami", "secretary_team whoami")
            turns = [i["output"] for i in req.get("input", []) if i.get("type") == "function_call_output"]
        elif kind == "dsh":
            turns = [r["content"] for m in req["messages"] if isinstance(m["content"], list)
                     for r in m["content"] if r.get("type") == "tool_result"]
        elif kind == "pi":
            turns = [m["content"] for m in req["messages"] if m["role"] == "tool"]
        else:
            turns = [p["functionResponse"] for m in req["contents"] for p in m["parts"]
                     if "functionResponse" in p]
        tool = None
        args = {}
        if tools:
            advertised = str(req) if kind == "agy" else str(tools)
            assert "whoami" in advertised and "secretary_team" in advertised
            if not turns:
                tool = "whoami"
            elif "agent_id" in str(turns[-1]) and api.owner in str(turns[-1]):
                assert "secretary" in str(turns[-1])
                api.calls += 1
                tool, args = "secretary_team", {"view": api.query}
            else:
                proof = str(turns[-1])
                if api.permit:
                    if api.query == "roster":
                        assert "Seat8161" in proof and "leader" in proof and "identity" not in proof
                    else:
                        assert api.query in proof and "observed_ms" in proof and "lines" in proof and "identity" not in proof
                    api.checked += 1
                else:
                    assert "service_operation_denied" in proof and "Seat8161" not in proof
                    api.denied += 1
        text = "Acknowledged."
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
            return pi_events(dict(name=name, args=args) if name else None, text)
        body = dsh_events(name, text, req["model"])
        if args:
            body = body.replace("tool_1", "tool_2").replace('"partial_json": "{}"',
                        '"partial_json": ' + json.dumps(json.dumps(args)))
        return body


def exercise(home, kind):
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
        api.RequestHandlerClass = Services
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
        lab.write(action="join", agent="8161", harness="pi")
        lab.write(action="leader", agent="8161")
        lab.profile("reader")
        lab.service("secretary", "reader")
        status = lab.api("secretary", action="status")
        api.owner = status["agent_id"]
        before = lab.board()
        for scope, api.query, api.permit in (("none", "roster", False), ("team", "roster", True),
                                           ("team", "progress", False), ("project", "progress", True)):
            permission = {"team_read": True} if scope != "none" else {}
            if scope == "project":
                permission["project_read"] = True
            reply = lab.api("conversation", action="chat", text="Check today's roll call.", project="a",
                            expected_instance=before["instance"], expected_policy_version=status["version"],
                            use_host=True, request_id=nonce(), **permission)
            assert not api.error, api.error
            assert reply["status"] == "done" and "Acknowledged" in reply["summary"], reply.get("reason")
        assert (api.calls, api.checked, api.denied) == (4, 2, 2), (api.calls, api.checked, api.denied)
        assert before == lab.board()
        print(kind, "whoami x4, team and project reads separately denied and permitted, board unchanged", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    with tempfile.TemporaryDirectory(prefix="team-") as work:
        exercise(Path(work), parser.parse_args().kind)
