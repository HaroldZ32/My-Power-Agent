//! Reuse the typed manager decision and the human item-review transport.
//! An assignment is not a synthetic chat_goal call. Its own latest revision
//! identifies both the submitting turn and the disclosure snapshot.
use super::*;
pub(in crate::store::work) mod direct;

pub(in crate::store::work) fn assignment_limits(
    db: &Connection,
    id: &str,
    revision: i64,
    frozen: &Value,
    spec: &Create,
) -> Result<Value> {
    let (turn,call,sources)=db.query_row("SELECT r.turn,coalesce(r.call_id,r.authority->>'$.answer.call'),
            coalesce(r.authority->'disclosures','null')
        FROM assignment_revisions r JOIN assignments a ON a.id=r.assignment_id AND a.revision=r.revision
        JOIN chat_calls c ON c.id=coalesce(r.call_id,r.authority->>'$.answer.call')
         AND c.session=r.authority->>'session' AND c.tool='assignment_'||r.kind
         AND c.turn=coalesce(r.authority->>'$.answer.resume',r.turn)
        WHERE a.id=? AND r.revision=? AND r.kind!='withdraw'",
        params![id,revision],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,stored_json(row.get(2)?)?)))
        .optional()?.ok_or_else(||Error::Conflict("assignment_source_unavailable".into()))?;
    let mut t = receipt(db, &turn)?;
    current(db, &t)?;
    if t["business_reads"] != true
        || t["model"]["origin"] != "secretary"
        || t["source"] != "local_human_composer"
        || t["cancelling"] == true
        || t["reason"] == "cancelled"
        || (t["review_required"] == true
            && t["review_sources"].as_array().is_none_or(Vec::is_empty))
    {
        return conflict("assignment_source_unavailable");
    }
    check_sources(db, &t, &call, &sources)?;
    // Service versions can change before reservation when an offline manager
    // gains a profile. Re-evaluate the frozen and live grants now. Once
    // reserved, the original version stays on the ticket. Issuance checks
    // any later version against the uninterrupted assignment grant.
    let mut entry = frozen.clone();
    entry["manager_version"] = json!(secretary::Service::load(db)?.version());
    t["project_refs"] = json!([entry]);
    t["goal_refs"] = json!([]);
    let mut limits = scoped_constraints(db, &t, spec, Some((id, revision)))?;
    if (!limits["manager"].is_string()
        && limits["assignment_direct_format"] != crate::secretary::ASSIGNMENT_DIRECT_FORMAT)
        || !limits["appointment"].is_string()
        || (frozen["goal_only"] != true
            && !secretary::report_access(
                db,
                field(&limits, "project")?,
                field(&limits, "project_ref")?,
            )?)
    {
        return conflict("manager_not_authorized");
    }
    // Freeze the recipient's identity with the operation. A submitted
    // ticket must still be authenticatable while the project is paused.
    let owner = field(&limits, "leader")?;
    limits["leader_identity"] = json!(address::person(db, owner)?.address.identity);
    Ok(limits)
}

fn effect(limits: &Value, attempt: &str, state: &str) -> Value {
    json!({"kind":"goal","action":"create","target":{"project":limits["project"],"instance":limits["project_ref"]},
        "input":limits["create"],"dispatcher":limits["manager"],"leader":limits["leader"],
        "manager_epoch":limits["manager_epoch"],"assignment_ref":limits["assignment_ref"],
        "assignment_revision":limits["assignment_revision"],"assignment_format":crate::secretary::ASSIGNMENT_REVIEW_FORMAT,
        "assignee":limits["resolved_assignee"]["agent"],"manager_state":state,"attempt":attempt})
}

