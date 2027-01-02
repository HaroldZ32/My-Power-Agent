//! Delivery is independent of the approved development order. User decisions,
//! claims and external issue fences are serialized by the mailbox actor.
use super::*;
use crate::delivery::{Event, Report};
pub(super) mod cards;
pub(super) mod drift;
pub(super) mod handoff;
mod ledger;
pub(super) mod plan;
mod steps;
pub(super) use steps::{execute, local_receipts, next, recover, remaining_actions};

pub(in crate::store) fn initialize_deliveries(db: &mut Connection) -> rusqlite::Result<()> {
    initialize_orders(db)?;
    ledger::initialize(db)?;
    drift::initialize(db)?;
    ledger::initialize_publications(db)?;
    handoff::initialize(db)?;
    cards::initialize(db)
}

fn initialize_orders(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "delivery_orders")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE delivery_orders(
           uid TEXT NOT NULL,id TEXT PRIMARY KEY,state TEXT NOT NULL,method TEXT NOT NULL,
           body TEXT NOT NULL,created_ms INTEGER NOT NULL,UNIQUE(uid,id));
         CREATE INDEX delivery_queue ON delivery_orders(state,created_ms);
         CREATE INDEX delivery_by_project ON delivery_orders(uid,created_ms);
         CREATE TABLE delivery_events(
           seq INTEGER PRIMARY KEY AUTOINCREMENT,uid TEXT NOT NULL,id TEXT NOT NULL,
           operation_id TEXT NOT NULL, actor TEXT NOT NULL,event TEXT NOT NULL,
           record TEXT NOT NULL,created_ms INTEGER NOT NULL,
           FOREIGN KEY(uid,id) REFERENCES delivery_orders(uid,id));
         CREATE INDEX delivery_history ON delivery_events(uid,id,seq);
         CREATE TABLE delivery_adapters(uid TEXT NOT NULL,method TEXT NOT NULL,
           enabled INTEGER NOT NULL,PRIMARY KEY(uid,method));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::DELIVERY_WRITER; 2],
    )?;
    tx.commit()
}

pub(in crate::store) fn prepare_delivery_deletion(
    db: &Connection,
    p: &ProjectRecord,
) -> Result<()> {
    let unresolved: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_orders d JOIN project_instances i USING(uid)
        WHERE i.project=? AND d.state IN ('PREPARING','ISSUED','UNCERTAIN'))",
        [&p.name],
        |r| r.get(0),
    )?;
    if unresolved {
        return conflict("unsettled_delivery");
    }
    invalidate(db, p, None)
}

fn load(db: &Connection, uid: &str, id: &str) -> Result<Value> {
    db.query_row(
        "SELECT body FROM delivery_orders WHERE uid=? AND id=?
         AND state=json_extract(body,'$.state') AND method=json_extract(body,'$.method')
         AND uid=json_extract(body,'$.uid') AND id=json_extract(body,'$.id')",
        params![uid, id],
        |r| stored_json(r.get(0)?),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound("delivery_not_found".into()))
}

fn save(db: &Connection, order: &mut Value, actor: &str, event: &str) -> Result<()> {
    let serial = order["serial"].as_i64().unwrap_or_default();
    order["serial"] = json!(serial + 1);
    order["updated_ms"] = json!(now_ms());
    let uid = field(order, "uid")?;
    let id = field(order, "id")?;
    let body = order.to_string();
    if serial == 0 {
        db.execute(
            "INSERT INTO delivery_orders VALUES(?,?,?,?,?,?)",
            params![
                uid,
                id,
                field(order, "state")?,
                field(order, "method")?,
                body,
                order["created_ms"].as_i64()
            ],
        )?;
    } else if db.execute(
        "UPDATE delivery_orders SET body=?,state=? WHERE uid=? AND id=?
            AND json_extract(body,'$.serial')=?",
        params![body, field(order, "state")?, uid, id, serial],
    )? != 1
    {
        return conflict("stale_delivery");
    }
    db.execute("INSERT INTO delivery_events(uid,id,operation_id,actor,event,record,created_ms) VALUES(?,?,?,?,?,?,?)",
        params![uid,id,field(order,"operation_id")?,actor,event,body,now_ms()])?;
    ledger::sync(db, order)?;
    cards::publish(db, order, event)?;
    Ok(())
}

// Device project boards may be replayed from older messages. Delivery
// identifiers and states belong only in separately authorized cards.
pub(super) fn hide_from_board(board: &mut serde_json::Map<String, Value>) {
    board.remove("deliveries");
    if let Some(orders) = board.get_mut("orders").and_then(Value::as_array_mut) {
        for order in orders.iter_mut().filter_map(Value::as_object_mut) {
            order.remove("delivery_plan");
        }
    }
}

