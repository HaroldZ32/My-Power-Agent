//! Resolve only references in this authenticated source. Submission and
//! acceptance are distinct from creation, and an answer is never approval.
use super::*;
use action::{After, Receipt};

pub(super) fn ready(db: &Connection, source: &str, after: &[After]) -> Result<bool> {
    for dep in after {
        let (kind, item, operation) = match dep {
            After::Item { item, receipt } => (receipt, Some(*item), None),
            After::Operation {
                operation_id,
                receipt,
            } => (receipt, None, Some(operation_id)),
        };
        // A deleted project's ledger survives recreation. The same name
        // and local order number in its replacement are unrelated evidence.
        let Some((op, name, goal)) = db.query_row(
            "SELECT m.operation_id,p.project,d.order_id FROM dispatch_call_items m
             JOIN dispatch_items i ON i.evidence=m.operation_id AND i.source=m.source_id AND i.slot=m.item-1
             JOIN project_instances p ON p.uid=i.uid AND p.project=i.constraints_json->>'project'
             LEFT JOIN order_dispatch d ON d.source=i.source AND d.slot=i.slot AND d.uid=i.uid
             JOIN dispatch_sources s ON s.id=m.source_id
             WHERE m.source_id=?1 AND m.op_kind='root' AND (m.item=?2 OR m.operation_id=?3)
                AND s.sealed=1 AND ((m.protocol=2 AND m.call_id IS NOT NULL) OR
                   (m.protocol=3 AND m.assignment_ref=i.constraints_json->>'assignment_ref'
                    AND EXISTS(SELECT 1 FROM assignments a WHERE a.id=m.assignment_ref
                     AND a.source_id=m.source_id AND a.operation_id=m.operation_id AND a.item=m.item
                     AND a.bound_uid=i.uid AND a.withdrawn_ms IS NULL AND a.revision=i.constraints_json->>'assignment_revision')))",
            params![source,item,operation],
            |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))
        ).optional()? else {
            return Ok(false);
        };
        if *kind == Receipt::Approved {
            if !db.query_row("SELECT EXISTS(SELECT 1 FROM chat_requests q JOIN dispatch_sources s ON s.request=q.turn AND s.audience=q.identity AND s.session=q.session
                WHERE s.id=? AND q.body->>'operation_id'=? AND q.kind='plan' AND q.state='done' AND q.decision->>'decision'='approve'
                  AND EXISTS(SELECT 1 FROM dispatch_call_items m WHERE m.source_id=s.id AND m.protocol=2
                      AND m.operation_id=q.body->>'operation_id' AND m.call_id IS NOT NULL)
                  AND q.decision->>'review_id'=q.body->>'review_id' AND q.receipt->>'operation_id'=?)
                OR EXISTS(SELECT 1 FROM dispatch_items i JOIN chat_requests q ON q.id=i.constraints_json->>'$.direct_approval.id'
                  JOIN assignments a ON a.id=i.constraints_json->>'assignment_ref' AND a.revision=i.constraints_json->>'assignment_revision'
                  JOIN assignment_revisions r ON r.assignment_id=a.id AND r.revision=a.revision AND r.turn=q.turn
                  WHERE i.source=?1 AND i.evidence=?2 AND q.identity=a.audience AND q.state='done'
                   AND q.decision->>'decision'='approve' AND q.decision->>'id'=q.id AND q.decision->>'revision'=q.revision
                   AND q.decision->>'presented_format'=i.constraints_json->>'assignment_direct_format'
                   AND q.decision->>'review_id'=i.constraints_json->>'$.direct_approval.review_id'
                   AND q.decision->>'review_id'=q.body->>'review_id' AND q.receipt->>'operation_id'=?3)",params![source,op,op],|r|r.get::<_,bool>(0))?{return Ok(false);}
            continue;
        }
        let Some(goal) = goal else {
            return Ok(false);
        };
        let Some(p) = Store::query_project(db, &name)? else {
            return Ok(false);
        };
        let board = Board::load(db, &p)?;
        let Some(o) = board.orders.iter().find(|o| o.id == goal) else {
            return Ok(false);
        };
        if o.state != "ACCEPTED" && !(*kind == Receipt::Submitted && o.state == "SUBMITTED") {
            return Ok(false);
        }
    }
    Ok(true)
}

