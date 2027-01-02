//! Local home replies to one root or referred member question. A sibling advancing the board
//! need not invalidate the user's selection. Every actual write still uses
//! the ordinary answer transaction at the verified current board version.
use super::*;

const STALE: &str = "stale_child_question";

#[cfg(test)]
thread_local! {
    static TEST_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

// Exercise the complete synchronous mailbox protocol without changing the
// daemon's environment or the opt-in seen by concurrent tests.
#[cfg(test)]
pub(in crate::store::work) fn test_receipts(enabled: bool) -> impl Drop {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_ENABLED.set(self.0);
        }
    }
    Reset(TEST_ENABLED.replace(Some(enabled)))
}

#[cfg(test)]
pub(in crate::store::work) fn with_receipts(test: impl FnOnce()) {
    let _reset = test_receipts(true);
    test();
}

pub(in crate::store::work) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = TEST_ENABLED.get() {
        return enabled;
    }
    std::env::var("MPA_QUESTION_RECEIPTS").as_deref() == Ok("on")
}

// This opt-in is configured at daemon startup. A restart (including
// disable then re-enable) must retire outstanding panels. The durable
// replay key deliberately does not depend on this process.
fn activation() -> Result<&'static str> {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(id) = ID.get() {
        return Ok(id);
    }
    let id = mint_random_hex(16)?;
    Ok(ID.get_or_init(|| id))
}

fn answer_key(e: &Event) -> String {
    format!(
        "order-question-{}",
        sha256_hex(&json!([e.uid, e.fact.root, e.fact.object, e.fact.version, e.key]).to_string())
    )
}

