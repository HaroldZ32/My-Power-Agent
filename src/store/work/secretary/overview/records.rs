//! Keep the overview and its drill-down on one definition of a decision.
//! Only project events, never the user's mailbox or provider payloads.
use super::*;

macro_rules! decisions {
    () => {
        "
    SELECT i.uid, 'question' AS kind, q.id AS ref, q.prompt AS label, q.created_ms AS stamp
        FROM scope i CROSS JOIN human_questions q ON i.name=q.project_name
        WHERE q.status='pending' AND q.kind!='alert'
    UNION ALL SELECT i.uid,'proposal',cast(e.seq AS TEXT),e.reply->>'summary',e.created_ms
        FROM scope i CROSS JOIN director_entries e ON i.name=e.project WHERE e.status='pending'
    UNION ALL SELECT uid,'meeting',id,body->>'topic',updated_ms
        FROM scope CROSS JOIN requirement_meetings USING(uid) WHERE phase='WAITING_USER'
    UNION ALL SELECT uid,'staffing',id,body->>'reason',updated_ms
        FROM scope CROSS JOIN staffing_needs USING(uid) WHERE state IN ('open','partial')
    UNION ALL SELECT uid,'delivery',id,method,coalesce(body->>'updated_ms',created_ms)
        FROM scope CROSS JOIN delivery_orders USING(uid) WHERE state='WAITING_APPROVAL'
    "
    };
}

pub(super) struct Statistics {
    pub(super) pending: usize,
    pub(super) latest: i64,
    pub(super) deliveries: usize,
}

