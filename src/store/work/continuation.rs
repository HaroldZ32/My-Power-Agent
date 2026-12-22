//! The work decision owns the seat. Memory is an independently retryable
//! projection, persisted with the decision and keyed by the original Run.
use super::*;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "work_captures")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE work_captures(
        run TEXT PRIMARY KEY REFERENCES work_runs(id) ON DELETE CASCADE,
        state TEXT NOT NULL, attempts INTEGER NOT NULL, retry_ms INTEGER NOT NULL,
        reason TEXT, final TEXT NOT NULL, updated_ms INTEGER NOT NULL);
        CREATE INDEX work_capture_due ON work_captures(state,retry_ms);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::CAPTURE_WRITER],
    )?;
    tx.commit()
}

pub(super) fn enqueue(
    db: &Connection,
    run: &str,
    o: &Order,
    reply: &Value,
    out: &Value,
    enabled: bool,
) -> Result<()> {
    let verified:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM work_runs w
        JOIN run_environments e ON e.run=w.id JOIN project_instances i ON i.uid=e.claim->>'instance' AND i.project=w.project
        JOIN person_profiles a ON a.agent=w.owner AND a.identity=e.claim->>'owner_identity'
        WHERE w.id=? AND w.ended_ms IS NOT NULL AND e.claim->>'meeting' IS NULL)",[run],|r|r.get(0))?;
    let private = matches!(
        reply["action"].as_str(),
        Some("meeting.open" | "staffing.request")
    ) || reply["actions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v["action"] == "meeting.open"));
    let (state, reason) = if !enabled {
        ("skipped", Some("capture_disabled"))
    } else if !verified {
        ("skipped", Some("unverified_owner"))
    } else if private {
        ("skipped", Some("private_request"))
    } else {
        ("pending", None)
    };
    let mut summary = json!({"state":o.state,"order_version":o.version,"version":out["version"]});
    if let Some(error) = out["error"].as_str() {
        summary["error"] = json!(error);
    } else {
        summary["commit"] = json!(o.commit);
        summary["snapshot_id"] = json!(o.snapshot_id);
    }
    db.execute(
        "INSERT INTO work_captures VALUES(?,?,0,0,?,?,?)",
        params![run, state, reason, summary.to_string(), now_ms()],
    )?;
    Ok(())
}

pub(super) fn recover(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE work_interactions SET receipt=json_set(receipt,'$.status','interrupted')
        WHERE kind='assistant' AND receipt->>'status'='running'",
        [],
    )?;
    db.execute(
        "UPDATE work_captures SET state='pending',retry_ms=0,reason='interrupted'
        WHERE state='collecting'",
        [],
    )?;
    Ok(())
}

