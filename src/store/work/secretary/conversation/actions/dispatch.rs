//! A device submits a structured effect. Execution belongs to the project,
//! after rechecking its own grant and the sealed originating device request.
use super::*;
use crate::store::{
    action::{After, Create, Receipt},
    dispatch::{Action, Item},
};
mod manager;
pub(in crate::store::work) use super::grants::blocked_orders;
pub(super) use manager::decide;
pub(in crate::store::work) use manager::{check_manager, manager_update};

pub(super) fn bind(
    db: &Connection,
    data: &mut Value,
    p: &ProjectRecord,
    b: &Board,
    uid: &str,
    device: Option<&Device>,
) -> Result<()> {
    let leader = b
        .leader
        .as_deref()
        .ok_or_else(|| Error::Conflict("leader_not_appointed".into()))?;
    let term = if b.enabled {
        json!(b.appointments.get(leader))
    } else {
        json!(p
            .members
            .iter()
            .find(|m| m.is_leader && m.agent_id == leader)
            .map(|m| m.hired_ms))
    };
    if term.is_null() || !b.seats.contains_key(leader) {
        return conflict("stale_appointment");
    }
    data["project_ref"] = json!(uid);
    data["device_grant"] =
        json!(device.map(|d| grants::device_grant(&d.id, d.expires, &d.permissions)));
    data["leader"] = json!(leader);
    data["leader_identity"] = json!(address::person(db, leader)?.address.identity);
    data["appointment"] = term;
    Ok(())
}

// Only an earlier operation from this device in this instance can be a
// prerequisite. Reject unknown and impossible references before registration.
pub(super) fn ready(
    db: &Connection,
    uid: &str,
    device: Option<&Device>,
    board: &Board,
    after: &[After],
) -> Result<bool> {
    let mut ready = true;
    for edge in after {
        let After::Operation {
            operation_id,
            receipt,
        } = edge
        else {
            return invalid("invalid_dispatch_dependency");
        };
        let (state, approved, goal) = db.query_row(
            "SELECT a.body->>'$.receipt.status',a.body->>'$.receipt.approved',d.order_id
             FROM dispatch_call_items m
             JOIN dispatch_sources s ON s.id=m.source_id AND s.sealed=1
             JOIN secretary_requests a ON a.op=m.api_ref AND a.input=s.original
             JOIN dispatch_items i ON i.source=m.source_id AND i.slot=m.item-1 AND i.evidence=m.operation_id
             LEFT JOIN order_dispatch d ON d.uid=i.uid AND d.source=i.source AND d.slot=i.slot
             WHERE m.operation_id=?1 AND m.api_ref=?1 AND m.protocol=2 AND m.op_kind='root'
               AND i.uid=?2 AND s.issuer='0' AND s.device=?3 AND s.session=?2 AND s.audience=?2",
            params![operation_id,uid,device.map_or("local-admin", |d|d.id.as_str())],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,Option<bool>>(1)?,r.get::<_,Option<String>>(2)?))
        ).optional()?.ok_or_else(||Error::Conflict("invalid_dispatch_dependency".into()))?;
        if matches!(state.as_str(), "denied" | "declined" | "cancelled") {
            return conflict("invalid_dispatch_dependency");
        }
        if *receipt == Receipt::Approved {
            if approved != Some(true) {
                if state != "needs_review" {
                    return conflict("invalid_dispatch_dependency");
                }
                ready = false;
            }
            continue;
        }
        let Some(goal) = goal else {
            ready = false;
            continue;
        };
        let order = &board.orders[board.index(&goal)?];
        if order.parent.is_some() || order.state == "CANCELLED" {
            return conflict("invalid_dispatch_dependency");
        }
        ready &= order.state == "ACCEPTED"
            || *receipt == Receipt::Submitted && order.state == "SUBMITTED";
    }
    Ok(ready)
}

