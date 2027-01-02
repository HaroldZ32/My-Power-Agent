//! The formal head moves only in the same transaction as the user's receipt.
//! A restore appends a new revision. It cannot confer approval on an import.
use super::*;
use crate::snapshot::VersionProof;

pub(in crate::store) fn initialize_versions(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "snapshot_versions")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE snapshot_versions(
         uid TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>1),
         snapshot_id TEXT NOT NULL,receipt TEXT NOT NULL,PRIMARY KEY(uid,revision),
         FOREIGN KEY(uid,snapshot_id) REFERENCES snapshots(uid,id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::VERSION_WRITER; 2],
    )?;
    tx.commit()
}

pub(super) fn delegate(b: &mut Board, row: &Value, output: &str) -> Result<String> {
    let plan = &row["plan"];
    let id = field(row, "id")?;
    let verifier = field(plan, "verifier")?;
    // The accepted conflict orders may have been reassigned since planning.
    let authors = inspection::authors(plan, &row["resolutions"]);
    let independent = inspection::independent(plan, &authors, verifier);
    if plan["require_independent"] == true && !independent {
        return conflict("independent_verification_required");
    }
    let order = b.create(
        field(plan, "leader")?,
        &json!({
            "parent":plan["target"],"owner":plan["verifier"],"scope":format!("verify-{id}"),
            "outcome":"Verify the combined snapshot and report test results.",
            "acceptance":plan["checks"]
        }),
    )?;
    let i = b.index(&order)?;
    b.orders[i].snapshot_base = Some(output.into());
    b.orders[i].integration_check = Some(json!({"target":plan["target"],"composition":id,
        "snapshot_id":output,"revision":plan["revision"],"verifier":verifier,
        "independent":independent,"authors":authors}));
    Ok(order)
}

// No evidence or candidate supplied by the caller can substitute for this
// order, its sealed Run, or the review of that exact delivery.
pub(super) fn verify(
    db: &Connection,
    uid: &str,
    b: &Board,
    o: &Order,
    leader_run: &Value,
    preflight: Option<&Value>,
) -> Result<Value> {
    let missing = || Error::Conflict("integration_verification_required".into());
    let group = o.integration.as_ref().ok_or_else(missing)?;
    let id = group["check_id"].as_str().ok_or_else(missing)?;
    let check = &b.orders[b.index(id)?];
    let input = field(group, "snapshot_id")?;
    let ctx = check.integration_check.as_ref().ok_or_else(missing)?;
    if ctx["passed"] != true
        || (o.require_independent && ctx["independent"] != true)
        || ctx.get("verifier").is_some_and(|v| v != &check.owner)
        || !check.owner_verified
        || ctx["snapshot_id"] != input
        || ctx["composition"] != group["id"]
        || ctx["target"] != o.id
        || ctx["revision"] != group["revision"]
        || check.parent.as_ref() != Some(&o.id)
        || check.owner == o.owner
        || !b.seats.contains_key(&check.owner)
        || !check.write_paths.is_empty()
    {
        return Err(missing());
    }
    let member = composition::member(db, uid, check)?;
    let run = field(&member, "run")?;
    // A user may also accept a check while the Leader is running. The
    // Leader must still have seen the exact evidence on this invocation.
    let seen = &leader_run["claim"]["reviews"][id];
    if (seen["run"] != run
        || seen["snapshot_id"] != member["snapshot_id"]
        || seen["version"]
            .as_u64()
            .is_none_or(|v| v != check.version && v.checked_add(1) != Some(check.version)))
        && !inspection::reopened(db, field(leader_run, "run")?, check, preflight)?
    {
        return conflict("stale_child_review");
    }
    let record = runs::inspect(db, uid, run)?;
    let candidate = snapshots::record(db, uid, input)?;
    let result = snapshots::record(db, uid, field(&member, "snapshot_id")?)?;
    let passed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_runs WHERE id=?
        AND json_extract(result,'$.passed')=1 AND json_extract(result,'$.evidence')=?)",
        params![run, check.result],
        |r| r.get(0),
    )?;
    if !passed
        || candidate.purpose != "integration"
        || candidate.source.evidence["composition"] != group["id"]
        || record["claim"]["input"] != input
        || record["claim"]["base"] != input
        || record["claim"]["revision"] != ctx["revision"]
        || record["claim"]["write_paths"] != json!([])
        || record["seal"]["root"] != candidate.root
        || result.parents != [input]
        || result.root != candidate.root
        || record["output"] != result.id
    {
        return Err(missing());
    }
    let mut proof = json!({"order_id":id,"version":check.version,"owner":check.owner,"run":run,
        "snapshot_id":input,"root":candidate.root,"checks":check.acceptance,"passed":true,
        "evidence":check.result,"artifact_id":check.artifact_id});
    // Old pending approvals retain exactly their old proof and no new authority.
    if ctx["independent"].is_boolean() {
        proof["independent"] = ctx["independent"].clone();
        proof["authors"] = ctx["authors"].clone();
        proof["verifier_identity"] = json!(b.owner_identity(check));
    }
    Ok(proof)
}

