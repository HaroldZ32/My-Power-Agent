"""Exercise the writer fences from 59 through 64 with disposable state."""
import argparse
import os
from pathlib import Path
import tempfile

from writer_rehearsal import Rehearsal, digest, read, refused, writer


def rehearse(old, candidate, source):
    target = source + 1
    os.umask(0o077)
    binary = candidate / "agent-channel"
    with tempfile.TemporaryDirectory(prefix=f"w{target}-") as tmp:
        lab = Rehearsal(Path(tmp))
        with lab.daemon(old / "agent-channel") as daemon:
            lab.api("secretary", action="status")
            pause = lab.doctor(old, "--pause")["maintenance"]
            assert daemon.wait(timeout=10) == 0 and pause["phase"] == "paused"
        assert writer(lab.mailbox) == source
        bundle = lab.home / "original"
        checksum = lab.doctor(old, "--backup", bundle)["sha256"]
        assert lab.doctor(old, "--verify-backup", bundle, "--digest", checksum)["verified"]
        before = digest(lab.mailbox)
        assert not lab.storage(binary)["writable"]
        assert digest(lab.mailbox) == before
        assert lab.doctor(old, "--resume", pause["id"])["writable"]
        report = lab.storage(binary, "storage-migrate")
        assert writer(lab.mailbox) == target
        assert lab.storage(binary, "storage-migrate")["counts"] == report["counts"]
        refused(lab, old / "agent-channel")
        for _ in range(2):
            with lab.daemon(binary):
                lab.api("secretary", action="status")
        for version, bins in [(source, old), (target, candidate)]:
            dest = lab.home / f"isolated-{version}"
            args = ("--restore", bundle, "--into", dest, "--digest", checksum)
            result = lab.doctor(bins, *args)
            assert result["phase"] == "isolated" and lab.doctor(bins, *args) == result
            path = dest / "copy/state/mailbox.sqlite3"
            assert writer(path) == version
            with read(path) as db:
                assert not db.execute("PRAGMA foreign_key_check").fetchall()
                assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (0,)
        # A backup already made with the upgraded writer must also be
        # restorable, independently of the old-writer rescue copy.
        current = lab.home / "upgraded"
        sha = lab.doctor(candidate, "--backup", current)["sha256"]
        assert lab.doctor(candidate, "--verify-backup", current, "--digest", sha)["verified"]
        dest = lab.home / "isolated-current"
        restore = ("--restore", current, "--into", dest, "--digest", sha)
        result = lab.doctor(candidate, *restore)
        assert result["phase"] == "isolated" and lab.doctor(candidate, *restore) == result
        restored = dest / "copy/state/mailbox.sqlite3"
        assert writer(restored) == target
        with read(restored) as db:
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
            assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (0,)
    print(f"{source} backup, migration, {source} rejection, {target} restart and isolated restores passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    writers = parser.add_mutually_exclusive_group(required=True)
    writers.add_argument("--writer-59", type=Path)
    writers.add_argument("--writer-60", type=Path)
    writers.add_argument("--writer-61", type=Path)
    writers.add_argument("--writer-62", type=Path)
    writers.add_argument("--writer-63", type=Path)
    parser.add_argument("--candidate", type=Path, required=True)
    options = parser.parse_args()
    if not __debug__:
        parser.error("run with assertions enabled")
    source, old = next((n, p) for n, p in enumerate(
        [options.writer_59, options.writer_60, options.writer_61, options.writer_62,
         options.writer_63], 59) if p)
    rehearse(old.resolve(strict=True), options.candidate.resolve(strict=True), source)