fn blocker(
    db: &Connection,
    saved: &Value,
    spec: &Create,
    board: &Board,
    device: Option<&Device>,
) -> Result<Option<&'static str>> {
    let manager = saved["manager"].is_string();
    if manager && Service::load(db)?.policy.manager.is_none() {
        return Ok(Some("manager_authorization_required"));
    }
    if (manager || spec.dispatch == Dispatch::Execute)
        && !admission::project_execution(db, field(saved, "project")?, board)?
    {
        return Ok(Some("project_execution_authorization_required"));
    }
    if !ready(db, field(saved, "project_ref")?, device, board, &spec.after)? {
        return Ok(Some("dependency_receipt_required"));
    }
    Ok(None)
}

pub(super) fn start(
    tx: &Transaction<'_>,
    source: &str,
    op: &str,
    saved: &Value,
    spec: &Create,
    board: &Board,
    device: Option<&Device>,
) -> Result<ControlOutcome> {
    if let Some(reason) = blocker(tx, saved, spec, board, device)? {
        return Ok(ControlOutcome::plain(
            json!({"status":"waiting","blocked":reason,"claimed":false}),
        ));
    }
    if saved["manager"].is_string() {
        let item = Item {
            uid: field(saved, "project_ref")?,
            source,
            slot: (spec.item - 1) as u64,
        };
        if item
            .reserve(tx, Action::Manager, op, &mint_random_hex(16)?)?
            .is_some()
        {
            return conflict("manager_already_reserved");
        }
        let mut out = ControlOutcome::plain(
            json!({"state":"dispatched_to_manager","status":"dispatched_to_manager","claimed":false}),
        );
        out.events.push(StoreEvent {
            project_name: String::new(),
            kind: "personal_manager_queue".into(),
            agent_id: None,
            payload: Value::Null,
        });
        return Ok(out);
    }
    issuance::create(tx, op, saved)
}

struct Verified {
    source: String,
    board: Board,
    device: Option<Device>,
    spec: Box<Create>,
    limits: Value,
}

// Recover the authenticated client from the sealed source, never from a tool
// argument. Project execution and a previously missing manager model can
// become available later. Never retarget an existing manager or grant.
fn verify(db: &Connection, operation: &str) -> Result<Verified> {
    let (source,mut req,limits,receipt) = db.query_row(
        "SELECT s.id,a.input,i.constraints_json,a.body->'receipt' FROM dispatch_call_items m
         JOIN dispatch_sources s ON s.id=m.source_id AND s.sealed=1 AND s.issuer='0'
         JOIN secretary_requests a ON a.op=m.api_ref AND a.input=s.original
         JOIN dispatch_items i ON i.source=s.id AND i.slot=m.item-1 AND i.evidence=m.operation_id
         WHERE m.operation_id=?1 AND m.api_ref=?1 AND m.protocol=2 AND m.op_kind='root'
           AND s.device=coalesce(a.input->>'_device','local-admin') AND s.request=a.input->>'request_id'
           AND s.session=i.uid AND s.audience=i.uid AND i.uid=a.input->>'expected_instance'
           AND a.body->>'source_id'=s.id AND a.body->>'operation_id'=?1
           AND a.input->>'action'='work.submit' AND a.body->>'$.receipt.operation_id'=?1",
        [operation], |r|Ok((r.get::<_,String>(0)?,stored_json(r.get(1)?)?,stored_json(r.get(2)?)?,stored_json(r.get(3)?)?))
    ).optional()?.ok_or_else(||Error::Conflict("unbound_dispatch_item".into()))?;
    let device = if let Some(id) = req["_device"].as_str() {
        let d = db.query_row(
            "SELECT id,uid,permissions,expires_ms FROM conversation_devices WHERE id=? AND uid=? AND expires_ms>?",
            params![id,field(&req,"expected_instance")?,now_ms()],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?))
        ).optional()?.ok_or_else(||Error::Conflict("device_not_authorized".into()))?;
        let device = Device {
            id: d.0,
            instance: d.1,
            permissions: decode(d.2)?,
            expires: d.3,
        };
        device.require("read")?;
        req.as_object_mut().unwrap().remove("_device");
        Some(device)
    } else {
        None
    };
    validate_fields(&req)?;
    let (p, op) = authorize(db, &req, device.as_ref(), Some(&req))?;
    if op.requires_confirmation()
        && (req["approve"] != true
            || receipt["approved"] != true
            || req["review_id"] != receipt["review_id"]
            || req["operation_id"] != operation
            || req["revision"] != receipt["revision"])
    {
        return conflict("stale_review");
    }
    let board = Board::load(db, &p)?;
    let mut live = constraints(db, &req, &op, &p, &board, device.as_ref())?;
    live["execution_authorized"] = limits["execution_authorized"].clone();
    if limits["manager"].is_string() {
        let service = Service::load(db)?;
        if !limits["manager_version"]
            .as_i64()
            .is_some_and(|v| v >= service.manager_since())
        {
            return conflict("manager_service_changed");
        }
        if limits["manager_configured"] == false && live["manager_configured"] == true {
            live["manager_configured"] = json!(false);
        }
    }
    if live != limits {
        return conflict("dispatch_item_changed");
    }
    let Operation::Create(spec) = op else {
        return conflict("unbound_dispatch_item");
    };
    Ok(Verified {
        source,
        board,
        device,
        spec,
        limits,
    })
}

