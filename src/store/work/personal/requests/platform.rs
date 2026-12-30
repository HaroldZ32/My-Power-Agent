//! Deterministic seat validation runs in the same personal queue, without
//! a model session. The client never supplies a tool, actor, draft or cursor.
use super::*;
use crate::secretary::staffing_protocol::FORMAT;

pub(super) fn check_draft(db: &Connection, t: &Value) -> Result<()> {
    let instance = db.query_row(
        "SELECT d.instance FROM staffing_drafts d
         JOIN dispatch_call_items m ON m.source_id=d.source_id AND m.operation_id=d.operation_id
           AND m.op_kind=d.op_kind AND m.item=d.item AND m.protocol=2
         JOIN dispatch_sources s ON s.id=d.source_id AND s.sealed=1 AND s.issuer='0' AND s.device='local'
         JOIN chat_calls c ON c.id=m.call_id AND c.tool='chat_staffing' AND c.session=s.session
         WHERE d.draft_ref=?1 AND d.draft_revision=?2 AND d.operation_id=?3
           AND d.identity=?4 AND d.session=?5 AND d.parent_turn=?6 AND d.root_question_id=?7
           AND d.audience='human:0' AND s.audience=d.identity AND s.session=d.session AND s.request=d.parent_turn
           AND (m.question_id IS NULL OR m.question_id=d.root_question_id)
           AND NOT EXISTS(SELECT 1 FROM staffing_drafts n WHERE n.draft_ref=d.draft_ref AND n.draft_revision>d.draft_revision)",
        params![field(t,"draft_ref")?,t["draft_revision"].as_i64(),field(t,"operation_id")?,field(&t["to"],"identity")?,
        field(t,"session")?,items::parent(t)?,field(t,"root_question_id")?],|r|r.get::<_,String>(0)).optional()?
        .ok_or_else(||Error::Conflict("draft_changed".into()))?;
    let live = v2::snapshot(db, t)?;
    if t["model"]["origin"] != "secretary"
        || !t["project_refs"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|frozen| {
                frozen["project_ref"] == instance
                    && live.as_array().into_iter().flatten().any(|p| {
                        p["project_ref"] == instance
                            && p["project"] == frozen["project"]
                            && p["manager_version"] == frozen["manager_version"]
                    })
            })
    {
        return conflict("outside_appointment");
    }
    Ok(())
}

