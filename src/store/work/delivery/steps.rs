//! A technical retry keeps its operation ID. Once issued, an operation can
//! only finish with proof, a definite failure, or a pending reconciliation.
use super::*;

fn digest(o: &Value, plan: &Value, reviewed_serial: &Value) -> String {
    sha256_hex(
        &json!([
            "delivery-v1",
            o["uid"],
            o["id"],
            reviewed_serial,
            o["operation_id"],
            o["source"],
            o["method"],
            o["destination"],
            o["actions"],
            o["baseline"],
            o["acceptance"],
            o["leader"],
            o["executor"],
            plan
        ])
        .to_string(),
    )
}

pub(super) fn grant(db: &Connection, o: &Value) -> Result<()> {
    if let Some(id) = o["authorization"].get("device_id") {
        cards::live_grant(db, field(o, "uid")?, id)?;
    }
    if o["authorization"]["expires_ms"]
        .as_i64()
        .is_none_or(|expiry| expiry <= now_ms())
    {
        return conflict("delivery_not_authorized");
    }
    approval(o)
}

// A past approval can attest to a completed action after its expiry.
// Executing or retrying the action always requires a live grant.
pub(super) fn approval(o: &Value) -> Result<()> {
    let auth = &o["authorization"];
    if o["method"] == "github" {
        let plan = &auth["plan"];
        let expected = if o["pr_operation_id"].is_string() {
            if plan["pr_operation_id"] != o["pr_operation_id"] || !plan["pull_request"].is_object()
            {
                return conflict("delivery_not_authorized");
            }
            json!(["create_branch", "push", "open_pr"])
        } else {
            json!(["create_branch", "push"])
        };
        if o["actions"] != expected
            || auth["actions"] != plan["required_actions"]
            || plan["operation_id"] != o["operation_id"]
            || !matches!(o["step"].as_str(), Some("push" | "open_pr"))
            || (o["step"] == "open_pr" && !o["pr_operation_id"].is_string())
        {
            return conflict("delivery_not_authorized");
        }
    }
    if o["revoked"].is_string()
        || auth["actor"] != "0"
        || (auth["actions"] != o["actions"]
            && !(o["method"] == "github"
                && o["step"] == "open_pr"
                && auth["actions"] == json!(["open_pr"])))
        || auth["leader"] != o["leader"]
        || auth["executor"] != o["executor"]
        || auth["operation_id"] != o["operation_id"]
        || !auth["plan"].is_object()
        || !auth["reviewed_serial"].is_u64()
        || auth["digest"] != digest(o, &auth["plan"], &auth["reviewed_serial"])
    {
        return conflict("delivery_not_authorized");
    }
    Ok(())
}

pub(in crate::store::work) fn remaining_actions(o: &Value) -> Value {
    if o["method"] == "github" && o["step"] == "open_pr" {
        json!(["open_pr"])
    } else {
        o["actions"].clone()
    }
}

