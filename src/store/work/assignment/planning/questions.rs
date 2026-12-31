//! Only the appointed manager can ask about the current revision. Questions
//! are local human decisions, not new chat turns or delegated instructions.
use super::*;

const KIND: &str = "manager_clarification_v1";
const MAX_QUESTIONS: usize = 8;

fn invalid_question() -> Error {
    Error::Request("invalid_planning_question".into())
}

pub(super) fn ask(
    db: &Connection,
    t: &Value,
    r: &Record,
    args: &Value,
    time: i64,
) -> Result<Vec<String>> {
    let questions = args["questions"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= MAX_QUESTIONS)
        .ok_or_else(invalid_question)?;
    let (turn,requester)=db.query_row("SELECT v.turn,p.body->'to' FROM assignment_revisions v
        JOIN personal_turns p ON p.request_id=v.turn AND p.identity=?1 AND p.body->>'session'=?2
        WHERE v.assignment_id=?3 AND v.revision=?4 AND p.body->>'dispatch_protocol'=2 AND p.body->>'source'='local_human_composer'",
        params![r.audience,r.authority["session"].as_str(),r.id,r.revision],
        |row|Ok((row.get::<_,String>(0)?,stored_json(row.get(1)?)?))).optional()?.ok_or_else(stale)?;
    let mut ids = Vec::new();
    for question in questions {
        models::check_fields(question, &["question", "choices"])?;
        let prompt = field(question, "question")?;
        let choices = question
            .get("choices")
            .map(|v| v.as_array().ok_or_else(invalid_question))
            .transpose()?
            .map(Vec::as_slice)
            .unwrap_or_default();
        if prompt.len() > 2048
            || prompt.chars().any(people::unsafe_char)
            || choices.len() > 8
            || choices.iter().any(|c| {
                c.as_str().is_none_or(|s| {
                    s.is_empty() || s.len() > 256 || s.chars().any(people::unsafe_char)
                })
            })
        {
            return Err(invalid_question());
        }
        let id = mint_random_hex(16)?;
        let body = json!({"dispatch_protocol":2,"call_turn":turn,"requester":requester,"audience":"human:0",
            "root_question_id":id,"tool":"manager_submit","manager_question":KIND,
            "assignment_ref":r.id,"assignment_revision":r.revision,"project":r.project,"project_ref":r.uid,
            "proposal_revision":t["generation"],"manager":t["manager"],"manager_epoch":t["manager_epoch"],
            "question":prompt,"choices":choices,"allow_text":true,"multiple":false});
        db.execute("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
            VALUES(?,?,?,?,?,'question',?,?,'item_pending',?,?,?)",params![id,r.audience,r.authority["session"].as_str(),turn,
            field(t,"attempt")?,t["generation"].as_i64(),KIND,time,time+86_400_000,body.to_string()])?;
        ids.push(id);
    }
    Ok(ids)
}

pub(in crate::store::work) fn is_card(q: &Value) -> bool {
    q["manager_question"] == KIND && q["kind"] == "question" && q["tool"] == "manager_submit"
}

pub(in crate::store::work) fn register(db: &Connection, q: &Value) -> Result<()> {
    if !outbox::register(db, field(q, "assignment_ref")?)? {
        return Err(stale());
    }
    Ok(())
}

// The human is authenticated at personal.decide, with items::check rechecking
// their session and the original composer. A reply can clear only its leaf.
pub(in crate::store::work) fn respond(
    db: &Connection,
    q: &Value,
    req: &Value,
    reply: Value,
) -> Result<Value> {
    let r = facts::load(db, field(q, "assignment_ref")?)?;
    let f = r.facts(db)?;
    let now = now_ms();
    if q["assignment_revision"] != r.revision
        || q["project_ref"] != json!(r.uid)
        || q["audience"] != "human:0"
        || q["requester"]["identity"] != r.audience
        || r.authority["session"] != q["session"]
        || r.withdrawn
        || r.order.is_some()
        || f.manager_changed
        || f.project != Binding::Bound
        || !f.authorized
        || !matches!(f.route, Route::Manager | Route::Offline)
        || !db
            .prepare(
                "SELECT 1 FROM assignment_plans p JOIN assignment_attempts a USING(attempt_id)
              JOIN json_each(a.receipt,'$.questions') i ON i.value=?1
             WHERE p.assignment_id=?2 AND p.purpose=?3 AND p.attempt_id=?4 AND p.revision=?5
               AND p.generation=?6 AND p.manager=?7 AND p.manager_epoch=?8 AND a.revoked_ms IS NULL
               AND a.receipt->>'accepted'=1 AND a.receipt->>'revision'=p.revision",
            )?
            .exists(params![
                field(q, "id")?,
                r.id,
                PURPOSE,
                field(q, "call_id")?,
                r.revision,
                q["proposal_revision"].as_i64(),
                q["manager"].as_str(),
                q["manager_epoch"].as_i64()
            ])?
    {
        return Err(stale());
    }
    let state = field(&reply, "state")?;
    let receipt = json!({"id":q["id"],"revision":q["revision"],"state":state,"turn":q["turn"],
        "assignment_ref":r.id,"assignment_revision":r.revision,"proposal_revision":q["proposal_revision"],
        "manager":q["manager"],"manager_epoch":q["manager_epoch"],"response":reply});
    if db.execute(
        "UPDATE chat_requests SET decision=?1,receipt=?2,state=?3 WHERE id=?4 AND revision=?5
        AND state IN ('item_pending','item_deferred') AND decision IS NULL AND expires_ms>?6",
        params![
            req.to_string(),
            receipt.to_string(),
            state,
            field(q, "id")?,
            q["revision"].as_i64(),
            now
        ],
    )? != 1
    {
        return Err(stale());
    }
    register(db, q)?;
    Ok(receipt)
}

