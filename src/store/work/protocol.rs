//! The admin API predates per-root scheduling. Only a client that saw
//! this capability can omit an intent and mean "dispatch this new order".
use super::*;
use crate::store::dispatch::{self, Action, Item, Source};

pub(super) const DISPATCH: &str = "order.dispatch.v1";

// Unlike work_log, dispatch_sources is unique across projects. The reserved
// prefix keeps scoped keys distinct from all legacy local-admin request IDs.
pub(super) fn direct_prefix(uid: &str) -> String {
    format!("internal:direct:{uid}:")
}

pub(super) fn check_create(req: &Value) -> Result<()> {
    if req.get("dispatch").is_some() || req.get("queue_only").is_some() {
        return invalid("legacy_queue_request_upgrade_client_use_hold_or_draft");
    }
    if [
        "max_calls",
        "minutes",
        "budget",
        "goal_grant",
        "grant_id",
        "assistant_limit",
        "children",
        "meetings",
        "calls",
        "price",
        "currency",
    ]
    .iter()
    .any(|k| req.get(*k).is_some())
    {
        return invalid("goal_execution_grants_retired_upgrade_client");
    }
    Ok(())
}

// Preserve the user's request verbatim in the log. Derive the actual limits
// only for the board mutation, so a retry never depends on new parser rules.
pub(super) fn task(req: &Value, allowed: Option<&[String]>) -> Result<Value> {
    let mut input = req.clone();
    let (read_only, hold) = personal::task_limits(field(req, "outcome")?);
    if hold && req["draft"] != true && req["dispatch_intent"] != "draft" {
        input["dispatch_intent"] = json!("hold");
    }
    if read_only {
        input["work_kind"] = json!("read_only");
    }
    personal::meeting_constraints(field(req, "outcome")?, &mut input);
    if req.get("scope").is_none() || req.get("acceptance").is_none() || req["planning"] == true {
        input["planning"] = json!(true);
        if input.get("work_kind").is_none() {
            input["work_kind"] = json!("change");
        }
    }
    if input["work_kind"] != "read_only" {
        let proposed = runs::grants(req, None)?;
        if let Some(paths) =
            personal::write_limits::resolve([field(req, "outcome")?], allowed, &proposed)
                .map_err(|why| Error::Request(why.into()))?
        {
            input["write_paths"] = json!(paths);
        }
    }
    Ok(input)
}

/// Chat, manager handoff and the workbench have their own original sources.
/// Only a direct call enters here. Replayed requests never reserve new work.
pub(super) fn direct(
    tx: &rusqlite::Transaction<'_>,
    project: &str,
    actor: &str,
    req: &Value,
    installed: Option<&[&str]>,
) -> Result<ControlOutcome> {
    if actor != "0"
        || req["dispatch_protocol"] != DISPATCH
        || req["action"] != "create"
        || req.get("parent").is_some()
    {
        return invalid("unsupported_dispatch_protocol_upgrade_client");
    }
    validate_project_name(project)?;
    if req.to_string().len() > 65536 {
        return invalid("request_too_large");
    }
    let uid = knowledge::uid(tx, project)?;
    if req["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    let key = name(req.get("request_id"), "missing_request_id")?;
    if key.starts_with("internal:") {
        return invalid("reserved_request_id");
    }
    if let Some(response) = replay(tx, project, actor, key, req)? {
        return Ok(ControlOutcome::plain(response));
    }
    check_create(req)?;
    let outcome = field(req, "outcome")?;
    if key.trim().is_empty() {
        return invalid("invalid_dispatch_source");
    }
    let source = Source {
        issuer: actor,
        device: "local-admin",
        request: &(direct_prefix(&uid) + key),
        audience: &uid,
        session: &uid,
        original: outcome,
    }
    .record(tx)?;
    let item = Item {
        uid: &uid,
        source: &source,
        slot: 0,
    };
    let allowed = planning::project_paths(tx, project)?;
    let mut constraints = task(req, allowed.as_deref())?;
    for k in [
        "dispatch_protocol",
        "version",
        "expected_instance",
        "request_id",
    ] {
        constraints.as_object_mut().unwrap().remove(k);
    }
    item.freeze(tx, outcome, &constraints)?;
    dispatch::seal(tx, &source)?;
    let op = format!("admin-{source}");
    if item.reserve(tx, Action::Root, &op, &op)?.is_some() {
        return conflict("root_dispatch_pending");
    }
    let out = Store::work_tx(tx, project, actor, req, installed)?;
    item.complete(
        tx,
        Action::Root,
        &op,
        &json!({"goal":field(&out.value,"id")?,"version":out.value["version"]}),
    )?;
    Ok(out)
}
