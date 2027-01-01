use super::*;

pub(in crate::store::work::assignment) fn next(db: &Connection) -> Result<Option<i64>> {
    let local = origin(db)?;
    Ok(db.query_row("SELECT min(due_ms) FROM (
        SELECT min(due_ms) due_ms FROM assignment_outbox WHERE kind IN ('stop','notify') AND state IN ('pending','leased')
        AND (target->>'$.notify.event' IN ('manager_offline','manager_attention','manager_expiry','origin_order') OR target->>'$.stop.attempt' IN
            (SELECT attempt_id FROM assignment_attempts WHERE purpose='manager_plan'))
        UNION ALL SELECT min(next_check_ms) FROM assignment_hosts
            WHERE phase IN ('reserved','permitted','running','stopping','reconcile') AND node_id=? AND purpose=?)",
            params![local,PURPOSE],|r|r.get(0))?)
}

// A stop wakes the dedicated control path. Its confirmation only records
// delivery to local reconciliation. Release still needs separate evidence.
pub(in crate::store::work::assignment) fn signal(
    tx: &Transaction<'_>,
    time: i64,
) -> Result<Option<Value>> {
    let node = origin(tx)?;
    for kind in ["stop", "notify"] {
        let Some(lease) = delivery::claim_known(tx, kind, &node, time, time + 30_000)? else {
            continue;
        };
        let mut event = json!({});
        let receipt = if kind == "stop" {
            let t = host::ticket(tx, field(&lease.target["stop"], "attempt")?)?;
            if t["node"] == node
                && t["assignment_ref"] == lease.id
                && t["generation"] == lease.target["stop"]["generation"]
                && t["session"] == lease.target["stop"]["session"]
                && t["host_ref"] == lease.target["stop"]["host"]
                && tx.execute("UPDATE assignment_hosts SET next_check_ms=? WHERE host_ref=? AND released_ms IS NULL AND phase IN ('stopping','reconcile')",
                    params![time,field(&t,"host_ref")?])?==1 {event["interrupt"]=t;}
            json!({"reconcile":true})
        } else if lease.target["notify"]["event"] == "manager_expiry" {
            attention::refresh(tx, &lease.id, time)?;
            json!({"checked_ms":time})
        } else {
            let target = &lease.target["notify"];
            let notify = if target["event"] == "manager_attention" {
                attention::visible(tx, &lease.id, target, time)?.is_some()
            } else if target["event"] == "origin_order" {
                inbox::eligible(tx, &lease.id, target)?.is_some()
            } else {
                notice::eligible(tx, &lease.id, target)?
            };
            event["notice"] = json!(notify);
            if target["event"] == "origin_order" {
                json!({"inbox":notify,"published_ms":time})
            } else {
                json!({"inbox":notify,"delivered_ms":time})
            }
        };
        if !delivery::confirm(tx, &lease, &receipt)? {
            return Err(stale());
        }
        return Ok(Some(event));
    }
    host::due(tx, time)
}