fn merge(receipt: &mut Value, update: &Value) {
    for key in ["state", "blocked", "reason"] {
        receipt.as_object_mut().unwrap().remove(key);
    }
    receipt
        .as_object_mut()
        .unwrap()
        .extend(update.as_object().unwrap().clone());
    if !update["status"].is_string() {
        receipt["status"] = json!("done");
    }
    if update["goal"].is_string() {
        receipt["order_id"] = update["goal"].clone();
    }
}

fn save(db: &Connection, op: &str, receipt: &Value) -> Result<()> {
    if db.execute(
        "UPDATE secretary_requests SET body=json_set(body,'$.receipt',json(?))
        WHERE op=? AND body->>'dispatch_protocol'=2 AND body->>'status'='work_receipt'",
        params![receipt.to_string(), op],
    )? != 1
    {
        return conflict("unbound_dispatch_item");
    }
    Ok(())
}

// Triggered by a committed project start, receipt transition, or recovery.
// Keep failing siblings isolated from the work that unblocked them.
pub(in crate::store::work) fn advance(
    tx: &Transaction<'_>,
    out: &mut ControlOutcome,
) -> Result<()> {
    let waiting = tx
        .prepare(
            "SELECT a.op,a.body->'receipt' FROM secretary_requests a
         JOIN dispatch_call_items m ON m.api_ref=a.op AND m.operation_id=a.op AND m.op_kind='root'
         WHERE a.body->>'dispatch_protocol'=2 AND a.body->>'$.receipt.status'='waiting'
           AND NOT EXISTS(SELECT 1 FROM projects p WHERE p.name=a.body->>'project' AND p.status='paused')
           AND NOT EXISTS(SELECT 1 FROM dispatch_actions x WHERE x.operation=a.op)
         ORDER BY a.rowid",
        )?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, stored_json(row.get(1)?)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (op, mut receipt) in waiting {
        tx.execute_batch("SAVEPOINT api_waiting")?;
        let next = verify(tx, &op).and_then(|v| {
            start(
                tx,
                &v.source,
                &op,
                &v.limits,
                &v.spec,
                &v.board,
                v.device.as_ref(),
            )
        });
        if next.is_err() {
            tx.execute_batch("ROLLBACK TO api_waiting")?;
        }
        tx.execute_batch("RELEASE api_waiting")?;
        let update = match next {
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(e) => json!({"status":"denied","reason":e.code(),"claimed":false}),
            Ok(result) => {
                out.events.extend(result.events);
                result.value
            }
        };
        if update["status"] == "waiting" && update["blocked"] == receipt["blocked"] {
            continue;
        }
        merge(&mut receipt, &update);
        save(tx, &op, &receipt)?;
    }
    Ok(())
}
