//! Both participants must have a real, compatible read-only Run. Only
//! immutable observations go into the digest, so stopping the host and
//! collecting its workspace cannot change what the reviewer saw.
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Phase {
    Prepared,
    Captured,
    Finished,
}

impl From<Completion<'_>> for Phase {
    fn from(value: Completion<'_>) -> Self {
        match value {
            Completion::Preflight(_) => Self::Prepared,
            Completion::Final(_) => Self::Captured,
        }
    }
}

pub(super) struct Proof {
    pub row: Value,
    pub digest: String,
    pub result: Value,
}

pub(super) fn member(db: &Connection, b: &Board, pin: &Pin, phase: Phase) -> Result<Proof> {
    let child = &b.orders[b.index(&pin.step)?];
    let version = pin.version.checked_add(1).ok_or_else(unavailable)?;
    if child.owner != pin.actor || child.parent.is_none() {
        return Err(unavailable());
    }
    let proof = load(db, b, &pin.uid, child, &pin.run, phase)?;
    if proof.row["claim"]["order_version"] != version {
        return Err(unavailable());
    }
    Ok(proof)
}

// The snapshot claim orders dependencies by the assignment. The host
// claim records them in board order, so compare each to the actual input.
fn inputs(b: &Board, order: &Order, claim: &Value, snapshot: &Value, finished: bool) -> Result<()> {
    let deps = snapshot["dependencies"]
        .as_array()
        .ok_or_else(unavailable)?;
    let host = claim["dependencies"].as_array().ok_or_else(unavailable)?;
    if deps.len() != order.depends_on.len() || deps.len() != host.len() {
        return Err(unavailable());
    }
    let mut start = field(snapshot, "baseline")?;
    for (id, item) in order.depends_on.iter().zip(deps) {
        let dep = &b.orders[b.index(id)?];
        start = dep.snapshot_id.as_deref().ok_or_else(unavailable)?;
        let expected =
            json!({"id":id,"version":dep.version,"commit":dep.commit,"snapshot_id":start});
        if dep.state != "ACCEPTED"
            || !dep.issues.is_empty()
            || *item != json!({"order_id":id,"version":dep.version,"snapshot_id":start})
            || !host.contains(&expected)
        {
            return Err(unavailable());
        }
    }
    let base = order.snapshot_base.as_deref().unwrap_or(start);
    let input = if order.parent.is_none() && order.integration.is_some() {
        base
    } else {
        order.snapshot_id.as_deref().unwrap_or(base)
    };
    // After submission snapshot_id is the output. The observation digest
    // and immutable snapshot ancestry still pin the original input.
    if snapshot["base"] != base || !finished && snapshot["input"] != input {
        return Err(unavailable());
    }
    Ok(())
}

pub(super) fn load(
    db: &Connection,
    b: &Board,
    uid: &str,
    order: &Order,
    run: &str,
    phase: Phase,
) -> Result<Proof> {
    let finished = phase == Phase::Finished;
    if !order.read_only
        || !order.write_paths.is_empty()
        || !b.blockers_for_status(order, "active").is_empty()
        || b.dispatch.reason(order).is_some()
        || !finished
            && (order.run.as_deref() != Some(run)
                || order.state != "RUNNING"
                || !admission::active_on(db, run, Some(b))?)
    {
        return Err(unavailable());
    }
    let (claim, host, session, protocol, staged) = db.query_row(
        "SELECT e.claim,e.host,e.session,e.mcp_protocol,w.result FROM work_runs w
         JOIN run_environments e ON e.run=w.id
         JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
         JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
         JOIN order_attempts a ON a.run=w.id AND a.uid=i.uid AND a.order_id=w.order_id
            AND a.identity=p.identity AND a.owner=w.owner AND a.input_version=e.claim->>'order_version'
         JOIN snapshot_projects s ON s.uid=i.uid AND s.head=e.claim->>'baseline'
            AND s.revision=e.claim->>'revision'
         WHERE w.id=?1 AND w.owner=?2 AND w.order_id=?3 AND i.uid=?4
            AND e.claim->>'meeting' IS NULL AND (w.ended_ms IS NOT NULL)=?5
            AND (a.ended_ms IS NOT NULL)=?5 AND (w.result IS NULL)=?6
            AND ((?5 AND a.state='completed') OR (NOT ?5 AND a.state IN ('sent','running')))
            AND (a.waiting_for IS NULL OR a.waiting_for='active_command')
            AND e.host IS NOT NULL AND e.session IS NOT NULL AND e.mcp_protocol IS NOT NULL",
        params![run,order.owner,order.id,uid,finished,phase==Phase::Prepared],
        |r| Ok((stored_json(r.get(0)?)?,stored_json(r.get(1)?)?,stored_json(r.get(2)?)?,
            r.get::<_,String>(3)?, r.get::<_,Option<String>>(4)?.map(stored_json).transpose()?))
    ).optional()?.ok_or_else(unavailable)?;
    let seat = json!(b.seats.get(&order.owner).ok_or_else(unavailable)?);
    let expected = runtime(b, &order.owner)?;
    let row = runs::inspect(db, uid, run).map_err(hidden)?;
    let snapshot = &row["claim"];
    let ready = match phase {
        Phase::Prepared => row["phase"] == "prepared",
        Phase::Captured => row["phase"] == "captured",
        Phase::Finished => matches!(row["phase"].as_str(), Some("finished" | "cleaned")),
    };
    if !ready
        || row["identity"].as_str().is_none_or(str::is_empty)
        || claim["owner_identity"].as_str() != b.owner_identity(order)
        || claim["appointment"] != json!(b.appointments.get(&order.owner))
        || claim["acceptance"] != order.acceptance
        || !claim["order_version"].is_u64()
        || claim["required_input_pin"] != json!(b.input_pin(order))
        || claim["dispatch_scope"] != json!(order.dispatch_scope)
        || claim["harness"] != expected["harness"]
        || claim["requested_model"] != expected["model"]
        || claim["requested_effort"] != expected["effort"]
        || claim["source_ref"] != seat["source_ref"]
        || claim["profile_id"] != seat["profile_id"]
        || claim["profile_revision"] != seat["revision"]
        || host["compatible"] != true
        || host["version"].as_str().is_none_or(|v| v.trim().is_empty())
        || !crate::orchestrator::environment::MCP_VERSIONS.contains(&protocol.as_str())
        || session["model"] != expected["model"]
        || matches!(
            session["effort_status"].as_str(),
            Some("mismatch" | "rejected")
        )
        || !expected["effort"].is_null()
            && (session["effort"] != expected["effort"]
                || session["effort_status"] != "verified"
                || !session["sent_effort"].is_null()
                    && session["sent_effort"] != expected["effort"])
        || snapshot["uid"] != uid
        || snapshot["order_id"] != order.id
        || snapshot["write_paths"] != json!([])
        || [
            "order_version",
            "baseline",
            "input",
            "revision",
            "dispatch_scope",
            "reviews",
        ]
        .iter()
        .any(|k| snapshot[*k] != claim[*k])
    {
        return Err(unavailable());
    }
    inputs(b, order, &claim, snapshot, finished)?;
    let digest = sha256_hex(
        &json!([
            "joint-run-v1",
            run,
            claim,
            host,
            session,
            protocol,
            snapshot,
            row["identity"]
        ])
        .to_string(),
    );
    Ok(Proof {
        row,
        digest,
        result: staged.unwrap_or_default(),
    })
}

