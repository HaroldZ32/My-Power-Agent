//! M68 E2 (`O27`–`O28`): Narrow typed domain tool `chat_person` for person
//! display-name updates, leaving an on-demand project seat, and managing
//! resident agent lifecycles (`resident_spawn`, `resident_hire`, `resident_switch`,
//! `resident_fire`, `resident_stop`, `resident_restart`, `resident_kill`).
//!
//! Strictly separates unassigning a person (`leave` / `resident_fire`, which
//! preserves identity and history) from stopping a running resident process
//! (`resident_stop`, which keeps the project assignment and history) and from
//! destructive cleanup of an unassigned idle identity (`resident_kill`).
//! Never accepts caller-supplied `agent_id` on spawn and never exposes
//! credentials, tokens, session nonces, raw `source_ref`, or filesystem paths.
use super::*;

const ALLOWED_FIELDS: &[&str] = &[
    "action",
    "person",
    "name",
    "project",
    "harness",
    "profile",
    "account",
    "model",
    "effort",
    "sub_model",
    "sub_effort",
    "role",
    "is_leader",
    "inherit",
    "reset_model",
    "reset_effort",
    "force",
    "confirm_delete_history",
];

fn opt_trimmed<'a>(a: &'a Value, key: &str, err: &'static str) -> Result<Option<&'a str>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() || s.chars().any(people::unsafe_char) {
                return invalid(err);
            }
            Ok(Some(t))
        }
        Some(_) => invalid(err),
    }
}

fn opt_bool(a: &Value, key: &str, err: &'static str) -> Result<Option<bool>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => invalid(err),
    }
}

fn disallow_fields(a: &Value, keys: &[&str], err: &'static str) -> Result<()> {
    for k in keys {
        if a.get(*k).is_some_and(|v| !v.is_null()) {
            return invalid(err);
        }
    }
    Ok(())
}

fn valid_display_name(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.chars().count() <= 64 && !s.chars().any(people::unsafe_char)
}

fn sanitize_short(raw: &str) -> String {
    prompt_text(raw)
        .unwrap_or_else(|_| "[withheld]".into())
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect()
}

fn sanitize_seat(seat: &Value, env: &Value) -> Value {
    if !seat.is_object() {
        return Value::Null;
    }
    let account = if seat.get("source_ref").is_some_and(|v| !v.is_null()) {
        staffing::alias(env, seat)
            .map(Value::from)
            .unwrap_or_else(|| json!("unavailable"))
    } else {
        json!("host login")
    };
    json!({
        "harness": seat["harness"],
        "account": account,
        "model": seat["model"],
        "effort": seat["effort"],
        "profile_id": seat["profile_id"],
        "revision": seat["revision"],
    })
}

fn collect_person_appointments(db: &Connection, agent_id: &str) -> Result<Value> {
    let mgr = director::appointment(db)?;
    let is_manager = mgr["agent"].as_str() == Some(agent_id)
        && mgr["policy"]["expires_ms"]
            .as_i64()
            .is_some_and(|exp| exp > now_ms());

    let mut resident_assignment = Value::Null;
    if let Some((proj, role, is_lead, harness, model)) = db
        .query_row(
            "SELECT pm.project_name, pm.role, pm.is_leader, pm.harness, pm.model
             FROM project_members pm
             WHERE pm.agent_id = ?1",
            [agent_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?
    {
        let uid: Option<String> = db
            .query_row(
                "SELECT uid FROM project_instances WHERE project = ?1",
                [&proj],
                |r| r.get(0),
            )
            .optional()?;
        resident_assignment = json!({
            "project": proj,
            "instance": uid,
            "role": if is_lead { "leader" } else { role.as_str() },
            "is_leader": is_lead,
            "harness": harness,
            "model": model,
        });
    }

    let mut work_projects = Vec::new();
    let mut stmt = db.prepare(
        "SELECT b.project, i.uid, p.status, coalesce(json_extract(b.body,'$.leader') = ?1, 0)
         FROM work_boards b
         JOIN projects p ON p.name = b.project
         JOIN project_instances i ON i.project = b.project
         WHERE json_extract(b.body,'$.enabled')
           AND EXISTS(SELECT 1 FROM json_each(b.body,'$.seats') s WHERE s.key = ?1)
         ORDER BY b.project ASC",
    )?;
    let rows = stmt.query_map([agent_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, bool>(3)?,
        ))
    })?;
    for row in rows {
        let (proj, uid, st, is_lead) = row?;
        work_projects.push(json!({
            "project": proj,
            "instance": uid,
            "project_status": st,
            "role": if is_lead { "leader" } else { "member" },
        }));
    }

    Ok(json!({
        "is_manager": is_manager,
        "resident": resident_assignment,
        "work_projects": work_projects,
        "work_projects_count": work_projects.len(),
    }))
}

fn resolve_target_project(call: &Call<'_>) -> Result<std::result::Result<Value, Preview>> {
    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        let names = refs
            .iter()
            .map(|r| field(r, "project").map(str::to_owned))
            .collect::<Result<Vec<_>>>()?;
        return Ok(Err(clarify("Which project? · 请选择项目", names)?));
    }
    let Some(target) = refs.pop() else {
        return Ok(Err(Preview::Unavailable("project_not_found")));
    };
    Ok(Ok(target))
}

fn resolve_org_person(
    call: &Call<'_>,
    raw_sel: &str,
) -> Result<std::result::Result<(Value, Option<Value>), Preview>> {
    let trimmed = raw_sel.trim();
    let bare = trimmed.trim_start_matches('#');
    let sec_id = secretary_id(call.db)?;
    if bare == "0" || bare == sec_id {
        return Ok(Err(Preview::Unavailable("reserved_identity_not_editable")));
    }
    let sec_name: Option<String> = call
        .db
        .query_row(
            "SELECT display_name FROM person_profiles WHERE agent = ?1",
            [&sec_id],
            |r| r.get(0),
        )
        .optional()?;
    if sec_name
        .as_deref()
        .is_some_and(|n| people::fold(n) == people::fold(trimmed))
    {
        return Ok(Err(Preview::Unavailable("reserved_identity_not_editable")));
    }
    let directory = assignment::roster(call.db, None)?;
    select_for_turn_wrapper(call, &directory, trimmed, None)
}

fn select_for_turn_wrapper(
    call: &Call<'_>,
    rows: &[Value],
    selector: &str,
    scope: Option<(&str, &str)>,
) -> Result<std::result::Result<(Value, Option<Value>), Preview>> {
    assignment::select_for_turn(call.db, call.turn, rows, selector, scope)
}

struct ResolvedHireRuntime {
    harness: String,
    model: Option<String>,
    seat_pref: Option<Value>,
    account: String,
}

