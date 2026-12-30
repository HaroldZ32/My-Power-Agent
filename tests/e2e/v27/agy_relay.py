"""Private V27 stdio relay. Forward discovery and one argument-free whoami."""
import json
from pathlib import Path
import subprocess
import sys
import threading


# AGY 1.6.5 probes server/discover before standard MCP initialization.
# Forward the channel's real response, including method-not-found.
DISCOVERY = {"server/discover", "initialize", "notifications/initialized", "ping", "tools/list",
             "resources/list", "resources/templates/list", "prompts/list",
             "notifications/roots/list_changed", "notifications/cancelled",
             "notifications/progress", "logging/setLevel"}


def authorize(home, request):
    method = request["method"]
    if method in DISCOVERY:
        return
    params = request.get("params", {})
    if (method != "tools/call" or request.get("id") is None
            or params.get("name") != "whoami" or params.get("arguments", {}) != {}
            or not (home / "armed").exists()):
        raise ValueError("unexpected request")
    # Exclusive across retries, including reconnects to the same test server.
    (home / "claimed").touch(exist_ok=False)


def record(home, method, result):
    if method == "tools/list":
        target = home / "catalog"
        data = [tool["name"] for tool in result["tools"]]
    elif method == "tools/call" and result.get("isError") is True:
        body = result.get("structuredContent") or {}
        if body.get("ok") is False and body.get("error") == "unauthorized" and "agent_id" not in body:
            (home / "denied").touch(exist_ok=False)
        return
    elif method == "tools/call" and not result.get("isError"):
        target = home / "who"
        body = result["structuredContent"]
        data = {key: body[key] for key in ("ok", "agent_id")}
    else:
        return
    temp = target.with_suffix(".tmp")
    temp.write_text(json.dumps(data))
    temp.replace(target)


def method_label(method):
    return method if method in DISCOVERY or method == "tools/call" else "other"


def trace(home, event):
    # Only short protocol names and exception classes. No message bodies or IDs.
    with (home / "events").open("a") as file:
        print(event, file=file)


def relay(home, channel):
    trace(home, "start")
    env = dict(HOME=str(home), PATH="/usr/bin:/bin", **json.loads((home / "settings").read_text()))
    with subprocess.Popen([channel, "mcp"], cwd=home, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        pending = {}
        lock = threading.Lock()

        def forward():
            try:
                for line in sys.stdin.buffer:
                    request = json.loads(line)
                    method = request["method"]
                    label = method_label(method)
                    trace(home, label + ("?" if "id" in request else "!"))
                    authorize(home, request)
                    if "id" in request:
                        with lock:
                            if request["id"] in pending:
                                raise ValueError("duplicate request id")
                            pending[request["id"]] = method
                    child.stdin.write((json.dumps(request) + "\n").encode())
                    child.stdin.flush()
                child.stdin.close()
            except Exception as error:
                trace(home, type(error).__name__)
                (home / "unexpected").touch()
                child.terminate()

        # Notifications and concurrent discoveries must never wait for a reply.
        threading.Thread(target=forward, daemon=True).start()
        for line in child.stdout:
            reply = json.loads(line)
            if "id" in reply:
                with lock:
                    method = pending.pop(reply["id"])
                trace(home, method + ("+" if "result" in reply else "-"))
                if "result" in reply:
                    record(home, method, reply["result"])
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()


if __name__ == "__main__":
    directory = Path(sys.argv[1])
    try:
        relay(directory, sys.argv[2])
    except Exception as error:
        trace(directory, type(error).__name__)
        (directory / "unexpected").touch()
        raise SystemExit(1)
