"""Isolated project, sockets and real harnesses for the M26–M28 checks."""
import contextlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import threading
import time
import uuid

from harness_profiles import BINS, MODELS, REPO, endpoint, login


def nonce():
    return uuid.uuid4().hex


class Local(http.client.HTTPConnection):
    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(15)
        self.sock.connect(str(self.host))


class Lab:
    def __init__(self, root, *, review_reads=False):
        self.home = root
        self.root = root
        self.apis = {}
        self.refs = {}
        self.env = dict(PATH=os.environ["PATH"], HOME=str(root), LANG="C.UTF-8",
                        GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                        AGENT_CHANNEL_BIN=str(BINS / "agent-channel"),
                        MPA_HOST_MODE="on", MPA_WORK_CONCURRENCY="1",
                        MPA_PI_HOST_SCRIPT=str(REPO / "plugins/pi/host.mjs"),
                        MPA_PI_SOURCE_AGENT_DIR=str(root / "missing"),
                        MPA_DSH_SOURCE_HOME=str(root / "missing"),
                        MPA_CODEX_SOURCE_HOME=str(root / "missing"))
        if review_reads:
            # Explicit compatibility coverage for scoped permission decisions.
            self.env["MPA_SECRETARY_REVIEW_READS"] = "1"
        self.roots(root)

    def roots(self, root):
        self.root = root
        self.env.update(AGENT_CHANNEL_STATE_DIR=str(root / "state"),
                        AGENT_MEMORY_DIR=str(root / "memory"), MPA_DATA_DIR=str(root / "data"))

    def invoke(self, *args, bins=BINS, fail=False, env=None, timeout=35):
        proc = subprocess.run([bins / args[0], *args[1:]], cwd=self.home,
                              env=env or self.env, stdin=subprocess.DEVNULL, capture_output=True,
                              timeout=timeout)
        if bool(proc.returncode) != fail:
            raise AssertionError((args[0], proc.returncode, proc.stderr.decode()[:260]))
        return proc.stdout if not fail else proc.stderr

    def cli(self, *args, **kw):
        return json.loads(self.invoke(*args, **kw))

    def request(self, path, data=None, *, token=None, code=200):
        if token is None:
            conn = Local(str(self.root / "state" / "admin.sock"))
            headers = {}
        else:
            conn = http.client.HTTPConnection(self.address, timeout=15)
            headers = {"Authorization": "Bearer " + token}
        try:
            headers["Content-Type"] = "application/json"
            conn.request("GET" if data is None else "POST", "/api/v1/" + path,
                         json.dumps(data) if data is not None else None, headers)
            res = conn.getresponse()
            raw = res.read()
            assert not any(api.secret.encode() in raw for api in self.apis.values())
            answer = json.loads(raw)
            assert res.status == code, (path, (data or {}).get("action"), res.status,
                                        answer.get("error"), answer.get("message"))
            return answer
        finally:
            conn.close()

    def work(self, project="a", **req):
        return self.request("projects/" + project + "/work", req)

    def board(self, project="a"):
        return self.work(project, action="list")

    def write(self, project="a", **req):
        b = self.board(project)
        return self.work(project, expected_instance=b["instance"], version=b["version"],
                         request_id=nonce(), **req)

    def api(self, path, **req):
        return self.request(path, req)

    def pair(self, label, *permissions):
        return self.api("conversation", project="a", action="pair", label=label,
                        permissions=["read", "meeting_read", *permissions])["token"]

    def batch(self, changes, project="a"):
        b = self.board(project)
        data = dict(expected_instance=b["instance"], version=b["version"], changes=changes)
        plan = self.work(project, action="runtime.preview", **data)
        assert len(plan["effects"]) == len(changes)
        req = dict(action="runtime.batch", request_id=nonce(), preview=plan["preview"], **data)
        r = self.work(project, **req)
        assert self.work(project, **req) == r
        return plan, req, r

    def service(self, role, profile, revision=1):
        status = self.api("models", action="service.list")
        req = dict(version=status["version"], changes=[dict(agent=role, profile_id=profile, revision=revision)])
        preview = self.api("models", action="service.preview", **req)
        self.api("models", action="service.apply", request_id=nonce(), preview=preview["preview"], **req)

    def account(self, stack, key, agent, kind):
        tool = shutil.which(kind)
        assert tool, "missing " + kind
        self.env[f"MPA_{kind.upper()}_BIN"] = tool
        api = self.apis[key] = stack.enter_context(endpoint(kind, len(self.apis)))
        api.owner, api.barrier, api.max_calls = agent, threading.Barrier(1), 100
        folder = self.home / ("private-" + key)
        login(folder, api)
        self.refs[key] = self.import_login(key)
        return api

    def import_login(self, key):
        api = self.apis[key]
        return self.cli("mpa", "models", "source", "import", api.kind, key,
                        str(self.home / ("private-" + key)))["source_ref"]

    def profile(self, key, revision=None, model=None):
        version = self.api("models", action="list")["version"]
        kind = self.apis[key].kind
        params = {} if revision is None else {"revision": revision}
        return self.api("models", action="create" if revision is None else "edit", version=version,
                        request_id=nonce(), profile_id=key, name=key, harness=kind,
                        model=model or MODELS[kind], source_ref=self.refs[key], **params)

    def spawn(self, agent, bins=BINS):
        self.invoke("mpa_agent", "--no-auto-launch", "spawn", "--name", "Seat" + agent,
                    "--id", agent, bins=bins)

    def new_project(self, name, files=None):
        source = self.home / ("input-" + name)
        source.mkdir()
        (source / "README.md").write_text("Isolated " + name + "\n")
        for path, body in (files or {}).items():
            (source / path).write_text(body)
        cfg = dict(project=name, location=str(source))
        digest = self.api("snapshots", action="preview_import", **cfg)["digest"]
        self.api("snapshots", action="import", digest=digest, request_id=nonce(), **cfg)

    @contextlib.contextmanager
    def serve(self, bins=BINS):
        with subprocess.Popen([bins / "agent-channel", "serve", "--admin-http", "127.0.0.1:0"],
                              cwd=self.home, env=self.env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as process:
            try:
                line = process.stderr.readline().decode()
                assert line.startswith("Listening on"), line[:240]
                self.address = re.search(r"admin_http=http://(127.0.0.1:\d+)", line).group(1)
                yield process
            finally:
                if process.poll() is None:
                    process.terminate()
                try:
                    logs = process.communicate(timeout=25)[1]
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(5)
                    raise
                assert not any(api.secret.encode() in logs for api in self.apis.values())

    def until(self, read, ready, timeout=145):
        deadline = time.monotonic() + timeout
        value = {}
        while time.monotonic() < deadline:
            value = read()
            for key, api in self.apis.items():
                assert not api.error, (key, api.error)
            if ready(value):
                return value
            # Scalar waits (including a not-yet-written timestamp) have no board diagnostics.
            if not isinstance(value, dict):
                time.sleep(.1)
                continue
            for item in value.get("orders", []):
                if item["state"] == "FAILED":
                    raise AssertionError((item["scope"], item.get("note"), item.get("result")))
            # A work board can legitimately pause new claims while an existing
            # Run finishes. Only a stopped workflow indicates a failed wait.
            if value.get("failures") or (value.get("stopped") and "orders" not in value):
                raise AssertionError((value.get("phase"), value.get("stopped"), value.get("failures")))
            time.sleep(0.2)
        if not isinstance(value, dict):
            raise AssertionError(("timeout", type(value).__name__))
        raise AssertionError(("timeout", value.get("phase"), value.get("active"),
                              [(o["scope"], o["state"]) for o in value.get("orders", [])]))
