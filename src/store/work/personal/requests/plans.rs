//! A plan is a single human decision, scoped to its issuer, session and
//! revision. Only internal control-plane messages can advance approved steps.
use super::*;
mod assignment;
mod briefing;
pub(super) mod choices;
mod coordination;
pub(in crate::store::work::personal) mod delegation;
pub(super) mod goal;
mod governance;
mod group;
mod handover;
pub(in crate::store::work) mod inquiry;
mod intake;
mod meeting;
pub(in crate::store::work) mod message;
mod model_config;
pub(in crate::store::work::personal) mod order;
mod person;
mod personnel;
pub(in crate::store) mod project;
mod staffing;
mod staffing_history;
pub(in crate::store::work::personal) use staffing::seats;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "chat_plan_steps")? {
        return inquiry::initialize(db);
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE chat_plan_steps(
        request TEXT NOT NULL,step TEXT NOT NULL,body TEXT NOT NULL,created_ms INTEGER NOT NULL,
        PRIMARY KEY(request,step));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::CHAT_PLAN_WRITER],
    )?;
    tx.commit()?;
    inquiry::initialize(db)
}

// Reuse the same validators as the advanced forms without saving a preview.
fn dry_run<T>(db: &Connection, check: impl FnOnce() -> Result<T>) -> Result<T> {
    db.execute_batch("SAVEPOINT chat_preview")?;
    let result = check();
    db.execute_batch("ROLLBACK TO chat_preview; RELEASE chat_preview")?;
    result
}

