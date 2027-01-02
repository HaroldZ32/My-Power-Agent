//! Local human only. Listing, expansion and opening a destination each
//! recheck the original session. No model directory calls this projection.
use super::*;
use std::collections::BTreeMap;
mod arrangement;
pub(in crate::store::work) use arrangement::journal::{joint, request as arrangement_request};

const SELECT: &str = "SELECT a.id,a.item,a.created_ms,a.origin_turn
    FROM assignments a JOIN assignment_revisions v ON v.assignment_id=a.id AND v.revision=a.revision
    JOIN chat_sessions c ON c.identity=a.audience AND c.session=v.authority->>'session'
    JOIN dispatch_sources s ON s.id=a.source_id AND s.audience=c.identity AND s.session=a.authority->>'session'
       AND s.issuer=a.issuer AND s.device=a.device AND s.request=a.origin_turn AND s.sealed=1
    JOIN personal_turns t ON t.request_id=a.origin_turn AND t.identity=c.identity
       AND t.body->>'session'=s.session AND t.body->>'source'='local_human_composer'
    WHERE a.issuer='0' AND a.device='local' AND a.audience=?1 AND a.withdrawn_ms IS NULL";

const LANES: [&str; 4] = ["decision", "active", "review", "closed"];

fn optional(req: &Value, key: &str) -> Result<Option<String>> {
    if req[key].is_null() {
        return Ok(None);
    }
    opt(req, key)
}

