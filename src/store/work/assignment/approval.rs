//! One reviewed direct root for an authenticated assignment. An office with
//! no active host is still an occupied office.
use super::*;
use crate::secretary::ASSIGNMENT_DIRECT_FORMAT as FORMAT;
use crate::store::dispatch::{Action, Binding as Slot};
use facts::Record;
use personal::direct_review;

fn stale() -> Error {
    Error::Conflict("stale_assignment_direct_review".into())
}

fn bypass(r: &Record) -> bool {
    r.constraints["route"] == "leader"
        && r.constraints["override_manager"] == true
        && r.constraints["override_source"].is_string()
}

pub(super) fn check_input(t: &Value, r: &Record) -> Result<()> {
    let limits = &r.constraints;
    let has_deps = limits["after"].as_array().is_some_and(|v| !v.is_empty());
    let override_requested =
        limits.get("override_manager").is_some() || limits.get("override_source").is_some();
    if !override_requested && !has_deps {
        return Ok(());
    }
    if t["assignment_direct_format"] != FORMAT
        || r.authority["assignment_direct_format"] != FORMAT
        || r.intent != Intent::Execute
        || !r.sources.is_empty()
        || r.needs_appointment
        || t["source"] != "local_human_composer"
        || t["model"]["origin"] != "secretary"
        || !t["resume_id"].is_null()
        || !t["parent_turn"].is_null()
        || t["assignment_office"] != r.authority["office"]
        || t["review_required"] == true
        || ["review_sources", "local_sources"]
            .iter()
            .any(|k| t[*k].as_array().is_some_and(|v| !v.is_empty()))
        || (override_requested
            && (!bypass(r)
                || limits["override_source"] != t["request_id"]
                || !r.authority["office"]["agent"].is_string()
                || r.authority["project"]["manager"] != r.authority["office"]["agent"]
                || r.authority["project"]["manager_epoch"] != r.authority["office"]["epoch"]))
        || (!override_requested && r.authority["office"]["agent"].is_string())
    {
        return conflict("manager_override_requires_human_source");
    }
    Ok(())
}

pub(super) fn intended(r: &Record) -> bool {
    let office = &r.ceiling["office"];
    let project = &r.authority["project"];
    r.ceiling["assignment_direct_format"] == FORMAT
        && r.authority["assignment_direct_format"] == FORMAT
        && r.intent == Intent::Execute
        && !r.needs_appointment
        && !r.bound_creation()
        && r.sources.is_empty()
        && r.reviews.is_empty()
        && r.constraints["work_kind"].is_string()
        && office["epoch"].is_number()
        && project["project_ref"] == json!(r.uid)
        && project["project"] == json!(r.project)
        && project["leader"].is_string()
        && project["appointment"].is_string()
        && project["ineligible_manager_epoch"].is_null()
        && if office["agent"].is_null() {
            project["manager"].is_null() && r.constraints.get("override_manager").is_none()
        } else {
            bypass(r)
                && project["manager"] == office["agent"]
                && project["manager_epoch"] == office["epoch"]
        }
}

fn eligible(r: &Record, f: &Facts) -> bool {
    if !intended(r)
        || !matches!(r.dispatch.as_deref(), None | Some("cancelled"))
        || !matches!(
            (bypass(r), f.route),
            (true, Route::Manager | Route::Offline) | (false, Route::NoManager)
        )
        || f.flight != InFlight::None
    {
        return false;
    }
    let mut candidate = f.clone();
    candidate.route = Route::ApprovedDirect;
    decide::decide(&candidate) == Step::Wait(Block::DirectDecisionRequired)
}

fn proposal(db: &Connection, r: &Record, f: &Facts) -> Result<(Slot, Value)> {
    if !eligible(r, f) {
        return Err(stale());
    }
    let slot = issuance::binding(db, r)?;
    if slot.item().lookup(db, Action::Root)?.is_some()
        || slot
            .item()
            .lookup(db, Action::Manager)?
            .is_some_and(|p| p.operation != r.operation || p.state != "cancelled")
    {
        return Err(stale());
    }
    let limits = issuance::proposal(db, r, f, &slot)?;
    if !limits["manager"].is_null()
        || limits["reviewed"] != false
        || limits["bypassed_manager"].is_string() != bypass(r)
        || limits["assignment_direct_format"] != FORMAT
    {
        return Err(stale());
    }
    Ok((slot, limits))
}

