"""Small parser fixtures only. No historical scenario, model, or mailbox runs."""
import unittest

import v26_matrix as matrix


class MatrixChecks(unittest.TestCase):
    def test_denominator(self):
        rows = matrix.manifest()
        self.assertEqual(len(rows), 108)
        self.assertEqual(len({n for _, names, _ in rows.values() for n in names}), 22)
        self.assertEqual(sum(len(names) for _, names, _ in rows.values()), 157)
        self.assertEqual(sum(len(names) for r, names, _ in rows.values() if r != "retired"), 151)

    def compare(self, checks, route="review", paired=False):
        rows = {"tool.value": (route, {"group"}, {"code"})}
        evidence = [["code", "tool", "value", check, key] for check, key in checks]
        summary = [row[:-1] for row in evidence]
        if paired:
            summary.append(["code", "tool", "value", "both"])
        report = dict(cases={"group": summary}, failures=[], receipts={"group": evidence})
        return matrix.compare(rows, report)

    def test_review_and_replay_require_same_key(self):
        valid = self.compare([("review", "a"), ("replay", "a")], paired=True)
        self.assertEqual(valid["missing"] + valid["errors"], [])
        split = self.compare([("review", "a"), ("replay", "b")], paired=True)
        self.assertTrue(split["errors"] and split["missing"])

    def test_reused_key_cannot_cover_another_group(self):
        expected = {"tool.value": ("direct", {"one", "two"}, {"code"})}
        row = ["code", "tool", "value", "direct_replay"]
        report = dict(cases={name: [row] for name in ("one", "two")}, failures=[],
                      receipts={name: [[*row, "same"]] for name in ("one", "two")})
        result = matrix.compare(expected, report)
        self.assertEqual(result["direct_memberships"], 1)
        self.assertTrue(result["missing"] and result["errors"])
        del report["receipts"]
        self.assertTrue(matrix.compare(expected, report)["errors"])

    def test_direct_requires_direct_receipt(self):
        valid = self.compare([("direct_replay", "a")], route="direct")
        self.assertEqual(valid["direct_memberships"], 1)
        self.assertEqual(valid["missing"] + valid["errors"], [])
        review = self.compare([("review", "a"), ("replay", "a")], route="direct", paired=True)
        self.assertTrue(review["missing"])
        self.assertTrue(self.compare([("direct_replay", "a")])["errors"])

    def test_reject_replayed_denial_or_retired_entry(self):
        denied = self.compare([("denied_replay", "a")])
        self.assertEqual(denied["denied_replays"], 1)
        self.assertTrue(denied["missing"])
        conflict = self.compare([("direct_replay", "a"), ("denied_replay", "a")], route="direct")
        self.assertTrue(conflict["errors"])
        for mark in ["review", "replay", "direct_replay"]:
            self.assertTrue(self.compare([(mark, "a")], route="retired")["errors"])


if __name__ == "__main__":
    unittest.main()
