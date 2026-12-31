//! A separate human review can authorize the original work after a narrower
//! staffing decision. Never reopen the roster or edit its saved choice.
use super::*;
use crate::secretary::SUPPLEMENT_REVIEW_FORMAT as FORMAT;
use facts::Record;

fn stale() -> Error {
    Error::Conflict("stale_execution_review".into())
}

fn offered(r: &Record, f: &Facts, flight: InFlight) -> bool {
    let proof = &f.personnel["appointments"];
    r.needs_appointment
        && r.intent == Intent::Execute
        && r.dispatch.is_none()
        && f.staffing_done
        && !f.execution
        && f.authorized
        && !f.withdrawn
        && !f.root
        && !f.paused
        && !f.question
        && !f.question_closed
        && !f.conflicting
        && !f.review
        && !f.unknown
        && !f.board_required
        && f.sources_ready
        && f.project == Binding::Bound
        && !f.leader_changed
        && !f.manager_changed
        && !f.retired_host
        && f.flight == flight
        && matches!(f.route, Route::Manager | Route::Offline)
        && proof["execution"]["operation_id"] == r.operation
        && matches!(
            proof["execution"]["choice"].as_str(),
            Some("team_only" | "defer" | "record")
        )
}

fn effect(r: &Record, proof: &Value) -> Value {
    json!({"kind":"execution_review","assignment_format":FORMAT,"assignment_ref":r.id,
        "assignment_revision":r.revision,"operation_id":r.operation,"project":r.project,"project_ref":r.uid,
        "goal":r.goal,"limits":r.constraints,"inbound":proof["grant"]["inbound"],
        "manager":r.ceiling["office"]["agent"],"manager_epoch":r.ceiling["office"]["epoch"],
        "leader":proof["leader"]["id"],"appointment":proof["leader"]["appointment"],
        "staffing_operation":proof["operation_id"],"staffing_review":proof["review_id"],
        "draft_revision":proof["draft_revision"],"prior":proof["execution"]["choice"],
        "receipt_digest":sha256_hex(&proof.to_string())})
}
fn review(id: &str, turn: &str, call: &str, session: &str, effect: &Value) -> String {
    sha256_hex(&json!([FORMAT, id, turn, call, session, effect]).to_string())
}

// A review has no new assignment revision. Still reserve the same command
// slot as a normal edit, even if transport retries with a fresh call id.
pub(super) fn check_item(db: &Connection, input: &Input<'_>, args: &Value) -> Result<()> {
    let turn = field(input.turn, "request_id")?;
    let item = args["item"].as_i64();
    if db
        .prepare(
            "SELECT 1 FROM chat_calls WHERE turn=?1 AND tool='assignment_revise'
        AND args->>'item'=?2 AND args->>'$.changes.request_execution'=1
        AND result->>'state'='needs_review' AND args!=?3",
        )?
        .exists(params![turn, item, args.to_string()])?
        || args["changes"].get("request_execution").is_some()
            && db
                .prepare(
                    "SELECT 1 FROM assignment_revisions WHERE turn=? AND kind='revise' AND item=?",
                )?
                .exists(params![turn, item])?
    {
        return conflict("assignment_item_changed");
    }
    Ok(())
}

