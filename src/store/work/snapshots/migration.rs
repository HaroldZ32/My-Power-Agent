//! Fence claims separately from the user's scheduling preference. A cutover
//! publishes the checked bindings and changes mode in one mailbox transaction.
use super::*;
use crate::snapshot::Migration;
mod history;

pub(in crate::store) fn initialize_migrations(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "snapshot_migrations")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE snapshot_migrations(
        seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT UNIQUE NOT NULL, uid TEXT NOT NULL,request_id TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('paused','prepared','active','cancelled','rolled_back')),
        enabled INTEGER NOT NULL,automatic INTEGER NOT NULL,prepared TEXT,activation TEXT,rollback TEXT,
        created_ms INTEGER NOT NULL,prior_snapshots TEXT,UNIQUE(uid,request_id));
        CREATE UNIQUE INDEX migration_current ON snapshot_migrations(uid) WHERE state IN ('paused','prepared','active');")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::MIGRATION_WRITER; 2],
    )?;
    tx.commit()
}

pub(in crate::store) fn migration_pending(db: &Connection, project: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshot_migrations JOIN project_instances USING(uid)
        WHERE project=? AND state IN ('paused','prepared'))",
        [project],
        |r| r.get(0),
    )?)
}

fn inspect(db: &Connection, uid: &str, id: Option<&str>) -> Result<Value> {
    let row=db.query_row("SELECT id,state,enabled,automatic,prepared,activation,rollback,created_ms
        FROM snapshot_migrations WHERE uid=? AND (?2 IS NULL OR id=?2) ORDER BY seq DESC LIMIT 1",
        params![uid,id],|r|{
            let read=|i:usize|->rusqlite::Result<Value>{
                Ok(r.get::<_,Option<String>>(i)?.map(stored_json).transpose()?.unwrap_or(Value::Null))
            };
            Ok(json!({"id":r.get::<_,String>(0)?,"uid":uid,"state":r.get::<_,String>(1)?,
                "enabled":r.get::<_,bool>(2)?,"automatic":r.get::<_,bool>(3)?,
                "prepared":read(4)?,"activation":read(5)?,"rollback":read(6)?,"created_ms":r.get::<_,i64>(7)?}))
        }).optional()?;
    match (row, id) {
        (Some(v), _) => Ok(v),
        (None, None) => Ok(json!({"uid":uid,"state":"none"})),
        _ => not_found("migration_not_found"),
    }
}

// Check before pausing and again when preparing and activating the plan.
// Closed orders retain their historical references. A rollback can still
// return an already migrated project to its original Git workspace.
fn migration_board(db: &Connection, p: &ProjectRecord) -> Result<Board> {
    let b = Board::load(db, p)?;
    if p.snapshot_id.is_none()
        && b.orders.iter().any(|o| {
            b.required_inputs.contains_key(&o.id)
                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
        })
    {
        return conflict("migration_required_input_pending");
    }
    Ok(b)
}

