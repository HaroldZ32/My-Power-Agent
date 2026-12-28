//! Native questions are subordinate to a still-running host. They can
//! coexist with an ordinary business request. Neither answer can resume
//! the other and only the business decision survives a host restart.
use super::*;

fn active(db: &Connection, key: &str) -> Result<Value> {
    let turn = receipt(db, key)?;
    current(db, &turn)?;
    if turn["result_event"].is_number()
        || turn["status"] != "generating"
        || turn["cancelling"] == true
    {
        return conflict("native_session_closed");
    }
    Ok(turn)
}

fn open(db: &Connection, req: &Value) -> Result<Value> {
    let key = field(req, "request_id")?;
    let turn = active(db, key)?;
    let id = field(req, "id")?;
    let session = field(req, "host_session")?;
    let details = &req["details"];
    let prompt = &details["prompt"];
    let kind = field(prompt, "kind")?;
    if turn["to"]["id"] != req["actor"]
        || turn["model"]["harness"] != req["harness"]
        || !matches!(kind, "question" | "permission")
        || prompt.to_string().len() > 8192
        || id.len() != 32
    {
        return conflict("native_scope_changed");
    }
    let origin = field(details, "origin")?;
    let call = field(details, "call")?;
    let mut scope =
        sha256_hex(&json!([req["actor"], req["harness"], key, session, origin, call]).to_string());
    let count: i64 = db.query_row(
        "SELECT count(*) FROM chat_requests WHERE turn=? AND body->>'native'=1",
        [key],
        |r| r.get(0),
    )?;
    if turn["model"]["origin"] != "secretary" && count >= 8 {
        return conflict("native_request_limit");
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_requests WHERE turn=?1 AND (scope=?2 OR body->>'wire_scope'=?2))",
        params![key, scope],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("duplicate_native_request");
    }
    let mut body = json!({"native":true,"host_session":session,"host_request":origin,
        "requester":turn["to"],"name":turn["name"],"audience":"human:0","model":turn["model"],
        "resource":{"view":"native"},"tool":"native","question":field(prompt,"question")?,
        "allow_text":prompt["allow_text"]==true && kind=="question","choices":prompt["choices"],
        "multiple":false,"session_allowed":false});
    if let Some(view) = prompt["directory"].as_str() {
        let resource = json!({"view":view});
        if kind != "permission"
            || !matches!(
                view,
                "people" | "models" | "projects" | "coordination" | "staff_config"
            )
            || turn["waiting"].is_string()
        {
            return conflict("native_scope_changed");
        }
        let call = Call {
            db,
            turn: &turn,
            tool: "chat_lookup",
            args: &resource,
            id: id.into(),
        };
        call.can_read(&resource)?;
        if let Some(allowed) = call.allowed(&resource)? {
            return Ok(json!({"reuse":allowed}));
        }
        if call.direct_read(view) {
            return Ok(json!({"reuse":true}));
        }
        // Keep ACP replay protection scoped to the wire call. The human's
        // refusal belongs to the exact platform read for this chat session.
        body["wire_scope"] = json!(scope);
        scope = call.scope(&resource);
        body["resource"] = resource;
        body["tool"] = json!("chat_lookup");
    }
    // Withhold local paths and possible credentials even from the request
    // history. An operation that cannot be described safely is not offered.
    if prompt_text(field(prompt, "question")?)? != prompt["question"] {
        return invalid("private_native_prompt");
    }
    if let Some(items) = prompt["choices"].as_array() {
        for item in items {
            let label = item
                .as_str()
                .ok_or_else(|| Error::Request("invalid_native_choice".into()))?;
            if prompt_text(label)? != label {
                return invalid("private_native_prompt");
            }
        }
    } else if kind == "question" {
        return invalid("invalid_native_choice");
    }
    let now = now_ms();
    let expiry = now + integer(details.get("ttl_ms"), 1, 75_000, "invalid_native_expiry")?;
    body["host_deadline_ms"] = json!(expiry);
    // An independent revision sequence keeps business request budget and
    // one-pending-request constraints scoped to the original platform call.
    db.execute("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
        VALUES(?,?,?,?,?,?,?,?,'native_live',?,?,?)",
        params![id,field(&turn["to"],"identity")?,field(&turn,"session")?,key,call,kind,count+1,scope,now,expiry,body.to_string()])?;
    let event =
        json!({"native":true,"tool":body["tool"],"kind":kind,"observed_ms":now,"call_id":id});
    db.execute("UPDATE personal_turns SET body=json_insert(json_set(body,'$.restricted',json('true'),
        '$.host_records',coalesce(body->'host_records',json('[]'))->'$'),'$.host_records[#]',json(?)) WHERE request_id=?",
        params![event.to_string(),key])?;
    Ok(json!({"id":id}))
}