fn pending(db: &Connection) -> Result<Value> {
    Ok(db.query_row("SELECT min(o.due_ms) FROM assignment_outbox o JOIN assignment_plans p
        ON p.assignment_id=o.assignment_id AND p.purpose=o.target->>'$.plan.purpose'
        WHERE o.kind='plan' AND o.state IN ('pending','leased') AND p.purpose=? AND NOT EXISTS(
            SELECT 1 FROM assignment_hosts h INDEXED BY assignment_active_host JOIN assignment_attempts a USING(attempt_id)
            WHERE h.released_ms IS NULL AND a.manager=p.manager)",[PURPOSE],|r|Ok(json!({"due_ms":r.get::<_,Option<i64>>(0)?})))?)
}

fn claim(tx: &Transaction<'_>, time: i64, env: &Value) -> Result<Value> {
    let node = origin(tx)?;
    let until = time + LEASE_MS;
    let Some(lease) = delivery::claim_known(tx, "plan", &node, time, until)? else {
        return Ok(Value::Null);
    };
    let r = facts::load(tx, &lease.id)?;
    let target = &lease.target["plan"];
    let generation = target["generation"].as_i64().ok_or_else(stale)?;
    // The frozen office does not follow the current appointment. Treat a
    // missing original recipient as an ineligible delivery, never a retry.
    let manager = r.ceiling["office"]["agent"].as_str();
    let mut job = Value::Null;
    if manager.is_some() && !lease.reconcile && target["revision"]==r.revision && target["purpose"]==PURPOSE
        && route(tx,&r,&r.facts(tx)?)?==Some(Route::Manager)
        && tx.execute("UPDATE assignment_plans SET lease_epoch=lease_epoch+1,node_id=?,attempt_id=?,valid_until_ms=?
            WHERE assignment_id=? AND purpose=? AND revision=? AND generation=? AND attempt_id IS NULL AND paused=0
            AND manager=? AND manager_epoch=? AND coalesce(retry_ms,0)<=?",
            params![node,lease.attempt,until,r.id,PURPOSE,r.revision,generation,manager,r.ceiling["office"]["epoch"].as_i64(),time])?==1 {
        let session=mint_random_hex(16)?;
        tx.execute("INSERT INTO assignment_attempts(attempt_id,assignment_id,purpose,revision,generation,node_id,lease_epoch,manager,manager_epoch,session,created_ms)
            SELECT attempt_id,assignment_id,purpose,revision,generation,node_id,lease_epoch,manager,manager_epoch,?,?
            FROM assignment_plans WHERE attempt_id=?",params![session,time,lease.attempt])?;
        tx.execute("INSERT INTO assignment_hosts(host_ref,attempt_id,assignment_id,purpose,node_id,phase,next_check_ms)
            VALUES(?,?,?,?,?,'reserved',?)",params![mint_random_hex(16)?,lease.attempt,r.id,PURPOSE,node,until])?;
        let ticket=host::ticket(tx,&lease.attempt)?;
        let version=secretary::Service::load(tx)?.version();
        // Only authorized structured brief fields leave storage. Never include
        // the source turn, local paths, review material or other assignments.
        job=json!({"ticket":ticket,"version":version,"context":{"author":manager,"epoch":ticket["manager_epoch"],
            "assignment_ref":r.id,"revision":r.revision,"project":r.project,"project_ref":r.uid,
            "can_clarify":r.ceiling["capability"]==CAPABILITY,"answers":questions::replies(tx,&r)?.answers,
            "staffing":staffing::catalog(tx,&r,env)?,
            "goal":r.goal,"intent":r.intent,"constraints":r.constraints,"leader":facts::leader(tx,field(&r.authority["project"],"project_ref")?)?.map(|p|p.0)}});
    }
    if !delivery::confirm(
        tx,
        &lease,
        &json!({"ticket":job["ticket"],"service_version":job["version"]}),
    )? {
        return Err(stale());
    }
    if job.is_null() {
        // An unsent reservation can lose authority between wake and claim.
        // Retiring its generation prevents a completed delivery key from
        // swallowing the next valid wake after authority is restored.
        tx.execute("UPDATE assignment_plans SET generation=generation+1 WHERE assignment_id=? AND purpose=?
            AND generation=? AND revision=? AND attempt_id IS NULL",params![r.id,PURPOSE,generation,r.revision])?;
        outbox::register(tx, &r.id)?;
    }
    Ok(job)
}

fn submit(db: &Connection, t: &Value, r: &Record, req: &Value, time: i64) -> Result<Value> {
    let args = &req["args"];
    let clarify = args["decision"] == "clarify" && r.ceiling["capability"] == CAPABILITY;
    let propose = args["decision"] == "propose" && r.ceiling["capability"] == CAPABILITY;
    models::check_fields(
        args,
        &[
            "assignment_ref",
            "revision",
            "decision",
            "questions",
            "seats",
        ],
    )?;
    if req["actor"] != t["manager"]
        || args["assignment_ref"] != r.id
        || args["revision"] != r.revision
        || (!clarify
            && !propose
            && (args["decision"] != "accept"
                || r.ceiling["capability"] == CAPABILITY
                    && req["platform"]["installed"].is_array()))
        || clarify != args.get("questions").is_some()
        || propose != args.get("seats").is_some()
    {
        return invalid("invalid_planning_receipt");
    }
    let mut receipt = json!({"accepted":true,"manager":t["manager"],"epoch":t["manager_epoch"],"revision":r.revision,
        "accepted_ms":time,"gap":if facts::leader(db,field(&r.authority["project"],"project_ref")?)?.is_none(){"missing_leader"}else{"staffing"}});
    if propose {
        receipt["proposal"] = staffing::propose(db, t, r, req)?;
        receipt["gap"] = json!("pending_approval");
        outbox::register(db, &r.id)?;
    }
    if clarify {
        receipt["questions"] = json!(questions::ask(db, t, r, args, time)?);
        receipt["gap"] = json!("unanswered");
        outbox::register(db, &r.id)?;
    }
    if db.execute(
        "UPDATE assignment_attempts SET receipt=? WHERE attempt_id=? AND sent_ms IS NOT NULL
        AND revoked_ms IS NULL AND receipt IS NULL",
        params![receipt.to_string(), field(t, "attempt")?],
    )? != 1
    {
        return Err(stale());
    }
    db.execute(
        "UPDATE assignment_plans SET failures=0,failure_key=NULL,retry_ms=NULL WHERE attempt_id=?",
        [field(t, "attempt")?],
    )?;
    Ok(receipt)
}

pub(in crate::store::work) fn runtime(tx: &Transaction<'_>, req: &Value) -> Result<Value> {
    let phase = field(req, "phase")?;
    let time = now_ms();
    let t = &req["ticket"];
    match phase {
        "recover" => return host::recover(tx, req["after"].as_str().unwrap_or_default(), time),
        "pending" => return pending(tx),
        "claim" => return claim(tx, time, &req["platform"]),
        "host_running" | "host_stopping" | "host_reconcile" | "host_exit" | "gone" => {
            return host::event(tx, phase, req, time)
        }
        "abandon" => {
            // Only startup failures before the permit are provably unsent.
            if host::available(tx, t).is_ok()
                && tx
                    .prepare(
                        "SELECT 1 FROM assignment_hosts WHERE host_ref=? AND phase='reserved'",
                    )?
                    .exists([field(t, "host_ref")?])?
            {
                let id = field(t, "assignment_ref")?;
                failed(tx, id, "launch_failed", "manager", time)?;
                retire(tx, id, time)?;
                outbox::register(tx, id)?;
            }
            return Ok(Value::Null);
        }
        _ => {}
    }
    let r = host::verify(tx, t, &req["version"], time)?;
    let attempt = field(t, "attempt")?;
    let changed=match phase{
        "permit"=>tx.execute("UPDATE assignment_hosts SET phase='permitted',permit_ms=? WHERE attempt_id=? AND phase='reserved'",params![time,attempt])?,
        "send"=>tx.execute("UPDATE assignment_attempts SET sent_ms=? WHERE attempt_id=? AND sent_ms IS NULL
            AND EXISTS(SELECT 1 FROM assignment_hosts WHERE attempt_id=? AND phase='running')",params![time,attempt,attempt])?,
        "renew"=>{
            let until=time+LEASE_MS;
            tx.execute("UPDATE assignment_hosts SET next_check_ms=? WHERE attempt_id=?",params![until,attempt])?;
            tx.execute("UPDATE assignment_plans SET valid_until_ms=? WHERE attempt_id=?",params![until,attempt])?
        }
        "submit"=>return submit(tx,t,&r,req,time),
        _=>return invalid("invalid_assignment_phase")
    };
    if changed != 1 {
        return Err(stale());
    }
    Ok(json!(true))
}