pub(super) fn claim(db: &mut Connection) -> Result<ControlOutcome> {
    let tx = db.transaction()?;
    if crate::storage::maintenance::blocked(&tx)? {
        return Ok(ControlOutcome::plain(Value::Null));
    }
    let now = now_ms();
    let Some((run, at)) = tx
        .query_row(
            "SELECT run,retry_ms FROM work_captures WHERE state='pending'
        ORDER BY retry_ms,updated_ms,run LIMIT 1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
    else {
        return Ok(ControlOutcome::plain(Value::Null));
    };
    if at > now {
        return Ok(ControlOutcome::plain(json!({"delay_ms":at-now})));
    }
    let job = tx
        .query_row(
            "SELECT w.project,w.owner,w.order_id,i.memory_key,w.result,c.final,c.attempts
        FROM work_captures c JOIN work_runs w ON w.id=c.run JOIN run_environments e ON e.run=w.id
        JOIN person_profiles a ON a.agent=w.owner AND a.identity=e.claim->>'owner_identity'
        JOIN project_instances i ON i.uid=e.claim->>'instance' AND i.project=w.project
        WHERE c.run=? AND w.ended_ms IS NOT NULL AND e.claim->>'meeting' IS NULL",
            [&run],
            |r| {
                let final_state = stored_json(r.get(5)?)?;
                let mut reply = if final_state["error"].is_null() {
                    stored_json(r.get(4)?)?
                } else {
                    json!({})
                };
                if !reply.is_object() {
                    reply = json!({});
                }
                reply["final"] = final_state;
                Ok(
                    json!({"project":r.get::<_,String>(0)?,"owner":r.get::<_,String>(1)?,
                "order_id":r.get::<_,String>(2)?,"memory_key":r.get::<_,String>(3)?,
                "reply":reply,"attempt":r.get::<_,i64>(6)?+1,"run":run}),
                )
            },
        )
        .optional()?;
    if job.is_some() {
        tx.execute("UPDATE work_captures SET state='collecting',attempts=attempts+1,updated_ms=? WHERE run=?",params![now,run])?;
    } else {
        tx.execute("UPDATE work_captures SET state='skipped',reason='unverified_owner',updated_ms=? WHERE run=?",params![now,run])?;
    }
    tx.commit()?;
    Ok(ControlOutcome::plain(
        job.unwrap_or_else(|| json!({"skipped":true})),
    ))
}

pub(super) fn finish(
    db: &Connection,
    run: &str,
    attempt: i64,
    outcome: &str,
) -> Result<ControlOutcome> {
    let now = now_ms();
    let (state, reason, retry) = match outcome {
        "saved" => ("saved", None, 0),
        "disabled" => ("skipped", Some("capture_disabled"), 0),
        "retry" => (
            "pending",
            Some("memory_unavailable"),
            now + 500 * (1_i64 << attempt.clamp(1, 9)),
        ),
        _ => return invalid("invalid_capture_outcome"),
    };
    if db.execute(
        "UPDATE work_captures SET state=?,reason=?,retry_ms=?,updated_ms=?
        WHERE run=? AND state='collecting' AND attempts=?",
        params![state, reason, retry, now, run, attempt],
    )? != 1
    {
        return conflict("stale_capture_attempt");
    }
    Ok(ControlOutcome::plain(json!({"status":state})))
}

pub(super) fn status(db: &Connection, p: &str, run: &str) -> Result<Value> {
    db.query_row("SELECT c.state,c.attempts,c.retry_ms,c.reason,c.final,c.updated_ms FROM work_captures c
        JOIN work_runs w ON w.id=c.run JOIN run_environments e ON e.run=w.id
        JOIN project_instances i ON i.uid=e.claim->>'instance' AND i.project=w.project
        WHERE c.run=? AND w.project=?",params![run,p],|r|Ok(json!({"run":run,"state":r.get::<_,String>(0)?,
            "attempts":r.get::<_,i64>(1)?,"retry_ms":r.get::<_,i64>(2)?,"reason":r.get::<_,Option<String>>(3)?,
            "final":stored_json(r.get(4)?)?,"updated_ms":r.get::<_,i64>(5)?}))).optional()?
        .ok_or_else(||Error::NotFound("capture_not_found".into()))
}

pub(super) fn context(db: &Connection, p: &ProjectRecord, b: &Board, o: &Order) -> Result<Value> {
    let root = &b.orders[b.index(o.parent.as_ref().unwrap_or(&o.id))?];
    // This context is reconstructed from immutable run facts even when
    // memory, automatic recall and the embedding provider are all disabled.
    let mut stmt=db.prepare(
        "SELECT w.id,c.final,w.ended_ms,substr(w.result->>'checkpoint',1,1024),
            substr(w.result->>'remaining',1,1024),substr(w.result->>'handoff',1,1024)
         FROM work_runs w JOIN work_captures c ON w.id=c.run
         JOIN run_environments e ON e.run=w.id JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
         JOIN person_profiles a ON a.agent=w.owner AND a.identity=e.claim->>'owner_identity'
         WHERE w.project=? AND w.order_id=? AND w.owner=? AND w.ended_ms IS NOT NULL
            AND c.reason IS NOT 'private_request'
         ORDER BY w.rowid DESC LIMIT 6")?;
    let prior = stmt
        .query_map(params![p.name, o.id, o.owner], |r| {
            let mut row = stored_json(r.get(1)?)?;
            row["run"] = json!(r.get::<_, String>(0)?);
            row["ended_ms"] = json!(r.get::<_, i64>(2)?);
            for (i, k) in ["checkpoint", "remaining", "handoff"].iter().enumerate() {
                if let Some(v) = r.get::<_, Option<String>>(i + 3)? {
                    row[k] = json!(v);
                }
            }
            Ok(row)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"goal":{"id":root.id,"outcome":root.outcome,"acceptance":root.acceptance,"assistant_limit":root.assistant_limit},
        "order_id":o.id,"version":o.version,"outcome":o.outcome,"acceptance":o.acceptance,"questions":o.questions,
        "decisions":o.decisions,"feedback":o.feedback,"note":o.note,"latest_delivery":{"run":o.delivery_run,
         "commit":o.commit,"snapshot_id":o.snapshot_id,"evidence":o.result},"handover":o.handover,"recent":prior,
        "observed_ms":now_ms()}),
    )
}

