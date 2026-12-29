//! The project, issuer and user constraints are immutable. The Leader
//! supplies technical details during read-only planning.
use super::*;

fn goal_choice(o: &Order) -> String {
    let title: String = o
        .outcome
        .chars()
        .filter(|c| !c.is_control())
        .take(84)
        .collect();
    format!("[目标] {title} · {} · {}", o.state, o.id)
}

fn select(b: &Board, a: &Value) -> Result<std::result::Result<usize, Preview>> {
    let selector = a.get("goal").map(|_| field(a, "goal")).transpose()?;
    let mut options = Vec::new();
    for (i, o) in b.orders.iter().enumerate() {
        if o.parent.is_some() {
            continue;
        }
        if let Some(name) = selector {
            let trimmed = name.trim();
            if o.id == trimmed {
                return Ok(Ok(i));
            }
            // A title can end in another goal's ID. Match a complete live
            // choice, keeping any colliding title in the clarification set.
            let choice = trimmed.starts_with("[目标] ") && goal_choice(o) == trimmed;
            if !choice && !people::fold(&o.outcome).contains(&people::fold(trimmed)) {
                continue;
            }
        }
        let matches = match field(a, "action")? {
            "accept" | "rework" => o.state == "SUBMITTED",
            "publish" => o.state == "DRAFT",
            _ => false,
        };
        if matches {
            options.push(i)
        }
    }
    match options.as_slice() {
        [] => Ok(Err(Preview::Unavailable("no_matching_goal"))),
        [i] => Ok(Ok(*i)),
        _ => Ok(Err(clarify(
            "Which goal? · 请选择目标",
            options.iter().map(|&i| goal_choice(&b.orders[i])).collect(),
        )?)),
    }
}

fn review_order(o: &Order) -> Value {
    let mut review = json!({"id":o.id,"version":o.version,"state":o.state,"outcome":o.outcome,"acceptance":o.acceptance,
        "scope":o.scope,"owner":o.owner,"require_independent":o.require_independent,"write_paths":o.write_paths,"delivery_run":o.delivery_run,
        "snapshot_id":o.snapshot_id,"commit":o.commit,"artifact_id":o.artifact_id,"result":o.result,
        "group":o.integration.as_ref().map(|g|json!({"id":g["id"],"revision":g["revision"],
            "snapshot_id":g["snapshot_id"],"verification":g["verification"]}))});
    if let Some(reference) = reports::result_ref(o) {
        review["result_ref"] = reference;
    }
    review
}

pub(super) fn bounded_paths(
    turn: &Value,
    args: &Value,
    b: &Board,
) -> std::result::Result<Option<Vec<String>>, &'static str> {
    if args["work_kind"] == "read_only" || intent::goal_read_only(turn, args) {
        return Ok(None);
    }
    let item = turn["dispatch_evidence"]
        .as_str()
        .or_else(|| turn["prompt"].as_str());
    let shared = entries(&turn["dispatch_constraints"]["shared_clauses"])
        .iter()
        .filter_map(Value::as_str);
    let corrections = ["text", "change"]
        .into_iter()
        .filter_map(|key| turn["continuation"][key].as_str());
    let proposed = runs::grants(args, None).map_err(|_| "invalid_write_paths")?;
    write_limits::resolve(
        item.into_iter().chain(shared).chain(corrections),
        b.dispatch.allowed.as_deref(),
        &proposed,
    )
}

