//! Local reservation before a host call. Only the control
//! plane can set phase or supply an answer. Replays return the last receipt.
use super::*;

pub(super) enum Next {
    Return(Value),
    Extract(Turn),
}

fn anchor(d: &Value) -> String {
    sha256_hex(&json!([d["draft_id"], d["revision"]]).to_string())
}

pub(super) fn process(
    tx: &Transaction<'_>,
    service: &Service,
    uid: &str,
    d: &Value,
    request: &Value,
    cached: Option<(String, String)>,
    project: &ProjectRecord,
) -> Result<Next> {
    let input = &request["input"];
    let key = field(input, "request_id")?;
    let digest = sha256_hex(&input.to_string());
    let previous = if let Some((saved, body)) = cached {
        if input["step"] != "interrupt" {
            check_request_match(&saved, &digest)?;
        }
        Some(decode::<Value>(body)?)
    } else {
        None
    };
    let complete = |reply: Value| -> Result<Next> {
        tx.execute(
            "UPDATE secretary_draft_receipts SET body=? WHERE uid=? AND owner='0' AND request_id=?",
            params![reply.to_string(), uid, key],
        )?;
        Ok(Next::Return(reply))
    };
    if input["step"] == "interrupt" {
        let pending = previous.ok_or_else(|| Error::NotFound("draft_receipt_not_found".into()))?;
        if pending["kind"] == "interpret" && pending["status"] == "interrupted" {
            return Ok(Next::Return(pending));
        }
        if pending["kind"] != "interpret" || pending["status"] != "unknown" {
            return conflict("interpretation_not_pending");
        }
        return complete(
            json!({"kind":"interpret","instance":uid,"request_id":key,"status":"interrupted"}),
        );
    }
    let phase = request["phase"].as_str().unwrap_or("reserve");
    if let Some(receipt) = &previous {
        if phase == "reserve" || receipt["status"] != "unknown" || receipt["kind"] != "interpret" {
            return Ok(Next::Return(receipt.clone()));
        }
    } else if phase != "reserve" {
        return conflict("missing_interpretation_reservation");
    }

    let raw = field(input, "text")?;
    let continuing = active(d);
    // Check at reserve, at the pre-dispatch gate, and again at finish.
    // A stale menu selection must not fall through to a name lookup.
    let mut selected = None;
    if let Some(mention) = input.get("mention") {
        if let Some(id) = mention["agent_id"].as_str() {
            let board = Board::load(tx, project)?;
            let profile: Option<(String, i64)> = tx
                .query_row(
                    "SELECT identity,revision FROM person_profiles WHERE agent=?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((identity, revision)) = profile {
                if board.member_ref(uid, id, &identity, revision).as_ref() == Some(mention) {
                    selected = Some(id);
                }
            }
        }
    }
    let valid = project.status == "active"
        && project.members.is_empty()
        && (input.get("mention").is_none()
            || selected.is_some() && (!continuing || d["intent"]["change"] == true))
        && service.policy.secretary.is_some()
        && input["expected_policy_version"] == service.version
        && input["permit"] == "utterance_only"
        && if continuing {
            input["draft_id"] == d["draft_id"] && input["revision"] == d["revision"]
        } else {
            input.get("draft_id").is_none() && input.get("revision").is_none()
        }
        && previous.as_ref().is_none_or(|r| r["anchor"] == anchor(d));
    if !valid || raw.trim().is_empty() || raw.len() > 1024 {
        if phase == "finish" {
            return complete(json!({"kind":"interpret","instance":uid,"request_id":key,
                "status":"discarded","reason":"stale_interpretation"}));
        }
        return conflict("stale_or_invalid_interpretation");
    }
    if phase == "reserve" {
        let reply = json!({"kind":"interpret","instance":uid,"request_id":key,
            "status":"unknown","anchor":anchor(d)});
        tx.execute(
            "INSERT INTO secretary_draft_receipts VALUES(?,'0',?,?,?,?)",
            params![uid, key, digest, reply.to_string(), now_ms()],
        )?;
        return Ok(Next::Return(json!({"dispatch":true})));
    }
    if phase == "check" {
        return Ok(Next::Return(json!({"allowed":true})));
    }
    if phase != "finish" {
        return invalid("invalid_interpretation_phase");
    }
    let Some(reply) = request["answer"].as_str() else {
        // A transport failure leaves dispatch uncertain.
        return Ok(Next::Return(previous.unwrap_or_default()));
    };
    let Some(turn) = proposal::interpret::extract(reply, continuing, selected) else {
        return complete(json!({"kind":"interpret","instance":uid,"request_id":key,
            "status":"answer","reason":"not_understood"}));
    };
    // record_reply replaces this reservation only at the final commit.
    // Only the final model response can complete this receipt.
    Ok(Next::Extract(turn))
}
