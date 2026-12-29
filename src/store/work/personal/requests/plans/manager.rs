//! Route project staffing and work allocation to the appointed manager.
//! Advice and execution are separate authorities. Only an active project
//! mandate and the validated manager reply can authorize a delegated change.
use super::*;
use crate::store::work::director::authority::{self, Route};
pub(in crate::store::work) mod brief;
mod personnel;
pub(in crate::store::work::personal) mod remaining;
mod report;
pub(in crate::store::work::personal) mod routing;
pub(in crate::store::work::personal) mod service;
pub(super) use routing::annotate;

// A qualified, unambiguous initialism in the local user's message can
// identify a delegated project (e.g. "ABC 工程" for Alpha-Beta-Console).
// Never use a bare acronym, a model argument or a collision as authority.
pub(super) fn initials(name: &str) -> Option<String> {
    if !name.is_ascii() {
        return None;
    }
    let short: String = name
        .split(['-', '_', ' '])
        .filter_map(|word| word.chars().next())
        .collect();
    (short.len() >= 3 && short.chars().all(|c| c.is_ascii_alphabetic()))
        .then(|| short.to_ascii_lowercase())
}

pub(super) fn qualified(turn: &Value, short: &str) -> bool {
    [
        format!("{short}工程"),
        format!("{short} 工程"),
        format!("{short}项目"),
        format!("{short} 项目"),
        format!("project {short}"),
        format!("{short} project"),
    ]
    .iter()
    .any(|token| intent::names_project(turn, token))
}

pub(super) fn named_project(db: &Connection, turn: &Value, name: &str) -> Result<bool> {
    if intent::names_project(turn, name) || delegation::chosen(db, turn, name)? {
        return Ok(true);
    }
    let Some(short) = initials(name) else {
        return Ok(false);
    };
    if !qualified(turn, &short) {
        return Ok(false);
    }
    let mut names = db.prepare("SELECT name FROM projects WHERE name!=?")?;
    for other in names.query_map([name], |r| r.get::<_, String>(0))? {
        let other = other?;
        if other.to_lowercase().contains(&short) || initials(&other).as_ref() == Some(&short) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A direct read-only investigation may rely on a unique local project.
/// Never infer the project from a model's preferred target, a private
/// conversation, an unknown project reference, or a stale session topic.
fn only_investigation(db: &Connection, turn: &Value, name: &str) -> Result<bool> {
    let text = turn["prompt"].as_str().unwrap_or_default();
    if turn["source"] != "local_human_composer"
        || turn["model"]["origin"] != "secretary"
        || !intent::investigation::permits_review(text)
        || !intent::delegated_change(turn, "goal")
        || [
            "项目",
            "工程",
            "仓库",
            "project",
            "repository",
            "workspace",
            "repo ",
        ]
        .iter()
        .any(|v| text.to_lowercase().contains(v))
    {
        return Ok(false);
    }
    let topic = matters::session_topic_project(
        db,
        field(turn, "session")?,
        turn["to"]["identity"].as_str(),
    )?;
    if matches!(
        topic,
        matters::TopicProject::Stale { .. } | matters::TopicProject::Unresolved
    ) {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT count(*)=1 AND min(project)=? FROM project_instances",
        [name],
        |r| r.get(0),
    )?)
}

/// Resolve the human's own qualified abbreviation before applying the
/// regular substring search. Authority still follows the resolved instance.
pub(in crate::store::work::personal::requests) fn goal_target(
    call: &Call<'_>,
    requested: &str,
) -> Result<Option<Value>> {
    if call.tool != "chat_goal"
        || call.args["action"] != "create"
        || (!call.secretary() && !routing::direct_tool(call.turn, call.tool, call.args))
        || call.turn["source"] != "local_human_composer"
    {
        return Ok(None);
    }
    let short = requested.to_ascii_lowercase();
    if !requested.is_empty() && (short.len() < 3 || !qualified(call.turn, &short)) {
        return Ok(None);
    }
    let mut q = call
        .db
        .prepare("SELECT project,uid FROM project_instances ORDER BY project")?;
    let mut rows = q.query([])?;
    let mut found = None;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        if !requested.is_empty() && initials(&name).as_ref() != Some(&short) {
            continue;
        }
        if named_project(call.db, call.turn, &name)?
            || requested.is_empty() && only_investigation(call.db, call.turn, &name)?
        {
            if found.is_some() {
                return Ok(None);
            }
            let uid: String = row.get(1)?;
            if !call.secretary() {
                routing::decide(call.turn, &director::appointment(call.db)?, &name, &uid)?;
            }
            found = Some(json!({"project":name,"instance":uid}));
        }
    }
    Ok(found)
}

