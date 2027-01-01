//! The registering transaction owns the fact. An advance is a coalesced
//! invalidation, never a delivery lease or an independent source of truth.
use super::*;

pub(super) fn register(db: &Connection, id: &str) -> Result<bool> {
    // A withdrawal still needs one final advance (e.g. to stop a worker).
    Ok(db.execute("INSERT INTO assignment_outbox(kind,dedup,assignment_id,target,version,state,due_ms)
        SELECT 'advance','item/'||a.id,a.id,json_object('consumer',a.authority->>'capability'),1,'pending',?2 FROM assignments a
        WHERE a.id=?1 AND a.authority->>'capability' IN ('intake','manager_plan','manager_dispatch','manager_projects') AND NOT EXISTS(SELECT 1 FROM order_dispatch o WHERE o.source=a.source_id AND o.slot=a.item-1)
        ON CONFLICT(kind,dedup) DO UPDATE SET version=version+1,state='pending',
            due_ms=excluded.due_ms,failures=0,error=NULL,receipt=NULL
            WHERE assignment_outbox.target->>'consumer'=excluded.target->>'consumer'",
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
    // Prioritize the small active set. Keyset pagination via the partial
    // host index avoids scanning historic assignments before interrupting.
    if db.prepare("SELECT 1 FROM assignment_hosts INDEXED BY assignment_active_host WHERE released_ms IS NULL LIMIT 1")?.exists([])?{
        let active=json!({"consumer":CAPABILITY,"scope":scope,"active":true}).to_string();
        db.execute("INSERT INTO assignment_outbox(kind,dedup,target,version,state,due_ms,cursor,upper_bound)
            VALUES('advance',?1,?2,1,'pending',0,0,?3) ON CONFLICT(kind,dedup) DO UPDATE SET
            version=version+1,target=excluded.target,state='pending',due_ms=0,cursor=0,
            upper_bound=excluded.upper_bound,receipt=NULL,error=NULL,failures=0",
            params![format!("active/{}",sha256_hex(&active)),active,upper])?;
    }
    let target = json!({"consumer":"intake","scope":scope}).to_string();
    db.execute(
        "INSERT INTO assignment_outbox(kind,dedup,target,version,state,due_ms,cursor,upper_bound)
        VALUES('advance',?1,?2,1,'pending',?3,0,?4) ON CONFLICT(kind,dedup) DO UPDATE SET
          version=version+1,target=excluded.target,state='pending',due_ms=excluded.due_ms,cursor=0,
          upper_bound=excluded.upper_bound,receipt=NULL,error=NULL,failures=0
          WHERE state!='pending' OR cursor!=0 OR upper_bound!=excluded.upper_bound",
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
    if target["active"] == true {
        let mut q=db.prepare("SELECT assignment_id FROM assignment_hosts INDEXED BY assignment_active_host
            WHERE released_ms IS NULL AND assignment_id>? AND purpose='manager_plan' ORDER BY assignment_id LIMIT ?")?;
        let ids = q
            .query_map(
                params![target["after"].as_str().unwrap_or_default(), BATCH],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in &ids {
            let r = facts::load(db, id)?;
            let affected = match &scope {
                Scope::Session(key) => r.authority["session"] == *key,
                Scope::Project { uid, .. } => r.uid.as_ref() == Some(uid),
                _ => true,
            };
            if affected {
                planning::recheck(db, &r)?;
            }
        }
        if ids.len() == BATCH as usize {
            db.execute(
                "UPDATE assignment_outbox SET target=json_set(target,'$.after',?)
                WHERE kind='advance' AND dedup=? AND version=? AND state='pending'",
                params![ids.last(), key, version],
            )?;
            return Ok(false);
        }
        return Ok(true);
    }
    // Bound the *scan*, including tombstones and already dispatched rows.
    let (session, uid) = match &scope {
        Scope::Session(key) => (Some(key), None),
        Scope::Project { uid, .. } => (None, Some(uid)),
        _ => (None, None),
    };
    let mut scan=db.prepare(
        "SELECT a.seq,a.id,a.withdrawn_ms IS NULL AND r.intent!='record'
         AND NOT EXISTS(SELECT 1 FROM order_dispatch o WHERE o.source=a.source_id AND o.slot=a.item-1)
         AND CASE WHEN ?5 IS NOT NULL THEN r.authority->>'session'=?5
            WHEN ?6 IS NOT NULL THEN a.bound_uid=?6
            -- An office can be lost before this assignment has a project.
            WHEN a.bound_uid IS NULL THEN a.authority->>'$.office.agent' IS NOT NULL
            WHEN ?4 THEN r.intent IN ('staff','execute')
            ELSE 1 END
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
    Ok(db.query_row("SELECT due_ms FROM assignment_outbox WHERE kind='advance' AND state='pending' AND target->>'consumer' IN ('intake','manager_plan','manager_dispatch','manager_projects')
        ORDER BY due_ms,dedup LIMIT 1",[],|r|r.get(0)).optional()?)
}

pub(super) mod delivery;
