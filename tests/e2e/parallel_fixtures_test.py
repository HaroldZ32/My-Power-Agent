"""Exercise the parallel runner without a client install, network or a model."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


RUNNER = Path(__file__).with_name("parallel_fixtures.py").resolve()


class RunnerTest(unittest.TestCase):
    def test_overlap_failure_isolation_and_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = root / "first.json"
            scripts = root / "tests/e2e"
            scripts.mkdir(parents=True)
            # A serial runner cannot complete this handshake. Neither worker
            # can finish its part until it observes the other's ready file.
            (scripts / "probe.py").write_text("""
from pathlib import Path
import sys, time
name, peer, text = sys.argv[1:]
assert text == 'two words'
Path(name).touch()
deadline = time.monotonic() + 5
while not Path(peer).exists():
    assert time.monotonic() < deadline
    time.sleep(.01)
sys.exit(7 if name == 'a' else 0)
""")
            data = b"".join(b"4\0probe\0" + pair + b"two words\0"
                            for pair in (b"a\0b\0", b"b\0a\0", b"c\0a\0"))
            result = subprocess.run([sys.executable, "-B", RUNNER, "demo"], cwd=root,
                                    input=data, capture_output=True, timeout=15,
                                    env=dict(os.environ, MPA_E2E_JOBS="2", MPA_E2E_REPORT=str(report)))
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"1/3 failed", result.stderr)
            rows = json.loads(report.read_text())["results"]
            self.assertEqual({r["case"][1]: r["status"] for r in rows}, {"a": 7, "b": 0, "c": 0})

    def test_empty_queue_and_invalid_limit_fail(self):
        for jobs in ("0", "17", "1"):
            result = subprocess.run([sys.executable, "-B", RUNNER, "demo"], input=b"",
                                    env=dict(os.environ, MPA_E2E_JOBS=jobs), capture_output=True)
            self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