fn pause(db: &Connection, p: &ProjectRecord, uid: &str, key: &str) -> Result<Value> {
    validate_request_id(key)?;
    if let Some(id) = db
        .query_row(
            "SELECT id FROM snapshot_migrations WHERE uid=? AND request_id=?",
            params![uid, key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return inspect(db, uid, Some(&id));
    }
    if p.snapshot_id.is_some()
        || p.hub_git_path.is_empty()
        || !p.members.is_empty()
        || !matches!(p.status.as_str(), "active" | "paused")
    {
        return conflict("migration_not_available");
    }
    if migration_pending(db, &p.name)? {
        return conflict("migration_paused");
    }
    let b = migration_board(db, p)?;
    let id = mint_random_hex(16)?;
    db.execute(
        "INSERT INTO snapshot_migrations(id,uid,request_id,state,enabled,automatic,created_ms)
        VALUES(?,?,?,'paused',?,?,?)",
        params![id, uid, key, b.enabled, b.automatic, now_ms()],
    )?;
    inspect(db, uid, Some(&id))
}

fn validate_plan(
    db: &Connection,
    p: &ProjectRecord,
    uid: &str,
    m: &Value,
    plan: &Value,
) -> Result<()> {
    let inputs = history::inputs(db, p, uid)?;
    if inputs["busy"] != false
        || inputs["enabled"] != m["enabled"]
        || inputs["automatic"] != m["automatic"]
        || plan["ledger_digest"] != sha256_hex(&inputs.to_string())
        || plan["uid"] != uid
        || plan["id"] != m["id"]
        || plan["references"] != inputs["references"]
        || p.snapshot_id.is_some()
    {
        return conflict("migration_changed");
    }
    let mapping = plan["mapping"]
        .as_object()
        .ok_or_else(|| Error::Conflict("missing_migration_mapping".into()))?;
    if mapping.len() != plan["roots"].as_object().map_or(0, |r| r.len())
        || !mapping.contains_key(field(plan, "baseline")?)
        || inputs["references"].as_array().unwrap().iter().any(|r| {
            r["commit"]
                .as_str()
                .is_none_or(|k| !mapping.contains_key(k))
        })
    {
        return conflict("incomplete_migration");
    }
    for (sha, id) in mapping {
        let id = id
            .as_str()
            .ok_or_else(|| Error::Conflict("missing_migration_mapping".into()))?;
        let item = record(db, uid, id)?;
        let external = item
            .source
            .external
            .ok_or_else(|| Error::Conflict("invalid_migration_source".into()))?;
        if external.version != *sha
            || item.purpose != "legacy"
            || plan["roots"][sha] != item.root
            || plan["sources"][sha] != json!(external)
        {
            return conflict("migration_changed");
        }
        pin(db, uid, id, "legacy", id)?;
    }
    Ok(())
}

fn stamp(db: &Connection, project: &str) -> Result<String> {
    let info = db.query_row(
        "SELECT body,
        (SELECT max(seq) FROM work_log WHERE project=?1),
        (SELECT count(*) FROM work_runs WHERE project=?1)
        FROM work_boards WHERE project=?1",
        [project],
        |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, Option<i64>>(2)?
            ]))
        },
    )?;
    Ok(sha256_hex(&info.to_string()))
}

fn activate(
    db: &Connection,
    p: &ProjectRecord,
    uid: &str,
    m: &Value,
    digest: &str,
    data: &str,
) -> Result<Value> {
    let plan = &m["prepared"];
    if plan["digest"] != digest {
        return conflict("migration_changed");
    }
    if m["state"] == "active" {
        return Ok(m["activation"].clone());
    }
    if m["state"] != "prepared" {
        return conflict("migration_closed");
    }
    validate_plan(db, p, uid, m, plan)?;
    let head = field(&plan["mapping"], field(plan, "baseline")?)?;
    db.execute(
        "INSERT INTO snapshot_projects VALUES(?1,?2,?2,1,?3)",
        params![uid, head, data],
    )?;
    let mut b = Board::load(db, p)?;
    b.enabled = true;
    b.automatic = false;
    b.version += 1;
    b.save(db, &p.name)?;
    let receipt = json!({"uid":uid,"id":m["id"],"state":"active","head":head,"digest":digest,
        "automatic":false,"stamp":stamp(db,&p.name)?,"activated_ms":now_ms()});
    // An implicit SQLite rowid is not stable across a database rebuild.
    // Remember exact identities and states, including any pre-cutover
    // intent that might only finish after the switch.
    db.execute(
        "UPDATE snapshot_migrations SET state='active',activation=?,
        prior_snapshots=(SELECT json_group_object(id,state) FROM snapshot_operations WHERE uid=?) WHERE id=?",
        params![receipt.to_string(),uid,field(m, "id")?],
    )?;
    Ok(receipt)
}

