//! An issue can name a completed delivery. Only the provider's ledger
//! retains the destination, operation IDs and the authorization.
use super::*;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "issue_deliveries")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE issue_deliveries(
           issue TEXT NOT NULL REFERENCES project_issues(id),round INTEGER NOT NULL,
           uid TEXT NOT NULL,delivery_id TEXT NOT NULL,operation_id TEXT NOT NULL,
           delivery_run TEXT NOT NULL,PRIMARY KEY(issue,round),
           FOREIGN KEY(uid,delivery_id) REFERENCES delivery_orders(uid,id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::HANDOFF_WRITER; 2],
    )?;
    tx.commit()
}

fn release(db: &Connection, o: &Value, repair: &str, run: &str, tests: &str) -> Result<Value> {
    let mut value = confirmed_version(db, o, Some((repair, run)))?;
    value["tests"] = json!(tests);
    Ok(value)
}

// A local support declaration needs the original approved, published
// bytes, but cannot substitute for an issue-specific repair or retest.
pub(in crate::store::work) fn supported(db: &Connection, uid: &str, id: &str) -> Result<Value> {
    let o = load(db, uid, id)?;
    confirmed_version(db, &o, None)
}

fn confirmed_version(db: &Connection, o: &Value, repair: Option<(&str, &str)>) -> Result<Value> {
    if o["state"] != "SUCCEEDED" {
        return conflict("delivery_not_confirmed");
    }
    let source = &o["source"];
    let approval = promotion::approved(db, field(o, "uid")?, source)?;
    if repair.is_some_and(|(order, run)| {
        approval["order_id"] != order || approval["delivery_run"] != run
    }) || repair.is_none() && approval["local_only"] == true
        || approval["revision"] != source["approved_revision"]
        || approval["root"] != source["root"]
        || approval["verification"]["run"] != source["verification_run"]
        || source["order_id"] != approval["order_id"]
    {
        return conflict("wrong_repair_version");
    }
    steps::approval(o)?;
    ledger::confirmed(db, o)?;
    let r = &o["receipt"];
    if [
        "uid",
        "id",
        "method",
        "destination",
        "operation_id",
        "attempt",
    ]
    .iter()
    .any(|k| r[*k] != o[*k])
        || ["revision", "snapshot_id", "root"]
            .iter()
            .any(|k| r[*k] != source[*k])
        || r["digest"] != o["authorization"]["plan"]["digest"]
        || o["method"] != "archive" && r["digest"] != r["root"]
    {
        return conflict("delivery_evidence_mismatch");
    }
    Ok(
        json!({"version":format!("v{}",r["revision"]),"revision":r["revision"],
        "method":r["method"],"snapshot_id":r["snapshot_id"],"digest":field(r,"digest")?}),
    )
}

pub(in crate::store::work) fn bind(
    db: &Connection,
    v: &Value,
    repair: &Order,
    r: &Value,
    actors: &mut BTreeSet<String>,
) -> Result<Value> {
    let uid = field(v, "to")?;
    let id = field(r, "delivery_id")?;
    let o = load(db, uid, id)?;
    let run = repair
        .delivery_run
        .as_deref()
        .ok_or_else(|| Error::Conflict("wrong_repair_version".into()))?;
    let offered = release(db, &o, &repair.id, run, field(r, "tests")?)?;
    if r.get("release").is_some_and(|v| *v != offered["version"])
        || ["digest", "snapshot_id", "revision", "method"]
            .iter()
            .any(|k| r.get(*k).is_some_and(|v| *v != offered[*k]))
    {
        return conflict("wrong_release");
    }
    db.execute(
        "INSERT INTO issue_deliveries VALUES(?,?,?,?,?,?)",
        params![
            field(v, "id")?,
            v["round"].as_i64(),
            uid,
            id,
            field(&o, "operation_id")?,
            run
        ],
    )?;
    actors.insert(field(&o, "leader")?.to_string());
    actors.insert(field(&o, "executor")?.to_string());
    Ok(offered)
}

// Check the same issue round and the original approval, even after a
// restore or a subsequent promotion. No current HEAD or external I/O.
pub(in crate::store::work) fn check(db: &Connection, v: &Value) -> Result<()> {
    let uid = field(v, "to")?;
    let link = db
        .query_row(
            "SELECT delivery_id,operation_id,delivery_run FROM issue_deliveries
        WHERE issue=? AND round=? AND uid=?",
            params![field(v, "id")?, v["round"].as_i64(), uid],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((id, op, run)) = link else {
        if v["release"].get("method").is_some() {
            return conflict("delivery_evidence_mismatch");
        }
        return Ok(());
    };
    let o = load(db, uid, &id)?;
    if o["operation_id"] != op
        || release(
            db,
            &o,
            field(v, "repair")?,
            &run,
            field(&v["release"], "tests")?,
        )? != v["release"]
    {
        return conflict("delivery_evidence_mismatch");
    }
    Ok(())
}
