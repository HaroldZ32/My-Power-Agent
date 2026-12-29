//! Messages are immutable. A matter points at its current instruction and
//! revision, never at a model session or a text-search result.
use super::*;

pub(in crate::store::work) fn message(
    db: &Connection,
    scope: &Value,
    origin: &str,
    kind: &str,
    body: &Value,
    time: i64,
) -> Result<i64> {
    db.execute(
        "INSERT INTO secretary_messages(project,uid,origin,kind,op,matter,revision,body,created_ms)
                VALUES(?,?,?,?,?,?,?,?,?)",
        params![
            scope["project"].as_str(),
            scope["instance"].as_str(),
            origin,
            kind,
            scope["operation_id"].as_str(),
            scope["matter_id"].as_str(),
            scope["revision"].as_i64(),
            body.to_string(),
            time
        ],
    )?;
    Ok(db.last_insert_rowid())
}

fn project_scope(db: &Connection, req: &Value) -> Result<Value> {
    let Some(p) = req["project"].as_str() else {
        return Ok(json!({}));
    };
    let uid: String = db
        .query_row(
            "SELECT uid FROM project_instances WHERE project=?",
            [p],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    Ok(json!({"project":p,"instance":uid}))
}

pub(super) fn recorded(tx: &Transaction<'_>, op: &str) -> Result<Value> {
    if op.starts_with("RM-") {
        return invalid("requires_meeting_request");
    }
    tx.query_row("SELECT id,project,uid,revision,goal,state,waiting_for,next_action,due_ms,
                 timezone,reminded,order_id,op,source_seq,receipt,updated_ms FROM secretary_matters WHERE id=?",
                [op],matter_row).optional()?.ok_or_else(||Error::NotFound("unknown_matter".into()))
}

fn matter_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"matter_id":r.get::<_,String>(0)?,"project":r.get::<_,Option<String>>(1)?,
        "instance":r.get::<_,Option<String>>(2)?,"revision":r.get::<_,i64>(3)?,
        "goal":r.get::<_,String>(4)?,"state":r.get::<_,String>(5)?,
        "waiting_for":r.get::<_,Option<String>>(6)?,"next":r.get::<_,String>(7)?,
        "due_ms":r.get::<_,Option<i64>>(8)?,"timezone":r.get::<_,String>(9)?,
        "reminded":r.get::<_,Option<i64>>(10)?,"order_id":r.get::<_,Option<String>>(11)?,
        "operation_id":r.get::<_,Option<String>>(12)?,"source_message_id":r.get::<_,i64>(13)?,
        "receipt":stored_json(r.get(14)?)?,"updated_ms":r.get::<_,i64>(15)?}),
    )
}

pub(super) fn matters(db: &Connection, req: &Value) -> Result<Value> {
    let scope = project_scope(db, req)?;
    let mut stmt = db.prepare(
        "SELECT id,project,uid,revision,goal,state,waiting_for,next_action,due_ms,
                  timezone,reminded,order_id,op,source_seq,receipt,updated_ms FROM secretary_matters
                  WHERE (?1 IS NULL OR uid=?1) AND (?2 IS NULL OR state=?2)
                  AND (?3 IS NULL OR id=?3) AND (?6 OR id NOT GLOB 'IQ-*') AND (?5 OR id NOT GLOB 'RM-*')
                  ORDER BY state IN ('done','cancelled'),due_ms IS NULL,due_ms,updated_ms DESC,id
                  LIMIT 50 OFFSET ?4",
    )?;
    let rows = stmt
        .query_map(
            params![
                scope["instance"].as_str(),
                req["state"].as_str(),
                req["matter_id"].as_str(),
                req["offset"].as_i64().unwrap_or_default(),
                req["_meeting_read"] == true || req["_device"].is_null(),
                req["_device"].is_null()
            ],
            matter_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"matters":rows}))
}

