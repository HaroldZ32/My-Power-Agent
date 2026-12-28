//! Route project staffing and work allocation to the appointed manager.
//! Advice and execution are separate authorities. Only an active project
//! mandate and the validated manager reply can authorize a delegated change.
use super::*;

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

pub(super) fn named_project(
    db: &Connection,
    turn: &Value,
    name: &str,
    policy: &Value,
) -> Result<bool> {
    if intent::names_project(turn, name) || delegation::chosen(db, turn, name)? {
        return Ok(true);
    }
    let Some(short) = initials(name).filter(|_| policy["level"] == 2) else {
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

// Runs in the finish transaction after the secretary host has stopped. A
// reservation survives a crash or lost reply. Never retry a paid call on boot.
pub(in crate::store::work::personal) fn reserve(
    db: &Connection,
    turn: &Value,
    id: &str,
) -> Result<bool> {
    let r = get(db, id)?;
    let mut scoped = turn.clone();
    delegation::constrain(db, &mut scoped, &r["effect"])?;
    let turn = &scoped;
    if turn["model"]["origin"] != "secretary"
        || intent::turn_holds_execution(turn)
        || intent::turn_holds_paid_reply(turn)
    {
        return Ok(false);
    }
    let e = &r["effect"];
    if r["kind"] != "plan"
        || r["state"] != "pending"
        || e["action"] != "consult_manager"
        || r["session"] != turn["session"]
        || r["turn"] != turn["request_id"]
        || r["expires_ms"].as_i64().unwrap_or(0) <= now_ms()
    {
        return Ok(false);
    }
    let m = director::appointment(db)?;
    let policy = &m["policy"];
    let limit = policy["advice_calls"].as_i64().unwrap_or(0);
    let name = field(&e["target"], "project")?;
    let per_matter = policy["advice_per_matter"] == true;
    if (!per_matter && limit == 0)
        || m["epoch"] != e["manager"]["epoch"]
        || m["agent"] != e["manager"]["agent"]
        || policy["projects"][name] != e["target"]["instance"]
        || policy["level"].as_u64().unwrap_or(0) == 0
        || policy["expires_ms"].as_i64().unwrap_or(0) <= now_ms()
    {
        return Ok(false);
    }
    // A model's project argument alone cannot authorize forwarding the text
    // of a conversation. Require the user to identify this project or a
    // verified same-turn result to anchor it, and review mixed briefs.
    let uid = field(&e["target"], "instance")?;
    // Only a live grant or this turn's single-use read identifies a scope.
    // Its payload never becomes part of the manager prompt.
    let anchored = named_project(db, turn, name, policy)?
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
    let used = policy["advice_used"].as_i64().unwrap_or(0);
    if !per_matter && used >= limit {
        return Ok(false);
    }
    // A changed proposal, host or tool is still the same local instruction.
    // A second consultation must go through the human review path.
    if per_matter && !e["dispatch_item"].is_object() && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_requests WHERE turn=? AND decision->>'decision'='manager_advice')",
        [field(turn,"request_id")?],|r|r.get::<_,bool>(0))? {
        return Ok(false);
    }
    let mut decision = json!({"decision":"manager_advice","agent":m["agent"],"epoch":m["epoch"],
        "instance":e["target"]["instance"]});
    if per_matter {
        decision["advice_per_matter"] = json!(true);
    } else {
        decision["limit"] = json!(limit);
    }
    let receipt = json!({"state":"executing","id":id,"turn":r["turn"],"revision":r["revision"],"review_id":r["review_id"]});
    db.execute(
        "UPDATE chat_requests SET state='executing',decision=?,receipt=? WHERE id=?",
        params![decision.to_string(), receipt.to_string(), id],
    )?;
    progress::waiting(db, &r, "manager")?;
    Ok(true)
}

// Called under the manager lock at the final pre-launch check. A queued,
// busy, cancelled or unconfigured service has not spent a call. Once charged,
// even a crash or a lost provider response must not replay the dispatch.
fn charge(db: &Connection, r: &Value) -> Result<()> {
    let mut decision = r["decision"].clone();
    if decision["decision"] != "manager_advice" {
        return Ok(());
    }
    if decision["call"].is_number() {
        return conflict("manager_already_started");
    }
    let call: Option<i64> = db.query_row(
        "UPDATE director_manager SET policy=json_set(policy,'$.advice_used',coalesce(policy->>'advice_used',0)+1)
        WHERE epoch=?1 AND agent=?2 AND policy->>'expires_ms'>?3 AND policy->>'level'>0
          AND ((?4 AND policy->>'advice_per_matter'=1)
               OR (NOT ?4 AND policy->>'advice_calls'>coalesce(policy->>'advice_used',0)))
        RETURNING policy->>'advice_used'",
        params![decision["epoch"].as_i64(),decision["agent"].as_str(),now_ms(),decision["advice_per_matter"]==true], |row|row.get(0)).optional()?;
    let Some(call) = call else {
        return conflict("manager_advice_exhausted");
    };
    decision["call"] = json!(call);
    db.execute(
        "UPDATE chat_requests SET decision=? WHERE id=?",
        params![decision.to_string(), field(r, "id")?],
    )?;
    Ok(())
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
        "chat_order" => matches!(c.args["action"].as_str(), Some("create" | "reassign")),
        _ => false,
    }
}