pub(super) fn propose(db: &Connection, input: &Input<'_>, args: &Value) -> Result<Value> {
    let t = input.turn;
    let id = field(args, "assignment_ref")?;
    let r = facts::load(db, id)?;
    let turn = field(t, "request_id")?;
    let session = field(t, "session")?;
    if args["changes"] != json!({"request_execution":true})
        || !args.as_object().is_some_and(|o| o.len() == 4)
        || !args["item"].as_i64().is_some_and(|i| i > 0)
        || args["expected_revision"] != r.revision
        || t["review_required"] == true
        || t["source"] != "local_human_composer"
        || !t["resume_id"].is_null()
        || !t["parent_turn"].is_null()
        || t["appointment_consent_format"] != crate::secretary::APPOINTMENT_CONSENT_FORMAT
        || t["session"] != r.authority["session"]
        || t["to"]["identity"] != r.audience
        || !r.visible(db, &r.audience)?
        || !view::shown(db, t, id, r.revision)?
    {
        return Err(stale());
    }
    let existing=db.query_row("SELECT id,revision,state FROM chat_requests
       WHERE identity=?1 AND session=?2 AND body->>'operation_id'=?3 AND body->>'assignment_revision'=?4
       AND body->>'$.effect.assignment_format'=?5 AND (turn=?6 OR state IN ('item_pending','item_deferred'))
       ORDER BY seq DESC LIMIT 1",params![r.audience,session,r.operation,r.revision,FORMAT,turn],
       |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?,row.get::<_,String>(2)?))).optional()?;
    if let Some((card, rev, state)) = existing {
        if !matches!(state.as_str(), "item_pending" | "item_deferred") {
            return Err(stale());
        }
        return Ok(
            json!({"state":"needs_review","request":card,"revision":rev,"operation_id":r.operation}),
        );
    }
    let f = r.facts(db)?;
    if !offered(&r, &f, InFlight::None)
       || !db.prepare("SELECT 1 FROM personal_turns t JOIN chat_plan_steps s ON s.step='team'
         JOIN chat_requests q ON q.id=s.request JOIN personal_turns original ON original.request_id=q.turn
         WHERE t.request_id=?1 AND s.request=?2 AND t.seq>original.seq AND t.created_ms>=s.created_ms")?
        .exists(params![turn,f.personnel["appointments"]["request"].as_str()])? {
        return Err(stale());
    }
    let card = mint_random_hex(16)?;
    let e = effect(&r, &f.personnel["appointments"]);
    let digest = review(&card, turn, input.call, session, &e);
    let body = json!({"dispatch_protocol":2,"operation_id":r.operation,"root_question_id":card,
        "effect":e,"review_id":digest,"tool":"assignment_revise","assignment_ref":id,"assignment_revision":r.revision,
        "name":t["name"],"original":t["prompt"],"audience":"human:0","requester":t["to"],"model":t["model"],
        "review_sources":t["review_sources"]});
    let now = now_ms();
    let rev:i64=db.query_row("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
        SELECT ?1,?2,?3,?4,?5,'plan',coalesce(max(revision),0)+1,?6,'item_pending',?7,?8,?9
        FROM chat_requests WHERE body->>'operation_id'=?10 RETURNING revision",
        params![card,r.audience,session,turn,input.call,digest,now,now+86_400_000,body.to_string(),r.operation],|row|row.get(0))?;
    Ok(json!({"state":"needs_review","request":card,"revision":rev,"operation_id":r.operation}))
}

