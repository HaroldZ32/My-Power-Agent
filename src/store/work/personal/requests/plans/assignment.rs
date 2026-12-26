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
    let p = Store::query_project(db, &name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut b = Board::load(db, &p)?;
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
            models::check_fields(a, &["action", "project", "person"])?;
            let uid = field(&target, "instance")?;
            let (who, ref_diff) = match select_for_turn(
                db,
                call.turn,
                &people,
                field(a, "person")?,
                Some((&name, uid)),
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
            let previous = people.iter().find(|v| v["role"] == "leader");
            let mut plan_obj = json!({"kind":"assignment","action":"leader","target":target,
                "person":who,"current":previous,"handover":review["handover"],
                "roots":b.orders.iter().filter(|o|o.parent.is_none()&&!matches!(o.state.as_str(),"ACCEPTED"|"CANCELLED")).count()});
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }
        "runtime" => runtime::preview(call, env, prior, &p, &mut b, &people, target),
        _ => invalid("invalid_assignment"),
    }
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let e = &r["effect"];
    let target = &e["target"];
    let id = field(r, "id")?;
    let person = e["person"]["id"].as_str();
    let mut outcome = match field(e, "action")? {
        "appoint" | "dismiss" => {
            let mut change = director::replace_appointment(tx, person, &e["policy"])?;
            change.value = json!({"agent":change.value["agent"],"epoch":change.value["epoch"],"expires_ms":e["policy"]["expires_ms"]});
            change
        }
        "leader" => Store::work_tx(
            tx,
            field(target, "project")?,
            "0",
            &json!({"action":"leader","agent":person,"version":target["version"],
            "expected_instance":target["instance"],"request_id":format!("chat-{id}-leader")}),
            None,
        )?,
        "runtime" => runtime::apply(tx, id, e, &req["platform"])?,
        _ => return invalid("invalid_assignment"),
    };
    outcome.value = json!({"kind":"assignment","action":e["action"],"agent":person,"project":target["project"],
        "count":entries(&e["seats"]).len(),"epoch":outcome.value["epoch"],"version":outcome.value["version"],
        "expires_ms":outcome.value["expires_ms"],"created_profiles":entries(&e["create"]).len(),
        "after_run":entries(&e["seats"]).iter().filter(|s|s["after_run"].is_string()).count()});
    register(tx, id, "assignment", &outcome.value)?;
    Ok(outcome)
}
