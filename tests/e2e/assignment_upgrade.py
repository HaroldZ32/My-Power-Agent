"""Exercise a real previous writer (60–67) against an upgraded fixture.

Only the disposable M16 fixture is populated by SQL. No configured mailbox,
harness, model or installed agent is used. Pass the previous agent-channel
as a positional argument and the candidate with --candidate.
"""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from writer_checks import CURRENT_WRITER, check_counts, check_mailbox, check_report, digest, read
from writer_rehearsal import Rehearsal, refused

FIXTURE = Path(__file__).resolve().parents[1] / "fixtures/m16-mailbox.sql"
ARRANGEMENT = Path(__file__).resolve().parent / "fixtures/writer-65-arrangement.sql"


def history(path, extra=()):
    """The paused root, its unfinished Run and the pending decision must survive."""
    with read(path) as db:
        return {table: db.execute(f"SELECT * FROM {table} ORDER BY rowid").fetchall()
                for table in ("projects", "project_instances", "work_boards", "work_runs",
                              "director_entries", "project_issues", *extra)}


def check_pending(report):
    for key in ("projects", "orders", "unfinished_runs", "pending_proposals", "open_issues"):
        assert report["counts"][key] == 1, key
    project, = report["dispatch_inventory"]
    assert project["instance"] == "app-instance" and project["status"] == "paused"
    assert not project["continue"] and not project["closed"]
    order, = project["reconcile"]
    assert order["id"] == "WO-1" and order["reason"] == "unverified_attempt"


def seed_history(path, version):
    """Only add records already supported by the previous writer."""
    populated = {}
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("PRAGMA foreign_keys=ON")
        if version >= 65:
            db.executescript(ARRANGEMENT.read_text())
            populated.update(assignments=2, assignment_revisions=2, dispatch_call_items=2,
                             arrangement_revisions=1, arrangement_members=2)
        if version >= 64:
            db.execute("INSERT INTO work_retry_limits VALUES('app-instance','WO-1','CNY',200,1,'cap',10)")
            populated["work_retry_limits"] = 1
        if version >= 66:
            # A withdrawn adoption is historical evidence. 67 must not turn it
            # into a prerequisite or make it available on upgrade.
            db.execute("""INSERT INTO version_evidence VALUES(
                'g','old-link','former','app-instance','supported','delivery',2,'["digest"]',
                lower(hex(zeroblob(32))),NULL,NULL,NULL,20,90,'relation_revoked')""")
            db.execute("""INSERT INTO publication_adoptions VALUES(
                'a','old-link','former','app-instance','supported','receipt',NULL,NULL,'g',
                'WO-1',2,lower(hex(zeroblob(32))),'["digest"]',lower(hex(zeroblob(32))),30,90,
                'relation_revoked'),(
                'PA-x','old-link','former','app-instance','knowledge','contract','original',1,NULL,
                'WO-1',2,lower(hex(zeroblob(32))),'["title"]',lower(hex(zeroblob(32))),30,90,
                'relation_revoked')""")
            db.execute("""INSERT INTO version_operations VALUES
                ('former','op-g','relation.version.publish',lower(hex(zeroblob(32))),'g',20),
                ('app-instance','op-a','relation.adoption.bind',lower(hex(zeroblob(32))),'a',30),
                ('app-instance','op-x','relation.adoption.bind',lower(hex(zeroblob(32))),'PA-x',30)""")
            populated.update(version_evidence=1, publication_adoptions=2, version_operations=3)
    return populated


def pin_withdrawn_input(path):
    """Model the partial-restore hazard from tests/storage/required_input_writer.rs."""
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("PRAGMA foreign_keys=ON")
        db.execute("""INSERT INTO work_log(project,actor,request_id,request,response,created_ms)
            VALUES('app','0','req-x','{"action":"relation.input.set","order_id":"WO-1"}',
            '{"recorded":true,"version":5,"order_id":"WO-1","required":true}',40)""")
        db.execute("""UPDATE work_boards SET body=json_set(body,'$.required_inputs',json_object(
            'WO-1',json_object('id','PA-x','receipt','req-x','step',lower(hex(zeroblob(32))),
            'proof',lower(hex(zeroblob(32))),'expires_ms',90))) WHERE project='app'""")
        db.execute("""INSERT INTO run_environments(run,claim) VALUES('R-1',
            json_object('instance','app-instance','required_input_pin',lower(hex(zeroblob(32)))))""")
        assert db.execute("PRAGMA foreign_key_check").fetchall() == []
        assert db.execute("""
            SELECT a.id,a.invalid,l.request_id,w.id FROM work_boards b
            JOIN json_each(b.body,'$.required_inputs') j
            JOIN publication_adoptions a ON a.id=json_extract(j.value,'$.id') AND a.order_id=j.key
            JOIN work_log l ON l.project=b.project AND l.request_id=json_extract(j.value,'$.receipt')
            JOIN work_runs w ON w.project=b.project AND w.order_id=j.key AND w.ended_ms IS NULL
            JOIN run_environments e ON e.run=w.id
            WHERE json_extract(e.claim,'$.required_input_pin')=json_extract(j.value,'$.proof')
            """).fetchall() == [("PA-x", "relation_revoked", "req-x", "R-1")]


