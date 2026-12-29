//! Keep each action tied to one accepted call and a versioned project.
//! The full impact belongs to the operator's review, never to the model.
use super::*;

fn preview(db: &Connection, turn: &Value, tool: &str, a: &Value) -> Result<Value> {
    let action = field(a, "action")?;
    if !is_direct(turn) || !allows(DIRECT, tool, Some(action)) {
        return conflict("office_dispatch_not_authorized");
    }
    let uid = field(a, "project_ref")?;
    let scope = Scope::load(db, turn, uid)?;
    let target = json!({"project":scope.project.name,"instance":uid,"version":scope.board.version,
        "leader":scope.target["leader"],"appointment":scope.target["appointment"],"epoch":scope.manager["epoch"]});
    match tool {
        "chat_staffing" => {
            models::check_fields(a, &["action", "project_ref", "candidate_ref", "item"])?;
            let key = field(a, "candidate_ref")?;
            let person = scope
                .rows(db, uid, "candidates")?
                .into_iter()
                .find(|c| c["candidate_ref"] == key)
                .ok_or_else(|| Error::Conflict("outside_delegation".into()))?;
            Ok(json!({"kind":"nomination","target":target,"action":action,"candidate":person}))
        }
        "chat_meeting" => {
            models::check_fields(
                a,
                &[
                    "action",
                    "project_ref",
                    "goal",
                    "topic",
                    "question",
                    "impact",
                    "options",
                    "item",
                ],
            )?;
            if !a["options"]
                .as_array()
                .is_some_and(|opts| (2..=8).contains(&opts.len()))
            {
                return invalid("invalid_meeting_options");
            }
            if !scope.board.seats.keys().all(|id| scope.visible_member(id)) {
                return conflict("appointment_changed");
            }
            let mut input = json!({"action":"meeting.open","expected_instance":uid,"version":scope.board.version,
                "kind":"reserved","include_manager":true,"topic":field(a,"topic")?,"goal":field(a,"goal")?,
                "question":field(a,"question")?,"impact":field(a,"impact")?,"options":a["options"]});
            let review =
                meetings::chat::manager_proposal(db, &scope.project, &scope.board, &mut input)?;
            Ok(
                json!({"kind":"meeting","target":target,"action":action,"review":review,"input":input}),
            )
        }
        "chat_coordination" => {
            models::check_fields(a, &["action", "project_ref", "conflict_ref", "item"])?;
            let key = field(a, "conflict_ref")?;
            let mut row = scope
                .conflicts(db, uid)?
                .into_iter()
                .find(|row| row["conflict_ref"] == key)
                .ok_or_else(|| Error::Conflict("coordination_changed".into()))?;
            if action == "move" && row["runnable"] != true {
                return conflict("no_ready_alternative");
            }
            if action == "move" && turn["review_required"] == true {
                director::coordination::owner::describe_move(
                    db,
                    &row["candidate"].clone(),
                    &mut row,
                )?;
            }
            Ok(json!({"kind":"coordination","target":target,"action":action,"review":row}))
        }
        _ => invalid("tool_not_available"),
    }
}

fn apply(tx: &Transaction<'_>, effect: &Value, op: &str) -> Result<ControlOutcome> {
    let mut out = match effect["kind"].as_str() {
        Some("nomination") => ControlOutcome::plain(json!({"state":"recommendation_recorded",
            "candidate_ref":effect["candidate"]["candidate_ref"],"roster_changed":false})),
        Some("meeting") => {
            let mut input = effect["input"].clone();
            input["request_id"] = json!(format!("dispatch-{op}"));
            let mut out =
                Store::work_tx(tx, field(&effect["target"], "project")?, "0", &input, None)?;
            out.value = json!({"state":"done","meeting_id":out.value["meeting_id"],"phase":out.value["phase"]});
            out
        }
        Some("coordination") if effect["action"] == "wait" => ControlOutcome::plain(
            json!({"state":"done","decision":"wait","priority_changed":false}),
        ),
        Some("coordination") if effect["action"] == "move" => {
            let m = director::appointment(tx)?;
            let mut plan = effect["review"].clone();
            plan["agent"] = m["agent"].clone();
            plan["epoch"] = effect["target"]["epoch"].clone();
            plan["proposal_id"] = json!(op);
            let mut out = director::coordination::scoped_move(tx, &m, &plan)?;
            out.value = json!({"state":out.value["status"],"order_id":plan["candidate"]["order"],
                "version":out.value["version"],"priority_changed":false});
            out
        }
        _ => return conflict("invalid_review"),
    };
    out.value["operation_id"] = json!(op);
    Ok(out)
}