fn requests(db: &Connection, r: &Record) -> Result<Vec<Value>> {
    // A manager's proposed roster owns a different operation. Use only the
    // latest linked draft and card, with the same checks as staffing::state.
    let staffing_card = match staffing::current_card(db, r)?.and_then(|card| card.id) {
        Some(id) if personal::current_manager_review(db, &id)? => Some(id),
        _ => None,
    };
    let mut q = db.prepare(
        "SELECT q.id,q.revision,q.kind,q.state FROM chat_requests q
        JOIN chat_sessions c ON c.session=q.session AND c.identity=q.identity
        WHERE q.identity=?1 AND q.body->>'assignment_ref'=?2 AND q.body->>'assignment_revision'=?3
          AND CASE WHEN q.body->>'manager_proposal'=1 THEN q.id=?7 ELSE
             (q.body->>'operation_id' IS NULL OR q.body->>'operation_id'=?4
             OR (q.body->>'operation_id'=?6 AND q.body->>'$.effect.assignment_operation'=?4)) END
          AND q.state IN ('pending','item_pending','deferred','item_deferred')
          AND q.expires_ms>?5 ORDER BY q.seq LIMIT 8",
    )?;
    let pending = q
        .query_map(
            params![
                r.audience,
                r.id,
                r.revision,
                r.operation,
                now_ms(),
                r.creation,
                staffing_card
            ],
            |row| {
                Ok(
                    json!({"id":row.get::<_,String>(0)?,"revision":row.get::<_,i64>(1)?,
            "kind":row.get::<_,String>(2)?,"state":row.get::<_,String>(3)?}),
                )
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(pending)
}

fn lane(state: &str, pending: bool, unknown: bool) -> &'static str {
    if pending || unknown {
        return "decision";
    }
    match state {
        "submitted" => "review",
        "accepted" | "cancelled" | "complete" | "registered" => "closed",
        "decision" | "reconcile" | "failed" | "unverified" | "needs_review" => "decision",
        _ => "active",
    }
}

// Only the public item leaves this module. Preview checks use the same
// record and facts as the authorized projection, even if a pause masks
// reconciliation in the displayed reason.
struct Matter {
    item: Value,
    record: Record,
    unknown: bool,
}

fn live_project(db: &Connection, r: &Record) -> Result<bool> {
    Ok(db
        .prepare(
            "SELECT 1 FROM project_instances i JOIN projects p ON p.name=i.project
            WHERE i.project=? AND i.uid=? AND p.status IN ('active','paused')",
        )?
        .exists(params![r.project, r.uid])?)
}

fn project_row(
    db: &Connection,
    audience: &str,
    row: &rusqlite::Row<'_>,
    cache: &mut execution::Page,
    alerts: &BTreeMap<String, Value>,
) -> Result<Option<Matter>> {
    let r = facts::load(db, &row.get::<_, String>(0)?)?;
    if !r.visible(db, audience)? {
        return Ok(None);
    }
    // A goal-only receipt may remain in private history even after a
    // project ends. Only present issued work with a live destination.
    if r.order.is_some() && !live_project(db, &r)? {
        return Ok(None);
    }
    let (base, next, unknown_effect) = project_with_step(db, &r, Projection::Matter)?;
    if base["authorized"] != true {
        return Ok(None);
    }
    let (execution, alert, pending) = if let Some(root) = &r.order {
        (cache.local(db, &r, root)?, Value::Null, vec![])
    } else {
        (
            Value::Null,
            alerts.get(&r.id).cloned().unwrap_or_default(),
            requests(db, &r)?,
        )
    };
    let state = if r.order.is_some() {
        execution["phase"]
            .as_str()
            .filter(|_| execution["order_version"].is_u64())
    } else {
        base["state"].as_str()
    }
    .unwrap_or("unverified");
    // The secretary's registration receipt also covers the short wait
    // before the consumer reserves a manager. Only record-only work is done.
    let state = match (state, next) {
        ("registered", Step::ReserveManager) => "dispatch_queued",
        _ => state,
    };
    let unknown = execution["needs_reconciliation"] == true || state == "reconcile";
    let verified = r.order.is_some() && state != "unverified";
    let revise = r.order.is_none()
        && state == "blocked"
        && !unknown
        && matches!(
            base["blocked"].as_str(),
            Some("invalid_write_scope" | "assignment_outcome_too_long")
        );
    let intervention = revise
        || r.order.is_none()
            && matches!(
                base["blocked"].as_str(),
                Some(
                    "project_required"
                        | "project_changed"
                        | "creation_stopped"
                        | "missing_leader"
                        | "manager_changed"
                        | "leader_changed"
                        | "manager_scope"
                        | "manager_required"
                        | "execution_required"
                        | "board_approval_required"
                        | "review_required"
                        | "direct_decision_required"
                        | "decision_expired"
                        | "source_unavailable"
                        | "conflicting_evidence"
                        | "staffing_stopped"
                        | "clarification_closed"
                        | "reconcile"
                )
            );
    let group = lane(
        state,
        intervention || !pending.is_empty() || alert.is_object(),
        unknown,
    );
    let mut actions = vec!["history"];
    if revise {
        actions.push("revise");
    }
    if verified {
        actions.push(if unknown {
            "inspect_run"
        } else if state == "submitted" {
            "review"
        } else {
            "open_order"
        });
    }
    if !pending.is_empty() {
        actions.push("open_request");
    }
    let reason = if alert.is_object() {
        &alert["reason"]
    } else if base["blocked"] == "pending_approval" && pending.is_empty() {
        &json!("approval_unavailable")
    } else if !verified && r.order.is_none() {
        &base["blocked"]
    } else {
        &Value::Null
    };
    let handler = if state == "unverified" || group == "closed" {
        Value::Null
    } else if matches!(group, "review" | "decision") {
        json!("human")
    } else if verified {
        json!("team")
    } else if state == "awaiting_manager_decision" || base["assigned_to"].is_string() {
        json!("manager")
    } else {
        json!("intake")
    };
    let mut item = json!({"assignment_ref":r.id,"revision":r.revision,"operation_id":r.operation,
        "item":row.get::<_,i64>(1)?,"created_ms":row.get::<_,i64>(2)?,"origin_turn":row.get::<_,String>(3)?,
        "summary":base["summary"],"truncated":base["truncated"],"project":base["project"],
        "state":state,"reason":reason,"lane":group,"handler":handler,"actions":actions,
        "pending":pending,"alert":alert,"execution":execution});
    if verified {
        item["target"] = json!({"project":r.project,"instance":r.uid,"order_id":r.order,
            "order_version":execution["order_version"]});
        if !r.directory_only() {
            item["assigned_to"] = base["assigned_to"].clone();
        }
    }
    if alert.is_object() {
        item["options"] = alert["options"].clone()
    }
    Ok(Some(Matter {
        item,
        record: r,
        unknown: unknown_effect,
    }))
}

// The personal header limits alerts to eight. A paged list needs the newest
// live occurrence per assignment, including items beyond those eight.
fn alert_index(
    db: &Connection,
    audience: &str,
    id: Option<&str>,
) -> Result<BTreeMap<String, Value>> {
    let mut index = BTreeMap::new();
    for alert in planning::alerts_for(db, audience, id, if id.is_some() { 1 } else { usize::MAX })?
    {
        index
            .entry(field(&alert, "assignment_ref")?.to_owned())
            .or_insert(alert);
    }
    Ok(index)
}

// Cursors contain only an already visible, opaque assignment ID. Never
// return global row numbers, hidden counts or an unfiltered lookahead.
fn list(db: &Connection, audience: &str, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "lane", "after"])?;
    let filter = optional(req, "lane")?;
    if filter.as_deref().is_some_and(|v| !LANES.contains(&v)) {
        return invalid("invalid_matter_lane");
    }
    let after = optional(req, "after")?;
    let mut started = after.is_none();
    let mut counts = json!({"decision":0,"active":0,"review":0,"closed":0});
    let mut items: Vec<Value> = vec![];
    let mut cursor = Value::Null;
    let mut cache = execution::Page::default();
    let alerts = alert_index(db, audience, None)?;
    let mut q = db.prepare(&format!("{SELECT} ORDER BY a.seq DESC"))?;
    let mut rows = q.query([audience])?;
    while let Some(row) = rows.next()? {
        let Some(Matter { item, .. }) = project_row(db, audience, row, &mut cache, &alerts)? else {
            continue;
        };
        let group = field(&item, "lane")?;
        counts[group] = json!(counts[group].as_u64().unwrap_or_default() + 1);
        if !started {
            started = item["assignment_ref"].as_str() == after.as_deref();
            continue;
        }
        if filter.as_deref().is_some_and(|g| g != group) {
            continue;
        }
        if items.len() < SIZE {
            items.push(item)
        } else {
            cursor = items[SIZE - 1]["assignment_ref"].clone()
        }
    }
    if !started {
        return Err(stale());
    }
    Ok(json!({"items":items,"cursor":cursor,"counts":counts}))
}

