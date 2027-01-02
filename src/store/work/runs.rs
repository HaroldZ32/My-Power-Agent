//! Immutable Run inputs are a part of claiming a seat. A staged model reply
//! cannot publish any bytes. Only the control plane can seal a stopped Run.
use super::*;
use crate::snapshot::{includes, writable_path, RunOp};

pub(in crate::store) fn initialize_runs(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "snapshot_runs")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE snapshot_runs(
        run TEXT PRIMARY KEY REFERENCES work_runs(id) ON DELETE CASCADE,
        uid TEXT NOT NULL, claim TEXT NOT NULL, phase TEXT NOT NULL
        CHECK(phase IN ('claimed','prepared','sealed','captured','finished','cleaned','retained','blocked')),
        identity TEXT,seal TEXT,output TEXT,artifact TEXT,reason TEXT,
        FOREIGN KEY(uid,output) REFERENCES snapshots(uid,id),
        FOREIGN KEY(uid,artifact) REFERENCES snapshots(uid,id));
        CREATE INDEX snapshot_run_phase ON snapshot_runs(phase,uid);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::RUN_WRITER; 2],
    )?;
    tx.commit()
}

pub(super) fn grants(r: &Value, parent: Option<&Order>) -> Result<Vec<String>> {
    let paths: Vec<String> =
        serde_json::from_value(r.get("write_paths").cloned().unwrap_or(json!([])))
            .map_err(|_| Error::Request("invalid_write_paths".into()))?;
    validate_grants(&paths, parent)?;
    Ok(paths)
}

pub(super) fn validate_grants(paths: &[String], parent: Option<&Order>) -> Result<()> {
    if paths
        .iter()
        .any(|p| !writable_path(p) || parent.is_some_and(|root| !includes(&root.write_paths, p)))
    {
        return invalid("invalid_write_paths");
    }
    Ok(())
}

// A migrated SHA must have an exact mapping. Never substitute HEAD for an
// unavailable dependency or a missing candidate on rework.
pub(super) fn hydrate(db: &Connection, project: &str, head: &str, b: &mut Board) -> Result<()> {
    let uid = knowledge::uid(db, project)?;
    delivery::drift::block_stale(db, &uid, b)?;
    let migration: Value = db
        .query_row(
            "SELECT prepared FROM snapshot_migrations WHERE uid=? AND state='active'",
            [&uid],
            |r| r.get(0),
        )
        .optional()?
        .map(decode)
        .transpose()?
        .unwrap_or_default();
    let mut available = BTreeSet::new();
    let mut verified = BTreeMap::new();
    let mut readable = |id: &str| -> Result<bool> {
        if let Some(ok) = verified.get(id) {
            return Ok(*ok);
        }
        let ok = match snapshots::record(db, &uid, id) {
            Ok(_) => true,
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => false,
        };
        verified.insert(id.to_owned(), ok);
        Ok(ok)
    };
    let ready = readable(head)?;
    for o in &mut b.orders {
        if !ready {
            o.snapshot_blockers.push("missing_baseline".into());
        }
        if let Some(base) = &o.snapshot_base {
            if !readable(base)? {
                o.snapshot_blockers.push("missing_snapshot_base".into());
            }
        }
        if o.snapshot_id.is_none() && o.integration.is_none() {
            if let Some(sha) = o
                .commit
                .as_deref()
                .or_else(|| o.handover.as_ref().and_then(|h| h["commit"].as_str()))
            {
                o.snapshot_id = migration["mapping"][sha]
                    .as_str()
                    .or_else(|| migration["mapping"][sha.to_ascii_lowercase()].as_str())
                    .map(String::from);
                if o.snapshot_id.is_none() {
                    o.snapshot_blockers.push("missing_commit_snapshot".into());
                }
            }
        }
        if let Some(id) = &o.snapshot_id {
            if readable(id)? {
                if o.issues.is_empty() && !o.hold && !o.approval {
                    available.insert(o.id.clone());
                }
            } else {
                o.snapshot_blockers.push("missing_snapshot".into());
            }
        }
    }
    for o in &mut b.orders {
        match &o.integration {
            Some(group) if group["state"] == "conflict" && o.parent.is_none() => {}
            Some(group) if group["state"] != "ready" => o.snapshot_blockers.push(format!(
                "integration:{}",
                group["state"].as_str().unwrap_or("invalid")
            )),
            None if o.depends_on.len() > 1 => {
                o.snapshot_blockers.push("requires_integration".into())
            }
            _ => {}
        }
        for id in &o.depends_on {
            if !available.contains(id) {
                o.snapshot_blockers.push(format!("missing_snapshot:{id}"));
            }
        }
        if b.seats.get(&o.owner).is_some_and(|s| !s.snapshot_allowed()) {
            o.snapshot_blockers
                .push("snapshot_harness_unverified".into());
        }
    }
    Ok(())
}

