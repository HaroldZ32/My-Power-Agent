use super::*;

fn outcome(o: &Value, action: &Value) -> Value {
    let uncertain = matches!(o["state"].as_str(), Some("UNCERTAIN" | "ISSUED"));
    let confirmed = match action.as_str() {
        Some("publish" | "retry" | "reconcile") => o["state"] == "SUCCEEDED",
        _ => !uncertain && !matches!(o["state"].as_str(), Some("FAILED" | "NOT_ISSUED")),
    };
    let mut out = json!({
        "kind": "delivery",
        "project": o["project"],
        "delivery": o["id"],
        "serial": o["serial"],
        "attempt": o["attempt"],
        "executor": o["executor"],
        "leader": o["leader"],
        "grant_revoked": o["revoked"].is_string(),
        "issued": o["issued"].is_object(),
        "action": action,
        "revision": o["source"]["revision"],
        "method": o["method"],
        "status": o["state"],
        "step": o["step"],
        "pushed": o["pushed"].is_object() || (o["method"] == "github" && o["state"] == "SUCCEEDED"),
        "pr_opened": o["receipt"]["pull_request"].is_object(),
        "confirmed": confirmed,
    });
    if uncertain {
        out["reconcile_required"] = json!(true);
    }
    // The operator sees the destination in the local receipt. The model can
    // identify a standard archive using only already reviewed public fields.
    if matches!(action.as_str(), Some("publish" | "retry" | "reconcile"))
        && matches!(o["method"].as_str(), Some("directory" | "archive"))
        && confirmed
        && o["destination"].as_str().is_some_and(|p| !p.is_empty())
    {
        out["full_path_in_local_receipt"] = json!(true);
    }
    if o["method"] == "archive" && o["state"] == "SUCCEEDED" && confirmed {
        if let (Some(project), Some(revision), Some(path)) = (
            o["project"].as_str(),
            o["source"]["revision"].as_u64(),
            o["destination"].as_str(),
        ) {
            let name = format!("{project}-v{revision}.tar");
            if Path::new(path).file_name().and_then(|n| n.to_str()) == Some(&name) {
                out["archive_file"] = json!(name);
            }
        }
    }
    out
}

fn recorded(db: &Connection, r: &Value, o: &Value, mut result: Value) -> Result<Value> {
    let mut item = outcome(o, &r["effect"]["action"]);
    if let Some(proj) = o["project"]
        .as_str()
        .or_else(|| r["effect"]["target"]["project"].as_str())
    {
        if let Some(p) = Store::query_project(db, proj)? {
            let bv = Board::load(db, &p)?.version;
            item["board_version"] = json!(bv);
            result["board_version"] = json!(bv);
        }
    }
    item["instance"] = o["uid"].clone();
    item["destination"] = o["destination"].clone();
    item["operation_id"] = o["operation_id"].clone();
    item["serial"] = o["serial"].clone();
    item["reason"] = result.get("reason").unwrap_or(&o["reason"]).clone();
    item["pull_request"] = o["receipt"]["pull_request"].clone();
    item["commit"] = o["receipt"]
        .get("commit")
        .unwrap_or(&o["pushed"]["commit"])
        .clone();
    register(db, field(r, "id")?, "delivery", &item)?;
    result["status"] = o["state"].clone();
    Ok(result)
}

fn next(target: &Value, o: &Value, op: &str) -> Value {
    if op == "inspect" {
        json!({"local_inspection":inspection(target,o)})
    } else {
        let action = if op == "reconcile" {
            "delivery.reconcile"
        } else {
            "delivery.execute"
        };
        json!({"delivery_job":{"project":target["project"],"request":reference(o,action)}})
    }
}

pub(in super::super) fn apply(
    tx: &Transaction<'_>,
    r: &Value,
    req: &Value,
) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let e = &r["effect"];
    let id = field(r, "id")?;
    let op = field(e, "action")?;
    let target = &e["target"];
    let project = field(target, "project")?;
    let mut input = e["input"].clone();
    let mut out = if input.is_object() && op != "reconcile" {
        input["version"] = target["version"].clone();
        input["request_id"] = json!(format!("chat-{id}-register"));
        Store::work_tx(tx, project, "0", &input, None)?
    } else {
        ControlOutcome::plain(delivery::read(
            tx,
            field(target, "instance")?,
            &json!({"action":"delivery.get","id":e["order"]["id"]}),
        )?)
    };
    if matches!(op, "prepare" | "cancel" | "revise" | "revoke" | "reassign") {
        out.value = recorded(tx, r, &out.value, outcome(&out.value, &e["action"]))?;
        return Ok(out);
    }
    if op == "publish" {
        out = delivery::authorize_review(
            tx,
            &out.value,
            &e["review"],
            &format!("chat-{id}-authorize"),
        )?;
        out.value = out.value["authorized"].take();
    }
    let o = &out.value;
    register(
        tx,
        id,
        "publication",
        &json!({"kind":"delivery_pending","project":project,"instance":o["uid"],
        "delivery":field(o,"id")?,"serial":o["serial"],"operation_id":o["operation_id"],"authorization":o["authorization"]["id"],
        "action":op,"status":o["state"]}),
    )?;
    publish(tx, r, json!({"state":"executing"}))?;
    out.value = next(target, o, op);
    Ok(out)
}

