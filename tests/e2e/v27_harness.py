"""Call whoami inside one real CLI using an isolated local roster. No model turns."""
import argparse
import asyncio
from contextlib import asynccontextmanager, suppress
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import signal
import tempfile
import time

HERE = Path(__file__).resolve().parent
SERVER = "agent_channel"
TOOL = "mcp__agent_channel__whoami"


class CheckFailed(Exception):
    """Only controlled diagnostic strings are printed. Never echo host logs."""


def require(ok, reason):
    if not ok:
        raise CheckFailed(reason)


def executable(value):
    path = Path(value).absolute()
    if not path.is_file() or not os.access(path, os.X_OK):
        raise argparse.ArgumentTypeError("executable file required")
    return str(path)


@asynccontextmanager
async def process(home, command, extra=None):
    # Never inherit provider logins, shell initialization or a running MPA.
    env = dict(
        HOME=str(home), PATH=f"{home}/bin:/usr/bin:/bin", TMPDIR=str(home),
        XDG_CONFIG_HOME=str(home / "config"), XDG_CACHE_HOME=str(home / "cache"),
        XDG_DATA_HOME=str(home / "share"), XDG_STATE_HOME=str(home / "state"),
        CODEX_HOME=str(home / ".codex"), DSH_HOME=str(home / ".dsh"),
        PI_CODING_AGENT_DIR=str(home / ".pi/agent"), GEMINI_CLI_HOME=str(home),
        PI_OFFLINE="1", PI_SKIP_VERSION_CHECK="1", TERM="dumb", NO_COLOR="1",
        HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1",
        ALL_PROXY="http://127.0.0.1:1",
    )
    proc = await asyncio.create_subprocess_exec(
        *command, cwd=home, env={**env, **(extra or {})}, start_new_session=True,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE, limit=1024 * 1024,
    )
    try:
        yield proc
    finally:
        # The host can have a live MCP subprocess even after the parent exits.
        with suppress(ProcessLookupError):
            os.killpg(proc.pid, signal.SIGTERM)
        try:
            await asyncio.wait_for(proc.wait(), 2)
        except asyncio.TimeoutError:
            with suppress(ProcessLookupError):
                os.killpg(proc.pid, signal.SIGKILL)
            await proc.wait()


async def command_output(home, command):
    async with process(home, command) as proc:
        output, _ = await asyncio.wait_for(proc.communicate(), 8)
        require(proc.returncode == 0, "CLI command failed")
        return output.decode().strip()


async def rpc(proc, method, params, *, notify=False):
    packet = {"jsonrpc": "2.0", "method": method, "params": params}
    if not notify:
        packet["id"] = secrets.randbelow(1_000_000)
    proc.stdin.write((json.dumps(packet) + "\n").encode())
    await proc.stdin.drain()
    if notify:
        return
    while True:
        line = await proc.stdout.readline()
        require(line, f"host stopped during {method}")
        msg = json.loads(line)
        if msg.get("id") != packet["id"]:
            continue
        if "error" in msg:
            error = msg["error"]
            if (method == "session/new" and error.get("code") == -32000
                    and error.get("message") == "Authentication required"):
                raise CheckFailed("AGY requires authentication before discovery")
            raise CheckFailed(f"{method} rejected")
        return msg["result"]


async def codex(home, args, settings):
    config = home / ".codex"
    config.mkdir()
    # No provider is running here. There is no turn/start or response emulator.
    (config / "config.toml").write_text(f'''model_provider = "v27"
model = "gpt-5.4"
check_for_update_on_startup = false
sandbox_mode = "read-only"
approval_policy = "never"
[model_providers.v27]
name = "v27"
base_url = "http://127.0.0.1:1/v1"
wire_api = "responses"
[projects."{home}"]
trust_level = "trusted"
[mcp_servers.agent_channel]
command = {json.dumps(args.channel, ensure_ascii=False)}
args = ["mcp"]
enabled = true
[mcp_servers.agent_channel.env]
AGENT_CHANNEL_STATE_DIR = "{settings['AGENT_CHANNEL_STATE_DIR']}"
AGENT_CHANNEL_CREDENTIALS_FILE = "{settings['AGENT_CHANNEL_CREDENTIALS_FILE']}"
''')
    async with process(home, [args.host, "app-server"]) as proc:
        await rpc(proc, "initialize", dict(clientInfo=dict(name="v27", version="1"),
                                           capabilities=dict(experimentalApi=True)))
        await rpc(proc, "initialized", {}, notify=True)
        start = await rpc(proc, "thread/start", dict(ephemeral=True, cwd=str(home),
                                                     sandbox="read-only", approvalPolicy="never"))
        thread = start["thread"]["id"]
        status = await rpc(proc, "mcpServerStatus/list", dict(threadId=thread, serverName=SERVER))
        tools = next(row["tools"] for row in status["data"] if row["name"] == SERVER)
        require("whoami" in tools, "Codex did not discover whoami")
        result = await rpc(proc, "mcpServer/tool/call", dict(
            threadId=thread, server=SERVER, tool="whoami", arguments={}))
        require(not result.get("isError"), "Codex tool rejected")
        body = json.loads(next(v["text"] for v in result["content"] if v["type"] == "text"))
        return len(tools), body