fn resolve_hire_runtime(
    db: &Connection,
    env: &Value,
    uid: &str,
    is_leader: bool,
    a: &Value,
) -> PlanCheck<ResolvedHireRuntime> {
    let installed: Vec<&str> = entries(&env["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let models_dir = models::list(db, models::version(db)?)?;
    let profiles = entries(&models_dir["profiles"]);
    let defaults = entries(&models_dir["defaults"]);

    let explicit_h = opt_trimmed(a, "harness", "invalid_harness")?;
    if let Some(h) = explicit_h {
        crate::orchestrator::HarnessKind::parse(h)
            .map_err(|_| Error::Request("invalid_harness".into()))?;
        if !installed.is_empty() && !installed.contains(&h) {
            return Ok(Err(Preview::Unavailable("harness_not_installed")));
        }
    }
    let explicit_m = opt_trimmed(a, "model", "invalid_model")?.map(str::to_owned);
    let explicit_e = opt_trimmed(a, "effort", "invalid_effort")?;

    if let Some(want_prof) = opt_trimmed(a, "profile", "invalid_profile")? {
        let needle = people::fold(want_prof);
        let matches: Vec<&Value> = profiles
            .iter()
            .filter(|pr| {
                pr["disabled"] != true
                    && (pr["profile_id"].as_str() == Some(want_prof)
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
        let h = field(chosen, "harness")?.to_owned();
        if let Some(wh) = explicit_h {
            if wh != h {
                return Ok(Err(Preview::Unavailable("profile_harness_mismatch")));
            }
        }
        if !installed.is_empty() && !installed.contains(&h.as_str()) {
            return Ok(Err(Preview::Unavailable("harness_not_installed")));
        }
        let m = explicit_m.or_else(|| chosen["model"].as_str().map(str::to_owned));
        let eff = match explicit_e {
            Some(e_raw) => models::effort(&h, m.as_deref(), &json!(e_raw))?,
            None => chosen["effort"].as_str().map(str::to_owned),
        };
        let account = if chosen.get("source_ref").is_some_and(|v| !v.is_null()) {
            staffing::alias(env, chosen)
                .unwrap_or("unavailable")
                .to_owned()
        } else {
            "host login".to_owned()
        };
        if let Some(want_acc) = opt_trimmed(a, "account", "invalid_account")? {
            if people::fold(want_acc) != people::fold(&account) {
                return Ok(Err(Preview::Unavailable(
                    "profile_override_requires_profile_edit",
                )));
            }
        }
        if m != chosen["model"].as_str().map(str::to_owned) {
            if let Some(ref ce) = eff {
                if m.is_none() || models::effort(&h, m.as_deref(), &json!(ce)).is_err() {
                    return Ok(Err(Preview::Unavailable("reselect_effort")));
                }
            }
        }
        let seat_pref = if m == chosen["model"].as_str().map(str::to_owned)
            && eff == chosen["effort"].as_str().map(str::to_owned)
        {
            let mut sp = json!({
                "harness": h,
                "model": m,
                "profile_id": chosen["profile_id"],
                "revision": chosen["revision"],
            });
            if let Some(ref e_val) = eff {
                sp["effort"] = json!(e_val);
            }
            if chosen.get("source_ref").is_some_and(|v| !v.is_null()) {
                sp["source_ref"] = chosen["source_ref"].clone();
            }
            Some(sp)
        } else if chosen.get("source_ref").is_some_and(|v| !v.is_null()) {
            return Ok(Err(Preview::Unavailable(
                "profile_override_requires_profile_edit",
            )));
        } else {
            let mut sp = json!({
                "harness": h,
                "model": m,
            });
            if let Some(ref e_val) = eff {
                sp["effort"] = json!(e_val);
            }
            Some(sp)
        };
        return Ok(Ok(ResolvedHireRuntime {
            harness: h,
            model: m,
            seat_pref,
            account,
        }));
    }

    let mut explicit_host_login = false;
    if let Some(want_acc) = opt_trimmed(a, "account", "invalid_account")? {
        if people::fold(want_acc) == "host login" {
            explicit_host_login = true;
        } else {
            let account_candidates: Vec<&Value> = profiles
                .iter()
                .filter(|pr| {
                    pr["disabled"] != true
                        && explicit_h.is_none_or(|wh| pr["harness"].as_str() == Some(wh))
                        && explicit_m
                            .as_deref()
                            .is_none_or(|wm| pr["model"].as_str() == Some(wm))
                        && staffing::alias(env, pr)
                            .is_some_and(|al| people::fold(al) == people::fold(want_acc))
                })
                .collect();
            if account_candidates.is_empty() {
                return Ok(Err(Preview::Unavailable("no_compatible_profile")));
            }
            let chosen = if let Some(e_raw) = explicit_e {
                let mut matched = None;
                for pr in &account_candidates {
                    let pr_h = field(pr, "harness")?;
                    let pr_m = pr["model"].as_str();
                    let want_eff = models::effort(pr_h, pr_m, &json!(e_raw))?;
                    if pr["effort"].as_str().map(str::to_owned) == want_eff {
                        matched = Some(*pr);
                        break;
                    }
                }
                let Some(found) = matched else {
                    return Ok(Err(Preview::Unavailable(
                        "profile_override_requires_profile_edit",
                    )));
                };
                found
            } else {
                account_candidates[0]
            };
            let h = field(chosen, "harness")?.to_owned();
            if !installed.is_empty() && !installed.contains(&h.as_str()) {
                return Ok(Err(Preview::Unavailable("harness_not_installed")));
            }
            let m = chosen["model"].as_str().map(str::to_owned);
            let mut sp = json!({
                "harness": h,
                "model": m,
                "profile_id": chosen["profile_id"],
                "revision": chosen["revision"],
            });
            if chosen["effort"].is_string() {
                sp["effort"] = chosen["effort"].clone();
            }
            if chosen.get("source_ref").is_some_and(|v| !v.is_null()) {
                sp["source_ref"] = chosen["source_ref"].clone();
            }
            let account = staffing::alias(env, chosen).unwrap_or(want_acc).to_owned();
            return Ok(Ok(ResolvedHireRuntime {
                harness: h,
                model: m,
                seat_pref: Some(sp),
                account,
            }));
        }
    }

    if !explicit_host_login && explicit_m.is_none() && explicit_e.is_none() {
        let want_role = if is_leader { "leader" } else { "member" };
        let harness_order: Vec<Option<&str>> = if let Some(wh) = explicit_h {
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
                        def["instance"].as_str() == Some(uid)
                            && def["role"].as_str() == Some(want_role)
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
                    if explicit_h.is_some_and(|wh| seat.harness != wh) {
                        continue;
                    }
                    if !installed.is_empty() && !installed.contains(&seat.harness.as_str()) {
                        continue;
                    }
                    let seat_val = json!(seat);
                    if seat.source_ref.is_some() && staffing::alias(env, &seat_val).is_none() {
                        continue;
                    }
                    let account = if seat.source_ref.is_some() {
                        staffing::alias(env, &seat_val)
                            .unwrap_or("unavailable")
                            .to_owned()
                    } else {
                        "host login".to_owned()
                    };
                    return Ok(Ok(ResolvedHireRuntime {
                        harness: seat.harness,
                        model: seat.model,
                        seat_pref: Some(seat_val),
                        account,
                    }));
                }
            }
        }
    }

    let h = if let Some(wh) = explicit_h {
        wh.to_owned()
    } else if let Some(&first) = installed.first() {
        first.to_owned()
    } else {
        return Ok(Err(Preview::Unavailable("harness_not_installed")));
    };
    let eff = match explicit_e {
        Some(e_raw) => {
            if explicit_m.is_none() {
                return invalid("ambiguous_model_setting");
            }
            models::effort(&h, explicit_m.as_deref(), &json!(e_raw))?
        }
        None => None,
    };
    let seat_pref = if let Some(e_val) = eff {
        Some(json!({
            "harness": h,
            "model": explicit_m,
            "effort": e_val,
        }))
    } else if explicit_host_login {
        Some(json!({
            "harness": h,
            "model": explicit_m,
        }))
    } else {
        None
    };
    Ok(Ok(ResolvedHireRuntime {
        harness: h,
        model: explicit_m,
        seat_pref,
        account: "host login".to_owned(),
    }))
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let db = call.db;
    let a = call.args;
    models::check_fields(a, ALLOWED_FIELDS)?;
    let action = field(a, "action")?;

    match action {
        "rename" => {
            disallow_fields(
                a,
                &[
                    "project",
                    "harness",
                    "profile",
                    "account",
                    "model",
                    "effort",
                    "sub_model",
                    "sub_effort",
                    "role",
                    "is_leader",
                    "inherit",
                    "reset_model",
                    "reset_effort",
                    "force",
                    "confirm_delete_history",
                ],
                "unexpected_rename_field",
            )?;
            let person_sel = opt_trimmed(a, "person", "missing_person")?
                .ok_or_else(|| Error::Request("missing_person".into()))?;
            let new_name = opt_trimmed(a, "name", "invalid_display_name")?
                .ok_or_else(|| Error::Request("invalid_display_name".into()))?;
            if !valid_display_name(new_name) {
                return invalid("invalid_display_name");
            }
            let (who, ref_diff) = match resolve_org_person(call, person_sel)? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let id = field(&who, "id")?.to_owned();
            let (identity, cur_name, cur_rev): (String, String, i64) = db
                .query_row(
                    "SELECT identity, display_name, revision FROM person_profiles WHERE agent = ?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            if cur_name == new_name {
                return Ok(Preview::Unavailable("display_name_unchanged"));
            }
            let appointments = collect_person_appointments(db, &id)?;
            let mut plan_obj = json!({
                "kind": "person",
                "action": "rename",
                "person": {
                    "id": id,
                    "identity": identity,
                    "name": cur_name,
                    "after_name": new_name,
                    "revision": cur_rev,
                    "role": who["role"],
                },
                "before_name": cur_name,
                "after_name": new_name,
                "person_revision": cur_rev,
                "appointments": appointments,
                "impact": {
                    "identity_unchanged": true,
                    "preserves_all_appointments": true,
                    "preserves_history": true,
                },
                "execution_impact": {
                    "may_trigger_paid_runs": false,
                },
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "leave" => {
            disallow_fields(
                a,
                &[
                    "name",
                    "harness",
                    "profile",
                    "account",
                    "model",
                    "effort",
                    "sub_model",
                    "sub_effort",
                    "role",
                    "is_leader",
                    "inherit",
                    "reset_model",
                    "reset_effort",
                    "force",
                    "confirm_delete_history",
                ],
                "unexpected_leave_field",
            )?;
            let person_sel = opt_trimmed(a, "person", "missing_person")?
                .ok_or_else(|| Error::Request("missing_person".into()))?;
            let target = match resolve_target_project(call)? {
                Ok(t) => t,
                Err(stop) => return Ok(stop),
            };
            let proj_name = field(&target, "project")?.to_owned();
            let uid = field(&target, "instance")?.to_owned();
            if prior["state"] == "executing"
                && prior["effect"]["target"]["instance"].as_str() != Some(uid.as_str())
            {
                return conflict("stale_project_instance");
            }
            let p = Store::query_project(db, &proj_name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let b = Board::load(db, &p)?;
            if !p.members.is_empty() && !b.enabled {
                return Ok(Preview::Unavailable("resident_member_use_resident_fire"));
            }
            if !b.enabled || migration_pending(db, &proj_name)? {
                return Ok(Preview::Unavailable("requires_work_project"));
            }
            let team_people = assignment::roster(db, Some(&b))?;
            let (who, ref_diff) = match select_for_turn_wrapper(
                call,
                &team_people,
                person_sel,
                Some((&proj_name, &uid)),
            )? {
                Ok(pair) => pair,
                Err(Preview::Unavailable("person_not_found" | "person_left_project")) => {
                    if p.members.iter().any(|m| {
                        m.agent_id == person_sel.trim_start_matches('#')
                            || people::fold(&m.agent_name) == people::fold(person_sel)
                    }) {
                        return Ok(Preview::Unavailable("resident_member_use_resident_fire"));
                    }
                    return Ok(Preview::Unavailable("agent_not_in_project"));
                }
                Err(stop) => return Ok(stop),
            };
            let id = field(&who, "id")?.to_owned();
            if b.orders.iter().any(|o| o.run.is_some())
                || db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM work_runs WHERE project=?1 AND ended_ms IS NULL)",
                    [&proj_name],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if b.leader(&id) && p.status != "aborted" {
                return Ok(Preview::Unavailable("transfer_leadership_first"));
            }
            let open_owned: Vec<Value> = b
                .orders
                .iter()
                .filter(|o| o.owner == id && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED"))
                .map(|o| {
                    json!({
                        "id": o.id,
                        "parent": o.parent,
                        "state": o.state,
                        "version": o.version,
                        "outcome": sanitize_short(&o.outcome),
                    })
                })
                .collect();
            let woken_roots: BTreeSet<String> = open_owned
                .iter()
                .filter_map(|o| o["parent"].as_str().map(str::to_owned))
                .collect();
            let all_appts = collect_person_appointments(db, &id)?;
            let other_projects: Vec<Value> = entries(&all_appts["work_projects"])
                .iter()
                .filter(|wp| wp["instance"].as_str() != Some(uid.as_str()))
                .cloned()
                .collect();

            let leave_req = json!({
                "action": "leave",
                "agent": id,
                "version": b.version,
                "expected_instance": uid,
                "request_id": "chat-preview-leave",
            });
            let mut b_preview = b.clone();
            b_preview.apply(&p, "0", &leave_req)?;
            let active_grant = grants::Gate::load(db, &proj_name, &b)?
                .summary()
                .unwrap_or(Value::Null);
            let wakes_parent = !woken_roots.is_empty();
            let may_run = wakes_parent && (b.automatic || active_grant.is_object());

            let mut plan_obj = json!({
                "kind": "person",
                "action": "leave",
                "target": {
                    "project": proj_name,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                    "automatic": b.automatic,
                    "grant": active_grant,
                },
                "person": who,
                "impact": {
                    "open_owned_orders": open_owned,
                    "open_owned_orders_count": open_owned.len(),
                    "woken_parents_count": woken_roots.len(),
                    "other_projects": other_projects,
                    "other_projects_count": other_projects.len(),
                    "is_manager": all_appts["is_manager"] == true,
                    "preserves_identity": true,
                    "preserves_other_appointments": true,
                    "preserves_personal_chat": true,
                    "preserves_history": true,
                },
                "execution_impact": {
                    "may_trigger_paid_runs": may_run,
                },
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "resident_spawn" => {
            disallow_fields(
                a,
                &[
                    "person",
                    "project",
                    "harness",
                    "profile",
                    "account",
                    "model",
                    "effort",
                    "sub_model",
                    "sub_effort",
                    "role",
                    "is_leader",
                    "inherit",
                    "reset_model",
                    "reset_effort",
                    "force",
                    "confirm_delete_history",
                ],
                "unexpected_resident_spawn_field",
            )?;
            let custom_name = opt_trimmed(a, "name", "invalid_display_name")?;
            if let Some(n) = custom_name {
                if !valid_display_name(n) {
                    return invalid("invalid_display_name");
                }
            }
            let prev_person = if prior["effect"]["action"] == "resident_spawn" {
                &prior["effect"]["person"]
            } else {
                &Value::Null
            };
            let reference = match prev_person["reference"].as_str() {
                Some(r) => r.to_owned(),
                None => mint_random_hex(16)?,
            };
            let seed = u64::from_str_radix(&sha256_hex(&reference)[..12], 16).unwrap_or(1000);
            let id = (seed + 1).to_string();
            let saved = if let Some(orig_id) = prior["id"].as_str() {
                step(db, orig_id, &id)?
            } else {
                None
            };
            let used: Vec<String> = db
                .prepare("SELECT display_name FROM person_profiles WHERE agent != ?1")?
                .query_map([&id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let chosen_name = custom_name
                .map(str::to_owned)
                .or_else(|| {
                    prev_person["name"]
                        .as_str()
                        .filter(|_| prev_person["generated"] == true)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| people::suggest(&used, seed as usize));
            if !valid_display_name(&chosen_name) {
                return invalid("invalid_display_name");
            }
            if let Some(ref s) = saved {
                let live = address::person(db, &id)?;
                if live.address.identity != reference
                    || live.name != chosen_name
                    || s["identity"].as_str() != Some(reference.as_str())
                {
                    return conflict("issued_person_changed");
                }
            } else {
                Store::check_new_agent(db, &id, &chosen_name)?;
                if custom_name.is_none()
                    && used
                        .iter()
                        .any(|u| people::fold(u) == people::fold(&chosen_name))
                {
                    return conflict("proposed_name_taken");
                }
            }

            Ok(Preview::Plan(json!({
                "kind": "person",
                "action": "resident_spawn",
                "person": {
                    "id": id,
                    "identity": reference,
                    "reference": reference,
                    "name": chosen_name,
                    "generated": custom_name.is_none(),
                    "create": true,
                },
                "impact": {
                    "mints_private_local_credential": true,
                    "exposes_credential_to_model": false,
                    "hires_into_project": false,
                    "starts_host_process": false,
                },
                "execution_impact": {
                    "may_trigger_paid_runs": false,
                },
            })))
        }

        "resident_hire" => {
            disallow_fields(
                a,
                &[
                    "name",
                    "sub_effort",
                    "inherit",
                    "reset_model",
                    "reset_effort",
                    "force",
                    "confirm_delete_history",
                ],
                "unexpected_resident_hire_field",
            )?;
            let person_sel = opt_trimmed(a, "person", "missing_person")?
                .ok_or_else(|| Error::Request("missing_person".into()))?;
            let target = match resolve_target_project(call)? {
                Ok(t) => t,
                Err(stop) => return Ok(stop),
            };
            let proj_name = field(&target, "project")?.to_owned();
            let uid = field(&target, "instance")?.to_owned();
            let p = Store::query_project(db, &proj_name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if p.snapshot_id.is_some() || p.hub_git_path.is_empty() {
                return Ok(Preview::Unavailable("snapshot_requires_on_demand_team"));
            }
            if !matches!(p.status.as_str(), "active" | "paused") {
                return Ok(Preview::Unavailable("project_not_hireable"));
            }
            let b = Board::load(db, &p)?;
            if b.enabled {
                return Ok(Preview::Unavailable("work_board_enabled_use_chat_staffing"));
            }
            let (who, ref_diff) = match resolve_org_person(call, person_sel)? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let id = field(&who, "id")?.to_owned();
            let agent = Store::query_agent(db, &id)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            if agent.project_name.is_some() {
                return Ok(Preview::Unavailable("agent_already_hired"));
            }
            if let Err(e) = check_resident(db, &id, &proj_name) {
                return Ok(Preview::Unavailable(match e.code() {
                    "migration_paused" => "migration_paused",
                    _ => "agent_has_work_seat",
                }));
            }
            let is_leader = match opt_bool(a, "is_leader", "invalid_flag")? {
                Some(flag_val) => flag_val,
                None => p.leader_id.is_none() && p.members.is_empty(),
            };
            if is_leader && p.leader_id.is_some() {
                return Ok(Preview::Unavailable("project_already_has_leader"));
            }
            let role = match opt_trimmed(a, "role", "invalid_role")? {
                Some(r) => {
                    if r.len() > 64 {
                        return invalid("invalid_role");
                    }
                    r.to_owned()
                }
                None => {
                    if is_leader {
                        "leader".to_owned()
                    } else {
                        "member".to_owned()
                    }
                }
            };
            let sub_model = match opt_trimmed(a, "sub_model", "invalid_model")? {
                Some(sm) => models::model(&json!({"model": sm}))?,
                None => None,
            };
            let ResolvedHireRuntime {
                harness,
                model,
                seat_pref,
                account,
            } = match resolve_hire_runtime(db, env, &uid, is_leader, a)? {
                Ok(rt) => rt,
                Err(stop) => return Ok(stop),
            };

            let mut plan_obj = json!({
                "kind": "person",
                "action": "resident_hire",
                "target": {
                    "project": proj_name,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                    "members_count": p.members.len(),
                },
                "person": {
                    "id": agent.id,
                    "identity": agent.identity,
                    "name": agent.display_name,
                    "revision": agent.name_revision,
                },
                "resident": {
                    "role": role,
                    "is_leader": is_leader,
                    "harness": harness,
                    "account": account,
                    "model": model,
                    "sub_model": sub_model,
                    "effort": seat_pref.as_ref().and_then(|sp| sp.get("effort")).cloned().unwrap_or(Value::Null),
                    "profile_id": seat_pref.as_ref().and_then(|sp| sp.get("profile_id")).cloned().unwrap_or(Value::Null),
                    "profile_revision": seat_pref.as_ref().and_then(|sp| sp.get("revision")).cloned().unwrap_or(Value::Null),
                },
                "seat_preference": seat_pref,
                "impact": {
                    "creates_isolated_git_branch": true,
                    "starts_host_process": p.status == "active",
                    "exposes_credential_to_model": false,
                },
                "execution_impact": {
                    "may_trigger_paid_runs": p.status == "active",
                },
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "resident_switch" => {
            disallow_fields(
                a,
                &[
                    "name",
                    "role",
                    "is_leader",
                    "force",
                    "confirm_delete_history",
                ],
                "unexpected_resident_switch_field",
            )?;
            let person_sel = opt_trimmed(a, "person", "missing_person")?
                .ok_or_else(|| Error::Request("missing_person".into()))?;
            let (who, ref_diff) = match resolve_org_person(call, person_sel)? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let id = field(&who, "id")?.to_owned();
            let agent = Store::query_agent(db, &id)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            let Some(assigned_proj) = agent.project_name.clone() else {
                return Ok(Preview::Unavailable("agent_not_hired"));
            };
            if a.get("project").is_some_and(|v| !v.is_null()) {
                let target = match resolve_target_project(call)? {
                    Ok(t) => t,
                    Err(stop) => return Ok(stop),
                };
                if target["project"].as_str() != Some(assigned_proj.as_str()) {
                    return Ok(Preview::Unavailable("agent_in_different_project"));
                }
            }
            let p = Store::query_project(db, &assigned_proj)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if !matches!(p.status.as_str(), "active" | "paused") {
                return Ok(Preview::Unavailable("inactive_project"));
            }
            let uid = knowledge::uid(db, &assigned_proj)?;
            let installed: Vec<&str> = entries(&env["installed"])
                .iter()
                .filter_map(Value::as_str)
                .collect();
            let state = roles::preview_request(
                db,
                &json!({"action": "resident.list", "project": assigned_proj}),
                &installed,
            )?;
            let old_seat = &state["seats"][&id];
            if !old_seat.is_object() {
                return Ok(Preview::Unavailable("agent_not_in_project"));
            }

            let inherit = opt_bool(a, "inherit", "invalid_flag")?.unwrap_or(false);
            let reset_m = opt_bool(a, "reset_model", "invalid_flag")?.unwrap_or(false);
            let reset_e = opt_bool(a, "reset_effort", "invalid_flag")?.unwrap_or(false);
            if reset_m && a.get("model").is_some_and(|v| !v.is_null()) {
                return invalid("conflicting_model_reset");
            }
            if reset_e && a.get("effort").is_some_and(|v| !v.is_null()) {
                return invalid("conflicting_effort_reset");
            }

            let models_dir = models::list(db, models::version(db)?)?;
            let profiles = entries(&models_dir["profiles"]);
            let ver = models::version(db)?;
            let mut create_profile_spec = Value::Null;

            let mut change_item =
                if let Some(want_prof) = opt_trimmed(a, "profile", "invalid_profile")? {
                    if inherit || reset_m || reset_e {
                        return invalid("ambiguous_model_setting");
                    }
                    let needle = people::fold(want_prof);
                    let matches: Vec<&Value> = profiles
                        .iter()
                        .filter(|pr| {
                            pr["disabled"] != true
                                && (pr["profile_id"].as_str() == Some(want_prof)
                                    || pr["name"]
                                        .as_str()
                                        .is_some_and(|n| people::fold(n) == needle))
                        })
                        .collect();
                    let chosen = match matches.as_slice() {
                        [one] => *one,
                        [] => return Ok(Preview::Unavailable("profile_not_found")),
                        _ => return Ok(Preview::Unavailable("ambiguous_model_profile")),
                    };
                    let prof_h = field(chosen, "harness")?;
                    if let Some(wh) = opt_trimmed(a, "harness", "invalid_harness")? {
                        if wh != prof_h {
                            return Ok(Preview::Unavailable("profile_harness_mismatch"));
                        }
                    }
                    let prof_acc = if chosen.get("source_ref").is_some_and(|v| !v.is_null()) {
                        staffing::alias(env, chosen).unwrap_or("unavailable")
                    } else {
                        "host login"
                    };
                    if let Some(want_acc) = opt_trimmed(a, "account", "invalid_account")? {
                        if people::fold(want_acc) != people::fold(prof_acc) {
                            return Ok(Preview::Unavailable(
                                "profile_override_requires_profile_edit",
                            ));
                        }
                    }
                    let prof_m = chosen["model"].as_str().map(str::to_owned);
                    if let Some(raw_m) = opt_trimmed(a, "model", "invalid_model")? {
                        let want_m =
                            if matches!(people::fold(raw_m).as_str(), "default" | "host_default") {
                                None
                            } else {
                                models::model(&json!({"model": raw_m}))?
                            };
                        if want_m != prof_m {
                            return Ok(Preview::Unavailable(
                                "profile_override_requires_profile_edit",
                            ));
                        }
                    }
                    let prof_e = chosen["effort"].as_str().map(str::to_owned);
                    if let Some(raw_e) = opt_trimmed(a, "effort", "invalid_effort")? {
                        let want_e = if people::fold(raw_e) == "default" {
                            None
                        } else {
                            match models::effort(prof_h, prof_m.as_deref(), &json!(raw_e)) {
                                Ok(eo) => eo,
                                Err(_) => return Ok(Preview::Unavailable("effort_unsupported")),
                            }
                        };
                        if want_e != prof_e {
                            return Ok(Preview::Unavailable(
                                "profile_override_requires_profile_edit",
                            ));
                        }
                    }
                    json!({
                        "agent": id,
                        "profile_id": chosen["profile_id"],
                        "revision": chosen["revision"],
                    })
                } else if inherit {
                    if reset_m
                        || reset_e
                        || opt_trimmed(a, "model", "invalid_model")?.is_some()
                        || opt_trimmed(a, "effort", "invalid_effort")?.is_some()
                        || opt_trimmed(a, "account", "invalid_account")?.is_some()
                    {
                        return invalid("ambiguous_model_setting");
                    }
                    let h = opt_trimmed(a, "harness", "invalid_harness")?
                        .or_else(|| old_seat["harness"].as_str())
                        .ok_or_else(|| Error::Request("invalid_harness".into()))?;
                    json!({
                        "agent": id,
                        "harness": h,
                        "inherit": true,
                    })
                } else {
                    let h = opt_trimmed(a, "harness", "invalid_harness")?
                        .or_else(|| old_seat["harness"].as_str())
                        .ok_or_else(|| Error::Request("invalid_harness".into()))?
                        .to_owned();
                    let same_harness = old_seat["harness"].as_str() == Some(h.as_str());
                    let old_source_ref = if same_harness {
                        old_seat.get("source_ref").cloned().unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    };
                    let target_source_ref =
                        if let Some(want_acc) = opt_trimmed(a, "account", "invalid_account")? {
                            if people::fold(want_acc) == "host login" {
                                Value::Null
                            } else {
                                let found_src = entries(&env["sources"]).iter().find(|s| {
                                    s["harness"].as_str() == Some(h.as_str())
                                        && s["available"] != false
                                        && s["alias"].as_str().is_some_and(|al| {
                                            people::fold(al) == people::fold(want_acc)
                                        })
                                });
                                let Some(src_row) = found_src else {
                                    return Ok(Preview::Unavailable("account_not_found"));
                                };
                                src_row["source_ref"].clone()
                            }
                        } else {
                            old_source_ref
                        };

                    let next_m: Option<String> = if reset_m {
                        None
                    } else if let Some(raw_m) = opt_trimmed(a, "model", "invalid_model")? {
                        if matches!(people::fold(raw_m).as_str(), "default" | "host_default") {
                            None
                        } else {
                            models::model(&json!({"model": raw_m}))?
                        }
                    } else if same_harness {
                        old_seat["model"].as_str().map(str::to_owned)
                    } else {
                        None
                    };

                    let next_eff: Option<String> = if reset_e {
                        None
                    } else if let Some(raw_e) = opt_trimmed(a, "effort", "invalid_effort")? {
                        if people::fold(raw_e) == "default" {
                            None
                        } else {
                            match models::effort(&h, next_m.as_deref(), &json!(raw_e)) {
                                Ok(e_opt) => e_opt,
                                Err(_) => return Ok(Preview::Unavailable("effort_unsupported")),
                            }
                        }
                    } else if same_harness {
                        if let Some(old_e) = old_seat["effort"].as_str() {
                            if next_m.is_some()
                                && models::effort(&h, next_m.as_deref(), &json!(old_e)).is_ok()
                            {
                                Some(old_e.to_owned())
                            } else {
                                return Ok(Preview::Unavailable("reselect_effort"));
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let keep_existing_binding = same_harness
                        && old_seat["profile_id"].is_string()
                        && old_seat["revision"].is_i64()
                        && old_seat.get("source_ref").cloned().unwrap_or(Value::Null)
                            == target_source_ref
                        && old_seat["model"].as_str() == next_m.as_deref()
                        && old_seat["effort"].as_str() == next_eff.as_deref()
                        && models::Binding::from_request(&json!({
                            "profile_id": old_seat["profile_id"],
                            "revision": old_seat["revision"],
                        }))
                        .and_then(|b| b.resolve(db))
                        .is_ok();

                    if keep_existing_binding {
                        json!({
                            "agent": id,
                            "profile_id": old_seat["profile_id"],
                            "revision": old_seat["revision"],
                        })
                    } else if target_source_ref.is_null() && old_seat["profile_id"].is_null() {
                        let mut item = json!({
                            "agent": id,
                            "harness": h,
                            "model": next_m,
                        });
                        if let Some(ref e_val) = next_eff {
                            item["effort"] = json!(e_val);
                        } else if reset_e || old_seat["effort"].is_string() {
                            item["effort"] = Value::Null;
                        }
                        if item.get("effort").is_some()
                            && state["preferences"][&id][&h]
                                .get("source_ref")
                                .is_some_and(|v| !v.is_null())
                        {
                            item["host_login"] = json!(true);
                        }
                        item
                    } else if let Some(saved) = profiles.iter().find(|pr| {
                        pr["disabled"] != true
                            && pr["harness"].as_str() == Some(h.as_str())
                            && pr["source_ref"] == target_source_ref
                            && pr["model"].as_str() == next_m.as_deref()
                            && pr["effort"].as_str() == next_eff.as_deref()
                    }) {
                        json!({
                            "agent": id,
                            "profile_id": saved["profile_id"],
                            "revision": saved["revision"],
                        })
                    } else if target_source_ref.is_null() {
                        let mut item = json!({
                            "agent": id,
                            "harness": h,
                            "model": next_m,
                        });
                        if let Some(ref e_val) = next_eff {
                            item["effort"] = json!(e_val);
                        } else if reset_e || old_seat["effort"].is_string() {
                            item["effort"] = Value::Null;
                        }
                        if item.get("effort").is_some() {
                            item["host_login"] = json!(true);
                        }
                        item
                    } else {
                        let slug_hash = sha256_hex(
                            &json!([
                                call.key(),
                                call.args,
                                &id,
                                &h,
                                &next_m,
                                &target_source_ref,
                                &next_eff
                            ])
                            .to_string(),
                        );
                        let slug = format!("res-{}", &slug_hash[..16]);
                        let mut spec = json!({
                            "action": "create",
                            "version": ver,
                            "profile_id": slug,
                            "name": slug,
                            "request_id": format!("{slug}-save"),
                            "harness": h,
                            "model": next_m,
                            "source_ref": target_source_ref,
                        });
                        if let Some(ref e_val) = next_eff {
                            spec["effort"] = json!(e_val);
                        }
                        create_profile_spec = spec;
                        json!({
                            "agent": id,
                            "profile_id": slug,
                            "revision": 1,
                        })
                    }
                };

            if a.get("sub_model").is_some() {
                if a["sub_model"].is_null() {
                    change_item["sub_model"] = Value::Null;
                } else if let Some(sm) = opt_trimmed(a, "sub_model", "invalid_model")? {
                    if matches!(people::fold(sm).as_str(), "default" | "none" | "clear") {
                        change_item["sub_model"] = Value::Null;
                    } else {
                        change_item["sub_model"] = json!(sm);
                    }
                }
            }
            if a.get("sub_effort").is_some() {
                if a["sub_effort"].is_null() {
                    change_item["sub_effort"] = Value::Null;
                } else if let Some(se) = opt_trimmed(a, "sub_effort", "invalid_effort")? {
                    if people::fold(se) == "default" {
                        change_item["sub_effort"] = Value::Null;
                    } else {
                        change_item["sub_effort"] = json!(se);
                    }
                }
            }

            let preview_req = json!({
                "action": "resident.preview",
                "project": assigned_proj,
                "expected_instance": uid,
                "version": state["version"],
                "changes": [change_item],
            });
            let (preview_res, post_role_ver) = match dry_run(db, || {
                let mut req_for_roles = preview_req.clone();
                if create_profile_spec.is_object() {
                    models::write_model(db, &create_profile_spec)?;
                    req_for_roles["version"] = json!(models::version(db)?);
                }
                let res = roles::preview_request(db, &req_for_roles, &installed)?;
                Ok((res, req_for_roles["version"].clone()))
            }) {
                Ok(pair) => pair,
                Err(e) => match e.code() {
                    "harness_not_installed" => {
                        return Ok(Preview::Unavailable("harness_not_installed"))
                    }
                    "reselect_effort" | "reselect_sub_effort" => {
                        return Ok(Preview::Unavailable("reselect_effort"))
                    }
                    "inactive_project" => return Ok(Preview::Unavailable("inactive_project")),
                    _ => return Err(e),
                },
            };
            let raw_eff = &preview_res["effects"][0];
            let clean_old = sanitize_seat(&raw_eff["old"], env);
            let clean_new = sanitize_seat(&raw_eff["new"], env);
            if clean_old == clean_new
                && raw_eff["old_sub_model"] == raw_eff["sub_model"]
                && raw_eff["old_sub_effort"] == raw_eff["sub_effort"]
            {
                return Ok(Preview::Unavailable("resident_runtime_unchanged"));
            }
            let b = Board::load(db, &p)?;
            let role_apply = json!({
                "action": "resident.apply",
                "project": assigned_proj,
                "expected_instance": uid,
                "version": post_role_ver,
                "preview": preview_res["preview"],
                "changes": preview_req["changes"],
            });

            let mut plan_obj = json!({
                "kind": "person",
                "action": "resident_switch",
                "target": {
                    "project": assigned_proj,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                },
                "person": {
                    "id": agent.id,
                    "identity": agent.identity,
                    "name": agent.display_name,
                    "revision": agent.name_revision,
                    "is_leader": agent.is_leader,
                },
                "catalog_version": state["version"],
                "old_runtime": clean_old,
                "new_runtime": clean_new,
                "old_sub_model": raw_eff["old_sub_model"],
                "new_sub_model": raw_eff["sub_model"],
                "old_sub_effort": raw_eff["old_sub_effort"],
                "new_sub_effort": raw_eff["sub_effort"],
                "impact": raw_eff["impact"],
                "role_apply": role_apply,
                "execution_impact": {
                    "may_trigger_paid_runs": p.status == "active",
                },
            });
            if create_profile_spec.is_object() {
                plan_obj["create_profile"] = create_profile_spec;
            }
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "resident_fire" => {
            disallow_fields(
                a,
                &[
                    "name",
                    "harness",
                    "profile",
                    "account",
                    "model",
                    "effort",
                    "sub_model",
                    "sub_effort",
                    "role",
                    "is_leader",
                    "inherit",
                    "reset_model",
                    "reset_effort",
                    "confirm_delete_history",
                ],
                "unexpected_resident_fire_field",
            )?;
            let person_sel = opt_trimmed(a, "person", "missing_person")?
                .ok_or_else(|| Error::Request("missing_person".into()))?;
            let force = opt_bool(a, "force", "invalid_flag")?.unwrap_or(false);
            let (who, ref_diff) = match resolve_org_person(call, person_sel)? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let id = field(&who, "id")?.to_owned();
            let guard = Store::compute_fire_guards(db, &id)?;
            let Some(assigned_proj) = guard.project_name.clone() else {
                return Ok(Preview::Unavailable("agent_not_hired"));
            };
            if a.get("project").is_some_and(|v| !v.is_null()) {
                let target = match resolve_target_project(call)? {
                    Ok(t) => t,
                    Err(stop) => return Ok(stop),
                };
                if target["project"].as_str() != Some(assigned_proj.as_str()) {
                    return Ok(Preview::Unavailable("agent_in_different_project"));
                }
            }
            if !guard.busy_reasons.is_empty() {
                return Ok(Preview::Unavailable("resident_busy_stop_or_wait_first"));
            }
            let p = Store::query_project(db, &assigned_proj)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let uid = knowledge::uid(db, &assigned_proj)?;
            if prior["state"] == "executing"
                && prior["effect"]["target"]["instance"].as_str() != Some(uid.as_str())
            {
                return conflict("stale_project_instance");
            }

            let inspect_req = json!({
                "operation": "resident_fire_check",
                "agent_id": id,
                "project": assigned_proj,
            });
            let inspected = &env["inspection"];
            if !inspected.is_object() {
                return Ok(Preview::Inspect(inspect_req));
            }
            if inspected["request"] != inspect_req {
                return conflict("resident_inspection_changed");
            }
            if let Some(reason) = inspected["unavailable"].as_str() {
                return Ok(Preview::Unavailable(match reason {
                    "agent_not_hired" => "agent_not_hired",
                    _ => "resident_fire_unavailable",
                }));
            }
            if inspected["busy"] == true {
                return Ok(Preview::Unavailable("resident_busy_stop_or_wait_first"));
            }
            let git_clean = inspected["clean"] != false;
            let git_issue = inspected["git_issue"].as_str();
            if !git_clean && !force {
                return Ok(Preview::Unavailable(match git_issue {
                    Some("resident_workspace_dirty") => "resident_workspace_dirty_requires_force",
                    _ => "resident_branch_unpushed_requires_force",
                }));
            }

            let agent = Store::query_agent(db, &id)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            let b = Board::load(db, &p)?;
            let host_running = env["resident_runtime"][&id]["host_running"] == true;
            let mut plan_obj = json!({
                "kind": "person",
                "action": "resident_fire",
                "force": force,
                "target": {
                    "project": assigned_proj,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                },
                "person": {
                    "id": agent.id,
                    "identity": agent.identity,
                    "name": agent.display_name,
                    "revision": agent.name_revision,
                    "is_leader": agent.is_leader,
                    "role": agent.role,
                    "harness": agent.harness,
                    "model": agent.model,
                    "lifecycle_status": agent.lifecycle_status,
                },
                "impact": {
                    "was_project_leader": p.leader_id.as_deref() == Some(id.as_str()),
                    "host_running": host_running,
                    "git_clean": git_clean,
                    "git_issue": git_issue,
                    "removes_project_assignment": true,
                    "stops_project_host": true,
                    "preserves_identity": true,
                    "preserves_credentials": true,
                    "preserves_history": true,
                },
                "execution_impact": {
                    "may_trigger_paid_runs": false,
                },
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "resident_stop" => {
            disallow_fields(
                a,
                &[
                    "name",
                    "harness",
                    "profile",
                    "account",
                    "model",
                    "effort",
                    "sub_model",
                    "sub_effort",
                    "role",
                    "is_leader",
                    "inherit",
                    "reset_model",
                    "reset_effort",
                    "force",
                    "confirm_delete_history",
                ],
                "unexpected_resident_stop_field",
            )?;
            let person_sel = opt_trimmed(a, "person", "missing_person")?
                .ok_or_else(|| Error::Request("missing_person".into()))?;
            let (who, ref_diff) = match resolve_org_person(call, person_sel)? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let id = field(&who, "id")?.to_owned();
            let guard = Store::compute_fire_guards(db, &id)?;
            let Some(assigned_proj) = guard.project_name.clone() else {
                return Ok(Preview::Unavailable("agent_not_hired"));
            };
            if a.get("project").is_some_and(|v| !v.is_null()) {
                let target = match resolve_target_project(call)? {
                    Ok(t) => t,
                    Err(stop) => return Ok(stop),
                };
                if target["project"].as_str() != Some(assigned_proj.as_str()) {
                    return Ok(Preview::Unavailable("agent_in_different_project"));
                }
            }
            let p = Store::query_project(db, &assigned_proj)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if p.status == "deleted" {
                return Ok(Preview::Unavailable("project_not_found"));
            }
            let uid = knowledge::uid(db, &assigned_proj)?;
            let agent = Store::query_agent(db, &id)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            let host_running = env["resident_runtime"][&id]["host_running"] == true;
            if agent.lifecycle_status == "stopped"
                && !host_running
                && guard.active_subagents == 0
                && guard.active_exec_jobs == 0
            {
                return Ok(Preview::Unavailable("resident_already_stopped"));
            }
            let b = Board::load(db, &p)?;
            let mut plan_obj = json!({
                "kind": "person",
                "action": "resident_stop",
                "target": {
                    "project": assigned_proj,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                },
                "person": {
                    "id": agent.id,
                    "identity": agent.identity,
                    "name": agent.display_name,
                    "revision": agent.name_revision,
                    "is_leader": agent.is_leader,
                    "role": agent.role,
                    "harness": agent.harness,
                    "model": agent.model,
                    "lifecycle_status": agent.lifecycle_status,
                },
                "before_status": agent.lifecycle_status,
                "impact": {
                    "host_running": host_running,
                    "active_subagents": guard.active_subagents,
                    "active_exec_jobs": guard.active_exec_jobs,
                    "stops_host_process": true,
                    "keeps_project_assignment": true,
                    "preserves_identity": true,
                    "preserves_history": true,
                },
                "execution_impact": {
                    "may_trigger_paid_runs": false,
                },
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "resident_restart" => {
            disallow_fields(
                a,
                &[
                    "name",
                    "harness",
                    "profile",
                    "account",
                    "model",
                    "effort",
                    "sub_model",
                    "sub_effort",
                    "role",
                    "is_leader",
                    "inherit",
                    "reset_model",
                    "reset_effort",
                    "force",
                    "confirm_delete_history",
                ],
                "unexpected_resident_restart_field",
            )?;
            let person_sel = opt_trimmed(a, "person", "missing_person")?
                .ok_or_else(|| Error::Request("missing_person".into()))?;
            let (who, ref_diff) = match resolve_org_person(call, person_sel)? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let id = field(&who, "id")?.to_owned();
            let guard = Store::compute_fire_guards(db, &id)?;
            let Some(assigned_proj) = guard.project_name.clone() else {
                return Ok(Preview::Unavailable("agent_not_hired"));
            };
            if a.get("project").is_some_and(|v| !v.is_null()) {
                let target = match resolve_target_project(call)? {
                    Ok(t) => t,
                    Err(stop) => return Ok(stop),
                };
                if target["project"].as_str() != Some(assigned_proj.as_str()) {
                    return Ok(Preview::Unavailable("agent_in_different_project"));
                }
            }
            let p = Store::query_project(db, &assigned_proj)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if !matches!(p.status.as_str(), "active" | "paused") {
                return Ok(Preview::Unavailable("project_aborted"));
            }
            let uid = knowledge::uid(db, &assigned_proj)?;
            let agent = Store::query_agent(db, &id)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            let b = Board::load(db, &p)?;
            let host_running = env["resident_runtime"][&id]["host_running"] == true;
            let mut plan_obj = json!({
                "kind": "person",
                "action": "resident_restart",
                "target": {
                    "project": assigned_proj,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                },
                "person": {
                    "id": agent.id,
                    "identity": agent.identity,
                    "name": agent.display_name,
                    "revision": agent.name_revision,
                    "is_leader": agent.is_leader,
                    "role": agent.role,
                    "harness": agent.harness,
                    "model": agent.model,
                    "lifecycle_status": agent.lifecycle_status,
                },
                "before_status": agent.lifecycle_status,
                "impact": {
                    "host_running": host_running,
                    "active_subagents": guard.active_subagents,
                    "active_exec_jobs": guard.active_exec_jobs,
                    "rotates_session_nonce": true,
                    "restarts_host_process": p.status == "active",
                    "keeps_project_assignment": true,
                    "preserves_identity": true,
                    "preserves_history": true,
                },
                "execution_impact": {
                    "may_trigger_paid_runs": p.status == "active",
                },
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "resident_kill" => {
            disallow_fields(
                a,
                &[
                    "name",
                    "project",
                    "harness",
                    "profile",
                    "account",
                    "model",
                    "effort",
                    "sub_model",
                    "sub_effort",
                    "role",
                    "is_leader",
                    "inherit",
                    "reset_model",
                    "reset_effort",
                    "force",
                ],
                "unexpected_resident_kill_field",
            )?;
            let person_sel = opt_trimmed(a, "person", "missing_person")?
                .ok_or_else(|| Error::Request("missing_person".into()))?;
            let confirmed = opt_bool(a, "confirm_delete_history", "invalid_flag")?.unwrap_or(false);
            let (who, ref_diff) = match resolve_org_person(call, person_sel)? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let id = field(&who, "id")?.to_owned();
            let agent = Store::query_agent(db, &id)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            if agent.project_name.is_some() {
                return Ok(Preview::Unavailable("unassign_resident_before_kill"));
            }
            if has_seat(db, &id)? {
                return Ok(Preview::Unavailable("leave_all_projects_before_kill"));
            }
            if !confirmed {
                return Ok(Preview::Unavailable("confirm_delete_history_required"));
            }
            let mut plan_obj = json!({
                "kind": "person",
                "action": "resident_kill",
                "confirm_delete_history": true,
                "person": {
                    "id": agent.id,
                    "identity": agent.identity,
                    "name": agent.display_name,
                    "revision": agent.name_revision,
                },
                "person_revision": agent.name_revision,
                "impact": {
                    "deletes_identity": true,
                    "deletes_credentials": true,
                    "purges_private_memory": true,
                    "irreversible": true,
                },
                "execution_impact": {
                    "may_trigger_paid_runs": false,
                },
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        _ => invalid("invalid_person_action"),
    }
}

pub(super) fn finish(
    tx: &Transaction<'_>,
    r: &Value,
    req: &Value,
) -> Result<Option<ControlOutcome>> {
    if r["tool"] != "chat_person" {
        return Ok(None);
    }
    let id = field(r, "id")?;
    let e = &r["effect"];
    let action = field(e, "action")?;

    if let Some(saved) = step(tx, id, "person")? {
        return Ok(Some(ControlOutcome::plain(saved)));
    }

    if !req["person_done"].is_object() {
        // Crash recovery for `resident_hire` if `person_hire_db` already committed.
        if action == "resident_hire" {
            if let Some(db_step) = step(tx, id, "person_hire_db")? {
                let agent_id = field(&e["person"], "id")?;
                let proj = field(&e["target"], "project")?;
                let uid = field(&e["target"], "instance")?;
                if let Some(live) = Store::query_agent(tx, agent_id)? {
                    if live.project_name.as_deref() == Some(proj) {
                        if live.lifecycle_status == "starting" {
                            return Ok(Some(ControlOutcome::plain(json!({
                                "person_job": {
                                    "request_id": id,
                                    "action": "resident_hire",
                                    "agent_id": e["person"]["id"],
                                    "project": e["target"]["project"],
                                    "expected_instance": e["target"]["instance"],
                                    "expected_status": e["target"]["status"],
                                    "expected_members_count": e["target"]["members_count"],
                                    "role": e["resident"]["role"],
                                    "is_leader": e["resident"]["is_leader"] == true,
                                    "harness": e["resident"]["harness"],
                                    "model": e["resident"]["model"],
                                    "sub_model": e["resident"]["sub_model"],
                                    "seat_preference": e["seat_preference"],
                                }
                            }))));
                        }
                        let step_val = json!({
                            "kind": "person",
                            "action": "resident_hire",
                            "agent": live.id,
                            "identity": live.identity,
                            "name": live.display_name,
                            "project": proj,
                            "instance": uid,
                            "role": db_step["role"],
                            "is_leader": db_step["is_leader"] == true,
                            "harness": live.harness,
                            "model": live.model,
                            "sub_model": live.sub_model,
                            "status": live.lifecycle_status,
                        });
                        register(tx, id, "person", &step_val)?;
                        return Ok(Some(ControlOutcome::plain(step_val)));
                    }
                }
            }
        }
        // Crash recovery for `resident_restart` if `person_restart_started` already committed.
        if action == "resident_restart" {
            if let Some(started) = step(tx, id, "person_restart_started")? {
                let agent_id = field(&e["person"], "id")?;
                let proj = field(&e["target"], "project")?;
                let uid = field(&e["target"], "instance")?;
                if let Some(live) = Store::query_agent(tx, agent_id)? {
                    if live.project_name.as_deref() == Some(proj) {
                        let prev_ms = started["before_updated_ms"].as_i64().unwrap_or(0);
                        let prev_st = started["before_status"].as_str().unwrap_or("");
                        if live.updated_ms > prev_ms || live.lifecycle_status != prev_st {
                            let step_val = json!({
                                "kind": "person",
                                "action": "resident_restart",
                                "agent": live.id,
                                "identity": live.identity,
                                "name": live.display_name,
                                "project": proj,
                                "instance": uid,
                                "before_status": e["before_status"],
                                "status": live.lifecycle_status,
                            });
                            register(tx, id, "person", &step_val)?;
                            return Ok(Some(ControlOutcome::plain(step_val)));
                        }
                        return Ok(Some(ControlOutcome::plain(json!({
                            "person_job": {
                                "request_id": id,
                                "action": "resident_restart",
                                "agent_id": e["person"]["id"],
                                "project": e["target"]["project"],
                                "expected_instance": e["target"]["instance"],
                                "before_status": e["before_status"],
                            }
                        }))));
                    }
                }
            }
        }
        // Crash recovery for `resident_kill` if DB deletion committed (`person_kill_db`)
        // before credentials removal & memory purge finished.
        if action == "resident_kill" && step(tx, id, "person_kill_db")?.is_some() {
            return Ok(Some(ControlOutcome::plain(json!({
                "person_job": {
                    "request_id": id,
                    "action": "resident_kill",
                    "agent_id": e["person"]["id"],
                    "name": e["person"]["name"],
                    "expected_identity": e["person"]["identity"],
                    "expected_revision": e["person_revision"],
                }
            }))));
        }
        // Crash recovery for `resident_switch` if `role_receipts` already committed.
        if action == "resident_switch" && database::has_table(tx, "role_receipts")? {
            let uid = field(&e["target"], "instance")?;
            let proj = field(&e["target"], "project")?;
            let agent_id = field(&e["person"], "id")?;
            let rkey = format!("chat-{id}-rswitch");
            if let Some(saved_role) = tx
                .query_row(
                    "SELECT response FROM role_receipts WHERE scope=?1 AND request_id=?2",
                    params![uid, rkey],
                    |row| stored_json(row.get(0)?),
                )
                .optional()?
            {
                let updated = Store::query_agent(tx, agent_id)?;
                let switch_res = saved_role["effects"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|ef| ef["result"].as_str())
                    .unwrap_or("configured");
                let step_val = json!({
                    "kind": "person",
                    "action": "resident_switch",
                    "agent": agent_id,
                    "identity": e["person"]["identity"],
                    "name": updated.as_ref().map(|u| u.display_name.as_str()).or_else(|| e["person"]["name"].as_str()),
                    "project": proj,
                    "instance": uid,
                    "harness": updated.as_ref().and_then(|u| u.harness.as_deref()),
                    "model": updated.as_ref().and_then(|u| u.model.as_deref()),
                    "sub_model": updated.as_ref().and_then(|u| u.sub_model.as_deref()),
                    "status": updated.as_ref().map(|u| u.lifecycle_status.as_str()).unwrap_or("idle"),
                    "switch_result": switch_res,
                });
                register(tx, id, "person", &step_val)?;
                return Ok(Some(ControlOutcome::plain(step_val)));
            }
        }
        return Ok(None);
    }

    let done = &req["person_done"];
    if done["request_id"].as_str() != Some(id) || done["action"].as_str() != Some(action) {
        return conflict("person_receipt_mismatch");
    }
    let result_val = done["result"].clone();
    register(tx, id, "person", &result_val)?;
    Ok(Some(ControlOutcome::plain(result_val)))
}

fn issue_spawned_resident(
    tx: &Transaction<'_>,
    r: &Value,
    req: &Value,
    p: &Value,
) -> Result<ControlOutcome> {
    let request_id = field(r, "id")?;
    let id = field(p, "id")?;
    let name = field(p, "name")?;
    if req["issue_id"].as_str() != Some(id) {
        return conflict("unexpected_issuance");
    }
    let agent = Store::insert_agent_record(
        tx,
        id,
        name,
        field(req, "token_hash")?,
        field(req, "credentials_path")?,
    )?;
    if agent.display_name != name {
        return conflict("proposed_name_changed");
    }
    let identity = field(p, "reference")?;
    tx.execute(
        "UPDATE person_profiles SET identity=?1, origin=?2 WHERE agent=?3 AND identity=?4",
        params![
            identity,
            if p["generated"] == true {
                "generated"
            } else {
                "custom"
            },
            id,
            agent.identity
        ],
    )?;
    let contact = address::person(tx, id)?;
    if contact.address.identity != identity {
        return conflict("proposed_identity_changed");
    }
    register(
        tx,
        request_id,
        id,
        &json!({
            "kind": "created",
            "id": id,
            "name": name,
            "identity": identity,
        }),
    )?;
    publish(tx, r, json!({"state": "executing"}))?;
    let record =
        Store::query_agent(tx, id)?.ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
    Ok(ControlOutcome::plain(json!(record)))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    let id = field(r, "id")?;
    let e = &r["effect"];
    let action = field(e, "action")?;

    if action == "resident_spawn" {
        let p = &e["person"];
        let person_id = field(p, "id")?;
        if step(tx, id, person_id)?.is_none() {
            if req["phase"] == "issue" {
                return issue_spawned_resident(tx, r, req, p);
            }
            return Ok(ControlOutcome::plain(json!({
                "issue": {
                    "id": person_id,
                    "name": p["name"],
                }
            })));
        }
        if req["phase"] == "issue" {
            return conflict("unexpected_issuance");
        }
        if !entries(&req["confirmed"]).contains(&p["id"]) {
            return Ok(ControlOutcome::plain(json!({"confirm": person_id})));
        }
        let step_val = json!({
            "kind": "person",
            "action": "resident_spawn",
            "agent": person_id,
            "identity": p["identity"],
            "name": p["name"],
            "status": "idle",
        });
        register(tx, id, "person", &step_val)?;
        let mut out = ControlOutcome::plain(step_val);
        out.events.push(StoreEvent {
            kind: "personal_changed".into(),
            project_name: String::new(),
            agent_id: Some(person_id.to_owned()),
            payload: json!({}),
        });
        return Ok(out);
    }

    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }

    if let Some(saved) = step(tx, id, "person")? {
        return Ok(ControlOutcome::plain(saved));
    }

    match action {
        "rename" => {
            let pid = field(&e["person"], "id")?;
            let want_ident = field(&e["person"], "identity")?;
            let want_rev = e["person"]["revision"]
                .as_i64()
                .ok_or_else(|| Error::Request("invalid_person_revision".into()))?;
            let new_name = field(e, "after_name")?.trim();
            if !valid_display_name(new_name) {
                return invalid("invalid_display_name");
            }
            let (cur_ident, cur_name, cur_rev): (String, String, i64) = tx
                .query_row(
                    "SELECT identity, display_name, revision FROM person_profiles WHERE agent = ?1",
                    [pid],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            if cur_ident != want_ident {
                return conflict("stale_person_identity");
            }
            let req_key = format!("chat-{id}-rename");
            let digest = sha256_hex(&json!([pid, want_ident, want_rev, new_name]).to_string());
            if let Some((old_dig, saved_reply)) = tx
                .query_row(
                    "SELECT digest, reply FROM person_receipts WHERE request_id = ?1",
                    [&req_key],
                    |row| Ok((row.get::<_, String>(0)?, stored_json(row.get(1)?)?)),
                )
                .optional()?
            {
                check_request_match(&old_dig, &digest)?;
                let step_val = json!({
                    "kind": "person",
                    "action": "rename",
                    "agent": pid,
                    "identity": want_ident,
                    "before_name": saved_reply["previous"],
                    "name": saved_reply["person"]["display_name"],
                    "revision": saved_reply["person"]["revision"],
                });
                register(tx, id, "person", &step_val)?;
                return Ok(ControlOutcome::plain(step_val));
            }
            if cur_rev != want_rev {
                return conflict("stale_person_revision");
            }
            tx.execute(
                "UPDATE person_profiles SET display_name = ?1, origin = 'custom', revision = revision + 1 WHERE agent = ?2",
                params![new_name, pid],
            )?;
            tx.execute(
                "UPDATE agents SET name = ?1, updated_ms = ?2 WHERE id = ?3",
                params![new_name, now_ms(), pid],
            )?;
            let new_rev = cur_rev + 1;
            let person_reply = json!({
                "person": {
                    "id": pid,
                    "identity": want_ident,
                    "display_name": new_name,
                    "origin": "custom",
                    "revision": new_rev,
                },
                "previous": cur_name,
                "request_id": req_key,
            });
            tx.execute(
                "INSERT INTO person_receipts VALUES(?1, ?2, ?3, ?4)",
                params![req_key, digest, person_reply.to_string(), now_ms()],
            )?;
            let step_val = json!({
                "kind": "person",
                "action": "rename",
                "agent": pid,
                "identity": want_ident,
                "before_name": cur_name,
                "name": new_name,
                "revision": new_rev,
            });
            register(tx, id, "person", &step_val)?;
            let mut out = ControlOutcome::plain(step_val);
            out.events.push(StoreEvent {
                kind: "personal_changed".into(),
                project_name: String::new(),
                agent_id: Some(pid.to_owned()),
                payload: json!({}),
            });
            Ok(out)
        }

        "leave" => {
            let proj = field(&e["target"], "project")?;
            let uid = field(&e["target"], "instance")?;
            let pid = field(&e["person"], "id")?;
            let want_ident = field(&e["person"], "identity")?;
            let live_ident: Option<String> = tx
                .query_row(
                    "SELECT identity FROM person_profiles WHERE agent = ?1",
                    [pid],
                    |row| row.get(0),
                )
                .optional()?;
            if live_ident.as_deref() != Some(want_ident) {
                return conflict("stale_person_identity");
            }
            let mut outcome = Store::work_tx(
                tx,
                proj,
                "0",
                &json!({
                    "action": "leave",
                    "agent": pid,
                    "version": e["target"]["version"],
                    "expected_instance": uid,
                    "request_id": format!("chat-{id}-leave"),
                }),
                None,
            )?;
            let step_val = json!({
                "kind": "person",
                "action": "leave",
                "agent": pid,
                "identity": want_ident,
                "name": e["person"]["name"],
                "project": proj,
                "instance": uid,
                "board_version": outcome.value["version"],
                "version": outcome.value["version"],
                "other_projects_preserved": e["impact"]["other_projects_count"],
                "preserves_identity": true,
                "preserves_history": true,
            });
            register(tx, id, "person", &step_val)?;
            outcome.value = step_val;
            Ok(outcome)
        }

        "resident_hire" => Ok(ControlOutcome::plain(json!({
            "person_job": {
                "request_id": id,
                "action": "resident_hire",
                "agent_id": e["person"]["id"],
                "project": e["target"]["project"],
                "expected_instance": e["target"]["instance"],
                "expected_status": e["target"]["status"],
                "expected_members_count": e["target"]["members_count"],
                "role": e["resident"]["role"],
                "is_leader": e["resident"]["is_leader"] == true,
                "harness": e["resident"]["harness"],
                "model": e["resident"]["model"],
                "sub_model": e["resident"]["sub_model"],
                "seat_preference": e["seat_preference"],
            }
        }))),

        "resident_switch" => Ok(ControlOutcome::plain(json!({
            "person_job": {
                "request_id": id,
                "action": "resident_switch",
                "agent_id": e["person"]["id"],
                "project": e["target"]["project"],
                "expected_instance": e["target"]["instance"],
                "role_apply": e["role_apply"],
                "create_profile": e["create_profile"],
            }
        }))),

        "resident_fire" => Ok(ControlOutcome::plain(json!({
            "person_job": {
                "request_id": id,
                "action": "resident_fire",
                "agent_id": e["person"]["id"],
                "project": e["target"]["project"],
                "expected_instance": e["target"]["instance"],
                "force": e["force"] == true,
            }
        }))),

        "resident_stop" | "resident_restart" => Ok(ControlOutcome::plain(json!({
            "person_job": {
                "request_id": id,
                "action": action,
                "agent_id": e["person"]["id"],
                "project": e["target"]["project"],
                "expected_instance": e["target"]["instance"],
                "before_status": e["before_status"],
            }
        }))),

        "resident_kill" => Ok(ControlOutcome::plain(json!({
            "person_job": {
                "request_id": id,
                "action": "resident_kill",
                "agent_id": e["person"]["id"],
                "name": e["person"]["name"],
                "expected_identity": e["person"]["identity"],
                "expected_revision": e["person_revision"],
            }
        }))),

        _ => invalid("invalid_person_action"),
    }
}
