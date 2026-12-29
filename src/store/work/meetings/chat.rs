//! Minimal, read-only inputs to a private review. Use the same roster,
//! authority, question and transition checks as the project meeting form.
use super::*;

#[cfg(test)]
pub(in crate::store::work) fn active_questions(db: &Connection, uid: &str) -> Result<Vec<Value>> {
    Ok(inspectable_meetings(db, uid)?
        .into_iter()
        .filter(|m| m["terminal"] != true)
        .collect())
}

pub(in crate::store::work) fn inspectable_meetings(
    db: &Connection,
    uid: &str,
) -> Result<Vec<Value>> {
    if !database::has_table(db, "requirement_meetings")? {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(
        "SELECT body FROM requirement_meetings
         WHERE uid=?1 AND phase <> 'CLOSED'
         ORDER BY created_ms, id",
    )?;
    let mut rows = stmt.query([uid])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let m: Meeting = decode(row.get(0)?)?;
        if m.phase == Cancelled && !m.is_reopenable_cancelled() {
            continue;
        }
        let failed_runs = m.failures();
        out.push(json!({
            "id": m.id,
            "goal": m.goal,
            "revision": m.revision,
            "meeting_revision": m.revision,
            "round": m.round,
            "topic": m.topic,
            "phase": m.phase,
            "terminal": m.terminal(),
            "reopenable": !m.terminal() || m.is_reopenable_cancelled(),
            "question": m.question,
            "stopped": m.stopped,
            "cancelled_for": m.cancelled_for,
            "failed_runs": failed_runs,
            "reconciliation":m.unconfirmed,
            "deadline_ms": m.deadline_ms,
            "next": m.next_step(),
            "next_responsible": m.responsible_actor(),
        }));
    }
    Ok(out)
}

pub(in crate::store::work) fn current_policy(db: &Connection, uid: &str) -> Result<Value> {
    Ok(json!(Policy::get(db, uid)?))
}

