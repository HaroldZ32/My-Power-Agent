"""Offline checks for the V16 pre-approval guard. No CLI launches."""
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from dialogue_journeys import approved_scope, artifact_state

AGENTS = ["1234", "1235", "1236"]


class Guard(unittest.TestCase):
    def setUp(self):
        self.before = {"board": {"instance": "lab", "orders": [
            dict(id=key, state="READY", version=3) for key in ("A", "B")]}}
        self.req = dict(kind="plan", review_id="review", state="pending",
                        effect={"target": dict(project="cobalt", instance="lab")})

    def verify(self, case, tool, effect, changed):
        self.req["tool"] = tool
        self.req["effect"].update(effect)
        expected = Path("/disposable/my-app-v2.tar")
        approved_scope(case, self.req, self.before, AGENTS, expected)
        for change in changed:
            altered = deepcopy(self.req)
            altered["effect"].update(change)
            with self.assertRaises(AssertionError):
                approved_scope(case, altered, self.before, AGENTS, expected)

    def test_project_order_and_version_are_all_required(self):
        rows = self.before["board"]["orders"]
        self.verify("queue1", "chat_order", dict(action="clear_queue", candidates=rows),
                    [dict(target=dict(project="indigo", instance="lab")),
                     dict(target=dict(project="cobalt", instance="replacement")),
                     dict(candidates=[rows[0], rows[0]]), dict(candidates=rows[:1]),
                     dict(candidates=[rows[0], dict(rows[1], version=4)])])

    def test_no_remote_or_custom_location(self):
        self.req["effect"]["target"]["project"] = "my-app"
        order = dict(method="archive", source=dict(revision=2), destination="/disposable/my-app-v2.tar")
        self.verify("delivery2", "chat_delivery", dict(action="publish", order=order),
                    [dict(order=dict(order, method="github")), dict(order=dict(order, source=dict(revision=1))),
                     dict(order=dict(order, destination="/elsewhere/output.tar"))])

    def test_existing_seats_and_leadership_are_protected(self):
        people = [dict(create=True, id=str(i), role="member", runtime=dict(
            harness="codex", binding=dict(profile_id="team", revision=1))) for i in (1237, 1238)]
        self.req["effect"]["target"]["leader"] = AGENTS[0]
        self.verify("hire2", "chat_staffing", dict(mode="hire", people=people, create=2, transfer=0),
                    [dict(runs=0), dict(runs=1), dict(transfer=1), dict(people=[people[0]] * 2),
                     dict(target=dict(self.req["effect"]["target"], group={"name": "unrequested"})),
                     dict(people=[people[0], dict(people[1], id=AGENTS[1])]),
                     dict(people=[people[0], dict(people[1], role="leader")])])

    def test_replay_requires_the_original_unchanged_file(self):
        with TemporaryDirectory() as folder:
            path = Path(folder) / "app.tar"
            path.write_bytes(b"abc")
            original = artifact_state(path)
            self.assertEqual(original, artifact_state(path))
            path.write_bytes(b"def")
            self.assertNotEqual(original, artifact_state(path))
            copy = path.with_suffix(".new")
            copy.write_bytes(b"abc")
            copy.replace(path)
            self.assertNotEqual(original, artifact_state(path))
            path.unlink()
            with self.assertRaises(FileNotFoundError):
                artifact_state(path)
            path.symlink_to(__file__)
            with self.assertRaises(AssertionError):
                artifact_state(path)

    def test_no_account_or_model_change(self):
        change = dict(field="effort", after="high")
        seat = dict(person=dict(id=AGENTS[1]), changed_fields=[change])
        self.verify("config1", "chat_assignment", dict(action="runtime", seats=[seat], create=[]),
                    [dict(seats=[dict(seat, person=dict(id=AGENTS[0]))]),
                     dict(seats=[dict(seat, changed_fields=[change, dict(field="model", after="new")])])])


if __name__ == "__main__":
    unittest.main()
