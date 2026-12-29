//! Derive targets from accepted versions and local mappings. Keep the
//! checkout, remote and byte proofs in local review, never in model output.
use super::*;
mod destination;
mod execute;
pub(super) use execute::{apply, resume};

fn reference(o: &Value, op: &str) -> Value {
    json!({"action":op,"expected_instance":o["uid"],"id":o["id"],"serial":o["serial"],"operation_id":o["operation_id"]})
}

fn details(order: &Value) -> Value {
    json!({"id":order["id"],"operation_id":order["operation_id"],"serial":order["serial"],
        "state":order["state"],"step":order["step"],"method":order["method"],"leader":order["leader"],
        "executor":order["executor"],"source":order["source"],"baseline":order["baseline"],
        "destination":order["destination"],"actions":order["actions"],"acceptance":order["acceptance"],
        "pushed":order["pushed"].is_object(),"pushed_commit":order["pushed"]["commit"],
        "attempt":order["attempt"],"issued":order["issued"].is_object(),"reason":order["reason"],
        "revoked":order["revoked"],"authorization_id":order["authorization"]["id"],
        "expires_ms":order["authorization"]["expires_ms"]})
}

const ACCEPTED_GOAL_QUESTION: &str = "Which accepted goal? · 请选择已验收的目标";

pub(super) fn matches_archive_source(request: &Value, args: &Value) -> bool {
    let Some(_) = super::scope_answer_index(request, "chat_delivery", "publish", args) else {
        return false;
    };
    if request["input"]["method"] != "archive"
        || args["method"] != "archive"
        || request["input"].get("output").is_some()
        || args.get("output").is_some()
    {
        return false;
    }
    choices::selected(request, &request["decision"])
        .ok()
        .flatten()
        .is_some_and(|option| option["field"] == "goal" && option["value"] == args["goal"])
}

fn accepted<'a>(b: &'a Board, a: &Value) -> Result<std::result::Result<&'a Order, Preview>> {
    let query = a.get("goal").map(|_| field(a, "goal")).transpose()?;
    let choices = b
        .orders
        .iter()
        .filter(|o| {
            o.state == "ACCEPTED"
                && o.integration
                    .as_ref()
                    .is_some_and(|i| i["promoted_revision"].is_number())
                && query.is_none_or(|s| o.id == s)
        })
        .collect::<Vec<_>>();
    match choices.as_slice() {
        [] => Ok(Err(Preview::Unavailable("no_accepted_version"))),
        [o] => Ok(Ok(o)),
        _ => Ok(Err(choices::pick(
            ACCEPTED_GOAL_QUESTION,
            choices
                .iter()
                .map(|o| {
                    format!(
                        "{} · v{} · {}",
                        o.outcome.chars().take(100).collect::<String>(),
                        o.integration.as_ref().unwrap()["promoted_revision"],
                        o.id
                    )
                })
                .collect(),
            choices
                .iter()
                .map(|o| json!({"field":"goal","value":o.id}))
                .collect(),
        )?)),
    }
}

fn selected(db: &Connection, uid: &str, a: &Value, prior: &Value) -> PlanCheck<Value> {
    // A sole order may become one of many between review and approval.
    // Never replace it with a different sole (or newer) pending delivery.
    let pinned = &prior["effect"]["order"]["id"];
    let same_target = prior["effect"]["target"]["instance"] == uid
        && prior["input"]["project"] == a["project"]
        && prior["input"]["delivery"] == a["delivery"];
    if let Some(id) = a
        .get("delivery")
        .or_else(|| (same_target && pinned.is_string()).then_some(pinned))
    {
        let o = delivery::read(db, uid, &json!({"action":"delivery.get","id":id}))?;
        return Ok(Ok(o));
    }
    let mut s=db.prepare("SELECT body FROM delivery_orders WHERE uid=? AND state NOT IN ('CANCELLED','SUCCEEDED') ORDER BY rowid DESC LIMIT 9")?;
    let rows = s
        .query_map([uid], |row| stored_json(row.get(0)?))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match rows.as_slice() {
        [] => Ok(Err(Preview::Unavailable("no_pending_delivery"))),
        [o] => Ok(Ok(o.clone())),
        _ => Ok(Err(choices::pick(
            "Which delivery? · 请选择交付单",
            rows.iter()
                .map(|o| {
                    format!(
                        "{} · v{} · {} · {}",
                        o["method"].as_str().unwrap_or_default(),
                        o["source"]["revision"],
                        o["state"].as_str().unwrap_or_default(),
                        o["id"].as_str().unwrap_or_default()
                    )
                })
                .collect(),
            rows.iter()
                .map(|o| json!({"field":"delivery","value":o["id"]}))
                .collect(),
        )?)),
    }
}

