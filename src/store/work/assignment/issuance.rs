//! Eligibility for an ordinary manager decision. This module only freezes
//! a proposal. The shared root writer rechecks it against the same inputs.
use super::*;
use crate::store::dispatch::{Action, Binding};
use facts::Record;

pub(super) fn permitted(r: &Record, personnel: &Value) -> bool {
    let original = &r.authority["project"];
    dispatch_capable(&r.ceiling["capability"])
        && r.authority["capability"] == r.ceiling["capability"]
        && r.intent == Intent::Execute
        && (r.sources.is_empty() || r.bound_creation())
        && r.constraints["work_kind"].is_string()
        && r.constraints["route"] != "leader"
        && r.ceiling["office"]["agent"].is_string()
        && original["manager"] == r.ceiling["office"]["agent"]
        && original["manager_epoch"] == r.ceiling["office"]["epoch"]
        && (if r.needs_appointment {
            let proof = &personnel["appointments"];
            r.ceiling["capability"] == CAPABILITY
                && proof["assignment_ref"] == r.id
                && proof["assignment_revision"] == r.revision
                && proof["project_ref"] == original["project_ref"]
                && (proof["execution"]["choice"] == "execute"
                    || personnel["supplement"].is_object())
                && proof["execution"]["operation_id"] == r.operation
                && proof["leader"]["appointment"].is_string()
                && proof["leader"]["id"].is_string()
        } else {
            !r.bound_creation()
                && original["leader"].is_string()
                && original["appointment"].is_string()
        })
        && original["project_ref"] == json!(r.uid)
        && original["project"] == json!(r.project)
}

pub(super) fn route(r: &Record, f: &Facts) -> Option<Route> {
    let mut candidate = f.clone();
    if r.intent != Intent::Execute
        || !f.execution
        || !matches!(f.route, Route::Offline | Route::Manager)
    {
        return None;
    }
    candidate.route = Route::Manager;
    // Disclosure requires a local review of the frozen effect. No manager
    // host can see the proposal while that review is pending.
    candidate.review = false;
    if candidate.flight == InFlight::Dispatch {
        candidate.flight = InFlight::None;
    }
    (decide::decide(&candidate) == Step::ReserveManager).then_some(f.route)
}

fn stale() -> Error {
    Error::Conflict("assignment_dispatch_changed".into())
}

pub(super) fn binding(db: &Connection, r: &Record) -> Result<Binding> {
    db.query_row("SELECT a.bound_uid,a.source_id,a.item-1 FROM assignments a
        JOIN dispatch_call_items m ON m.source_id=a.source_id AND m.assignment_ref=a.id
         AND m.item=a.item AND m.operation_id=a.operation_id
        JOIN dispatch_sources s ON s.id=a.source_id AND s.request=a.origin_turn
        JOIN personal_turns p ON p.request_id=s.request AND p.identity=s.audience
        JOIN assignment_revisions first ON first.assignment_id=a.id AND first.revision=1
        JOIN assignment_revisions cur ON cur.assignment_id=a.id AND cur.revision=a.revision
        JOIN personal_turns t ON t.request_id=cur.turn AND t.identity=s.audience
        WHERE a.id=?1 AND a.bound_uid=?2 AND a.operation_id=?3 AND a.revision=?4 AND a.withdrawn_ms IS NULL
         AND m.protocol=3 AND m.op_kind='root' AND m.call_id IS NULL AND m.question_id IS NULL AND m.api_ref IS NULL
         AND s.sealed=1 AND s.issuer='0' AND s.device='local' AND a.audience=s.audience
         AND a.issuer=s.issuer AND a.device=s.device AND s.original=p.body->>'text'
         AND p.body->>'session'=s.session AND p.body->>'source'='local_human_composer'
         AND p.body->>'assignment_capability'=?5 AND first.authority=a.authority AND first.turn=s.request
         AND first.origin_node=?6 AND cur.origin_node=?6 AND first.item=a.item
         AND (cur.project_uid=a.bound_uid OR (?8 AND cur.project_uid IS NULL AND a.creation_operation IS NOT NULL))
         AND t.body->>'session'=cur.authority->>'session' AND t.body->>'source'='local_human_composer'
         AND t.body->>'assignment_capability' IN (?5,?7) AND t.body->>'dispatch_protocol'=2
         AND t.body->>'$.model.origin'='secretary' AND t.body->>'cancelling' IS NOT 1
         AND t.body->>'reason' IS NOT 'cancelled' AND p.body->>'reason' IS NOT 'cancelled'
         AND p.body->>'cancelling' IS NOT 1",
        params![r.id,r.uid,r.operation,r.revision,r.ceiling["capability"].as_str(),origin(db)?,CAPABILITY,r.bound_creation()],
        |row|Ok(Binding{uid:row.get(0)?,source:row.get(1)?,slot:row.get::<_,i64>(2)? as u64})).optional()?.ok_or_else(stale)
}

