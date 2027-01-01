"""Counter semantics only. No model or daemon is started."""
import json
from pathlib import Path
import tempfile
import unittest

from daily_observation import pi_usage


class Usage(unittest.TestCase):
    def setUp(self):
        lab = tempfile.TemporaryDirectory()
        self.addCleanup(lab.cleanup)
        self.lab = Path(lab.name)

    def session(self, name, sid, *events):
        path = self.lab / name
        items = [dict(type="session", id=sid)] + [
            dict(type="message", id=key,
                 message=dict(role="assistant", model="a", provider="b", usage=counts,
                              content=[{"type": "text", "text": "excluded"}]))
            for key, counts in events]
        path.write_text("".join(json.dumps(item) + "\n" for item in items))
        return path

    def test_distinct_sessions_missing_counts_and_copies(self):
        first = self.session("one", "1", ("a", {"input": 5, "output": 0}))
        second = self.session("two", "2", ("a", {"input": 7, "cacheRead": False}), ("b", None))
        self.assertEqual(pi_usage([]), [])
        [row] = pi_usage([first, second, first])
        self.assertEqual(row["messages"], 3)
        self.assertEqual(row["observed"], dict(input=12, output=0, cacheRead=None,
                                               cacheWrite=None, totalTokens=None))
        self.assertEqual(row["coverage"], dict(input=2, output=1, cacheRead=0,
                                               cacheWrite=0, totalTokens=0))
        self.assertNotIn("excluded", json.dumps(row))

    def test_ambiguous_observations_do_not_count_as_success(self):
        first = self.session("a", "1", ("a", {"output": 6}))
        second = self.session("b", "1", ("a", {"output": 7}))
        with self.assertRaises(ValueError):
            pi_usage([first, second])
        with self.assertRaises(ValueError):
            pi_usage([self.session("c", None, ("a", {"output": 6}))])


if __name__ == "__main__":
    unittest.main()
