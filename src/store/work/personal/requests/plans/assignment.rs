//! Resolve one concrete appointment or runtime batch. An appointment never
//! inherits engineering permissions from a chat profile. Saving a new profile
//! and scheduling its assignments share a transaction and one user decision.
use super::*;
mod runtime;

pub(super) fn roster(db: &Connection, board: Option<&Board>) -> Result<Vec<Value>> {
    let mut people = Vec::new();
    let secret = secretary_id(db)?;
    let manager = director::appointment(db)?;
    let mut stmt =
        db.prepare("SELECT agent,identity,display_name FROM contact_directory ORDER BY agent")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        if id == "0" || id == secret || board.is_some_and(|b| !b.seats.contains_key(&id)) {
            continue;
        }
        let role = match board {
            Some(b) if b.leader(&id) => "leader",
            Some(_) => "member",
            None if manager["agent"] == id => "manager",
            None => "person",
        };
        people.push(json!({"id":id,"identity":row.get::<_,String>(1)?,"name":row.get::<_,String>(2)?,"role":role,
            "appointment":board.and_then(|b|b.appointments.get(&id))}));
    }
    Ok(people)
}

fn named(p: &Value, s: &str) -> bool {
    let trimmed = s.trim();
    p["identity"].as_str() == Some(trimmed)
        || p["id"] == trimmed.trim_start_matches('#')
        || p["name"]
            .as_str()
            .is_some_and(|name| people::fold(name) == people::fold(trimmed))
}

pub(super) fn select_for_turn(
    db: &Connection,
    turn: &Value,
    rows: &[Value],
    name: &str,
    project_scope: Option<(&str, &str)>,
) -> PlanCheck<(Value, Option<Value>)> {
    let trimmed = name.trim();
    let recent_refs = turn["recent_references"]["people"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let saved_digests = turn["reference_name_digests"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();

    let build_diff = |ref_entry: &Value, live: &Value| -> Option<Value> {
        if ref_entry["renamed"] == true
            || ref_entry["identity_replaced"] == true
            || ref_entry["left_project"] == true
            || ref_entry["appointment_changed"] == true
        {
            Some(json!({
                "id": live["id"],
                "identity": live["identity"],
                "current_name": live["name"],
                "renamed": ref_entry["renamed"] == true,
                "identity_replaced": ref_entry["identity_replaced"] == true,
                "left_project": ref_entry["left_project"] == true,
                "appointment_changed": ref_entry["appointment_changed"] == true,
            }))
        } else {
            None
        }
    };

    if let Some(ord) = crate::store::work::personal::parse_display_ordinal(trimmed) {
        if recent_refs.is_empty() {
            return Ok(Err(Preview::Unavailable("no_displayed_person_reference")));
        }
        let Some(ref_entry) = recent_refs
            .iter()
            .find(|r| r["ordinal"].as_u64() == Some(ord as u64) && r["mentioned"] == true)
        else {
            return Ok(Err(Preview::Unavailable("ordinal_not_displayed")));
        };
        if ref_entry["ambiguous_order"] == true {
            let found: Vec<&Value> = recent_refs
                .iter()
                .filter(|r| r["ambiguous_order"] == true)
                .filter_map(|r| {
                    let ident = r["identity"].as_str()?;
                    rows.iter().find(|p| p["identity"].as_str() == Some(ident))
                })
                .collect();
            if found.len() > 1 {
                return Ok(Err(clarify(
                    "Which person? · 请选择同名人员",
                    found
                        .iter()
                        .map(|p| {
                            format!(
                                "{} #{} · {}",
                                p["name"].as_str().unwrap_or_default(),
                                p["id"].as_str().unwrap_or_default(),
                                p["role"].as_str().unwrap_or_default()
                            )
                        })
                        .collect(),
                )?));
            }
            return Ok(Err(Preview::Unavailable("ambiguous_displayed_person")));
        }
        let want_ident = ref_entry["identity"].as_str().unwrap_or_default();
        if let Some(p) = rows
            .iter()
            .find(|p| p["identity"].as_str() == Some(want_ident))
        {
            let diff = build_diff(ref_entry, p);
            return Ok(Ok((p.clone(), diff)));
        }
        let still_exists: bool = !want_ident.is_empty()
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM person_profiles WHERE identity=?1)",
                [want_ident],
                |r| r.get(0),
            )?;
        if still_exists && project_scope.is_some() {
            return Ok(Err(Preview::Unavailable("person_left_project")));
        }
        return Ok(Err(Preview::Unavailable("person_identity_changed")));
    }

    let mut found = rows
        .iter()
        .filter(|p| named(p, trimmed))
        .collect::<Vec<_>>();
    // Guard against homonym re-hire ("同名重聘"): if a single person on the project
    // matched by bare name, check whether recent_references had a displayed person
    // with that exact name digest whose immutable identity is DIFFERENT and left!
    if found.len() == 1
        && trimmed != found[0]["id"].as_str().unwrap_or_default()
        && trimmed.trim_start_matches('#') != found[0]["id"].as_str().unwrap_or_default()
        && Some(trimmed) != found[0]["identity"].as_str()
    {
        let want_digest = sha256_hex(&people::fold(trimmed));
        let departed_homonym = saved_digests.iter().any(|d| {
            d["name_digest"].as_str() == Some(want_digest.as_str())
                && d["identity"] != found[0]["identity"]
                && recent_refs.iter().any(|r| {
                    r["identity"] == d["identity"]
                        && (r["left_project"] == true || r["identity_replaced"] == true)
                })
        });
        if departed_homonym {
            return Ok(Err(Preview::Unavailable(
                "person_left_project_homonym_rehired",
            )));
        }
    }

    if found.is_empty() {
        // Check if an explicit identity/id existed in recent_references or org directory
        // and simply left the project, or if `trimmed` was the pre-rename display name!
        let bare = trimmed.trim_start_matches('#');
        if project_scope.is_some() {
            let exists_in_org: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM person_profiles WHERE identity=?1 OR agent=?2)",
                params![trimmed, bare],
                |r| r.get(0),
            )?;
            if exists_in_org {
                return Ok(Err(Preview::Unavailable("person_left_project")));
            }
        }
        let want_digest = sha256_hex(&people::fold(trimmed));
        let renamed_idents: Vec<&str> = saved_digests
            .iter()
            .filter(|d| d["name_digest"].as_str() == Some(want_digest.as_str()))
            .filter_map(|d| d["identity"].as_str())
            .collect();
        if !renamed_idents.is_empty() {
            found = rows
                .iter()
                .filter(|p| {
                    p["identity"]
                        .as_str()
                        .is_some_and(|id| renamed_idents.contains(&id))
                })
                .collect();
            if found.is_empty() && project_scope.is_some() {
                return Ok(Err(Preview::Unavailable("person_left_project")));
            }
        }
    }

    match found.as_slice() {
        [p] => {
            let diff = recent_refs
                .iter()
                .find(|r| r["identity"] == p["identity"] || r["id"] == p["id"])
                .and_then(|r| build_diff(r, p));
            Ok(Ok(((*p).clone(), diff)))
        }
        [] => Ok(Err(Preview::Unavailable("person_not_found"))),
        _ => Ok(Err(clarify(
            "Which person? · 请选择同名人员",
            found
                .iter()
                .map(|p| {
                    format!(
                        "{} #{} · {}",
                        p["name"].as_str().unwrap_or_default(),
                        p["id"].as_str().unwrap_or_default(),
                        p["role"].as_str().unwrap_or_default()
                    )
                })
                .collect(),
        )?)),
    }
}

