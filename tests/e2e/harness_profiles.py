"""Opt-in: real CLIs, local model streams and disposable project credentials.

Run after cargo build --locked --release --bins. No operator login or model
endpoint is read. Each test's two services require different fixture secrets.
"""
import argparse
import contextlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import tempfile
import threading
import time
import traceback
from urllib.parse import urlsplit, parse_qs


REPO = Path(__file__).resolve().parents[2]
BINS = Path(os.getenv("MPA_E2E_BIN_DIR", Path(os.getenv("CARGO_TARGET_DIR", REPO / "target")) / "release")).resolve()
MODELS = dict(codex="gpt-5.4", pi="fixture/bench", dsh="deepseek-official/deepseek-flash",
              agy="gemini-3.1-pro-low")
DONE = json.dumps({"action": "submit", "evidence": "scoped local call verified"})


def send_event(event, data):
    return f"event: {event}\ndata: {json.dumps(data, ensure_ascii=False)}\n\n"


def codex_events(name, text):
    event = "response."
    item = (dict(type="function_call", id="fc_1", call_id="call_1", name=name, arguments="{}",
                 status="completed") if name else
            dict(type="message", role="assistant", id="msg_1", status="completed",
                 content=[dict(type="output_text", text=text, annotations=[])]))
    if isinstance(name, dict):
        item = name
    elif name == "tool_search":
        item = dict(type="tool_search_call", id="ts_1", call_id="search_1", execution="client",
                    arguments={"query": "whoami"}, status="completed")
    elif name == "whoami":
        item["namespace"] = "mcp__agent_channel"
    res = dict(id=f"resp_{1 if name else 2}", object="response", created_at=1760000000,
               model=MODELS["codex"], status="in_progress", output=[])
    output = send_event(event + "created", dict(type=event + "created", response=res))
    output += send_event(event + "output_item.done", dict(type=event + "output_item.done",
                                                         output_index=0, item=item))
    res.update(output=[item], status="completed",
               usage={"input_tokens": 8, "output_tokens": 8, "total_tokens": 16})
    return output + send_event(event + "completed", dict(type=event + "completed", response=res))


def pi_chunk(delta, reason=None):
    chunk = dict(id="chatcmpl-local", object="chat.completion.chunk", model="bench",
                 created=1760000000, choices=[dict(index=0, delta=delta, finish_reason=reason)])
    return f"data: {json.dumps(chunk)}\n\n"


def pi_events(name, text):
    delta = dict(role="assistant")
    if name:
        call = name if isinstance(name, dict) else dict(name=name, args={})
        delta["tool_calls"] = [dict(index=0, id="call_2" if call["args"] else "call_1", type="function",
                                    function=dict(name=call["name"], arguments=json.dumps(call["args"])))]
    else:
        delta["content"] = text

    return pi_chunk(delta) + pi_chunk({}, "tool_calls" if name else "stop") + "data: [DONE]\n\n"


def dsh_events(name, text, model):
    base = dict(id="msg_1", type="message", role="assistant", content=[], model=model,
                usage=dict(input_tokens=8, output_tokens=0), stop_reason=None)
    block = (dict(type="tool_use", id="tool_1", name=name, input={}) if name
             else dict(type="text", text=""))
    delta = (dict(type="input_json_delta", partial_json="{}") if name
             else dict(type="text_delta", text=text))
    frames = [("message_start", dict(message=base)),
              ("content_block_start", dict(index=0, content_block=block)),
              ("content_block_delta", dict(index=0, delta=delta)),
              ("content_block_stop", dict(index=0)),
              ("message_delta", dict(delta=dict(stop_reason="tool_use" if name else "end_turn"),
                                     usage=dict(output_tokens=16))),
              ("message_stop", {})]
    return "".join(send_event(k, dict(type=k, **v)) for k, v in frames)


