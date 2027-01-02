//! A transport call can carry several operations. Neither its random ID nor
//! the current leaf of a paged question identifies a business operation.
use super::*;
pub(in crate::store::work) mod assignments;
pub(in crate::store::work) mod dependencies;
pub(in crate::store::work::personal) mod direct;
mod existing;
mod follow;
mod manager;
pub(super) mod operations;
mod order;
use crate::store::dispatch::{Action, Item, Source};
use action::{Create, Entry, Review, Route, WriteLimits};
pub(in crate::store::work::personal) use manager::manager_review;

pub(in crate::store::work::personal) fn snapshot(db: &Connection, turn: &Value) -> Result<Value> {
    let mut refs = goal_snapshot(db, turn)?;
    refs.as_array_mut()
        .unwrap()
        .retain(|r| r["goal_only"] != true);
    Ok(refs)
}

// A local human can address a new goal to an appointed manager or review a
// one-off direct dispatch. Neither gives the secretary standing project access.
// Keep these extra references out of every other operation's project_refs.
pub(in crate::store::work::personal) fn goal_snapshot(
    db: &Connection,
    turn: &Value,
) -> Result<Value> {
    snapshot_with_office(db, turn, &director::appointment(db)?)
}

pub(in crate::store::work::personal) fn goal_projects(t: &Value) -> impl Iterator<Item = &Value> {
    ["project_refs", "goal_refs"]
        .into_iter()
        .flat_map(|k| t[k].as_array().into_iter().flatten())
}

fn snapshot_with_office(db: &Connection, turn: &Value, office: &Value) -> Result<Value> {
    let mut refs = Vec::new();
    let secretary = (turn["model"]["origin"] == "secretary")
        .then(|| secretary::Service::load(db))
        .transpose()?;
    let mut names=db.prepare("SELECT i.project,i.uid FROM project_instances i JOIN projects p ON p.name=i.project WHERE p.status='active' ORDER BY i.project")?;
    for pair in names.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (project, uid) = pair?;
        let manager = office["agent"].is_string()
            && director::authority::permits_dispatch(&office["policy"], &project, &uid, now_ms());
        let mut goal_only = false;
        let service = if let Some(service) = &secretary {
            goal_only = !service.can_create(&project, &uid);
            if goal_only && turn["business_reads"] != true {
                continue;
            }
            Some(service.version())
        } else if (turn["dispatch_role"] == "leader"
            && turn["to"]["instance"] == uid
            && turn["to"]["project"] == project)
            || (turn["dispatch_role"] == "manager"
                && manager
                && office["agent"] == turn["to"]["id"]
                && office["epoch"] == turn["manager_epoch"])
        {
            None
        } else {
            continue;
        };
        let p = Store::query_project(db, &project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(db, &p)?;
        let leader = board.leader.as_ref();
        let appointment = leader.and_then(|a| board.appointments.get(a));
        let residents = |a: &str| {
            p.members
                .iter()
                .find(|m| m.agent_id == a)
                .map(|m| m.hired_ms)
        };
        let mut candidates = Vec::new();
        for id in board.seats.keys().filter(|id| Some(*id) != leader) {
            let term = board
                .appointments
                .get(id)
                .map(|a| json!(a))
                .unwrap_or_else(|| json!(residents(id)));
            if term.is_null() {
                continue;
            }
            let Ok(person) = address::person(db, id) else {
                continue;
            };
            let identity = person.address.identity;
            let reference =
                sha256_hex(&json!([turn["session"], uid, id, identity, term]).to_string());
            candidates.push(
                json!({"agent":id,"identity":identity,"appointment":term,"assignee_ref":reference}),
            );
        }
        let term = appointment
            .map(|a| json!(a))
            .unwrap_or_else(|| json!(leader.and_then(|a| residents(a))));
        if turn["dispatch_role"] == "leader"
            && (turn["to"]["id"] != json!(leader)
                || turn["leader_appointment"] != json!(appointment))
        {
            continue;
        }
        let delegate = manager && service.is_some();
        let mut entry = json!({"project":project,"project_ref":uid,"inbound":board.dispatch.allowed.unwrap_or_else(||vec![".".into()]),
            "leader":leader,"appointment":term,"manager_version":service,"candidates":candidates,
            "manager":if delegate{office["agent"].clone()}else{Value::Null},
            "manager_epoch":if delegate{office["epoch"].clone()}else{Value::Null}});
        if goal_only {
            entry["goal_only"] = json!(true);
        }
        if service.is_some() && !manager && office["agent"].is_string() {
            entry["ineligible_manager_epoch"] = office["epoch"].clone();
        }
        refs.push(entry);
    }
    Ok(json!(refs))
}

pub(super) fn assignee_refs(t: &Value, resource: &Value, result: &mut Value) {
    let Some(r) = goal_projects(t)
        .find(|x| x["project_ref"] == resource["instance"] && x["project"] == resource["project"])
    else {
        return;
    };
    for key in ["people", "items"] {
        for row in result
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(candidate) = r["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["agent"] == row["id"] || p["agent"] == row["agent_id"])
            {
                row["assignee_ref"] = candidate["assignee_ref"].clone();
            }
        }
    }
}

pub(super) fn check_goal_choice(db: &Connection, t: &Value, selected: &Value) -> Result<()> {
    let matches =
        |r: &Value| r["project_ref"] == selected["instance"] && r["project"] == selected["project"];
    if !goal_projects(t).any(matches)
        || !goal_snapshot(db, t)?
            .as_array()
            .unwrap()
            .iter()
            .any(matches)
    {
        return conflict("stale_project_instance");
    }
    Ok(())
}

pub(super) fn check_choice(db: &Connection, t: &Value, selected: &Value) -> Result<()> {
    let live = snapshot(db, t)?;
    for list in [&t["project_refs"], &live] {
        if !list.as_array().is_some_and(|a| {
            a.iter().any(|r| {
                r["project_ref"] == selected["instance"] && r["project"] == selected["project"]
            })
        }) {
            return conflict("stale_project_instance");
        }
    }
    Ok(())
}

fn project_grant(
    db: &Connection,
    origin: &Value,
    uid: &str,
    reference: Option<&str>,
) -> Result<(Value, Value)> {
    let frozen = origin["project_refs"].as_array().into_iter().flatten();
    resolve_project(db, origin, uid, reference, frozen)
}

