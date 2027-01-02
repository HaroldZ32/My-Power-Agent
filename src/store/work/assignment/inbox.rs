//! One durable publication per original assignment and business occurrence.
//! Neither the full-report subscription nor the model tool set includes it.
use super::*;
use outbox::delivery::{self, Target};

pub(in crate::store::work) fn queue(
    db: &Connection,
    seq: i64,
    id: &str,
    audience: &str,
    kind: &str,
) -> Result<()> {
    let target = Target::Notify {
        object: kind,
        event: "origin_order",
        version: seq,
        audience,
    };
    delivery::register(db, id, &target, now_ms())?;
    Ok(())
}

pub(super) fn eligible(db: &Connection, id: &str, target: &Value) -> Result<Option<Value>> {
    // A stale dispatch in one project must not prevent other notifications
    // from being delivered. A storage failure still rolls back the lease.
    match resolve(db, id, target) {
        Err(Error::Conflict(_) | Error::NotFound(_)) => Ok(None),
        other => other,
    }
}

fn resolve(db: &Connection, id: &str, target: &Value) -> Result<Option<Value>> {
    let r = facts::load(db, id)?;
    let (Some(uid), Some(project), Some(root), Some(seq), Some(kind)) = (
        r.uid.as_deref(),
        r.project.as_deref(),
        r.order.as_deref(),
        target["version"].as_i64(),
        target["object"].as_str(),
    ) else {
        return Ok(None);
    };
    if target["event"] != "origin_order"
        || target["audience"] != r.audience
        || r.withdrawn
        || !r.directory_only()
        || !r.visible(db, &r.audience)?
    {
        return Ok(None);
    }
    let facts = r.facts(db)?;
    if !facts.authorized || facts.project != Binding::Bound {
        return Ok(None);
    }
    let Some(execution::Issued { item, .. }) = execution::issued(db, &r, root)? else {
        return Ok(None);
    };
    let Some(created) =
        personal::reports::origin::current(db, seq, kind, uid, project, root, (id, &r.audience))?
    else {
        return Ok(None);
    };
    Ok(Some(
        json!({"assignment_ref":id,"revision":r.revision,"operation_id":r.operation,
        "item":item,"project":project,"order_id":root,"kind":kind,"created_ms":created}),
    ))
}

const SELECT: &str = "SELECT dedup,assignment_id,target,receipt FROM assignment_outbox o
    WHERE kind='notify' AND state='done' AND target->>'$.notify.audience'=?1
      AND target->>'$.notify.event'='origin_order' AND receipt->>'inbox'=1
      AND receipt->>'resolved_ms' IS NULL
      AND EXISTS(SELECT 1 FROM assignments a
          JOIN assignment_revisions r ON r.assignment_id=a.id AND r.revision=a.revision
          JOIN chat_sessions c ON c.identity=a.audience AND c.session=r.authority->>'session'
          JOIN project_instances i ON i.uid=a.bound_uid AND i.project=r.project
          JOIN projects p ON p.name=i.project AND p.status IN ('active','paused')
          JOIN order_events e ON e.seq=o.target->>'$.notify.version' AND e.uid=i.uid
          JOIN order_dispatch d ON d.uid=e.uid AND d.order_id=e.order_id
            AND d.source=a.source_id AND d.slot=a.item-1
          WHERE a.id=o.assignment_id AND a.audience=?1 AND a.withdrawn_ms IS NULL
            AND a.issuer='0' AND a.device='local' AND e.audience='human:0'
            AND e.state IN ('pending','visible','acked','withheld')
            AND r.authority->>'$.project.goal_only'=1
            AND d.constraints_json->>'assignment_ref'=a.id
            AND d.constraints_json->>'assignment_revision'=a.revision)";

fn notice(db: &Connection, row: &rusqlite::Row<'_>) -> Result<Option<Value>> {
    let id: String = row.get(1)?;
    let target = stored_json(row.get(2)?)?;
    let Some(mut n) = eligible(db, &id, &target["notify"])? else {
        return Ok(None);
    };
    let receipt = stored_json(row.get(3)?)?;
    n["notice_id"] = json!(row.get::<_, String>(0)?);
    for key in ["published_ms", "displayed_ms", "read_ms"] {
        n[key] = receipt[key].clone();
    }
    Ok(Some(n))
}

// Keyset over immutable opaque IDs. Re-fetch the first page on invalidation.
// Unavailable and revoked items cannot contribute to a count or a cursor.
pub(in crate::store::work) fn page(
    db: &Connection,
    audience: &str,
    after: &str,
    unread: bool,
) -> Result<Value> {
    scoped(db, audience, after, unread, None)
}

pub(super) fn scoped(
    db: &Connection,
    audience: &str,
    after: &str,
    unread: bool,
    assignment: Option<&str>,
) -> Result<Value> {
    let mut stmt = db.prepare(&format!(
        "{SELECT} AND dedup>?2 AND (NOT ?3 OR receipt->>'read_ms' IS NULL)
        AND (?4 IS NULL OR assignment_id=?4)
        ORDER BY dedup"
    ))?;
    let mut rows = stmt.query(params![audience, after, unread, assignment])?;
    let mut items: Vec<Value> = Vec::new();
    let mut cursor = Value::Null;
    while let Some(row) = rows.next()? {
        if let Some(n) = notice(db, row)? {
            if items.len() == 8 {
                cursor = items[7]["notice_id"].clone();
                break;
            }
            items.push(n);
        }
    }
    Ok(json!({"items":items,"cursor":cursor}))
}

pub(in crate::store::work) fn request(
    db: &Connection,
    audience: &str,
    req: &Value,
) -> Result<Value> {
    if req["action"] == "personal.notices" {
        models::check_fields(req, &["action", "after", "unread"])?;
        let after = if req.get("after").is_some() {
            field(req, "after")?
        } else {
            ""
        };
        let unread = match req.get("unread") {
            Some(Value::Bool(v)) => *v,
            None => false,
            _ => return invalid("invalid_notice_filter"),
        };
        return page(db, audience, after, unread);
    }
    let id = field(req, "notice_id")?;
    let stage = match field(req, "stage")? {
        "displayed" => "displayed_ms",
        "read" => "read_ms",
        _ => return invalid("invalid_notice_stage"),
    };
    if req.get("assignment_ref").is_some() {
        models::check_fields(
            req,
            &[
                "action",
                "notice_id",
                "stage",
                "assignment_ref",
                "revision",
                "operation_id",
            ],
        )?;
        return planning::acknowledge(db, audience, req, stage);
    }
    models::check_fields(req, &["action", "notice_id", "stage"])?;
    let mut stmt = db.prepare(&format!("{SELECT} AND dedup=?2"))?;
    let mut rows = stmt.query(params![audience, id])?;
    let Some(row) = rows.next()? else {
        return conflict("stale_notice");
    };
    let Some(mut n) = notice(db, row)? else {
        return conflict("stale_notice");
    };
    drop(rows);
    if stage == "read_ms" && n["displayed_ms"].is_null() {
        return conflict("notice_not_displayed");
    }
    if n[stage].is_null() {
        let time = now_ms();
        if db.execute("UPDATE assignment_outbox SET receipt=json_set(receipt,?1,?2)
            WHERE kind='notify' AND dedup=?3 AND state='done' AND target->>'$.notify.audience'=?4
            AND receipt->>'inbox'=1 AND receipt->>'resolved_ms' IS NULL AND json_extract(receipt,?1) IS NULL",
            params![format!("$.{stage}"),time,id,audience])?!=1 {return conflict("stale_notice")}
        n[stage] = json!(time);
    }
    Ok(n)
}
