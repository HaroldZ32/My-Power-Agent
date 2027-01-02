//! One claim owns its observations and tools. Only an unsent attempt can
//! schedule a retry. A receipt is reconciled before deciding how to close.
use super::*;
use crate::orchestrator::environment::{AttemptFault, AttemptUpdate};
use crate::store::dispatch::{self, Observation};

pub(super) fn can_resume(db: &Connection, uid: &str, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM order_attempts WHERE uid=? AND order_id=?
         AND state='unknown' AND waiting_for IS NOT 'checked_no_effect')",
        params![uid, id],
        |r| r.get(0),
    )?)
}

/// The authenticated user has checked the original operation and affirms
/// that it took no effect. Keep the original attempt, cause and audit entry.
/// A model reply, ordinary answer or a delay alone cannot lift this fence.
pub(super) fn reconcile(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    req: &Value,
) -> Result<Value> {
    models::check_fields(
        req,
        &[
            "action",
            "version",
            "request_id",
            "expected_instance",
            "id",
            "run",
            "no_effect",
            "note",
        ],
    )?;
    let uid = knowledge::uid(db, &p.name)?;
    if req["expected_instance"] != uid {
        return conflict("stale_project_instance");
    }
    let id = field(req, "id")?;
    let run = field(req, "run")?;
    let note = field(req, "note")?;
    if req["no_effect"] != true || note.trim().is_empty() || note.len() > 2048 {
        return invalid("work_receipt_check_required");
    }
    let i = b.index(id)?;
    let order = &mut b.orders[i];
    if p.status != "active"
        || !b.enabled
        || order.state != "WAITING"
        || order.run.is_some()
        || order.reconciliation.as_deref() != Some(run)
        || db.execute(
            "UPDATE order_attempts SET waiting_for='checked_no_effect'
             WHERE uid=? AND order_id=? AND run=? AND state='unknown' AND ended_ms IS NOT NULL
             AND waiting_for IS NOT 'checked_no_effect'",
            params![uid, id, run],
        )? != 1
    {
        return conflict("stale_order_attempt");
    }
    order.reconciliation = None;
    order.state = "READY".into();
    order.note = note.into();
    order.version += 1;
    Ok(json!({"id":id,"run":run,"state":"READY","order_version":order.version}))
}

const RETRY_MS: i64 = 1_000;

pub(super) fn due(db: &Connection, uid: &str, id: &str) -> Result<bool> {
    Ok(can_resume(db,uid,id)? && db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM order_attempts WHERE uid=? AND order_id=? AND retry_ms>?)",
        params![uid, id, now_ms()],
        |r| r.get(0),
    )?)
}

// Consume the wakeup, including the race where it expires between selection
// and arming the scheduler. No polling of projects with no pending retries.
pub(super) fn deadline(db: &Connection) -> Result<ControlOutcome> {
    Ok(ControlOutcome::plain(json!(retry_delay(db, now_ms())?)))
}

fn retry_delay(db: &Connection, now: i64) -> Result<Option<i64>> {
    let next: Option<i64> = db.query_row(
        "SELECT min(retry_ms) FROM order_attempts WHERE state='interrupted' AND retry_ms IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    let Some(at) = next else {
        return Ok(None);
    };
    if at <= now {
        db.execute(
            "UPDATE order_attempts SET retry_ms=NULL WHERE state='interrupted' AND retry_ms<=?",
            [now],
        )?;
        return Ok(Some(0));
    }
    // The only scheduled retry is the one-second local pre-send backoff.
    // After a backwards wall clock jump, rebase it once so a restart cannot
    // turn that pause into days. Unknown effects and user deadlines stay put.
    let limit = now.saturating_add(RETRY_MS);
    if at > limit {
        db.execute(
            "UPDATE order_attempts SET retry_ms=?1 WHERE state='interrupted' AND retry_ms>?1",
            [limit],
        )?;
        return Ok(Some(RETRY_MS));
    }
    Ok(Some(at.saturating_sub(now)))
}

