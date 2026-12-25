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
        "pushed":order["pushed"].is_object()})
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
                && query.is_none_or(|s| {
                    o.id == s || people::fold(&o.outcome).contains(&people::fold(s))
                })
        })
        .collect::<Vec<_>>();
    match choices.as_slice() {
        [] => Ok(Err(Preview::Unavailable("no_accepted_version"))),
        [o] => Ok(Ok(o)),
        _ => Ok(Err(clarify(
            "Which accepted goal? · 请选择已验收的目标",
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
        )?)),
    }
}

fn selected(db: &Connection, uid: &str, a: &Value) -> Result<std::result::Result<Value, Preview>> {
    if let Some(id) = a.get("delivery") {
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
        _ => Ok(Err(clarify(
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
        )?)),
    }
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
        "cancel" => {
            let req = reference(o, "delivery.cancel");
            let p = Store::query_project(call.db, field(target, "project")?)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let b = Board::load(call.db, &p)?;
            dry_run(call.db, || delivery::edit(call.db, &p, &b, "0", &req))?;
            e["input"] = req;
        }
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
    let duplicate:Option<Value>=db.query_row("SELECT body FROM delivery_orders WHERE uid=? AND method=?
        AND state!='CANCELLED' AND body->>'$.source.snapshot_id'=? AND body->>'$.destination'=? AND id!=? LIMIT 1",
        params![uid,method,field(&input,"snapshot_id")?,input["destination"].as_str().map(str::to_owned).unwrap_or_else(||input["destination"].to_string()),input["id"].as_str().unwrap_or_default()],
        |r|stored_json(r.get(0)?)).optional()?;
    if duplicate.is_some() {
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
        "cancel" | "reconcile" => false,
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
        return clarify(
            "Which project? · 请选择项目",
            refs.iter()
                .map(|v| field(v, "project").map(str::to_owned))
                .collect::<Result<_>>()?,
        );
    }
    let Some(mut target) = refs.pop() else {
        return Ok(Preview::Unavailable("project_not_found"));
    };
    let p = Store::query_project(call.db, field(&target, "project")?)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(call.db, &p)?;
    if (p.status != "active" || migration_pending(call.db, &p.name)?)
        && !matches!(action, "cancel" | "reconcile")
    {
        return Ok(Preview::Unavailable("inactive_project"));
    }
    target["version"] = json!(b.version);
    target["automatic"] = json!(b.automatic);
    if new {
        return new_order(call, env, &target, &p, &b);
    }
    let order = match selected(call.db, field(&target, "instance")?, a)? {
        Ok(o) => o,
        Err(q) => return Ok(q),
    };
    existing(call, env, prior, &target, &order)
}