pub(super) fn messages(db: &Connection, req: &Value) -> Result<Value> {
    let scope = project_scope(db, req)?;
    let after = req["after"].as_i64().unwrap_or(0);
    let mut stmt = db.prepare(
        "SELECT seq,project,uid,origin,kind,op,matter,revision,body,created_ms,
        (SELECT json_object('agent',s.agent,'display_name',s.display_name) FROM person_signatures s
         WHERE s.kind=CASE WHEN m.origin='secretary' THEN 'secretary'
         WHEN m.origin='project' AND m.kind='report' THEN 'report' END
         AND s.seq=CASE WHEN m.origin='secretary' THEN m.seq ELSE json_extract(m.body,'$.submission_id') END)
        FROM secretary_messages m WHERE seq>?1 AND (?2 IS NULL OR uid=?2)
        AND (NOT ?5 OR NOT EXISTS(SELECT 1 FROM conversation_private x WHERE x.op=m.op))
        AND (?8 OR coalesce(m.matter,'') NOT GLOB 'IQ-*') AND (?6 OR m.kind!='delivery') AND (?7 OR m.kind!='meeting')
        AND (?3 IS NULL OR matter=?3) AND (?4 IS NULL OR seq=?4) ORDER BY seq LIMIT 51",
    )?;
    let rows = stmt.query_map(
        params![
            after,
            scope["instance"].as_str(),
            req["matter_id"].as_str(),
            req["message_id"].as_i64(),
            req["_shared"] == true,
            req["_delivery_read"] == true,
            req["_meeting_read"] == true || req["_device"].is_null(),
            req["_device"].is_null()
        ],
        |r| {
            Ok(
                json!({"message_id":r.get::<_,i64>(0)?,"project":r.get::<_,Option<String>>(1)?,
        "instance":r.get::<_,Option<String>>(2)?,"origin":r.get::<_,String>(3)?,
        "kind":r.get::<_,String>(4)?,"operation_id":r.get::<_,Option<String>>(5)?,
        "matter_id":r.get::<_,Option<String>>(6)?,"revision":r.get::<_,Option<i64>>(7)?,
        "body":stored_json(r.get(8)?)?,"created_ms":r.get::<_,i64>(9)?,
        "signature":r.get::<_,Option<String>>(10)?.map(stored_json).transpose()?}),
            )
        },
    )?;
    let mut messages = Vec::new();
    let mut bytes = 0;
    let mut cursor = after;
    let mut more = false;
    for row in rows {
        let item = row?;
        bytes += item.to_string().len();
        if !messages.is_empty() && (bytes > 512 * 1024 || messages.len() == 50) {
            more = true;
            break;
        }
        cursor = item["message_id"].as_i64().unwrap();
        messages.push(item);
    }
    Ok(json!({"messages":messages,"cursor":cursor,"more":more}))
}

fn insert_matter(tx: &Transaction<'_>, scope: &Value, input: &Value, time: i64) -> Result<()> {
    let zone = input["timezone"].as_str().unwrap_or("UTC");
    events::offset(zone)?;
    let mut who = input["waiting_for"].as_str().map(str::to_owned);
    let (mut state, mut next) = match who.as_deref() {
        Some("0") => ("waiting_user", "等待用户答复"),
        Some(agent) => {
            validate_ai_agent_id(agent)?;
            ("waiting_member", "等待成员汇报")
        }
        None => ("review", "核对进展"),
    };
    let order_id = input["order_id"].as_str();
    if let Some(id) = order_id {
        let p = Store::query_project(tx, field(scope, "project")?)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let b = Board::load(tx, &p)?;
        let order = &b.orders[b.index(id)?];
        if followups::waiting_on_children(&b, order) {
            if who.is_none() {
                (state, next) = followups::CHILD_WAIT;
                who = (!order.owner.is_empty()).then(|| order.owner.clone());
            }
        } else {
            (state, next) = events::state(&order.state);
        }
    }
    let next = if input["next"].is_null() {
        next
    } else {
        field(input, "next")?
    };
    tx.execute(
        "INSERT INTO secretary_matters(id,project,uid,revision,goal,state,waiting_for,
        next_action,due_ms,timezone,order_id,op,source_seq,receipt,updated_ms,since_event)
        VALUES(?,?,?,1,?,?,?,?,?,?,?,?,?,'{}',?,?)",
        params![
            field(scope, "matter_id")?,
            scope["project"].as_str(),
            scope["instance"].as_str(),
            field(input, "text")?,
            state,
            who,
            next,
            deadline(input)?,
            zone,
            order_id,
            scope["operation_id"].as_str(),
            scope["message_id"].as_i64(),
            time,
            events::latest(tx)?
        ],
    )?;
    Ok(())
}

fn deadline(input: &Value) -> Result<Option<i64>> {
    match input.get("due_ms") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(integer(
            Some(v),
            1,
            253_402_300_799_999,
            "invalid_deadline",
        )?)),
    }
}