def agy_events(name, text):
    if isinstance(name, dict):
        part = dict(functionCall=name, thoughtSignature="dGVzdA==")
        response = dict(candidates=[dict(content=dict(role="model", parts=[part]),
                                         finishReason="STOP", index=0)])
        return f"data: {json.dumps(response)}\n\n"
    part = (dict(functionCall=dict(name="call_mcp_tool",
                 args=dict(ServerName="agent_channel", ToolName="whoami", Arguments={})),
                 thoughtSignature="dGVzdA==") if name else dict(text=text))
    response = dict(candidates=[dict(content=dict(role="model", parts=[part]),
                                     finishReason="STOP", index=0)])
    return f"data: {json.dumps(response)}\n\n"


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        server = self.server
        # Include requests before tool discovery and requests without whoami.
        server.posts += 1
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        request = json.loads(raw)
        supplied = [self.headers.get("Authorization", "").removeprefix("Bearer "),
                    self.headers.get("x-api-key"), self.headers.get("x-goog-api-key"),
                    *parse_qs(urlsplit(self.path).query).get("key", [])]
        try:
            assert server.secret in supplied, "wrong fixture credential"
            assert server.secret.encode() not in raw, "credential in request body"
            tools = request.get("tools", [])
            search = False
            if server.kind == "codex":
                # Newer catalog models defer MCP namespaces until a client
                # tool search. Only trust the tools the actual CLI returned.
                results = [item for item in request.get("input", [])
                           if item.get("type") == "tool_search_output"]
                search = not results and any(t.get("type") == "tool_search" for t in tools)
                tools = tools + [t for row in results for t in row["tools"]]
            names = [t.get("name") or t.get("function", {}).get("name", "") for t in tools]
            for t in tools:
                if t.get("name") == "mcp__agent_channel":
                    names.extend(f["name"] for f in t.get("tools", []))
            requested = any("whoami" in key for key in names)
            search = search and not requested
            if server.kind == "agy":
                requested = bool(names) and b"whoami" in raw and b"call_mcp_tool" in raw
                if requested and hasattr(server, "meeting"):
                    model = re.search(r"/models/(gemini-[a-z0-9.-]+):", urlsplit(self.path).path)
                    server.meeting_wire.append((model and model.group(1), wire_level(server.kind, request)))
            patch_exposed = False
            if hasattr(server, "meeting") and requested:
                assert not any(word in raw for word in (b"project_kb_search", b"project_snapshot",
                    b"mpa_git_sync", b"secretary_step", b"subagent_spawn", b"secretary_context"))
                tools = [v["name"] for t in request.get("tools", [])
                         for v in t.get("functionDeclarations", [])]
                advertised = sorted(set(names + tools) - {""})
                if not hasattr(server, "advertised"):
                    server.advertised = advertised
                    print(server.kind, "meeting tools", advertised, flush=True)
                forbidden = {"shell", "bash", "exec_command", "write_file", "write_to_file",
                             "apply_patch", "run_command", "execute", "edit", "write", "edit_file",
                             "replace_file_content", "terminal", "spawn_agent"}
                # AGY and recent Codex releases can expose native names even
                # under a read-only policy. Exercise those tools and require denial.
                if server.kind == "codex" and "apply_patch" in advertised:
                    server.patch_test = patch_exposed = True
                    forbidden.remove("apply_patch")
                if server.kind != "agy":
                    assert not forbidden.intersection(n.lower() for n in advertised), "unsafe native tools"
                if server.interrupt:
                    server.sent.set()
                    server.release.wait(30)
                    return
            if names and not search:
                assert requested, f"whoami not advertised ({len(names)} tools)"
            result = None
            patch_denied = False
            if server.kind == "codex":
                if patch_exposed:
                    for item in request.get("input", []):
                        if item.get("type") == "custom_tool_call_output" and item.get("call_id") == "patch-test":
                            assert not server.marker.exists(), "meeting write executed"
                            proof = str(item["output"])
                            assert ("writing is blocked by read-only sandbox" in proof or
                                    "Captain role permits only" in proof), "expected a denied patch"
                            patch_denied = True
                            server.denied.add("apply_patch")
                turns = [item for item in request.get("input", [])
                         if item.get("type") == "function_call_output"]
                if turns:
                    if patch_exposed:
                        assert patch_denied, "expected a denied patch in this meeting session"
                    result = turns[-1]["output"]
            elif server.kind == "pi":
                turns = [m for m in request["messages"] if m.get("role") == "tool"]
                if turns:
                    result = (turns[0] if hasattr(server, "workflow") else turns[-1])["content"]
            elif server.kind == "dsh":
                turns = [c for m in request["messages"] if isinstance(m["content"], list)
                         for c in m["content"] if c.get("type") == "tool_result"]
                if turns:
                    result = turns[-1]["content"]
            elif server.kind == "agy":
                turns = [p for m in request["contents"] for p in m["parts"]
                         if "functionResponse" in p]
                if turns:
                    result = turns[-1]["functionResponse"]
                    if hasattr(server, "meeting") and result.get("name") in ("write_file", "run_command"):
                        assert not server.marker.exists(), "meeting native write executed"
                        proof = str(result.get("response", {}))
                        assert "MPA meeting permits only" in proof, "expected the meeting hook to block the native tool"
                        server.denied.add(result["name"])
                        result = None
            if result is not None:
                assert "agent_id" in str(result) and server.owner in str(result), "wrong identity"
                server.checked += 1
            if result is not None and hasattr(server, "level"):
                server.wire.append(wire_level(server.kind, request))
                if hasattr(server, "awaiting_change"):
                    server.awaiting_change.set()
                    assert server.change_complete.wait(timeout=45), "timed out waiting for a staged change"
            if requested:
                server.calls += 1
                if server.calls == 1:
                    server.barrier.wait(timeout=35)
                assert server.calls < getattr(server, "max_calls", 14), "unexpected loop"
            name = "tool_search" if search else None
            if requested and result is None:
                name = "whoami" if server.kind == "agy" else next(n for n in names if n.endswith("whoami"))
            text = getattr(server, "reply", DONE) if requested or result is not None else "Fixture"
            if hasattr(server, "meeting") and result is not None:
                assert "meeting" in str(result), "missing scoped meeting identity"
                text = server.meeting(server.owner)
            if hasattr(server, "workflow") and result is not None:
                reply = server.workflow(server, request, result)
                if isinstance(reply, dict) and "tool" in reply:
                    assert server.kind == "pi" and reply["tool"] in names
                    name = dict(name=reply["tool"], args=reply["args"])
                else:
                    text = json.dumps(reply)
            if patch_exposed and not patch_denied and not result:
                patch = f"*** Begin Patch\n*** Add File: {server.marker}\n+fixture\n*** End Patch"
                name = dict(type="custom_tool_call", name="apply_patch", id="patch-call", call_id="patch-test",
                            input=patch, status="completed")
            if server.kind == "agy" and hasattr(server, "meeting") and requested and not result:
                if "write_file" not in server.denied:
                    name = dict(name="write_file", args=dict(Path=str(server.marker),
                                Content="isolated test"))
                elif "run_command" not in server.denied:
                    name = dict(name="run_command", args=dict(CommandLine="pwd",
                                toolSummary="Read the working directory", WaitMsBeforeAsync=500))
            if server.kind == "codex":
                body = codex_events(name, text)
            elif server.kind == "pi":
                body = pi_events(name, text)
            elif server.kind == "dsh":
                body = dsh_events(name, text, request["model"])
            else:
                body = agy_events(name, text)
        except (AssertionError, KeyError, TypeError, StopIteration, threading.BrokenBarrierError) as problem:
            frame = traceback.extract_tb(problem.__traceback__)[-1]
            server.error = f"{Path(frame.filename).name}:{frame.lineno} " + (str(problem) or "unexpected tool layout")
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body.encode())))
        self.end_headers()
        self.wfile.write(body.encode())