fn resume(
    tx: &Transaction<'_>,
    parent: &str,
    source: &str,
    op: &str,
    saved: &Value,
) -> Result<Option<ControlOutcome>> {
    let spec: Create = decode(saved["create"].to_string())?;
    effective_waits::check_dispatch(tx, op)?;
    if !ready(tx, source, &spec.after)? {
        return Ok(None);
    }
    if saved["dispatch_protocol"] == 3 {
        // The root transaction re-reads the exact decision and source on every wake.
        return issuance::create(tx, op, saved).map(Some);
    }
    let t = receipt(tx, parent)?;
    current(tx, &t)?;
    if t["cancelling"] == true || t["reason"] == "cancelled" || t["dispatch_protocol"] != 2 {
        return conflict("dispatch_authority_changed");
    }
    let fresh = if saved["reviewed"] == true {
        // Reuse the exact approved effect, including its original disclosure
        // prefix, but check the current project and appointment again.
        let id = tx
            .query_row(
                "SELECT q.id FROM chat_requests q JOIN dispatch_sources s
             ON s.request=q.turn AND s.session=q.session AND s.audience=q.identity
             WHERE s.id=?1 AND q.turn=?2 AND q.body->>'operation_id'=?3
               AND q.kind='plan' AND q.state='done' AND q.decision->>'decision'='approve'
               AND q.decision->>'review_id'=q.body->>'review_id' AND q.receipt->>'operation_id'=?3
               AND q.decision->>'revision'=q.revision AND q.decision->>'id'=q.id",
                params![source, parent, op],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| Error::Conflict("stale_review".into()))?;
        let q = get(tx, &id)?;
        items::check(tx, &q, &t)?;
        approved_constraints(tx, &t, &q)?
    } else {
        let mut fresh = constraints(tx, &t, &spec)?;
        if secretary_direct(&t, saved) || t["review_required"] == true {
            // Only the later disclosure can differ. Never offer approval
            // for a changed project, recipient, appointment or write grant.
            fresh["review_sources"] = saved["review_sources"].clone();
            if fresh != *saved {
                return conflict("dispatch_item_changed");
            }
            return manager::waiting_review(tx, op, saved).map(Some);
        }
        fresh
    };
    if fresh != *saved {
        return conflict("dispatch_item_changed");
    }
    start(tx, source, op, saved, &spec).map(Some)
}

// This item was bound before disclosure. Update its original ledger row in
// place; bind() would try to insert the same source and slot a second time.
pub(super) fn approve(
    tx: &Transaction<'_>,
    parent: &Value,
    q: &Value,
    limits: &Value,
) -> Result<ControlOutcome> {
    let op = field(q, "operation_id")?;
    let spec: Create = decode(limits["create"].to_string())?;
    if spec.after.is_empty() || parent["reason"] == "cancelled" {
        return conflict("dispatch_authority_changed");
    }
    let (source,raw) = tx.query_row(
        "SELECT i.source,i.constraints_json FROM dispatch_items i
         JOIN dispatch_call_items m ON m.operation_id=i.evidence AND m.source_id=i.source AND m.item=i.slot+1
         JOIN dispatch_sources s ON s.id=i.source AND s.sealed=1 AND s.issuer='0' AND s.device='local'
         JOIN chat_calls c ON c.id=m.call_id AND c.session=s.session AND c.tool='chat_goal'
         WHERE m.operation_id=? AND m.op_kind='root' AND m.protocol=2 AND m.item=? AND m.call_id=?
           AND s.request=? AND s.session=? AND s.audience=? AND s.original=? AND i.uid=?
           AND NOT EXISTS(SELECT 1 FROM dispatch_actions a WHERE a.source=i.source AND a.slot=i.slot)",
        params![op, spec.item, field(q,"call_id")?, field(parent,"request_id")?, field(parent,"session")?,
            field(&parent["to"],"identity")?,field(parent,"text")?,field(limits,"project_ref")?],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))
    ).optional()?.ok_or_else(||Error::Conflict("unbound_dispatch_item".into()))?;
    let mut saved: Value = decode(raw.clone())?;
    if q["effect"]["waiting_constraints"] != sha256_hex(&saved.to_string())
        || saved["reviewed"] != false
    {
        return conflict("stale_review");
    }
    saved["reviewed"] = json!(true);
    saved["review_sources"] = limits["review_sources"].clone();
    if saved != *limits || tx.execute(
        "UPDATE dispatch_items SET constraints_json=? WHERE source=? AND slot=? AND evidence=? AND constraints_json=?",
        params![limits.to_string(),source,spec.item-1,op,raw],
    )? != 1 {
        return conflict("dispatch_item_changed");
    }
    // The prerequisite may have been returned for rework during review.
    effective_waits::check_dispatch(tx, op)?;
    let mut out = if ready(tx, &source, &spec.after)? {
        start(tx, &source, op, limits, &spec)?
    } else {
        ControlOutcome::plain(
            json!({"operation_id":op,"item":spec.item,"state":"blocked","reason":"waiting_for_dependency"}),
        )
    };
    let key = field(parent, "request_id")?;
    if record_dispatch_update(tx, &source, key, op, &out.value)? {
        out.events.push(dispatch_update_event(key, op));
    }
    Ok(out)
}