fn entries(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(in crate::store::work::personal) fn step(
    db: &Connection,
    id: &str,
    key: &str,
) -> Result<Option<Value>> {
    if let Some(rows) = staffing_history::facts(db, id, Some(key))? {
        return Ok(rows.into_iter().next());
    }
    Ok(db
        .query_row(
            "SELECT body FROM chat_plan_steps WHERE request=? AND step=?",
            params![id, key],
            |r| stored_json(r.get(0)?),
        )
        .optional()?)
}

fn register(db: &Connection, id: &str, key: &str, body: &Value) -> Result<()> {
    db.execute(
        "INSERT INTO chat_plan_steps VALUES(?,?,?,?)",
        params![id, key, body.to_string(), now_ms()],
    )?;
    Ok(())
}

fn summary(db: &Connection, id: &str) -> Result<Vec<Value>> {
    if let Some(rows) = staffing_history::facts(db, id, None)? {
        return Ok(rows);
    }
    let mut stmt = db.prepare("SELECT body FROM chat_plan_steps WHERE request=? AND step!='manager_result' ORDER BY rowid")?;
    let rows = stmt.query_map([id], |r| stored_json(r.get(0)?))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Store {
    /// Compare against the same ordered facts used when publishing a plan.
    /// A staffing re-preview may refer to steps on an earlier, obsolete card.
    pub(crate) fn plan_steps_match(db: &Connection, id: &str, completed: &Value) -> Result<bool> {
        match summary(db, id) {
            Ok(steps) => Ok(completed.as_array() == Some(&steps)),
            Err(e @ Error::Storage(_)) => Err(e),
            Err(_) => Ok(false),
        }
    }
}

enum Preview {
    Plan(Value),
    Inspect(Value),
    Discover(Value),
    Clarify(Value),
    Unavailable(&'static str),
}

type PlanCheck<T> = Result<std::result::Result<T, Preview>>;

fn clarify(question: &str, choices: Vec<String>) -> Result<Preview> {
    super::build_paged_question(question, choices, None, 0, true).map(Preview::Clarify)
}

fn preview(call: &Call<'_>, env: &Value, previous: &Value, capacity: i64) -> Result<Preview> {
    if call.turn["dispatch_protocol"] == 2 {
        let args = v2::operations::native_args(call)?;
        let native = Call {
            args: &args,
            id: call.id.clone(),
            ..*call
        };
        return ordinary(&native, env, previous, capacity);
    }
    let mut proposal = ordinary(call, env, previous, capacity)?;
    if let Preview::Plan(effect) = &mut proposal {
        delegation::restore(call, effect)?;
    }
    Ok(proposal)
}

fn ordinary(call: &Call<'_>, env: &Value, previous: &Value, capacity: i64) -> Result<Preview> {
    use crate::store::work::personal::catalog::PlanTool;
    if !call.secretary() {
        return invalid("secretary_required");
    }
    let Some(plan_tool) = PlanTool::parse(call.tool) else {
        return invalid("unsupported_plan");
    };
    let mut preview = match plan_tool {
        PlanTool::Assignment => assignment::preview(call, env, previous),
        PlanTool::Briefing => briefing::preview(call, previous),
        PlanTool::Person => person::preview(call, env, previous),
        PlanTool::Governance => governance::preview(call, previous),
        PlanTool::Group => group::preview(call, env, previous),
        PlanTool::Import => intake::preview(call, env),
        PlanTool::Project => project::preview(call, env, previous),
        PlanTool::Goal => goal::preview(call, env),
        PlanTool::Inquiry => inquiry::preview(call, env),
        PlanTool::Message => message::preview(call, env, previous, capacity),
        PlanTool::Meeting => meeting::preview(call, env, previous),
        PlanTool::Coordination => coordination::preview(call, env, previous),
        PlanTool::Delivery => handover::preview(call, env, previous),
        PlanTool::Order => order::preview(call, env, previous),
        PlanTool::Staffing => staffing::preview(call, env, previous),
        PlanTool::ModelConfig => model_config::preview(call, env, previous),
    }?;
    if let Preview::Plan(effect) = &mut preview {
        if call.tool == "chat_project" && effect["action"] == "create" {
            if call.turn["dispatch_protocol"] == 2 {
                crate::store::work::assignment::creation::prepare(
                    call.db,
                    items::parent(call.turn)?,
                    field(&call.turn["to"], "identity")?,
                    call.session(),
                    call.args,
                    call.turn["review_operation"]
                        .as_str()
                        .or(previous["operation_id"].as_str()),
                    effect,
                )?;
            } else if call.args.get("assignment_ref").is_some()
                || call.args.get("expected_revision").is_some()
            {
                return invalid("upgrade_required_dispatch_v2");
            }
        }
        personnel::annotate(call.db, effect)?;
    }
    Ok(preview)
}

// Derive whether this change can release work from the reviewed effect.
// Existing automatic dispatch is part of the effect shown in review.
pub(in crate::store::work::personal) fn may_start_work(effect: &Value) -> bool {
    let ek = effect["kind"].as_str().unwrap_or("plan");
    let ea = effect["action"].as_str();
    if ek == "governance" {
        effect["execution_impact"]["may_start_work"] == true
    } else if ek == "order" {
        let scheduling_live = effect["target"]["automatic"] == true
            || effect["impact"]["active_dispatch"].is_object();
        let clear_wakes_dispatched_parent = effect["impact"]["wakes_dispatched_parent"] == true;
        let order_unheld_and_released =
            effect["work_order"]["hold"] != true && effect["work_order"]["approval"] != true;
        match ea {
            Some("automatic") => effect["after_automatic"] == true,
            Some("create") => {
                effect["subtask"]["draft"] != true
                    && effect["subtask"]["hold"] != true
                    && effect["subtask"]["approval"] != true
                    && scheduling_live
            }
            Some("publish") => order_unheld_and_released && scheduling_live,
            Some("release") => effect["keeps_approval_flag"] != true && scheduling_live,
            Some("approve") => effect["keeps_hold_flag"] != true && scheduling_live,
            Some("revise") => {
                let target_runnable =
                    effect["after_fields"]["next_state"] != "DRAFT" && order_unheld_and_released;
                let reopens_deps = effect["impact"]["reopened_dependents_total"]
                    .as_u64()
                    .unwrap_or(0)
                    > 0;
                (target_runnable || reopens_deps) && scheduling_live
            }
            Some("retry" | "rework" | "answer" | "reassign" | "scope_decide") => {
                order_unheld_and_released && scheduling_live
            }
            Some("integration_retry") => scheduling_live,
            Some("accept") => {
                (effect["impact"]["wakes_parent"] == true
                    || effect["impact"]["unblocks_dependents"] == true)
                    && scheduling_live
            }
            Some("cancel") => effect["impact"]["wakes_parent"] == true && scheduling_live,
            Some("clear_queue") => {
                effect["impact"]["wakes_parent"] == true
                    && (effect["target"]["automatic"] == true || clear_wakes_dispatched_parent)
            }
            _ => false,
        }
    } else if matches!(
        ek,
        "project" | "person" | "group_plan" | "message" | "delivery"
    ) || (ek == "assignment"
        && matches!(
            ea,
            Some("staffing_delegate" | "staffing_delegate_stop" | "shortage_decline")
        ))
    {
        effect["execution_impact"]["may_start_work"] == true
    } else if ek == "meeting" {
        !matches!(ea, Some("cancel" | "policy")) && effect["review"]["eligible"] == true
    } else if ek == "goal"
        && (matches!(effect["dispatch"].as_str(), Some("register" | "hold"))
            || effect["order"]["next_state"] == "DRAFT"
            || effect["target"]["stopped"] == true)
    {
        false
    } else {
        (ek == "goal" && effect["dispatch"] == "execute")
            || effect["target"]["automatic"] == true
            || effect["target"]["active_dispatch"].is_object()
            || effect["execution_impact"]["may_start_work"] == true
    }
}

fn plan_envelope(call: &Call<'_>, effect: &Value) -> Value {
    let ek = effect["kind"].as_str().unwrap_or("plan");
    let ea = effect["action"].as_str();
    let proj = if effect["target"]["project"].is_string() {
        effect["target"]["project"].clone()
    } else {
        effect["project"].clone()
    };
    let inst = effect["target"]["instance"].clone();

    let mut immutable_targets = Vec::new();
    if inst.is_string() {
        immutable_targets.push(json!({"project_instance": inst}));
    } else if ek == "project" && ea == Some("create") && effect["project"].is_string() {
        immutable_targets.push(json!({"new_project": effect["project"]}));
    }
    if effect["person"]["identity"].is_string() || effect["person"]["id"].is_string() {
        immutable_targets.push(json!({
            "person_id": effect["person"]["id"],
            "identity": effect["person"]["identity"],
            "reference": effect["person"]["reference"],
        }));
    }
    if effect["delegation"]["delegation_id"].is_string() {
        immutable_targets.push(json!({"delegation_id": effect["delegation"]["delegation_id"]}));
    }
    if effect["group"]["group_id"].is_string() {
        immutable_targets.push(json!({"group_id": effect["group"]["group_id"]}));
    }
    if effect["from_group"]["group_id"].is_string() {
        immutable_targets.push(json!({"from_group_id": effect["from_group"]["group_id"]}));
    }
    for cg in entries(&effect["collaborators"]) {
        if cg["group_id"].is_string() {
            immutable_targets.push(json!({"collaborator_group_id": cg["group_id"]}));
        }
    }
    for ap in entries(&effect["affected_people"]) {
        immutable_targets.push(json!({
            "person_id": ap["id"],
            "identity": ap["identity"],
            "appointment": ap["appointment"],
        }));
    }
    if effect["shortage"]["need_id"].is_string() {
        immutable_targets.push(json!({"need_id": effect["shortage"]["need_id"]}));
    }
    for p in entries(&effect["people"]) {
        immutable_targets.push(json!({
            "person_id": p["id"],
            "identity": p["identity"],
            "reference": p["reference"],
            "create": p["create"],
        }));
    }
    for s in entries(&effect["seats"]) {
        immutable_targets.push(json!({
            "person_id": s["person"]["id"],
            "identity": s["person"]["identity"],
        }));
    }
    for k in ["goal", "order", "meeting", "work_order", "parent_order"] {
        if effect[k]["id"].is_string() {
            immutable_targets.push(json!({k: effect[k]["id"]}));
        }
    }
    if effect["kind"] == "meeting" && effect["input"]["goal"].is_string() {
        immutable_targets.push(json!({"meeting_goal": effect["input"]["goal"]}));
    }
    for r in entries(&effect["recipients"]) {
        if r["id"].is_string() || r["identity"].is_string() {
            immutable_targets.push(json!({
                "recipient_id": r["id"],
                "recipient_identity": r["identity"],
                "recipient_role": r["role"],
            }));
        }
    }
    if effect["order_reference"]["order_id"].is_string() {
        immutable_targets.push(json!({
            "referenced_order": effect["order_reference"]["order_id"],
            "referenced_order_version": effect["order_reference"]["version"],
        }));
    }
    if effect["impact"]["active_dispatch"].is_object() {
        immutable_targets.push(json!({"active_dispatch":effect["impact"]["active_dispatch"]}));
    }
    if effect["order_question"]["question_id"].is_string() {
        immutable_targets
            .push(json!({"order_question_id": effect["order_question"]["question_id"]}));
    }
    if effect["project_question"]["question_id"].is_string() {
        immutable_targets
            .push(json!({"project_question_id": effect["project_question"]["question_id"]}));
    }
    if effect["scope_request"]["scope_id"].is_string() {
        immutable_targets.push(json!({"scope_id": effect["scope_request"]["scope_id"]}));
    }
    if effect["integration"]["integration_id"].is_string() {
        immutable_targets.push(json!({"integration_id": effect["integration"]["integration_id"]}));
    }
    for c in entries(&effect["candidates"]) {
        if c["id"].is_string() {
            immutable_targets.push(json!({"work_order": c["id"]}));
        }
    }
    if effect["review"]["review_id"].is_string() {
        immutable_targets.push(json!({"coordination_review": effect["review"]["review_id"]}));
    }
    if effect["git"]["operation_id"].is_string() {
        immutable_targets.push(json!({"git_operation_id": effect["git"]["operation_id"]}));
    }
    if effect["git"]["digest"].is_string() {
        immutable_targets.push(json!({"git_digest": effect["git"]["digest"]}));
    }
    if effect["restore"]["to_snapshot_id"].is_string() {
        immutable_targets.push(json!({
            "restore_snapshot_id": effect["restore"]["to_snapshot_id"],
            "target_revision": effect["restore"]["target_revision"],
        }));
    }

    let mut pre_versions = serde_json::Map::new();
    if !effect["target"]["version"].is_null() {
        pre_versions.insert("board_version".into(), effect["target"]["version"].clone());
    }
    if !effect["before"]["epoch"].is_null() {
        pre_versions.insert("director_epoch".into(), effect["before"]["epoch"].clone());
    }
    if !effect["goal"]["version"].is_null() {
        pre_versions.insert("goal_version".into(), effect["goal"]["version"].clone());
    }
    if !effect["work_order"]["version"].is_null() {
        pre_versions.insert(
            "work_order_version".into(),
            effect["work_order"]["version"].clone(),
        );
    }
    if !entries(&effect["candidates"]).is_empty() {
        let mut cvers = serde_json::Map::new();
        for c in entries(&effect["candidates"]) {
            if let (Some(cid), Some(cver)) = (c["id"].as_str(), c["version"].as_u64()) {
                cvers.insert(cid.to_owned(), json!(cver));
            }
        }
        pre_versions.insert("candidate_versions".into(), Value::Object(cvers));
    }
    if !effect["order"]["serial"].is_null() {
        pre_versions.insert("delivery_serial".into(), effect["order"]["serial"].clone());
    }
    if !effect["order"]["source"]["revision"].is_null() {
        pre_versions.insert(
            "delivery_source_revision".into(),
            effect["order"]["source"]["revision"].clone(),
        );
    }
    if !effect["meeting"]["revision"].is_null() {
        pre_versions.insert(
            "meeting_revision".into(),
            effect["meeting"]["revision"].clone(),
        );
    }
    if !effect["meeting"]["question_revision"].is_null() {
        pre_versions.insert(
            "meeting_question_revision".into(),
            effect["meeting"]["question_revision"].clone(),
        );
    }
    if !effect["parent_order"]["version"].is_null() {
        pre_versions.insert(
            "parent_order_version".into(),
            effect["parent_order"]["version"].clone(),
        );
    }
    if !effect["project_question"]["prompt_digest"].is_null() {
        pre_versions.insert(
            "project_question_digest".into(),
            effect["project_question"]["prompt_digest"].clone(),
        );
    }
    if !effect["integration"]["revision"].is_null() {
        pre_versions.insert(
            "integration_revision".into(),
            effect["integration"]["revision"].clone(),
        );
    }
    if !effect["catalog_version"].is_null() {
        pre_versions.insert("catalog_version".into(), effect["catalog_version"].clone());
    }
    if !effect["service_version"].is_null() {
        pre_versions.insert("service_version".into(), effect["service_version"].clone());
    }
    if ek == "briefing" {
        for key in ["matter_id", "order_id", "briefing_id", "kind"] {
            if effect["input"][key].is_string() {
                immutable_targets.push(json!({(key):effect["input"][key]}));
            }
        }
        pre_versions.insert("tracking".into(), effect["before_version_digest"].clone());
    }
    if !effect["before_version"].is_null() {
        pre_versions.insert(
            "chat_profile_version".into(),
            effect["before_version"].clone(),
        );
    }
    if !effect["before_status"].is_null() {
        pre_versions.insert("project_status".into(), effect["before_status"].clone());
    }
    if !effect["git"]["digest"].is_null() {
        pre_versions.insert("git_digest".into(), effect["git"]["digest"].clone());
    }
    if !effect["git"]["state"].is_null() {
        pre_versions.insert("git_state".into(), effect["git"]["state"].clone());
    }
    if !effect["restore"]["current_revision"].is_null() {
        pre_versions.insert(
            "snapshot_revision".into(),
            effect["restore"]["current_revision"].clone(),
        );
    }
    if !effect["person_revision"].is_null() {
        pre_versions.insert("person_revision".into(), effect["person_revision"].clone());
    } else if !effect["person"]["revision"].is_null() {
        pre_versions.insert(
            "person_revision".into(),
            effect["person"]["revision"].clone(),
        );
    }
    if !effect["delegation"]["epoch"].is_null() {
        pre_versions.insert(
            "director_epoch".into(),
            effect["delegation"]["epoch"].clone(),
        );
    }
    if !effect["staffing_review_id"].is_null() {
        pre_versions.insert(
            "staffing_review_id".into(),
            effect["staffing_review_id"].clone(),
        );
    }
    if !effect["group_version"].is_null() {
        pre_versions.insert("group_version".into(), effect["group_version"].clone());
    }
    if !effect["group_review_id"].is_null() {
        pre_versions.insert("group_review_id".into(), effect["group_review_id"].clone());
    }

    if ek == "governance" {
        immutable_targets.push(json!({"counterpart":effect["counterpart"]["instance"],"object_id":effect["input"]["id"],"relation":effect["relation"]["id"]}));
        pre_versions.insert("governance".into(), effect["before"].clone());
        pre_versions.insert(
            "counterpart_version".into(),
            effect["counterpart"]["version"].clone(),
        );
    }
    let audience = match (ek, ea) {
        (_, Some("consult_manager")) => "manager",
        (_, Some("confirm_secretary")) => "local_control_plane",
        ("delivery", Some("publish" | "inspect" | "retry" | "reconcile")) => "external_destination",
        ("briefing", _) if effect["audience"] == "project_shared" => "project_shared",
        ("governance", _) if effect["counterpart"].is_object() => "cross_project",
        ("governance", _) => "project_shared",
        ("message", _) if effect["audience"] == "direct" => "direct_private",
        ("message", _) => "project_shared",
        ("inquiry" | "meeting" | "goal" | "order" | "coordination", _) => "project_shared",
        _ => "local_control_plane",
    };
    let mut changed_fields = serde_json::Map::new();
    changed_fields.insert("kind".into(), json!(ek));
    if let Some(a) = ea {
        changed_fields.insert("action".into(), json!(a));
    }
    for k in [
        "mode",
        "create",
        "transfer",
        "policy",
        "choice",
        "after_name",
        "resident",
        "new_runtime",
        "delegation",
        "shortage",
        "planned_transfers",
        "raw_plan",
        "group",
        "from_group",
        "collaborators",
        "audience",
        "recipients",
        "text_digest",
        "order_reference",
        "immediate",
        "input",
    ] {
        if !effect[k].is_null() {
            changed_fields.insert(k.into(), effect[k].clone());
        }
    }
    if !entries(&effect["create_profiles"]).is_empty() {
        changed_fields.insert(
            "create_profiles_count".into(),
            json!(entries(&effect["create_profiles"]).len()),
        );
    }
    if effect["scope"].is_object() {
        changed_fields.insert("scope".into(), effect["scope"].clone());
    }

    let dependencies = json!({
        "handover": effect["handover"],
        "coordination": effect["coordination"]["review_id"],
        "automatic": effect["target"]["automatic"],
        "active_dispatch": effect["target"]["active_dispatch"],
    });
    let impact_set = json!({
        "people_count": entries(&effect["people"]).len(),
        "seats_count": entries(&effect["seats"]).len(),
        "candidates_count": entries(&effect["candidates"]).len(),
        "skipped_total": effect["skipped"]["total"],
        "revoked_director_entries": effect["revoked"],
        "roots_affected": effect["roots"],
        "excluded": effect["exclude"],
        "dependents_count": effect["impact"]["dependent_orders_total"]
            .as_u64()
            .unwrap_or_else(|| entries(&effect["impact"]["dependent_orders"]).len() as u64),
        "wakes_parent": effect["impact"]["wakes_parent"],
        "woken_parents_count": effect["impact"]["woken_parents_total"],
    });

    let mut envelope = json!({
        "identity": call.turn["to"]["identity"],
        "session": call.turn["session"],
        "source_turn": items::parent(call.turn).unwrap_or_else(|_|call.key()),
        "project": proj,
        "instance": inst,
        "immutable_targets": immutable_targets,
        "pre_versions": Value::Object(pre_versions),
        "changed_fields": Value::Object(changed_fields),
        "audience": audience,
        "dependencies": dependencies,
        "impact_set": impact_set,
    });
    if call.turn["review_required"] == true {
        envelope["review"] = json!("before_dispatch");
        envelope["review_sources"] = call.turn["review_sources"].clone();
    }
    envelope
}

pub(super) fn review_id_with_envelope(
    call: &Call<'_>,
    effect: &Value,
    envelope: Option<&Value>,
) -> String {
    match envelope {
        Some(env) => sha256_hex(
            &json!([
                items::parent(call.turn).unwrap_or_else(|_| call.key()),
                call.tool,
                call.args,
                call.turn["session"],
                call.turn["to"]["identity"],
                effect,
                env
            ])
            .to_string(),
        ),
        None => sha256_hex(
            &json!([
                call.key(),
                call.tool,
                call.args,
                call.turn["session"],
                effect
            ])
            .to_string(),
        ),
    }
}

fn present(call: &Call<'_>, effect: Value, prior: &Value) -> Result<Value> {
    let mut effective_prior = prior.clone();
    let project_instance = effect["target"]["instance"].as_str();
    let mut supersede_old_draft: Option<(String, String)> = None;
    if effective_prior.is_null() && call.secretary() && call.turn["dispatch_protocol"] != 2 {
        if let Some(lv) = call.args["choice_list_version"].as_str() {
            let identity = field(&call.turn["to"], "identity")?;
            if let Some((old_id, old_kind)) = matters::pending_draft_request_id(
                call.db,
                identity,
                call.tool,
                project_instance,
                lv,
            )? {
                if let Ok(old_req) = get(call.db, &old_id) {
                    if old_req["turn"] != call.key() {
                        if let Some(old_turn) = old_req["turn"].as_str() {
                            supersede_old_draft = Some((old_id, old_turn.to_owned()));
                        }
                        if old_kind == "plan" {
                            effective_prior = old_req;
                        }
                    }
                }
            }
        }
    }
    let envelope = plan_envelope(call, &effect);
    let digest = review_id_with_envelope(call, &effect, Some(&envelope));
    let mut details = json!({
        "effect": effect,
        "envelope": envelope,
        "review_id": digest,
        "input": call.args,
        "original": call.turn["text"],
    });
    if call.tool == "chat_project" && effect["assignment_ref"].is_string() {
        details["assignment_ref"] = effect["assignment_ref"].clone();
        details["assignment_revision"] = effect["assignment_revision"].clone();
    }
    if effect["format"] == seats::FORMAT {
        for k in ["format", "draft_ref", "draft_revision"] {
            details[k] = effect[k].clone();
        }
    }
    if effective_prior.is_object() {
        details["replaces"] = effective_prior["id"].clone();
        details["previous_effect"] = effective_prior["effect"].clone();
        details["completed"] = json!(summary(call.db, field(&effective_prior, "id")?)?);
        if details["effect"]["kind"] == "order" && effective_prior["effect"]["kind"] == "order" {
            let diff = order::compute_drift_diff(&effective_prior["effect"], &details["effect"]);
            if diff["has_drift"] == true {
                details["drift_diff"] = diff;
            }
        }
    }
    let project = match (
        effect["target"]["project"].as_str(),
        effect["target"]["instance"].as_str(),
    ) {
        (Some(p), Some(u)) => Some((p.to_owned(), u.to_owned())),
        _ => effective_plan_topic(call),
    };
    let replaces = effective_prior["id"].as_str().map(str::to_owned);
    let mut resource = json!({"kind":effect["kind"],"review_id":digest});
    if let Some((ref p, ref u)) = project {
        resource["topic_project"] = json!(p);
        resource["topic_instance"] = json!(u);
    }
    let waiting = call.ask("plan", &resource, details)?;
    if let Some((old_id, old_turn)) = supersede_old_draft {
        call.db.execute(
            "UPDATE chat_requests SET state='superseded' WHERE id=? AND state IN ('pending','deferred','item_pending','item_deferred')",
            [&old_id],
        )?;
        call.db.execute(
            "UPDATE personal_turns SET status='interrupted', updated_ms=?1,
                body=json_set(json_remove(body,'$.waiting'),'$.reason','superseded')
             WHERE request_id=?2 AND status='waiting' AND body->>'waiting'=?3",
            params![now_ms(), old_turn, old_id],
        )?;
    }
    if let Some(req_id) = waiting["request"].as_str() {
        matters::record_proposal_outcome(
            call.db,
            call.turn,
            call.tool,
            call.args,
            matters::ProposalOutcome::Planned {
                request_id: req_id.to_owned(),
                review_id: digest,
                effect,
                project,
                replaces,
            },
        )?;
    }
    Ok(waiting)
}

fn effective_plan_topic(call: &Call<'_>) -> Option<(String, String)> {
    if let Some(pair) = matters::resolve_project_from_args(call.db, call.args) {
        return Some(pair);
    }
    if call
        .args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return None;
    }
    use crate::store::work::personal::catalog::PlanTool;
    match PlanTool::parse(call.tool)? {
        PlanTool::Staffing if call.args["standalone"] == true => return None,
        PlanTool::Import | PlanTool::Coordination => return None,
        PlanTool::Project if call.args["action"].as_str() == Some("create") => return None,
        PlanTool::Assignment
            if matches!(call.args["action"].as_str(), Some("appoint" | "dismiss")) =>
        {
            return None;
        }
        PlanTool::ModelConfig if !matches!(call.args["action"].as_str(), Some("runtime_clean")) => {
            return None;
        }
        PlanTool::Message
            if call.args["audience"].as_str().unwrap_or("direct") == "direct"
                && call.args["recipient_role"].as_str() != Some("leader")
                && call.args.get("order").is_none_or(Value::is_null) =>
        {
            return None;
        }
        _ => {}
    }
    let refs = call.targets().ok()?;
    if refs.len() != 1 || lookup::needs_project_clarification(&refs) {
        return None;
    }
    let p = refs[0]["project"].as_str()?.to_owned();
    let u = refs[0]["instance"].as_str()?.to_owned();
    Some((p, u))
}

/// Only a recorded single choice can supply a scope. A text answer or a
/// different question cannot authorize the next proposal.
fn scope_answer_index(request: &Value, tool: &str, action: &str, args: &Value) -> Option<usize> {
    let decision = &request["decision"];
    if request["kind"] != "question"
        || request["tool"] != tool
        || request["state"] != "answered"
        || request["input"]["action"] != action
        || args["action"] != action
        || request["input"]["project"] != args["project"]
        || decision["decision"] != "answer"
        || !decision["text"].is_null()
    {
        return None;
    }
    let [index] = entries(&decision["choices"]) else {
        return None;
    };
    usize::try_from(index.as_u64()?).ok()?.checked_sub(1)
}

fn answered_scope(call: &Call<'_>, id: &str, uid: &str) -> bool {
    let Ok(request) = get(call.db, id) else {
        return false;
    };
    request["turn"] == call.key()
        && request["session"] == call.session()
        && request["resource"]["topic_instance"] == uid
        && request["resource"]["topic_project"] == call.args["project"]
        && match call.tool {
            "chat_order" => order::matches_clear_scope(&request, call.args),
            "chat_delivery" => handover::matches_archive_source(&request, call.args),
            _ => false,
        }
}

pub(super) fn propose(call: &Call<'_>, env: &Value, capacity: i64) -> Result<Value> {
    if call.turn["dispatch_protocol"] == 2 {
        if !call.secretary() || !call.turn["review_operation"].is_string() {
            return conflict("missing_authenticated_instruction");
        }
        // Only this operation's latest edited plan may supply replacement
        // context, including after an intervening clarification or read.
        let prior = call.db.query_row(&format!("{REQUEST} WHERE turn=? AND body->>'operation_id'=? AND kind='plan' AND state='superseded' AND decision->>'decision'='edit' ORDER BY seq DESC LIMIT 1"),
            params![items::parent(call.turn)?,field(call.turn,"review_operation")?],read).optional()?.unwrap_or(Value::Null);
        let proposal = preview(call, env, &prior, capacity)?;
        return present_proposal(call, proposal, &prior);
    }
    if let Some(id) = call.turn["decision_id"].as_str() {
        let q = get(call.db, id)?;
        if q["kind"] == "question"
            && q["tool"] == call.tool
            && q["input"]["action"] == call.args["action"]
            && (q["clear_scopes"].is_array()
                || (q["input"]["method"] == "archive" && q["office_options"][0]["field"] == "goal"))
            && !q["resource"]["topic_instance"]
                .as_str()
                .is_some_and(|uid| answered_scope(call, id, uid))
        {
            return conflict("stale_review");
        }
    }
    let prior = match call.turn["decision_id"].as_str() {
        Some(id) if call.turn["continuation"]["change"].is_string() => get(call.db, id)?,
        _ => {
            // If an earlier plan in this same turn was superseded via edit and then
            // ran a clarifying choice question before proposing the replacement,
            // preserve the replaced draft link so the UI marks the old draft invalid.
            // A completed replacement closes that edit before the next step.
            call.db
                .query_row(
                    &format!("{REQUEST} WHERE turn=?1 AND kind='plan' AND state IN ('superseded','done') ORDER BY seq DESC LIMIT 1"),
                    [call.key()],
                    read,
                )
                .optional()?
                .filter(|request| request["state"] == "superseded")
                .unwrap_or(Value::Null)
        }
    };
    let proposal = preview(call, env, &prior, capacity)?;
    present_proposal(call, proposal, &prior)
}

fn present_proposal(call: &Call<'_>, proposal: Preview, prior: &Value) -> Result<Value> {
    match proposal {
        Preview::Plan(effect) => present(call, effect, prior),
        Preview::Inspect(request) => Ok(json!({"local_inspection":request})),
        Preview::Discover(plan) => Ok(json!({"model_discovery":plan})),
        Preview::Clarify(mut question) => {
            if call.tool == "chat_import" || question["local_choices"] == true {
                question["allow_text"] = json!(false);
            }
            question["input"] = call.args.clone();
            let topic = if call.tool == "chat_staffing" && question["office_options"][0]["field"] == "project" {
                None
            } else {
                effective_plan_topic(call)
            };
            let mut resource = json!({"kind":"plan_details"});
            if let Some((ref p, ref u)) = topic {
                resource["topic_project"] = json!(p);
                resource["topic_instance"] = json!(u);
            } else if let Some(raw_p) = call.args["project"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                resource["unresolved_topic_project"] = json!(raw_p);
            }
            let waiting = call.ask("question", &resource, question.clone())?;
            if let Some(req_id) = waiting["request"].as_str() {
                matters::record_proposal_outcome(
                    call.db,
                    call.turn,
                    call.tool,
                    call.args,
                    matters::ProposalOutcome::Clarifying {
                        request_id: req_id.to_owned(),
                        question,
                        project: topic,
                    },
                )?;
            }
            Ok(waiting)
        }
        // The model supplied incompatible inputs. Keep the correction on the
        // turn, without opening a failed project hire for a standalone person.
        Preview::Unavailable(reason @ ("goal_write_paths_required" | "specify_goal_work_kind" | "read_only_goal_has_writes")) => call.record(
            &json!({"kind":"plan_guard"}),
            json!({"state":"unavailable","reason":reason,"next_steps":[
                crate::store::action::WorkKind::GUIDANCE,
                "Check work_kind against the authorized outcome. Preserve explicit path constraints. Omit write paths for read_only. The leader can plan the details.",
                "Use dispatch=execute for an explicit assignment, hold for a deferred assignment, register for a draft. A project pause still applies."
            ]}),
        ),
        Preview::Unavailable(reason @ "meeting_policy_all_or_none") => call.record(
            &json!({"kind":"plan_guard"}),
            json!({"state":"unavailable","reason":reason,"next_steps":[
                "This project only supports one switch covering all new and reopened meetings, both manual and automatic. No change was submitted. Explain the limitation. Never widen the requested scope or retry without a new explicit user request."
            ]}),
        ),
        Preview::Unavailable(reason @ "staffing_review_too_large") => call.record(
            &json!({"kind":"plan_guard"}),
            json!({"state":"unavailable","reason":reason,"next_steps":[
                "No appointment was made. The proposed identities cannot fit one review message. Explain this and ask the user to specify a smaller roster. Never silently drop people or submit part of the list."
            ]}),
        ),
        Preview::Unavailable(reason) => {
            let topic = effective_plan_topic(call);
            let mut resource = json!({"kind":"plan"});
            if let Some((ref p, ref u)) = topic {
                resource["topic_project"] = json!(p);
                resource["topic_instance"] = json!(u);
            } else if let Some(raw_p) = call.args["project"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                resource["unresolved_topic_project"] = json!(raw_p);
            }
            let matter = matters::record_proposal_outcome(
                call.db,
                call.turn,
                call.tool,
                call.args,
                matters::ProposalOutcome::Failed {
                    reason,
                    project: topic,
                },
            )?;
            let mut body = json!({"state":"unavailable","reason":reason});
            if reason == "supply_local_output" {
                body["next_steps"] = json!([
                    "An explicit destination must be attached locally with Add local source (添加本机来源). A path in chat or a text answer cannot select it. Do not repeat it, request a path in chat or fall back to another destination. A separate review is still required."
                ]);
            }
            if let Some(m) = matter {
                body["matter_id"] = m["matter_id"].clone();
                body["matter_revision"] = m["revision"].clone();
            }
            call.record(&resource, body)
        }
    }
}

fn request_project_scope(db: &Connection, identity: &str, r: &Value) -> Option<(String, String)> {
    if let (Some(p), Some(u)) = (
        r["effect"]["target"]["project"].as_str(),
        r["effect"]["target"]["instance"].as_str(),
    ) {
        return Some((p.to_owned(), u.to_owned()));
    }
    if let (Some(p), Some(u)) = (
        r["resource"]["project"].as_str(),
        r["resource"]["instance"].as_str(),
    ) {
        return Some((p.to_owned(), u.to_owned()));
    }
    if let (Some(p), Some(u)) = (
        r["resource"]["topic_project"].as_str(),
        r["resource"]["topic_instance"].as_str(),
    ) {
        return Some((p.to_owned(), u.to_owned()));
    }
    if let Some(req_id) = r["id"].as_str() {
        if let Ok(Some(m)) = matters::read_matter_by_request(db, identity, req_id) {
            if let (Some(p), Some(u)) = (m["project"].as_str(), m["instance"].as_str()) {
                return Some((p.to_owned(), u.to_owned()));
            }
        }
    }
    None
}

fn request_available_actions(db: &Connection, identity: &str, r: &Value) -> Vec<&'static str> {
    let stale_proj = request_project_scope(db, identity, r)
        .is_some_and(|(p, u)| lookup::project_ref(db, &p, &u).is_err());
    let expired = r["expires_ms"].as_i64().unwrap_or_default() <= now_ms();
    match r["state"].as_str() {
        Some("pending" | "deferred" | "executing") if !expired => {
            if stale_proj {
                vec!["status", "withdraw"]
            } else {
                vec!["status", "continue", "withdraw"]
            }
        }
        _ => vec!["status"],
    }
}

fn format_request_status(db: &Connection, identity: &str, r: &Value) -> Result<Value> {
    let actions = request_available_actions(db, identity, r);
    let proj_scope = request_project_scope(db, identity, r);
    let stale_proj = proj_scope
        .as_ref()
        .is_some_and(|(p, u)| lookup::project_ref(db, p, u).is_err());
    let category = super::request_category(r);
    let unified = super::unified_request_state(r, stale_proj);
    let mut out = json!({
        "state": "verified",
        "kind": r["kind"],
        "category": category,
        "request": r["id"],
        "revision": r["revision"],
        "status": r["state"],
        "unified_state": unified,
        "available_actions": actions,
    });
    if let Some((p, _)) = proj_scope {
        out["project"] = json!(p);
        if stale_proj {
            out["stale_project_instance"] = json!(true);
        }
    }
    if r["kind"] == "plan" {
        out["completed"] = json!(summary(db, field(r, "id")?)?.len());
        if r["receipt"]["receipt_ref"].is_object() {
            out["receipt_ref"] = r["receipt"]["receipt_ref"].clone();
        }
        if r["receipt"]["receipt_summary"].is_object() {
            out["receipt_summary"] = r["receipt"]["receipt_summary"].clone();
        }
        if r["receipt"]["confirmed"].is_boolean() {
            out["confirmed"] = r["receipt"]["confirmed"].clone();
        }
        if r["receipt"]["reconcile_required"] == true {
            out["reconcile_required"] = json!(true);
            out["confirmed"] = json!(false);
        }
        if r["state"] == "done" && r["receipt"]["result"].is_object() {
            out["result"] = r["receipt"]["result"].clone();
        }
        if r["receipt"]["drift_diff"].is_object() {
            out["drift_diff"] = r["receipt"]["drift_diff"].clone();
        }
        if r["receipt"]["reason"].is_string() {
            out["reason"] = r["receipt"]["reason"].clone();
        }
        if r["receipt"]["replacement"].is_string() {
            out["replacement"] = r["receipt"]["replacement"].clone();
        }
        if r["receipt"].is_object() {
            let drift = live_receipt_drift(db, r)?;
            out["current_state_changed"] = json!(drift["changed"] == true);
            out["live_status"] = drift;
        }
    } else if r["kind"] == "question" {
        out["question"] = r["question"].clone();
    }
    Ok(out)
}

fn check_scope_against_live_project(
    item_scope: Option<&(String, String)>,
    want_project: Option<&(String, String)>,
) -> std::result::Result<(), &'static str> {
    let Some((want_p, want_u)) = want_project else {
        return Ok(());
    };
    let Some((got_p, got_u)) = item_scope else {
        return Err("conflicting_follow_scope");
    };
    if got_p != want_p {
        return Err("conflicting_follow_scope");
    }
    if got_u != want_u {
        return Err("stale_project_instance");
    }
    Ok(())
}