pub(super) fn brief(db: &Connection, uid: &str) -> Result<Value> {
    let mut s = db.prepare(
        "SELECT id,state,method,json_extract(body,'$.source.revision'),
        json_extract(body,'$.serial'),json_extract(body,'$.source.order_id')
        FROM delivery_orders WHERE uid=? ORDER BY rowid DESC LIMIT 32",
    )?;
    let rows = s
        .query_map([uid], |r| {
            Ok(
                json!({"id":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?,
        "method":r.get::<_,String>(2)?,"revision":r.get::<_,i64>(3)?,"serial":r.get::<_,i64>(4)?,
        "order_id":r.get::<_,Option<String>>(5)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

pub(super) fn read(db: &Connection, uid: &str, r: &Value) -> Result<Value> {
    if r.get("expected_instance").is_some() && r["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    let after = r["after"].as_i64().unwrap_or(0);
    match field(r, "action")? {
        "delivery.steps" => ledger::steps(db, uid, field(r, "id")?),
        "delivery.baselines" => ledger::baselines(db, uid, after),
        "delivery.list" => {
            let mut s=db.prepare("SELECT rowid,body FROM delivery_orders WHERE uid=? AND rowid>? ORDER BY rowid LIMIT 32")?;
            let rows = s
                .query_map(params![uid, after], |row| {
                    Ok((row.get::<_, i64>(0)?, stored_json(row.get(1)?)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(
                json!({"items":rows.iter().map(|v|&v.1).collect::<Vec<_>>(),"cursor":rows.last().map(|v|v.0)}),
            )
        }
        "delivery.get" => load(db, uid, field(r, "id")?),
        "delivery.history" => {
            let mut s=db.prepare("SELECT seq,event,actor,record,created_ms FROM delivery_events WHERE uid=? AND id=? AND seq>? ORDER BY seq LIMIT 32")?;
            let rows=s.query_map(params![uid,field(r,"id")?,after],|row|Ok(json!({
                "seq":row.get::<_,i64>(0)?,"event":row.get::<_,String>(1)?,"actor":row.get::<_,String>(2)?,
                "record":stored_json(row.get(3)?)?,"created_ms":row.get::<_,i64>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({"events":rows,"cursor":rows.last().map(|x|&x["seq"])}))
        }
        _ => invalid("invalid_delivery_request"),
    }
}

fn enabled(db: &Connection, uid: &str, method: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT coalesce((SELECT enabled FROM delivery_adapters WHERE uid=? AND method=?),1)",
        params![uid, method],
        |r| r.get(0),
    )?)
}

fn active(b: &Board, o: &Value) -> bool {
    o["leader"]
        .as_str()
        .is_some_and(|l| b.leader(l) && b.seats.contains_key(l))
        && o["executor"]
            .as_str()
            .is_some_and(|e| b.seats.contains_key(e))
}

fn current(db: &Connection, p: &ProjectRecord, b: &Board, o: &Value) -> Result<()> {
    if p.status != "active" || p.snapshot_id.is_none() || !b.enabled || !active(b, o) {
        return conflict("inactive_delivery_owner");
    }
    let uid = field(o, "uid")?;
    if !enabled(db, uid, field(o, "method")?)? {
        return conflict("delivery_adapter_disabled");
    }
    ledger::prior_push(db, o)?;
    let a = promotion::approved(db, uid, &o["source"])?;
    execution_scope::check_version(db, uid, &a)?;
    if a["root"] != o["source"]["root"]
        || a["order_id"] != o["source"]["order_id"]
        || a["verification"]["run"] != o["source"]["verification_run"]
    {
        return conflict("delivery_approval_changed");
    }
    Ok(())
}

fn create(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
    r: &Value,
    prior: Option<&Value>,
) -> Result<Value> {
    let uid = knowledge::uid(db, &p.name)?;
    let approved = promotion::approved(db, &uid, r)?;
    execution_scope::check_version(db, &uid, &approved)?;
    let leader = b
        .leader
        .as_deref()
        .ok_or_else(|| Error::Conflict("missing_leader".into()))?;
    let executor = if r.get("executor").is_some() {
        field(r, "executor")?
    } else if let Some(previous) = prior {
        // A change of destination or source does not reassign the executor.
        // Recheck the seat below and never carry authorization to a new order.
        field(previous, "executor")?
    } else {
        leader
    };
    if !b.seats.contains_key(executor) {
        return invalid("invalid_member");
    }
    let method = field(r, "method")?;
    let (destination, actions, mut baseline) = crate::delivery::spec(r).map_err(Error::Request)?;
    if r.get("actions").is_some() && r["actions"] != actions {
        return invalid("invalid_delivery_actions");
    }
    if r.get("baseline").is_some() && r["baseline"] != baseline {
        return invalid("invalid_delivery_baseline");
    }
    let source = json!({"revision":r["revision"],"snapshot_id":approved["snapshot_id"],"root":approved["root"],
        "approved_revision":approved["revision"],"order_id":approved["order_id"],"integration_id":approved["integration_id"],
        "acceptance":approved["acceptance"],"verification_run":approved["verification"]["run"]});
    let id = format!("D-{}", mint_random_hex(16)?);
    if matches!(method, "git" | "github") {
        if let Some(old) = prior.filter(|prev| {
            prev["observed_commit"].is_string()
                && prev["destination"]["repository"] == destination["repository"]
                && prev["destination"]["base_ref"] == destination["base_ref"]
        }) {
            if baseline["delivery_id"] != old["id"]
                || baseline["snapshot_id"] != old["external"]["snapshot_id"]
            {
                return conflict("external_integration_required");
            }
        }
        if baseline.get("delivery_id").is_some() {
            drift::bind(db, &uid, &id, &mut baseline, &destination, &approved)?;
        } else {
            ledger::bind(db, &uid, &id, &mut baseline)?;
        }
    }
    let mut order = json!({"id":id,"uid":uid,"project":p.name,"requested_by":actor,
        "original_leader":leader,"leader":leader,"executor":executor,"source":source,
        "operation_id":mint_random_hex(16)?,"attempt":0,"method":method,"destination":destination,
        "actions":actions,"baseline":baseline,"acceptance":field(r,"acceptance")?,
        "created_ms":now_ms(),"state":"WAITING_APPROVAL","edition":1});
    if method == "github" {
        order["step"] = json!("push");
        order["step_attempt"] = json!(0);
        if order["destination"]["pull_request"].is_object() {
            order["pr_operation_id"] = json!(mint_random_hex(16)?);
        }
    }
    if let Some(prev) = prior {
        order["previous"] = prev["id"].clone();
        order["edition"] = json!(prev["edition"].as_i64().unwrap_or(1) + 1);
    }
    snapshots::pin(db, &uid, field(&approved, "snapshot_id")?, "delivery", &id)?;
    save(db, &mut order, actor, "created")?;
    Ok(order)
}

fn changed_order(db: &Connection, uid: &str, r: &Value) -> Result<Value> {
    let o = load(db, uid, field(r, "id")?)?;
    if o["serial"] != r["serial"]
        || r.get("operation_id")
            .is_some_and(|id| *id != o["operation_id"])
    {
        return conflict("stale_delivery");
    }
    Ok(o)
}

fn revoke(db: &Connection, o: &mut Value, actor: &str, reason: &str, cancel: bool) -> Result<()> {
    match field(o, "state")? {
        "SUCCEEDED" | "CANCELLED" => return conflict("closed_delivery"),
        "ISSUED" | "UNCERTAIN" => {
            if cancel {
                o["cancel_requested"] = json!(true);
            }
        }
        _ => o["state"] = json!(if cancel { "CANCELLED" } else { "REVOKED" }),
    }
    o["revoked"] = json!(reason);
    save(db, o, actor, reason)
}

fn pending(db: &Connection, uid: &str) -> Result<Vec<Value>> {
    let mut s=db.prepare("SELECT body FROM delivery_orders WHERE uid=? AND state NOT IN ('SUCCEEDED','CANCELLED','REVOKED')")?;
    let rows = s
        .query_map([uid], |row| stored_json(row.get(0)?))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// Losing a seat invalidates a grant even if that Agent later rejoins.
pub(super) fn invalidate(db: &Connection, p: &ProjectRecord, b: Option<&Board>) -> Result<()> {
    if p.snapshot_id.is_none() {
        return Ok(());
    }
    for mut o in pending(db, &knowledge::uid(db, &p.name)?)? {
        if b.is_none_or(|board| !active(board, &o)) {
            revoke(db, &mut o, "system", "assignment_ended", b.is_none())?;
        }
    }
    Ok(())
}

pub(super) fn edit(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
    r: &Value,
) -> Result<Value> {
    let op = field(r, "action")?;
    crate::delivery::validate_fields(r).map_err(Error::Request)?;
    if !b.enabled || p.snapshot_id.is_none() {
        return invalid("requires_snapshot_project");
    }
    if actor != "0" && !(op == "delivery.create" && b.leader(actor)) {
        return invalid("requires_user");
    }
    if p.status != "active"
        && !matches!(
            op,
            "delivery.revoke" | "delivery.cancel" | "delivery.adapter"
        )
    {
        return conflict("project_not_active");
    }
    if op == "delivery.create" {
        return create(db, p, b, actor, r, None);
    }
    let uid = knowledge::uid(db, &p.name)?;
    if op == "delivery.adapter" {
        let method = field(r, "method")?;
        if !crate::delivery::supported(method) {
            return invalid("unsupported_delivery_method");
        }
        let on = r["enabled"]
            .as_bool()
            .ok_or_else(|| Error::Request("invalid_flag".into()))?;
        db.execute("INSERT INTO delivery_adapters VALUES(?,?,?) ON CONFLICT(uid,method) DO UPDATE SET enabled=excluded.enabled",
            params![uid,method,on])?;
        if !on {
            for mut o in pending(db, &uid)? {
                if o["method"] == method {
                    revoke(db, &mut o, actor, "adapter_disabled", false)?;
                }
            }
        }
        return Ok(json!({"method":method,"enabled":on}));
    }
    let mut o = changed_order(db, &uid, r)?;
    match op {
        "delivery.revoke" | "delivery.cancel" => {
            revoke(db, &mut o, actor, op, op == "delivery.cancel")?
        }
        "delivery.retry" if o["state"] == "FAILED" => {
            current(db, p, b, &o)?;
            steps::grant(db, &o)?;
            o["state"] = json!("QUEUED");
            save(db, &mut o, actor, "retry")?;
        }
        "delivery.reassign"
            if matches!(
                o["state"].as_str(),
                Some("REVOKED" | "QUEUED" | "WAITING_APPROVAL" | "FAILED")
            ) =>
        {
            let id = field(r, "executor")?;
            if !b.seats.contains_key(id) || b.leader.is_none() {
                return invalid("invalid_member");
            }
            o["leader"] = json!(b.leader);
            o["executor"] = json!(id);
            o["authorization"] = Value::Null;
            o["state"] = json!("WAITING_APPROVAL");
            save(db, &mut o, actor, "reassigned")?;
        }
        "delivery.revise"
            if !matches!(
                o["state"].as_str(),
                Some("PREPARING" | "ISSUED" | "UNCERTAIN")
            ) =>
        {
            if !matches!(o["state"].as_str(), Some("CANCELLED" | "SUCCEEDED")) {
                revoke(db, &mut o, actor, "superseded", true)?;
            }
            return create(db, p, b, actor, r, Some(&o));
        }
        _ => return conflict("invalid_delivery_transition"),
    }
    Ok(o)
}

// Handover keeps receipts and unresolved drift. No unissued operation may
// retain a live approval, even if it was approved by the local operator.
impl Store {
    pub(crate) fn fence_deliveries(db: &Connection) -> Result<usize> {
        let mut st = db.prepare("SELECT uid FROM project_instances ORDER BY uid")?;
        let uids = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut count = 0;
        for uid in uids {
            for method in ["directory", "archive", "git", "github"] {
                db.execute(
                    "INSERT INTO delivery_adapters VALUES(?,?,0) ON CONFLICT(uid,method)
                    DO UPDATE SET enabled=0",
                    params![uid, method],
                )?;
            }
            for mut order in pending(db, &uid)? {
                if matches!(
                    field(&order, "state")?,
                    "ISSUED" | "PREPARING" | "UNCERTAIN"
                ) {
                    return conflict("handover_reconcile");
                }
                if order["state"] == "DRIFTED" || order["state"] == "WAITING_APPROVAL" {
                    order["revoked"] = json!("instance_changed");
                    save(db, &mut order, "system", "instance_changed")?;
                } else {
                    revoke(db, &mut order, "system", "instance_changed", false)?;
                }
                count += 1;
            }
        }
        db.execute(
            "UPDATE delivery_reviews SET expires_ms=0 WHERE response IS NULL",
            [],
        )?;
        Ok(count)
    }
}

// Use the ordinary preview digest and grant ledger for a human-approved
// chat delivery. A new local export has no order ID before approval. Bind
// its exact plan to the just-created ID in the same transaction.
pub(super) fn authorize_review(
    db: &Connection,
    order: &Value,
    review: &Value,
    key: &str,
) -> Result<ControlOutcome> {
    let project = field(order, "project")?;
    let uid = field(order, "uid")?;
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut r = json!({"action":"delivery.preview","id":order["id"],"serial":order["serial"],
        "expected_instance":uid,"operation_id":order["operation_id"]});
    let plan = &review["plan"];
    if !plan.is_object() {
        return invalid("missing_delivery_preview");
    }
    let checked = steps::inspect(db, &p, uid, &r, Some(plan), None)?.value;
    if review["actions"] != checked["actions"]
        || (review.get("digest").is_some() && review != &checked)
        || (review.get("digest").is_none()
            && !matches!(order["method"].as_str(), Some("directory" | "archive")))
    {
        return conflict("delivery_preview_changed");
    }
    r["action"] = json!("delivery.authorize");
    r["request_id"] = json!(key);
    r["expires_ms"] = json!(now_ms() + 15 * 60_000);
    for k in ["version", "actions", "digest"] {
        r[k] = checked[k].clone();
    }
    steps::inspect(db, &p, uid, &r, Some(plan), None)
}
