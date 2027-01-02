use super::*;

pub(super) fn offline(db: &Connection, r: &Record, time: i64) -> Result<()> {
    // Use an occurrence, independent of revision numbers. Two transitions
    // in the same millisecond must still have different notification keys.
    let epoch = r.ceiling["office"]["epoch"].as_i64().ok_or_else(stale)?;
    let since:i64=db.query_row("UPDATE assignment_plans SET blocked_since_ms=coalesce(blocked_since_ms,
        max(?1,1+coalesce((SELECT max(target->>'$.notify.version') FROM assignment_outbox
        WHERE assignment_id=?2 AND kind='notify' AND target->>'$.notify.event'='manager_offline'),0)))
        WHERE assignment_id=?2 AND purpose=?3 RETURNING blocked_since_ms",params![time,r.id,PURPOSE],|row|row.get(0))?;
    let target = Target::Notify {
        object: &epoch.to_string(),
        event: "manager_offline",
        version: since,
        audience: &r.audience,
    };
    let key = delivery::register(db, &r.id, &target, time)?;
    // A pause can win between registration and delivery. Only re-arm an
    // occurrence that has never been delivered to the inbox.
    db.execute(
        "UPDATE assignment_outbox SET state='pending',receipt=NULL,due_ms=? WHERE kind='notify'
        AND dedup=? AND state='done' AND receipt->>'inbox'=0",
        params![time, key],
    )?;
    Ok(())
}

pub(in crate::store::work::assignment) fn restored(db: &Connection, id: &str) -> Result<()> {
    db.execute("UPDATE assignment_plans SET blocked_since_ms=NULL WHERE assignment_id=? AND purpose=? AND blocked_since_ms IS NOT NULL",params![id,PURPOSE])?;
    Ok(())
}

pub(super) fn eligible(db: &Connection, id: &str, target: &Value) -> Result<bool> {
    Ok(offline_record(db, id, target)?.is_some())
}

