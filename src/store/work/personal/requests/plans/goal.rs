//! A goal is reviewed against an immutable project, leader and baseline.
//! Reuse the work queue and single-goal grant validators. The model supplies
//! intended outcomes, never an actor, approval, command, or byte-level proof.
use super::*;

fn run_options(a: &Value) -> Result<(i64, i64, &str, bool)> {
    let count = integer(
        a.get("max_calls").or(Some(&json!(DEFAULT_GOAL_CALLS))),
        1,
        1024,
        "invalid_grant_budget",
    )?;
    let minutes = integer(
        a.get("minutes").or(Some(&json!(DEFAULT_GOAL_MINUTES))),
        1,
        525600,
        "invalid_grant_deadline",
    )?;
    let children = a
        .get("children")
        .map(|_| field(a, "children"))
        .transpose()?
        .unwrap_or("scope");
    if !matches!(children, "none" | "current" | "scope") {
        return invalid("invalid_child_scope");
    }
    Ok((count, minutes, children, flag(a, "meetings")?))
}

fn execution(call: &Call<'_>, uid: &str, id: &str) -> Result<Value> {
    let (count, minutes, children, meetings) = run_options(call.args)?;
    let deadline = call.turn["created_ms"]
        .as_i64()
        .ok_or_else(|| Error::Request("missing_start_time".into()))?
        + minutes * 60_000;
    Ok(
        json!({"action":"grant.preview","expected_instance":uid,"goal":id,"max_calls":count,
        "deadline_ms":deadline,"children":children,"meetings":meetings}),
    )
}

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
            "run" => matches!(o.state.as_str(), "READY" | "DRAFT" | "WAITING"),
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
    json!({"id":o.id,"version":o.version,"state":o.state,"outcome":o.outcome,"acceptance":o.acceptance,
        "scope":o.scope,"owner":o.owner,"require_independent":o.require_independent,"write_paths":o.write_paths,"delivery_run":o.delivery_run,
        "snapshot_id":o.snapshot_id,"commit":o.commit,"artifact_id":o.artifact_id,"result":o.result,
        "group":o.integration.as_ref().map(|g|json!({"id":g["id"],"revision":g["revision"],
            "snapshot_id":g["snapshot_id"],"verification":g["verification"]}))})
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
        _ => {}
    }
    let pending = "待项目负责人规划 · To be planned by the project lead";
    let scope = if a.get("scope").is_some() {
        field(a, "scope")?
    } else {
        pending
    };
    let acceptance = if a.get("acceptance").is_some() {
        field(a, "acceptance")?
    } else {
        pending
    };
    result["scope"] = json!(scope);
    result["acceptance"] = if a.get("verification").is_some() {
        json!(format!(
            "{acceptance}\nVerification · 验证  {}",
            field(a, "verification")?
        ))
    } else {
        json!(acceptance)
    };
    Ok(result)
}

