//! A returned, single-author file delivery can be the same author's next
//! input. Never choose an implementation by scope text or queue position.
use super::*;

// A stale composition is historical evidence only. Do not reactivate it,
// promote its output or hand that output to a member. Find the ordinary,
// accepted dependency that alone supplied that exact tree.
pub(super) fn source(db: &Connection, uid: &str, b: &Board, root: &Order) -> Result<Option<Value>> {
    let Some(feedback) = root.feedback.last() else {
        return Ok(None);
    };
    if root.parent.is_some()
        || !b.leader(&root.owner)
        || !root.owner_verified
        || root.integration.is_some()
        || feedback["by"] != "0"
        || !feedback["snapshot"].is_string()
        || !feedback["delivery_run"].is_string()
    {
        return Ok(None);
    }
    let mut active = b.orders.iter().filter(|o| {
        o.parent.as_ref() == Some(&root.id)
            && o.state != "CANCELLED"
            && !o.write_paths.is_empty()
            && o.integration_check.is_none()
    });
    let Some(child) = active.next() else {
        return Ok(None);
    };
    if active.next().is_some()
        || child.state != "ACCEPTED"
        || child.resolution.is_some()
        || !child.owner_verified
        || !b.seats.contains_key(&child.owner)
        || b.leader(&child.owner)
        || child.delivery_run.is_none()
        || child.snapshot_id.is_none()
        || !child.issues.is_empty()
        || child.hold
        || child.approval
        || child.reconciliation.is_some()
        || !child.snapshot_blockers.is_empty()
        || !b.dispatch.permits(child)
    {
        return Ok(None);
    }
    // Neither a recycled numeric ID nor another project incarnation
    // authorizes the old output. Require both original appointments as
    // well as the exact formal baseline and the selected child version.
    // A child notification may bump the running root's version. Check the
    // final decision saved with the submission, never an offset from claim.
    let proved: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshot_runs s
         JOIN work_runs w ON w.id=s.run
         JOIN work_captures f ON f.run=s.run
         JOIN snapshot_compositions c ON c.uid=s.uid AND c.id=w.result->>'integration_id'
         JOIN snapshot_projects p ON p.uid=s.uid AND p.head=c.plan->>'baseline'
             AND p.revision=c.plan->>'revision'
         JOIN snapshots r ON r.uid=s.uid AND r.id=s.output
         JOIN snapshots a ON a.uid=s.uid AND a.id=? AND a.root=r.root
         JOIN run_environments e ON e.run=s.run AND e.claim->>'instance'=s.uid
         JOIN person_profiles l ON l.agent=w.owner AND l.identity=e.claim->>'owner_identity'
         JOIN run_environments m ON m.run=? AND m.claim->>'instance'=s.uid
         JOIN person_profiles h ON h.agent=? AND h.identity=m.claim->>'owner_identity'
         WHERE s.uid=? AND s.run=? AND s.output=? AND s.phase IN ('finished','cleaned')
         AND w.order_id=? AND w.owner=? AND w.ended_ms IS NOT NULL AND w.result->>'action'='submit'
         AND f.final->>'state'='SUBMITTED' AND f.final->>'snapshot_id'=s.output
         AND f.final->>'order_version'=? AND s.claim->>'input'=c.output
         AND e.claim->>'appointment'=? AND m.claim->>'appointment'=?
         AND c.plan->>'kind'='goal' AND c.plan->>'target'=w.order_id AND c.plan->>'leader'=w.owner
         AND json_array_length(c.plan,'$.members')=1
         AND c.plan->>'$.members[0].order_id'=? AND c.plan->>'$.members[0].version'=?
         AND c.plan->>'$.members[0].snapshot_id'=a.id AND c.plan->>'$.members[0].run'=m.run
         AND c.plan->>'$.members[0].owner'=h.agent)",
        params![
            child.snapshot_id,
            child.delivery_run,
            child.owner,
            uid,
            feedback["delivery_run"].as_str(),
            feedback["snapshot"].as_str(),
            root.id,
            root.owner,
            feedback["version"].as_i64(),
            b.appointments.get(&root.owner),
            b.appointments.get(&child.owner),
            child.id,
            i64::try_from(child.version).ok()
        ],
        |r| r.get(0),
    )?;
    Ok(proved.then(||json!({"order_id":child.id,"version":child.version,"owner":child.owner,
        "snapshot_id":child.snapshot_id,"write_paths":child.write_paths,"delivery_run":feedback["delivery_run"]})))
}

// Use the very same frozen proof for preview and finalization. An explicit
// dependency list, including an empty one, always wins.
pub(super) fn bind(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    root: &Order,
    run: &str,
    action: &mut Value,
) -> Result<Option<Value>> {
    if p.snapshot_id.is_none()
        || root.feedback.is_empty()
        || action.get("depends_on").is_some()
        || action["write_paths"].as_array().is_none_or(Vec::is_empty)
    {
        return Ok(None);
    }
    let uid = knowledge::uid(db, &p.name)?;
    let claim = &runs::inspect(db, &uid, run)?["claim"];
    let Some(proof) = claim.get("revision_input") else {
        return Ok(None);
    };
    if action["owner"] != proof["owner"] || action["write_paths"] != proof["write_paths"] {
        return Ok(None);
    }
    if claim["order_id"] != root.id || source(db, &uid, b, root)?.as_ref() != Some(proof) {
        return conflict("stale_child_review");
    }
    action["depends_on"] = json!([proof["order_id"]]);
    Ok(Some(proof.clone()))
}
