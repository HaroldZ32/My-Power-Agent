//! One question, one authenticated recipient and at most one reply run.
//! No project-wide secretary access or standing direct grant is implied.
use super::*;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "chat_inquiries")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE chat_inquiries(
        seq INTEGER PRIMARY KEY REFERENCES direct_envelopes(seq), request TEXT UNIQUE NOT NULL,
        session TEXT NOT NULL, message TEXT UNIQUE NOT NULL, scope TEXT NOT NULL,
        deadline INTEGER NOT NULL, answered_ms INTEGER);
        CREATE INDEX chat_inquiry_due ON chat_inquiries(deadline) WHERE answered_ms IS NULL;",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::CHAT_INQUIRY_WRITER],
    )?;
    tx.commit()
}

pub(super) fn preview(call: &Call<'_>, env: &Value) -> Result<Preview> {
    models::check_fields(call.args, &["project", "question", "immediate"])?;
    let text = field(call.args, "question")?;
    if text.chars().count() > 512 || text.chars().any(people::unsafe_char) {
        return invalid("invalid_inquiry");
    }
    let immediate = flag(call.args, "immediate")?;
    let mut targets = call.targets()?;
    if targets.len() != 1 || lookup::needs_project_clarification(&targets) {
        return Ok(Preview::Unavailable("verify_one_project_first"));
    }
    let target = targets.pop().unwrap();
    let project = field(&target, "project")?;
    let Some(check) = call
        .db
        .query_row(
            "SELECT result FROM chat_calls WHERE session=? AND turn=? AND tool='chat_lookup'
        AND result->>'state'='verified' AND coalesce(result->>'reused',0)=0
        AND result->>'$.source.instance'=? AND result->>'$.source.view' IN ('attention','progress')
        ORDER BY seq DESC LIMIT 1",
            params![call.session(), call.key(), field(&target, "instance")?],
            |r| stored_json(r.get(0)?),
        )
        .optional()?
    else {
        return Ok(Preview::Unavailable("verify_attention_or_progress_first"));
    };
    let observed = secretary::inquiries::chat_source(call.db, project)?;
    if observed["version"] != check["version"] || observed["instance"] != target["instance"] {
        return Ok(Preview::Unavailable("project_changed_verify_again"));
    }
    let question = secretary::inquiries::question(project, &observed["version"], text)?;
    let recipient = &observed["leader"]["address"];
    let sender = json!(address::role(call.db, "0", "secretary", None)?.address);
    if sender["identity"] != call.turn["to"]["identity"] {
        return conflict("stale_secretary");
    }
    let mut scope = json!({"to":recipient,"from":sender,"project":project,"appointment":{"instance":target["instance"]}});
    let mut account = Value::Null;
    if immediate {
        scope = direct::dialogue::inquiry_scope(call.db, &scope)?;
        account = json!(staffing::alias(env, &scope["seat"]));
        if account.is_null() {
            return Ok(Preview::Unavailable("leader_account_unavailable"));
        }
    }
    Ok(Preview::Plan(
        json!({"kind":"inquiry","target":target,"source":observed,
        "checked":check["observed_ms"],"lookup":check["call_id"],"question":question,
        "scope":scope,"account":account,"immediate":immediate}),
    ))
}

