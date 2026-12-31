//! Scheduling and reviewed actions on a specific existing object. No title, ordinal or
//! conversation text is a selector. Only the operator receives the preview.
use super::*;
use action::ExistingGoal;

fn preview(db: &Connection, t: &Value, tool: &str, spec: &Value, operation: &str) -> Result<Value> {
    if tool == "chat_follow" {
        return follow::preview(db, t, spec);
    }
    if tool == "chat_order" {
        return order::preview(db, t, spec);
    }
    let spec: ExistingGoal = decode(spec.to_string())?;
    if t["model"]["origin"] != "secretary" {
        return conflict("office_dispatch_not_authorized");
    }
    let (target, _) = project_grant(db, t, &spec.project_ref, None)?;
    let name = field(&target, "project")?;
    let p = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    if p.status != "active" || migration_pending(db, name)? {
        return conflict("inactive_project");
    }
    let mut b = Board::load(db, &p)?;
    let i = b.index(&spec.order_id)?;
    let order = &b.orders[i];
    if order.parent.is_some()
        || !order.owner_verified
        || target["leader"] != order.owner
        || json!(order.version) != spec.revision
    {
        return conflict("stale_goal_revision");
    }
    let mut input = json!({"action":spec.action,"id":order.id});
    if let Some(note) = &spec.note {
        input["note"] = json!(note);
    }
    let mut review = plans::goal::review_order(order);
    let mut context = json!({"project":name,"instance":spec.project_ref,"version":b.version,
        "leader":target["leader"],"appointment":target["appointment"]});
    context["grant"] = target["manager_version"].clone();
    if spec.action == action::ExistingAction::Accept
        && order
            .integration
            .as_ref()
            .is_some_and(|g| g["kind"] == "goal")
    {
        context["baseline"] = promotion::head(db, &spec.project_ref)?;
        if let Some(previous) = order.feedback.last().filter(|v| v["by"] == "0") {
            review["last_rework"] = json!({"version":previous["version"], "note":previous["note"]});
        }
        input = plans::goal::promotion_request(
            &review,
            &spec.project_ref,
            b.version,
            field(&input, "note")?,
            format!("dispatch-{operation}-version"),
        );
        promotion::execute(db, name, &spec.project_ref, &input, None)?;
        review["next_state"] = json!("ACCEPTED");
    } else {
        b.apply(&p, "0", &input)?;
        review["next_state"] = json!(b.orders[i].state);
    }
    Ok(json!({"kind":"goal","target":context,"action":spec.action,"order":review,"input":input}))
}

