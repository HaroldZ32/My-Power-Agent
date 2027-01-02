//! SQLite is authoritative for publication and reachability. This module
//! never touches a repository or a workspace on the mailbox worker.
use super::*;
use crate::snapshot::{Ledger, Op, Snapshot, FORMAT};
mod import;
pub(super) use import::cancel_import;
mod migration;
pub(in crate::store) use import::initialize_baselines;
pub(in crate::store) use migration::{initialize_migrations, migration_pending};

const RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub(in crate::store) fn initialize_snapshots(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "snapshot_operations")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "
        CREATE TABLE snapshot_operations(
            id TEXT PRIMARY KEY, uid TEXT NOT NULL, request_id TEXT NOT NULL,
            input TEXT NOT NULL, intent TEXT NOT NULL, state TEXT NOT NULL
            CHECK(state IN ('writing','available','quarantined','collecting','collected')),
            updated_ms INTEGER NOT NULL, UNIQUE(uid,request_id), UNIQUE(uid,id));
        CREATE INDEX snapshot_status ON snapshot_operations(uid,state,updated_ms);
        CREATE TABLE snapshots(
            id TEXT PRIMARY KEY, uid TEXT NOT NULL, format TEXT NOT NULL,
            root TEXT NOT NULL, parents TEXT NOT NULL, purpose TEXT NOT NULL,
            source TEXT NOT NULL, created_ms INTEGER NOT NULL, UNIQUE(uid,id),
            FOREIGN KEY(uid,id) REFERENCES snapshot_operations(uid,id));
        CREATE TABLE snapshot_pins(
            uid TEXT NOT NULL,id TEXT NOT NULL, kind TEXT NOT NULL,binding TEXT NOT NULL,
            PRIMARY KEY(uid,id,kind,binding),FOREIGN KEY(uid,id) REFERENCES snapshots(uid,id));
        CREATE TABLE snapshot_mappings(
            uid TEXT NOT NULL,id TEXT NOT NULL,kind TEXT NOT NULL,identity TEXT NOT NULL,
            path TEXT NOT NULL,version TEXT NOT NULL,root TEXT NOT NULL,
            PRIMARY KEY(uid,kind,identity,path,version,root,id),
            FOREIGN KEY(uid,id) REFERENCES snapshots(uid,id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::SNAPSHOT_WRITER; 2],
    )?;
    tx.commit()
}

pub(crate) fn record(db: &Connection, uid: &str, id: &str) -> Result<Snapshot> {
    let raw: Option<String> = db
        .query_row(
            "SELECT o.intent FROM snapshot_operations o
        JOIN snapshots s USING(uid,id) WHERE uid=? AND id=? AND state='available'
        AND s.root=json_extract(o.intent,'$.root') AND s.format=json_extract(o.intent,'$.format')
        AND s.parents=json_extract(o.intent,'$.parents') AND s.source=json_extract(o.intent,'$.source')
        AND s.created_ms=json_extract(o.intent,'$.created_ms') AND s.purpose=json_extract(o.intent,'$.purpose')",
            params![uid, id],
            |r| r.get(0),
        )
        .optional()?;
    let snap: Snapshot =
        decode(raw.ok_or_else(|| Error::NotFound("snapshot_unavailable".into()))?)?;
    if snap.uid != uid || snap.id != id || snap.format != FORMAT {
        return conflict("snapshot_mismatch");
    }
    Ok(snap)
}

pub(super) fn pin(db: &Connection, uid: &str, id: &str, kind: &str, binding: &str) -> Result<()> {
    record(db, uid, id)?;
    db.execute(
        "INSERT OR IGNORE INTO snapshot_pins VALUES(?,?,?,?)",
        params![uid, id, kind, binding],
    )?;
    Ok(())
}