pub(super) fn inspect(
    db: &Connection,
    p: &ProjectRecord,
    uid: &str,
    r: &Value,
    plan: Option<&Value>,
    device: Option<&str>,
) -> Result<ControlOutcome> {
    let action = field(r, "action")?;
    if !matches!(action, "delivery.authorize" | "delivery.preview") {
        let o = load(db, uid, field(r, "id")?)?;
        return Ok(ControlOutcome::plain(json!({"order":o})));
    }
    let key = if action == "delivery.authorize" {
        let key = field(r, "request_id")?;
        validate_request_id(key)?;
        if key.starts_with("internal:") || r.to_string().len() > 65536 {
            return invalid("invalid_delivery_request");
        }
        if let Some(previous) = replay(db, &p.name, "0", key, r)? {
            return Ok(ControlOutcome::plain(json!({"replay":previous})));
        }
        Some(key)
    } else {
        None
    };
    let mut b = Board::load(db, p)?;
    let mut o = changed_order(db, uid, r)?;
    if !matches!(
        o["state"].as_str(),
        Some("WAITING_APPROVAL" | "REVOKED" | "FAILED")
    ) {
        return conflict("invalid_delivery_transition");
    }
    current(db, p, &b, &o)?;
    let Some(plan) = plan else {
        return Ok(ControlOutcome::plain(json!({"order":o})));
    };
    let hash = digest(&o, plan, &o["serial"]);
    let actions = remaining_actions(&o);
    let Some(key) = key else {
        return Ok(ControlOutcome::plain(
            json!({"id":o["id"],"serial":o["serial"],"source":o["source"],"operation_id":o["operation_id"],
            "leader":o["leader"],"executor":o["executor"],"acceptance":o["acceptance"],
            "actions":actions,"plan":plan,"digest":hash,"version":b.version}),
        ));
    };
    if r["version"] != b.version {
        return conflict("stale_work_version");
    }
    if r["digest"] != hash || r["actions"] != actions || r["operation_id"] != o["operation_id"] {
        return conflict("delivery_preview_changed");
    }
    let approved = json!({"actor":"0","id":mint_random_hex(16)?,"request_id":key,"expires_ms":r["expires_ms"],
        "digest":hash,"plan":plan,"operation_id":o["operation_id"],"leader":o["leader"],"executor":o["executor"],
        "actions":actions,"reviewed_serial":o["serial"],"approved_ms":now_ms()});
    o["authorization"] = approved;
    if let Some(id) = device {
        o["authorization"]["device_id"] = json!(id);
    }
    o["revoked"] = Value::Null;
    grant(db, &o)?;
    if matches!(o["method"].as_str(), Some("git" | "github")) {
        ledger::mapping(db, &o, &o["baseline"], plan, "base_commit")?;
    }
    o["state"] = json!("QUEUED");
    save(db, &mut o, "0", "authorized")?;
    b.version += 1;
    b.save(db, &p.name)?;
    o["version"] = json!(b.version);
    log(db, &p.name, "0", key, r, &o)?;
    Ok(changed(&p.name, json!({"authorized":o})))
}

fn claim(db: &Connection, p: &ProjectRecord, mut o: Value) -> Result<ControlOutcome> {
    if o["state"] != "QUEUED" {
        return Ok(ControlOutcome::plain(o));
    }
    // Manual execution and the scheduler share this boundary. A request
    // submitted before a pause may still be queued behind it in the actor.
    if crate::storage::maintenance::blocked(db)? {
        return conflict("maintenance_active");
    }
    let b = Board::load(db, p)?;
    if let Err(err) = current(db, p, &b, &o).and_then(|_| grant(db, &o)) {
        if matches!(err, Error::Storage(_)) {
            return Err(err);
        }
        revoke(db, &mut o, "system", err.code(), false)?;
        return Ok(changed(&p.name, o));
    }
    o["attempt"] = json!(o["attempt"].as_u64().unwrap_or(0) + 1);
    if o["method"] == "github" {
        o["step_attempt"] = json!(o["step_attempt"].as_u64().unwrap_or_default() + 1);
    }
    o["state"] = json!("PREPARING");
    o["reason"] = Value::Null;
    o["issued"] = Value::Null;
    save(db, &mut o, "system", "claimed")?;
    Ok(changed(&p.name, json!({"delivery":o})))
}

pub(in crate::store::work) fn next(db: &Connection) -> Result<Option<ControlOutcome>> {
    // Only the project switch can schedule a previously approved
    // delivery. A goal grant cannot start even its preparation step.
    let item = db
        .query_row(
            "SELECT i.project,o.body FROM delivery_orders o JOIN project_instances i USING(uid)
        JOIN projects p ON p.name=i.project JOIN work_boards b ON b.project=i.project
        WHERE o.state='QUEUED' AND p.status='active' AND json_extract(b.body,'$.automatic')
        ORDER BY o.created_ms,o.rowid LIMIT 1",
            [],
            |r| Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?)),
        )
        .optional()?;
    let Some((project, o)) = item else {
        return Ok(None);
    };
    let p = Store::query_project(db, &project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    Ok(Some(claim(db, &p, o)?))
}

