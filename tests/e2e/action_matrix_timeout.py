"""Opt-in timeout regression. Requires release binaries and tmux, no models."""
from argparse import Namespace
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import action_matrix as matrix
from roadmap_lab import Lab
from terminal_lab import Terminal


def probe(case, report):
    signal.signal(signal.SIGINT, signal.default_int_handler)
    with tempfile.TemporaryDirectory() as home:
        lab = Lab(Path(home))
        with lab.serve() as daemon, Terminal(lab).open() as tty:
            peer = report.with_name("peer.sock")
            if case == "peer":
                # Stay live until the parent has cleaned both failed fixtures.
                peer.symlink_to(lab.home / "terminal.sock")
                for other in ("interrupt", "stuck"):
                    path = report.with_name(other + ".json")
                    lab.until(lambda: path.exists() and not Path(json.loads(path.read_text())["tmp"]).exists(),
                              bool, timeout=30)
                tty.wait("Conversation")
                assert daemon.poll() is None
                report.write_text(json.dumps([["fixture", "probe", "", "both"]]))
                return

            pids = [os.getpid(), daemon.pid, *map(int, tty.run(
                "list-panes", "-a", "-F", "#{pid} #{pane_pid}").split())]
            if case == "stuck":
                lab.until(peer.exists, bool, timeout=12)
                # A link inside the failed fixture must not give it ownership.
                (lab.home / "other").mkdir()
                (lab.home / "other/terminal.sock").symlink_to(peer)
                signal.signal(signal.SIGINT, signal.SIG_IGN)
                signal.signal(signal.SIGTERM, signal.SIG_IGN)
                # Like a host, this process leaves the daemon's process group.
                worker = subprocess.Popen(["sleep", "60"], process_group=0)
                pids.append(worker.pid)
            metadata = report.with_suffix(".tmp")
            metadata.write_text(json.dumps(dict(tmp=tempfile.gettempdir(), pids=pids)))
            metadata.replace(report.with_suffix(".json"))
            try:
                time.sleep(60)
            finally:
                report.with_suffix(".unwound").touch()


class TimeoutTest(unittest.TestCase):
    def test_timeout_cleans_only_the_failed_cases_and_preserves_summary(self):
        run = matrix.run

        def limited(case, binary, folder):
            return run(case, binary, folder, timeout=45 if case == "peer" else 15, grace=2)

        with tempfile.TemporaryDirectory() as root:
            report = Path(root) / "report"
            args = Namespace(cases=("interrupt", "stuck", "peer"), jobs=3, report=report, full=False)
            # These synthetic children only exercise process cleanup. They do
            # not build a Rust test binary or prove any retired selectors.
            with patch.multiple(matrix, __file__=__file__, run=limited, build=lambda: "unused",
                                retired_selectors=lambda _binary: set()):
                with self.assertRaisesRegex(SystemExit, "incomplete action matrix"):
                    matrix.collect(args)
            summary = json.loads((report / "summary.json").read_text())
            self.assertCountEqual(summary["failures"], ["interrupt", "stuck"])
            self.assertFalse(summary["full"])
            self.assertEqual(summary["paired"], ["probe"])
            self.assertCountEqual(summary["missing"], summary["operations"])
            self.assertTrue((report / "interrupt.unwound").exists())
            self.assertFalse((report / "stuck.unwound").exists())
            for case in summary["failures"]:
                self.assertIn("timed out", (report / f"{case}.log").read_text())
                meta = json.loads((report / f"{case}.json").read_text())
                self.assertFalse(Path(meta["tmp"]).exists())
                for pid in meta["pids"]:
                    state = subprocess.run(["ps", "-p", str(pid), "-o", "stat="],
                                           capture_output=True, timeout=3).stdout.strip()
                    # A detached grandchild may still be waiting for init to reap it.
                    self.assertTrue(not state or state.startswith(b"Z"), (case, pid, state))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--child"]:
        probe(sys.argv[2], Path(sys.argv[4]))
    else:
        unittest.main()
