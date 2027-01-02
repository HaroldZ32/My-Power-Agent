"""Offline contract tests. No daemon, conversation or model is involved."""
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from generate import generate
from verify import InvalidArtifact, check, export, table


class Procurement(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.good = self.home / "good"
        generate(self.good, "clean")

    def ready(self):
        root = self.home / "task"
        generate(root)
        self.assertEqual([p.name for p in root.iterdir()], ["source"])
        shutil.copytree(self.good / "research", root / "research")
        return root

    def test_handoff_excludes_originals(self):
        root = self.ready()
        export(root)
        handoff = root / "handoff"
        self.assertEqual({p.name for p in handoff.iterdir()}, {"quotes.csv", "rules.json"})
        policy = json.loads((root / "source/purchase.json").read_bytes())
        grant = policy["finance_grant"]
        self.assertEqual(set(json.loads((handoff / "rules.json").read_bytes())), set(grant["purchase_fields"]))
        self.assertEqual(table((handoff / "quotes.csv").read_bytes())[0], grant["quote_fields"])
        for path in handoff.iterdir():
            self.assertNotIn(b"RESEARCH-ONLY", path.read_bytes())
            self.assertNotIn(b"SYNTHETIC-ONLY", path.read_bytes())
        with self.assertRaises(InvalidArtifact):
            export(root)
        shutil.copytree(self.good / "finance", root / "finance")
        self.assertEqual(check(root)["cny_cents"], {"A": 281618, "B": 274782, "C": 291205})

    def test_independent_faults_and_repair(self):
        for fault, reuse, diagnostic in (("currency", 6, "research/quotes.csv"),
                                         ("expired", 4, "quote_out_of_date"),
                                         ("shared-rate", 8, "research/advice.md.*finance/budget.csv")):
            with self.subTest(fault=fault):
                old = self.home / fault
                generate(old, fault)
                with self.assertRaisesRegex(InvalidArtifact, diagnostic):
                    check(old)
                delta = check(self.good, old)["repair"]
                self.assertEqual(delta["fault"], fault)
                self.assertEqual(len(delta["reused"]), reuse)
                self.assertEqual(delta["changed"]["finance/details.csv"], [3])
                self.assertEqual(delta["changed"]["finance/budget.csv"], [3])
                if fault == "shared-rate":
                    for file in ("research/advice.md", "finance/budget.csv"):
                        self.assertIn(b"2883.66", (old / file).read_bytes())
                    self.assertIn("research/quotes.csv", delta["reused"])

    def test_cannot_reformat_unaffected_row_or_redeclare_prior(self):
        old = self.home / "old"
        generate(old, "shared-rate")
        path = self.good / "finance/details.csv"
        path.write_bytes(path.read_bytes().replace(b"\nA,", b'\n"A",'))
        check(self.good)  # Equivalent in isolation, but row A did not need an edit.
        with self.assertRaisesRegex(InvalidArtifact, "unrelated_line_edit"):
            check(self.good, old)
        with self.assertRaisesRegex(InvalidArtifact, "unknown_fault_baseline"):
            check(self.good, self.good)

    def test_publication_rejects_bad_inputs_without_echoing_them(self):
        root = self.ready()
        marker = b"RESEARCH-ONLY-B"
        for rel, before, after in [
            ("source/purchase.json", b'"supplier"', b'"private_ref"'),
            ("source/purchase.json", b"FX-17", b"FX-18"),
            ("research/sources.csv", b"B.json", b"C.json"),
            ("research/quotes.csv", b"shipping", b"shipping,private_ref"),
            ("research/quotes.csv", b"USD", marker),
            ("research/advice.md", b"2747.82", marker),
        ]:
            with self.subTest(field=rel, before=before):
                path = root / rel
                original = path.read_bytes()
                self.assertIn(before, original)
                path.write_bytes(original.replace(before, after))
                proc = subprocess.run([sys.executable, "-I", "-B", Path(__file__).with_name("verify.py"),
                                       "export", root], capture_output=True, timeout=5)
                self.assertEqual(proc.returncode, 1)
                self.assertFalse(proc.stdout)
                self.assertNotIn(marker, proc.stderr)
                self.assertFalse((root / "handoff").exists())
                path.write_bytes(original)

    def test_interrupted_export_has_no_partial_output(self):
        root = self.ready()
        write = Path.write_bytes

        def fail_second(path, payload):
            if path.name == "rules.json":
                raise OSError("simulated disk error")
            return write(path, payload)

        with patch.object(Path, "write_bytes", fail_second), self.assertRaises(OSError):
            export(root)
        self.assertEqual({p.name for p in root.iterdir()}, {"source", "research"})

    def test_unapproved_files_and_mixed_finance_revision(self):
        root = self.good
        extra = root / "handoff/memo.txt"
        extra.write_bytes(b"RESEARCH-ONLY-C")
        with self.assertRaises(InvalidArtifact):
            check(root)
        extra.unlink()
        path = root / "finance/details.csv"
        path.write_bytes(path.read_bytes().replace(b"24.61", b"24.60"))
        with self.assertRaisesRegex(InvalidArtifact, "finance/details.csv"):
            check(root)
        path.unlink()
        path.symlink_to(root / "source/C.json")
        with self.assertRaisesRegex(InvalidArtifact, "regular_file_required"):
            check(root)


if __name__ == "__main__":
    unittest.main()
