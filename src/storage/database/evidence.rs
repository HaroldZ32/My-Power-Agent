//! Writer 66. Keep immutable references, never the published values. A deleted
//! project or link must not erase the reason an adoption became unavailable.
use super::*;
use rusqlite::OptionalExtension;

pub(crate) const TABLES: &[&str] = &[
    "version_evidence",
    "publication_adoptions",
    "version_operations",
];

const OBJECTS: &[(&str, &str)] = &[
    (
        "version_evidence",
        "CREATE TABLE version_evidence(
        id TEXT PRIMARY KEY NOT NULL,link TEXT NOT NULL,provider TEXT NOT NULL,consumer TEXT NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('supported','candidate')),
        source TEXT NOT NULL,revision INTEGER NOT NULL CHECK(typeof(revision)='integer' AND revision>0),
        fields TEXT NOT NULL CHECK(json_type(fields)='array' AND json_array_length(fields) BETWEEN 1 AND 2),
        proof TEXT NOT NULL CHECK(length(proof)=64 AND proof NOT GLOB '*[^0-9a-f]*'),
        step_digest TEXT,environment TEXT,input_digest TEXT,
        created_ms INTEGER NOT NULL,expires_ms INTEGER NOT NULL CHECK(expires_ms>created_ms),
        invalid TEXT CHECK(invalid IN ('relation_revoked','version_revoked')),
        CHECK(provider!=consumer),
        CHECK((kind='supported' AND step_digest IS NULL AND environment IS NULL AND input_digest IS NULL)
           OR (kind='candidate' AND length(step_digest) IS 64 AND length(environment) IS 64
              AND length(input_digest) IS 64 AND fields='[\"digest\"]')),
        UNIQUE(id,link,provider,consumer,kind))",
    ),
    (
        "publication_adoptions",
        "CREATE TABLE publication_adoptions(
        id TEXT PRIMARY KEY NOT NULL,link TEXT NOT NULL,provider TEXT NOT NULL,consumer TEXT NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('knowledge','supported','candidate')),
        purpose TEXT NOT NULL CHECK(purpose IN ('contract','issue','development','receipt')),
        entry TEXT,revision INTEGER,grant_id TEXT,
        order_id TEXT NOT NULL,order_version INTEGER NOT NULL CHECK(typeof(order_version)='integer' AND order_version>0),
        step_digest TEXT NOT NULL CHECK(length(step_digest)=64 AND step_digest NOT GLOB '*[^0-9a-f]*'),
        fields TEXT NOT NULL CHECK(json_type(fields)='array' AND json_array_length(fields) BETWEEN 1 AND 3),
        proof TEXT NOT NULL CHECK(length(proof)=64 AND proof NOT GLOB '*[^0-9a-f]*'),
        created_ms INTEGER NOT NULL,expires_ms INTEGER NOT NULL CHECK(expires_ms>created_ms),
        invalid TEXT CHECK(invalid IN ('relation_revoked','version_revoked','revision_inactive','cancelled')),
        CHECK(provider!=consumer),
        CHECK((kind='knowledge' AND purpose!='receipt' AND entry IS NOT NULL AND typeof(revision)='integer'
               AND revision>0 AND grant_id IS NULL)
           OR (kind!='knowledge' AND entry IS NULL AND revision IS NULL AND grant_id IS NOT NULL
               AND ((kind='candidate' AND purpose='development') OR (kind='supported' AND purpose='receipt')))),
        FOREIGN KEY(grant_id,link,provider,consumer,kind)
          REFERENCES version_evidence(id,link,provider,consumer,kind))",
    ),
    (
        "version_operations",
        "CREATE TABLE version_operations(
        uid TEXT NOT NULL,request_id TEXT NOT NULL CHECK(length(request_id) BETWEEN 1 AND 128),
        action TEXT NOT NULL CHECK(action IN ('relation.version.publish','relation.version.revoke',
            'relation.adoption.bind','relation.adoption.cancel')),
        digest TEXT NOT NULL CHECK(length(digest)=64 AND digest NOT GLOB '*[^0-9a-f]*'),
        object_id TEXT NOT NULL,created_ms INTEGER NOT NULL,
        PRIMARY KEY(uid,request_id),UNIQUE(object_id,action))",
    ),
    ("version_evidence_link", "CREATE INDEX version_evidence_link ON version_evidence(link)"),
    ("publication_link", "CREATE INDEX publication_link ON publication_adoptions(link)"),
    ("publication_revision", "CREATE INDEX publication_revision ON publication_adoptions(provider,entry,revision)"),
    ("publication_grant", "CREATE INDEX publication_grant ON publication_adoptions(grant_id)"),
    ("publication_order", "CREATE INDEX publication_order ON publication_adoptions(consumer,order_id,order_version)"),
    (
        "invalidate_link_evidence",
        "CREATE TRIGGER invalidate_link_evidence BEFORE DELETE ON project_links BEGIN
          UPDATE publication_adoptions SET invalid='relation_revoked' WHERE link=old.id AND invalid IS NULL;
          UPDATE version_evidence SET invalid='relation_revoked' WHERE link=old.id AND invalid IS NULL;
        END",
    ),
    (
        "invalidate_knowledge_adoptions",
        "CREATE TRIGGER invalidate_knowledge_adoptions BEFORE UPDATE OF state ON project_knowledge
         WHEN old.state='ACTIVE' AND new.state!='ACTIVE' BEGIN
          UPDATE publication_adoptions SET invalid='revision_inactive'
           WHERE provider=old.uid AND entry=old.id AND revision=old.revision AND invalid IS NULL;
        END",
    ),
];