async def extension_result(proc):
    while True:
        line = await proc.stderr.readline()
        require(line, "CLI exited before extension report")
        if line.startswith(b"V27 "):
            proof = json.loads(line[4:])
            require(proof.get("name") == TOOL, "active whoami missing or rejected")
            return proof["count"], proof


async def dsh(home, args, settings):
    source = HERE.parents[1] / "plugins/dsh/cordis.patch.yml"
    # Add an observer to a temporary overlay without editing a profile.
    probe = (HERE / "v27/dsh.mjs").as_uri()
    patch = home / "overlay.yml"
    patch.write_text(source.read_text() + f"\n    - id: v27-check\n      name: '{probe}'\n")
    env = dict(settings, AGENT_CHANNEL_BIN=args.channel)
    async with process(home, [args.host, "--profile", "acp", "--patch", patch], env) as proc:
        return await extension_result(proc)


async def pi(home, args, settings):
    directory = home / ".pi/agent"
    directory.mkdir(parents=True, exist_ok=True)
    server = dict(command=args.channel, args=["mcp"], env=settings, exposure="direct")
    (directory / "mcp.json").write_text(json.dumps({"mcpServers": {SERVER: server}}))
    listing = json.loads(await command_output(home, [args.host, "mcp", "list", "--json"]))
    tools = next(s["tools"] for s in listing["servers"] if s["name"] == SERVER)
    require(not listing["errors"] and "whoami" in tools, "Pi discovery failed")
    probe = HERE / "v27/pi.mjs"
    async with process(home, [args.host, "--mode", "rpc", "--no-session", "-e", probe]) as proc:
        count, result = await extension_result(proc)
        require(count == len(tools), "Pi tool counts differ between discovery and session")
        return count, result


async def agy(home, args, settings):
    # Stop at the authentication boundary. Never start a login or provide keys.
    server = dict(name=SERVER, command=args.channel, args=["mcp"],
                  env=[dict(name=k, value=v) for k, v in settings.items()])
    async with process(home, [args.host, "acp"]) as proc:
        init = await rpc(proc, "initialize", dict(protocolVersion=1, clientCapabilities={},
                                                 clientInfo=dict(name="v27", version="1")))
        require(init["protocolVersion"] == 1, "unexpected AGY protocol")
        await rpc(proc, "session/new", dict(cwd=str(home), mcpServers=[server]))
        raise CheckFailed("AGY session opened but direct whoami is unverified")


PROBES = {"codex": codex, "dsh": dsh, "pi": pi, "agy": agy}


async def check(args, report):
    with tempfile.TemporaryDirectory(prefix="mpa-v27-", dir="/tmp") as temp:
        home = Path(temp)
        (home / "bin").mkdir()
        if args.node:
            (home / "bin/node").symlink_to(args.node)
        version = await command_output(home, [args.host, "--version"])
        require(re.fullmatch(r"[\w.+ -]{1,80}", version), "invalid CLI version")
        report["version"] = version
        agent = str(6000 + secrets.randbelow(3000))
        token = secrets.token_hex(32)
        (home / "roster").write_text(json.dumps({agent: token}))
        (home / "credential").write_text(json.dumps(dict(agent_id=agent, token=token)))
        settings = dict(AGENT_CHANNEL_STATE_DIR=str(home / "s"),
                        AGENT_CHANNEL_CREDENTIALS_FILE=str(home / "credential"))
        daemon = [args.channel, "--state-dir", home / "s", "serve", "--roster", home / "roster",
                  "--memory-dir", home / "mem", "--data-dir", home / "data"]
        async with process(home, daemon) as proc:
            ready = await asyncio.wait_for(proc.stderr.readline(), 5)
            require(ready.startswith(b"Listening"), "temporary daemon did not start")
            count, reply = await PROBES[args.kind](home, args, settings)
            require(count > 0 and reply.get("ok") is True and reply.get("agent_id") == agent,
                    "authenticated identity did not match")
            report.update(tools=count, whoami_match=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=PROBES)
    parser.add_argument("--host", type=executable, required=True)
    parser.add_argument("--channel", type=executable, required=True)
    parser.add_argument("--node", type=executable)
    args = parser.parse_args()
    if args.kind in ("dsh", "pi") and not args.node:
        parser.error("pass --node for DSH and Pi")
    os.umask(0o077)
    start = time.monotonic()
    with open(args.channel, "rb") as channel:
        digest = hashlib.file_digest(channel, "sha256").hexdigest()
    report = dict(host=args.kind, channel_sha256=digest, started=datetime.now(timezone.utc).isoformat())
    try:
        asyncio.run(asyncio.wait_for(check(args, report), 25))
    except CheckFailed as error:
        report["error"] = str(error)
    except Exception as error:
        report["error"] = type(error).__name__
    report["elapsed_s"] = round(time.monotonic() - start, 2)
    print(json.dumps(report))
    return 0 if report.get("whoami_match") else 1


if __name__ == "__main__":
    raise SystemExit(main())
