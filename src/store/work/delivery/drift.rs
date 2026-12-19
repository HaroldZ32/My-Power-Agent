//! Identity and provenance of external inputs. They never act as accepted
//! member deliveries or advance a project's head on their own.
use super::*;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "delivery_integrations")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE delivery_integrations(
        uid TEXT NOT NULL,goal TEXT NOT NULL,delivery_id TEXT NOT NULL,
        external_id TEXT NOT NULL,proof TEXT NOT NULL,PRIMARY KEY(uid,goal),
        FOREIGN KEY(uid,delivery_id) REFERENCES delivery_orders(uid,id),
        FOREIGN KEY(uid,external_id) REFERENCES snapshots(uid,id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::DRIFT_WRITER; 2],
    )?;
    tx.commit()
}

fn evidence(db: &Connection, uid: &str, o: &Value, id: &str) -> Result<Value> {
    let s = snapshots::record(db, uid, id)?;
    let mut plan = s.source.evidence;
    let map = s
        .source
        .external
        .ok_or_else(|| Error::Conflict("invalid_external_input".into()))?;
    if s.purpose != "external"
        || s.parents != [field(&o["baseline"], "snapshot_id")?]
        || plan["delivery_id"] != o["id"]
        || plan["operation_id"] != o["operation_id"]
        || plan["base"] != o["baseline"]["snapshot_id"]
        || plan["base_commit"] != o["baseline"]["commit"]
        || plan["commit"] == plan["base_commit"]
        || plan["base_ref"] != o["destination"]["base_ref"]
        || plan["repository"] != o["destination"]["repository"]
        || plan["root"] != s.root
        || map.kind != "git_delivery"
        || map.identity != plan["repository_id"]
        || map.path != plan["repository"]
        || map.version != plan["commit"]
    {
        return conflict("invalid_external_input");
    }
    plan["snapshot_id"] = json!(id);
    Ok(plan)
}

pub(super) fn inspect(
    db: &Connection,
    p: &ProjectRecord,
    uid: &str,
    r: &Value,
    automatic: bool,
    snapshot: Option<&str>,
) -> Result<ControlOutcome> {
    let key = if !automatic && r["action"] == "delivery.capture" {
        let k = field(r, "request_id")?;
        validate_request_id(k)?;
        if k.starts_with("internal:") || r.to_string().len() > 65536 {
            return invalid("invalid_delivery_request");
        }
        if let Some(v) = replay(db, &p.name, "0", k, r)? {
            return Ok(ControlOutcome::plain(json!({"replay":v})));
        }
        Some(k)
    } else {
        None
    };
    let mut b = Board::load(db, p)?;
    let mut o = changed_order(db, uid, r)?;
    if !matches!(o["method"].as_str(), Some("git" | "github"))
        || !matches!(
            o["state"].as_str(),
            Some("WAITING_APPROVAL" | "FAILED" | "DRIFTED")
        )
        || o["operation_id"] != r["operation_id"]
    {
        return conflict("invalid_delivery_transition");
    }
    current(db, p, &b, &o)?;
    if automatic {
        if o["state"] != "DRIFTED" {
            return conflict("invalid_delivery_transition");
        }
        steps::grant(db, &o)?;
    } else if key.is_some() && r["version"] != b.version {
        return conflict("stale_work_version");
    }
    let Some(id) = snapshot else {
        return Ok(ControlOutcome::plain(
            json!({"order":o,"version":b.version}),
        ));
    };
    let ext = evidence(db, uid, &o, id)?;
    if automatic
        && (o["observed_commit"] != ext["commit"]
            || o["authorization"]["plan"]["repository_id"] != ext["repository_id"])
    {
        return conflict("delivery_drift_changed");
    }
    o["external"] = ext;
    o["observed_commit"] = o["external"]["commit"].clone();
    o["state"] = json!("DRIFTED");
    o["reason"] = json!("git_baseline_changed");
    save(
        db,
        &mut o,
        if automatic { "system" } else { "0" },
        "external_captured",
    )?;
    if let Some(key) = key {
        b.version += 1;
        b.save(db, &p.name)?;
        o["version"] = json!(b.version);
        log(db, &p.name, "0", key, r, &o)?;
    }
    Ok(changed(&p.name, o))
}

