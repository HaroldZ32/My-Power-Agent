//! A snapshot import reserves a name and a future UID. There is no visible
//! project until the private ref has been read back and restored successfully.
use super::*;
use crate::snapshot::Import;

pub(in crate::store) fn initialize_baselines(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "snapshot_projects")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch("
        CREATE TABLE snapshot_imports(
            id TEXT PRIMARY KEY, uid TEXT UNIQUE NOT NULL, name TEXT NOT NULL, location TEXT NOT NULL,
            input TEXT NOT NULL, data TEXT NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('pending','created','cancelled')),response TEXT,
            UNIQUE(name,id), FOREIGN KEY(uid,id) REFERENCES snapshot_operations(uid,id));
        CREATE TABLE snapshot_import_requests(
            name TEXT NOT NULL,request_id TEXT NOT NULL,id TEXT NOT NULL,
            PRIMARY KEY(name,request_id),FOREIGN KEY(name,id) REFERENCES snapshot_imports(name,id));
        CREATE UNIQUE INDEX snapshot_pending_name ON snapshot_imports(name) WHERE state='pending';
        CREATE UNIQUE INDEX snapshot_pending_path ON snapshot_imports(location) WHERE state='pending';
        CREATE TABLE snapshot_projects(
            uid TEXT PRIMARY KEY REFERENCES project_instances(uid) ON DELETE CASCADE,
            baseline TEXT NOT NULL,head TEXT NOT NULL,revision INTEGER NOT NULL,data TEXT NOT NULL,
            FOREIGN KEY(uid,baseline) REFERENCES snapshots(uid,id),
            FOREIGN KEY(uid,head) REFERENCES snapshots(uid,id));")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::BASELINE_WRITER; 2],
    )?;
    tx.commit()
}

