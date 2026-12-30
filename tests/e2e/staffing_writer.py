"""Exercise the writer 60 fence with a real writer 59 and disposable state."""
import argparse
import os
from pathlib import Path
import tempfile

from writer_rehearsal import Rehearsal, digest, read, refused, writer


def rehearse(old, candidate):
    os.umask(0o077)
    binary = candidate / "agent-channel"
    with tempfile.TemporaryDirectory(prefix="w60-") as tmp:
        lab = Rehearsal(Path(tmp))
        with lab.daemon(old / "agent-channel") as daemon:
            lab.api("secretary", action="status")
            pause = lab.doctor(old, "--pause")["maintenance"]
            assert daemon.wait(timeout=10) == 0 and pause["phase"] == "paused"
        assert writer(lab.mailbox) == 59
        bundle = lab.home / "original"
        checksum = lab.doctor(old, "--backup", bundle)["sha256"]
        assert lab.doctor(old, "--verify-backup", bundle, "--digest", checksum)["verified"]
        before = digest(lab.mailbox)
        assert not lab.storage(binary)["writable"]
        assert digest(lab.mailbox) == before
        assert lab.doctor(old, "--resume", pause["id"])["writable"]
        report = lab.storage(binary, "storage-migrate")
        assert writer(lab.mailbox) == 60
        assert lab.storage(binary, "storage-migrate")["counts"] == report["counts"]
        refused(lab, old / "agent-channel")
        for _ in range(2):
            with lab.daemon(binary):
                lab.api("secretary", action="status")
        for version, bins in [(59, old), (60, candidate)]:
            dest = lab.home / f"isolated-{version}"
            args = ("--restore", bundle, "--into", dest, "--digest", checksum)
            result = lab.doctor(bins, *args)
            assert result["phase"] == "isolated" and lab.doctor(bins, *args) == result
            path = dest / "copy/state/mailbox.sqlite3"
            assert writer(path) == version
            with read(path) as db:
                assert not db.execute("PRAGMA foreign_key_check").fetchall()
                assert db.execute("SELECT count(*) FROM work_runs").fetchone() == (0,)
    print("59 backup, migration, 59 rejection, 60 restart and isolated 59/60 restores passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--writer-59", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    options = parser.parse_args()
    if not __debug__:
        parser.error("run with assertions enabled")
    rehearse(options.writer_59.resolve(strict=True), options.candidate.resolve(strict=True))