pub(super) fn propose(
    tx: &Transaction<'_>,
    call: &Call<'_>,
    source: &str,
    spec: &Value,
    mut item: i64,
) -> Result<ControlOutcome> {
    // A pending create already owns its operation. Its answer cannot be
    // redirected to a different action.
    if call.turn["operation_id"].is_string() {
        return conflict("resume_requires_bound_item");
    }
    let root = call.turn["root_question_id"].as_str();
    let db = call.db;
    let name = field(spec, "action")?;
    let dismiss = call.tool == "chat_follow";
    let kind = if dismiss {
        "chat_follow:dismiss"
    } else if call.tool == "chat_order" && name == "create" {
        "child"
    } else {
        name
    };
    let prior = db.query_row(
        "SELECT m.operation_id,m.op_kind,c.id,q.id FROM dispatch_call_items m
         JOIN chat_calls c ON c.id=m.call_id LEFT JOIN chat_requests q ON q.call_id=m.call_id
         AND q.body->>'operation_id'=m.operation_id AND q.kind='plan'
         WHERE m.source_id=?1 AND (m.question_id=?2 OR (?2 IS NULL AND m.question_id IS NULL AND m.op_kind=?3 AND m.item=?4))",
        params![source,root,kind,item],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?))).optional()?;
    if let Some((op, previous, original_call, request)) = prior {
        if previous != kind {
            return conflict("resume_already_consumed");
        }
        let mut result = if let Some(id) = request {
            let q = get(db, &id)?;
            if &q["input"] != spec {
                json!({"state":"conflict","reason":"dispatch_item_changed"})
            } else if q["receipt"].is_object() {
                q["receipt"].clone()
            } else if matches!(
                q["state"].as_str(),
                Some("pending" | "deferred" | "item_pending" | "item_deferred")
            ) {
                json!({"state":"needs_review","request":id,"revision":q["revision"],"root_question_id":q["root_question_id"]})
            } else {
                json!({"state":q["state"]})
            }
        } else {
            // Direct operations own a receipt, not a review card. Never execute
            // again against a newer board or accept a different operation.
            let (input, receipt) = db
                .query_row(
                    "SELECT args,result FROM chat_calls WHERE id=? AND tool='chat_order'
                 AND result->>'operation_id'=? AND result->>'state'='done'",
                    params![original_call, op],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
                .ok_or_else(|| Error::Conflict("unbound_dispatch_item".into()))?;
            let (_, saved) = action::decode_order(&stored_json(input)?, entry(call.turn)?)?;
            if call.tool != "chat_order" || json!(saved) != *spec {
                json!({"state":"conflict","reason":"dispatch_item_changed"})
            } else {
                stored_json(receipt)?
            }
        };
        result["operation_id"] = json!(op);
        result["replay"] = json!(true);
        return Ok(ControlOutcome::plain(call.record(
            &json!({"kind":if dismiss {"open_matters"} else {"goal"}}),
            result,
        )?));
    }
    if let Some(root) = root {
        if db.query_row("SELECT EXISTS(SELECT 1 FROM chat_requests WHERE body->>'call_turn'=? AND body->>'root_question_id'=? AND kind='question')",
            params![call.key(),root],|r|r.get::<_,bool>(0))? {return conflict("resume_already_consumed");}
        item=db.query_row("SELECT coalesce(max(item),0)+1 FROM dispatch_call_items WHERE source_id=? AND op_kind=?",params![source,kind],|r|r.get(0))?;
    }
    let op = mint_random_hex(16)?;
    let effect = preview(db, call.turn, call.tool, spec, &op)?;
    if dismiss
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_requests WHERE identity=? AND kind='plan'
          AND state IN ('item_pending','item_deferred') AND body->>'matter_dismiss'=1
          AND body->>'$.effect.matter_id'=? AND body->>'$.effect.revision'=?)",
            params![
                field(&call.turn["to"], "identity")?,
                field(&effect, "matter_id")?,
                effect["revision"].as_i64()
            ],
            |r| r.get::<_, bool>(0),
        )?
    {
        return conflict("item_request_pending");
    }
    // Only the four typed scheduling operations arrive here as chat_order.
    // preview validates the original grant, live appointment, board and scope.
    // receipt() has inherited any disclosures from the parent turn.
    if call.tool == "chat_order"
        && !(call.secretary() && matches!(name, "create" | "reassign"))
        && call.turn["review_required"] != true
        && spec["review"] != "before_dispatch"
    {
        let mut out = commit_order(tx, &op, &effect, spec)?;
        out.value = call.record(&json!({"kind":"goal"}), out.value)?;
        map_call(call, source, kind, item, &op)?;
        return Ok(out);
    }
    let mut envelope = json!({"identity":call.turn["to"]["identity"],"session":call.session(),"source_turn":items::parent(call.turn)?});
    if call.turn["review_required"] == true {
        envelope["review"] = json!("before_dispatch");
        envelope["review_sources"] = call.turn["review_sources"].clone();
    }
    let digest = sha256_hex(&json!([op, effect, envelope]).to_string());
    let mut details = json!({"operation_id":op,"effect":effect,"envelope":envelope,
        "review_id":digest,"input":spec,"original":call.turn["prompt"]});
    let resource = if dismiss {
        details["matter_dismiss"] = json!(true);
        json!({"kind":"matter_dismiss"})
    } else {
        details["existing_goal"] = json!(true);
        json!({"kind":"goal_review"})
    };
    let mut reply = call.ask("plan", &resource, details)?;
    map_call(call, source, kind, item, &op)?;
    reply["operation_id"] = json!(op);
    Ok(ControlOutcome::plain(reply))
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    parent: &Value,
    q: &Value,
    req: &Value,
    proof: Option<&crate::snapshot::VersionProof>,
) -> Result<ControlOutcome> {
    provenance::check_review(tx, parent, q, req)?;
    let op = field(q, "operation_id")?;
    let effect = preview(tx, parent, field(q, "tool")?, &q["input"], op)?;
    if effect!=q["effect"] || q["review_id"]!=sha256_hex(&json!([op,effect,q["envelope"]]).to_string())
        || !tx.query_row("SELECT EXISTS(SELECT 1 FROM dispatch_call_items m JOIN dispatch_sources s ON m.source_id=s.id
           WHERE m.operation_id=? AND m.call_id=? AND s.request=? AND s.session=? AND s.audience=? AND s.sealed=1)",
           params![op,field(q,"call_id")?,field(q,"turn")?,field(q,"session")?,field(&parent["to"],"identity")?],|r|r.get::<_,bool>(0))? {
        return conflict("stale_review");
    }
    if q["matter_dismiss"] == true {
        return follow::apply(tx, parent, op, &effect);
    }
    if effect["input"]["action"] == "version.promote" {
        // No decision is written until immutable bytes have been verified
        // outside the worker and this exact review has been checked again.
        let target = &effect["target"];
        let project = field(target, "project")?;
        let uid = field(target, "instance")?;
        let input = &effect["input"];
        let Some(proof) = proof else {
            return Ok(ControlOutcome::plain(json!({"verify_submission":{
                "project":project,"instance":uid,"from":target["baseline"]["snapshot_id"],
                "to":input["snapshot_id"]}})));
        };
        let mut out = promotion::execute(tx, project, uid, input, Some(proof))?;
        out.value = json!({"state":"done","operation_id":op,"order_id":input["id"],
            "order_state":"ACCEPTED","approved_revision":out.value["revision"]});
        return Ok(out);
    }
    commit_order(tx, op, &effect, &q["input"])
}

fn commit_order(
    tx: &Transaction<'_>,
    op: &str,
    effect: &Value,
    spec: &Value,
) -> Result<ControlOutcome> {
    let project = field(&effect["target"], "project")?;
    let mut input = effect["input"].clone();
    input["request_id"] = json!(format!("dispatch-{op}"));
    input["version"] = effect["target"]["version"].clone();
    input["expected_instance"] = effect["target"]["instance"].clone();
    let mut out = Store::work_tx(tx, project, "0", &input, None)?;
    out.value = json!({"state":"done","operation_id":op,"order_id":out.value.get("id").unwrap_or(&spec["order_id"]),
        "order_state":effect["order"]["next_state"],"result":out.value});
    Ok(out)
}
