//! Reviewed actions on a specific existing goal. No title, ordinal or
//! conversation text is a selector. Only the operator receives the preview.
use super::*;
use action::ExistingGoal;

fn preview(db: &Connection, t: &Value, tool: &str, spec: &Value) -> Result<Value> {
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
    // Snapshot promotion needs a separate version proof. Never turn it
    // into a bare acceptance of the order.
    if spec.action == action::ExistingAction::Accept
        && order
            .integration
            .as_ref()
            .is_some_and(|x| x["kind"] == "goal")
    {
        return conflict("version_approval_required");
    }
    let mut input = json!({"action":spec.action,"id":order.id});
    if let Some(note) = &spec.note {
        input["note"] = json!(note);
    }
    let mut review = plans::goal::review_order(order);
    let mut context = json!({"project":name,"instance":spec.project_ref,"version":b.version,
        "leader":target["leader"],"appointment":target["appointment"]});
    context["grant"] = target["manager_version"].clone();
    b.apply(&p, "0", &input)?;
    review["next_state"] = json!(b.orders[i].state);
    Ok(json!({"kind":"goal","target":context,"action":spec.action,"order":review,"input":input}))
}

pub(super) fn propose(
    call: &Call<'_>,
    source: &str,
    spec: &Value,
    item: i64,
) -> Result<ControlOutcome> {
    if call.turn["resume_id"].is_string() {
        return conflict("office_dispatch_not_authorized");
    }
    let db = call.db;
    let name = field(spec, "action")?;
    let kind = if call.tool == "chat_order" && name == "create" {
        "child"
    } else {
        name
    };
    if let Some((op,id))=db.query_row(
        "SELECT m.operation_id,q.id FROM dispatch_call_items m JOIN chat_requests q ON q.call_id=m.call_id
         AND q.body->>'operation_id'=m.operation_id WHERE m.source_id=? AND m.op_kind=? AND m.item=?",
        params![source,kind,item],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()? {
        let q=get(db,&id)?;
        let mut result=if &q["input"]!=spec {
            json!({"state":"conflict","reason":"dispatch_item_changed"})
        } else if q["receipt"].is_object() {
            q["receipt"].clone()
        } else if matches!(q["state"].as_str(),Some("pending"|"deferred")){
            json!({"state":"needs_review","request":id,"revision":q["revision"]})
        } else {json!({"state":q["state"]})};
        result["operation_id"]=json!(op);
        result["replay"]=json!(true);
        return Ok(ControlOutcome::plain(call.record(&json!({"kind":"goal"}),result)?));
    }
    let effect = preview(db, call.turn, call.tool, spec)?;
    let op = mint_random_hex(16)?;
    let mut envelope = json!({"identity":call.turn["to"]["identity"],"session":call.session(),"source_turn":call.key()});
    if call.turn["review_required"] == true {
        envelope["review"] = json!("before_dispatch");
        envelope["review_sources"] = call.turn["review_sources"].clone();
    }
    let digest = sha256_hex(&json!([op, effect, envelope]).to_string());
    let mut reply = call.ask(
        "plan",
        &json!({"kind":"goal_review"}),
        json!({"operation_id":op,"existing_goal":true,"effect":effect,"envelope":envelope,
        "review_id":digest,"input":spec,"original":call.turn["prompt"]}),
    )?;
    if db.execute(
        "INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,call_id)
        SELECT s.id,2,?,?,?,c.id FROM dispatch_sources s JOIN chat_calls c ON c.session=s.session
        AND c.turn=s.request AND c.tool=? WHERE s.id=? AND s.sealed=1 AND c.id=?",
        params![kind, item, op, call.tool, source, call.id],
    )? != 1
    {
        return conflict("unbound_dispatch_item");
    }
    reply["operation_id"] = json!(op);
    Ok(ControlOutcome::plain(reply))
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    parent: &Value,
    q: &Value,
    req: &Value,
) -> Result<ControlOutcome> {
    provenance::check_review(tx, parent, q, req)?;
    let op = field(q, "operation_id")?;
    let effect = preview(tx, parent, field(q, "tool")?, &q["input"])?;
    if effect!=q["effect"] || q["review_id"]!=sha256_hex(&json!([op,effect,q["envelope"]]).to_string())
        || !tx.query_row("SELECT EXISTS(SELECT 1 FROM dispatch_call_items m JOIN dispatch_sources s ON m.source_id=s.id
           WHERE m.operation_id=? AND m.call_id=? AND s.request=? AND s.session=? AND s.audience=? AND s.sealed=1)",
           params![op,field(q,"call_id")?,field(q,"turn")?,field(q,"session")?,field(&parent["to"],"identity")?],|r|r.get::<_,bool>(0))? {
        return conflict("stale_review");
    }
    let project = field(&effect["target"], "project")?;
    let mut input = effect["input"].clone();
    input["request_id"] = json!(format!("dispatch-{op}"));
    input["version"] = effect["target"]["version"].clone();
    input["expected_instance"] = effect["target"]["instance"].clone();
    let mut out = Store::work_tx(tx, project, "0", &input, None)?;
    out.value = json!({"state":"done","operation_id":op,"order_id":out.value.get("id").unwrap_or(&q["input"]["order_id"]),
        "order_state":effect["order"]["next_state"],"result":out.value});
    Ok(out)
}