fn recovery(
    call: &Call<'_>,
    p: &ProjectRecord,
    b: &Board,
    order: &Value,
    mut effect: Value,
) -> Result<Preview> {
    let action = field(call.args, "action")?;
    let state = field(order, "state")?;
    if matches!(state, "SUCCEEDED" | "CANCELLED") {
        return Ok(Preview::Unavailable("closed_delivery"));
    }
    if matches!(state, "ISSUED" | "UNCERTAIN") && matches!(action, "retry" | "reassign") {
        return Ok(Preview::Unavailable("reconcile_before_retry"));
    }
    let mut req = reference(order, &format!("delivery.{action}"));
    match action {
        "retry" => {
            if state != "FAILED" {
                return Ok(Preview::Unavailable("delivery_not_failed"));
            }
            // Show the exact surviving grant. Reusing the full original action list
            // after a successful push would incorrectly imply another push.
            let actions = delivery::remaining_actions(order);
            effect["review"] = json!({"actions":actions,"plan":order["authorization"]["plan"]});
        }
        "reassign" => {
            if !matches!(state, "REVOKED" | "QUEUED" | "WAITING_APPROVAL" | "FAILED") {
                return Ok(Preview::Unavailable("delivery_not_reassignable"));
            }
            let roster = assignment::roster(call.db, Some(b))?;
            let Some(sel) = call.args.get("person") else {
                if roster.is_empty() {
                    return Ok(Preview::Unavailable("no_delivery_executor"));
                }
                return choices::pick(
                    "Who should deliver? · 请选择交付执行人",
                    roster
                        .iter()
                        .map(|v| Ok(format!("{} #{}", field(v, "name")?, field(v, "id")?)))
                        .collect::<Result<_>>()?,roster.iter().map(|p|json!({"field":"person","value":p["id"],"identity":p["identity"],"appointment":p["appointment"]})).collect(),
                );
            };
            let (person, diff) = match assignment::select_for_turn(
                call.db,
                call.turn,
                &roster,
                sel.as_str().unwrap_or_default(),
                Some((&p.name, field(order, "uid")?)),
            )? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            req["executor"] = person["id"].clone();
            effect["person"] = person;
            effect["reference_diff"] = json!(diff);
        }
        "cancel" | "revoke" => {}
        _ => return invalid("invalid_delivery_action"),
    }
    // The ordinary transition verifies membership, grant expiry and digest,
    // promotion evidence and the prior push ledger in this transaction.
    let after = match dry_run(call.db, || delivery::edit(call.db, p, b, "0", &req)) {
        Ok(after) => after,
        Err(err) if err.code() == "delivery_not_authorized" => {
            return Ok(Preview::Unavailable("delivery_requires_new_approval"));
        }
        Err(err) if err.code() == "inactive_delivery_owner" => {
            return Ok(Preview::Unavailable("inactive_delivery_owner"));
        }
        Err(err) if err.code() == "delivery_adapter_disabled" => {
            return Ok(Preview::Unavailable("delivery_adapter_disabled"));
        }
        Err(err) => return Err(err),
    };
    effect["after"] =
        json!({"state":after["state"],"leader":after["leader"],"executor":after["executor"]});
    effect["input"] = req;
    Ok(Preview::Plan(effect))
}

