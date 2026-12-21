"""Opt-in loopback fixture for the real_subagent_effort Rust test."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
from urllib.parse import parse_qs, urlsplit

from harness_profiles import (REPO, Model, agy_events, check_wire, codex_events, dsh_events,
                              endpoint, login, pi_events, wire_level)


class Subagent(Model):
    def do_POST(self):
        api = self.server
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        request = json.loads(raw)
        supplied = [self.headers.get("Authorization", "").removeprefix("Bearer "),
                    self.headers.get("x-api-key"), self.headers.get("x-goog-api-key"),
                    *parse_qs(urlsplit(self.path).query).get("key", [])]
        try:
            assert api.secret in supplied and api.secret.encode() not in raw
            for group in request.get("tools", []):
                for tool in [group, *group.get("tools", []), *group.get("functionDeclarations", [])]:
                    name = tool.get("name") or tool.get("function", {}).get("name", "")
                    assert "whoami" not in name and name != "mcp__agent_channel"
                    assert not name.startswith("mcp__agent_channel__")
            # AGY can issue a background request without tools.
            if api.kind != "agy" or request.get("tools"):
                api.wire.append(wire_level(api.kind, request))
                if len(api.wire) == 1:
                    api.barrier.wait(timeout=35)
            if api.kind == "dsh":
                body = dsh_events(None, "Done", request["model"])
            else:
                build = {"codex": codex_events, "agy": agy_events, "pi": pi_events}
                body = build[api.kind](None, "Done")
        except (AssertionError, KeyError, TypeError, threading.BrokenBarrierError):
            api.error = "subagent isolation check failed"
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body.encode())))
        self.end_headers()
        self.wfile.write(body.encode())


def exercise(index, shorthand):
    with endpoint(kind, index) as api:
        api.RequestHandlerClass = Subagent
        api.level, api.wire, api.barrier = ("low", "high")[index], [], barrier
        api.selection = {
            "codex": "gpt-5.5", "dsh": "deepseek-official/deepseek-v4-flash",
            "pi": "fixture/bench", "agy": ("gemini-3.1-pro-low", "gemini-3.1-pro-high")[index],
        }[kind]
        root = Path.cwd() / f"sub-{index}-{int(shorthand)}"
        root.mkdir(mode=0o700)
        login(root / "login", api)
        model = api.selection + (":" + api.level if shorthand else "")
        fixture = dict(model=model, native=api.selection, owner=api.owner, level=api.level,
                       shorthand=shorthand)
        env = dict(HOME=str(root), PATH=os.environ["PATH"], LANG="C.UTF-8",
                   MPA_TEST_HOST=kind, MPA_TEST_FIXTURE=json.dumps(fixture),
                   MPA_PI_HOST_SCRIPT=str(REPO / "plugins/pi/host.mjs"),
                   MPA_AGY_HOOK_SCRIPT=str(REPO / "plugins/agy/mpa-hook.mjs"),
                   MPA_CODEX_HOOK_SCRIPT=str(REPO / "plugins/codex/hooks/mpa-hook.mjs"))
        env[f"MPA_{kind.upper()}_BIN"] = shutil.which(kind)
        subprocess.run([binary, "--ignored", "--exact", "real_subagent_effort"],
                       cwd=root, env=env, stdin=subprocess.DEVNULL, check=True, timeout=180)
        assert not api.error and len(api.wire) == 2, (api.error, api.wire)
        check_wire(api)
        print(kind, api.owner, model, api.level, "start + restart", api.wire, flush=True)


if __name__ == "__main__":
    kind, binary = sys.argv[1:]
    assert shutil.which(kind), f"Install {kind} first"
    with ThreadPoolExecutor(max_workers=2) as pool:
        for shorthand in ([False, True] if kind == "pi" else [False]):
            barrier = threading.Barrier(2)
            pending = [pool.submit(exercise, i, shorthand) for i in range(2)]
            for test in pending:
                test.result()
