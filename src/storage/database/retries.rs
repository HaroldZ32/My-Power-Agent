//! Writer 64. The scheduler must understand outstanding reservations before
//! it can claim another Run. Installation does not classify historical work.
use super::*;
use rusqlite::OptionalExtension;

pub(crate) const TABLES: &[&str] = &["work_retry_limits", "work_retry_attempts"];

const OBJECTS: &[(&str, &str)] = &[
    (
        "work_retry_limits",
        "CREATE TABLE work_retry_limits(
        uid TEXT NOT NULL,root_id TEXT NOT NULL,currency TEXT NOT NULL CHECK(length(currency)=3 AND currency GLOB '[A-Z][A-Z][A-Z]'),
        cap_micros INTEGER CHECK(cap_micros IS NULL OR (typeof(cap_micros)='integer' AND cap_micros>=0)),
        revision INTEGER NOT NULL CHECK(typeof(revision)='integer' AND revision>0),
        operation_id TEXT NOT NULL UNIQUE,updated_ms INTEGER NOT NULL,
        PRIMARY KEY(uid,root_id))",
    ),
    (
        "work_retry_attempts",
        "CREATE TABLE work_retry_attempts(
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        run TEXT NOT NULL UNIQUE REFERENCES order_attempts(run),
        uid TEXT NOT NULL,root_id TEXT NOT NULL,step_id TEXT NOT NULL,
        input_key TEXT NOT NULL CHECK(length(input_key)=64),
        method TEXT NOT NULL CHECK(length(method)=64),
        predecessor TEXT UNIQUE REFERENCES order_attempts(run) CHECK(predecessor IS NOT run),
        phase TEXT NOT NULL CHECK(phase IN ('reserved','unsent','finished','unknown')),
        reserved_micros INTEGER CHECK(reserved_micros IS NULL OR
            (typeof(reserved_micros)='integer' AND reserved_micros>=0)),
        spent_micros INTEGER CHECK(spent_micros IS NULL OR
            (typeof(spent_micros)='integer' AND spent_micros>=0)),
        created_ms INTEGER NOT NULL,closed_ms INTEGER,
        CHECK((phase='reserved')=(closed_ms IS NULL)),
        CHECK(phase!='unsent' OR spent_micros IS 0),
        CHECK(phase NOT IN ('reserved','unknown') OR spent_micros IS NULL))",
    ),
    (
        "work_retry_input",
        "CREATE INDEX work_retry_input ON work_retry_attempts(uid,root_id,input_key,seq)",
    ),
    (
        "work_retry_step",
        "CREATE INDEX work_retry_step ON work_retry_attempts(uid,step_id,seq)",
    ),
];

pub(crate) fn install(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    for (_, sql) in OBJECTS {
        tx.execute(sql, [])?;
    }
    verify(tx, RETRY_WRITER)
}

pub(crate) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    let current = writer >= RETRY_WRITER;
    let mut schema = db.prepare(
        "SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE AND type IN ('table','view','index')",
    )?;
    for &(name, expected) in OBJECTS {
        let actual: Option<String> = schema.query_row([name], |r| r.get(0)).optional()?;
        if actual.as_deref() != current.then_some(expected) {
            return Err(incompatible(&format!("invalid retry ledger: {name}")));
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
            return Err(incompatible(&format!("invalid retry references: {table}")));
        }
    }
    if db
        .prepare(
            "SELECT 1 FROM work_retry_attempts a JOIN order_attempts o ON o.run=a.run
        LEFT JOIN order_attempts p ON p.run=a.predecessor
        LEFT JOIN work_retry_attempts prior ON prior.run=p.run
        WHERE a.uid!=o.uid OR a.step_id!=o.order_id OR
            (a.predecessor IS NOT NULL AND
              (a.uid!=p.uid OR a.step_id!=p.order_id OR p.ended_ms IS NULL
               OR CASE WHEN prior.run IS NULL THEN p.state!='interrupted'
                  ELSE prior.phase!='unsent' OR p.state NOT IN ('waiting','interrupted') END))",
        )?
        .exists([])?
    {
        return Err(incompatible("inconsistent retry attempt"));
    }
    Ok(())
}