// Runs in the finish transaction after the secretary host has stopped. A
// reservation survives a crash or lost reply. Reconcile the original attempt on boot.
pub(in crate::store::work::personal) fn reserve(
    db: &Connection,
    turn: &Value,
    id: &str,
) -> Result<bool> {
    let r = get(db, id)?;
    let mut scoped = turn.clone();
    delegation::constrain(db, &mut scoped, &r["effect"])?;
    let turn = &scoped;
    let e = &r["effect"];
    if r["kind"] != "plan"
        || r["state"] != "pending"
        || r["session"] != turn["session"]
        || r["turn"] != turn["request_id"]
        || r["expires_ms"].as_i64().unwrap_or(0) <= now_ms()
    {
        return Ok(false);
    }
    if let Some(decision) = routing::direct_decision(db, turn, &r)? {
        return Ok(authorize(db, &r, &decision)?["state"] == "executing");
    }
    if turn["model"]["origin"] != "secretary"
        || e["action"] != "consult_manager"
        || intent::turn_holds_reply(turn)
    {
        return Ok(false);
    }
    let m = director::appointment(db)?;
    let policy = &m["policy"];
    let name = field(&e["target"], "project")?;
    if m["epoch"] != e["manager"]["epoch"]
        || m["agent"] != e["manager"]["agent"]
        || policy["projects"][name] != e["target"]["instance"]
        || !authority::in_term(policy, now_ms())
        || !(policy["level"] == 2 || policy["level"] == 1 && e["kind"] == "staffing")
    {
        return Ok(false);
    }
    // A model's project argument alone cannot authorize forwarding the text
    // of a conversation. Require the user to identify this project or a
    // verified same-turn result to anchor it, and review mixed briefs.
    let uid = field(&e["target"], "instance")?;
    // A single-use read can identify an ordinary consultation scope. It
    // cannot substitute for the accepted report in a contextual assignment.
    let by_report = match report::authority(db, turn, e)? {
        Some(false) => return Ok(false),
        Some(true) => true,
        None => false,
    };
    let anchored = by_report
        || named_project(db, turn, name)?
        || e["kind"] == "goal" && only_investigation(db, turn, name)?
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_calls c WHERE c.turn=?1 AND c.session=?2
            AND c.result->>'$.source.project'=?3 AND c.result->>'$.source.instance'=?4
            AND (c.result->>'confirmed'=1 OR (c.tool='chat_lookup' AND c.result->>'state'='verified'
             AND (SELECT CASE WHEN r.state='allowed_once' THEN r.turn=c.turn
                          WHEN r.state='allowed_session' THEN r.expires_ms>?5 ELSE 0 END
                  FROM chat_requests r WHERE r.kind='permission' AND r.scope=c.scope
                  AND r.session=c.session AND r.identity=?6 ORDER BY r.seq DESC LIMIT 1))))",
            params![
                field(turn, "request_id")?,
                field(turn, "session")?,
                name,
                uid,
                now_ms(),
                field(&turn["to"], "identity")?
            ],
            |r| r.get::<_, bool>(0),
        )?;
    if !anchored {
        return Ok(false);
    }
    let brief = format!(
        "{}\n{}",
        field(&e["context"], "user")?,
        e["context"]["change"].as_str().unwrap_or_default()
    )
    .to_lowercase();
    let mut other = db.prepare("SELECT name FROM projects WHERE name!=?")?;
    for row in other.query_map([name], |r| r.get::<_, String>(0))? {
        let other = row?;
        if (intent::contains_target_token(&brief, &other)
            || initials(&other).is_some_and(|short| intent::contains_target_token(&brief, &short)))
            && !delegation::joint_brief(db, e, policy, &other)?
            && !delegation::shadowed(db, turn, &other, &brief)?
        {
            return Ok(false);
        }
    }
    let mut decision = json!({"decision":"manager_advice","agent":m["agent"],"epoch":m["epoch"],
        "instance":e["target"]["instance"]});
    if by_report {
        decision["report_followup"] = json!(true);
    }
    Ok(authorize(db, &r, &decision)?["state"] == "executing")
}

fn applies(c: &Call<'_>) -> bool {
    match c.tool {
        "chat_staffing" => {
            c.args["project"].is_string()
                || (c.args["standalone"] != true
                    && matches!(
                        c.turn["continuation"]["tool"].as_str(),
                        Some("chat_import" | "chat_project")
                    )
                    && c.turn["continuation"]["result"]["project"].is_string())
        }
        "chat_goal" => c.args["action"] == "create",
        "chat_coordination" => c.args["action"] == "move" && c.args["project"].is_string(),
        "chat_order" => matches!(
            c.args["action"].as_str(),
            Some("create" | "reassign" | "move" | "priority")
        ),
        _ => false,
    }
}

fn project(c: &Call<'_>) -> Result<Option<(String, String)>> {
    if c.tool == "chat_staffing" && !c.args["project"].is_string() {
        let p = field(&c.turn["continuation"]["result"], "project")?;
        return Ok(Some((p.to_owned(), knowledge::uid(c.db, p)?)));
    }
    let refs = c.targets()?;
    // A direct chat can only present options that belong to this office.
    // Check this before the ordinary project picker sees a partial match.
    if !c.secretary() {
        let office = director::appointment(c.db)?;
        for project in &refs {
            routing::decide(
                c.turn,
                &office,
                field(project, "project")?,
                field(project, "instance")?,
            )?;
        }
    }
    if refs.len() != 1 || lookup::needs_project_clarification(&refs) {
        return Ok(None);
    }
    Ok(Some((
        field(&refs[0], "project")?.to_owned(),
        field(&refs[0], "instance")?.to_owned(),
    )))
}