/// Join an M18 plan to its message and (for actions only) a tracked matter.
pub(super) fn begin(tx: &Transaction<'_>, input: &Value, plan: &mut Value) -> Result<()> {
    let time = now_ms();
    let tracked = plan["pending"].is_array();
    if tracked {
        plan["matter_id"] = plan["operation_id"].clone();
        plan["revision"] = json!(1);
    }
    plan["message_id"] = json!(message(tx, plan, "user", "user", input, time)?);
    if tracked && plan["follow_up"].is_object() {
        let goal = followups::matter(tx, plan, time)?;
        insert_matter(tx, plan, &goal, time)?;
    } else if tracked {
        insert_matter(tx, plan, input, time)?;
    }
    sync_plan(tx, plan)
}

pub(super) fn sync_plan(tx: &Transaction<'_>, plan: &Value) -> Result<()> {
    let time = now_ms();
    let status = field(plan, "status")?;
    let kind = match status {
        "running" => "progress",
        "confirm" => "confirmation",
        "waiting" => "waiting",
        "clarify" => "clarification",
        _ => "receipt",
    };
    let body = public(plan.clone());
    let op = field(plan, "operation_id")?;
    if let Some(uid) = plan["instance"].as_str() {
        tx.execute(
            "UPDATE secretary_messages SET uid=? WHERE op=? AND uid IS NULL",
            params![uid, op],
        )?;
    }
    let (state, next, who) = match status {
        "confirm" => ("waiting_user", "等待用户确认", Some("0")),
        "declined" => ("cancelled", "用户已拒绝", None),
        "done" if plan["order_id"].is_string() => ("waiting_member", "跟进工单进展", None),
        "done" => ("done", "已完成", None),
        _ => ("review", "检查办理进度和暂停原因", None),
    };
    tx.execute("UPDATE secretary_matters SET uid=?,order_id=?,state=?,waiting_for=?,next_action=?,receipt=?,updated_ms=?
        WHERE op=? AND revision=1 AND state NOT IN ('done','cancelled')",
        params![plan["instance"].as_str(),plan["order_id"].as_str(),state,who,next,body.to_string(),time,op])?;
    message(tx, plan, "secretary", kind, &body, time)?;
    Ok(())
}

fn edit(tx: &Transaction<'_>, req: &Value, op: &str, time: i64) -> Result<Value> {
    let id = field(req, "matter_id")?;
    let mut prior = recorded(tx, id)?;
    if req["revision"] != prior["revision"]
        || matches!(prior["state"].as_str(), Some("done" | "cancelled"))
    {
        return conflict("matter_revision_changed");
    }
    let action = field(req, "action")?;
    let closed = action != "revise";
    if id.starts_with("IQ-") {
        if action != "cancel" || req["_device"].is_string() {
            return invalid("inquiry_requires_new_confirmation");
        }
        prior["waiting_for"] = Value::Null;
    }
    if !closed && project_scope(tx, &prior)?["instance"] != prior["instance"] {
        return conflict("matter_project_changed");
    }
    if req["clear_due"] == true && !req["due_ms"].is_null() {
        return invalid("conflicting_deadline");
    }
    let revision = prior["revision"].as_i64().unwrap() + 1;
    prior["revision"] = json!(revision);
    let original = prior["operation_id"].clone();
    prior["operation_id"] = json!(op);
    let seq = message(tx, &prior, "user", "decision", req, time)?;
    for k in ["text", "next", "waiting_for", "timezone"] {
        if !req[k].is_null() {
            prior[if k == "text" { "goal" } else { k }] = json!(field(req, k)?);
        }
    }
    let old_due = prior["due_ms"].clone();
    if !req["due_ms"].is_null() {
        prior["due_ms"] = json!(deadline(req)?);
    }
    if closed || req["clear_due"] == true {
        prior["due_ms"] = Value::Null;
        if !closed && prior["receipt"]["follow_up"].is_object() && req["next"].is_null() {
            prior["next"] = json!("核对当前进展");
        }
    }
    // Editing the description or zone of a delivered reminder must not
    // re-arm the same instant under a different revision number.
    let reminded =
        (prior["reminded"].is_number() && prior["due_ms"] == old_due).then_some(revision);
    events::offset(field(&prior, "timezone")?)?;
    if let Some(agent) = prior["waiting_for"].as_str().filter(|a| *a != "0") {
        validate_ai_agent_id(agent)?;
    }
    if let Some(op) = original.as_str() {
        let mut pending = read_plan(tx, &json!({"operation_id":op}))?;
        if pending["pending"].as_array().is_some_and(|v| !v.is_empty()) {
            pending["status"] = json!(if action == "cancel" {
                "cancelled"
            } else {
                "superseded"
            });
            pending["pending"] = json!([]);
            pending["summary"] = json!("交办已修订，先前未执行的步骤已失效。");
            tx.execute(
                "UPDATE secretary_requests SET body=? WHERE op=?",
                params![pending.to_string(), op],
            )?;
            prior["receipt"] = public(pending);
            prior["waiting_for"] = Value::Null;
            if req["next"].is_null() {
                prior["next"] = json!("核对旧回执，再明确交办新的步骤");
            }
        }
    }
    let state = match action {
        "cancel" => "cancelled",
        "finish" => "done",
        _ if prior["waiting_for"] == "0" => "waiting_user",
        _ if prior["waiting_for"].is_string() => "waiting_member",
        _ => "review",
    };
    let next = match action {
        "cancel" => "已撤销跟踪",
        "finish" => "已办结",
        _ => field(&prior, "next")?,
    };
    tx.execute(
        "UPDATE secretary_matters SET revision=?,state=?,goal=?,waiting_for=?,next_action=?,
        due_ms=?,timezone=?,reminded=?,source_seq=?,receipt=?,updated_ms=?,
        since_event=CASE WHEN order_id IS NULL THEN ? ELSE since_event END WHERE id=?",
        params![
            revision,
            state,
            field(&prior, "goal")?,
            prior["waiting_for"].as_str(),
            next,
            prior["due_ms"].as_i64(),
            prior["timezone"].as_str(),
            reminded,
            seq,
            prior["receipt"].to_string(),
            time,
            events::latest(tx)?,
            id
        ],
    )?;
    recorded(tx, id)
}

