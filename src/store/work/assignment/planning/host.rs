//! Host evidence outlives the authority it was created for. A late launch
//! can register its process for cleanup, but cannot obtain a send permit.
use super::*;

pub(super) fn ticket(db: &Connection, attempt: &str) -> Result<Value> {
    db.query_row("SELECT json_object('assignment_ref',a.assignment_id,'attempt',a.attempt_id,'generation',a.generation,
        'revision',a.revision,'node',a.node_id,'lease_epoch',a.lease_epoch,'session',a.session,
        'manager',a.manager,'manager_epoch',a.manager_epoch,'host_ref',h.host_ref)
        FROM assignment_attempts a JOIN assignment_hosts h USING(attempt_id)
        WHERE a.attempt_id=? AND a.purpose=?",params![attempt,PURPOSE],|row|stored_json(row.get(0)?)).optional()?.ok_or_else(stale)
}

pub(super) fn stop(db: &Connection, attempt: &str, time: i64) -> Result<()> {
    let t = ticket(db, attempt)?;
    if t["node"] != origin(db)? {
        return Ok(());
    }
    if db.execute(
        "UPDATE assignment_hosts SET phase='released',released_ms=?,next_check_ms=NULL
        WHERE attempt_id=? AND phase='reserved' AND permit_ms IS NULL",
        params![time, attempt],
    )? == 1
    {
        return Ok(());
    }
    if db.execute("UPDATE assignment_hosts SET phase='stopping',next_check_ms=? WHERE attempt_id=? AND released_ms IS NULL",
        params![time,attempt])?==1 {
        delivery::register(db,field(&t,"assignment_ref")?,&Target::Stop{attempt,generation:t["generation"].as_i64().unwrap(),
            session:field(&t,"session")?,host:field(&t,"host_ref")?},time)?;
    }
    Ok(())
}

pub(super) fn available(db: &Connection, t: &Value) -> Result<()> {
    if t["node"] != origin(db)?
        || ticket(db, field(t, "attempt")?)? != *t
        || !db
            .prepare("SELECT 1 FROM assignment_hosts WHERE host_ref=? AND released_ms IS NULL")?
            .exists([field(t, "host_ref")?])?
    {
        return Err(stale());
    }
    Ok(())
}

