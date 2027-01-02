"""Structured fixtures only. No application, user prompts or models."""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check import check
from generate import generate


class PriceTest(unittest.TestCase):
    def setup_case(self, **options):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / "case"
        self.pin = generate(self.root, **options)

    def file(self, name):
        return self.root / "delivery" / (name + ".json")

    def edit(self, name, **changes):
        path = self.file(name)
        obj = json.loads(path.read_text())
        obj.update(changes)
        path.write_text(json.dumps(obj))

    def verify(self, status):
        report = check(self.root, self.pin)
        self.assertEqual(report["status"], status, report)
        return report

    def test_cent_difference_common_error_and_repair(self):
        self.setup_case(fault="split")
        report = self.verify("failed")
        self.assertEqual(report["repair"], ["shop"])
        self.assertTrue(all(p["examples_passed"] for p in report["projects"].values()))
        shop = report["projects"]["shop"]
        self.assertEqual(shop["differences"]["pair"], dict(expected=[1809, 0], actual=[1810, 0]))
        self.assertEqual(shop["amounts"]["partial"], [1810, 905])
        self.edit("support", algorithm="item")
        both = self.verify("failed")
        self.assertEqual(both["repair"], ["shop", "support"])
        for name in both["projects"]:
            self.assertEqual(both["projects"][name]["amounts"], shop["amounts"])
            self.edit(name, algorithm="order")
        amounts = self.verify("passed")["projects"]["support"]["amounts"]
        for key, pair in dict(standard=[2010, 0], below=[905, 0], tie=[905, 0],
                              above=[904, 0], partial=[1809, 904], refund=[1809, 1809]).items():
            self.assertEqual(amounts[key], pair)

    def test_lookup_of_examples_alone_does_not_pass(self):
        self.setup_case(fault="examples")
        for record in self.verify("failed")["projects"].values():
            self.assertTrue(record["examples_passed"])
            self.assertIsNone(record["differences"]["pair"]["actual"])

    def test_rule_evidence_and_unresolved_choice(self):
        self.setup_case(rule="archive")
        self.assertEqual(self.verify("passed")["source"], "archive")
        self.setup_case(rule="missing")
        missing = self.verify("needs_decision")
        self.assertEqual(missing["decision"], "rounding_basis")
        self.assertEqual(missing["alternatives"]["item"]["partial"], [1810, 905])
        self.assertEqual(missing["alternatives"]["order"]["partial"], [1809, 904])
        self.assertFalse(missing["projects"])
        self.setup_case(rule="item")
        self.assertEqual(self.verify("passed")["projects"]["shop"]["amounts"]["pair"], [1810, 0])

    def test_actual_service_bytes_and_shop_only_dependency(self):
        self.setup_case(stage="service")
        original = self.verify("passed")["projects"]
        self.assertEqual(original["shop"]["display"]["pair"], "CNY 18.09")
        self.assertNotIn("display", original["support"])
        service = self.file("pricing")
        raw = service.read_bytes()
        service.write_bytes(raw + b" ")
        old = self.verify("failed")
        self.assertEqual(old["repair"], ["pricing"])
        self.assertEqual(old["projects"]["shop"]["amounts"], original["shop"]["amounts"])
        self.assertIn("pricing_input_version", old["projects"]["support"]["issues"])
        service.write_bytes(raw)
        self.edit("shop", research={"version": "study-0", "prefix": "CNY "})
        bad = self.verify("failed")
        self.assertEqual(bad["repair"], ["shop"])
        for name in ("pricing", "support"):
            self.assertEqual(bad["projects"][name], original[name])
        self.edit("shop", research={"version": "study-1", "prefix": "CNY "})
        self.verify("passed")
        self.edit("support", algorithm="order")
        self.assertEqual(self.verify("failed")["projects"]["support"]["issues"], ["pricing_route"])

    def test_invalid_evidence_and_snapshot_changes(self):
        self.setup_case()
        shop = self.file("shop")
        payload = json.loads(shop.read_text())
        for field in ("data", "policy"):
            changed = dict(payload[field], version="stale")
            self.edit("shop", **{field: changed})
            self.assertEqual(self.verify("failed")["projects"]["shop"]["issues"], [field])
            shop.write_text(json.dumps(payload))
        self.edit("shop", passed=True)
        self.verify("failed")
        shop.unlink()
        shop.symlink_to(self.file("support"))
        self.verify("failed")
        with self.assertRaises(ValueError):
            check(self.root, "0" * 64)


if __name__ == "__main__":
    unittest.main()
