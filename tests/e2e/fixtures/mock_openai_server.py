#!/usr/bin/env python3
"""Local loopback OpenAI-compatible mock server for offline E2E tests.

Serves:
- GET  /v1/models
- POST /v1/chat/completions
- POST /v1/embeddings
"""

from __future__ import annotations

import argparse
import hashlib
import json
import signal
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


def deterministic_embedding(text: str, dims: int = 8) -> list[float]:
    digest = hashlib.sha256(text.encode("utf-8")).digest()
    return [round((digest[i % len(digest)] / 255.0) * 2.0 - 1.0, 6) for i in range(dims)]


class MockOpenAIHandler(BaseHTTPRequestHandler):
    expected_api_key: str = ""
    dims: int = 8

    def log_message(self, format: str, *args: object) -> None:
        return

    def _send_json(self, code: int, payload: dict) -> None:
        raw = json.dumps(payload).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def _check_auth(self) -> bool:
        if not self.expected_api_key:
            return True
        auth = self.headers.get("Authorization", "")
        if auth != f"Bearer {self.expected_api_key}":
            self._send_json(401, {"error": {"message": "Unauthorized", "type": "auth_error"}})
            return False
        return True

    def do_GET(self) -> None:
        if not self._check_auth():
            return
        if self.path.rstrip("/") == "/v1/models":
            self._send_json(
                200,
                {
                    "object": "list",
                    "data": [
                        {"id": "gpt-4o-mini", "object": "model"},
                        {"id": "text-embedding-3-small", "object": "model"},
                    ],
                },
            )
            return
        self._send_json(404, {"error": {"message": f"Unknown path: {self.path}"}})

    def do_POST(self) -> None:
        if not self._check_auth():
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self._send_json(400, {"error": {"message": "Invalid Content-Length"}})
            return
        body_raw = self.rfile.read(length) if length > 0 else b"{}"
        try:
            body = json.loads(body_raw.decode("utf-8"))
        except json.JSONDecodeError as exc:
            self._send_json(400, {"error": {"message": f"Invalid JSON: {exc}"}})
            return

        path = self.path.rstrip("/")
        if path == "/v1/chat/completions":
            model = str(body.get("model", "gpt-4o-mini"))
            messages = body.get("messages") or []
            last_user = ""
            for msg in reversed(messages):
                if isinstance(msg, dict) and msg.get("role") == "user":
                    last_user = str(msg.get("content", ""))
                    break
            summary = json.dumps(
                {
                    "summary": f"Mock summary for: {last_user[:80]}",
                    "facts": ["mock-fact-1"],
                    "skills": [],
                }
            )
            self._send_json(
                200,
                {
                    "id": "chatcmpl-mock-1",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": summary},
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 16, "total_tokens": 28},
                },
            )
            return

        if path == "/v1/embeddings":
            model = str(body.get("model", "text-embedding-3-small"))
            inp = body.get("input", "")
            items = inp if isinstance(inp, list) else [inp]
            dims = int(body.get("dimensions") or self.dims)
            data = [
                {
                    "object": "embedding",
                    "index": idx,
                    "embedding": deterministic_embedding(str(text), dims=dims),
                }
                for idx, text in enumerate(items)
            ]
            self._send_json(
                200,
                {
                    "object": "list",
                    "model": model,
                    "data": data,
                    "usage": {"prompt_tokens": len(items) * 4, "total_tokens": len(items) * 4},
                },
            )
            return

        self._send_json(404, {"error": {"message": f"Unknown path: {self.path}"}})


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Mock OpenAI-compatible HTTP server")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--api-key", default="")
    parser.add_argument("--dims", type=int, default=8)
    parser.add_argument("--ready-file", default="")
    args = parser.parse_args(argv)

    class ConfiguredHandler(MockOpenAIHandler):
        expected_api_key = args.api_key
        dims = args.dims

    server = ThreadingHTTPServer((args.host, args.port), ConfiguredHandler)
    bound_host, bound_port = server.server_address[:2]
    info = {
        "host": bound_host,
        "port": bound_port,
        "base_url": f"http://{bound_host}:{bound_port}/v1",
    }
    if args.ready_file:
        Path(args.ready_file).write_text(json.dumps(info) + "\n", encoding="utf-8")
    print(json.dumps(info), flush=True)

    stop_event = threading.Event()

    def _stop_handler(_signum: int, _frame: object) -> None:
        stop_event.set()
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, _stop_handler)
    signal.signal(signal.SIGINT, _stop_handler)

    try:
        server.serve_forever(poll_interval=0.1)
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