pub(super) fn verify(db: &Connection, t: &Value, version: &Value, time: i64) -> Result<Record> {
    available(db, t)?;
    let r = facts::load(db, field(t, "assignment_ref")?)?;
    if t["revision"]!=r.revision || version.as_i64()!=Some(secretary::Service::load(db)?.version())
        || !db.prepare("SELECT 1 FROM assignment_outbox WHERE assignment_id=? AND kind='plan' AND state='done'
             AND receipt->>'$.ticket.attempt'=? AND receipt->>'service_version'=?")?
             .exists(params![r.id,field(t,"attempt")?,version.as_i64()])?
        || !db.prepare("SELECT 1 FROM assignment_plans p JOIN assignment_attempts a USING(attempt_id)
            JOIN assignment_hosts h USING(attempt_id) WHERE p.attempt_id=? AND p.valid_until_ms>?
            AND a.receipt IS NULL AND a.revoked_ms IS NULL AND p.paused=0 AND h.phase IN ('reserved','permitted','running')")?
            .exists(params![field(t,"attempt")?,time])?
        || route(db,&r,&r.facts(db)?)?!=Some(Route::Manager) {return Err(stale())}
    Ok(r)
}

fn release(db: &Connection, t: &Value, evidence: &str, time: i64) -> Result<()> {
    let id = field(t, "assignment_ref")?;
    let attempt = field(t, "attempt")?;
    if db.execute("UPDATE assignment_hosts SET phase='released',released_ms=?,exit_evidence=?,next_check_ms=NULL
        WHERE host_ref=? AND attempt_id=? AND released_ms IS NULL",
        params![time,json!({"verified":evidence}).to_string(),field(t,"host_ref")?,attempt])?!=1 {return Err(stale())}
    if db
        .prepare(
            "SELECT 1 FROM assignment_plans p JOIN assignment_attempts a USING(attempt_id)
        WHERE p.attempt_id=? AND a.receipt IS NULL",
        )?
        .exists([attempt])?
    {
        failed(db, id, "missing_receipt", "manager_submit", time)?;
        retire(db, id, time)?;
    }
    outbox::register(db, id)?;
    Ok(())
}

pub(super) fn event(db: &Connection, phase: &str, req: &Value, time: i64) -> Result<Value> {
    let t = &req["slot"];
    available(db, t)?;
    let host = field(t, "host_ref")?;
    match phase {
        "host_running" => {
            // Never overwrite an earlier process identity, even after revocation.
            if !req["process"].is_object() || db.execute("UPDATE assignment_hosts SET process_ref=?,
                next_check_ms=coalesce(next_check_ms,?),phase=CASE phase WHEN 'permitted' THEN 'running' ELSE phase END
                WHERE host_ref=? AND permit_ms IS NOT NULL AND process_ref IS NULL AND released_ms IS NULL",
                params![req["process"].to_string(),time,host])?!=1{return Err(stale())}
            return Ok(json!(db
                .prepare("SELECT 1 FROM assignment_hosts WHERE host_ref=? AND phase='running'")?
                .exists([host])?));
        }
        "host_stopping" | "host_reconcile" => {
            db.execute("UPDATE assignment_hosts SET phase=?,next_check_ms=? WHERE host_ref=? AND permit_ms IS NOT NULL AND released_ms IS NULL",
                params![if phase=="host_stopping"{"stopping"}else{"reconcile"},time+15_000,host])?;
        }
        "host_exit" => release(db, t, "owner", time)?,
        "gone" => {
            if !db.prepare("SELECT 1 FROM assignment_hosts WHERE host_ref=? AND process_ref=? AND phase IN ('stopping','reconcile')")?
               .exists(params![host,req["process"].to_string()])?{return Err(stale())}
            release(db, t, "process_identity", time)?;
        }
        _ => return invalid("invalid_assignment_phase"),
    }
    Ok(json!(true))
}

// The daemon calls this before allowing a new planner to reserve. Restoring
// a backup must not restore the old daemon's business tickets. Never release
// another node's host or a local permit without reliable exit evidence.
pub(super) fn recover(db: &Connection, after: &str, time: i64) -> Result<Value> {
    let mut q=db.prepare("SELECT h.assignment_id,h.attempt_id,p.attempt_id=h.attempt_id,
        a.receipt->>'accepted' IS 1 FROM assignment_hosts h INDEXED BY assignment_active_host
        JOIN assignment_attempts a USING(attempt_id) JOIN assignment_plans p ON p.assignment_id=h.assignment_id AND p.purpose=h.purpose
        WHERE h.released_ms IS NULL AND h.assignment_id>? AND h.purpose=? ORDER BY h.assignment_id LIMIT 32")?;
    let rows = q
        .query_map(params![after, PURPOSE], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<bool>>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, attempt, current, accepted) in &rows {
        if current == &Some(true) && !accepted {
            retire(db, id, time)?
        } else {
            stop(db, attempt, time)?
        }
        outbox::register(db, id)?;
    }
    Ok(json!({"after":rows.last().map(|r|&r.0),"more":rows.len()==32}))
}

pub(super) fn due(db: &Connection, now: i64) -> Result<Option<Value>> {
    let Some((id,attempt,phase,process))=db.query_row("SELECT assignment_id,attempt_id,phase,coalesce(process_ref,'null')
        FROM assignment_hosts WHERE phase IN ('reserved','permitted','running','stopping','reconcile') AND next_check_ms<=?
        AND node_id=? AND purpose=? ORDER BY next_check_ms LIMIT 1",params![now,origin(db)?,PURPOSE],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,stored_json(r.get(3)?)?))).optional()? else{return Ok(None)};
    if matches!(phase.as_str(), "reserved" | "permitted" | "running") {
        if db
            .prepare(
                "SELECT 1 FROM assignment_plans p JOIN assignment_attempts a USING(attempt_id)
                WHERE p.attempt_id=? AND a.receipt IS NULL",
            )?
            .exists([&attempt])?
        {
            retire(db, &id, now)?;
        } else {
            stop(db, &attempt, now)?
        }
        outbox::register(db, &id)?;
        return Ok(Some(json!({})));
    }
    db.execute("UPDATE assignment_hosts SET phase='reconcile',next_check_ms=? WHERE attempt_id=? AND released_ms IS NULL",
        params![(!process.is_null()).then_some(now+30_000),attempt])?;
    Ok(Some(
        json!({"interrupt":ticket(db,&attempt)?,"process":process}),
    ))
}
