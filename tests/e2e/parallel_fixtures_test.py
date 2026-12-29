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

    def test_matrix_retains_historical_arguments_and_excludes_canned_dialogue(self):
        from parallel_fixtures import read_queue

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Capture the NUL-delimited queue without launching any real fixture.
            (root / "agent-channel").touch(mode=0o700)
            scripts = root / "tests/e2e"
            scripts.mkdir(parents=True)
            (scripts / RUNNER.name).write_text("import sys\nsys.stdout.buffer.write(sys.stdin.buffer.read())\n")
            old = {f"OLD0{n}": f"previous {n}" for n in (20, 22, 30, 40, 50, 60, 70, 71)}
            env = dict(os.environ, **old, M71_BIN_DIR="writer 55", MPA_E2E_BIN_DIR=tmp)

            def queue(group):
                raw = subprocess.check_output(["bash", RUNNER.with_name("team_matrix.sh"), group],
                                              env=env, cwd=root, timeout=10)
                return list(read_queue(raw))

            historical = queue("all")
            self.assertEqual(len(historical), 156)
            archived = [row[2:] for row in historical if row[0] == "--not-run"]
            self.assertEqual(len(archived), 66)
            for name in ("chat_budget", "secretary_drafts", "secretary_paraphrases", "personal_tools"):
                self.assertIn([name], archived)
            self.assertIn(["team_070_upgrade", "--legacy-bin-dir", "previous 70"], archived)
            self.assertIn(["workbench_upgrade", "--legacy-bin-dir", "previous 22"], historical)
            active = []
            for group in ("forms", "host-protocol", "storage-upgrades", "protocol", "matter-transport"):
                active.extend(queue(group))
            self.assertTrue(all(row[0] != "--not-run" and row not in archived for row in active))
            self.assertIn(["matter_silence", "--probe-only"], active)
            self.assertIn(["matter_upgrade", "--legacy-bin-dir", "previous 71", "--expected-writer", "54"], active)
            self.assertIn(["matter_upgrade", "--legacy-bin-dir", "writer 55", "--expected-writer", "55"], active)

    def test_archive_entries_block_the_suite_without_running(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = root / "result.json"
            scripts = root / "tests/e2e"
            scripts.mkdir(parents=True)
            (scripts / "probe.py").write_text("from pathlib import Path\nPath('ran').touch()\n")
            (scripts / "old.py").write_text("from pathlib import Path\nPath('legacy').touch()\n")
            result = subprocess.run([sys.executable, "-B", RUNNER, "demo"], cwd=root,
                                    input=b"3\0--not-run\0fixed-dialogue\0old\0" b"1\0probe\0",
                                    capture_output=True, timeout=10,
                                    env=dict(os.environ, MPA_E2E_REPORT=str(report)))
            self.assertNotEqual(result.returncode, 0)
            self.assertTrue((root / "ran").exists())
            self.assertFalse((root / "legacy").exists())
            self.assertIn(b"0/2 failed, 1 not run", result.stderr)
            old, probe = json.loads(report.read_text())["results"]
            self.assertEqual(old, dict(case=["old"], status=None, not_run="fixed-dialogue"))
            self.assertEqual(probe["status"], 0)

    def test_empty_queue_and_invalid_limit_fail(self):
        for jobs in ("0", "17", "1"):
            result = subprocess.run([sys.executable, "-B", RUNNER, "demo"], input=b"",
                                    env=dict(os.environ, MPA_E2E_JOBS=jobs), capture_output=True)
            self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
