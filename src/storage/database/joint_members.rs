//! Writer 68 stores local member comparisons. A revoked or expired grant is
//! still history. Authorization and receipt contents are checked at use time.
use super::*;
use rusqlite::OptionalExtension;

pub(crate) const TABLES: &[&str] = &["joint_member_grants"];

const OBJECTS: &[(&str, &str)] = &[
    (
        "joint_member_grants",
        "CREATE TABLE joint_member_grants(
        id TEXT PRIMARY KEY NOT NULL CHECK(length(id)=32 AND instr(id,char(0))=0 AND id NOT GLOB '*[^0-9a-f]*'),
        consumer TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE CHECK(length(consumer)>0),
        step TEXT NOT NULL CHECK(length(step)>0 AND instr(step,char(0))=0),
        step_version INTEGER NOT NULL CHECK(step_version>0),
        authorization_digest TEXT NOT NULL UNIQUE CHECK(length(authorization_digest)=64
          AND instr(authorization_digest,char(0))=0 AND authorization_digest NOT GLOB '*[^0-9a-f]*'),
        request TEXT NOT NULL CHECK(instr(request,char(0))=0 AND json_valid(request) AND json_type(request)='object'),
        created_ms INTEGER NOT NULL,
        expires_ms INTEGER NOT NULL CHECK(expires_ms>created_ms),
        revoked_ms INTEGER,
        run TEXT UNIQUE REFERENCES work_runs(id) ON DELETE CASCADE,
        observation TEXT CHECK(observation IS NULL OR (run IS NOT NULL AND instr(observation,char(0))=0
          AND json_valid(observation) AND json_type(observation)='object')),
        delivery TEXT CHECK(delivery IS NULL OR (observation IS NOT NULL AND instr(delivery,char(0))=0
          AND json_valid(delivery) AND json_type(delivery)='object')),
        review TEXT CHECK(review IS NULL OR (delivery IS NOT NULL AND instr(review,char(0))=0
          AND json_valid(review) AND json_type(review)='object'))) STRICT",
    ),
    (
        "joint_member_active",
        "CREATE UNIQUE INDEX joint_member_active ON joint_member_grants(consumer,step) WHERE revoked_ms IS NULL",
    ),
];

pub(crate) fn install(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    for (_, sql) in OBJECTS {
        tx.execute(sql, [])?;
    }
    verify(tx, JOINT_MEMBER_WRITER)
}

pub(super) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    let current = writer >= JOINT_MEMBER_WRITER;
    let mut schema = db.prepare("SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE")?;
    for &(name, expected) in OBJECTS {
        let actual: Option<String> = schema.query_row([name], |r| r.get(0)).optional()?;
        if actual.as_deref() != current.then_some(expected) {
            return Err(incompatible("invalid joint member grant schema"));
        }
    }
    if !current {
        return Ok(());
    }
    // Recheck the stored types, receipt ordering, indexes and references even
    // for a copy produced by another connection with enforcement disabled.
    if db
        .prepare("SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='joint_member_grants' COLLATE NOCASE")?
        .exists([])?
        || db.query_row("PRAGMA integrity_check(joint_member_grants)", [], |r| r.get::<_, String>(0))? != "ok"
        || db.prepare("PRAGMA foreign_key_check(joint_member_grants)")?.exists([])?
        || db.prepare(
            "SELECT 1 FROM joint_member_grants g LEFT JOIN project_instances i ON i.uid=g.consumer
             LEFT JOIN work_runs w ON w.id=g.run
             WHERE i.uid IS NULL OR length(g.consumer)=0
                OR length(g.id)<>32 OR instr(g.id,char(0))>0 OR g.id GLOB '*[^0-9a-f]*'
                OR length(g.authorization_digest)<>64 OR instr(g.authorization_digest,char(0))>0
                OR g.authorization_digest GLOB '*[^0-9a-f]*'
                OR length(g.step)=0 OR instr(g.step,char(0))>0 OR g.step_version<=0
                OR g.expires_ms<=g.created_ms
                OR (g.run IS NOT NULL AND (w.id IS NULL OR w.project IS NOT i.project OR w.order_id IS NOT g.step))
                OR instr(g.request,char(0))>0 OR NOT json_valid(g.request) OR json_type(g.request) IS NOT 'object'
                OR (g.observation IS NOT NULL AND (g.run IS NULL OR instr(g.observation,char(0))>0
                    OR NOT json_valid(g.observation) OR json_type(g.observation) IS NOT 'object'))
                OR (g.delivery IS NOT NULL AND (g.observation IS NULL OR instr(g.delivery,char(0))>0
                    OR NOT json_valid(g.delivery) OR json_type(g.delivery) IS NOT 'object'))
                OR (g.review IS NOT NULL AND (g.delivery IS NULL OR instr(g.review,char(0))>0
                    OR NOT json_valid(g.review) OR json_type(g.review) IS NOT 'object'))",
        )?.exists([])?
    {
        return Err(incompatible("invalid joint member grant"));
    }
    Ok(())
}

#[test]
fn writer_67_cannot_bypass_the_joint_member_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mailbox.sqlite3");
    drop(crate::store::Store::open(&path, 16, Default::default()).unwrap());
    let db = Connection::open(&path).unwrap();
    let record = Database::inspect(&db, &path, Kind::Mailbox).unwrap();
    assert_eq!(record.min_writer, MAILBOX_WRITER);
    assert_eq!(
        record.write_blocker_for(REQUIRED_INPUT_WRITER),
        Some("newer writer required")
    );
}
