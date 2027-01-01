//! Cross-check recorded decisions against immutable execution evidence. Historical
//! appointments remain distinct from today's occupants of the same seats.
use super::*;
use std::collections::BTreeSet;

pub(super) fn unsettled(r: &Value) -> bool {
    r["unconfirmed"] == 1
        || r["steps_match"] == false
        || r["has_steps"] == true && r["state"] != "done" && r["accounted_by"].is_null()
}

// Keep raw step bodies inside the comparison. Returning only the verdict
// prevents paths, profile details and imported content leaking into reports.
fn verify_steps(db: &Connection, audit: &mut Value) -> Result<()> {
    let mut steps = BTreeSet::new();
    for step in list(audit, "steps") {
        if step["step"] != "manager_result" {
            steps.insert(key(step, "request")?.to_owned());
        }
    }
    let Some(reviews) = audit["reviews"].as_array_mut() else {
        return Ok(());
    };
    if reviews.is_empty()
        || steps.is_empty() && reviews.iter().all(|r| r["completed_count"].is_null())
    {
        return Ok(());
    }
    let supported = has_table(db, "chat_plan_steps")?;
    let mut bodies =
        db.prepare("SELECT receipt->'completed',body->>'format' FROM chat_requests WHERE id=?")?;
    let mut replacements = BTreeMap::new();
    for r in &mut *reviews {
        let id = key(r, "request")?;
        if !steps.contains(id) && r["completed_count"].is_null() {
            continue;
        }
        let (completed, format) = bodies.query_row([id], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })?;
        let completed: Value = serde_json::from_str(completed.as_deref().unwrap_or("null"))?;
        let has_steps = steps.contains(id) || completed.as_array().is_some_and(|a| !a.is_empty());
        let matches = supported && crate::store::Store::plan_steps_match(db, id, &completed)?;
        r["has_steps"] = json!(has_steps);
        r["steps_match"] = json!(matches);
        // For this format only, plan_steps_match uses staffing_history::facts.
        // It rebuilds the ordered steps and verifies each source, the common
        // operation, identity, turn, draft and the saved re-preview controls.
        if matches
            && format.as_deref() == Some(crate::secretary::staffing_protocol::FORMAT)
            && r["tool"] == "chat_staffing"
            && approved(r)
        {
            let current = key(r, "request")?;
            let revision = r["draft_revision"].as_i64().unwrap_or_default();
            let sources = completed
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|step| step["request"].as_str())
                .filter(|old| *old != current)
                .collect::<BTreeSet<_>>();
            for prior in sources {
                // More than one completed replacement requires reconciliation.
                replacements
                    .entry(prior.to_owned())
                    .and_modify(|v| *v = None)
                    .or_insert_with(|| Some((current.to_owned(), revision)));
            }
        }
    }
    for r in reviews {
        if r["state"] == "obsolete"
            && r["steps_match"] == true
            && r["has_steps"] == true
            && r["unconfirmed"] != 1
            && bound_approval(r)
        {
            if let Some(Some((replacement, revision))) = replacements.get(key(r, "request")?) {
                if r["draft_revision"]
                    .as_i64()
                    .is_some_and(|old| old < *revision)
                {
                    r["accounted_by"] = json!(replacement);
                }
            }
        }
    }
    Ok(())
}

// An acknowledged handoff stays on the original ticket even if the same
// operation now has another manager attempt or a direct replacement.
fn handoff_matches(
    r: &Value,
    body: &Value,
    decision: &Value,
    attempt: &Value,
    slot: Option<&Value>,
) -> bool {
    let effect = &body["effect"];
    if body["manager_attempt"].is_null() {
        return r["tool"] == "chat_goal" && r["assignment"].is_null() && attempt["current"] == 1;
    }
    if body["manager_attempt"] != attempt["attempt"]
        || effect["attempt"] != attempt["attempt"]
        || effect["manager_state"] != "reserved"
        || attempt["uid"] != r["uid"]
    {
        return false;
    }
    if r["assignment"].is_null() {
        return r["tool"] == "chat_goal" && attempt["current"] == 1;
    }
    let fmt = crate::secretary::ASSIGNMENT_REVIEW_FORMAT;
    if r["tool"] != "assignment_create"
        || effect["assignment_format"] != fmt
        || decision["presented_format"] != fmt
        || decision["review_id"] != r["review"]
        || effect["assignment_ref"] != r["assignment"]
        || effect["assignment_revision"] != r["assignment_revision"]
        || r["review"]
            != crate::store::sha256_hex(
                &json!([r["operation"], effect, body["limits"]]).to_string(),
            )
    {
        return false;
    }
    let Some(s) = slot else {
        return false;
    };
    if attempt["current"] == 1 && attempt["prior_protocol"].is_null() {
        return s["assignment"] == r["assignment"]
            && s["revision"] == r["assignment_revision"]
            && s["reviewed"] == 1;
    }
    attempt["state"] == "cancelled"
        && attempt["prior_protocol"] == 3
        && attempt["prior_assignment"] == r["assignment"]
        && attempt["prior_uid"] == r["uid"]
        && attempt["prior_reviewed"] == 1
        && attempt["prior_revision"] == r["assignment_revision"]
        && matches!((attempt["prior_revision"].as_i64(),s["revision"].as_i64()),
            (Some(old),Some(next)) if old>0 && old<next)
}

