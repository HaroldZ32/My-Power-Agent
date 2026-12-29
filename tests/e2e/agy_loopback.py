"""Opt-in AGY ACP smoke test with the real CLI, disposable identities and a local model."""
import concurrent.futures
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time


REPO = Path(__file__).resolve().parents[2]
BINS = Path(os.getenv("MPA_E2E_BIN_DIR", Path(os.getenv("CARGO_TARGET_DIR", REPO / "target")) / "release")).resolve()
LEAD, MEMBER = "671", "672"


def tool(name, **args):
    return {"functionCall": {"name": name, "args": args}, "thoughtSignature": "dGVzdA=="}


def mcp(name, **args):
    return tool("call_mcp_tool", ServerName="agent_channel", ToolName=name, Arguments=args)


class Model(BaseHTTPRequestHandler):
    """Only issue fixed local calls. No shell commands or paths from model input."""

    def log_message(self, *_args):
        pass

    def response(self, req):
        if not req.get("tools"):  # AGY also generates a title.
            return {"text": "Test"}
        run = self.server
        if run.stage == "cancel":
            run.entered.set()
            run.release.wait(timeout=20)
            return None
        results = [
            p["functionResponse"]["response"]["output"]
            for c in req["contents"] for p in c["parts"] if "functionResponse" in p
        ]
        n = len(results)
        # Dispatch can start while the secretary is still returning its receipt.
        # Identify calls by the role-specific toolset, never a global phase.
        is_secretary = "secretary_step" in json.dumps(req)
        if is_secretary:
            owner = run.secretary
        else:
            board = run.board()
            owner = board["active_runs"][0]["owner"]
            assert "project_snapshot" in json.dumps(req)
        run.calls.append((owner, n))
        if n == 0:
            return mcp("whoami")
        assert json.loads(results[0])["agent_id"] == owner
        if is_secretary:
            if n == 1:
                return mcp("secretary_context")
            step = json.loads(results[-1])
            if step.get("next"):
                assert n <= 4
                return mcp("secretary_step", step_id=step["next"]["id"])
            assert step["status"] == "done" and step["order_id"].startswith("WO-")
            return {"text": "Done"}

        files = list(run.work.glob("*/*/README.md"))
        assert len(files) == 1 and not (files[0].parent / ".git").exists()
        if n == 1:
            return mcp("project_snapshot", action="source")
        assert "root" in results[1]
        if owner == MEMBER:
            if n == 2:
                return tool("write_file", Path=str(files[0]), Content="tested\n", Append=True)
            assert n == 3 and files[0].read_text() == "original\ntested\n"
            reply = dict(action="submit", evidence="tested")
        elif len(board["orders"]) == 1:
            child = dict(action="create", owner=MEMBER, outcome="update", scope="docs",
                         acceptance="tested", write_paths=["README.md"])
            root_order = board["orders"][0]
            assert root_order["planning"] and root_order["dispatch_intent"] == "execute"
            assert root_order["bound_to_policy"] and root_order["write_paths"] == ["README.md"]
            plan = dict(scope="README.md", write_paths=["README.md"],
                        acceptance="append a tested line", verification="review the sealed README.md")
            reply = dict(action="wait", plan=plan, actions=[child], note="delegated")
        else:
            child = board["orders"][1]
            assert child["state"] == "SUBMITTED" and child["result"] == "tested"
            check = dict(action="accept", id=child["id"], note="reviewed")
            reply = dict(action="submit", actions=[check], evidence="verified")
        return {"text": json.dumps(reply)}

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        part = self.response(req)
        if part is None:
            return
        content = dict(role="model", parts=[part])
        payload = dict(candidates=[dict(content=content, finishReason="STOP", index=0)])
        body = b"data: " + json.dumps(payload).encode() + b"\n\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def exercise(root, api):
    base = f"http://127.0.0.1:{api.server_port}"
    executable = shutil.which("agy")
    if not executable:
        raise SystemExit("Install agy to run this optional check.")
    agy = str(Path(executable).absolute())
    key = root / "private-key"
    key.write_text("local-fixture-only\n")
    key.chmod(0o600)
    env = {
        "PATH": os.environ["PATH"], "HOME": str(root),
        "XDG_CONFIG_HOME": str(root / "config"), "XDG_DATA_HOME": str(root / "xdg"),
        "XDG_CACHE_HOME": str(root / "cache"), "LANG": "C.UTF-8",
        "AGENT_CHANNEL_STATE_DIR": str(root / "state"), "MPA_DATA_DIR": str(root / "data"),
        "AGENT_MEMORY_DIR": str(root / "memory"), "AGENT_CHANNEL_BIN": str(BINS / "agent-channel"),
        "MPA_AGY_BIN": agy, "MPA_AGY_GEMINI_KEY_FILE": str(key),
        "MPA_AGY_HOOK_SCRIPT": str(REPO / "plugins/agy/mpa-hook.mjs"),
        "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
        "NO_PROXY": "localhost,127.0.0.1", "HTTP_PROXY": base, "HTTPS_PROXY": base,
        "GOOGLE_GEMINI_BASE_URL": base, "GEMINI_API_BASE_URL": base, "GOOGLE_API_BASE_URL": base,
    }
    api.work = root / "data/snapshots/runs"
    api.calls, api.entered, api.release = [], threading.Event(), threading.Event()
    source = root / "src"
    source.mkdir()
    (source / "README.md").write_text("original\n")

    @contextmanager
    def daemon():
        with subprocess.Popen([BINS / "agent-channel", "serve"], cwd=root, env=env,
                              stderr=subprocess.PIPE, text=True) as child:
            try:
                assert child.stderr.readline().startswith("Listening on")
                yield
            finally:
                child.terminate()
                try:
                    child.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    child.kill()
                    raise

    def execute(binary, *args):
        return subprocess.check_output([BINS / binary, *args], cwd=root, env=env, timeout=35)

    def project(*args, **data):
        return json.loads(execute("mpa_project", *args, json.dumps(data, ensure_ascii=False)))

    def work(**data):
        return project("work", "--name", "snap", **data)

    def write(**data):
        version = api.board()["version"]
        return work(version=version, request_id=f"op-{version}", **data)

    def secretary(**data):
        return project("secretary", **data)

    api.board = lambda: work(action="list")
    profile = dict(harness="agy", model="gemini-3.1-pro-low")
    print(execute(agy, "--version").decode().strip())
    with daemon():
        spec = dict(project="snap", location=str(source))
        preview = project("snapshots", action="preview_import", **spec)
        for agent in (LEAD, MEMBER):
            execute("mpa_agent", "spawn", "--name", agent, "--id", agent)
        api.stage = "intake"
        api.secretary = secretary(action="status")["agent_id"]
        policy = dict(secretary=profile, roots={"snap": str(source)},
                      snapshots={"snap": dict(digest=preview["digest"], write_paths=["README.md"])},
                      team=[dict(agent=agent, **profile) for agent in (LEAD, MEMBER)],
                      allow=["import", "team", "create"])
        secretary(action="configure", policy=policy, version=0)
        take = dict(action="send", text="接管这个项目，让团队补文档。", request_id="take", use_host=True)
        pending = secretary(**take)
        assert pending["status"] == "confirm" and len(pending["personnel_changes"]) == 2
        intake = secretary(action="confirm",operation_id=pending["operation_id"],
                           version=pending["version"],approve=True)
        assert intake["status"] == "done", intake.get("reason")
        steps = intake["steps"]
        assert [s["action"] for s in steps] == ["import", "team", "create"]
        assert steps[2]["receipt"]["intake"]["snapshot_id"] == steps[0]["receipt"]["import_id"]
        assert [n for owner, n in api.calls if owner == api.secretary] == list(range(6))
        started = api.board()
        assert not started["automatic"] and not started["stopped"]
        assert started["orders"][0]["id"] == intake["order_id"]
        print("Verified hosted intake, team and goal", intake["order_id"])
        deadline = time.monotonic() + 90
        while True:
            orders = api.board()["orders"]
            assert all(o["state"] != "FAILED" for o in orders)
            if orders[0]["state"] == "SUBMITTED":
                break
            assert time.monotonic() < deadline, api.calls
            time.sleep(.2)
        write(action="automatic", on=False)
        assert api.board()["stopped"]
        assert len(orders) == 2 and not orders[0].get("planning")
        assert "README.md" in orders[0]["scope"].splitlines()
        assert "append a tested line" in orders[0]["acceptance"].splitlines()
        assert "review the sealed README.md" in orders[0]["acceptance"]
        assert orders[0]["write_paths"] == orders[1]["write_paths"] == ["README.md"]
        assert orders[1]["state"] == "ACCEPTED"
        run = work(action="snapshot.run", run=orders[1]["delivery_run"])
        assert run["seal"]["paths"] == ["README.md"]
        assert (source / "README.md").read_text() == "original\n"
        assert not (source / ".git").exists()
        work_calls = [(owner, n) for owner, n in api.calls if owner != api.secretary]
        assert work_calls == [(s, n) for s in (LEAD, MEMBER, LEAD)
                              for n in range(4 if s == MEMBER else 3)]
        assert len(api.calls) == 16
        print("Verified scoped tools, file collection and review", orders[1]["snapshot_id"])

        request = dict(action="send", text="snap 交办 补测试", request_id="task", use_host=True)
        receipt = secretary(**request)
        assert receipt["status"] == "done", receipt.get("reason")
        assert api.calls[16:] == [(api.secretary, n) for n in range(4)]

    with daemon():
        assert secretary(action="status")["agent_id"] == api.secretary
        assert secretary(**take) == intake
        assert secretary(**request) == receipt and len(api.calls) == 20
        api.stage = "cancel"
        with concurrent.futures.ThreadPoolExecutor(1) as pool:
            pending = pool.submit(secretary, **{**request, "request_id": "interrupt-me"})
            try:
                assert api.entered.wait(timeout=15)
                assert secretary(action="interrupt", request_id="interrupt-me")["interrupted"]
                assert pending.result(timeout=12)["reason"] == "service_interrupted"
            finally:
                api.release.set()
        after = api.board()
        assert len(after["orders"]) == 3 and not after["automatic"] and after["stopped"]
        assert after["orders"][1]["snapshot_id"] == orders[1]["snapshot_id"]
        print("Verified secretary identity, replay and interruption", receipt["order_id"])

    for pattern in ("*.sqlite3*", "mcp_config.json", ".mpa-runtime-state.json"):
        for path in root.rglob(pattern):
            if not path.is_symlink() and path.is_file():
                assert b"local-fixture-only" not in path.read_bytes(), path.name


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="agy-") as tmp:
        with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                exercise(Path(tmp).resolve(), server)
            finally:
                server.shutdown()