pub(super) fn claim(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    o: &Order,
    run: &str,
) -> Result<Value> {
    let uid = knowledge::uid(db, &p.name)?;
    let (baseline, revision): (String, i64) = db.query_row(
        "SELECT head,revision FROM snapshot_projects WHERE uid=?",
        [&uid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut dependencies = Vec::new();
    let mut start = baseline.clone();
    for id in &o.depends_on {
        let dep = &b.orders[b.index(id)?];
        if dep.state != "ACCEPTED" || !dep.issues.is_empty() {
            return conflict("input_not_ready");
        }
        start = dep
            .snapshot_id
            .clone()
            .ok_or_else(|| Error::Conflict("missing_snapshot".into()))?;
        dependencies.push(json!({"order_id":id,"version":dep.version,"snapshot_id":start}));
        snapshots::pin(db, &uid, &start, "run", run)?;
    }
    if o.depends_on.len() > 1 && (o.integration.is_none() || o.snapshot_base.is_none()) {
        return conflict("requires_integration");
    }
    let base = o.snapshot_base.as_deref().unwrap_or(&start);
    let input = if o.parent.is_none() && o.integration.is_some() || o.integration_check.is_some() {
        base
    } else {
        o.snapshot_id.as_deref().unwrap_or(base)
    };
    for id in BTreeSet::from([baseline.as_str(), start.as_str(), base, input]) {
        snapshots::pin(db, &uid, id, "run", run)?;
    }
    let writes: &[String] = if o.parent.is_some() {
        &o.write_paths
    } else {
        &[]
    };
    let mut claim = json!({"uid":uid,"order_id":o.id,"order_version":o.version,"revision":revision,
        "input":input,"base":base,"baseline":baseline,"dependencies":dependencies,"write_paths":writes});
    if let Some(scope) = &o.dispatch_scope {
        claim["dispatch_scope"] = json!(scope);
    }
    if o.parent.is_none() {
        claim["reviews"] = composition::reviews(b, o);
        if let Some(input) = revision::source(db, &uid, b, o)? {
            claim["revision_input"] = input;
        }
    }
    db.execute(
        "INSERT INTO snapshot_runs(run,uid,claim,phase) VALUES(?,?,?,'claimed')",
        params![run, uid, claim.to_string()],
    )?;
    Ok(claim)
}

pub(super) fn inspect(db: &Connection, uid: &str, run: &str) -> Result<Value> {
    db.query_row("SELECT claim,phase,identity,seal,output,artifact,reason FROM snapshot_runs WHERE uid=? AND run=?",
        params![uid,run],|r|Ok(json!({"run":run,"claim":stored_json(r.get(0)?)?,"phase":r.get::<_,String>(1)?,
            "identity":r.get::<_,Option<String>>(2)?,"seal":r.get::<_,Option<String>>(3)?.map(stored_json).transpose()?,
            "output":r.get::<_,Option<String>>(4)?,"artifact":r.get::<_,Option<String>>(5)?,
            "reason":r.get::<_,Option<String>>(6)?}))).optional()?.ok_or_else(||Error::NotFound("snapshot_run_not_found".into()))
}

pub(super) fn sanitize(db: &Connection, run: &str, result: &mut Value) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshot_runs WHERE run=?)",
        [run],
        |r| r.get::<_, bool>(0),
    )? && crate::snapshot::reserved_fields(result)
    {
        *result = json!({"error":"snapshot_result_contains_reserved_fields"});
    }
    Ok(())
}