pub(super) fn follow(call: &Call<'_>) -> Result<Value> {
    if call.args.get("wait_for_change").is_some() {
        return invalid("upgrade_client_order_results_automatic");
    }
    models::check_fields(
        call.args,
        &[
            "request",
            "action",
            "matter_id",
            "project",
            "status",
            "revision",
            "query",
            "cursor",
        ],
    )?;
    if !call.secretary() {
        return invalid("secretary_required");
    }
    expire(call.db)?;
    let identity = field(&call.turn["to"], "identity")?;
    let action = field(call.args, "action")?;
    if !matches!(
        action,
        "status" | "matters" | "continue" | "withdraw" | "dismiss"
    ) {
        return invalid("invalid_follow_action");
    }
    let req_id = call
        .args
        .get("request")
        .filter(|v| !v.is_null())
        .map(|_| field(call.args, "request"))
        .transpose()?;
    let matter_id = call
        .args
        .get("matter_id")
        .filter(|v| !v.is_null())
        .map(|_| field(call.args, "matter_id"))
        .transpose()?;
    let project = call
        .args
        .get("project")
        .filter(|v| !v.is_null())
        .map(|_| field(call.args, "project"))
        .transpose()?;
    let status_filter = call
        .args
        .get("status")
        .filter(|v| !v.is_null())
        .map(|_| field(call.args, "status"))
        .transpose()?;
    if let Some(st) = status_filter {
        if !matches!(
            st,
            "open" | "waiting_decision" | "done" | "declined" | "cancelled" | "all"
        ) {
            return invalid("invalid_matter_status");
        }
    }
    let expected_revision = call
        .args
        .get("revision")
        .filter(|v| !v.is_null())
        .map(|v| integer(Some(v), 1, i64::MAX, "invalid_matter_revision"))
        .transpose()?;
    let query_filter = call
        .args
        .get("query")
        .filter(|v| !v.is_null())
        .map(|_| field(call.args, "query"))
        .transpose()?;
    if let Some(q) = query_filter {
        if q.trim().is_empty() || q.len() > 128 || q.chars().any(people::unsafe_char) {
            return invalid("invalid_matter_query");
        }
    }
    let cursor = &call.args["cursor"];
    if (query_filter.is_some() || !cursor.is_null()) && action != "matters" {
        return invalid("invalid_follow_filter");
    }

    if action == "matters" {
        let out = matters::list_for_follow(
            call.db,
            identity,
            matter_id,
            project,
            status_filter,
            query_filter,
            cursor,
        )?;
        return call.record(&json!({"kind":"open_matters"}), out);
    }

    // Resolve explicit project filter consistently across dismiss, status, continue, and withdraw.
    let want_project: Option<(String, String)> = match project {
        None => None,
        Some(raw_p) => match matters::match_live_project(call.db, raw_p)? {
            Some(found) => Some(found),
            None => {
                let had_historical: bool = database::has_table(call.db, "chat_open_matters")?
                    && call.db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM chat_open_matters WHERE identity=?1 AND project=?2)",
                        params![identity, raw_p.trim()],
                        |r| r.get(0),
                    )?;
                let reason = if had_historical {
                    "stale_project_instance"
                } else {
                    "project_not_found"
                };
                return call.record(
                    &json!({"kind":"open_matters"}),
                    json!({"state":"unavailable","reason":reason,"project":raw_p}),
                );
            }
        },
    };

    // Intersect explicit `matter_id` and `request` if both are supplied.
    let explicit_matter = match matter_id {
        Some(mid) => Some(
            matters::read_matter_by_id(call.db, identity, mid)?
                .ok_or_else(|| Error::NotFound("unknown_open_matter".into()))?,
        ),
        None => None,
    };
    let explicit_request = match req_id {
        Some(rid) => call
            .db
            .query_row(
                &format!(
                    "{REQUEST} WHERE identity=?1 AND kind IN ('plan','question') AND id=?2 ORDER BY seq DESC LIMIT 1"
                ),
                params![identity, rid],
                read,
            )
            .optional()?,
        None => None,
    };
    if req_id.is_some() && explicit_request.is_none() {
        return call.record(
            &json!({"kind":"plan"}),
            json!({"state":"unavailable","reason":"no_plan"}),
        );
    }
    if let (Some(m), Some(rid)) = (&explicit_matter, req_id) {
        if m["request_id"].as_str() != Some(rid) {
            return call.record(
                &json!({"kind":"open_matters"}),
                json!({"state":"unavailable","reason":"conflicting_follow_target"}),
            );
        }
    }
    if let Some(m) = &explicit_matter {
        let m_scope = match (m["project"].as_str(), m["instance"].as_str()) {
            (Some(p), Some(u)) => Some((p.to_owned(), u.to_owned())),
            _ => None,
        };
        if let Err(reason) =
            check_scope_against_live_project(m_scope.as_ref(), want_project.as_ref())
        {
            if action == "dismiss" {
                return conflict(reason);
            }
            return call.record(
                &json!({"kind":"open_matters"}),
                json!({"state":"unavailable","reason":reason}),
            );
        }
        if let Some(exp_rev) = expected_revision {
            if m["revision"].as_i64() != Some(exp_rev) {
                return conflict("stale_matter_revision");
            }
        }
    }
    if let Some(r) = &explicit_request {
        let r_scope = request_project_scope(call.db, identity, r);
        if let Err(reason) =
            check_scope_against_live_project(r_scope.as_ref(), want_project.as_ref())
        {
            return call.record(
                &json!({"kind":"plan"}),
                json!({"state":"unavailable","reason":reason}),
            );
        }
        if explicit_matter.is_none() {
            if let Some(exp_rev) = expected_revision {
                if r["revision"].as_i64() != Some(exp_rev) {
                    return conflict("stale_request_revision");
                }
            }
        }
    }

    if action == "dismiss" {
        if let Some(mid) = matter_id {
            let out = matters::dismiss(
                call.db,
                identity,
                mid,
                want_project.as_ref(),
                expected_revision,
            )?;
            return call.record(&json!({"kind":"open_matters"}), out);
        }
        let candidates =
            matters::active_open_matters_in_scope(call.db, identity, want_project.as_ref())?;
        if candidates.is_empty() {
            return invalid("missing_matter_id");
        }
        let options: Vec<Value> = candidates
            .iter()
            .take(8)
            .map(|m| matters::format_for_model(call.db, m))
            .collect();
        return call.record(
            &json!({"kind":"open_matters"}),
            json!({
                "state": "ambiguous_target",
                "reason": "select_matter_to_dismiss",
                "options": options,
            }),
        );
    }

    // Explicit `matter_id` or `request` handled uniformly for `status`, `continue`, and `withdraw`.
    if let Some(m) = explicit_matter {
        if action == "status" {
            let out = matters::list_for_follow(
                call.db,
                identity,
                m["matter_id"].as_str(),
                m["project"].as_str(),
                Some("all"),
                None,
                &Value::Null,
            )?;
            return call.record(&json!({"kind":"open_matters"}), out);
        }
        // `continue` or `withdraw` on an explicit `matter_id`
        if let (Some(p), Some(u)) = (m["project"].as_str(), m["instance"].as_str()) {
            if lookup::project_ref(call.db, p, u).is_err() && action == "continue" {
                return call.record(
                    &json!({"kind":"open_matters"}),
                    json!({
                        "state": "unavailable",
                        "reason": "stale_project_instance",
                        "matter_id": m["matter_id"],
                        "available_actions": ["status", "dismiss"],
                    }),
                );
            }
        }
        if let Some(linked_rid) = m["request_id"].as_str() {
            if let Some(r) = call
                .db
                .query_row(
                    &format!("{REQUEST} WHERE identity=?1 AND id=?2"),
                    params![identity, linked_rid],
                    read,
                )
                .optional()?
            {
                if matches!(
                    r["state"].as_str(),
                    Some("pending" | "deferred" | "executing")
                ) {
                    if r["state"] == "deferred" {
                        call.db.execute(
                            "UPDATE chat_requests SET state=CASE state WHEN 'item_deferred' THEN 'item_pending' ELSE 'pending' END WHERE id=? AND state IN ('deferred','item_deferred')",
                            [linked_rid],
                        )?;
                    }
                    return call.record(
                        &json!({"kind":"plan_status"}),
                        json!({
                            "state": "pending_decision",
                            "kind": r["kind"],
                            "request": linked_rid,
                            "matter_id": m["matter_id"],
                            "action": action,
                            "available_actions": request_available_actions(call.db, identity, &r),
                        }),
                    );
                }
            }
        }
        return match m["state"].as_str() {
            Some("open" | "waiting_decision") if action == "continue" => call.record(
                &json!({"kind":"open_matters"}),
                json!({
                    "state": "verified",
                    "kind": "open_matter",
                    "action": "continue",
                    "matter": matters::format_for_model(call.db, &m),
                }),
            ),
            Some("open" | "waiting_decision") => call.record(
                &json!({"kind":"open_matters"}),
                json!({
                    "state": "unavailable",
                    "reason": "no_active_request_use_dismiss",
                    "matter_id": m["matter_id"],
                    "available_actions": matters::available_actions_for_matter(call.db, &m),
                }),
            ),
            Some("done") => call.record(
                &json!({"kind":"open_matters"}),
                json!({
                    "state": "unavailable",
                    "reason": "already_completed",
                    "matter_id": m["matter_id"],
                    "available_actions": ["status"],
                }),
            ),
            _ => call.record(
                &json!({"kind":"open_matters"}),
                json!({
                    "state": "unavailable",
                    "reason": "inactive_open_matter",
                    "matter_id": m["matter_id"],
                    "available_actions": ["status"],
                }),
            ),
        };
    }

    if let Some(r) = explicit_request {
        if action == "status" {
            let out = format_request_status(call.db, identity, &r)?;
            return call.record(&json!({"kind":"plan_status"}), out);
        }
        let r_scope = request_project_scope(call.db, identity, &r);
        if action == "continue"
            && r_scope
                .as_ref()
                .is_some_and(|(p, u)| lookup::project_ref(call.db, p, u).is_err())
        {
            return call.record(
                &json!({"kind":"plan"}),
                json!({
                    "state": "unavailable",
                    "reason": "stale_project_instance",
                    "request": r["id"],
                    "available_actions": ["status", "withdraw"],
                }),
            );
        }
        return match r["state"].as_str() {
            Some("pending" | "deferred" | "executing") => {
                let rid = field(&r, "id")?;
                if r["state"] == "deferred" {
                    call.db
                        .execute("UPDATE chat_requests SET state=CASE state WHEN 'item_deferred' THEN 'item_pending' ELSE 'pending' END WHERE id=? AND state IN ('deferred','item_deferred')", [rid])?;
                }
                call.record(
                    &json!({"kind":"plan_status"}),
                    json!({
                        "state": "pending_decision",
                        "kind": r["kind"],
                        "request": rid,
                        "action": action,
                        "available_actions": request_available_actions(call.db, identity, &r),
                    }),
                )
            }
            Some("done") => call.record(
                &json!({"kind":"plan"}),
                json!({
                    "state": "unavailable",
                    "reason": "already_completed",
                    "request": r["id"],
                    "available_actions": ["status"],
                }),
            ),
            Some("expired") => call.record(
                &json!({"kind":"plan"}),
                json!({
                    "state": "unavailable",
                    "reason": "request_expired",
                    "request": r["id"],
                    "available_actions": ["status"],
                }),
            ),
            _ => invalid("inactive_chat_request"),
        };
    }

    // Omitted both `matter_id` and `request`: collect all active requests (`plan` and `question`)
    // plus open matters strictly within `want_project` (or `identity` when `project` omitted).
    // Never fall back to an unrelated project's latest plan!
    let mut active_reqs = Vec::new();
    let mut req_stmt = call.db.prepare(&format!(
        "{REQUEST} WHERE identity=?1 AND kind IN ('plan','question') AND state IN ('pending','deferred','item_pending','item_deferred','executing') ORDER BY seq DESC"
    ))?;
    let req_rows = req_stmt
        .query_map([identity], read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut covered_req_ids = BTreeSet::new();
    for r in req_rows {
        let r_scope = request_project_scope(call.db, identity, &r);
        if check_scope_against_live_project(r_scope.as_ref(), want_project.as_ref()).is_ok() {
            if let Some(rid) = r["id"].as_str() {
                covered_req_ids.insert(rid.to_owned());
            }
            active_reqs.push(r);
        }
    }
    let open_matters: Vec<Value> =
        matters::active_open_matters_in_scope(call.db, identity, want_project.as_ref())?
            .into_iter()
            .filter(|m| {
                m["request_id"]
                    .as_str()
                    .is_none_or(|rid| !covered_req_ids.contains(rid))
            })
            .collect();

    if action == "status" && active_reqs.is_empty() && !open_matters.is_empty() {
        let mut plan_stmt = call.db.prepare(&format!(
            "{REQUEST} WHERE identity=?1 AND kind='plan' ORDER BY seq DESC"
        ))?;
        let mut plan_rows = plan_stmt.query([identity])?;
        let mut latest_scoped_plan = None;
        while let Some(row) = plan_rows.next()? {
            let r = read(row)?;
            if want_project.is_none()
                && r["session"] != call.turn["session"]
                && r["state"] != "done"
            {
                continue;
            }
            let r_scope = request_project_scope(call.db, identity, &r);
            if check_scope_against_live_project(r_scope.as_ref(), want_project.as_ref()).is_ok() {
                latest_scoped_plan = Some(r);
                break;
            }
        }
        if let Some(latest_r) = latest_scoped_plan.filter(|r| r["state"] == "done") {
            let done_ms = latest_r["receipt"]["updated_ms"]
                .as_i64()
                .or_else(|| latest_r["created_ms"].as_i64())
                .unwrap_or(0);
            let newest_open_ms = open_matters
                .first()
                .and_then(|m| m["updated_ms"].as_i64())
                .unwrap_or(-1);
            if done_ms > newest_open_ms {
                if let Some(exp_rev) = expected_revision {
                    if latest_r["revision"].as_i64() != Some(exp_rev) {
                        return conflict("stale_request_revision");
                    }
                }
                let mut out = format_request_status(call.db, identity, &latest_r)?;
                out["older_open_matters"] = json!(open_matters.len());
                return call.record(&json!({"kind":"plan_status"}), out);
            }
        }
    }

    #[derive(Clone)]
    enum Candidate {
        Req(Value),
        Matter(Value),
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    for m in &open_matters {
        candidates.push(Candidate::Matter(m.clone()));
    }
    for r in &active_reqs {
        candidates.push(Candidate::Req(r.clone()));
    }

    let mut status_ambiguous_options: Option<Vec<Value>> = None;
    if candidates.len() > 1 {
        let options: Vec<Value> = candidates
            .iter()
            .take(8)
            .map(|c| match c {
                Candidate::Matter(m) => matters::format_for_model(call.db, m),
                Candidate::Req(r) => format_request_status(call.db, identity, r)
                    .unwrap_or_else(|_| json!({"request": r["id"], "status": r["state"]})),
            })
            .collect();
        if action == "status" {
            status_ambiguous_options = Some(options);
        } else {
            return call.record(
                &json!({"kind":"open_matters"}),
                json!({
                    "state": "ambiguous_target",
                    "reason": "multiple_open_matters",
                    "options": options,
                }),
            );
        }
    }

    if let Some(single) = candidates.into_iter().next() {
        return match single {
            Candidate::Matter(m) => {
                if let Some(exp_rev) = expected_revision {
                    if m["revision"].as_i64() != Some(exp_rev) {
                        return conflict("stale_matter_revision");
                    }
                }
                if action == "status" {
                    let mut out = json!({
                        "state": "verified",
                        "kind": "open_matter",
                        "matter": matters::format_for_model(call.db, &m),
                    });
                    if let Some(opts) = status_ambiguous_options {
                        out["ambiguous"] = json!(true);
                        out["options"] = json!(opts);
                    }
                    if want_project.is_none() {
                        if let Some(done_r) = call
                            .db
                            .query_row(
                                &format!(
                                    "{REQUEST} WHERE identity=?1 AND kind='plan' AND state='done' ORDER BY seq DESC LIMIT 1"
                                ),
                                [identity],
                                read,
                            )
                            .optional()?
                        {
                            out["latest_plan"] = json!({
                                "request": done_r["id"],
                                "revision": done_r["revision"],
                                "status": done_r["state"],
                            });
                        }
                    }
                    call.record(&json!({"kind":"open_matters"}), out)
                } else if action == "continue" {
                    if let (Some(p), Some(u)) = (m["project"].as_str(), m["instance"].as_str()) {
                        if lookup::project_ref(call.db, p, u).is_err() {
                            return call.record(
                                &json!({"kind":"open_matters"}),
                                json!({
                                    "state": "unavailable",
                                    "reason": "stale_project_instance",
                                    "matter_id": m["matter_id"],
                                    "available_actions": ["status", "dismiss"],
                                }),
                            );
                        }
                    }
                    call.record(
                        &json!({"kind":"open_matters"}),
                        json!({
                            "state": "verified",
                            "kind": "open_matter",
                            "action": "continue",
                            "matter": matters::format_for_model(call.db, &m),
                        }),
                    )
                } else {
                    call.record(
                        &json!({"kind":"open_matters"}),
                        json!({
                            "state": "unavailable",
                            "reason": "no_active_request_use_dismiss",
                            "matter_id": m["matter_id"],
                            "available_actions": matters::available_actions_for_matter(call.db, &m),
                        }),
                    )
                }
            }
            Candidate::Req(r) => {
                if let Some(exp_rev) = expected_revision {
                    if r["revision"].as_i64() != Some(exp_rev) {
                        return conflict("stale_request_revision");
                    }
                }
                if action == "status" {
                    let mut out = format_request_status(call.db, identity, &r)?;
                    if let Some(opts) = status_ambiguous_options {
                        out["ambiguous"] = json!(true);
                        out["options"] = json!(opts);
                    }
                    call.record(&json!({"kind":"plan_status"}), out)
                } else {
                    let r_scope = request_project_scope(call.db, identity, &r);
                    if action == "continue"
                        && r_scope
                            .as_ref()
                            .is_some_and(|(p, u)| lookup::project_ref(call.db, p, u).is_err())
                    {
                        return call.record(
                            &json!({"kind":"plan"}),
                            json!({
                                "state": "unavailable",
                                "reason": "stale_project_instance",
                                "request": r["id"],
                                "available_actions": ["status", "withdraw"],
                            }),
                        );
                    }
                    let rid = field(&r, "id")?;
                    if r["state"] == "deferred" {
                        call.db.execute(
                            "UPDATE chat_requests SET state=CASE state WHEN 'item_deferred' THEN 'item_pending' ELSE 'pending' END WHERE id=? AND state IN ('deferred','item_deferred')",
                            [rid],
                        )?;
                    }
                    call.record(
                        &json!({"kind":"plan_status"}),
                        json!({
                            "state": "pending_decision",
                            "kind": r["kind"],
                            "request": rid,
                            "action": action,
                            "available_actions": request_available_actions(call.db, identity, &r),
                        }),
                    )
                }
            }
        };
    }

    // Zero active/open items in scope: only `action == "status"` may inspect the latest
    // completed/inactive plan strictly within `want_project` (never another project's plan).
    if action == "status" {
        let mut stmt = call.db.prepare(&format!(
            "{REQUEST} WHERE identity=?1 AND kind='plan' ORDER BY coalesce(CAST(receipt->>'updated_ms' AS INTEGER), created_ms) DESC, seq DESC"
        ))?;
        let mut rows = stmt.query([identity])?;
        while let Some(row) = rows.next()? {
            let r = read(row)?;
            if want_project.is_none()
                && r["session"] != call.turn["session"]
                && r["state"] != "done"
            {
                continue;
            }
            let r_scope = request_project_scope(call.db, identity, &r);
            if check_scope_against_live_project(r_scope.as_ref(), want_project.as_ref()).is_ok() {
                if let Some(exp_rev) = expected_revision {
                    if r["revision"].as_i64() != Some(exp_rev) {
                        return conflict("stale_request_revision");
                    }
                }
                let out = format_request_status(call.db, identity, &r)?;
                return call.record(&json!({"kind":"plan_status"}), out);
            }
        }
    }

    call.record(
        &json!({"kind":"plan"}),
        json!({"state":"unavailable","reason":"no_plan"}),
    )
}

pub(in crate::store::work::personal) fn cancel_pending(
    tx: &Transaction<'_>,
    req: &Value,
) -> Result<Option<Value>> {
    models::check_fields(req, &["action", "id", "revision", "decision"])?;
    let id = field(req, "id")?;
    let r = get(tx, id)?;
    if r["state"] != "executing" || r["revision"] != req["revision"] {
        return Ok(None);
    }
    if let Some(out) = handover::resume(tx, &r, req, true)? {
        return Ok(Some(out.value));
    }
    if let Some(mut done) = goal::promoted(tx, &r)? {
        complete(tx, &r, &mut done, false)?;
        return Ok(Some(done.value));
    }
    if let Some(mut done) = order::promoted(tx, &r)? {
        complete(tx, &r, &mut done, false)?;
        return Ok(Some(done.value));
    }
    if !r["import_approval"].is_object() {
        return Ok(None);
    }
    let draft = &r["import_approval"]["draft_id"];
    let current = Store::secretary_tx(
        tx,
        &json!({"action":"intake","input":{"step":"get","draft_id":draft}}),
    )?;
    let d = &current.value["reply"];
    if d["status"] == "imported" {
        let mut result = intake::finish(tx, &r, &json!({"imported":draft}))?;
        complete(tx, &r, &mut result, false)?;
        return Ok(Some(result.value));
    }
    if d["status"] == "importing" {
        Store::secretary_tx(
            tx,
            &json!({"action":"intake","input":{"step":"cancel","draft_id":draft,
            "request_id":format!("chat-{id}-cancel"),"revision":d["revision"]}}),
        )?;
        if d["created_directory"] == true {
            register(
                tx,
                id,
                "directory",
                &json!({"kind":"directory","project":d["project"]}),
            )?;
            publish(tx, &r, json!({"state":"executing"}))?;
        }
    }
    Ok(None)
}

pub(super) fn check_plan_turn(db: &Connection, turn: &Value, r: &Value) -> Result<()> {
    if r["reviewed_operation"] == true {
        items::check(db, r, turn)?;
        if turn["model"]["origin"]!="secretary" || turn["reason"]=="cancelled"
        || !db.query_row("SELECT EXISTS(SELECT 1 FROM dispatch_call_items m
           JOIN dispatch_sources s ON s.id=m.source_id JOIN chat_calls c ON c.id=m.call_id
           JOIN chat_calls current ON current.id=? AND current.turn=? AND current.session=s.session
           WHERE m.operation_id=? AND m.protocol=2 AND s.sealed=1 AND s.request=? AND s.audience=? AND s.session=?
           AND s.issuer='0' AND s.device='local' AND c.tool=? AND current.tool=c.tool
           AND (m.question_id IS NULL OR m.question_id=?))",
           params![field(r,"call_id")?,field(r,"call_turn")?,field(r,"operation_id")?,field(r,"turn")?,field(&turn["to"],"identity")?,field(turn,"session")?,field(r,"tool")?,field(r,"root_question_id")?],
           |row|row.get::<_,bool>(0))? {return conflict("stale_review");}
    } else if turn["session"] != r["session"]
        || turn["waiting"] != r["id"]
        || turn["status"] != "waiting"
    {
        return conflict("stale_review");
    }
    Ok(())
}