// Later revisions retain any original disclosure references. Recheck
// the recorded calls that preceded the proposal, including
// reads on a clarification leaf, at reservation, approval and issuance.
fn check_disclosures(db: &Connection, r: &Record) -> Result<()> {
    let frozen = r.ceiling["disclosures"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if frozen != r.reviews.as_slice() {
        return Err(stale());
    }
    if frozen.is_empty() {
        return Ok(());
    }
    let seen: i64 = db.query_row(
        "SELECT count(DISTINCT d.id) FROM assignment_revisions first
         JOIN personal_turns p ON p.request_id=first.turn AND p.identity=?1
         JOIN chat_calls c ON c.id=coalesce(first.call_id,first.authority->>'$.answer.call')
         JOIN json_each(first.review_refs) ref
         JOIN chat_calls d ON d.id=ref.value->>'call_id' AND d.session=c.session AND d.seq<c.seq
         JOIN personal_turns t ON t.request_id=d.turn AND t.identity=p.identity
         WHERE first.assignment_id=?2 AND first.revision=1 AND first.review_refs=?3
           AND p.body->>'review_required'=1 AND p.body->>'session'=c.session
           AND coalesce(t.body->>'parent_turn',t.request_id)=p.request_id
           AND t.body->>'session'=c.session AND ref.value->>'audience'=p.identity
           AND d.tool IN ('chat_lookup','chat_follow','assignment_read')
           AND d.result->>'state'='verified' AND d.result->>'call_id'=d.id
           AND ref.value->>'view'=CASE WHEN d.tool='chat_follow' THEN d.result->>'$.source.kind'
                                    ELSE d.result->>'$.source.view' END",
        params![r.audience, r.id, json!(frozen).to_string()],
        |row| row.get(0),
    )?;
    if seen as usize != frozen.len() {
        return Err(stale());
    }
    Ok(())
}

pub(super) fn proposal(db: &Connection, r: &Record, f: &Facts, b: &Binding) -> Result<Value> {
    check_disclosures(db, r)?;
    let mut args = r.constraints.clone();
    args.as_object_mut()
        .ok_or_else(stale)?
        .remove("restrictions");
    args["action"] = json!("create");
    args["item"] = json!(b.slot + 1);
    args["project_ref"] = json!(b.uid);
    args["outcome"] = match r.constraints["restrictions"].as_str() {
        Some(extra) => json!(format!("{}\n{}", r.goal, extra)),
        None => json!(r.goal),
    };
    let spec = action::assignment_item(args)?;
    if !spec.after.is_empty() && !approval::intended(r) {
        return Err(stale());
    }
    // Do not edit the immutable intake. Intersect its project grant with
    // the exact reviewed scope and verified first appointment for this issue.
    let mut entry = r.authority["project"].clone();
    let proof = &f.personnel["appointments"];
    if r.needs_appointment {
        if !f.execution
            || !f.staffing_done
            || !entry["leader"].is_null()
            || !entry["appointment"].is_null()
        {
            return Err(stale());
        }
        entry["leader"] = proof["leader"]["id"].clone();
        entry["appointment"] = proof["leader"]["appointment"].clone();
        entry["inbound"] = proof["grant"]["inbound"].clone();
        if r.bound_creation() && proof["grant"]["goal_only"] == true {
            entry["goal_only"] = json!(true);
        }
    }
    let mut limits = personal::assignment_limits(db, &r.id, r.revision, &entry, &spec)?;
    if r.needs_appointment {
        if limits["leader_identity"] != proof["leader"]["identity"] || !r.reviews.is_empty() {
            return Err(stale());
        }
        limits["appointment_consent"] = json!({"request":proof["request"],"review_id":proof["review_id"],
            "operation_id":proof["operation_id"],"draft_ref":proof["draft_ref"],"draft_revision":proof["draft_revision"],
            "receipt_digest":sha256_hex(&proof.to_string())});
        if let Some(extra) = f.personnel.get("supplement") {
            limits["appointment_consent"]["supplement"] = extra.clone();
        }
        limits["reviewed"] = json!(true);
    }
    limits["dispatch_protocol"] = json!(3);
    limits["assignment_ref"] = json!(r.id);
    limits["assignment_revision"] = json!(r.revision);
    limits["review_sources"] = json!(r.reviews);
    Ok(limits)
}

pub(super) fn retire(db: &Connection, r: &Record) -> Result<()> {
    // Retiring a known, ineffective attempt revokes authority. Loss of
    // the original host or cancellation of its turn must not prevent it.
    // Still require the exact sealed assignment, item and operation. The
    // item writer separately excludes unknown results and existing roots.
    let b = db
        .query_row(
            "SELECT a.bound_uid,a.source_id,a.item-1 FROM assignments a
        JOIN dispatch_call_items m ON m.assignment_ref=a.id AND m.source_id=a.source_id
          AND m.item=a.item AND m.operation_id=a.operation_id AND m.protocol=3 AND m.op_kind='root'
        JOIN dispatch_sources s ON s.id=a.source_id AND s.sealed=1 AND s.request=a.origin_turn
          AND s.issuer=a.issuer AND s.device=a.device AND s.audience=a.audience
        WHERE a.id=? AND a.revision=? AND a.operation_id=? AND a.bound_uid=?
          AND a.withdrawn_ms IS NULL AND a.issuer='0' AND a.device='local'",
            params![r.id, r.revision, r.operation, r.uid],
            |row| {
                Ok(Binding {
                    uid: row.get(0)?,
                    source: row.get(1)?,
                    slot: row.get::<_, i64>(2)? as u64,
                })
            },
        )
        .optional()?
        .ok_or_else(stale)?;
    b.item()
        .retire_assignment(db, &r.id, r.revision, &r.operation)
}

// A replay may reference the original open decision, never recreate it
// or describe a decided, expired or superseded card as awaiting approval.
pub(super) fn pending_review(db: &Connection, r: &Record) -> Result<Option<Value>> {
    Ok(db.query_row(
        "SELECT id, revision FROM chat_requests WHERE kind='plan' AND identity=?1
         AND body->>'assignment_ref'=?2 AND body->>'assignment_revision'=?3 AND body->>'operation_id'=?4
         AND body->>'manager_attempt' IS NOT NULL AND decision IS NULL
         AND state IN ('item_pending','item_deferred') AND expires_ms>?5",
        params![r.audience,r.id,r.revision,r.operation,now_ms()],
        |row| Ok(json!({"state":"needs_review","request":row.get::<_,String>(0)?,
            "revision":row.get::<_,i64>(1)?,"operation_id":r.operation})),
    ).optional()?)
}

// This path can only freeze an existing-team proposal and its local
// decision. No host is contacted. The manager cannot read the proposal
// until the approval transaction has revalidated that exact reservation.
pub(super) fn review_intake(db: &Connection, r: &Record) -> Result<Value> {
    if r.revision != 1
        || r.needs_appointment
        || r.reviews.is_empty()
        || !advance(db, r, &r.facts(db)?)?
    {
        return conflict("review_required");
    }
    pending_review(db, r)?.ok_or_else(stale)
}

// Never reserve, disclose or issue from this read path. Proposals under
// review keep the host turn open for its answer and the pending decision.
pub(in crate::store::work) fn handoff_receipt(
    db: &Connection,
    result: &Value,
) -> Result<Option<String>> {
    let items = result["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(result));
    let mut lines = Vec::new();
    for item in items {
        if item["state"] != "registered" || !item["review"].is_null() {
            return Ok(None);
        }
        let r = facts::load(db, field(item, "assignment_ref")?)?;
        if item["revision"] != r.revision
            || item["operation_id"] != r.operation
            || r.dispatch.is_some()
            || !r.reviews.is_empty()
        {
            return Ok(None);
        }
        let Some((_, limits)) = eligible(db, &r, &r.facts(db)?)? else {
            return Ok(None);
        };
        if limits["create"]["review"] == "before_dispatch" {
            return Ok(None);
        }
        let Some(name) = r.project.as_deref() else {
            return Ok(None);
        };
        lines.push(format!("{} · {} · {}", item["item"], name, r.id));
    }
    let status = "已登记，待总经理决定 · Registered, awaiting manager decision";
    Ok((!lines.is_empty()).then(|| format!("{status}\n{}", lines.join("\n"))))
}

fn eligible(db: &Connection, r: &Record, f: &Facts) -> Result<Option<(Binding, Value)>> {
    if route(r, f) != Some(Route::Manager) || f.flight != InFlight::None {
        return Ok(None);
    }
    let b = binding(db, r)?;
    match proposal(db, r, f, &b) {
        Ok(limits) => Ok(Some((b, limits))),
        Err(Error::Conflict(_) | Error::Request(_) | Error::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn advance(db: &Connection, r: &Record, f: &Facts) -> Result<bool> {
    let Some((b, limits)) = eligible(db, r, f)? else {
        return Ok(false);
    };
    let attempt = mint_random_hex(16)?;
    if !b
        .item()
        .reserve_assignment(db, &r.operation, &limits, &attempt)?
    {
        return Ok(false);
    }
    planning::restored(db, &r.id)?;
    if limits["reviewed"] != true
        && (!r.reviews.is_empty() || limits["create"]["review"] == "before_dispatch")
    {
        personal::assignment_review(db, &r.operation, &limits)?;
    }
    Ok(true)
}

pub(in crate::store::work) fn validate(
    db: &Connection,
    op: &str,
    saved: &Value,
    issuing: bool,
) -> Result<()> {
    if saved["assignment_direct_format"] == crate::secretary::ASSIGNMENT_DIRECT_FORMAT {
        if !issuing {
            return Err(stale());
        }
        return approval::validate(db, op, saved);
    }
    let r = facts::load(db, field(saved, "assignment_ref")?)?;
    let f = r.facts(db)?;
    if r.operation != op
        || saved["assignment_revision"] != r.revision
        || f.question
        || f.unknown
        || !matches!(
            r.dispatch.as_deref(),
            Some("reserved" | "sent" | "completed")
        )
    {
        return Err(stale());
    }
    if f.paused {
        return conflict("manager_project_paused");
    }
    match route(&r, &f) {
        Some(Route::Manager) => (),
        Some(Route::Offline) => return conflict("manager_offline"),
        _ => return Err(stale()),
    }
    let b = binding(db, &r)?;
    let mut live = proposal(db, &r, &f, &b)?;
    if live["manager_version"] != saved["manager_version"] {
        let service = secretary::Service::load(db)?;
        if live["manager_version"] != service.version()
            || !service.preserves_assignment(
                field(&live, "project")?,
                &b.uid,
                saved["manager_version"].as_i64().ok_or_else(stale)?,
            )
        {
            return Err(stale());
        }
        // Keep the original ticket and approval digest. Only the checked
        // service version can differ. Every other live field must match.
        live["manager_version"] = saved["manager_version"].clone();
    }
    let manager = b.item().lookup(db, Action::Manager)?.ok_or_else(stale)?;
    if manager.operation != op || b.item().lookup(db, Action::Root)?.is_some() {
        return Err(stale());
    }
    if live["reviewed"] == true {
        // The first-appointment choice was itself a review of this effect.
        // Equality below includes the exact approval and every seat receipt.
        if saved["reviewed"] != true || !live["appointment_consent"].is_object() {
            return Err(stale());
        }
    } else if saved["reviewed"] == true {
        personal::assignment_approved(db, op, &manager.attempt, &live)?;
        live["reviewed"] = json!(true);
    } else if !r.reviews.is_empty() || saved["create"]["review"] == "before_dispatch" {
        return conflict("manager_review_pending");
    }
    if live != *saved {
        return Err(stale());
    }
    if issuing {
        let reply = manager.receipt.ok_or_else(stale)?;
        if manager.state != "completed"
            || reply["ticket"]["assignment_ref"] != r.id
            || reply["ticket"]["assignment_revision"] != r.revision
            || reply["ticket"]["attempt"] != manager.attempt
            || reply["submission"]["operation_id"] != op
            || reply["submission"]["assignee_ref"] != reply["ticket"]["assignee_ref"]
            || !(reply["submission"]["recommendation"] == "as_requested"
                || reply["submission"]["recommendation"] == "needs_review"
                    && saved["reviewed"] == true)
        {
            return Err(stale());
        }
        personal::manager_queue::validate_approval(db, op, &manager.attempt, &reply)?;
    }
    Ok(())
}

pub(super) fn project(
    db: &Connection,
    r: &Record,
    f: &Facts,
    out: &mut Value,
    include_progress: bool,
) -> Result<()> {
    if r.withdrawn {
        return Ok(());
    }
    if let Some(order) = r.order.as_ref() {
        // This is the recipient and route at issuance. A later appointment
        // cannot change either, even when the live roster is unavailable.
        let (member, leader, route) = db.query_row(
            "SELECT o.constraints_json->>'$.resolved_assignee.agent',o.constraints_json->>'leader',
             CASE WHEN json_type(o.constraints_json,'$.manager')='text'
                       AND o.constraints_json->>'direct_approval' IS NULL THEN 'manager'
                  WHEN o.constraints_json->>'manager' IS NULL
                       AND o.constraints_json->>'reviewed'=1
                       AND json_type(o.constraints_json,'$.direct_approval.id')='text' THEN 'secretary_direct' END
            FROM order_dispatch o JOIN assignments a ON o.source=a.source_id AND o.slot=a.item-1
            WHERE a.id=? AND o.uid=a.bound_uid AND o.order_id=? AND o.constraints_json->>'assignment_ref'=a.id
             AND o.constraints_json->>'assignment_revision'=a.revision",
            params![r.id,order], |row| Ok((row.get::<_,Option<String>>(0)?,
                row.get::<_,Option<String>>(1)?,row.get::<_,Option<String>>(2)?)))
            .optional()?.unwrap_or_default();
        let owner = member.as_ref().or(leader.as_ref());
        // The local matters page uses its own cached, verified board.
        if include_progress
            && owner.is_some()
            && f.authorized
            && f.project == decide::Binding::Bound
        {
            out["issued_via"] = json!(route);
            out["assigned_role_at_issue"] = json!(if member.is_some() {
                "project_member"
            } else {
                "project_leader"
            });
            out["claimed"] = json!(db
                .prepare(
                    "SELECT 1 FROM order_attempts a JOIN work_runs w
                ON w.id=a.run AND w.owner=a.owner AND w.order_id=a.order_id
                JOIN project_instances p ON p.project=w.project AND p.uid=a.uid
                WHERE a.uid=? AND a.order_id=? AND w.project=?"
                )?
                .exists(params![r.uid, order, r.project])?);
            if let (Some(name), Some(uid)) = (&r.project, &r.uid) {
                if !r.directory_only() && secretary::report_access(db, name, uid)? {
                    if let Some(p) = Store::query_project(db, name)?
                        .filter(|p| matches!(p.status.as_str(), "active" | "paused"))
                    {
                        let board = Board::load(db, &p)?;
                        if let Some(root) = board
                            .orders
                            .iter()
                            .find(|o| o.id == *order && o.parent.is_none())
                        {
                            out["progress"] =
                                secretary::overview::order_progress(db, &p, &board, root)?;
                        }
                    }
                }
            }
        }
        out["assigned_to"] = json!(owner);
        return Ok(());
    }
    if approval::intended(r) {
        return approval::project(db, r, f, out);
    }
    if !f.execution {
        return Ok(());
    }
    let slot=db.query_row("SELECT t.state,EXISTS(SELECT 1 FROM chat_requests q WHERE q.body->>'manager_attempt'=t.attempt
         AND q.body->>'assignment_ref'=?1 AND q.body->>'assignment_revision'=?2 AND q.state IN ('item_pending','item_deferred'))
        FROM dispatch_actions d JOIN dispatch_attempts t USING(action,operation,attempt)
        JOIN dispatch_items i USING(uid,source,slot)
        WHERE d.operation=?3 AND d.action='manager' AND i.constraints_json->>'assignment_ref'=?1
          AND i.constraints_json->>'assignment_revision'=?2",
        params![r.id,r.revision,r.operation],|row|Ok((row.get::<_,String>(0)?,row.get::<_,bool>(1)?))).optional()?;
    if let Some((state, pending)) = slot {
        if pending {
            out["state"] = json!("needs_review");
            out["blocked"] = json!("pending_approval");
        } else if matches!(state.as_str(), "cancelled" | "completed" | "unsent") {
            out["state"] = json!("blocked");
            out["blocked"] = json!("decision_expired");
        } else if matches!(state.as_str(), "reserved" | "sent")
            && f.authorized
            && !f.paused
            && !f.manager_changed
            && !f.leader_changed
        {
            out["state"] = json!("awaiting_manager_decision");
            out["blocked"] = json!(if f.route == Route::Offline {
                "manager_offline"
            } else {
                "dispatch_reserved"
            });
        }
    } else if decide::decide(f) == Step::ReserveManager {
        if let Some(reason) = command::input_blocker(db, r) {
            out["state"] = json!("blocked");
            out["blocked"] = json!(reason);
        } else {
            out["state"] = json!("registered");
        }
    }
    Ok(())
}