impl Proof {
    // A staged reply is not a confirmation. Check the original decision,
    // the sealed tree and the published snapshot's provenance together.
    pub(super) fn sealed(&self, db: &Connection, reply: &Value) -> Result<()> {
        let row = &self.row;
        let seal = &row["seal"];
        let claim = &row["claim"];
        let run = field(row, "run")?;
        let uid = field(claim, "uid")?;
        let input = snapshots::record(db, uid, field(claim, "input")?).map_err(hidden)?;
        let output = snapshots::record(db, uid, field(row, "output")?).map_err(hidden)?;
        let evidence = sha256_hex(&json!([reply["evidence"], reply["note"]]).to_string());
        let decision = interaction::decision(db, run)?;
        // At Finish this Run has an accepted intention. A later review
        // additionally needs the completed receipt for this exact child.
        let (request_id, receipt) = db
            .query_row(
                "SELECT request_id,receipt FROM work_interactions WHERE run=? AND kind='confirm'
             AND ticket=receipt->>'ticket'
             AND run=receipt->>'run' AND receipt->>'submission_mode' IS NULL",
                [run],
                |r| Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?)),
            )
            .optional()?
            .ok_or_else(unavailable)?;
        // Mirror interaction::handle. A bound member's key stays in the
        // ledger, while the Leader's receipt must echo the exact key.
        validate_request_id(&request_id).map_err(hidden)?;
        let public_id = (!bound(db, run)?).then_some(Value::String(request_id));
        if receipt["order_id"] != claim["order_id"]
            || receipt.get("request_id") != public_id.as_ref()
        {
            return Err(unavailable());
        }
        if row["phase"] == "captured" {
            if receipt["status"] != "accepted" || receipt.get("outcome").is_some() {
                return Err(unavailable());
            }
        } else if receipt["status"] != "completed"
            || receipt["order_version"]
                .as_u64()
                .and_then(|v| v.checked_sub(1))
                != claim["order_version"].as_u64()
            || receipt["snapshot_id"] != row["output"]
            || receipt["outcome"]["state"] != "SUBMITTED"
            || receipt["outcome"]["id"] != claim["order_id"]
            || receipt["outcome"]["snapshot_id"] != row["output"]
            || receipt["outcome"].get("error").is_some()
        {
            return Err(unavailable());
        }
        let mut confirmed = decision["result"].clone();
        if !confirmed.is_object() || crate::snapshot::reserved_fields(&confirmed) {
            return Err(unavailable());
        }
        confirmed["snapshot_id"] = row["output"].clone();
        confirmed["artifact_id"] = Value::Null;
        confirmed["_changed_paths"] = json!([]);
        if self.result != *reply
            || decision["confirmed"] != true
            || decision["seal"] != sha256_hex(&seal.to_string())
            || confirmed != *reply
            || seal["identity"] != row["identity"]
            || seal["paths"] != json!([])
            || seal["root"] != input.root
            || !row["artifact"].is_null()
            || !seal["artifact"].is_null()
            || seal["evidence_digest"] != evidence
            || output.root != input.root
            || output.parents != [input.id]
            || output.purpose
                != if reply["action"] == "wait" {
                    "working"
                } else {
                    "candidate"
                }
            || output.source.run.as_deref() != Some(run)
            || output.source.order_id.as_deref() != claim["order_id"].as_str()
            || output.source.order_version != claim["order_version"].as_u64()
            || output.source.evidence != json!({"digest":evidence})
            || output.source.external.is_some()
        {
            return Err(unavailable());
        }
        Ok(())
    }
}