pub(super) fn advance(db: &Connection, r: &Record, f: &Facts) -> Result<bool> {
    if !eligible(r, f) {
        return Ok(false);
    }
    // The same revision is never re-proposed after denial or expiry.
    if db
        .prepare(
            "SELECT 1 FROM chat_requests WHERE body->>'assignment_ref'=?1
            AND body->>'assignment_revision'=?2 AND body->>'operation_id'=?3
            AND body->>'$.effect.secretary_direct'=1",
        )?
        .exists(params![r.id, r.revision, r.operation])?
    {
        return Ok(true);
    }
    match proposal(db, r, f) {
        Ok((_, limits)) => {
            direct_review::open(db, &r.operation, &limits)?;
            Ok(true)
        }
        Err(Error::Conflict(_) | Error::NotFound(_) | Error::Request(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

// This is called under the root writer's transaction as well as on approval.
// The original decision and a freshly reconstructed effect must both match.
pub(in crate::store::work) fn validate(db: &Connection, op: &str, saved: &Value) -> Result<()> {
    let r = facts::load(db, field(saved, "assignment_ref")?)?;
    let f = r.facts(db)?;
    let (slot, live) = proposal(db, &r, &f)?;
    if r.operation != op
        || direct_review::approved(db, op, &live)? != *saved
        || !direct_review::ready(db, &slot.source, &live)?
    {
        return Err(stale());
    }
    Ok(())
}

pub(in crate::store::work) fn bind(
    tx: &Transaction<'_>,
    op: &str,
    saved: &Value,
) -> Result<ControlOutcome> {
    let r = facts::load(tx, field(saved, "assignment_ref")?)?;
    let (slot, live) = proposal(tx, &r, &r.facts(tx)?)?;
    if r.operation != op || live != *saved {
        return Err(stale());
    }
    let approved = direct_review::approved(tx, op, &live)?;
    slot.item().bind_assignment_direct(tx, op, &approved)?;
    if approved["create"]["after"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        effective_waits::check_dispatch(tx, op)?;
    }
    if !direct_review::ready(tx, &slot.source, &approved)? {
        return Ok(ControlOutcome::plain(
            json!({"operation_id":op,"item":approved["create"]["item"],
             "state":"blocked","reason":"waiting_for_dependency"}),
        ));
    }
    super::super::issuance::create(tx, op, &approved)
}

pub(super) fn project(db: &Connection, r: &Record, f: &Facts, out: &mut Value) -> Result<()> {
    if !f.authorized
        || f.manager_changed
        || f.leader_changed
        || f.withdrawn
        || f.paused
        || f.root
        || f.unknown
        || f.project != Binding::Bound
    {
        return Ok(());
    }
    let q=db.query_row("SELECT state,receipt->>'reason' FROM chat_requests
        WHERE body->>'assignment_ref'=?1 AND body->>'assignment_revision'=?2 AND body->>'operation_id'=?3
          AND body->>'$.effect.secretary_direct'=1 ORDER BY seq DESC LIMIT 1",params![r.id,r.revision,r.operation],
        |row|Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?))).optional()?;
    out["route"] = json!("secretary_direct");
    if let Some((state, reason)) = q {
        if matches!(state.as_str(), "item_pending" | "item_deferred") {
            out["state"] = json!("needs_review");
            out["blocked"] = json!("pending_approval");
        } else {
            out["state"] = json!("blocked");
            out["blocked"] =
                if state == "done" && reason.as_deref() == Some("waiting_for_dependency") {
                    json!("waiting_for_dependency")
                } else {
                    json!("direct_decision_required")
                };
        }
    } else if eligible(r, f) {
        if let Some(reason) = command::input_blocker(db, r) {
            out["state"] = json!("blocked");
            out["blocked"] = json!(reason);
        } else {
            out["state"] = json!("registered");
            out["blocked"] = json!("direct_decision_required");
        }
    }
    Ok(())
}

// Only sibling items of this authenticated source may be prerequisites.
// Resolve operation references before cycle detection, including on edits.
pub(super) fn graph(db: &Connection, receipt: &Value) -> Result<()> {
    use action::After;
    let mut stmt=db.prepare("SELECT a.item,a.operation_id,coalesce(r.constraints_json->>'after','[]')
        FROM assignments a JOIN assignment_revisions r ON r.assignment_id=a.id AND r.revision=a.revision
        WHERE a.source_id=(SELECT source_id FROM assignments WHERE id=?1)")?;
    let entries = stmt
        .query_map([field(receipt, "assignment_ref")?], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let ops = entries
        .iter()
        .map(|(item, op, _)| (op.clone(), *item))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut items = Vec::new();
    for (item, _, raw) in entries {
        let mut deps: Vec<After> = decode(raw)?;
        for d in &mut deps {
            if let After::Operation {
                operation_id,
                receipt,
            } = d
            {
                let parent = ops
                    .get(operation_id)
                    .ok_or_else(|| Error::Request("unknown_dispatch_item".into()))?;
                *d = After::Item {
                    item: *parent,
                    receipt: *receipt,
                };
            }
        }
        items.push((item, deps));
    }
    action::check_graph(
        &items
            .iter()
            .map(|(item, deps)| (*item, deps.as_slice()))
            .collect::<Vec<_>>(),
    )
}
