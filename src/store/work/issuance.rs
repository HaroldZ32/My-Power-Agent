//! Root creation is a local effect. Both transports must validate their
//! grants first and pass the exact constraints stored for this operation.
use super::*;
use crate::store::dispatch::{Action, Item};
use action::{Create, Dispatch, MeetingWhen, WorkKind, WriteLimits};
use rusqlite::Transaction;

pub(super) fn create(
    tx: &Transaction<'_>,
    operation: &str,
    expected: &Value,
) -> Result<ControlOutcome> {
    let (uid, source, slot, saved) = tx
        .query_row(
            "SELECT i.uid,i.source,i.slot,i.constraints_json FROM dispatch_items i
         JOIN dispatch_call_items m ON m.source_id=i.source AND m.item=i.slot+1
          AND m.operation_id=i.evidence AND m.op_kind='root' AND m.protocol=2
         JOIN dispatch_sources s ON s.id=i.source AND s.sealed=1
         WHERE m.operation_id=?",
            [operation],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    stored_json(r.get(3)?)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("unbound_dispatch_item".into()))?;
    if saved != *expected || saved["dispatch_protocol"] != 2 {
        return conflict("dispatch_item_changed");
    }
    let item = Item {
        uid: &uid,
        source: &source,
        slot: slot as u64,
    };
    if let Some(record) = item.lookup(tx, Action::Root)? {
        return record
            .receipt
            .map(ControlOutcome::plain)
            .ok_or_else(|| Error::Conflict("root_receipt_missing".into()));
    }
    let project = field(&saved, "project")?;
    let spec: Create = decode(saved["create"].to_string())?;
    if spec.project_ref.as_deref() != Some(&uid)
        || spec.item - 1 != slot
        || knowledge::uid(tx, project)? != uid
    {
        return conflict("stale_project_instance");
    }
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let board = Board::load(tx, &p)?;
    if p.status != "active" || migration_pending(tx, project)? {
        return conflict("inactive_project");
    }
    if saved["manager"].is_string() {
        let office = director::appointment(tx)?;
        if office["agent"] != saved["manager"]
            || office["epoch"] != saved["manager_epoch"]
            || !director::authority::permits_dispatch(&office["policy"], project, &uid, now_ms())
            || !item
                .lookup(tx, Action::Manager)?
                .is_some_and(|r| r.operation == operation && r.state == "completed")
        {
            return conflict("unconfirmed_manager_dispatch");
        }
    }
    let inbound: Vec<String> = decode(saved["inbound"].to_string())?;
    let current = board
        .dispatch
        .allowed
        .clone()
        .unwrap_or_else(|| vec![".".into()]);
    let limits = spec.effective_scope(WriteLimits {
        inbound: &inbound,
        current: &current,
        parent: None,
        plan: None,
    })?;
    let mode = match spec.dispatch {
        Dispatch::Execute => "execute",
        Dispatch::Register => "draft",
        Dispatch::Hold => "hold",
    };
    let planning = spec.scope.is_none()
        || spec.acceptance.is_none()
        || spec.verification.is_none()
        || (spec.work_kind == WorkKind::Change
            && (spec.write_scope.allow.is_empty() || !limits.exclude.is_empty()));
    let mut input = json!({"action":"create","request_id":format!("dispatch-{operation}"),
        "expected_instance":uid,"version":board.version,"outcome":spec.outcome,"dispatch_intent":mode,
        "planning":planning,"work_kind":spec.work_kind,"write_paths":limits.allow,
        "require_independent":spec.require_independent,"meeting_first":spec.meeting_when==MeetingWhen::BeforeWork,
        "meeting_decision":spec.reserve_decision});
    if let Some(scope) = spec.scope {
        input["scope"] = json!(scope);
    }
    let mut criteria = spec.acceptance.into_iter().collect::<Vec<_>>();
    criteria.extend(spec.verification);
    if !criteria.is_empty() {
        input["acceptance"] = json!(criteria.join("\n"));
    }
    if item
        .reserve(tx, Action::Root, operation, operation)?
        .is_some()
    {
        return conflict("root_already_created");
    }
    let mut out = Store::work_tx(tx, project, "0", &input, None)?;
    let board = Board::load(tx, &p)?;
    let order = &board.orders[board.index(field(&out.value, "id")?)?];
    out.value = json!({"operation_id":operation,"item":spec.item,"project":project,"project_ref":uid,
        "goal":order.id,"version":order.version,"state":order.state,"claimed":order.run.is_some(),
        "execution":board.dispatch.intent(order),"blocked":board.dispatch.reason(order),
        "planning":order.planning,"no_reply":spec.no_reply});
    item.complete(tx, Action::Root, operation, &out.value)?;
    Ok(out)
}

pub(super) fn check_plan(
    db: &Connection,
    p: &ProjectRecord,
    root: &Order,
    paths: &[String],
) -> Result<()> {
    let uid = knowledge::uid(db, &p.name)?;
    let saved = db
        .query_row(
            "SELECT constraints_json FROM order_dispatch WHERE uid=? AND order_id=?
        AND constraints_json->>'dispatch_protocol'=2",
            params![uid, root.id],
            |r| stored_json(r.get(0)?),
        )
        .optional()?;
    if let Some(saved) = saved {
        let spec: Create = decode(saved["create"].to_string())?;
        let inbound: Vec<String> = decode(saved["inbound"].to_string())?;
        let current = planning::project_paths(db, &p.name)?.unwrap_or_else(|| vec![".".into()]);
        let allowed = spec.effective_scope(WriteLimits {
            inbound: &inbound,
            current: &current,
            parent: None,
            plan: None,
        })?;
        if paths.iter().any(|path| !allowed.allows_subtree(path)) {
            return conflict("outside_dispatch_write_scope");
        }
    }
    Ok(())
}

pub(super) fn check_delivery(db: &Connection, uid: &str, order: &str) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_dispatch WHERE uid=? AND order_id=? AND
            constraints_json->>'$.create.delivery'='local_only')",
        params![uid, order],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("local_delivery_only");
    }
    Ok(())
}