// A prior read may have been a one-shot decision. Do not relabel it as a
// read of the replacement leader or require an unusable old approval.
pub(super) fn invalidate(db: &Connection, r: &Value) -> Result<Option<Value>> {
    if r["tool"] != "chat_inquiry" {
        return Ok(None);
    }
    let observed = &r["effect"]["source"];
    match secretary::inquiries::chat_source(db, field(observed, "project")?) {
        Ok(now) if now == *observed => return Ok(None),
        Err(e @ Error::Storage(_)) => return Err(e),
        _ => {}
    }
    let out = publish(
        db,
        r,
        json!({"state":"obsolete","reason":"project_facts_changed"}),
    )?;
    db.execute("UPDATE personal_turns SET status='interrupted',body=json_set(json_remove(body,'$.waiting'),'$.reason','project_facts_changed')
        WHERE request_id=? AND body->>'waiting'=?", params![field(r,"turn")?,field(r,"id")?])?;
    Ok(Some(out))
}

// A later human decision may legitimately resume the same parent turn.
// Freeze permission on the individual envelope when it is delivered, so
// no later decision can activate an earlier unanswered delivery.
pub(super) fn record_delivery(tx: &Transaction<'_>, r: &Value, delivery: &Value) -> Result<()> {
    let effect = &r["effect"];
    let mut scope = effect["scope"].clone();
    if effect["immediate"] == true {
        scope["reply_protocol"] = json!(1);
    }
    tx.execute(
        "INSERT INTO chat_inquiries(seq,request,session,message,scope,deadline)
        VALUES(?,?,?,?,?,0)",
        params![
            delivery["seq"].as_i64(),
            field(r, "id")?,
            field(r, "session")?,
            field(delivery, "message_id")?,
            scope.to_string()
        ],
    )?;
    Ok(())
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    r: &Value,
    req: &Value,
    capacity: i64,
) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    let e = &r["effect"];
    let from = address::role(tx, "0", "secretary", None)?;
    let mut delivery = direct::exchange(
        tx,
        &from,
        capacity,
        &json!({"action":"send","to":[e["scope"]["to"]],"text":e["question"],"request_id":format!("chat-{id}")}),
    )?;
    let v = &delivery.value;
    record_delivery(tx, r, v)?;
    let leader = &e["source"]["leader"];
    register(
        tx,
        id,
        "inquiry",
        &json!({"kind":"inquiry","project":e["target"]["project"],"instance":e["target"]["instance"],
        "name":leader["name"],"leader":leader["address"]["id"],"message":v["message_id"],"thread":v["thread_id"],
        "immediate":e["immediate"],"delivered_ms":v["created_ms"]}),
    )?;
    delivery.value = json!({"kind":"inquiry","project":e["target"]["project"],"state":"waiting_for_project_leader",
        "sent":true,"immediate":e["immediate"]});
    Ok(delivery)
}

// A delivery to a former appointee remains their mail. A late or duplicate
// reply must not be forwarded to another identity or a new conversation.
pub(in crate::store::work) fn respond(
    db: &Connection,
    key: &str,
    body: &Value,
    delivery: &Value,
) -> Result<bool> {
    let row=db.query_row("SELECT q.body->'effect',q.turn,d.thread_id FROM chat_inquiries i
        JOIN chat_sessions s ON s.session=i.session JOIN chat_requests q ON q.id=i.request AND q.session=i.session
        JOIN direct_envelopes d ON d.seq=i.seq WHERE i.message=? AND i.answered_ms IS NULL AND q.body->>'tool'='chat_inquiry'",
        [key],|r| Ok((stored_json(r.get(0)?)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?;
    let Some((effect, turn, thread)) = row else {
        return Ok(false);
    };
    let observed = &effect["source"];
    let project = field(observed, "project")?;
    let current = match secretary::inquiries::chat_source(db, project) {
        Ok(v) => v,
        Err(e @ Error::Storage(_)) => return Err(e),
        Err(_) => return Ok(false),
    };
    if delivery["thread_id"] != thread
        || observed["binding"] != current["binding"]
        || body["from"]["address"]["identity"] != observed["binding"]["recipient"]
        || body["to"][0]["address"]["identity"] != observed["binding"]["sender"]
    {
        return Ok(false);
    }
    let now = now_ms();
    let answer = json!({"name":body["from"]["name"],"id":body["from"]["address"]["id"],"project":project,
        "text":body["text"],"observed_ms":now,"message":delivery["message_id"],"reply_to":key});
    db.execute(
        "UPDATE chat_inquiries SET answered_ms=? WHERE message=? AND answered_ms IS NULL",
        params![now, key],
    )?;
    db.execute("UPDATE personal_turns SET body=json_insert(body,'$.inquiry_answers',json('[]')),updated_ms=?,seen_ms=NULL
        WHERE request_id=?",params![now,turn])?;
    db.execute("UPDATE personal_turns SET body=json_insert(body,'$.inquiry_answers[#]',json(?)) WHERE request_id=?",
        params![answer.to_string(),turn])?;
    Ok(true)
}
