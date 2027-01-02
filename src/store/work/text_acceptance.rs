//! A local user can explicitly accept an ordinary text submission without
//! writing a comment. A reference to the reviewed result is not a grant.
use super::*;

pub(super) struct Review(());

fn reference(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    uid: &str,
    o: &Order,
) -> Result<Option<Value>> {
    if o.state != "SUBMITTED"
        || o.parent.is_some()
        || o.run.is_some()
        || p.status != "active"
        || !o.owner_verified
        || !b.leader(&o.owner)
        || o.report_version != Some(o.version)
        || o.result
            .as_deref()
            .is_none_or(|result| result.trim().is_empty())
        || o.commit.is_some()
        || o.artifact_id.is_some()
        || !o.write_paths.is_empty()
        || o.integration.is_some()
        || o.require_independent
        || o.has_bound_verifier()
        || o.verifying.is_some()
        || o.implementation_assignment()
        || o.hold
        || o.approval
        || o.reconciliation.is_some()
        || o.merged_into.is_some()
        || o.resolution.is_some()
        || o.meeting_first
        || o.meeting_review.is_some()
        || !o.meeting_waits.is_empty()
        || !o.staffing_waits.is_empty()
        || !o.issues.is_empty()
        || o.issue_wait
        || !o.snapshot_blockers.is_empty()
        || o.scope_request["status"] == "pending"
        || b.orders.iter().any(|c| {
            c.parent.as_ref() == Some(&o.id)
                && c.state != "CANCELLED"
                && (c.state != "ACCEPTED"
                    || !c.write_paths.is_empty()
                    || c.commit.is_some()
                    || c.artifact_id.is_some())
        })
    {
        return Ok(None);
    }
    // Even a read-only snapshot run has a new output ID. Use the sealed
    // change list, not an ID comparison or an inference from the evidence.
    if p.snapshot_id.is_some() || o.snapshot_id.is_some() {
        let unchanged: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshot_runs s WHERE s.uid=?1 AND s.run=?2
              AND s.claim->>'order_id'=?3 AND s.output=?4 AND s.phase IN ('finished','cleaned')
              AND s.artifact IS NULL AND s.seal->>'artifact' IS NULL AND s.seal->'paths'='[]')
              AND NOT EXISTS(SELECT 1 FROM delivery_plans WHERE uid=?1 AND goal=?3)",
            params![uid, o.delivery_run, o.id, o.snapshot_id],
            |row| row.get(0),
        )?;
        if !unchanged {
            return Ok(None);
        }
    }
    let proof = sha256_hex(
        &json!([
            "text-acceptance-v1",
            uid,
            p.name,
            b.version,
            b.owner_identity(o),
            b.appointments.get(&o.owner),
            o
        ])
        .to_string(),
    );
    Ok(Some(
        json!({"order_id":o.id,"order_version":o.version,"review_id":proof}),
    ))
}

/// Only the local director inbox offers this action. Shared views, chat
/// plans, member reviews and older daemons retain the required note.
pub(super) fn annotate(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    view: &mut Value,
) -> Result<()> {
    if view["migration_paused"] == true {
        return Ok(());
    }
    let uid = field(view, "instance")?.to_owned();
    for (row, order) in view["orders"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .zip(&b.orders)
    {
        if row["id"] == order.id {
            if let Some(review) = reference(db, p, b, &uid, order)? {
                row["text_acceptance"] = review;
            }
        }
    }
    Ok(())
}

pub(super) fn check(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
    req: &Value,
) -> Result<Review> {
    if actor != "0" || req.get("_device").is_some() {
        return invalid("requires_local_user");
    }
    models::check_fields(
        req,
        &[
            "action",
            "id",
            "version",
            "expected_instance",
            "request_id",
            "text_acceptance",
        ],
    )
    .map_err(|_| Error::Request("invalid_text_acceptance".into()))?;
    let uid = knowledge::uid(db, &p.name)?;
    let o = &b.orders[b.index(field(req, "id")?)?];
    if req["expected_instance"] != uid
        || migration_pending(db, &p.name)?
        || reference(db, p, b, &uid, o)?.as_ref() != Some(&req["text_acceptance"])
    {
        return conflict("stale_text_acceptance");
    }
    Ok(Review(()))
}
