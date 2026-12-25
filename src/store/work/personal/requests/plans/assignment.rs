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
    p["id"] == s.trim_start_matches('#')
        || p["name"]
            .as_str()
            .is_some_and(|name| people::fold(name) == people::fold(s))
}

pub(super) fn select(rows: &[Value], name: &str) -> Result<std::result::Result<Value, Preview>> {
    let found = rows.iter().filter(|p| named(p, name)).collect::<Vec<_>>();
    match found.as_slice() {
        [p] => Ok(Ok((*p).clone())),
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
    let who = if a["action"] == "dismiss" {
        models::check_fields(a, &["action", "person"])?;
        let Some(person) = current else {
            return Ok(Preview::Unavailable("no_manager"));
        };
        if a.get("person").is_some() && !named(person, field(a, "person")?) {
            return Ok(Preview::Unavailable("appointment_changed"));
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
        let person = match select(&directory, field(a, "person")?)? {
            Ok(p) => p,
            Err(p) => return Ok(p),
        };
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
    Ok(Preview::Plan(
        json!({"kind":"assignment","action":a["action"],"person":who,
        "before":old,"current":current,"policy":policy,"revoked":revoked}),
    ))
}

pub(super) fn preview(call: &Call<'_>, env: &Value) -> Result<Preview> {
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
            let who = match select(&people, field(a, "person")?)? {
                Ok(p) => p,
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
            Ok(Preview::Plan(
                json!({"kind":"assignment","action":"leader","target":target,
                "person":who,"current":previous,"handover":review["handover"],
                "roots":b.orders.iter().filter(|o|o.parent.is_none()&&!matches!(o.state.as_str(),"ACCEPTED"|"CANCELLED")).count()}),
            ))
        }
        "runtime" => runtime::preview(call, env, &p, &mut b, &people, target),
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