pub(in crate::store::work::personal::requests::v2) fn propose(
    tx: &Transaction<'_>,
    call: &Call<'_>,
    origin: &Value,
) -> Result<ControlOutcome> {
    let source = source(tx, origin)?;
    let kind = call.tool;
    let root = call.turn["root_question_id"].as_str();
    if call.turn["operation_id"].is_string() {
        return conflict("resume_requires_bound_item");
    }
    let mut item = match call.args.get("item") {
        Some(v) => integer(Some(v), 1, i64::MAX, "invalid_dispatch_item")?,
        None => 1,
    };
    if let Some((op, tool, args, result)) = tx
        .query_row(
            "SELECT m.operation_id,c.tool,c.args,c.result
      FROM dispatch_call_items m JOIN chat_calls c ON c.id=m.call_id
      WHERE m.source_id=?1 AND (m.question_id=?2 OR (?2 IS NULL AND m.op_kind=?3 AND m.item=?4))",
            params![source, root, kind, item],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    stored_json(r.get(2)?)?,
                    stored_json(r.get(3)?)?,
                ))
            },
        )
        .optional()?
    {
        let mut replay = if args != *call.args || tool != kind {
            json!({"state":"conflict","reason":"dispatch_item_changed"})
        } else if let Some(id) = result["request"].as_str() {
            let q = get(tx, id)?;
            if q["receipt"].is_object() {
                q["receipt"].clone()
            } else if matches!(q["state"].as_str(), Some("pending" | "deferred")) {
                result
            } else {
                json!({"state":q["state"]})
            }
        } else {
            result
        };
        replay["operation_id"] = json!(op);
        replay["replay"] = json!(true);
        return Ok(ControlOutcome::plain(
            call.record(&json!({"kind":kind}), replay)?,
        ));
    }
    if let Some(root) = root {
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM chat_requests WHERE body->>'call_turn'=? AND body->>'root_question_id'=? AND kind='question')",
            params![call.key(),root],|r|r.get::<_,bool>(0))? {return conflict("resume_already_consumed");}
        item=tx.query_row("SELECT coalesce(max(item),0)+1 FROM dispatch_call_items WHERE source_id=? AND op_kind=?",params![source,kind],|r|r.get(0))?;
    }
    let effect = preview(tx, origin, kind, call.args)?;
    let op = mint_random_hex(16)?;
    let mut outcome = if kind == "chat_coordination" && origin["review_required"] != true {
        let mut out = apply(tx, &effect, &op)?;
        out.value = call.record(&json!({"kind":kind}), out.value)?;
        out
    } else {
        let sources = &origin["review_sources"];
        let digest = sha256_hex(&json!([op, effect, sources, call.args]).to_string());
        ControlOutcome::plain(call.ask("plan",&json!({"kind":"manager_proposal"}),
            json!({"manager_direct":true,"operation_id":op,"review_id":digest,"review_sources":sources,
            "effect":effect,"original":origin["prompt"],"input":call.args}))?)
    };
    if tx.execute("INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,call_id,question_id)
        SELECT s.id,2,?1,?2,?3,c.id,?4 FROM dispatch_sources s JOIN chat_calls c ON c.session=s.session
        JOIN personal_turns t ON t.request_id=c.turn AND t.identity=s.audience
        WHERE s.id=?5 AND s.sealed=1 AND c.id=?6 AND c.tool=?1 AND s.request=?7 AND
            ((c.turn=s.request AND ?4 IS NULL) OR (t.body->>'parent_turn'=s.request AND t.body->>'resume_id'=c.turn AND t.body->>'root_question_id'=?4
              AND EXISTS(SELECT 1 FROM chat_requests q JOIN chat_requests r ON r.id=q.body->>'root_question_id' AND r.turn=q.turn
                  WHERE q.id=t.body->>'resume_decision_id' AND q.state='answered' AND r.id=?4 AND r.body->>'root_question_id'=r.id
                  AND q.turn=s.request AND q.identity=s.audience AND q.session=s.session AND q.receipt->>'resume_id'=c.turn)))",
        params![kind,item,op,root,source,call.id,field(origin,"request_id")?])?!=1{return conflict("unbound_dispatch_item");}
    outcome.value["operation_id"] = json!(op);
    Ok(outcome)
}

pub(in crate::store::work::personal::requests::v2) fn approve(
    tx: &Transaction<'_>,
    parent: &Value,
    q: &Value,
) -> Result<ControlOutcome> {
    let op = field(q, "operation_id")?;
    let tool = field(q, "tool")?;
    let call = field(q, "call_id")?;
    let sources = &q["review_sources"];
    check_sources(tx, parent, call, sources)?;
    let effect = preview(tx, parent, tool, &q["input"])?;
    if effect!=q["effect"]||q["review_id"]!=sha256_hex(&json!([op,effect,sources,q["input"]]).to_string())
      || !tx.query_row("SELECT EXISTS(SELECT 1 FROM dispatch_call_items m JOIN dispatch_sources s ON m.source_id=s.id
         JOIN chat_calls c ON c.id=m.call_id AND c.session=s.session AND c.tool=m.op_kind
         WHERE m.operation_id=? AND m.call_id=? AND m.op_kind=? AND s.request=? AND s.session=? AND s.audience=? AND s.sealed=1
         AND s.original=? AND s.issuer='0' AND s.device='local')",
       params![op,call,tool,field(q,"turn")?,field(q,"session")?,field(&parent["to"],"identity")?,field(parent,"text")?],|r|r.get::<_,bool>(0))?{
        return conflict("stale_review");
    }
    apply(tx, &effect, op)
}
