//! Human-only status for a single original assignment. The regular report
//! can be withheld independently; it never reads the private inbox.
use super::*;
use assignment::inbox;

const CANDIDATES: &str = "SELECT e.seq,a.id,a.audience,e.kind FROM order_events e
    JOIN order_dispatch d ON d.uid=e.uid AND d.order_id=e.order_id
    JOIN assignments a ON a.source_id=d.source AND a.item=d.slot+1 AND a.bound_uid=d.uid
      AND d.constraints_json->>'assignment_ref'=a.id
      AND d.constraints_json->>'assignment_revision'=a.revision
    JOIN assignment_revisions r ON r.assignment_id=a.id AND r.revision=a.revision
    WHERE e.audience='human:0' AND e.kind IN
      ('root_submitted','root_failed','root_question','root_scope','root_reconcile')
      AND a.issuer='0' AND a.device='local' AND a.withdrawn_ms IS NULL
      AND d.constraints_json->>'dispatch_protocol'=3 AND r.authority->>'$.project.goal_only'=1";

fn version(v: u64) -> Result<i64> {
    i64::try_from(v).map_err(|_| Error::Conflict("invalid_order_version".into()))
}

fn enqueue(db: &Connection, query: &str, args: impl rusqlite::Params) -> Result<()> {
    let mut stmt = db.prepare(query)?;
    let mut rows = stmt.query(args)?;
    while let Some(row) = rows.next()? {
        inbox::queue(
            db,
            row.get(0)?,
            &row.get::<_, String>(1)?,
            &row.get::<_, String>(2)?,
            &row.get::<_, String>(3)?,
        )?;
    }
    Ok(())
}

pub(super) fn queue(db: &Connection, uid: &str, f: &Fact) -> Result<()> {
    enqueue(
        db,
        &format!(
            "{CANDIDATES} AND e.uid=? AND e.order_id=? AND e.kind=? AND e.object=? AND e.version=?"
        ),
        params![uid, f.root, f.kind, f.object, version(f.version)?],
    )
}

// Writer 63 can have consumed a report before a status inbox existed.
// A replay must not replace either the occurrence or its read receipt.
pub(in crate::store::work::personal) fn recover(db: &Connection) -> Result<()> {
    enqueue(db,&format!("{CANDIDATES} AND e.state IN ('pending','visible','acked','withheld')
        AND NOT EXISTS (SELECT 1 FROM assignment_outbox o WHERE o.assignment_id=a.id AND o.kind='notify'
          AND o.target->>'$.notify.event'='origin_order' AND o.target->>'$.notify.version'=e.seq)"),[])
}

pub(super) fn retire(db: &Connection, uid: &str, f: &Fact) -> Result<()> {
    db.execute("UPDATE assignment_outbox SET receipt=json_set(receipt,'$.resolved_ms',?1)
        WHERE kind='notify' AND state='done' AND target->>'$.notify.event'='origin_order'
        AND assignment_id=(SELECT constraints_json->>'assignment_ref' FROM order_dispatch
             WHERE uid=?2 AND order_id=?3)
        AND target->>'$.notify.version'=(SELECT seq FROM order_events
             WHERE uid=?2 AND order_id=?3 AND kind=?4 AND object=?5 AND version=?6 AND audience='human:0')
        AND receipt->>'resolved_ms' IS NULL",params![now_ms(),uid,f.root,f.kind,f.object,version(f.version)?])?;
    Ok(())
}

// Re-evaluate the exact occurrence on publication, read and acknowledgement.
// Never materialize a full report or expose the event cursor or child Run.
pub(in crate::store::work) fn current(
    db: &Connection,
    seq: i64,
    kind: &str,
    uid: &str,
    project: &str,
    root: &str,
    origin: (&str, &str),
) -> Result<Option<i64>> {
    let Some((e, created)) = db
        .query_row(
            &format!("{SELECT_EVENT} WHERE seq=?1 AND {FILTER}"),
            [seq],
            |r| Ok((event(r)?, r.get::<_, i64>(8)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    if peer(db, &Value::Null)?.address.identity != origin.1
        || e.uid != uid
        || e.fact.root != root
        || e.fact.kind != kind
        || !matches!(
            e.state.as_str(),
            "pending" | "visible" | "acked" | "withheld"
        )
        || !audience::assigned(db, uid, project, root, origin.0, origin.1)?
    {
        return Ok(None);
    }
    let Some(p) = Store::query_project(db, project)?
        .filter(|p| matches!(p.status.as_str(), "active" | "paused"))
    else {
        return Ok(None);
    };
    let board = Board::load(db, &p)?;
    if !board
        .orders
        .iter()
        .any(|o| o.id == root && o.parent.is_none())
        || !facts(&board).contains(&e.fact)
    {
        return Ok(None);
    }
    if kind == RECONCILE {
        let Some(order) = board
            .orders
            .iter()
            .find(|o| reference(o).as_ref() == Some(&e.fact))
        else {
            return Ok(None);
        };
        if !db
            .prepare(
                "SELECT 1 FROM order_attempts a
            JOIN work_runs w ON w.id=a.run AND w.owner=a.owner AND w.order_id=a.order_id
            WHERE a.uid=? AND w.project=? AND a.order_id=? AND a.run=? AND a.input_version<=?
              AND a.state='unknown' AND a.ended_ms IS NOT NULL AND w.ended_ms IS NOT NULL
              AND a.waiting_for IS NOT 'checked_no_effect'",
            )?
            .exists(params![
                uid,
                project,
                order.id,
                e.fact.object,
                version(order.version)?
            ])?
        {
            return Ok(None);
        }
    }
    Ok(Some(created))
}