// Use only the selected instances. Keeping the exact same UNION as the
// decisions drill-down avoids discrepancies when a decision type changes.
pub(super) fn statistics(
    db: &Connection,
    projects: &[Value],
) -> Result<BTreeMap<String, Statistics>> {
    let mut stmt = db.prepare_cached(concat!(
        "WITH scope AS MATERIALIZED (SELECT value->>0 AS name,value->>1 AS uid FROM json_each(?1)),
         decisions AS MATERIALIZED (", decisions!(), ")
         SELECT uid,
            (SELECT count(*) FROM decisions d WHERE d.uid=s.uid),
            max(coalesce((SELECT max(stamp) FROM decisions d WHERE d.uid=s.uid),0),
                coalesce((SELECT max(coalesce(ended_ms,started_ms)) FROM work_runs WHERE project=s.name),0),
                coalesce((SELECT created_ms FROM work_log WHERE project=s.name ORDER BY seq DESC LIMIT 1),0),
                coalesce((SELECT max(updated_ms) FROM requirement_meetings WHERE uid=s.uid),0),
                coalesce((SELECT created_ms FROM delivery_events WHERE uid=s.uid ORDER BY seq DESC LIMIT 1),0)),
            (SELECT count(*) FROM decisions d WHERE d.uid=s.uid AND kind='delivery')
         FROM scope s"
    ))?;
    let items = stmt.query_map([json!(projects).to_string()], |r| {
        Ok((
            r.get(0)?,
            Statistics {
                pending: r.get::<_, u32>(1)? as usize,
                latest: r.get(2)?,
                deliveries: r.get::<_, u32>(3)? as usize,
            },
        ))
    })?;
    Ok(items.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn decisions(db: &Connection, page: &mut Page<'_>, uid: &str) -> Result<()> {
    let mut stmt = db.prepare(concat!(
        "WITH scope AS (SELECT project AS name,uid FROM project_instances WHERE uid=?1),
         decisions AS (",
        decisions!(),
        ")
        SELECT kind,ref,substr(label,1,256),stamp,'decision:'||kind||':'||ref AS k
        FROM decisions WHERE uid=?1 AND k>?2 ORDER BY k LIMIT ?3"
    ))?;
    let mut rows = stmt.query(params![uid, page.after, page.limit as i64 + 1])?;
    while let Some(r) = rows.next()? {
        let row = json!({"kind":r.get::<_,String>(0)?,"id":r.get::<_,String>(1)?,
            "title":r.get::<_,Option<String>>(2)?,"updated_ms":r.get::<_,i64>(3)?});
        if !page.push(&r.get::<_, String>(4)?, || row) {
            break;
        }
    }
    Ok(())
}

// A retry, cancellation or reassignment can leave the preceding host error
// in the note. finish_work copies at most 1,024 characters from that error.
pub(super) fn host_diagnostic(db: &Connection, project: &str, order: &Order) -> Result<bool> {
    if order.note.is_empty() {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_runs
         WHERE project=?1 AND order_id=?2 AND ended_ms IS NOT NULL
           AND (result->>'error'=?3 OR (?4 AND instr(result->>'error',?3)=1)))",
        params![
            project,
            order.id,
            order.note,
            order.note.chars().count() == 1024
        ],
        |row| row.get(0),
    )?)
}

pub(super) fn list(db: &Connection, page: &mut Page<'_>, project: &str, uid: &str) -> Result<()> {
    let sql=match field(page.req,"view")? {
        "meetings"=>"SELECT id,json_object('id',id,'kind','meeting','goal',goal,
            'title',body->>'topic','state',phase,'updated_ms',updated_ms)
            FROM requirement_meetings WHERE uid=?1 AND id>?2 AND (?3 IS NULL OR goal=?3
                OR EXISTS(SELECT 1 FROM json_each(body,'$.targets') WHERE key=?3))
            ORDER BY id LIMIT ?4",
        "deliveries"=>"SELECT id,json_object('id',id,'kind','delivery','title',method,
            'order_id',body->>'$.source.order_id','state',state,'updated_ms',body->>'updated_ms',
            'revision',body->>'$.source.revision')
            FROM delivery_orders WHERE uid=?1 AND id>?2 AND (?3 IS NULL OR body->>'$.source.order_id'=?3)
            ORDER BY id LIMIT ?4",
        // Only the stored decision knows whether this attempt succeeded.
        // A later retry or review can already have changed the order.
        "runs"=>"SELECT printf('%020lld',9223372036854775807-w.rowid) AS k,
            json_object('kind','run','id',w.id,'order_id',w.order_id,'owner',w.owner,
            'owner_verified',json(CASE WHEN EXISTS(
                SELECT 1 FROM person_profiles p WHERE p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
            ) THEN 'true' ELSE 'false' END),
            'started_ms',w.started_ms,'ended_ms',w.ended_ms,
            'state',CASE WHEN w.ended_ms IS NULL THEN CASE WHEN w.result IS NOT NULL THEN 'finishing'
                WHEN e.session IS NOT NULL THEN 'running' ELSE 'starting' END
                ELSE CASE l.response->>'state'
                    WHEN 'SUBMITTED' THEN 'submit' WHEN 'WAITING' THEN 'wait'
                    WHEN 'FAILED' THEN 'failed' WHEN 'CANCELLED' THEN 'cancelled'
                    WHEN 'READY' THEN 'queued' WHEN 'ACCEPTED' THEN 'accept'
                    ELSE 'unknown' END END,
            'harness',e.claim->>'harness','requested',e.claim->>'requested_model','reported',e.session->>'model',
            'effort',e.claim->>'requested_effort','reported_effort',e.session->>'effort',
            'sent_effort',e.session->>'sent_effort','effort_status',e.session->>'effort_status')
            FROM work_runs w LEFT JOIN run_environments e ON e.run=w.id
            LEFT JOIN work_log l ON l.project=w.project AND l.actor=w.owner
                AND l.request_id='internal:finish-'||w.id
            WHERE w.project=?1 AND k>?2 AND w.order_id=?3 AND (?5 IS NULL OR w.id=?5)
                AND (e.claim IS NULL OR e.claim->>'instance'=?6)
            ORDER BY w.rowid DESC LIMIT ?4",
        "history"=>"SELECT printf('%020lld',9223372036854775807-seq) AS k,
            json_object('kind','event','id',cast(seq as text),'actor',actor,
            'order_id',coalesce(response->>'id',request->>'id'),'updated_ms',created_ms,
            'title',substr(request->>'action',1,80))
            FROM work_log WHERE project=?1 AND k>?2 AND ?3 IS NULL ORDER BY seq DESC LIMIT ?4",
        _=>return invalid("unknown_work_view"),
    };
    let mut stmt = db.prepare(sql)?;
    let order = page.req["order_id"].as_str();
    let mut rows = match field(page.req, "view")? {
        "runs" => stmt.query(params![
            project,
            page.after,
            order,
            page.limit as i64 + 1,
            page.req["run_id"].as_str(),
            uid
        ])?,
        "history" => stmt.query(params![project, page.after, order, page.limit as i64 + 1])?,
        _ => stmt.query(params![uid, page.after, order, page.limit as i64 + 1])?,
    };
    while let Some(r) = rows.next()? {
        let key: String = r.get(0)?;
        let value = stored_json(r.get(1)?)?;
        if !page.push(&key, || value) {
            break;
        }
    }
    if page.req.get("run_id").is_some() && page.items.is_empty() {
        return not_found("unknown_work_run");
    }
    Ok(())
}
