//! An item card belongs to the original human turn. A continuation is a
//! queue entry for one decided leaf, never another authenticated instruction.
use super::*;
mod completion;
pub(in crate::store::work::personal) mod staffing;
use crate::secretary::staffing_protocol::{Runner, TriggerKind};
pub(in crate::store::work) use completion::finalize_card;

pub(super) fn parent(turn: &Value) -> Result<&str> {
    field(
        turn,
        if turn["resume_id"].is_string() {
            "parent_turn"
        } else {
            "request_id"
        },
    )
}

pub(super) fn ask(
    call: &Call<'_>,
    id: &str,
    kind: &str,
    resource: &Value,
    mut details: Value,
) -> Result<Value> {
    let key = parent(call.turn)?;
    let identity = field(&call.turn["to"], "identity")?;
    // Take SQLite's writer lock before reading the active set. The old
    // chat_one_request index deliberately only covers whole-turn waits.
    if call.db.is_autocommit()
        || call.db.execute(
            "UPDATE personal_turns SET updated_ms=updated_ms WHERE request_id=? AND identity=?
          AND body->>'session'=? AND status='generating' AND body->>'dispatch_protocol'=2
          AND coalesce(body->>'cancelling',0)=0",
            params![call.key(), identity, call.session()],
        )? != 1
    {
        return conflict("personal_turn_inactive");
    }
    if assignment::consumed_answer(call.db, call.turn)?
        && !(kind == "plan"
            && assignment::creation::answering(call.db, call.turn, call.tool, call.args)?)
    {
        return conflict("resume_already_consumed");
    }
    let root = call.turn["root_question_id"].as_str().unwrap_or(id);
    let operation = details["operation_id"]
        .as_str()
        .or_else(|| call.turn["operation_id"].as_str())
        .map(str::to_owned);
    if call.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_requests WHERE turn=?1
           AND state IN ('item_pending','item_deferred')
           AND (body->>'root_question_id'=?2 OR body->>'operation_id'=?3))",
        params![key, root, operation],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("item_request_pending");
    }
    if call.turn["resume_id"].is_string() && call.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_requests WHERE turn=? AND body->>'call_turn'=? AND body->>'root_question_id'=?)",
        params![key,call.key(),root],|r|r.get::<_,bool>(0))? {
        return conflict("resume_already_consumed");
    }
    if kind == "question" && call.turn["resume_id"].is_string() {
        if call.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM dispatch_call_items m
            LEFT JOIN dispatch_items i ON i.evidence=m.operation_id
            WHERE (m.question_id=?1 AND m.operation_id IS NOT ?2)
               OR (m.operation_id=?2 AND (i.uid IS NOT NULL OR EXISTS(
                   SELECT 1 FROM chat_requests q WHERE q.kind='plan' AND q.body->>'operation_id'=?2
                     AND NOT (q.state='superseded' AND q.decision->>'decision' IS 'edit')
                     AND NOT (q.state='obsolete' AND ?3 IS NOT NULL AND q.body->>'draft_ref' IS ?4
                         AND q.body->>'root_question_id'=?1 AND EXISTS(
                           SELECT 1 FROM personal_control_receipts c JOIN personal_turns p ON p.request_id=c.resume_id
                           WHERE c.card_ref=q.id AND c.draft_ref=?4 AND c.identity=q.identity AND c.session=q.session
                           AND c.action_kind='repreview' AND c.parent_turn=q.turn AND c.draft_revision=q.body->>'draft_revision'
                           AND p.body->>'resume_decision_id'=c.control_id AND p.body->>'operation_id'=?2))))))",
            params![root, operation,call.turn["repreview_card"].as_str(),call.turn["draft_ref"].as_str()],
            |row| row.get::<_, bool>(0),
        )? {
            return conflict("resume_already_consumed");
        }
        if operation.is_some()
            && details["create"].is_null()
            && call.turn["trigger_kind"] != "repreview"
        {
            let previous = get(call.db, field(call.turn, "resume_decision_id")?)?;
            details["create"] = previous["create"].clone();
            details["selected_instance"] = previous["selected_instance"].clone();
            if let Some(uid) = call.turn["continuation"]["instance"].as_str() {
                details["selected_instance"] = json!(uid);
            }
        }
    }
    if let Some(card) = call.turn["repreview_card"].as_str() {
        details["repreview_card"] = json!(card);
    }
    details["operation_id"] = json!(operation);
    details["root_question_id"] = json!(root);
    details["dispatch_protocol"] = json!(2);
    details["call_turn"] = json!(call.key());
    let revision:i64=call.db.query_row(
        "SELECT coalesce(max(revision),0)+1 FROM chat_requests WHERE turn=? AND body->>'root_question_id'=?",
        params![key, root], |r|r.get(0))?;
    seat_decision::stamp(&mut details, call.session(), id, revision)?;
    let now = now_ms();
    call.db.execute("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
        VALUES(?,?,?,?,?,?,?,?,'item_pending',?,?,?)",
        params![id,identity,call.session(),key,call.id,kind,revision,call.scope(resource),now,now+WAIT_MS,details.to_string()])?;
    let mut result = call.record(
        &json!({"kind":kind}),
        json!({"state":if kind=="question" {"needs_input"}else{"needs_review"},
        "request":id,"revision":revision,"root_question_id":root}),
    )?;
    if call.turn["staffing_resume"].is_object() || call.turn["runner"] == "platform" {
        result["_card_commit"] = json!(call.id);
    }
    Ok(result)
}

