//! The last committed dispatch closes the issuing turn. Subsequent results
//! have separate durable events, independent of the issuing host.
use super::*;

pub(super) fn retire_legacy(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE personal_turns SET status='interrupted',updated_ms=?,
        body=json_set(json_remove(body,'$.progress.wake','$.progress.wait'),
                      '$.reason','review_required_after_upgrade')
        WHERE status IN ('waiting','generating','queued') AND
            (body->>'$.progress.wake'='order' OR body->>'$.progress.wait.kind'='order')",
        [now_ms()],
    )?;
    Ok(())
}

// The final callback need not belong to the highest slot. A receipt for one
// root cannot close the turn while another frozen item still needs a decision.
pub(super) fn pending_items(db: &Connection, request: &Value) -> Result<bool> {
    let Some(source) = request["effect"]["dispatch_item"]["source"].as_str() else {
        return Ok(false);
    };
    Ok(db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM dispatch_items i
            LEFT JOIN dispatch_actions a ON a.source=i.source AND a.slot=i.slot AND a.action='root'
            LEFT JOIN dispatch_attempts p ON p.action=a.action AND p.operation=a.operation AND p.attempt=a.attempt
            WHERE i.source=? AND coalesce(p.state,'') NOT IN ('completed','cancelled')
        )",
        [source], |r| r.get(0),
    )?)
}

pub(super) fn handed_off(db: &Connection, request: &Value, outcome: &Value) -> Result<bool> {
    let effect = &request["effect"];
    if effect["kind"] != "goal"
        || effect["action"] != "create"
        || effect["dispatch"] == "register"
        || outcome["state"] == "DRAFT"
    {
        return Ok(false);
    }
    let item = &effect["dispatch_item"];
    let (Some(source), Some(slot)) = (item["source"].as_str(), item["slot"].as_i64()) else {
        return Ok(false);
    };
    let issued: bool = db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM dispatch_sources s JOIN order_dispatch d ON d.source=s.id
            WHERE s.id=?1 AND s.sealed=1 AND d.slot=?2 AND d.intent NOT IN ('draft','historical','reconcile')
        )",
        params![source,slot], |r| r.get(0),
    )?;
    Ok(issued && !pending_items(db, request)?)
}