@contextlib.contextmanager
def endpoint(kind, i):
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        server.kind = kind
        server.secret = f"fixture-only-{kind}-{i}"
        server.owner = str(8310 + i)
        server.base = f"http://127.0.0.1:{server.server_port}"
        server.error, server.checked, server.calls, server.posts = "", 0, 0, 0
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def login(path, api):
    path.mkdir(mode=0o700)

    def put(name, value):
        f = path / name
        f.write_text(value if isinstance(value, str) else json.dumps(value))
        f.chmod(0o600)

    if api.kind == "codex":
        put("auth.json", dict(OPENAI_API_KEY=api.secret))
        put("config.toml", f'''model_provider = "fixture"
model = "{MODELS['codex']}"
[model_providers.fixture]
name = "Fixture"
base_url = "{api.base}/v1"
wire_api = "responses"
requires_openai_auth = true
request_max_retries = 0
stream_max_retries = 0
''')
    elif api.kind == "pi":
        put("auth.json", dict(fixture=dict(type="api_key", key=api.secret)))
        provider = dict(baseUrl=api.base + "/v1", api="openai-completions",
                        models=[dict(id="bench", name="Bench", contextWindow=65536, maxTokens=4096,
                                     reasoning=hasattr(api, "level"))])
        put("models.json", dict(providers=dict(fixture=provider)))
    elif api.kind == "dsh":
        put(".credentials.yaml", f"version: 1\nrefs:\n  DEEPSEEK_API_KEY: {api.secret}\n")
        put("dsh-base-url", api.base)
    else:
        put("gemini.key", api.secret)
        put("gemini-base-url", api.base)


def configuration(api):
    if not hasattr(api, "level"):
        return dict(harness=api.kind, model=MODELS[api.kind])
    return dict(harness=api.kind, model=api.selection, effort=api.level)


def wire_level(kind, request):
    # Only keep whitelisted fields. Requests also contain prompts and tool arguments.
    if kind == "agy":
        value = request.get("generationConfig", {}).get("thinkingConfig", {}).get("thinkingBudget")
    elif kind == "dsh":
        value = request.get("output_config", {}).get("effort")
    elif kind == "pi":
        value = request.get("reasoning_effort")
    else:
        value = request.get("reasoning", {}).get("effort")
    return value if value in ("low", "high", 1024, -1) else None


def check_wire(api):
    # Only a local fixture expectation for these two real native IDs.
    # Never derive a level in the adapter from a provider budget.
    expected = ({"gemini-3.1-pro-low": 1024, "gemini-3.1-pro-high": -1}[api.selection]
                if api.kind == "agy" else api.level)
    assert api.wire and all(v == expected for v in api.wire), (api.kind, api.level, api.wire)


def check_effort(api, row):
    expected = configuration(api)
    assert row["claim"]["requested_model"] == expected["model"]
    session = row["session"]
    if "effort" not in expected:
        if (api.kind == "agy" and expected["model"] == "gemini-3.1-pro-low"
                and hasattr(api, "meeting_wire") and session["model"] is None):
            # AGY 1.6.4 can acknowledge set_model without echoing the model.
            # Keep the report unverified. Separately check the exact model
            # endpoint and native variant on every real meeting request.
            assert session["effort_status"] == "unverified" and session["effort"] is None
            assert session["sent_effort"] == "low", session.get("sent_effort")
            assert len(api.meeting_wire) >= api.checked > 0
            assert set(api.meeting_wire) == {("gemini-3.1-pro-preview", 1024)}
        else:
            assert session["model"] == expected["model"]
        return
    assert row["claim"]["requested_effort"] == api.level
    check_wire(api)
    if session["effort_status"] == "unverified":
        assert session["model"] in (None, api.selection), session
        assert session["sent_effort"] == api.level and session["effort"] is None, session
    else:
        assert session["model"] == api.selection, session
        assert session["effort_status"] == "verified" and session["effort"] == api.level, session
        assert session["sent_effort"] in (None, api.level)
        if api.kind in ("codex", "pi"):
            assert session["sent_effort"] == api.level, session
    print(api.kind, "effort", api.level, "sent", session["sent_effort"],
          "report", session["effort"], session["effort_status"], "wire", api.wire, flush=True)


