//! A progress receipt is immediate. A submission receipt records an intention
//! until host shutdown, sealed output, and the board decision all succeed.
use super::*;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "work_interactions")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE work_interactions(
        run TEXT NOT NULL REFERENCES work_runs(id) ON DELETE CASCADE,
        request_id TEXT NOT NULL,ticket TEXT NOT NULL UNIQUE,kind TEXT NOT NULL,
        digest TEXT NOT NULL,body TEXT NOT NULL,receipt TEXT NOT NULL,created_ms INTEGER NOT NULL,
        PRIMARY KEY(run,request_id));
        CREATE UNIQUE INDEX one_work_confirmation ON work_interactions(run) WHERE kind='confirm';",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::INTERACTION_WRITER],
    )?;
    tx.commit()
}

pub(super) fn decision(db: &Connection, run: &str) -> Result<Value> {
    let accepted = db
        .query_row(
            "SELECT body FROM work_interactions WHERE run=? AND kind='confirm'",
            [run],
            |r| stored_json(r.get(0)?),
        )
        .optional()?;
    if let Some(a) = accepted {
        return Ok(a);
    }
    let started: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_interactions WHERE run=? AND kind IN ('progress','checkpoint'))",
        [run],
        |r| r.get(0),
    )?;
    Ok(if started {
        json!({"result":{"error":"interactive_result_not_confirmed"}})
    } else {
        Value::Null
    })
}

pub(super) fn finalize(db: &Connection, run: &str, out: &Value, order: &Order) -> Result<()> {
    let row = db
        .query_row(
            "SELECT receipt FROM work_interactions WHERE run=? AND kind='confirm'",
            [run],
            |r| stored_json(r.get(0)?),
        )
        .optional()?;
    if let Some(mut receipt) = row {
        let success =
            out["error"].is_null() && !matches!(order.state.as_str(), "FAILED" | "CANCELLED");
        receipt["status"] = json!(if success { "completed" } else { "failed" });
        receipt["outcome"] = out.clone();
        receipt["order_version"] = json!(order.version);
        receipt["ended_ms"] = json!(now_ms());
        if success {
            receipt["commit"] = json!(order.commit);
            receipt["snapshot_id"] = json!(order.snapshot_id);
        } else {
            receipt["reason"] = json!(order.note);
            receipt["next"] = json!("inspect_run_and_retry");
        }
        db.execute(
            "UPDATE work_interactions SET receipt=? WHERE run=? AND kind='confirm'",
            params![receipt.to_string(), run],
        )?;
    }
    Ok(())
}

pub(super) fn lookup(db: &Connection, project: &str, actor: &str, ticket: &str) -> Result<Value> {
    db.query_row("SELECT t.receipt FROM work_interactions t JOIN work_runs r ON t.run=r.id
        JOIN run_environments e ON e.run=t.run JOIN project_instances i ON i.uid=e.claim->>'instance'
        WHERE t.ticket=?1 AND r.project=?2 AND i.project=?2 AND (?3='0' OR (r.owner=?3 AND
            e.claim->>'owner_identity'=(SELECT identity FROM person_profiles WHERE agent=?3)))",
        params![ticket,project,actor],|r|stored_json(r.get(0)?)).optional()?
        .ok_or_else(||Error::NotFound("work_receipt_not_found".into()))
}

pub(super) fn progress(db: &Connection, view: &mut Value) -> Result<()> {
    // Attach facts only to the orders already included by the viewer's board.
    // The data is public to the owner and the current project leadership.
    let mut stmt = db.prepare_cached(
        "SELECT body->>'text',created_ms FROM work_interactions
        WHERE run=? AND kind='progress' ORDER BY rowid DESC LIMIT 1",
    )?;
    for o in view["orders"].as_array_mut().into_iter().flatten() {
        let Some(run) = o["run"].as_str() else {
            continue;
        };
        if let Some(progress) = stmt
            .query_row([run], |r| {
                Ok(json!({"text":r.get::<_,String>(0)?,"created_ms":r.get::<_,i64>(1)?}))
            })
            .optional()?
        {
            o["progress"] = progress;
        }
    }
    Ok(())
}