fn resolve_project<'a>(
    db: &Connection,
    origin: &Value,
    uid: &str,
    reference: Option<&str>,
    mut frozen: impl Iterator<Item = &'a Value>,
) -> Result<(Value, Value)> {
    let outside = || Error::Conflict("outside_appointment".into());
    let mut limits = frozen
        .find(|r| r["project_ref"] == uid)
        .cloned()
        .ok_or_else(outside)?;
    let live = goal_snapshot(db, origin)?
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["project_ref"] == uid)
        .cloned()
        .ok_or_else(outside)?;
    for k in [
        "project",
        "leader",
        "appointment",
        "manager",
        "manager_epoch",
        "manager_version",
        "ineligible_manager_epoch",
        "goal_only",
    ] {
        if live[k] != limits[k] {
            return conflict("appointment_changed");
        }
    }
    if !limits["leader"].is_string() || limits["appointment"].is_null() {
        return conflict("leader_not_appointed");
    }
    if let Some(reference) = reference {
        let selected = limits["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["assignee_ref"] == *reference)
            .filter(|p| {
                live["candidates"]
                    .as_array()
                    .is_some_and(|a| a.contains(*p))
            })
            .cloned()
            .ok_or_else(|| Error::Conflict("stale_appointment".into()))?;
        limits["resolved_assignee"] = selected;
    }
    limits.as_object_mut().unwrap().remove("candidates");
    Ok((limits, live))
}
pub(in crate::store::work::personal) fn constraints(
    db: &Connection,
    origin: &Value,
    spec: &Create,
) -> Result<Value> {
    scoped_constraints(db, origin, spec, None)
}
fn scoped_constraints(
    db: &Connection,
    origin: &Value,
    spec: &Create,
    assignment: Option<(&str, i64)>,
) -> Result<Value> {
    let Some(uid) = &spec.project_ref else {
        return conflict("missing_project_instance");
    };
    let (mut limits, live) = resolve_project(
        db,
        origin,
        uid,
        spec.assignee_ref.as_deref(),
        goal_projects(origin),
    )?;
    let inbound: Vec<String> = decode(limits["inbound"].to_string())?;
    let current: Vec<String> = decode(live["inbound"].to_string())?;
    spec.effective_scope(WriteLimits {
        inbound: &inbound,
        current: &current,
        parent: None,
        plan: None,
    })?;
    if limits["ineligible_manager_epoch"].is_number() {
        return conflict("manager_not_authorized_for_project");
    }
    let secretary = origin["model"]["origin"] == "secretary";
    if secretary && (limits["manager"].is_null() || spec.route == Route::Leader) {
        direct_authority(db, origin, spec, &mut limits, assignment)?;
    } else if spec.override_manager.is_some() || spec.override_source.is_some() {
        return conflict("invalid_dispatch_override");
    }
    if let Some(id) = limits["manager"].as_str() {
        limits["manager_identity"] = json!(address::person(db, id)?.address.identity);
    }
    limits["create"] = json!(spec);
    limits["dispatch_protocol"] = json!(2);
    limits["review_sources"] = origin["review_sources"].clone();
    limits["reviewed"] = json!(false);
    Ok(limits)
}

