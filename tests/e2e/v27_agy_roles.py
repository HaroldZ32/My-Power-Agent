"""AGY has no local ACP command for invoking an arbitrary tool.

Measure discovery through the logged-in host. Exercise the same live MCP
connection with structured resident probes from the test driver. Do not
send a prompt or allow a host-initiated tool call. For actual model use
and permission decisions, run the separate v27_agy.py check.
"""
import asyncio
from contextlib import asynccontextmanager, suppress
import json
import os
import secrets
import sys

import v27_harness as v
from v27.agy_relay import DISCOVERY


class Directory:
    def __init__(self, channel):
        self.channel = channel
        self.io = asyncio.Lock()
        self.names = asyncio.get_running_loop().create_future()
        self.client = None

    async def exchange(self, request):
        async with self.io:
            self.channel.stdin.write((json.dumps(request) + "\n").encode())
            await self.channel.stdin.drain()
            if "id" not in request:
                return None
            raw = await self.channel.stdout.readline()
            v.require(raw, "resident channel stopped")
            reply = json.loads(raw)
            v.require(reply.get("id") == request["id"], "unexpected resident reply")
            return reply

    async def discovery(self, reader, writer):
        try:
            while line := await reader.readline():
                request = json.loads(line)
                method = request["method"]
                v.require(method in DISCOVERY, "unexpected host request during discovery")
                response = await self.exchange(request)
                if response is not None:
                    writer.write((json.dumps(response) + "\n").encode())
                    await writer.drain()
                    if method == "tools/list" and not self.names.done():
                        self.names.set_result(v.tool_names(
                            [row["name"] for row in response["result"]["tools"]]))
            raise v.CheckFailed("AGY discovery session closed")
        except Exception as exc:
            if not self.names.done():
                self.names.set_exception(exc)
            raise
        finally:
            writer.close()

    def accept(self, reader, writer):
        if self.client is not None:
            writer.close()
            return
        self.client = asyncio.create_task(self.discovery(reader, writer))

    async def call(self, name, arguments):
        v.require(name in self.names.result(), "undiscovered resident tool")
        if self.client.done():
            await self.client
        response = await self.exchange(dict(
            jsonrpc="2.0", id=secrets.token_hex(10), method="tools/call",
            params=dict(name=name, arguments=arguments)))
        return response["result"]["structuredContent"]

    async def close(self):
        if self.client:
            self.client.cancel()
            with suppress(asyncio.CancelledError):
                await self.client


@asynccontextmanager
async def resident(home, args, settings):
    socket = str(home / "directory.sock")
    env = {k: os.environ[k] for k in (
        "HOME", "PATH", "USER", "LANG", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
        "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY") if k in os.environ}
    command = [args.host, "acp", "--disable-telemetry",
               "--include-default-customizations=false", "--sandbox"]
    server = dict(name="v27_" + secrets.token_hex(6), command=sys.executable,
                  args=["-I", "-B", str(v.HERE / "v27/agy_discovery.py"), socket], env=[])
    async with v.process(home, [args.channel, "mcp"], settings) as channel:
        directory = Directory(channel)
        async with await asyncio.start_unix_server(directory.accept, socket), \
                v.subprocess_group(home, command, env, stderr=asyncio.subprocess.DEVNULL) as host:
            try:
                init = await v.rpc(host, "initialize", dict(
                    protocolVersion=1, clientCapabilities={}, clientInfo=dict(name="v27", version="1")))
                v.require(init["protocolVersion"] == 1, "unexpected AGY protocol")
                session = await v.rpc(host, "session/new", dict(cwd=str(home), mcpServers=[server]))
                v.require(session.get("sessionId"), "missing AGY session")
                names = await asyncio.wait_for(directory.names, 10)
                yield names, directory.call
            finally:
                await directory.close()