// A plan can be closed while the action it authorized is still pending.
// A supplementary consent has no order of its own. A goal approval can
// instead carry the actual creation receipt, including the new order state.
fn verify_outcomes(db: &Connection, audit: &mut Value) -> Result<()> {
    let mut approvals = audit["reviews"].take();
    let attempts = list(audit, "attempts")
        .iter()
        .filter(|a| a["current"] == 1)
        .map(|a| Ok(((key(a, "operation")?, key(a, "action")?), a)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let managers = list(audit, "attempts")
        .iter()
        .filter(|a| a["action"] == "manager")
        .map(|a| Ok(((key(a, "operation")?, key(a, "attempt")?), a)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let slots = list(audit, "slots")
        .iter()
        .filter_map(|s| s["operation"].as_str().map(|op| (op, s)))
        .collect::<BTreeMap<_, _>>();
    for r in approvals.as_array_mut().into_iter().flatten() {
        if r["state"] != "done"
            || r["decision"] != "approve"
            || r["receipt"] != 1
            || !matches!(
                r["tool"].as_str(),
                Some("assignment_revise" | "assignment_create" | "chat_goal")
            )
        {
            continue;
        }
        let (body, decision, receipt) = db
            .prepare_cached("SELECT body,decision,receipt FROM chat_requests WHERE id=?")?
            .query_row([key(r, "request")?], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
        let body: Value = serde_json::from_str(&body)?;
        let decision: Value = serde_json::from_str(&decision)?;
        let receipt: Value = serde_json::from_str(&receipt)?;
        let effect = &body["effect"];
        let op = r["operation"].as_str().unwrap_or_default();
        let valid = if effect["kind"] == "execution_review" {
            let fmt = crate::secretary::SUPPLEMENT_REVIEW_FORMAT;
            r["tool"] == "assignment_revise"
                && effect["assignment_format"] == fmt
                && decision["presented_format"] == fmt
                && decision["review_id"] == r["review"]
                && receipt["review_id"] == r["review"]
                && receipt["request"] == r["request"]
                && receipt["state"] == "execution_authorized"
                && receipt["claimed"] == false
                && r["assignment"].is_string()
                && r["assignment_revision"].is_i64()
                && [&receipt, effect].iter().all(|v| {
                    v["operation_id"] == op
                        && v["assignment_ref"] == r["assignment"]
                        && v["assignment_revision"] == r["assignment_revision"]
                })
        } else if effect["kind"] == "goal"
            && effect["action"] == "create"
            && body["dispatch_protocol"] == 2
        {
            let manager = match body["manager_attempt"].as_str() {
                Some(id) => managers.get(&(op, id)),
                None => attempts.get(&(op, "manager")),
            };
            let root = attempts.get(&(op, "root"));
            receipt["operation_id"] == op
                && !op.is_empty()
                && match receipt["state"].as_str() {
                    Some("dispatched_to_manager") => {
                        r["direct"] != 1
                            && receipt["goal"].is_null()
                            && manager.is_some_and(|m| {
                                handoff_matches(r, &body, &decision, m, slots.get(op).copied())
                            })
                    }
                    Some("blocked") => {
                        receipt["goal"].is_null()
                            && receipt["reason"] == "waiting_for_dependency"
                            && [&body["limits"]["create"]["after"], &body["limits"]["after"]]
                                .iter()
                                .any(|a| a.as_array().is_some_and(|items| !items.is_empty()))
                    }
                    Some(_) => root.is_some_and(|a| {
                        a["state"] == "completed"
                            && a["receipt_operation"] == op
                            && a["receipt_state"] == receipt["state"]
                            && a["receipt_version"] == receipt["version"]
                            && a["receipt_uid"] == receipt["project_ref"]
                            && receipt["project_ref"] == r["uid"]
                            && receipt["goal"].is_string()
                            && a["order_id"] == receipt["goal"]
                    }),
                    None => false,
                }
        } else {
            r["tool"] == "chat_goal" && r["receipt_state"] == r["state"]
        };
        r["outcome_matches"] = json!(valid);
    }
    audit["reviews"] = approvals;
    Ok(())
}

pub(super) fn approved(r: &Value) -> bool {
    !unsettled(r) && r["state"] == "done" && bound_approval(r)
}

fn bound_approval(r: &Value) -> bool {
    r["decision"] == "approve"
        && r["receipt"] == 1
        && r["request"].as_str().is_some_and(|id| !id.is_empty())
        && r["revision"].as_i64().is_some_and(|n| n > 0)
        && r["outcome_matches"].as_bool().unwrap_or(r["receipt_state"] == r["state"])
        && r["decision_id"] == r["request"]
        && r["decision_revision"] == r["revision"]
        && r["receipt_id"] == r["request"]
        && r["receipt_revision"] == r["revision"]
        && r["review"].as_str().is_some_and(|id| !id.is_empty())
        // Depending on the tool, the approval is bound on the decision,
        // the receipt, or both. A conflicting second reference is never OK.
        && (!r["decision_review"].is_null() || !r["receipt_review"].is_null())
        && (r["decision_review"].is_null() || r["decision_review"] == r["review"])
        && (r["receipt_review"].is_null() || r["receipt_review"] == r["review"])
}

fn appointments(db: &Connection) -> Result<Vec<Value>> {
    if !has_table(db, "assignments")? || !has_table(db, "chat_plan_steps")? {
        return Ok(vec![]);
    }
    // The digest is computed over the original proof, including elements
    // that should never be serialized in the offline report.
    let mut query = db.prepare(
        "SELECT t.request,t.body->'$.appointments',q.decision->'$.approved_seats'
       FROM chat_plan_steps t LEFT JOIN chat_requests q ON t.request=q.id
       WHERE t.step='team' AND json_type(t.body,'$.appointments')='object'
       ORDER BY t.request",
    )?;
    let mut cursor = query.query([])?;
    let mut teams = Vec::new();
    while let Some(row) = cursor.next()? {
        let request: String = row.get(0)?;
        let p: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
        let approved: Value = serde_json::from_str(
            &row.get::<_, Option<String>>(2)?
                .unwrap_or_else(|| "null".into()),
        )?;
        let seats = list(&p, "seats")
            .iter()
            .map(|s| {
                json!({"seat":s["seat_ref"],"agent":s["id"],"role":s["role"],
                "appointment":s["appointment"],"profile":s["profile"]["profile_id"],
                "profile_revision":s["profile"]["revision"]})
            })
            .collect::<Vec<_>>();
        let refs = seats
            .iter()
            .filter_map(|s| s["seat"].as_str())
            .collect::<BTreeSet<_>>();
        let selected = approved.as_array().map(Vec::as_slice).unwrap_or_default();
        let matching = !seats.is_empty()
            && refs.len() == seats.len()
            && refs.len() == selected.len()
            && refs == selected.iter().filter_map(Value::as_str).collect();
        teams.push(
            json!({"request":request,"same_request":p["request"]==request,
             "digest":crate::store::sha256_hex(&p.to_string()),"seats":seats,
             "selected":matching,"uid":p["project_ref"],"review":p["review_id"],
             "assignment":p["assignment_ref"],"revision":p["assignment_revision"],
             "draft":p["draft_ref"],"draft_revision":p["draft_revision"],
             "staffing":p["operation_id"],"operation":p["execution"]["operation_id"],
             "choice":p["execution"]["choice"]}),
        );
    }
    Ok(teams)
}

fn matches_team(s: &Value, r: &Value, t: &Value) -> bool {
    approved(r)
        && s["approval"] == r["request"]
        && t["same_request"] == true
        && t["selected"] == true
        && r["operation"] == s["staffing_operation"]
        && t["staffing"] == r["operation"]
        && r["review"] == s["appointment_review"]
        && t["review"] == r["review"]
        && r["assignment_revision"] == s["revision"]
        && t["revision"] == s["revision"]
        && r["assignment"] == s["assignment"]
        && t["assignment"] == s["assignment"]
        && r["uid"] == s["uid"]
        && t["uid"] == s["uid"]
        && t["operation"] == s["operation"]
        && s["appointment_digest"] == t["digest"]
        && ["draft", "draft_revision"]
            .iter()
            .all(|k| r[*k] == t[*k] && s[*k] == t[*k])
}

pub(super) fn bind(db: &Connection, audit: &mut Value) -> Result<()> {
    verify_outcomes(db, audit)?;
    verify_steps(db, audit)?;
    audit["appointments"] = Value::Array(appointments(db)?);
    // Keep the immutable slot projection separate while indexing the parent
    // reviews and team steps. Linear scans per issued root would be quadratic.
    let mut slots = audit["slots"].take();
    let by_request = |name| {
        list(audit, name)
            .iter()
            .filter_map(|r| r["request"].as_str().map(|id| (id, r)))
            .collect::<BTreeMap<_, _>>()
    };
    let reviews = by_request("reviews");
    let teams = by_request("appointments");
    for s in slots.as_array_mut().into_iter().flatten() {
        if let Some(id) = s["approval"].as_str() {
            let ok = reviews.get(id).zip(teams.get(id)).is_some_and(|(r, t)| {
                if !matches_team(s, r, t) {
                    return false;
                }
                if let Some(extra) = s["supplement"].as_str() {
                    reviews.get(extra).is_some_and(|q| {
                        approved(q)
                            && matches!(
                                t["choice"].as_str(),
                                Some("team_only" | "record" | "defer")
                            )
                            && q["tool"] == "assignment_revise"
                            && q["review"] == s["supplement_review"]
                            && q["assignment"] == s["assignment"]
                            && q["assignment_revision"] == s["revision"]
                            && q["operation"] == s["operation"]
                            && q["receipt_state"] == "execution_authorized"
                    })
                } else {
                    t["choice"] == "execute"
                }
            });
            s["appointment_bound"] = json!(ok);
        }
    }
    audit["slots"] = slots;
    Ok(())
}
