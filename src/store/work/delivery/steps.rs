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

pub(super) fn grant(o: &Value) -> Result<()> {
    let auth = &o["authorization"];
    if o["revoked"].is_string()
        || auth["actor"] != "0"
        || auth["actions"] != o["actions"]
        || auth["expires_ms"]
            .as_i64()
            .is_none_or(|expiry| expiry <= now_ms())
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

fn inspect(
    db: &Connection,
    p: &ProjectRecord,
    uid: &str,
    r: &Value,
    plan: Option<&Value>,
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
    let Some(key) = key else {
        return Ok(ControlOutcome::plain(
            json!({"id":o["id"],"serial":o["serial"],"source":o["source"],"operation_id":o["operation_id"],
            "leader":o["leader"],"executor":o["executor"],"acceptance":o["acceptance"],
            "actions":o["actions"],"plan":plan,"digest":hash,"version":b.version}),
        ));
    };
    if r["version"] != b.version {
        return conflict("stale_work_version");
    }
    if r["digest"] != hash || r["actions"] != o["actions"] || r["operation_id"] != o["operation_id"]
    {
        return conflict("delivery_preview_changed");
    }
    let approved = json!({"actor":"0","id":mint_random_hex(16)?,"request_id":key,"expires_ms":r["expires_ms"],
        "digest":hash,"plan":plan,"operation_id":o["operation_id"],"leader":o["leader"],"executor":o["executor"],
        "actions":o["actions"],"reviewed_serial":o["serial"],"approved_ms":now_ms()});
    o["authorization"] = approved;
    o["revoked"] = Value::Null;
    grant(&o)?;
    if o["method"] == "git" {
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
    let b = Board::load(db, p)?;
    if let Err(err) = current(db, p, &b, &o).and_then(|_| grant(&o)) {
        if matches!(err, Error::Storage(_)) {
            return Err(err);
        }
        revoke(db, &mut o, "system", err.code(), false)?;
        return Ok(changed(&p.name, o));
    }
    o["attempt"] = json!(o["attempt"].as_u64().unwrap_or(0) + 1);
    o["state"] = json!("PREPARING");
    o["reason"] = Value::Null;
    o["issued"] = Value::Null;
    save(db, &mut o, "system", "claimed")?;
    Ok(changed(&p.name, json!({"delivery":o})))
}

pub(in crate::store::work) fn next(db: &Connection) -> Result<Option<ControlOutcome>> {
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
    ["id", "uid", "operation_id", "attempt", "authorization"]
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
        Event::Inspect { request, plan } => inspect(db, &p, uid, &request, plan.as_ref()),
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
            if let Err(err) = current(db, &p, &b, &o).and_then(|_| grant(&o)) {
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
                Report::Confirmed(result) => {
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
                    if o["method"] == "git" {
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
                        ledger::mapping(db, &o, &o["source"], plan, "commit")?;
                    }
                    o["state"] = json!("SUCCEEDED");
                    o["reason"] = Value::Null;
                    if reconciled {
                        "reconciled"
                    } else {
                        "completed"
                    }
                }
                Report::Drifted(observed) => {
                    if o["state"] != "PREPARING" || o["method"] != "git" || reconciled {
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
                    o["state"] = json!("FAILED");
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