pub(crate) fn install(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    for (_, sql) in OBJECTS {
        tx.execute(sql, [])?;
    }
    verify(tx, EVIDENCE_WRITER)
}

pub(crate) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    let current = writer >= EVIDENCE_WRITER;
    let mut schema = db.prepare("SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE")?;
    for &(name, expected) in OBJECTS {
        let actual: Option<String> = schema.query_row([name], |r| r.get(0)).optional()?;
        if actual.as_deref() != current.then_some(expected) {
            return Err(incompatible(&format!(
                "invalid version evidence ledger: {name}"
            )));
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
                "invalid version references: {table}"
            )));
        }
    }
    // Only permanent references. Current access is checked at each read.
    if db.prepare(
        "SELECT 1 FROM version_operations o
          LEFT JOIN version_evidence v ON v.id=o.object_id AND v.provider=o.uid
          LEFT JOIN publication_adoptions a ON a.id=o.object_id AND a.consumer=o.uid
          WHERE (o.action IN ('relation.version.publish','relation.version.revoke') AND v.id IS NULL)
             OR (o.action IN ('relation.adoption.bind','relation.adoption.cancel') AND a.id IS NULL)
             OR (o.action='relation.version.revoke' AND v.invalid IS NOT 'version_revoked')
             OR (o.action='relation.adoption.cancel' AND a.invalid IS NOT 'cancelled')
         UNION ALL
         SELECT 1 FROM version_evidence v WHERE NOT EXISTS(
            SELECT 1 FROM version_operations o WHERE o.object_id=v.id AND o.action='relation.version.publish')
            OR (v.kind='candidate' AND (v.step_digest GLOB '*[^0-9a-f]*'
              OR v.environment GLOB '*[^0-9a-f]*' OR v.input_digest GLOB '*[^0-9a-f]*'))
         UNION ALL
         SELECT 1 FROM publication_adoptions a LEFT JOIN version_evidence v ON v.id=a.grant_id
          WHERE NOT EXISTS(SELECT 1 FROM version_operations o WHERE o.object_id=a.id AND o.action='relation.adoption.bind')
             OR a.expires_ms>v.expires_ms OR (v.invalid IS NOT NULL AND a.invalid IS NULL)
             OR (v.kind='candidate' AND v.step_digest!=a.step_digest)",
    )?.exists([])? {
        return Err(incompatible("invalid version evidence operation"));
    }
    Ok(())
}

#[test]
fn candidate_evidence_checks_every_digest_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mailbox.sqlite3");
    drop(crate::store::Store::open(&path, 16, Default::default()).unwrap());
    let db = Connection::open(&path).unwrap();
    let digest = "a".repeat(64);
    db.execute(
        "INSERT INTO version_evidence
         (id,link,provider,consumer,kind,source,revision,fields,proof,step_digest,environment,input_digest,created_ms,expires_ms)
         VALUES('v','l','b','a','candidate','o',1,'[\"digest\"]',?1,?1,?1,?1,1,2)",
        [&digest],
    ).unwrap();
    db.execute(
        "INSERT INTO version_operations (uid,request_id,action,digest,object_id,created_ms)
         VALUES('b','r','relation.version.publish',?1,'v',1)",
        [&digest],
    )
    .unwrap();
    verify(&db, MAILBOX_WRITER).unwrap();
    for field in ["step_digest", "environment", "input_digest"] {
        let sql = format!("UPDATE version_evidence SET {field}=? WHERE id='v'");
        db.execute(&sql, ["Z".repeat(64)]).unwrap();
        assert!(verify(&db, MAILBOX_WRITER).is_err(), "{field}");
        db.execute(&sql, [&digest]).unwrap();
    }
    verify(&db, MAILBOX_WRITER).unwrap();
}

#[test]
fn writer_65_cannot_write_version_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mailbox.sqlite3");
    drop(crate::store::Store::open(&path, 16, Default::default()).unwrap());
    let db = Connection::open(&path).unwrap();
    let record = Database::inspect(&db, &path, Kind::Mailbox).unwrap();
    assert_eq!(record.min_writer, MAILBOX_WRITER);
    assert_eq!(
        record.write_blocker_for(ARRANGEMENT_WRITER),
        Some("newer writer required")
    );
}
