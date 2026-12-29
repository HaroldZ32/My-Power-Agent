//! A committed dispatch is the final receipt for the issuing turn. Subsequent
//! results have separate durable events, independent of the issuing host.
use super::*;

pub(super) fn retire_legacy(db: &Connection) -> Result<()> {
    reports::recover_waits(db)?;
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
    // The final callback need not belong to the highest slot. Close only
    // when every frozen item has reached its own durable root receipt.
    Ok(db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM dispatch_sources s JOIN order_dispatch d ON d.source=s.id
            WHERE s.id=?1 AND s.sealed=1 AND d.slot=?2 AND d.intent NOT IN ('draft','historical','reconcile')
            AND NOT EXISTS(
                SELECT 1 FROM dispatch_items i
                LEFT JOIN dispatch_actions a ON a.source=i.source AND a.slot=i.slot AND a.action='root'
                LEFT JOIN dispatch_attempts p ON p.action=a.action AND p.operation=a.operation AND p.attempt=a.attempt
                WHERE i.source=s.id AND coalesce(p.state,'') NOT IN ('completed','cancelled')
            )
        )",
        params![source,slot], |r| r.get(0),
    )?)
}
