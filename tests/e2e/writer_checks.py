"""Read-only checks shared by the disposable mailbox upgrade rehearsals."""
from contextlib import closing
from hashlib import sha256
import sqlite3


CURRENT_WRITER = 68

# Check the expected objects independently of a fresh candidate database.
# A common omission in both initialization and migration must still fail.
LEDGERS = {
    64: {
        "work_retry_limits": "uid root_id currency cap_micros revision operation_id updated_ms",
        "work_retry_attempts": ("seq run uid root_id step_id input_key method predecessor phase "
                                "reserved_micros spent_micros created_ms closed_ms"),
    },
    65: {
        "arrangement_revisions": ("anchor_id revision issuer device audience request_id digest purpose "
                                  "deadline_ms joint_checks created_ms"),
        "arrangement_members": ("anchor_id revision position assignment_id assignment_revision "
                                "operation_id uid required deliverable owner owner_vacant"),
    },
    66: {
        "version_evidence": ("id link provider consumer kind source revision fields proof step_digest "
                             "environment input_digest created_ms expires_ms invalid"),
        "publication_adoptions": ("id link provider consumer kind purpose entry revision grant_id "
                                  "order_id order_version step_digest fields proof created_ms expires_ms invalid"),
        "version_operations": "uid request_id action digest object_id created_ms",
    },
    68: {
        "joint_member_grants": ("id consumer step step_version authorization_digest request "
                                "created_ms expires_ms revoked_ms run observation delivery review"),
    },
}

GUARDS = {
    64: [("index", "work_retry_input", "work_retry_attempts"),
         ("index", "work_retry_step", "work_retry_attempts")],
    65: [("index", "arrangement_assignment", "arrangement_members")],
    66: [("index", "version_evidence_link", "version_evidence"),
         ("index", "publication_link", "publication_adoptions"),
         ("index", "publication_revision", "publication_adoptions"),
         ("index", "publication_grant", "publication_adoptions"),
         ("index", "publication_order", "publication_adoptions"),
         ("trigger", "invalidate_link_evidence", "project_links"),
         ("trigger", "invalidate_knowledge_adoptions", "project_knowledge")],
    67: [("trigger", "invalidate_replaced_export", "project_exports"),
         ("trigger", "invalidate_removed_export", "project_exports")],
    68: [("index", "joint_member_active", "joint_member_grants")],
}


def read(path):
    return closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=2))


def writer(path):
    with read(path) as db:
        return db.execute("SELECT min_writer FROM mpa_format WHERE slot=1").fetchone()[0]


def digest(path):
    assert path.is_file(), path
    return {p.name: sha256(p.read_bytes()).digest() for p in path.parent.glob(path.name + "*")}


def check_counts(version, *counts, populated=None):
    """All fixtures start unlinked unless a test explicitly adds historical rows."""
    for first, tables in LEDGERS.items():
        for table in tables:
            expected = (populated or {}).get(table, 0)
            for rows in counts:
                if first <= version:
                    value = rows[table]
                    assert type(value) is int and value == expected, (table, value, expected)
                else:
                    assert table not in rows, (version, table)


def check_mailbox(path, version, *, populated=None):
    """Check the transition before adding any explicit required input."""
    with read(path) as db:
        assert db.execute("SELECT kind,min_writer FROM mpa_format WHERE slot=1").fetchone() == (
            "mailbox", version)
        objects = {name: (kind, table) for name, kind, table in
                   db.execute("SELECT name,type,tbl_name FROM sqlite_schema")}
        for first, guards in GUARDS.items():
            for kind, name, table in guards:
                assert objects.get(name) == ((kind, table) if first <= version else None), name
        if version >= 68:
            index = db.execute("""
                SELECT "unique",partial FROM pragma_index_list('joint_member_grants')
                WHERE name='joint_member_active'""").fetchone()
            assert index == (1, 1), "joint_member_active"
            fields = db.execute("PRAGMA index_info(joint_member_active)").fetchall()
            assert [row[2] for row in fields] == ["consumer", "step"], "joint_member_active"
        counts = {}
        for first, tables in LEDGERS.items():
            for table, fields in tables.items():
                if first > version:
                    assert table not in objects, (version, table)
                    continue
                assert objects[table] == ("table", table)
                columns = [row[1] for row in db.execute(f"PRAGMA table_info({table})")]
                assert columns == fields.split(), (table, columns)
                counts[table] = db.execute(f"SELECT count(*) FROM {table}").fetchone()[0]
        check_counts(version, counts, populated=populated)
        # Writer 67 stores a lock in existing records. Migrating ordinary work
        # must create neither a new prerequisite nor a claim pin or receipt.
        for table, column, key in (("work_boards", "body", "required_inputs"),
                                   ("run_environments", "claim", "required_input_pin")):
            assert not db.execute(
                f"SELECT 1 FROM {table} WHERE json_type({column}, ?) IS NOT NULL LIMIT 1",
                (f"$.{key}",)).fetchone(), key
        assert not db.execute("""
            SELECT 1 FROM work_log WHERE json_extract(request,'$.action')
            IN ('relation.input.set','relation.input.release') LIMIT 1""").fetchone()


def check_report(report, version):
    mailboxes = [item for item in report["databases"] if item["kind"] == "mailbox"]
    assert len(mailboxes) == 1, "expected one mailbox"
    actual = mailboxes[0]["min_writer"]
    assert type(actual) is int and actual == version, (actual, version)
