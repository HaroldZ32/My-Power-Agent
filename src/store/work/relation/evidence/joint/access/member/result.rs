//! Cross-project results never inherit approval from the free-form work
//! result. Check live authority during preview, confirmation and completion.
//! The final record shares the board's savepoint, including knowledge capture.
use super::*;

fn read_only(reply: &Value) -> Result<Value> {
    let mut actual = reply.clone();
    let fields = actual.as_object_mut().ok_or_else(unavailable)?;
    fields.remove("snapshot_id");
    if fields.remove("artifact_id").is_some_and(|v| !v.is_null())
        || fields
            .remove("_changed_paths")
            .is_some_and(|v| v != json!([]))
    {
        return Err(unavailable());
    }
    Ok(actual)
}

fn core(reply: &Value) -> Result<Value> {
    let actual = read_only(reply)?;
    only(
        &actual,
        &["action", "verification_ref", "passed", "evidence"],
    )?;
    if actual["action"] != "submit"
        || !actual["passed"].is_boolean()
        || field(&actual, "evidence")?.trim().is_empty()
        || !tree::is_hex(field(&actual, "verification_ref")?, 32)
    {
        return Err(unavailable());
    }
    Ok(actual)
}

fn submission(reply: &Value, receipt: &Value) -> Result<Value> {
    let submitted = core(reply)?;
    if receipt["state"] != "observed"
        || submitted["verification_ref"] != receipt["verification_ref"]
        || submitted["passed"] != receipt["matches"]
    {
        return Err(unavailable());
    }
    Ok(submitted)
}

// Reconstruct the whole delivery again when the Leader opens it. The
// observation (including individual mismatches) and evidence cannot be
// exchanged for a different comparison with the same aggregate outcome.
pub(super) fn delivery(
    db: &Connection,
    g: &Grant,
    proof: &proof::Proof,
    receipt: &Value,
    parent: &Value,
) -> Result<Value> {
    proof.sealed(db, &proof.result)?;
    let submitted = submission(&proof.result, receipt)?;
    let row = &proof.row;
    let claim = &row["claim"];
    Ok(
        json!({"run":g.pin.run,"actor":g.pin.actor,"order_id":g.pin.step,
        "claim_version":claim["order_version"],"input":claim["input"],"output":row["output"],
        "root":row["seal"]["root"],"seal_digest":sha256_hex(&row["seal"].to_string()),
        "verification_ref":receipt["verification_ref"],"matches":receipt["matches"],
        "observation_digest":sha256_hex(&json!(g.prior).to_string()),
        "result_digest":sha256_hex(&submitted.to_string()),"parent":parent}),
    )
}

pub(in crate::store::work) fn validate(
    db: &Connection,
    project: &ProjectRecord,
    actor: &str,
    id: &str,
    completion: Completion<'_>,
    reply: &Value,
) -> Result<bool> {
    let run = completion.run();
    if reply["action"] != "submit" {
        if reply.get("verification_ref").is_some() {
            return Err(unavailable());
        }
        if !bound(db, run)? {
            return Ok(false);
        }
        // A pause must remain possible after revocation. It may not carry
        // a question, handover, knowledge entry, or another side effect.
        let pause = read_only(reply)?;
        only(&pause, &["action", "note"])?;
        if pause["action"] != "wait" || field(&pause, "note")?.trim().is_empty() {
            return Err(unavailable());
        }
        return Ok(true);
    }
    let Some(g) = Grant::load(db, run, actor)? else {
        if reply.get("verification_ref").is_some() {
            return Err(unavailable());
        }
        return Ok(false);
    };
    if project.snapshot_id.is_none() || id != g.pin.step || g.delivery.is_some() {
        return Err(unavailable());
    }
    let (_, board) = active(db, &g.pin.uid)?;
    let proof = proof::member(db, &board, &g.pin, completion.into())?;
    let receipt = g.observed(db, &project.name, &proof)?;
    submission(reply, &receipt)?;
    if let Completion::Final(_) = completion {
        if proof.result != *reply {
            return Err(unavailable());
        }
        let parent = review::freeze(&board, &g)?;
        let delivery = delivery(db, &g, &proof, &receipt, &parent)?;
        if db.execute("UPDATE joint_member_grants SET delivery=? WHERE id=? AND run=?
            AND observation IS NOT NULL AND delivery IS NULL AND revoked_ms IS NULL AND expires_ms>?",
            params![delivery.to_string(),g.id,run,now_ms()])?!=1 {
            return Err(unavailable());
        }
    }
    // Keep the untrusted evidence on the sealed Run only. The caller
    // suppresses the ordinary board copy for this exact submission.
    Ok(true)
}
