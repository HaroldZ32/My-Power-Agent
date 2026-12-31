//! Direct assignment reviews share the v2 card transport, approval check,
//! dependency resolver and root writer. The source is the immutable v3 item.
use super::*;
use crate::secretary::ASSIGNMENT_DIRECT_FORMAT as FORMAT;
fn stale() -> Error {
    Error::Conflict("stale_assignment_direct_review".into())
}

pub(in crate::store::work::personal) fn source(
    db: &Connection,
    t: &Value,
    id: &str,
    revision: i64,
    spec: &Create,
    office: &Value,
) -> Result<()> {
    if t["source"] != "local_human_composer"
        || t["model"]["origin"] != "secretary"
        || t["to"]["role"] != "secretary"
        || t["assignment_direct_format"] != FORMAT
        || t["assignment_office"]["agent"] != office["agent"]
        || t["assignment_office"]["epoch"] != office["epoch"]
        || !t["resume_id"].is_null()
        || !t["parent_turn"].is_null()
        || t["review_required"] == true
        || ["review_sources", "local_sources"]
            .iter()
            .any(|k| t[*k].as_array().is_some_and(|v| !v.is_empty()))
    {
        return Err(stale());
    }
    let key = field(t, "request_id")?;
    let (args,digest,item,kind)=db.query_row(
        "SELECT c.args,r.digest,r.item,r.kind FROM assignments a
        JOIN assignment_revisions r ON r.assignment_id=a.id AND r.revision=a.revision
        JOIN dispatch_call_items m ON m.assignment_ref=a.id AND m.source_id=a.source_id
          AND m.operation_id=a.operation_id AND m.item=a.item AND m.protocol=3 AND m.op_kind='root'
        JOIN dispatch_sources s ON s.id=m.source_id AND s.request=a.origin_turn AND s.audience=a.audience
        JOIN personal_turns p ON p.request_id=s.request AND p.identity=a.audience
        JOIN personal_turns u ON u.request_id=r.turn AND u.identity=a.audience
        JOIN chat_calls c ON c.id=r.call_id AND c.turn=r.turn AND c.session=u.body->>'session' AND c.tool='assignment_'||r.kind
        WHERE a.id=?1 AND r.revision=?2 AND a.item=?3 AND a.bound_uid=?4 AND a.withdrawn_ms IS NULL
          AND a.issuer='0' AND a.device='local' AND s.issuer='0' AND s.device='local' AND s.sealed=1
          AND s.session=p.body->>'session' AND s.original=p.body->>'text' AND r.turn=?5
          AND u.body->>'source'='local_human_composer' AND p.body->>'source'='local_human_composer'
          AND u.body->>'assignment_direct_format'=?6 AND p.body->>'assignment_direct_format'=?6
          AND a.authority->>'assignment_direct_format'=?6 AND r.authority->>'assignment_direct_format'=?6
          AND u.body->>'origin_node'=?7 AND p.body->>'origin_node'=?7
          AND a.audience=?8 AND u.body->>'session'=?9 AND r.kind IN ('create','revise')
          AND r.intent='execute' AND r.project_uid=a.bound_uid AND a.needs_appointment=0",
        params![id,revision,spec.item,spec.project_ref,key,FORMAT,assignment::origin(db)?,field(&t["to"],"identity")?,field(t,"session")?],
        |row|Ok((stored_json(row.get(0)?)?,row.get::<_,String>(1)?,row.get::<_,i64>(2)?,row.get::<_,String>(3)?))).optional()?.ok_or_else(stale)?;
    let delta = if let Some(items) = args["items"].as_array() {
        items.iter().find(|v| v["item"] == item).ok_or_else(stale)?
    } else {
        &args
    };
    if delta["item"] != item || sha256_hex(&delta.to_string()) != digest {
        return Err(stale());
    }
    let requested = if kind == "create" {
        delta
    } else {
        if delta["assignment_ref"] != id || delta["expected_revision"] != revision - 1 {
            return Err(stale());
        }
        &delta["changes"]
    };
    if office["agent"].is_string() {
        let grant = &requested["constraints"];
        if grant["override_source"] != key
            || grant["override_manager"] != true
            || grant["route"] != "leader"
        {
            return Err(stale());
        }
    }
    Ok(())
}

fn effect(limits: &Value) -> Value {
    let mut effect = json!({"kind":"goal","action":"create","target":{"project":limits["project"],"instance":limits["project_ref"]},
        "input":limits["create"],"dispatcher":Value::Null,"leader":limits["leader"],"appointment":limits["appointment"],
        "assignment_ref":limits["assignment_ref"],"assignment_revision":limits["assignment_revision"],
        "assignment_format":FORMAT,"inbound":limits["inbound"],"vacancy_epoch":limits["vacancy_epoch"],
        "assignee":limits["resolved_assignee"]["agent"],"secretary_direct":true});
    direct_effect(&mut effect, limits);
    effect
}
fn review(op: &str, id: &str, turn: &str, call: &str, effect: &Value, limits: &Value) -> String {
    sha256_hex(&json!([FORMAT, op, id, turn, call, effect, limits]).to_string())
}