fn existing(
    call: &Call<'_>,
    env: &Value,
    prior: &Value,
    target: &Value,
    o: &Value,
) -> Result<Preview> {
    let op = field(call.args, "action")?;
    let mut e = json!({"kind":"delivery","action":op,"target":target,"order":details(o)});
    match op {
        "reconcile" => {
            if !matches!(o["state"].as_str(), Some("ISSUED" | "UNCERTAIN")) {
                return Ok(Preview::Unavailable("no_uncertain_delivery"));
            }
            e["input"] = reference(o, "delivery.reconcile");
        }
        "publish" => {
            if !matches!(
                o["state"].as_str(),
                Some("WAITING_APPROVAL" | "REVOKED" | "FAILED")
            ) {
                return Ok(Preview::Unavailable(
                    if matches!(o["state"].as_str(), Some("ISSUED" | "UNCERTAIN")) {
                        "reconcile_before_retry"
                    } else {
                        "delivery_not_awaiting_approval"
                    },
                ));
            }
            // Network access requires a separate, explicit inspection of
            // this exact order before a publication decision is offered.
            if o["method"] == "github"
                && !(prior["effect"]["action"] == "publish"
                    && prior["effect"]["order"] == e["order"]
                    && prior["effect"]["review"].is_object()
                    && prior["state"] == "executing")
            {
                e["action"] = json!("inspect");
            } else {
                let request = inspection(target, o);
                let value = &env["inspection"];
                if !value.is_object() {
                    return Ok(Preview::Inspect(request));
                }
                if value["request"] != request {
                    return conflict("delivery_changed");
                }
                let review = &value["result"]["review"];
                if !review.is_object() {
                    return Ok(unavailable(&value["result"]));
                }
                e["review"] = review.clone();
            }
        }
        _ => return invalid("invalid_delivery_action"),
    }
    Ok(Preview::Plan(e))
}

fn unavailable(result: &Value) -> Preview {
    Preview::Unavailable(match result["unavailable"].as_str() {
        Some("git_baseline_changed") => "git_baseline_changed",
        Some("git_repository_changed") => "git_repository_changed",
        Some("choose_base_branch") => "choose_base_branch",
        Some("requires_bare_repository") => "requires_bare_repository",
        Some("missing_github_mapping") => "missing_github_mapping",
        Some("delivery_destination_unavailable") => "delivery_destination_unavailable",
        _ => "delivery_preview_unavailable",
    })
}

fn inspection(target: &Value, order: &Value) -> Value {
    json!({"operation":"delivery_review","project":target["project"],"instance":target["instance"],
           "reference":reference(order,"delivery.preview")})
}