pub(super) fn authorize(db: &Connection, r: &Value, req: &Value) -> Result<Value> {
    let id = field(r, "id")?;
    let turn = receipt(db, field(r, "turn")?)?;
    check_plan_turn(db, &turn, r)?;
    if turn["model"]["origin"] != "secretary" {
        return conflict("stale_review");
    }
    provenance::check_review(db, &turn, r, req)?;
    if let Some(out) = inquiry::invalidate(db, r)? {
        return Ok(out);
    }
    current(db, &turn)?;
    let result = json!({"state":"executing","id":id,"turn":r["turn"],"revision":r["revision"],"review_id":r["review_id"]});
    if db.execute(
        "UPDATE chat_requests SET state='executing',decision=?,receipt=? WHERE id=? AND decision IS NULL
            AND state IN ('pending','deferred','item_pending','item_deferred')",
        params![req.to_string(), result.to_string(), id],
    )? != 1 {
        return conflict("inactive_chat_request");
    }
    crate::store::work::assignment::staffing::register(db, r)?;
    if r["reviewed_operation"] == true {
        return Ok(result);
    }
    progress::waiting(
        db,
        r,
        if r["effect"]["action"] == "consult_manager" {
            "manager"
        } else {
            "operation"
        },
    )?;
    Ok(result)
}