// A route preference never creates authority. Resolve the human source
// from the sealed item, including during approval and dependency recovery.
fn direct_authority(
    db: &Connection,
    origin: &Value,
    spec: &Create,
    limits: &mut Value,
    assignment: Option<(&str, i64)>,
) -> Result<()> {
    let office = director::appointment(db)?;
    if let Some((id, revision)) = assignment {
        assignments::direct::source(db, origin, id, revision, spec, &office)?;
        limits["assignment_direct_format"] = json!(crate::secretary::ASSIGNMENT_DIRECT_FORMAT);
    }
    if office["agent"].is_null() {
        if spec.override_manager.is_some()
            || spec.override_source.is_some()
            || limits["manager"].is_string()
        {
            return conflict("appointment_changed");
        }
        limits["vacancy_epoch"] = office["epoch"].clone();
        return Ok(());
    }
    let key = field(origin, "request_id")?;
    if spec.override_manager!=Some(true) || spec.override_source.as_deref()!=Some(key)
        || origin["source"]!="local_human_composer" || origin["review_required"]==true
        || ["review_sources","local_sources"].iter().any(|k|origin[*k].as_array().is_some_and(|a|!a.is_empty()))
        || origin["to"]["role"]!="secretary" || !origin["resume_id"].is_null()
        || !origin["parent_turn"].is_null() || limits["manager"]!=office["agent"]
        || limits["manager_epoch"]!=office["epoch"] || !limits["leader"].is_string()
        || assignment.is_none() && !db.prepare("SELECT 1 FROM dispatch_sources s JOIN dispatch_call_items m ON m.source_id=s.id
            JOIN chat_calls c ON c.id=m.call_id AND c.turn=s.request AND c.session=s.session AND c.tool='chat_goal'
            JOIN personal_turns p ON p.request_id=s.request AND p.identity=s.audience
            WHERE s.request=? AND s.session=? AND s.audience=? AND s.issuer='0' AND s.device='local' AND s.sealed=1
            AND m.protocol=2 AND m.op_kind='root' AND m.item=? AND m.question_id IS NULL
            AND p.body->>'source'='local_human_composer' AND p.body->>'session'=s.session AND s.original=p.body->>'text'")?
            .exists(params![key,field(origin,"session")?,field(&origin["to"],"identity")?,spec.item])? {
        return conflict("manager_override_requires_human_source")
    }
    if assignment.is_some() {
        limits["bypassed_identity"] = json!(
            address::person(db, field(&office, "agent")?)?
                .address
                .identity
        );
    }
    limits["bypassed_manager"] = office["agent"].clone();
    limits["manager"] = Value::Null;
    Ok(())
}

fn direct_effect(effect: &mut Value, limits: &Value) {
    if limits["bypassed_manager"].is_string() {
        effect["bypassed_manager"] = limits["bypassed_manager"].clone();
        effect["manager_epoch"] = limits["manager_epoch"].clone();
        effect["direct_format"] = json!(crate::secretary::DIRECT_REVIEW_FORMAT);
    }
}

pub(super) fn source(db: &Connection, parent: &Value) -> Result<String> {
    let key = field(parent, "request_id")?;
    let prior = db
        .query_row(
            "SELECT sealed,EXISTS(SELECT 1 FROM dispatch_call_items m WHERE m.source_id=s.id)
                 OR EXISTS(SELECT 1 FROM staffing_drafts d WHERE d.source_id=s.id)
        FROM dispatch_sources s WHERE issuer='0' AND device='local' AND request=?",
            [key],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()?;
    if prior.is_some_and(|p| p != (true, true)) {
        return conflict("incompatible_dispatch_source");
    }
    let id = Source {
        issuer: "0",
        device: "local",
        request: key,
        audience: field(&parent["to"], "identity")?,
        session: field(parent, "session")?,
        original: field(parent, "text")?,
    }
    .record(db)?;
    if prior.is_none()
        && db.execute(
            "UPDATE dispatch_sources SET sealed=1 WHERE id=? AND sealed=0",
            [&id],
        )? != 1
    {
        return conflict("dispatch_source_changed");
    }
    Ok(id)
}

fn bind(
    tx: &Transaction<'_>,
    origin: &Value,
    operation: &str,
    limits: &Value,
) -> Result<ControlOutcome> {
    let spec: Create = decode(limits["create"].to_string())?;
    let uid = field(limits, "project_ref")?;
    let source=tx.query_row("INSERT INTO dispatch_items(source,slot,uid,evidence,constraints_json)
      SELECT s.id,m.item-1,i.uid,m.operation_id,?1 FROM dispatch_call_items m
      JOIN dispatch_sources s ON s.id=m.source_id AND s.sealed=1 AND s.issuer='0' AND s.device='local'
      JOIN project_instances i ON i.project=?2 AND i.uid=?3
      JOIN chat_calls c ON c.id=m.call_id AND c.session=s.session AND c.tool='chat_goal'
      JOIN personal_turns p ON p.request_id=s.request AND p.identity=s.audience
      JOIN personal_turns u ON u.request_id=c.turn AND u.identity=p.identity
      WHERE m.operation_id=?4 AND m.protocol=2 AND m.op_kind='root' AND m.item=?5
        AND p.request_id=?6 AND p.body->>'session'=s.session AND p.body->>'text'=s.original
        AND p.body->>'dispatch_protocol'=2 AND p.body->>'source'='local_human_composer'
        AND (u.request_id=s.request OR (u.body->>'parent_turn'=s.request AND u.body->>'root_question_id'=m.question_id))
      RETURNING source",params![limits.to_string(),field(limits,"project")?,uid,operation,spec.item,field(origin,"request_id")?],|r|r.get::<_,String>(0)).optional()?
      .ok_or_else(||Error::Conflict("unbound_dispatch_item".into()))?;
    if !spec.after.is_empty() {
        effective_waits::check_dispatch(tx, operation)?;
    }
    if !dependencies::ready(tx, &source, &spec.after)? {
        return Ok(ControlOutcome::plain(
            json!({"operation_id":operation,"item":spec.item,"state":"blocked","reason":"waiting_for_dependency"}),
        ));
    }
    start(tx, &source, operation, limits, &spec)
}

fn secretary_direct(origin: &Value, limits: &Value) -> bool {
    origin["model"]["origin"] == "secretary" && limits["manager"].is_null()
}

fn start(
    tx: &Transaction<'_>,
    source: &str,
    operation: &str,
    limits: &Value,
    spec: &Create,
) -> Result<ControlOutcome> {
    let uid = field(limits, "project_ref")?;
    if limits["manager"].is_string() {
        let item = Item {
            source,
            slot: (spec.item - 1) as u64,
            uid,
        };
        if item
            .reserve(tx, Action::Manager, operation, &mint_random_hex(16)?)?
            .is_some()
        {
            return conflict("manager_already_reserved");
        }
        let mut out = ControlOutcome::plain(
            json!({"state":"dispatched_to_manager","operation_id":operation,"item":spec.item}),
        );
        out.events.push(StoreEvent {
            project_name: String::new(),
            kind: "personal_manager_queue".into(),
            agent_id: None,
            payload: Value::Null,
        });
        return Ok(out);
    }
    issuance::create(tx, operation, limits)
}

fn entry(t: &Value) -> Result<Entry<'_>> {
    if t["dispatch_role"] == "leader" {
        Ok(Entry::Bound(field(&t["to"], "instance")?))
    } else {
        Ok(Entry::Directory)
    }
}

fn replay(db: &Connection, origin: &Value, spec: &Create, operation: &str) -> Result<Value> {
    let (args, result) = db.query_row(
        "SELECT c.args,c.result FROM dispatch_call_items m JOIN chat_calls c ON c.id=m.call_id
        WHERE m.operation_id=?",
        [operation],
        |r| Ok((stored_json(r.get(0)?)?, stored_json(r.get(1)?)?)),
    )?;
    let first = action::decode_create(&args, entry(origin)?, origin["dispatch_role"] == "leader")?;
    let old = if result["items"].is_array() {
        result["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["operation_id"] == operation)
            .cloned()
            .unwrap_or_default()
    } else {
        result
    };
    let root=db.query_row("SELECT t.receipt FROM dispatch_attempts t WHERE t.operation=? AND t.action='root' AND t.state='completed'",[operation],|r|stored_json(r.get(0)?)).optional()?;
    let mut reply = match root {
        Some(receipt) => receipt,
        None => manager_queue::last_update(db, operation)?.unwrap_or(old),
    };
    reply["item"] = json!(spec.item);
    if let Some((id,revision,state))=db.query_row("SELECT id,revision,state FROM chat_requests WHERE body->>'operation_id'=? ORDER BY rowid DESC LIMIT 1",[operation],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?))).optional()? {
        if matches!(state.as_str(),"denied"|"expired"|"cancelled"|"revoked"){reply=json!({"state":state,"item":spec.item,"operation_id":operation});}
        if matches!(state.as_str(),"item_pending"|"item_deferred"){reply["request"]=json!(id);reply["revision"]=json!(revision);}
    }
    if !first.iter().any(|s| {
        s == spec
            || (first.len() == 1 && {
                let mut x = s.clone();
                x.item = spec.item;
                x == *spec
            })
    }) {
        return Ok(
            json!({"state":"conflict","reason":"dispatch_item_changed","operation_id":operation,"item":spec.item}),
        );
    }
    reply["replay"] = json!(true);
    Ok(reply)
}

fn card(call: &Call<'_>, spec: &Create, operation: &str, limits: Option<&Value>) -> Result<Value> {
    // Each decision has its own answer slot, even for a batched MCP call.
    let child = Call {
        id: mint_random_hex(16)?,
        ..*call
    };
    let mut result = if let Some(limits) = limits {
        let mut effect = json!({"kind":"goal","action":"create","target":{"project":limits["project"],"instance":limits["project_ref"]},
            "input":spec,"dispatcher":limits["manager"],"leader":limits["leader"],
            "secretary_direct":secretary_direct(call.turn, limits),
            "assignee":limits["resolved_assignee"]["agent"]});
        direct_effect(&mut effect, limits);
        let review = sha256_hex(&json!([operation, effect, limits]).to_string());
        child.ask(
            "plan",
            &json!({"kind":"dispatch_review"}),
            json!({"operation_id":operation,"effect":effect,"original":call.turn["prompt"],
           "review_id":review,"limits":limits,"review_sources":limits["review_sources"]}),
        )?
    } else if spec.pending.is_none() {
        child.ask("question", &json!({"kind":"clarification"}), json!({
            "question":"这项工作可以修改哪些相对路径，或应排除哪些路径？ · Which relative paths may this item change or must it exclude?",
            "choices":[], "allow_text":true, "multiple":false,
            "operation_id":operation,"create":spec,"missing":"write_scope"
        }))?
    } else {
        let live = goal_snapshot(call.db, call.turn)?;
        let candidates = goal_projects(call.turn)
            .filter(|r| {
                live.as_array()
                    .is_some_and(|a| a.iter().any(|p| p["project_ref"] == r["project_ref"]))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() || json!(spec.pending) != call.turn["project_set_ref"] {
            return Ok(
                json!({"state":"denied","reason":"unknown_project_set","operation_id":operation,"item":spec.item}),
            );
        }
        let names = candidates
            .iter()
            .filter_map(|c| c["project"].as_str().map(str::to_owned))
            .collect();
        let objects = candidates
            .iter()
            .map(|c| json!({"project":c["project"],"instance":c["project_ref"]}))
            .collect();
        let mut question =
            build_paged_question("选择项目 · Select project", names, Some(objects), 0, false)?;
        question["operation_id"] = json!(operation);
        question["create"] = json!(spec);
        child.ask("question", &json!({"kind":"clarification"}), question)?
    };
    if limits.is_none() {
        // A create can reserve an item before it needs its first question.
        // Bind the same root for its lifetime, including paged/repeated asks.
        if call.db.execute(
            "UPDATE dispatch_call_items SET question_id=?1
            WHERE operation_id=?2 AND op_kind='root' AND (question_id IS NULL OR question_id=?1)",
            params![field(&result, "root_question_id")?, operation],
        )? != 1
        {
            return conflict("unbound_dispatch_item");
        }
    }
    result["item"] = json!(spec.item);
    result["operation_id"] = json!(operation);
    Ok(result)
}

fn strengthen(mut prior: Create, mut next: Create) -> Result<Create> {
    if prior.project_ref.is_some() && prior.project_ref != next.project_ref {
        return conflict("stale_project_instance");
    }
    next.item = prior.item;
    if prior.outcome != next.outcome
        || prior.work_kind != next.work_kind
        || prior.route != next.route
        || prior.after != next.after
        || prior.assignee_ref != next.assignee_ref
        || prior.dispatch != next.dispatch
        || prior.scope != next.scope
        || prior.verification != next.verification
        || prior.acceptance != next.acceptance
    {
        return conflict("dispatch_item_changed");
    }
    if prior.review == Review::BeforeDispatch {
        next.review = prior.review;
    }
    if prior.delivery == action::Delivery::LocalOnly {
        next.delivery = prior.delivery;
    }
    next.require_independent |= prior.require_independent;
    next.reserve_decision |= prior.reserve_decision;
    next.no_reply |= prior.no_reply;
    if prior.meeting_when != action::MeetingWhen::None {
        if next.meeting_when != action::MeetingWhen::None && prior.meeting_when != next.meeting_when
        {
            return conflict("meeting_changed");
        }
        next.meeting_when = prior.meeting_when;
    }
    if prior.write_scope.mode == action::Mode::Restricted {
        let old = &prior.write_scope.allow;
        if next.write_scope.allow.is_empty() {
            next.write_scope.allow.clone_from(old);
        } else if !old.is_empty()
            && next
                .write_scope
                .allow
                .iter()
                .any(|p| !crate::snapshot::includes(old, p))
        {
            return conflict("outside_dispatch_write_scope");
        }
        next.write_scope.mode = action::Mode::Restricted;
        next.write_scope
            .exclude
            .append(&mut prior.write_scope.exclude);
        next.write_scope.exclude.sort();
        next.write_scope.exclude.dedup();
    }
    Ok(next)
}

// Every v2 writer has the same proof of origin. A resumed call belongs to
// the answered leaf, but uniqueness is always on its first question.
pub(super) fn map_call(
    call: &Call<'_>,
    source: &str,
    kind: &str,
    item: i64,
    op: &str,
) -> Result<()> {
    let t = call.turn;
    if call.db.execute("INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,call_id,question_id)
       SELECT s.id,2,?1,?2,?3,c.id,?4 FROM dispatch_sources s
       JOIN chat_calls c ON c.session=s.session AND c.id=?5 AND c.tool=?6
       JOIN personal_turns u ON u.request_id=c.turn AND u.identity=s.audience AND u.status='generating'
       WHERE s.id=?7 AND s.sealed=1 AND s.request=?8 AND u.body->>'starts'=?9 AND u.body->>'dispatch_protocol'=2
       AND u.body->>'session'=s.session AND u.request_id=?10
       AND ((u.request_id=s.request AND ?4 IS NULL AND u.body->>'resume_id' IS NULL)
        OR (u.body->>'parent_turn'=s.request AND u.body->>'resume_id'=u.request_id AND u.body->>'root_question_id'=?4
         AND EXISTS(SELECT 1 FROM chat_requests q JOIN chat_requests r ON r.id=q.body->>'root_question_id' AND r.turn=q.turn
           WHERE q.id=u.body->>'resume_decision_id' AND q.state='answered' AND r.id=?4 AND r.body->>'root_question_id'=r.id
           AND r.session=q.session AND r.identity=q.identity AND q.decision->>'decision'='answer'
           AND q.turn=s.request AND q.identity=s.audience AND q.session=s.session AND q.receipt->>'resume_id'=u.request_id)))",
       params![kind,item,op,t["root_question_id"].as_str(),call.id,call.tool,source,items::parent(t)?,t["starts"].as_i64(),call.key()])?!=1{
        return conflict("unbound_dispatch_item");
    }
    Ok(())
}

fn decode_goal_for_turn(
    db: &Connection,
    t: &Value,
    source: &str,
    args: &Value,
) -> Result<action::Goal> {
    let technical = t["dispatch_role"] == "leader";
    let Some(op) = t["operation_id"].as_str() else {
        return action::decode_goal(args, entry(t)?, technical);
    };
    let (item,raw,call) = db.query_row(
        "SELECT m.item,q.body->'create',m.call_id FROM dispatch_call_items m
         JOIN chat_requests q ON q.body->>'operation_id'=m.operation_id
         JOIN dispatch_sources s ON s.id=m.source_id AND s.request=q.turn AND s.session=q.session AND s.audience=q.identity
         WHERE m.operation_id=?1 AND m.source_id=?2 AND m.op_kind='root' AND m.protocol=2
           AND q.id=?3 AND q.state='answered' AND q.receipt->>'resume_id'=?4
           AND q.body->>'root_question_id'=?5 AND q.body->'create' IS NOT NULL",
        params![op,source,field(t,"resume_decision_id")?,field(t,"resume_id")?,field(t,"root_question_id")?],
        |r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?
        .ok_or_else(||Error::Conflict("missing_dispatch_constraints".into()))?;
    let saved: Create = decode(raw)?;
    if saved.item != item {
        return conflict("dispatch_item_changed");
    }
    for dep in &saved.after {
        if let action::After::Item { item: sibling, .. } = dep {
            if *sibling == item || !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM dispatch_call_items WHERE source_id=? AND protocol=2 AND op_kind='root' AND call_id=? AND item=?)",
                params![source,call,sibling], |r|r.get::<_,bool>(0))? {
                return conflict("unknown_dispatch_item");
            }
        }
    }
    Ok(action::Goal::Create(vec![action::decode_answer(
        args,
        entry(t)?,
        technical,
        &saved,
    )?]))
}

fn register(
    call: &Call<'_>,
    source: &str,
    spec: &mut Create,
) -> Result<std::result::Result<String, Value>> {
    let db = call.db;
    let t = call.turn;
    let root = t["root_question_id"].as_str();
    if let Some(q)=root {
        if db.query_row("SELECT EXISTS(SELECT 1 FROM chat_requests WHERE body->>'call_turn'=? AND body->>'root_question_id'=? AND kind='question')",
            params![call.key(),q],|r|r.get::<_,bool>(0))?{return conflict("resume_already_consumed");}
        if let Some(op)=t["operation_id"].as_str(){
            let choice=db.query_row("SELECT coalesce(q.body->>'selected_instance',c.result->>'instance') FROM chat_requests q JOIN chat_calls c ON c.id=q.call_id WHERE q.id=? AND q.body->>'operation_id'=?",
                 params![field(t,"resume_decision_id")?,op],|r|r.get::<_,Option<String>>(0))?;
            if choice.is_some() && choice!=spec.project_ref{return conflict("stale_project_instance");}
            let (item,data,done)=db.query_row("SELECT m.item,q.body->'create',EXISTS(SELECT 1 FROM dispatch_items i WHERE i.evidence=m.operation_id)
                OR EXISTS(SELECT 1 FROM chat_requests a WHERE a.body->>'operation_id'=m.operation_id AND a.kind='plan')
                FROM dispatch_call_items m JOIN chat_requests q ON q.body->>'operation_id'=m.operation_id
                WHERE m.operation_id=? AND m.source_id=? AND m.op_kind='root' AND q.id=? AND q.state='answered'",
                params![op,source,field(t,"resume_decision_id")?],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,bool>(2)?)))?;
            spec.item=item;
            let old=data.ok_or_else(||Error::Conflict("missing_dispatch_constraints".into()))?;
            *spec=strengthen(decode(old)?,spec.clone())?;
            if done {
                let (saved,receipt)=db.query_row("SELECT coalesce(i.constraints_json->'create',q.body->'$.limits.create'),t.receipt
                    FROM dispatch_call_items m LEFT JOIN dispatch_items i ON i.evidence=m.operation_id
                    LEFT JOIN dispatch_attempts t ON t.operation=m.operation_id AND t.action='root' AND t.state='completed'
                    LEFT JOIN chat_requests q ON q.body->>'operation_id'=m.operation_id AND q.kind='plan'
                    WHERE m.operation_id=? ORDER BY q.seq DESC LIMIT 1",[op],|r|Ok((stored_json(r.get(0)?)?,r.get::<_,Option<String>>(1)?)))?;
                if saved!=json!(spec){return Ok(Err(json!({"operation_id":op,"item":item,"state":"conflict","reason":"dispatch_item_changed"})))}
                if let Some(receipt)=receipt{
                    let mut value:Value=decode(receipt)?;
                    value["replay"]=json!(true);
                    return Ok(Err(value))
                }
                if let Some(mut value) = manager_queue::last_update(db, op)? {
                    value["item"] = json!(item);
                    value["replay"] = json!(true);
                    return Ok(Err(value));
                }
                let mut value=db.query_row("SELECT result FROM chat_calls WHERE turn=? AND result->>'operation_id'=? ORDER BY seq LIMIT 1",
                    params![call.key(),op],|r|stored_json(r.get(0)?))?;
                value["replay"]=json!(true);
                return Ok(Err(value))
            }
            return Ok(Ok(op.into()))
        }
        if db.query_row("SELECT EXISTS(SELECT 1 FROM dispatch_call_items WHERE source_id=? AND op_kind!='root' AND question_id=?)",
            params![source,q],|r|r.get::<_,bool>(0))? { return conflict("resume_already_consumed"); }
        if let Some((item,op))=db.query_row("SELECT item,operation_id FROM dispatch_call_items WHERE source_id=? AND op_kind='root' AND question_id=?",
           params![source,q],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?{
            spec.item=item;
            return Ok(Err(replay(db,t,spec,&op)?))
        }
        if db.prepare("SELECT 1 FROM dispatch_call_items WHERE source_id=? AND protocol!=2 AND op_kind='root'")?.exists([source])? {
            return conflict("assignment_item_reserved");
        }
        spec.item=db.query_row("SELECT coalesce(max(item),0)+1 FROM dispatch_call_items WHERE source_id=? AND op_kind='root'",[source],|r|r.get(0))?;
    }else if let Some((op,chat))=db.query_row("SELECT operation_id,protocol=2 AND call_id IS NOT NULL FROM dispatch_call_items WHERE source_id=? AND op_kind='root' AND item=?",params![source,spec.item],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()?{
        if !chat { return conflict("assignment_item_reserved"); }
        return Ok(Err(replay(db,t,spec,&op)?))
    }
    if db
        .prepare(
            "SELECT 1 FROM dispatch_call_items WHERE source_id=? AND op_kind='root' AND protocol=3",
        )?
        .exists([source])?
    {
        return conflict("assignment_item_reserved");
    }
    // Existing operations have already returned above. A freshly accepted
    // secretary goal must use the private ledger even for its first call.
    if !t["assignment_capability"].is_null() {
        return conflict("assignment_intake_required");
    }
    // A read-only item with positive write paths is malformed. Reject
    // the call transaction before reserving a new item. A sibling may
    // already refer to this number, so none of the batch may survive
    // the shape error. Earlier operations keep their replay checks.
    spec.write_scope.check_work_kind(spec.work_kind)?;
    let operation = mint_random_hex(16)?;
    map_call(call, source, "root", spec.item, &operation)?;
    Ok(Ok(operation))
}

// A partial batch, clarification, denial or review still needs the host.
// Use only server-generated identifiers and states, never user or model text.
fn handoff_receipt(result: &Value) -> Option<String> {
    let items = result["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(result));
    let lines = items
        .iter()
        .map(|item| {
            let state = item["state"].as_str()?;
            let id = if state == "dispatched_to_manager" {
                item["operation_id"].as_str()?
            } else {
                item["goal"].as_str()?
            };
            if state == "READY" {
                if let Some(reason) = item["blocked"].as_str() {
                    let intent = item["execution"].as_str().unwrap_or("blocked");
                    return Some(format!("{id} · LOCKED · {intent} · {reason}"));
                }
            }
            Some(format!("{id} · {state}"))
        })
        .collect::<Option<Vec<_>>>()?;
    (!lines.is_empty()).then(|| lines.join("\n"))
}

// Only advance the already checked turn past a board change it just made.
// Re-reading a newer term on the next call would also accept intervening edits.
fn record_leader_issuance(tx: &Transaction<'_>, t: &Value) -> Result<()> {
    let project = field(&t["to"], "project")?;
    let fresh = address::role(tx, "0", "leader", Some(project))?.address;
    let mut expected = t["to"].clone();
    expected["term"] = json!(fresh.term);
    if expected != json!(fresh)
        || !snapshot(tx, t)?.as_array().is_some_and(|refs| {
            refs.iter()
                .any(|r| r["project_ref"] == expected["instance"] && r["leader"] == expected["id"])
        })
    {
        return conflict("contact_changed");
    }
    if tx.execute(
        "UPDATE personal_turns SET body=json_set(body,'$.issued_term',?)
        WHERE request_id=? AND status='generating' AND body->>'starts'=?",
        params![fresh.term, field(t, "request_id")?, t["starts"].as_i64()],
    )? != 1
    {
        return conflict("personal_turn_inactive");
    }
    Ok(())
}

fn close_handoff(
    tx: &Transaction<'_>,
    call: &Call<'_>,
    out: &mut Value,
    answer: String,
) -> Result<()> {
    // Commit the local receipt in the same transaction as the handoff. A late
    // host exit, callback or restart must never replace it with an interruption.
    let purpose = if call.tool == "chat_goal" && call.turn["dispatch_role"] == "leader" {
        TurnUse::LeaderReceipt
    } else {
        TurnUse::Live
    };
    let done = finish_for(
        tx,
        &json!({"action":"personal.finish","request_id":call.key(),
        "attempt":call.turn["starts"],"answer":answer}),
        purpose,
    )?;
    if done["status"] != "done" {
        return conflict("personal_turn_inactive");
    }
    out["handoff_finished"] = json!(true);
    Ok(())
}

pub(in crate::store::work) fn tool_tx(
    tx: &Transaction<'_>,
    req: &Value,
    capacity: i64,
) -> Result<ControlOutcome> {
    let t = receipt(tx, field(req, "request_id")?)?;
    if t["dispatch_protocol"] != 2 {
        return conflict("upgrade_required_dispatch_v2");
    }
    if t["runner"] == "platform" {
        return conflict("personal_turn_inactive");
    }
    items::staffing::authorize(tx, &t, req)?;
    if t["staffing_resume"].is_object() && t["status"] == "done" {
        return items::staffing::replay(tx, &t, req).map(ControlOutcome::plain);
    }
    let mut outcome = tool_inner(tx, req, capacity, &t, arrangements_enabled())?;
    progress::monitor(tx, req, &t, &mut outcome.value)?;
    Ok(outcome)
}

pub(in crate::store::work::personal) fn tool_inner(
    tx: &Transaction<'_>,
    req: &Value,
    capacity: i64,
    t: &Value,
    arrangements_enabled: bool,
) -> Result<ControlOutcome> {
    let manager_action = direct::is_direct(t)
        && matches!(
            req["tool"].as_str(),
            Some("chat_staffing" | "chat_meeting" | "chat_coordination")
        );
    let dismiss = req["tool"] == "chat_follow" && req["args"]["action"] == "dismiss";
    let office_action = t["model"]["origin"] == "secretary"
        && (req["tool"].as_str().is_some_and(operations::handles)
            || req["tool"] == "chat_order"
                && action::ORDER_CONTROLS
                    .iter()
                    .any(|(name, _)| req["args"]["action"] == *name));
    let assignment_action = assignment::is_assignment_tool(field(req, "tool")?);
    if !assignment_action
        && !office_action
        && !dismiss
        && !matches!(req["tool"].as_str(), Some("chat_goal" | "chat_order"))
        && !manager_action
    {
        return tool_with_capacity(tx, req, capacity).map(ControlOutcome::plain);
    }
    current(tx, t)?;
    if t["status"] != "generating"
        || t["to"]["id"] != req["actor"]
        || t["result_event"].is_number()
        || t["cancelling"] == true
        || t["waiting"].is_string()
        || !req["attempt"].is_number()
        || t["starts"] != req["attempt"]
    {
        return conflict("personal_turn_inactive");
    }
    let origin = receipt(tx, items::parent(t)?)?;
    current(tx, &origin)?;
    if origin["source"] != "local_human_composer"
        || origin["dispatch_protocol"] != 2
        || origin["session"] != t["session"]
        || origin["to"] != t["to"]
        || origin["cancelling"] == true
        || origin["reason"] == "cancelled"
    {
        return conflict("missing_authenticated_instruction");
    }
    let args = &req["args"];
    if args.to_string().len() > 8192 && req["tool"] == "chat_staffing" {
        return Ok(ControlOutcome::plain(plans::seats::oversized()));
    }
    if args.to_string().len() > 8192 {
        return invalid("invalid_tool_arguments");
    }
    if !assignment_action
        && assignment::consumed_answer(tx, t)?
        && !assignment::creation::answering(tx, t, field(req, "tool")?, args)?
    {
        return conflict("resume_already_consumed");
    }
    if !assignment_action
        && t["resume_id"].is_string()
        && (args.get("items").is_some() || args.get("item").is_some())
    {
        return conflict("resume_requires_bound_item");
    }
    let call = Call {
        db: tx,
        turn: t,
        args,
        tool: field(req, "tool")?,
        id: mint_random_hex(16)?,
    };
    if !call.secretary() && !direct::allows_call(&origin, call.tool, args) {
        return conflict("office_dispatch_not_authorized");
    }
    if assignment_action {
        if !call.secretary()
            || t["to"]["role"] != "secretary"
            || origin["assignment_capability"] != t["assignment_capability"]
            || !assignment::can_intake(tx, t)?
        {
            return conflict("assignment_secretary_required");
        }
        let result = if call.tool == "assignment_read" {
            let mut page = assignment::host_page(tx, field(&t["to"], "identity")?, args)?;
            if arrangements_enabled && t["arrangement_format"] == 1 && t["resume_id"].is_null() {
                assignment::coordinated::offer(tx, t, &mut page)?;
            }
            page
        } else {
            let source = (call.tool == "assignment_create")
                .then(|| source(tx, &origin))
                .transpose()?;
            assignment::execute(
                tx,
                assignment::Input {
                    turn: t,
                    live: &goal_snapshot(tx, t)?,
                    call: &call.id,
                    source: source.as_deref(),
                    arrangements_enabled,
                },
                call.tool,
                args,
            )?
        };
        let mut out = call.record(
            &json!({"kind":"assignment","view":"private_assignments"}),
            result,
        )?;
        // A registration receipt cannot answer a question that prompted an
        // earlier read. Only the sole call of a turn can finish it here.
        if call.tool == "assignment_create"
            && req["finish_handoff"] == true
            && t["resume_id"].is_null()
            && !tx
                .prepare("SELECT 1 FROM chat_calls WHERE turn=? AND id<>?")?
                .exists(params![call.key(), call.id])?
        {
            if let Some(answer) = assignment::issuance::handoff_receipt(tx, &out)? {
                close_handoff(tx, &call, &mut out, answer)?;
            }
        }
        return Ok(ControlOutcome::plain(out));
    }
    if dismiss {
        return follow::propose(tx, &call, &origin);
    }
    if office_action {
        return operations::propose(&call, &origin, &req["platform"], capacity);
    }
    if manager_action {
        return direct::propose(tx, &call, &origin);
    }
    let source = source(tx, &origin)?;
    if call.tool == "chat_order" {
        let (item, op) = action::decode_order(args, entry(t)?)?;
        return existing::propose(tx, &call, &source, &json!(op), item);
    }
    let goal = decode_goal_for_turn(tx, t, &source, args)?;
    let specs = match goal {
        action::Goal::Create(items) => items,
        action::Goal::Existing(spec) => {
            return existing::propose(tx, &call, &source, &json!(spec), 1)
        }
    };
    tx.execute("INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms) VALUES(?,?,?,'chat_goal','',?,'{\"state\":\"accepting\"}',?)",
         params![call.id,call.session(),call.key(),args.to_string(),now_ms()])?;
    for spec in &specs {
        for dep in &spec.after {
            if let action::After::Operation { operation_id, .. } = dep {
                if !tx.query_row("SELECT EXISTS(SELECT 1 FROM dispatch_call_items WHERE source_id=? AND op_kind='root' AND operation_id=? AND call_id IS NOT NULL)",params![source,operation_id],|r|r.get::<_,bool>(0))?{return invalid("unknown_dispatch_operation");}
            }
        }
    }
    let mut replies = Vec::new();
    let mut out = ControlOutcome::plain(Value::Null);
    for mut spec in specs {
        let operation = match register(&call, &source, &mut spec)? {
            Ok(op) => op,
            Err(reply) => {
                replies.push(reply);
                continue;
            }
        };
        let mut reply = json!({"operation_id":operation,"item":spec.item});
        if spec.pending.is_some() {
            reply = card(&call, &spec, &operation, None)?;
        } else {
            match constraints(tx, &origin, &spec) {
                Err(e @ Error::Storage(_)) => return Err(e),
                Err(Error::Request(reason)) if reason == "missing_write_scope" => {
                    reply = card(&call, &spec, &operation, None)?;
                    reply["reason"] = json!(reason);
                }
                Err(e) => {
                    reply["state"] = json!("denied");
                    reply["reason"] = json!(e.code());
                }
                Ok(limits)
                    if secretary_direct(&origin, &limits)
                        || origin["review_required"] == true
                        || spec.review == Review::BeforeDispatch =>
                {
                    reply = card(&call, &spec, &operation, Some(&limits))?;
                }
                Ok(limits) => {
                    let effect = bind(tx, &origin, &operation, &limits)?;
                    reply = effect.value;
                    if t["dispatch_role"] == "leader" && reply["goal"].is_string() {
                        record_leader_issuance(tx, t)?;
                    }
                    out.events.extend(effect.events);
                }
            }
        }
        replies.push(reply);
    }
    let result = if args.get("items").is_some() {
        json!({"state":"received","items":replies})
    } else {
        replies.remove(0)
    };
    out.value = call.record(&json!({"kind":"goal"}), result)?;
    if req["finish_handoff"] == true {
        if let Some(answer) = handoff_receipt(&out.value) {
            close_handoff(tx, &call, &mut out.value, answer)?;
        }
    }
    Ok(out)
}

pub(in crate::store::work) fn approve_tx(
    tx: &Transaction<'_>,
    req: &Value,
) -> Result<ControlOutcome> {
    approve_checked(tx, req, None)
}

pub(in crate::store::work) fn approve_checked(
    tx: &Transaction<'_>,
    req: &Value,
    verified: Option<(&str, &crate::snapshot::VersionProof)>,
) -> Result<ControlOutcome> {
    let q = get(tx, field(req, "id")?)?;
    if let Some((uid, _)) = verified {
        if req["action"] != "personal.decide"
            || req["decision"] != "approve"
            || q["dispatch_protocol"] != 2
            || q["existing_goal"] != true
            || q["tool"] != "chat_goal"
            || q["kind"] != "plan"
            || q["reviewed_operation"] == true
            || q["effect"]["target"]["instance"] != uid
            || q["effect"]["input"]["action"] != "version.promote"
        {
            return conflict("stale_review");
        }
    }
    seat_decision::check(&q, req)?;
    if q["dispatch_protocol"] != 2 || q["kind"] != "plan" || q["reviewed_operation"] == true {
        return decide(tx, req).map(ControlOutcome::plain);
    }
    let mut allowed = vec!["action", "id", "revision", "decision", "review_id"];
    if q["assignment_ref"].is_string() {
        allowed.push("presented_format");
        let format = if q["effect"]["kind"] == "execution_review" {
            crate::secretary::SUPPLEMENT_REVIEW_FORMAT
        } else if q["effect"]["secretary_direct"] == true {
            crate::secretary::ASSIGNMENT_DIRECT_FORMAT
        } else {
            crate::secretary::ASSIGNMENT_REVIEW_FORMAT
        };
        if req["presented_format"] != format
            || q["effect"]["assignment_format"] != req["presented_format"]
        {
            return conflict("upgrade_client_to_review_plan");
        }
    } else if q["limits"]["bypassed_manager"].is_string() {
        allowed.push("presented_format");
        if req["presented_format"] != crate::secretary::DIRECT_REVIEW_FORMAT
            || q["effect"]["direct_format"] != req["presented_format"]
        {
            return conflict("upgrade_client_to_review_plan");
        }
    }
    models::check_fields(req, &allowed)?;
    if q["revision"] != req["revision"]
        || !req["review_id"].is_string()
        || q["review_id"] != req["review_id"]
    {
        return conflict("stale_review");
    }
    let parent = receipt(tx, field(&q, "turn")?)?;
    items::check(tx, &q, &parent)?;
    if q["decision"].is_object() {
        check_request_match(&q["decision"], req)?;
        let mut result = q["receipt"].clone();
        result["replay"] = json!(true);
        return Ok(ControlOutcome::plain(result));
    }
    current(tx, &parent)?;
    if q["assignment_ref"].is_string() {
        if q["effect"]["kind"] == "execution_review" {
            return assignment::supplement::approve(tx, &q, req);
        }
        if q["effect"]["secretary_direct"] == true {
            return assignments::direct::approve(tx, &q, req);
        }
        return assignments::approve(tx, &q, req);
    }
    let op = field(&q, "operation_id")?;
    let mut out = if q["existing_goal"] == true || q["matter_dismiss"] == true {
        let applied = existing::apply(tx, &parent, &q, req, verified.map(|(_, proof)| proof))?;
        if applied.value["verify_submission"].is_object() {
            if !matches!(q["state"].as_str(), Some("pending" | "deferred"))
                || q["expires_ms"].as_i64().unwrap_or(0) <= now_ms()
            {
                return conflict("inactive_chat_request");
            }
            return Ok(applied);
        }
        applied
    } else if q["manager_direct"] == true {
        direct::approve(tx, &parent, &q)?
    } else {
        let limits = approved_constraints(tx, &parent, &q)?;
        if q["manager_attempt"].is_string() {
            manager::approve(tx, &q, &limits)?
        } else if q["effect"]["waiting_constraints"].is_string() {
            dependencies::approve(tx, &parent, &q, &limits)?
        } else {
            bind(tx, &parent, op, &limits)?
        }
    };
    out.value["id"] = q["id"].clone();
    out.value["turn"] = q["turn"].clone();
    out.value["revision"] = q["revision"].clone();
    if tx.execute("UPDATE chat_requests SET state='done',decision=?,receipt=? WHERE id=? AND turn=? AND revision=? AND expires_ms>? AND decision IS NULL
          AND state IN ('item_pending','item_deferred')",params![req.to_string(),out.value.to_string(),field(&q,"id")?,field(&q,"turn")?,q["revision"].as_i64(),now_ms()])?!=1{return conflict("inactive_chat_request");}
    Ok(out)
}

pub(in crate::store::work::personal) fn check_sources(
    tx: &Connection,
    parent: &Value,
    call: &str,
    saved: &Value,
) -> Result<()> {
    // A later independent lookup cannot have influenced this already
    // frozen proposal. Keep its evidence only if the original log remains
    // an exact prefix. Always revalidate all current grants above.
    let old = saved.as_array().map(Vec::as_slice).unwrap_or_default();
    let current = parent["review_sources"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !current.starts_with(old) {
        return conflict("stale_review");
    }
    for later in &current[old.len()..] {
        if later["audience"]!=parent["to"]["identity"] || !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_calls p JOIN chat_calls d ON p.session=d.session AND d.seq>p.seq
             JOIN personal_turns t ON t.request_id=d.turn AND t.body->>'session'=d.session
             WHERE p.id=? AND p.session=? AND d.id=? AND t.identity=? AND coalesce(t.body->>'parent_turn',t.request_id)=?)",
            params![call,field(parent,"session")?,field(later,"call_id")?,field(&parent["to"],"identity")?,field(parent,"request_id")?],
            |r|r.get::<_,bool>(0))? {return conflict("stale_review");}
    }
    Ok(())
}

fn approved_constraints(tx: &Transaction<'_>, parent: &Value, q: &Value) -> Result<Value> {
    let op = field(q, "operation_id")?;
    let spec: Create = decode(q["limits"]["create"].to_string())?;
    let saved = &q["limits"]["review_sources"];
    check_sources(tx, parent, field(q, "call_id")?, saved)?;
    // Validate the original proposal, not a later sibling read. Only
    // authenticated entries strictly after this call may be set aside.
    // Keep a bare review flag without such evidence fail-closed.
    let mut frozen = parent.clone();
    if spec.override_manager == Some(true)
        && parent["review_sources"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
        && (saved.is_null() || saved.as_array().is_some_and(Vec::is_empty))
    {
        frozen["review_required"] = json!(false);
        frozen["review_sources"] = saved.clone();
    }
    let mut limits = constraints(tx, &frozen, &spec)?;
    limits["review_sources"] = saved.clone();
    if limits["bypassed_manager"].is_string()
        && (q["effect"]["bypassed_manager"] != limits["bypassed_manager"]
            || q["effect"]["manager_epoch"] != limits["manager_epoch"]
            || q["effect"]["direct_format"] != crate::secretary::DIRECT_REVIEW_FORMAT
            || q["decision"].is_object()
                && q["decision"]["presented_format"] != crate::secretary::DIRECT_REVIEW_FORMAT)
    {
        return conflict("stale_review");
    }
    if q["limits"] != limits
        || q["review_id"] != sha256_hex(&json!([op, q["effect"], limits]).to_string())
    {
        return conflict("stale_review");
    }
    limits["reviewed"] = json!(true);
    Ok(limits)
}