def revoked_member_grant(path):
    """Add one expired, explicitly revoked grant without claiming a Run."""
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("PRAGMA foreign_keys=ON")
        db.execute("""INSERT INTO joint_member_grants
            (id,consumer,step,step_version,authorization_digest,request,created_ms,expires_ms,revoked_ms)
            VALUES(lower(hex(zeroblob(16))),'app-instance','WO-1',2,
                   lower(hex(zeroblob(32))),'{}',20,90,30)""")


def verify(previous, current, target=CURRENT_WRITER, expected_previous=None):
    with tempfile.TemporaryDirectory(prefix="mpa-upgrade-") as temp:
        lab = Rehearsal(Path(temp))
        for name in ("state", "memory", "data"):
            (lab.root / name).mkdir(mode=0o700)
        hub = lab.root / "data/workspaces/app/hub.git"
        subprocess.run(["git", "init", "--bare", "-q", hub], check=True, cwd=lab.home,
                       env=lab.env, stdin=subprocess.DEVNULL, timeout=5)
        db = lab.mailbox
        with closing(sqlite3.connect(db)) as conn, conn:
            conn.executescript(FIXTURE.read_text())
            conn.execute("UPDATE projects SET hub_git_path=?", (str(hub),))
        original = history(db)
        old = lab.storage(previous, "storage-migrate")
        prior = old["databases"][0]["min_writer"]
        assert 60 <= prior < target, prior
        if expected_previous is not None:
            assert prior == expected_previous, prior
        check_report(old, prior)
        check_mailbox(db, prior)
        assert history(db) == original
        populated = seed_history(db, prior)
        assert history(db) == original
        rows = history(db, populated)
        before = digest(db)
        for binary in (previous, current):
            check = lab.storage(binary)
            check_report(check, prior)
            check_pending(check)
            assert check["writable"] is True and digest(db) == before
        migrated = lab.storage(current, "storage-migrate")
        check_report(migrated, target)
        check_pending(migrated)
        assert migrated["writable"] is True
        check_mailbox(db, target, populated=populated)
        check_counts(target, migrated["counts"], populated=populated)
        for table, count in populated.items():
            assert migrated["counts"][table] == count, table
        assert migrated["counts"]["dispatch_items"] == migrated["counts"]["dispatch_attempts"] == 0
        assert history(db, populated) == rows
        repeated = lab.storage(current, "storage-migrate")
        assert repeated["counts"] == migrated["counts"]
        assert history(db, populated) == rows

        # Use the candidate's real storage check before and after refusal.
        # For 66 -> 67 this also covers a pinned, no-longer-usable input.
        pinned = prior == 66 and target == 67
        if pinned:
            pin_withdrawn_input(db)
        revoked = prior == 67 and target == 68
        if revoked:
            revoked_member_grant(db)
            check_mailbox(db, target, populated=dict(populated, joint_member_grants=1))
        check = lab.storage(current)
        check_report(check, target)
        check_pending(check)
        if revoked:
            assert check["counts"]["joint_member_grants"] == 1
        assert check["writable"] is True
        refused(lab, previous)
        before = digest(db)
        assert lab.storage(current) == check and digest(db) == before
        print(json.dumps(dict(writer=prior, upgrade=target, refused=["storage-migrate", "serve"],
                              mailbox_unchanged=True, preserved=populated, pinned_input=pinned,
                              revoked_member_grant=revoked)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path, help="Previous agent-channel")
    parser.add_argument("--previous-writer", type=int, choices=range(60, CURRENT_WRITER))
    parser.add_argument("--candidate", type=Path, default=Path("target/release/agent-channel"))
    parser.add_argument("--candidate-writer", type=int, choices=range(61, CURRENT_WRITER + 1),
                        default=CURRENT_WRITER)
    args = parser.parse_args()
    if not __debug__:
        parser.error("run with Python assertions enabled")
    if args.previous_writer and args.previous_writer >= args.candidate_writer:
        parser.error("previous writer must precede the candidate")
    os.umask(0o077)
    verify(args.previous.resolve(strict=True), args.candidate.resolve(strict=True),
           args.candidate_writer, args.previous_writer)


if __name__ == "__main__":
    main()
