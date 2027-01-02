"""Offline contract tests. No daemon, conversation or model is involved."""
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

TOOLS = Path(__file__).resolve().parent


def sibling(name):
    # Both unittest discovery and isolated (-I) execution use this exact pair.
    spec = importlib.util.spec_from_file_location("w21_" + name, TOOLS / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


writer, verifier = sibling("generate"), sibling("verify")
generate, InvalidArtifact = writer.generate, verifier.InvalidArtifact
check, export, table = verifier.check, verifier.export, verifier.table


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

    def cli(self, name, *args, code=0):
        proc = subprocess.run([sys.executable, "-I", "-B", TOOLS / name, *args],
                              cwd=self.home, capture_output=True, timeout=5)
        self.assertEqual(proc.returncode, code)
        self.assertNotIn(b"Traceback", proc.stderr)
        if code:
            self.assertFalse(proc.stdout)
        return proc

    def test_cli_requires_new_destination_and_valid_arguments(self):
        case = self.home / "case"
        self.cli("generate.py", case, "--example", "clean")
        checked = self.cli("verify.py", "check", case).stdout
        self.assertEqual(json.loads(checked)["scope"], "artifacts_only")
        self.cli("generate.py", case, code=1)
        self.assertEqual(self.cli("verify.py", "check", case).stdout, checked)
        self.cli("verify.py", "export", case, "--previous", self.good, code=2)
        unused = self.home / "unused"
        self.cli("generate.py", unused, "--example", "unknown", code=2)
        self.assertFalse(unused.exists())

    def test_export_from_a_nested_directory_stages_outside_the_input(self):
        root = self.ready()
        via_child = root / "research" / ".."
        with patch.object(verifier.tempfile, "TemporaryDirectory",
                          wraps=tempfile.TemporaryDirectory) as staging:
            exported = export(str(via_child))
        self.assertEqual(staging.call_args.kwargs["dir"].resolve(), self.home.resolve())
        self.assertTrue(exported["fields_checked"])
        shutil.rmtree(root / "handoff")
        report = self.cli("verify.py", "export", via_child)
        self.assertEqual(json.loads(report.stdout), exported)

    def test_handoff_excludes_originals(self):
        root = self.ready()
        export(root)
        handoff = root / "handoff"
        for path in (root, *root.iterdir(), self.good, *self.good.iterdir()):
            self.assertEqual(path.stat().st_mode & 0o077, 0)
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

    def test_purchase_date_and_no_affordable_quote(self):
        purchase = self.good / "source/purchase.json"
        original = purchase.read_bytes()
        for day in (b"2026-11-09", b"2026-11-11"):
            with self.subTest(day=day):
                purchase.write_bytes(original.replace(b"2026-11-10", day))
                with self.assertRaisesRegex(InvalidArtifact, "quote_out_of_date"):
                    check(self.good)
        root = self.home / "over"
        root.mkdir(mode=0o700)
        policy, rows = writer.inputs(root / "source", False)
        policy["budget"] = "0.01"
        writer.example(root, policy, rows, "clean")
        text = (root / "research/advice.md").read_text(encoding="utf-8")
        self.assertEqual(text.count("超出预算"), 3)
        self.assertNotIn("首选", text)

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

    def test_advice_requires_physical_rows_before_and_after_repair(self):
        old = self.home / "old"
        generate(old, "shared-rate")
        path = self.good / "research/advice.md"
        original = path.read_bytes()
        for separator in ("\f", "\u2028", "\u0085"):
            with self.subTest(separator=separator):
                path.write_bytes(original.replace(b"\n", separator.encode(), 1))
                for previous in (None, old):
                    with self.assertRaisesRegex(InvalidArtifact, "research/advice.md"):
                        check(self.good, previous)
        path.write_bytes(original.replace(b"\n", b"\r\n"))
        check(self.good)
        with self.assertRaisesRegex(InvalidArtifact, "unrelated_line_edit"):
            check(self.good, old)

    def test_publication_rejects_bad_inputs_without_echoing_them(self):
        root = self.ready()
        marker = b"RESEARCH-ONLY-B"
        for rel, before, after in [
            ("source/purchase.json", b'"supplier"', b'"private_ref"'),
            ("source/purchase.json", b"FX-17", b"FX-18"),
            ("source/B.json", b'"private_ref"', marker),  # Malformed JSON with a private value.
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
                proc = self.cli("verify.py", "export", root, code=1)
                self.assertNotIn(marker, proc.stderr)
                self.assertFalse((root / "handoff").exists())
                path.write_bytes(original)

    def test_rejects_hard_links_and_oversize_files_before_export(self):
        root = self.ready()
        path = root / "research/quotes.csv"
        extra = self.home / "link"
        extra.hardlink_to(path)
        with self.assertRaisesRegex(InvalidArtifact, "unsafe_file"):
            export(root)
        self.assertFalse((root / "handoff").exists())
        extra.unlink()
        path.write_bytes(b"x" * 65537)
        with self.assertRaisesRegex(InvalidArtifact, "unsafe_file"):
            export(root)
        self.assertFalse((root / "handoff").exists())

    def test_interrupted_export_has_no_partial_output(self):
        root = self.ready()
        write = Path.write_bytes

        def fail_second(path, payload):
            self.assertNotIn(root, path.parents)
            if path.name == "rules.json":
                raise OSError("simulated disk error")
            return write(path, payload)

        with patch.object(Path, "write_bytes", fail_second), self.assertRaises(OSError):
            export(root)
        self.assertEqual({p.name for p in root.iterdir()}, {"source", "research"})
        leftover = self.home / ".w21-interrupted"
        leftover.mkdir(mode=0o700)
        fragment = leftover / "quotes.csv"
        fragment.write_bytes(b"incomplete")
        export(root)
        self.assertEqual(fragment.read_bytes(), b"incomplete")
        self.assertEqual((root / "handoff/quotes.csv").read_bytes(),
                         (self.good / "handoff/quotes.csv").read_bytes())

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
