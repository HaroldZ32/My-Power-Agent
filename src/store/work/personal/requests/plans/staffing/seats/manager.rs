//! A manager may propose an exact roster on an authenticated planning
//! attempt. Only the local human can authorize the staffing transaction.
use super::*;
use crate::store::work::assignment::staffing as linked;

pub(in crate::store::work) mod appointments;
const OP: &str = "chat_staffing:seats";

pub(in crate::store::work) fn catalog(
    db: &Connection,
    project: &str,
    uid: &str,
    env: &Value,
) -> Result<Value> {
    let installed = installed(env);
    let directory = models::list(db, models::version(db)?)?;
    let mut profiles = vec![];
    for p in entries(&directory["profiles"]) {
        if p["disabled"] == true || !installed.contains(&p["harness"].as_str().unwrap_or_default())
        {
            continue;
        }
        let Some(account) = alias(env, p) else {
            continue;
        };
        profiles.push(
            json!({"profile_id":p["profile_id"],"revision":p["revision"],"name":p["name"],
            "harness":p["harness"],"model":p["model"],"effort":p["effort"],"account":account}),
        );
    }
    let snapshot = availability::snapshot(
        db,
        &json!({"project":project,"expected_instance":uid}),
        Some(&installed),
    )?;
    let candidates = entries(&snapshot["people"])
        .iter()
        .filter(|p| {
            p["identity"].is_string()
                && p["eligible"] == true
                && p["reason"] != "already_on_team"
                && p["active"].as_i64().unwrap_or(0) == 0
        })
        .map(|p| json!({"person_ref":p["identity"],"name":p["display_name"]}))
        .collect::<Vec<_>>();
    Ok(json!({"profiles":profiles,"candidates":candidates}))
}

fn patch(requested: &Value, catalog: &Value, leader: &Value) -> Result<(Vec<Value>, Vec<Value>)> {
    let seats = entries(requested);
    if seats.is_empty() || !hire_rows_fit(seats.len()) {
        return invalid("invalid_staffing_size");
    }
    let mut add = vec![];
    let mut choices = vec![];
    let mut leaders = 0;
    let mut persons = BTreeSet::new();
    for seat in seats {
        strict(
            seat,
            &[
                "role",
                "title",
                "person_ref",
                "previous_seat_ref",
                "profile_id",
                "revision",
                "alternatives",
            ],
        )?;
        let role = field(seat, "role")?;
        if role == "leader" {
            leaders += 1;
        }
        let mut item = json!({"op":"add","role":role,"title":field(seat,"title")?,"source":"hire",
            "runtime":{"policy":"set","profile_id":field(seat,"profile_id")?,"revision":seat["revision"]}});
        if let Some(person) = seat.get("person_ref") {
            if !persons.insert(field(seat, "person_ref")?)
                || !entries(&catalog["candidates"])
                    .iter()
                    .any(|p| p["person_ref"] == *person)
            {
                return invalid("selected_person_unavailable");
            }
            item["source"] = json!("transfer");
            item["person_ref"] = person.clone();
        }
        let mut options = vec![];
        let alternatives = seat
            .get("alternatives")
            .map(|v| {
                v.as_array()
                    .filter(|v| v.len() <= 8)
                    .ok_or_else(|| Error::Request("invalid_seat_choices".into()))
            })
            .transpose()?;
        for choice in std::iter::once(seat).chain(alternatives.into_iter().flatten()) {
            if !options.is_empty() {
                strict(choice, &["profile_id", "revision"])?;
            }
            let profile = entries(&catalog["profiles"])
                .iter()
                .find(|p| same(p, choice))
                .ok_or_else(|| Error::Conflict("profile_changed".into()))?;
            if options.contains(profile) {
                return invalid("duplicate_choice");
            }
            options.push(profile.clone());
        }
        add.push(item);
        choices.push(json!(options));
    }
    if leaders != usize::from(leader.is_null()) {
        return invalid("invalid_leader_count");
    }
    Ok((add, choices))
}