pub(in crate::store::work) fn assignment_review(
    db: &Connection,
    op: &str,
    limits: &Value,
) -> Result<ControlOutcome> {
    if db.is_autocommit() {
        return conflict("transaction_required");
    }
    let (turn,call,attempt,state)=db.query_row("SELECT r.turn,coalesce(r.call_id,r.authority->>'$.answer.call'),a.attempt,t.state
        FROM assignments x JOIN assignment_revisions r ON r.assignment_id=x.id AND r.revision=x.revision
        JOIN dispatch_actions a ON a.operation=x.operation_id AND a.source=x.source_id AND a.slot=x.item-1 AND a.uid=x.bound_uid
        JOIN dispatch_items i USING(uid,source,slot)
        JOIN dispatch_attempts t USING(action,operation,attempt)
        WHERE x.operation_id=? AND x.id=? AND x.revision=? AND a.action='manager' AND t.state IN ('reserved','completed')
        AND i.constraints_json=? AND x.withdrawn_ms IS NULL AND NOT EXISTS(SELECT 1 FROM dispatch_actions d WHERE d.operation=x.operation_id AND d.action='root')",
        params![op,limits["assignment_ref"].as_str(),limits["assignment_revision"].as_i64(),limits.to_string()],
        |row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?)))?;
    let parent = receipt(db, &turn)?;
    current(db, &parent)?;
    let effect = effect(limits, &attempt, &state);
    let review = sha256_hex(&json!([op, effect, limits]).to_string());
    let id = mint_random_hex(16)?;
    let now = now_ms();
    let body = json!({"dispatch_protocol":2,"operation_id":op,"root_question_id":id,"effect":effect,"manager_attempt":attempt,
        "limits":limits,"review_id":review,"review_sources":limits["review_sources"],"tool":"assignment_create",
        "assignment_ref":limits["assignment_ref"],"assignment_revision":limits["assignment_revision"],
        "name":parent["name"],"original":parent["prompt"],"audience":"human:0","requester":parent["to"],"model":parent["model"]});
    let revision:i64=db.query_row("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
        SELECT ?1,?2,?3,?4,?5,'plan',coalesce(max(revision),0)+1,?6,'item_pending',?7,?8,?9
        FROM chat_requests WHERE body->>'operation_id'=?10 RETURNING revision",
        params![id,field(&parent["to"],"identity")?,field(&parent,"session")?,turn,call,review,now,now+WAIT_MS,body.to_string(),op],|row|row.get(0))?;
    Ok(ControlOutcome::plain(
        json!({"state":"needs_review","request":id,"revision":revision,"operation_id":op}),
    ))
}

pub(in crate::store::work) fn assignment_approved(
    db: &Connection,
    op: &str,
    attempt: &str,
    live: &Value,
) -> Result<()> {
    let id=db.query_row("SELECT q.id FROM chat_requests q JOIN assignment_revisions r
        ON r.assignment_id=q.body->>'assignment_ref' AND r.revision=q.body->>'assignment_revision'
         AND q.turn=r.turn AND q.call_id=coalesce(r.call_id,r.authority->>'$.answer.call')
        JOIN assignments x ON x.id=r.assignment_id AND x.revision=r.revision AND x.audience=q.identity
        WHERE q.kind='plan' AND q.state='done' AND q.session=r.authority->>'session'
          AND q.body->>'operation_id'=?1 AND x.operation_id=?1 AND q.body->>'manager_attempt'=?2
          AND q.decision->>'decision'='approve' AND q.decision->>'review_id'=q.body->>'review_id'
          AND q.decision->>'revision'=q.revision AND q.decision->>'id'=q.id
          AND q.decision->>'presented_format'=?3",params![op,attempt,crate::secretary::ASSIGNMENT_REVIEW_FORMAT],|row|row.get::<_,String>(0)).optional()?
          .ok_or_else(||Error::Conflict("stale_review".into()))?;
    let q = get(db, &id)?;
    let actual = effect(live, attempt, field(&q["effect"], "manager_state")?);
    if q["limits"] != *live
        || q["review_sources"] != live["review_sources"]
        || q["effect"] != actual
        || q["review_id"] != sha256_hex(&json!([op, actual, live]).to_string())
    {
        return conflict("stale_review");
    }
    Ok(())
}

pub(super) fn approve(tx: &Transaction<'_>, q: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["presented_format"] != crate::secretary::ASSIGNMENT_REVIEW_FORMAT
        || req["decision"] != "approve"
    {
        return conflict("upgrade_client_to_review_plan");
    }
    // Mark the exact decision before validation. Any stale grant, changed
    // effect or failed root write rolls back this same mailbox transaction.
    if tx.execute("UPDATE chat_requests SET state='done',decision=? WHERE id=? AND revision=? AND decision IS NULL
        AND state IN ('item_pending','item_deferred') AND expires_ms>?",params![req.to_string(),field(q,"id")?,q["revision"].as_i64(),now_ms()])?!=1{
        return conflict("inactive_chat_request")
    }
    let op = field(q, "operation_id")?;
    let mut limits = q["limits"].clone();
    assignment_approved(tx, op, field(q, "manager_attempt")?, &limits)?;
    limits["reviewed"] = json!(true);
    let mut out = manager::approve(tx, q, &limits)?;
    if q["effect"]["manager_state"] == "reserved" {
        assignment::issuance::validate(tx, op, &limits, false)?;
    }
    for key in ["id", "turn", "revision"] {
        out.value[key] = q[key].clone();
    }
    tx.execute(
        "UPDATE chat_requests SET receipt=? WHERE id=?",
        params![out.value.to_string(), field(q, "id")?],
    )?;
    Ok(out)
}
