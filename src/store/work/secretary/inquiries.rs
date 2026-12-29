//! The operator approves one specific question to one observed leader.
//! The message id is also the indexed matter key. No inbox scan, passive
//! reading, implicit forwarding of other mail, or model turn is needed.
use super::*;

fn source(db: &Connection, project: &str) -> Result<Value> {
    let service = Service::load(db)?;
    let instance = knowledge::uid(db, project)?;
    service.authorize(&json!({"project":project,"instance":instance,"version":service.version}))?;
    observed(db, project, service, instance)
}

pub(in crate::store::work) fn chat_source(db: &Connection, project: &str) -> Result<Value> {
    let service = Service::load(db)?;
    let instance = knowledge::uid(db, project)?;
    observed(db, project, service, instance)
}

fn observed(db: &Connection, project: &str, service: Service, instance: String) -> Result<Value> {
    let p = Store::query_project(db, project)?
        .filter(|p| p.status == "active")
        .ok_or_else(|| Error::NotFound("project_not_active".into()))?;
    let b = Board::load(db, &p)?;
    let contact =
        &address::directory(db, "0", &json!({"role":"leader","project":project}))?["contacts"][0];
    let id = field(&contact["address"], "id")?;
    let member = p.members.iter().find(|m| m.agent_id == id);
    let recipient = address::person(db, id)?;
    let sender = address::person(db, &service.id)?;
    Ok(
        json!({"project":project,"instance":instance,"version":b.version,
        "role":contact["address"],"leader":recipient,"secretary":sender,
        "binding":{"appointment":b.appointments.get(id),"hired":member.map(|m|m.hired_ms),
                   "agent":id,"recipient":recipient.address.identity,"sender":sender.address.identity,
                   "instance":instance,"authority":service.version}}),
    )
}

pub(in crate::store::work) fn question(
    project: &str,
    version: &Value,
    text: &str,
) -> Result<String> {
    if text.len() > 2048 || text.chars().any(char::is_control) {
        return invalid("invalid_inquiry");
    }
    Ok(format!(
        "0 号委托查证 · {project} · 看板 v{version}\n{text}\n直接回复此消息会将答复转交 0 号。"
    ))
}

pub(super) fn handle(tx: &Transaction<'_>, r: &Value, capacity: i64) -> Result<ControlOutcome> {
    let key = field(r, "request_id")?;
    validate_request_id(key)?;
    if r["action"] == "inquiry.recover" {
        models::check_fields(r, &["action", "request_id", "project", "expected_instance"])?;
        let project = field(r, "project")?;
        let instance = field(r, "expected_instance")?;
        if knowledge::uid(tx, project)? != instance {
            return conflict("secretary_project_changed");
        }
        if let Some((prior, receipt)) = lookup(tx, key)? {
            if !matches!(
                prior["action"].as_str(),
                Some("inquiry.send" | "inquiry.recover")
            ) || receipt["project"] != project
                || receipt["instance"] != instance
                || receipt["request_id"] != key
                || prior["_device"].is_string()
            {
                return conflict("inquiry_review_changed");
            }
            return Ok(ControlOutcome::plain(receipt));
        }
        // Retire an absent key before the client can replace it. Both
        // recovery and the delayed send use this mailbox transaction.
        let op = mint_random_hex(16)?;
        let receipt = json!({"operation_id":op,"request_id":key,"project":project,
            "instance":instance,"status":"interrupted","reason":"inquiry_not_reserved"});
        tx.execute(
            "INSERT INTO secretary_requests(op,request_id,input,body,created_ms) VALUES(?,?,?,?,?)",
            params![op, key, r.to_string(), receipt.to_string(), now_ms()],
        )?;
        return Ok(ControlOutcome::plain(receipt));
    }
    let preview = r["action"] == "inquiry.preview";
    if let Some((prior, reply)) = lookup(tx, key)? {
        check_request_match(&prior, r)?;
        return Ok(ControlOutcome::plain(reply));
    }
    if r.as_object().is_none_or(|m| {
        m.keys().any(|k| {
            !matches!(
                k.as_str(),
                "action"
                    | "project"
                    | "expected_instance"
                    | "request_id"
                    | "text"
                    | "review_id"
                    | "confirm"
            )
        })
    }) {
        return invalid("invalid_inquiry");
    }
    let project = field(r, "project")?;
    let text = field(r, "text")?;
    let observed = source(tx, project)?;
    if observed["instance"] != r["expected_instance"] {
        return conflict("secretary_project_changed");
    }
    let question = question(project, &observed["version"], text)?;
    let review = sha256_hex(&json!([key, observed, question]).to_string());
    if preview {
        return Ok(ControlOutcome::plain(
            json!({"status":"review","review_id":review,"source":observed,
            "question":question}),
        ));
    }
    if r["confirm"] != true || r["review_id"] != review {
        return conflict("inquiry_review_changed");
    }
    let from = address::person(tx, field(&observed["secretary"]["address"], "id")?)?;
    let mut result = direct::exchange(
        tx,
        &from,
        capacity,
        &json!({"action":"send","text":question,
        "to":[observed["leader"]["address"]],"request_id":mint_random_hex(16)?}),
    )?;
    let matter = format!("IQ-{}", field(&result.value, "message_id")?);
    let time = now_ms();
    let name = field(&observed["leader"], "name")?;
    let who = field(&observed["leader"]["address"], "id")?;
    let summary = format!("已发给 {project} 负责人 {name} #{who}，等待回复。");
    let op = mint_random_hex(16)?;
    let mut receipt = json!({"project":project,"instance":observed["instance"],"agent_id":from.address.id,
        "operation_id":op,"request_id":key,"revision":1,"source":observed,"matter_id":matter,
        "status":"waiting_member","waiting_for":who,"delivery":result.value,"summary":summary});
    let seq = continuity::message(tx, &receipt, "user", "inquiry", &json!({"text":text}), time)?;
    receipt["message_id"] = json!(seq);
    tx.execute(
        "INSERT INTO secretary_requests VALUES(?,?,?,?,?)",
        params![op, key, r.to_string(), receipt.to_string(), time],
    )?;
    tx.execute(
        "INSERT INTO secretary_matters(id,project,uid,revision,goal,state,waiting_for,
        next_action,timezone,op,source_seq,receipt,updated_ms,since_event)
        VALUES(?,?,?,1,?,'waiting_member',?,?,'UTC',?,?,?,?,?)",
        params![
            matter,
            project,
            observed["instance"].as_str(),
            text,
            who,
            summary,
            op,
            seq,
            receipt.to_string(),
            time,
            events::latest(tx)?
        ],
    )?;
    continuity::message(tx, &receipt, "secretary", "receipt", &receipt, time)?;
    result.value = receipt;
    result.events.push(StoreEvent {
        kind: "secretary_changed".into(),
        project_name: String::new(),
        agent_id: None,
        payload: json!({}),
    });
    Ok(result)
}