fn build_receipt_summary(
    r: &Value,
    completed: &[Value],
    result_val: &Value,
    post_board_version: Option<u64>,
    unified_state: &str,
    confirmed: bool,
    reconcile_required: bool,
) -> (Value, Value) {
    let id = r["id"].as_str().unwrap_or_default();
    let e = &r["effect"];
    let mut target = serde_json::Map::new();
    if let Some(k) = e["kind"].as_str() {
        target.insert("kind".into(), json!(k));
    }
    if let Some(a) = e["action"].as_str() {
        target.insert("action".into(), json!(a));
    }
    if let Some(p) = e["target"]["project"]
        .as_str()
        .or_else(|| e["project"].as_str())
        .or_else(|| result_val["project"].as_str())
    {
        target.insert("project".into(), json!(p));
    }
    if e["kind"] == "briefing" {
        for key in ["matter_id", "subscription", "briefing_id"] {
            if !result_val[key].is_null() {
                target.insert(key.into(), result_val[key].clone());
            }
        }
    }
    if let Some(g) = result_val["goal"]
        .as_str()
        .or_else(|| {
            if e["kind"] == "goal" {
                e["order"]["id"].as_str()
            } else {
                None
            }
        })
        .or_else(|| e["goal"]["id"].as_str())
        .or_else(|| result_val["id"].as_str())
    {
        target.insert("goal".into(), json!(g));
    }
    if e["kind"] != "goal" {
        if let Some(d) = e["order"]["id"]
            .as_str()
            .or_else(|| result_val["delivery"].as_str())
        {
            target.insert("delivery".into(), json!(d));
        }
    }
    if let Some(m) = e["meeting"]["id"]
        .as_str()
        .or_else(|| result_val["meeting"].as_str())
    {
        target.insert("meeting".into(), json!(m));
    }
    if let Some(pid) = e["person"]["id"]
        .as_str()
        .or_else(|| result_val["agent"].as_str())
    {
        target.insert("person".into(), json!(pid));
    }
    if let Some(wo) = e["work_order"]["id"]
        .as_str()
        .or_else(|| result_val["order_id"].as_str())
    {
        target.insert("order_id".into(), json!(wo));
    }

    let mut before = serde_json::Map::new();
    if e["kind"] == "governance" {
        target.insert("object_id".into(), result_val["object_id"].clone());
        before.insert("object".into(), e["before"].clone());
    }
    if !e["target"]["version"].is_null() {
        before.insert("version".into(), e["target"]["version"].clone());
    }
    if !e["target"]["status"].is_null() {
        before.insert("project_status".into(), e["target"]["status"].clone());
    }
    if !e["goal"]["state"].is_null() {
        before.insert("goal_state".into(), e["goal"]["state"].clone());
    }
    if !e["goal"]["version"].is_null() {
        before.insert("goal_version".into(), e["goal"]["version"].clone());
    }
    if !e["work_order"]["state"].is_null() {
        before.insert("order_state".into(), e["work_order"]["state"].clone());
    }
    if !e["work_order"]["version"].is_null() {
        before.insert("order_version".into(), e["work_order"]["version"].clone());
    }
    if e["scope"].is_object() {
        for k in ["planned_count", "eligible_total", "skipped_total"] {
            if !e["scope"][k].is_null() {
                before.insert(k.into(), e["scope"][k].clone());
            }
        }
    }
    if !e["order"]["state"].is_null() {
        before.insert("delivery_state".into(), e["order"]["state"].clone());
    }
    if !e["order"]["serial"].is_null() {
        before.insert("delivery_serial".into(), e["order"]["serial"].clone());
    }
    if !e["before"]["epoch"].is_null() {
        before.insert("director_epoch".into(), e["before"]["epoch"].clone());
    }
    if !e["before_name"].is_null() {
        before.insert("display_name".into(), e["before_name"].clone());
    }
    if !e["person_revision"].is_null() {
        before.insert("person_revision".into(), e["person_revision"].clone());
    } else if !e["person"]["revision"].is_null() {
        before.insert("person_revision".into(), e["person"]["revision"].clone());
    }
    if !e["before_status"].is_null() && e["kind"] == "person" {
        before.insert("lifecycle_status".into(), e["before_status"].clone());
    }

    let is_goal = e["kind"] == "goal";
    let after_ver = post_board_version
        .map(|v| json!(v))
        .or_else(|| {
            result_val
                .get("board_version")
                .filter(|v| !v.is_null())
                .cloned()
        })
        .or_else(|| {
            completed
                .iter()
                .rev()
                .find_map(|c| c.get("board_version").filter(|v| !v.is_null()).cloned())
        })
        .or_else(|| {
            (!is_goal)
                .then(|| result_val.get("version").filter(|v| !v.is_null()).cloned())
                .flatten()
        })
        .or_else(|| {
            (!is_goal)
                .then(|| {
                    completed.iter().rev().find_map(|c| {
                        (c["kind"] != "group")
                            .then(|| c.get("version").filter(|v| !v.is_null()).cloned())
                            .flatten()
                    })
                })
                .flatten()
        })
        .or_else(|| result_val.get("epoch").filter(|v| !v.is_null()).cloned());
    let mut after = serde_json::Map::new();
    if let Some(ref v) = after_ver {
        after.insert("version".into(), v.clone());
    }
    if is_goal && !result_val["version"].is_null() {
        after.insert("order_version".into(), result_val["version"].clone());
    } else if !result_val["order_version"].is_null() {
        after.insert("order_version".into(), result_val["order_version"].clone());
    }
    if let Some(st) = result_val["status"]
        .as_str()
        .or_else(|| result_val["state"].as_str())
    {
        after.insert("status".into(), json!(st));
    }
    for k in [
        "created",
        "joined",
        "created_profiles",
        "count",
        "cancelled_count",
        "skipped_count",
        "failed_count",
        "unexecuted_count",
        "next_batch_required",
        "operation_id",
        "git_state",
        "revision",
        "target_revision",
        "snapshot_id",
        "name",
        "before_name",
        "switch_result",
        "delegation_id",
        "delegation_state",
        "serial",
        "round",
        "need_id",
        "transferred_subtasks",
    ] {
        if !result_val[k].is_null() {
            after.insert(k.into(), result_val[k].clone());
        }
    }
    if e["kind"] == "assignment" && e["action"] == "appoint" && result_val["scope"].is_string() {
        after.insert("scope".into(), result_val["scope"].clone());
    }
    after.insert("completed_steps".into(), json!(completed.len()));
    after.insert("confirmed".into(), json!(confirmed));
    if reconcile_required {
        after.insert("reconcile_required".into(), json!(true));
    }

    let version = after_ver
        .or_else(|| before.get("version").cloned())
        .unwrap_or_else(|| r["revision"].clone());
    let receipt_ref = json!({
        "request_id": id,
        "revision": r["revision"],
        "review_id": r["review_id"],
        "turn": r["turn"],
        "call_id": r["call_id"],
        "unified_state": unified_state,
    });
    let summary_obj = json!({
        "target": Value::Object(target),
        "before": Value::Object(before),
        "after": Value::Object(after),
        "version": version,
        "receipt_ref": receipt_ref,
    });
    (receipt_ref, summary_obj)
}

pub(in crate::store::work::personal) fn live_receipt_drift_by_id(
    db: &Connection,
    request_id: &str,
) -> Result<Value> {
    let Ok(r) = get(db, request_id) else {
        return Ok(Value::Null);
    };
    if r["kind"] != "plan" || !r["receipt"].is_object() {
        return Ok(Value::Null);
    }
    live_receipt_drift(db, &r)
}

