//! One row per external action, with a stable operation ID across retries.
//! Events retain the individual attempts. Upgrading never submits a request.
use super::*;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "delivery_steps")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE delivery_steps(
          uid TEXT NOT NULL,id TEXT NOT NULL,action TEXT NOT NULL,
          operation_id TEXT NOT NULL UNIQUE,attempt INTEGER NOT NULL,state TEXT NOT NULL,
          receipt TEXT,updated_ms INTEGER NOT NULL,PRIMARY KEY(uid,id,action),
          FOREIGN KEY(uid,id) REFERENCES delivery_orders(uid,id));
         INSERT INTO delivery_steps
         SELECT uid,id,json_extract(body,'$.actions[0]'),json_extract(body,'$.operation_id'),
           json_extract(body,'$.attempt'),state,json_extract(body,'$.receipt'),json_extract(body,'$.updated_ms')
         FROM delivery_orders;"
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::STEP_WRITER; 2],
    )?;
    tx.commit()
}

pub(super) fn initialize_publications(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "delivery_publications")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE delivery_publications(
          uid TEXT NOT NULL,id TEXT NOT NULL,action TEXT NOT NULL,operation_id TEXT NOT NULL UNIQUE,
          receipt TEXT NOT NULL, PRIMARY KEY(uid,id,action),
          FOREIGN KEY(uid,id,action) REFERENCES delivery_steps(uid,id,action),
          FOREIGN KEY(operation_id) REFERENCES delivery_steps(operation_id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::PUBLICATION_WRITER; 2],
    )?;
    tx.commit()
}

struct Step<'a> {
    action: &'a str,
    op: &'a str,
    attempt: i64,
    receipt: Option<Value>,
}

fn step(o: &Value) -> Result<Step<'_>> {
    let hosted = o["method"] == "github";
    let action = if hosted {
        field(o, "step")?
    } else {
        o["actions"][0]
            .as_str()
            .ok_or_else(|| Error::Conflict("invalid_delivery_step".into()))?
    };
    let op = field(
        o,
        if action == "open_pr" {
            "pr_operation_id"
        } else {
            "operation_id"
        },
    )?;
    let attempt = if hosted {
        &o["step_attempt"]
    } else {
        &o["attempt"]
    };
    let mut receipt = o.get("receipt").filter(|r| !r.is_null()).cloned();
    if action == "open_pr" {
        if let Some(item) = receipt.as_mut() {
            item["delivery_operation_id"] = o["operation_id"].clone();
            item["operation_id"] = json!(op);
            item["attempt"] = attempt.clone();
        }
    }
    Ok(Step {
        action,
        op,
        attempt: attempt
            .as_i64()
            .ok_or_else(|| Error::Conflict("invalid_delivery_step".into()))?,
        receipt,
    })
}

// A Git push atomically creates the new remote branch. Re-check both
// permissions on that one external action. The PR is a separate request.
pub(super) fn sync(db: &Connection, o: &Value) -> Result<()> {
    let Step {
        action,
        op,
        attempt,
        receipt,
    } = step(o)?;
    if db.execute(
        "INSERT INTO delivery_steps VALUES(?,?,?,?,?,?,?,?)
         ON CONFLICT(uid,id,action) DO UPDATE SET attempt=excluded.attempt,state=excluded.state,
           receipt=excluded.receipt,updated_ms=excluded.updated_ms
         WHERE operation_id=excluded.operation_id AND attempt<=excluded.attempt",
        params![
            field(o, "uid")?,
            field(o, "id")?,
            action,
            op,
            attempt,
            field(o, "state")?,
            receipt.as_ref().map(Value::to_string),
            o["updated_ms"].as_i64()
        ],
    )? != 1
    {
        return conflict("delivery_step_changed");
    }
    if o["method"] != "github" {
        return Ok(());
    }
    let uid = field(o, "uid")?;
    let id = field(o, "id")?;
    if action == "push" && o["pr_operation_id"].is_string() {
        let pending = if o["state"] == "CANCELLED" || o["cancel_requested"] == true {
            "CANCELLED"
        } else if o["revoked"].is_string() {
            "REVOKED"
        } else if o["state"] == "DRIFTED" {
            "DRIFTED"
        } else {
            "WAITING"
        };
        if db.execute(
            "INSERT INTO delivery_steps VALUES(?,?,'open_pr',?,0,?,NULL,?)
            ON CONFLICT(uid,id,action) DO UPDATE SET state=excluded.state,updated_ms=excluded.updated_ms
            WHERE operation_id=excluded.operation_id AND attempt=0",
            params![uid,id,field(o,"pr_operation_id")?,pending,o["updated_ms"].as_i64()],
        )?!=1 {return conflict("delivery_step_changed");}
    }
    if o["state"] == "SUCCEEDED" {
        db.execute(
            "INSERT INTO delivery_publications VALUES(?,?,?,?,?)",
            params![uid, id, action, op, receipt.as_ref().map(Value::to_string)],
        )?;
    }
    Ok(())
}