fn same_attempt(o: &Value, prior: &Value) -> bool {
    [
        "id",
        "uid",
        "operation_id",
        "attempt",
        "authorization",
        "step",
        "step_attempt",
        "pr_operation_id",
    ]
    .iter()
    .all(|k| o[*k] == prior[*k])
}

pub(in crate::store::work) fn execute(
    db: &Connection,
    project: &str,
    uid: &str,
    event: Event,
) -> Result<ControlOutcome> {
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    match event {
        Event::Drift {
            request,
            automatic,
            snapshot,
        } => drift::inspect(db, &p, uid, &request, automatic, snapshot.as_deref()),
        Event::Inspect { request, plan } => inspect(db, &p, uid, &request, plan.as_ref(), None),
        Event::CheckLocal {
            reference,
            observed,
        } => {
            if crate::storage::maintenance::blocked(db)? {
                return conflict("maintenance_active");
            }
            let o = load(db, uid, field(&reference, "id")?)?;
            if o["project"] != project
                || o["state"] != "UNCERTAIN"
                || !matches!(o["method"].as_str(), Some("directory" | "archive"))
                || ["method", "operation_id", "serial", "attempt"]
                    .iter()
                    .any(|k| o[*k] != reference[*k])
                || o["cancel_requested"] == true
                || o["revoked"].is_string()
                || !o["issued"]["seal"]["identity"].is_string()
                || o["issued"]["seal"]["plan"] != o["authorization"]["plan"]
                || db
                    .prepare("SELECT 1 FROM project_pauses WHERE uid=?")?
                    .exists([uid])?
            {
                return Ok(ControlOutcome::plain(Value::Null));
            }
            let b = Board::load(db, &p)?;
            current(db, &p, &b, &o)?;
            grant(db, &o)?;
            match observed {
                None => Ok(ControlOutcome::plain(o)),
                Some(seal) if o["issued"]["seal"] != seal => Ok(ControlOutcome::plain(Value::Null)),
                // Second authorization check and receipt are one transaction.
                Some(seal) => execute(
                    db,
                    project,
                    uid,
                    Event::Finish {
                        order: o,
                        report: Report::Confirmed(seal),
                        reconciled: true,
                    },
                ),
            }
        }
        Event::Claim(r) => {
            let o = load(db, uid, field(&r, "id")?)?;
            if o["operation_id"] != r["operation_id"]
                || o["state"] == "QUEUED" && o["serial"] != r["serial"]
            {
                return conflict("stale_delivery");
            }
            claim(db, &p, o)
        }
        Event::Fence { order, seal } => {
            let mut o = load(db, uid, field(&order, "id")?)?;
            if !same_attempt(&o, &order) || o["state"] != "PREPARING" {
                return Ok(ControlOutcome::plain(json!({"stopped":o})));
            }
            let b = Board::load(db, &p)?;
            if let Err(err) = current(db, &p, &b, &o).and_then(|_| grant(db, &o)) {
                if matches!(err, Error::Storage(_)) {
                    return Err(err);
                }
                revoke(db, &mut o, "system", err.code(), false)?;
                return Ok(changed(project, json!({"stopped":o})));
            }
            if let Some(seal) = seal {
                if seal["plan"] != o["authorization"]["plan"] {
                    return conflict("delivery_preview_changed");
                }
                o["state"] = json!("ISSUED");
                o["issued"] = json!({"seal":seal,"time_ms":now_ms()});
                save(db, &mut o, "system", "issued")?;
            }
            Ok(changed(project, json!({"proceed":o})))
        }
        Event::Finish {
            order,
            report,
            reconciled,
        } => {
            let mut o = load(db, uid, field(&order, "id")?)?;
            if !same_attempt(&o, &order)
                || !matches!(
                    o["state"].as_str(),
                    Some("PREPARING" | "ISSUED" | "UNCERTAIN")
                )
            {
                return Ok(ControlOutcome::plain(o));
            }
            let event = match report {
                Report::Confirmed(mut result) => {
                    let pull = result
                        .as_object_mut()
                        .and_then(|obj| obj.remove("pull_request"));
                    if pull.is_some() != (o["step"] == "open_pr") {
                        return conflict("delivery_evidence_mismatch");
                    }
                    if !matches!(o["state"].as_str(), Some("ISSUED" | "UNCERTAIN"))
                        || o["issued"]["seal"] != result
                        || result["plan"] != o["authorization"]["plan"]
                    {
                        return conflict("delivery_evidence_mismatch");
                    }
                    o["receipt"] = json!({"uid":uid,"id":o["id"],"operation_id":o["operation_id"],"attempt":o["attempt"],
                        "revision":o["source"]["revision"],"snapshot_id":o["source"]["snapshot_id"],"root":o["source"]["root"],
                        "method":o["method"],"destination":o["destination"],"digest":result["plan"]["digest"],
                        "entry_count":result["plan"]["entry_count"],"bytes":result["plan"]["bytes"],
                        "identity":result["identity"],"confirmed_ms":now_ms(),"reconciled":reconciled});
                    if matches!(o["method"].as_str(), Some("git" | "github")) {
                        let plan = &result["plan"];
                        for key in [
                            "commit",
                            "base_commit",
                            "target_ref",
                            "base_ref",
                            "tree",
                            "changed_count",
                        ] {
                            o["receipt"][key] = plan[key].clone();
                        }
                        if let Some(pr) = pull {
                            ledger::prior_push(db, &o)?;
                            if pr["operation_id"] != o["pr_operation_id"]
                                || pr["commit"] != plan["commit"]
                                || pr["repository_id"] != plan["repository_id"]
                                || pr["number"].as_u64().is_none_or(|n| n == 0)
                            {
                                return conflict("delivery_evidence_mismatch");
                            }
                            o["receipt"]["pull_request"] = pr;
                        } else {
                            ledger::mapping(db, &o, &o["source"], plan, "commit")?;
                        }
                    }
                    o["state"] = json!("SUCCEEDED");
                    o["reason"] = Value::Null;
                    if o["step"] == "push" && o["pr_operation_id"].is_string() {
                        // Commit the verified push and advance the cursor together.
                        // A concurrent revocation still permits recording evidence.
                        o["updated_ms"] = json!(now_ms());
                        ledger::sync(db, &o)?;
                        o["pushed"] = o["receipt"].take();
                        o["step"] = json!("open_pr");
                        o["step_attempt"] = json!(0);
                        o["issued"] = Value::Null;
                        o["state"] = json!(if o["cancel_requested"] == true {
                            "CANCELLED"
                        } else if o["revoked"].is_string() {
                            "REVOKED"
                        } else {
                            "QUEUED"
                        });
                        save(
                            db,
                            &mut o,
                            "system",
                            if reconciled {
                                "push_reconciled"
                            } else {
                                "pushed"
                            },
                        )?;
                        return Ok(changed(project, o));
                    }
                    if reconciled {
                        "reconciled"
                    } else {
                        "completed"
                    }
                }
                Report::Drifted(observed) => {
                    if o["state"] != "PREPARING"
                        || !matches!(o["method"].as_str(), Some("git" | "github"))
                        || reconciled
                    {
                        return conflict("delivery_evidence_mismatch");
                    }
                    o["state"] = json!("DRIFTED");
                    o["observed_commit"] = json!(observed);
                    o["reason"] = json!("git_baseline_changed");
                    "drifted"
                }
                Report::Failed(reason) => {
                    if o["state"] == "UNCERTAIN" || reconciled {
                        return conflict("reconciliation_required");
                    }
                    o["state"] = json!(if o["cancel_requested"] == true {
                        "CANCELLED"
                    } else if o["revoked"].is_string() {
                        "REVOKED"
                    } else {
                        "FAILED"
                    });
                    o["reason"] = json!(reason);
                    "failed"
                }
                Report::Unknown(reason) => {
                    o["state"] = json!("UNCERTAIN");
                    o["reason"] = json!(reason);
                    "uncertain"
                }
            };
            save(db, &mut o, "system", event)?;
            Ok(changed(project, o))
        }
    }
}