fn checked_dispatch(a: &Value) -> Result<&str> {
    let op = field(a, "action")?;
    let dispatch = match op {
        "create" => a
            .get("dispatch")
            .map(|_| field(a, "dispatch"))
            .transpose()?
            .unwrap_or("queue"),
        "run" => "run",
        _ => "",
    };
    let mut allowed = vec!["action", "project"];
    match op {
        "create" if matches!(dispatch, "queue" | "run" | "register" | "execute" | "hold") => {
            allowed.extend([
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
            ])
        }
        "run" | "publish" => allowed.push("goal"),
        "accept" | "rework" => allowed.extend(["goal", "note"]),
        _ => return invalid("invalid_goal_action"),
    }
    if dispatch == "run" {
        allowed.extend(["max_calls", "minutes", "children", "meetings"])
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
    let dispatch = checked_dispatch(a)?;
    let paths = runs::grants(a, None)?;
    flag(a, "require_independent")?;
    if dispatch == "run" {
        run_options(a)?;
    }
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
    let Some(leader) = b.leader.clone() else {
        return Ok(Preview::Unavailable("appoint_project_leader_first"));
    };
    let Some(seat) = b.seats.get(&leader) else {
        return Ok(Preview::Unavailable("missing_leader"));
    };
    let runtime = json!(seat);
    target["version"] = json!(b.version);
    target["automatic"] = json!(b.automatic);
    target["managed"] = json!(b.enabled);
    target["leader"] = json!(leader);
    target["profile"] = runtime.clone();
    target["account"] = json!(staffing::alias(env, &runtime));
    // When a grant permits delegation, pin possible billable seats too.
    // Keep these details in the local decision. Only return the receipt.
    if dispatch == "run" && (a["children"] != "none" || a["meetings"] == true) {
        let mut team = BTreeMap::new();
        for (id, seat) in &b.seats {
            if id != &leader {
                let profile = json!(seat);
                team.insert(
                    id,
                    json!({"profile":profile,"account":staffing::alias(env, &profile)}),
                );
            }
        }
        target["team"] = json!(team);
    }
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
    target["grant"] = grants::Gate::load(db, &project, &b)?
        .summary()
        .unwrap_or_default();
    if p.snapshot_id.is_some() {
        target["baseline"] = promotion::head(db, &uid)?;
    }
    let mut input = Value::Null;
    let mut result;
    if op == "create" {
        input = create(a, dispatch, intent::investigation::read_only(call.turn))?;
        b.apply(&p, "0", &input)?;
        // A disposable ID makes the grant projection stable. The actual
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
        if op != "run" {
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
    if dispatch == "hold" && b.automatic {
        return Ok(Preview::BlockedByIntent(
            intent::TurnDisposition::ExplicitHold,
        ));
    }
    if matches!(dispatch, "run" | "queue" | "execute")
        && intent::investigation::read_only(call.turn)
        && (b.automatic
            || (op == "run" && !result["write_paths"].as_array().is_some_and(Vec::is_empty)))
    {
        return Ok(Preview::BlockedByIntent(
            intent::TurnDisposition::ExplicitHold,
        ));
    }
    let goal = field(&result, "id")?.to_owned();
    let mut grant = Value::Null;
    let mut budget = Value::Null;
    if dispatch == "run" {
        if !b.enabled {
            return Ok(Preview::Unavailable("resident_execution_managed_by_leader"));
        }
        if b.automatic {
            if op == "run"
                || ["max_calls", "minutes", "meetings", "children"]
                    .iter()
                    .any(|k| a.get(k).is_some())
            {
                return Ok(Preview::Unavailable("project_execution_already_active"));
            }
        } else {
            budget = execution(call, &uid, &goal)?;
            grant = grants::request(db, &p, &mut b, &budget)?.value;
            if grant["step"] != "authorize" {
                return Ok(Preview::Unavailable("other_grant_or_run_active"));
            }
            // The advanced preview ID contains an as-yet unallocated goal ID.
            grant.as_object_mut().unwrap().remove("review_id");
        }
    }
    let o = &b.orders[b.index(&goal)?];
    result["blockers"] = json!(b.blockers(o, &p));
    result["next_state"] = if input["action"] == "version.promote" {
        json!("ACCEPTED")
    } else if grant["publish"] == true {
        json!("READY")
    } else {
        json!(o.state)
    };
    Ok(Preview::Plan(
        json!({"kind":"goal","action":op,"dispatch":dispatch,"target":target,"order":result,
        "input":input,"budget":budget,"grant":grant,"execution_defaults":a.get("max_calls").is_none()||a.get("minutes").is_none()}),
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
    let o = &b.orders[b.index(order)?];
    let queue_only =
        e["action"] == "create" && e["dispatch"] == "queue" && b.enabled && !b.automatic;
    let step = json!({"kind":"goal","project":project,"instance":e["target"]["instance"],"id":order,
        "action":e["action"],"version":o.version,"state":o.state,"run":o.run,"delivery_run":o.delivery_run,
        "queue_only":queue_only,"read_only":o.write_paths.is_empty(),
        "board_version":b.version,"grant_id":out.value["grant_id"],"remaining":out.value["remaining"],
        "deadline_ms":out.value["deadline_ms"],"revision":promoted["revision"],"receipt_id":out.value["receipt_id"]});
    register(tx, field(r, "id")?, "goal", &step)?;
    out.value = json!({"kind":"goal","action":e["action"],"project":project,"goal":order,"version":o.version,
        "state":o.state,"claimed":o.run.is_some(),"execution":if b.automatic{"automatic"}else if e["grant"].is_object(){"goal"}else{"unchanged"},
        "queue_only":queue_only,"read_only":o.write_paths.is_empty(),
        "approved_revision":step["revision"],"remaining":step["remaining"],"deadline_ms":step["deadline_ms"]});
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
    if e["dispatch_item"]["depends_on"].is_array() {
        input["depends_on"] = e["dispatch_item"]["depends_on"].clone();
    }
    let mut out = if input.is_object() {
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
    if e["grant"].is_object() {
        let mut grant = e["budget"].clone();
        grant["goal"] = json!(order);
        let mut current = Store::work_tx(tx, project, "0", &grant, None)?.value;
        grant["review_id"] = current["review_id"].take();
        if let Some(map) = current.as_object_mut() {
            map.remove("review_id");
        }
        current["goal"] = e["grant"]["goal"].clone();
        if current != e["grant"] {
            return conflict("stale_grant_review");
        }
        grant["action"] = json!("grant.apply");
        grant["request_id"] = json!(format!("chat-{id}-authorize"));
        let authorized = Store::work_tx(tx, project, "0", &grant, None)?;
        out.events.extend(authorized.events);
        out.value = authorized.value;
    }
    receipt(tx, r, out, &order, &Value::Null)
}
