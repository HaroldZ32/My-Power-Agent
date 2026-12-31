//! A registered item can require review while waiting, before the manager
//! sends, or after advice. Reuse the original binding and any existing attempt.
use super::*;

pub(in crate::store::work::personal) fn manager_review(
    db: &Connection,
    op: &str,
    saved: &Value,
) -> Result<ControlOutcome> {
    bound_review(db, op, saved, true)
}

pub(super) fn waiting_review(
    tx: &Transaction<'_>,
    op: &str,
    saved: &Value,
) -> Result<ControlOutcome> {
    bound_review(tx, op, saved, false)
}

fn bound_review(
    db: &Connection,
    op: &str,
    saved: &Value,
    delegated: bool,
) -> Result<ControlOutcome> {
    if db.is_autocommit() {
        return conflict("transaction_required");
    }
    let (key,call,call_turn,attempt,state,question)=db.query_row("SELECT s.request,m.call_id,c.turn,a.attempt,t.state,
            coalesce(m.question_id,(SELECT q.body->>'root_question_id' FROM chat_requests q
                WHERE q.turn=s.request AND q.body->>'operation_id'=m.operation_id ORDER BY q.seq LIMIT 1))
        FROM dispatch_items i JOIN dispatch_sources s ON s.id=i.source
        JOIN dispatch_call_items m ON m.operation_id=i.evidence AND m.source_id=i.source AND m.item=i.slot+1
        JOIN chat_calls c ON c.id=m.call_id AND c.session=s.session
        LEFT JOIN dispatch_actions a ON a.operation=m.operation_id AND a.source=i.source AND a.slot=i.slot AND a.uid=i.uid AND a.action='manager'
        LEFT JOIN dispatch_attempts t USING(action,operation,attempt)
        WHERE m.operation_id=?1 AND m.protocol=2 AND m.op_kind='root' AND m.call_id IS NOT NULL
            AND i.constraints_json->>'dispatch_protocol'=2 AND s.sealed=1 AND s.issuer='0' AND s.device='local'
            AND ((?2 AND t.state IN ('reserved','completed')) OR (NOT ?2 AND a.attempt IS NULL))
            AND NOT EXISTS(SELECT 1 FROM dispatch_actions d WHERE d.action='root' AND d.operation=m.operation_id)",
        params![op, delegated],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
            r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,Option<String>>(5)?)))
        .optional()?.ok_or_else(|| Error::Conflict("unbound_dispatch_item".into()))?;
    let parent = receipt(db, &key)?;
    current(db, &parent)?;
    if db.execute("UPDATE personal_turns SET updated_ms=updated_ms WHERE request_id=? AND body->>'dispatch_protocol'=2 AND coalesce(body->>'cancelling',0)=0",[&key])?!=1{
        return conflict("personal_turn_inactive");
    }
    if let Some(id)=db.query_row("SELECT id FROM chat_requests WHERE turn=? AND (body->>'operation_id'=? OR body->>'root_question_id'=?)
        AND state IN ('item_pending','item_deferred')",
        params![key,op,question],|r|r.get::<_,String>(0)).optional()?{
        return Ok(ControlOutcome::plain(json!({"state":"needs_review","request":id,"operation_id":op})));
    }
    let mut limits = saved.clone();
    limits["reviewed"] = json!(false);
    limits["review_sources"] = parent["review_sources"].clone();
    let mut effect = json!({"kind":"goal","action":"create","target":{"project":limits["project"],"instance":limits["project_ref"]},
        "input":limits["create"],"dispatcher":limits["manager"],"leader":limits["leader"],
        "secretary_direct":secretary_direct(&parent, &limits),
        "assignee":limits["resolved_assignee"]["agent"]});
    direct_effect(&mut effect, &limits);
    if delegated {
        effect["manager_state"] = json!(state);
        effect["attempt"] = json!(attempt);
    } else {
        check_sources(db, &parent, &call, &saved["review_sources"])?;
        // Bind the approval to the unmodified row as well as the specific
        // disclosure snapshot. No synthetic manager attempt is needed.
        effect["waiting_constraints"] = json!(sha256_hex(&saved.to_string()));
    }
    let review = sha256_hex(&json!([op, effect, limits]).to_string());
    let id = mint_random_hex(16)?;
    let root = question.as_deref().unwrap_or(&id);
    let body = json!({"dispatch_protocol":2,"operation_id":op,"root_question_id":root,"effect":effect,"manager_attempt":attempt,
        "limits":limits,"review_id":review,"review_sources":limits["review_sources"],"tool":"chat_goal","name":parent["name"],"original":parent["prompt"],
        "audience":"human:0","requester":parent["to"],"model":parent["model"],"call_turn":call_turn});
    let now = now_ms();
    let revision:i64=db.query_row("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
        SELECT ?1,?2,?3,?4,?5,'plan',coalesce(max(revision),0)+1,?6,'item_pending',?7,?8,?9
        FROM chat_requests WHERE turn=?4 AND (body->>'operation_id'=?10 OR body->>'root_question_id'=?11) RETURNING revision",
        params![id,field(&parent["to"],"identity")?,field(&parent,"session")?,key,call,review,now,now+WAIT_MS,body.to_string(),op,root],|r|r.get(0))?;
    Ok(ControlOutcome::plain(
        json!({"state":"needs_review","request":id,"revision":revision,"operation_id":op}),
    ))
}

pub(super) fn approve(tx: &Transaction<'_>, q: &Value, limits: &Value) -> Result<ControlOutcome> {
    let op = field(q, "operation_id")?;
    let attempt = field(q, "manager_attempt")?;
    let state = field(&q["effect"], "manager_state")?;
    let (raw,reply)=tx.query_row("SELECT i.constraints_json,t.receipt FROM dispatch_items i
        JOIN dispatch_actions a ON a.source=i.source AND a.slot=i.slot AND a.uid=i.uid AND a.operation=i.evidence
        JOIN dispatch_attempts t USING(action,operation,attempt)
        WHERE a.action='manager' AND a.operation=? AND a.attempt=? AND t.state=?",params![op,attempt,state],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional()?.ok_or_else(||Error::Conflict("stale_dispatch_attempt".into()))?;
    let mut prev: Value = decode(raw.clone())?;
    prev["reviewed"] = json!(true);
    prev["review_sources"] = limits["review_sources"].clone();
    if prev != *limits
        || tx.execute(
            "UPDATE dispatch_items SET constraints_json=? WHERE evidence=? AND constraints_json=?",
            params![limits.to_string(), op, raw],
        )? != 1
    {
        return conflict("dispatch_item_changed");
    }
    if state == "completed" {
        let reply: Value =
            decode(reply.ok_or_else(|| Error::Conflict("missing_manager_receipt".into()))?)?;
        manager_queue::validate_approval(tx, op, attempt, &reply)?;
        let mut result = issuance::create(tx, op, limits)?;
        manager_queue::approved_update(tx, op, attempt, &mut result)?;
        return Ok(result);
    }
    if state != "reserved" || reply.is_some() {
        return conflict("stale_dispatch_attempt");
    }
    let mut out = ControlOutcome::plain(json!({"operation_id":op,"state":"dispatched_to_manager"}));
    out.events.push(StoreEvent {
        project_name: String::new(),
        kind: "personal_manager_queue".into(),
        agent_id: None,
        payload: Value::Null,
    });
    manager_queue::approved_update(tx, op, attempt, &mut out)?;
    Ok(out)
}