pub(super) fn skills(db: &Connection, actor: &str, r: &Value) -> Result<Value> {
    let filter = r["query"].as_str().unwrap_or_default();
    if filter.len() > 512 {
        return invalid("invalid_skill_query");
    }
    let offset = r["offset"].as_i64().unwrap_or(0).clamp(0, 10000);
    let mut stmt=db.prepare("SELECT slug,content FROM work_skills WHERE agent=?
        AND (instr(lower(slug),lower(?2)) OR instr(lower(content),lower(?2))) ORDER BY slug LIMIT 9 OFFSET ?3")?;
    let mut rows = stmt
        .query_map(params![actor, filter, offset], |r| {
            Ok(json!({"slug":r.get::<_,String>(0)?,"content":r.get::<_,String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = (rows.len() == 9).then_some(offset + 8);
    rows.truncate(8);
    Ok(json!({"items":rows,"next":next}))
}

pub(super) fn assistant(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    o: &Order,
    run: &str,
    r: &Value,
    claim: &Value,
) -> Result<Value> {
    if p.status != "active"
        || interaction::decision(db, run)?["confirmed"] == true
        || o.version != claim["order_version"]
    {
        return conflict("assistant_scope_changed");
    }
    let root = &b.orders[b.index(o.parent.as_ref().unwrap_or(&o.id))?];
    let key = field(r, "request_id")?;
    validate_request_id(key)?;
    let role = field(r, "role")?;
    if !matches!(role, "reader" | "reviewer") || root.assistant_limit == 0 {
        return invalid("assistant_not_authorized");
    }
    let digest = field(r, "digest")?;
    let prior=db.query_row("SELECT digest,receipt,body FROM work_interactions WHERE run=? AND request_id=? AND kind='assistant'",
        params![run,key],|r|Ok((r.get::<_,String>(0)?,stored_json(r.get(1)?)?,stored_json(r.get(2)?)?))).optional()?;
    if let Some((old, mut receipt, mut scope)) = prior {
        check_request_match(old.as_str(), digest)?;
        if r["action"] == "assistant.reserve" {
            return Ok(
                json!({"status":receipt["status"],"answer":scope["answer"],"ticket":receipt["ticket"]}),
            );
        }
        if receipt["status"] != "running"
            || receipt["ticket"] != r["ticket"]
            || scope["revision"] != meetings::requirement(root)["revision"]
            || scope["appointment"] != claim["appointment"]
            || scope["seat"] != json!(b.seats[&o.owner])
        {
            return conflict("assistant_scope_changed");
        }
        let allowed = if let Some(grant) = claim["grant_id"].as_str() {
            db.query_row("SELECT EXISTS(SELECT 1 FROM goal_grants WHERE id=? AND expires_ms>? AND state IN ('active','exhausted'))",
                params![grant,now_ms()],|r|r.get(0))?
        } else {
            b.automatic
        };
        if allowed && r["answer"].is_string() {
            receipt["status"] = json!("completed");
            scope["answer"] = r["answer"].clone();
        } else {
            receipt["status"] = json!("interrupted");
        }
        db.execute(
            "UPDATE work_interactions SET body=?,receipt=? WHERE run=? AND request_id=?",
            params![scope.to_string(), receipt.to_string(), run, key],
        )?;
        return Ok(
            json!({"status":receipt["status"],"answer":scope["answer"],"ticket":receipt["ticket"]}),
        );
    }
    if r["action"] != "assistant.reserve" {
        return invalid("assistant_not_reserved");
    }
    let count: i64 = db.query_row(
        "SELECT count(*) FROM work_interactions WHERE kind='assistant'
        AND body->>'instance'=? AND body->>'goal'=?",
        params![claim["instance"].as_str(), root.id],
        |r| r.get(0),
    )?;
    if count >= root.assistant_limit.into() {
        return conflict("assistant_budget_exhausted");
    }
    let gate = grants::Gate::load(db, &p.name, b)?;
    if !gate.order(b, o) {
        return conflict("assistant_not_authorized");
    }
    let ticket = mint_random_hex(16)?;
    let mut extra = json!({"run":ticket});
    gate.record(db, &mut extra, "assistant", &root.id)?;
    if claim["grant_id"] != extra["grant_id"] {
        return conflict("assistant_scope_changed");
    }
    let scope = json!({"instance":claim["instance"],"goal":root.id,"revision":meetings::requirement(root)["revision"],
        "appointment":claim["appointment"],"seat":b.seats[&o.owner]});
    let receipt = json!({"role":role,"status":"running","ticket":ticket,"order_id":o.id});
    db.execute(
        "INSERT INTO work_interactions VALUES(?,?,?,'assistant',?,?,?,?)",
        params![
            run,
            key,
            ticket,
            digest,
            scope.to_string(),
            receipt.to_string(),
            now_ms()
        ],
    )?;
    Ok(json!({"status":"reserved","ticket":ticket,"seat":scope["seat"]}))
}