fn manager(call: &Call<'_>) -> Result<Preview> {
    let db = call.db;
    let a = call.args;
    let old = director::appointment(db)?;
    let mut req = json!({"action":a["action"],"epoch":old["epoch"]});
    let directory = roster(db, None)?;
    let current = directory.iter().find(|p| p["id"] == old["agent"]);
    let mut ref_diff = None;
    let who = if a["action"] == "dismiss" {
        models::check_fields(a, &["action", "person"])?;
        let Some(person) = current else {
            return Ok(Preview::Unavailable("no_manager"));
        };
        if let Some(sel) = a.get("person").and_then(Value::as_str) {
            match select_for_turn(db, call.turn, &directory, sel, None)? {
                Ok((picked, diff)) if picked["identity"] == person["identity"] => {
                    ref_diff = diff;
                }
                _ => return Ok(Preview::Unavailable("appointment_changed")),
            }
        }
        Value::Null
    } else {
        models::check_fields(
            a,
            &[
                "action",
                "person",
                "projects",
                "days",
                "until",
                "level",
                "contact",
                "watch",
                "meeting_technical",
                "advice_calls",
                "advice_per_matter",
                "delegation",
            ],
        )?;
        let (person, diff) =
            match select_for_turn(db, call.turn, &directory, field(a, "person")?, None)? {
                Ok(pair) => pair,
                Err(p) => return Ok(p),
            };
        ref_diff = diff;
        let renewal = old["agent"] == person["id"]
            && old["policy"]["expires_ms"]
                .as_i64()
                .is_some_and(|v| v > now_ms());
        let policy = &old["policy"];
        let expires = match (a.get("days"), a.get("until")) {
            (Some(n), None) => {
                let count = integer(Some(n), 1, 3650, "invalid_expiry")?;
                call.turn["created_ms"]
                    .as_i64()
                    .ok_or_else(|| Error::Request("missing_start_time".into()))?
                    + count * 86_400_000
            }
            (None, Some(_)) => {
                let day = field(a, "until")?;
                let expiry:Option<i64>=db.query_row("SELECT CASE WHEN length(?1)=10 AND date(?1,'+0 days')=?1 THEN unixepoch(?1||' 23:59:59','utc')*1000 END",[day],|row|row.get(0))?;
                expiry.ok_or_else(|| Error::Request("invalid_expiry".into()))?
            }
            (None, None) if renewal => policy["expires_ms"].as_i64().unwrap_or_default(),
            (None, None) => {
                return clarify(
                    "Term? · 请选择总经理任期",
                    vec![
                        "7 days · 7 天".into(),
                        "30 days · 30 天".into(),
                        "90 days · 90 天".into(),
                    ],
                )
            }
            _ => return invalid("ambiguous_expiry"),
        };
        req["expires_ms"] = json!(expires);
        req["agent"] = person["id"].clone();
        if let Some(projects) = a.get("projects") {
            let list = projects
                .as_array()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::Request("projects_required".into()))?;
            if list.len() > 32 {
                return invalid("narrow_project_reference");
            }
            req["projects"] = projects.clone();
        } else if renewal {
            let Some(projects) = policy["projects"].as_object() else {
                return invalid("projects_required");
            };
            for (project, instance) in projects {
                if *instance != knowledge::uid(db, project)? {
                    return conflict("stale_project_instance");
                }
            }
            req["projects"] = json!(projects.keys().collect::<Vec<_>>());
        } else {
            return Ok(Preview::Unavailable("projects_required"));
        }
        for k in [
            "level",
            "watch",
            "contact",
            "meeting_technical",
            "delegation",
        ] {
            if let Some(value) = a.get(k).or_else(|| policy.get(k).filter(|_| renewal)) {
                req[k] = value.clone()
            }
        }
        // Only a fresh, visibly reviewed appointment offers a new allowance.
        // Changing scope or renewing a term must not silently refill it.
        if a.get("advice_calls").is_some() || a.get("advice_per_matter").is_some() {
            for key in ["advice_calls", "advice_per_matter"] {
                if let Some(v) = a.get(key) {
                    req[key] = v.clone();
                }
            }
        } else if !renewal && req["level"] != 0 {
            req["advice_per_matter"] = json!(true);
        }
        if req["level"] != 3 && a.get("delegation").is_some() {
            return invalid("unexpected_delegation");
        }
        if req["level"] == 3 && a.get("delegation").is_none() {
            return invalid("explicit_delegation_required");
        }
        person
    };
    let (agent, policy) = Store::manager_policy(db, &req, &old)?;
    if agent.is_some()
        && !entries(&req["projects"]).iter().all(|project| {
            project
                .as_str()
                .is_some_and(|s| policy["projects"][s].is_string())
        })
    {
        return conflict("stale_project_instance");
    }
    let mut revoked = db.prepare(
        "SELECT count(*) FROM director_entries WHERE author!='secretary' AND status='pending'",
    )?;
    let revoked = revoked.query_row([], |r| r.get::<_, i64>(0))?;
    let mut plan_obj = json!({"kind":"assignment","action":a["action"],"person":who,
        "before":old,"current":current,"policy":policy,"revoked":revoked});
    if let Some(d) = ref_diff {
        plan_obj["reference_diff"] = d;
    }
    Ok(Preview::Plan(plan_obj))
}

