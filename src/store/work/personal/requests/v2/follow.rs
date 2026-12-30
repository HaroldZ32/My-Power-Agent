//! A local matter is independent of its originating request and any orders.
//! A dismissal may close only the reviewed revision of that private record.
use super::*;

pub(super) fn propose(
    tx: &Transaction<'_>,
    call: &Call<'_>,
    origin: &Value,
) -> Result<ControlOutcome> {
    if !call.secretary() {
        return conflict("secretary_required");
    }
    let mut spec = call.args.clone();
    let item = match spec.as_object_mut().and_then(|o| o.remove("item")) {
        Some(v) => integer(Some(&v), 1, i64::MAX, "invalid_dispatch_item")?,
        None => 1,
    };
    expire(call.db)?;
    let source = source(call.db, origin)?;
    existing::propose(tx, call, &source, &spec, item)
}

pub(super) fn preview(db: &Connection, turn: &Value, args: &Value) -> Result<Value> {
    models::check_fields(
        args,
        &["action", "matter_id", "revision", "project", "request"],
    )?;
    if turn["model"]["origin"] != "secretary" || args["action"] != "dismiss" {
        return conflict("secretary_required");
    }
    let identity = field(&turn["to"], "identity")?;
    let id = field(args, "matter_id")?;
    let revision = integer(
        args.get("revision"),
        1,
        i64::MAX - 1,
        "invalid_matter_revision",
    )?;
    let matter = matters::dismissible(db, identity, id, None, Some(revision))?;
    if !args["request"].is_null() && field(args, "request")? != matter["request_id"] {
        return conflict("conflicting_follow_target");
    }
    if !args["project"].is_null() && field(args, "project")? != matter["project"] {
        return conflict("conflicting_follow_scope");
    }
    match (matter["project"].as_str(), matter["instance"].as_str()) {
        (Some(project), Some(uid)) => {
            project_ref(db, project, uid)?;
            if !secretary::report_access(db, project, uid)? {
                return conflict("outside_appointment");
            }
        }
        (None, None) => {}
        _ => return conflict("stale_project_instance"),
    }
    Ok(
        json!({"kind":"matter_dismiss","action":"dismiss","matter_id":id,"revision":revision,
        "project":matter["project"],"instance":matter["instance"],"request":matter["request_id"],
        "source_turn":matter["source_turn"],"state":matter["state"],"goal":matter["goal"]}),
    )
}

pub(super) fn apply(
    db: &Connection,
    turn: &Value,
    op: &str,
    effect: &Value,
) -> Result<ControlOutcome> {
    if effect["kind"] != "matter_dismiss" {
        return conflict("stale_review");
    }
    let id = field(effect, "matter_id")?;
    let result = matters::dismiss(
        db,
        field(&turn["to"], "identity")?,
        id,
        None,
        effect["revision"].as_i64(),
    )?;
    Ok(ControlOutcome::plain(
        json!({"state":"done","operation_id":op,
        "matter_id":id,"matter_revision":result["revision"],"status":result["status"],"result":result}),
    ))
}