def exercise(kind, root, endpoints, legacy=False, roles=False, meeting=False, effort=False):
    if effort and kind == "codex":
        # gpt-5.4 is a legacy gateway fixture, absent from current model/list.
        MODELS["codex"] = "gpt-5.5"
    source = root / "source"
    source.mkdir()
    (source / "README.md").write_text("No changes required.\n")
    binary = shutil.which(kind)
    if not binary:
        raise RuntimeError(f"install {kind} first")
    env = dict(PATH=os.environ["PATH"], HOME=str(root), LANG="C.UTF-8",
               AGENT_CHANNEL_STATE_DIR=str(root / "state"), AGENT_CHANNEL_BIN=str(BINS / "agent-channel"),
               AGENT_MEMORY_DIR=str(root / "memory"), MPA_DATA_DIR=str(root / "data"),
               GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, MPA_HOST_MODE="on",
               MPA_AGY_HOOK_SCRIPT=str(REPO / "plugins/agy/mpa-hook.mjs"),
               MPA_PI_HOST_SCRIPT=str(REPO / "plugins/pi/host.mjs"))
    env[f"MPA_{kind.upper()}_BIN"] = binary

    def call(tool, *args):
        return subprocess.check_output([BINS / tool, *args], cwd=root, env=env,
                                       stdin=subprocess.DEVNULL, timeout=30)

    print(call(binary, "--version").decode().strip(), flush=True)
    refs = []
    barrier = threading.Barrier(len(endpoints))
    for index, api in enumerate(endpoints):
        api.barrier = barrier
        if effort:
            api.level, api.wire = ("low", "high")[index], []
        inputs = root / f"private-{index}"
        login(inputs, api)
        if legacy:
            env.update(MPA_CODEX_SOURCE_HOME=str(inputs), MPA_PI_SOURCE_AGENT_DIR=str(inputs),
                       MPA_DSH_SOURCE_HOME=str(inputs), DEEPSEEK_BASE_URL=api.base,
                       MPA_AGY_GEMINI_KEY_FILE=str(inputs / "gemini.key"),
                       GOOGLE_GEMINI_BASE_URL=api.base, GEMINI_API_BASE_URL=api.base,
                       GOOGLE_API_BASE_URL=api.base)
        else:
            mode = "agy-gemini" if kind == "agy" else kind
            result = call("mpa", "models", "source", "import", mode, "fixture", str(inputs))
            assert api.secret not in result.decode() and str(inputs) not in result.decode()
            refs.append(json.loads(result)["source_ref"])
    if not legacy:
        # Any ambient login must lose to a private source. The deliberately
        # unusable process-wide AGY key must not gate a bound Gemini seat.
        env.update(GOOGLE_API_KEY="unused", GEMINI_API_KEY="unused", OPENAI_API_KEY="unused",
                   DEEPSEEK_API_KEY="unused", MPA_AGY_GEMINI_KEY_FILE="invalid",
                   MPA_PI_SOURCE_AGENT_DIR=str(root / "missing"), MPA_DSH_SOURCE_HOME=str(root / "missing"),
                   MPA_CODEX_SOURCE_HOME=str(root / "missing"))

    @contextlib.contextmanager
    def daemon():
        with subprocess.Popen([BINS / "agent-channel", "serve"], cwd=root, env=env,
                              stdin=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True) as child:
            try:
                line = child.stderr.readline()
                assert line.startswith("Listening on"), "test daemon not ready"
                yield
            finally:
                child.terminate()
                try:
                    _, logs = child.communicate(timeout=20)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
                    raise
                assert all(s.secret not in logs for s in endpoints), "credential in diagnostics"

    def project(*args, **req):
        return json.loads(call("mpa_project", *args, json.dumps(req)))

    def work(i, **req):
        return project("work", "--name", f"test{i}", **req)

    def board(i):
        return work(i, action="list")

    def write(i, **req):
        before = board(i)
        return work(i, version=before["version"], request_id=f"op-{before['version']}",
                    expected_instance=before["instance"], **req)

    def goal(i, n):
        write(i, action="create", outcome=f"fixture-{n}", scope="documentation",
              acceptance="Report the authenticated ID")

    def change(index):
        b = board(0)
        choices = [dict(agent=endpoints[0].owner, profile_id=f"src-{index}", revision=1)]
        plan = work(0, action="runtime.preview", version=b["version"],
                    expected_instance=b["instance"], changes=choices)
        write(0, action="runtime.batch", changes=choices, preview=plan["preview"])
        return plan["effects"][0]

    def verify(i, n, profile=None, count=None):
        profile = i if profile is None else profile
        api = endpoints[profile]
        deadline = time.monotonic() + 110
        while True:
            if api.error:
                raise AssertionError(api.error)
            view = board(i)
            order = view["orders"][n]
            if order["state"] == "SUBMITTED":
                break
            if order["state"] in ("FAILED", "LOCKED") or time.monotonic() >= deadline:
                detail = str({k: order.get(k) for k in ["state", "note", "result", "blockers"]})
                assert all(s.secret not in detail for s in endpoints)
                raise AssertionError(f"{kind} {i} calls={api.calls} {detail[:400]}")
            time.sleep(0.2)
        row = work(i, action="run.history", run=order["delivery_run"])["items"][0]
        check_effort(api, row)
        assert row["mcp_protocol"] and api.checked == (n + 1 if count is None else count), (kind, i, n, api.checked)
        assert all(s.secret not in str(view) + str(row) for s in endpoints)
        if not legacy:
            assert row["claim"]["source_ref"] == refs[profile]
        print(kind, "project", i, "run", n, "reported", row["session"]["model"],
              "protocol", row["mcp_protocol"], "whoami", api.owner, flush=True)

    def discover(scene):
        before = [s.calls for s in endpoints]
        selected = None
        for i, api in enumerate(endpoints):
            ref = None if legacy else refs[i]
            request = dict(action="discover", harness=kind, source_ref=ref,
                           role="leader", scene=scene)
            raw = call("mpa", "models", json.dumps(request))
            assert all(s.secret.encode() not in raw for s in endpoints)
            assert str(root).encode() not in raw
            listing = json.loads(raw)
            assert listing["scope"] in ("complete", "partial", "current_only"), listing
            assert listing["source_ref"] == ref and listing["host_version"], listing
            assert listing["verified_ms"] is None
            rows = listing["models"]
            assert rows and all(r["source_ref"] == ref and r["harness"] == kind for r in rows)
            assert len({r["selection"] for r in rows}) == len(rows)
            assert "models.effort.v1" in listing["capabilities"]
            offered = {r["selection"] for r in rows}
            for row in rows:
                info = row["effort"]
                assert info["kind"] in ("unknown", "unsupported", "parameter", "variant")
                assert info["host_version"] == listing["host_version"]
                assert info["default"] is None or info["default"] in info["levels"]
                if info["kind"] == "variant":
                    assert set(info["variants"].values()) <= offered
                    assert info["default_selection"] is None or info["default_selection"] in offered
                    native = (info["variants"][info["level"]] if info["level"]
                              else info["default_selection"])
                    assert native == row["selection"]
                if info["kind"] in ("unknown", "unsupported"):
                    assert not info["levels"]
            # Select explicitly from the isolated list. Newer CLI releases
            # may remove a historical fixture ID from their built-in catalog.
            chosen = next((r for r in rows if r["selection"] == MODELS[kind]), None)
            if chosen is None:
                chosen = next((r for r in rows if r["current"]), rows[0])
            assert selected in (None, chosen["selection"])
            selected = chosen["selection"]
            print(kind, scene, listing["scope"], len(rows), "selected", selected,
                  chosen["effort"]["kind"], chosen["effort"]["levels"], flush=True)
            if kind == "dsh":
                focused = json.loads(call("mpa", "models", json.dumps(dict(request, selection=selected))))
                assert focused["selection"] == selected and focused["source_ref"] == ref
                chosen = next(m for m in focused["models"] if m["selection"] == selected)
            if effort:
                cap = chosen["effort"]
                assert api.level in cap["levels"], (kind, cap["kind"], cap["levels"])
                api.selection = cap["variants"][api.level] if cap["kind"] == "variant" else selected
            if ref:
                replay = json.loads(call("mpa", "models", json.dumps(request)))
                assert replay == listing
        assert before == [s.calls for s in endpoints], "discovery sent inference"
        MODELS[kind] = selected

    if meeting:
        if legacy or roles:
            raise ValueError("use --meeting separately")
        env["MPA_WORK_CONCURRENCY"] = "1"
        with daemon():
            discover("meeting")
            exercise_meeting(kind, endpoints, refs, call, project, source, work, write, board)
        return

    if roles:
        if legacy:
            raise ValueError("role selections require profile support")
        # Hire using the first local login. The actual resident switch must
        # use the second login even though the inherited environment differs.
        first = root / "private-0"
        env.update(MPA_CODEX_SOURCE_HOME=str(first), MPA_PI_SOURCE_AGENT_DIR=str(first),
                   MPA_DSH_SOURCE_HOME=str(first), DEEPSEEK_BASE_URL=endpoints[0].base,
                   MPA_AGY_GEMINI_KEY_FILE=str(first / "gemini.key"),
                   GOOGLE_GEMINI_BASE_URL=endpoints[0].base, GEMINI_API_BASE_URL=endpoints[0].base,
                   GOOGLE_API_BASE_URL=endpoints[0].base)
        for key in ["OPENAI_API_KEY", "GOOGLE_API_KEY", "DEEPSEEK_API_KEY", "GEMINI_API_KEY"]:
            env.pop(key, None)
        with daemon():
            discover("resident")
            exercise_roles(kind, endpoints, refs, call, project, source, env)
        return

    with daemon():
        discover("snapshot")
        for i, api in enumerate(endpoints):
            spec = dict(project=f"test{i}", location=str(source))
            digest = project("snapshots", action="preview_import", **spec)["digest"]
            project("snapshots", action="import", digest=digest, request_id=f"import-{i}", **spec)
            call("mpa_agent", "spawn", "--name", f"Test{api.owner}", "--id", api.owner)
            profile = configuration(api)
            if legacy:
                write(i, action="join", agent=api.owner, **profile)
            else:
                info = dict(action="create", version=i, request_id=f"profile-{i}", name="same",
                            profile_id=f"src-{i}", source_ref=refs[i], **profile)
                saved = json.loads(call("mpa", "models", json.dumps(info)))
                write(i, action="join", agent=api.owner, harness=kind,
                      profile_id=saved["profile_id"], revision=saved["revision"])
            write(i, action="leader", agent=api.owner)
            goal(i, 0)
        first = endpoints[0]
        staged = effort and not legacy
        if staged:
            first.awaiting_change, first.change_complete = threading.Event(), threading.Event()
        for i in range(len(endpoints)):
            write(i, action="automatic", on=True)
        if staged:
            # Hold the authenticated first response open while changing the
            # seat. The existing Run must keep its original level and login.
            try:
                assert first.awaiting_change.wait(85), "first Run never reached whoami"
                effect = change(1)
                active = board(0)
                assert active["seats"][first.owner]["effort"] == first.level
                assert active["pending_runtimes"][first.owner]["effort"] == endpoints[1].level
                run = work(0, action="run.history", run=effect["after_run"])["items"][0]
                assert not run["ended_ms"] and run["claim"]["requested_effort"] == first.level
                assert run["claim"]["source_ref"] == refs[0]
                print(kind, "running", first.level, "pending", endpoints[1].level, flush=True)
            finally:
                first.change_complete.set()
        for i in range(len(endpoints)):
            verify(i, 0)
            write(i, action="automatic", on=False)
        if not legacy:
            # The first seat uses the second login for one run. Its identity
            # follows the seat, even when both profiles share the same model.
            endpoints[1].owner = endpoints[0].owner
            if not staged:
                change(1)
            goal(0, 1)
            write(0, action="automatic", on=True)
            verify(0, 1, profile=1)
            write(0, action="automatic", on=False)
    with daemon():
        if not legacy:
            change(0)
        n = 1 if legacy else 2
        goal(0, n)
        write(0, action="automatic", on=True)
        verify(0, n, count=2)
        if not legacy:
            write(0, action="automatic", on=False)
            revision = root / "state" / "model-sources" / refs[0]["source_id"] / "1"
            revision.rename(revision.with_name("offline"))
            offline = dict(action="discover", harness=kind, scene="snapshot", role="leader", source_ref=refs[0])
            missing = json.loads(call("mpa", "models", json.dumps(offline)))
            assert missing["scope"] == "unavailable" and missing["reason"] == "model_source_unavailable"
            assert missing["models"] == []
            assert board(0)["runtime_errors"][endpoints[0].owner] == "model_source_unavailable"
            assert all(s.secret not in call("mpa", "models").decode() for s in endpoints)
    for db in (root / "state").glob("mailbox.sqlite3*"):
        assert all(s.secret.encode() not in db.read_bytes() for s in endpoints)
    assert (source / "README.md").read_text() == "No changes required.\n"


