//! A plan is a single human decision, scoped to its issuer, session and
//! revision. Only internal control-plane messages can advance approved steps.
use super::*;
mod assignment;
mod coordination;
mod goal;
mod handover;
pub(in crate::store::work) mod inquiry;
mod intake;
mod meeting;
mod staffing;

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

fn step(db: &Connection, id: &str, key: &str) -> Result<Option<Value>> {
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
    let mut stmt = db.prepare("SELECT body FROM chat_plan_steps WHERE request=? ORDER BY rowid")?;
    let rows = stmt.query_map([id], |r| stored_json(r.get(0)?))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

enum Preview {
    Plan(Value),
    Inspect(Value),
    Discover(Value),
    Clarify(Value),
    Unavailable(&'static str),
}

fn clarify(question: &str, choices: Vec<String>) -> Result<Preview> {
    if choices.is_empty() || choices.len() > 8 {
        return invalid("narrow_the_selection");
    }
    Ok(Preview::Clarify(
        json!({"question":question,"choices":choices,"multiple":false,"allow_text":false}),
    ))
}

fn preview(call: &Call<'_>, env: &Value, previous: &Value) -> Result<Preview> {
    use crate::store::work::personal::catalog::PlanTool;
    if !call.secretary() {
        return invalid("secretary_required");
    }
    let Some(plan_tool) = PlanTool::parse(call.tool) else {
        return invalid("unsupported_plan");
    };
    match plan_tool {
        PlanTool::Assignment => assignment::preview(call, env),
        PlanTool::Import => intake::preview(call, env),
        PlanTool::Goal => goal::preview(call, env),
        PlanTool::Inquiry => inquiry::preview(call, env),
        PlanTool::Meeting => meeting::preview(call, env),
        PlanTool::Coordination => coordination::preview(call, env, previous),
        PlanTool::Delivery => handover::preview(call, env, previous),
        PlanTool::Staffing => staffing::preview(call, env, previous),
    }
}

fn review_id(call: &Call<'_>, effect: &Value) -> String {
    sha256_hex(
        &json!([
            call.key(),
            call.tool,
            call.args,
            call.turn["session"],
            effect
        ])
        .to_string(),
    )
}

fn present(call: &Call<'_>, effect: Value, prior: &Value) -> Result<Value> {
    let mut effective_prior = prior.clone();
    let project_instance = effect["target"]["instance"].as_str();
    let mut supersede_old_draft: Option<(String, String)> = None;
    if effective_prior.is_null() && call.secretary() {
        if let Some(lv) = call.args["choice_list_version"].as_str() {
            let identity = field(&call.turn["to"], "identity")?;
            if let Some(old_id) = matters::pending_draft_request_id(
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
                        effective_prior = old_req;
                    }
                }
            }
        }
    }
    let digest = review_id(call, &effect);
    let mut details =
        json!({"effect":effect,"review_id":digest,"input":call.args,"original":call.turn["text"]});
    if effective_prior.is_object() {
        details["replaces"] = effective_prior["id"].clone();
        details["previous_effect"] = effective_prior["effect"].clone();
        details["completed"] = json!(summary(call.db, field(&effective_prior, "id")?)?);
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
            "UPDATE chat_requests SET state='superseded' WHERE id=? AND state IN ('pending','deferred')",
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
        PlanTool::Import | PlanTool::Coordination => return None,
        PlanTool::Assignment
            if matches!(call.args["action"].as_str(), Some("appoint" | "dismiss")) =>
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

pub(super) fn propose(call: &Call<'_>, env: &Value) -> Result<Value> {
    let prior = match call.turn["decision_id"].as_str() {
        Some(id) if call.turn["continuation"]["change"].is_string() => get(call.db, id)?,
        _ => {
            // If an earlier plan in this same turn was superseded via edit and then
            // ran a clarifying choice question before proposing the replacement,
            // preserve the replaced draft link so the UI marks the old draft invalid.
            call.db
                .query_row(
                    &format!("{REQUEST} WHERE turn=?1 AND kind='plan' AND state='superseded' ORDER BY seq DESC LIMIT 1"),
                    [call.key()],
                    read,
                )
                .optional()?
                .unwrap_or(Value::Null)
        }
    };
    match preview(call, env, &prior)? {
        Preview::Plan(effect) => present(call, effect, &prior),
        Preview::Inspect(request) => Ok(json!({"local_inspection":request})),
        Preview::Discover(plan) => Ok(json!({"model_discovery":plan})),
        Preview::Clarify(mut question) => {
            question["input"] = call.args.clone();
            let topic = effective_plan_topic(call);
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
    let mut out = json!({
        "state": "verified",
        "kind": r["kind"],
        "request": r["id"],
        "revision": r["revision"],
        "status": r["state"],
        "available_actions": actions,
    });
    if let Some((p, u)) = proj_scope {
        out["project"] = json!(p);
        if lookup::project_ref(db, &p, &u).is_err() {
            out["stale_project_instance"] = json!(true);
        }
    }
    if r["kind"] == "plan" {
        out["completed"] = json!(summary(db, field(r, "id")?)?.len());
        if r["state"] == "done" && r["receipt"]["result"].is_object() {
            out["result"] = r["receipt"]["result"].clone();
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
    if people::fold(got_p) != people::fold(want_p) {
        return Err("conflicting_follow_scope");
    }
    if got_u != want_u {
        return Err("stale_project_instance");
    }
    Ok(())
}

pub(super) fn follow(call: &Call<'_>) -> Result<Value> {
    models::check_fields(
        call.args,
        &[
            "request",
            "action",
            "matter_id",
            "project",
            "status",
            "revision",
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

    if action == "matters" {
        let out = matters::list_for_follow(call.db, identity, matter_id, project, status_filter)?;
        return call.record(&json!({"kind":"open_matters"}), out);
    }

    // Resolve explicit project filter consistently across dismiss, status, continue, and withdraw.
    let want_project: Option<(String, String)> = match project {
        None => None,
        Some(raw_p) => match matters::match_live_project(call.db, raw_p)? {
            matters::LiveProjectMatch::Exact(name, uid) => Some((name, uid)),
            matters::LiveProjectMatch::Ambiguous(options) => {
                return call.record(
                    &json!({"kind":"open_matters"}),
                    json!({
                        "state": "ambiguous_target",
                        "reason": "ambiguous_project_reference",
                        "options": options,
                    }),
                );
            }
            matters::LiveProjectMatch::NotFound => {
                let had_historical: bool = database::has_table(call.db, "chat_open_matters")?
                    && call.db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM chat_open_matters WHERE identity=?1 AND lower(coalesce(project,''))=lower(?2))",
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
                            "UPDATE chat_requests SET state='pending' WHERE id=?",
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
                        .execute("UPDATE chat_requests SET state='pending' WHERE id=?", [rid])?;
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
        "{REQUEST} WHERE identity=?1 AND kind IN ('plan','question') AND state IN ('pending','deferred','executing') ORDER BY seq DESC"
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
                            "UPDATE chat_requests SET state='pending' WHERE id=?",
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

pub(super) fn authorize(db: &Connection, r: &Value, req: &Value) -> Result<Value> {
    let id = field(r, "id")?;
    let turn = receipt(db, field(r, "turn")?)?;
    if turn["status"] != "waiting"
        || turn["waiting"] != id
        || turn["session"] != r["session"]
        || turn["model"]["origin"] != "secretary"
    {
        return conflict("stale_review");
    }
    if let Some(out) = inquiry::invalidate(db, r)? {
        return Ok(out);
    }
    current(db, &turn)?;
    let result = json!({"state":"executing","id":id,"turn":r["turn"],"revision":r["revision"],"review_id":r["review_id"]});
    db.execute(
        "UPDATE chat_requests SET state='executing',decision=?,receipt=? WHERE id=?",
        params![req.to_string(), result.to_string(), id],
    )?;
    Ok(result)
}

fn publish(db: &Connection, r: &Value, mut result: Value) -> Result<Value> {
    let id = field(r, "id")?;
    let now = now_ms();
    result["id"] = json!(id);
    result["revision"] = r["revision"].clone();
    result["turn"] = r["turn"].clone();
    result["review_id"] = r["review_id"].clone();
    result["updated_ms"] = json!(now);
    result["completed"] = json!(summary(db, id)?);
    let value = result.to_string();
    db.execute(
        "UPDATE chat_requests SET state=?,receipt=? WHERE id=?",
        params![field(&result, "state")?, value, id],
    )?;
    db.execute("UPDATE personal_turns SET body=json_set(body,'$.business',json(?)),updated_ms=?,seen_ms=NULL WHERE request_id=?",
        params![value,now,field(r,"turn")?])?;
    Ok(result)
}

pub(in crate::store::work::personal) fn pause(db: &Connection, req: &Value) -> Result<Value> {
    let r = get(db, field(req, "id")?)?;
    if r["state"] != "executing" {
        return Ok(r["receipt"].clone());
    }
    let out = publish(db, &r, json!({"state":"executing","reason":req["reason"]}))?;
    matters::sync_decision(db, &r, "executing", &out)?;
    Ok(out)
}

fn complete(db: &Connection, r: &Value, outcome: &mut ControlOutcome, resume: bool) -> Result<()> {
    let turn = field(r, "turn")?;
    // Finishing approved work must never depend on a further paid turn.
    let mut report = json!({"state":"done","result":outcome.value});
    let resume = if resume && !budget::available(db, field(&r["requester"], "identity")?)? {
        report["resume_skipped"] = json!("chat_budget_exhausted");
        false
    } else {
        resume
    };
    let mut result = publish(db, r, report)?;
    matters::sync_decision(db, r, "done", &result)?;
    // The reviewed audience receives the minimal result. No credential,
    // raw directory entry or unreviewed project fields enter the prompt.
    let continuation =
        json!({"state":"done","tool":r["tool"],"request":r["id"],"result":result["result"]});
    // Retain a local project reference without adding its internal keys to
    // the model receipt. A later "this one" still requires a scoped read.
    let mut recorded = continuation.clone();
    recorded["observed_ms"] = json!(now_ms());
    if let Some(binding) = entries(&result["completed"])
        .iter()
        .chain(std::iter::once(&r["effect"]["target"]))
        .find(|v| v["project"].is_string() && v["instance"].is_string())
    {
        recorded["source"] = json!({"project":binding["project"],"instance":binding["instance"]});
    }
    db.execute(
        "UPDATE chat_calls SET result=? WHERE id=? AND turn=?",
        params![recorded.to_string(), field(r, "call_id")?, turn],
    )?;
    db.execute("UPDATE personal_turns SET status=?,body=json_set(json_remove(body,'$.waiting'),'$.decision_id',?,
        '$.continuation',json(?),'$.round',coalesce(body->>'round',0)+1) WHERE request_id=?",
        params![if resume{"queued"}else{"done"},field(r,"id")?,continuation.to_string(),turn])?;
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
            return Ok(ControlOutcome::plain(r["receipt"].clone()));
        }
        return conflict("inactive_plan");
    }
    if !issuing {
        if let Some(out) = handover::resume(tx, &r, req, false)? {
            return Ok(out);
        }
    }
    if r["expires_ms"].as_i64().unwrap_or(0) <= now_ms() {
        return conflict("plan_expired");
    }
    let turn = receipt(tx, field(&r, "turn")?)?;
    if let Some(out) = inquiry::invalidate(tx, &r)? {
        return Ok(ControlOutcome::plain(out));
    }
    current(tx, &turn)?;
    if turn["session"] != r["session"] || turn["waiting"] != id || turn["status"] != "waiting" {
        return conflict("stale_review");
    }
    let call = Call {
        db: tx,
        turn: &turn,
        args: &r["input"],
        tool: field(&r, "tool")?,
        id: field(&r, "call_id")?.to_owned(),
    };
    if r["review_id"] != review_id(&call, &r["effect"]) {
        return conflict("invalid_review");
    }
    if !issuing {
        if let Some(mut done) = goal::promoted(tx, &r)? {
            complete(tx, &r, &mut done, req["resume"] == true)?;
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
    let effect = match preview(&call, &req["platform"], &r)? {
        Preview::Plan(e) => e,
        Preview::Inspect(request) => {
            return Ok(ControlOutcome::plain(json!({"local_inspection":request})))
        }
        Preview::Unavailable(reason) if call.tool == "chat_delivery" && !issuing => {
            let mut out = ControlOutcome::plain(
                json!({"kind":"delivery","status":"NOT_ISSUED","reason":reason}),
            );
            register(tx, id, "delivery", &out.value)?;
            complete(tx, &r, &mut out, req["resume"] == true)?;
            return Ok(out);
        }
        _ => return conflict("plan_conditions_changed"),
    };
    if effect != r["effect"] {
        if issuing {
            return conflict("plan_conditions_changed");
        }
        // A material change invalidates this approval. Display the revised
        // plan including prior, irreversible steps, without repeating them.
        let fresh = Call {
            id: mint_random_hex(16)?,
            ..call
        };
        let replacement = present(&fresh, effect, &r)?;
        let key = field(&r, "turn")?;
        tx.execute("INSERT INTO chat_plan_steps SELECT ?,step,body,created_ms FROM chat_plan_steps WHERE request=?",
            params![field(&replacement,"request")?,id])?;
        tx.execute("UPDATE personal_turns SET body=json_remove(body,'$.decision_id','$.continuation') WHERE request_id=?",[key])?;
        return publish(
            tx,
            &r,
            json!({"state":"replaced","replacement":replacement["request"]}),
        )
        .map(ControlOutcome::plain);
    }
    let Some(plan_tool) = crate::store::work::personal::catalog::PlanTool::parse(call.tool) else {
        return invalid("unsupported_plan");
    };
    let mut result = match plan_tool {
        crate::store::work::personal::catalog::PlanTool::Assignment => {
            assignment::apply(tx, &r, req)?
        }
        crate::store::work::personal::catalog::PlanTool::Import => intake::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Goal => goal::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Inquiry => {
            inquiry::apply(tx, &r, req, capacity)?
        }
        crate::store::work::personal::catalog::PlanTool::Meeting => meeting::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Coordination => {
            coordination::apply(tx, &r, req)?
        }
        crate::store::work::personal::catalog::PlanTool::Delivery => handover::apply(tx, &r, req)?,
        crate::store::work::personal::catalog::PlanTool::Staffing => staffing::apply(tx, &r, req)?,
    };
    if issuing {
        return Ok(result);
    }
    if result.value["delivery_job"].is_object()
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