// Read back only the answers tied to this revision and original term.
// A missing leaf is an evidence gap. Never infer an answer by counting cards.
#[derive(Default)]
pub(in crate::store::work::assignment) struct Replies {
    pub pending: bool,
    pub closed: bool,
    pub missing: bool,
    pub answers: Vec<Value>,
    pub active: bool,
}

pub(in crate::store::work::assignment) fn replies(db: &Connection, r: &Record) -> Result<Replies> {
    let mut stmt=db.prepare("SELECT q.id,q.state,q.receipt,p.attempt_id=a.attempt_id,q.expires_ms,a.generation,q.decision->>'decision',q.body->>'question'
        FROM assignment_attempts a JOIN assignment_plans p ON p.assignment_id=a.assignment_id AND p.purpose=a.purpose
        JOIN json_each(a.receipt,'$.questions') i
        LEFT JOIN chat_requests q ON q.id=i.value AND q.call_id=a.attempt_id AND q.identity=?1 AND q.session=?2
            AND q.body->>'manager_question'=?3 AND q.kind='question' AND q.body->>'audience'='human:0'
            AND q.body->>'assignment_ref'=a.assignment_id AND q.body->>'assignment_revision'=a.revision
            AND q.body->>'manager'=a.manager AND q.body->>'manager_epoch'=a.manager_epoch
            AND q.body->>'proposal_revision'=a.generation AND q.revision=a.generation AND q.body->>'project_ref'=?4
        WHERE a.assignment_id=?5 AND a.purpose=?6 AND a.revision=?7 AND a.receipt->>'accepted'=1
            AND a.manager=?8 AND a.manager_epoch=?9 ORDER BY a.generation,i.key")?;
    let mut rows = stmt.query(params![
        r.audience,
        r.authority["session"].as_str(),
        KIND,
        r.uid,
        r.id,
        PURPOSE,
        r.revision,
        r.ceiling["office"]["agent"].as_str(),
        r.ceiling["office"]["epoch"].as_i64()
    ])?;
    let mut replies = Replies::default();
    while let Some(row) = rows.next()? {
        let state = row.get::<_, Option<String>>(1)?;
        replies.active |= row.get::<_, Option<bool>>(3)?.unwrap_or(false);
        match state.as_deref() {
            Some("item_pending" | "item_deferred") if row.get::<_, i64>(4)? > now_ms() => {
                replies.pending = true
            }
            Some("answered") => {
                let reply: Value = decode(
                    row.get::<_, Option<String>>(2)?
                        .unwrap_or_else(|| "null".into()),
                )?;
                let id: String = row.get(0)?;
                if reply["id"] != id
                    || reply["assignment_ref"] != r.id
                    || reply["assignment_revision"] != r.revision
                    || reply["manager"] != r.ceiling["office"]["agent"]
                    || reply["manager_epoch"] != r.ceiling["office"]["epoch"]
                    || reply["proposal_revision"] != row.get::<_, i64>(5)?
                    || reply["revision"] != reply["proposal_revision"]
                    || row.get::<_, Option<String>>(6)?.as_deref() != Some("answer")
                    || reply["response"]["question"].as_str()
                        != row.get::<_, Option<String>>(7)?.as_deref()
                    || reply["response"]["state"] != "answered"
                {
                    replies.missing = true;
                } else {
                    replies
                        .answers
                        .push(json!({"id":id,"question":reply["response"]["question"],
                    "choices":reply["response"]["choices"],"text":reply["response"]["text"]}));
                }
            }
            None => replies.missing = true,
            _ => replies.closed = true,
        }
    }
    Ok(replies)
}

pub(super) fn waiting(
    db: &Connection,
    r: &Record,
    f: &Facts,
    route: Option<Route>,
    time: i64,
) -> Result<bool> {
    let batch = replies(db, r)?;
    if !batch.active {
        return Ok(false);
    }
    if r.withdrawn
        || r.order.is_some()
        || !f.authorized
        || f.manager_changed
        || f.project != Binding::Bound
        || !matches!(f.route, Route::Manager | Route::Offline)
    {
        db.execute("UPDATE chat_requests SET state='revoked' WHERE identity=? AND body->>'assignment_ref'=?
            AND body->>'assignment_revision'=? AND body->>'manager_question'=? AND state IN ('item_pending','item_deferred')",
            params![r.audience,r.id,r.revision,KIND])?;
        retire(db, &r.id, time)?;
    } else if !batch.pending && !batch.closed && !batch.missing && route == Some(Route::Manager) {
        retire(db, &r.id, time)?;
        outbox::register(db, &r.id)?;
    } else if route == Some(Route::Offline) {
        notice::offline(db, r, time)?;
    }
    Ok(true)
}
