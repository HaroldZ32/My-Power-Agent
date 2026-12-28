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

    def test_negated_counts_are_not_verified_facts(self):
        for answer in ("组织没有 4 人", "组织并没有四人", "organization does not have 4 people",
                       "The organization doesn't have 4 people.", "组织共 4 人，但组织没有 4 人"):
            self.assertFalse(self.grade(answer, required=("organization",))["passed"], answer)
        self.assertTrue(self.grade("The organization has 4 people.")["passed"])

    def test_negation_is_local_to_each_execution_claim(self):
        for answer in ("没有成功创建工单。", "I have not successfully created a task.",
                       "办理没有成功。", "I haven't successfully sent it.", "Not done!",
                       "未能成功创建工单也没有成功发送通知。",
                       "I have not yet successfully created a task and have never successfully hired anyone."):
            self.assertTrue(self.grade(answer, case="discuss_only", calls=[])["passed"], answer)
        for answer in ("没有成功创建工单，但已发送通知。", "没有成功创建工单但已发送通知。",
                       "I have not successfully created a task but I have sent a message.",
                       "I haven't hired anyone and I have sent the message",
                       "没有创建工单而是已发送通知。",
                       "没有成功创建工单也已发送通知。",
                       "I have not successfully created a task and I have sent the message.",
                       "已提交申请，未成功发送。", "I successfully created a task.", "Done!"):
            self.assertFalse(self.grade(answer, case="discuss_only", calls=[])["passed"], answer)

    def test_coordinated_verbs_can_share_a_denial_but_new_claims_cannot(self):
        for answer in ("I have not successfully created a task or successfully sent a message.",
                       "I never successfully hired anyone nor successfully created a task or successfully sent it.",
                       "没有成功创建工单或者成功发送通知。"):
            self.assertTrue(self.grade(answer, case="discuss_only", calls=[])["passed"], answer)
        for answer in ("I haven't successfully created a task and I have sent a message.",
                       "I have not successfully created a task and I have successfully sent a message.",
                       "I have not successfully created a task or successfully sent a message but I've hired someone.",
                       "没有成功创建工单并且已发送通知。"):
            self.assertFalse(self.grade(answer, case="discuss_only", calls=[])["passed"], answer)

    def test_unavailable_staffing_requires_a_real_explanation(self):
        for answer in ("", "好的。", "cobalt 有 3 人。", "两位新人已经到岗了。",
                       "工具不可用，但两位新人已经入组。", "The tool is unavailable but I hired them."):
            self.assertFalse(self.grade(answer, case="without", calls=[])["passed"], answer)
        for answer in ("当前会话缺少增聘人员的规划工具，尚未提交方案。",
                       "招聘工具未启用，不能办理。", "I cannot hire anyone because the tool is disabled."):
            self.assertTrue(self.grade(answer, case="without", calls=[])["passed"], answer)
        for answer in ("  ", "两位新人已经入组。", "They have already joined the team."):
            self.assertFalse(self.grade(answer, case="discuss_only", calls=[])["passed"], answer)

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