// A repreview is a new control, never another answer to an approved plan.
pub(super) fn check_repreview(db: &Connection, t: &Value) -> Result<()> {
    if t["runner"]!="platform" || t["trigger_kind"]!="repreview" || t["resume_id"]!=t["request_id"]
        || t["decision_id"]!=t["resume_decision_id"] || !db.prepare(
        "SELECT 1 FROM personal_control_receipts c
         JOIN chat_requests q ON q.id=c.card_ref AND q.turn=c.parent_turn AND q.identity=c.identity AND q.session=c.session
         JOIN staffing_drafts d ON d.draft_ref=c.draft_ref AND d.draft_revision=c.draft_revision
         WHERE c.control_id=? AND c.action_kind='repreview' AND c.identity=? AND c.session=? AND c.audience='human:0'
           AND c.parent_turn=? AND c.resume_id=? AND c.card_ref=? AND c.draft_ref=? AND c.draft_revision+1=?
           AND q.kind='plan' AND q.state='obsolete' AND q.decision->>'decision'='approve'
           AND q.decision->>'presented_format'=q.body->>'format'
           AND q.body->>'operation_id'=? AND q.body->>'root_question_id'=? AND q.body->>'format'=?
           AND q.body->>'draft_revision'=c.draft_revision AND q.body->>'draft_ref'=c.draft_ref
           AND d.operation_id=q.body->>'operation_id' AND d.root_question_id=q.body->>'root_question_id'
           AND d.parent_turn=c.parent_turn AND d.session=c.session AND d.identity=c.identity")?
        .exists(params![field(t,"resume_decision_id")?,field(&t["to"],"identity")?,field(t,"session")?,
            items::parent(t)?,field(t,"request_id")?,field(t,"repreview_card")?,field(t,"draft_ref")?,
            t["draft_revision"].as_i64(),field(t,"operation_id")?,field(t,"root_question_id")?,FORMAT])? {
        return conflict("invalid_resume");
    }
    Ok(())
}

fn validate(db: &Connection, t: &Value) -> Result<()> {
    if t["cancelling"] == true {
        return conflict("cancelled");
    }
    if t["runner"] != "platform"
        || t["request_id"] != t["resume_id"]
        || t["decision_id"] != t["resume_decision_id"]
        || t["dispatch_protocol"] != 2
    {
        return conflict("personal_turn_inactive");
    }
    current(db, t)?;
    check_draft(db, t)?;
    let parent = receipt(db, items::parent(t)?)?;
    current(db, &parent)?;
    if parent["source"] != "local_human_composer"
        || parent["to"] != t["to"]
        || parent["session"] != t["session"]
        || parent["cancelling"] == true
        || parent["reason"] == "cancelled"
        || parent["dispatch_protocol"] != 2
    {
        return conflict("missing_authenticated_instruction");
    }
    if t["trigger_kind"] == "repreview" {
        let card = get(db, field(t, "repreview_card")?)?;
        if card["expires_ms"].as_i64().unwrap_or_default() <= now_ms() {
            return conflict("stale_chat_decision");
        }
        return check_repreview(db, t);
    }
    let q = get(db, field(t, "resume_decision_id")?)?;
    if t["trigger_kind"] != "leaf"
        || q["kind"] != "question"
        || q["state"] != "answered"
        || q["receipt"]["resume_id"] != t["resume_id"]
        || q["operation_id"] != t["operation_id"]
        || q["draft_ref"] != t["draft_ref"]
        || q["draft_revision"].as_u64().and_then(|n| n.checked_add(1))
            != t["draft_revision"].as_u64()
        || !seat_decision::formatted(&q)
        || !q["decision"]["choices"].is_array()
    {
        return conflict("invalid_resume");
    }
    seat_decision::check(&q, &q["decision"])
}

fn reservation(t: &Value) -> Value {
    json!({"request_id":t["request_id"],"round":t["round"],"attempt":t["starts"],
        "draft_revision":t["draft_revision"],"checkpoint":t["checkpoint"]})
}

fn blocked(db: &Connection, t: &Value, reason: &str) -> Result<Value> {
    let reason = if t["cancelling"] == true {
        "cancelled"
    } else {
        reason
    };
    let stage = if reason == "staffing_reconcile_required" {
        "reconcile"
    } else {
        "blocked"
    };
    if db.execute(
        "UPDATE personal_turns SET status='interrupted',updated_ms=?1,
       body=json_set(json_remove(body,'$.progress.wake','$.progress.wait','$.cancelling'),
           '$.reason',?2,'$.progress.stage',?3,'$.progress.blocker',?2)
       WHERE request_id=?4 AND body->>'runner'='platform' AND status IN ('queued','generating')
       AND body->>'round'=?5 AND coalesce(body->>'starts',0)=?6",
        params![
            now_ms(),
            reason,
            stage,
            field(t, "request_id")?,
            t["round"].as_i64(),
            t["starts"].as_i64().unwrap_or(0)
        ],
    )? != 1
    {
        return conflict("personal_turn_inactive");
    }
    db.execute("UPDATE staffing_drafts SET phase='blocked' WHERE draft_ref=? AND draft_revision=?
        AND operation_id=? AND parent_turn=? AND identity=? AND session=?
        AND phase IN ('collecting','editing','blocked')
        AND NOT EXISTS(SELECT 1 FROM staffing_drafts n WHERE n.draft_ref=staffing_drafts.draft_ref AND n.draft_revision>staffing_drafts.draft_revision)",
        params![t["draft_ref"].as_str(),t["draft_revision"].as_i64(),t["operation_id"].as_str(),t["parent_turn"].as_str(),
        t["to"]["identity"].as_str(),t["session"].as_str()])?;
    let mut stopped = t.clone();
    stopped["reason"] = json!(reason);
    items::project(db, &stopped)?;
    Ok(json!({"state":stage,"reason":reason}))
}

fn raw(db: &Connection, key: &str) -> Result<Value> {
    Ok(db.query_row(
        &format!("{SELECT} WHERE request_id=? AND body->>'runner'='platform'"),
        [key],
        row,
    )?)
}

pub(in crate::store::work) fn handle(
    tx: &Transaction<'_>,
    req: &Value,
    capacity: i64,
) -> Result<Value> {
    let key = field(req, "request_id")?;
    let mut t = raw(tx, key)?;
    if req["round"] != t["round"] || !t["round"].is_number() {
        return conflict("personal_turn_inactive");
    }
    let kind = field(req, "action")?;
    if kind == "personal.platform.acquire" {
        if t["status"] != "queued" {
            return conflict("personal_turn_inactive");
        }
        t = receipt(tx, key)?;
        validate(tx, &t)?;
        if !ready_for(tx, key, t["round"].as_u64(), "platform")? {
            return Ok(Value::Null);
        }
        if tx.execute("UPDATE personal_turns SET status='generating',updated_ms=?,
           body=json_set(json_remove(body,'$.resume_rearmed'),'$.starts',coalesce(body->>'starts',0)+1,'$.progress.stage','validating')
           WHERE request_id=? AND status='queued' AND body->>'runner'='platform' AND body->>'round'=?
           AND coalesce(body->>'cancelling',0)=0",params![now_ms(),key,req["round"].as_i64()])?!=1{
            return conflict("personal_turn_inactive");
        }
        return Ok(reservation(&raw(tx, key)?));
    }
    if kind == "personal.platform.block" && t["status"] == "queued" && req["attempt"].is_null() {
        return blocked(tx, &t, field(req, "reason")?);
    }
    if t["status"] != "generating"
        || !req["attempt"].is_number()
        || t["starts"] != req["attempt"]
        || t["draft_revision"] != req["draft_revision"]
        || t["checkpoint"] != req["checkpoint"]
    {
        return conflict("personal_turn_inactive");
    }
    if kind == "personal.platform.block" {
        return blocked(tx, &t, field(req, "reason")?);
    }
    t = receipt(tx, key)?;
    validate(tx, &t)?;
    if kind == "personal.platform.live" {
        return Ok(Value::Bool(true));
    }
    if kind != "personal.platform.step" {
        return invalid("invalid_personal_request");
    }
    let mut args =
        json!({"mode":"seats","draft_ref":t["draft_ref"],"base_revision":t["draft_revision"]});
    if t["discovery_cursor"].is_string() {
        args["discovery_cursor"] = t["discovery_cursor"].clone();
    }
    let call = json!({"request_id":key,"attempt":t["starts"],"tool":"chat_staffing","actor":t["to"]["id"],
        "args":args,"platform":req["platform"]});
    let mut out = v2::tool_inner(tx, &call, capacity, &t)?.value;
    let created = out["_card_commit"].is_string();
    finalize_card(tx, &call, &mut out)?;
    if created {
        return Ok(
            json!({"state":out["state"],"request":out["request"],"revision":out["revision"]}),
        );
    }
    let probe = out["model_discovery"].is_object();
    if !probe && out["state"] != "discovery_pending" {
        return blocked(
            tx,
            &t,
            out["reason"].as_str().unwrap_or("staffing_incomplete"),
        );
    }
    if probe && req["platform"].get("discovery").is_some() {
        return conflict("discovery_changed");
    }
    let cursor = if probe {
        t["discovery_cursor"].as_str()
    } else {
        if out["draft_ref"] != t["draft_ref"]
            || out["draft_revision"] != t["draft_revision"]
            || out["discovery_cursor"] == t["discovery_cursor"]
        {
            return conflict("discovery_changed");
        }
        Some(field(&out, "discovery_cursor")?)
    };
    let checkpoint = mint_random_hex(16)?;
    tx.execute("UPDATE personal_turns SET body=json_set(body,'$.progress.stage','discovering',
        '$.discovery_cursor',?,'$.checkpoint',?,'$.pending_targets',json(?),
        '$.verified_targets',json((SELECT json_group_array(k.key) FROM staffing_drafts d,json_each(d.discovery,'$.entries') k
            WHERE d.draft_ref=? AND d.draft_revision=?))),updated_ms=? WHERE request_id=?",
        params![cursor,checkpoint,out["model_discovery"]["targets"].to_string(),t["draft_ref"].as_str(),t["draft_revision"].as_i64(),now_ms(),key])?;
    Ok(json!({"reservation":reservation(&raw(tx,key)?),"probe":out["model_discovery"]}))
}