// A superseded event can mean a replacement, a cancellation or an
// answer. Only the committed work log proves the last one. Never replay
// a retired question, the labels or free text into the home feed.
pub(super) fn recorded(db: &Connection, e: &Event, project: &str) -> Result<Option<Value>> {
    let Some((target, question)) = e.fact.question_subject() else {
        return Ok(None);
    };
    let Some(key) = e.key.as_deref() else {
        return Ok(None);
    };
    let Some((request, response)) = db
        .query_row(
            "SELECT request,response FROM work_log WHERE project=? AND actor='0' AND request_id=?",
            params![project, answer_key(e)],
            |row| Ok((stored_json(row.get(0)?)?, stored_json(row.get(1)?)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let review = &request["answer_review"];
    if request["action"] != "answer"
        || request["order_report"] != key
        || request["expected_instance"] != e.uid
        || request["id"] != target
        || request["question_id"] != question
        || request["question_revision"] != e.fact.version
        || review["instance"] != e.uid
        || review["order_id"] != target
        || review["question_id"] != question
        || review["revision"] != e.fact.version
        || !review["review_id"].is_string()
        || !review["asked_by"].is_string()
        || response["id"] != target
        || !response["version"].is_u64()
    {
        return Ok(None);
    }
    let indices: Vec<u64> = request["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect();
    Ok(Some(
        json!({"status":"answered","question_id":question,"revision":e.fact.version,
        "choices":indices,"has_text":request["note"].is_string()||request["text"].is_string(),
        "version":response["version"]}),
    ))
}

pub(super) fn review(
    db: &Connection,
    e: &Event,
    p: &ProjectRecord,
    board: &Board,
) -> Result<Option<Value>> {
    let order = if e.fact.kind == members::KIND {
        let Some(child) = members::target(board, &e.fact) else {
            return Ok(None);
        };
        // Board::load verifies both stored owners. Also fence a caller
        // holding a previously loaded board across a profile replacement.
        let root = &board.orders[board.index(&e.fact.root)?];
        if !db
            .prepare_cached("SELECT 1 FROM person_profiles WHERE agent=? AND identity=?")?
            .exists(params![root.owner, board.owner_identity(root)])?
        {
            return Ok(None);
        }
        child
    } else {
        let root = &board.orders[board.index(&e.fact.root)?];
        if root.parent.is_some()
            || !board.leader(&root.owner)
            || reference(root).as_ref() != Some(&e.fact)
        {
            return Ok(None);
        }
        root
    };
    let Some(question) = order.reportable_question() else {
        return Ok(None);
    };
    let Some(term) = board.appointments.get(&order.owner) else {
        return Ok(None);
    };
    if !board.enabled
        || !order.owner_verified
        || !board.seats.contains_key(&order.owner)
        || question["asked_by"] != order.owner
    {
        return Ok(None);
    }
    let Some(identity) = db
        .query_row(
            "SELECT identity FROM person_profiles WHERE agent=?",
            [&order.owner],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    if e.fact.kind == members::KIND && board.owner_identity(order) != Some(identity.as_str()) {
        return Ok(None);
    }
    // Pin the exact order and option mapping, including the author's
    // immutable identity and appointment. The proof carries no authority.
    let proof = sha256_hex(
        &json!([
            "order-question-v1",
            activation()?,
            e.uid,
            e.seq,
            e.key,
            p.name,
            p.status,
            order,
            question,
            term,
            identity,
            board.seats[&order.owner],
            board.automatic,
            board.dispatch.intent(order),
            board.dispatch.reason(order),
            board.dispatch.paused()
        ])
        .to_string(),
    );
    Ok(Some(
        json!({"review_id":proof,"instance":e.uid,"order_id":order.id,"order_version":order.version,
        "question_id":question["question_id"],"revision":e.fact.version,"asked_by":order.owner}),
    ))
}

pub(in crate::store::work) fn answer(
    tx: &Transaction<'_>,
    req: &Value,
    enabled: bool,
) -> Result<ControlOutcome> {
    models::check_fields(
        req,
        &["action", "order_report", "review", "choices", "text"],
    )
    .map_err(|_| Error::Request("invalid_order_answer".into()))?;
    if req["action"] != "personal.answer_order" {
        return invalid("invalid_order_answer");
    }
    let key = field(req, "order_report")?;
    let turn = receipt(tx, key)?;
    turn_peer(tx, &turn)?;
    let Some(e) = Event::load(tx, &turn)? else {
        return conflict("report_unavailable");
    };
    let Some((target, question)) = e.fact.question_subject() else {
        return conflict(STALE);
    };
    if turn["source"] != "order_result" {
        return conflict(STALE);
    }
    // A prior decision is never evidence of a current read grant.
    let Some(report) = e.resolve(tx)? else {
        return conflict("report_unavailable");
    };
    let project = field(&report.view, "project")?;
    let request_id = answer_key(&e);
    let mut answer = json!({"action":"answer","order_report":key,"request_id":request_id,
        "id":target,"question_id":question,"question_revision":e.fact.version,
        "expected_instance":e.uid,"answer_review":req["review"]});
    let Some(choices) = req["choices"].as_array() else {
        return invalid("invalid_choice");
    };
    if choices.is_empty() {
        answer["note"] = json!(field(req, "text")?);
    } else {
        answer["choices"] = json!(choices);
        if let Some(text) = req.get("text") {
            answer["text"] = text.clone();
        }
    }
    // The existing work log already holds the exact numbered selections
    // and free-text answer. Reconstruct the original request for strict
    // replay, even if unrelated work has advanced the board since then.
    let prior = tx
        .query_row(
            "SELECT request FROM work_log WHERE project=? AND actor='0' AND request_id=?",
            params![project, request_id],
            |row| stored_json(row.get(0)?),
        )
        .optional()?;
    let mut out = if let Some(original) = prior {
        if report.view["status"] == "current" {
            return conflict("request_id_conflict");
        }
        answer["version"] = original["version"].clone();
        let saved = replay(tx, project, "0", &request_id, &answer)?
            .ok_or_else(|| Error::Conflict(STALE.into()))?;
        ControlOutcome::plain(saved)
    } else {
        if !enabled {
            return conflict("question_receipts_disabled");
        }
        if report.view["status"] != "current" {
            return conflict(STALE);
        }
        let Some(p) = Store::query_project(tx, project)? else {
            return conflict(STALE);
        };
        let board = Board::load(tx, &p)?;
        if review(tx, &e, &p, &board)?.as_ref() != Some(&req["review"]) {
            return conflict(STALE);
        }
        answer["version"] = json!(board.version);
        Store::work_tx(tx, project, "0", &answer, None)?
    };
    out.value["question"] = req["review"].clone();
    out.value["choices"] = json!(choices);
    out.value["status"] = json!("answered");
    Ok(out)
}