pub(super) fn head(db: &Connection, uid: &str) -> Result<Value> {
    Ok(db.query_row(
        "SELECT p.head,p.revision,s.root,v.receipt->>'local_only' FROM snapshot_projects p
        LEFT JOIN snapshots s ON s.uid=p.uid AND s.id=p.head
        LEFT JOIN snapshot_versions v ON v.uid=p.uid AND v.revision=p.revision AND v.snapshot_id=p.head
        WHERE p.uid=?",
        [uid],
        |r| {
            let mut head = json!({"snapshot_id":r.get::<_,String>(0)?,"revision":r.get::<_,i64>(1)?,
                "root":r.get::<_,Option<String>>(2)?});
            if r.get::<_,Option<bool>>(3)? == Some(true) {
                head["local_only"] = json!(true);
            }
            Ok(head)
        },
    )?)
}

fn revision(r: &Value, key: &str) -> Result<i64> {
    integer(r.get(key), 1, i64::MAX, "invalid_revision")
}

pub(super) fn get(db: &Connection, uid: &str, revision: i64) -> Result<Value> {
    if revision == 1 {
        let id: String = db.query_row(
            "SELECT baseline FROM snapshot_projects WHERE uid=?",
            [uid],
            |r| r.get(0),
        )?;
        let baseline = snapshots::record(db, uid, &id)?;
        return Ok(
            json!({"uid":uid,"revision":1,"action":"baseline","snapshot_id":id,
            "root":baseline.root,"created_ms":baseline.created_ms}),
        );
    }
    db.query_row(
        "SELECT receipt FROM snapshot_versions WHERE uid=? AND revision=?
        AND json_extract(receipt,'$.snapshot_id')=snapshot_id
        AND json_extract(receipt,'$.uid')=uid AND json_extract(receipt,'$.revision')=revision",
        params![uid, revision],
        |r| stored_json(r.get(0)?),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound("version_not_found".into()))
}

pub(super) fn read(db: &Connection, uid: &str, r: &Value) -> Result<Value> {
    match field(r, "action")? {
        "version.get" => get(db, uid, revision(r, "revision")?),
        "version.list" => {
            let max = revision(&head(db, uid)?, "revision")?;
            let until = if r.get("before").is_some() {
                (revision(r, "before")? - 1).min(max)
            } else {
                max
            };
            let mut items = Vec::new();
            for n in (1.max(until - 49)..=until).rev() {
                let receipt = get(db, uid, n)?;
                items.push(json!({"revision":n,"action":receipt["action"],"snapshot_id":receipt["snapshot_id"],
                    "root":receipt["root"],"approved_revision":receipt["approved_revision"],"created_ms":receipt["created_ms"]}));
            }
            Ok(json!({"items":items,"next":(until>50).then_some(until-49)}))
        }
        _ => invalid("invalid_version_request"),
    }
}

pub(super) fn side(db: &Connection, uid: &str, plan: &Value) -> Result<Value> {
    let current = get(db, uid, revision(plan, "revision")?)?;
    let source = if let Some(n) = current["approved_revision"].as_i64() {
        get(db, uid, n)?
    } else {
        current.clone()
    };
    Ok(
        json!({"snapshot_id":current["snapshot_id"],"revision":current["revision"],
          "order_id":source["order_id"],"version":source["order_version"],
          "outcome":source["outcome"].as_str().unwrap_or("Current project version")}),
    )
}

// A frozen output records the Leader's run. The version selected for
// promotion is the integration the verifier mounted. These have distinct
// identities even when the output is an exact, read-only copy.
pub(super) fn snapshot_link(
    db: &Connection,
    uid: &str,
    p: &ProjectRecord,
    b: &Board,
    o: &Order,
) -> Result<Option<Value>> {
    let (Some(g), Some(output), Some(run)) = (&o.integration, &o.snapshot_id, &o.delivery_run)
    else {
        return Ok(None);
    };
    if g["state"] != "ready" || !g["verification"].is_object() {
        return Ok(None);
    }
    let checked = || -> Result<Value> {
        let proof = verified_delivery(db, uid, p, b, o)?;
        let frozen = snapshots::record(db, uid, output)?;
        let candidate = field(&proof, "snapshot_id")?;
        if frozen.source.run.as_ref() != Some(run)
            || frozen.parents != [candidate]
            || proof["root"] != frozen.root
        {
            return conflict("integration_delivery_mismatch");
        }
        Ok(json!({"snapshot":candidate,"same_tree_as_output":true,"root":frozen.root}))
    };
    match checked() {
        Ok(link) => Ok(Some(link)),
        Err(e @ Error::Storage(_)) => Err(e),
        // Unavailable, stale or unproved data must never turn into a match.
        Err(_) => Ok(None),
    }
}

