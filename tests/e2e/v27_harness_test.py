"""Structured assertions for the V27 harness evidence boundary."""
import unittest

from v27_harness import CheckFailed, check_catalog, tool_names


class CatalogChecks(unittest.TestCase):
    def test_a_tool_swap_does_not_pass_at_the_same_count(self):
        manager = {"whoami", "chat_lookup", "manager_submit"}
        check_catalog("delegated_manager", manager)
        with self.assertRaises(CheckFailed):
            check_catalog("delegated_manager", manager - {"manager_submit"} | {"chat_goal"})
        with self.assertRaises(CheckFailed):
            check_catalog("delegated_manager", manager | {"chat_question"})

    def test_review_roles_have_no_general_project_access(self):
        for role in ("manager_coordination", "manager_issue"):
            check_catalog(role, {"whoami", "manager_submit"})
            for unexpected in ("chat_lookup", "secretary_context", "secretary_step"):
                with self.subTest(role=role, unexpected=unexpected), self.assertRaises(CheckFailed):
                    check_catalog(role, {"whoami", "manager_submit", unexpected})

    def test_a_truncated_secretary_is_not_the_dispatch_role(self):
        dispatch = {"whoami", "chat_lookup", "chat_question", "chat_goal", "chat_order"}
        check_catalog("personal_dispatch", dispatch)
        with self.assertRaises(CheckFailed):
            check_catalog("personal_secretary", dispatch)

    def test_a_launch_role_does_not_create_a_meeting_seat(self):
        for role in ("channel", "member", "leader"):
            base = {"whoami", "project_plan"}
            check_catalog(role, base)
            for tool in ("requirement_meeting_get", "requirement_meeting_submit",
                         "chat_meeting", "secretary_context", "manager_submit"):
                with self.subTest(role=role, tool=tool), self.assertRaises(CheckFailed):
                    check_catalog(role, base | {tool})

    def test_name_checks_cover_list_and_map_forms(self):
        self.assertEqual(tool_names(["whoami"]), tool_names({"whoami": {}}))
        for invalid in ([], ["whoami", "whoami"], [{"name": "whoami"}], ["whoami\n"]):
            with self.assertRaises(CheckFailed):
                tool_names(invalid)


if __name__ == "__main__":
    unittest.main()
