//! Non-order operations keep their native plan, executor and receipt. Link
//! each proposed effect to one authenticated call before exposing the review.
use super::*;

pub(super) fn handles(tool: &str) -> bool {
    !matches!(tool, "chat_order" | "chat_goal")
        && super::super::super::catalog::PlanTool::parse(tool).is_some()
}

// A follow-up may supply missing display details. Apply them to the
// expected roster before the usual equality check. Identity, role and
// order remain pinned, and explicit names/titles remain frozen.
fn fill_staffing_details(card: &mut Value, args: &Value) {
    let empty = |v: &Value| v.is_null() || v.as_array().is_some_and(Vec::is_empty);
    let input = &mut card["input"];
    let names = empty(&input["names"]) && args["names"].is_array();
    let titles = input["position"].is_null()
        && empty(&input["positions"])
        && (args["position"].is_string() || !empty(&args["positions"]));
    for (key, permitted) in [
        ("names", names),
        ("position", titles),
        ("positions", titles),
    ] {
        if permitted && args.get(key).is_some() {
            input[key] = args[key].clone();
        }
    }
    let mut hires = args["names"].as_array().into_iter().flatten();
    for (i, person) in card["staffing_people"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        if names && person["create"] == true {
            if let Some(name) = hires.next().filter(|_| person["generated"] == true) {
                person["name"] = name.clone();
                person["generated"] = json!(false);
            }
        }
        if titles {
            if let Some(title) = args["positions"].get(i).or_else(|| args.get("position")) {
                person["position"] = title.clone();
            }
        }
    }
}

