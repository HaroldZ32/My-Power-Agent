//! Only project references for the selected order, after the exact read
//! has recorded disclosure. The normal preview and apply still check currency.
use super::*;

pub(super) fn decisions(
    db: &Connection,
    uid: &str,
    board: &Board,
    o: &Order,
    detail: &mut Value,
) -> Result<()> {
    let req = &o.scope_request;
    if o.state == "WAITING"
        && req["status"] == "pending"
        && req["instance"] == uid
        && req["owner"] == o.owner
        && req["appointment"] == json!(board.appointments.get(&o.owner))
        && req["version"] == o.version
        && req["scope_id"].is_string()
    {
        let mut scope = json!({
            "scope_id": req["scope_id"], "status": "pending",
            "requires_user": req["requires_user"], "extend_goal": req["extend_goal"],
        });
        // Never shorten individual paths or present a subset as complete.
        if req["previous"].is_array()
            && req["write_paths"].is_array()
            && req["previous"].to_string().len() + req["write_paths"].to_string().len() <= 3072
        {
            scope["previous_write_paths"] = req["previous"].clone();
            scope["requested_write_paths"] = req["write_paths"].clone();
        } else {
            scope["paths_omitted"] = json!(true);
        }
        detail["scope_request"] = scope;
    }

    let Some(g) = o.integration.as_ref().filter(|g| g["state"] == "failed") else {
        return Ok(());
    };
    let Some(id) = g["id"].as_str() else {
        return Ok(());
    };
    // Do not load the worker's diagnostics, composition plan or output.
    let failed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshot_compositions WHERE uid=? AND id=? AND state='failed'
            AND plan->>'target'=? AND plan->>'kind'=?)",
        params![uid, id, o.id, g["kind"].as_str()],
        |r| r.get(0),
    )?;
    if failed {
        detail["integration"] = json!({"integration_id":id,"kind":g["kind"],"state":"failed"});
    }
    Ok(())
}
