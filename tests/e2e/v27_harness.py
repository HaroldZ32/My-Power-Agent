"""Check a real host's channel catalog and call whoami. No model or login.

--role selects the MCP launch profile under test. The disposable account
remains a normal roster identity without a work seat or service grant.
"""
import argparse
import asyncio
from contextlib import AsyncExitStack, asynccontextmanager, suppress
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
PREFIX = "mcp__agent_channel__"
TOOL = PREFIX + "whoami"

# The test contract is intentionally independent of Rust's generated list.
# Counts alone would accept a missing tool swapped for an unauthorized one.
PERSONAL = {"whoami", "chat_lookup", "chat_question"}
DISPATCH = PERSONAL | {"chat_goal", "chat_order"}
DIRECT = DISPATCH | {"chat_coordination", "chat_meeting", "chat_staffing"}
SECRETARY = DIRECT | {
    "assignment_create", "assignment_read", "assignment_revise", "assignment_withdraw",
    "chat_follow", "chat_inquiry", "chat_message", "chat_assignment",
    "chat_person", "chat_model_config", "chat_group", "chat_import",
    "chat_project", "chat_delivery", "chat_briefing", "chat_governance",
}
CATALOGS = {
    "planning_manager": {"whoami", "manager_submit"},
    "delegated_manager": {"whoami", "chat_lookup", "manager_submit"},
    "direct_manager": DIRECT,
    "manager_coordination": {"whoami", "manager_submit"},
    "manager_issue": {"whoami", "manager_submit"},
    "personal": PERSONAL,
    "personal_dispatch": DISPATCH,
    "personal_secretary": SECRETARY,
    "meeting": {"whoami"},
}
ORDINARY = ("channel", "member", "leader")
RESIDENT_ONLY = {"requirement_meeting_get", "requirement_meeting_submit"}


class CheckFailed(Exception):
    """Only controlled diagnostic strings are printed. Never echo host logs."""


def require(ok, reason):
    if not ok:
        raise CheckFailed(reason)


def tool_names(names):
    require(isinstance(names, (list, dict)) and names, "empty tool directory")
    require(all(isinstance(n, str) and re.fullmatch(r"[a-z][a-z_0-9]{0,63}", n)
                for n in names), "invalid tool name")
    require(len(names) == len(set(names)), "duplicate channel tool")
    return set(names)


def check_catalog(role, names):
    require("whoami" in names, "missing whoami")
    # No test account holds a frozen resident seat, even if the launch
    # profile is member or leader. Discovery must consult the mailbox.
    require(not names.intersection(RESIDENT_ONLY), "unassigned account has meeting tools")
    if role in ORDINARY:
        require("project_plan" in names, "missing ordinary channel tools")
        require("manager_submit" not in names and
                not any(n.startswith(("chat_", "secretary_")) for n in names),
                "service tools exposed to ordinary account")
    else:
        expected = CATALOGS[role]
        require(names == expected,
                f"role directory mismatch ({len(expected - names)} missing, "
                f"{len(names - expected)} unexpected)")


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
    async with subprocess_group(home, command, {**env, **(extra or {})}) as proc:
        yield proc


