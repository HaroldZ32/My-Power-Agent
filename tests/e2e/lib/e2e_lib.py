#!/usr/bin/env python3
"""Opaque-box E2E protocol, SQLite, MCP, PGID, and report helpers.

Uses only Python 3.14 standard library + ``websockets`` + ``requests``.
Dual-use: importable as ``e2e_lib`` and executable as a CLI tool.
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import re
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

import requests
import websockets.sync.client


class E2EError(RuntimeError):
    """Raised when an E2E protocol or assertion helper fails."""


class McpRpcError(E2EError):
    """Raised when a JSON-RPC MCP call returns an error object."""

    def __init__(self, code: int, message: str, data: Any = None) -> None:
        self.code = code
        self.rpc_message = message
        self.data = data
        super().__init__(f"MCP JSON-RPC error ({code}): {message}")


class UnixHTTPConnection(http.client.HTTPConnection):
    """HTTP/1.1 connection over a Unix domain socket."""

    def __init__(self, socket_path: str, timeout: float = 10.0) -> None:
        super().__init__("localhost", timeout=timeout)
        self.socket_path = str(socket_path)

    def connect(self) -> None:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        if self.timeout is not None:
            sock.settimeout(self.timeout)
        sock.connect(self.socket_path)
        self.sock = sock


def _decode_body(raw: bytes) -> Any:
    if not raw:
        return None
    text = raw.decode("utf-8", errors="replace")
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        return text


def _encode_request_body(body: Any, headers: dict[str, str]) -> bytes | None:
    if body is None:
        return None
    if isinstance(body, (bytes, bytearray)):
        return bytes(body)
    if isinstance(body, str):
        headers.setdefault("Content-Type", "application/json")
        return body.encode("utf-8")
    headers.setdefault("Content-Type", "application/json")
    return json.dumps(body).encode("utf-8")


def uds_request(
    socket_path: str,
    method: str = "GET",
    path: str = "/",
    body: Any = None,
    headers: dict[str, str] | None = None,
    timeout: float = 10.0,
) -> tuple[int, Any]:
    """Send an HTTP/1.1 request over Unix domain socket ``socket_path``."""
    req_headers = {"Accept": "application/json"}
    if headers:
        req_headers.update(headers)
    payload = _encode_request_body(body, req_headers)
    conn = UnixHTTPConnection(socket_path, timeout=timeout)
    try:
        conn.request(method.upper(), path, body=payload, headers=req_headers)
        resp = conn.getresponse()
        raw = resp.read()
        return resp.status, _decode_body(raw)
    finally:
        conn.close()


def http_request(
    url: str,
    method: str = "GET",
    token: str | None = None,
    body: Any = None,
    headers: dict[str, str] | None = None,
    timeout: float = 10.0,
) -> tuple[int, Any]:
    """Send an HTTP/1.1 request (optionally with Bearer token) using requests."""
    req_headers = {"Accept": "application/json"}
    if token:
        req_headers["Authorization"] = f"Bearer {token}"
    if headers:
        req_headers.update(headers)
    payload = _encode_request_body(body, req_headers)
    resp = requests.request(
        method=method.upper(),
        url=url,
        data=payload,
        headers=req_headers,
        timeout=timeout,
    )
    return resp.status_code, _decode_body(resp.content)


def sse_watch(
    path_or_url: str,
    *,
    socket_path: str | None = None,
    token: str | None = None,
    event_type: str | None = None,
    contains: str | None = None,
    count: int = 1,
    timeout: float = 10.0,
) -> list[dict[str, Any]]:
    """Subscribe to an SSE stream (UDS or HTTP) and return ``count`` matching events."""
    if count < 0:
        raise ValueError("count must be >= 0")
    deadline = time.monotonic() + timeout
    headers: dict[str, str] = {
        "Accept": "text/event-stream",
        "Cache-Control": "no-cache",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"

    if socket_path:
        conn: http.client.HTTPConnection = UnixHTTPConnection(socket_path, timeout=timeout)
        req_target = path_or_url if path_or_url.startswith("/") else f"/{path_or_url}"
    else:
        parsed = urllib.parse.urlsplit(path_or_url)
        if parsed.scheme not in ("http", "https") or not parsed.netloc:
            raise ValueError(f"Invalid SSE URL: {path_or_url}")
        if parsed.scheme == "https":
            conn = http.client.HTTPSConnection(parsed.netloc, timeout=timeout)
        else:
            conn = http.client.HTTPConnection(parsed.netloc, timeout=timeout)
        req_target = parsed.path or "/"
        if parsed.query:
            req_target = f"{req_target}?{parsed.query}"

    matched: list[dict[str, Any]] = []
    try:
        conn.request("GET", req_target, headers=headers)
        resp = conn.getresponse()
        if resp.status >= 400:
            detail = resp.read().decode("utf-8", errors="replace")
            raise E2EError(f"SSE HTTP {resp.status}: {detail}")

        if count == 0:
            return []

        cur_id: str | None = None
        cur_event: str = "message"
        cur_data: list[str] = []

        def _dispatch() -> bool:
            nonlocal cur_id, cur_event, cur_data
            if not cur_data and cur_id is None and cur_event == "message":
                return False
            data_str = "\n".join(cur_data)
            ev: dict[str, Any] = {
                "id": cur_id,
                "event": cur_event,
                "data": data_str,
            }
            try:
                ev["json"] = json.loads(data_str)
            except json.JSONDecodeError:
                pass
            cur_id = None
            cur_event = "message"
            cur_data = []

            if event_type and ev["event"] != event_type:
                return False
            if contains and contains not in data_str and contains not in ev["event"]:
                return False
            matched.append(ev)
            return len(matched) >= count

        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"Timed out waiting for {count} SSE event(s); received {len(matched)}"
                )
            if conn.sock is not None:
                conn.sock.settimeout(max(0.05, remaining))
            raw_line = resp.readline()
            if not raw_line:
                _dispatch()
                if len(matched) >= count:
                    break
                raise E2EError(
                    f"SSE stream closed before receiving {count} event(s); received {len(matched)}"
                )
            line = raw_line.decode("utf-8", errors="replace").rstrip("\r\n")
            if line == "":
                if _dispatch():
                    break
                continue
            if line.startswith(":"):
                continue
            if ":" in line:
                field, val = line.split(":", 1)
                if val.startswith(" "):
                    val = val[1:]
            else:
                field, val = line, ""
            if field == "id":
                cur_id = val
            elif field == "event":
                cur_event = val or "message"
            elif field == "data":
                cur_data.append(val)
        return matched
    finally:
        conn.close()


def ws_watch(
    uri_or_path: str,
    *,
    socket_path: str | None = None,
    token: str | None = None,
    send_msgs: list[str] | None = None,
    contains: str | None = None,
    count: int = 1,
    timeout: float = 10.0,
) -> list[str]:
    """Connect to a WebSocket (TCP or UDS), optionally send messages, and collect frames."""
    if count < 0:
        raise ValueError("count must be >= 0")
    deadline = time.monotonic() + timeout
    headers: dict[str, str] = {}
    if token:
        headers["Authorization"] = f"Bearer {token}"

    if socket_path:
        path = uri_or_path if uri_or_path.startswith("/") else f"/{uri_or_path}"
        ws_ctx = websockets.sync.client.unix_connect(
            path=socket_path,
            uri=f"ws://localhost{path}",
            additional_headers=headers or None,
            open_timeout=timeout,
            close_timeout=2.0,
        )
    else:
        ws_ctx = websockets.sync.client.connect(
            uri_or_path,
            additional_headers=headers or None,
            open_timeout=timeout,
            close_timeout=2.0,
        )

    matched: list[str] = []
    with ws_ctx as ws:
        for msg in send_msgs or []:
            ws.send(msg)
        while len(matched) < count:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"Timed out waiting for {count} WS frame(s); received {len(matched)}"
                )
            frame = ws.recv(timeout=max(0.05, remaining))
            text = frame.decode("utf-8", errors="replace") if isinstance(frame, bytes) else str(frame)
            if contains and contains not in text:
                continue
            matched.append(text)
    return matched


CHANNEL_ENV_VARS = (
    "AGENT_CHANNEL_ID",
    "AGENT_CHANNEL_TOKEN",
    "AGENT_CHANNEL_CREDENTIALS_FILE",
    "AGENT_CHANNEL_STATE_DIR",
)


class McpClient:
    """Thread-safe stdio JSON-RPC 2.0 client supporting out-of-order concurrent calls."""

    def __init__(
        self,
        bin_path: str,
        subcommand: str | None = "mcp",
        state_dir: str | None = None,
        cred_file: str | None = None,
        agent_id: str | None = None,
        token: str | None = None,
        strip_channel_env: bool = False,
        extra_env: dict[str, str] | None = None,
        protocol_version: str = "2025-11-25",
        timeout: float = 15.0,
        extra_args: list[str] | None = None,
        cwd: str | None = None,
    ) -> None:
        self.protocol_version = protocol_version
        self.timeout = timeout
        self._next_id = 1
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self._responses: dict[int, dict[str, Any]] = {}
        self._notifications: list[dict[str, Any]] = []
        self._stderr_lines: list[str] = []
        self._closed = False
        self._exit_code: int | None = None

        cmd: list[str] = [bin_path]
        if state_dir and not strip_channel_env:
            cmd.extend(["--state-dir", state_dir])
        if subcommand:
            cmd.append(subcommand)
        if extra_args:
            cmd.extend(extra_args)

        env = os.environ.copy()
        if strip_channel_env:
            for k in CHANNEL_ENV_VARS:
                env.pop(k, None)
        else:
            if state_dir is not None:
                env["AGENT_CHANNEL_STATE_DIR"] = state_dir
            if cred_file is not None:
                env["AGENT_CHANNEL_CREDENTIALS_FILE"] = cred_file
                if agent_id is None:
                    env.pop("AGENT_CHANNEL_ID", None)
                if token is None:
                    env.pop("AGENT_CHANNEL_TOKEN", None)
            if agent_id is not None:
                env["AGENT_CHANNEL_ID"] = agent_id
            if token is not None:
                env["AGENT_CHANNEL_TOKEN"] = token
        if extra_env:
            env.update(extra_env)

        self.proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
            env=env,
            cwd=cwd,
            start_new_session=True,
        )
        self.pgid = os.getpgid(self.proc.pid)
        self._stdout_thread = threading.Thread(target=self._read_stdout, daemon=True)
        self._stderr_thread = threading.Thread(target=self._read_stderr, daemon=True)
        self._stdout_thread.start()
        self._stderr_thread.start()

    def __enter__(self) -> "McpClient":
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def _read_stdout(self) -> None:
        assert self.proc.stdout is not None
        try:
            for line in self.proc.stdout:
                stripped = line.strip()
                if not stripped:
                    continue
                try:
                    msg = json.loads(stripped)
                except json.JSONDecodeError:
                    continue
                with self._cond:
                    if isinstance(msg, dict) and "id" in msg and msg["id"] is not None:
                        try:
                            rid = int(msg["id"])
                        except (TypeError, ValueError):
                            continue
                        self._responses[rid] = msg
                    elif isinstance(msg, dict):
                        self._notifications.append(msg)
                    self._cond.notify_all()
        finally:
            rc = self.proc.poll()
            with self._cond:
                self._closed = True
                self._exit_code = rc
                self._cond.notify_all()

    def _read_stderr(self) -> None:
        assert self.proc.stderr is not None
        for line in self.proc.stderr:
            with self._lock:
                if len(self._stderr_lines) < 200:
                    self._stderr_lines.append(line.rstrip("\n"))

    def stderr_text(self) -> str:
        with self._lock:
            return "\n".join(self._stderr_lines)

    def send_notification(self, method: str, params: dict[str, Any] | None = None) -> None:
        payload: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            payload["params"] = params
        assert self.proc.stdin is not None
        with self._lock:
            self.proc.stdin.write(json.dumps(payload) + "\n")
            self.proc.stdin.flush()

    def begin_request(self, method: str, params: dict[str, Any] | None = None) -> int:
        assert self.proc.stdin is not None
        with self._lock:
            req_id = self._next_id
            self._next_id += 1
            payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
            if params is not None:
                payload["params"] = params
            self.proc.stdin.write(json.dumps(payload) + "\n")
            self.proc.stdin.flush()
            return req_id

    def wait_response(self, req_id: int, timeout: float | None = None) -> dict[str, Any]:
        eff_timeout = self.timeout if timeout is None else timeout
        deadline = time.monotonic() + eff_timeout
        with self._cond:
            while req_id not in self._responses:
                if self._closed:
                    raise E2EError(
                        f"MCP server closed before answering id={req_id} "
                        f"(rc={self._exit_code}, stderr={'; '.join(self._stderr_lines[-5:])})"
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError(f"Timed out waiting for MCP response id={req_id}")
                self._cond.wait(timeout=remaining)
            return self._responses.pop(req_id)

    def raw_request(
        self,
        method: str,
        params: dict[str, Any] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        req_id = self.begin_request(method, params)
        return self.wait_response(req_id, timeout=timeout)

    def request(
        self,
        method: str,
        params: dict[str, Any] | None = None,
        timeout: float | None = None,
    ) -> Any:
        msg = self.raw_request(method, params, timeout=timeout)
        if "error" in msg and msg["error"] is not None:
            err = msg["error"]
            raise McpRpcError(
                int(err.get("code", -32000)),
                str(err.get("message", "Unknown MCP error")),
                err.get("data"),
            )
        return msg.get("result")

    def initialize(self, protocol_version: str | None = None) -> dict[str, Any]:
        ver = protocol_version or self.protocol_version
        result = self.request(
            "initialize",
            {
                "protocolVersion": ver,
                "capabilities": {},
                "clientInfo": {"name": "mpa-e2e-lib", "version": "1.0.0"},
            },
        )
        self.send_notification("notifications/initialized")
        return result

    def list_tools(self, timeout: float | None = None) -> list[dict[str, Any]]:
        result = self.request("tools/list", {}, timeout=timeout)
        tools = result.get("tools") if isinstance(result, dict) else None
        return list(tools) if isinstance(tools, list) else []

    def call_tool(
        self,
        name: str,
        arguments: dict[str, Any] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {"name": name}
        if arguments is not None:
            params["arguments"] = arguments
        result = self.request("tools/call", params, timeout=timeout)
        return result if isinstance(result, dict) else {"result": result}

    def close(self) -> None:
        if self.proc.poll() is None:
            try:
                if self.proc.stdin and not self.proc.stdin.closed:
                    self.proc.stdin.close()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=1.0)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(self.pgid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                try:
                    self.proc.wait(timeout=1.0)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(self.pgid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    self.proc.wait(timeout=1.0)
        self._stdout_thread.join(timeout=1.0)
        self._stderr_thread.join(timeout=1.0)


def sqlite_inspect(
    db_path: str,
    *,
    query: str | None = None,
    expect_wal: bool = False,
    expect_tables: list[str] | None = None,
) -> dict[str, Any]:
    """Inspect a SQLite database strictly in read-only URI mode."""
    resolved = Path(db_path).resolve()
    if not resolved.is_file():
        raise FileNotFoundError(f"SQLite file not found: {resolved}")
    uri = f"file:{urllib.parse.quote(str(resolved))}?mode=ro"
    conn = sqlite3.connect(uri, uri=True, timeout=5.0)
    try:
        cur = conn.cursor()
        jm_row = cur.execute("PRAGMA journal_mode").fetchone()
        journal_mode = str(jm_row[0]).lower() if jm_row else ""
        tables = [
            row[0]
            for row in cur.execute(
                "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"
            ).fetchall()
        ]
        if expect_wal and journal_mode != "wal":
            raise E2EError(f"Expected WAL journal_mode for {resolved}, got {journal_mode!r}")
        missing_tables = [t for t in (expect_tables or []) if t not in tables]
        if missing_tables:
            raise E2EError(
                f"Missing expected SQLite tables in {resolved}: {missing_tables} (present: {tables})"
            )
        query_result: dict[str, Any] | None = None
        if query:
            qcur = cur.execute(query)
            cols = [d[0] for d in (qcur.description or [])]
            rows = [list(r) for r in qcur.fetchall()]
            query_result = {"columns": cols, "rows": rows}
        return {
            "db_path": str(resolved),
            "journal_mode": journal_mode,
            "tables": tables,
            "query_result": query_result,
        }
    finally:
        conn.close()


def memos_check(
    memory_dir: str,
    agent_id: str,
    *,
    expect_exists: bool = True,
) -> dict[str, Any]:
    """Verify per-agent MemOS storage existence or complete purge."""
    root = Path(memory_dir).resolve()
    agent_dir = root / "agents" / str(agent_id)
    agent_db = agent_dir / "memory.sqlite3"
    skills_dir = agent_dir / "skills"
    shared_kb = root / "shared" / "kb.sqlite3"

    if expect_exists:
        if not agent_dir.is_dir():
            raise E2EError(f"Expected MemOS agent dir missing: {agent_dir}")
        db_info = sqlite_inspect(str(agent_db))
        return {
            "agent_id": str(agent_id),
            "exists": True,
            "agent_dir": str(agent_dir),
            "skills_dir_exists": skills_dir.is_dir(),
            "shared_kb_exists": shared_kb.is_file(),
            "db": db_info,
        }

    if agent_dir.exists():
        raise E2EError(f"Expected MemOS agent dir to be purged, still exists: {agent_dir}")
    return {
        "agent_id": str(agent_id),
        "exists": False,
        "agent_dir": str(agent_dir),
        "shared_kb_exists": shared_kb.is_file(),
    }


def pgid_alive(pgid: int) -> list[int]:
    """Return non-zombie PIDs currently belonging to process group ``pgid``."""
    if pgid <= 1:
        raise ValueError(f"Refusing unsafe PGID check for pgid={pgid}")
    proc = subprocess.run(
        ["ps", "-eo", "pid=,pgid=,stat="],
        capture_output=True,
        text=True,
        check=False,
    )
    pids: list[int] = []
    if proc.returncode == 0:
        for line in proc.stdout.splitlines():
            parts = line.split()
            if len(parts) < 3:
                continue
            try:
                pid_val = int(parts[0])
                pgid_val = int(parts[1])
            except ValueError:
                continue
            stat = parts[2]
            if pgid_val == pgid and "Z" not in stat:
                pids.append(pid_val)
    if pids:
        return pids
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return []
    except PermissionError:
        return [pgid]
    # killpg succeeded even if ps had no non-zombie rows (re-check briefly)
    return []


def wait_pgid_gone(pgid: int, timeout: float = 3.0) -> bool:
    """Poll until no live processes remain in ``pgid``."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not pgid_alive(pgid):
            return True
        time.sleep(0.05)
    return not pgid_alive(pgid)