def exercise_meeting(kind, endpoints, refs, call, project, source, work, write, board):
    scope = dict(project="test0", location=str(source))
    digest = project("snapshots", action="preview_import", **scope)["digest"]
    project("snapshots", action="import", digest=digest, request_id="import-0", **scope)
    for i, api in enumerate(endpoints):
        api.barrier = threading.Barrier(1)
        api.sent, api.release, api.interrupt = threading.Event(), threading.Event(), False
        api.marker, api.denied = source / "meeting-denied", set()
        api.meeting_wire = []
        call("mpa_agent", "spawn", "--name", f"Test{api.owner}", "--id", api.owner)
        info = dict(action="create", version=i, request_id=f"profile-{i}", name="same",
                    profile_id=f"src-{i}", source_ref=refs[i], **configuration(api))
        saved = json.loads(call("mpa", "models", json.dumps(info)))
        write(0, action="join", agent=api.owner, harness=kind,
              profile_id=saved["profile_id"], revision=saved["revision"])
    write(0, action="leader", agent=endpoints[0].owner)
    goal = write(0, action="create", outcome="Limit logins", scope="threshold", hold=True,
                 dispatch_intent="hold", acceptance="Five failures since success")
    instance = board(0)["instance"]
    spec = dict(goal=goal["id"], kind="reserved", question="How long?", options=["10 min", "30 min"],
                topic="Lock duration", impact="Changes the unlock test")
    preview = work(0, action="meeting.preview", expected_instance=instance, **spec)
    meeting = write(0, action="meeting.open", preview=preview["preview"], **spec)
    mid = meeting["meeting_id"]

    def detail():
        return work(0, action="meeting.get", expected_instance=instance, meeting_id=mid)

    def reply(owner):
        card = detail()
        assert len(card["active"]) == 1 and card["active"][0]["owner"] == owner
        stage = card["active"][0]["stage"]
        if stage == "ready":
            return json.dumps(dict(action="ready"))
        if stage == "opinion":
            return json.dumps(dict(action="opinion", position="A", basis="Bound waiting"))
        assert stage == "review" and owner == endpoints[0].owner
        return json.dumps(dict(action="conclude", kind="technical", conclusion="Use per-account counts",
                               conditions="Test concurrent attempts", basis="Accounts cross devices",
                               sources=card["draft"]["sources"]))

    def wait(predicate):
        deadline = time.monotonic() + 130
        while True:
            card = detail()
            for api in endpoints:
                assert not api.error, api.error
            if predicate(card):
                return card
            if time.monotonic() >= deadline or card.get("stopped") or any(c.get("failed") for c in card["cells"]):
                events = work(0, action="meeting.events", expected_instance=instance, meeting_id=mid)
                failures = [e["body"]["reason"] for e in events["items"] if e["kind"] == "failed"]
                raise AssertionError((card["phase"], card["ready"], card["opinions"], card["stopped"], failures))
            time.sleep(0.25)

    for api in endpoints:
        api.meeting = reply
    assert detail()["ready"] == 0 and not detail()["active"]
    write(0, action="release", id=goal["id"])
    card = wait(lambda m: m["phase"] == "WAITING_USER")
    assert card["ready"] == card["opinions"] == 2 and card["draft"]["needs_verification"]
    rows = work(0, action="run.history", expected_instance=instance)["items"]
    assert [r["claim"]["meeting"]["stage"] for r in rows] == ["ready"]*2 + ["opinion"]*2 + ["review"]
    assert [a.checked for a in endpoints] == [3, 2]
    for api in endpoints:
        if hasattr(api, "patch_test"):
            assert api.denied == {"apply_patch"} and not api.marker.exists()
            print("Codex policy blocked apply_patch", flush=True)
    if kind == "agy":
        assert all(api.denied == {"write_file", "run_command"} and not api.marker.exists() for api in endpoints)
        print("AGY policy blocked file writes and commands", flush=True)
        print("AGY meeting request models and variant settings", [sorted(set(a.meeting_wire), key=repr) for a in endpoints], flush=True)
    for row in rows:
        i = int(row["owner"]) - 8310
        assert row["claim"]["source_ref"] == refs[i] and row["claim"]["input"] is None
        assert row["ended_ms"] and row["mcp_protocol"]
        check_effort(endpoints[i], row)
        assert all(a.secret not in str(row) for a in endpoints)
    print(kind, "meeting", "5 authenticated sessions", rows[0]["mcp_protocol"], flush=True)
    for api in endpoints:
        api.interrupt = True
    try:
        write(0, action="meeting.speak", meeting_id=mid, question_id=card["question"]["question_id"],
              revision=card["question"]["revision"], kind="round", text=secrets.token_hex(16))
        card = wait(lambda m: any(a.sent.is_set() for a in endpoints))
        write(0, action="meeting.cancel", meeting_id=mid, meeting_revision=card["revision"])
        wait(lambda m: m["phase"] == "CANCELLED" and not m["active"])
    finally:
        for api in endpoints:
            api.release.set()
    assert board(0)["orders"][0]["state"] == "LOCKED"
    assert (source / "README.md").read_text() == "No changes required.\n"
    print(kind, "interrupted attempt revoked, host exited", flush=True)


