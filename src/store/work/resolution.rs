//! Independent conflict orders. A resolver edits a checked draft, never a
//! source Run. Resume only after review of that particular delivery.
use super::*;
use crate::snapshot::{composition_parents, Snapshot};

pub(in crate::store) fn initialize_resolutions(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "snapshot_resolutions")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE snapshot_resolutions(
        uid TEXT NOT NULL, composition TEXT NOT NULL REFERENCES snapshot_compositions(id),
        step INTEGER NOT NULL, order_id TEXT NOT NULL, context TEXT NOT NULL, accepted TEXT,
        PRIMARY KEY(uid,composition,step), UNIQUE(uid,order_id));
        UPDATE snapshot_compositions SET state='queued' WHERE state='conflict';",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::RESOLUTION_WRITER; 2],
    )?;
    tx.commit()
}

pub(super) fn accepted(db: &Connection, uid: &str, id: &str) -> Result<Vec<Value>> {
    let mut st = db.prepare(
        "SELECT accepted FROM snapshot_resolutions WHERE uid=? AND composition=?
        AND accepted IS NOT NULL ORDER BY step",
    )?;
    let rows = st
        .query_map(params![uid, id], |r| stored_json(r.get(0)?))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub(super) fn version(row: &Value) -> u64 {
    row["detail"]["target_version"]
        .as_u64()
        .or_else(|| row["plan"]["version"].as_u64())
        .unwrap_or_default()
}

pub(super) fn matches(row: &Value, s: &Snapshot, purpose: &str) -> Result<bool> {
    let plan = &row["plan"];
    let step = row["step"]
        .as_u64()
        .ok_or_else(|| Error::Conflict("invalid_step".into()))? as usize;
    let member = &plan["members"][step];
    let mut parents = composition_parents(field(row, "output")?, field(member, "snapshot_id")?);
    let mut evidence = json!({"composition":row["id"],"step":step,"member":member});
    if let Some(r) = crate::snapshot::resolution(row, step) {
        parents.push(field(r, "snapshot_id")?.into());
        evidence["resolution"] = r.clone();
    }
    Ok(s.purpose == purpose
        && s.source.order_id.as_deref() == plan["target"].as_str()
        && s.source.order_version == plan["version"].as_u64()
        && s.parents == parents
        && s.source.evidence == evidence)
}

fn side(b: &Board, src: &Value, snapshot: &Value) -> Result<Value> {
    if let Some(ext) = src.get("external") {
        return Ok(
            json!({"external":ext,"snapshot_id":snapshot,"outcome":"External baseline changes"}),
        );
    }
    let o = &b.orders[b.index(field(src, "order_id")?)?];
    Ok(json!({"order_id":o.id,"outcome":o.outcome,"version":src["version"],"snapshot_id":snapshot}))
}

pub(super) fn open(
    db: &Connection,
    b: &mut Board,
    row: &Value,
    input: &str,
    paths: Vec<String>,
) -> Result<Value> {
    let uid = field(row, "uid")?;
    let id = field(row, "id")?;
    let plan = &row["plan"];
    let step = row["step"].as_u64().unwrap_or_default() as usize;
    let target = &b.orders[b.index(field(plan, "target")?)?];
    let parent = target.parent.clone().unwrap_or_else(|| target.id.clone());
    let member = &plan["members"][step];
    let draft = snapshots::record(db, uid, input)?;
    if !matches(row, &draft, "conflict")? || paths.is_empty() {
        return conflict("conflict_input_mismatch");
    }
    // A single directory grant can yield more than 128 conflicting files.
    // Keep the exact daemon-derived set, bounded for the board and host,
    // without relaxing the limit on grants received over the wire.
    if paths.len() > 4096 || json!(paths).to_string().len() > 128 * 1024 {
        return conflict("conflict_list_too_large");
    }
    runs::validate_grants(&paths, Some(&b.orders[b.index(&parent)?]))?;
    let leader = field(plan, "leader")?;
    let eligible = |id: &str| id != leader && b.seats.contains_key(id);
    let owner = if let Some(id) = plan["resolver"].as_str() {
        if !eligible(id) {
            return conflict("missing_resolver");
        }
        id
    } else {
        member["owner"]
            .as_str()
            .filter(|id| eligible(id))
            .or_else(|| b.seats.keys().map(String::as_str).find(|id| eligible(id)))
            .ok_or_else(|| Error::Conflict("missing_resolver".into()))?
    };
    let mut left = if step == 0 {
        promotion::side(db, uid, plan)?
    } else {
        side(b, &plan["members"][step - 1], &row["output"])?
    };
    if step > 1 {
        let mut sources = Vec::new();
        for prev in plan["members"].as_array().into_iter().flatten().take(step) {
            sources.push(side(b, prev, &prev["snapshot_id"])?);
        }
        left["members"] = json!(sources);
    }
    let right = side(b, member, &member["snapshot_id"])?;
    let context = json!({"composition":id,"target":target.id,"step":step,"base":member["base"],
        "left":left,"right":right,"paths":paths,"input":input});
    let req = json!({"action":"create","parent":parent,"owner":owner,"scope":format!("resolve-{id}-{step}"),
        "outcome":"Resolve the conflicting paths in this draft and retain all unrelated changes.",
        "acceptance":"Inspect base, left and right. Explain the choices and report checks on the resolved files."});
    execution_scope::check_plan(&b.orders[b.index(&parent)?], &paths)?;
    execution_scope::check_owner(&b.orders[b.index(&parent)?], owner)?;
    let order = b.create(leader, &req)?;
    let i = b.index(&order)?;
    b.orders[i].write_paths = paths;
    b.orders[i].resolution = Some(context.clone());
    b.orders[i].snapshot_base = Some(input.into());
    db.execute(
        "INSERT INTO snapshot_resolutions VALUES(?,?,?,?,?,NULL)",
        params![uid, id, step as i64, order, context.to_string()],
    )?;
    Ok(json!({"order_id":order,"context":context}))
}

pub(super) fn review(db: &Connection, p: &ProjectRecord, b: &mut Board) -> Result<()> {
    if p.snapshot_id.is_none() {
        return Ok(());
    }
    for i in 0..b.orders.len() {
        let o = &b.orders[i];
        let Some(ctx) = &o.resolution else {
            continue;
        };
        if !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
            continue;
        }
        let id = field(ctx, "composition")?;
        let idx = b.index(field(ctx, "target")?)?;
        let target = &b.orders[idx];
        if target
            .integration
            .as_ref()
            .is_none_or(|g| g["state"] != "conflict" || g["id"] != id || g["order_id"] != o.id)
        {
            continue;
        }
        let uid = knowledge::uid(db, &p.name)?;
        if target.run.is_some() {
            return conflict("active_work_run");
        }
        if o.state == "CANCELLED" {
            let target = &mut b.orders[idx];
            composition::detach(db, &uid, target)?;
            target.state = "FAILED".into();
            target.note = "conflict_order_cancelled".into();
            continue;
        }
        let row = composition::inspect(db, &uid, id)?;
        if row["state"] != "conflict"
            || row["step"] != ctx["step"]
            || row["detail"]["conflict"]["context"] != *ctx
            || ctx["input"] != json!(o.snapshot_base)
            || !composition::current(db, b, target, &row)?
            || (target.parent.is_some() && target.version != version(&row))
        {
            return conflict("stale_conflict_order");
        }
        let mut proof = composition::member(db, &uid, o)?;
        proof["step"] = row["step"].clone();
        proof["left_root"] = json!(snapshots::record(db, &uid, field(&row, "output")?)?.root);
        if db.execute(
            "UPDATE snapshot_resolutions SET accepted=? WHERE uid=? AND composition=?
            AND step=? AND order_id=? AND accepted IS NULL AND context=?",
            params![
                proof.to_string(),
                uid,
                id,
                row["step"].as_i64(),
                o.id,
                ctx.to_string()
            ],
        )? != 1
        {
            return conflict("stale_conflict_order");
        }
        db.execute(
            "UPDATE snapshot_compositions SET state='queued',detail=? WHERE uid=? AND id=?",
            params![
                json!({"target_version":target.version}).to_string(),
                uid,
                id
            ],
        )?;
        let target = &mut b.orders[idx];
        if let Some(g) = &mut target.integration {
            g["state"] = json!("queued");
        }
        if target.parent.is_none() {
            target.state = "WAITING".into();
        }
    }
    Ok(())
}