// Only milestones already bound to this receipt. Do not thread project
// reports, child IDs, free text or tool payloads into the private history.
fn history(db: &Connection, item: &Value, before: Option<i64>) -> Result<Value> {
    let mut q = db.prepare(
        "SELECT revision,kind,created_ms FROM assignment_revisions
        WHERE assignment_id=?1 AND revision<=?2 AND (?3 IS NULL OR revision<?3)
        ORDER BY revision DESC LIMIT 9",
    )?;
    let mut revisions: Vec<Value> = q
        .query_map(
            params![
                item["assignment_ref"].as_str(),
                item["revision"].as_i64(),
                before
            ],
            |row| {
                Ok(
                    json!({"revision":row.get::<_,i64>(0)?,"kind":row.get::<_,String>(1)?,
            "created_ms":row.get::<_,i64>(2)?}),
                )
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    let cursor = if revisions.len() > SIZE {
        revisions.truncate(SIZE);
        revisions[SIZE - 1]["revision"].clone()
    } else {
        Value::Null
    };
    let mut milestones = vec![];
    let target = &item["target"];
    if target.is_object() {
        let mut q=db.prepare("SELECT kind,created_ms FROM order_events
              WHERE uid=?1 AND order_id=?2 AND audience='human:0' AND created_ms>=?3
              AND kind IN ('root_submitted','root_failed','root_question','root_scope','root_reconcile')
              ORDER BY seq DESC LIMIT 8")?;
        milestones = q
            .query_map(
                params![
                    target["instance"].as_str(),
                    target["order_id"].as_str(),
                    item["execution"]["issued_ms"].as_i64()
                ],
                |row| Ok(json!({"kind":row.get::<_,String>(0)?,"created_ms":row.get::<_,i64>(1)?})),
            )?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(json!({"revisions":revisions,"before":cursor,"recent_events":milestones}))
}

fn one(db: &Connection, audience: &str, id: &str, cache: &mut execution::Page) -> Result<Matter> {
    let mut q = db.prepare(&format!("{SELECT} AND a.id=?2"))?;
    let mut rows = q.query(params![audience, id])?;
    let Some(row) = rows.next()? else {
        return not_found("matter_not_found");
    };
    let alerts = alert_index(db, audience, Some(id))?;
    project_row(db, audience, row, cache, &alerts)?
        .ok_or_else(|| Error::NotFound("matter_not_found".into()))
}

pub(in crate::store::work) fn request(
    db: &Connection,
    audience: &str,
    req: &Value,
) -> Result<Value> {
    if req["action"] == "personal.matters" {
        return list(db, audience, req);
    }
    models::check_fields(
        req,
        &[
            "action",
            "assignment_ref",
            "operation_id",
            "revision",
            "before",
            "notice_after",
            "arrangement_preview",
            "include_arrangement",
        ],
    )?;
    if let Some(include) = req.get("include_arrangement") {
        if !include.is_boolean() || req.get("arrangement_preview").is_some() {
            return invalid("invalid_arrangement");
        }
    }
    let id = field(req, "assignment_ref")?;
    field(req, "operation_id")?;
    if req["revision"].as_i64().is_none_or(|n| n < 1) {
        return invalid("invalid_assignment_reference");
    }
    let preview = req
        .get("arrangement_preview")
        .map(|spec| arrangement::Preview::parse(req, spec))
        .transpose()?;
    let mut cache = execution::Page::default();
    let mut anchor = one(db, audience, id, &mut cache)?;
    if anchor.item["revision"] != req["revision"]
        || anchor.item["operation_id"] != req["operation_id"]
    {
        return conflict("stale_matter");
    }
    let before = if !req["before"].is_null() {
        Some(
            req["before"]
                .as_i64()
                .filter(|n| *n > 1 && anchor.item["revision"].as_i64().is_some_and(|v| *n <= v))
                .ok_or_else(stale)?,
        )
    } else {
        None
    };
    if let Some(preview) = preview {
        anchor.item["arrangement_preview"] = preview.resolve(db, audience, &anchor, &mut cache)?;
    }
    let mut item = anchor.item;
    item["history"] = history(db, &item, before)?;
    let after = optional(req, "notice_after")?.unwrap_or_default();
    item["notices"] = inbox::scoped(db, audience, &after, false, Some(id))?;
    Ok(item)
}