def find_orphans(pattern: str) -> list[dict[str, Any]]:
    """Find running non-zombie processes matching ``pattern`` (excluding self)."""
    regex = re.compile(pattern)
    self_pid = os.getpid()
    proc = subprocess.run(
        ["ps", "-eo", "pid=,ppid=,pgid=,stat=,args="],
        capture_output=True,
        text=True,
        check=True,
    )
    hits: list[dict[str, Any]] = []
    for line in proc.stdout.splitlines():
        parts = line.strip().split(None, 4)
        if len(parts) < 5:
            continue
        try:
            pid_val = int(parts[0])
            ppid_val = int(parts[1])
            pgid_val = int(parts[2])
        except ValueError:
            continue
        stat, args_str = parts[3], parts[4]
        if pid_val == self_pid or "Z" in stat:
            continue
        if regex.search(args_str):
            hits.append(
                {
                    "pid": pid_val,
                    "ppid": ppid_val,
                    "pgid": pgid_val,
                    "stat": stat,
                    "args": args_str,
                }
            )
    return hits


def _parse_kv_headers(items: list[str] | None) -> dict[str, str]:
    out: dict[str, str] = {}
    for item in items or []:
        if ":" not in item:
            raise ValueError(f"Header must be 'Key: Value', got: {item!r}")
        k, v = item.split(":", 1)
        out[k.strip()] = v.strip()
    return out


