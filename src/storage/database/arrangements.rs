//! Writer 65. A proposal freezes only the selected assignment revisions.
//! Installation neither groups old work nor adds a dispatch slot or grant.
use super::*;
use rusqlite::OptionalExtension;

pub(crate) const TABLES: &[&str] = &["arrangement_revisions", "arrangement_members"];

// The backwards FK requires the anchor itself to be a member at commit.
// The other FK identifies the historical revision, even after withdrawal.
const OBJECTS: &[(&str, &str)] = &[
    (
        "arrangement_revisions",
        "CREATE TABLE arrangement_revisions(
        anchor_id TEXT NOT NULL, revision INTEGER NOT NULL CHECK(typeof(revision)='integer' AND revision>0),
        issuer TEXT NOT NULL, device TEXT NOT NULL, audience TEXT NOT NULL,
        request_id TEXT NOT NULL CHECK(length(request_id)>0),
        digest TEXT NOT NULL CHECK(length(digest)=64 AND digest NOT GLOB '*[^0-9a-f]*'),
        purpose TEXT NOT NULL CHECK(length(purpose)>0),
        deadline_ms INTEGER CHECK(deadline_ms IS NULL OR (typeof(deadline_ms)='integer' AND deadline_ms>0)),
        joint_checks TEXT NOT NULL CHECK(json_type(joint_checks)='array' AND json_array_length(joint_checks)<=16),
        created_ms INTEGER NOT NULL,
        PRIMARY KEY(anchor_id,revision), UNIQUE(issuer,device,audience,request_id),
        FOREIGN KEY(anchor_id,revision,anchor_id) REFERENCES arrangement_members(anchor_id,revision,assignment_id)
          DEFERRABLE INITIALLY DEFERRED)",
    ),
    (
        "arrangement_members",
        "CREATE TABLE arrangement_members(
        anchor_id TEXT NOT NULL, revision INTEGER NOT NULL,
        position INTEGER NOT NULL CHECK(typeof(position)='integer' AND position BETWEEN 1 AND 16),
        assignment_id TEXT NOT NULL, assignment_revision INTEGER NOT NULL,
        operation_id TEXT NOT NULL, uid TEXT NOT NULL CHECK(length(uid)>0),
        required INTEGER NOT NULL CHECK(required IN (0,1)),
        deliverable TEXT NOT NULL CHECK(length(deliverable)>0),
        owner TEXT CHECK(owner IS NULL OR (json_type(owner)='object' AND
          json_type(owner,'$.agent') IS 'text' AND length(owner->>'agent')>0 AND
          json_type(owner,'$.appointment') IS 'text' AND length(owner->>'appointment')>0)),
        owner_vacant INTEGER NOT NULL DEFAULT 0 CHECK(owner_vacant IN (0,1) AND (owner_vacant=0 OR owner IS NULL)),
        PRIMARY KEY(anchor_id,revision,assignment_id), UNIQUE(anchor_id,revision,position),
        CHECK(assignment_id!=anchor_id OR required=1),
        FOREIGN KEY(anchor_id,revision) REFERENCES arrangement_revisions(anchor_id,revision)
          DEFERRABLE INITIALLY DEFERRED,
        FOREIGN KEY(assignment_id,assignment_revision) REFERENCES assignment_revisions(assignment_id,revision))",
    ),
    (
        "arrangement_assignment",
        "CREATE INDEX arrangement_assignment ON arrangement_members(assignment_id,assignment_revision,anchor_id,revision)",
    ),
];

pub(crate) fn install(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    for (_, sql) in OBJECTS {
        tx.execute(sql, [])?;
    }
    verify(tx, ARRANGEMENT_WRITER)
}