pub(in crate::store::work) fn open(db: &Connection, op: &str, limits: &Value) -> Result<()> {
    let (turn, call) = db.query_row(
        "SELECT r.turn,r.call_id FROM assignment_revisions r
        JOIN assignments a ON a.id=r.assignment_id AND a.revision=r.revision AND a.operation_id=?3
        WHERE r.assignment_id=?1 AND r.revision=?2 AND r.call_id IS NOT NULL",
        params![
            limits["assignment_ref"].as_str(),
            limits["assignment_revision"].as_i64(),
            op
        ],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    let parent = receipt(db, &turn)?;
    current(db, &parent)?;
    if !secretary_direct(&parent, limits) {
        return Err(stale());
    }
    let id = mint_random_hex(16)?;
    let effect = effect(limits);
    let digest = review(op, &id, &turn, &call, &effect, limits);
    let now = now_ms();
    let body = json!({"dispatch_protocol":2,"operation_id":op,"root_question_id":id,"effect":effect,
        "limits":limits,"review_id":digest,"review_sources":limits["review_sources"],
        "tool":if limits["assignment_revision"]==1{"assignment_create"}else{"assignment_revise"},
        "assignment_ref":limits["assignment_ref"],"assignment_revision":limits["assignment_revision"],
        "name":parent["name"],"original":parent["prompt"],"audience":"human:0","requester":parent["to"],"model":parent["model"]});
    db.execute("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
       SELECT ?1,?2,?3,?4,?5,'plan',coalesce(max(revision),0)+1,?6,'item_pending',?7,?8,?9
       FROM chat_requests WHERE body->>'operation_id'=?10",
       params![id,field(&parent["to"],"identity")?,field(&parent,"session")?,turn,call,digest,now,now+WAIT_MS,body.to_string(),op])?;
    Ok(())
}

pub(in crate::store::work) fn approved(db: &Connection, op: &str, live: &Value) -> Result<Value> {
    let id=db.query_row("SELECT q.id FROM chat_requests q JOIN assignment_revisions r
        ON r.assignment_id=q.body->>'assignment_ref' AND r.revision=q.body->>'assignment_revision'
        AND q.turn=r.turn AND q.call_id=r.call_id AND q.session=r.authority->>'session'
        JOIN assignments x ON x.id=r.assignment_id AND x.revision=r.revision AND q.identity=x.audience
        WHERE x.operation_id=?1 AND x.withdrawn_ms IS NULL AND q.body->>'operation_id'=?1
          AND q.kind='plan' AND q.state='done' AND q.body->>'$.effect.secretary_direct'=1
          AND q.body->>'review_id'=q.scope AND q.body->>'root_question_id'=q.id
          AND q.decision->>'id'=q.id AND q.decision->>'revision'=q.revision
          AND q.decision->>'decision'='approve' AND q.decision->>'review_id'=q.scope
          AND q.decision->>'presented_format'=?2",
        params![op,FORMAT],|row|row.get::<_,String>(0)).optional()?.ok_or_else(stale)?;
    let q = get(db, &id)?;
    let turn = field(&q, "turn")?;
    let parent = receipt(db, turn)?;
    current(db, &parent)?;
    items::check(db, &q, &parent)?;
    let actual = effect(live);
    if !secretary_direct(&parent, live)
        || q["effect"] != actual
        || q["limits"] != *live
        || q["original"] != parent["prompt"]
        || q["review_id"] != review(op, &id, turn, field(&q, "call_id")?, &actual, live)
    {
        return Err(stale());
    }
    let mut limits = live.clone();
    limits["reviewed"] = json!(true);
    limits["direct_approval"] =
        json!({"id":id,"revision":q["revision"],"review_id":q["review_id"]});
    Ok(limits)
}

pub(in crate::store::work) fn ready(db: &Connection, source: &str, limits: &Value) -> Result<bool> {
    let spec: Create = decode(limits["create"].to_string())?;
    dependencies::ready(db, source, &spec.after)
}

pub(in crate::store::work::personal) fn approve(
    tx: &Transaction<'_>,
    q: &Value,
    req: &Value,
) -> Result<ControlOutcome> {
    let id = field(q, "id")?;
    if req["decision"] != "approve"
        || req["presented_format"] != FORMAT
        || tx.execute(
            "UPDATE chat_requests SET decision=?1,state='done' WHERE id=?2 AND revision=?3
          AND decision IS NULL AND state IN ('item_pending','item_deferred') AND expires_ms>?4",
            params![req.to_string(), id, q["revision"].as_i64(), now_ms()],
        )? != 1
    {
        return Err(stale());
    }
    let op = field(q, "operation_id")?;
    let mut out = assignment::approval::bind(tx, op, &q["limits"])?;
    for k in ["turn", "id", "revision"] {
        out.value[k] = q[k].clone()
    }
    out.value["operation_id"] = json!(op);
    tx.execute(
        "UPDATE chat_requests SET receipt=? WHERE id=?",
        params![out.value.to_string(), id],
    )?;
    Ok(out)
}
