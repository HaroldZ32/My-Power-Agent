"""Protocol-only checks. No login, subprocess or model conversation."""
from contextlib import redirect_stderr
import io
import json
from pathlib import Path
import secrets
import sys
import tempfile
import unittest
from unittest.mock import patch

from v27.agy_relay import authorize, method_label, record
from v27_agy import main, permission, utterance
from v27_harness import CheckFailed


class LiveChecks(unittest.TestCase):
    @patch("v27_agy.v.run")
    def test_requires_full_explicit_live_switch(self, run):
        base = ["v27_agy.py", "--host", sys.executable, "--channel", sys.executable]
        for flags in ([], ["--l"], ["--liv"]):
            with patch.object(sys, "argv", base + flags), redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    main()
        run.assert_not_called()

    def test_protocol_diagnostics_exclude_payloads(self):
        self.assertEqual(method_label("tools/list"), "tools/list")
        for invalid in ("", "a" * 49, "a7", "a=b", "a b", "a\nb", "é"):
            self.assertEqual(method_label(invalid), "other")

    def test_single_stdin_frame_preserves_whitespace(self):
        data = "  " + secrets.token_hex(16) + " "
        self.assertEqual(utterance(data + "\n"), data)
        for frame in ("", "\n", data + "\n\n", data + "\n" + data, data * 300):
            with self.assertRaises(CheckFailed):
                utterance(frame)

    def test_exact_session_tool_and_one_off_option(self):
        params = dict(sessionId="s", options=[dict(kind="allow_always", optionId="a"),
                                              dict(kind="allow_once", optionId="b")])
        for tool in (dict(name="whoami"), dict(name="mcp__agent_channel__whoami"),
                     dict(name="mcp_agent_channel_whoami"), dict(name="agent_channel__whoami"),
                     dict(name="mcp_tool", rawInput=dict(ServerName="agent_channel", ToolName="whoami")),
                     dict(name="call_mcp_tool", args=dict(server="agent_channel", tool="whoami"))):
            params["toolCall"] = tool
            self.assertEqual(permission(params, "s", False), dict(outcome="selected", optionId="b"))
            self.assertEqual(permission(params, "s", True), dict(outcome="cancelled"))
            self.assertEqual(permission(params, "other", False), dict(outcome="cancelled"))
        for tool in (dict(name="chat_lookup", title="whoami"), dict(name="whoami_more"),
                     dict(name="mcp_tool", args=dict(server="other", tool="whoami"))):
            params["toolCall"] = tool
            self.assertEqual(permission(params, "s", False), dict(outcome="cancelled"))
        params.update(toolCall=dict(name="whoami"), options=params["options"][:1])
        self.assertEqual(permission(params, "s", False), dict(outcome="cancelled"))

    def test_denial_evidence_keeps_only_fixed_categories(self):
        secret = secrets.token_hex(32)
        counts = {}
        for sid, used, tool in ((secret, False, {}), ("s", True, {}),
                                ("s", False, dict(name=secret)),
                                ("s", False, dict(name="whoami"))):
            params = dict(sessionId=sid, toolCall=tool, options=[dict(kind="allow_always", optionId=secret)])
            self.assertEqual(permission(params, "s", used, counts), dict(outcome="cancelled"))
        self.assertEqual(counts, dict(different_session=1, already_used=1,
                                      unrecognized_identity_call=1, one_time_option_missing=1))

    def test_relay_rejects_other_calls_even_without_acp_permission(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            call = dict(method="tools/call", id=1, params=dict(name="whoami", arguments={}))
            authorize(home, dict(method="server/discover", id=0))
            authorize(home, dict(method="initialize", id=1))
            authorize(home, dict(method="notifications/initialized"))
            authorize(home, dict(method="tools/list", id=2))
            with self.assertRaises(ValueError):
                authorize(home, dict(method="server/other", id=3))
            with self.assertRaises(ValueError):
                authorize(home, call)
            (home / "armed").touch()
            for params in (dict(name="chat_lookup"), dict(name="whoami", arguments=None),
                           dict(name="whoami", arguments={"agent_id": "1"})):
                with self.assertRaises(ValueError):
                    authorize(home, {**call, "params": params})
            authorize(home, call)
            with self.assertRaises(FileExistsError):
                authorize(home, {**call, "id": 2})

    def test_rotation_requires_an_explicit_unauthorized_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            for body in ({}, dict(error="unauthorized"), dict(ok=False, error="unavailable"),
                         dict(ok=False, error="unauthorized", agent_id="4")):
                record(home, "tools/call", dict(structuredContent=body, isError=True))
                self.assertFalse((home / "denied").exists())
            record(home, "tools/call", dict(structuredContent=dict(ok=False, error="unauthorized"), isError=True))
            self.assertTrue((home / "denied").exists())
            self.assertFalse((home / "who").exists())

    def test_only_channel_receipt_identity_fields_are_retained(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            body = dict(ok=True, agent_id="4", other=secrets.token_hex(32))
            record(home, "tools/call", dict(structuredContent=body, isError=True))
            self.assertFalse((home / "who").exists())
            record(home, "tools/call", dict(structuredContent=body))
            self.assertEqual(json.loads((home / "who").read_text()), dict(ok=True, agent_id="4"))


if __name__ == "__main__":
    unittest.main()