pub(super) fn request(tx: &Transaction<'_>, req: &Value, service_id: &str) -> Result<Value> {
    let key = field(req, "request_id")?;
    validate_request_id(key)?;
    if let Some((existing, reply)) = lookup(tx, key)? {
        check_request_match(&existing, req)?;
        return Ok(reply);
    }
    let action = field(req, "action")?;
    let time = req["now_ms"].as_i64().unwrap_or_else(now_ms);
    let op = mint_random_hex(16)?;
    let mut result = if matches!(action, "revise" | "cancel" | "finish") {
        let mut changed = edit(tx, req, &op, time)?;
        changed["message_id"] = changed["source_message_id"].clone();
        changed
    } else {
        let mut scope = project_scope(tx, req)?;
        scope["operation_id"] = json!(op);
        if action == "track" {
            scope["matter_id"] = json!(op);
            scope["revision"] = json!(1);
        } else if let Some(id) = req["matter_id"].as_str() {
            if id.starts_with("IQ-") {
                return invalid("inquiry_requires_new_confirmation");
            }
            let m = recorded(tx, id)?;
            if m["instance"] != scope["instance"] || m["project"] != scope["project"] {
                return invalid("matter_outside_context");
            }
            scope["matter_id"] = json!(id);
            scope["revision"] = m["revision"].clone();
        }
        let seq = message(tx, &scope, "user", "user", req, time)?;
        scope["message_id"] = json!(seq);
        let response = match action {
            "track" => {
                insert_matter(tx, &scope, req, time)?;
                recorded(tx, &op)?
            }
            "subscribe" => events::subscribe(tx, req, field(&scope, "instance")?, time)?,
            "chat" => {
                field(req, "text")?;
                if req["use_host"] == true {
                    scope["authority_version"] = json!(tx.query_row(
                        "SELECT version FROM secretary_service WHERE slot=1",
                        [],
                        |r| r.get::<_, i64>(0)
                    )?);
                    json!({"status":"generating","summary":"已接收，正在生成回复。"})
                } else {
                    json!({"status":"done","summary":"已记录这条消息。需要提醒时可添加跟踪事项。"})
                }
            }
            "remember" => {
                field(req, "text")?;
                if !matches!(field(req, "kind")?, "preference" | "experience") {
                    return invalid("invalid_note_kind");
                }
                json!({"status":"indexing"})
            }
            _ => return invalid("invalid_secretary_operation"),
        };
        scope
            .as_object_mut()
            .unwrap()
            .extend(response.as_object().unwrap().clone());
        scope
    };
    result["agent_id"] = json!(service_id);
    result["request_id"] = json!(key);
    result["operation_id"] = json!(op);
    if result["status"].is_null() {
        result["status"] = json!("done");
    }
    if result["status"] != "indexing" {
        let kind = if result["status"] == "generating" {
            "progress"
        } else if action == "chat" {
            "reply"
        } else {
            "receipt"
        };
        message(tx, &result, "secretary", kind, &result, time)?;
    }
    tx.execute(
        "INSERT INTO secretary_requests VALUES(?,?,?,?,?)",
        params![op, key, req.to_string(), result.to_string(), time],
    )?;
    Ok(result)
}

