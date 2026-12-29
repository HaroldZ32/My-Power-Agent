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
             WHERE m.source_id=?1 AND m.protocol=2 AND m.op_kind='root' AND (m.item=?2 OR m.operation_id=?3)
                AND m.call_id IS NOT NULL AND s.sealed=1",
            params![source,item,operation],
            |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))
        ).optional()? else {
            return Ok(false);
        };
        if *kind == Receipt::Approved {
            if !db.query_row("SELECT EXISTS(SELECT 1 FROM chat_requests q JOIN dispatch_sources s ON s.request=q.turn AND s.audience=q.identity AND s.session=q.session
                WHERE s.id=? AND q.body->>'operation_id'=? AND q.kind='plan' AND q.state='done' AND q.decision->>'decision'='approve'
                  AND q.decision->>'review_id'=q.body->>'review_id' AND q.receipt->>'operation_id'=?)",params![source,op,op],|r|r.get::<_,bool>(0))?{return Ok(false);}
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
    if !ready(tx, source, &spec.after)? {
        return Ok(None);
    }
    let t = receipt(tx, parent)?;
    current(tx, &t)?;
    if t["cancelling"] == true
        || t["reason"] == "cancelled"
        || t["dispatch_protocol"] != 2
        || (t["review_required"] == true && saved["reviewed"] != true)
    {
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
        constraints(tx, &t, &spec)?
    };
    if fresh != *saved {
        return conflict("dispatch_item_changed");
    }
    start(tx, source, op, saved, &spec).map(Some)
}

// Called at the event boundary and on recovery. A recoverable failure for
// a sibling cannot undo the original submission or approval.
pub(in crate::store::work) fn advance_dependencies(
    tx: &Transaction<'_>,
    out: &mut ControlOutcome,
) -> Result<()> {
    let mut stmt=tx.prepare("SELECT s.request,i.source,i.evidence,i.constraints_json FROM dispatch_items i
         JOIN dispatch_call_items m ON m.operation_id=i.evidence AND m.source_id=i.source AND m.item=i.slot+1
         JOIN dispatch_sources s ON s.id=i.source
         WHERE m.call_id IS NOT NULL AND m.op_kind='root' AND i.constraints_json->>'dispatch_protocol'=2
           AND json_array_length(i.constraints_json,'$.create.after')>0
           AND NOT EXISTS(SELECT 1 FROM dispatch_actions a WHERE a.source=i.source AND a.slot=i.slot AND a.uid=i.uid)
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