pub(super) fn read_once(call: &Call<'_>, grant: &Value, platform: &Value) -> Result<Value> {
    let r = get(call.db, field(grant, "id")?)?;
    if r["native"] != true
        || r["tool"] != "chat_lookup"
        || r["kind"] != "permission"
        || r["turn"] != call.key()
        || r["session"] != call.session()
        || r["requester"] != call.turn["to"]
        || r["host_session"] != grant["session"]
        || r["resource"] != *call.args
        || r["decision"]["decision"] != "once"
        || r["receipt"]["state"] != "allowed_once"
        || r["expires_ms"].as_i64().unwrap_or_default() <= now_ms()
        || !matches!(
            r["state"].as_str(),
            Some("allowed_once" | "native_dispatch")
        )
        || call.allowed(call.args)? == Some(false)
    {
        return conflict("native_scope_changed");
    }
    if call.db.execute("UPDATE chat_requests SET body=json_set(body,'$.used_by',?) WHERE id=? AND body->>'used_by' IS NULL",
        params![call.id,field(&r,"id")?])?!=1{return conflict("native_permission_used");}
    call.lookup(Some(call.args), platform)
}

pub(super) fn decide(db: &Connection, request: &Value, req: &Value) -> Result<Value> {
    let id = field(request, "id")?;
    let key = field(request, "turn")?;
    let action = field(req, "decision")?;
    if request["decision"].is_object() {
        if !matches!(
            request["state"].as_str(),
            Some("answered" | "denied" | "allowed_once" | "cancelled")
        ) {
            return conflict("native_session_closed");
        }
        check_request_match(&request["decision"], req)?;
        let mut result = request["receipt"].clone();
        result["replay"] = json!(true);
        return Ok(result);
    }
    if !matches!(request["state"].as_str(), Some("pending" | "deferred"))
        || request["expires_ms"].as_i64().unwrap_or(0) <= now_ms()
    {
        return conflict("native_session_closed");
    }
    let turn = active(db, key)?;
    if turn["session"] != request["session"] || request["requester"] != turn["to"] {
        return conflict("native_scope_changed");
    }
    let mut result = json!({"id":id,"turn":key,"revision":req["revision"]});
    let state = match (field(request, "kind")?, action) {
        (_, "defer") => {
            db.execute(
                "UPDATE chat_requests SET state='native_held' WHERE id=?",
                [id],
            )?;
            result["state"] = json!("deferred");
            return Ok(result);
        }
        (_, "cancel") => "cancelled",
        ("permission", "once") => "allowed_once",
        ("permission", "deny") => "denied",
        ("question", "answer") => {
            let answer = answer(request, req)?;
            if req["text"].is_string() && answer["text"] != req["text"] {
                return invalid("private_native_answer");
            }
            "answered"
        }
        _ => return invalid("invalid_native_decision"),
    };
    result["state"] = json!(state);
    db.execute(
        "UPDATE chat_requests SET state='native_dispatch',decision=?,receipt=? WHERE id=?",
        params![req.to_string(), result.to_string(), id],
    )?;
    result["native_dispatch"] = json!({"session":request["host_session"],"turn":key,"agent":turn["to"]["id"],
        "harness":turn["model"]["harness"],"id":id,"reply":req});
    Ok(result)
}

pub(in crate::store::work::personal) fn handle(db: &Connection, req: &Value) -> Result<Value> {
    if req["action"] == "personal.native.open" {
        return open(db, req);
    }
    let id = field(req, "id")?;
    let session = field(req, "host_session")?;
    let r = get(db, id)?;
    if r["native"] != true || r["host_session"] != session {
        return conflict("native_scope_changed");
    }
    if req["action"] == "personal.native.sent" && req["sent"] == true {
        if db.execute("UPDATE chat_requests SET state=receipt->>'state' WHERE id=? AND state='native_dispatch'",[id])?!=1{
            return conflict("native_session_closed");
        }
    } else {
        db.execute("UPDATE chat_requests SET state='expired',receipt=NULL WHERE id=? AND state IN ('native_live','native_held','native_dispatch')",[id])?;
    }
    Ok(json!({"id":id}))
}

pub(in crate::store::work::personal) fn close(db: &Connection, key: &str) -> Result<()> {
    db.execute("UPDATE chat_requests SET state='expired' WHERE turn=? AND state IN ('native_live','native_held')",[key])?;
    Ok(())
}
