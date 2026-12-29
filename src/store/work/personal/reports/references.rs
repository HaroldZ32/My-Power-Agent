//! A visible receipt identifies one immutable event. A stale receipt must
//! never resolve to a replacement submission on the same work order.
use super::*;

fn delivered(db: &Connection, identity: &str, key: Option<&str>) -> Result<Vec<(Event, i64)>> {
    let mut stmt = db.prepare(
        "SELECT e.seq,e.uid,e.order_id,e.kind,e.object,e.version,e.state,e.visible_ref,t.created_ms
         FROM personal_turns t JOIN order_events e
           ON e.seq=t.body->>'result_event' AND e.visible_ref=t.request_id
         WHERE t.identity=?1 AND t.body->>'$.to.identity'=?1
           AND t.body->>'source'='order_result' AND t.status='done'
           AND e.audience='human:0' AND e.state IN ('visible','acked')
           AND (?2 IS NULL OR t.request_id=?2)
         ORDER BY t.seq DESC LIMIT 12",
    )?;
    let rows = stmt.query_map(params![identity, key], |r| Ok((event(r)?, r.get(8)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(in crate::store::work::personal) fn references(
    db: &Connection,
    turn: &Value,
) -> Result<Vec<Value>> {
    if turn["business_reads"] != true || turn["model"]["origin"] != "secretary" {
        return Ok(vec![]);
    }
    let mut refs = Vec::new();
    for (e, created) in delivered(db, field(&turn["to"], "identity")?, None)? {
        let Some(report) = e
            .project(db, false)?
            .filter(|r| r.route == Route::Secretary)
        else {
            continue;
        };
        let facts = &report.view;
        let resource = json!({"view":"reports","project":facts["project"],"instance":e.uid});
        if requests::scope_denied(db, turn, &resource)? {
            continue;
        }
        refs.push(json!({
            "report_ref": e.key, "project":facts["project"], "instance": e.uid,
            "order_id":e.fact.root, "revision":e.fact.version, "kind":e.fact.kind,
            "state":facts["state"], "version":facts["version"], "created_ms":created,
        }));
    }
    Ok(refs)
}

pub(in crate::store::work::personal) fn by_reference(
    db: &Connection,
    turn: &Value,
    resource: &Value,
    key: &str,
    before_read: impl FnOnce(&Value) -> Result<()>,
) -> Result<Value> {
    let identity = field(&turn["to"], "identity")?;
    if turn["model"]["origin"] != "secretary" || turn["business_reads"] != true {
        return conflict("report_unavailable");
    }
    let Some((e, _)) = delivered(db, identity, Some(key))?.pop() else {
        return conflict("report_unavailable");
    };
    if resource["instance"] != e.uid {
        return conflict("report_unavailable");
    }
    let Some(metadata) = e
        .project(db, false)?
        .filter(|r| r.route == Route::Secretary && r.view["project"] == resource["project"])
    else {
        return conflict("report_unavailable");
    };
    if e.fact.kind != RECONCILE {
        before_read(&metadata.view)?;
    }
    let Some(report) = e
        .resolve(db)?
        .filter(|r| r.route == Route::Secretary && r.view["project"] == resource["project"])
    else {
        return conflict("report_unavailable");
    };
    let mut facts = report.view;
    facts.as_object_mut().unwrap().remove("outcome");
    facts["report_ref"] = json!(key);
    Ok(facts)
}
