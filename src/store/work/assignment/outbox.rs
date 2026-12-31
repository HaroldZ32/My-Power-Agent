//! The registering transaction owns the fact. An advance is a coalesced
//! invalidation, never a delivery lease or an independent source of truth.
use super::*;

pub(super) fn register(db: &Connection, id: &str) -> Result<bool> {
    // A withdrawal still needs one final advance (e.g. to stop a worker).
    Ok(db.execute("INSERT INTO assignment_outbox(kind,dedup,assignment_id,target,version,state,due_ms)
        SELECT 'advance','item/'||a.id,a.id,json_object('consumer','intake'),1,'pending',?2 FROM assignments a
        WHERE a.id=?1 AND a.authority->>'capability'='intake' AND NOT EXISTS(SELECT 1 FROM order_dispatch o WHERE o.source=a.source_id AND o.slot=a.item-1)
        ON CONFLICT(kind,dedup) DO UPDATE SET version=version+1,state='pending',
            due_ms=excluded.due_ms,failures=0,error=NULL,receipt=NULL
            WHERE assignment_outbox.target->>'consumer'='intake'",
        params![id,now_ms()])?==1)
}

// Scope changes take effect immediately in the source tables. The keyset
// scan only arranges follow-up work, so an interrupted scan grants nothing.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::store::work) enum Scope {
    Manager(i64),
    Access(i64),
    Session(String),
    Project { uid: String, change: String },
}

pub(in crate::store::work) fn invalidate(db: &Connection, scope: Scope) -> Result<()> {
    let upper: Option<i64> = match &scope {
        Scope::Project { uid, .. } => db.query_row(
            "SELECT max(seq) FROM assignments WHERE bound_uid=? AND withdrawn_ms IS NULL",
            [uid],
            |r| r.get(0),
        )?,
        _ => db.query_row("SELECT max(seq) FROM assignments", [], |r| r.get(0))?,
    };
    let Some(upper) = upper else { return Ok(()) };
    let target = json!({"consumer":"intake","scope":scope}).to_string();
    db.execute(
        "INSERT INTO assignment_outbox(kind,dedup,target,version,state,due_ms,cursor,upper_bound)
        VALUES('advance',?1,?2,1,'pending',?3,0,?4) ON CONFLICT(kind,dedup) DO NOTHING",
        params![
            format!("range/{}", sha256_hex(&target)),
            target,
            now_ms(),
            upper
        ],
    )?;
    Ok(())
}

const BATCH: i64 = 32;

pub(super) fn expand(
    db: &Connection,
    key: &str,
    version: i64,
    target: &Value,
    cursor: i64,
    upper: i64,
) -> Result<bool> {
    let scope: Scope = serde_json::from_value(target["scope"].clone())
        .map_err(|_| Error::Conflict("invalid_assignment_scope".into()))?;
    // Bound the *scan*, including tombstones and already dispatched rows.
    let (session, uid) = match &scope {
        Scope::Session(key) => (Some(key), None),
        Scope::Project { uid, .. } => (None, Some(uid)),
        _ => (None, None),
    };
    let mut scan=db.prepare(
        "SELECT a.seq,a.id,a.withdrawn_ms IS NULL AND r.intent!='record'
         AND NOT EXISTS(SELECT 1 FROM order_dispatch o WHERE o.source=a.source_id AND o.slot=a.item-1)
         AND CASE WHEN ?4 THEN a.bound_uid IS NOT NULL AND r.intent IN ('staff','execute')
            WHEN ?5 IS NOT NULL THEN r.authority->>'session'=?5
            WHEN ?6 IS NOT NULL THEN a.bound_uid=?6
            ELSE a.bound_uid IS NOT NULL END
         FROM assignments a JOIN assignment_revisions r ON r.assignment_id=a.id AND r.revision=a.revision
         WHERE a.seq>?1 AND a.seq<=?2 ORDER BY a.seq LIMIT ?3")?;
    let mut rows = scan.query(params![
        cursor,
        upper,
        BATCH,
        matches!(scope, Scope::Manager(_)),
        session,
        uid
    ])?;
    let mut next = cursor;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        next = row.get(0)?;
        if row.get::<_, bool>(2)? {
            register(db, &row.get::<_, String>(1)?)?;
        }
        count += 1;
    }
    if count < BATCH {
        next = upper;
    }
    db.execute("UPDATE assignment_outbox SET cursor=?1 WHERE kind='advance' AND dedup=?2 AND version=?3 AND state='pending'",
        params![next,key,version])?;
    Ok(next == upper)
}

pub(super) fn next(db: &Connection) -> Result<Option<i64>> {
    Ok(db.query_row("SELECT due_ms FROM assignment_outbox WHERE kind='advance' AND state='pending' AND target->>'consumer'='intake'
        ORDER BY due_ms,dedup LIMIT 1",[],|r|r.get(0)).optional()?)
}

// Kept off the daemon's dispatch surface until external actions are enabled.
// Exercise the real SQL contract in an isolated mailbox in the meantime.
#[cfg(test)]
pub(super) mod delivery;