def _parse_tsv_rows(path_str: str | None) -> list[list[str]]:
    if not path_str:
        return []
    p = Path(path_str)
    if not p.is_file():
        return []
    rows: list[list[str]] = []
    for line in p.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        rows.append(line.split("\t"))
    return rows


def render_report(
    *,
    output: str,
    mode: str,
    tier_filter: str,
    case_filter: str,
    strict: bool,
    bin_dir: str,
    preflight: dict[str, Any],
    manifest_rows: list[list[str]],
    result_rows: list[list[str]],
    total_duration_ms: int,
    coverage_status: str,
    coverage_errors: list[str],
) -> dict[str, Any]:
    """Build and atomically write the JSON run/dry-run report."""
    features_list = [f"F{i:02d}" for i in range(1, 20)]
    feature_counts: dict[str, dict[str, int]] = {
        f: {"registered": 0, "passed": 0, "failed": 0, "skipped": 0} for f in features_list
    }
    tier_counts: dict[str, dict[str, int]] = {
        str(t): {"registered": 0, "passed": 0, "failed": 0, "skipped": 0}
        for t in ("1", "2", "3", "4")
    }

    manifest_by_id: dict[str, dict[str, Any]] = {}
    for row in manifest_rows:
        if len(row) < 4:
            continue
        cid, tier, feats_csv, fn_name = row[0], row[1], row[2], row[3]
        desc = row[4] if len(row) > 4 else ""
        feats = [f.strip() for f in feats_csv.split(",") if f.strip()]
        manifest_by_id[cid] = {
            "id": cid,
            "tier": tier,
            "features": feats,
            "fn": fn_name,
            "description": desc,
        }
        if tier in tier_counts:
            tier_counts[tier]["registered"] += 1
        for f in feats:
            if f in feature_counts:
                feature_counts[f]["registered"] += 1

    cases: list[dict[str, Any]] = []
    passed = failed = skipped = 0
    for row in result_rows:
        if len(row) < 5:
            continue
        cid, tier, feats_csv, status, dur_s = row[0], row[1], row[2], row[3], row[4]
        reason = row[5] if len(row) > 5 else ""
        desc = row[6] if len(row) > 6 else ""
        try:
            dur_ms = int(dur_s)
        except ValueError:
            dur_ms = 0
        feats = [f.strip() for f in feats_csv.split(",") if f.strip()]
        if status == "PASS":
            passed += 1
            key = "passed"
        elif status == "SKIP":
            skipped += 1
            key = "skipped"
        else:
            failed += 1
            key = "failed"
        if tier in tier_counts:
            tier_counts[tier][key] += 1
        for f in feats:
            if f in feature_counts:
                feature_counts[f][key] += 1
        cases.append(
            {
                "id": cid,
                "tier": tier,
                "features": feats,
                "status": status,
                "duration_ms": dur_ms,
                "reason": reason,
                "description": desc,
            }
        )

    if mode == "dry-run" and not cases:
        for item in manifest_by_id.values():
            cases.append(
                {
                    "id": item["id"],
                    "tier": item["tier"],
                    "features": item["features"],
                    "status": "REGISTERED",
                    "duration_ms": 0,
                    "reason": "",
                    "description": item["description"],
                }
            )

    report: dict[str, Any] = {
        "schema_version": 1,
        "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "mode": mode,
        "tier_filter": tier_filter,
        "case_filter": case_filter,
        "strict": strict,
        "bin_dir": bin_dir,
        "preflight": preflight,
        "summary": {
            "total": len(result_rows) if result_rows else len(manifest_by_id),
            "registered": len(manifest_by_id),
            "passed": passed,
            "failed": failed,
            "skipped": skipped,
            "duration_ms": total_duration_ms,
        },
        "coverage": {
            "status": coverage_status,
            "errors": coverage_errors,
            "tiers": tier_counts,
            "features": feature_counts,
        },
        "cases": cases,
    }

    out_path = Path(output).resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".e2e_report_", suffix=".json", dir=str(out_path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(report, fh, indent=2)
            fh.write("\n")
        os.replace(tmp_name, out_path)
    except Exception:
        if os.path.exists(tmp_name):
            os.unlink(tmp_name)
        raise
    return report


def _cli(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="e2e_lib.py", description="My-Power-Agent E2E helpers")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_uds = sub.add_parser("uds-http", help="HTTP/1.1 request over Unix domain socket")
    p_uds.add_argument("--socket", required=True)
    p_uds.add_argument("--method", default="GET")
    p_uds.add_argument("--body", default=None)
    p_uds.add_argument("--header", action="append", default=[])
    p_uds.add_argument("--expect-status", type=int, default=None)
    p_uds.add_argument("--timeout", type=float, default=10.0)
    p_uds.add_argument("path")

    p_http = sub.add_parser("bearer-http", help="HTTP/1.1 request with optional Bearer token")
    p_http.add_argument("--token", default=None)
    p_http.add_argument("--method", default="GET")
    p_http.add_argument("--body", default=None)
    p_http.add_argument("--header", action="append", default=[])
    p_http.add_argument("--expect-status", type=int, default=None)
    p_http.add_argument("--timeout", type=float, default=10.0)
    p_http.add_argument("url")

    p_sse = sub.add_parser("sse-watch", help="Watch SSE stream until matching events arrive")
    p_sse.add_argument("--socket", default=None)
    p_sse.add_argument("--path", default=None)
    p_sse.add_argument("--url", default=None)
    p_sse.add_argument("--token", default=None)
    p_sse.add_argument("--event", default=None)
    p_sse.add_argument("--contains", default=None)
    p_sse.add_argument("--count", type=int, default=1)
    p_sse.add_argument("--timeout", type=float, default=10.0)

    p_ws = sub.add_parser("ws-watch", help="Watch WebSocket stream (TCP or UDS)")
    p_ws.add_argument("--url", default=None)
    p_ws.add_argument("--socket", default=None)
    p_ws.add_argument("--path", default=None)
    p_ws.add_argument("--token", default=None)
    p_ws.add_argument("--send", action="append", default=[])
    p_ws.add_argument("--contains", default=None)
    p_ws.add_argument("--count", type=int, default=1)
    p_ws.add_argument("--timeout", type=float, default=10.0)

    def _add_mcp_args(p: argparse.ArgumentParser) -> None:
        p.add_argument("--bin", required=True)
        p.add_argument("--subcommand", default="mcp")
        p.add_argument("--state-dir", default=None)
        p.add_argument("--cred-file", default=None)
        p.add_argument("--agent-id", default=None)
        p.add_argument("--token", default=None)
        p.add_argument("--strip-channel-env", action="store_true")
        p.add_argument("--protocol-version", default="2025-11-25")
        p.add_argument("--timeout", type=float, default=15.0)
        p.add_argument("--arg", dest="extra_args", action="append", default=[])

    p_ml = sub.add_parser("mcp-list", help="List tools exposed by stdio MCP server")
    _add_mcp_args(p_ml)

    p_mc = sub.add_parser("mcp-call", help="Call a tool on stdio MCP server")
    _add_mcp_args(p_mc)
    p_mc.add_argument("--tool", required=True)
    p_mc.add_argument("--args", default=None)
    p_mc.add_argument("--raw", action="store_true")

    p_sq = sub.add_parser("sqlite-check", help="Inspect SQLite DB in read-only URI mode")
    p_sq.add_argument("--db", required=True)
    p_sq.add_argument("--expect-wal", action="store_true")
    p_sq.add_argument("--expect-tables", default="")
    p_sq.add_argument("--query", default=None)

    p_mm = sub.add_parser("memos-check", help="Inspect MemOS per-agent storage")
    p_mm.add_argument("--memory-dir", required=True)
    p_mm.add_argument("--agent-id", required=True)
    grp = p_mm.add_mutually_exclusive_group()
    grp.add_argument("--expect-exists", action="store_true", default=True)
    grp.add_argument("--expect-deleted", action="store_true")

    p_pg = sub.add_parser("pgid-check", help="Check process group liveness")
    p_pg.add_argument("--pgid", type=int, required=True)
    p_pg.add_argument("--wait-gone", type=float, default=None)

    p_or = sub.add_parser("orphan-check", help="Search running processes by regex")
    p_or.add_argument("--pattern", required=True)
    p_or.add_argument("--expect-none", action="store_true")

    p_rp = sub.add_parser("render-report", help="Write atomic JSON report")
    p_rp.add_argument("--output", required=True)
    p_rp.add_argument("--mode", required=True)
    p_rp.add_argument("--tier", required=True)
    p_rp.add_argument("--filter", required=True)
    p_rp.add_argument("--strict", type=int, required=True)
    p_rp.add_argument("--bin-dir", default="")
    p_rp.add_argument("--preflight-json", required=True)
    p_rp.add_argument("--manifest-tsv", default="")
    p_rp.add_argument("--results-tsv", default="")
    p_rp.add_argument("--duration-ms", type=int, default=0)
    p_rp.add_argument("--coverage-status", default="unknown")
    p_rp.add_argument("--coverage-error", action="append", default=[])

    args = parser.parse_args(argv)

    try:
        if args.cmd == "uds-http":
            status, data = uds_request(
                args.socket,
                method=args.method,
                path=args.path,
                body=args.body,
                headers=_parse_kv_headers(args.header),
                timeout=args.timeout,
            )
            out = {"status": status, "body": data}
            print(json.dumps(out))
            if args.expect_status is not None and status != args.expect_status:
                return 1
            return 0

        if args.cmd == "bearer-http":
            status, data = http_request(
                args.url,
                method=args.method,
                token=args.token,
                body=args.body,
                headers=_parse_kv_headers(args.header),
                timeout=args.timeout,
            )
            out = {"status": status, "body": data}
            print(json.dumps(out))
            if args.expect_status is not None and status != args.expect_status:
                return 1
            return 0

        if args.cmd == "sse-watch":
            target = args.path if args.socket else args.url
            if not target:
                raise ValueError("Provide either --socket + --path or --url")
            events = sse_watch(
                target,
                socket_path=args.socket,
                token=args.token,
                event_type=args.event,
                contains=args.contains,
                count=args.count,
                timeout=args.timeout,
            )
            print(json.dumps({"ok": True, "events": events}))
            return 0

        if args.cmd == "ws-watch":
            target = args.path if args.socket else args.url
            if not target:
                raise ValueError("Provide either --socket + --path or --url")
            frames = ws_watch(
                target,
                socket_path=args.socket,
                token=args.token,
                send_msgs=args.send,
                contains=args.contains,
                count=args.count,
                timeout=args.timeout,
            )
            print(json.dumps({"ok": True, "frames": frames}))
            return 0

        if args.cmd in ("mcp-list", "mcp-call"):
            subcmd = None if args.subcommand in ("", "none") else args.subcommand
            with McpClient(
                args.bin,
                subcommand=subcmd,
                state_dir=args.state_dir,
                cred_file=args.cred_file,
                agent_id=args.agent_id,
                token=args.token,
                strip_channel_env=args.strip_channel_env,
                protocol_version=args.protocol_version,
                timeout=args.timeout,
                extra_args=args.extra_args,
            ) as client:
                init_res = client.initialize()
                if args.cmd == "mcp-list":
                    tools = client.list_tools(timeout=args.timeout)
                    print(json.dumps({"ok": True, "initialize": init_res, "tools": tools}))
                    return 0
                parsed_args = json.loads(args.args) if args.args is not None else None
                if args.raw:
                    raw = client.raw_request(
                        "tools/call",
                        {"name": args.tool, **({"arguments": parsed_args} if parsed_args is not None else {})},
                        timeout=args.timeout,
                    )
                    print(json.dumps(raw))
                    return 0
                res = client.call_tool(args.tool, parsed_args, timeout=args.timeout)
                print(json.dumps({"ok": True, "result": res}))
                return 1 if res.get("isError") else 0

        if args.cmd == "sqlite-check":
            tables = [t.strip() for t in args.expect_tables.split(",") if t.strip()]
            res = sqlite_inspect(
                args.db,
                query=args.query,
                expect_wal=args.expect_wal,
                expect_tables=tables or None,
            )
            print(json.dumps({"ok": True, **res}))
            return 0

        if args.cmd == "memos-check":
            expect_exists = not args.expect_deleted
            res = memos_check(args.memory_dir, args.agent_id, expect_exists=expect_exists)
            print(json.dumps({"ok": True, **res}))
            return 0

        if args.cmd == "pgid-check":
            if args.wait_gone is not None:
                gone = wait_pgid_gone(args.pgid, timeout=args.wait_gone)
                pids = [] if gone else pgid_alive(args.pgid)
                print(json.dumps({"pgid": args.pgid, "gone": gone, "alive_pids": pids}))
                return 0 if gone else 1
            pids = pgid_alive(args.pgid)
            print(json.dumps({"pgid": args.pgid, "alive": bool(pids), "alive_pids": pids}))
            return 0

        if args.cmd == "orphan-check":
            hits = find_orphans(args.pattern)
            print(json.dumps({"pattern": args.pattern, "count": len(hits), "matches": hits}))
            if args.expect_none and hits:
                return 1
            return 0

        if args.cmd == "render-report":
            preflight = json.loads(Path(args.preflight_json).read_text(encoding="utf-8"))
            manifest_rows = _parse_tsv_rows(args.manifest_tsv)
            result_rows = _parse_tsv_rows(args.results_tsv)
            render_report(
                output=args.output,
                mode=args.mode,
                tier_filter=args.tier,
                case_filter=args.filter,
                strict=bool(args.strict),
                bin_dir=args.bin_dir,
                preflight=preflight,
                manifest_rows=manifest_rows,
                result_rows=result_rows,
                total_duration_ms=args.duration_ms,
                coverage_status=args.coverage_status,
                coverage_errors=args.coverage_error,
            )
            return 0
    except Exception as exc:
        print(json.dumps({"ok": False, "error": str(exc)}), file=sys.stderr)
        return 1
    return 1


if __name__ == "__main__":
    raise SystemExit(_cli())
