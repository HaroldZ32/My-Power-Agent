//! A local user can explicitly accept an ordinary text submission without
//! writing a comment. A reference to the reviewed result is not a grant.
use super::*;

pub(super) struct Review(());

// A no-op final run may still start from an earlier edit. For the root and
// each accepted child, require a complete, unchanged history for this order.
// The project/order index bounds the lookup to this order's own attempts.
fn unchanged(db: &Connection, p: &ProjectRecord, uid: &str, o: &Order) -> Result<bool> {
    if p.snapshot_id.is_none() {
        return Ok(o.snapshot_id.is_none() && o.snapshot_base.is_none());
    }
    let (Some(base), Some(output), Some(delivery)) =
        (&o.snapshot_base, &o.snapshot_id, &o.delivery_run)
    else {
        return Ok(false);
    };
    let mut query = db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM snapshots b
         JOIN snapshots f ON f.uid=b.uid AND f.id=?4 AND f.root=b.root
         JOIN snapshot_runs d ON d.uid=b.uid AND d.output=f.id AND d.run=?5
         JOIN work_runs w ON w.id=d.run AND w.project=?2 AND w.order_id=?3
         WHERE b.uid=?1 AND b.id=?6
           AND NOT EXISTS(SELECT 1 FROM delivery_plans WHERE uid=?1 AND goal=?3)
           AND NOT EXISTS(
             SELECT 1 FROM work_runs r
             LEFT JOIN snapshot_runs s ON s.run=r.id AND s.uid=?1
             LEFT JOIN snapshots i ON i.uid=?1 AND i.id=s.claim->>'input'
             LEFT JOIN snapshots x ON x.uid=?1 AND x.id=s.output
             WHERE r.project=?2 AND r.order_id=?3 AND (
               r.ended_ms IS NULL OR s.run IS NULL OR s.phase NOT IN ('finished','cleaned')
               OR s.claim->>'order_id' IS NOT ?3 OR s.claim->>'base' IS NOT b.id
               OR i.root IS NOT b.root OR x.root IS NOT b.root
               OR s.seal->>'root' IS NOT b.root OR s.seal->'paths' IS NOT '[]'
               OR s.artifact IS NOT NULL OR s.seal->>'artifact' IS NOT NULL)))",
    )?;
    Ok(
        query.query_row(params![uid, p.name, o.id, output, delivery, base], |row| {
            row.get(0)
        })?,
    )
}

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
        || !unchanged(db, p, uid, o)?
    {
        return Ok(None);
    }
    for c in b
        .orders
        .iter()
        .filter(|c| c.parent.as_ref() == Some(&o.id) && c.state != "CANCELLED")
    {
        if c.state != "ACCEPTED"
            || !c.write_paths.is_empty()
            || c.commit.is_some()
            || c.artifact_id.is_some()
            || c.integration.is_some()
            || !unchanged(db, p, uid, c)?
        {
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
    let by_id: std::collections::BTreeMap<_, _> =
        b.orders.iter().map(|o| (o.id.as_str(), o)).collect();
    for row in view["orders"].as_array_mut().into_iter().flatten() {
        if let Some(order) = row["id"].as_str().and_then(|id| by_id.get(id)) {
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