@asynccontextmanager
async def subprocess_group(home, command, env, *, stderr=asyncio.subprocess.PIPE):
    proc = await asyncio.create_subprocess_exec(
        *command, cwd=home, env=env, start_new_session=True,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=stderr, limit=1024 * 1024,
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


@asynccontextmanager
async def codex_tools(home, args, settings):
    config = home / ".codex"
    config.mkdir()
    environment = "\n".join(f"{key} = {json.dumps(value)}" for key, value in settings.items())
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
{environment}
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
        async def call(name, arguments):
            return await rpc(proc, "mcpServer/tool/call", dict(
                threadId=thread, server=SERVER, tool=name, arguments=arguments))
        yield tool_names(tools), call


async def codex(home, args, settings):
    async with codex_tools(home, args, settings) as (tools, call):
        result = await call("whoami", {})
        require(not result.get("isError"), "Codex tool rejected")
        body = json.loads(next(v["text"] for v in result["content"] if v["type"] == "text"))
        return tools, body


async def extension_result(proc):
    while True:
        line = await proc.stderr.readline()
        require(line, "CLI exited before extension report")
        if line.startswith(b"V27 "):
            proof = json.loads(line[4:])
            require(proof.get("name") == TOOL, "active whoami missing or rejected")
            tools = proof.get("tools")
            require(isinstance(tools, list) and all(isinstance(n, str) and n.startswith(PREFIX)
                                                     for n in tools), "invalid channel tool list")
            return tool_names([n.removeprefix(PREFIX) for n in tools]), proof


@asynccontextmanager
async def dsh_tools(home, args, settings, extra=None):
    source = HERE.parents[1] / "plugins/dsh/cordis.patch.yml"
    # Add an observer to a temporary overlay without editing a profile.
    probe = (HERE / "v27/dsh.mjs").as_uri()
    patch = home / "overlay.yml"
    overlay = source.read_text()
    for key in ("MPA_PROJECT_ROLE", "MPA_CHAT_PROTOCOL"):
        if key in settings:
            overlay = overlay.replace("        env:\n",
                                      f"        env:\n          {key}: '{settings[key]}'\n", 1)
    patch.write_text(overlay + f"\n    - id: v27-check\n      name: '{probe}'\n")
    env = dict(settings, AGENT_CHANNEL_BIN=args.channel, **(extra or {}))
    async with process(home, [args.host, "--profile", "acp", "--patch", patch], env) as proc:
        yield proc


async def dsh(home, args, settings):
    async with dsh_tools(home, args, settings) as proc:
        return await extension_result(proc)


@asynccontextmanager
async def pi_tools(home, args, settings, extra=None):
    directory = home / ".pi/agent"
    directory.mkdir(parents=True, exist_ok=True)
    server = dict(command=args.channel, args=["mcp"], env=settings, exposure="direct")
    (directory / "mcp.json").write_text(json.dumps({"mcpServers": {SERVER: server}}))
    listing = json.loads(await command_output(home, [args.host, "mcp", "list", "--json"]))
    tools = next(s["tools"] for s in listing["servers"] if s["name"] == SERVER)
    require(not listing["errors"] and "whoami" in tools, "Pi discovery failed")
    probe = HERE / "v27/pi.mjs"
    async with process(home, [args.host, "--mode", "rpc", "--no-session", "-e", probe], extra) as proc:
        yield proc, tool_names(tools)


async def pi(home, args, settings):
    async with pi_tools(home, args, settings) as (proc, tools):
        active, result = await extension_result(proc)
        require(active == tools, "Pi tool names differ between discovery and session")
        return active, result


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


@asynccontextmanager
async def disposable_channel(args, report):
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
        if args.role != "channel":
            settings["MPA_PROJECT_ROLE"] = args.role
        if args.role in CATALOGS and args.role != "meeting":
            settings["MPA_CHAT_PROTOCOL"] = "2"
            report["chat_protocol"] = 2
        daemon = [args.channel, "--state-dir", home / "s", "serve", "--roster", home / "roster",
                  "--memory-dir", home / "mem", "--data-dir", home / "data"]
        async with AsyncExitStack() as daemon_stack:
            async def start():
                proc = await daemon_stack.enter_async_context(process(home, daemon))
                ready = await asyncio.wait_for(proc.stderr.readline(), 5)
                require(ready.startswith(b"Listening"), "temporary daemon did not start")

            async def rotate():
                # Only the temporary roster changes. The already connected
                # host retains its original credential across this restart.
                await daemon_stack.aclose()
                replacement = secrets.token_hex(32)
                (home / "roster").write_text(json.dumps({agent: replacement}))
                fresh = home / "replacement"
                fresh.write_text(json.dumps(dict(agent_id=agent, token=replacement)))
                await start()
                extra = dict(settings, AGENT_CHANNEL_CREDENTIALS_FILE=str(fresh))
                async with process(home, [args.channel, "mcp"], extra) as probe:
                    await rpc(probe, "initialize", dict(protocolVersion="2024-11-05",
                              capabilities={}, clientInfo=dict(name="v27", version="1")))
                    await rpc(probe, "notifications/initialized", {}, notify=True)
                    result = await rpc(probe, "tools/call", dict(name="whoami", arguments={}))
                    body = result["structuredContent"]
                    require(body["ok"] is True and body["agent_id"] == agent, "replacement unavailable")
                    report["replacement_authenticated"] = True

            await start()
            yield home, settings, agent, rotate


async def check(args, report):
    async with disposable_channel(args, report) as (home, settings, agent, _):
        names, reply = await PROBES[args.kind](home, args, settings)
        require(reply.get("ok") is True and reply.get("agent_id") == agent,
                "authenticated identity did not match")
        report.update(tools=len(names), whoami_match=True, catalog_match=False)
        check_catalog(args.role, names)
        report.update(catalog_match=True, tool_names=sorted(names))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=PROBES)
    parser.add_argument("--role", choices=(*ORDINARY, *CATALOGS), default="channel",
                        help="MCP launch profile to verify with disposable channel credentials")
    parser.add_argument("--host", type=executable, required=True)
    parser.add_argument("--channel", type=executable, required=True)
    parser.add_argument("--node", type=executable)
    args = parser.parse_args()
    if args.kind in ("dsh", "pi") and not args.node:
        parser.error("pass --node for DSH and Pi")
    return run(args, check, 25)


def run(args, verify, timeout):
    os.umask(0o077)
    start = time.monotonic()
    with open(args.channel, "rb") as channel:
        digest = hashlib.file_digest(channel, "sha256").hexdigest()
    report = dict(host=args.kind, role=args.role, channel_sha256=digest, started=datetime.now(timezone.utc).isoformat())
    try:
        asyncio.run(asyncio.wait_for(verify(args, report), timeout))
    except CheckFailed as error:
        report["error"] = str(error)
    except Exception as error:
        report["error"] = type(error).__name__
    report["elapsed_s"] = round(time.monotonic() - start, 2)
    print(json.dumps(report))
    proof = (report.get("replacement_authenticated") and report.get("revoked_identity_denied")
             if getattr(args, "rotate", False) else report.get("whoami_match"))
    return 0 if "error" not in report and proof and report.get("catalog_match") else 1


if __name__ == "__main__":
    raise SystemExit(main())