pub(in crate::store::work::personal) fn live_receipt_drift(
    db: &Connection,
    r: &Value,
) -> Result<Value> {
    let receipt = &r["receipt"];
    let completed = entries(&receipt["completed"]);
    let e = &r["effect"];
    let proj_opt = e["target"]["project"]
        .as_str()
        .or_else(|| completed.iter().find_map(|c| c["project"].as_str()));
    let uid_opt = e["target"]["instance"]
        .as_str()
        .or_else(|| completed.iter().find_map(|c| c["instance"].as_str()));

    let mut changed = false;
    let mut reasons: Vec<&'static str> = Vec::new();
    let mut details = serde_json::Map::new();

    if e["kind"] == "governance" && r["state"] == "done" {
        governance::drift(db, e, &receipt["result"], &mut reasons, &mut details)?;
        changed = !reasons.is_empty();
    }
    if let (Some(proj), Some(uid)) = (proj_opt, uid_opt) {
        details.insert("project".into(), json!(proj));
        if e["kind"] == "project" && e["action"] == "delete" && r["state"] == "done" {
            let current_uid: Option<String> = db
                .query_row(
                    "SELECT uid FROM project_instances WHERE project=?1",
                    [proj],
                    |row| row.get(0),
                )
                .optional()?;
            match current_uid {
                None => {
                    details.insert("project_deleted".into(), json!(true));
                }
                Some(new_uid) if new_uid != uid => {
                    details.insert("project_deleted".into(), json!(false));
                    details.insert("recreated_instance".into(), json!(new_uid));
                    changed = true;
                    reasons.push("project_recreated_with_new_instance");
                }
                Some(_) => {
                    changed = true;
                    reasons.push("project_still_present");
                }
            }
        } else if lookup::project_ref(db, proj, uid).is_err() {
            changed = true;
            reasons.push("project_recreated_or_deleted");
        } else if let Some(p) = Store::query_project(db, proj)? {
            let board = Board::load(db, &p)?;
            details.insert("current_project_status".into(), json!(p.status));
            details.insert("current_board_version".into(), json!(board.version));
            if e["kind"] == "project" {
                if matches!(
                    e["action"].as_str(),
                    Some("create" | "pause" | "resume" | "abort")
                ) {
                    if let Some(rec_st) = receipt["result"]["status"].as_str() {
                        if p.status != rec_st {
                            changed = true;
                            reasons.push("project_status_changed");
                        }
                    }
                } else if e["action"] == "version_restore" {
                    if let Some(rec_rev) = receipt["result"]["revision"].as_i64() {
                        if let Ok(head) = promotion::head(db, uid) {
                            let live_rev = head["revision"].as_i64().unwrap_or(0);
                            details.insert("current_snapshot_revision".into(), json!(live_rev));
                            if live_rev != rec_rev {
                                changed = true;
                                reasons.push("snapshot_revision_advanced");
                            }
                        }
                    }
                } else if matches!(
                    e["action"].as_str(),
                    Some("git_apply" | "git_revoke" | "git_reconcile")
                ) && database::has_table(db, "git_operations")?
                {
                    if let Some(oid) = receipt["result"]["operation_id"].as_str() {
                        if let Some(live_git_st) = db
                            .query_row(
                                "SELECT state FROM git_operations WHERE uid=?1 AND id=?2",
                                params![uid, oid],
                                |row| row.get::<_, String>(0),
                            )
                            .optional()?
                        {
                            details.insert("current_git_state".into(), json!(live_git_st));
                            if receipt["result"]["git_state"]
                                .as_str()
                                .is_some_and(|rec_st| rec_st != live_git_st)
                            {
                                changed = true;
                                reasons.push("git_operation_state_changed");
                            }
                        }
                    }
                }
            }
            if e["kind"] == "assignment" {
                if e["action"] == "leader" {
                    let rec_leader = receipt["result"]["agent"]
                        .as_str()
                        .or_else(|| e["person"]["id"].as_str());
                    let live_leader = if e["resident_mode"] == true {
                        p.leader_id.as_deref()
                    } else {
                        board.leader.as_deref()
                    };
                    details.insert("current_leader".into(), json!(live_leader));
                    if rec_leader.is_some() && live_leader != rec_leader {
                        changed = true;
                        reasons.push("project_leader_changed");
                    }
                } else if matches!(
                    e["action"].as_str(),
                    Some("staffing_delegate" | "staffing_delegate_stop")
                ) && database::has_table(db, "staffing_delegations")?
                {
                    if let Some(did) = receipt["result"]["delegation_id"]
                        .as_str()
                        .or_else(|| e["delegation"]["delegation_id"].as_str())
                    {
                        if let Some((live_st, exp_ms)) = db
                            .query_row(
                                "SELECT state, expires_ms FROM staffing_delegations WHERE uid=?1 AND id=?2",
                                params![uid, did],
                                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                            )
                            .optional()?
                        {
                            let expired = live_st == "active" && exp_ms <= now_ms();
                            let effective_st = if expired { "expired" } else { live_st.as_str() };
                            details.insert("current_delegation_state".into(), json!(effective_st));
                            if let Some(rec_st) = receipt["result"]["delegation_state"].as_str() {
                                if rec_st != effective_st {
                                    changed = true;
                                    reasons.push("staffing_delegation_state_changed");
                                }
                            }
                        }
                    }
                }
            }
            if e["kind"] == "person" {
                if let Some(aid) = receipt["result"]["agent"]
                    .as_str()
                    .or_else(|| e["person"]["id"].as_str())
                {
                    if e["action"] == "leave" {
                        let rejoined = board.seats.contains_key(aid);
                        details.insert("currently_seated".into(), json!(rejoined));
                        if rejoined {
                            changed = true;
                            reasons.push("person_rejoined_project");
                        }
                    } else if let Some(live_agent) = Store::query_agent(db, aid)? {
                        details.insert(
                            "current_agent_project".into(),
                            json!(live_agent.project_name),
                        );
                        details.insert(
                            "current_lifecycle_status".into(),
                            json!(live_agent.lifecycle_status),
                        );
                        if e["action"] == "resident_fire" {
                            if live_agent.project_name.is_some() {
                                changed = true;
                                reasons.push("resident_rehired");
                            }
                        } else if matches!(
                            e["action"].as_str(),
                            Some(
                                "resident_hire"
                                    | "resident_switch"
                                    | "resident_stop"
                                    | "resident_restart"
                            )
                        ) {
                            if live_agent.project_name.as_deref() != Some(proj) {
                                changed = true;
                                reasons.push("resident_project_changed");
                            } else if let Some(rec_st) = receipt["result"]["status"].as_str() {
                                if live_agent.lifecycle_status != rec_st {
                                    changed = true;
                                    reasons.push("resident_lifecycle_status_changed");
                                }
                            }
                            let res_obj = receipt["result"].as_object();
                            let harness_drifted = receipt["result"]["harness"].is_string()
                                && json!(live_agent.harness) != receipt["result"]["harness"];
                            let model_drifted = res_obj.is_some_and(|m| m.contains_key("model"))
                                && json!(live_agent.model) != receipt["result"]["model"];
                            let sub_model_drifted = res_obj
                                .is_some_and(|m| m.contains_key("sub_model"))
                                && json!(live_agent.sub_model) != receipt["result"]["sub_model"];
                            if matches!(
                                e["action"].as_str(),
                                Some("resident_hire" | "resident_switch")
                            ) && (harness_drifted || model_drifted || sub_model_drifted)
                            {
                                changed = true;
                                reasons.push("resident_runtime_changed");
                            }
                        }
                    } else {
                        changed = true;
                        reasons.push("agent_deleted");
                    }
                }
            }
            let is_goal = e["kind"] == "goal";
            let recorded_board_ver = receipt["post_board_version"]
                .as_u64()
                .or_else(|| receipt["result"]["board_version"].as_u64())
                .or_else(|| {
                    completed
                        .iter()
                        .rev()
                        .find_map(|c| c["board_version"].as_u64())
                })
                .or_else(|| {
                    (!is_goal && e["kind"] != "group_plan")
                        .then(|| receipt["result"]["version"].as_u64())
                        .flatten()
                })
                .or_else(|| {
                    (!is_goal && e["kind"] != "group_plan")
                        .then(|| {
                            completed.iter().rev().find_map(|c| {
                                (!matches!(c["kind"].as_str(), Some("group" | "group_plan")))
                                    .then(|| c["version"].as_u64())
                                    .flatten()
                            })
                        })
                        .flatten()
                });
            if e["kind"] == "group_plan" {
                if let Ok(live_groups) = groups::query(
                    db,
                    &json!({
                        "action": "groups.list",
                        "project": proj,
                        "instance": uid,
                    }),
                ) {
                    details.insert(
                        "current_group_version".into(),
                        live_groups["version"].clone(),
                    );
                    if let Some(rec_gv) = receipt["result"]["group_version"].as_i64() {
                        details.insert("recorded_group_version".into(), json!(rec_gv));
                        if live_groups["version"].as_i64() != Some(rec_gv) {
                            changed = true;
                            reasons.push("group_version_advanced");
                        }
                    }
                    if let Some(gid) = receipt["result"]["group_id"]
                        .as_str()
                        .filter(|g| *g != "ungrouped")
                    {
                        if let Some(live_g) = entries(&live_groups["groups"])
                            .iter()
                            .find(|g| g["group_id"].as_str() == Some(gid))
                        {
                            let expect_archived = e["action"] == "archive";
                            if (live_g["archived"] == true) != expect_archived {
                                changed = true;
                                reasons.push("group_archive_state_changed");
                            }
                            if !expect_archived {
                                let live_raw_name = live_g["name"].as_str().unwrap_or_default();
                                if let Some(rec_dig) =
                                    receipt["result"]["group_name_digest"].as_str()
                                {
                                    if sha256_hex(live_raw_name) != rec_dig {
                                        changed = true;
                                        reasons.push("group_name_changed");
                                    }
                                } else if let Some(rec_nm) =
                                    receipt["result"]["group_name"].as_str()
                                {
                                    let live_safe = display_excerpt(live_raw_name, 120);
                                    if live_safe != rec_nm {
                                        changed = true;
                                        reasons.push("group_name_changed");
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(rec_v) = recorded_board_ver {
                details.insert("recorded_board_version".into(), json!(rec_v));
                if board.version != rec_v {
                    changed = true;
                    reasons.push("board_version_advanced");
                }
            }
            let goal_id = if is_goal {
                receipt["result"]["goal"]
                    .as_str()
                    .or_else(|| e["order"]["id"].as_str())
                    .or_else(|| e["goal"]["id"].as_str())
            } else if e["kind"] == "order" {
                e["work_order"]["id"]
                    .as_str()
                    .or_else(|| receipt["result"]["order_id"].as_str())
            } else {
                e["goal"]["id"]
                    .as_str()
                    .or_else(|| receipt["result"]["id"].as_str())
            };
            if let Some(gid) = goal_id {
                if let Ok(idx) = board.index(gid) {
                    let live_o = &board.orders[idx];
                    details.insert("current_order_state".into(), json!(live_o.state));
                    details.insert("current_order_version".into(), json!(live_o.version));
                    if let Some(rec_st) = receipt["result"]["state"].as_str() {
                        if live_o.state != rec_st {
                            changed = true;
                            reasons.push("order_state_changed");
                        }
                    }
                    let rec_order_ver = if is_goal {
                        receipt["result"]["version"].as_u64()
                    } else {
                        receipt["result"]["order_version"].as_u64()
                    };
                    if let Some(rec_ov) = rec_order_ver {
                        if live_o.version != rec_ov {
                            changed = true;
                            reasons.push("order_version_changed");
                        }
                    }
                }
            }
            if e["kind"] == "order" && e["action"] == "clear_queue" {
                let batch_items = entries(&receipt["result"]["cancelled"]);
                if !batch_items.is_empty() {
                    let mut still_cancelled = 0usize;
                    let mut state_drifted = false;
                    let mut ver_drifted = false;
                    for item in batch_items {
                        if let Some(oid) = item["id"].as_str() {
                            if let Ok(idx) = board.index(oid) {
                                let live_o = &board.orders[idx];
                                if live_o.state == "CANCELLED" {
                                    still_cancelled += 1;
                                } else {
                                    state_drifted = true;
                                }
                                if let Some(rec_ov) = item["order_version"].as_u64() {
                                    if live_o.version != rec_ov {
                                        ver_drifted = true;
                                    }
                                }
                            } else {
                                state_drifted = true;
                            }
                        }
                    }
                    details.insert("cancelled_count".into(), json!(batch_items.len()));
                    details.insert("still_cancelled_count".into(), json!(still_cancelled));
                    if state_drifted {
                        changed = true;
                        if !reasons.contains(&"order_state_changed") {
                            reasons.push("order_state_changed");
                        }
                    }
                    if ver_drifted {
                        changed = true;
                        if !reasons.contains(&"order_version_changed") {
                            reasons.push("order_version_changed");
                        }
                    }
                }
            }
            if !is_goal {
                if let Some(did) = e["order"]["id"]
                    .as_str()
                    .or_else(|| receipt["result"]["delivery"].as_str())
                {
                    if let Ok(live_d) =
                        delivery::read(db, uid, &json!({"action":"delivery.get","id":did}))
                    {
                        let live_st = live_d["state"].as_str().unwrap_or_default();
                        details.insert("current_delivery_state".into(), json!(live_st));
                        details.insert(
                            "current_delivery_executor".into(),
                            live_d["executor"].clone(),
                        );
                        details.insert("current_delivery_serial".into(), live_d["serial"].clone());
                        details.insert("current_delivery_step".into(), live_d["step"].clone());
                        if receipt["result"]["serial"].is_number()
                            && receipt["result"]["serial"] != live_d["serial"]
                        {
                            changed = true;
                            reasons.push("delivery_serial_changed");
                        }
                        if let Some(rec_st) = receipt["result"]["status"].as_str() {
                            if live_st != rec_st {
                                changed = true;
                                reasons.push("delivery_state_changed");
                            }
                        }
                    }
                }
            }
            if e["kind"] == "briefing" && r["state"] == "done" {
                let live = briefing::current_state(db, proj, uid, &receipt["result"])?;
                if live != receipt["result"]["after"] {
                    changed = true;
                    reasons.push("briefing_or_tracking_changed");
                }
                details.insert("current_tracking".into(), live);
            }
            if e["kind"] == "meeting" && r["state"] == "done" {
                if e["action"] == "policy" {
                    if let Ok(live_pol) = meetings::chat::current_policy(db, uid) {
                        details.insert("current_meeting_policy".into(), live_pol.clone());
                        if receipt["result"]["policy"].is_object()
                            && live_pol != receipt["result"]["policy"]
                        {
                            changed = true;
                            reasons.push("meeting_policy_changed");
                        }
                    }
                } else if let Some(mid) = receipt["result"]["meeting"].as_str() {
                    if let Ok(Some(live_m)) = meetings::chat::meeting_summary(db, uid, mid) {
                        details.insert("current_meeting_phase".into(), live_m["phase"].clone());
                        details.insert(
                            "current_meeting_revision".into(),
                            live_m["meeting_revision"].clone(),
                        );
                        details.insert(
                            "current_question_revision".into(),
                            live_m["question_revision"].clone(),
                        );
                        details.insert(
                            "current_next_responsible".into(),
                            live_m["next_responsible"].clone(),
                        );
                        if live_m["redirect"].is_string() {
                            details.insert(
                                "current_meeting_redirect".into(),
                                live_m["redirect"].clone(),
                            );
                            changed = true;
                            reasons.push("meeting_redirected");
                        }
                        if let Some(rec_ph) = receipt["result"]["phase"].as_str() {
                            if live_m["phase"].as_str() != Some(rec_ph) {
                                changed = true;
                                reasons.push("meeting_phase_changed");
                            }
                        }
                        if let Some(rec_qrev) = receipt["result"]["question_revision"].as_i64() {
                            if live_m["question_revision"].as_i64() != Some(rec_qrev) {
                                changed = true;
                                reasons.push("meeting_question_amended");
                            }
                        }
                        if let Some(rec_mrev) = receipt["result"]["meeting_revision"].as_i64() {
                            if live_m["meeting_revision"].as_i64() != Some(rec_mrev) {
                                changed = true;
                                reasons.push("meeting_revision_advanced");
                            }
                        }
                    }
                }
            }
            if e["kind"] == "message" && e["order_reference"]["order_id"].is_string() {
                if let Some(oid) = e["order_reference"]["order_id"].as_str() {
                    if let Ok(idx) = board.index(oid) {
                        let live_o = &board.orders[idx];
                        details.insert("referenced_order_state".into(), json!(live_o.state));
                        details.insert("referenced_order_version".into(), json!(live_o.version));
                    }
                }
            }
        }
    } else if e["kind"] == "assignment"
        && matches!(e["action"].as_str(), Some("appoint" | "dismiss"))
    {
        if let Some(rec_epoch) = receipt["result"]["epoch"].as_i64() {
            let live_dir = director::appointment(db)?;
            let live_epoch = live_dir["epoch"].as_i64().unwrap_or(0);
            details.insert("recorded_epoch".into(), json!(rec_epoch));
            details.insert("current_epoch".into(), json!(live_epoch));
            if live_epoch != rec_epoch {
                changed = true;
                reasons.push("manager_appointment_changed");
            } else if e["action"] == "appoint"
                && live_dir["policy"]["expires_ms"]
                    .as_i64()
                    .is_some_and(|exp| exp <= now_ms())
            {
                changed = true;
                reasons.push("manager_appointment_expired");
            }
        }
    } else if e["kind"] == "person" {
        if let Some(aid) = receipt["result"]["agent"]
            .as_str()
            .or_else(|| e["person"]["id"].as_str())
        {
            let live_prof: Option<(String, String, i64)> = db
                .query_row(
                    "SELECT identity, display_name, revision FROM person_profiles WHERE agent = ?1",
                    [aid],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if e["action"] == "resident_kill" && r["state"] == "done" {
                let want_ident = e["person"]["identity"].as_str();
                match live_prof {
                    None => {
                        details.insert("agent_killed".into(), json!(true));
                    }
                    Some((cur_ident, _, _)) if Some(cur_ident.as_str()) != want_ident => {
                        details.insert("agent_killed".into(), json!(true));
                        details.insert("agent_id_reused".into(), json!(true));
                        changed = true;
                        reasons.push("agent_id_reassigned");
                    }
                    Some(_) => {
                        changed = true;
                        reasons.push("agent_still_present");
                    }
                }
            } else if let Some((cur_ident, cur_name, cur_rev)) = live_prof {
                details.insert("current_display_name".into(), json!(cur_name));
                details.insert("current_person_revision".into(), json!(cur_rev));
                if let Some(want_ident) = e["person"]["identity"].as_str() {
                    if cur_ident != want_ident {
                        changed = true;
                        reasons.push("person_identity_replaced");
                    }
                }
                if e["action"] == "rename" {
                    if let Some(rec_rev) = receipt["result"]["revision"].as_i64() {
                        if cur_rev != rec_rev {
                            changed = true;
                            reasons.push("person_renamed_again");
                        }
                    }
                } else if e["action"] == "resident_spawn" {
                    if let Some(live_agent) = Store::query_agent(db, aid)? {
                        details.insert(
                            "current_agent_project".into(),
                            json!(live_agent.project_name),
                        );
                        if live_agent.project_name.is_some() {
                            changed = true;
                            reasons.push("spawned_resident_subsequently_hired");
                        }
                    }
                }
            } else if r["state"] == "done" {
                changed = true;
                reasons.push("agent_deleted");
            }
        }
    }

    if e["kind"] == "message" && r["state"] == "done" {
        let step_rec = completed
            .iter()
            .find(|c| c["kind"] == "message")
            .unwrap_or(&receipt["result"]);
        if step_rec["audience"] == "project" {
            let msg_id = step_rec["message_id"].as_i64();
            let sub_id = step_rec["submission_id"].as_i64();
            let recipients_read = match msg_id {
                Some(mid) => db
                    .query_row(
                        "SELECT count(*) FROM messages WHERE id=?1 AND read_ms IS NOT NULL",
                        [mid],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap_or(0),
                None => 0,
            };
            let (reply_count, latest_reply_ms): (i64, Option<i64>) = match sub_id {
                Some(sid) => db
                    .query_row(
                        "SELECT count(*), max(created_ms) FROM submissions WHERE reply_to=?1 AND sender<>'0'",
                        [sid],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .unwrap_or((0, None)),
                None => (0, None),
            };
            details.insert("audience".into(), json!("project"));
            details.insert("delivery_state".into(), json!("delivered"));
            details.insert("recipients_total".into(), json!(1));
            details.insert("recipients_read".into(), json!(recipients_read));
            details.insert("reply_received".into(), json!(reply_count > 0));
            details.insert("reply_count".into(), json!(reply_count));
            details.insert("latest_reply_ms".into(), json!(latest_reply_ms));
            details.insert("business_resolved".into(), json!(false));
            if recipients_read > 0 {
                changed = true;
                reasons.push("recipient_read_message");
            }
            if reply_count > 0 {
                changed = true;
                reasons.push("recipient_replied");
            }
        } else if database::has_table(db, "direct_envelopes")? {
            let seq = step_rec["seq"].as_i64().unwrap_or(0);
            let msg_id = step_rec["message_id"].as_str().unwrap_or_default();
            let thread_id = step_rec["thread_id"].as_str().unwrap_or_default();
            let (recipients_total, recipients_read): (i64, i64) = db
                .query_row(
                    "SELECT count(*), coalesce(sum(CASE WHEN read_ms IS NOT NULL THEN 1 ELSE 0 END), 0)
                     FROM direct_parties WHERE seq=?1 AND recipient=1",
                    [seq],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap_or((step_rec["recipients_count"].as_i64().unwrap_or(1), 0));
            let (reply_count, latest_reply_ms): (i64, Option<i64>) = db
                .query_row(
                    "SELECT count(*), max(created_ms) FROM direct_envelopes
                     WHERE (thread_id=?1 OR body->>'$.reply_to'=?2) AND seq>?3
                       AND body->>'$.from.address.id'<>'0'",
                    params![thread_id, msg_id, seq],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap_or((0, None));
            if step_rec["immediate"] == true && database::has_table(db, "chat_inquiries")? {
                if let Some((inq_seq, ans_ms, dl_ms)) = db
                    .query_row(
                        "SELECT seq, answered_ms, deadline FROM chat_inquiries WHERE request=?1",
                        [field(r, "id")?],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, Option<i64>>(1)?,
                                row.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .optional()?
                {
                    let turn_attempted: bool = if database::has_table(db, "direct_turns")? {
                        db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM direct_turns WHERE seq=?1 AND version=0)",
                            [inq_seq],
                            |row| row.get(0),
                        )
                        .unwrap_or(false)
                    } else {
                        false
                    };
                    let grant_used = ans_ms.is_some() || turn_attempted;
                    details.insert("reply_grant_used".into(), json!(grant_used));
                    details.insert("reply_attempt_recorded".into(), json!(turn_attempted));
                    details.insert(
                        "reply_grant_expired".into(),
                        json!(!grant_used && dl_ms > 0 && dl_ms <= now_ms()),
                    );
                }
            }
            details.insert("audience".into(), json!("direct"));
            details.insert("delivery_state".into(), json!("delivered"));
            details.insert("recipients_total".into(), json!(recipients_total));
            details.insert("recipients_read".into(), json!(recipients_read));
            details.insert("reply_received".into(), json!(reply_count > 0));
            details.insert("reply_count".into(), json!(reply_count));
            details.insert("latest_reply_ms".into(), json!(latest_reply_ms));
            details.insert("business_resolved".into(), json!(false));
            if recipients_read > 0 {
                changed = true;
                reasons.push("recipient_read_message");
            }
            if reply_count > 0 {
                changed = true;
                reasons.push("recipient_replied");
            }
        }
    } else if e["kind"] == "inquiry"
        && r["state"] == "done"
        && database::has_table(db, "chat_inquiries")?
    {
        if let Some((seq, ans_ms)) = db
            .query_row(
                "SELECT seq, answered_ms FROM chat_inquiries WHERE request=?1",
                [field(r, "id")?],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .optional()?
        {
            let (recipients_total, recipients_read): (i64, i64) = db
                .query_row(
                    "SELECT count(*), coalesce(sum(CASE WHEN read_ms IS NOT NULL THEN 1 ELSE 0 END), 0)
                     FROM direct_parties WHERE seq=?1 AND recipient=1",
                    [seq],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap_or((1, 0));
            details.insert("delivery_state".into(), json!("delivered"));
            details.insert("recipients_total".into(), json!(recipients_total));
            details.insert("recipients_read".into(), json!(recipients_read));
            details.insert("reply_received".into(), json!(ans_ms.is_some()));
            details.insert("latest_reply_ms".into(), json!(ans_ms));
            details.insert("business_resolved".into(), json!(false));
            if recipients_read > 0 {
                changed = true;
                reasons.push("recipient_read_message");
            }
            if ans_ms.is_some() {
                changed = true;
                reasons.push("recipient_replied");
            }
        }
    }

    details.insert("changed".into(), json!(changed));
    if !reasons.is_empty() {
        details.insert("reasons".into(), json!(reasons));
    }
    Ok(Value::Object(details))
}

fn publish(db: &Connection, r: &Value, mut result: Value) -> Result<Value> {
    let id = field(r, "id")?;
    let now = now_ms();
    let steps = summary(db, id)?;
    let reconcile_req = result["reconcile_required"] == true
        || result["result"]["reconcile_required"] == true
        || matches!(
            result["result"]["status"].as_str(),
            Some("UNCERTAIN" | "ISSUED")
        );
    let raw_state = field(&result, "state")?.to_owned();
    let result_unconfirmed = result["result"].get("confirmed") == Some(&json!(false))
        || matches!(
            result["result"]["status"].as_str(),
            Some("FAILED" | "NOT_ISSUED")
        );
    let confirmed = raw_state == "done" && !reconcile_req && !result_unconfirmed;
    let unified = if reconcile_req {
        "reconcile_required"
    } else {
        match raw_state.as_str() {
            "done" => "completed",
            "executing" if !steps.is_empty() => "partially_completed",
            "executing" => "pending",
            "replaced" | "superseded" | "expired" | "revoked" | "obsolete" => "invalidated",
            "cancelled" if !steps.is_empty() => "partially_completed",
            "cancelled" => "withdrawn",
            "denied" => "denied",
            _ => "pending",
        }
    };
    let post_board_version: Option<u64> = {
        let proj_opt = r["effect"]["target"]["project"]
            .as_str()
            .or_else(|| steps.iter().find_map(|c| c["project"].as_str()));
        let uid_opt = r["effect"]["target"]["instance"]
            .as_str()
            .or_else(|| steps.iter().find_map(|c| c["instance"].as_str()));
        if matches!(raw_state.as_str(), "done" | "executing") {
            match (proj_opt, uid_opt) {
                (Some(proj), Some(uid)) if lookup::project_ref(db, proj, uid).is_ok() => {
                    Store::query_project(db, proj)?
                        .map(|p| Board::load(db, &p).map(|b| b.version))
                        .transpose()?
                }
                _ => None,
            }
        } else {
            None
        }
    };
    let (receipt_ref, receipt_summary) = build_receipt_summary(
        r,
        &steps,
        &result["result"],
        post_board_version,
        unified,
        confirmed,
        reconcile_req,
    );
    result["id"] = json!(id);
    result["revision"] = r["revision"].clone();
    result["turn"] = r["turn"].clone();
    result["review_id"] = r["review_id"].clone();
    result["updated_ms"] = json!(now);
    result["completed"] = json!(steps);
    if let Some(bv) = post_board_version {
        result["post_board_version"] = json!(bv);
    }
    result["unified_state"] = json!(unified);
    result["confirmed"] = json!(confirmed);
    if reconcile_req {
        result["reconcile_required"] = json!(true);
    }
    result["receipt_ref"] = receipt_ref;
    result["receipt_summary"] = receipt_summary;
    if r["format"] == seats::FORMAT
        && matches!(raw_state.as_str(), "done" | "obsolete" | "cancelled")
    {
        db.execute(
            "UPDATE staffing_drafts SET phase=? WHERE draft_ref=? AND draft_revision=?",
            params![
                if raw_state == "done" {
                    "applied"
                } else {
                    raw_state.as_str()
                },
                field(r, "draft_ref")?,
                r["draft_revision"].as_i64()
            ],
        )?;
    }
    let value = result.to_string();
    db.execute(
        "UPDATE chat_requests SET state=?,receipt=? WHERE id=?",
        params![raw_state, value, id],
    )?;
    crate::store::work::assignment::staffing::register(db, r)?;
    if r["reviewed_operation"] == true {
        db.execute(
            "UPDATE personal_turns SET updated_ms=?,seen_ms=NULL WHERE request_id=?",
            params![now, field(r, "turn")?],
        )?;
        return Ok(result);
    }
    db.execute("UPDATE personal_turns SET body=json_set(body,'$.business',json(?)),updated_ms=?,seen_ms=NULL WHERE request_id=?",
        params![value,now,field(r,"turn")?])?;
    Ok(result)
}

#[cfg(test)]
pub(in crate::store::work::personal) fn test_publish_receipt(
    db: &Connection,
    r: &Value,
    result: Value,
) -> Result<Value> {
    publish(db, r, result)
}

pub(in crate::store::work::personal) fn pause(db: &Connection, req: &Value) -> Result<Value> {
    let r = get(db, field(req, "id")?)?;
    if r["state"] != "executing" {
        return Ok(r["receipt"].clone());
    }
    // A failed advisory call cannot be retried as a project write. A stale
    // assignment that has not issued anything has no partial work to resume.
    if matches!(
        r["effect"]["action"].as_str(),
        Some("consult_manager" | "confirm_secretary")
    ) || ((r["effect"]["coordination"].is_object() || r["decision"]["decision"] == "dispatch")
        && summary(db, field(&r, "id")?)?.is_empty())
    {
        delegation::interrupt(db, &r, delegation::Interruption::Unknown)?;
        let out = publish(
            db,
            &r,
            json!({"state":"obsolete","reason":req["reason"],
            "result":{"kind":r["effect"]["kind"],"action":r["effect"]["action"],
            "status":"INVALIDATED","confirmed":false}}),
        )?;
        matters::sync_decision(db, &r, "obsolete", &out)?;
        db.execute("UPDATE personal_turns SET status='interrupted',body=json_set(json_remove(body,'$.waiting'),'$.reason',?) WHERE request_id=? AND body->>'waiting'=?",
            params![req["reason"].as_str(),field(&r,"turn")?,field(&r,"id")?])?;
        return Ok(out);
    }
    let mut report = json!({"state":"executing","reason":req["reason"]});
    if seat_decision::formatted(&r)
        && matches!(
            req["reason"].as_str(),
            Some(
                "credential_pending_restart"
                    | "staffing_reconcile_required"
                    | "internal_error"
                    | "agent_id_already_exists"
            )
        )
    {
        report["reconcile_required"] = json!(true);
    }
    let out = publish(db, &r, report)?;
    matters::sync_decision(db, &r, "executing", &out)?;
    Ok(out)
}

fn complete(db: &Connection, r: &Value, outcome: &mut ControlOutcome, resume: bool) -> Result<()> {
    let turn = field(r, "turn")?;
    delegation::finish_root(db, r, &mut outcome.value)?;
    let resume = resume && !orders::handed_off(db, r, &outcome.value)?;
    let report = json!({"state":"done","result":outcome.value});
    let mut result = publish(db, r, report)?;
    if r["manager_proposal"] != true {
        matters::sync_decision(db, r, "done", &result)?;
    }
    // The reviewed audience receives the minimal result and receipt_ref. No credential,
    // raw directory entry or unreviewed project fields enter the prompt.
    let mut continuation = json!({
        "state": "done",
        "unified_state": result["unified_state"],
        "confirmed": result["confirmed"],
        "tool": r["tool"],
        "completed_action": r["effect"]["action"].as_str().or_else(||r["effect"]["mode"].as_str()).or_else(||r["effect"]["kind"].as_str()).unwrap_or_default(),
        "request": r["id"],
        "receipt_ref": result["receipt_ref"],
        "receipt_summary": result["receipt_summary"],
        "result": result["result"],
    });
    if result["reconcile_required"] == true {
        continuation["reconcile_required"] = json!(true);
        continuation["warning"] = json!(
            "external_outcome_uncertain_reconcile_by_operation_id_never_resend_or_claim_success"
        );
    }
    // Retain a local project reference without adding its internal keys to
    // the model receipt. A later "this one" still requires a scoped read.
    let mut recorded = continuation.clone();
    super::summarize_staffing_receipt(&mut continuation);
    recorded["observed_ms"] = json!(now_ms());
    if !(r["effect"]["kind"] == "project" && r["effect"]["action"] == "delete") {
        if let Some(binding) = entries(&result["completed"])
            .iter()
            .chain(std::iter::once(&r["effect"]["target"]))
            .find(|v| v["project"].is_string() && v["instance"].is_string())
        {
            recorded["source"] =
                json!({"project":binding["project"],"instance":binding["instance"]});
        }
    }
    db.execute(
        "UPDATE chat_calls SET result=? WHERE id=? AND turn=?",
        params![
            recorded.to_string(),
            field(r, "call_id")?,
            r["call_turn"].as_str().unwrap_or(turn)
        ],
    )?;
    if r["reviewed_operation"] == true {
        outcome.value = result;
        return Ok(());
    }
    db.execute("UPDATE personal_turns SET status=?,body=json_set(json_remove(body,'$.waiting'),'$.decision_id',?,
        '$.continuation',json(?),'$.round',coalesce(body->>'round',0)+1) WHERE request_id=?",
        params![if resume{"queued"}else{"done"},field(r,"id")?,continuation.to_string(),turn])?;
    progress::completed(db, turn, field(r, "id")?, resume)?;
    if resume {
        result["resume"] = receipt(db, turn)?;
    }
    outcome.value = result;
    Ok(())
}

pub(in crate::store::work) fn perform(
    tx: &Transaction<'_>,
    req: &Value,
    capacity: i64,
) -> Result<ControlOutcome> {
    let id = field(req, "id")?;
    let r = get(tx, id)?;
    let issuing = req["phase"] == "issue";
    if r["kind"] != "plan" || r["state"] != "executing" || r["decision"]["decision"] != "approve" {
        if !issuing && r["kind"] == "plan" && r["state"] == "done" {
            let reply = delegation::saved(tx, &r)?.unwrap_or_else(|| r["receipt"].clone());
            return Ok(ControlOutcome::plain(reply));
        }
        return conflict("inactive_plan");
    }
    let mut turn = receipt(tx, field(&r, "turn")?)?;
    provenance::check_review(tx, &turn, &r, &r["decision"])?;
    if turn["reply_protocol"] != 1 {
        return conflict("review_required_after_upgrade");
    }
    // A local receipt remains available even when the user declined a follow-up.
    let mut held;
    let req = if req["resume"] == true
        && (r["reviewed_operation"] == true || turn["dispatch_protocol"] != 2)
    {
        held = req.clone();
        held["resume"] = json!(false);
        &held
    } else {
        req
    };
    if !issuing {
        if let Some(out) = handover::resume(tx, &r, req, false)? {
            return Ok(out);
        }
    }
    if r["expires_ms"].as_i64().unwrap_or(0) <= now_ms() {
        return conflict("plan_expired");
    }
    if turn["progress"]["wake"].is_string() && turn["waiting"] == id {
        // A duplicate approval cannot skip a pending reconciliation or
        // shorten a retry delay. The recovery transaction owns this wake.
        let mut reply = r["receipt"].clone();
        reply["replay"] = json!(true);
        return Ok(ControlOutcome::plain(reply));
    }
    if let Some(out) = inquiry::invalidate(tx, &r)? {
        return Ok(ControlOutcome::plain(out));
    }
    current(tx, &turn)?;
    check_plan_turn(tx, &turn, &r)?;
    if r["reviewed_operation"] == true {
        items::edit_sources(tx, &mut turn, &r)?;
        // Finishing a turn drops its transient directory history. Only the
        // disclosures on this approved card belong in this re-preview.
        // select_for_turn still resolves the live identity and appointment,
        // and the whole effect must equal the reviewed version below.
        if turn["recent_references"].is_null() {
            let effect = &r["effect"];
            let people = effect
                .get("reference_diff")
                .into_iter()
                .chain(entries(&effect["reference_diffs"]))
                .filter(|v| v["identity"].is_string() && v["id"].is_string())
                .collect::<Vec<_>>();
            if !people.is_empty() {
                turn["recent_references"] = json!({"people":people});
            }
        }
    }
    let call = Call {
        db: tx,
        turn: &turn,
        args: &r["input"],
        tool: field(&r, "tool")?,
        id: field(&r, "call_id")?.to_owned(),
    };
    let expected_review = review_id_with_envelope(
        &call,
        &r["effect"],
        r.get("envelope").filter(|v| v.is_object()),
    );
    if r["review_id"] != expected_review {
        return conflict("invalid_review");
    }
    if !issuing {
        if let Some(mut done) = goal::promoted(tx, &r)? {
            complete(tx, &r, &mut done, req["resume"] == true)?;
            return Ok(done);
        }
        if let Some(mut done) = order::promoted(tx, &r)? {
            complete(tx, &r, &mut done, req["resume"] == true)?;
            return Ok(done);
        }
        if let Some(mut done) = project::finish(tx, &r, req)? {
            complete(tx, &r, &mut done, req["resume"] == true)?;
            return Ok(done);
        }
        if let Some(mut done) = assignment::finish(tx, &r, req)? {
            complete(tx, &r, &mut done, req["resume"] == true)?;
            return Ok(done);
        }
        if let Some(mut done) = person::finish(tx, &r, req)? {
            if !done.value["person_job"].is_object() {
                complete(tx, &r, &mut done, req["resume"] == true)?;
            }
            return Ok(done);
        }
    }
    if r["tool"] == "chat_import" && r["import_approval"].is_object() {
        let mut result = intake::finish(tx, &r, req)?;
        if result.value["import_approval"].is_null() {
            complete(tx, &r, &mut result, req["resume"] == true)?;
        }
        return Ok(result);
    }
    let checked = match preview(&call, &req["platform"], &r, capacity) {
        Err(e @ Error::Storage(_)) => return Err(e),
        Err(_) if r["format"] == seats::FORMAT => {
            return seats::obsolete(tx, &r, "plan_conditions_changed", &Value::Null)
        }
        // The v2 adapter verifies the board before the native preview. A
        // changed version can never become current again. Existing effects
        // were reconciled above. Reuse the order invalidation receipt.
        Err(e)
            if !issuing
                && call.tool == "chat_order"
                && r["reviewed_operation"] == true
                && e.code() == "board_version_changed"
                && summary(tx, id)?.is_empty() =>
        {
            Preview::Unavailable("board_version_changed")
        }
        other => other?,
    };
    let effect = match checked {
        Preview::Unavailable(reason) if r["format"] == seats::FORMAT => {
            return seats::obsolete(tx, &r, reason, &Value::Null)
        }

        Preview::Plan(e) => e,
        Preview::Inspect(request) => {
            return Ok(ControlOutcome::plain(json!({"local_inspection":request})))
        }
        Preview::Unavailable(reason) if call.tool == "chat_delivery" && !issuing => {
            let mut out = ControlOutcome::plain(
                json!({"kind":"delivery","action":r["effect"]["action"],
                    "project":r["effect"]["target"]["project"],"delivery":r["effect"]["order"]["id"],
                    "revision":r["effect"]["order"]["source"]["revision"],"confirmed":false,
                    "status":"NOT_ISSUED","reason":reason,"reconcile_required":reason=="reconcile_before_retry"}),
            );
            register(tx, id, "delivery", &out.value)?;
            complete(tx, &r, &mut out, req["resume"] == true)?;
            return Ok(out);
        }
        Preview::Unavailable(reason) if call.tool == "chat_governance" && !issuing => {
            let result = publish(
                tx,
                &r,
                json!({"state":"obsolete","reason":reason,
                "result":{"kind":"governance","action":r["effect"]["action"],"status":"INVALIDATED","confirmed":false}}),
            )?;
            matters::sync_decision(tx, &r, "obsolete", &result)?;
            tx.execute("UPDATE personal_turns SET status='interrupted', body=json_set(json_remove(body,'$.waiting'),'$.reason',?) WHERE request_id=? AND body->>'waiting'=?",
                params![reason,field(&r,"turn")?,id])?;
            return Ok(ControlOutcome::plain(result));
        }
        Preview::Unavailable(reason) if call.tool == "chat_order" && !issuing => {
            let drift_diff = order::compute_drift_diff(&r["effect"], &Value::Null);
            let planned = r["effect"]["scope"]["planned_count"]
                .as_u64()
                .unwrap_or_else(|| u64::from(r["effect"]["work_order"]["id"].is_string()));
            let resume = req["resume"] == true;
            let mut result = publish(
                tx,
                &r,
                json!({
                    "state": "obsolete",
                    "reason": reason,
                    "drift_diff": drift_diff,
                    "result": {
                        "kind": "order",
                        "action": r["effect"]["action"],
                        "status": "INVALIDATED",
                        "confirmed": false,
                        "reason": reason,
                        "cancelled_count": 0,
                        "skipped_count": r["effect"]["skipped"]["total"].as_u64().unwrap_or(0),
                        "failed_count": 0,
                        "unexecuted_count": planned,
                    },
                }),
            )?;
            matters::sync_decision(tx, &r, "obsolete", &result)?;
            if r["reviewed_operation"] == true {
                return Ok(ControlOutcome::plain(result));
            }
            let turn_key = field(&r, "turn")?;
            let continuation = json!({
                "state": "obsolete",
                "unified_state": result["unified_state"],
                "confirmed": false,
                "reason": reason,
                "drift_diff": result["drift_diff"],
                "tool": r["tool"],
                "request": r["id"],
                "receipt_ref": result["receipt_ref"],
                "receipt_summary": result["receipt_summary"],
                "result": result["result"],
            });
            let mut recorded = continuation.clone();
            recorded["observed_ms"] = json!(now_ms());
            if r["effect"]["target"]["project"].is_string()
                && r["effect"]["target"]["instance"].is_string()
            {
                recorded["source"] = json!({
                    "project": r["effect"]["target"]["project"],
                    "instance": r["effect"]["target"]["instance"],
                });
            }
            tx.execute(
                "UPDATE chat_calls SET result=? WHERE id=? AND turn=?",
                params![recorded.to_string(), field(&r, "call_id")?, turn_key],
            )?;
            tx.execute(
                "UPDATE personal_turns SET status=?,body=json_set(json_remove(body,'$.waiting'),'$.decision_id',?,
                 '$.continuation',json(?),'$.round',coalesce(body->>'round',0)+1) WHERE request_id=?",
                params![
                    if resume { "queued" } else { "done" },
                    field(&r, "id")?,
                    continuation.to_string(),
                    turn_key
                ],
            )?;
            if resume {
                result["resume"] = receipt(tx, turn_key)?;
            }
            return Ok(ControlOutcome::plain(result));
        }
        _ => return conflict("plan_conditions_changed"),
    };
    let mut fresh_envelope = plan_envelope(&call, &effect);
    // check_review authenticated the disclosure prefix. Re-validate every
    // other field and the actual effect against the current project.
    if turn["dispatch_protocol"] == 2 && effect == r["effect"] && turn["review_required"] == true {
        for key in ["review", "review_sources"] {
            if let Some(value) = r["envelope"].get(key) {
                fresh_envelope[key] = value.clone();
            } else if let Some(obj) = fresh_envelope.as_object_mut() {
                obj.remove(key);
            }
        }
    }
    let envelope_changed = r["envelope"].is_object() && fresh_envelope != r["envelope"];
    if effect != r["effect"] || envelope_changed {
        if r["format"] == seats::FORMAT {
            return seats::obsolete(tx, &r, "plan_conditions_changed", &effect);
        }
        if r["reviewed_operation"] == true {
            let result = publish(
                tx,
                &r,
                json!({"state":"obsolete","reason":"plan_conditions_changed"}),
            )?;
            matters::sync_decision(tx, &r, "obsolete", &result)?;
            return Ok(ControlOutcome::plain(result));
        }
        if issuing {
            return conflict("plan_conditions_changed");
        }
        // A material change invalidates this approval. Display the revised
        // plan including prior, irreversible steps, without repeating them.
        let drift_diff = if r["effect"]["kind"] == "order" && effect["kind"] == "order" {
            let d = order::compute_drift_diff(&r["effect"], &effect);
            if d["has_drift"] == true {
                d
            } else {
                Value::Null
            }
        } else {
            Value::Null
        };
        let fresh = Call {
            id: mint_random_hex(16)?,
            ..call
        };
        let replacement = present(&fresh, effect, &r)?;
        let key = field(&r, "turn")?;
        tx.execute("INSERT INTO chat_plan_steps SELECT ?,step,body,created_ms FROM chat_plan_steps WHERE request=?",
            params![field(&replacement,"request")?,id])?;
        tx.execute("UPDATE personal_turns SET body=json_remove(body,'$.decision_id','$.continuation') WHERE request_id=?",[key])?;
        let mut replaced_body = json!({"state":"replaced","replacement":replacement["request"]});
        if drift_diff.is_object() {
            replaced_body["drift_diff"] = drift_diff;
        }
        return publish(tx, &r, replaced_body).map(ControlOutcome::plain);
    }
    let Some(plan_tool) = crate::store::work::personal::catalog::PlanTool::parse(call.tool) else {
        return invalid("unsupported_plan");
    };
    let mut result = match plan_tool {
        crate::store::work::personal::catalog::PlanTool::Briefing => briefing::apply(tx, &r)?,
        crate::store::work::personal::catalog::PlanTool::Assignment => {
            assignment::apply(tx, &r, req)?
        }
        crate::store::work::personal::catalog::PlanTool::Person => person::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Governance => {
            governance::apply(tx, &r, req)?
        }
        crate::store::work::personal::catalog::PlanTool::Group => group::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Import => intake::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Project => project::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Goal => goal::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Inquiry => {
            inquiry::apply(tx, &r, req, capacity)?
        }
        crate::store::work::personal::catalog::PlanTool::Message => {
            message::apply(tx, &r, req, capacity)?
        }
        crate::store::work::personal::catalog::PlanTool::Meeting => meeting::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Coordination => {
            coordination::apply(tx, &r, req)?
        }
        crate::store::work::personal::catalog::PlanTool::Delivery => handover::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Order => order::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Staffing => staffing::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::ModelConfig => {
            model_config::apply(tx, &r, req)?
        }
    };
    if issuing {
        return Ok(result);
    }
    if result.value["delivery_job"].is_object()
        || result.value["project_job"].is_object()
        || result.value["person_job"].is_object()
        || result.value["local_inspection"].is_object()
        || result.value["promote"].is_object()
        || result.value["issue"].is_object()
        || result.value["confirm"].is_string()
        || result.value["import_approval"].is_object()
    {
        return Ok(result);
    }
    complete(tx, &r, &mut result, req["resume"] == true)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_partial_runtime_previews_leave_no_model_or_receipt() {
        let mut store = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
        let tx = store.db.transaction().unwrap();
        let old = models::version(&tx).unwrap();
        let spec = json!({"action":"create","request_id":"preview-only","profile_id":"preview",
            "name":"preview","version":old,"harness":"pi","model":"fixture/chat"});
        let saved = dry_run(&tx, || models::write_model(&tx, &spec)).unwrap();
        assert_eq!(saved["version"], old + 1);
        let conflict = dry_run(&tx, || {
            models::write_model(&tx, &spec)?;
            let mut another = spec.clone();
            another["request_id"] = json!("collision");
            models::write_model(&tx, &another)
        });
        assert!(conflict.is_err());
        assert_eq!(models::version(&tx).unwrap(), old);
        assert_eq!(
            tx.query_row("SELECT count(*) FROM model_receipts", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        models::write_model(&tx, &spec).unwrap();
        assert_eq!(models::version(&tx).unwrap(), old + 1)
    }
}
