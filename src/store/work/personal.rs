//! Human-to-agent conversations have a distinct audience. No row from the
//! secretary timeline, a shared project, or a legacy DM is model context.
use super::*;
use rusqlite::Transaction;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "personal_turns")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE personal_turns(
            seq INTEGER PRIMARY KEY AUTOINCREMENT, identity TEXT NOT NULL,
            request_id TEXT NOT NULL UNIQUE, digest TEXT NOT NULL,
            status TEXT NOT NULL, body TEXT NOT NULL,
            created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, seen_ms INTEGER);
         CREATE INDEX personal_history ON personal_turns(identity,seq);
         CREATE UNIQUE INDEX personal_active ON personal_turns(identity)
            WHERE status='generating';
         CREATE INDEX personal_queue ON personal_turns(identity,seq)
            WHERE status IN ('queued','generating');",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::PERSONAL_WRITER],
    )?;
    tx.commit()
}

pub(super) fn recover(db: &Connection) -> Result<()> {
    // An interrupted provider call may already have been billed. Recovery
    // publishes a receipt and never re-submits the prompt.
    db.execute(
        "UPDATE personal_turns SET status='interrupted', updated_ms=?,
            body=json_set(body,'$.reason','service_restarted')
         WHERE status IN ('queued','generating')",
        [now_ms()],
    )?;
    Ok(())
}

fn peer(db: &Connection, req: &Value) -> Result<address::Contact> {
    let contact = address::person(db, &secretary_id(db)?)?;
    if let Some(to) = req.get("to").filter(|v| !v.is_null()) {
        let target = serde_json::from_value(to.clone())
            .map_err(|_| Error::Request("invalid_address".into()))?;
        if address::check(db, "0", &target)?.address.identity != contact.address.identity {
            return conflict("contact_changed");
        }
    }
    Ok(contact)
}

fn model(db: &Connection) -> Result<Value> {
    let (version, seat) = roles::service_seat(db, "secretary")?;
    Ok(
        json!({"harness":seat.harness,"model":seat.model,"effort":seat.effort,
        "source":seat.source_ref.as_ref().map(|s| &s.source_id),
        "fingerprint":sha256_hex(&json!([version,seat]).to_string()), "version":version}),
    )
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut body = stored_json(r.get(3)?)?;
    body["seq"] = json!(r.get::<_, i64>(0)?);
    body["request_id"] = json!(r.get::<_, String>(1)?);
    body["status"] = json!(r.get::<_, String>(2)?);
    body["created_ms"] = json!(r.get::<_, i64>(4)?);
    body["updated_ms"] = json!(r.get::<_, i64>(5)?);
    body["seen_ms"] = json!(r.get::<_, Option<i64>>(6)?);
    Ok(body)
}

const SELECT: &str =
    "SELECT seq,request_id,status,body,created_ms,updated_ms,seen_ms,digest FROM personal_turns";

fn receipt(db: &Connection, key: &str) -> Result<Value> {
    db.query_row(&format!("{SELECT} WHERE request_id=?"), [key], row)
        .optional()?
        .ok_or_else(|| Error::NotFound("unknown_personal_turn".into()))
}

fn list(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "to", "before"])?;
    let contact = peer(db, req)?;
    let before = match req.get("before") {
        Some(v) => integer(Some(v), 1, i64::MAX, "invalid_cursor")?,
        None => i64::MAX,
    };
    let mut stmt = db.prepare(&format!(
        "{SELECT} WHERE identity=? AND seq<? ORDER BY seq DESC LIMIT 26"
    ))?;
    let mut turns = stmt
        .query_map(params![&contact.address.identity, before], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = if turns.len() > 25 {
        turns.pop();
        turns.last().map(|t| t["seq"].clone())
    } else {
        None
    };
    turns.reverse();
    let mut view = json!({"peer":contact, "items":turns, "next":next});
    match model(db) {
        Ok(m) => view["model"] = m,
        Err(e) => view["unavailable"] = json!(e.code()),
    }
    Ok(view)
}