// Keep immutable manual snapshots even after returning to a legacy board.
// Changes to the workflow itself need a forward repair or verified transfer.
fn rollback_plan(db: &Connection, p: &ProjectRecord, uid: &str, m: &Value) -> Result<Value> {
    if m["state"] != "active" {
        return conflict("migration_closed");
    }
    let activation = &m["activation"];
    let intact: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshot_projects
        WHERE uid=? AND head=baseline AND head=? AND revision=1)",
        params![uid, field(activation, "head")?],
        |r| r.get(0),
    )?;
    if !intact
        || activation["stamp"] != stamp(db, &p.name)?
        || history::inputs(db, p, uid)?["busy"] != false
    {
        return conflict("migration_has_new_work");
    }
    let before: BTreeMap<String, String> = decode(db.query_row(
        "SELECT prior_snapshots FROM snapshot_migrations WHERE id=? AND uid=?",
        params![field(m, "id")?, uid],
        |r| r.get(0),
    )?)?;
    let mut st = db.prepare("SELECT id,state FROM snapshot_operations WHERE uid=? ORDER BY id")?;
    let mut rows = st.query([uid])?;
    let mut retain = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let state: String = row.get(1)?;
        if matches!(state.as_str(), "writing" | "collecting") {
            return conflict("migration_incomplete_delta");
        }
        if before
            .get(&id)
            .is_some_and(|saved| saved == &state || saved == "available" && state == "collected")
        {
            continue;
        }
        if state != "available" {
            return conflict("migration_incomplete_delta");
        }
        let item = record(db, uid, &id)?;
        if !matches!(item.purpose.as_str(), "manual" | "merge") {
            return conflict("migration_has_new_work");
        }
        retain.push(id);
    }
    let mut plan = json!({"uid":uid,"id":m["id"],"retain":retain,"head":activation["head"],
        "activation":activation["digest"],"automatic":m["automatic"],"enabled":m["enabled"]});
    plan["digest"] = json!(sha256_hex(&plan.to_string()));
    Ok(plan)
}

fn rollback(
    db: &Connection,
    p: &ProjectRecord,
    uid: &str,
    m: &Value,
    digest: &str,
) -> Result<Value> {
    if m["state"] == "rolled_back" && m["rollback"]["digest"] == digest {
        return Ok(m["rollback"].clone());
    }
    let mut plan = rollback_plan(db, p, uid, m)?;
    if plan["digest"] != digest {
        return conflict("rollback_changed");
    }
    let id = field(m, "id")?;
    for delta in plan["retain"].as_array().unwrap() {
        pin(db, uid, delta.as_str().unwrap(), "rollback", id)?;
    }
    let mut b = Board::load(db, p)?;
    b.enabled = m["enabled"] == true;
    b.automatic = m["automatic"] == true;
    b.version += 1;
    b.save(db, &p.name)?;
    db.execute("DELETE FROM snapshot_projects WHERE uid=?", [uid])?;
    plan["state"] = json!("rolled_back");
    plan["rolled_back_ms"] = json!(now_ms());
    db.execute(
        "UPDATE snapshot_migrations SET state='rolled_back',rollback=? WHERE id=?",
        params![plan.to_string(), id],
    )?;
    Ok(plan)
}

pub(super) fn execute(
    db: &Connection,
    project: &str,
    uid: &str,
    cmd: Migration,
) -> Result<ControlOutcome> {
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let value = match cmd {
        Migration::Status => return Ok(ControlOutcome::plain(inspect(db, uid, None)?)),
        Migration::Pause(key) => pause(db, &p, uid, &key)?,
        Migration::Inputs => return Ok(ControlOutcome::plain(history::inputs(db, &p, uid)?)),
        Migration::Inspect(id) => return Ok(ControlOutcome::plain(inspect(db, uid, Some(&id))?)),
        Migration::Cancel(id) => {
            if db.execute("UPDATE snapshot_migrations SET state='cancelled' WHERE uid=? AND id=? AND state IN ('paused','prepared','cancelled')",params![uid,id])?!=1 {
                return conflict("migration_closed");
            }
            inspect(db, uid, Some(&id))?
        }
        Migration::Prepare { id, plan } => {
            let m = inspect(db, uid, Some(&id))?;
            if m["state"] != "paused" {
                return conflict("migration_closed");
            }
            validate_plan(db, &p, uid, &m, &plan)?;
            db.execute(
                "UPDATE snapshot_migrations SET state='prepared',prepared=? WHERE uid=? AND id=?",
                params![plan.to_string(), uid, id],
            )?;
            plan
        }
        Migration::Activate { id, digest, data } => {
            activate(db, &p, uid, &inspect(db, uid, Some(&id))?, &digest, &data)?
        }
        Migration::PreviewRollback(id) => {
            return Ok(ControlOutcome::plain(rollback_plan(
                db,
                &p,
                uid,
                &inspect(db, uid, Some(&id))?,
            )?))
        }
        Migration::Rollback { id, digest } => {
            rollback(db, &p, uid, &inspect(db, uid, Some(&id))?, &digest)?
        }
    };
    Ok(changed(project, value))
}
