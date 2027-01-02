//! A new attempt must already be authorized before any draft can be used.
use super::*;

pub(in crate::store::work) fn candidate(db: &Connection, row: &Value) -> Result<Value> {
    lookup(db, row, "claimed")
}

fn lookup(db: &Connection, row: &Value, phase: &str) -> Result<Value> {
    let run = field(row, "run")?;
    let current = &row["claim"];
    let uid = field(current, "uid")?;
    let id = field(current, "order_id")?;
    let Some(version) = current["order_version"].as_i64().filter(|v| *v >= 3) else {
        return Ok(Value::Null);
    };
    if current["write_paths"].as_array().is_none_or(Vec::is_empty) {
        return Ok(Value::Null);
    }
    // Pick the immediate predecessor first. Never look back past an
    // intervening assignment for an older copy that happens to match.
    let prior = db
        .query_row(
            "SELECT w.owner,prev.id,s.claim,s.identity,i.receipt,prev.project
         FROM work_runs w
         JOIN work_runs prev ON prev.rowid=(
            SELECT r.rowid FROM work_runs r WHERE r.project=w.project AND r.order_id=w.order_id
            AND r.rowid<w.rowid ORDER BY r.rowid DESC LIMIT 1)
         JOIN snapshot_runs s ON s.run=prev.id AND s.uid=?2
         JOIN run_environments old ON old.run=prev.id
         JOIN run_environments cur ON cur.run=w.id
         JOIN order_attempts a ON a.run=prev.id AND a.uid=s.uid AND a.order_id=w.order_id
         JOIN work_interactions i ON i.rowid=(SELECT max(t.rowid) FROM work_interactions t
             WHERE t.run=prev.id AND t.kind='checkpoint'
               AND CASE WHEN json_valid(t.receipt) THEN t.receipt->>'status'='saved' ELSE 0 END)
         WHERE w.id=?1 AND prev.owner=w.owner AND prev.ended_ms IS NOT NULL
           AND old.claim->>'owner_identity'=cur.claim->>'owner_identity'
           AND a.owner=w.owner AND a.identity=old.claim->>'owner_identity'
           AND old.claim->'appointment'=cur.claim->'appointment'
           AND old.claim->'acceptance'=cur.claim->'acceptance'
           AND old.claim->'source_ref' IS cur.claim->'source_ref'
           AND old.claim->'harness'=cur.claim->'harness'
           AND old.claim->'requested_model' IS cur.claim->'requested_model'
           AND old.claim->'requested_effort' IS cur.claim->'requested_effort'
           AND old.claim->'profile_id' IS cur.claim->'profile_id'
           AND old.claim->'profile_revision' IS cur.claim->'profile_revision'
           AND old.claim->'bound_to_policy' IS cur.claim->'bound_to_policy'
           AND s.phase='retained' AND s.identity IS NOT NULL AND s.seal IS NULL
           AND a.state='unknown' AND a.waiting_for='checked_no_effect' AND a.ended_ms IS NOT NULL
           AND a.input_version=s.claim->>'order_version'
           AND NOT EXISTS(SELECT 1 FROM work_interactions WHERE run=prev.id AND kind='confirm')",
            params![run, uid],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    stored_json(r.get(2)?)?,
                    r.get::<_, String>(3)?,
                    stored_json(r.get(4)?)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((owner, previous, claim, identity, receipt, project)) = prior else {
        return Ok(Value::Null);
    };

    let mut expected = claim.clone();
    expected["order_version"] = json!(version);
    // The only permitted transitions are interruption, the local user's
    // no-effect decision, then claim. All other input fields must match.
    if expected != *current
        || claim["order_version"]
            .as_i64()
            .and_then(|v| v.checked_add(3))
            != Some(version)
        || !db
            .prepare(
                "SELECT 1 FROM work_log WHERE project=?1 AND actor='0'
             AND request->>'action'='run.reconcile' AND request->>'expected_instance'=?2
             AND request->>'id'=?3 AND request->>'run'=?4 AND request->'no_effect'='true'
             AND response->>'run'=?4 AND response->>'id'=?3 AND response->>'state'='READY'
             AND response->>'order_version'=?5",
            )?
            .exists(params![project, uid, id, previous, version - 1])?
    {
        return Ok(json!({"recompute":"input_changed"}));
    }
    if bound(db, run, &owner, phase)? != *row {
        return conflict("stale_checkpoint");
    }
    let file = &receipt["file_checkpoint"];
    let Some(draft) = file["draft"].as_str() else {
        return Ok(json!({"recompute":"draft_unavailable"}));
    };
    if receipt["status"] != "saved" || file["input"] != current["input"]
        || file["order_version"] != claim["order_version"]
        || !db.prepare("SELECT 1 FROM snapshot_pins p JOIN snapshot_operations s USING(uid,id)
               WHERE uid=? AND id=? AND p.kind='checkpoint' AND p.binding=? AND json_valid(s.intent)")?
               .exists(params![uid,draft,previous])?
    {
        return Ok(json!({"recompute":"draft_unavailable"}));
    }
    let snapshot = match snapshots::record(db, uid, draft) {
        Ok(snapshot) => snapshot,
        Err(Error::Storage(e)) => return Err(Error::Storage(e)),
        Err(_) => return Ok(json!({"recompute":"draft_unavailable"})),
    };
    let proof = &snapshot.source.evidence;
    if snapshot.purpose != "checkpoint"
        || snapshot.source.external.is_some()
        || snapshot.source.run.as_deref() != Some(previous.as_str())
        || snapshot.source.order_id.as_deref() != Some(id)
        || snapshot.source.order_version != claim["order_version"].as_u64()
        || snapshot.parents != [field(current, "input")?]
        || snapshot.root != file["root"]
        || proof["claim"] != sha256_hex(&claim.to_string())
        || proof["manifest"] != file["manifest"]
        || proof["paths"] != file["changed"]
    {
        return Ok(json!({"recompute":"draft_unavailable"}));
    }
    Ok(json!({"from_run":previous,"identity":identity,"file":file}))
}

fn restored_receipt(prior: &Value) -> Value {
    json!({"status":"restored","from_run":prior["from_run"],
        "draft":prior["file"]["draft"],"root":prior["file"]["root"]})
}

// This runs *inside* the sending transaction, after host startup. Once
// the workspace is bound to a host, a lost witness must stop dispatch.
pub(in crate::store::work) fn sending(db: &Connection, run: &str, claim: &Value) -> Result<()> {
    let restored = &claim["file_resume"];
    if restored["status"] == "restored" {
        let row = runs::inspect(db, field(claim, "instance")?, run)?;
        let prior = lookup(db, &row, "prepared")?;
        if !prior["file"].is_object() || restored_receipt(&prior) != *restored {
            return conflict("stale_checkpoint");
        }
    }
    Ok(())
}

pub(in crate::store::work) fn prepared(
    db: &Connection,
    row: &Value,
    prior: &Value,
    restored: bool,
) -> Result<()> {
    if prior.is_null() && !restored {
        return Ok(());
    }
    let receipt = if restored {
        if !prior["file"].is_object() || candidate(db, row)? != *prior {
            return conflict("stale_checkpoint");
        }
        restored_receipt(prior)
    } else {
        json!({"status":"original_input","reason":prior["recompute"].as_str().unwrap_or("files_changed")})
    };
    if db.execute(
        "UPDATE run_environments SET claim=json_set(claim,'$.file_resume',json(?)) WHERE run=?",
        params![receipt.to_string(), field(row, "run")?],
    )? != 1
    {
        return conflict("stale_checkpoint");
    }
    Ok(())
}

pub(in crate::store::work) fn release_restored(db: &Connection, run: &str) -> Result<()> {
    // Each inherited link is a verified restoration, not just another
    // checkpoint on the order. Descending rowids preclude cycles.
    let mut current = run.to_owned();
    while let Some((uid, prev, draft)) = db
        .query_row(
            "SELECT s.uid, prev.id, e.claim->>'$.file_resume.draft'
         FROM snapshot_runs s JOIN run_environments e USING(run)
         JOIN work_runs w ON w.id=s.run
         JOIN work_runs prev ON prev.id=e.claim->>'$.file_resume.from_run'
           AND prev.project=w.project AND prev.order_id=w.order_id
           AND prev.owner=w.owner AND prev.rowid<w.rowid
         JOIN snapshot_runs old ON old.run=prev.id AND old.uid=s.uid
         WHERE s.run=? AND e.claim->>'$.file_resume.status'='restored'",
            [&current],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    {
        snapshots::release(db, &uid, &draft, "checkpoint", &prev)?;
        current = prev;
    }
    Ok(())
}
