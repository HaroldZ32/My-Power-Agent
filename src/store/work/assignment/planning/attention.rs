//! Pre-issue interruptions belong to the original assignment. Neither
//! the clock wake nor a notice can reserve a manager or write a root.
use super::*;

fn addressed(db: &Connection, r: &Record, f: &Facts) -> Result<bool> {
    if f.root
        || f.withdrawn
        || !f.authorized
        || r.intent == Intent::Record
        || matches!(decide::decide(f), Step::Complete | Step::Registered)
        || !dispatch_capable(&r.ceiling["capability"])
        || !r.ceiling["office"]["agent"].is_string()
        || r.constraints["route"] == "leader"
        || !r.visible(db, &r.audience)?
    {
        return Ok(false);
    }
    Ok(db.prepare("SELECT 1 FROM assignments a JOIN dispatch_sources s ON s.id=a.source_id
          AND s.issuer=a.issuer AND s.device=a.device AND s.audience=a.audience
          AND s.request=a.origin_turn AND s.sealed=1
        JOIN personal_turns t ON t.request_id=s.request AND t.identity=s.audience
          AND t.body->>'session'=s.session AND t.body->>'source'='local_human_composer'
        WHERE a.id=? AND a.issuer='0' AND a.device='local' AND a.revision=?
          AND NOT EXISTS(SELECT 1 FROM order_dispatch d WHERE d.source=a.source_id AND d.slot=a.item-1)")?
        .exists(params![r.id,r.revision])?)
}

fn gap(
    db: &Connection,
    r: &Record,
    f: &Facts,
    office: &Value,
    time: i64,
) -> Result<Option<&'static str>> {
    // An inconclusive send has priority over offering another route.
    if r.dispatch.as_deref() == Some("unknown") {
        return Ok(Some("manager_reply_unknown"));
    }
    if f.unknown
        || f.paused
        || f.question
        || f.question_closed
        || f.conflicting
        || f.project == Binding::Changed
        || f.flight == InFlight::Approval
    {
        return Ok(None);
    }
    let lost = if f.manager_changed {
        Some("manager_changed")
    } else if !director::authority::in_term(&office["policy"], time) {
        Some("manager_expired")
    } else if f.project == Binding::Bound && f.route == Route::OutsideTerm {
        Some("manager_scope")
    } else if f.route == Route::Offline
        || !db
            .prepare(
                "SELECT 1 FROM secretary_service
        WHERE slot=1 AND json_type(policy,'$.manager')='object'",
            )?
            .exists([])?
    {
        // Keep existing offline occurrences and their acknowledgement IDs.
        if r.dispatch.as_deref() != Some("sent")
            && (route(db, r, f)? == Some(Route::Offline)
                || issuance::route(r, f) == Some(Route::Offline))
        {
            return Ok(None);
        }
        Some("manager_offline")
    } else if (r.dispatch.as_deref() == Some("reserved")
        && personal::manager_queue::last_update(db, &r.operation)?
            .is_some_and(|u| u["state"] == "blocked" && u["reason"] == "manager_offline"))
        || db
            .prepare(
                "SELECT 1 FROM assignment_plans WHERE assignment_id=? AND purpose=?
        AND revision=? AND paused=1 AND failures>0",
            )?
            .exists(params![r.id, PURPOSE, r.revision])?
    {
        Some("manager_service")
    } else {
        None
    };
    if lost.is_some() && r.dispatch.as_deref() == Some("sent") {
        return Ok(Some("manager_reply_pending"));
    }
    Ok(lost)
}

fn marker(r: &Record, reason: &str) -> String {
    json!([r.revision, r.ceiling["office"]["epoch"], reason]).to_string()
}