fn new_order(
    call: &Call<'_>,
    env: &Value,
    target: &Value,
    p: &ProjectRecord,
    b: &Board,
) -> Result<Preview> {
    let db = call.db;
    let a = call.args;
    let method = field(a, "method")?;
    let uid = field(target, "instance")?;
    let mut input = if a["action"] == "revise" {
        let o = delivery::read(
            db,
            uid,
            &json!({"action":"delivery.get","id":field(a,"delivery")?}),
        )?;
        if matches!(o["state"].as_str(), Some("ISSUED" | "UNCERTAIN")) {
            return Ok(Preview::Unavailable("reconcile_before_retry"));
        }
        reference(&o, "delivery.revise")
    } else {
        json!({"action":"delivery.create","expected_instance":uid})
    };
    let o = match accepted(b, a)? {
        Ok(o) => o,
        Err(q) => return Ok(q),
    };
    let g = o.integration.as_ref().unwrap();
    input["revision"] = g["promoted_revision"].clone();
    input["snapshot_id"] = g["snapshot_id"].clone();
    input["method"] = json!(method);
    input["acceptance"] = json!(o.acceptance);
    let v = promotion::approved(db, uid, &input)?;
    if v["order_id"] != o.id || v["revision"] != input["revision"] {
        return conflict("delivery_source_changed");
    }
    let git = matches!(method, "git" | "github");
    if let Some(q) = destination::derive(call, env, target, &mut input, &v, o, git)? {
        return Ok(q);
    }
    let mut order = dry_run(db, || delivery::edit(db, p, b, "0", &input))?;
    // The draft has no durable identity or operation until approved.
    order = details(&order);
    for key in ["id", "operation_id", "serial"] {
        order.as_object_mut().unwrap().remove(key);
    }
    // A changed PR title or base does not make the same target branch a
    // distinct publication. Even cancellation of a PR leaves its push intact.
    let d = &input["destination"];
    let duplicate: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_orders WHERE uid=?1 AND method=?2
         AND body->>'$.source.snapshot_id'=?3
         AND (body->>'$.destination'=?4 OR
              (body->>'$.destination.repository'=?5 AND body->>'$.destination.target_ref'=?6))
         AND (state='SUCCEEDED' OR json_type(body,'$.pushed')='object'
              OR (state!='CANCELLED' AND id!=?7)))",
        params![
            uid,
            method,
            field(&input, "snapshot_id")?,
            d.as_str(),
            d["repository"].as_str(),
            d["target_ref"].as_str(),
            input["id"].as_str().unwrap_or_default()
        ],
        |r| r.get(0),
    )?;
    if duplicate {
        return Ok(Preview::Unavailable("delivery_already_registered"));
    }
    let action = if git && a["action"] == "publish" {
        "inspect"
    } else {
        field(a, "action")?
    };
    let mut e = json!({"kind":"delivery","action":action,"target":target,"order":order,"input":input,"outcome":o.outcome});
    if !git {
        let request = json!({"operation":"delivery_local","project":p.name,"instance":uid,
            "order":{"project":p.name,"uid":uid,"destination":input["destination"],"method":method,"source":order["source"]}});
        let inspected = &env["inspection"];
        if !inspected.is_object() {
            return Ok(Preview::Inspect(request));
        }
        if inspected["request"] != request {
            return conflict("delivery_changed");
        }
        let plan = &inspected["result"]["plan"];
        if !plan.is_object() {
            return Ok(unavailable(&inspected["result"]));
        }
        e["review"] = json!({"plan":plan,"actions":order["actions"]});
    }
    Ok(Preview::Plan(e))
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let a = call.args;
    let action = field(a, "action")?;
    let mut fields = vec!["action", "project"];
    let new = match action {
        "cancel" | "reconcile" | "retry" | "revoke" => false,
        "reassign" => {
            fields.push("person");
            false
        }
        "prepare" | "revise" => true,
        "publish" => a.get("method").is_some(),
        _ => return invalid("invalid_delivery_action"),
    };
    if !new || action == "revise" {
        fields.push("delivery");
    }
    if new {
        fields.extend(["method", "goal"]);
        match field(a, "method")? {
            "archive" | "directory" => fields.push("output"),
            "git" | "github" => {
                fields.extend(["base", "branch", "source"]);
                if a["method"] == "github" {
                    fields.push("pull_request");
                    if flag(a, "pull_request")? {
                        fields.push("title");
                    }
                }
            }
            _ => return invalid("unsupported_delivery_method"),
        }
    }
    models::check_fields(a, &fields)?;
    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        return choices::project(&refs);
    }
    let Some(mut target) = refs.pop() else {
        return Ok(Preview::Unavailable("project_not_found"));
    };
    let p = Store::query_project(call.db, field(&target, "project")?)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(call.db, &p)?;
    if (p.status != "active" || migration_pending(call.db, &p.name)?)
        && !matches!(action, "cancel" | "revoke" | "reconcile")
    {
        return Ok(Preview::Unavailable("inactive_project"));
    }
    target["version"] = json!(b.version);
    target["automatic"] = json!(b.automatic);
    if new {
        return new_order(call, env, &target, &p, &b);
    }
    let order = match selected(call.db, field(&target, "instance")?, a, prior)? {
        Ok(o) => o,
        Err(q) => return Ok(q),
    };
    if matches!(action, "cancel" | "retry" | "reassign" | "revoke") {
        let effect =
            json!({"kind":"delivery","action":action,"target":target,"order":details(&order)});
        return recovery(call, &p, &b, &order, effect);
    }
    existing(call, env, prior, &target, &order)
}

#[cfg(test)]
mod scope_answer_tests {
    use super::*;

    #[test]
    fn archive_choice_binds_the_selected_goal_and_default_location() {
        let mut question = json!({
            "kind":"question","tool":"chat_delivery","state":"answered",
            "question":ACCEPTED_GOAL_QUESTION,"input":{"action":"publish","method":"archive","project":"demo"},
            "choices":["login · v2 · first","report · v4 · first · v3 · second"],
            "office_options":[{"field":"goal","value":"first"},{"field":"goal","value":"second"}],
            "decision":{"decision":"answer","choices":[2]}
        });
        let args = json!({"action":"publish","method":"archive","project":"demo","goal":"second"});
        assert!(matches_archive_source(&question, &args));
        for (key, value) in [
            ("goal", "first"),
            ("output", "/elsewhere"),
            ("method", "git"),
            ("project", "other"),
            ("action", "prepare"),
        ] {
            let mut changed = args.clone();
            changed[key] = json!(value);
            assert!(!matches_archive_source(&question, &changed));
        }
        question["question"] = json!(mint_random_hex(6).unwrap());
        question["choices"][1] = json!(mint_random_hex(6).unwrap());
        assert!(matches_archive_source(&question, &args));
        question["office_options"][1]["field"] = json!("project");
        assert!(!matches_archive_source(&question, &args));
        question["office_options"][1]["field"] = json!("goal");
        question["decision"]["text"] = json!(mint_random_hex(6).unwrap());
        assert!(!matches_archive_source(&question, &args));
    }
}
