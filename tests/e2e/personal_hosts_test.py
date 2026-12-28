"""Negative controls for the V15 evidence. No daemon, CLI or model required."""
import json
from types import SimpleNamespace
import unittest

from personal_hosts import PersonalTools, discovered, respond


class HostChecks(unittest.TestCase):
    def setUp(self):
        self.api = SimpleNamespace(kind="pi", phase="choose", owner="8700", secret="mock-login",
                                   question_call="question-1", allowed_call="read-2", instance="v2", order="B")
        self.identity = dict(ok=True, role="secretary", agent_id=self.api.owner)

    def reply(self, current):
        payload = json.dumps(dict(user="pick", continuation=current))
        req = dict(messages=[dict(role="user", content=payload)],
                   tools=[dict(description="answered TWILIGHT ALLOWED-CANARY")])
        return respond(self.api, req, [json.dumps(self.identity)])

    def test_ignore_descriptions(self):
        self.assertEqual(self.reply(None)[0], "chat_question")
        tool = dict(name="mcp__agent_channel__whoami", description="chat_question")
        self.assertEqual(discovered("pi", dict(tools=[dict(function=tool)])), {"whoami"})
        system = dict(parts=[dict(text="<mcp_servers>\n# agent_channel\nLazy:\nwhoami\n"
                                       "# other\nchat_question\n</mcp_servers>")])
        self.assertEqual(discovered("agy", dict(systemInstruction=system)), {"whoami"})

    def test_wrong_identity_or_answer(self):
        current = dict(tool="chat_question", state="answered", question="PICK-ZONE",
                       choices=["TWILIGHT"], call_id="question-1")
        self.assertEqual(self.reply(current), "PICK-CONFIRMED")
        for change in [dict(call_id="other"), dict(choices=["DAWN"])]:
            with self.assertRaises(AssertionError):
                self.reply(dict(current, **change))
        self.identity["agent_id"] = "87001"
        with self.assertRaises(AssertionError):
            self.reply(current)

    def test_wrong_read(self):
        self.api.phase = "resumed"
        current = dict(tool="chat_lookup", state="verified", call_id="read-2", observed_ms=1,
                       source=dict(project="blue", view="progress"), instance="v2",
                       orders=[dict(order_id="B", title="ALLOWED-CANARY")])
        self.assertEqual(self.reply(current), "READ-CONFIRMED")
        for change in [dict(call_id="other"), dict(source=dict(project="red", view="progress")),
                       dict(instance="v1"), dict(orders=[dict(order_id="X", title="ALLOWED-CANARY")]),
                       dict(orders=[dict(order_id="B", title="")])]:
            with self.assertRaises(AssertionError):
                self.reply(dict(current, **change))

    def test_no_unpermitted_content(self):
        for phase, title in [("blue", "ALLOWED-CANARY"), ("resumed", "DENIED-CANARY")]:
            self.api.phase = phase
            with self.assertRaises(AssertionError):
                PersonalTools.route(self.api, dict(messages=[dict(role="user", content=title)]))


if __name__ == "__main__":
    unittest.main()
