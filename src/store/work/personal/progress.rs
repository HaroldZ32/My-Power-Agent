//! Evidence belongs to a single local instruction (including all of its
//! approvals and attempts). A host never selects the step or declares progress.
use super::*;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "chat_progress_facts")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE chat_progress_facts(
            turn TEXT NOT NULL, digest BLOB NOT NULL CHECK(length(digest)=32),
            PRIMARY KEY(turn,digest)) WITHOUT ROWID;",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::CHAT_PROGRESS_WRITER],
    )?;
    tx.commit()
}

// Compare individual business objects, independent of page boundaries,
// presentation order, version clocks and the query that found them. Never
// duplicate private result text or user-supplied arguments in this index.
fn fact(value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            let mut items: Vec<_> = items.iter().map(fact).collect();
            items.sort_by_cached_key(Value::to_string);
            Value::Array(items)
        }
        Value::Object(fields) => {
            let mut out = serde_json::Map::new();
            for (key, item) in fields {
                // Groups and some team views paginate only "lines". The
                // order view instead repeats its structured rows there.
                if (key == "lines" && fields.get("orders").is_some_and(Value::is_array))
                    || (key.ends_with("_ms")
                        && !matches!(key.as_str(), "due_ms" | "deadline_ms" | "expires_ms"))
                    || (key == "target_revision"
                        && fields.get("topic").is_some_and(|v| v == "versions"))
                    || (key == "total" && !fields.get("topic").is_some_and(|v| v == "team_count"))
                    || key.ends_with("_version")
                    || key.ends_with("_cursor")
                    || key.ends_with("_offset")
                    || key.ends_with("_ordinal")
                    || key.ends_with("_truncated")
                    || key.ends_with("_shown")
                    || key.ends_with("_total")
                    || matches!(
                        key.as_str(),
                        "source"
                            | "tool"
                            | "call_id"
                            | "input_version"
                            | "cursor"
                            | "revision"
                            | "version"
                            | "observation"
                            | "ordinal"
                            | "sort_order"
                            | "offset"
                            | "filter"
                            | "query"
                            | "shown"
                            | "truncated"
                            | "truncation_reason"
                            | "before_seq"
                            | "scan_bounded"
                            | "scan_limit"
                            | "next_steps"
                            | "reference_call_id"
                            | "repeat_count"
                            | "loop_warning"
                            | "gap"
                            | "unresolved"
                            | "unresolved_people"
                            | "counts"
                            | "queue_position"
                    )
                {
                    continue;
                }
                out.insert(key.clone(), fact(item));
            }
            // A receipt revision identifies a real business transition. A
            // directory or board revision by itself does not.
            if fields.contains_key("is_head")
                || fields.contains_key("receipt_ref")
                || fields.contains_key("request")
                || fields.contains_key("request_id")
            {
                for key in ["revision", "version"] {
                    if let Some(v) = fields.get(key) {
                        out.insert(key.into(), v.clone());
                    }
                }
            }
            Value::Object(out)
        }
        _ => value.clone(),
    }
}

fn new_facts(db: &Connection, key: &str, result: &Value) -> Result<usize> {
    if result["state"] != "verified" || result["no_new_information"] == true {
        return Ok(0);
    }
    let source = &result["source"];
    let scope = json!([
        source["instance"],
        result["instance"],
        source["view"],
        source["kind"]
    ]);
    let mut insert = db.prepare_cached(
        "INSERT INTO chat_progress_facts(turn,digest) VALUES(?,?) ON CONFLICT DO NOTHING",
    )?;
    let mut add = |field: &str, v: &Value| {
        let hash = sha256_bytes(&json!([scope, field, v]).to_string());
        insert.execute(params![key, hash])
    };
    let mut n = 0;
    let mut summary = serde_json::Map::new();
    if let Value::Object(fields) = fact(result) {
        for (name, item) in fields {
            if let Value::Array(items) = item {
                for row in items {
                    n += add(&name, &row)?;
                }
            } else {
                summary.insert(name, item);
            }
        }
    }
    n += add("summary", &Value::Object(summary))?;
    if !result.as_object().is_some_and(|fields| {
        fields
            .iter()
            .any(|(k, v)| (k == "cursor" || k.ends_with("_cursor")) && !v.is_null())
    }) {
        n += add("end", &Value::Null)?;
    }
    Ok(n)
}

// A restart and the one-second recovery delay consume the same queue
// window. Waiting for a human decision does not use this deadline.
pub(super) fn queue_expired(wait: &Value, now: i64) -> bool {
    let deadline = match wait["kind"].as_str() {
        Some("queue") => wait["check_ms"].as_i64(),
        Some("backoff") => wait["since_ms"]
            .as_i64()
            .map(|start| start.saturating_add(crate::secretary::QUEUE_LIMIT_MS)),
        _ => return false,
    };
    deadline.is_none_or(|until| now >= until)
}

pub(super) fn initial(time: i64) -> Value {
    json!({"protocol":1,"step":0,"attempt":0,"stage":"observing","stalls":0,"facts":0,
           "version":0,"last_progress_ms":time,"wait":{"kind":"queue","since_ms":time,
           "check_ms":time.saturating_add(crate::secretary::QUEUE_LIMIT_MS)}})
}

pub(super) fn save(db: &Connection, key: &str, p: &Value) -> Result<()> {
    db.execute(
        "UPDATE personal_turns SET body=json_set(body,'$.progress',json(?)) WHERE request_id=?",
        params![p.to_string(), key],
    )?;
    Ok(())
}

