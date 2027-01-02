//! Check durable local receipts against board prerequisites on open and
//! restore. A withdrawn publication remains a valid *historical* reference.
//! Its current usability is recomputed separately by the work transaction.
use super::*;
use rusqlite::OptionalExtension;

// An export is immutable. Normal replacements use a new revision. Make a
// change to an existing row retire its bindings at the source so loading a
// consumer board never needs to retrieve any of the exported values.
const EXPORT_GUARDS: &[(&str, &str)] = &[
    (
        "invalidate_replaced_export",
        "CREATE TRIGGER invalidate_replaced_export BEFORE UPDATE ON project_exports
         WHEN new.link IS NOT old.link OR new.entry IS NOT old.entry
           OR new.revision IS NOT old.revision OR new.body IS NOT old.body BEGIN
          UPDATE publication_adoptions SET invalid='revision_inactive'
           WHERE link=old.link AND entry=old.entry AND revision=old.revision AND invalid IS NULL;
        END",
    ),
    (
        "invalidate_removed_export",
        "CREATE TRIGGER invalidate_removed_export BEFORE DELETE ON project_exports BEGIN
          UPDATE publication_adoptions SET invalid='revision_inactive'
           WHERE link=old.link AND entry=old.entry AND revision=old.revision AND invalid IS NULL;
        END",
    ),
];

pub(crate) fn install(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    for (_, sql) in EXPORT_GUARDS {
        tx.execute(sql, [])?;
    }
    verify(tx, REQUIRED_INPUT_WRITER)
}

pub(super) fn verify(db: &Connection, writer: i64) -> rusqlite::Result<()> {
    let current = writer >= REQUIRED_INPUT_WRITER;
    let mut schema = db.prepare("SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE")?;
    for &(name, expected) in EXPORT_GUARDS {
        let actual: Option<String> = schema.query_row([name], |r| r.get(0)).optional()?;
        if actual.as_deref() != current.then_some(expected) {
            return Err(incompatible("invalid required input export guard"));
        }
    }
    if writer < EVIDENCE_WRITER {
        return Ok(());
    }
    if db
        .prepare(
            "SELECT 1 FROM work_boards WHERE json_type(body,'$.required_inputs') IS NOT NULL
         AND (NOT ?1 OR json_type(body,'$.required_inputs') IS NOT 'object')",
        )?
        .exists([current])?
    {
        return Err(incompatible("invalid required input map"));
    }
    // Only the latest explicit local set/release for the step may identify
    // today's lock. Missing either half of a restore must not unlock work.
    // A live ordinary Run cannot change inputs. A missing claim pin would
    // otherwise let it use the fast path for work with no prerequisite.
    if db
        .prepare(
            "WITH latest AS (
            SELECT project, request->>'order_id' AS step, max(seq) AS seq
            FROM work_log WHERE actor='0'
                AND request->>'action' IN ('relation.input.set','relation.input.release')
            GROUP BY project,request->>'order_id'
        ), locks AS (
            SELECT b.project, j.key AS step, j.value AS input, i.uid
            FROM work_boards b JOIN project_instances i ON i.project=b.project
            JOIN json_each(b.body,'$.required_inputs') j
        )
        SELECT 1 FROM latest t JOIN work_log l ON t.seq=l.seq
            LEFT JOIN locks x ON x.project=t.project AND x.step=t.step
          WHERE NOT ?1 OR l.response->>'recorded' IS NOT 1
             OR l.response->>'order_id' IS NOT t.step
             OR (l.request->>'action'='relation.input.set') IS NOT (x.input IS NOT NULL)
        UNION ALL
        SELECT 1 FROM locks x LEFT JOIN latest t ON t.project=x.project AND t.step=x.step
            LEFT JOIN work_log l ON l.seq=t.seq
            LEFT JOIN publication_adoptions a ON a.id=x.input->>'id'
                AND a.consumer=x.uid AND a.order_id=x.step AND a.kind='knowledge'
          WHERE l.seq IS NULL OR l.request_id IS NOT x.input->>'receipt' OR a.id IS NULL
             OR a.expires_ms IS NOT x.input->>'expires_ms'
             OR length(x.input->>'proof') IS NOT 64 OR length(x.input->>'step') IS NOT 64
        UNION ALL
        SELECT 1 FROM work_runs w
            LEFT JOIN run_environments e ON e.run=w.id
            LEFT JOIN locks x ON x.project=w.project AND x.step=w.order_id
          WHERE w.ended_ms IS NULL
             AND NOT EXISTS(SELECT 1 FROM meeting_runs m WHERE m.run=w.id)
             AND e.claim->>'required_input_pin' IS NOT x.input->>'proof'",
        )?
        .exists([current])?
    {
        return Err(incompatible("invalid required input receipt"));
    }
    Ok(())
}

#[test]
fn writer_66_cannot_ignore_a_required_input_even_with_creation_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mailbox.sqlite3");
    drop(crate::store::Store::open(&path, 16, Default::default()).unwrap());
    let db = Connection::open(&path).unwrap();
    let record = Database::inspect(&db, &path, Kind::Mailbox).unwrap();
    assert_eq!(record.min_writer, MAILBOX_WRITER);
    assert_eq!(
        record.write_blocker_for(EVIDENCE_WRITER),
        Some("newer writer required")
    );
}