fn create(a: &Value, dispatch: &str, readonly: bool) -> Result<Value> {
    let paths = runs::grants(a, None)?;
    if (readonly || a["work_kind"] == "read_only") && !paths.is_empty() {
        return invalid("read_only_goal_has_writes");
    }
    let kind = if readonly || a["work_kind"] == "read_only" {
        "read_only"
    } else {
        "change"
    };
    let planning = ["scope", "acceptance", "verification"]
        .iter()
        .any(|key| a.get(*key).is_none())
        || (kind == "change" && paths.is_empty());
    let mut result = json!({"action":"create","outcome":field(a,"outcome")?,
        "planning":planning,"work_kind":kind,"draft":dispatch=="register","write_paths":paths,
        "require_independent":flag(a,"require_independent")?});
    match dispatch {
        "execute" | "hold" => result["dispatch_intent"] = json!(dispatch),
        "register" => result["dispatch_intent"] = json!("draft"),
        // An earlier queue-only client still needs an explicit project start.
        "queue" => result["dispatch_intent"] = json!("queued"),
        _ => {}
    }
    let mut acceptance = Vec::new();
    if a.get("scope").is_some() {
        result["scope"] = json!(field(a, "scope")?);
    }
    if a.get("acceptance").is_some() {
        acceptance.push(field(a, "acceptance")?.to_owned());
    }
    if a.get("verification").is_some() {
        acceptance.push(format!(
            "Verification · 验证  {}",
            field(a, "verification")?
        ));
    }
    if !acceptance.is_empty() {
        result["acceptance"] = json!(acceptance.join("\n"));
    }
    Ok(result)
}

fn checked_dispatch(a: &Value) -> Result<&str> {
    let op = field(a, "action")?;
    if op == "run"
        || a["dispatch"] == "run"
        || ["max_calls", "minutes", "meetings", "children"]
            .iter()
            .any(|k| a.get(*k).is_some())
    {
        return invalid("goal_execution_grants_retired_upgrade_client");
    }
    let dispatch = match op {
        "create" => a
            .get("dispatch")
            .map(|_| field(a, "dispatch"))
            .transpose()?
            .unwrap_or("execute"),
        _ => "",
    };
    let mut allowed = vec!["action", "project"];
    match op {
        "create" if matches!(dispatch, "queue" | "execute" | "hold" | "register") => allowed
            .extend([
                // Older clients also send a short title. It never selects an
                // existing order or overrides the reviewed outcome on create.
                "goal",
                "item",
                "work_kind",
                "outcome",
                "scope",
                "acceptance",
                "verification",
                "dispatch",
                "write_paths",
                "require_independent",
            ]),
        "publish" => allowed.push("goal"),
        "accept" | "rework" => allowed.extend(["goal", "note"]),
        _ => return invalid("invalid_goal_action"),
    }
    if !a
        .as_object()
        .is_some_and(|m| m.keys().all(|key| allowed.contains(&key.as_str())))
    {
        return invalid("invalid_goal_fields");
    }
    if op == "create" {
        if a.get("goal").is_some() {
            let title = field(a, "goal")?.trim();
            if title.chars().any(char::is_control)
                || title.starts_with("WO-")
                || title.starts_with("[目标] ")
            {
                return invalid("invalid_goal_title");
            }
        }
        match a.get("work_kind").map(Value::as_str) {
            None | Some(Some("change" | "read_only")) => (),
            _ => return invalid("invalid_goal_work_kind"),
        }
    }
    Ok(dispatch)
}

pub(super) fn preflight(a: &Value, _consulting: bool) -> Result<Option<Preview>> {
    checked_dispatch(a)?;
    let paths = runs::grants(a, None)?;
    flag(a, "require_independent")?;
    if a["work_kind"] == "read_only" && !paths.is_empty() {
        return Ok(Some(Preview::Unavailable("read_only_goal_has_writes")));
    }
    Ok(None)
}