fn keep(db: &Connection, run: &str, reason: &str) -> Result<()> {
    db.execute(
        "UPDATE snapshot_runs SET phase='retained',reason=? WHERE run=?",
        params![reason, run],
    )?;
    db.execute(
        "UPDATE work_runs SET result=? WHERE id=? AND ended_ms IS NULL",
        params![json!({"error":reason}).to_string(), run],
    )?;
    Ok(())
}

pub(super) fn execute(db: &Connection, uid: &str, run: &str, action: RunOp) -> Result<Value> {
    let row = inspect(db, uid, run)?;
    let phase = field(&row, "phase")?;
    if matches!(action, RunOp::Inspect) {
        return Ok(row);
    }
    let result: Option<String> =
        db.query_row("SELECT result FROM work_runs WHERE id=?", [run], |r| {
            r.get(0)
        })?;
    match action {
        RunOp::Unavailable if phase == "claimed" && result.is_some() => {
            let reply = json!({"action":"wait","note":"snapshot_input_unavailable"});
            db.execute("UPDATE snapshot_runs SET phase='blocked',reason='snapshot_input_unavailable' WHERE run=?",[run])?;
            db.execute(
                "UPDATE work_runs SET result=? WHERE id=?",
                params![reply.to_string(), run],
            )?;
            return Ok(reply);
        }
        RunOp::Resume if phase == "claimed" && result.is_none() => {
            return checkpoint::candidate(db, &row);
        }
        RunOp::Prepared {
            identity,
            candidate,
            restored,
        } if phase == "claimed" && result.is_none() => {
            checkpoint::prepared(db, &row, &candidate, restored)?;
            db.execute(
                "UPDATE snapshot_runs SET phase='prepared',identity=? WHERE run=?",
                params![identity, run],
            )?;
        }
        RunOp::Seal(seal) if phase == "prepared" && result.is_some() => {
            let reply: Value = decode(result.unwrap())?;
            if !matches!(
                reply["action"].as_str(),
                Some(
                    "submit"
                        | "wait"
                        | "scope.request"
                        | "meeting.open"
                        | "meeting.propose"
                        | "staffing.request"
                )
            ) || reply.get("error").is_some()
                || seal["identity"] != row["identity"]
                || !seal["paths"].is_array()
                || !seal["root"].is_string()
            {
                return conflict("invalid_snapshot_result");
            }
            db.execute(
                "UPDATE snapshot_runs SET phase='sealed',seal=? WHERE run=?",
                params![seal.to_string(), run],
            )?;
        }
        RunOp::Attach { output, artifact } if phase == "sealed" => {
            let mut reply: Value =
                decode(result.ok_or_else(|| Error::Conflict("missing_staged_result".into()))?)?;
            let claim = &row["claim"];
            let seal = &row["seal"];
            let purpose = if matches!(
                reply["action"].as_str(),
                Some(
                    "wait"
                        | "scope.request"
                        | "meeting.open"
                        | "meeting.propose"
                        | "staffing.request"
                )
            ) {
                "working"
            } else {
                "candidate"
            };
            if artifact.is_some() != seal["artifact"].is_string() {
                return conflict("artifact_mismatch");
            }
            for (id, kind, root) in [
                (Some(&output), purpose, &seal["root"]),
                (artifact.as_ref(), "artifact", &seal["artifact"]),
            ] {
                if let Some(id) = id {
                    let s = snapshots::record(db, uid, id)?;
                    if s.root != *root
                        || s.purpose != kind
                        || s.source.run.as_deref() != Some(run)
                        || s.source.order_id.as_deref() != claim["order_id"].as_str()
                        || s.source.order_version != claim["order_version"].as_u64()
                        || s.parents != [field(claim, "input")?]
                    {
                        return conflict("snapshot_delivery_mismatch");
                    }
                }
            }
            reply["snapshot_id"] = json!(output);
            reply["artifact_id"] = json!(artifact);
            if seal["paths"].to_string().len() <= 32768 {
                reply["_changed_paths"] = seal["paths"].clone();
            }
            db.execute(
                "UPDATE work_runs SET result=? WHERE id=?",
                params![reply.to_string(), run],
            )?;
            db.execute(
                "UPDATE snapshot_runs SET phase='captured',output=?,artifact=? WHERE run=?",
                params![output, artifact, run],
            )?;
        }
        RunOp::Keep(reason) if matches!(phase, "claimed" | "prepared" | "sealed" | "captured") => {
            keep(db, run, &reason)?
        }
        RunOp::Clean if phase == "finished" => {
            db.execute(
                "UPDATE snapshot_runs SET phase='cleaned' WHERE run=?",
                [run],
            )?;
        }
        _ => return conflict("invalid_snapshot_run_phase"),
    }
    inspect(db, uid, run)
}