fn matter(db: &Connection, key: &str) -> Result<Option<(String, Value)>> {
    Ok(db
        .query_row(
            "SELECT state,receipt FROM secretary_matters WHERE id=?",
            [format!("IQ-{key}")],
            |r| Ok((r.get(0)?, stored_json(r.get(1)?)?)),
        )
        .optional()?)
}

fn authorized(db: &Connection, receipt: &Value) -> Result<bool> {
    match source(db, field(receipt, "project")?) {
        Ok(now) => Ok(now["binding"] == receipt["source"]["binding"]),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => Ok(false),
    }
}

pub(in crate::store::work) fn is_leader(db: &Connection, project: &str, id: &str) -> Result<bool> {
    Ok(source(db, project)?["binding"]["agent"] == id)
}

pub(super) fn reconcile(db: &Connection, now: i64) -> Result<()> {
    let mut query = db.prepare(
        "SELECT id,receipt FROM secretary_matters WHERE state='waiting_member' AND id GLOB 'IQ-*'",
    )?;
    let rows = query
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, receipt) in rows {
        if !authorized(db, &receipt)? {
            db.execute(
                "UPDATE secretary_matters SET state='review',waiting_for=NULL,updated_ms=?,
            next_action='任职或授权变化，请核对后重新代问' WHERE id=?",
                params![now, id],
            )?;
        }
    }
    Ok(())
}

pub(in crate::store::work) fn active(db: &Connection, key: &str, scope: &Value) -> Result<bool> {
    let Some((state, receipt)) = matter(db, key)? else {
        return Ok(scope["from"]["role"] != "secretary");
    };
    Ok(state == "waiting_member"
        && scope["appointment"]["instance"] == receipt["instance"]
        && authorized(db, &receipt)?)
}

pub(in crate::store::work) fn respond(
    db: &Connection,
    key: &str,
    body: &Value,
    delivery: &Value,
) -> Result<bool> {
    let Some((state, mut receipt)) = matter(db, key)? else {
        return Ok(false);
    };
    if state != "waiting_member"
        || receipt["delivery"]["thread_id"] != delivery["thread_id"]
        || receipt["source"]["binding"]["recipient"] != body["from"]["address"]["identity"]
        || receipt["source"]["binding"]["sender"] != body["to"][0]["address"]["identity"]
        || !authorized(db, &receipt)?
    {
        return Ok(false);
    }
    let at = delivery["created_ms"].as_i64().unwrap_or_else(now_ms);
    let author = field(&body["from"], "name")?;
    let who = field(&body["from"]["address"], "id")?;
    let text = field(body, "text")?;
    let summary = format!("{author} #{who} · {}\n{text}", field(&receipt, "project")?);
    let answer = json!({"author":body["from"],"observed_ms":at,"source":receipt["source"],
        "reply_to":receipt["message_id"],"delivery":delivery,"text":summary});
    receipt["answer"] = answer.clone();
    receipt["revision"] = json!(2);
    receipt["status"] = json!("done");
    receipt["waiting_for"] = Value::Null;
    db.execute(
        "UPDATE secretary_matters SET state='done',revision=2,next_action='已转交答复',
        waiting_for=NULL,receipt=?,updated_ms=? WHERE id=? AND state='waiting_member'",
        params![receipt.to_string(), at, field(&receipt, "matter_id")?],
    )?;
    continuity::message(db, &receipt, "secretary", "inquiry_answer", &answer, at)?;
    Ok(true)
}