fn project(c: &Call<'_>) -> Result<Option<(String, String)>> {
    if c.tool == "chat_staffing" && !c.args["project"].is_string() {
        let p = field(&c.turn["continuation"]["result"], "project")?;
        return Ok(Some((p.to_owned(), knowledge::uid(c.db, p)?)));
    }
    let refs = c.targets()?;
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
        .take(64)
        .map(|r| {
            json!({"id":r["id"],"name":r["display_name"],"identity":r["identity"],
        "availability":r["availability"],"queued":r["queued"],"waiting":r["waiting"]})
        })
        .collect())
}

pub(super) fn preview(c: &Call<'_>, env: &Value, prior: &Value, capacity: i64) -> Result<Preview> {
    if !matches!(c.tool, "chat_staffing" | "chat_order" | "chat_goal") {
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
    // The manager must never silently replace people specified by the
    // user or convert an explicit mixed hire into a transfer.
    let direct = direct
        || (c.tool == "chat_order" && !args["owner"].is_null())
        || (c.tool == "chat_staffing"
            && (args["mode"] == "mixed"
                || !entries(&args["people"]).is_empty()
                || !entries(&args["names"]).is_empty()
                || args["leader"].is_string()));
    if !applies(c) {
        return ordinary(&clean, env, prior, capacity);
    }
    let m = director::appointment(c.db)?;
    let reviewed = &prior["effect"]["coordination"];
    let applying =
        (prior["state"] == "executing" || delegation::revising(c, prior)) && reviewed.is_object();
    if c.tool == "chat_goal" {
        let consulting =
            m["agent"].is_string() && !direct && prior["state"] != "executing" && !applying;
        if let Some(stop) = goal::preflight(&args, consulting)? {
            return Ok(stop);
        }
    }
    if !m["agent"].is_string() {
        if applying || prior["effect"]["action"] == "consult_manager" {
            return conflict("appointment_changed");
        }
        return ordinary(&clean, env, prior, capacity);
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
    if c.tool == "chat_goal" && b.leader.is_none() {
        return Ok(Preview::Unavailable("appoint_project_leader_first"));
    }
    // Resolve the user's runtime choice before spending a manager turn.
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
    let target = json!({"project":name,"instance":uid,"version":b.version});
    let user = field(c.turn, "prompt")?;
    // If the term's paid calls are spent, an ordinary request can still
    // be presented as one human-reviewed secretary plan. Never substitute
    // a different author for an explicit request to consult the manager.
    let policy = &m["policy"];
    let exhausted = policy["advice_calls"]
        .as_u64()
        .is_some_and(|n| n > 0 && policy["advice_used"].as_u64().unwrap_or(0) >= n);
    let source = if applying {
        field(reviewed, "source")?
    } else if direct {
        "user"
    } else if policy["level"] == 2
        && exhausted
        && prior["state"] != "executing"
        && !user.contains("总经理")
        && !user.to_lowercase().contains("manager")
    {
        "secretary"
    } else {
        "manager"
    };
    let bypass = source != "manager";
    let mut manager =
        json!({"agent":m["agent"],"epoch":m["epoch"],"expires_ms":m["policy"]["expires_ms"]});
    if !bypass {
        if m["policy"]["level"].as_u64().unwrap_or(0) < 1
            || director::check_scope(c.db, &m["policy"], &p).is_err()
        {
            return Ok(Preview::Unavailable("manager_not_authorized_for_project"));
        }
        let (version, seat) = match roles::service_seat(c.db, "manager") {
            Ok(config) => config,
            Err(e) if e.code() == "agy_effort_requires_gemini" => {
                return Ok(Preview::Unavailable("agy_effort_requires_gemini"));
            }
            Err(_) => return Ok(Preview::Unavailable("configure_manager_service_first")),
        };
        if !entries(&env["installed"]).contains(&json!(seat.harness)) {
            return Ok(Preview::Unavailable("manager_host_unavailable"));
        }
        manager["version"] = json!(version);
        manager["profile"] = json!(seat);
        manager["account"] = json!(staffing::alias(env, &manager["profile"]));
        if manager["account"].is_null() {
            return Ok(Preview::Unavailable("manager_host_unavailable"));
        }
        manager["profile"]
            .as_object_mut()
            .unwrap()
            .remove("source_ref");
    }
    let binding = json!({"target":target,"manager":manager,"source":source});
    // Preserve already-pending legacy confirmations, but present all new
    // secretary selections once, with the full concrete effect.
    if applying || (bypass && prior["effect"]["action"] != "confirm_secretary") {
        if applying && reviewed["binding"] != binding {
            return conflict("manager_context_changed");
        }
        let mut out = ordinary(&clean, env, prior, capacity)?;
        if let Preview::Plan(e) = &mut out {
            if e["target"]["instance"] != uid {
                return conflict("manager_context_changed");
            }
            e["coordination"] = if applying {
                reviewed.clone()
            } else {
                json!({"source":source,"binding":binding})
            };
        }
        return Ok(out);
    }
    let kind = match c.tool {
        "chat_staffing" => "staffing",
        "chat_order" => "order",
        _ => "goal",
    };
    let action = if bypass {
        "confirm_secretary"
    } else {
        "consult_manager"
    };
    let members = if bypass {
        Value::Null
    } else {
        roster(c.db, &b, &uid)?
    };
    let mut context = json!({"author":m["agent"],"epoch":m["epoch"],"project":name,
        "members":members,"user":user,"task":kind,"operation":args["action"]});
    if let Some(change) = c.turn["continuation"]["change"].as_str() {
        context["change"] = json!(change);
    }
    let mut candidate_binding = None;
    if kind == "staffing" && !bypass {
        let n = args["count"]
            .as_u64()
            .unwrap_or_else(|| entries(&args["people"]).len().max(1) as u64);
        if !(1..=64).contains(&n) {
            return Ok(Preview::Unavailable("manager_team_size_1_to_64"));
        }
        context["mode"] = args["mode"].clone();
        let mut candidates = pool(c.db, env, &name, &uid, &args)?;
        if m["policy"]["level"] == 2
            && candidates
                .get(n as usize - 1)
                .is_some_and(|p| p["availability"] == "idle")
        {
            candidates.retain(|p| p["availability"] == "idle");
        }
        if args["mode"] == "transfer" && candidates.len() < n as usize {
            return Ok(Preview::Unavailable("insufficient_manager_candidates"));
        }
        // Pin the roster locally across dispatch and reply. Even a rehire
        // with the same public ID and name invalidates the consultation.
        if m["policy"]["level"] == 2 {
            candidate_binding = Some(sha256_hex(&json!(candidates).to_string()));
        }
        for candidate in &mut candidates {
            candidate.as_object_mut().unwrap().remove("identity");
        }
        context["candidates"] = json!(candidates);
        context["count"] = json!(n);
        context["needs_leader"] = json!(b.leader.is_none());
    }
    if kind == "order" && !bypass {
        let idx = match order::assignment_target(&clean, &name, &uid, &b, &p)? {
            Ok(idx) => idx,
            Err(need) => return Ok(need),
        };
        let o = &b.orders[idx];
        context["selected_order"] = json!({"id":o.id,"owner":o.owner,"parent":o.parent,
            "version":o.version,"state":o.state,"outcome":o.outcome,"scope":o.scope,
            "acceptance":o.acceptance,"write_paths":o.write_paths});
    }
    let mut effect = json!({"kind":kind,"action":action,"target":target,"manager":manager,
        "context":context,"binding":binding,"execution_impact":{"may_trigger_paid_runs":!bypass}});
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
    if e["kind"] == "order" {
        let selector = if raw["action"] == "create" {
            "parent"
        } else {
            "order"
        };
        map.insert(
            selector.into(),
            e["context"]["selected_order"]["id"].clone(),
        );
    }
    let allowed: &[&str] = match e["kind"].as_str() {
        Some("staffing") => &["positions", "people", "alternatives", "reason", "impact"],
        Some("goal") => &["outcome", "scope", "acceptance", "verification"],
        Some("order") if raw["action"] == "reassign" => &["owner", "note"],
        Some("order") => &["owner", "outcome", "scope", "acceptance"],
        _ => return invalid("unknown_manager_task"),
    };
    models::check_fields(answer, allowed)
        .map_err(|_| Error::Request("invalid_manager_advice".into()))?;
    for key in allowed {
        if matches!(*key, "people" | "alternatives") {
            continue;
        }
        if *key == "positions" {
            let n = e["context"]["count"].as_u64().unwrap_or_default();
            if entries(&answer[*key]).len() as u64 != n || n == 0 {
                return invalid("manager_headcount_mismatch");
            }
            let selected = entries(&answer["people"]);
            let alternatives = entries(&answer["alternatives"]);
            let candidates = entries(&e["context"]["candidates"]);
            let mut seen = BTreeSet::new();
            if !answer["people"].is_array()
                || !answer["alternatives"].is_array()
                || selected.len() != candidates.len().min(n as usize)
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
                } else if selected.len() as u64 == n {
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
            if *key == "owner"
                && !entries(&e["context"]["members"])
                    .iter()
                    .any(|p| p["role"] == "member" && p["id"] == value)
            {
                return invalid("invalid_manager_owner");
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
    if decision["decision"] != "manager_advice" || !decision["call"].is_number() {
        return Ok(false);
    }
    let m = director::appointment(db)?;
    let policy = &m["policy"];
    let target = &plan["target"];
    let name = field(target, "project")?;
    let kind = field(plan, "kind")?;
    if policy["level"] != 2
        || m["agent"] != decision["agent"]
        || m["epoch"] != decision["epoch"]
        || policy["projects"][name] != target["instance"]
        || decision["instance"] != target["instance"]
        || policy["expires_ms"].as_i64().unwrap_or(0) <= now_ms()
        || !named_project(db, call.turn, name, policy)?
        || !intent::delegated_change(call.turn, kind)
    {
        return Ok(false);
    }
    let executed:bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_requests WHERE turn=? AND decision->>'decision'='manager_execute')",
        [call.key()], |row| row.get(0))?;
    if executed && !plan["dispatch_item"].is_object() {
        return Ok(false);
    }
    Ok(match kind {
        // The manager can allocate work. Only the human can issue a new
        // run grant, or change billing, publication and execution limits.
        "goal" => {
            plan["action"] == "create"
                && matches!(plan["dispatch"].as_str(), Some("register" | "queue"))
                && plan["grant"].is_null()
        }
        "order" => matches!(plan["action"].as_str(), Some("create" | "reassign")),
        "staffing" => {
            let members = entries(&plan["people"]);
            let context = &r["effect"]["context"];
            matches!(context["mode"].as_str(), Some("transfer" | "fill"))
                && plan["mode"] == "transfer"
                && plan["create"] == 0
                && plan["transfer"] == context["count"]
                && !members.is_empty()
                && members.len() as u64 == context["count"].as_u64().unwrap_or(0)
                && target["keep"].is_object()
                && target["group"].is_null()
                && ["create_profiles", "reference_diffs", "batch_split", "group"]
                    .iter()
                    .all(|k| plan[*k].is_null())
                && members.iter().all(|p| {
                    p["create"] == false
                        && p["role"] == "member"
                        && p["availability"] == "idle"
                        && p["appointments"] == 0
                        && entries(&context["candidates"])
                            .iter()
                            .any(|c| c["id"] == p["id"] && c["availability"] == "idle")
                })
        }
        _ => false,
    })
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
            // All routes share the same durable pre-send fence.
            delegation::sent(tx, r, attempt)?;
            charge(tx, r)?;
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
            let attempt = delegation::reserve_manager(tx, r)?;
            register(
                tx,
                id,
                "manager_dispatch",
                &json!({"kind":"manager_dispatch","agent":e["manager"]["agent"],"epoch":e["manager"]["epoch"],
                    "operation":id,"attempt":attempt,"review_id":r["review_id"]}),
            )?;
            return Ok(ControlOutcome::plain(
                json!({"manager_job":{"attempt":attempt,"context":e["context"],"version":e["manager"]["version"]}}),
            ));
        };
        if !reserved
            || sent.is_none()
            || result["operation"] != id
            || result["review_id"] != r["review_id"]
            || result["revision"] != r["revision"]
            || (r["decision"]["decision"] == "manager_advice" && !r["decision"]["call"].is_number())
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
    if plan["target"]["instance"] != e["target"]["instance"]
        || plan["target"]["project"] != e["target"]["project"]
    {
        return conflict("manager_project_changed");
    }
    if intent::turn_holds_execution(next.turn)
        && plan_envelope(&next, &plan)["cost_bound"]["paid_runs"] == true
    {
        return conflict("execution_on_hold");
    }
    let kind = if managed {
        "manager_advice"
    } else {
        "secretary_selection"
    };
    let receipt = json!({"kind":kind,"project":e["target"]["project"],"instance":e["target"]["instance"],
        "version":e["target"]["version"],"agent":e["manager"]["agent"],"epoch":e["manager"]["epoch"]});
    register(tx, id, kind, &receipt)?;
    plan["coordination"] =
        json!({"request":id,"source":e["binding"]["source"],"binding":e["binding"]});
    if r["decision"]["decision"] == "manager_advice" {
        plan["coordination"]["mandate"] = r["decision"].clone();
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
            "chat_staffing" => staffing::apply(tx, &child, req)?,
            "chat_goal" => goal::apply(tx, &child, req)?,
            "chat_order" => order::apply(tx, &child, req)?,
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