// A false result is terminal for the attempt, unlike missing capture proof.
// Issue locks can change while a member is running. Keep the old candidate
// for inspection and let Finish release the global seat in the same commit.
pub(super) fn delivery_is_current(
    db: &Connection,
    p: &ProjectRecord,
    o: &mut Order,
    run: &str,
    reply: &Value,
) -> Result<bool> {
    let uid = knowledge::uid(db, &p.name)?;
    let row = inspect(db, &uid, run)?;
    if row["phase"] == "blocked" && reply["action"] == "wait" {
        o.snapshot_base = Some(field(&row["claim"], "base")?.into());
        return Ok(true);
    }
    if row["phase"] == "retained" && reply["error"].is_string() {
        return Ok(true);
    }
    if row["phase"] != "captured"
        || row["claim"]["order_id"] != o.id
        || row["output"] != reply["snapshot_id"]
        || row["artifact"] != reply["artifact_id"]
    {
        return conflict("snapshot_capture_required");
    }
    o.snapshot_id = Some(field(&row, "output")?.into());
    o.snapshot_base = Some(field(&row["claim"], "base")?.into());
    o.artifact_id = row["artifact"].as_str().map(String::from);
    // A parent's pending flag coalesces notifications from completing
    // children. Those notifications do not revise its assignment.
    Ok((o.parent.is_none() && o.pending) || row["claim"]["order_version"] == o.version)
}

pub(super) fn finish(db: &Connection, run: &str, res: &mut Value) -> Result<()> {
    if db.query_row(
        "SELECT phase='blocked' FROM snapshot_runs WHERE run=?",
        [run],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let ok = res.get("error").is_none();
    db.execute(
        "UPDATE snapshot_runs SET phase=?,reason=coalesce(reason,?) WHERE run=?",
        params![
            if ok { "finished" } else { "retained" },
            res["error"].as_str(),
            run
        ],
    )?;
    if ok {
        let (output, artifact): (String, Option<String>) = db.query_row(
            "SELECT output,artifact FROM snapshot_runs WHERE run=?",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        res["snapshot_id"] = json!(output);
        res["artifact_id"] = json!(artifact);
        checkpoint::retire(db, run, None)?;
        checkpoint::release_restored(db, run)?;
    }
    Ok(())
}

pub(super) fn interrupt(db: &mut Connection) -> Result<()> {
    let tx = db.transaction()?;
    let runs = {
        let mut st =
            tx.prepare("SELECT run FROM snapshot_runs WHERE phase IN ('claimed','prepared')")?;
        let ids = st
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        ids
    };
    for run in runs {
        keep(
            &tx,
            &run,
            "interrupted before workspace seal; inspect retained files",
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn pending(db: &Connection, mut rows: Vec<Value>) -> Result<Value> {
    for job in &mut rows {
        if let Some(group) = db
            .query_row(
                "SELECT host_group FROM order_attempts WHERE run=?1 AND host_group IS NOT NULL
                 UNION ALL SELECT e.host->>'_group' FROM run_environments e JOIN meeting_runs m ON m.run=e.run
                 WHERE m.run=?1 AND e.host->>'_group' IS NOT NULL",
                [field(job, "run")?],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            job["host_group"] = json!(group);
        }
        if let Some(claim) = db
            .query_row(
                "SELECT claim FROM snapshot_runs WHERE run=?",
                [field(job, "run")?],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            job["snapshot"] = decode(claim)?;
        }
    }
    let mut st=db.prepare("SELECT run,project,claim FROM snapshot_runs s JOIN work_runs w ON w.id=s.run WHERE phase='finished'")?;
    for item in st.query_map([], |r| {
        Ok(
            json!({"run":r.get::<_,String>(0)?,"project":r.get::<_,String>(1)?,
        "snapshot":stored_json(r.get(2)?)?,"cleanup":true}),
        )
    })? {
        rows.push(item?);
    }
    Ok(json!(rows))
}
