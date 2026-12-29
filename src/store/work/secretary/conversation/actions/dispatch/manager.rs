//! The manager can request a decision about the sealed effect, never replace
//! its recipient, choose an execution grant, or mint a fresh operation.
use super::*;

pub(in crate::store::work) fn check_manager(db: &Connection, operation: &str) -> Result<()> {
    let v = verify(db, operation)?;
    if !v.limits["manager"].is_string() {
        return conflict("unconfirmed_manager_dispatch");
    }
    if let Some(reason) = blocker(db, &v.limits, &v.spec, &v.board, v.device.as_ref())? {
        return conflict(reason);
    }
    Ok(())
}

fn issue_review(receipt: &mut Value) -> Result<()> {
    receipt["review_id"] = json!(mint_random_hex(16)?);
    receipt["revision"] = json!(2);
    receipt["expires_ms"] = json!(now_ms() + 600_000);
    receipt["requires_confirm"] = json!(true);
    Ok(())
}

pub(in crate::store::work) fn manager_update(
    db: &Connection,
    operation: &str,
    change: &Value,
) -> Result<Value> {
    let mut receipt = db.query_row(
        "SELECT body->'receipt' FROM secretary_requests WHERE op=?",
        [operation],
        |r| stored_json(r.get(0)?),
    )?;
    let previous = receipt.clone();
    let update = if change["goal"].is_string() {
        db.query_row("SELECT receipt FROM dispatch_attempts WHERE operation=? AND action='root' AND state='completed'",
            [operation], |r|stored_json(r.get(0)?))?
    } else {
        let mut update = change.clone();
        update["status"] = change["state"].clone();
        if change["state"] == "blocked" {
            update["status"] = json!("waiting");
            update["blocked"] = change["reason"].clone();
        } else if change["state"] == "needs_review" {
            issue_review(&mut update)?;
        }
        update
    };
    merge(&mut receipt, &update);
    if receipt != previous {
        save(db, operation, &receipt)?;
    }
    Ok(json!({"update":receipt,"changed":receipt!=previous}))
}

// A request for review from the manager is a second decision revision on
// the same operation. An ordinary replay of the submit still just reads it.
pub(in crate::store::work::secretary::conversation::actions) fn decide(
    tx: &Transaction<'_>,
    input: &Value,
    body: &Value,
    req: &Value,
    device: Option<&Device>,
) -> Result<ControlOutcome> {
    let mut receipt = body["receipt"].clone();
    let operation = field(body, "operation_id")?;
    let preview = req["action"] == "work.preview";
    let mut expected = input.clone();
    expected["action"] = req["action"].clone();
    if preview {
        for key in ["approve", "operation_id", "review_id", "revision"] {
            expected.as_object_mut().unwrap().remove(key);
        }
    } else {
        if let Some(d) = device {
            d.require("confirm")?;
        }
        for key in ["approve", "operation_id", "review_id", "revision"] {
            expected[key] = req[key].clone();
        }
        if receipt["revision"] != 2
            || receipt["review_id"] != req["review_id"]
            || req["operation_id"] != operation
            || !req["approve"].is_boolean()
        {
            return conflict("action_review_changed");
        }
    }
    check_request_match(&expected, req)?;
    if receipt["status"] != "needs_review" {
        if !preview && receipt["approved"] == req["approve"] {
            return Ok(ControlOutcome::plain(receipt));
        }
        return conflict("request_id_conflict");
    }
    let Some(expires) = receipt["expires_ms"].as_i64() else {
        return conflict("action_review_changed");
    };
    let expired = expires <= now_ms();
    if expired && !preview {
        return conflict("action_review_changed");
    }
    let v = verify(tx, operation)?;
    if preview || req["approve"] == true {
        let item = Item {
            source: &v.source,
            uid: field(&v.limits, "project_ref")?,
            slot: (v.spec.item - 1) as u64,
        };
        let manager = item
            .lookup(tx, Action::Manager)?
            .ok_or_else(|| Error::Conflict("missing_manager_reply".into()))?;
        let reply = manager
            .receipt
            .ok_or_else(|| Error::Conflict("missing_manager_reply".into()))?;
        if reply["submission"]["recommendation"] != "needs_review" {
            return conflict("stale_review");
        }
        personal::manager_queue::validate_approval(tx, operation, &manager.attempt, &reply)?;
    }
    if preview {
        // Refresh only the decision key after checking the sealed input,
        // current execution grant and original completed manager attempt.
        // Revision 2 identifies the manager decision on this operation.
        if expired {
            issue_review(&mut receipt)?;
            save(tx, operation, &receipt)?;
        }
        receipt["card"] = input["operation"].clone();
        receipt["card"]["action"] = json!("create");
        receipt["card"]["may_start"] = json!(false);
        receipt["status"] = json!("review");
        receipt["policy_version"] = input["expected_policy_version"].clone();
        return Ok(ControlOutcome::plain(receipt));
    }
    let mut out = if req["approve"] == true {
        issuance::create(tx, operation, &v.limits)?
    } else {
        ControlOutcome::plain(json!({"status":"declined"}))
    };
    receipt["approved"] = req["approve"].clone();
    merge(&mut receipt, &out.value);
    save(tx, operation, &receipt)?;
    out.value = receipt;
    advance(tx, &mut out)?;
    Ok(out)
}