pub(super) fn launched(db: &Connection, turn: &mut Value) -> Result<()> {
    let Some(mut p) = turn.get("progress").cloned() else {
        return Ok(());
    };
    p["wait"] = Value::Null;
    p["attempt"] = turn["starts"].clone();
    p["started_ms"] = json!(now_ms());
    p["dispatch"] = json!({"phase":"reserved","operation":turn["request_id"],
        "decision":turn["decision_id"],"attempt":turn["starts"]});
    save(db, field(turn, "request_id")?, &p)?;
    turn["progress"] = p;
    Ok(())
}

fn advance(p: &mut Value, now: i64, kind: &str, reference: &Value) {
    p["version"] = json!(p["version"].as_u64().unwrap_or(0) + 1);
    p["last_progress_ms"] = json!(now);
    p["last_kind"] = json!(kind);
    p["reference"] = reference.clone();
    p["stage"] = json!("observing");
    for key in [
        "rebuilt",
        "failed",
        "wake",
        "retry_plan",
        "blocker",
        "failure_code",
    ] {
        p.as_object_mut().unwrap().remove(key);
    }
    p["stalls"] = json!(0);
    p["wait"] = Value::Null;
}

pub(super) fn observe(db: &Connection, key: &str, result: &Value) -> Result<Value> {
    let mut p = db
        .query_row(
            "SELECT body->'progress' FROM personal_turns WHERE request_id=?",
            [key],
            |r| r.get::<_, Option<String>>(0),
        )?
        .map(stored_json)
        .transpose()?
        .unwrap_or_default();
    if p.is_null() {
        return Ok(p);
    }
    let now = now_ms();
    p["last_activity_ms"] = json!(now);
    let n = new_facts(db, key, result)?;
    if result["state"] == "waiting_for_order" {
        advance(&mut p, now, "order", &result["call_id"]);
        p["wait"] = json!({"kind":"order","since_ms":now,"id":result["request"],"revision":result["revision"],
            "order":result["order"],"check_ms":now+orders::CHECK_MS,"expires_ms":now+orders::EXPIRY_MS});
    } else if result["state"] == "waiting" {
        let request = requests::get(db, field(result, "request")?)?;
        advance(&mut p, now, "submitted", &result["call_id"]);
        p["wait"] = json!({"kind":request["kind"],"id":request["id"],"revision":request["revision"],
            "since_ms":now,"check_ms":request["expires_ms"]});
    } else if result["state"] == "answered" || result["state"] == "done" || n > 0 {
        p["facts"] = json!(p["facts"].as_u64().unwrap_or(0) + n as u64);
        advance(&mut p, now, field(result, "state")?, &result["call_id"]);
    } else {
        let stalls = p["stalls"].as_u64().unwrap_or(0).saturating_add(1);
        p["stalls"] = json!(stalls);
        p["stage"] = json!(match stalls {
            1..=2 => "observing",
            3..=4 => "remind",
            5..=7 => "correct",
            _ => "rebuild",
        });
    }
    save(db, key, &p)?;
    Ok(p)
}

// A committed human answer or plan receipt, never a host's step name,
// advances the step. Retain the same set of seen facts across steps.
pub(super) fn completed(db: &Connection, key: &str, id: &str, queued: bool) -> Result<()> {
    let mut p = receipt(db, key)?["progress"].clone();
    if p.is_null() {
        return Ok(());
    }
    let now = now_ms();
    advance(&mut p, now, "receipt", &json!(id));
    p["step"] = json!(p["step"].as_u64().unwrap_or(0) + 1);
    if queued {
        p["wait"] = initial(now)["wait"].clone();
    }
    save(db, key, &p)
}

// Only the internal service can submit activity or a failed call. Tool
// errors have already rolled back their transaction at this point.
pub(super) fn activity(db: &Connection, req: &Value) -> Result<Value> {
    let key = field(req, "request_id")?;
    let turn = receipt(db, key)?;
    if turn["status"] != "generating"
        || turn["cancelling"] == true
        || turn["waiting"].is_string()
        || !turn["progress"].is_object()
        || !req["attempt"].is_number()
        || req["attempt"] != turn["starts"]
    {
        return conflict("personal_turn_inactive");
    }
    if req["failed"] == true {
        let mut p = observe(db, key, &Value::Null)?;
        if req["retryable"] != true {
            p["failed"] = json!(true);
            if let Some(code) = req["code"]
                .as_str()
                .filter(|s| s.len() <= 80 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            {
                p["failure_code"] = json!(code);
            }
        }
        save(db, key, &p)?;
        return Ok(p);
    }
    db.execute("UPDATE personal_turns SET body=json_set(body,'$.progress.last_activity_ms',?) WHERE request_id=?",
        params![now_ms(),key])?;
    Ok(Value::Null)
}

pub(super) fn waiting(db: &Connection, request: &Value, kind: &str) -> Result<()> {
    let key = field(request, "turn")?;
    let mut p = receipt(db, key)?["progress"].clone();
    if p.is_null() {
        return Ok(());
    }
    let now = now_ms();
    advance(&mut p, now, "accepted", &request["id"]);
    p["wait"] = json!({"kind":kind,"id":request["id"],"revision":request["revision"],
        "since_ms":now,"check_ms":request["expires_ms"]});
    save(db, key, &p)
}