pub(super) fn assistant_checkpoint(db: &Connection, run: &str, text: &str) -> Result<()> {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return invalid("missing_work_checkpoint");
    }
    dispatch::observe(
        db,
        run,
        Observation::Progress(&format!("assistant:{}", sha256_hex(&normalized))),
    )
}

pub(super) fn observe(db: &Connection, run: &str, signal: AttemptUpdate) -> Result<ControlOutcome> {
    let tx = db.unchecked_transaction()?;
    let (actor,phase):(String,String)=tx.query_row(
        "SELECT a.owner,a.state FROM order_attempts a JOIN work_runs w ON w.id=a.run AND w.order_id=a.order_id
         JOIN project_instances i ON i.project=w.project AND i.uid=a.uid
         JOIN person_profiles p ON p.agent=a.owner AND p.identity=a.identity
         WHERE a.run=? AND a.ended_ms IS NULL AND (a.waiting_for IS NULL OR a.waiting_for='active_command')", [run],|r|Ok((r.get(0)?,r.get(1)?))
    ).optional()?.ok_or_else(||Error::Conflict("stale_order_attempt".into()))?;
    let (project, _, _, claim) = interaction::assignment(&tx, run, &actor)?;
    let connected = matches!(signal, AttemptUpdate::Connected(_));
    let mut response = Value::Null;
    let mut command_review = false;
    match signal {
        AttemptUpdate::Authorize => {}
        AttemptUpdate::Discover(protocol) => {
            if !crate::orchestrator::environment::MCP_VERSIONS.contains(&protocol.as_str()) {
                return invalid("unknown_mcp_protocol");
            }
            // assignment() verified this live Run and its environment in this
            // transaction. Each connection can discover tools, but only the
            // first negotiated version belongs in the diagnostic record.
            tx.execute(
                "UPDATE run_environments SET mcp_protocol=? WHERE run=? AND mcp_protocol IS NULL",
                params![protocol,run],
            )?;
        }
        AttemptUpdate::Tool=>{
            if !matches!(phase.as_str(),"sent"|"running"){
                return conflict("stale_order_attempt");
            }
        }
        AttemptUpdate::Prepared(group)=>{
            if group<=1 || tx.execute("UPDATE order_attempts SET host_group=? WHERE run=? AND state='claimed' AND host_group IS NULL",
                params![group,run])?!=1{return conflict("stale_order_attempt");}
        }
        AttemptUpdate::Sending(group) | AttemptUpdate::Connected(group) => {
            dispatch::observe(
                &tx,
                run,
                if matches!(signal, AttemptUpdate::Sending(_)) {
                    checkpoint::sending(&tx,run,&claim)?;
                    Observation::Sending
                } else {
                    Observation::Connected
                },
            )?;
            if let Some(group) = group.filter(|n| *n > 1) {
                tx.execute(
                    "UPDATE order_attempts SET host_group=? WHERE run=? AND host_group IS NULL",
                    params![group, run],
                )?;
            }
        }
        AttemptUpdate::Probe(command) => {
            // Alert once when a proven active child remains silent across
            // the stall boundary. CPU work neither proves a checkpoint nor
            // justifies killing a computation or launching a second one.
            if command {
                let threshold = now_ms().saturating_sub(crate::secretary::STALL_AFTER.as_millis() as i64);
                command_review = tx.query_row(
                    "SELECT COALESCE(progress_ms,started_ms)<=?2 AND
                       (waiting_for IS NOT 'active_command' OR
                       COALESCE(heartbeat_ms,started_ms)-COALESCE(progress_ms,started_ms)<?3)
                     FROM order_attempts WHERE run=?1",
                    params![run,threshold,crate::secretary::STALL_AFTER.as_millis() as i64], |r|r.get(0))?;
            }
            dispatch::observe(&tx, run, Observation::Heartbeat)?;
            if command {
                // A command can exit before the next observation. Keep its
                // sample even if no host metadata is available.
                tx.execute(
                    "INSERT INTO run_command_activity(run,observed_ms)
                     SELECT run,heartbeat_ms FROM order_attempts WHERE run=?1
                     ON CONFLICT(run) DO UPDATE SET observed_ms=excluded.observed_ms",
                    [run],
                )?;
            }
            tx.execute("UPDATE order_attempts SET waiting_for=CASE WHEN ? THEN 'active_command' END
                WHERE run=? AND (waiting_for IS NULL OR waiting_for='active_command')",params![command,run])?;
            // Only a newly committed checkpoint writes progress_ms. Read the
            // pair together, independently of the heartbeat just recorded.
            response = tx.query_row(
                "SELECT checkpoint,progress_ms FROM order_attempts WHERE run=?",
                [run],
                |r| Ok(json!({"checkpoint":r.get::<_,Option<String>>(0)?,
                              "progress_ms":r.get::<_,Option<i64>>(1)?})),
            )?;
        }
        AttemptUpdate::Evidence(key) => {
            dispatch::observe(
                &tx,
                run,
                Observation::Progress(&format!("tool:{}", sha256_hex(&key))),
            )?;
        }
        AttemptUpdate::Fault(fault) => {
            // Preserve the send boundary. A string in a model result cannot
            // authorize a retry or impersonate a transport failure.
            tx.execute(
                "UPDATE order_attempts SET waiting_for=? WHERE run=?",
                params![fault.code(), run],
            )?;
        }
    }
    tx.commit()?;
    Ok(if command_review {
        let mut outcome = ControlOutcome::plain(response);
        outcome.events.push(StoreEvent {
            project_name: project.name.clone(),
            agent_id: Some(actor),
            kind: "work_command_review".into(),
            payload: json!({"reason":"active_command_without_checkpoint"}),
        });
        outcome
    } else if connected {
        changed(&project.name, response)
    } else {
        ControlOutcome::plain(response)
    })
}

pub(super) fn preserve_sent(db: &Connection, run: &str) -> Result<()> {
    db.execute(
        "UPDATE order_attempts SET waiting_for='delivery_unknown_verify_receipt'
        WHERE run=? AND ended_ms IS NULL AND state IN ('sent','running')
          AND (waiting_for IS NULL OR waiting_for='active_command')",
        [run],
    )?;
    Ok(())
}

pub(super) fn finish(db: &Connection, run: &str, _reply: &Value, order: &mut Order) -> Result<()> {
    let Some((prior, cause)) = db
        .query_row(
            "SELECT state,waiting_for FROM order_attempts WHERE run=? AND ended_ms IS NULL",
            [run],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
    else {
        // Old writers could stage a Run without its own attempt row.
        return Ok(());
    };
    let mut settlement = retries::Outcome::Finished(None);
    let state = match order.state.as_str() {
        "CANCELLED" => {
            // A cancellation never establishes that the host was not sent
            // work. Keep the reservation just as an explicit cancel does.
            settlement = retries::Outcome::Unknown;
            "cancelled"
        }
        "FAILED"
            if prior == "claimed"
                && (cause.as_deref() == Some(AttemptFault::Startup.code())
                    || cause.as_deref() == Some(AttemptFault::Shutdown.code())
                    || cause.as_deref() == Some("interrupted_before_send")) =>
        {
            settlement = retries::Outcome::Unsent;
            let persistent = db
                .query_row(
                    "SELECT prev.state='interrupted' AND prev.waiting_for IS cur.waiting_for
                    AND prev.identity=cur.identity AND prev.round=cur.round
                 FROM order_attempts cur JOIN order_attempts prev
                   ON prev.uid=cur.uid AND prev.order_id=cur.order_id AND prev.rowid<cur.rowid
                 WHERE cur.run=? ORDER BY prev.rowid DESC LIMIT 1",
                    [run],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            if !persistent {
                db.execute(
                    "UPDATE order_attempts SET retry_ms=? WHERE run=?",
                    params![now_ms().saturating_add(RETRY_MS), run],
                )?;
                order.state = "READY".into();
                "interrupted"
            } else {
                order.state = "WAITING".into();
                order.note = "host_unavailable_review_required".into();
                order.attach_options(&json!({"options":[]}))?;
                "waiting"
            }
        }
        "FAILED"
            if cause.as_deref().is_some_and(|v| v != "active_command") && prior != "claimed" =>
        {
            order.note = cause.clone().unwrap();
            order.state = "WAITING".into();
            order.reconciliation = Some(run.into());
            order.pending = false;
            settlement = retries::Outcome::Unknown;
            "unknown"
        }
        "FAILED" => "failed",
        "WAITING" => {
            let reason = if !order.meeting_waits.is_empty() {
                "meeting"
            } else if !order.staffing_waits.is_empty() {
                "staffing"
            } else if order.question_id.is_some() {
                "answer"
            } else {
                "dependency"
            };
            dispatch::observe(db, run, Observation::Waiting(reason))?;
            "waiting"
        }
        _ => "completed",
    };
    if state == "completed" || cause.as_deref() == Some("active_command") {
        db.execute(
            "UPDATE order_attempts SET waiting_for=NULL WHERE run=?",
            [run],
        )?;
    }
    retries::settle(db, run, settlement)?;
    dispatch::end(db, run, state)
}

pub(super) fn recover(db: &Connection) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "UPDATE order_attempts SET state='unknown',ended_ms=? WHERE ended_ms IS NULL AND run NOT GLOB 'resident-*' AND NOT EXISTS
        (SELECT 1 FROM work_runs WHERE id=order_attempts.run AND ended_ms IS NULL)",
        [now_ms()],
    )?;
    retries::recover(&tx)?;
    // A confirmation is still an intent until output is sealed. Reuse the
    // accepted body only where it needs no filesystem or Git verification.
    // Staged replies and completed transactions are never overwritten.
    let pending = {
        let mut st = tx.prepare(
            "SELECT a.run,a.state,a.owner FROM order_attempts a JOIN work_runs w ON w.id=a.run
             WHERE a.ended_ms IS NULL AND w.ended_ms IS NULL AND w.result IS NULL",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (run, phase, actor) in pending {
        let choice = interaction::decision(&tx, &run)?;
        let reason = if choice["confirmed"] == true {
            if phase == "running"
                && choice["seal"].is_null()
                && choice["result"]["commit"].is_null()
                && choice["result"]["_scope_head"].is_null()
            {
                match interaction::assignment(&tx, &run, &actor) {
                    Ok(_) => {
                        tx.execute(
                            "UPDATE work_runs SET result=? WHERE id=?",
                            params![choice["result"].to_string(), run],
                        )?;
                        continue;
                    }
                    Err(e @ Error::Storage(_)) => return Err(e),
                    Err(_) => (),
                }
            }
            "confirmation_requires_verification"
        } else if phase == "claimed" {
            "interrupted_before_send"
        } else {
            "delivery_unknown_verify_receipt"
        };
        tx.execute(
            "UPDATE order_attempts SET waiting_for=? WHERE run=?",
            params![reason, run],
        )?;
        tx.execute(
            "UPDATE work_runs SET result=? WHERE id=?",
            params![json!({"error":reason}).to_string(), run],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn v22_skew_rebases_only_pre_send_backoff_once_across_restart() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = Connection::open(file.path()).unwrap();
        db.execute_batch("CREATE TABLE order_attempts(uid TEXT,order_id TEXT,state TEXT,retry_ms INTEGER,waiting_for TEXT);
            INSERT INTO order_attempts VALUES('p','u','unknown',NULL,'receipt'),('p','r','interrupted',900000000,NULL)").unwrap();
        assert_eq!(retry_delay(&db, 10_000).unwrap(), Some(RETRY_MS));
        drop(db);
        let db = Connection::open(file.path()).unwrap();
        assert_eq!(retry_delay(&db, 10_999).unwrap(), Some(1));
        assert_eq!(retry_delay(&db, 11_000).unwrap(), Some(0));
        assert_eq!(retry_delay(&db, 11_000).unwrap(), None);
        assert!(!can_resume(&db, "p", "u").unwrap());
        db.execute(
            "UPDATE order_attempts SET retry_ms=12000 WHERE order_id='r'",
            [],
        )
        .unwrap();
        assert_eq!(retry_delay(&db, 900_000_000).unwrap(), Some(0));
        assert_eq!(retry_delay(&db, 900_000_001).unwrap(), None);
        assert!(!can_resume(&db, "p", "u").unwrap());
    }
}