pub(super) fn propose(
    call: &Call<'_>,
    origin: &Value,
    platform: &Value,
    capacity: i64,
) -> Result<ControlOutcome> {
    if call.tool == "chat_staffing" {
        if call.args["mode"] == "seats" {
            return plans::seats::propose(call, origin, platform);
        }
        if call.args["secretary_selection"] == false && call.args["standalone"] != true {
            return invalid("manager_staffing_unavailable");
        }
        if call.turn["draft_ref"].is_string() {
            return conflict("resume_requires_seats");
        }
    }
    let db = call.db;
    let mut args = call.args.clone();
    let input = args
        .as_object_mut()
        .ok_or_else(|| Error::Request("invalid_tool_arguments".into()))?;
    // Preserve the native key in the signed plan and replay identity. Older
    // clients already send it. Never choose between two supplied references.
    if call.tool == "chat_order"
        && action::ORDER_CONTROLS.iter().any(|(name, fields)| {
            input.get("action").and_then(Value::as_str) == Some(*name) && fields.contains(&"order")
        })
    {
        if let Some(id) = input.remove("order_id") {
            if input.insert("order".to_owned(), id).is_some() {
                return invalid("conflicting_order_references");
            }
        }
    }
    let mut item = match input.remove("item") {
        None => 1,
        Some(v) => integer(Some(&v), 1, i64::MAX, "invalid_dispatch_item")?,
    };
    let root = call.turn["root_question_id"].as_str();
    let kind = format!(
        "{}:{}",
        call.tool,
        args["action"]
            .as_str()
            .or_else(|| args["mode"].as_str())
            .unwrap_or("propose")
    );
    let prior=db.query_row("SELECT m.operation_id,m.op_kind,m.item,c.args FROM dispatch_call_items m
        JOIN dispatch_sources s ON s.id=m.source_id JOIN chat_calls c ON c.id=m.call_id
        WHERE s.issuer='0' AND s.device='local' AND s.request=? AND s.session=? AND s.audience=? AND s.sealed=1
         AND (m.question_id=? OR (? IS NULL AND m.op_kind=? AND m.item=?))",
        params![items::parent(call.turn)?,call.session(),field(&origin["to"],"identity")?,root,root,kind,item],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,stored_json(r.get(3)?)?))).optional()?;
    let bound = call.turn["operation_id"].as_str();
    let mut roster = None;
    let operation = if let Some((op, old_kind, slot, original)) = prior {
        if bound.is_some_and(|id| id != op || (call.args.get("item").is_some() && item != slot)) {
            return conflict("resume_requires_bound_item");
        }
        item = slot;
        let latest = db.query_row(
            &format!(
                "{REQUEST} WHERE turn=? AND body->>'operation_id'=? ORDER BY seq DESC LIMIT 1"
            ),
            params![items::parent(call.turn)?, op],
            read,
        )?;
        let edited = |r: &Value| {
            r["kind"] == "plan"
                && r["state"] == "superseded"
                && r["decision"]["decision"] == "edit"
                && r["reviewed_operation"] == true
        };
        let answering = bound.is_some()
            && (edited(&latest) || (latest["kind"] == "question" && latest["state"] == "answered"))
            && latest["id"] == call.turn["resume_decision_id"]
            && latest["receipt"]["resume_id"] == call.turn["request_id"];
        // A generic question owns its answer but does not replace the
        // authenticated tool, frozen arguments or the user's edit.
        let clarified = answering && latest["tool"] == "chat_question";
        let mut latest = if clarified {
            db.query_row(&format!("{REQUEST} WHERE turn=? AND session=? AND body->>'root_question_id'=? AND body->>'operation_id'=? AND body->>'tool'!='chat_question' ORDER BY seq DESC LIMIT 1"),
                params![items::parent(call.turn)?,call.session(),root,op], read)
                .optional()?.ok_or_else(||Error::Conflict("resume_requires_bound_item".into()))?
        } else {
            latest
        };
        if answering && call.tool == "chat_staffing" {
            if clarified && latest["staffing_people"].is_array() {
                fill_staffing_details(&mut latest, &args);
            }
            roster = latest.get("staffing_people").cloned();
        }
        let editing = edited(&latest);
        if latest["tool"] != call.tool {
            return conflict("resume_requires_bound_item");
        }
        let mut revised_mode = false;
        if let Some(bound) = bound {
            let question = get(db, field(call.turn, "resume_decision_id")?)?;
            if question["operation_id"] != bound
                || question["receipt"]["resume_id"] != call.key()
                || !((question["kind"] == "question" && question["state"] == "answered")
                    || (question["kind"] == "plan"
                        && question["state"] == "superseded"
                        && question["reviewed_operation"] == true
                        && question["decision"]["decision"] == "edit"))
                || question["root_question_id"] != call.turn["root_question_id"]
            {
                return conflict("resume_requires_bound_item");
            }
            let question = if answering { &latest } else { &question };
            if let Some(option) = plans::choices::selected(question, &question["decision"])? {
                plans::choices::resolve(&question["input"], option, &mut args)?;
                revised_mode = option["field"] == "mode";
            }
            if answering {
                // Check previous choices too. A second question cannot silently
                // bind a replacement account, appointment or namesake.
                let mut rows=db.prepare(&format!("{REQUEST} WHERE turn=? AND body->>'operation_id'=? AND kind='question' AND state='answered' AND body->>'office_options' IS NOT NULL"))?;
                for row in rows.query_map(params![items::parent(call.turn)?, op], read)? {
                    let q = row?;
                    if let Some(option) = plans::choices::selected(&q, &q["decision"])? {
                        plans::choices::check(db, &q, option)?;
                    }
                }
            }
        }
        if old_kind != kind
            && !revised_mode
            && !(bound.is_some()
                && args["mode"].is_string()
                && latest["input"]["mode"] == args["mode"]
                && latest["input"]["action"] == args["action"])
        {
            return conflict("resume_requires_bound_item");
        }
        if answering && !editing && latest["office_options"].is_null() {
            // The model picker is a request for a decision, not a permanent
            // staffing constraint. Consume it only for the selected option
            // on this exact leaf. A later clarification keeps that choice.
            let picker = call.tool == "chat_staffing";
            let selecting = picker && latest["choice_options"].is_array();
            if selecting {
                let selected = latest["decision"]["choices"][0]
                    .as_u64()
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| latest["choice_options"].get(i as usize))
                    .ok_or_else(|| Error::Conflict("dispatch_item_changed".into()))?;
                if !selected["candidate_ref"].is_string()
                    || args["candidate_ref"] != selected["candidate_ref"]
                    || !args["effort"].is_null() && args["effort"] != selected["effort"]
                    || args
                        .get("choice_list_version")
                        .is_some_and(|v| *v != latest["list_version"])
                    || args.get("choose_model").is_some_and(|v| *v != false)
                {
                    return conflict("dispatch_item_changed");
                }
                if selected["effort"].is_string() {
                    args["effort"] = selected["effort"].clone();
                }
            }
            // A clarification fills gaps. It cannot silently replace a supplied target.
            let frozen = if latest["input"].is_object() {
                &latest["input"]
            } else {
                &original
            };
            for (key, value) in frozen.as_object().into_iter().flatten() {
                if selecting
                    && matches!(
                        key.as_str(),
                        "choose_model" | "candidate_ref" | "choice_list_version"
                    )
                {
                    continue;
                }
                if !value.is_null() && args[key] != *value {
                    return conflict("dispatch_item_changed");
                }
            }
        } else if !answering {
            let same = if root.is_some() && latest["call_turn"] == call.key() {
                latest["input"] == args
            } else {
                original == args
            };
            let state = match latest["state"].as_str() {
                _ if !same => "conflict",
                Some("pending" | "deferred") if latest["kind"] == "question" => "needs_input",
                Some("pending" | "deferred") => "needs_review",
                _ => field(&latest, "state")?,
            };
            return Ok(ControlOutcome::plain(
                json!({"operation_id":op,"item":slot,"state":state,
                "replay":same,"request":latest["id"],"revision":latest["revision"],
                "root_question_id":latest["root_question_id"],"tool":call.tool}),
            ));
        }
        op
    } else {
        if bound.is_some() {
            return conflict("resume_requires_bound_item");
        }
        if root.is_some() {
            item=db.query_row("SELECT coalesce(max(m.item),0)+1 FROM dispatch_call_items m
                JOIN dispatch_sources s ON s.id=m.source_id WHERE s.request=? AND s.issuer='0' AND s.device='local' AND m.op_kind=?",
                params![items::parent(call.turn)?,kind],|r|r.get(0))?;
        }
        mint_random_hex(16)?
    };
    let mut t = call.turn.clone();
    if let Some(rows) = roster {
        t["staffing_people"] = rows;
    }
    t["review_operation"] = json!(operation);
    t["text"] = origin["text"].clone();
    let proposal = Call {
        turn: &t,
        args: &args,
        id: call.id.clone(),
        ..*call
    };
    let mut result = plans::propose(&proposal, platform, capacity)?;
    // Inspection and discovery have not produced a proposal yet.
    if result["request"].is_string() {
        if bound.is_none() {
            let source = source(db, origin)?;
            map_call(&proposal, &source, &kind, item, &operation)?;
            if root.is_none() && result["state"] == "needs_input" {
                db.execute("UPDATE dispatch_call_items SET question_id=? WHERE operation_id=? AND question_id IS NULL",
                    params![field(&result,"root_question_id")?,operation])?;
            }
        }
        if call.tool == "chat_project"
            && args["assignment_ref"].is_string()
            && result["state"] == "needs_review"
        {
            assignment::creation::attach(db, field(&result, "request")?)?;
        }
        let marker = result.as_object_mut().unwrap().remove("_card_commit");
        if marker.is_none() {
            result["item"] = json!(item);
        }
        result["operation_id"] = json!(operation);
        db.execute(
            "UPDATE chat_calls SET result=? WHERE id=? AND turn=?",
            params![result.to_string(), call.id, call.key()],
        )?;
        if let Some(marker) = marker {
            result["_card_commit"] = marker;
        }
    }
    Ok(ControlOutcome::plain(result))
}

