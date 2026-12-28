//! The writer fence is installed in the transaction that creates these
//! ledgers. A partial restore must never silently recreate a lost send fence.
use super::*;

pub(crate) const TABLES: &[&str] = &[
    "dispatch_sources",
    "dispatch_items",
    "dispatch_actions",
    "dispatch_attempts",
    "order_dispatch",
    "project_pauses",
    "order_attempts",
    "order_checkpoints",
    "order_events",
];

// Keep schema and checks together. The canonical SQL is also the contract
// for uniqueness, foreign keys, partial indexes and NULL handling.
const DEFINITIONS: &[(&str, &str)] = &[
    ("dispatch_sources", "CREATE TABLE dispatch_sources(
        id TEXT PRIMARY KEY NOT NULL, issuer TEXT NOT NULL, device TEXT NOT NULL,
        request TEXT NOT NULL, audience TEXT NOT NULL, session TEXT NOT NULL,
        original TEXT NOT NULL, sealed INTEGER NOT NULL DEFAULT 0 CHECK(sealed IN (0,1)),
        created_ms INTEGER NOT NULL, UNIQUE(issuer,device,request))"),
    ("dispatch_items", "CREATE TABLE dispatch_items(
        source TEXT NOT NULL REFERENCES dispatch_sources(id), slot INTEGER NOT NULL CHECK(slot>=0),
        uid TEXT NOT NULL, evidence TEXT NOT NULL, constraints_json TEXT NOT NULL CHECK(json_valid(constraints_json)),
        PRIMARY KEY(source,slot), UNIQUE(uid,source,slot))"),
    ("dispatch_actions", "CREATE TABLE dispatch_actions(
        uid TEXT NOT NULL, source TEXT NOT NULL, slot INTEGER NOT NULL,
        action TEXT NOT NULL CHECK(action IN ('manager','root')),
        operation TEXT NOT NULL, attempt TEXT NOT NULL,
        PRIMARY KEY(uid,source,slot,action), UNIQUE(action,operation),
        FOREIGN KEY(uid,source,slot) REFERENCES dispatch_items(uid,source,slot),
        FOREIGN KEY(action,operation,attempt) REFERENCES dispatch_attempts(action,operation,attempt)
        DEFERRABLE INITIALLY DEFERRED)"),
    ("dispatch_attempts", "CREATE TABLE dispatch_attempts(
        action TEXT NOT NULL, operation TEXT NOT NULL, attempt TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('reserved','sent','unknown','unsent','completed','cancelled')),
        receipt TEXT CHECK(receipt IS NULL OR json_valid(receipt)), created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
        PRIMARY KEY(action,attempt), UNIQUE(action,operation,attempt),
        FOREIGN KEY(action,operation) REFERENCES dispatch_actions(action,operation))"),
    ("order_dispatch", "CREATE TABLE order_dispatch(
        uid TEXT NOT NULL, order_id TEXT NOT NULL, source TEXT, slot INTEGER,
        intent TEXT NOT NULL, constraints_json TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(constraints_json)),
        reason TEXT, created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
        PRIMARY KEY(uid,order_id), UNIQUE(source,slot), CHECK((source IS NULL)=(slot IS NULL)),
        FOREIGN KEY(uid,source,slot) REFERENCES dispatch_items(uid,source,slot))"),
    ("project_pauses", "CREATE TABLE project_pauses(
        uid TEXT PRIMARY KEY NOT NULL, actor TEXT NOT NULL, reason TEXT NOT NULL,
        created_ms INTEGER NOT NULL)"),
    ("order_attempts", "CREATE TABLE order_attempts(
        run TEXT PRIMARY KEY NOT NULL, uid TEXT NOT NULL, order_id TEXT NOT NULL,
        round INTEGER NOT NULL, owner TEXT NOT NULL, identity TEXT NOT NULL,
        input_version INTEGER NOT NULL, state TEXT NOT NULL, started_ms INTEGER NOT NULL,
        heartbeat_ms INTEGER, host_group INTEGER, progress_ms INTEGER, checkpoint TEXT, waiting_for TEXT,
        retry_ms INTEGER, ended_ms INTEGER)"),
    ("order_attempt_live", "CREATE UNIQUE INDEX order_attempt_live ON order_attempts(uid,order_id,round) WHERE ended_ms IS NULL"),
    ("order_checkpoints", "CREATE TABLE order_checkpoints(
        run TEXT NOT NULL REFERENCES order_attempts(run), digest BLOB NOT NULL CHECK(length(digest)=32),
        PRIMARY KEY(run,digest))"),
    ("order_events", "CREATE TABLE order_events(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, uid TEXT NOT NULL, order_id TEXT NOT NULL,
        kind TEXT NOT NULL, object TEXT NOT NULL, version INTEGER NOT NULL,
        audience TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'pending',
        created_ms INTEGER NOT NULL, visible_ref TEXT, ack_ms INTEGER,
        UNIQUE(uid,order_id,kind,object,version,audience))"),
    ("order_events_pending", "CREATE INDEX order_events_pending ON order_events(state,seq)"),
];

const WAIT_INDEX:&str="CREATE INDEX IF NOT EXISTS order_attempt_wait ON order_attempts(uid,order_id,retry_ms) WHERE state='unknown' OR retry_ms IS NOT NULL";

pub(crate) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if has_table(db, "dispatch_sources")? {
        db.execute(WAIT_INDEX, [])?;
        return Ok(());
    }
    let tx = db.transaction()?;
    for (_, stmt) in DEFINITIONS {
        tx.execute(stmt, [])?;
    }
    tx.execute(WAIT_INDEX, [])?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [DISPATCH_WRITER],
    )?;
    tx.commit()
}

pub(super) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    use rusqlite::OptionalExtension;
    let mut sql=db.prepare("SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE AND type IN ('table','index','view')")?;
    for &(name, expected) in DEFINITIONS {
        let stored: Option<String> = sql.query_row([name], |r| r.get(0)).optional()?;
        if stored.as_deref() != (writer >= DISPATCH_WRITER).then_some(expected) {
            return Err(incompatible(&format!("invalid dispatch ledger: {name}")));
        }
    }
    let mut triggers = db.prepare(
        "SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name=? COLLATE NOCASE",
    )?;
    for name in TABLES {
        if triggers.exists([name])? {
            return Err(incompatible("unexpected dispatch trigger"));
        }
    }
    Ok(())
}
