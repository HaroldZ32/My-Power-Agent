//! Establish the live member identity and use the same Board validators for
//! preview and execution. Approval is scoped to the exact observed revision.
use super::*;
use action::OrderAction;

pub(super) fn preview(db: &Connection, t: &Value, spec: &Value) -> Result<Value> {
    if t["model"]["origin"] != "secretary"
        && !matches!(t["dispatch_role"].as_str(), Some("manager" | "leader"))
    {
        return conflict("office_dispatch_not_authorized");
    }
    let (_, command) = action::decode_order(spec, entry(t)?)?;
    let uid = field(spec, "project_ref")?;
    let (grant, live) = project_grant(db, t, uid, spec["assignee_ref"].as_str())?;
    let name = field(&grant, "project")?;
    let p = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    if p.status != "active" || migration_pending(db, name)? {
        return conflict("inactive_project");
    }
    let mut b = Board::load(db, &p)?;
    if spec.get("board_version").is_some_and(|v| *v != b.version) {
        return conflict("stale_work_version");
    }
    let member = &grant["resolved_assignee"];
    let order = if let Some(id) = spec["order_id"].as_str().or(spec["parent"].as_str()) {
        let o = &b.orders[b.index(id)?];
        if spec.get("revision").or_else(|| spec.get("parent_version")) != Some(&json!(o.version)) {
            return conflict("stale_order_revision");
        }
        plans::goal::review_order(o)
    } else {
        Value::Null
    };
    let input = match command {
        OrderAction::Reassign { order_id, .. } => {
            json!({"action":"reassign","id":order_id,"owner":member["agent"]})
        }
        OrderAction::Priority { priority, .. } => json!({"action":"priority","priority":priority}),
        OrderAction::Move {
            order_id, position, ..
        } => json!({"action":"move","id":order_id,"position":position}),
        OrderAction::Create {
            parent,
            parent_version,
            outcome,
            scope,
            acceptance,
            work_kind,
            write_scope,
            ..
        } => {
            let inbound: Vec<String> = decode(grant["inbound"].to_string())?;
            let current: Vec<String> = decode(live["inbound"].to_string())?;
            if write_scope.allow.iter().any(|path| {
                !crate::snapshot::includes(&inbound, path)
                    || !crate::snapshot::includes(&current, path)
            }) {
                return conflict("outside_dispatch_write_scope");
            }
            let mut input = json!({"action":"create","parent":parent,"parent_version":parent_version,
                "owner":member["agent"],"scope":scope,"outcome":outcome,"acceptance":acceptance,"write_paths":write_scope.allow});
            // An empty initial grant does not prohibit later scope requests.
            // Persist the child's explicit ceiling in the reviewed work input.
            if work_kind == action::WorkKind::ReadOnly {
                input["work_kind"] = json!(work_kind);
            }
            input
        }
    };
    let before_priority = b.priority;
    let observed_position = order["id"]
        .as_str()
        .map(|id| b.index(id))
        .transpose()?
        .map(|i| i + 1);
    b.apply(&p, "0", &input)?;
    Ok(
        json!({"kind":"order","dispatch_protocol":2,"prior_priority":before_priority,"prior_position":observed_position,"action":spec["action"],"order":order,"input":input,"assignee":member,
        "target":{"project":name,"instance":uid,"version":b.version,"leader":grant["leader"],
        "appointment":grant["appointment"],"grant":grant["manager_version"]}}),
    )
}