pub(in crate::store::work) fn propose(
    db: &Connection,
    link: &Value,
    requested: &Value,
    env: &Value,
    previous: &[Value],
) -> Result<Value> {
    let parent = receipt(db, field(link, "turn")?)?;
    let project = field(link, "project")?;
    let uid = field(link, "project_ref")?;
    let identity = field(&parent["to"], "identity")?;
    if parent["model"]["origin"] != "secretary"
        || parent["dispatch_protocol"] != 2
        || parent["source"] != "local_human_composer"
        || parent["resume_id"].is_string()
        || parent["session"] != link["session"]
        || parent["cancelling"] == true
        || parent["reason"] == "cancelled"
        || link["identity"] != identity
    {
        return conflict("outside_appointment");
    }
    check_session(db, &parent)?;
    let catalog = catalog(db, project, uid, env)?;
    let (mut changes, choices) = patch(requested, &catalog, &link["leader"])?;
    let retained = reuse(requested, previous, &mut changes)?;
    let source = v2::source(db, &parent)?;
    let item = db.query_row(
        "SELECT 1+coalesce(max(item),0) FROM (
            SELECT item FROM dispatch_call_items WHERE source_id=?1 AND op_kind=?2
            UNION ALL SELECT item FROM staffing_drafts WHERE source_id=?1 AND op_kind=?2)",
        params![source, OP],
        |r| r.get::<_, i64>(0),
    )?;
    let mut d = Draft {
        id: mint_random_hex(16)?,
        rev: 0,
        source,
        kind: OP.into(),
        item,
        identity: identity.into(),
        session: field(link, "session")?.into(),
        parent: field(link, "turn")?.into(),
        uid: uid.into(),
        op: mint_random_hex(16)?,
        root: None,
        seats: vec![],
        phase: "editing".into(),
        data: json!({"project":project,"manager_version":link["manager_epoch"],"leader":link["leader"],
            "pins":{},"proposal":link,"options":{},"exclude":[]}),
        discovery: Value::Null,
        missing: Value::Null,
        digest: String::new(),
    };
    let args = json!({"mode":"seats","project":project,"seats":changes});
    let call = Call {
        db,
        turn: &parent,
        args: &args,
        tool: "chat_staffing",
        id: mint_random_hex(16)?,
    };
    d.patch(&call, env)?;
    for ((seat, options), old) in d.seats.iter_mut().zip(choices).zip(retained) {
        if let Some(old) = old {
            seat["person_ref"] = json!(field(&old, "reference")?);
            seat["generated"] = json!(true);
            seat["seat_ref"] = old["seat_ref"].clone();
        }
        d.data["options"][field(seat, "seat_ref")?] = options;
    }
    present(db, &parent, &mut d, env, &Value::Null)
}

// A proposal may arrive after the secretary has finished. It has its own
// authenticated attempt. Never reactivate a conversation to create a card.
fn present(
    db: &Connection,
    parent: &Value,
    d: &mut Draft,
    env: &Value,
    previous: &Value,
) -> Result<Value> {
    let link = d.data["proposal"].clone();
    let digest = sha256_hex(&json!([link, d.rev, d.seats, d.op]).to_string());
    d.append(db, &digest)?;
    let id = mint_random_hex(16)?;
    let root = d.root.clone().unwrap_or_else(|| id.clone());
    let args =
        json!({"mode":"seats","project":d.data["project"],"draft_ref":d.id,"base_revision":d.rev});
    let call = Call {
        db,
        turn: parent,
        args: &args,
        tool: "chat_staffing",
        id: mint_random_hex(16)?,
    };
    let mut effect = match resolve::build(&call, env, d, previous, false)? {
        Preview::Plan(effect) => effect,
        Preview::Unavailable(reason) => return conflict(reason),
        _ => return conflict("incomplete_manager_proposal"),
    };
    personnel::annotate(db, &mut effect)?;
    let envelope = plan_envelope(&call, &effect);
    let review = review_id_with_envelope(&call, &effect, Some(&envelope));
    let resource = json!({"kind":"staffing","review_id":review});
    let now = now_ms();
    let body = json!({"dispatch_protocol":2,"reviewed_operation":true,"requester":parent["to"],"audience":"human:0",
        "name":parent["name"],"model":parent["model"],"call_turn":d.parent,"root_question_id":root,
        "tool":call.tool,"operation_id":d.op,"resource":resource,"review_id":review,"input":args,
        "format":FORMAT,"draft_ref":d.id,"draft_revision":d.rev,"manager_proposal":true,
        "assignment_ref":link["assignment_ref"],"assignment_revision":link["assignment_revision"],
        "original":parent["text"],"effect":effect,"envelope":envelope});
    if body.to_string().len() >= crate::orchestrator::exec::MAX_MCP_FRAME_BYTES {
        return invalid("staffing_review_too_large");
    }
    let result = json!({"request":id,"revision":d.rev,"draft_ref":d.id,"draft_revision":d.rev,
        "operation_id":d.op,"root_question_id":root,"tool":call.tool,"call_id":call.id,"observed_ms":now,
        "source":{"kind":"manager_proposal","manager":link["manager"]},"state":"needs_review"});
    db.execute("INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms) VALUES(?,?,?,?,?,?,?,?)",
        params![call.id,d.session,d.parent,call.tool,call.scope(&resource),args.to_string(),result.to_string(),now])?;
    db.execute("INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
        VALUES(?,?,?,?,?,'plan',?,?,'item_pending',?,?,?)",
        params![id,d.identity,d.session,d.parent,call.id,d.rev,call.scope(&resource),now,now+WAIT_MS,body.to_string()])?;
    if d.root.is_none() {
        db.execute(
            "INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,call_id)
            VALUES(?,2,?,?,?,?)",
            params![d.source, d.kind, d.item, d.op, call.id],
        )?;
        d.root = Some(root);
    }
    d.data["card"] = json!(id);
    d.phase = "needs_review".into();
    d.save(db)?;
    Ok(result)
}

pub(in crate::store::work::personal) fn check(db: &Connection, card: &Value) -> Result<()> {
    checked_draft(db, card).map(drop)
}