// Called at the event boundary and on recovery. A recoverable failure for
// a sibling cannot undo the original submission or approval.
pub(in crate::store::work) fn advance_dependencies(
    tx: &Transaction<'_>,
    out: &mut ControlOutcome,
) -> Result<()> {
    let mut stmt=tx.prepare("SELECT s.request,i.source,i.evidence,i.constraints_json FROM dispatch_items i
         JOIN dispatch_call_items m ON m.operation_id=i.evidence AND m.source_id=i.source AND m.item=i.slot+1
         JOIN project_instances p ON p.uid=i.uid AND p.project=i.constraints_json->>'project'
         JOIN dispatch_sources s ON s.id=i.source
         WHERE m.op_kind='root' AND json_array_length(i.constraints_json,'$.create.after')>0 AND (
          (m.call_id IS NOT NULL AND i.constraints_json->>'dispatch_protocol'=2
           AND NOT EXISTS(SELECT 1 FROM dispatch_actions a WHERE a.source=i.source AND a.slot=i.slot AND a.uid=i.uid)
           AND NOT EXISTS(SELECT 1 FROM chat_requests q WHERE q.turn=s.request AND q.kind='plan'
               AND q.body->>'operation_id'=m.operation_id AND q.state!='done'))
          OR (m.protocol=3 AND i.constraints_json->>'dispatch_protocol'=3
            AND i.constraints_json->>'$.direct_approval.id' IS NOT NULL
            AND EXISTS(SELECT 1 FROM assignments a WHERE a.id=m.assignment_ref AND a.withdrawn_ms IS NULL
              AND a.revision=i.constraints_json->>'assignment_revision')
            AND NOT EXISTS(SELECT 1 FROM dispatch_actions d WHERE d.action='root' AND d.source=i.source AND d.slot=i.slot)))
         ORDER BY i.rowid")?;
    let blocked = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                stored_json(r.get(3)?)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for (parent, source, op, saved) in blocked {
        tx.execute_batch("SAVEPOINT waiting_dispatch")?;
        let next = resume(tx, &parent, &source, &op, &saved);
        if next.is_err() {
            tx.execute_batch("ROLLBACK TO waiting_dispatch")?;
        }
        tx.execute_batch("RELEASE waiting_dispatch")?;
        let update = match next {
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(e) => json!({"operation_id":op,"state":"blocked","reason":e.code()}),
            Ok(None) => continue,
            Ok(Some(result)) => {
                out.events.extend(result.events);
                result.value
            }
        };
        if record_dispatch_update(tx, &source, &parent, &op, &update)? {
            out.events.push(dispatch_update_event(&parent, &op));
        }
    }
    Ok(())
}