pub(super) fn history(db: &Connection, project: &str, id: &str, owner: &str) -> Result<Value> {
    let mut st=db.prepare("SELECT t.receipt FROM work_interactions t JOIN work_runs r ON r.id=t.run
        JOIN run_environments e ON e.run=t.run JOIN project_instances i ON i.uid=e.claim->>'instance'
        JOIN person_profiles a ON a.identity=e.claim->>'owner_identity' AND a.agent=r.owner
        WHERE r.project=?1 AND i.project=?1 AND r.order_id=?2 AND r.owner=?3
        AND (t.kind!='checkpoint' OR
             CASE WHEN json_valid(t.receipt) THEN t.receipt->>'status'='saved' ELSE 0 END)
        ORDER BY t.created_ms DESC, t.rowid DESC LIMIT 8")?;
    let rows = st
        .query_map(params![project, id, owner], |r| stored_json(r.get(0)?))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

fn validate(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    run: &str,
    o: &Order,
    reply: &Value,
) -> Result<Option<Value>> {
    if !matches!(
        reply["action"].as_str(),
        Some(
            "submit"
                | "wait"
                | "scope.request"
                | "staffing.request"
                | "meeting.open"
                | "meeting.propose"
        )
    ) || reply.get("error").is_some()
        || reply.as_object().is_none_or(|obj| {
            obj.keys().any(|k| {
                k.starts_with('_') && !matches!(k.as_str(), "_scope_head" | "_changed_paths")
            })
        })
    {
        return invalid("invalid_work_result");
    }
    if p.snapshot_id.is_some() && crate::snapshot::reserved_fields(reply) {
        return invalid("snapshot_result_contains_reserved_fields");
    }
    if reply["action"] == "submit" {
        work_evidence(reply)?;
    }
    if reply["action"] == "wait" {
        field(reply, "note")?;
    }
    let mut preview = b.clone();
    let idx = preview.index(&o.id)?;
    preview.orders[idx].run = None;
    db.execute_batch("SAVEPOINT interactive_preview")?;
    let checked = preview
        .complete(db, p, &o.owner, &o.id, Completion::Preflight(run), reply)
        .and_then(|input| {
            knowledge::capture(db, p, &mut preview.orders[idx], run, reply)?;
            Ok(input)
        });
    db.execute_batch("ROLLBACK TO interactive_preview; RELEASE interactive_preview")?;
    checked
}

pub(super) fn assignment(
    tx: &Connection,
    run: &str,
    actor: &str,
) -> Result<(ProjectRecord, Board, String, Value)> {
    let (project,id,claim):(String,String,Value)=tx.query_row(
        "SELECT w.project,w.order_id,e.claim FROM work_runs w JOIN run_environments e ON e.run=w.id
         JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
         JOIN person_profiles a ON a.agent=w.owner AND a.identity=e.claim->>'owner_identity'
         WHERE w.id=? AND w.owner=? AND w.ended_ms IS NULL AND w.result IS NULL AND e.claim->>'meeting' IS NULL
           AND NOT EXISTS(SELECT 1 FROM order_attempts a WHERE a.run=w.id AND a.ended_ms IS NOT NULL)",
        params![run,actor],|r|Ok((r.get(0)?,r.get(1)?,stored_json(r.get(2)?)?))).optional()?
        .ok_or_else(||Error::Conflict("stale_run".into()))?;
    let p =
        Store::query_project(tx, &project)?.ok_or_else(|| Error::Conflict("stale_run".into()))?;
    let b = Board::load(tx, &p)?;
    let o = &b.orders[b.index(&id)?];
    if !b.enabled
        || !matches!(p.status.as_str(), "active" | "paused")
        || !o.owned_by(actor)
        || !b.seats.contains_key(actor)
        || o.run.as_deref() != Some(run)
        || o.state != "RUNNING"
        || claim["appointment"] != json!(b.appointments.get(actor))
    {
        return conflict("stale_run");
    }
    b.require_input(o)?;
    if !b.dispatch.permits(o) || !admission::active_on(tx, run, Some(&b))? {
        return conflict("write_permission_changed");
    }
    Ok((p, b, id, claim))
}

// The one-call form is deliberately smaller than an ordinary confirmation.
// No batch, approval, question, handoff, or caller-supplied preview is valid.
fn plain_submission(r: &Value, verification: bool) -> Result<()> {
    let result = &r["result"];
    if r.as_object().is_none_or(|m| m.len() != 3)
        || r["action"] != "submit_once"
        || !r["request_id"].is_string()
        || result["action"] != "submit"
        || !result["evidence"].is_string()
        || result
            .as_object()
            .is_none_or(|m| m.len() != if verification { 3 } else { 2 })
        || (verification && !result["passed"].is_boolean())
    {
        return invalid("invalid_member_submission");
    }
    work_evidence(result)?;
    Ok(())
}

pub(super) fn handle(
    db: &mut Connection,
    run: &str,
    actor: &str,
    r: &Value,
    observed: &Value,
) -> Result<ControlOutcome> {
    if r.to_string().len() > 65536 {
        return invalid("request_too_large");
    }
    let tx = db.transaction()?;
    let (p, b, id, claim) = assignment(&tx, run, actor)?;
    // A failed transport can still deliver a buffered frame before staging.
    // Only the durable receipt already in the ledger may be used from here.
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_attempts WHERE run=? AND
        waiting_for IS NOT NULL AND waiting_for!='active_command')",
        [run],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("stale_run");
    }
    let project = p.name.clone();
    let o = &b.orders[b.index(&id)?];
    // Check the durable run binding before replay or any checkpoint work.
    // A stale client may still offer operations absent from discovery.
    let joint = joint_member::bound(&tx, run)?;
    // Questions arrive here as a wait with options, even without choices.
    // Only a private pause and an observed submission can reach validation.
    if joint
        && (!matches!(
            r["action"].as_str(),
            Some("preview" | "confirm" | "read" | "receipt")
        ) || r["result"].get("options").is_some())
    {
        return invalid("invalid_work_tool_action");
    }
    let once = r["action"] == "submit_once";
    let action = if once {
        if p.snapshot_id.is_none()
            || claim["harness"] != "dsh"
            || b.leader(actor)
            || o.parent.is_none()
            || o.dispatch_scope.is_none()
            || o.git_check.is_some()
            || o.resolution.is_some()
            || o.write_paths.is_empty() != o.integration_check.is_some()
            || o.integration_check.as_ref().is_some_and(|check| {
                check["independent"] != false
                    || check["verifier"] != actor
                    || check["snapshot_id"] != claim["input"]
                    || check["revision"] != claim["revision"]
            })
        {
            return invalid("invalid_work_tool_action");
        }
        plain_submission(r, o.integration_check.is_some())?;
        // Keep the caller's original digest and the single confirmation
        // ledger. A retry must not need a new preview of a changing tree.
        "confirm"
    } else {
        field(r, "action")?
    };
    match action {
        "assistant.reserve" | "assistant.finish" => {
            let result = continuation::assistant(&tx, &p, &b, o, run, r, &claim)?;
            tx.commit()?;
            return Ok(ControlOutcome::plain(result));
        }
        "continuation" => return continuation::context(&tx, &p, &b, o).map(ControlOutcome::plain),
        "skills" => return continuation::skills(&tx, actor, r).map(ControlOutcome::plain),
        "read" => {
            let mut view = b.agent_page(&p, actor, r)?;
            if b.leader(actor) && personal::reports::answers::enabled() {
                personal::reports::members::follow_page(&tx, &p, &b, o, &claim, &mut view)?;
            }
            view["instance"] = claim["instance"].clone();
            view["observed_ms"] = json!(now_ms());
            view["receipts"] = history(&tx, &project, &id, actor)?;
            view["assigned_order"] = json!(id);
            progress(&tx, &mut view)?;
            return Ok(ControlOutcome::plain(view));
        }
        "receipt" => {
            return Ok(ControlOutcome::plain(lookup(
                &tx,
                &project,
                actor,
                field(r, "ticket")?,
            )?))
        }
        "checkpoint" => models::check_fields(r, &["action", "request_id"])?,
        "preview" | "confirm" | "progress" | "writable" => {}
        _ => return invalid("invalid_work_tool_action"),
    }
    let digest = sha256_hex(&r.to_string());
    let key = if matches!(action, "progress" | "confirm" | "checkpoint") {
        let key = field(r, "request_id")?;
        validate_request_id(key)?;
        if let Some((prior, value)) = tx
            .query_row(
                "SELECT digest,receipt FROM work_interactions WHERE run=? AND request_id=?",
                params![run, key],
                |r| Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?)),
            )
            .optional()?
        {
            check_request_match(&prior, &digest)?;
            return Ok(ControlOutcome::plain(value));
        }
        key
    } else {
        ""
    };
    if action == "confirm" && observed["retry_only"] == true {
        return Ok(ControlOutcome::plain(Value::Null));
    }
    let (observed, review_id) = if once {
        (&observed["snapshot"], &observed["review_id"])
    } else {
        (observed, &r["review_id"])
    };
    if decision(&tx, run)?["confirmed"] == true {
        return conflict("run_submission_locked");
    }
    if p.status != "active" && action == "progress" {
        return conflict("project_not_active");
    }
    // Child reports wake an active Leader by setting pending and bumping
    // the root version. As at snapshot capture, this does not revise the
    // assignment. Preview still checks each cited delivery, and confirmation
    // binds the exact live version to the ticket.
    let notified = o.parent.is_none()
        && o.pending
        && b.leader(actor)
        && claim["order_version"]
            .as_u64()
            .is_some_and(|v| v < o.version)
        && claim["acceptance"] == o.acceptance;
    if claim["order_version"] != o.version && !notified {
        return conflict("stale_run_version");
    }
    if action == "writable" {
        return Ok(ControlOutcome::plain(json!(true)));
    }
    if action == "checkpoint" {
        checkpoint::eligible(&tx, run, actor)?;
        if observed["retry_only"] == true {
            return Ok(ControlOutcome::plain(Value::Null));
        }
    }
    let at = now_ms();
    let mut receipt = json!({"run":run,"order_id":id,"created_ms":at,"request_id":key,"ticket":mint_random_hex(16)?});
    let body = if action == "checkpoint" {
        checkpoint::record(&tx, run, actor, observed, &mut receipt)?
    } else if action == "progress" {
        let text = field(r, "text")?;
        if text.len() > 2048 {
            return invalid("progress_too_long");
        }
        // A report belongs to the interaction ledger. A new request ID or
        // different prose cannot establish progress or clear a CPU alert.
        if text.trim().is_empty() {
            return invalid("missing_work_checkpoint");
        }
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM order_attempts WHERE run=? AND ended_ms IS NULL)",
            [run],
            |r| r.get::<_, bool>(0),
        )? {
            return conflict("stale_order_attempt");
        }
        receipt["status"] = json!("recorded");
        receipt["text"] = json!(text);
        json!({"text":text})
    } else {
        let mut reply = r["result"].clone();
        if reply
            .as_object()
            .is_none_or(|fields| fields.keys().any(|k| k.starts_with('_')))
        {
            return invalid("invalid_work_result");
        }
        for key in ["_scope_head", "_changed_paths"] {
            if !observed[key].is_null() {
                reply[key] = observed[key].clone();
            }
        }
        if p.snapshot_id.is_some() && !observed["seal"].is_string() {
            return invalid("missing_workspace_preview");
        }
        let input = validate(&tx, &p, &b, run, o, &reply)?;
        let review = if let Some(binding) = &input {
            receipt["revision_input"] = binding.clone();
            sha256_hex(&json!([run, id, o.version, reply, observed, binding]).to_string())
        } else {
            sha256_hex(&json!([run, id, o.version, reply, observed]).to_string())
        };
        if action == "preview" {
            let mut out = json!({"status":"preflight","review_id":review,
                "order_id":id,"order_version":o.version,"changed":observed["changed"]});
            if let Some(binding) = input {
                out["revision_input"] = binding;
            }
            return Ok(ControlOutcome::plain(out));
        }
        if review_id.as_str() != Some(review.as_str()) {
            return conflict("work_preview_changed");
        }
        receipt["status"] = json!("accepted");
        // History exposes receipts to later runs. Keep the caller's untrusted
        // idempotency key solely in the ledger for a sealed comparison.
        if joint {
            receipt
                .as_object_mut()
                .expect("receipt object")
                .remove("request_id");
        }
        if once {
            receipt["submission_mode"] = json!("submit_once");
        }
        let base: Option<String> = tx.query_row(
            "SELECT host->>'workspace_commit' FROM run_environments WHERE run=?",
            [run],
            |r| r.get(0),
        )?;
        json!({"confirmed":true,"result":reply,"seal":observed["seal"],"workspace_commit":base})
    };
    tx.execute(
        "INSERT INTO work_interactions VALUES(?,?,?,?,?,?,?,?)",
        params![
            run,
            key,
            receipt["ticket"].as_str(),
            action,
            digest,
            body.to_string(),
            receipt.to_string(),
            at
        ],
    )?;
    tx.commit()?;
    Ok(changed(&project, receipt))
}

