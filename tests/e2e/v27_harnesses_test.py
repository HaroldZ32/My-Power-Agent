"""Evidence validation without hosts, credentials or an online provider."""
import hashlib
from pathlib import Path
import tempfile
import unittest

from v27_harnesses import PROOFS, rust_evidence


class ReleaseEvidence(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "cargo.log"
        names = [name for group in PROOFS.values() for name in group]
        self.release = (
            "    Finished `release` profile [optimized] target(s) in 0.18s\n"
            "     Running tests/fixture.rs (target/release/deps/fixture)\n"
            f"running {len(names)} tests\n"
            + "".join(f"test fixture::{name} ... ok\n" for name in names)
            + f"test result: ok. {len(names)} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n"
            "   Doc-tests agent_channel\n"
            "running 0 tests\n"
            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
        )

    def read(self, content, candidate="candidate"):
        self.path.write_text(content)
        return rust_evidence(self.path, "candidate", candidate)

    def test_identical_build_and_all_named_checks(self):
        proof = self.read(self.release)
        self.assertEqual(proof["status"], "passed")
        self.assertEqual(proof["suites"], 2)
        self.assertEqual(proof["log_sha256"], hashlib.sha256(self.release.encode()).hexdigest())
        self.assertEqual(self.read(self.release, "other")["reason"], "revision_mismatch")
        name = PROOFS["publish_denied"][0]
        self.assertEqual(self.read(self.release.replace(name, "another"))["missing"], [name])

    def test_missing_end_of_release_suite_fails_even_after_all_named_tests_pass(self):
        for content in ("", self.release.split("   Doc-tests")[0], self.release.rsplit("test result:", 1)[0],
                        self.release.replace("`release`", "`test`"), self.release + "error: interrupted\n",
                        self.release + "     Running tests/later.rs\nrunning 1 test\n"):
            with self.subTest(tail=content[-60:]):
                self.assertEqual(self.read(content)["status"], "failed")


if __name__ == "__main__":
    unittest.main()