// Read one bounded page of opaque references. Never hand a destination
// path or approval to a startup worker on the strength of this list.
pub(in crate::store::work) fn local_receipts(
    db: &Connection,
    after: i64,
    through: Option<i64>,
) -> Result<ControlOutcome> {
    if crate::storage::maintenance::blocked(db)? {
        return conflict("maintenance_active");
    }
    let through = match through {
        Some(last) => last,
        None => db.query_row(
            "SELECT coalesce(max(rowid),0) FROM delivery_orders",
            [],
            |r| r.get(0),
        )?,
    };
    let mut stmt = db.prepare(
        "SELECT d.rowid, i.project, d.uid, d.id, d.method, d.body->>'operation_id',
                d.body->>'serial', d.body->>'attempt'
         FROM delivery_orders d JOIN project_instances i USING(uid)
         WHERE d.rowid>? AND d.rowid<=? AND d.state='UNCERTAIN'
           AND d.method IN ('directory','archive')
           AND CASE WHEN json_valid(d.body) THEN
             json_type(d.body,'$.operation_id')='text' AND json_type(d.body,'$.serial')='integer'
             AND json_type(d.body,'$.attempt')='integer'
             AND typeof(d.body->>'serial')='integer' AND typeof(d.body->>'attempt')='integer'
           ELSE 0 END
         ORDER BY d.rowid LIMIT 16",
    )?;
    let items = stmt.query_map(params![after,through], |r| Ok(json!({
        "cursor":r.get::<_,i64>(0)?, "project":r.get::<_,String>(1)?, "uid":r.get::<_,String>(2)?,
        "id":r.get::<_,String>(3)?, "method":r.get::<_,String>(4)?,
        "operation_id":r.get::<_,String>(5)?, "serial":r.get::<_,i64>(6)?, "attempt":r.get::<_,i64>(7)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ControlOutcome::plain(
        json!({"through":through,"items":items}),
    ))
}

pub(in crate::store::work) fn recover(db: &mut Connection) -> Result<()> {
    let tx = db.transaction()?;
    let orders = {
        let mut s =
            tx.prepare("SELECT body FROM delivery_orders WHERE state IN ('PREPARING','ISSUED')")?;
        let items = s
            .query_map([], |r| stored_json(r.get(0)?))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        items
    };
    for mut o in orders {
        o["state"] = json!(if o["state"] == "ISSUED" {
            "UNCERTAIN"
        } else {
            "FAILED"
        });
        o["reason"] = json!("delivery_interrupted");
        save(&tx, &mut o, "system", "interrupted")?;
    }
    tx.commit()?;
    Ok(())
}

#[test]
fn local_receipts_resume_from_zero_and_skip_out_of_range_json_integers() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        r#"CREATE TABLE maintenance(phase TEXT);
           INSERT INTO maintenance VALUES('draining');
           CREATE TABLE project_instances(uid TEXT,project TEXT);
           INSERT INTO project_instances VALUES('u','p');
           CREATE TABLE delivery_orders(uid TEXT,id TEXT,method TEXT,state TEXT,body TEXT);
           INSERT INTO delivery_orders VALUES
           ('u','a','directory','UNCERTAIN','{"operation_id":"a","serial":9223372036854775808,"attempt":1}'),
           ('u','b','archive','UNCERTAIN','{"operation_id":"b","serial":1,"attempt":-9223372036854775809}'),
           ('u','c','directory','UNCERTAIN','{"operation_id":"c","serial":7,"attempt":1}');"#,
    )
    .unwrap();
    assert_eq!(
        local_receipts(&db, 0, None).unwrap_err().code(),
        "maintenance_active"
    );
    db.execute("UPDATE maintenance SET phase='released'", [])
        .unwrap();
    let page = local_receipts(&db, 0, None).unwrap().value;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], "c");
    assert_eq!(page["items"][0]["cursor"], page["through"]);
}