pub(super) fn preview(call: &Call<'_>, env: &Value) -> Result<Preview> {
    let a = call.args;
    let db = call.db;
    let op = field(a, "action")?;
    let dispatch = checked_dispatch(a)?;
    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        return clarify(
            "Which project? · 请选择项目",
            refs.iter()
                .map(|r| field(r, "project").map(str::to_owned))
                .collect::<Result<_>>()?,
        );
    }
    let Some(mut target) = refs.pop() else {
        return Ok(Preview::Unavailable("project_not_found"));
    };
    let project = field(&target, "project")?.to_owned();
    let uid = field(&target, "instance")?.to_owned();
    let p = Store::query_project(db, &project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut b = Board::load(db, &p)?;
    if p.status != "active" || migration_pending(db, &project)? {
        return Ok(Preview::Unavailable("inactive_project"));
    }
    let leader = b.leader.clone().unwrap_or_default();
    let runtime = if let Some(seat) = b.seats.get(&leader) {
        json!(seat)
    } else if leader.is_empty() && op == "create" && dispatch != "queue" && b.enabled {
        Value::Null
    } else if leader.is_empty() {
        return Ok(Preview::Unavailable("appoint_project_leader_first"));
    } else {
        return Ok(Preview::Unavailable("missing_leader"));
    };
    target["version"] = json!(b.version);
    target["automatic"] = json!(b.automatic);
    target["managed"] = json!(b.enabled);
    target["leader"] = json!(b.leader);
    target["profile"] = runtime.clone();
    target["account"] = json!(staffing::alias(env, &runtime));
    target["appointment"] = json!(b.appointments.get(&leader));
    target["name"] = db
        .query_row(
            "SELECT display_name FROM contact_directory WHERE agent=?",
            [&leader],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(Value::String)
        .unwrap_or_default();
    target["stopped"] = json!(b.dispatch.paused());
    if p.snapshot_id.is_some() {
        target["baseline"] = promotion::head(db, &uid)?;
    }
    let mut input;
    let mut result;
    if op == "create" {
        input = create(a, dispatch, intent::goal_read_only(call.turn, a))?;
        match bounded_paths(call.turn, a, &b) {
            Ok(Some(paths)) => input["write_paths"] = json!(paths),
            Ok(None) => {}
            Err(reason) => return Ok(Preview::Unavailable(reason)),
        }
        b.apply(&p, "0", &input)?;
        // A disposable ID makes the preview stable. The actual
        // work order ID is allocated only in the final write transaction.
        let inserted = b
            .orders
            .last_mut()
            .ok_or_else(|| Error::Request("missing_goal".into()))?;
        inserted.id = "new-goal".into();
        result = review_order(inserted);
        result["work_kind"] = input["work_kind"].clone();
        result["planning"] = input["planning"].clone();
        b.version += 1;
    } else {
        let i = match select(&b, a)? {
            Ok(i) => i,
            Err(q) => return Ok(q),
        };
        let o = &b.orders[i];
        if o.owner != leader || !o.owner_verified {
            return conflict("stale_goal_owner");
        }
        result = review_order(o);
        {
            input = json!({"action":op,"id":o.id});
            if op != "publish" {
                input["note"] = json!(field(a, "note")?)
            }
            if op == "accept" && o.integration.as_ref().is_some_and(|g| g["kind"] == "goal") {
                let g = &result["group"];
                input = json!({"action":"version.promote","id":o.id,"order_version":o.version,"integration_id":g["id"],
                    "revision":g["revision"],"snapshot_id":g["snapshot_id"],"verification_run":g["verification"]["run"],
                    "expected_instance":uid,"version":b.version,"note":field(a,"note")?,
                    "request_id":format!("chat-{}-version",sha256_hex(call.key()))});
                promotion::execute(db, &project, &uid, &input, None)?;
            } else {
                b.apply(&p, "0", &input)?;
            }
        }
    }
    if op == "create"
        && intent::goal_read_only(call.turn, a)
        && (a["work_kind"] == "change"
            || !input["write_paths"].as_array().is_some_and(Vec::is_empty))
    {
        return Ok(Preview::BlockedByIntent(
            intent::TurnDisposition::ExplicitHold,
        ));
    }
    let goal = field(&result, "id")?.to_owned();
    let o = &b.orders[b.index(&goal)?];
    result["blockers"] = json!(b.blockers(o, &p));
    result["next_state"] = if input["action"] == "version.promote" {
        json!("ACCEPTED")
    } else {
        json!(o.state)
    };
    Ok(Preview::Plan(
        json!({"kind":"goal","action":op,"dispatch":dispatch,"target":target,"order":result,
        "input":input}),
    ))
}

fn receipt(
    tx: &Transaction<'_>,
    r: &Value,
    mut out: ControlOutcome,
    order: &str,
    promoted: &Value,
) -> Result<ControlOutcome> {
    let e = &r["effect"];
    let project = field(&e["target"], "project")?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(tx, &p)?;
    let index = b.index(order)?;
    let o = &b.orders[index];
    // Freeze the same assignment, independent locks and next actor shown
    // by Work at this commit. A later appointment cannot rewrite a receipt.
    use crate::store::work::secretary;
    let profiles = secretary::overview_people(tx)?;
    let activity = secretary::Activity::current(tx, project, &b)?;
    let (_, stage) = secretary::order_activity(&b, &activity, &p.status, &profiles)
        .nth(index)
        .ok_or_else(|| Error::Request("missing_goal".into()))?;
    let owner = profiles
        .get(&o.owner)
        .filter(|(_, identity)| b.owner_verified(o, identity))
        .map(|_| &o.owner);
    let blocked = b
        .dispatch
        .reason(o)
        .or_else(|| stage.blockers.first().map(String::as_str));
    let queue_only = e["action"] == "create" && blocked.is_some();
    let step = json!({"kind":"goal","project":project,"instance":e["target"]["instance"],"id":order,
        "action":e["action"],"version":o.version,"state":o.state,"run":o.run,"delivery_run":o.delivery_run,
        "owner":owner,"actor":stage.actor,"next":stage.next,"blockers":stage.blockers,
        "queue_only":queue_only,"read_only":o.read_only || (!o.planning && o.write_paths.is_empty()),
        "board_version":b.version,"dispatch_intent":b.dispatch.intent(o),"planning":o.planning,"revision":promoted["revision"],"receipt_id":out.value["receipt_id"]});
    register(tx, field(r, "id")?, "goal", &step)?;
    out.value = json!({"kind":"goal","action":e["action"],"project":project,"goal":order,"version":o.version,
        "state":o.state,"claimed":o.run.is_some(),"execution":b.dispatch.intent(o),"planning":o.planning,"blocked":blocked,
        "owner":owner,"actor":stage.actor,"next":stage.next,"blockers":stage.blockers,
        "queue_only":queue_only,"read_only":o.read_only || (!o.planning && o.write_paths.is_empty()),
        "approved_revision":step["revision"]});
    Ok(out)
}

// An interrupted response to a byte-verified promotion must be reconciled
// by its exact logged request before any attempt to promote again.
pub(super) fn promoted(tx: &Transaction<'_>, r: &Value) -> Result<Option<ControlOutcome>> {
    let e = &r["effect"];
    let req = &e["input"];
    if r["tool"] != "chat_goal" || req["action"] != "version.promote" {
        return Ok(None);
    }
    let project = field(&e["target"], "project")?;
    let Some(reply) = replay(tx, project, "0", field(req, "request_id")?, req)? else {
        return Ok(None);
    };
    lookup::project_ref(tx, project, field(req, "expected_instance")?)?;
    receipt(
        tx,
        r,
        ControlOutcome::plain(Value::Null),
        field(req, "id")?,
        &reply,
    )
    .map(Some)
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    let e = &r["effect"];
    let target = &e["target"];
    let project = field(target, "project")?;
    let mut input = e["input"].clone();
    if input["action"] == "version.promote" {
        return Ok(ControlOutcome::plain(
            json!({"promote":{"project":project,"request":input}}),
        ));
    }
    delegation::reserve_root(tx, r)?;
    if input["action"] == "create" && e["dispatch_item"].is_object() {
        // A model-supplied outcome can neither reserve nor cancel a meeting.
        for key in ["meeting_first", "meeting_decision"] {
            input[key] = json!(e["dispatch_item"][key] == true);
        }
    }
    if e["dispatch_item"]["depends_on"].is_array() {
        input["depends_on"] = e["dispatch_item"]["depends_on"].clone();
    }
    let out = if input.is_object() {
        input["version"] = target["version"].clone();
        input["expected_instance"] = target["instance"].clone();
        input["request_id"] = json!(format!("chat-{id}-goal"));
        Store::work_tx(tx, project, "0", &input, None)?
    } else {
        ControlOutcome::plain(Value::Null)
    };
    let order = if e["action"] == "create" {
        field(&out.value, "id")?
    } else {
        field(&e["order"], "id")?
    }
    .to_owned();
    receipt(tx, r, out, &order, &Value::Null)
}
