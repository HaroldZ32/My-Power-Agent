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
    let submitted = core(reply)?;
    let observation = g.prior.as_ref().ok_or_else(unavailable)?;
    let receipt = &observation["receipt"];
    if project.snapshot_id.is_none()
        || id != g.pin.step
        || receipt["state"] != "observed"
        || submitted["verification_ref"] != receipt["verification_ref"]
        || submitted["passed"] != receipt["matches"]
    {
        return Err(unavailable());
    }
    g.verify_runtime(db)?;
    g.current(db, &project.name)?;
    if let Completion::Final(_) = completion {
        let decision = interaction::decision(db, run)?;
        let row = runs::inspect(db, &g.pin.uid, run)?;
        if decision["confirmed"] != true
            || decision["seal"] != sha256_hex(&row["seal"].to_string())
            || core(&decision["result"])? != submitted
        {
            return Err(unavailable());
        }
        let claim = &row["claim"];
        let input = snapshots::record(db, &g.pin.uid, field(claim, "input")?)?;
        if row["phase"] != "captured"
            || row["output"] != reply["snapshot_id"]
            || !row["artifact"].is_null()
            || !reply["artifact_id"].is_null()
            || claim["write_paths"] != json!([])
            || row["seal"]["paths"] != json!([])
            || row["seal"]["root"] != input.root
            || claim["order_id"] != id
        {
            return Err(unavailable());
        }
        let delivery = json!({"run":run,"actor":actor,"order_id":id,"claim_version":claim["order_version"],
            "input":claim["input"],"output":row["output"],"root":input.root,
            "verification_ref":receipt["verification_ref"],"matches":receipt["matches"],
            "result_digest":sha256_hex(&submitted.to_string())});
        if db.execute("UPDATE joint_member_grants SET delivery=? WHERE id=? AND run=?
            AND observation IS NOT NULL AND delivery IS NULL AND revoked_ms IS NULL AND expires_ms>?",
            params![delivery.to_string(),g.id,run,now_ms()])?!=1 {
            return Err(unavailable());
        }
    }
    Ok(true)
}
