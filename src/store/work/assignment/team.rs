//! A claimed root may explain its own approved roster to its original
//! leader. Never forward the human conversation, identities, private
//! assignment, credentials, or another project's personnel decisions.
use super::*;

/// This is informational only. No review, appointment or work authority
/// originates here. A stale receipt must not attest to the current team.
pub(in crate::store::work) fn brief(
    db: &Connection,
    uid: &str,
    order: &str,
    owner: &str,
) -> Result<Option<Value>> {
    let row=db.query_row("SELECT a.id,i.constraints_json,q.body->>'$.effect.people'
        FROM order_dispatch o JOIN dispatch_items i USING(uid,source,slot)
        JOIN assignments a ON a.source_id=o.source AND a.item=o.slot+1 AND a.bound_uid=o.uid
          AND a.operation_id=i.evidence AND a.id=i.constraints_json->>'assignment_ref'
          AND a.revision=i.constraints_json->>'assignment_revision' AND a.withdrawn_ms IS NULL
        JOIN dispatch_actions d ON d.uid=i.uid AND d.source=i.source AND d.slot=i.slot AND d.action='root'
          AND d.operation=i.evidence
        JOIN dispatch_attempts t ON t.operation=d.operation AND t.action=d.action AND t.attempt=d.attempt
          AND t.state='completed' AND t.receipt->>'goal'=o.order_id
        JOIN chat_requests q ON q.id=i.constraints_json->>'$.appointment_consent.request'
          AND q.body->>'review_id'=i.constraints_json->>'$.appointment_consent.review_id'
          AND q.body->>'assignment_ref'=a.id AND q.body->>'assignment_revision'=a.revision
        WHERE o.uid=?1 AND o.order_id=?2 AND o.constraints_json=i.constraints_json AND a.needs_appointment=1
          AND i.constraints_json->>'dispatch_protocol'=3 AND i.constraints_json->>'reviewed'=1
          AND i.constraints_json->>'leader'=?3 AND q.state='done'",
        params![uid,order,owner],|row|Ok((row.get::<_,String>(0)?,stored_json(row.get(1)?)?,stored_json(row.get(2)?)?))).optional()?;
    let Some((id, limits, people)) = row else {
        return Ok(None);
    };
    let record = facts::load(db, &id)?;
    let f = record.facts(db)?;
    let proof = &f.personnel["appointments"];
    let grant = &limits["appointment_consent"];
    if !f.authorized
        || f.manager_changed
        || !f.root
        || !f.execution
        || !f.staffing_done
        || proof["leader"]["id"] != owner
        || proof["leader"]["identity"] != limits["leader_identity"]
        || proof["leader"]["appointment"] != limits["appointment"]
        || grant["receipt_digest"] != sha256_hex(&proof.to_string())
        || grant["supplement"] != f.personnel["supplement"]
        || limits["manager"] != record.ceiling["office"]["agent"]
        || limits["manager_epoch"] != record.ceiling["office"]["epoch"]
    {
        return Ok(None);
    }
    let mut roles = Vec::new();
    for seat in proof["seats"].as_array().into_iter().flatten() {
        let Some(p) = people.as_array().and_then(|list| {
            list.iter().find(|p| {
                p["seat_ref"] == seat["seat_ref"]
                    && p["id"] == seat["id"]
                    && p["role"] == seat["role"]
            })
        }) else {
            return Ok(None);
        };
        roles.push(json!({"agent":p["id"],"role":p["role"],"position":p["position"]}));
    }
    if roles.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        json!({"manager":limits["manager"],"manager_epoch":limits["manager_epoch"],
        "staffing_approved":true,"execution_authorized":true,"seats":roles}),
    ))
}