fn sanitize_outcome(raw: &str) -> String {
    prompt_text(raw)
        .unwrap_or_else(|_| "[withheld]".into())
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect()
}

fn enrich_handover(b: &Board, items: &Value) -> Vec<Value> {
    entries(items)
        .iter()
        .map(|task| {
            let mut t = task.clone();
            if let Some(oid) = t["id"].as_str() {
                if let Ok(idx) = b.index(oid) {
                    t["outcome"] = json!(sanitize_outcome(&b.orders[idx].outcome));
                }
            }
            t
        })
        .collect()
}

pub(super) fn resident_roster(db: &Connection, p: &ProjectRecord) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let secret = secretary_id(db)?;
    let mut stmt =
        db.prepare("SELECT identity,display_name FROM contact_directory WHERE agent=?1")?;
    for m in &p.members {
        if m.agent_id == "0" || m.agent_id == secret {
            continue;
        }
        let Some((identity, display_name)): Option<(String, String)> = stmt
            .query_row([&m.agent_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
        else {
            continue;
        };
        let is_lead = p.leader_id.as_deref() == Some(m.agent_id.as_str()) || m.is_leader;
        out.push(json!({
            "id": m.agent_id,
            "identity": identity,
            "name": display_name,
            "role": if is_lead { "leader" } else { "member" },
            "resident_role": m.role,
            "harness": m.harness,
            "model": m.model,
            "lifecycle_status": m.lifecycle_status,
        }));
    }
    Ok(out)
}

fn strip_source_refs(v: &mut Value, env: &Value) {
    match v {
        Value::Object(map) => {
            if map.contains_key("source_ref") {
                let alias = staffing::alias(env, &Value::Object(map.clone()))
                    .map(Value::from)
                    .unwrap_or(Value::Null);
                map.remove("source_ref");
                if !alias.is_null() {
                    map.entry("account".to_owned()).or_insert(alias);
                }
            }
            for child in map.values_mut() {
                strip_source_refs(child, env);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                strip_source_refs(item, env);
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_delegation_pool_entry(
    db: &Connection,
    env: &Value,
    uid: &str,
    person: &Value,
    explicit_profile: Option<&str>,
    explicit_harness: Option<&str>,
    models_dir: &Value,
    installed: &[&str],
) -> Result<std::result::Result<Value, Preview>> {
    let pid = field(person, "id")?;
    let profiles = entries(&models_dir["profiles"]);
    let defaults = entries(&models_dir["defaults"]);

    if let Some(want_prof) = explicit_profile {
        let needle = people::fold(want_prof.trim());
        let matches: Vec<&Value> = profiles
            .iter()
            .filter(|pr| {
                pr["disabled"] != true
                    && (pr["profile_id"].as_str() == Some(want_prof.trim())
                        || pr["name"]
                            .as_str()
                            .is_some_and(|n| people::fold(n) == needle))
            })
            .collect();
        let chosen = match matches.as_slice() {
            [one] => *one,
            [] => return Ok(Err(Preview::Unavailable("profile_not_found"))),
            _ => return Ok(Err(Preview::Unavailable("ambiguous_model_profile"))),
        };
        let h = field(chosen, "harness")?;
        if let Some(want_h) = explicit_harness {
            if want_h != h {
                return Ok(Err(Preview::Unavailable("profile_harness_mismatch")));
            }
        }
        if !installed.is_empty() && !installed.contains(&h) {
            return Ok(Err(Preview::Unavailable("harness_not_installed")));
        }
        return Ok(Ok(json!({
            "agent": pid,
            "harness": h,
            "profile_id": chosen["profile_id"],
            "revision": chosen["revision"],
        })));
    }

    // Try person binding -> project member default -> global default -> first compatible profile -> native installed harness.
    if let Ok(contact) = address::person(db, pid) {
        if let Ok((view, _)) = crate::store::work::personal::profile::selected(db, &contact.address)
        {
            if view["origin"] == "person" && view["binding"].is_object() {
                match models::Binding::from_request(&view["binding"])?.resolve(db) {
                    Ok(seat) => {
                        let seat_val = json!(seat);
                        if explicit_harness.is_none_or(|wh| wh == seat.harness)
                            && (installed.is_empty() || installed.contains(&seat.harness.as_str()))
                            && (seat.source_ref.is_none()
                                || staffing::alias(env, &seat_val).is_some())
                        {
                            return Ok(Ok(json!({
                                "agent": pid,
                                "harness": seat.harness,
                                "profile_id": view["binding"]["profile_id"],
                                "revision": view["binding"]["revision"],
                            })));
                        }
                    }
                    Err(e @ Error::Storage(_)) => return Err(e),
                    Err(_) => {}
                }
            }
        }
    }

    let harness_order: Vec<Option<&str>> = if let Some(wh) = explicit_harness {
        vec![Some(wh)]
    } else if !installed.is_empty() {
        installed.iter().copied().map(Some).collect()
    } else {
        vec![None]
    };
    for project_tier in [true, false] {
        for want_h in &harness_order {
            for def in defaults {
                let matches_tier = if project_tier {
                    def["instance"].as_str() == Some(uid) && def["role"].as_str() == Some("member")
                } else {
                    def["instance"].as_str().unwrap_or("").is_empty()
                        && def["role"].as_str().unwrap_or("").is_empty()
                };
                if !matches_tier {
                    continue;
                }
                if let Some(wh) = want_h {
                    if def["harness"].as_str() != Some(*wh) {
                        continue;
                    }
                }
                if !def["profile_id"].is_string() || !def["revision"].is_i64() {
                    continue;
                }
                let binding = json!({
                    "profile_id": def["profile_id"],
                    "revision": def["revision"],
                });
                let seat = match models::Binding::from_request(&binding)?.resolve(db) {
                    Ok(s) => s,
                    Err(e @ Error::Storage(_)) => return Err(e),
                    Err(_) => continue,
                };
                let seat_val = json!(seat);
                if explicit_harness.is_some_and(|wh| wh != seat.harness) {
                    continue;
                }
                if !installed.is_empty() && !installed.contains(&seat.harness.as_str()) {
                    continue;
                }
                if seat.source_ref.is_some() && staffing::alias(env, &seat_val).is_none() {
                    continue;
                }
                return Ok(Ok(json!({
                    "agent": pid,
                    "harness": seat.harness,
                    "profile_id": def["profile_id"],
                    "revision": def["revision"],
                })));
            }
        }
    }

    if let Some(pr) = profiles.iter().find(|pr| {
        let h = pr["harness"].as_str().unwrap_or_default();
        pr["disabled"] != true
            && explicit_harness.is_none_or(|wh| wh == h)
            && (installed.is_empty() || installed.contains(&h))
    }) {
        return Ok(Ok(json!({
            "agent": pid,
            "harness": pr["harness"],
            "profile_id": pr["profile_id"],
            "revision": pr["revision"],
        })));
    }

    let chosen_h = if let Some(wh) = explicit_harness {
        if !installed.is_empty() && !installed.contains(&wh) {
            return Ok(Err(Preview::Unavailable("harness_not_installed")));
        }
        wh
    } else if let Some(&first) = installed.first() {
        first
    } else {
        let _ = env;
        return Ok(Err(Preview::Unavailable("harness_not_installed")));
    };
    Ok(Ok(json!({
        "agent": pid,
        "harness": chosen_h,
    })))
}

fn preview_staffing_delegation(
    call: &Call<'_>,
    env: &Value,
    p: &ProjectRecord,
    b: &Board,
    mut target: Value,
) -> Result<Preview> {
    let db = call.db;
    let a = call.args;
    let action = field(a, "action")?;
    let name = field(&target, "project")?.to_owned();
    let uid = field(&target, "instance")?.to_owned();
    let installed: Vec<&str> = entries(&env["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    target["status"] = json!(p.status);
    target["version"] = json!(b.version);
    target["automatic"] = json!(b.automatic);
    target["grant"] = grants::Gate::load(db, &name, b)?
        .summary()
        .unwrap_or_default();

    let map_staffing_err = |e: Error| -> Result<Preview> {
        match e.code() {
            "delegation_not_active" => Ok(Preview::Unavailable("delegation_not_active")),
            "stop_staffing_delegation_first" => {
                Ok(Preview::Unavailable("stop_staffing_delegation_first"))
            }
            "manager_not_authorized" => Ok(Preview::Unavailable("manager_not_authorized")),
            "missing_leader" => Ok(Preview::Unavailable("missing_leader")),
            "invalid_delegation_expiry" => Ok(Preview::Unavailable("invalid_delegation_expiry")),
            "invalid_delegation_pool" => Ok(Preview::Unavailable("invalid_delegation_pool")),
            "invalid_delegation_capacity" => {
                Ok(Preview::Unavailable("invalid_delegation_capacity"))
            }
            "invalid_delegation_budget" => Ok(Preview::Unavailable("invalid_delegation_budget")),
            "invalid_delegation_role" => Ok(Preview::Unavailable("invalid_delegation_role")),
            "only_idle_workers_may_be_delegated" | "staffing_person_unavailable" => {
                Ok(Preview::Unavailable("only_idle_workers_may_be_delegated"))
            }
            "staffing_requires_active_on_demand_project" => Ok(Preview::Unavailable(
                "staffing_requires_active_on_demand_project",
            )),
            "staffing_need_not_open" | "staffing_need_not_found" => {
                Ok(Preview::Unavailable("no_open_staffing_shortage"))
            }
            "migration_paused" => Ok(Preview::Unavailable("migration_paused")),
            _ => Err(e),
        }
    };

    match action {
        "staffing_delegate" => {
            models::check_fields(
                a,
                &[
                    "action",
                    "project",
                    "people",
                    "roles",
                    "max_people",
                    "max_calls",
                    "minutes",
                    "days",
                    "until",
                    "harness",
                    "profile",
                ],
            )?;
            if p.status != "active" || !p.members.is_empty() || migration_pending(db, &name)? {
                return Ok(Preview::Unavailable(
                    "staffing_requires_active_on_demand_project",
                ));
            }
            if !b.enabled || b.leader.is_none() {
                return Ok(Preview::Unavailable("missing_leader"));
            }
            let mgr = director::appointment(db)?;
            let mgr_agent = match mgr["agent"].as_str() {
                Some(id) => id.to_owned(),
                None => return Ok(Preview::Unavailable("manager_not_authorized")),
            };
            let mgr_epoch = mgr["epoch"].as_i64().unwrap_or(0);
            let mgr_expires = mgr["policy"]["expires_ms"].as_i64().unwrap_or(0);
            let mgr_level = mgr["policy"]["level"].as_i64().unwrap_or(0);
            if mgr_expires <= now_ms()
                || mgr["policy"]["projects"][&name].as_str() != Some(uid.as_str())
                || mgr_level < 1
            {
                return Ok(Preview::Unavailable("manager_not_authorized"));
            }

            let base_ms = call.turn["created_ms"]
                .as_i64()
                .ok_or_else(|| Error::Request("missing_start_time".into()))?;
            let term_specs = usize::from(a.get("minutes").is_some_and(|v| !v.is_null()))
                + usize::from(a.get("days").is_some_and(|v| !v.is_null()))
                + usize::from(a.get("until").is_some_and(|v| !v.is_null()));
            if term_specs > 1 {
                return invalid("ambiguous_expiry");
            }
            let deadline_ms = if let Some(mins) = a.get("minutes").filter(|v| !v.is_null()) {
                let m = integer(Some(mins), 1, 525_600, "invalid_delegation_expiry")?;
                base_ms.saturating_add(m * 60_000)
            } else if let Some(days) = a.get("days").filter(|v| !v.is_null()) {
                let d = integer(Some(days), 1, 3650, "invalid_delegation_expiry")?;
                base_ms.saturating_add(d * 86_400_000)
            } else if a.get("until").is_some_and(|v| !v.is_null()) {
                let day = field(a, "until")?;
                let expiry: Option<i64> = db.query_row(
                    "SELECT CASE WHEN length(?1)=10 AND date(?1,'+0 days')=?1 THEN unixepoch(?1||' 23:59:59','utc')*1000 END",
                    [day],
                    |row| row.get(0),
                )?;
                expiry.ok_or_else(|| Error::Request("invalid_delegation_expiry".into()))?
            } else {
                base_ms.saturating_add(60 * 60_000).min(mgr_expires)
            };
            if deadline_ms <= now_ms() || deadline_ms > mgr_expires {
                return Ok(Preview::Unavailable("invalid_delegation_expiry"));
            }

            let raw_people = a
                .get("people")
                .and_then(Value::as_array)
                .filter(|arr| !arr.is_empty() && arr.len() <= 64)
                .ok_or_else(|| Error::Request("invalid_delegation_pool".into()))?;
            let directory = roster(db, None)?;
            let models_dir = models::list(db, models::version(db)?)?;
            let explicit_prof = a
                .get("profile")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "profile"))
                .transpose()?;
            let explicit_h = a
                .get("harness")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "harness"))
                .transpose()?;
            let mut seen_ids = BTreeSet::new();
            let mut pool_reqs = Vec::with_capacity(raw_people.len());
            let mut selected_people = Vec::with_capacity(raw_people.len());
            let mut ref_diffs = Vec::new();
            for item in raw_people {
                let sel = item
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| Error::Request("invalid_delegation_pool".into()))?;
                let (person, diff) = match select_for_turn(db, call.turn, &directory, sel, None)? {
                    Ok(pair) => pair,
                    Err(stop) => return Ok(stop),
                };
                let pid = field(&person, "id")?.to_owned();
                if !seen_ids.insert(pid.clone()) {
                    return invalid("duplicate_agent");
                }
                if b.seats.contains_key(&pid) || pid == mgr_agent {
                    return Ok(Preview::Unavailable("only_idle_workers_may_be_delegated"));
                }
                if let Some(d) = diff {
                    ref_diffs.push(d);
                }
                let entry = match resolve_delegation_pool_entry(
                    db,
                    env,
                    &uid,
                    &person,
                    explicit_prof,
                    explicit_h,
                    &models_dir,
                    &installed,
                )? {
                    Ok(v) => v,
                    Err(stop) => return Ok(stop),
                };
                pool_reqs.push(entry);
                selected_people.push(person);
            }

            let roles: Vec<String> = match a.get("roles").filter(|v| !v.is_null()) {
                Some(v) => {
                    let arr = v
                        .as_array()
                        .filter(|l| !l.is_empty() && l.len() <= 8)
                        .ok_or_else(|| Error::Request("invalid_delegation_role".into()))?;
                    let mut out = Vec::with_capacity(arr.len());
                    for r in arr {
                        let rs = r
                            .as_str()
                            .ok_or_else(|| Error::Request("invalid_delegation_role".into()))?
                            .trim();
                        if !matches!(
                            rs,
                            "member" | "developer" | "reviewer" | "tester" | "documentation"
                        ) {
                            return invalid("invalid_delegation_role");
                        }
                        if !out.iter().any(|x| x == rs) {
                            out.push(rs.to_owned());
                        }
                    }
                    out
                }
                None => vec!["member".to_owned()],
            };

            let max_people = match a.get("max_people").filter(|v| !v.is_null()) {
                Some(v) => integer(
                    Some(v),
                    1,
                    pool_reqs.len() as i64,
                    "invalid_delegation_capacity",
                )?,
                None => pool_reqs.len() as i64,
            };
            let max_calls = match a.get("max_calls").filter(|v| !v.is_null()) {
                Some(v) => integer(Some(v), 1, 1024, "invalid_delegation_budget")?,
                None => (max_people * 2).clamp(1, 16),
            };

            let plan = json!({
                "kind": "delegate",
                "agent": mgr_agent,
                "epoch": mgr_epoch,
                "roles": roles,
                "pool": pool_reqs,
                "max_people": max_people,
                "max_calls": max_calls,
                "deadline_ms": deadline_ms,
            });
            let preview_out = match dry_run(db, || {
                secretary::staffing_preview_conn(
                    db,
                    &json!({
                        "action": "staffing",
                        "input": {
                            "action": "staffing",
                            "step": "preview",
                            "project": name,
                            "expected_instance": uid,
                            "plan": plan,
                        },
                        "installed": env["installed"],
                    }),
                )
            }) {
                Ok(out) => out,
                Err(e) => return map_staffing_err(e),
            };
            let review_id = field(&preview_out, "review_id")?.to_owned();
            let mut clean_preview = preview_out;
            strip_source_refs(&mut clean_preview, env);
            let mgr_person = directory
                .into_iter()
                .find(|p| p["id"].as_str() == Some(mgr_agent.as_str()))
                .unwrap_or_else(|| json!({"id": mgr_agent}));

            let mut plan_obj = json!({
                "kind": "assignment",
                "action": "staffing_delegate",
                "target": target,
                "person": mgr_person,
                "people": selected_people,
                "delegation_plan": plan,
                "staffing_review_id": review_id,
                "delegation": {
                    "manager": mgr_agent,
                    "epoch": mgr_epoch,
                    "leader": clean_preview["leader"],
                    "roles": clean_preview["roles"],
                    "pool": clean_preview["pool"],
                    "max_people": max_people,
                    "max_calls": max_calls,
                    "deadline_ms": deadline_ms,
                    "policy_version": clean_preview["policy_version"],
                },
                "execution_impact": {
                    "may_trigger_paid_runs": true,
                },
            });
            if !ref_diffs.is_empty() {
                plan_obj["reference_diffs"] = json!(ref_diffs);
            }
            Ok(Preview::Plan(plan_obj))
        }

        "staffing_delegate_stop" => {
            models::check_fields(a, &["action", "project", "delegation_id"])?;
            let ledger = dry_run(db, || {
                secretary::staffing_preview_conn(
                    db,
                    &json!({
                        "action": "staffing",
                        "input": {
                            "action": "staffing",
                            "step": "delegations",
                            "project": name,
                            "expected_instance": uid,
                        },
                    }),
                )
            })?;
            let active = &ledger["active"];
            if !active.is_object() {
                return Ok(Preview::Unavailable("delegation_not_active"));
            }
            let del_id = field(active, "delegation_id")?.to_owned();
            if let Some(want_id) = a
                .get("delegation_id")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "delegation_id"))
                .transpose()?
            {
                if want_id.trim() != del_id {
                    return Ok(Preview::Unavailable("delegation_not_active"));
                }
            }
            let plan = json!({
                "kind": "delegate.stop",
                "delegation_id": del_id,
            });
            let preview_out = match dry_run(db, || {
                secretary::staffing_preview_conn(
                    db,
                    &json!({
                        "action": "staffing",
                        "input": {
                            "action": "staffing",
                            "step": "preview",
                            "project": name,
                            "expected_instance": uid,
                            "plan": plan,
                        },
                        "installed": env["installed"],
                    }),
                )
            }) {
                Ok(out) => out,
                Err(e) => return map_staffing_err(e),
            };
            let review_id = field(&preview_out, "review_id")?.to_owned();
            let directory = roster(db, None)?;
            let mgr_id = preview_out["agent"].as_str().unwrap_or_default();
            let mgr_person = directory
                .into_iter()
                .find(|p| p["id"].as_str() == Some(mgr_id))
                .unwrap_or_else(|| json!({"id": mgr_id}));
            Ok(Preview::Plan(json!({
                "kind": "assignment",
                "action": "staffing_delegate_stop",
                "target": target,
                "person": mgr_person,
                "delegation_plan": plan,
                "staffing_review_id": review_id,
                "delegation": {
                    "delegation_id": del_id,
                    "manager": preview_out["agent"],
                    "epoch": preview_out["epoch"],
                    "calls_used": preview_out["calls_used"],
                    "people_used": preview_out["people_used"],
                    "added": preview_out["added"],
                },
                "execution_impact": {
                    "may_trigger_paid_runs": false,
                },
            })))
        }

        "shortage_decline" => {
            models::check_fields(a, &["action", "project", "need_id"])?;
            if p.status != "active" || !p.members.is_empty() || migration_pending(db, &name)? {
                return Ok(Preview::Unavailable(
                    "staffing_requires_active_on_demand_project",
                ));
            }
            // list returns the project's open and partially filled needs. The
            // public record uses id, while the action and staffing plan use need_id.
            let open_needs = shortages::list(db, &uid)?;
            let chosen_need = if let Some(want_id) = a
                .get("need_id")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "need_id"))
                .transpose()?
            {
                let trimmed = want_id.trim();
                match open_needs
                    .iter()
                    .find(|n| n["id"].as_str() == Some(trimmed))
                {
                    Some(n) => n,
                    None => return Ok(Preview::Unavailable("no_open_staffing_shortage")),
                }
            } else {
                match open_needs.as_slice() {
                    [] => return Ok(Preview::Unavailable("no_open_staffing_shortage")),
                    [one] => one,
                    many => {
                        return clarify(
                            "Which staffing request? · 请选择要驳回的增员请求",
                            many.iter()
                                .map(|n| {
                                    format!(
                                        "{} · {} ×{}",
                                        n["id"].as_str().unwrap_or_default(),
                                        n["role"].as_str().unwrap_or("member"),
                                        n["remaining"].as_u64().unwrap_or(1)
                                    )
                                })
                                .collect(),
                        );
                    }
                }
            };
            let need_id = field(chosen_need, "id")?.to_owned();
            let plan = json!({
                "kind": "decline",
                "need_id": need_id,
            });
            let preview_out = match dry_run(db, || {
                secretary::staffing_preview_conn(
                    db,
                    &json!({
                        "action": "staffing",
                        "input": {
                            "action": "staffing",
                            "step": "preview",
                            "project": name,
                            "expected_instance": uid,
                            "plan": plan,
                        },
                        "installed": env["installed"],
                    }),
                )
            }) {
                Ok(out) => out,
                Err(e) => return map_staffing_err(e),
            };
            let review_id = field(&preview_out, "review_id")?.to_owned();
            Ok(Preview::Plan(json!({
                "kind": "assignment",
                "action": "shortage_decline",
                "target": target,
                "delegation_plan": plan,
                "staffing_review_id": review_id,
                "shortage": {
                    "need_id": need_id,
                    "role": preview_out["need"]["role"],
                    "remaining": preview_out["need"]["remaining"],
                    "goal": preview_out["need"]["goal"],
                    "leader": preview_out["leader"],
                },
                "execution_impact": {
                    "may_trigger_paid_runs": preview_out["may_start"] == true,
                },
            })))
        }

        _ => invalid("invalid_assignment"),
    }
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let a = call.args;
    let action = field(a, "action")?;
    if matches!(action, "appoint" | "dismiss") {
        return manager(call);
    }
    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        return clarify(
            "Which project? · 请选择项目",
            refs.iter()
                .map(|r| field(r, "project").map(str::to_owned))
                .collect::<Result<_>>()?,
        );
    }
    let Some(mut target) = refs.pop() else {
        return Ok(Preview::Unavailable("project_not_found"));
    };
    let db = call.db;
    let name = field(&target, "project")?.to_owned();
    let uid_check = field(&target, "instance")?.to_owned();
    if prior["state"] == "executing"
        && prior["effect"]["target"]["instance"].is_string()
        && prior["effect"]["target"]["instance"].as_str() != Some(uid_check.as_str())
    {
        return conflict("stale_project_instance");
    }
    let p = Store::query_project(db, &name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut b = Board::load(db, &p)?;

    if matches!(
        action,
        "staffing_delegate" | "staffing_delegate_stop" | "shortage_decline"
    ) {
        return preview_staffing_delegation(call, env, &p, &b, target);
    }

    if action == "leader" && !b.enabled && !p.members.is_empty() {
        if !matches!(p.status.as_str(), "active" | "paused") || migration_pending(db, &name)? {
            return Ok(Preview::Unavailable("requires_work_project"));
        }
        models::check_fields(a, &["action", "project", "person", "transfers"])?;
        if a.get("transfers").is_some_and(|v| !v.is_null()) {
            return invalid("resident_leader_has_no_work_transfers");
        }
        let res_people = resident_roster(db, &p)?;
        let (who, ref_diff) = match select_for_turn(
            db,
            call.turn,
            &res_people,
            field(a, "person")?,
            Some((&name, &uid_check)),
        )? {
            Ok(pair) => pair,
            Err(s) => return Ok(s),
        };
        let id = field(&who, "id")?;
        if p.leader_id.as_deref() == Some(id) {
            return Ok(Preview::Unavailable("already_leader"));
        }
        let agent_rec =
            Store::query_agent(db, id)?.ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
        if matches!(agent_rec.lifecycle_status.as_str(), "degraded" | "failed") {
            return Ok(Preview::Unavailable("agent_degraded"));
        }
        target["status"] = json!(p.status);
        target["version"] = json!(b.version);
        target["automatic"] = json!(false);
        target["resident_mode"] = json!(true);
        let previous = res_people
            .iter()
            .find(|v| Some(v["id"].as_str().unwrap_or_default()) == p.leader_id.as_deref())
            .cloned()
            .unwrap_or(Value::Null);
        let mut plan_obj = json!({
            "kind": "assignment",
            "action": "leader",
            "resident_mode": true,
            "target": target,
            "person": who,
            "current": previous,
            "handover": [],
            "planned_transfers": [],
            "roots": 0,
            "execution_impact": {
                "may_trigger_paid_runs": p.status == "active",
            },
        });
        if let Some(d) = ref_diff {
            plan_obj["reference_diff"] = d;
        }
        return Ok(Preview::Plan(plan_obj));
    }

    if !b.enabled
        || !matches!(p.status.as_str(), "active" | "paused")
        || migration_pending(db, &name)?
    {
        return Ok(Preview::Unavailable("requires_work_project"));
    }
    let people = roster(db, Some(&b))?;
    target["status"] = json!(p.status);
    target["version"] = json!(b.version);
    target["automatic"] = json!(b.automatic);
    target["grant"] = grants::Gate::load(db, &name, &b)?
        .summary()
        .unwrap_or_default();
    match action {
        "leader" => {
            models::check_fields(a, &["action", "project", "person", "transfers"])?;
            let uid = field(&target, "instance")?.to_owned();
            let (who, ref_diff) = match select_for_turn(
                db,
                call.turn,
                &people,
                field(a, "person")?,
                Some((&name, &uid)),
            )? {
                Ok(pair) => pair,
                Err(s) => return Ok(s),
            };
            let id = field(&who, "id")?;
            if b.leader(id) {
                return Ok(Preview::Unavailable("already_leader"));
            }
            let review = b.leadership_preview(id)?;
            if review["active"] == true
                || db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM work_runs WHERE project=? AND ended_ms IS NULL)",
                    [&name],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            let non_leader_candidates = b.seats.keys().filter(|k| k.as_str() != id).count();
            let has_assignable_child = b.orders.iter().any(|o| {
                o.parent.is_some()
                    && o.owner == id
                    && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED" | "SUBMITTED")
            });
            if non_leader_candidates == 0 && has_assignable_child {
                return Ok(Preview::Unavailable("add_member_before_leader_handover"));
            }

            let mut board_transfers = Vec::new();
            let mut planned_transfers = Vec::new();
            let mut ref_diffs = Vec::new();
            if let Some(d) = ref_diff.clone() {
                ref_diffs.push(d);
            }
            if let Some(raw_transfers) = a.get("transfers").filter(|v| !v.is_null()) {
                let list = raw_transfers
                    .as_array()
                    .filter(|l| l.len() <= 64)
                    .ok_or_else(|| Error::Request("invalid_leader_transfers".into()))?;
                let mut seen_orders = BTreeSet::new();
                for entry in list {
                    models::check_fields(entry, &["order", "owner"])?;
                    let order_sel = field(entry, "order")?.trim();
                    if order_sel.is_empty() {
                        return invalid("invalid_leader_transfers");
                    }
                    let child_idx = if let Ok(idx) = b.index(order_sel) {
                        idx
                    } else {
                        let upper = order_sel.to_ascii_uppercase();
                        if let Some((idx, _)) = b
                            .orders
                            .iter()
                            .enumerate()
                            .find(|(_, o)| o.id.eq_ignore_ascii_case(&upper))
                        {
                            idx
                        } else {
                            let folded = people::fold(order_sel);
                            let matched: Vec<usize> = b
                                .orders
                                .iter()
                                .enumerate()
                                .filter(|(_, o)| {
                                    o.parent.is_some()
                                        && o.owner == id
                                        && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                                        && people::fold(&o.outcome).contains(&folded)
                                })
                                .map(|(idx, _)| idx)
                                .collect();
                            match matched.as_slice() {
                                [idx] => *idx,
                                [] => return Ok(Preview::Unavailable("order_not_found")),
                                many => {
                                    return clarify(
                                        "Which subtask to transfer? · 请选择要移交的子工单",
                                        many.iter()
                                            .map(|&idx| {
                                                format!(
                                                    "{} · {}",
                                                    b.orders[idx].id,
                                                    sanitize_outcome(&b.orders[idx].outcome)
                                                )
                                            })
                                            .collect(),
                                    );
                                }
                            }
                        }
                    };
                    let child = &b.orders[child_idx];
                    if child.parent.is_none()
                        || child.owner != id
                        || matches!(child.state.as_str(), "ACCEPTED" | "CANCELLED")
                    {
                        return Ok(Preview::Unavailable(
                            "transfer_order_not_owned_by_new_leader",
                        ));
                    }
                    if !seen_orders.insert(child.id.clone()) {
                        return invalid("duplicate_transfer_order");
                    }
                    if child.state == "SUBMITTED" {
                        return Ok(Preview::Unavailable(
                            "submitted_subtask_requires_user_review",
                        ));
                    }
                    if child.has_bound_verifier() {
                        return Ok(Preview::Unavailable("reissue_verification_required"));
                    }
                    let (owner_person, owner_diff) = match select_for_turn(
                        db,
                        call.turn,
                        &people,
                        field(entry, "owner")?,
                        Some((&name, &uid)),
                    )? {
                        Ok(pair) => pair,
                        Err(s) => return Ok(s),
                    };
                    if let Some(od) = owner_diff {
                        ref_diffs.push(od);
                    }
                    let owner_id = field(&owner_person, "id")?;
                    if owner_id == id {
                        return Ok(Preview::Unavailable("cannot_transfer_subtask_to_leader"));
                    }
                    board_transfers.push(json!({
                        "id": child.id,
                        "owner": owner_id,
                    }));
                    planned_transfers.push(json!({
                        "id": child.id,
                        "version": child.version,
                        "state": child.state,
                        "outcome": sanitize_outcome(&child.outcome),
                        "from": who,
                        "to": owner_person,
                    }));
                }
            }

            let mut dry_req = json!({
                "action": "leader",
                "agent": id,
                "version": b.version,
                "expected_instance": uid,
                "request_id": "chat-preview-leader",
            });
            if !board_transfers.is_empty() {
                dry_req["transfers"] = json!(board_transfers);
            }
            let mut b_preview = b.clone();
            let dry_res = b_preview.apply(&p, "0", &dry_req)?;
            let handover_before = enrich_handover(&b, &review["handover"]);
            let remaining_handover = enrich_handover(&b_preview, &dry_res["handover"]);
            let previous = people.iter().find(|v| v["role"] == "leader");
            let mut plan_obj = json!({
                "kind": "assignment",
                "action": "leader",
                "target": target,
                "person": who,
                "current": previous,
                "handover": handover_before,
                "remaining_handover": remaining_handover,
                "planned_transfers": planned_transfers,
                "board_transfers": board_transfers,
                "roots": b.orders.iter().filter(|o| o.parent.is_none() && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).count(),
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            if ref_diffs.len() > 1 {
                plan_obj["reference_diffs"] = json!(ref_diffs);
            }
            Ok(Preview::Plan(plan_obj))
        }
        "runtime" => runtime::preview(call, env, prior, &p, &mut b, &people, target),
        _ => invalid("invalid_assignment"),
    }
}

pub(super) fn finish(
    tx: &Transaction<'_>,
    r: &Value,
    req: &Value,
) -> Result<Option<ControlOutcome>> {
    if r["tool"] != "chat_assignment" || r["effect"]["resident_mode"] != true {
        return Ok(None);
    }
    let id = field(r, "id")?;
    if let Some(saved) = step(tx, id, "assignment")? {
        return Ok(Some(ControlOutcome::plain(saved)));
    }
    if !req["person_done"].is_object() {
        return Ok(None);
    }
    let done = &req["person_done"];
    if done["request_id"].as_str() != Some(id) || done["action"].as_str() != Some("resident_leader")
    {
        return conflict("person_receipt_mismatch");
    }
    let val = done["result"].clone();
    register(tx, id, "assignment", &val)?;
    Ok(Some(ControlOutcome::plain(val)))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let e = &r["effect"];
    let target = &e["target"];
    let id = field(r, "id")?;
    if let Some(saved) = step(tx, id, "assignment")? {
        return Ok(ControlOutcome::plain(saved));
    }
    let person = e["person"]["id"].as_str();
    let act = field(e, "action")?;

    if act == "leader" && e["resident_mode"] == true {
        return Ok(ControlOutcome::plain(json!({
            "person_job": {
                "request_id": id,
                "action": "resident_leader",
                "project": target["project"],
                "expected_instance": target["instance"],
                "expected_leader": e["current"]["id"],
                "agent_id": field(&e["person"], "id")?,
            }
        })));
    }

    if matches!(
        act,
        "staffing_delegate" | "staffing_delegate_stop" | "shortage_decline"
    ) {
        let proj = field(target, "project")?;
        let uid = field(target, "instance")?;
        let plan = &e["delegation_plan"];
        let want_review = field(e, "staffing_review_id")?;
        let preview = Store::secretary_tx(
            tx,
            &json!({
                "action": "staffing",
                "input": {
                    "action": "staffing",
                    "step": "preview",
                    "project": proj,
                    "expected_instance": uid,
                    "plan": plan,
                },
                "installed": req["platform"]["installed"],
            }),
        )?;
        if preview.value["review_id"].as_str() != Some(want_review) {
            return conflict("stale_staffing_review");
        }
        let mut outcome = Store::secretary_tx(
            tx,
            &json!({
                "action": "staffing",
                "input": {
                    "action": "staffing",
                    "step": "apply",
                    "project": proj,
                    "expected_instance": uid,
                    "request_id": format!("chat-{id}-{act}"),
                    "review_id": want_review,
                    "plan": plan,
                },
                "installed": req["platform"]["installed"],
            }),
        )?;
        outcome.value = json!({
            "kind": "assignment",
            "action": act,
            "agent": person,
            "project": proj,
            "instance": uid,
            "delegation_id": outcome.value["delegation_id"],
            "delegation_state": outcome.value["state"],
            "need_id": e["shortage"]["need_id"],
            "epoch": outcome.value["epoch"],
            "version": outcome.value["version"],
            "expires_ms": outcome.value["deadline_ms"],
            "max_people": outcome.value["max_people"],
            "max_calls": outcome.value["max_calls"],
            "count": entries(&e["people"]).len(),
            "created_profiles": 0,
            "after_run": 0,
        });
        register(tx, id, "assignment", &outcome.value)?;
        return Ok(outcome);
    }

    let mut outcome = match act {
        "appoint" | "dismiss" => {
            let mut change = director::replace_appointment(tx, person, &e["policy"])?;
            change.value = json!({"agent":change.value["agent"],"epoch":change.value["epoch"],"expires_ms":e["policy"]["expires_ms"]});
            change
        }
        "leader" => {
            let mut wreq = json!({
                "action": "leader",
                "agent": person,
                "version": target["version"],
                "expected_instance": target["instance"],
                "request_id": format!("chat-{id}-leader"),
            });
            if !entries(&e["board_transfers"]).is_empty() {
                wreq["transfers"] = e["board_transfers"].clone();
            }
            Store::work_tx(tx, field(target, "project")?, "0", &wreq, None)?
        }
        "runtime" => runtime::apply(tx, id, e, &req["platform"])?,
        _ => return invalid("invalid_assignment"),
    };
    let transferred_count = entries(&e["planned_transfers"]).len();
    outcome.value = json!({
        "kind": "assignment",
        "action": e["action"],
        "agent": person,
        "project": target["project"],
        "count": entries(&e["seats"]).len(),
        "transferred_subtasks": transferred_count,
        "epoch": outcome.value["epoch"],
        "version": outcome.value["version"],
        "expires_ms": outcome.value["expires_ms"],
        "created_profiles": entries(&e["create"]).len(),
        "after_run": entries(&e["seats"]).iter().filter(|s| s["after_run"].is_string()).count(),
    });
    register(tx, id, "assignment", &outcome.value)?;
    Ok(outcome)
}
