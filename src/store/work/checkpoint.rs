//! A private draft is neither an order result nor evidence of no effects.
//! The blob becomes readable in the same transaction as the receipt.
use super::*;
use crate::snapshot::Snapshot;
use crate::store::dispatch::{self, Observation};
mod resume;
pub(super) use resume::{candidate, prepared, release_restored, sending};

pub(super) fn eligible(db: &Connection, run: &str, actor: &str) -> Result<Value> {
    bound(db, run, actor, "prepared")
}

fn bound(db: &Connection, run: &str, actor: &str, phase: &str) -> Result<Value> {
    // Writer 63 would recover an unfinished operation without requiring
    // the authenticated interaction receipt. Check the committed fence
    // inside both the reservation and the publication transactions.
    let writer: i64 = db.query_row("SELECT min_writer FROM mpa_format WHERE slot=1", [], |r| {
        r.get(0)
    })?;
    if writer < database::RETRY_WRITER {
        return conflict("checkpoint_upgrade_required");
    }
    let (p, b, id, env) = interaction::assignment(db, run, actor)?;
    let o = &b.orders[b.index(&id)?];
    if p.status != "active"
        || p.snapshot_id.is_none()
        || o.parent.is_none()
        || o.integration_check.is_some()
        || o.write_paths.is_empty()
        || b.leader(actor)
        || env["order_version"] != o.version
        || interaction::decision(db, run)?["confirmed"] == true
    {
        return conflict("checkpoint_unavailable");
    }
    let uid = field(&env, "instance")?;
    let row = runs::inspect(db, uid, run)?;
    let claim = &row["claim"];
    let current = db
        .prepare(
            "SELECT 1 FROM snapshot_projects s JOIN order_attempts a ON a.uid=s.uid
        WHERE s.uid=? AND s.head=? AND s.revision=? AND a.run=? AND a.owner=? AND a.order_id=?
        AND a.ended_ms IS NULL AND (a.waiting_for IS NULL OR a.waiting_for='active_command')",
        )?
        .exists(params![
            uid,
            field(claim, "baseline")?,
            claim["revision"].as_i64(),
            run,
            actor,
            id
        ])?;
    if !current
        || row["phase"] != phase
        || claim["uid"] != uid
        || claim["order_id"] != id
        || claim["order_version"] != o.version
        || claim["input"] != env["input"]
        || claim["write_paths"] != json!(o.write_paths)
        || claim["dispatch_scope"] != json!(o.dispatch_scope)
    {
        return conflict("stale_checkpoint");
    }
    for dep in claim["dependencies"].as_array().into_iter().flatten() {
        let prior = &b.orders[b.index(field(dep, "order_id")?)?];
        if prior.state != "ACCEPTED"
            || prior.version != dep["version"]
            || !prior.issues.is_empty()
            || dep["snapshot_id"] != json!(prior.snapshot_id)
        {
            return conflict("stale_checkpoint_dependency");
        }
    }
    Ok(row)
}

// Called by the internal snapshot ledger on reservation and again before
// committing the draft. Neither a tool's arguments nor a path string supplied
// by its caller can select the project, claim, output or source version.
pub(super) fn validate(db: &Connection, s: &Snapshot) -> Result<()> {
    let run = s
        .source
        .run
        .as_deref()
        .ok_or_else(|| Error::Conflict("invalid_checkpoint".into()))?;
    let actor: String = db.query_row("SELECT owner FROM work_runs WHERE id=?", [run], |r| {
        r.get(0)
    })?;
    let row = eligible(db, run, &actor)?;
    let claim = &row["claim"];
    let input = field(claim, "input")?;
    let proof = &s.source.evidence;
    if s.purpose != "checkpoint"
        || s.uid != claim["uid"]
        || s.source.external.is_some()
        || json!(s.source.order_id) != claim["order_id"]
        || json!(s.source.order_version) != claim["order_version"]
        || s.parents != [input]
        || proof["claim"] != sha256_hex(&claim.to_string())
        || proof["paths"].as_u64().unwrap_or_default() == 0
        || !proof["manifest"].is_string()
        || snapshots::record(db, &s.uid, input)?.root == s.root
    {
        return conflict("invalid_checkpoint");
    }
    Ok(())
}

pub(super) fn record(
    db: &Connection,
    run: &str,
    actor: &str,
    proof: &Value,
    receipt: &mut Value,
) -> Result<Value> {
    let id = field(proof, "draft")?;
    let uid = field(proof, "uid")?;
    let (state, raw): (String, String) = db.query_row(
        "SELECT state,intent FROM snapshot_operations WHERE uid=? AND id=?",
        params![uid, id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if !matches!(state.as_str(), "available" | "writing" | "quarantined") {
        return conflict("snapshot_collected");
    }
    let snapshot: Snapshot = decode(raw)?;
    if snapshot.source.run.as_deref() != Some(run)
        || snapshot.root != proof["root"]
        || snapshot.id != id
        || snapshot.uid != uid
    {
        return conflict("invalid_checkpoint");
    }
    validate(db, &snapshot)?;
    if state == "available" {
        snapshots::record(db, uid, id)?;
        snapshots::pin(db, uid, id, "checkpoint", run)?;
    } else {
        snapshots::publish(db, uid, id, true)?;
    }
    // Retain the latest recoverable draft. Superseded copies return to
    // the normal snapshot retention policy, leaving their dated receipts.
    retire(db, run, Some(id))?;
    dispatch::observe(
        db,
        run,
        Observation::Progress(&format!("file:{}", snapshot.root)),
    )?;
    let saved = json!({"draft":id,"input":snapshot.parents[0],"order_version":snapshot.source.order_version,
        "root":snapshot.root,"changed":snapshot.source.evidence["paths"],
        "manifest":snapshot.source.evidence["manifest"],"artifact_excluded":proof["artifact_excluded"]});
    receipt["status"] = json!("saved");
    receipt["file_checkpoint"] = saved.clone();
    Ok(json!({"owner":actor,"file_checkpoint":saved}))
}

// A successful seal supersedes the last draft. Interrupted runs retain it
// for inspection. Releasing this pin never removes an explicit human pin.
pub(super) fn retire(db: &Connection, run: &str, keep: Option<&str>) -> Result<()> {
    let old: Vec<(String, String)> = db
        .prepare(
            "SELECT p.uid,p.id FROM snapshot_runs r JOIN snapshot_pins p ON p.uid=r.uid
        WHERE r.run=?1 AND p.kind='checkpoint' AND p.binding=r.run AND p.id IS NOT ?2",
        )?
        .query_map(params![run, keep], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (uid, prior) in old {
        snapshots::release(db, &uid, &prior, "checkpoint", run)?;
    }
    Ok(())
}

#[test]
fn checkpoint_requires_writer_64_before_accepting_a_run() {
    let db = Store::open(Path::new(":memory:"), 16, Default::default())
        .unwrap()
        .db;
    db.execute("UPDATE mpa_format SET min_writer=63 WHERE slot=1", [])
        .unwrap();
    let run = mint_random_hex(16).unwrap();
    let actor = mint_random_hex(8).unwrap();
    assert_eq!(
        eligible(&db, &run, &actor).unwrap_err().code(),
        "checkpoint_upgrade_required"
    );
}