#[test]
fn member_submit_once_evidence_uses_unicode_scalars_and_preserves_the_exact_value() {
    let attempt = |value: &str| {
        plain_submission(
            &json!({"action":"submit_once","request_id":"r",
            "result":{"action":"submit","evidence":value}}),
            false,
        )
    };
    for unit in ["a", "界", "🟩"] {
        let edge = unit.repeat(WORK_EVIDENCE_CHARS);
        assert!(attempt(&edge).is_ok());
        assert_eq!(
            attempt(&(edge + "a")).unwrap_err().code(),
            "evidence_too_long"
        );
    }
    for invalid in ["", " \n\t", "a\0b"] {
        assert_eq!(attempt(invalid).unwrap_err().code(), "invalid_evidence");
    }
    // Other work fields keep their existing byte budgets.
    assert!(field(&json!({"note":"界".repeat(2000)}), "note").is_err());
}

#[test]
fn member_submit_once_is_an_exact_result_not_a_batch_or_an_approval() {
    let request = json!({"action":"submit_once","request_id":"r",
        "result":{"action":"submit","evidence":mint_random_hex(12).unwrap()}});
    assert!(plain_submission(&request, false).is_ok());
    assert!(plain_submission(&request, true).is_err());
    for passed in [json!(true), json!(false), json!(1), Value::Null] {
        let mut check = request.clone();
        check["result"]["passed"] = passed.clone();
        assert_eq!(plain_submission(&check, true).is_ok(), passed.is_boolean());
        assert!(plain_submission(&check, false).is_err());
    }
    for key in [
        "actions",
        "approval",
        "handoff",
        "review_id",
        "scope",
        "snapshot_id",
        "knowledge",
        "_changed_paths",
    ] {
        let mut tampered = request.clone();
        tampered["result"][key] = Value::Null;
        assert!(plain_submission(&tampered, false).is_err(), "{key}");
        let mut outer = request.clone();
        outer[key] = Value::Null;
        assert!(plain_submission(&outer, false).is_err(), "{key}");
    }
    for action in [
        "wait",
        "scope.request",
        "meeting.propose",
        "confirm",
        "accept",
    ] {
        let mut other = request.clone();
        other["result"]["action"] = json!(action);
        assert!(plain_submission(&other, false).is_err(), "{action}");
    }
}