// Each resolved gap keeps its own occurrence. The next gap, even in the
// same millisecond or revision, cannot reuse an earlier acknowledgement.
fn update(db: &Connection, r: &Record, reason: Option<&str>, time: i64) -> Result<()> {
    let next = reason.map(|reason| marker(r, reason));
    let active = db
        .query_row(
            "SELECT dedup,target->>'$.notify.object' FROM assignment_outbox
        WHERE kind='notify' AND assignment_id=? AND target->>'$.notify.event'='manager_attention'
          AND receipt->>'resolved_ms' IS NULL ORDER BY target->>'$.notify.version' DESC LIMIT 1",
            [&r.id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((id, prior)) = active {
        if next.as_ref() == Some(&prior) {
            db.execute(
                "UPDATE assignment_outbox SET state='pending',receipt=NULL,due_ms=?
                WHERE kind='notify' AND dedup=? AND state='done' AND receipt->>'inbox'=0",
                params![time, id],
            )?;
            return Ok(());
        }
        // Only local attention records are retired here. Clear any
        // interrupted lease so its holder cannot confirm a resolved gap.
        db.execute(
            "UPDATE assignment_outbox SET state='done',due_ms=0,
            holder=NULL,lease_version=NULL,attempt_id=NULL,
            receipt=json_set(coalesce(receipt,'{}'),'$.resolved_ms',?)
            WHERE kind='notify' AND dedup=? AND state IN ('pending','leased','done')",
            params![time, id],
        )?;
    }
    if let Some(object) = next {
        let version = db.query_row(
            "SELECT max(?1,1+coalesce(max(target->>'$.notify.version'),0))
             FROM assignment_outbox WHERE kind='notify' AND assignment_id=?2
             AND target->>'$.notify.event'='manager_attention'",
            params![time, r.id],
            |row| row.get(0),
        )?;
        delivery::register(
            db,
            &r.id,
            &Target::Notify {
                object: &object,
                event: "manager_attention",
                version,
                audience: &r.audience,
            },
            time,
        )?;
    }
    Ok(())
}

pub(in crate::store::work) fn refresh(db: &Connection, id: &str, time: i64) -> Result<()> {
    let r = facts::load(db, id)?;
    let f = r.facts(db)?;
    if !addressed(db, &r, &f)? {
        // A pending clock wake can predate creation, staffing or issuance.
        // Only retire final workflows. Temporary ineligibility may still
        // need the same wake after access is restored.
        if f.root || f.withdrawn || matches!(decide::decide(&f), Step::Complete | Step::Registered)
        {
            db.execute("UPDATE assignment_outbox SET state='done',due_ms=0,
                receipt=json_object('resolved_ms',?1) WHERE assignment_id=?2
                AND kind='notify' AND state='pending' AND target->>'$.notify.event'='manager_expiry'",params![time,id])?;
        }
        return update(db, &r, None, time);
    }
    let office = director::appointment_terms(db)?;
    // Expiry may be the only wake. Close the previous offline occurrence
    // even when the ordinary planning consumer has no new work to do.
    if f.manager_changed || !director::authority::in_term(&office["policy"], time) {
        notice::restored(db, id)?;
    }
    if let Some(expires) = office["policy"]["expires_ms"]
        .as_i64()
        .filter(|&e| e > time && !f.manager_changed)
    {
        delivery::register(
            db,
            id,
            &Target::Notify {
                event: "manager_expiry",
                object: &marker(&r, "expiry"),
                version: expires,
                audience: &r.audience,
            },
            expires,
        )?;
    }
    update(db, &r, gap(db, &r, &f, &office, time)?, time)
}

// Upgrade existing unissued briefs without waking an effectful consumer.
pub(in crate::store::work) fn recover(db: &Connection) -> Result<()> {
    let time = now_ms();
    let mut stmt=db.prepare("SELECT a.id FROM assignments a JOIN assignment_revisions r
        ON r.assignment_id=a.id AND r.revision=a.revision
        JOIN chat_sessions c ON c.identity=a.audience AND c.session=r.authority->>'session'
        WHERE a.issuer='0' AND a.device='local' AND a.withdrawn_ms IS NULL
          AND a.authority->>'capability' IN ('manager_dispatch','manager_projects')
          AND a.authority->>'$.office.agent' IS NOT NULL AND r.intent!='record'
          AND NOT EXISTS(SELECT 1 FROM order_dispatch d WHERE d.source=a.source_id AND d.slot=a.item-1)")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        refresh(db, &row.get::<_, String>(0)?, time)?;
    }
    Ok(())
}

pub(super) fn visible(
    db: &Connection,
    id: &str,
    target: &Value,
    time: i64,
) -> Result<Option<Value>> {
    let r = facts::load(db, id)?;
    let f = r.facts(db)?;
    if target["audience"] != r.audience || !addressed(db, &r, &f)? {
        return Ok(None);
    }
    let office = director::appointment_terms(db)?;
    let Some(reason) = gap(db, &r, &f, &office, time)? else {
        return Ok(None);
    };
    if target["object"] != marker(&r, reason) {
        return Ok(None);
    }
    let options = options(&r, &f, reason);
    let item: i64 = db.query_row("SELECT item FROM assignments WHERE id=?", [id], |row| {
        row.get(0)
    })?;
    Ok(Some(
        json!({"assignment_ref":id,"revision":r.revision,"operation_id":r.operation,"item":item,
        "project":r.project,"manager":r.ceiling["office"]["agent"],"reason":reason,"options":options}),
    ))
}

pub(super) fn options(r: &Record, f: &Facts, reason: &str) -> Value {
    if matches!(reason, "manager_reply_unknown" | "manager_reply_pending") {
        json!(["wait", "inspect"])
    } else if matches!(
        reason,
        "manager_changed" | "manager_expired" | "manager_scope"
    ) {
        json!(["wait", "appointment"])
    } else if f.project == Binding::Bound
        && f.intent == Intent::Execute
        && !f.unknown
        && !f.manager_changed
        && !f.leader_changed
        && !f.conflicting
        && matches!(
            r.dispatch.as_deref(),
            None | Some("reserved" | "unsent" | "cancelled")
        )
        && r.ceiling["assignment_direct_format"] == crate::secretary::ASSIGNMENT_DIRECT_FORMAT
        && f.leader
        && f.execution
        && !r.needs_appointment
        && !r.bound_creation()
        && r.sources.is_empty()
        && r.reviews.is_empty()
    {
        json!(["wait", "configure", "request_direct_review"])
    } else {
        json!(["wait", "configure"])
    }
}
