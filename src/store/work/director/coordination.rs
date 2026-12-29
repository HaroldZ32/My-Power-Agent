//! Keep organisation-wide reviews out of per-project director feeds. Every
//! result refers to a single appointment and one set of competing demands.
use super::*;
use rusqlite::Transaction;

mod actions;
pub(in crate::store::work) mod owner;
mod scan;

/// A personal Manager host has only the appointed scope. Never use the
/// operator's all-project scan or expose the internal availability stamp.
pub(in crate::store::work) fn scoped_snapshot(db: &Connection, m: &Value) -> Result<Value> {
    scan::snapshot(db, m)
}

pub(in crate::store::work) fn scoped_observation(
    db: &Connection,
    m: &Value,
    row: &Value,
) -> Result<Value> {
    actions::observation(db, Some(m), row, &Value::Null)
}

pub(in crate::store::work) fn scoped_move(
    tx: &Transaction<'_>,
    m: &Value,
    plan: &Value,
) -> Result<ControlOutcome> {
    actions::move_order(tx, m, plan, true)
}

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "manager_reviews")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE manager_reviews(
        problem TEXT PRIMARY KEY, epoch INTEGER NOT NULL, body TEXT NOT NULL, created_ms INTEGER NOT NULL);
        CREATE INDEX manager_review_epoch ON manager_reviews(epoch,created_ms);
        CREATE UNIQUE INDEX manager_question ON manager_reviews(json_extract(body,'$.contact.message_id'))
          WHERE json_extract(body,'$.contact.message_id') IS NOT NULL;")?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::MANAGER_REVIEW_WRITER],
    )?;
    tx.commit()
}

fn load(db: &Connection, problem: &str) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT body FROM manager_reviews WHERE problem=?",
            [problem],
            |row| stored_json(row.get(0)?),
        )
        .optional()?)
}

fn save(db: &Connection, problem: &str, body: &Value) -> Result<()> {
    db.execute(
        "UPDATE manager_reviews SET body=? WHERE problem=?",
        params![body.to_string(), problem],
    )?;
    Ok(())
}

/// The daemon owns outstanding review hosts. At startup a reply which
/// never reached the receipt transaction must be reconciled explicitly.
/// A subsequent demand has its own independent problem identity.
pub(in crate::store::work) fn interrupted(db: &Connection) -> Result<()> {
    db.execute("UPDATE manager_reviews SET body=json_set(body,'$.result',json(?)) WHERE body->>'$.result.status'='reviewing'",
        [json!({"status":"unavailable","reason":"service_restarted","next":"user_or_leader"}).to_string()])?;
    Ok(())
}

fn public(body: &Value) -> Value {
    let mut review = body["result"].clone();
    if review["status"] == "reviewing"
        && body["deadline_ms"]
            .as_i64()
            .is_some_and(|end| end <= now_ms())
    {
        review = json!({"status":"unavailable","reason":"timeout","next":"user_or_leader"});
    }
    if review["status"] == "pending"
        && review
            .get("expires_ms")
            .is_some_and(|t| t.as_i64().is_none_or(|end| end <= now_ms()))
    {
        review = json!({"status":"stale","changed":["expired"],"next":"user_or_leader"});
    }
    if body["contact"].is_object() {
        review["contact"] = json!({"status":body["contact"]["status"],"created_ms":body["contact"]["created_ms"],
            "reply_ms":body["contact"]["reply_ms"],"availability":body["contact"]["availability"]});
    }
    review
}

fn receipt(db: &Connection, problem: &str) -> Result<Value> {
    Ok(load(db, problem)?
        .as_ref()
        .map(public)
        .unwrap_or(Value::Null))
}

pub(in crate::store::work) fn respond(
    db: &Connection,
    key: &str,
    message: &Value,
    delivery: &Value,
) -> Result<bool> {
    let found=db.query_row("SELECT problem,body FROM manager_reviews WHERE json_extract(body,'$.contact.message_id')=?",
        [key],|row|Ok((row.get::<_,String>(0)?,stored_json(row.get(1)?)?))).optional()?;
    let Some((problem, mut body)) = found else {
        return Ok(false);
    };
    let m = appointment(db)?;
    let contact = &body["contact"];
    if body["epoch"] != m["epoch"]
        || m["policy"]["contact"] != true
        || contact["status"] != "delivered"
        || contact["thread_id"] != delivery["thread_id"]
        || contact["to"] != message["from"]["address"]["identity"]
        || contact["from"] != message["to"][0]["address"]["identity"]
        || !scan::snapshot(db, &m)?["conflicts"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["problem"] == problem))
    {
        return Ok(false);
    }
    // The question explains the only two facts that can be relayed. Other
    // replies stay private and unread in the Manager's own inbox.
    let availability = match field(message, "text")?.trim() {
        "空闲" | "available" => "available",
        "忙碌" | "busy" => "busy",
        _ => return Ok(false),
    };
    body["contact"]["status"] = json!("answered");
    body["contact"]["availability"] = json!(availability);
    body["contact"]["reply_ms"] = delivery["created_ms"].clone();
    save(db, &problem, &body)?;
    Ok(true)
}

fn contact(
    db: &Connection,
    capacity: i64,
    m: &Value,
    conflict: &Value,
    body: &mut Value,
) -> Result<ControlOutcome> {
    let me = address::person(db, field(m, "agent")?)?;
    let other = address::person(db, field(conflict, "agent")?)?;
    if conflict["identity"] != other.address.identity {
        return conflict_error();
    }
    let question = json!({"action":"send","request_id":mint_random_hex(16)?,"to":[other.address],
        "text":"总经理正在核对你的并行排期。你现在能接下一项工作吗？回复「空闲」或「忙碌」会把这项状态转达给 0 号。无需提供项目或私信内容。"});
    let result = direct::exchange(db, &me, capacity, &question)?;
    body["contact"] = result.value.clone();
    body["contact"]["from"] = json!(me.address.identity);
    body["contact"]["to"] = json!(other.address.identity);
    Ok(result)
}