fn verified_delivery(
    db: &Connection,
    uid: &str,
    p: &ProjectRecord,
    b: &Board,
    o: &Order,
) -> Result<Value> {
    if o.parent.is_some()
        || !b.leader(&o.owner)
        || o.state != "SUBMITTED"
        || o.run.is_some()
        || !b.blockers(o, p).is_empty()
        || b.orders.iter().any(|c| {
            c.parent.as_ref() == Some(&o.id)
                && (!matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED") || !c.issues.is_empty())
        })
    {
        return conflict("stale_goal_approval");
    }
    composition::check_input(db, uid, b, o)?;
    let g = o
        .integration
        .as_ref()
        .ok_or_else(|| Error::Conflict("requires_integration".into()))?;
    let run = o
        .delivery_run
        .as_deref()
        .ok_or_else(|| Error::Conflict("missing_goal_run".into()))?;
    let delivery = runs::inspect(db, uid, run)?;
    let proof = verify(db, uid, b, o, &delivery, None)?;
    if g["kind"] != "goal" || g["submission_version"] != o.version || g["verification"] != proof {
        return conflict("stale_integration_proof");
    }
    let valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM work_runs
        WHERE id=? AND project=? AND owner=? AND order_id=? AND ended_ms IS NOT NULL
        AND json_extract(result,'$.integration_id')=? AND json_extract(result,'$.action')='submit')",
         params![run,p.name,o.owner,o.id,field(g,"id")?],|r|r.get(0))?;
    if !valid
        || !matches!(delivery["phase"].as_str(), Some("finished" | "cleaned"))
        || delivery["claim"]["input"] != g["snapshot_id"]
        || delivery["seal"]["root"] != proof["root"]
        || delivery["output"] != json!(o.snapshot_id)
    {
        return conflict("integration_delivery_mismatch");
    }
    Ok(proof)
}

fn approval(db: &Connection, uid: &str, p: &ProjectRecord, b: &Board, r: &Value) -> Result<Value> {
    let o = &b.orders[b.index(field(r, "id")?)?];
    b.require_input(o)?;
    if o.version != r["order_version"] {
        return conflict("stale_goal_approval");
    }
    let proof = verified_delivery(db, uid, p, b, o)?;
    let g = o
        .integration
        .as_ref()
        .ok_or_else(|| Error::Conflict("requires_integration".into()))?;
    if g["id"] != field(r, "integration_id")?
        || g["snapshot_id"] != field(r, "snapshot_id")?
        || g["revision"] != r["revision"]
        || field(r, "verification_run")? != proof["run"]
    {
        return conflict("stale_integration_proof");
    }
    Ok(
        json!({"order_id":o.id,"order_version":o.version,"outcome":o.outcome,"acceptance":o.acceptance,
        "leader":o.owner,"delivery_run":o.delivery_run,"evidence":o.result,"integration_id":g["id"],"verification":proof}),
    )
}

