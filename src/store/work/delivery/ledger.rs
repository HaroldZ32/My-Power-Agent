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

pub(super) fn sync(db: &Connection, o: &Value) -> Result<()> {
    let op = field(o, "operation_id")?;
    let action = o["actions"][0]
        .as_str()
        .ok_or_else(|| Error::Conflict("invalid_delivery_step".into()))?;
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
            o["attempt"].as_i64(),
            field(o, "state")?,
            o.get("receipt").map(Value::to_string),
            o["updated_ms"].as_i64()
        ],
    )? != 1
    {
        return conflict("delivery_step_changed");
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