pub(super) fn recover(db: &Connection, arm: bool) -> Result<()> {
    let mut query=db.prepare(&format!("{SELECT} WHERE status IN ('queued','generating') AND body->>'runner'='platform' ORDER BY queue_seq"))?;
    let rows = query
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for t in rows {
        let key = field(&t, "request_id")?;
        if db
            .prepare("SELECT 1 FROM chat_requests WHERE turn=? AND body->>'call_turn'=?")?
            .exists(params![t["parent_turn"].as_str(), key])?
        {
            blocked(db, &t, "staffing_reconcile_required")?;
            continue;
        }
        match receipt(db, key).and_then(|live| validate(db, &live)) {
            Ok(()) => {}
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(e) => {
                blocked(db, &t, e.code())?;
                continue;
            }
        }
        db.execute("UPDATE personal_turns SET status='queued',body=json_set(json_remove(body,'$.checkpoint'),
            '$.progress.wake',?,'$.round',(body->>'round')+1) WHERE request_id=?",
            params![if arm{"turn"}else{"unsent"},key])?;
    }
    Ok(())
}

pub(super) fn check_card(db: &Connection, card: &Value, parent: &Value) -> Result<()> {
    let mut t = parent.clone();
    for k in [
        "operation_id",
        "root_question_id",
        "draft_ref",
        "draft_revision",
    ] {
        t[k] = card[k].clone();
    }
    check_draft(db, &t)
}