// Reconstruct both the approved effect and its human source from durable rows.
// No later manager result or chat text can supply this second permission.
pub(super) fn approved(db: &Connection, r: &Record, proof: &Value) -> Result<Value> {
    if !matches!(
        proof["execution"]["choice"].as_str(),
        Some("team_only" | "defer" | "record")
    ) {
        return Ok(Value::Null);
    }
    let expected = effect(r, proof);
    let hit = db
        .query_row(
            "SELECT q.id,q.turn,q.call_id,q.body->>'review_id',q.session
        FROM chat_requests q JOIN personal_turns t ON t.request_id=q.turn AND t.identity=q.identity
        JOIN chat_calls c ON c.id=q.call_id AND c.session=q.session AND c.turn=q.turn
        WHERE q.identity=?1 AND q.session=?2 AND q.kind='plan' AND q.state='done'
          AND q.body->>'assignment_ref'=?3 AND q.body->>'assignment_revision'=?4
          AND q.body->>'operation_id'=?5 AND q.body->>'tool'='assignment_revise'
          AND q.body->>'audience'='human:0' AND q.body->>'root_question_id'=q.id
          AND q.body->>'effect'=?6 AND q.body->>'review_id'=q.scope
          AND q.decision->>'decision'='approve' AND q.decision->>'presented_format'=?7
          AND q.decision->>'review_id'=q.scope AND q.decision->>'id'=q.id
          AND q.decision->>'revision'=q.revision AND q.receipt->>'request'=q.id
          AND q.receipt->>'review_id'=q.scope AND q.receipt->>'state'='execution_authorized'
          AND c.tool='assignment_revise' AND c.args->>'assignment_ref'=?3
          AND c.args->>'expected_revision'=?4 AND c.args->>'changes'='{\"request_execution\":true}'
          AND c.result->>'request'=q.id AND c.result->>'revision'=q.revision
          AND t.body->>'origin_node'=?8 AND t.body->>'appointment_consent_format'=?9
          AND t.body->>'source'='local_human_composer' AND t.body->>'session'=q.session
          AND t.body->>'to'=q.body->>'requester' AND t.body->>'$.to.identity'=q.identity
          AND t.body->>'$.model.origin'='secretary' AND t.body->>'prompt'=q.body->>'original'
          AND t.body->>'parent_turn' IS NULL AND t.body->>'resume_id' IS NULL
          AND t.body->>'cancelling' IS NOT 1 AND t.body->>'reason' IS NOT 'cancelled'
          AND t.body->>'review_required' IS NOT 1
          AND EXISTS(SELECT 1 FROM chat_plan_steps s JOIN chat_requests roster ON roster.id=s.request
             JOIN personal_turns original ON original.request_id=roster.turn WHERE s.step='team' AND s.request=?10
              AND t.seq>original.seq AND t.created_ms>=s.created_ms)
        ORDER BY q.seq DESC LIMIT 1",
            params![
                r.audience,
                r.authority["session"].as_str(),
                r.id,
                r.revision,
                r.operation,
                expected.to_string(),
                FORMAT,
                origin(db)?,
                crate::secretary::APPOINTMENT_CONSENT_FORMAT,
                proof["request"].as_str()
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((id, turn, call, digest, session)) = hit else {
        return Ok(Value::Null);
    };
    if digest == review(&id, &turn, &call, &session, &expected) {
        return Ok(json!({"request":id,"review_id":digest}));
    }
    Ok(Value::Null)
}

pub(in crate::store::work) fn approve(
    tx: &Transaction<'_>,
    q: &Value,
    req: &Value,
) -> Result<ControlOutcome> {
    let card = field(q, "id")?;
    let r = facts::load(tx, field(q, "assignment_ref")?)?;
    let f = r.facts(tx)?;
    if req["decision"] != "approve"
        || req["presented_format"] != FORMAT
        || !offered(&r, &f, InFlight::Approval)
        || q["effect"] != effect(&r, &f.personnel["appointments"])
        || !r.visible(tx, &r.audience)?
    {
        return Err(stale());
    }
    let result = json!({"id":card,"request":card,"turn":q["turn"],"revision":q["revision"],
        "review_id":q["review_id"],"operation_id":r.operation,"assignment_ref":r.id,"assignment_revision":r.revision,
        "state":"execution_authorized","claimed":false});
    if tx.execute("UPDATE chat_requests SET state='done',decision=?1,receipt=?2
        WHERE id=?3 AND revision=?4 AND decision IS NULL AND state IN ('item_pending','item_deferred') AND expires_ms>?5",
        params![req.to_string(),result.to_string(),card,q["revision"].as_i64(),now_ms()])?!=1{
        return conflict("inactive_chat_request");
    }
    let current = r.facts(tx)?;
    if !current.execution
        || current.flight != InFlight::None
        || current.personnel["supplement"]["request"] != card
    {
        return Err(stale());
    }
    outbox::register(tx, &r.id)?;
    Ok(ControlOutcome::plain(result))
}