pub(in crate::store::work) fn meeting_summary(
    db: &Connection,
    uid: &str,
    id: &str,
) -> Result<Option<Value>> {
    if !database::has_table(db, "requirement_meetings")? {
        return Ok(None);
    }
    match Meeting::load(db, uid, id) {
        Ok(m) => Ok(Some(json!({
            "meeting_id": m.id,
            "phase": m.phase,
            "meeting_revision": m.revision,
            "question_id": m.question.question_id,
            "question_revision": m.question.revision,
            "stopped": m.stopped,
            "cancelled_for": m.cancelled_for,
            "redirect": m.redirect,
            "minutes": m.minutes,
            "next": m.next_step(),
            "next_responsible": m.responsible_actor(),
        }))),
        Err(Error::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn eligible_state_code(op: &str) -> &'static str {
    match op {
        "meeting.open" => "open_root_goal_with_2_plus_seats",
        "meeting.amend" => "open_non_terminal_meeting_matching_question_revision",
        "meeting.decide" => "open_meeting_with_invited_unanswered_question",
        "meeting.cancel" => "open_non_terminal_meeting",
        "meeting.retry" => "meeting_with_interrupted_attempt_or_stopped_review",
        "meeting.resume" => "preparing_or_exchange_with_restored_participant_runtimes",
        "meeting.reopen" => "open_or_unresolved_cancelled_meeting_replacing_frozen_roster",
        "meeting.takeover" => "open_stopped_or_unresolved_cancelled_meeting_without_final_minutes",
        "meeting.speak" => "open_non_terminal_meeting_matching_question_revision",
        "meeting.policy" => "active_or_paused_work_project",
        _ => "active_work_project",
    }
}

pub(in crate::store::work) fn review(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    input: &mut Value,
    installed: &[&str],
) -> Result<Value> {
    preview(db, p, b, input, Some(installed))
}

fn preview(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    input: &mut Value,
    installed: Option<&[&str]>,
) -> Result<Value> {
    let op = field(input, "action")?.to_owned();
    let uid = field(input, "expected_instance")?;
    if op == "meeting.policy" {
        let prior = Policy::get(db, uid)?;
        let next = Policy::input(&input["policy"])?;
        return Ok(json!({
            "action": op,
            "prior_policy": prior,
            "policy": next,
            "eligible": false,
            "project_paused": p.status == "paused" || b.dispatch.paused(),
            "eligible_state": eligible_state_code(&op),
            "after_phase": Value::Null,
            "after_next": "applies_to_subsequent_meetings",
            "next_responsible": {
                "role": "user",
                "agents": ["0"],
                "step": "applies_to_subsequent_meetings",
            },
        }));
    }

    let open = op == "meeting.open";
    let mut m = if open {
        Meeting::new(db, p, b, "0", input, None)?
    } else {
        Meeting::load(db, uid, field(input, "meeting_id")?)?
    };

    if !open {
        let allows_unresolved_cancelled =
            matches!(op.as_str(), "meeting.reopen" | "meeting.takeover");
        if allows_unresolved_cancelled {
            if m.phase == Closed || (m.phase == Cancelled && !m.is_reopenable_cancelled()) {
                return conflict("meeting_closed");
            }
        } else if m.terminal() {
            return conflict("meeting_closed");
        }
        if !m.terminal() && (!m.targets_match(b) || !m.valid_authority(db, b)?) {
            return conflict("meeting_changed");
        }
    }

    let mut review = m.preview(db, b, installed)?;
    if op == "meeting.resume" && review["can_open"] != true {
        return conflict("meeting_participant_unavailable");
    }
    review["names"] = json!(m.display_names);
    let gate = admission::Gate::load(db, &p.name, b)?;
    review["eligible"] = json!(gate.meeting(b, &m.goal, m.targets.keys()));
    review["active_dispatch"] = json!(gate.impact(|id| id == m.goal));
    review["project_paused"] = json!(p.status == "paused" || gate.paused());
    review["eligible_state"] = json!(eligible_state_code(&op));

    if open {
        review["after_phase"] = json!(m.phase);
        review["after_next"] = json!(m.next_step());
        review["next_responsible"] = m.responsible_actor();
        input["preview"] = review["preview"].clone();
    } else {
        let prior_failures = m.failures();
        review["prior"] = json!({
            "id": m.id,
            "revision": m.revision,
            "question": m.question,
            "phase": m.phase,
            "round": m.round,
            "stopped": m.stopped,
            "cancelled_for": m.cancelled_for,
            "failures": prior_failures,
            "reconciliation":m.unconfirmed,
        });
        // The caller runs the original edit under a rollback-only savepoint.
        // Only the final meeting request may publish an invitation or decision.
        let result = m.edit(db, p, b, input, "0", installed)?;
        if op == "meeting.decide" {
            review["selection"] = result["selection"].clone();
        }
        if op == "meeting.reopen" {
            let next = Meeting::load(db, uid, field(&result, "meeting_id")?)?;
            let mut rep = next.preview(db, b, installed)?;
            if rep["can_open"] != true {
                return conflict("meeting_participant_unavailable");
            }
            rep["names"] = json!(next.display_names);
            review["replacement"] = rep;
            review["after_phase"] = json!(next.phase);
            review["after_next"] = json!(next.next_step());
            review["next_responsible"] = next.responsible_actor();
        } else {
            if op == "meeting.takeover" {
                let releases_runnable = p.status == "active"
                    && m.targets.keys().any(|id| {
                        b.orders.iter().any(|o| {
                            &o.id == id
                                && o.state == "READY"
                                && b.blockers(o, p).is_empty()
                                && gate.order(b, o)
                        })
                    });
                review["eligible"] = json!(releases_runnable);
            }
            review["after_phase"] = json!(m.phase);
            review["after_next"] = json!(m.next_step());
            review["next_responsible"] = m.responsible_actor();
        }
    }
    Ok(review)
}

// The meeting policy is checked again by Meeting::new. Hosts see only
// metadata about meetings in which this exact appointment participates.
pub(in crate::store::work) fn manager_meetings(
    db: &Connection,
    uid: &str,
    manager: &Value,
) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT body FROM requirement_meetings WHERE uid=? AND phase<>'CLOSED'
        AND body->>'$.manager.agent'=? AND body->>'$.manager.epoch'=? ORDER BY created_ms,id",
    )?;
    let rows=stmt.query_map(params![uid,field(manager,"agent")?,manager["epoch"].as_i64()],|r|{
        let m=stored_json(r.get(0)?)?;
        Ok(json!({"meeting_id":m["id"],"goal":m["goal"],"revision":m["revision"],"phase":m["phase"],"round":m["round"]}))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(in crate::store::work) fn manager_proposal(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    input: &mut Value,
) -> Result<Value> {
    if input["action"] != "meeting.open" {
        return conflict("office_dispatch_not_authorized");
    }
    let review = preview(db, p, &mut b.clone(), input, None)?;
    if review["can_open"] != true {
        return conflict("meeting_participant_unavailable");
    }
    Ok(review)
}