pub(super) fn finish_turn(tx: &Transaction<'_>, req: &Value) -> Result<Value> {
    let mut reply = read_plan(tx, req)?;
    if !matches!(reply["status"].as_str(), Some("generating" | "indexing")) {
        return Ok(reply);
    }
    let mut reason = req["reason"].clone();
    // The host can finish after a project replacement, edit or model switch.
    // Recheck in the same transaction that publishes the reply.
    if reply["status"] == "generating" && reason.is_null() {
        if conversation::check_origin(tx, &reply).is_err() {
            reason = json!("device_not_authorized");
        }
        let version = tx.query_row(
            "SELECT version FROM secretary_service WHERE slot=1",
            [],
            |r| r.get::<_, i64>(0),
        )?;
        if reply["authority_version"] != version {
            reason = json!("secretary_authority_changed");
        } else if let Some(p) = reply["project"].as_str() {
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_instances WHERE project=? AND uid=?)",
                params![p, reply["instance"].as_str()],
                |r| r.get::<_, bool>(0),
            )? {
                reason = json!("secretary_project_changed");
            }
        }
        if let Some(matter) = reply["matter_id"].as_str() {
            if recorded(tx, matter)?["revision"] != reply["revision"] {
                reason = json!("matter_revision_changed");
            }
        }
    }
    let kind = if reason.is_string() {
        reply["status"] = json!("interrupted");
        reply["reason"] = reason;
        reply["summary"] = json!("本轮已中断。请核对原话与最新交办。");
        "waiting"
    } else {
        reply["summary"] = req["summary"].clone();
        if req["suggestions"].is_array() && reply["status"] == "generating" {
            reply["suggestions"] = req["suggestions"].clone();
        }
        reply["status"] = json!("done");
        if req["memory_id"].is_number() {
            reply["memory_id"] = req["memory_id"].clone();
        }
        "reply"
    };
    tx.execute(
        "UPDATE secretary_requests SET body=? WHERE op=?",
        params![reply.to_string(), field(req, "operation_id")?],
    )?;
    message(tx, &reply, "secretary", kind, &reply, now_ms())?;
    Ok(reply)
}

fn excerpt(text: &str) -> String {
    text.chars().take(360).collect()
}

fn message_excerpt(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let body = stored_json(r.get(3)?)?;
    let text = ["text", "summary", "goal", "action"]
        .iter()
        .find_map(|k| body[*k].as_str())
        .unwrap_or_default();
    Ok(
        json!({"message_id":r.get::<_,i64>(0)?,"origin":r.get::<_,String>(1)?,
        "kind":r.get::<_,String>(2)?,"text":excerpt(text)}),
    )
}

fn push_with_budget(output: &mut Value, key: &str, v: Value, budget: usize) -> bool {
    if output.to_string().len() + v.to_string().len() + 1 > budget {
        return false;
    }
    output[key].as_array_mut().unwrap().push(v);
    true
}

