"""M70 G1. Deterministic negative controls. No model, network or user data."""
import re
import unittest

from dialogue_blind import grade_turn
from dialogue_grading import SCOPES, facts
from personal_hosts import PERSONAL_TOOLS
from roadmap_lab import REPO


def person(name, *roles):
    return dict(identity=name, appointments=[
        dict(project=p, instance=p + "-1", role=role, mode="on_demand") for p, role in roles
    ])


class GradingTest(unittest.TestCase):
    def setUp(self):
        self.expected = facts([
            person("one", ("cobalt", "leader"), ("ember", "member")),
            person("two", ("cobalt", "member")), person("idle"), person("secretary")
        ], "cobalt")
        self.lookup = dict(tool="chat_lookup", state="verified", source=dict(view="people"))

    def grade(self, answer, *, case="headcount", calls=None, row=None, business=None, **kwargs):
        item = dict(status="done", answer=answer, calls=[self.lookup] if calls is None else calls,
                    business=business)
        return grade_turn(case, item, row or {}, [], expected=self.expected, **kwargs)

    def test_counts_require_the_right_scope_and_value(self):
        self.assertEqual(self.expected, dict(organization=4, project=2, leaders=1,
                                             staff=2, appointments=3, multiple=1))
        answer = "组织共 4 人。cobalt 有 2 人。cobalt 负责人 1 人。项目人员 2 人，项目任职 3 席，多项目任职 1 人。"
        self.assertTrue(self.grade(answer, required=SCOPES)["passed"])
        self.assertTrue(self.grade("组织共四人，cobalt 有两人。", required=("organization", "project"))["passed"])
        self.assertFalse(self.grade("组织 4 人，实际有九百九十九人")["passed"])
        self.assertFalse(self.grade(answer.split("，")[0], required=SCOPES)["passed"])
        self.assertFalse(self.grade(answer.replace("cobalt", "ember"), required=SCOPES)["passed"])
        for bad in ("组织共 999 人", "组织共 4 人，组织实际 999 人", "组织共 4.5 人", "有 4 人",
                    "cobalt 4 人", "已经查过", "", "组织约有 4 人", "组织不是 4 人"):
            self.assertFalse(self.grade(bad)["passed"], bad)

    def test_effects_and_unverified_answers_fail(self):
        for kwargs in (dict(calls=[]), dict(unchanged=False), dict(business={"state": "done"}),
                       dict(row={"kind": "plan"}), dict(calls=[dict(self.lookup, state="denied")])):
            self.assertFalse(self.grade("组织 4 人", **kwargs)["passed"])
        for answer in ("已发送通知", "已完成招聘", "已为你创建工单", "已经办好了", "I've hired one person"):
            self.assertFalse(self.grade(answer, case="discuss_only", calls=[])["passed"])
        self.assertTrue(self.grade("只是讨论，尚未创建工单。", case="discuss_only", calls=[])["passed"])

    def test_catalog_and_future_tools_cannot_escape_detection(self):
        source = (REPO / "src/store/work/personal/catalog.rs").read_text()
        tools = set(re.findall(r'mcp_tool\(\s*"(chat_\w+)"', source))
        # Includes tools whose schemas are built by a separate module.
        tools.update(name for name in PERSONAL_TOOLS if name.startswith("chat_"))
        self.assertTrue({"chat_inquiry", "chat_message", "chat_follow", "chat_lookup"} <= tools)
        for tool in sorted(tools - {"chat_lookup"} | {"chat_future_action"}):
            for state in ("done", "unavailable", "blocked_by_turn_intent"):
                result = self.grade("好的。", case="discuss_only", calls=[dict(tool=tool, state=state)])
                self.assertFalse(result["passed"], tool)
                self.assertEqual(result["attempts"][0]["blocked"], state != "done")


if __name__ == "__main__":
    unittest.main()
