"""Opt-in V27 check using local AGY login and a real model turn.

Supply one fresh independently generated utterance on stdin. The only
permitted channel call is whoami for this run's disposable identity.
"""
import argparse
import asyncio
import json
import os
import secrets
import sys

import v27_harness as v


def utterance(text):
    line = text.removesuffix("\n")
    v.require(line.strip() and line.splitlines() == [line] and len(line) <= 8192,
              "one non-empty stdin line required")
    return line


def identity_call(call):
    name = call.get("name") or call.get("toolName") or call.get("title")
    if name in ("whoami", v.TOOL, "agent_channel__whoami", "mcp_agent_channel_whoami"):
        return True
    if name not in ("mcp_tool", "call_mcp_tool"):
        return False
    raw = call.get("args") or call.get("rawInput") or call.get("input")
    if not isinstance(raw, dict):
        return False
    server = raw.get("ServerName") or raw.get("serverName") or raw.get("server")
    tool = raw.get("ToolName") or raw.get("toolName") or raw.get("tool")
    return server == v.SERVER and tool == "whoami"


def permission(params, session, used, counts=None):
    if params.get("sessionId") != session:
        reason = "different_session"
    elif used:
        reason = "already_used"
    elif not identity_call(params.get("toolCall", {})):
        reason = "unrecognized_identity_call"
    else:
        for option in params.get("options", []):
            if option.get("kind") == "allow_once" and option.get("optionId"):
                return dict(outcome="selected", optionId=option["optionId"])
        reason = "one_time_option_missing"
    if counts is not None:
        counts[reason] = counts.get(reason, 0) + 1
    return dict(outcome="cancelled")


async def prompt(proc, session, text, home, report):
    counts = report["permission_denials"] = {}
    async def send(**packet):
        proc.stdin.write((json.dumps(dict(jsonrpc="2.0", **packet)) + "\n").encode())
        await proc.stdin.drain()

    ticket = secrets.randbelow(1_000_000)
    await send(id=ticket, method="session/prompt",
               params=dict(sessionId=session, prompt=[dict(type="text", text=text)]))
    used = False
    denied = 0
    while True:
        line = await proc.stdout.readline()
        v.require(line, "AGY stopped during prompt")
        msg = json.loads(line)
        method = msg.get("method")
        if not method and msg.get("id") == ticket:
            v.require("error" not in msg and msg["result"].get("stopReason") == "end_turn",
                      "AGY turn did not finish")
            return denied
        if method == "session/request_permission":
            outcome = permission(msg["params"], session, used or (home / "claimed").exists(), counts)
            await send(id=msg["id"], result=dict(outcome=outcome))
            if outcome["outcome"] == "selected":
                used = True
            else:
                denied += 1
        elif method and "id" in msg:
            await send(id=msg["id"], error=dict(code=-32601, message="Unsupported"))
            raise v.CheckFailed("unexpected AGY request")


async def verify(args, report):
    report["live"] = True
    text = utterance(sys.stdin.read(8194))
    async with v.disposable_channel(args, report) as (home, settings, agent, rotate):
        work = home / "workspace"
        work.mkdir()
        (home / "settings").write_text(json.dumps(settings))
        relay = v.HERE / "v27/agy_relay.py"
        server = dict(name=v.SERVER, command=sys.executable, env=[],
                      args=["-I", "-B", str(relay), str(home), args.channel])
        # Only AGY uses the existing login. The relay starts the MCP channel
        # with an independent environment and the disposable credential.
        keys = ("HOME", "PATH", "USER", "LANG", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
                "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY")
        env = {k: os.environ[k] for k in keys if k in os.environ}
        command = [args.host, "acp", "--disable-telemetry",
                   "--include-default-customizations=false", "--sandbox"]
        async with v.subprocess_group(work, command, env, stderr=asyncio.subprocess.DEVNULL) as proc:
            init = await v.rpc(proc, "initialize", dict(
                protocolVersion=1, clientCapabilities={}, clientInfo=dict(name="v27", version="1")))
            v.require(init["protocolVersion"] == 1, "unexpected AGY protocol")
            session = await v.rpc(proc, "session/new", dict(cwd=str(work), mcpServers=[server]))
            sid = session["sessionId"]
            v.require(isinstance(sid, str) and sid, "missing AGY session")
            catalog = home / "catalog"
            for _ in range(60):
                if catalog.exists():
                    break
                await asyncio.sleep(0.1)
            if not catalog.exists():
                events = home / "events"
                report["discovery"] = events.read_text().splitlines()[-16:] if events.exists() else []
                raise v.CheckFailed("AGY did not discover the channel")
            names = v.tool_names(json.loads(catalog.read_text()))
            v.check_catalog(args.role, names)
            report.update(tools=len(names), catalog_match=True)
            if args.rotate:
                await rotate()
            (home / "armed").touch()
            try:
                report["denied_permissions"] = await prompt(proc, sid, text, home, report)
            finally:
                # Retain the protocol boundary even if the turn times out.
                # Never persist prompt text, permission titles or IDs.
                report["identity_call_claimed"] = (home / "claimed").exists()
                report["identity_reply_recorded"] = (home / "who").exists()
                report["unexpected_request_or_reply"] = (home / "unexpected").exists()
        v.require(not (home / "unexpected").exists(), "unexpected MCP request or response")
        proof = home / "who"
        if args.rotate:
            v.require((home / "denied").is_file() and not proof.exists(), "missing explicit identity rejection")
            report["revoked_identity_denied"] = True
            return
        v.require(proof.exists(), "missing whoami receipt")
        reply = json.loads(proof.read_text())
        v.require(reply["ok"] is True and reply["agent_id"] == agent, "identity mismatch")
        report.update(whoami_match=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--live", required=True, action="store_true",
                        help="allow authenticated AGY to send this one turn to the provider")
    parser.add_argument("--host", type=v.executable, required=True)
    parser.add_argument("--channel", type=v.executable, required=True)
    parser.add_argument("--role", choices=(*v.ORDINARY, *v.CATALOGS), default="personal_secretary")
    parser.add_argument("--rotate", action="store_true",
                        help="replace a disposable credential after discovery and require an explicit rejection")
    parser.set_defaults(kind="agy", node=None)
    return v.run(parser.parse_args(), verify, 55)


if __name__ == "__main__":
    raise SystemExit(main())