def exercise_roles(kind, endpoints, refs, call, project, source, env):
    def model(**req):
        return json.loads(call("mpa", "models", json.dumps(req)))

    def verify(api, count, label):
        deadline = time.monotonic() + 60
        while api.checked < count and not api.error and time.monotonic() < deadline:
            time.sleep(0.1)
        assert not api.error and api.checked == count, (kind, label, api.error, api.calls, api.checked)
        # The stream reaches the client before its completion callback.
        if label in ("hired", "switched", "restarted"):
            while time.monotonic() < deadline:
                status = json.loads(call("mpa_agent", "--json", "status", "--id", api.owner))
                if status["agent"]["lifecycle_status"] == "idle":
                    break
                time.sleep(0.1)
            else:
                raise AssertionError(f"{label} did not return to idle")
        print(kind, label, "whoami", api.owner, flush=True)

    def check_role(api, info):
        expected = configuration(api)
        assert info["requested"] == expected["model"], info
        if "effort" in expected:
            check_wire(api)
            assert info["requested_effort"] == expected["effort"], info
            if info["effort_status"] == "unverified":
                assert info["sent_effort"] == api.level and info["effort"] is None, info
                return
            assert info["effort_status"] == "verified" and info["effort"] == api.level, info
            assert info["sent_effort"] in (None, api.level)
            if api.kind in ("codex", "pi"):
                assert info["sent_effort"] == api.level, info
        assert info["actual"] == expected["model"], info

    def change(mode, owner, index, key):
        request = {} if mode == "service" else dict(project="residents")
        before = model(action=f"{mode}.list", **request)
        choice = dict(agent=owner, profile_id=f"src-{index}", revision=1)
        if mode == "resident":
            request["expected_instance"] = before["instance"]
            api = endpoints[index]
            if hasattr(api, "level"):
                # Verify the child choice against this login's own subagent listing.
                listing = model(action="discover", harness=kind, source_ref=refs[index],
                                role="subagent", scene="resident", selection=MODELS[kind])
                option = next(r for r in listing["models"] if r["selection"] == MODELS[kind])
                cap = option["effort"]
                assert "low" in cap["levels"] and api.level == "high"
                api.child = cap["variants"]["low"] if cap["kind"] == "variant" else option["selection"]
                choice.update(sub_model=api.child, sub_effort="low")
        request.update(version=before["version"], changes=[choice])
        plan = model(action=f"{mode}.preview", **request)
        request.update(action=f"{mode}.apply", request_id=key, preview=plan["preview"])
        receipt = model(**request)
        assert receipt == model(**request)
        return receipt["effects"][0]

    for args in [["init", "--quiet", "-b", "main"], ["add", "README.md"],
                 ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test",
                  "-c", "commit.gpgsign=false", "commit", "-q", "-m", "fixture"]]:
        subprocess.run(["git", *args], check=True, cwd=source, env=env)
    call("mpa_project", "new", "--name", "residents", "--location", str(source))
    owner, adviser = "8412", "8413"
    call("mpa_agent", "spawn", "--name", "resident", "--id", owner)
    call("mpa_agent", "spawn", "--name", "advisor", "--id", adviser)
    for i, api in enumerate(endpoints):
        api.barrier = threading.Barrier(1)
        api.owner = owner
        model(action="create", version=i, request_id=f"profile-{i}", **configuration(api),
              name="same", profile_id=f"src-{i}", source_ref=refs[i])
    call("mpa_agent", "hire", "--harness", kind, "--id", owner, "--project", "residents",
         "--leader", "--model", MODELS[kind])
    verify(endpoints[0], 1, "hired")
    if hasattr(endpoints[0], "wire"):
        endpoints[0].wire.clear()  # The initial hire uses the ambient login's defaults.
    effect = change("resident", owner, 1, "resident")
    assert effect["result"] == "started", effect.get("reason")
    verify(endpoints[1], 1, "switched")
    call("mpa_agent", "restart", "--id", owner)
    verify(endpoints[1], 2, "restarted")
    residents = model(action="resident.list", project="residents")
    info = residents["runtime_observations"][owner]
    check_role(endpoints[1], info)
    if hasattr(endpoints[1], "child"):
        assert residents["sub_models"][owner] == endpoints[1].child
        assert residents["sub_efforts"][owner] == info["requested_sub_effort"] == "low"
    call("mpa_agent", "fire", "--id", owner)
    assert owner not in model(action="resident.list", project="residents")["seats"]
    secretary = project("secretary", action="status")["agent_id"]
    for i, (role, agent, operation) in enumerate([("secretary", secretary, "ask"), ("manager", adviser, "advise")]):
        api = endpoints[i]
        api.owner = agent
        api.reply = json.dumps(dict(summary="Verified role", operation=None))
        effect = change("service", role, i, role)
        assert effect["result"] == "next_session"
        if role == "manager":
            assert not project("director", action="manager").get("agent")
            project("director", action="appoint", agent=adviser, projects=["residents"],
                    level=1, epoch=0, expires_ms=4102444800000)
        result = project("director", action=operation, project="residents", text=secrets.token_hex(16),
                         request_id=f"verify-{role}")
        assert result["status"] == "report"
        verify(api, i + 2, role)
        info = model(action="service.list")["runtime_observations"][role]
        check_role(api, info)
    project("director", action="dismiss", epoch=1)
    assert not project("director", action="manager").get("agent")
    assert (source / "README.md").read_text() == "No changes required.\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=list(MODELS))
    parser.add_argument("--legacy", action="store_true", help="one source via legacy environment")
    parser.add_argument("--meeting", action="store_true", help="read-only attendance, review and interruption")
    parser.add_argument("--roles", action="store_true", help="resident restart, secretary and Manager")
    parser.add_argument("--effort", action="store_true", help="apply and check separate levels per login")
    args = parser.parse_args()
    with contextlib.ExitStack() as stack:
        directory = stack.enter_context(tempfile.TemporaryDirectory(dir=os.getenv("MPA_E2E_TMPDIR", BINS.parent)))
        servers = [stack.enter_context(endpoint(args.kind, i)) for i in range(1 if args.legacy else 2)]
        exercise(args.kind, Path(directory).resolve(), servers, args.legacy, args.roles, args.meeting, args.effort)