fn offline_record(db: &Connection, id: &str, target: &Value) -> Result<Option<(Record, Facts)>> {
    let r = facts::load(db, id)?;
    let f = r.facts(db)?;
    if target["audience"] != r.audience
        || r.withdrawn
        || !f.authorized
        || matches!(r.dispatch.as_deref(), Some("sent" | "unknown"))
        || target["object"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            != r.ceiling["office"]["epoch"].as_i64()
        || !r.visible(db, &r.audience)?
        || (route(db, &r, &f)? != Some(Route::Offline)
            && issuance::route(&r, &f) != Some(Route::Offline))
    {
        return Ok(None);
    }
    Ok(db.prepare("SELECT 1 FROM assignment_plans WHERE assignment_id=? AND purpose=? AND blocked_since_ms=?")?
        .exists(params![id,PURPOSE,target["version"].as_i64()])?.then_some((r,f)))
}

// Only a durable delivery to the original authorized human constitutes a
// notice. The event stream carries an invalidation, never the private goal.
pub(in crate::store::work) fn alerts(db: &Connection, audience: &str) -> Result<Value> {
    Ok(Value::Array(alerts_for(db, audience, None, 8)?))
}

pub(in crate::store::work::assignment) fn alerts_for(
    db: &Connection,
    audience: &str,
    assignment: Option<&str>,
    limit: usize,
) -> Result<Vec<Value>> {
    let mut stmt=db.prepare("SELECT o.assignment_id,o.target,o.dedup,s.item,o.receipt FROM assignment_outbox o
        JOIN assignments s ON s.id=o.assignment_id AND s.withdrawn_ms IS NULL
        JOIN assignment_revisions v ON v.assignment_id=s.id AND v.revision=s.revision
        JOIN chat_sessions c ON c.identity=s.audience AND c.session=v.authority->>'session'
        WHERE o.kind='notify' AND o.state='done' AND s.audience=?1 AND o.target->>'$.notify.audience'=?1
          AND (?3 IS NULL OR s.id=?3) AND o.receipt->>'inbox'=1 AND o.receipt->>'resolved_ms' IS NULL
          AND (o.target->>'$.notify.event'='manager_attention' OR
              (o.target->>'$.notify.event'='manager_offline' AND EXISTS(
              SELECT 1 FROM assignment_plans p WHERE p.assignment_id=o.assignment_id
              AND p.purpose=?2 AND o.target->>'$.notify.version'=p.blocked_since_ms)))
        ORDER BY o.target->>'$.notify.version' DESC,o.dedup")?;
    let mut rows = stmt.query(params![audience, PURPOSE, assignment])?;
    let mut alerts = vec![];
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let target = stored_json(row.get(1)?)?;
        let mut alert = if target["notify"]["event"] == "manager_attention" {
            let Some(alert) = attention::visible(db, &id, &target["notify"], now_ms())? else {
                continue;
            };
            alert
        } else if let Some((r, f)) = offline_record(db, &id, &target["notify"])? {
            json!({"assignment_ref":id,"revision":r.revision,
                "item":row.get::<_,i64>(3)?,
                "project":r.project,"manager":r.ceiling["office"]["agent"],"reason":"manager_offline",
                "operation_id":r.operation,"options":attention::options(&r,&f,"manager_offline")})
        } else {
            continue;
        };
        let receipt = stored_json(row.get(4)?)?;
        let ack = &receipt["manager_ack"];
        alert["notice_id"] = json!(row.get::<_, String>(2)?);
        alert["created_ms"] = receipt["delivered_ms"].clone();
        alert["kind"] = target["notify"]["event"].clone();
        alert["displayed_ms"] = Value::Null;
        alert["read_ms"] = Value::Null;
        // An outage may span several revisions of a brief. A previously
        // displayed version never supplies read authority for a new one.
        if ack["operation_id"] == alert["operation_id"] && ack["revision"] == alert["revision"] {
            alert["displayed_ms"] = ack["displayed_ms"].clone();
            alert["read_ms"] = ack["read_ms"].clone();
        }
        alerts.push(alert);
        if alerts.len() == limit {
            break;
        }
    }
    Ok(alerts)
}

// Executed in the same local human transaction as the authorization read.
// Keep the occurrence open until its actual cause has cleared.
pub(in crate::store::work::assignment) fn acknowledge(
    db: &Connection,
    audience: &str,
    req: &Value,
    stage: &str,
) -> Result<Value> {
    let id = field(req, "notice_id")?;
    let assignment = field(req, "assignment_ref")?;
    field(req, "operation_id")?;
    if !req["revision"].as_i64().is_some_and(|v| v > 0) {
        return invalid("invalid_notice_revision");
    }
    if db.is_autocommit() {
        return conflict("notice_ack_requires_transaction");
    }
    let mut alert = alerts_for(db, audience, Some(assignment), usize::MAX)?
        .into_iter()
        .find(|a| {
            a["notice_id"] == id
                && a["revision"] == req["revision"]
                && a["operation_id"] == req["operation_id"]
        })
        .ok_or_else(|| Error::Conflict("stale_notice".into()))?;
    if stage == "read_ms" && !alert["displayed_ms"].is_i64() {
        return conflict("notice_not_displayed");
    }
    if alert[stage].is_null() {
        alert[stage] = json!(now_ms());
        let ack = json!({"revision":alert["revision"],"operation_id":alert["operation_id"],
            "displayed_ms":alert["displayed_ms"],"read_ms":alert["read_ms"]});
        if db.execute("UPDATE assignment_outbox SET receipt=json_set(receipt,'$.manager_ack',json(?1))
            WHERE kind='notify' AND state='done' AND dedup=?2 AND assignment_id=?3
              AND target->>'$.notify.audience'=?4 AND target->>'$.notify.event' IN ('manager_attention','manager_offline')
              AND receipt->>'inbox'=1 AND receipt->>'resolved_ms' IS NULL",
              params![ack.to_string(), id, assignment,audience])?!=1 {
            return conflict("stale_notice");
        }
    }
    Ok(alert)
}

pub(in crate::store::work::assignment) fn project(
    db: &Connection,
    r: &Record,
    f: &Facts,
    entry: &mut Value,
) -> Result<()> {
    if !matches!(
        r.ceiling["capability"].as_str(),
        Some("manager_plan" | DISPATCH_V1 | CAPABILITY)
    ) {
        return Ok(());
    }
    if let Some(phase)=db.query_row("SELECT phase FROM assignment_hosts WHERE assignment_id=? AND purpose=? AND released_ms IS NULL",
        params![r.id,PURPOSE],|row|row.get::<_,String>(0)).optional()?{
        entry["host"]=json!(phase);
    }
    if r.withdrawn || r.order.is_some() {
        return Ok(());
    }
    let route = route(db, r, f)?;
    let Some((receipt, paused, failures, retry)) = db
        .query_row(
            "SELECT coalesce(a.receipt,'null'),p.paused,p.failures,p.retry_ms
        FROM assignment_plans p LEFT JOIN assignment_attempts a USING(attempt_id)
        WHERE p.assignment_id=? AND p.purpose=? AND p.revision=?",
            params![r.id, PURPOSE, r.revision],
            |row| {
                Ok((
                    stored_json(row.get(0)?)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(());
    };
    if receipt["questions"].is_array() && (f.question || f.question_closed)
        || receipt["proposal"].is_object() && (f.proposal.is_some() || f.staffing_done)
    {
        entry["assigned_to"] = receipt["manager"].clone();
        entry["handoff"] = receipt;
        // Keep the original attempt immutable. The projected reason follows
        // the same live evidence as the conversation and the assignment.
        entry["handoff"]["gap"] = entry["blocked"].clone();
    } else if receipt["accepted"] == true && !receipt["questions"].is_array() && route.is_some() {
        entry["state"] = json!("accepted_by_manager");
        entry["assigned_to"] = receipt["manager"].clone();
        entry["blocked"] = receipt["gap"].clone();
        entry["handoff"] = receipt;
    } else if route == Some(Route::Manager) {
        entry["state"] = json!(if paused {
            "planning_paused"
        } else {
            "awaiting_manager"
        });
        entry["blocked"] = json!(if paused { "no_progress" } else { "planning" });
        if failures > 0 {
            entry["retry_ms"] = json!(retry);
            entry["failures"] = json!(failures);
            entry["resume_by_revision"] = json!(paused);
        }
    }
    Ok(())
}