/// Rebuild from original, scoped records. No previous summary is treated as a
/// new instruction. Keep bounded excerpts with IDs for on-demand retrieval.
pub(super) fn context(db: &Connection, req: &Value) -> Result<Value> {
    let budget = req["budget"].as_u64().unwrap_or(24576).clamp(2048, 49152) as usize;
    let mut ctx = project_scope(db, req)?;
    let uid = ctx["instance"].as_str().map(str::to_owned);
    ctx["open"] = json!([]);
    ctx["recent"] = json!([]);
    ctx["orders"] = json!([]);
    if !req["reply_to"].is_null() {
        // A quoted message can be much older than the recent window.
        let mut quote = db
            .query_row(
                "SELECT seq,origin,kind,body FROM secretary_messages m WHERE uid IS ?1
             AND project IS ?2 AND seq=?3 AND coalesce(m.matter,'') NOT GLOB 'IQ-*' AND kind NOT IN ('delivery','meeting') AND (NOT ?4 OR NOT EXISTS(
               SELECT 1 FROM conversation_private x WHERE x.op=m.op))",
                params![
                    uid,
                    req["project"].as_str(),
                    req["reply_to"].as_i64(),
                    req["_shared"] == true
                ],
                message_excerpt,
            )
            .optional()?
            .ok_or_else(|| Error::Request("matter_outside_context".into()))?;
        // JSON escaping can expand a single character to six bytes.
        if quote.to_string().len() + ctx.to_string().len() + 80 > budget {
            quote["text"] = json!(quote["text"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(128)
                .collect::<String>());
        }
        ctx["quoted"] = quote;
    }
    let mut stmt = db.prepare(
        "SELECT id,revision,goal,state,next_action,due_ms,source_seq,order_id
            FROM secretary_matters WHERE uid IS ?1 AND project IS ?3 AND id NOT GLOB 'RM-*' AND id NOT GLOB 'IQ-*' AND state NOT IN ('done','cancelled')
            ORDER BY (id IS ?2) DESC,updated_ms DESC,id LIMIT 16",
    )?;
    let tasks = stmt
        .query_map(
            params![uid, req["matter_id"].as_str(), req["project"].as_str()],
            |r| {
                Ok(json!({
                    "matter_id":r.get::<_,String>(0)?,"revision":r.get::<_,i64>(1)?,
                    "goal":excerpt(&r.get::<_,String>(2)?),"state":r.get::<_,String>(3)?,
                    "next":excerpt(&r.get::<_,String>(4)?),"due_ms":r.get::<_,Option<i64>>(5)?,
                    "source_message_id":r.get::<_,i64>(6)?,"order_id":r.get::<_,Option<String>>(7)?
                }))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if req["matter_id"].is_string() && !tasks.iter().any(|t| t["matter_id"] == req["matter_id"]) {
        return invalid("matter_outside_context");
    }
    let mut stmt=db.prepare("SELECT seq,origin,kind,body FROM secretary_messages m WHERE uid IS ? AND project IS ? AND
        (NOT ? OR NOT EXISTS(SELECT 1 FROM conversation_private x WHERE x.op=m.op)) AND
        coalesce(m.matter,'') NOT GLOB 'IQ-*' AND kind!='meeting' AND (origin='user' OR kind IN ('reply','report','blocked','accepted','failed')) ORDER BY seq DESC LIMIT 12")?;
    let recent = stmt
        .query_map(
            params![uid, req["project"].as_str(), req["_shared"] == true],
            message_excerpt,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut orders = Vec::new();
    if let Some(p) = req["project"].as_str() {
        let project = Store::query_project(db, p)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(db, &project)?;
        ctx["board_version"] = json!(board.version);
        let mut all = board.orders;
        all.sort_by_key(|o| {
            (
                !tasks.iter().any(|t| t["order_id"] == o.id),
                matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED"),
            )
        });
        for o in all.into_iter().take(12) {
            orders.push(
                json!({"order_id":o.id,"version":o.version,"outcome":excerpt(&o.outcome),
            "acceptance":excerpt(&o.acceptance),"state":o.state,"owner":o.owner,
            "evidence":o.result.as_deref().map(excerpt),"note":excerpt(&o.note)}),
            );
        }
    }
    for i in 0..16 {
        for (name, items) in [("open", &tasks), ("recent", &recent), ("orders", &orders)] {
            if let Some(v) = items.get(i) {
                push_with_budget(&mut ctx, name, v.clone(), budget);
            }
        }
    }
    Ok(ctx)
}

pub(super) fn recover_turns(tx: &Transaction<'_>) -> Result<Value> {
    let mut stmt = tx.prepare(
        "SELECT body FROM secretary_requests
        WHERE json_extract(body,'$.status')='generating' OR
        (json_extract(body,'$.status')='running' AND json_extract(input,'$.use_host')=1)",
    )?;
    let stale = stmt
        .query_map([], |r| stored_json(r.get(0)?))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for mut plan in stale {
        let reason = "service_restarted";
        let summary = "守护进程已重启，本轮生成中断。请先核对已保存的步骤。";
        if plan["status"] == "generating" {
            finish_turn(
                tx,
                &json!({"operation_id":plan["operation_id"],"reason":reason,"summary":summary}),
            )?;
        } else {
            plan["status"] = json!("waiting");
            plan["reason"] = json!(reason);
            plan["summary"] = json!(summary);
            save_plan(tx, &plan)?;
        }
    }
    Ok(json!({}))
}