fn conflict_error<T>() -> Result<T> {
    conflict("coordination_changed")
}

fn context(snapshot: &Value, row: &Value) -> Value {
    let projects: BTreeSet<_> = row["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["project"].as_str())
        .collect();
    let summaries: Vec<_> = snapshot["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["project"].as_str().is_some_and(|p| projects.contains(p)))
        .collect();
    let loads: Vec<_> = snapshot["loads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["agent"] == row["agent"])
        .collect();
    json!({"author":snapshot["author"],"epoch":snapshot["epoch"],"level":snapshot["level"],"contact":snapshot["contact"],
        "conflict":row,"projects":summaries,"loads":loads})
}

pub(super) fn handle(
    tx: &Transaction<'_>,
    m: &Value,
    r: &Value,
    generated: Option<&Value>,
    capacity: i64,
) -> Result<ControlOutcome> {
    if matches!(
        r["action"].as_str(),
        Some("coordination.owner" | "coordination.preview" | "coordination.move")
    ) {
        return owner::handle(tx, m, r, generated.unwrap_or(&Value::Null));
    }
    let snapshot = scan::snapshot(tx, m)?;
    if r["action"] == "coordination.list" {
        return Ok(ControlOutcome::plain(snapshot));
    }
    if r["action"] == "coordination.decide" {
        return actions::decide(tx, m, &snapshot, r, generated.unwrap_or(&Value::Null));
    }
    if r["action"] == "coordination.receipt" {
        let problem = field(r, "problem")?;
        let Some(body) = load(tx, problem)? else {
            return not_found("unknown_manager_proposal");
        };
        let mut receipt = public(&body);
        if receipt["status"] == "pending"
            && (snapshot["status"] != "active" || snapshot["epoch"] != body["epoch"])
        {
            receipt =
                json!({"status":"stale","next":"user_or_leader","changed":["epoch","authority"]});
        }
        return Ok(ControlOutcome::plain(receipt));
    }
    if r["action"] != "coordination.review" {
        return invalid("invalid_coordination_action");
    }
    let problem = field(r, "problem")?;
    if snapshot["epoch"] != r["epoch"] || snapshot["status"] != "active" {
        return conflict("appointment_changed");
    }
    let Some(row) = snapshot["conflicts"]
        .as_array()
        .and_then(|a| a.iter().find(|v| v["problem"] == problem))
    else {
        return conflict_error();
    };
    let Some(gen) = generated else {
        return invalid("manager_turn_required");
    };
    if gen["reserve"] == true {
        if !row["review"].is_null() {
            return Ok(ControlOutcome::plain(row["review"].clone()));
        }
        if gen["watch"] == true && m["policy"]["watch"] != true {
            return conflict_error();
        }
        let at = now_ms();
        let ticket = mint_random_hex(16)?;
        let input = context(&snapshot, row);
        let mut body = json!({"epoch":m["epoch"],"ticket":ticket,"source":input,
            "result":{"status":"reviewing","next":"user_or_leader"}});
        actions::reserve(tx, m, row, gen, &mut body)?;
        tx.execute(
            "INSERT INTO manager_reviews(problem,epoch,body,created_ms) VALUES(?,?,?,?)",
            params![problem, m["epoch"].as_i64(), body.to_string(), at],
        )?;
        return Ok(ControlOutcome::plain(
            json!({"ticket":ticket,"input":input}),
        ));
    }
    let Some(mut body) = load(tx, problem)? else {
        return conflict_error();
    };
    if body["ticket"] != gen["ticket"] || body["result"]["status"] != "reviewing" {
        return conflict_error();
    }
    let reply = &gen["reply"];
    let choice = reply["choice"].as_str();
    let mut outcome = ControlOutcome::plain(Value::Null);
    let mut current = row.clone();
    current["review"] = Value::Null;
    let result = if body["deadline_ms"]
        .as_i64()
        .is_some_and(|end| end <= now_ms())
        || gen["error"].is_string()
    {
        json!({"status":"unavailable","reason":gen["error"].as_str().unwrap_or("timeout"),"next":"user_or_leader"})
    } else if body["source"] != context(&snapshot, &current) {
        json!({"status":"stale","next":"user_or_leader"})
    } else if !matches!(choice, Some("wait" | "staff" | "move"))
        || (choice == Some("move") && !row["options"]["move"]["candidate"].is_object())
    {
        json!({"status":"unavailable","reason":"invalid_choice","next":"user_or_leader"})
    } else {
        if reply["ask"] == true && m["policy"]["contact"] == true && m["policy"]["level"] != 0 {
            match contact(tx, capacity, m, row, &mut body) {
                Ok(sent) => outcome = sent,
                Err(Error::Conflict(code)) if code == "direct_mailbox_full" => {
                    body["contact"] = json!({"status":"mailbox_full"})
                }
                Err(e) => return Err(e),
            }
        }
        if choice == Some("move") && m["policy"]["level"] != 0 {
            actions::recommend(tx, m, row, gen, &mut body, &mut outcome)?
        } else {
            json!({"status":if m["policy"]["level"]==0 {"observation"}else{"suggestion"},
                "choice":choice,"next":"user_or_leader","reviewed_ms":now_ms()})
        }
    };
    body["result"] = result;
    save(tx, problem, &body)?;
    outcome.value = public(&body);
    Ok(outcome)
}