pub(super) fn execute(
    db: &Connection,
    project: &str,
    uid: &str,
    r: &Value,
    proof: Option<&VersionProof>,
) -> Result<ControlOutcome> {
    let key = name(r.get("request_id"), "missing_request_id")?;
    validate_request_id(key)?;
    if r.to_string().len() > 65536 || key.starts_with("internal:") {
        return invalid("invalid_version_request");
    }
    if field(r, "expected_instance")? != uid {
        return conflict("stale_project_instance");
    }
    if let Some(receipt) = replay(db, project, "0", key, r)? {
        return Ok(ControlOutcome::plain(if proof.is_some() {
            receipt
        } else {
            json!({"replay":receipt})
        }));
    }
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut b = Board::load(db, &p)?;
    if p.snapshot_id.is_none()
        || p.status != "active"
        || !b.enabled
        || migration_pending(db, project)?
    {
        return conflict("requires_active_snapshot_project");
    }
    if b.version != r["version"] {
        return conflict("stale_work_version");
    }
    let current = head(db, uid)?;
    let rev = revision(r, "revision")?;
    if current["revision"] != rev {
        return conflict("stale_project_version");
    }
    let next = rev
        .checked_add(1)
        .ok_or_else(|| Error::Conflict("version_limit".into()))?;
    let from = field(&current, "snapshot_id")?;
    let to = field(r, "snapshot_id")?;
    let note = field(r, "note")?;
    let mut receipt = match field(r, "action")? {
        "version.promote" => {
            let mut approved = approval(db, uid, &p, &b, r)?;
            if let Some(input) = delivery::drift::input(db, uid, field(r, "id")?)? {
                approved["external_input"] = input;
            }
            if get(db, uid, rev)?["local_only"] == true
                || b.orders[b.index(field(r, "id")?)?]
                    .dispatch_scope
                    .as_ref()
                    .is_some_and(|scope| scope.local_only)
            {
                approved["local_only"] = json!(true);
            }
            approved["approved_revision"] = json!(next);
            approved
        }
        "version.restore" => {
            let target = revision(r, "target_revision")?;
            let old = get(db, uid, target)?;
            if target >= rev
                || old["snapshot_id"] != to
                || old["root"] != snapshots::record(db, uid, to)?.root
            {
                return conflict("invalid_restore_target");
            }
            let mut restored =
                json!({"target_revision":target,"approved_revision":old["approved_revision"]});
            if old["local_only"] == true {
                restored["local_only"] = json!(true);
            }
            restored
        }
        _ => return invalid("invalid_version_request"),
    };
    let Some(proof) = proof else {
        return Ok(ControlOutcome::plain(json!({"from":from,"to":to})));
    };
    if proof.from != from
        || proof.to != to
        || proof.from_root != current["root"]
        || snapshots::record(db, uid, to)?.root != proof.to_root
    {
        return conflict("version_tree_changed");
    }
    if r["action"] == "version.promote" {
        execution_scope::check_diff(&b.orders[b.index(field(r, "id")?)?], &proof.paths)?;
    }
    if db.execute(
        "UPDATE snapshot_projects SET head=?,revision=? WHERE uid=? AND head=? AND revision=?",
        params![to, next, uid, from, rev],
    )? != 1
    {
        return conflict("stale_project_version");
    }
    if r["action"] == "version.promote" {
        let i = b.index(field(r, "id")?)?;
        let o = &mut b.orders[i];
        o.version += 1;
        o.note = note.into();
        o.state = "ACCEPTED".into();
        if let Some(g) = &mut o.integration {
            g["promoted_revision"] = json!(next);
        }
    }
    composition::invalidate(db, &p, &mut b)?;
    let paths = json!(proof.paths);
    let summary = (paths.to_string().len() <= 32768).then_some(paths);
    knowledge::review_paths(
        db,
        uid,
        summary.as_ref().map(Value::to_string),
        "project_version_changed",
        &format!("version:{next}"),
    )?;
    b.version += 1;
    b.save(db, project)?;
    snapshots::pin(db, uid, to, "version", &next.to_string())?;
    let common = json!({"action":r["action"],"request_id":key,"uid":uid,"revision":next,"previous":current,"snapshot_id":to,
        "root":proof.to_root,"changed_paths":summary,"changed_count":proof.paths.len(),"actor":"0","note":note,
        "version":b.version,"created_ms":now_ms()});
    receipt
        .as_object_mut()
        .unwrap()
        .extend(common.as_object().unwrap().clone());
    db.execute(
        "INSERT INTO snapshot_versions VALUES(?,?,?,?)",
        params![uid, next, to, receipt.to_string()],
    )?;
    log(db, project, "0", key, r, &receipt)?;
    Ok(changed(project, receipt))
}

// Return the original approval, including when a later restore selected it.
// A baseline or arbitrary stored snapshot has no such authority.
pub(super) fn approved(db: &Connection, uid: &str, r: &Value) -> Result<Value> {
    let v = get(db, uid, revision(r, "revision")?)?;
    let rev = v["approved_revision"]
        .as_i64()
        .ok_or_else(|| Error::Conflict("unapproved_version".into()))?;
    let original = get(db, uid, rev)?;
    let id = field(r, "snapshot_id")?;
    let snap = snapshots::record(db, uid, id)?;
    if original["action"] != "version.promote"
        || original["actor"] != "0"
        || original["approved_revision"] != rev
        || original["snapshot_id"] != id
        || v["snapshot_id"] != id
        || v["root"] != snap.root
        || original["root"] != snap.root
        || original["verification"]["snapshot_id"] != id
        || original["verification"]["root"] != snap.root
        || original["verification"]["passed"] != true
        || snap.purpose != "integration"
    {
        return conflict("unapproved_version");
    }
    Ok(original)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_and_previous_resolvers_cannot_independently_verify_a_composition() {
        let mut b = Board::default();
        for verifier in ["63", "64"] {
            let row = json!({"id":"composition",
                "plan":{"leader":"61", "members":[{"owner":"62"}], "resolver":"62",
                    "verifier":verifier,"require_independent":true},
                "resolutions":[{"owner":"63","prior_authors":["64"]}]});
            assert_eq!(
                inspection::authors(&row["plan"], &row["resolutions"]),
                ["62", "63", "64"].into_iter().collect()
            );
            let error = delegate(&mut b, &row, "composed").unwrap_err();
            assert_eq!(error.code(), "independent_verification_required");
            assert!(b.orders.is_empty());
        }
    }
}