pub(super) fn check(db: &Connection, request: &Value, turn: &Value) -> Result<()> {
    if turn["dispatch_protocol"] != 2
        || !turn["resume_id"].is_null()
        || turn["session"] != request["session"]
        || turn["to"] != request["requester"]
        || turn["cancelling"] == true
        || request["audience"] != "human:0"
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_requests q JOIN chat_requests root
            ON root.id=q.body->>'root_question_id' AND root.turn=q.turn
            AND root.session=q.session AND root.identity=q.identity
            WHERE q.id=? AND q.identity=? AND root.body->>'root_question_id'=root.id)",
            params![field(request, "id")?, field(&turn["to"], "identity")?],
            |r| r.get::<_, bool>(0),
        )?
    {
        return conflict("chat_request_not_ready");
    }
    check_session(db, turn)
}

// Store only links and scheduling data. Read the original prompt and the
// exact answer at consumption time. Never copy a sibling's decision.
pub(super) fn enqueue(
    db: &Connection,
    request: &Value,
    turn: &Value,
    decision: &Value,
    reply: &Value,
    mut result: Value,
) -> Result<Value> {
    let key = field(request, "turn")?;
    let id = field(request, "id")?;
    let now = now_ms();
    let resume_id = mint_random_hex(16)?;
    let mut body = json!({"runner":Runner::Host,"trigger_kind":TriggerKind::Leaf,
        "resume_id":resume_id,"resume_decision_id":id,"decision_id":id,"parent_turn":key,
        "root_question_id":request["root_question_id"],"operation_id":request["operation_id"],
        "dispatch_protocol":2,"reply_protocol":1,"round":request["revision"],
        "to":turn["to"],"session":turn["session"],"progress":progress::initial(now)});
    if let Some(card) = request["repreview_card"].as_str() {
        body["repreview_card"] = json!(card);
    }
    if seat_decision::formatted(request) && decision["decision"] == "answer" {
        if decision["choices"].is_array() {
            let option = seat_decision::selected(request, decision)?;
            plans::seats::select(db, request, option, &mut body)?;
            body["runner"] = json!(Runner::Platform);
        } else {
            body["draft_ref"] = request["draft_ref"].clone();
            body["draft_revision"] = request["draft_revision"].clone();
        }
    }
    if request["tool"] == "chat_question" && body["operation_id"].is_string() {
        // The question has its own call id, but no business input. Preserve
        // the draft pointer across a clarification on an existing edit.
        if let Some((reference, revision)) = db
            .query_row(
                "SELECT d.draft_ref,d.draft_revision FROM staffing_drafts d JOIN personal_turns p
             ON p.body->>'draft_ref'=d.draft_ref AND p.body->>'operation_id'=d.operation_id
             WHERE p.request_id=? AND d.identity=? AND d.session=? AND d.parent_turn=?
               AND d.operation_id=? AND d.root_question_id=? AND d.audience='human:0'
             ORDER BY d.draft_revision DESC LIMIT 1",
                params![
                    request["call_turn"].as_str(),
                    turn["to"]["identity"].as_str(),
                    turn["session"].as_str(),
                    key,
                    body["operation_id"].as_str(),
                    body["root_question_id"].as_str()
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
        {
            body["draft_ref"] = json!(reference);
            body["draft_revision"] = json!(revision);
        }
    }
    result["resume_id"] = json!(resume_id);
    let editing = decision["decision"] == "edit";
    if editing {
        // A plan issued without a prior question becomes the root of its
        // revision chain. Never replace an earlier clarification root.
        if db.is_autocommit()
            || db.execute(
                "UPDATE dispatch_call_items SET question_id=coalesce(question_id,?1)
            WHERE operation_id=?2 AND protocol=2 AND (question_id IS NULL OR question_id=?1)",
                params![
                    field(request, "root_question_id")?,
                    field(request, "operation_id")?
                ],
            )? != 1
        {
            return conflict("stale_review");
        }
        plans::seats::edit(db, request, &mut body)?;
        result["state"] = json!("superseded");
    }
    if db.is_autocommit()
        || db.execute(
            "UPDATE chat_requests SET state=?,decision=?,receipt=?
          WHERE id=? AND turn=? AND revision=? AND expires_ms>? AND decision IS NULL
          AND state IN ('item_pending','item_deferred')",
            params![
                if editing { "superseded" } else { "answered" },
                decision.to_string(),
                result.to_string(),
                id,
                key,
                request["revision"].as_i64(),
                now
            ],
        )? != 1
    {
        return conflict("inactive_chat_request");
    }
    let mut recorded = reply.clone();
    if body["draft_ref"].is_string() {
        recorded["prior_input"] = json!({"mode":"seats","draft_ref":body["draft_ref"],"base_revision":body["draft_revision"]});
        recorded.as_object_mut().unwrap().remove("selected_option");
    }
    recorded["call_id"] = request["call_id"].clone();
    recorded["tool"] = request["tool"].clone();
    // A generic clarification on an edited office plan should retain the
    // business input, but never forward the human decision's local paths.
    if request["tool"] == "chat_question" && request["operation_id"].is_string() {
        let prior=db.query_row("SELECT c.result FROM chat_requests q
            JOIN chat_calls c ON c.id=q.call_id AND c.session=q.session AND c.turn=q.body->>'call_turn'
            WHERE q.turn=? AND q.session=? AND q.identity=? AND q.body->>'operation_id'=?
            AND q.body->>'root_question_id'=? AND q.body->>'reviewed_operation'=1
            AND q.state IN ('answered','superseded') AND c.result->>'state'='answered'
            ORDER BY q.seq DESC LIMIT 1",
            params![key,field(request,"session")?,field(&turn["to"],"identity")?,field(request,"operation_id")?,field(request,"root_question_id")?],
            |row|stored_json(row.get(0)?)).optional()?;
        if let Some(value) = prior {
            for k in ["prior_input", "change"] {
                if let Some(v) = value.get(k) {
                    recorded[k] = v.clone();
                }
            }
            recorded["resume_tool"] = value["tool"].clone();
        }
    }
    if db.execute(
        "UPDATE chat_calls SET result=? WHERE id=? AND session=? AND turn=? AND result->>'state'=?",
        params![
            recorded.to_string(),
            field(request, "call_id")?,
            field(request, "session")?,
            field(request, "call_turn")?,
            if editing {
                "needs_review"
            } else {
                "needs_input"
            }
        ],
    )? != 1
    {
        return conflict("stale_chat_decision");
    }
    db.execute(
        "INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms,queue_seq)
        VALUES(?,?,?,'queued',?,?,?,?)",
        params![
            field(&turn["to"], "identity")?,
            resume_id,
            sha256_hex(&json!([key, id]).to_string()),
            body.to_string(),
            now,
            now,
            next_queue_seq(db)?
        ],
    )?;
    matters::sync_decision(db, request, field(decision, "decision")?, reply)?;
    result["resume"] = receipt(db, &resume_id)?;
    Ok(result)
}

// Resolve the last explicit replacement from this operation's human edits.
// An intervening question or an edit of a different field must not revert
// the source. Paths remain local, outside the host-facing continuation.
pub(super) fn edit_sources(db: &Connection, turn: &mut Value, request: &Value) -> Result<()> {
    let Some(op) = request["operation_id"].as_str() else {
        return Ok(());
    };
    let decision = db
        .query_row(
            "SELECT decision FROM chat_requests WHERE turn=? AND session=? AND identity=?
         AND body->>'operation_id'=? AND body->>'root_question_id'=?
         AND body->>'reviewed_operation'=1 AND body->>'tool' IN ('chat_import','chat_project')
         AND kind='plan' AND state='superseded' AND decision->>'decision'='edit'
         AND decision->'local_sources' IS NOT NULL ORDER BY seq DESC LIMIT 1",
            params![
                parent(turn)?,
                field(turn, "session")?,
                field(&turn["to"], "identity")?,
                op,
                field(request, "root_question_id")?
            ],
            |row| stored_json(row.get(0)?),
        )
        .optional()?;
    if let Some(decision) = decision {
        turn["local_sources"] = json!(selected_sources(&decision)?);
    }
    Ok(())
}

pub(in crate::store::work::personal) fn hydrate(db: &Connection, t: &mut Value) -> Result<()> {
    let Some(id) = t["resume_id"].as_str() else {
        return Ok(());
    };
    if t["request_id"] != id {
        return conflict("invalid_resume");
    }
    let (parent, mut answer) = if t["trigger_kind"] == "repreview" {
        platform::check_repreview(db, t)?;
        let parent = db.query_row(
            "SELECT body FROM personal_turns WHERE request_id=? AND identity=?
            AND body->>'session'=? AND body->>'dispatch_protocol'=2 AND body->>'resume_id' IS NULL",
            params![
                field(t, "parent_turn")?,
                field(&t["to"], "identity")?,
                field(t, "session")?
            ],
            |r| stored_json(r.get(0)?),
        )?;
        (parent, Value::Null)
    } else {
        db.query_row(
        "SELECT p.body,c.result FROM personal_turns p
         JOIN chat_requests q ON q.turn=p.request_id AND q.identity=p.identity AND q.session=p.body->>'session'
         JOIN chat_calls c ON c.id=q.call_id AND c.session=q.session AND c.turn=q.body->>'call_turn'
         WHERE p.request_id=? AND p.identity=? AND q.session=? AND q.id=? AND q.receipt->>'resume_id'=?
           AND q.body->>'root_question_id'=? AND ((q.kind='question' AND q.state='answered' AND q.decision->>'decision'='answer')
               OR (q.kind='plan' AND q.state='superseded' AND q.decision->>'decision'='edit' AND q.body->>'reviewed_operation'=1))
           AND p.body->>'resume_id' IS NULL AND p.body->>'dispatch_protocol'=2
           AND c.result->>'state'='answered'",
         params![field(t,"parent_turn")?,field(&t["to"],"identity")?,field(t,"session")?,
             field(t,"resume_decision_id")?,id,field(t,"root_question_id")?],
         |r|Ok((stored_json(r.get(0)?)?,stored_json(r.get(1)?)?))).optional()?
         .ok_or_else(|| Error::Conflict("invalid_resume".into()))?
    };
    for k in [
        "model",
        "manager",
        "name",
        "manager_epoch",
        "leader_appointment",
        "dispatch_role",
        "business_reads",
        "origin_node",
        "assignment_office",
        "assignment_capability",
        "appointment_consent_format",
        "prompt",
        "local_sources",
        "review_required",
        "review_sources",
        "project_refs",
        "goal_refs",
        "project_set_ref",
    ] {
        if let Some(v) = parent.get(k) {
            t[k] = v.clone();
        }
    }
    let link = json!({"operation_id":t["operation_id"],"root_question_id":t["root_question_id"]});
    edit_sources(db, t, &link)?;
    // A subsequent read permit belongs to this execution, not the
    // original user turn. Preserve its payload until the next launch.
    if t["runner"] != "platform"
        && parent["model"]["origin"] == "secretary"
        && completion::binding(db, t)?
    {
        t["staffing_resume"] = staffing::scope(db, t, &mut answer)?;
        if t["decision_id"] != t["resume_decision_id"] {
            t["staffing_answer"] = answer.clone();
        }
    }
    if t["decision_id"] == t["resume_decision_id"] {
        t["continuation"] = answer;
    }
    t["source"] = json!("decision_resume");
    Ok(())
}

pub(in crate::store::work::personal) fn recover(db: &Connection, arm: bool) -> Result<()> {
    if db.is_autocommit() {
        let tx = db.unchecked_transaction()?;
        recover(&tx, arm)?;
        return Ok(tx.commit()?);
    }
    completion::recover(db)?;
    staffing::recover_edits(db)?;
    platform::recover(db, arm)?;
    // The persisted sent marker is written before the host can see a
    // prompt. A reservation that never reached it can safely rejoin FIFO.
    db.execute("UPDATE personal_turns SET status='queued',body=json_set(body,'$.progress.wake',?1)
        WHERE body->>'resume_id'=request_id AND status IN ('queued','generating')
          AND coalesce(body->>'cancelling',0)=0 AND body->>'runner' IS NOT 'platform'
          AND ((status='queued' AND body->>'$.progress.dispatch.phase' IS NULL
                AND (coalesce(body->>'starts',0)=0 OR body->>'decision_id'!=body->>'resume_decision_id' OR body->>'resume_rearmed'=body->>'round'))
             OR (body->>'$.progress.dispatch.phase'='reserved' AND body->>'$.progress.dispatch.attempt'=body->>'starts'))
          AND EXISTS(SELECT 1 FROM chat_requests q WHERE q.id=personal_turns.body->>'resume_decision_id'
           AND q.turn=personal_turns.body->>'parent_turn' AND q.identity=personal_turns.identity
           AND (q.state='answered' OR (q.state='superseded' AND q.decision->>'decision'='edit' AND q.body->>'reviewed_operation'=1))
           AND q.receipt->>'resume_id'=personal_turns.request_id)",[if arm {"turn"}else{"unsent"}])?;
    let mut interrupted=db.prepare("UPDATE personal_turns SET status='interrupted',updated_ms=?,body=json_set(body,'$.reason','service_restarted')
        WHERE body->>'resume_id' IS NOT NULL AND status IN ('queued','generating')
          AND body->>'runner' IS NOT 'platform' AND (status='generating' OR body->>'$.progress.wake' IS NOT ?) RETURNING body")?;
    let turns = interrupted
        .query_map(
            params![now_ms(), if arm { "turn" } else { "unsent" }],
            |r| stored_json(r.get(0)?),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for t in turns {
        project(db, &t)?;
    }
    Ok(())
}

pub(in crate::store::work::personal) fn unsent(db: &Connection) -> Result<Value> {
    let mut stmt=db.prepare("SELECT request_id FROM personal_turns WHERE status='queued' AND body->>'resume_id'=request_id AND body->>'$.progress.wake'='unsent' ORDER BY queue_seq")?;
    let keys = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut jobs = Vec::new();
    for key in keys {
        db.execute(
            "UPDATE personal_turns SET body=json_remove(body,'$.progress.wake') WHERE request_id=?",
            [&key],
        )?;
        jobs.push(receipt(db, &key)?);
    }
    Ok(json!(jobs))
}

// One durable result per decided leaf. The user sees it on the original
// utterance even when the normal finish callback was lost at shutdown.
pub(in crate::store::work::personal) fn project(db: &Connection, turn: &Value) -> Result<()> {
    let Some(parent) = turn["parent_turn"].as_str() else {
        return Ok(());
    };
    let decision = field(turn, "resume_decision_id")?;
    let mut result = json!({"request":decision,"answer":turn["answer"],"reason":turn["reason"]});
    if turn["resume_card"].is_object() {
        result["card"] = turn["resume_card"].clone();
    }
    let existing = db
        .query_row(
            "SELECT coalesce(body->'followups','[]') FROM personal_turns
        WHERE request_id=? AND identity=? AND body->>'session'=?",
            params![
                parent,
                field(&turn["to"], "identity")?,
                field(turn, "session")?
            ],
            |r| stored_json(r.get(0)?),
        )
        .optional()?;
    let Some(mut rows) = existing else {
        if result["card"].is_object() {
            return conflict("invalid_resume");
        }
        return Ok(());
    };
    let rows = rows
        .as_array_mut()
        .ok_or_else(|| Error::Conflict("invalid_resume".into()))?;
    if let Some(prior) = rows.iter_mut().find(|row| row["request"] == decision) {
        if prior == &result || prior["card"].is_object() {
            return Ok(());
        }
        *prior = result;
    } else {
        rows.push(result);
    }
    if db.execute(
        "UPDATE personal_turns SET body=json_set(body,'$.followups',json(?)),
        updated_ms=?,seen_ms=NULL WHERE request_id=?",
        params![json!(rows).to_string(), now_ms(), parent],
    )? != 1
    {
        return conflict("invalid_resume");
    }
    Ok(())
}

// The caller saves the control receipt before reading the inserted row back.
// No approval is copied: this run can only ask another question or present
// a new review, never dispatch the old effect.
pub(in crate::store::work::personal) fn repreview(
    db: &Connection,
    card: &Value,
    control_id: &str,
) -> Result<String> {
    let key = field(card, "turn")?;
    let parent = receipt(db, key)?;
    check(db, card, &parent)?;
    current(db, &parent)?;
    staffing::verify_plan(db, &parent, card)?;
    if db.is_autocommit() || !seat_decision::formatted(card) || card["tool"]!="chat_staffing"
        || card["decision"]["decision"]!="approve" || card["state"]!="obsolete"
        || card["receipt"]["reconcile_required"]==true || card["expires_ms"].as_i64().unwrap_or(0)<=now_ms()
        || !db.prepare("SELECT 1 FROM chat_requests q WHERE q.id=?1 AND q.state='obsolete'
           AND NOT EXISTS(SELECT 1 FROM chat_requests n WHERE n.turn=q.turn AND n.body->>'operation_id'=q.body->>'operation_id'
               AND (n.seq>q.seq OR n.state IN ('item_pending','item_deferred','executing')))
           AND NOT EXISTS(SELECT 1 FROM personal_turns p WHERE p.body->>'parent_turn'=q.turn
               AND p.body->>'operation_id'=q.body->>'operation_id' AND p.status IN ('queued','generating','waiting'))
           AND NOT EXISTS(SELECT 1 FROM personal_control_receipts c WHERE c.card_ref=q.id AND c.resume_id IS NOT NULL)")?
           .exists([field(card,"id")?])? {
        return conflict("activity_changed");
    }
    let now = now_ms();
    let resume = mint_random_hex(16)?;
    let mut body = json!({"runner":Runner::Platform,"trigger_kind":TriggerKind::Repreview,
        "resume_id":resume,"resume_decision_id":control_id,"decision_id":control_id,
        "parent_turn":key,"root_question_id":card["root_question_id"],"operation_id":card["operation_id"],
        "repreview_card":card["id"],"dispatch_protocol":2,"reply_protocol":1,"round":card["revision"],
        "to":parent["to"],"session":parent["session"],"progress":progress::initial(now)});
    platform::check_card(db, card, &parent)?;
    if db.execute(
        "UPDATE dispatch_call_items SET question_id=coalesce(question_id,?1)
            WHERE operation_id=?2 AND protocol=2 AND (question_id IS NULL OR question_id=?1)",
        params![
            field(card, "root_question_id")?,
            field(card, "operation_id")?
        ],
    )? != 1
    {
        return conflict("stale_review");
    }
    plans::seats::repreview(db, card, &mut body)?;
    db.execute("INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms,queue_seq)
        VALUES(?1,?2,?3,'queued',?4,?5,?5,?6)",
       params![field(&parent["to"],"identity")?,resume,sha256_hex(&json!([key,control_id]).to_string()),
        body.to_string(),now,next_queue_seq(db)?])?;
    Ok(resume)
}