// A downstream Run may already have needed this exact merge. Carry the
// proof only across an identical ordered prefix and project generation.
// Diverging prior resolutions require a fresh review.
pub(super) fn inherit(db: &Connection, b: &Board, uid: &str, plan: &Value) -> Result<Vec<Value>> {
    let mut inherited = vec![];
    let Some(members) = plan["members"].as_array() else {
        return Ok(inherited);
    };
    for src in members {
        if src.get("external").is_some() {
            continue;
        }
        let o = &b.orders[b.index(field(src, "order_id")?)?];
        let Some(group) = &o.integration else {
            continue;
        };
        if group["kind"] != "dependency" || group["state"] != "ready" {
            continue;
        }
        let row = composition::inspect(db, uid, field(group, "id")?)?;
        let before = &row["plan"];
        if row["state"] != "ready"
            || row["output"] != src["base"]
            || before["baseline"] != plan["baseline"]
            || before["revision"] != plan["revision"]
            || before["leader"] != plan["leader"]
        {
            continue;
        }
        let Some(prefix) = before["members"].as_array() else {
            continue;
        };
        if !members.starts_with(prefix) {
            continue;
        }
        let Some(proofs) = row["resolutions"].as_array() else {
            continue;
        };
        if !inherited.starts_with(proofs) && !proofs.starts_with(&inherited) {
            return Ok(vec![]);
        }
        if proofs.len() > inherited.len() {
            inherited = proofs.clone();
        }
    }
    Ok(inherited)
}

pub(super) fn superseded(b: &Board, o: &Order) -> Result<bool> {
    let (ctx, key) = if let Some(ctx) = &o.integration_check {
        (ctx, "check_id")
    } else if let Some(ctx) = &o.resolution {
        (ctx, "order_id")
    } else {
        return Ok(false);
    };
    let target = &b.orders[b.index(field(ctx, "target")?)?];
    Ok(target
        .integration
        .as_ref()
        .is_none_or(|g| g["id"] != ctx["composition"] || g[key] != o.id))
}

pub(super) fn retire(b: &mut Board) -> Result<()> {
    for i in 0..b.orders.len() {
        let o = &b.orders[i];
        // A new issue lock must be durable even while the resolver runs.
        // Finish will retain its evidence and release the seat atomically.
        if o.run.is_some()
            || (o.reconciliation.is_some() && composition::single_review::provisional_check(o))
            || matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
            || !superseded(b, o)?
        {
            continue;
        }
        let o = &mut b.orders[i];
        o.state = "CANCELLED".into();
        o.note = if o.integration_check.is_some() {
            "superseded_integration_check"
        } else {
            "superseded_conflict_order"
        }
        .into();
        o.version += 1;
    }
    Ok(())
}
