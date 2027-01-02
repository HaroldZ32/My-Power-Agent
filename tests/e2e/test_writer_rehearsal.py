"""Offline tests of the writer rehearsal's assertions, without any daemon."""
import json
from pathlib import Path
import sqlite3
from subprocess import CompletedProcess
import tempfile
import unittest
from unittest.mock import patch

from assignment_upgrade import FIXTURE, history, pin_withdrawn_input, revoked_member_grant, seed_history
from writer_checks import GUARDS, LEDGERS, check_counts, check_mailbox, check_report
from writer_rehearsal import Rehearsal, backup, isolated, refused, snapshots


class WriterChecks(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.lab = Rehearsal(Path(tmp.name))
        self.path = self.lab.mailbox
        self.path.parent.mkdir()
        self.db = sqlite3.connect(self.path, isolation_level=None)
        self.addCleanup(self.db.close)
        self.db.executescript(FIXTURE.read_text())
        # A miniature schema is enough to test the verifier. Actual DDL,
        # constraints, writable state and migrations require the binaries.
        self.db.executescript("""
            CREATE TABLE mpa_format(slot,kind,min_writer);
            INSERT INTO mpa_format VALUES(1,'mailbox',67);
            CREATE TABLE run_environments(run,claim);
            CREATE TABLE work_log(project,actor,request_id,request,response,created_ms);
            CREATE TABLE project_links(id);
            CREATE TABLE project_knowledge(id);
            CREATE TABLE project_exports(id);
            CREATE TABLE personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms);
            CREATE TABLE dispatch_sources(id,issuer,device,request,audience,session,original,sealed,created_ms);
            CREATE TABLE assignments(id,source_id,item,operation_id,issuer,device,audience,origin_turn,
                needs_appointment,authority,revision,bound_uid,created_ms);
            CREATE TABLE assignment_revisions(assignment_id,revision,kind,turn,item,digest,origin_node,
                intent,project,project_uid,goal,constraints_json,sources,review_refs,authority,paused,created_ms);
            CREATE TABLE dispatch_call_items(source_id,protocol,op_kind,item,operation_id,assignment_ref);
        """)
        for version in range(64, 68):
            self.install(version)

    def install(self, version):
        for name, fields in LEDGERS.get(version, {}).items():
            self.db.execute(f"CREATE TABLE {name}({','.join(fields.split())})")
        for kind, name, table in GUARDS[version]:
            if kind == "trigger":
                self.db.execute(f"CREATE TRIGGER {name} BEFORE DELETE ON {table} BEGIN SELECT 1; END")
            elif name == "joint_member_active":
                self.db.execute(f"CREATE UNIQUE INDEX {name} ON {table}(consumer,step) WHERE revoked_ms IS NULL")
            else:
                field = self.db.execute(f"PRAGMA table_info({table})").fetchone()[1]
                self.db.execute(f"CREATE INDEX {name} ON {table}({field})")
        self.db.execute("UPDATE mpa_format SET min_writer=?", (version,))

    def test_version_boundaries_follow_removal_fixtures(self):
        self.install(68)
        for version in range(68, 63, -1):
            check_mailbox(self.path, version)
            self.db.executescript((FIXTURE.parent / f"remove-writer-{version}.sql").read_text())
            with self.assertRaises((AssertionError, KeyError)):
                check_mailbox(self.path, version)
            self.db.execute("UPDATE mpa_format SET min_writer=?", (version - 1,))
        check_mailbox(self.path, 63)

    def test_member_grant_is_counted_only_after_explicit_insertion(self):
        populated = seed_history(self.path, 67)
        self.install(68)
        check_mailbox(self.path, 68, populated=populated)
        revoked_member_grant(self.path)
        with self.assertRaisesRegex(AssertionError, "joint_member_grants"):
            check_mailbox(self.path, 68, populated=populated)
        populated["joint_member_grants"] = 1
        check_mailbox(self.path, 68, populated=populated)
        self.assertEqual(self.db.execute(
            "SELECT revoked_ms,run,observation,delivery,review FROM joint_member_grants"
        ).fetchall(), [(30, None, None, None, None)])
        self.db.execute("DROP INDEX joint_member_active")
        self.db.execute("CREATE INDEX joint_member_active ON joint_member_grants(consumer,step)")
        with self.assertRaisesRegex(AssertionError, "joint_member_active"):
            check_mailbox(self.path, 68, populated=populated)

    def test_downgraded_marker_and_incomplete_columns(self):
        self.db.execute("UPDATE mpa_format SET min_writer=66")
        with self.assertRaisesRegex(AssertionError, "invalidate_replaced_export"):
            check_mailbox(self.path, 66)
        self.db.execute("UPDATE mpa_format SET min_writer=67")
        self.db.execute("ALTER TABLE arrangement_members RENAME COLUMN owner_vacant TO other")
        with self.assertRaisesRegex(AssertionError, "arrangement_members"):
            check_mailbox(self.path, 67)

    def test_preserves_retired_evidence_without_creating_an_input(self):
        populated = seed_history(self.path, 66)
        check_mailbox(self.path, 67, populated=populated)
        rows = history(self.path, populated)
        self.assertEqual(rows["arrangement_members"][1][-2:], (None, 1))
        self.assertEqual(rows["version_evidence"][0][-1], "relation_revoked")
        self.assertEqual(rows["publication_adoptions"][0][-1], "relation_revoked")
        self.assertEqual(len(rows["version_operations"]), 3)
        self.assertEqual(rows["work_retry_limits"][0][3], 200)
        pin_withdrawn_input(self.path)
        with self.assertRaisesRegex(AssertionError, "required_inputs"):
            check_mailbox(self.path, 67, populated=populated)
        self.db.execute("UPDATE work_boards SET body=json_remove(body,'$.required_inputs')")
        with self.assertRaisesRegex(AssertionError, "required_input_pin"):
            check_mailbox(self.path, 67, populated=populated)
        self.db.execute("DELETE FROM run_environments")
        with self.assertRaises(AssertionError):
            check_mailbox(self.path, 67, populated=populated)

    def test_backup_must_account_for_empty_ledgers_and_correct_database(self):
        expected = {name: 0 for first, tables in LEDGERS.items() if first <= 67 for name in tables}
        check_counts(67, expected, expected.copy())
        with self.assertRaises(KeyError):
            check_counts(67, expected, {})
        with self.assertRaisesRegex(AssertionError, "version_operations"):
            check_counts(67, expected, dict(expected, version_operations=1))
        with self.assertRaisesRegex(AssertionError, "arrangement_members"):
            check_counts(67, expected, dict(expected, arrangement_members=False))
        with self.assertRaises(AssertionError):
            check_report(dict(databases=[dict(kind="memory", min_writer=67)]), 67)

    def test_snapshot_must_be_the_same_available_baseline(self):
        self.db.executescript("""
            CREATE TABLE snapshots(uid,id,root);
            CREATE TABLE snapshot_projects(uid,baseline,head);
            CREATE TABLE snapshot_operations(uid,id,state);
            CREATE TABLE snapshot_imports(uid,id,state);
            INSERT INTO snapshots VALUES('p','s','digest');
            INSERT INTO snapshot_projects VALUES('p','s','s');
            INSERT INTO snapshot_operations VALUES('p','s','available');
            INSERT INTO snapshot_imports VALUES('p','s','created');
        """)
        boards = {"a": {"instance": "p"}}
        self.assertEqual(snapshots(self.path, boards), {"p": {"s": "digest"}})
        self.db.execute("UPDATE snapshot_projects SET head='other'")
        with self.assertRaises(AssertionError):
            snapshots(self.path, boards)

    def test_rejection_checks_format_reason_and_each_file_immediately(self):
        report = json.dumps(dict(databases=[dict(kind="mailbox", min_writer=67)], writable=False)).encode()
        ok = CompletedProcess([], 0, report, b"")
        refused_format = CompletedProcess([], 1, b"", b"unsupported_storage_format: newer writer required")
        busy = CompletedProcess([], 1, b"", b"writer busy")
        with patch("writer_rehearsal.subprocess.run", side_effect=[ok, refused_format, refused_format]):
            refused(self.lab, "unused")
        with patch("writer_rehearsal.subprocess.run", side_effect=[ok, busy]):
            with self.assertRaisesRegex(AssertionError, "storage-migrate"):
                refused(self.lab, "unused")

        def changed(*args, **kwargs):
            self.path.with_name(self.path.name + "-journal").write_bytes(b"unexpected")
            return ok

        with patch("writer_rehearsal.subprocess.run", side_effect=changed) as run:
            with self.assertRaises(AssertionError):
                refused(self.lab, "unused")
            self.assertEqual(run.call_count, 1)

    def test_backup_rejects_snapshot_drift_even_when_marked_verified(self):
        manifest = dict(sha256="checksum", verified=True, snapshots={"p": {"s": "changed"}})
        with patch.object(self.lab, "doctor", return_value=manifest):
            with self.assertRaises(AssertionError):
                backup(self.lab, self.lab.home, "bundle", 67, {"p": {"s": "digest"}})

    def test_isolation_id_and_refusals_are_bound_to_the_copy(self):
        original = self.lab.root
        dest = self.lab.home / "restore"
        copy = dest / "copy/state/mailbox.sqlite3"
        copy.parent.mkdir(parents=True)
        with sqlite3.connect(copy) as saved:
            self.db.backup(saved)
        saved.close()
        counts = {name: 0 for first, tables in LEDGERS.items() if first <= 67 for name in tables}
        audit = dict(writable=False, checked_snapshots={}, counts=counts, records={copy.name: counts})
        report = dict(phase="isolated", digest="checksum", id="restore", audit=audit)
        status = dict(writable=False, databases=[dict(kind="mailbox", min_writer=67)],
                      maintenance=dict(id="wrong", phase="isolated"))

        def storage(binary, action="storage-check", *, rejection=None):
            self.assertEqual(self.lab.mailbox, copy)
            if action == "storage-check":
                return status
            self.assertEqual(rejection, b"maintenance_active")
            if action == "admin-serve":
                copy.with_name(copy.name + "-wal").write_bytes(b"changed")

        with patch.object(self.lab, "doctor", return_value=report), patch.object(
                self.lab, "storage", side_effect=storage) as calls:
            args = (self.lab, self.lab.home, "bundle", "checksum", dest, 67, {})
            with self.assertRaises(AssertionError):
                isolated(*args)
            self.assertEqual(calls.call_count, 1)
            self.assertEqual(self.lab.root, original)
            status["maintenance"]["id"] = "restore"
            with self.assertRaisesRegex(AssertionError, "admin-serve"):
                isolated(*args)
            self.assertEqual(self.lab.root, original)


if __name__ == "__main__":
    unittest.main()
