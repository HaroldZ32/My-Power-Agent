//! Local operator decisions. Never use the manager's identity,
//! delegated authority or credentials for the human's own choice.
use super::*;

pub(in crate::store::work) fn snapshot(db: &Connection) -> Result<Value> {
    scan::owner(db, &appointment(db)?)
}

pub(in crate::store::work) fn review(db: &Connection, row: &Value, env: &Value) -> Result<Value> {
    let state = actions::observation(db, None, row, env)?;
    let candidate = &state["candidate"];
    let mut summary = json!({"problem":row["problem"],"agent":row["agent"],"name":row["name"],
        "requests":row["requests"],"candidate":candidate,"boards":state["boards"],"mandates":state["mandates"],
        "runnable":state["available"]==true && candidate.is_object(), "review_id":sha256_hex(&json!([row,state]).to_string())});
    describe_move(db, candidate, &mut summary)?;
    Ok(summary)
}

// Only the user's local impact review receives these details.
pub(in crate::store::work) fn describe_move(
    db: &Connection,
    candidate: &Value,
    summary: &mut Value,
) -> Result<()> {
    if let Some(project) = candidate["project"].as_str() {
        let p = Store::query_project(db, project)?
            .ok_or_else(|| Error::Conflict("project_changed".into()))?;
        let b = Board::load(db, &p)?;
        let o = &b.orders[b.index(field(candidate, "order")?)?];
        summary["outcome"] = json!(o.outcome);
        let other = &b.orders[b.index(field(candidate, "before")?)?];
        summary["before_outcome"] = json!(other.outcome);
        let seat = b
            .seats
            .get(&o.owner)
            .ok_or_else(|| Error::Conflict("person_changed".into()))?;
        summary["runtime"] = json!({"harness":seat.harness,"model":seat.model});
        summary["owner_name"] = json!(address::person(db, &o.owner)?.name);
    }
    Ok(())
}

// The caller re-computes the review on the current transaction before
// committing through the same writer used by explicit user actions.
pub(in crate::store::work) fn advance(
    tx: &Transaction<'_>,
    review: &Value,
    id: &str,
) -> Result<ControlOutcome> {
    if review["runnable"] != true {
        return conflict("no_ready_alternative");
    }
    let c = &review["candidate"];
    let name = field(c, "project")?;
    let stamp = &review["boards"][name];
    let op = json!({"action":"move","id":c["order"],"position":c["position"],"expected_instance":stamp["instance"],
        "version":stamp["version"],"request_id":id});
    let mut out = Store::work_tx(tx, name, "0", &op, None)?;
    out.value = json!({"status":"applied","choice":"move","candidate":c,"version":out.value["version"],
        "mode":"confirmed","actor":"0","request_id":id,"review_id":review["review_id"]});
    Ok(out)
}

pub(super) fn handle(
    tx: &Transaction<'_>,
    m: &Value,
    req: &Value,
    env: &Value,
) -> Result<ControlOutcome> {
    let allowed: &[&str] = match req["action"].as_str() {
        Some("coordination.owner") => &["action"],
        Some("coordination.preview") => &["action", "problem"],
        Some("coordination.move") => &["action", "problem", "request_id", "review_id"],
        _ => return invalid("invalid_coordination_action"),
    };
    if req
        .as_object()
        .is_none_or(|map| map.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return invalid("invalid_coordination_request");
    }
    let snap = scan::owner(tx, m)?;
    if req["action"] == "coordination.owner" {
        return Ok(ControlOutcome::plain(snap));
    }
    let key = field(req, "problem")?;
    let row = snap["conflicts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["problem"] == key)
        .ok_or_else(|| Error::Conflict("coordination_changed".into()))?;
    let state = review(tx, row, env)?;
    if req["action"] == "coordination.preview" {
        return Ok(ControlOutcome::plain(state));
    }
    if req["review_id"] != state["review_id"] {
        return conflict("coordination_changed");
    }
    advance(tx, &state, field(req, "request_id")?)
}