pub(super) fn release(
    db: &Connection,
    uid: &str,
    id: &str,
    kind: &str,
    binding: &str,
) -> Result<()> {
    if db.execute(
        "DELETE FROM snapshot_pins WHERE uid=? AND id=? AND kind=? AND binding=?",
        params![uid, id, kind, binding],
    )? != 0
    {
        db.execute(
            "UPDATE snapshot_operations SET updated_ms=? WHERE uid=? AND id=?",
            params![now_ms(), uid, id],
        )?;
    }
    Ok(())
}

fn check_parents(db: &Connection, snap: &Snapshot) -> Result<()> {
    if snap.parents.len() > 128
        || snap.parents.iter().collect::<BTreeSet<_>>().len() != snap.parents.len()
    {
        return invalid("invalid_snapshot_parents");
    }
    for id in &snap.parents {
        record(db, &snap.uid, id)?;
    }
    Ok(())
}

pub(super) fn publish(db: &Connection, uid: &str, id: &str, draft: bool) -> Result<Value> {
    let intent:String=db.query_row("SELECT intent FROM snapshot_operations WHERE uid=? AND id=? AND state IN ('writing','quarantined')",
        params![uid,id],|r|r.get(0))?;
    let snap: Snapshot = decode(intent)?;
    if snap.uid != uid
        || snap.id != id
        || snap.format != FORMAT
        || (snap.purpose == "checkpoint") != draft
    {
        return conflict("snapshot_mismatch");
    }
    check_parents(db, &snap)?;
    db.execute(
        "INSERT INTO snapshots VALUES(?,?,?,?,?,?,?,?)",
        params![
            id,
            uid,
            snap.format,
            snap.root,
            json!(snap.parents).to_string(),
            snap.purpose,
            json!(snap.source).to_string(),
            snap.created_ms
        ],
    )?;
    if let Some(map) = &snap.source.external {
        db.execute(
            "INSERT INTO snapshot_mappings VALUES(?,?,?,?,?,?,?)",
            params![
                uid,
                id,
                map.kind,
                map.identity,
                map.path,
                map.version,
                snap.root
            ],
        )?;
    }
    db.execute(
        "UPDATE snapshot_operations SET state='available',updated_ms=? WHERE uid=? AND id=?",
        params![now_ms(), uid, id],
    )?;
    match snap.purpose.as_str() {
        "manual" | "merge" => pin(db, uid, id, "manual", "0")?,
        _ => pin(
            db,
            uid,
            id,
            &snap.purpose,
            snap.source.run.as_deref().unwrap_or(id),
        )?,
    }
    Ok(json!(snap))
}

fn gc_plan(db: &Connection, uid: &str) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT id,updated_ms FROM snapshot_operations o
        WHERE uid=? AND updated_ms<=? AND (state='available' OR
            (state='quarantined' AND intent->>'purpose'='checkpoint'))
        AND NOT EXISTS(SELECT 1 FROM snapshot_pins p WHERE p.uid=o.uid AND p.id=o.id)
        AND NOT EXISTS(SELECT 1 FROM snapshot_operations a,json_each(a.intent,'$.parents') parent
            WHERE a.uid=o.uid AND a.state='writing' AND parent.value=o.id) ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![uid, now_ms() - RETENTION_MS], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let token = sha256_hex(&json!([uid, rows]).to_string());
    let ids: Vec<_> = rows.iter().map(|r| &r.0).collect();
    Ok(json!({"uid":uid,"ids":ids,"token":token,"retention_ms":RETENTION_MS}))
}

