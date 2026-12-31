"""Structured guard checks only. No host, model, or credential is needed."""
import asyncio
import json
import unittest
from unittest.mock import AsyncMock, Mock

import v27_harness as v
from v27_agy_roles import Directory


class ResidentDiscovery(unittest.IsolatedAsyncioTestCase):
    async def test_rejects_host_tool_calls_before_forwarding_any_arguments(self):
        directory = Directory(None)
        directory.exchange = AsyncMock()
        reader = asyncio.StreamReader()
        reader.feed_data((json.dumps(dict(id=1, method="tools/call", params=dict(name="whoami"))) + "\n").encode())
        reader.feed_eof()
        writer = Mock()
        with self.assertRaises(v.CheckFailed):
            await directory.discovery(reader, writer)
        with self.assertRaises(v.CheckFailed):
            await directory.names
        directory.exchange.assert_not_called()
        writer.close.assert_called_once()

    async def test_probes_require_discovery_and_live_connection(self):
        directory = Directory(None)
        directory.names.set_result({"whoami"})
        directory.exchange = AsyncMock()
        with self.assertRaises(v.CheckFailed):
            await directory.call("project_plan", {})
        directory.client = asyncio.get_running_loop().create_future()
        directory.client.set_exception(v.CheckFailed("closed"))
        with self.assertRaises(v.CheckFailed):
            await directory.call("whoami", {})
        directory.exchange.assert_not_called()
