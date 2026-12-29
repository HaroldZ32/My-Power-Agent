//! The last committed dispatch closes the issuing turn. Subsequent results
//! have separate durable events, independent of the issuing host.
use super::*;

// Only the current project Leader receives the authenticated item. Never
// include a full conversation or place a private brief in public board data.
pub(in crate::store::work) fn leader_brief(
    db: &Connection,
    project: &str,
    id: &str,
) -> Result<Option<Value>> {
    let uid = knowledge::uid(db, project)?;
    let row: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT coalesce(q.body->>'$.effect.dispatch_item.brief', q.body->>'$.effect.coordination.handoff.user', i.evidence),
                coalesce(q.body->>'$.effect.coordination.handoff.schedule', m.receipt->>'schedule')
         FROM order_dispatch d
         JOIN dispatch_items i USING(uid, source, slot)
         JOIN dispatch_sources s ON s.id=d.source AND s.sealed=1
         JOIN dispatch_actions a ON a.uid=d.uid AND a.source=d.source AND a.slot=d.slot AND a.action='root'
         LEFT JOIN chat_requests q ON q.id=a.operation AND q.session=s.session AND q.turn=s.request
         LEFT JOIN dispatch_actions b ON b.uid=d.uid AND b.source=d.source AND b.slot=d.slot AND b.action='manager'
         LEFT JOIN dispatch_attempts m ON m.operation=b.operation AND m.action=b.action AND m.attempt=b.attempt AND m.state='completed'
         WHERE d.uid=? AND d.order_id=? AND s.issuer='0'
         AND (a.operation=s.session OR (q.state='done' AND q.receipt->>'$.result.goal'=d.order_id
              AND q.body->>'$.effect.target.instance'=d.uid))
         AND NOT EXISTS (SELECT 1 FROM dispatch_items j WHERE j.source=d.source AND j.uid!=d.uid
              AND j.constraints_json->>'clause'=i.constraints_json->>'clause')",
        params![uid, id], |r| Ok((r.get(0)?,r.get(1)?))
    ).optional()?;
    let Some((user, schedule)) = row else {
        return Ok(None);
    };
    let Ok(user) = prompt_text(&user) else {
        return Ok(None);
    };
    // The manager's schedule can mention a different assignment even
    // when the human brief is already scoped to this team. Suppress each
    // private field independently, never the entire legitimate handoff.
    let instruction = user.to_lowercase();
    let mut schedule =
        schedule.filter(|note| local_sources(note).is_ok_and(|(_, paths)| paths.is_empty()));
    let timing = schedule.as_deref().map(str::to_lowercase);
    let mut projects = db.prepare("SELECT name FROM projects WHERE name!=?")?;
    for other in projects.query_map([project], |r| r.get::<_, String>(0))? {
        let other = other?.to_lowercase();
        if intent::contains_target_token(&instruction, &other)
            && (other.len() > 1
                || instruction.contains(&format!("project {other}"))
                || ["项目", "工程", "project"].iter().any(|term| {
                    instruction.contains(&format!("{other} {term}"))
                        || instruction.contains(&format!("{other}{term}"))
                }))
        {
            return Ok(None);
        }
        if timing
            .as_deref()
            .is_some_and(|s| intent::contains_target_token(s, &other))
        {
            schedule = None;
        }
    }
    Ok(Some(json!({"user":user, "schedule":schedule})))
}

pub(super) fn retire_legacy(db: &Connection) -> Result<()> {
    // Offline migration preserves all business record counts. Only the
    // running service can consume a parked wait and publish its result.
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
