"""Exercise adjacent writer fences from 59 through 67 with disposable state."""
import argparse
import os
from pathlib import Path
import tempfile

from writer_checks import CURRENT_WRITER, check_counts, check_mailbox, check_report, digest, read
from writer_rehearsal import Rehearsal, backup, isolated, refused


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
        check_mailbox(lab.mailbox, source)
        bundle = lab.home / "original"
        checksum = backup(lab, old, bundle, source, {})
        before = digest(lab.mailbox)
        status = lab.storage(binary)
        check_report(status, source)
        assert status["writable"] is False and status["maintenance"]["id"] == pause["id"]
        assert digest(lab.mailbox) == before
        assert lab.doctor(old, "--resume", pause["id"])["writable"]
        report = lab.storage(binary, "storage-migrate")
        check_report(report, target)
        check_mailbox(lab.mailbox, target)
        check_counts(target, report["counts"])
        assert lab.storage(binary, "storage-migrate")["counts"] == report["counts"]
        refused(lab, old / "agent-channel")
        for _ in range(2):
            with lab.daemon(binary):
                lab.api("secretary", action="status")
            check_mailbox(lab.mailbox, target)
        # Keep the upgraded backup independent of the old-writer rescue copy.
        current = lab.home / "upgraded"
        sha = backup(lab, candidate, current, target, {})
        before = digest(lab.mailbox)
        for version, bins, archive, key, label in [
                (source, old, bundle, checksum, "rollback"),
                (target, candidate, bundle, checksum, "forward"),
                (target, candidate, current, sha, "current")]:
            path = isolated(lab, bins, archive, key, lab.home / label, version, {})
            with read(path) as db:
                assert not db.execute("PRAGMA foreign_key_check").fetchall()
                assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (0,)
        assert digest(lab.mailbox) == before
    print(f"{source} backup, migration, {source} rejection, {target} restart and isolated restores passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    writers = parser.add_mutually_exclusive_group(required=True)
    for version in range(59, CURRENT_WRITER):
        writers.add_argument(f"--writer-{version}", type=Path)
    parser.add_argument("--candidate", type=Path, required=True)
    options = parser.parse_args()
    if not __debug__:
        parser.error("run with assertions enabled")
    source = next(n for n in range(59, CURRENT_WRITER) if getattr(options, f"writer_{n}"))
    old = getattr(options, f"writer_{source}")
    rehearse(old.resolve(strict=True), options.candidate.resolve(strict=True), source)