fn pending(db: &Connection, project: &str) -> Result<Value> {
    let mut stmt=db.prepare("SELECT i.name,i.data,o.intent FROM snapshot_imports i
        JOIN snapshot_operations o USING(uid,id) WHERE i.state='pending' AND (?1='' OR i.name=?1) ORDER BY i.name")?;
    let rows = stmt.query_map([project], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut result = Vec::new();
    for row in rows {
        let (name, data, intent) = row?;
        let snap: Snapshot = decode(intent)?;
        result.push(json!({"project":name,"data":data,"snapshot":snap,"state":"pending"}));
    }
    Ok(json!({"imports":result}))
}

fn existing(db: &Connection, project: &str, key: &str, input: &str) -> Result<Value> {
    validate_request_id(key)?;
    let row = db
        .query_row(
            "SELECT i.input,i.state,i.response,i.data,o.intent,
        EXISTS(SELECT 1 FROM project_instances p WHERE p.uid=i.uid AND p.project=i.name)
        FROM snapshot_imports i JOIN snapshot_operations o USING(uid,id)
        LEFT JOIN snapshot_import_requests r ON r.name=i.name AND r.id=i.id AND r.request_id=?2
        WHERE i.name=?1 AND (r.id IS NOT NULL OR (i.input=?3 AND i.state='created'
            AND EXISTS(SELECT 1 FROM project_instances p WHERE p.uid=i.uid AND p.project=i.name)))
        ORDER BY r.id IS NOT NULL DESC LIMIT 1",
            params![project, key, input],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((saved, state, receipt, data, intent, live)) = row else {
        return Ok(Value::Null);
    };
    check_request_match(saved.as_str(), input)?;
    let snap: Snapshot = decode(intent)?;
    match state.as_str() {
        "created" if !live => conflict("stale_project_instance"),
        "created" => {
            // A second key for the same immutable input is also a permanent
            // receipt. It cannot later create another incarnation.
            db.execute(
                "INSERT OR IGNORE INTO snapshot_import_requests VALUES(?,?,?)",
                params![project, key, snap.id],
            )?;
            decode(receipt.ok_or_else(|| Error::Conflict("missing_import_receipt".into()))?)
        }
        "pending" => Ok(json!({"state":"pending","snapshot":snap,"data":data})),
        _ => conflict("snapshot_import_cancelled"),
    }
}

// A pending private snapshot is not a project. At publication recheck its
// original approval and persist the chat receipt in the same transaction.
fn empty_plan(tx: &rusqlite::Transaction<'_>, project: &str, request: &str) -> Result<Value> {
    personal::verify_executing_chat_plan(tx, request)?;
    let plan: String = tx.query_row(
        "SELECT body FROM chat_requests WHERE id=?1",
        [request],
        |r| r.get(0),
    )?;
    let plan: Value = decode(plan)?;
    let effect = &plan["effect"];
    if plan["tool"] != "chat_project"
        || effect["action"] != "create"
        || effect["project"] != project
        || effect["workspace_mode"] != "managed_snapshot"
    {
        return conflict("project_plan_changed");
    }
    Ok(effect["pending_staffing"].clone())
}

pub(super) fn execute(
    db: &mut Connection,
    project: &str,
    action: Import,
) -> Result<ControlOutcome> {
    if !project.is_empty() || !matches!(action, Import::Pending) {
        validate_project_name(project)?;
    }
    let tx = db.transaction()?;
    let out = match action {
        Import::Pending => ControlOutcome::plain(pending(&tx, project)?),
        Import::Lookup { key, input } => {
            ControlOutcome::plain(existing(&tx, project, &key, &input)?)
        }
        Import::Begin {
            key,
            input,
            mut snapshot,
            data,
        } => {
            validate_request_id(&key)?;
            let Some(source) = snapshot.source.external.as_ref() else {
                return invalid("missing_snapshot_source");
            };
            if source.kind == "managed_empty" {
                empty_plan(&tx, project, &source.identity)?;
            }
            let location = source.path.clone();
            project_imports::available(&tx, project, &location)?;
            snapshot.id = mint_random_hex(16)?;
            snapshot.uid = mint_random_hex(16)?;
            snapshot.created_ms = now_ms();
            tx.execute(
                "INSERT INTO snapshot_operations VALUES(?,?,?,?,?,'writing',?)",
                params![
                    snapshot.id,
                    snapshot.uid,
                    format!("baseline:{key}"),
                    input,
                    json!(snapshot).to_string(),
                    snapshot.created_ms
                ],
            )?;
            tx.execute(
                "INSERT INTO snapshot_imports VALUES(?,?,?,?,?,?,'pending',NULL)",
                params![snapshot.id, snapshot.uid, project, location, input, data],
            )?;
            tx.execute(
                "INSERT INTO snapshot_import_requests VALUES(?,?,?)",
                params![project, key, snapshot.id],
            )?;
            ControlOutcome::plain(json!({"state":"pending","snapshot":snapshot,"data":data}))
        }
        Import::Cancel { id } => {
            cancel_import(&tx, project, &id)?;
            ControlOutcome::plain(json!({"state":"cancelled","id":id}))
        }
        Import::Publish { id } => {
            let (uid,location,data):(String,String,String)=tx.query_row("SELECT uid,location,data FROM snapshot_imports WHERE id=? AND name=? AND state='pending'",
                params![id,project],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            let snap = publish(&tx, &uid, &id, false)?;
            if snap["purpose"] != "baseline" || snap["source"]["external"]["path"] != location {
                return conflict("snapshot_import_changed");
            }
            // Use the standard creation triggers, binding the reserved UID
            // before any work, permissions or messages can be associated.
            let mut out = project_imports::insert_project(&tx, project, &location, "")?;
            if tx.execute(
                "UPDATE project_instances SET uid=? WHERE project=?",
                params![uid, project],
            )? != 1
            {
                return conflict("missing_project_instance");
            }
            tx.execute(
                "INSERT INTO snapshot_projects VALUES(?1,?2,?2,1,?3)",
                params![uid, id, data],
            )?;
            let mut board = Board {
                enabled: true,
                ..Board::default()
            };
            board.save(&tx, project)?;
            if snap["source"]["external"]["kind"] == "managed_empty" {
                let request = field(&snap["source"]["external"], "identity")?;
                let staffing = empty_plan(&tx, project, request)?;
                let mut step = json!({"kind":"project","action":"create","project":project,
                    "instance":uid,"status":"active","workspace_mode":"managed_snapshot",
                    "automatic":false,"board_version":board.version});
                if staffing.is_object() {
                    step["pending_staffing"] = staffing;
                }
                personal::record_project_plan_step(&tx, request, &step)?;
            }
            let response = json!({"state":"created","project":project,"uid":uid,"snapshot":snap,"operation_id":id});
            tx.execute(
                "UPDATE snapshot_imports SET state='created',response=? WHERE id=?",
                params![response.to_string(), id],
            )?;
            out.value = response;
            out
        }
    };
    tx.commit()?;
    Ok(out)
}

pub(in crate::store::work) fn cancel_import(
    tx: &Connection,
    project: &str,
    id: &str,
) -> Result<()> {
    let n=tx.execute("UPDATE snapshot_imports SET state='cancelled' WHERE name=? AND id=? AND state IN ('pending','cancelled')",
                params![project,id])?;
    if n != 1 {
        return conflict("snapshot_import_not_pending");
    }
    tx.execute("UPDATE snapshot_operations SET state='quarantined',updated_ms=? WHERE id=? AND state='writing'",params![now_ms(),id])?;
    Ok(())
}
