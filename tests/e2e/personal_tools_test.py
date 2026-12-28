"""Request accounting for the local Pi responder, including context summaries."""
from io import BytesIO
import json
from types import SimpleNamespace
import unittest
from unittest.mock import Mock

from personal_tools import Chat


class RequestAccounting(unittest.TestCase):
    def test_summary_is_audited_without_advancing_the_tool_script(self):
        api = SimpleNamespace(secret="fixture", posts=0, prompts=[], requests=[], script=Mock(return_value="ok"))
        messages = [dict(role="user", content="summary input")]
        handler = Mock(server=api, wfile=BytesIO())
        for tools in ({}, {"tools": []}):
            payload = json.dumps(dict(messages=messages, **tools)).encode()
            handler.headers = {"Authorization": "Bearer fixture", "Content-Length": str(len(payload))}
            handler.rfile = BytesIO(payload)
            Chat.do_POST(handler)
        self.assertEqual(api.posts, 2)
        self.assertEqual(api.prompts, [str(messages)] * 2)
        self.assertEqual(api.requests, [messages] * 2)
        api.script.assert_called_once_with(api, messages, [])


if __name__ == "__main__":
    unittest.main()