/// Match the last step, including the independent publication record for
/// hosted operations. A successful push alone cannot fulfill a PR order.
pub(super) fn confirmed(db: &Connection, o: &Value) -> Result<()> {
    let Step {
        action,
        op,
        attempt,
        receipt,
    } = step(o)?;
    let hosted = o["method"] == "github";
    if hosted
        && o["pr_operation_id"].is_string()
        && (action != "open_pr" || o["receipt"]["pull_request"]["operation_id"] != op)
    {
        return conflict("delivery_evidence_mismatch");
    }
    prior_push(db, o)?;
    let saved = db
        .query_row(
            "SELECT s.receipt FROM delivery_steps s
         LEFT JOIN delivery_publications p USING(uid,id,action,operation_id)
         WHERE s.uid=? AND s.id=? AND s.action=? AND s.operation_id=? AND s.attempt=?
           AND s.state='SUCCEEDED' AND s.receipt IS NOT NULL AND (?=0 OR p.receipt=s.receipt)",
            params![
                field(o, "uid")?,
                field(o, "id")?,
                action,
                op,
                attempt,
                hosted
            ],
            |r| stored_json(r.get(0)?),
        )
        .optional()?;
    if saved.is_none() || saved != receipt {
        return conflict("delivery_evidence_mismatch");
    }
    Ok(())
}

// A retry of the PR can never fall back to publishing a new branch.
pub(super) fn prior_push(db: &Connection, o: &Value) -> Result<()> {
    if o["method"] == "github" && o["step"] == "open_pr" {
        let prior = db
            .query_row(
                "SELECT p.receipt FROM delivery_publications p JOIN delivery_steps s USING(uid,id,action,operation_id)
            WHERE p.uid=? AND p.id=? AND p.action='push' AND p.operation_id=?
              AND s.state='SUCCEEDED' AND s.receipt=p.receipt",
                params![field(o, "uid")?, field(o, "id")?, field(o, "operation_id")?],
                |r| stored_json(r.get(0)?),
            )
            .optional()?;
        if prior.is_none_or(|receipt| receipt != o["pushed"] || !receipt.is_object()) {
            return conflict("delivery_push_unconfirmed");
        }
    }
    Ok(())
}

pub(super) fn steps(db: &Connection, uid: &str, id: &str) -> Result<Value> {
    load(db, uid, id)?;
    let mut s=db.prepare("SELECT action,operation_id,attempt,state,ifnull(receipt,'null'),updated_ms FROM delivery_steps WHERE uid=? AND id=? ORDER BY rowid")?;
    let items = s
        .query_map(params![uid, id], |row| {
            Ok(json!({
                "action":row.get::<_,String>(0)?,"operation_id":row.get::<_,String>(1)?,
                "attempt":row.get::<_,i64>(2)?,"state":row.get::<_,String>(3)?,
                "receipt":stored_json(row.get(4)?)?,"updated_ms":row.get::<_,i64>(5)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"items":items}))
}

/// A branch tip is proof of a base only when it represents the recorded
/// internal tree. The adapter checks the external bytes before mapping it.
pub(super) fn bind(db: &Connection, uid: &str, id: &str, base: &mut Value) -> Result<()> {
    let revision = integer(base.get("revision"), 1, i64::MAX, "invalid_revision")?;
    let v = promotion::get(db, uid, revision)?;
    if v["snapshot_id"] != base["snapshot_id"] {
        return conflict("delivery_baseline_mismatch");
    }
    snapshots::pin(db, uid, field(base, "snapshot_id")?, "delivery_base", id)?;
    base["root"] = v["root"].clone();
    Ok(())
}

pub(super) fn mapping(
    db: &Connection,
    o: &Value,
    source: &Value,
    plan: &Value,
    key: &str,
) -> Result<()> {
    let uid = field(o, "uid")?;
    let id = field(source, "snapshot_id")?;
    let root = field(source, "root")?;
    if snapshots::record(db, uid, id)?.root != root {
        return conflict("delivery_baseline_mismatch");
    }
    db.execute(
        "INSERT INTO snapshot_mappings(uid,id,kind,identity,path,version,root)
           VALUES(?,?,'git_delivery',?,?,?,?) ON CONFLICT DO NOTHING",
        params![
            uid,
            id,
            field(plan, "repository_id")?,
            field(&o["destination"], "repository")?,
            field(plan, key)?,
            root
        ],
    )?;
    Ok(())
}

pub(super) fn baselines(db: &Connection, uid: &str, after: i64) -> Result<Value> {
    let mut s = db.prepare(
        "SELECT rowid,id,identity,path,version,root FROM snapshot_mappings
        WHERE uid=? AND kind='git_delivery' AND rowid>? ORDER BY rowid LIMIT 32",
    )?;
    let rows = s
        .query_map(params![uid, after], |r| {
            Ok(json!({
               "seq":r.get::<_,i64>(0)?,"snapshot_id":r.get::<_,String>(1)?,
               "repository_id":r.get::<_,String>(2)?,"repository":r.get::<_,String>(3)?,
               "commit":r.get::<_,String>(4)?,"root":r.get::<_,String>(5)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"items":rows,"cursor":rows.last().map(|v|&v["seq"])}))
}
