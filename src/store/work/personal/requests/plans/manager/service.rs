//! Keep a service outage distinct from a missing dispatcher and from a
//! dispatched operation with an unknown receipt. Only the first may wait
//! for a new runtime configuration without reconciling a previous attempt.
use super::*;

fn version(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT version FROM secretary_service WHERE slot=1",
        [],
        |row| row.get(0),
    )?)
}

/// Resolve the current runtime *after* the assignment is pinned. Credentials
/// and the selected host are runtime details, never a source of authority.
pub(super) fn available(db: &Connection, env: &Value) -> Result<Option<i64>> {
    let (revision, seat) = match roles::service_seat(db, "manager") {
        Ok(found) => found,
        Err(err @ Error::Storage(_)) => return Err(err),
        Err(_) => return Ok(None),
    };
    if !entries(&env["installed"]).contains(&json!(seat.harness))
        || staffing::alias(env, &json!(seat)).is_none()
    {
        return Ok(None);
    }
    Ok(Some(revision))
}

pub(super) fn park(db: &Connection, request: &Value) -> Result<ControlOutcome> {
    let id = field(request, "id")?;
    if request["decision"]["decision"] != "manager_advice"
        || request["effect"]["action"] != "consult_manager"
        || step(db, id, "manager_sent")?.is_some()
        || step(db, id, "manager_result")?.is_some()
        || step(db, id, "manager_dispatch")?.is_some()
    {
        return conflict("manager_service_unavailable");
    }
    let key = field(request, "turn")?;
    let turn = receipt(db, key)?;
    if turn["waiting"] != id || turn["status"] != "waiting" || turn["progress"]["protocol"] != 1 {
        return conflict("inactive_chat_request");
    }
    let binding = &request["effect"]["binding"];
    let appointment = director::appointment(db)?;
    if appointment["epoch"] != binding["manager"]["epoch"]
        || appointment["agent"] != binding["manager"]["agent"]
    {
        return conflict("appointment_changed");
    }
    let mut state = turn["progress"].clone();
    let mut wait = json!({"kind":"manager_service","id":id,"revision":request["revision"],
        "since_ms":now_ms(),"epoch":appointment["epoch"],"service_version":version(db)?,
        "project":binding["target"]["project"],"instance":binding["target"]["instance"],
        "board_version":binding["target"]["version"]});
    if let Some(until) = appointment["policy"].get("expires_ms") {
        wait["check_ms"] = until.clone();
    }
    state["stage"] = json!("manager_service");
    state["wait"] = wait;
    state["wake"] = json!("manager_service");
    progress::save(db, key, &state)?;
    Ok(ControlOutcome::plain(
        json!({"state":"waiting","id":id,"turn":key,"manager_service":true}),
    ))
}

/// Called from the subscribed recovery worker. A repeated unrelated event
/// leaves the same wait intact. A changed authority or board deliberately
/// wakes the original plan so the ordinary checks reject stale work.
pub(in crate::store::work::personal) fn changed(
    db: &Connection,
    wait: &Value,
    now: i64,
) -> Result<bool> {
    if wait["service_version"] != version(db)?
        || wait["epoch"] != director::appointment(db)?["epoch"]
        || wait["check_ms"].as_i64().is_some_and(|due| due <= now)
    {
        return Ok(true);
    }
    let name = field(wait, "project")?;
    let Some(project) = Store::query_project(db, name)? else {
        return Ok(true);
    };
    Ok(project.status != "active"
        || wait["instance"] != knowledge::uid(db, name)?
        || wait["board_version"] != Board::load(db, &project)?.version)
}