fn unfinished(db: &Connection) -> Result<Value> {
    let mut stmt=db.prepare("SELECT i.project,o.uid,o.state,o.intent FROM snapshot_operations o
        JOIN project_instances i USING(uid) WHERE state IN ('writing','collecting') ORDER BY i.project,o.id")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(
                json!({"project":r.get::<_,String>(0)?,"uid":r.get::<_,String>(1)?,
        "state":r.get::<_,String>(2)?,"intent":r.get::<_,String>(3)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Value::Array(rows))
}

fn list(db: &Connection, uid: &str, after: &str) -> Result<Value> {
    let mut stmt=db.prepare("SELECT id,state,intent FROM snapshot_operations WHERE uid=? AND id>? ORDER BY id LIMIT 100")?;
    let rows = stmt.query_map(params![uid, after], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut items = Vec::new();
    let mut cursor = None;
    for row in rows {
        let (id, state, intent) = row?;
        let mut pins = db.prepare(
            "SELECT kind,binding FROM snapshot_pins WHERE uid=? AND id=? ORDER BY kind,binding",
        )?;
        let pins = pins
            .query_map(params![uid, id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let snapshot: Snapshot = decode(intent)?;
        items.push(json!({"snapshot":snapshot,"state":state,"pins":pins}));
        if items.len() == 100 {
            cursor = Some(id)
        }
    }
    Ok(json!({"uid":uid,"items":items,"next":cursor}))
}

impl Store {
    pub(super) fn snapshot_command(&mut self, cmd: Ledger) -> Result<ControlOutcome> {
        let Ledger { project, uid, op } = cmd;
        if let Op::Import(action) = op {
            return import::execute(&mut self.db, &project, *action);
        }
        let tx = self.db.transaction()?;
        if matches!(op, Op::Unfinished) {
            return Ok(ControlOutcome::plain(unfinished(&tx)?));
        }
        let actual = knowledge::uid(&tx, &project)?;
        if matches!(op, Op::Scope) {
            let p = Self::query_project(&tx, &project)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            return Ok(ControlOutcome::plain(
                json!({"uid":actual,"path":p.location}),
            ));
        }
        if uid != actual {
            return conflict("snapshot_project_changed");
        }
        if let Op::Migration(action) = op {
            let out = migration::execute(&tx, &project, &uid, *action)?;
            tx.commit()?;
            return Ok(out);
        }
        if let Op::Delivery(event) = op {
            let out = delivery::execute(&tx, &project, &uid, *event)?;
            tx.commit()?;
            return Ok(out);
        }
        if let Op::ReviewVersion { decision, proof } = op {
            let mut out = personal::approve_checked(&tx, &decision, Some((&uid, &proof)))?;
            if !out.events.is_empty() {
                personal::advance_dependencies(&tx, &mut out)?;
                secretary::api_dispatch::advance(&tx, &mut out)?;
            }
            tx.commit()?;
            return Ok(out);
        }
        if let Op::Version { request, proof } = op {
            let mut out = promotion::execute(&tx, &project, &uid, &request, proof.as_deref())?;
            // Snapshot goals become ACCEPTED on promotion. Preflight and
            // receipt replay have no work change event.
            if request["action"] == "version.promote" && !out.events.is_empty() {
                personal::advance_dependencies(&tx, &mut out)?;
                secretary::api_dispatch::advance(&tx, &mut out)?;
            }
            tx.commit()?;
            return Ok(out);
        }
        if let Op::Compose { id, step, result } = op {
            let p = Self::query_project(&tx, &project)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let out = composition::finish(&tx, &p, &uid, &id, step, result)?;
            tx.commit()?;
            return Ok(out);
        }
        let notify = matches!(op, Op::Publish(_) | Op::Collected(_));
        let value = match op {
            Op::Run(run, action) => runs::execute(&tx, &uid, &run, action)?,
            Op::Delivery(_)
            | Op::Scope
            | Op::Unfinished
            | Op::Import(_)
            | Op::Migration(_)
            | Op::Compose { .. }
            | Op::ReviewVersion { .. }
            | Op::Version { .. } => {
                unreachable!()
            }
            Op::Record(id) => json!(record(&tx, &uid, &id)?),
            Op::List { after } => list(&tx, &uid, &after)?,
            Op::Recall { key, input } => {
                let row=tx.query_row("SELECT input,intent,state FROM snapshot_operations WHERE uid=? AND request_id=?",
                    params![uid,key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?;
                if let Some((hash, intent, state)) = row {
                    if hash != input {
                        return conflict("snapshot_request_changed");
                    }
                    if matches!(state.as_str(), "collecting" | "collected") {
                        return conflict("snapshot_collected");
                    }
                    let snap: Snapshot = decode(intent)?;
                    if snap.uid != uid {
                        return conflict("snapshot_project_changed");
                    }
                    if state == "available" {
                        record(&tx, &uid, &snap.id)?;
                    }
                    json!({"state":state,"snapshot":snap})
                } else {
                    Value::Null
                }
            }
            Op::Reserve {
                key,
                input,
                mut snapshot,
            } => {
                if snapshot.uid != uid || snapshot.format != FORMAT {
                    return invalid("snapshot_mismatch");
                }
                if snapshot.purpose == "checkpoint" {
                    checkpoint::validate(&tx, &snapshot)?;
                }
                check_parents(&tx, &snapshot)?;
                snapshot.id = mint_random_hex(16)?;
                snapshot.created_ms = now_ms();
                // A draft has no independent publication step. Keep it
                // unreadable and reclaimable until its receipt takes the pin.
                let state = if snapshot.purpose == "checkpoint" {
                    "quarantined"
                } else {
                    "writing"
                };
                tx.execute(
                    "INSERT INTO snapshot_operations VALUES(?,?,?,?,?,?,?)",
                    params![
                        snapshot.id,
                        uid,
                        key,
                        input,
                        json!(snapshot).to_string(),
                        state,
                        snapshot.created_ms
                    ],
                )?;
                json!(snapshot)
            }
            Op::Publish(id) => publish(&tx, &uid, &id, false)?,
            Op::Quarantine(id) => {
                tx.execute("UPDATE snapshot_operations SET state='quarantined',updated_ms=? WHERE uid=? AND id=? AND state='writing'",
                    params![now_ms(),uid,id])?;
                json!({})
            }
            Op::Pin { id, retain } => {
                if retain {
                    pin(&tx, &uid, &id, "manual", "0")?
                } else {
                    record(&tx, &uid, &id)?;
                    release(&tx, &uid, &id, "manual", "0")?;
                }
                json!({"id":id,"manual":retain})
            }
            Op::PreviewGc => gc_plan(&tx, &uid)?,
            Op::Collect(token) => {
                let plan = gc_plan(&tx, &uid)?;
                if plan["token"] != token {
                    return conflict("snapshot_gc_plan_changed");
                }
                if tx.query_row("SELECT EXISTS(SELECT 1 FROM snapshot_operations WHERE uid=? AND state IN ('collecting','writing'))",
                    [&uid],|r|r.get::<_,bool>(0))?{return conflict("snapshot_recovery_pending")}
                // Retire the internal content key before removing any refs.
                // A new save can then claim the same bytes under a fresh id
                // even if cleanup stops before Collected. User keys stay put.
                for id in plan["ids"].as_array().unwrap() {
                    if tx.execute(
                        "UPDATE snapshot_operations SET state='collecting',updated_ms=?,
                        request_id=CASE WHEN intent->>'purpose'='checkpoint' THEN 'collected:checkpoint:'||id ELSE request_id END
                        WHERE uid=? AND id=? AND (state='available' OR (state='quarantined' AND intent->>'purpose'='checkpoint'))",
                        params![now_ms(),uid,id.as_str()],
                    )? != 1 {
                        return conflict("snapshot_gc_plan_changed");
                    }
                }
                plan
            }
            Op::Collected(ids) => {
                for id in &ids {
                    // Older interrupted collections still hold the key.
                    if tx.execute("UPDATE snapshot_operations SET state='collected',updated_ms=?,
                        request_id=CASE WHEN intent->>'purpose'='checkpoint' THEN 'collected:checkpoint:'||id ELSE request_id END
                        WHERE uid=? AND id=? AND state='collecting'",
                        params![now_ms(),uid,id])?!=1{return conflict("snapshot_gc_plan_changed")}
                }
                json!({"ids":ids})
            }
        };
        tx.commit()?;
        let mut out = ControlOutcome::plain(value);
        if notify {
            out.events.push(StoreEvent {
                project_name: project,
                agent_id: None,
                kind: "snapshots_changed".into(),
                payload: json!({}),
            });
        }
        Ok(out)
    }
}
