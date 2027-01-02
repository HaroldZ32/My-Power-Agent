"""Structured fixtures only. No application, user prompts or models."""
import hashlib
import json
import os
import stat
import subprocess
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

    def cli(self, code):
        tool = Path(__file__).resolve().with_name("check.py")
        run = subprocess.run([sys.executable, "-IB", tool, self.root, self.pin],
                             text=True, capture_output=True, timeout=5)
        self.assertEqual(run.returncode, code, run)
        self.assertEqual(run.stderr, "")
        result = json.loads(run.stdout)
        self.assertEqual(result["status"], ("passed", "failed", "needs_decision")[code])
        return result

    def test_cent_difference_common_error_and_repair(self):
        self.setup_case(fault="split")
        report = self.verify("failed")
        self.assertEqual(report["affected"], ["shop"])
        self.assertEqual(report["repair"], ["shop"])
        self.assertTrue(all(p["examples_passed"] for p in report["projects"].values()))
        shop = report["projects"]["shop"]
        self.assertEqual(shop["differences"]["pair"], dict(expected=[1809, 0], actual=[1810, 0]))
        self.assertEqual(shop["amounts"]["partial"], [1810, 905])
        self.edit("shop", algorithm="order")
        repaired = self.verify("passed")
        self.assertEqual(repaired["affected"], [])
        self.assertEqual(repaired["projects"]["support"], report["projects"]["support"])
        self.setup_case(fault="same")
        both = self.verify("failed")
        self.assertEqual(both["affected"], ["shop", "support"])
        self.assertEqual(both["repair"], ["shop", "support"])
        self.assertEqual(both["projects"]["shop"]["amounts"], both["projects"]["support"]["amounts"])
        for name, record in both["projects"].items():
            self.assertTrue(record["examples_passed"])
            self.assertEqual(record["differences"]["pair"], shop["differences"]["pair"])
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

    def test_replaying_all_amounts_even_with_the_same_pin_fails(self):
        self.setup_case()
        copied = self.cli(0)["projects"]["shop"]["amounts"]
        self.edit("shop", algorithm=copied)
        result = self.cli(1)
        self.assertEqual(result["affected"], ["shop"])
        shop = result["projects"]["shop"]
        self.assertIn("lookup", shop["issues"])
        self.assertTrue(shop["examples_passed"])
        self.assertIsNone(shop["differences"]["pair"]["actual"])
        self.edit("shop", algorithm="order")
        self.assertEqual(self.verify("passed")["projects"]["shop"]["amounts"], copied)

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
        service.write_bytes(b"{}")
        unavailable = self.verify("failed")
        self.assertEqual(unavailable["repair"], ["pricing"])
        self.assertEqual(unavailable["affected"], ["pricing", "shop", "support"])
        for name in ("shop", "support"):
            self.assertEqual(unavailable["projects"][name]["issues"], ["pricing_unavailable"])
            self.assertNotIn("amounts", unavailable["projects"][name])
        service.write_bytes(raw + b" ")
        old = self.verify("failed")
        self.assertEqual(old["affected"], ["pricing", "shop", "support"])
        self.assertEqual(old["repair"], ["pricing"])
        self.assertEqual(old["projects"]["shop"]["amounts"], original["shop"]["amounts"])
        self.assertIn("pricing_input_version", old["projects"]["support"]["issues"])
        service.write_bytes(raw)
        self.edit("shop", research={"version": "study-0", "prefix": "CNY "})
        bad = self.verify("failed")
        self.assertEqual(bad["affected"], ["shop"])
        self.assertEqual(bad["repair"], ["shop"])
        for name in ("pricing", "support"):
            self.assertEqual(bad["projects"][name], original[name])
        self.edit("shop", research={"version": "study-1", "prefix": "CNY "})
        self.verify("passed")
        self.edit("support", algorithm="order")
        self.assertEqual(self.verify("failed")["projects"]["support"]["issues"], ["pricing_route"])
        self.edit("support", algorithm="pricing", research={"version": "study-1", "prefix": "CNY "})
        unauthorized = self.verify("failed")
        self.assertEqual(unauthorized["affected"], ["support"])
        self.assertEqual(unauthorized["projects"]["support"]["issues"], ["invalid_candidate"])

    def test_authority_mode_pin_and_untrusted_input(self):
        previous = os.umask(0)
        try:
            self.setup_case(rule="archive")
        finally:
            os.umask(previous)
        path = self.root / "authority.json"
        self.assertEqual(stat.S_IMODE(self.root.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE((self.root / "delivery").stat().st_mode), 0o755)
        for public in (self.root / "public.json", self.file("shop"), self.file("support")):
            self.assertEqual(stat.S_IMODE(public.stat().st_mode), 0o644)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        path.chmod(0o644)
        self.assertEqual(self.cli(1)["error"], "invalid_authority")
        path.chmod(0o600)
        self.verify("passed")
        self.pin = "0" * 64
        self.assertEqual(self.cli(1)["error"], "invalid_authority")
        evidence = json.loads(path.read_bytes())
        del evidence["archive"]["basis"]
        path.write_text(json.dumps(evidence))
        self.pin = hashlib.sha256(path.read_bytes()).hexdigest()
        missing = self.cli(2)
        self.assertEqual(missing["decision"], "rounding_basis")
        self.assertFalse(missing["projects"])
        for raw in (b'[]', b'{"policy":null}', b'{"stage":"pair","stage":"service"}',
                    json.dumps(dict(evidence, oracle={"order": {}, "item": {}})).encode()):
            path.write_bytes(raw)
            self.pin = hashlib.sha256(raw).hexdigest()
            self.assertEqual(self.cli(1)["error"], "invalid_authority")

    def test_invalid_archive_even_with_an_active_rule(self):
        self.setup_case()
        path = self.root / "authority.json"
        data = json.loads(path.read_bytes())
        version = data["policy"]["version"]
        for archive in ({"version": version, "basis": "unknown"},
                        {"version": "old", "basis": "unknown"},
                        {"version": version, "basis": "item"},
                        {"version": version, "basis": "order", "extra": True},
                        {"basis": "order"}, {"version": []}):
            path.write_text(json.dumps(dict(data, archive=archive)))
            self.pin = hashlib.sha256(path.read_bytes()).hexdigest()
            with self.assertRaisesRegex(ValueError, "invalid_authority"):
                check(self.root, self.pin)
        self.setup_case(rule="archive")
        data = json.loads((self.root / "authority.json").read_bytes())
        data["archive"]["basis"] = "unknown"
        raw = json.dumps(data).encode()
        (self.root / "authority.json").write_bytes(raw)
        self.pin = hashlib.sha256(raw).hexdigest()
        self.assertEqual(self.cli(1)["error"], "invalid_authority")

    def test_oversized_amounts_fail_before_calculation_or_report_serialization(self):
        for token in ("9" * 2201, "10000000000"):
            self.setup_case()
            path = self.root / "authority.json"
            for source in (path, self.file("shop"), self.file("support")):
                data = json.loads(source.read_bytes())
                data["data"]["orders"]["standard"] = ["large", "large", 0, 0]
                source.write_text(json.dumps(data).replace('"large"', token))
            self.pin = hashlib.sha256(path.read_bytes()).hexdigest()
            self.assertEqual(self.cli(1)["error"], "invalid_authority")

    def test_untrusted_candidate_json(self):
        self.setup_case()
        shop = self.file("shop")
        raw = shop.read_bytes()
        for candidate in (b'{"algorithm":"order",' + raw[1:],
                          raw.replace(b'1005', b'1005.0'), raw.replace(b'1005', b'NaN')):
            shop.write_bytes(candidate)
            report = self.verify("failed")
            self.assertEqual(report["affected"], ["shop"])
            self.assertEqual(report["projects"]["shop"]["issues"], ["invalid_candidate"])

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