// A source path stays on the local side of the provider boundary. A model
// can refer to the attachment, never supply a path in its place.
fn prompt_text(raw: &str) -> Result<String> {
    let lower = raw.to_ascii_lowercase();
    if [
        "-----begin private key",
        "-----begin openssh private key",
        "authorization: bearer ",
        "api_key=",
        "api-key:",
        "password=",
        "agent_channel_token=",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || lower
            .split_whitespace()
            .any(|v| v.len() > 18 && v.starts_with("sk-"))
    {
        return invalid("remove_private_credentials");
    }
    let mut prompt = String::new();
    let mut start = 0;
    for (i, c) in raw.char_indices() {
        if i < start || c != '/' {
            continue;
        }
        let prior = raw[..i].chars().next_back();
        let prefix = &raw[..i];
        let head = prefix.split_whitespace().next_back().unwrap_or_default();
        if (head.contains("://") && !head.contains("file://"))
            || prefix.ends_with(':') && raw[i..].starts_with("//") && !prefix.ends_with("file:")
            || prefix.ends_with(":/")
            || prior.is_some_and(|p| p.is_ascii_alphanumeric() || matches!(p, '-' | '_'))
        {
            continue;
        }
        let mut path_start = i;
        if prefix.ends_with("..") {
            path_start -= 2;
        } else if matches!(prior, Some('~' | '.')) {
            path_start -= 1;
        }
        let close = match raw[..path_start].chars().next_back() {
            Some('“') => Some('”'),
            Some(c @ ('"' | '\'' | '\x60')) => Some(c),
            _ => None,
        };
        let end = raw[i..]
            .find(|ch: char| {
                ch == '\n'
                    || close.map_or_else(
                        || ch.is_whitespace() || "，。；！？、）)]}\"”'\x60,;".contains(ch),
                        |quote| ch == quote,
                    )
            })
            .map_or(raw.len(), |n| i + n);
        if end == i + 1 && path_start == i {
            continue; // A standalone slash can separate alternatives or mark division.
        }
        prompt.push_str(&raw[start..path_start]);
        prompt.push_str("[local source]");
        start = end;
    }
    prompt.push_str(&raw[start..]);
    Ok(prompt)
}

fn begin(db: &Connection, req: &Value) -> Result<Value> {
    models::check_fields(req, &["action", "to", "request_id", "text", "fingerprint"])?;
    let key = field(req, "request_id")?;
    validate_request_id(key)?;
    let digest = sha256_hex(&req.to_string());
    if let Some((saved, mut reply)) = db
        .query_row(&format!("{SELECT} WHERE request_id=?"), [key], |r| {
            Ok((r.get::<_, String>(7)?, row(r)?))
        })
        .optional()?
    {
        check_request_match(&saved, &digest)?;
        reply["replay"] = json!(true);
        return Ok(reply);
    }
    let contact = peer(db, req)?;
    let text = field(req, "text")?;
    let prompt = prompt_text(text)?;
    let selected = model(db)?;
    if field(req, "fingerprint")? != selected["fingerprint"] {
        return conflict("personal_model_changed");
    }
    let pending:i64=db.query_row("SELECT count(*) FROM personal_turns WHERE identity=? AND status IN ('queued','generating')", [&contact.address.identity], |r|r.get(0))?;
    if pending >= 4 {
        return conflict("personal_queue_full");
    }
    let body = json!({"to":contact.address, "name":contact.name,"model":selected,"text":text,"prompt":prompt});
    let time = now_ms();
    if db.execute(
        "INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms)
         VALUES(?,?,?,'queued',?,?,?) ON CONFLICT DO NOTHING",
        params![
            contact.address.identity,
            key,
            digest,
            body.to_string(),
            time,
            time
        ],
    )? != 1
    {
        return conflict("personal_turn_in_progress");
    }
    receipt(db, key)
}

fn current(db: &Connection, turn: &Value) -> Result<()> {
    peer(db, turn)?;
    if model(db)? != turn["model"] {
        return conflict("personal_model_changed");
    }
    Ok(())
}

fn ready(db: &Connection, key: &str) -> Result<bool> {
    let turn = receipt(db, key)?;
    if turn["status"] != "queued" {
        return conflict("personal_turn_inactive");
    }
    db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM personal_turns
        WHERE identity=? AND seq<? AND status IN ('queued','generating'))",
        params![turn["to"]["identity"].as_str(), turn["seq"].as_i64()],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

fn launch(db: &Connection, key: &str) -> Result<Value> {
    if !ready(db, key)? {
        return conflict("personal_turn_waiting");
    }
    let mut turn = receipt(db, key)?;
    current(db, &turn)?;
    if db.execute("UPDATE personal_turns SET status='generating',updated_ms=? WHERE request_id=? AND status='queued'",
        params![now_ms(),key])?!=1{
        return conflict("personal_turn_inactive");
    }
    // Keep a bounded sequence of successful exchanges from this immutable
    // thread. Explicit local notes and unsubmitted drafts cannot enter it.
    let mut stmt = db.prepare("SELECT body FROM personal_turns WHERE identity=? AND seq<? AND status='done' ORDER BY seq DESC LIMIT 12")?;
    let mut rows = stmt.query(params![
        turn["to"]["identity"].as_str(),
        turn["seq"].as_i64()
    ])?;
    let mut history = Vec::new();
    let mut bytes = 0;
    while let Some(r) = rows.next()? {
        let body = stored_json(r.get(0)?)?;
        if body["model"]["fingerprint"] != turn["model"]["fingerprint"] {
            break;
        }
        let pair = json!({"user":body["prompt"],"reply":body["answer"]});
        bytes += pair.to_string().len();
        if bytes > 24576 {
            break;
        }
        history.push(pair);
    }
    history.reverse();
    turn["history"] = json!(history);
    Ok(turn)
}

fn finish(db: &Connection, req: &Value) -> Result<Value> {
    let key = field(req, "request_id")?;
    let turn = receipt(db, key)?;
    if !matches!(turn["status"].as_str(), Some("queued" | "generating")) {
        return Ok(turn);
    }
    let mut reason = req["reason"].clone();
    if req["action"] == "personal.interrupt" {
        reason = json!("service_interrupted");
    } else if reason.is_null() {
        if let Err(e) = current(db, &turn) {
            reason = json!(e.code());
        } else if req["answer"].as_str().is_none_or(|s| s.trim().is_empty()) {
            reason = json!("empty_service_reply");
        }
    }
    let status = if reason.is_null() {
        "done"
    } else {
        "interrupted"
    };
    let answer = if status == "done" {
        req["answer"].as_str()
    } else {
        None
    };
    db.execute("UPDATE personal_turns SET status=?,body=json_set(body,'$.answer',?,'$.reason',?),updated_ms=? WHERE request_id=?",
        params![status,answer,reason.as_str(),now_ms(),key])?;
    receipt(db, key)
}

pub(super) fn handle(tx: &Transaction<'_>, req: &Value) -> Result<Value> {
    match field(req, "action")? {
        "personal.list" => list(tx, req),
        "personal.send" => begin(tx, req),
        "personal.ready" => ready(tx, field(req, "request_id")?).map(Value::Bool),
        "personal.launch" => launch(tx, field(req, "request_id")?),
        "personal.live" => {
            let turn = receipt(tx, field(req, "request_id")?)?;
            current(tx, &turn)?;
            if turn["status"] != "generating" {
                return conflict("personal_turn_inactive");
            }
            Ok(json!({}))
        }
        "personal.interrupt" => {
            models::check_fields(req, &["action", "request_id"])?;
            finish(tx, req)
        }
        "personal.finish" => finish(tx, req),
        "personal.receipt" => {
            models::check_fields(req, &["action", "request_id"])?;
            receipt(tx, field(req, "request_id")?)
        }
        _ => invalid("invalid_personal_request"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut db = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
        let empty = list(&db.db, &json!({})).unwrap();
        assert!(empty["model"].is_null());
        db.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/bench"},"version":0})).unwrap();
        db
    }

    fn message(db: &Connection, id: &str) -> Value {
        let page = list(db, &json!({})).unwrap();
        json!({"action":"personal.send","text":"first","request_id":id,
            "to":page["peer"]["address"],"fingerprint":page["model"]["fingerprint"]})
    }

    #[test]
    fn local_paths_and_credentials_are_not_model_inputs() {
        assert_eq!(
            prompt_text("接入 ~/secret/app，再加一个开发").unwrap(),
            "接入 [local source]，再加一个开发"
        );
        assert_eq!(
            prompt_text("Please review “/private/a b”").unwrap(),
            "Please review “[local source]”"
        );
        assert_eq!(
            prompt_text("模型 fixture/bench").unwrap(),
            "模型 fixture/bench"
        );
        for raw in [
            "Explain https://example.com and compare it to the other option",
            "Read https://example.org/path?to=/docs then summarize",
            "Which of these / those should I choose?",
            "A / B or C/D",
        ] {
            assert_eq!(prompt_text(raw).unwrap(), raw);
        }
        assert_eq!(
            prompt_text("Review /tmp/app and explain what to do next").unwrap(),
            "Review [local source] and explain what to do next"
        );
        assert_eq!(
            prompt_text("Compare '/a path' with ../second, then summarize").unwrap(),
            "Compare '[local source]' with [local source], then summarize"
        );
        assert!(prompt_text("Authorization: Bearer fixture-only").is_err());
    }

    #[test]
    fn scoped_history_and_one_reservation_survive_refresh_and_restart() {
        let mut store = store();
        store
            .secretary(&json!({"action":"chat","request_id":"old","text":"NEVER-FORWARD"}))
            .unwrap();
        store
            .secretary(&json!({"action":"track","request_id":"note","text":"NEVER-FORWARD"}))
            .unwrap();
        let db = &store.db;
        let r = message(db, "one");
        let first = begin(db, &r).unwrap();
        assert_eq!(first["status"], "queued");
        assert_eq!(begin(db, &r).unwrap()["replay"], true);
        let mut copy = r.clone();
        copy["text"] = json!("different");
        assert_eq!(begin(db, &copy).unwrap_err().code(), "request_id_conflict");
        begin(db, &message(db, "other")).unwrap();
        assert!(!ready(db, "other").unwrap());
        assert!(launch(db, "other").is_err());
        finish(
            db,
            &json!({"action":"personal.interrupt","request_id":"other"}),
        )
        .unwrap();
        assert_eq!(launch(db, "one").unwrap()["history"], json!([]));
        assert!(launch(db, "one").is_err());
        finish(db, &json!({"request_id":"one","answer":"private answer"})).unwrap();
        assert_eq!(begin(db, &r).unwrap()["answer"], "private answer");
        let next = message(db, "two");
        begin(db, &next).unwrap();
        assert_eq!(
            launch(db, "two").unwrap()["history"],
            json!([{"user":"first","reply":"private answer"}])
        );
        recover(db).unwrap();
        let receipt = begin(db, &next).unwrap();
        assert_eq!(receipt["reason"], "service_restarted");
        assert!(launch(db, "two").is_err());
        assert_eq!(
            finish(db, &json!({"request_id":"two","answer":"late"})).unwrap()["status"],
            "interrupted"
        );
        let visible = list(db, &json!({})).unwrap();
        assert_eq!(visible["items"].as_array().unwrap().len(), 3);
        assert!(!visible.to_string().contains("NEVER-FORWARD"));
        let messages = store
            .secretary(&json!({"action":"messages"}))
            .unwrap()
            .value;
        assert!(messages.to_string().contains("NEVER-FORWARD"));
        assert!(!messages.to_string().contains("private answer"));
    }

    #[test]
    fn changed_policy_supersedes_model_output_and_disallows_new_scope() {
        let mut store = store();
        let mut r = message(&store.db, "one");
        let mut invalid = r.clone();
        invalid["project"] = json!("someone-else");
        assert!(begin(&store.db, &invalid).is_err());
        invalid = r.clone();
        invalid["to"]["identity"] = json!("other-person");
        assert!(begin(&store.db, &invalid).is_err());
        begin(&store.db, &r).unwrap();
        launch(&store.db, "one").unwrap();
        store.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"new"},"version":1})).unwrap();
        let done = finish(&store.db, &json!({"request_id":"one","answer":"late"})).unwrap();
        assert_eq!(done["reason"], "personal_model_changed");
        assert!(done["answer"].is_null());
        r["request_id"] = json!("two");
        assert!(begin(&store.db, &r).is_err());
        begin(&store.db, &message(&store.db, "three")).unwrap();
        assert!(launch(&store.db, "three").unwrap()["history"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}