fn checked_draft(db: &Connection, card: &Value) -> Result<Draft> {
    let d = Draft::for_card(db, card)?;
    let link = &d.data["proposal"];
    if d.phase != "needs_review"
        || d.data["card"] != card["id"]
        || !link.is_object()
        || card["effect"]["proposal"] != *link
        || card["effect"]["seat_options"] != d.data["options"]
        || card["assignment_ref"] != link["assignment_ref"]
        || card["assignment_revision"] != link["assignment_revision"]
        || card["revision"] != d.rev
        || card["turn"] != d.parent
        || card["requester"]["identity"] != d.identity
        || card["session"] != d.session
        || card["manager_proposal"] != true
        || d.uid != link["project_ref"]
    {
        return conflict("stale_staffing_draft");
    }
    linked::verify(db, link, &d.id, &d.op)?;
    Ok(d)
}

pub(in crate::store::work::personal) fn respond(
    db: &Connection,
    card: &Value,
    req: &Value,
    env: &Value,
) -> Result<Value> {
    let id = field(card, "id")?;
    let expired = card["expires_ms"].as_i64().unwrap_or_default() <= now_ms();
    let mut result = json!({"id":id,"turn":card["turn"],"revision":card["revision"]});
    let state = match field(req, "decision")? {
        _ if expired => "expired",
        "deny" => "denied",
        "cancel" => "cancelled",
        "edit" => {
            // An edit is a new review. Check the live assignment inside
            // this transaction even before the outbox sweeps revoked cards.
            let mut d = checked_draft(db, card)?;
            let choice = &req["seat_choice"];
            strict(choice, &["seat_ref", "profile_id", "revision"])?;
            let key = field(choice, "seat_ref")?;
            let option = entries(&d.data["options"][key])
                .iter()
                .find(|p| same(p, choice))
                .ok_or_else(|| Error::Conflict("revise_assignment_required".into()))?;
            let current_catalog = catalog(db, field(&d.data, "project")?, &d.uid, env)?;
            if !entries(&current_catalog["profiles"]).contains(option) {
                return conflict("profile_changed");
            }
            let parent = receipt(db, &d.parent)?;
            current(db, &parent)?;
            d.data["baseline"] = json!(d.seats);
            let seat = d
                .seats
                .iter_mut()
                .find(|p| p["seat_ref"] == key)
                .ok_or_else(|| Error::Conflict("unknown_seat_ref".into()))?;
            if same(&seat["runtime"], choice) {
                return invalid("unchanged_seat");
            }
            seat["runtime"] = json!({"policy":"set","profile_id":choice["profile_id"],"revision":choice["revision"]});
            if let Some(pins) = d.data["pins"].as_object_mut() {
                pins.remove(key);
            }
            let next = present(db, &parent, &mut d, env, card)?;
            result["request"] = next["request"].clone();
            result["draft_revision"] = next["draft_revision"].clone();
            "superseded"
        }
        _ => return invalid("invalid_proposal_decision"),
    };
    result["state"] = json!(state);
    if db.execute(
        "UPDATE chat_requests SET state=?,decision=?,receipt=? WHERE id=? AND revision=?
         AND state IN ('item_pending','item_deferred') AND decision IS NULL",
        params![
            state,
            req.to_string(),
            result.to_string(),
            id,
            card["revision"].as_i64()
        ],
    )? != 1
    {
        return conflict("inactive_chat_request");
    }
    linked::register(db, card)?;
    Ok(result)
}

// Read a reviewed preview from its exact source. A generated identity can
// cross a revision only while it has never been issued.
pub(in crate::store::work) fn roster(db: &Connection, id: &str) -> Result<Vec<Value>> {
    let card = get(db, id)?;
    let d = Draft::for_card(db, &card)?;
    if card["id"] != d.data["card"]
        || d.data["proposal"] != card["effect"]["proposal"]
        || card["effect"]["target"]["instance"] != d.uid
        || d.phase != "needs_review"
    {
        return conflict("stale_staffing_draft");
    }
    staffing_history::verify(db, &card, &receipt(db, &d.parent)?)?;
    Ok(entries(&card["effect"]["people"]).to_vec())
}

fn reuse(
    requested: &Value,
    previous: &[Value],
    changes: &mut [Value],
) -> Result<Vec<Option<Value>>> {
    let mut seen = BTreeSet::new();
    let mut retained = vec![];
    for (seat, change) in entries(requested).iter().zip(changes) {
        if seat.get("previous_seat_ref").is_none() {
            retained.push(None);
            continue;
        }
        let key = field(seat, "previous_seat_ref")?;
        let p = previous
            .iter()
            .find(|p| p["seat_ref"] == key && p["create"] == true && p["generated"] == true)
            .filter(|_| seen.insert(key) && change["source"] == "hire")
            .ok_or_else(|| Error::Conflict("stale_proposed_person".into()))?;
        change["name"] = p["name"].clone();
        retained.push(Some(p.clone()));
    }
    Ok(retained)
}