fn roster(db: &Connection, b: &Board, uid: &str) -> Result<Value> {
    let mut list = assignment::roster(db, Some(b))?;
    // A position is the last reviewed hiring suggestion, not an entitlement.
    let mut q = db.prepare(
        "SELECT member.value->>'position' FROM chat_requests r,
        json_each(r.body,'$.effect.people') member WHERE r.kind='plan' AND r.state='done'
        AND r.body->>'tool'='chat_staffing' AND r.body->>'$.effect.target.instance'=?1
        AND member.value->>'id'=?2 ORDER BY r.seq DESC LIMIT 1",
    )?;
    for v in &mut list {
        let id = field(v, "id")?;
        let title = q
            .query_row(params![uid, id], |row| row.get::<_, Option<String>>(0))
            .optional()?
            .flatten();
        *v = json!({"id":id,"name":v["name"],"role":v["role"],"position":title});
    }
    Ok(json!(list))
}

// Project-local appointment information only. A separate candidate list
// is shown to the human before sharing availability with the manager.
fn pool(db: &Connection, env: &Value, name: &str, uid: &str, args: &Value) -> Result<Vec<Value>> {
    if args["mode"] == "hire" {
        return Ok(Vec::new());
    }
    let installed = entries(&env["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let report = availability::snapshot(
        db,
        &json!({"project":name,"expected_instance":uid}),
        Some(&installed),
    )?;
    let mut available = entries(&report["people"])
        .iter()
        .filter(|r| {
            r["eligible"] == true
                && matches!(r["availability"].as_str(), Some("idle" | "shareable"))
                && r["active"].as_u64() == Some(0)
                && !entries(&args["exclude"])
                    .iter()
                    .any(|x| x == &r["id"] || x == &r["display_name"])
        })
        .collect::<Vec<_>>();
    available.sort_by_key(|r| r["availability"] != "idle");
    Ok(available
        .into_iter()
        .map(|r| {
            json!({"id":r["id"],"name":r["display_name"],"identity":r["identity"],
        "availability":r["availability"],"queued":r["queued"],"waiting":r["waiting"]})
        })
        .collect())
}

pub(super) fn preview(c: &Call<'_>, env: &Value, prior: &Value, capacity: i64) -> Result<Preview> {
    let contention = c.tool == "chat_coordination";
    if contention {
        // The owner picker is also used for inquiries and explicit reviews.
        // Route only a named, delegated move of an existing order.
        if !applies(c) || !intent::delegated_change(c.turn, "order") {
            return ordinary(c, env, prior, capacity);
        }
        models::check_fields(c.args, &["action", "person", "project"])?;
    } else if !matches!(c.tool, "chat_staffing" | "chat_order" | "chat_goal") {
        return ordinary(c, env, prior, capacity);
    }
    let mut args = c.args.clone();
    let direct = args
        .as_object_mut()
        .and_then(|a| a.remove("secretary_selection"));
    let clean = Call {
        args: &args,
        id: c.id.clone(),
        ..*c
    };
    let direct = match direct {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        _ => return invalid("invalid_selection_source"),
    };
    // A concrete appointment plan is reviewed once as a whole. Supplying
    // an owner for a task never changes the office that dispatches it.
    let named_staffing = c.tool == "chat_staffing"
        && (direct
            || args["mode"] == "mixed"
            || !entries(&args["people"]).is_empty()
            || !entries(&args["names"]).is_empty()
            || args["leader"].is_string());
    if !applies(c) {
        return ordinary(&clean, env, prior, capacity);
    }
    let m = director::appointment(c.db)?;
    let mut reviewed = prior["effect"]["coordination"].clone();
    let applying =
        (prior["state"] == "executing" || delegation::revising(c, prior)) && reviewed.is_object();
    if c.tool == "chat_goal" {
        if let Some(stop) = goal::preflight(&args, false)? {
            return Ok(stop);
        }
    }
    let Some((name, uid)) = project(c)? else {
        if applying {
            return conflict("project_changed");
        }
        return match ordinary(&clean, env, prior, capacity)? {
            Preview::Plan(_) => Ok(Preview::Unavailable("choose_project_for_manager")),
            other => Ok(other),
        };
    };
    let p = Store::query_project(c.db, &name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(c.db, &p)?;
    if p.status != "active" {
        return Ok(Preview::Unavailable("inactive_project"));
    }
    if c.tool == "chat_goal" && b.leader.is_none() && (!b.enabled || args["dispatch"] == "queue") {
        return Ok(Preview::Unavailable("appoint_project_leader_first"));
    }
    // Resolve the user's runtime choice before requesting a recommendation.
    // This preview is read-only. Its people and positions are discarded.
    if c.tool == "chat_staffing"
        && prior["state"] != "executing"
        && (args["choose_model"] == true
            || args["candidate_ref"].is_string()
            || args["model"].is_string()
            || args["choice_list_version"].is_string())
    {
        let mut probe = args.clone();
        probe["project"] = json!(name);
        if b.leader.is_none() && probe["leader"].is_null() {
            probe["leader"] = json!("first");
        }
        let selection = Call {
            args: &probe,
            id: c.id.clone(),
            ..*c
        };
        match staffing::preview(&selection, env, &Value::Null)? {
            Preview::Plan(_) => (),
            need => return Ok(need),
        }
    }
    // A new root has no existing order to overwrite. A sibling's claim may
    // advance the board while its Manager is answering. Keep the original
    // consultation version in both the binding and the review envelope,
    // rebuilding all other facts from the live project on each pass.
    let original = &prior["effect"];
    let consulting_root = c.tool == "chat_goal"
        && args["action"] == "create"
        && prior["state"] == "executing"
        && prior["decision"]["decision"] == "manager_advice"
        && original["action"] == "consult_manager"
        && original["kind"] == "goal"
        && original["dispatch_item"].is_object();
    let version = if consulting_root {
        original["target"]["version"]
            .as_u64()
            .filter(|v| *v <= b.version)
            .ok_or_else(|| Error::Conflict("manager_context_changed".into()))?
    } else {
        b.version
    };
    let target = json!({"project":name,"instance":uid,"version":version});
    let user = field(c.turn, "prompt")?;
    let staffing = c.tool == "chat_staffing";
    // A manager's reviewed recommendation contains the selected people
    // and sometimes the first Leader. They are the result of the original
    // consultation, not a second request for direct user selection. Keep
    // the dispatcher pinned and re-check the live term and scope below.
    let recommended =
        applying && reviewed["request"].is_string() && reviewed["binding"]["source"] == "manager";
    let route = if staffing
        && ((named_staffing && !recommended)
            || !m["agent"].is_string()
            || !matches!(m["policy"]["level"].as_u64(), Some(1 | 2))
            || director::check_scope(c.db, &m["policy"], &p).is_err())
    {
        Route::Leader
    } else if staffing {
        Route::Manager
    } else {
        routing::decide(c.turn, &m, &name, &uid)?
    };
    let mut binding = routing::binding(c.db, route, &target, &b, &m)?;
    if staffing && route == Route::Leader {
        binding["source"] = json!("user");
        binding["dispatcher"] = json!("0");
    }
    let source = binding["source"].clone();
    // Only a human-approved local plan may return to the normal drift
    // review on a board edit. Its new effect must carry the live version
    // so perform invalidates the old decision before writing anything.
    // The office, appointment, project instance and dispatcher still have
    // to match. Automatic dispatches and manager advice stay fully pinned.
    if applying
        && prior["decision"]["decision"] == "approve"
        && source == "leader"
        && reviewed["binding"]["target"]["version"].is_number()
    {
        reviewed["binding"]["target"]["version"] = target["version"].clone();
    }
    if applying && reviewed["binding"] != binding {
        return conflict("manager_context_changed");
    }
    if !applying
        && prior["effect"]["action"] == "consult_manager"
        && prior["effect"]["binding"] != binding
    {
        return conflict("manager_context_changed");
    }
    let mut input = args.clone();
    let mut selected = Value::Null;
    let mut child_constraints = None;
    if c.tool == "chat_order" && matches!(args["action"].as_str(), Some("create" | "reassign")) {
        let idx = match order::assignment_target(&clean, &name, &uid, &b, &p)? {
            Ok(idx) => idx,
            Err(need) => return Ok(need),
        };
        let o = &b.orders[idx];
        let previous = (args["action"] == "reassign").then_some(o.owner.as_str());
        match routing::owner(&clean, &name, &uid, &b, previous)? {
            Ok(Some(person)) => input["owner"] = person["id"].clone(),
            Ok(None) => {}
            Err(need) => return Ok(need),
        }
        selected = json!({"id":o.id,"owner":o.owner,"parent":o.parent,
            "version":o.version,"state":o.state,"outcome":o.outcome,"scope":o.scope,
            "acceptance":o.acceptance});
        if args["action"] == "create" {
            if !applying && route == Route::Manager {
                let paths = match order::child_paths(&clean, &b, o)? {
                    Ok(paths) => paths,
                    Err(need) => return Ok(need),
                };
                child_constraints = Some(json!({"write_paths":paths}));
            }
            for key in ["scope", "acceptance"] {
                if input.get(key).is_none() {
                    input[key] = selected[key].clone();
                }
            }
        }
    }
    if applying || route != Route::Manager {
        let local = Call {
            args: &input,
            id: c.id.clone(),
            ..*c
        };
        let mut out = ordinary(&local, env, prior, capacity)?;
        if let Preview::Plan(e) = &mut out {
            if e["target"]["instance"] != uid {
                return conflict("manager_context_changed");
            }
            e["coordination"] = if applying {
                reviewed
            } else {
                json!({"source":source,"binding":binding})
            };
        }
        return Ok(out);
    }
    let kind = match c.tool {
        "chat_staffing" => "staffing",
        "chat_order" | "chat_coordination" => "order",
        _ => "goal",
    };
    let action = "consult_manager";
    let manager = &binding["manager"];
    let mut context = json!({"author":m["agent"],"epoch":m["epoch"],"project":name,
        "leader":b.leader,"user":user,"task":kind,"operation":args["action"]});
    if kind == "goal" {
        let readonly = intent::goal_read_only(c.turn, &args) || args["work_kind"] == "read_only";
        context["constraints"] =
            brief::constraints(&args, readonly, intent::turn_holds_execution(c.turn));
        match goal::bounded_paths(c.turn, &args, &b) {
            Ok(Some(paths)) => context["constraints"]["write_paths"] = json!(paths),
            Ok(None) => {}
            Err(reason) => return Ok(Preview::Unavailable(reason)),
        }
    } else {
        context["members"] = roster(c.db, &b, &uid)?;
    }
    let mut contention_review = None;
    if contention {
        // Resolve the one runnable alternative on the live boards. Bind the
        // complete observation locally, but send only the selected project's
        // order to its Manager. Other projects may be outside their mandate.
        let plan = match coordination::preview(&clean, env, prior)? {
            Preview::Plan(plan) => plan,
            need => return Ok(need),
        };
        let review = &plan["review"];
        let candidate = &review["candidate"];
        if plan["target"]["instance"] != uid || candidate["project"] != name {
            return conflict("manager_context_changed");
        }
        contention_review = Some(field(review, "review_id")?.to_owned());
        context["selected_order"] = json!({"id":candidate["order"],"owner":candidate["owner"],
            "position":candidate["position"],"before":candidate["before"]});
    } else if kind == "order" {
        context["selected_order"] = selected;
        context["assigned_member"] = input["owner"].clone();
        if let Some(constraints) = child_constraints {
            context["constraints"] = constraints;
        }
        if matches!(args["action"].as_str(), Some("priority" | "move")) {
            match order::preview(&clean, env, prior)? {
                Preview::Plan(effect) => context["selected_order"] = effect["work_order"].clone(),
                need => return Ok(need),
            }
        }
    }
    if let Some(change) = c.turn["continuation"]["change"].as_str() {
        context["change"] = json!(change);
    }
    let mut candidate_binding = None;
    if kind == "staffing" {
        let n = match args.get("count") {
            Some(value) => value
                .as_i64()
                .filter(|n| *n > 0)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| Error::Request("invalid_staffing_count".into()))?,
            None => entries(&args["people"]).len().max(1),
        };
        context["mode"] = args["mode"].clone();
        let mut candidates = pool(c.db, env, &name, &uid, &args)?;
        if m["policy"]["level"] == 2
            && candidates
                .get(n - 1)
                .is_some_and(|p| p["availability"] == "idle")
        {
            candidates.retain(|p| p["availability"] == "idle");
        }
        if args["mode"] == "transfer" && candidates.len() < n {
            return Ok(Preview::Unavailable("insufficient_manager_candidates"));
        }
        if !staffing::hire_rows_fit(n.saturating_sub(candidates.len())) {
            return Ok(Preview::Unavailable("staffing_review_too_large"));
        }
        // A reissued public ID or a changed seat invalidates the advice,
        // including advice offered by an L1 appointment.
        candidate_binding = Some(sha256_hex(&json!(candidates).to_string()));
        for candidate in &mut candidates {
            candidate.as_object_mut().unwrap().remove("identity");
        }
        context["candidates"] = json!(candidates);
        context["count"] = json!(n);
        context["needs_leader"] = json!(b.leader.is_none());
    }
    let mut effect = json!({"kind":kind,"action":action,"target":target,"manager":manager,
        "context":context,"binding":binding});
    if kind == "goal" {
        // An unrelated run is harmless. A pause, a different Leader runtime
        // or a change to the permitted workspace is material even if the
        // directory and appointment IDs have not changed.
        let seat = b.leader.as_ref().and_then(|id| b.seats.get(id));
        let paths = planning::project_paths(c.db, &name)?;
        let guard = json!([
            b.enabled,
            b.automatic,
            b.dispatch.paused(),
            seat,
            paths,
            p.snapshot_id
        ]);
        effect["goal_binding"] = json!(sha256_hex(&guard.to_string()));
    }
    if let Some(id) = contention_review {
        effect["contention_review"] = json!(id);
    }
    if let Some(binding) = candidate_binding {
        effect["candidate_binding"] = json!(binding);
    }
    Ok(Preview::Plan(effect))
}

pub(super) fn gate(e: &Value) -> bool {
    matches!(
        e["action"].as_str(),
        Some("consult_manager" | "confirm_secretary")
    )
}

// Only transfer a work specification. Cost limits, paths, approvals,
// dispatch, identity, runtime and lifecycle settings never come from the manager.
fn proposed_args(e: &Value, raw: &Value, answer: &Value) -> Result<Value> {
    let mut a = raw.clone();
    let map = a
        .as_object_mut()
        .ok_or_else(|| Error::Request("invalid_plan".into()))?;
    map.remove("secretary_selection");
    // The gate has checked and consumed this version of the choice list.
    // Revalidate its bound candidate against the live host, not the closed list.
    if e["kind"] == "staffing" && map.contains_key("candidate_ref") {
        map.remove("choice_list_version");
    }
    map.insert("project".into(), e["target"]["project"].clone());
    if e["action"] == "confirm_secretary" {
        return Ok(a);
    }
    if e["kind"] == "goal" {
        let handoff =
            brief::goal(&e["context"], answer).map_err(|why| Error::Request(why.into()))?;
        map.insert("outcome".into(), handoff["outcome"].clone());
        if handoff["constraints"]["read_only"] == true {
            map.insert("work_kind".into(), json!("read_only"));
        }
        return Ok(a);
    }
    if e["kind"] == "order" {
        let proposed =
            brief::order(&e["context"], &a, answer).map_err(|why| Error::Request(why.into()))?;
        // Advice cannot select a different order, person or index. The
        // coordination picker resolves the candidate afresh below.
        return Ok(if e["contention_review"].is_string() {
            a
        } else {
            proposed
        });
    }
    if e["kind"] != "staffing" {
        return invalid("unknown_manager_task");
    }
    let allowed: &[&str] = &["positions", "people", "alternatives", "reason", "impact"];
    models::check_fields(answer, allowed)
        .map_err(|_| Error::Request("invalid_manager_advice".into()))?;
    for key in allowed {
        if matches!(*key, "people" | "alternatives") {
            continue;
        }
        if *key == "positions" {
            let n = e["context"]["count"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or_default();
            if entries(&answer[*key]).len() != n || n == 0 {
                return invalid("manager_headcount_mismatch");
            }
            let selected = entries(&answer["people"]);
            let alternatives = entries(&answer["alternatives"]);
            let candidates = entries(&e["context"]["candidates"]);
            let mut seen = BTreeSet::new();
            if !answer["people"].is_array()
                || !answer["alternatives"].is_array()
                || selected.len() != candidates.len().min(n)
                || selected.iter().chain(alternatives).any(|id| {
                    !id.is_string()
                        || !seen.insert(id.as_str())
                        || !candidates.iter().any(|p| p["id"] == *id)
                })
            {
                return invalid("invalid_manager_selection");
            }
            for field in ["leader", "position", "names", "people"] {
                map.remove(field);
            }
            map.insert(
                "mode".into(),
                json!(if selected.is_empty() {
                    "hire"
                } else if selected.len() == n {
                    "transfer"
                } else {
                    "mixed"
                }),
            );
            map.insert("people".into(), answer["people"].clone());
            map.insert("count".into(), json!(n));
            if e["context"]["needs_leader"] == true {
                map.insert("leader".into(), json!("first"));
            }
        } else {
            let value = field(answer, key)?;
            if value.len() > 4096 || value.chars().any(|c| c.is_control() && c != '\n') {
                return invalid("invalid_manager_text");
            }
        }
        if !matches!(*key, "impact" | "reason") {
            map.insert((*key).to_string(), answer[*key].clone());
        }
    }
    Ok(a)
}

// Called only after a fresh preview, inside the same transaction as the
// manager's reply. Never accept this decision from a chat tool or an API caller.
fn delegated(db: &Connection, call: &Call<'_>, r: &Value, plan: &Value) -> Result<bool> {
    let decision = &r["decision"];
    if decision["decision"] != "manager_advice" || !routing::routine(db, call.turn, plan)? {
        return Ok(false);
    }
    let m = director::appointment(db)?;
    let name = field(&plan["target"], "project")?;
    let uid = field(&plan["target"], "instance")?;
    Ok(m["agent"] == decision["agent"]
        && m["epoch"] == decision["epoch"]
        && decision["instance"] == uid
        && authority::permits_dispatch(&m["policy"], name, uid, now_ms()))
}

// The internal service supplies the reply before host cleanup. Recording a
// late result is deliberately separate from acting on it. Only perform()
// can check the live approval, identity, scope and project version and act.
pub(in crate::store::work::personal) fn receive(db: &Connection, req: &Value) -> Result<Value> {
    let id = field(req, "id")?;
    let r = get(db, id)?;
    let sent = step(db, id, "manager_sent")?
        .ok_or_else(|| Error::Conflict("manager_dispatch_missing".into()))?;
    let reply = &req["reply"];
    if r["effect"]["action"] != "consult_manager"
        || sent["operation"] != id
        || sent["review_id"] != r["review_id"]
        || sent["revision"] != r["revision"]
        || !reply.is_object()
        || reply.to_string().len() > 32768
    {
        return conflict("invalid_manager_advice");
    }
    let attempt = req["manager_attempt"].as_str().unwrap_or(id);
    if sent["attempt"].as_str().unwrap_or(id) != attempt {
        return conflict("stale_dispatch_attempt");
    }
    proposed_args(&r["effect"], &r["input"], reply)?;
    let result = json!({"operation":id,"attempt":attempt,"revision":r["revision"],"review_id":r["review_id"],"advice":reply});
    if let Some(existing) = step(db, id, "manager_result")? {
        if result != existing {
            return conflict("conflicting_manager_receipt");
        }
        return Ok(json!({"replay":true}));
    }
    delegation::received(db, &r, attempt, &result)?;
    register(db, id, "manager_result", &result)?;
    Ok(json!({"recorded":true,"turn":r["turn"]}))
}

pub(super) fn advance(
    tx: &Transaction<'_>,
    call: &Call<'_>,
    r: &Value,
    req: &Value,
    capacity: i64,
) -> Result<ControlOutcome> {
    let e = &r["effect"];
    let id = field(r, "id")?;
    let managed = e["action"] == "consult_manager";
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let mut answer = Value::Null;
    if managed {
        let reservation = step(tx, id, "manager_dispatch")?;
        let reserved = reservation.is_some();
        let sent = step(tx, id, "manager_sent")?;
        let result = step(tx, id, "manager_result")?;
        if r["decision"]["report_followup"] == true
            && sent.is_none()
            && report::authority(tx, call.turn, e)? != Some(true)
        {
            return conflict("manager_context_changed");
        }
        if req["phase"] == "manager_check" {
            if sent.is_some() || result.is_some() {
                return conflict("manager_already_started");
            }
            if !reservation
                .as_ref()
                .is_some_and(|v| v["review_id"] == r["review_id"] && v["operation"] == id)
            {
                return conflict("manager_dispatch_missing");
            }
            let attempt = req["manager_attempt"].as_str().unwrap_or(id);
            if reservation
                .as_ref()
                .and_then(|x| x["attempt"].as_str())
                .unwrap_or(id)
                != attempt
            {
                return conflict("stale_dispatch_attempt");
            }
            let version = reservation
                .as_ref()
                .and_then(|step| step["version"].as_i64());
            if version.is_none() || service::available(tx, &req["platform"])? != version {
                return conflict("manager_service_changed");
            }
            // All routes share the same durable pre-send fence.
            delegation::sent(tx, r, attempt)?;
            register(
                tx,
                id,
                "manager_sent",
                &json!({"kind":"manager_sent","operation":id,"attempt":attempt,
                "review_id":r["review_id"],"revision":r["revision"],"epoch":e["manager"]["epoch"]}),
            )?;
            tx.execute(
                "UPDATE personal_turns SET body=json_set(body,'$.progress.wait.sent_ms',?)
                WHERE request_id=? AND status='waiting' AND body->>'$.progress.wait.id'=?",
                params![now_ms(), field(r, "turn")?, id],
            )?;
            return Ok(ControlOutcome::plain(
                json!({"valid":true,"turn":r["turn"]}),
            ));
        }
        let Some(result) = result else {
            if reserved || sent.is_some() {
                let mut receipt = r["receipt"].clone();
                receipt["replay"] = json!(true);
                return Ok(ControlOutcome::plain(receipt));
            }
            let Some(version) = service::available(tx, &req["platform"])? else {
                return service::park(tx, r);
            };
            let attempt = delegation::reserve_manager(tx, r)?;
            register(
                tx,
                id,
                "manager_dispatch",
                &json!({"kind":"manager_dispatch","agent":e["manager"]["agent"],"epoch":e["manager"]["epoch"],
                    "operation":id,"attempt":attempt,"version":version,"review_id":r["review_id"]}),
            )?;
            return Ok(ControlOutcome::plain(
                json!({"manager_job":{"attempt":attempt,"context":e["context"],"version":version}}),
            ));
        };
        if !reserved
            || sent.is_none()
            || result["operation"] != id
            || result["review_id"] != r["review_id"]
            || result["revision"] != r["revision"]
        {
            return conflict("manager_dispatch_missing");
        }
        delegation::finish_manager(tx, r, &result)?;
        answer = result["advice"].clone();
    }
    let args = proposed_args(e, call.args, &answer)?;
    if intent::check_turn_allows_tool_proposal(
        call.turn,
        call.tool,
        &args,
        e["target"]["project"].as_str(),
    )
    .is_some()
    {
        return conflict("manager_proposal_outside_user_intent");
    }
    let next = Call {
        args: &args,
        id: mint_random_hex(16)?,
        ..*call
    };
    let mut plan = match ordinary(&next, &req["platform"], &Value::Null, capacity)? {
        Preview::Plan(effect) => effect,
        Preview::Unavailable(reason) => return conflict(reason),
        Preview::Discover(plan) => {
            return Ok(ControlOutcome::plain(json!({"model_discovery":plan})))
        }
        _ => return conflict("review_project_inputs_first"),
    };
    if next.tool == "chat_coordination"
        && (plan["kind"] != "coordination"
            || plan["action"] != "move"
            || !e["contention_review"].is_string()
            || plan["review"]["review_id"] != e["contention_review"])
    {
        return conflict("coordination_changed");
    }
    if plan["target"]["instance"] != e["target"]["instance"]
        || plan["target"]["project"] != e["target"]["project"]
    {
        return conflict("manager_project_changed");
    }
    if intent::turn_holds_execution(next.turn) && may_start_work(&plan) {
        return conflict("execution_on_hold");
    }
    let kind = if managed {
        "manager_advice"
    } else {
        "secretary_selection"
    };
    let mut receipt = json!({"kind":kind,"project":e["target"]["project"],"instance":e["target"]["instance"],
        "version":e["target"]["version"],"agent":e["manager"]["agent"],"epoch":e["manager"]["epoch"]});
    if plan["kind"] == "order" && plan["action"] == "create" {
        receipt["write_paths"] = plan["subtask"]["write_paths"].clone();
    }
    register(tx, id, kind, &receipt)?;
    // ordinary() has just validated the new order on the live board in
    // this same transaction. Bind its own review and write to that version.
    // The original advice and receipt retain the consultation version.
    let mut binding = e["binding"].clone();
    if managed && e["kind"] == "goal" {
        binding["target"]["version"] = plan["target"]["version"].clone();
    }
    plan["coordination"] = json!({"request":id,"source":binding["source"],"binding":binding});
    if r["decision"]["decision"] == "manager_advice" {
        plan["coordination"]["mandate"] = r["decision"].clone();
    }
    if managed && e["kind"] == "goal" {
        plan["coordination"]["handoff"] =
            brief::goal(&e["context"], &answer).map_err(|why| Error::Request(why.into()))?;
    }
    if managed && e["kind"] == "staffing" {
        let r = &answer;
        plan["coordination"]["recommendation"] = json!({"reason":r["reason"],"impact":r["impact"],"alternatives":r["alternatives"],"openings":plan["create"]});
    }
    if e["dispatch_item"].is_object() {
        plan["dispatch_item"] = e["dispatch_item"].clone();
    }
    let execute = delegated(tx, call, r, &plan)?;
    let mut done = ControlOutcome::plain(receipt);
    complete(tx, r, &mut done, false)?;
    let waiting = present(&next, plan, r)?;
    tx.execute("UPDATE personal_turns SET status='waiting',body=json_remove(body,'$.decision_id','$.continuation') WHERE request_id=?",[call.key()])?;
    if execute {
        let child = get(tx, field(&waiting, "request")?)?;
        let decision = json!({"decision":"manager_execute","consultation":id,"agent":e["manager"]["agent"],
            "epoch":e["manager"]["epoch"],"instance":e["target"]["instance"]});
        if authorize(tx, &child, &decision)?["state"] != "executing" {
            return conflict("manager_context_changed");
        }
        let mut result = match next.tool {
            "chat_goal" => goal::apply(tx, &child, req)?,
            "chat_order" => order::apply(tx, &child, req)?,
            "chat_coordination" => coordination::apply(tx, &child, req)?,
            _ => return conflict("outside_delegation"),
        };
        if result.value["kind"] != child["effect"]["kind"] {
            return conflict("unexpected_manager_operation");
        }
        result.value["managed_by"] = decision;
        complete(tx, &child, &mut result, req["resume"] == true)?;
        return Ok(result);
    }
    done.value["next_review"] = waiting["request"].clone();
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_cannot_select_unreviewed_people_or_expand_execution() {
        let e = json!({"kind":"staffing","action":"consult_manager","target":{"project":"a"},
            "context":{"count":2,"needs_leader":true,"candidates":[{"id":"123"}]}});
        let input = json!({"project":"a","mode":"fill","position":"ignored","count":2});
        let answer = json!({"people":["123"],"alternatives":[],"positions":["Lead","Test"],
            "impact":"One new colleague", "reason":"Separation"});
        let result = proposed_args(&e, &input, &answer).unwrap();
        assert_eq!(result["mode"], "mixed");
        assert_eq!(result["people"], json!(["123"]));
        assert_eq!(result["leader"], "first");
        for (key, value) in [
            ("people", json!(["404"])),
            ("people", json!([])),
            ("alternatives", json!(["123"])),
            ("positions", json!(["Lead"])),
            ("project", json!("other")),
        ] {
            let mut invalid = answer.clone();
            invalid[key] = value;
            assert!(proposed_args(&e, &input, &invalid).is_err(), "{key}");
        }
        let g = json!({"kind":"goal","action":"consult_manager","target":{"project":"a"}});
        let draft = json!({"project":"a","dispatch":"register","write_paths":[]});
        let spec = json!({"outcome":"x","scope":"y","acceptance":"z","verification":"test"});
        for key in [
            "write_paths",
            "dispatch",
            "max_calls",
            "project",
            "approval",
            "secretary_selection",
        ] {
            let mut invalid = spec.clone();
            invalid[key] = json!("run");
            assert!(proposed_args(&g, &draft, &invalid).is_err(), "{key}");
        }
    }
}