// Reapply exactly the same conversion during approval. The signed review
// keeps the original arguments, including the routing choice and versions.
pub(in crate::store::work::personal::requests) fn native_args(call: &Call<'_>) -> Result<Value> {
    let mut args = call.args.clone();
    let input = args
        .as_object_mut()
        .ok_or_else(|| Error::Request("invalid_tool_arguments".into()))?;
    if call.tool == "chat_staffing"
        && input
            .remove("secretary_selection")
            .is_some_and(|v| !v.is_boolean())
    {
        return invalid("invalid_selection_source");
    }
    if call.tool != "chat_order" {
        return Ok(args);
    }
    let action = field(call.args, "action")?;
    let Some((_, fields)) = action::ORDER_CONTROLS
        .iter()
        .find(|(name, _)| *name == action)
    else {
        return invalid("invalid_order_action");
    };
    for &key in *fields {
        if matches!(key, "order" | "question_id" | "integration_id" | "scope_id") {
            field(call.args, key)?;
        }
    }
    let uid = field(call.args, "project_ref")?;
    let frozen = call.turn["project_refs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["project_ref"] == uid)
        .ok_or_else(|| Error::Conflict("outside_appointment".into()))?;
    let live = snapshot(call.db, call.turn)?;
    if !live.as_array().into_iter().flatten().any(|p| {
        p["project_ref"] == uid
            && [
                "project",
                "manager_version",
                "leader",
                "appointment",
                "manager",
                "manager_epoch",
            ]
            .iter()
            .all(|k| p[*k] == frozen[*k])
    }) {
        return conflict("appointment_changed");
    }
    let name = field(frozen, "project")?;
    let project = Store::query_project(call.db, name)?
        .ok_or_else(|| Error::Conflict("stale_project_instance".into()))?;
    let board = Board::load(call.db, &project)?;
    if input.remove("board_version") != Some(json!(board.version)) {
        return conflict("board_version_changed");
    }
    input.remove("project_ref");
    if input.insert("project".to_owned(), json!(name)).is_some() {
        return invalid("unexpected_project");
    }
    // Reject out-of-variant fields here, before native model-setting
    // validation. Never strip a constraint to make a proposal fit.
    if input.keys().any(|key| {
        !matches!(key.as_str(), "action" | "project" | "note") && !fields.contains(&key.as_str())
    }) {
        return invalid("invalid_order_control_fields");
    }
    if fields.contains(&"order") && !board.orders.iter().any(|o| call.args["order"] == o.id) {
        return conflict("unknown_order");
    }
    if let Some(ids) = call.args.get("orders").filter(|_| action == "clear_queue") {
        if !ids.as_array().is_some_and(|ids| {
            !ids.is_empty()
                && ids
                    .iter()
                    .all(|id| board.orders.iter().any(|o| *id == o.id))
        }) {
            return conflict("unknown_order");
        }
    }
    Ok(args)
}
