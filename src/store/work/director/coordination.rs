//! Keep organisation-wide reviews out of per-project director feeds. Every
//! result refers to a single appointment and one set of competing demands.
use super::*;
use rusqlite::Transaction;

mod actions;
pub(in crate::store::work) mod once;
pub(in crate::store::work) mod owner;
pub(in crate::store) mod priority;
mod scan;

/// A personal Manager host has only the appointed scope. Never use the
/// operator's all-project scan or expose the internal availability stamp.
pub(in crate::store::work) fn scoped_snapshot(db: &Connection, m: &Value) -> Result<Value> {
    scan::snapshot(db, m, None)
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
    actions::move_order(tx, m, plan, true, None)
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
    match load(db, problem)? {
        Some(body) => once::receipt(db, problem, public(&body)),
        None => Ok(Value::Null),
    }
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
    move_once: bool,
    cross_priority: bool,
) -> Result<ControlOutcome> {
    if field(r, "action")?.starts_with("coordination.priority.") {
        if !cross_priority || generated.is_some() {
            return invalid("claim_priority_unavailable");
        }
        return priority::handle(tx, m, r);
    }
    if matches!(
        r["action"].as_str(),
        Some("coordination.owner" | "coordination.preview" | "coordination.move")
    ) {
        let mut out = owner::handle(tx, m, r, generated.unwrap_or(&Value::Null))?;
        if cross_priority && r["action"] == "coordination.owner" {
            out.value["cross_priority"] = json!(true);
        }
        return Ok(out);
    }
    // The scan filters runnable alternatives before the offer is built.
    // Use this turn's discovery for both steps, including on submission.
    let hosts = generated
        .filter(|_| {
            (move_once || cross_priority)
                && m["policy"]["level"] == 2
                && r["action"] == "coordination.review"
        })
        .and_then(actions::installed);
    let snapshot = scan::snapshot(tx, m, hosts.as_deref())?;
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
        let mut receipt = once::receipt(tx, problem, public(&body))?;
        if (receipt["status"] == "pending"
            || (receipt["status"] == "suggestion"
                && matches!(receipt["choice"].as_str(), Some("move_once" | "cross_once"))))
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
    let offer = |row: &Value, checks: &Value| {
        once::offer(
            tx,
            &snapshot,
            row,
            hosts
                .as_deref()
                .filter(|_| move_once && checks["available"] == true),
        )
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
        let mut body = json!({"epoch":m["epoch"],"ticket":ticket,
            "result":{"status":"reviewing","next":"user_or_leader"}});
        let consider_cross = cross_priority
            && hosts.is_some()
            && row["requests"].as_array().is_some_and(|r| r.len() == 2);
        actions::reserve(tx, m, row, gen, &mut body, consider_cross)?;
        let mut input = offer(row, &body["checks"])?;
        body["source"] = input.clone();
        if let Some(installed) = hosts
            .as_deref()
            .filter(|_| cross_priority && body["checks"]["available"] == true)
        {
            if let Some(option) = priority::reserve(tx, m, row, &ticket, installed)? {
                body["cross_once"] = option.clone();
                input["conflict"]["options"]["cross_once"] = option;
            }
        }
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
    } else if body["source"] != offer(&current, &body["checks"])? {
        json!({"status":"stale","next":"user_or_leader"})
    } else if !matches!(
        choice,
        Some("wait" | "staff" | "move" | "move_once" | "cross_once")
    ) || (choice == Some("cross_once")
        && (!cross_priority
            || body["cross_once"]["protocol"] != 1
            || reply["ask"] == true
            || m["policy"]["level"] != 2))
        || (choice == Some("move") && !row["options"]["move"]["candidate"].is_object())
        || (choice == Some("move_once")
            && (body["source"]["conflict"]["options"]["move_once"]["protocol"] != 1
                || reply["ask"] == true
                || m["policy"]["level"] != 2))
    {
        json!({"status":"unavailable","reason":"invalid_choice","next":"user_or_leader"})
    } else {
        // Older providers could request a private check. They have not
        // confirmed the facts, so keep any suggested move for human review.
        // No private message, automatic response or inferred consent.
        if reply["ask"] == true && m["policy"]["level"] != 0 {
            body["contact"] = json!({"status":"unknown"});
        }
        if matches!(choice, Some("move" | "move_once" | "cross_once")) && m["policy"]["level"] != 0
        {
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