// The worker advances the serial between push and PR. Bind the stop to
// this approval, then use the current serial under the same transaction as
// the chat receipt. A later approval may reuse the operation ID.
fn can_stop(saved: &Value, order: &Value) -> bool {
    matches!(saved["action"].as_str(), Some("publish" | "retry"))
        && saved["authorization"].is_string()
        && saved["authorization"] == order["authorization"]["id"]
        && order["cancel_requested"] != true
        && matches!(
            order["state"].as_str(),
            Some("QUEUED" | "PREPARING" | "ISSUED" | "UNCERTAIN" | "FAILED")
        )
}

// A disconnected client may find an authorized order still queued, a
// confirmed receipt or an unresolved issue. Only a queued, identical grant
// may be claimed. Reconciliation is always observational.
pub(in super::super) fn resume(
    tx: &Transaction<'_>,
    r: &Value,
    req: &Value,
    cancel: bool,
) -> Result<Option<ControlOutcome>> {
    if r["tool"] != "chat_delivery" {
        return Ok(None);
    }
    let id = field(r, "id")?;
    let Some(saved) = step(tx, id, "publication")? else {
        return Ok(None);
    };
    let target = &r["effect"]["target"];
    let project = field(&saved, "project")?;
    let uid = field(&saved, "instance")?;
    lookup::project_ref(tx, project, uid)?;
    let mut o = delivery::read(
        tx,
        uid,
        &json!({"action":"delivery.get","id":saved["delivery"]}),
    )?;
    if o["operation_id"] != saved["operation_id"] {
        return conflict("delivery_changed");
    }
    let op = field(&saved, "action")?;
    // Technical retries reuse the operation AND grant. A late response or
    // cancellation must never take credit for, or stop, a later retry.
    let mut superseded = false;
    if matches!(op, "publish" | "retry") && saved["serial"] != o["serial"] {
        if let Some(before) = tx
            .query_row(
                "SELECT record FROM delivery_events WHERE uid=?1 AND id=?2 AND seq < (
                SELECT seq FROM delivery_events WHERE uid=?1 AND id=?2
                AND event IN ('retry','authorized','reassigned') AND record->>'$.serial'>?3
                ORDER BY seq LIMIT 1) ORDER BY seq DESC LIMIT 1",
                params![uid, field(&saved, "delivery")?, saved["serial"].as_i64()],
                |row| stored_json(row.get(0)?),
            )
            .optional()?
        {
            superseded = true;
            o = before;
        }
    }
    if cancel && !superseded && can_stop(&saved, &o) {
        let p = Store::query_project(tx, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let mut stop = reference(&o, "delivery.cancel");
        stop["version"] = json!(Board::load(tx, &p)?.version);
        stop["request_id"] = json!(format!("chat-{id}-stop-delivery"));
        let stopped = Store::work_tx(tx, project, "0", &stop, None)?.value;
        let result = recorded(tx, r, &stopped, outcome(&stopped, &saved["action"]))?;
        // Let the normal cancellation path close the turn and persist the
        // replayable decision. An issued write can still return its proof.
        publish(tx, r, json!({"state":"executing","result":result}))?;
        return Ok(None);
    }
    let mut result = outcome(&o, &saved["action"]);
    let active = !cancel && r["expires_ms"].as_i64().unwrap_or(0) > now_ms();
    let turn = receipt(tx, field(r, "turn")?)?;
    if active {
        current(tx, &turn)?;
        check_plan_turn(tx, &turn, r)?;
    }
    if active && op == "inspect" && saved["serial"] == o["serial"] {
        let inspected = &req["platform"]["inspection"];
        let request = inspection(target, &o);
        if !inspected.is_object() {
            return Ok(Some(ControlOutcome::plain(
                json!({"local_inspection":request}),
            )));
        }
        if inspected["request"] != request {
            return conflict("delivery_changed");
        }
        let review = &inspected["result"]["review"];
        if review.is_object()
            && review["id"] == o["id"]
            && review["serial"] == o["serial"]
            && review["operation_id"] == o["operation_id"]
        {
            let mut current = target.clone();
            current["version"] = review["version"].clone();
            let p = Store::query_project(tx, project)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            current["automatic"] = json!(Board::load(tx, &p)?.automatic);
            let args = json!({"action":"publish","project":project,"delivery":o["id"]});
            let fresh = Call {
                db: tx,
                turn: &turn,
                args: &args,
                tool: "chat_delivery",
                id: mint_random_hex(16)?,
            };
            let decision = present(
                &fresh,
                json!({"kind":"delivery","action":"publish","target":current,
                    "order":details(&o),"review":review}),
                &Value::Null,
            )?;
            let record = recorded(tx, r, &o, result)?;
            let reply = publish(
                tx,
                r,
                json!({"state":"done","result":record,"next_review":decision["request"]}),
            )?;
            return Ok(Some(ControlOutcome::plain(reply)));
        }
        result["reason"] = inspected["result"]["unavailable"].clone();
    } else if active
        && !superseded
        && req["dispatched"] != true
        && ((matches!(op, "publish" | "retry")
            && o["state"] == "QUEUED"
            && o["authorization"]["id"] == saved["authorization"]
            && saved["serial"] == o["serial"])
            || (op == "reconcile"
                && matches!(o["state"].as_str(), Some("ISSUED" | "UNCERTAIN"))
                && saved["serial"] == o["serial"]))
    {
        return Ok(Some(ControlOutcome::plain(next(target, &o, op))));
    }
    let mut out = ControlOutcome::plain(recorded(tx, r, &o, result)?);
    complete(tx, r, &mut out, active && req["resume"] == true)?;
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_publication_only_revokes_its_own_live_grant() {
        let mut saved = json!({"authorization":"first","action":"publish","serial":3});
        let mut order = json!({"authorization":{"id":"first"},"serial":7});
        for action in ["publish", "retry"] {
            saved["action"] = json!(action);
            for state in ["QUEUED", "PREPARING", "ISSUED", "UNCERTAIN", "FAILED"] {
                order["state"] = json!(state);
                assert!(can_stop(&saved, &order));
            }
        }
        for state in ["SUCCEEDED", "CANCELLED", "REVOKED", "DRIFTED"] {
            order["state"] = json!(state);
            assert!(!can_stop(&saved, &order));
        }
        order["state"] = json!("ISSUED");
        order["cancel_requested"] = json!(true);
        assert!(!can_stop(&saved, &order));
        order["cancel_requested"] = Value::Null;
        for action in ["inspect", "reconcile"] {
            saved["action"] = json!(action);
            assert!(!can_stop(&saved, &order));
        }
        saved["action"] = json!("publish");
        order["authorization"]["id"] = json!("second");
        assert!(!can_stop(&saved, &order));
        saved["authorization"] = Value::Null;
        order["authorization"] = Value::Null;
        assert!(!can_stop(&saved, &order));
    }

    #[test]
    fn completed_archive_identifies_only_the_standard_filename() {
        let mut order = json!({"method":"archive","project":"demo","source":{"revision":7},
            "state":"SUCCEEDED","destination":"/private/area/demo-v7.tar"});
        let publish = json!("publish");
        let result = outcome(&order, &publish);
        assert_eq!(result["archive_file"], "demo-v7.tar");
        assert_eq!(result["full_path_in_local_receipt"], true);
        assert!(!result.to_string().contains("/private"));
        for state in ["QUEUED", "ISSUED", "UNCERTAIN", "FAILED", "REVOKED"] {
            order["state"] = json!(state);
            assert!(outcome(&order, &publish).get("archive_file").is_none());
        }
        order["state"] = json!("SUCCEEDED");
        order["destination"] = json!("/private/area/custom.tar");
        assert!(outcome(&order, &publish).get("archive_file").is_none());
        for method in ["archive", "directory"] {
            order["method"] = json!(method);
            for action in ["publish", "retry", "reconcile"] {
                let result = outcome(&order, &json!(action));
                assert_eq!(result["full_path_in_local_receipt"], true);
                assert!(!result.to_string().contains("/private"));
            }
            assert!(outcome(&order, &json!("inspect"))
                .get("full_path_in_local_receipt")
                .is_none());
        }
    }

    #[test]
    fn recovery_never_reports_queueing_or_an_unknown_result_as_publication() {
        let mut order = json!({"method":"github","step":"open_pr","pushed":{"commit":"retained"}});
        assert_eq!(delivery::remaining_actions(&order), json!(["open_pr"]));
        for state in [
            "QUEUED",
            "PREPARING",
            "ISSUED",
            "UNCERTAIN",
            "FAILED",
            "REVOKED",
            "SUCCEEDED",
        ] {
            order["state"] = json!(state);
            let result = outcome(&order, &json!("retry"));
            assert_eq!(result["confirmed"], state == "SUCCEEDED");
            assert_eq!(
                result["reconcile_required"] == true,
                matches!(state, "ISSUED" | "UNCERTAIN")
            );
            assert_eq!(result["pushed"], true);
            assert_eq!(result["pr_opened"], false);
            assert!(result.get("commit").is_none());
        }
    }
}