pub(crate) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    let current = writer >= ARRANGEMENT_WRITER;
    let mut schema = db.prepare(
        "SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE AND type IN ('table','view','index')",
    )?;
    for &(name, expected) in OBJECTS {
        let actual: Option<String> = schema.query_row([name], |r| r.get(0)).optional()?;
        if actual.as_deref() != current.then_some(expected) {
            return Err(incompatible(&format!("invalid arrangement ledger: {name}")));
        }
    }
    if !current {
        return Ok(());
    }
    let mut triggers = db.prepare(
        "SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name=? COLLATE NOCASE",
    )?;
    for &table in TABLES {
        if triggers.exists([table])?
            || db
                .prepare(&format!("PRAGMA foreign_key_check({table})"))?
                .exists([])?
        {
            return Err(incompatible(&format!(
                "invalid arrangement references: {table}"
            )));
        }
    }
    // Only permanent bindings count here. Live access, assignments and
    // appointments may change without invalidating the historical record.
    if db.prepare(
        "SELECT 1 FROM arrangement_revisions GROUP BY anchor_id HAVING count(*)!=max(revision)
         UNION ALL
         SELECT 1 FROM arrangement_members GROUP BY anchor_id,revision
           HAVING count(*)<2 OR count(*)!=max(position)
         UNION ALL
         SELECT 1 FROM arrangement_members m
           JOIN arrangement_revisions r USING(anchor_id,revision)
           JOIN assignments a ON a.id=m.assignment_id
           JOIN assignment_revisions v ON v.assignment_id=m.assignment_id AND v.revision=m.assignment_revision
         WHERE a.issuer!=r.issuer OR a.device!=r.device OR a.audience!=r.audience
            OR a.operation_id!=m.operation_id OR a.bound_uid IS NOT m.uid
            OR v.kind='withdraw' OR (v.project_uid IS NOT m.uid AND
                 (v.project_uid IS NOT NULL OR a.creation_revision IS NULL OR a.creation_revision>v.revision))",
    )?.exists([])? {
        return Err(incompatible("invalid arrangement membership"));
    }
    // Verification targets and inputs must belong to this exact revision.
    // As on save, input order and verifier choice do not distinguish groups.
    // Sort within each revision, without resolving projects or loading results.
    if db.prepare(
        "SELECT 1 FROM arrangement_revisions r, json_each(r.joint_checks) c
         WHERE c.type!='object' OR json_type(c.value,'$.verifier_ref') IS NOT 'text'
           OR (SELECT count(*) FROM json_each(c.value))!=2
           OR json_type(c.value,'$.inputs') IS NOT 'array'
           OR json_array_length(c.value,'$.inputs') NOT BETWEEN 2 AND 16
           OR NOT EXISTS(SELECT 1 FROM arrangement_members v
             WHERE v.anchor_id=r.anchor_id AND v.revision=r.revision AND v.assignment_id=c.value->>'verifier_ref')
           OR json_array_length(c.value,'$.inputs')!=(
             SELECT count(DISTINCT a.assignment_id) FROM json_each(c.value,'$.inputs') i
             JOIN arrangement_members a ON a.anchor_id=r.anchor_id AND a.revision=r.revision
               AND a.assignment_id=i.value AND i.type='text')
         UNION ALL
         SELECT 1 FROM arrangement_revisions r
         WHERE json_array_length(r.joint_checks)>1 AND EXISTS(
           SELECT 1 FROM json_each(r.joint_checks) c
           GROUP BY (SELECT json_group_array(i.value ORDER BY i.value)
                     FROM json_each(c.value,'$.inputs') i)
           HAVING count(*)>1)",
    )?.exists([])? {
        return Err(incompatible("invalid arrangement check"));
    }
    Ok(())
}

#[test]
fn writer_65_requires_arrangement_support_before_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mailbox.sqlite3");
    drop(crate::store::Store::open(&path, 16, Default::default()).unwrap());
    let db = Connection::open(&path).unwrap();
    let record = Database::inspect(&db, &path, Kind::Mailbox).unwrap();
    assert_eq!(record.min_writer, MAILBOX_WRITER);
    assert!(record.writable());
    assert_eq!(
        record.write_blocker_for(RETRY_WRITER),
        Some("newer writer required")
    );
}