// A separate, explicit user decision identifies both sides, including the
// internal revision if the project has advanced since the original grant.
pub(in crate::store::work) fn integrate(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    r: &Value,
) -> Result<Value> {
    crate::delivery::validate_fields(r).map_err(Error::Request)?;
    let uid = knowledge::uid(db, &p.name)?;
    let o = changed_order(db, &uid, r)?;
    if !matches!(o["method"].as_str(), Some("git" | "github"))
        || o["state"] != "DRIFTED"
        || o["operation_id"] != r["operation_id"]
        || o["external"]["snapshot_id"] != field(r, "external_id")?
        || migration_pending(db, &p.name)?
    {
        return conflict("invalid_external_input");
    }
    current(db, p, b, &o)?;
    let ext = evidence(db, &uid, &o, field(r, "external_id")?)?;
    let head = promotion::head(db, &uid)?;
    if ext != o["external"]
        || head["revision"] != r["revision"]
        || head["snapshot_id"] != r["snapshot_id"]
    {
        return conflict("stale_external_input");
    }
    field(r, "checks")?;
    for k in ["verifier", "resolver"] {
        if k == "verifier" || r.get(k).is_some() {
            let member = field(r, k)?;
            if b.leader(member) || !b.seats.contains_key(member) {
                return invalid("invalid_member");
            }
        }
    }
    let id=b.create("0",&json!({
       "scope":format!("reconcile-{}",field(&o,"id")?),
       "outcome":format!("Integrate external commit {} with project revision {}. Preserve independent edits. Review the resolution and the separate verification. No delivery is authorized.",field(&ext,"commit")?,head["revision"]),
       "acceptance":field(r,"acceptance")?,"write_paths":r.get("write_paths").cloned().unwrap_or(json!([]))
    }))?;
    let index = b.index(&id)?;
    b.orders[index].state = "WAITING".into();
    let proof = json!({"delivery_id":o["id"],"operation_id":o["operation_id"],
        "verifier":r["verifier"],"checks_sha256":sha256_hex(field(r,"checks")?),"resolver":r["resolver"],
        "source_revision":o["source"]["revision"],"source_snapshot":o["source"]["snapshot_id"],
        "revision":head["revision"],"head":head["snapshot_id"],"base":ext["base"],
        "base_commit":ext["base_commit"],"commit":ext["commit"],"root":ext["root"],
        "snapshot_id":ext["snapshot_id"]});
    db.execute(
        "INSERT INTO delivery_integrations VALUES(?,?,?,?,?)",
        params![
            uid,
            id,
            field(&o, "id")?,
            field(&ext, "snapshot_id")?,
            proof.to_string()
        ],
    )?;
    let row = composition::external(db, p, b, index, r)?;
    Ok(json!({"goal_id":id,"integration_id":row["id"],"external_input":proof}))
}

pub(in crate::store::work) fn requirements(proof: &Value, options: &Value) -> bool {
    proof["verifier"] == options["verifier"]
        && proof["checks_sha256"] == sha256_hex(options["checks"].as_str().unwrap_or_default())
        && (!proof["resolver"].is_string()
            || !options["resolver"].is_string()
            || options["resolver"] == proof["resolver"])
}

pub(in crate::store::work) fn input(db: &Connection, uid: &str, id: &str) -> Result<Option<Value>> {
    let row=db.query_row("SELECT delivery_id,external_id,proof FROM delivery_integrations WHERE uid=? AND goal=?",
        params![uid,id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,stored_json(r.get(2)?)?))).optional()?;
    let Some((order, external, proof)) = row else {
        return Ok(None);
    };
    let o = load(db, uid, &order)?;
    let ext = evidence(db, uid, &o, &external)?;
    if [
        "delivery_id",
        "operation_id",
        "base",
        "base_commit",
        "commit",
        "root",
        "snapshot_id",
    ]
    .iter()
    .any(|k| proof[*k] != ext[*k])
    {
        return conflict("invalid_external_input");
    }
    Ok(Some(proof))
}

// Ordinary goals can be scheduled again after a head change. External
// goals and their children require an explicit decision on both inputs.
pub(in crate::store::work) fn block_stale(db: &Connection, uid: &str, b: &mut Board) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT d.goal FROM delivery_integrations d
        LEFT JOIN snapshot_projects p USING(uid) WHERE d.uid=? AND
        (p.head IS NOT json_extract(d.proof,'$.head') OR
        p.revision IS NOT json_extract(d.proof,'$.revision'))",
    )?;
    let stale = stmt
        .query_map([uid], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    if !stale.is_empty() {
        for o in &mut b.orders {
            if stale.contains(o.parent.as_ref().unwrap_or(&o.id))
                && !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED")
            {
                o.snapshot_blockers.push("stale_external_input".into());
            }
        }
    }
    Ok(())
}

// A captured upstream commit can become a delivery base only for a version
// promoted from its own verified composition. Old approvals cannot be reused.
pub(super) fn bind(
    db: &Connection,
    uid: &str,
    id: &str,
    base: &mut Value,
    dest: &Value,
    v: &Value,
) -> Result<()> {
    let missing = || Error::Conflict("delivery_baseline_mismatch".into());
    let proof = input(db, uid, field(v, "order_id")?)?.ok_or_else(missing)?;
    let old = load(db, uid, field(&proof, "delivery_id")?)?;
    let ext = evidence(db, uid, &old, field(&proof, "snapshot_id")?)?;
    let row = composition::inspect(db, uid, field(v, "integration_id")?)?;
    if proof != v["external_input"]
        || row["plan"]["members"][0]["external"] != proof
        || row["output"] != v["snapshot_id"]
        || row["state"] != "ready"
        || ["delivery_id", "snapshot_id", "commit"]
            .iter()
            .any(|k| proof[*k] != base[*k])
        || ["repository", "base_ref"]
            .iter()
            .any(|k| dest[*k] != ext[*k])
    {
        return Err(missing());
    }
    snapshots::pin(db, uid, field(base, "snapshot_id")?, "delivery_base", id)?;
    base["root"] = ext["root"].clone();
    base["repository_id"] = ext["repository_id"].clone();
    Ok(())
}
