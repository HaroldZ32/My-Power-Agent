//! Only the local operator can switch resident or service identities. A
//! resident batch commits all choices and revocations together, then records
//! each host result after the transaction. Replays never launch a host.
use super::*;
use crate::secretary::Profile as ServiceProfile;

pub(in crate::store) fn initialize_roles(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "role_preferences")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE role_preferences(
            scope TEXT NOT NULL,owner TEXT NOT NULL,harness TEXT NOT NULL,
            runtime TEXT NOT NULL,PRIMARY KEY(scope,owner,harness));
         CREATE TABLE role_observations(
            scope TEXT NOT NULL,owner TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(scope,owner));
         CREATE TRIGGER resident_preference_cleanup AFTER DELETE ON project_members BEGIN
            DELETE FROM role_preferences WHERE scope!='' AND owner=old.agent_id;
            DELETE FROM role_observations WHERE scope!='' AND owner=old.agent_id;
         END;
         CREATE TABLE role_receipts(
            scope TEXT NOT NULL,request_id TEXT NOT NULL,digest TEXT NOT NULL,
            response TEXT NOT NULL,pending INTEGER NOT NULL,created_ms INTEGER NOT NULL,
            PRIMARY KEY(scope,request_id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::ROLE_WRITER; 2],
    )?;
    tx.commit()
}

pub(in crate::store) fn initialize_effort(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "resident_sub_preferences")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE resident_sub_preferences(
           scope TEXT NOT NULL, owner TEXT NOT NULL, harness TEXT NOT NULL,
           model TEXT, effort TEXT, PRIMARY KEY(scope,owner,harness),
           FOREIGN KEY(scope,owner,harness) REFERENCES role_preferences(scope,owner,harness)
             ON DELETE CASCADE);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::EFFORT_WRITER; 2],
    )?;
    tx.commit()
}

fn sub_preferences(db: &Connection, scope: &str, id: &str) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT harness,model,effort FROM resident_sub_preferences WHERE scope=? AND owner=?",
    )?;
    let mut rows = stmt.query([scope, id])?;
    let mut out = json!({});
    while let Some(r) = rows.next()? {
        out[r.get::<_, String>(0)?] = json!({"model":r.get::<_,Option<String>>(1)?,
            "effort":r.get::<_,Option<String>>(2)?});
    }
    Ok(out)
}

fn remember_sub(
    db: &Connection,
    scope: &str,
    id: &str,
    h: &str,
    model: Option<&str>,
    level: Option<&str>,
) -> Result<()> {
    db.execute(
        "INSERT INTO resident_sub_preferences VALUES(?,?,?,?,?)
        ON CONFLICT(scope,owner,harness) DO UPDATE SET model=excluded.model,effort=excluded.effort",
        params![scope, id, h, model, level],
    )?;
    Ok(())
}

fn preferences(db: &Connection, scope: &str, owner: &str) -> Result<BTreeMap<String, Seat>> {
    let mut st = db.prepare(
        "SELECT harness,runtime FROM role_preferences WHERE scope=? AND owner=? ORDER BY harness",
    )?;
    let mut rows = st.query([scope, owner])?;
    let mut slots = BTreeMap::new();
    while let Some(r) = rows.next()? {
        slots.insert(r.get(0)?, decode(r.get(1)?)?);
    }
    Ok(slots)
}

fn remember(db: &Connection, scope: &str, owner: &str, seat: &Seat) -> Result<()> {
    db.execute(
        "INSERT INTO role_preferences VALUES(?,?,?,?) ON CONFLICT(scope,owner,harness)
                DO UPDATE SET runtime=excluded.runtime",
        params![scope, owner, seat.harness, json!(seat).to_string()],
    )?;
    Ok(())
}

pub(in crate::store) fn bind_hired_seat(
    db: &Connection,
    uid: &str,
    owner: &str,
    seat_json: &Value,
    sub_model: Option<&str>,
) -> Result<()> {
    let seat: Seat = decode(seat_json.to_string())?;
    remember(db, uid, owner, &seat)?;
    if sub_model.is_some() {
        remember_sub(db, uid, owner, &seat.harness, sub_model, None)?;
    }
    Ok(())
}

pub(super) fn references(db: &Connection, id: &str, out: &mut Vec<Value>) -> Result<()> {
    let mut st=db.prepare("SELECT r.scope,r.owner,r.harness,r.runtime,i.project FROM role_preferences r
          LEFT JOIN project_instances i ON r.scope=i.uid WHERE json_extract(r.runtime,'$.profile_id')=?
          ORDER BY r.scope,r.owner,r.harness")?;
    let mut rows = st.query([id])?;
    while let Some(row) = rows.next()? {
        let scope: String = row.get(0)?;
        let runtime: Value = stored_json(row.get(3)?)?;
        out.push(
            json!({"kind":if scope.is_empty(){"service"}else{"resident"},
            "instance":scope,"agent":row.get::<_,String>(1)?,"harness":row.get::<_,String>(2)?,
            "project":row.get::<_,Option<String>>(4)?,"revision":runtime["revision"]}),
        );
    }
    Ok(())
}

// The old switch API preserves omitted fields, even across harnesses. A
// model or harness override detaches the binding, a sub-model edit does not.
pub(in crate::store) fn sync_switch(
    db: &Connection,
    agent: &AgentRecord,
    harness: &str,
    model: Option<String>,
    explicit: bool,
    sub_model: Option<&str>,
) -> Result<()> {
    let project = agent
        .project_name
        .as_deref()
        .ok_or_else(|| Error::Conflict("agent_not_hired".into()))?;
    let uid = knowledge::uid(db, project)?;
    let subs = sub_preferences(db, &uid, &agent.id)?;
    let slots = preferences(db, &uid, &agent.id)?;
    if let Some(old) = &agent.harness {
        let seat = Seat::native(old, agent.model.clone());
        if !slots.contains_key(&seat.harness) {
            remember(db, &uid, &agent.id, &seat)?;
        }
        if subs.get(&seat.harness).is_none() {
            remember_sub(
                db,
                &uid,
                &agent.id,
                &seat.harness,
                agent.sub_model.as_deref(),
                None,
            )?;
        }
    }
    let mut target = Seat::native(harness, model);
    let h = &target.harness;
    if explicit {
        // A legacy switch names a native selection even if the model ID
        // matches a saved profile. Carry only the omitted effort for that
        // exact harness/model. A sub-model-only edit leaves the seat alone.
        if let Some(prior) = slots.get(h).filter(|slot| slot.model == target.model) {
            target.effort.clone_from(&prior.effort);
        }
        remember(db, &uid, &agent.id, &target)?;
    }
    if slots.contains_key(h) || explicit || agent.harness.is_some() {
        let saved = &subs[h];
        if saved["model"] != json!(sub_model) || saved.is_null() {
            remember_sub(db, &uid, &agent.id, h, sub_model, None)?;
        }
    }
    Ok(())
}

fn service_profile(profile: &ServiceProfile) -> Result<Seat> {
    let mut seat = Seat::native(&profile.harness, profile.model.clone());
    seat.effort = models::effort(&seat.harness, seat.model.as_deref(), &json!(profile.effort))?;
    if profile.profile_id.is_some() || profile.revision.is_some() {
        seat.profile = Some(models::Binding::from_request(&json!(profile))?);
    }
    Ok(seat)
}

pub(super) fn preserve_service(
    raw: &Value,
    old: Option<&ServiceProfile>,
    next: Option<&mut ServiceProfile>,
) -> Result<()> {
    if let (Some(old), Some(next)) = (old, next) {
        if old.effort.is_some() && raw.get("effort").is_none() {
            if old.harness != next.harness
                || old.model != next.model
                || old.profile_id != next.profile_id
                || old.revision != next.revision
            {
                return conflict("reselect_effort");
            }
            next.effort.clone_from(&old.effort);
        }
    }
    Ok(())
}

pub(super) fn sync_service(
    db: &Connection,
    role: &str,
    old: Option<&ServiceProfile>,
    profile: Option<&ServiceProfile>,
) -> Result<()> {
    if let Some(old) = old {
        let slots = preferences(db, "", role)?;
        let prior = service_profile(old)?;
        if !slots.contains_key(&prior.harness) {
            remember(db, "", role, &prior)?;
        }
    }
    if let Some(profile) = profile {
        let seat = service_profile(profile)?;
        if let Some(binding) = &seat.profile {
            let resolved = binding.resolve(db)?;
            if resolved.harness != seat.harness
                || resolved.model != seat.model
                || resolved.effort != seat.effort
            {
                return conflict("profile_binding_mismatch");
            }
            remember(db, "", role, &resolved)?;
        } else {
            seat.available(db)?;
            remember(db, "", role, &seat)?;
        }
    }
    Ok(())
}

// Service settings belong to a role. A host report belongs to the person
// who held it at launch, including the manager's particular term of office.
fn service_appointment(db: &Connection, role: &str) -> Result<Option<Value>> {
    let (id, epoch) = match role {
        "secretary" => (secretary_id(db)?, None),
        "manager" => {
            let m = director::appointment(db)?;
            let Some(agent) = m["agent"].as_str() else {
                return Ok(None);
            };
            if !director::authority::in_term(&m["policy"], now_ms()) {
                return Ok(None);
            }
            (agent.to_owned(), m["epoch"].as_i64())
        }
        _ => return Ok(None),
    };
    let identity: Option<String> = db
        .query_row(
            "SELECT identity FROM person_profiles WHERE agent=?",
            [&id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(identity.map(|identity| json!({"person_id":id,"identity":identity,"epoch":epoch})))
}

fn observations(db: &Connection, scope: &str) -> Result<Value> {
    let mut st = db.prepare("SELECT owner,body FROM role_observations WHERE scope=?")?;
    let mut rows = st.query([scope])?;
    let mut out = json!({});
    while let Some(row) = rows.next()? {
        let owner: String = row.get(0)?;
        let mut report = stored_json(row.get(1)?)?;
        if scope.is_empty() {
            // Legacy role-only rows have no reliable personal attribution.
            // Keep the internal identity out of service.list.
            let Some(appointment) = service_appointment(db, &owner)? else {
                continue;
            };
            if report.as_object_mut().and_then(|r| r.remove("appointment")) != Some(appointment) {
                continue;
            }
        }
        out[owner] = report;
    }
    Ok(out)
}

pub(super) fn observe(
    db: &mut Connection,
    project: Option<&str>,
    owner: &str,
    version: Option<i64>,
    appointment: Option<&Value>,
    session: &str,
    report: &crate::orchestrator::environment::SessionReport,
) -> Result<ControlOutcome> {
    let tx = db.transaction()?;
    if project.is_none() && owner == "personal" {
        let Some(appt) = appointment else {
            return conflict("stale_role_session");
        };
        let person_id = field(appt, "person_id")?;
        let identity = field(appt, "identity")?;
        let contact = address::person(&tx, person_id)?;
        if contact.address.identity != identity
            || person_id == "0"
            || person_id == secretary_id(&tx)?
        {
            return conflict("stale_role_session");
        }
        let (view, seat_obj) = personal::profile::selected(&tx, &contact.address)?;
        if view["fingerprint"] != appt["fingerprint"] || view["version"].as_i64() != version {
            return conflict("stale_role_session");
        }
        let mut seat = json!(seat_obj);
        seat["appointment"] = appt.clone();
        let outcome = save_observation(&tx, "chat", identity, session, &seat, report)?;
        tx.commit()?;
        return Ok(outcome);
    }
    let seat = launch(&tx, project, owner, version)?.value;
    if appointment != seat.get("appointment") {
        return conflict("stale_role_session");
    }
    let scope = if let Some(name) = project {
        let current = Store::query_agent(&tx, owner)?
            .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
        if current.host_session_id.as_deref() != Some(session) {
            return conflict("stale_role_session");
        }
        knowledge::uid(&tx, name)?
    } else {
        String::new()
    };
    let outcome = save_observation(&tx, &scope, owner, session, &seat, report)?;
    tx.commit()?;
    Ok(outcome)
}

pub(super) fn observe_failed_launch(
    db: &Connection,
    project: &str,
    owner: &str,
    nonce_hash: &str,
    session: &str,
    report: &crate::orchestrator::environment::SessionReport,
) -> Result<ControlOutcome> {
    // A failed launch never owns host_session_id. Its captain nonce binds
    // the observation to one attempt, even across same-model restarts.
    // The host may have completed its handshake before rejecting effort.
    let seat = launch(db, Some(project), owner, None)?.value;
    let current: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_nonces WHERE rowid=(
            SELECT max(rowid) FROM session_nonces WHERE agent_id=?1 AND role='captain'
         ) AND project_name=?2 AND harness=?3 AND nonce_hash=?4 AND revoked=0 AND expires_ms>?5)",
        params![
            owner,
            project,
            seat["harness"].as_str(),
            nonce_hash,
            now_ms()
        ],
        |row| row.get(0),
    )?;
    if !current {
        return conflict("stale_role_session");
    }
    save_observation(
        db,
        &knowledge::uid(db, project)?,
        owner,
        session,
        &seat,
        report,
    )
}

fn save_observation(
    db: &Connection,
    scope: &str,
    owner: &str,
    session: &str,
    seat: &Value,
    report: &crate::orchestrator::environment::SessionReport,
) -> Result<ControlOutcome> {
    let report = json!(report);
    let mut info = json!({"run":session,"harness":seat["harness"],"requested":seat["model"],
        "actual":report["model"],"model_version":report["model_version"],
        "sent_effort":report["sent_effort"], "effort":report["effort"],
        "effort_status":report["effort_status"],
        "requested_effort":seat["effort"],"requested_sub_effort":seat["sub_effort"],
        "profile_id":seat["profile_id"],"profile_revision":seat["revision"],"observed_ms":now_ms()});
    if let Some(appointment) = seat.get("appointment") {
        info["appointment"] = appointment.clone();
    }
    db.execute(
        "INSERT INTO role_observations VALUES(?,?,?) ON CONFLICT(scope,owner)
        DO UPDATE SET body=excluded.body",
        params![scope, owner, info.to_string()],
    )?;
    // Return the sanitized snapshot accepted by the session/nonce check.
    // Looking up the last observation later could pick up another attempt.
    Ok(ControlOutcome::plain(if scope.is_empty() {
        json!({})
    } else {
        info
    }))
}

pub(super) fn services(db: &Connection) -> Result<Value> {
    let mut out = service_settings(db)?;
    out["runtime_observations"] = observations(db, "")?;
    Ok(out)
}

fn service_settings(db: &Connection) -> Result<Value> {
    let (version, policy): (i64, Value) = db.query_row(
        "SELECT version,policy FROM secretary_service WHERE slot=1",
        [],
        |r| Ok((r.get(0)?, stored_json(r.get(1)?)?)),
    )?;
    let mut out = json!({"version":version,"seats":{},"preferences":{},"runtime_errors":{}});
    for role in ["secretary", "manager"] {
        let mut slots = preferences(db, "", role)?;
        if let Some(profile) = decode::<Option<ServiceProfile>>(policy[role].to_string())? {
            let old = service_profile(&profile)?;
            let saved = slots
                .entry(old.harness.clone())
                .or_insert_with(|| old.clone());
            if saved.harness != old.harness
                || saved.model != old.model
                || saved.effort != old.effort
                || saved.profile != old.profile
            {
                return conflict("profile_binding_mismatch");
            }
            if let Err(e) = saved.available(db) {
                out["runtime_errors"][role] = json!(e.code());
            }
            out["seats"][role] = json!(saved);
        } else {
            out["seats"][role] = Value::Null;
        }
        out["preferences"][role] = json!(slots);
    }
    Ok(out)
}

fn resident(
    db: &Connection,
    uid: &str,
    member: &ProjectMemberRecord,
) -> Result<(Seat, BTreeMap<String, Seat>)> {
    let mut slots = preferences(db, uid, &member.agent_id)?;
    let current = Seat::native(&member.harness, member.model.clone());
    let old = slots
        .entry(current.harness.clone())
        .or_insert_with(|| current.clone())
        .clone();
    if old.harness != current.harness || old.model != current.model {
        return conflict("profile_binding_mismatch");
    }
    Ok((old, slots))
}

pub(super) fn residents(db: &Connection, p: &ProjectRecord, uid: &str) -> Result<Value> {
    let mut out = json!({"project":p.name,"instance":uid,"status":p.status,"leader":p.leader_id,
           "seats":{},"sub_models":{},"sub_efforts":{},"sub_preferences":{},"preferences":{},"runtime_errors":{},"version":models::version(db)?});
    out["runtime_observations"] = observations(db, uid)?;
    for m in &p.members {
        let (old, slots) = resident(db, uid, m)?;
        if let Err(e) = old.available(db) {
            out["runtime_errors"][&m.agent_id] = json!(e.code());
        }
        out["seats"][&m.agent_id] = json!(old);
        out["preferences"][&m.agent_id] = json!(slots);
        out["sub_models"][&m.agent_id] = json!(m.sub_model);
        let subs = sub_preferences(db, uid, &m.agent_id)?;
        let sub = &subs[&old.harness];
        if sub.is_object() && sub["model"] != json!(m.sub_model) {
            return conflict("sub_model_binding_mismatch");
        }
        out["sub_efforts"][&m.agent_id] = sub["effort"].clone();
        out["sub_preferences"][&m.agent_id] = subs;
    }
    Ok(out)
}

pub(super) fn launch(
    db: &Connection,
    project: Option<&str>,
    owner: &str,
    version: Option<i64>,
) -> Result<ControlOutcome> {
    let mut sub = None;
    let seat = if let Some(name) = project {
        let p = Store::query_project(db, name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let member = p
            .members
            .iter()
            .find(|m| m.agent_id == owner)
            .ok_or_else(|| Error::Conflict("agent_not_hired".into()))?;
        let uid = knowledge::uid(db, name)?;
        let runtime = resident(db, &uid, member)?.0;
        let prefs = sub_preferences(db, &uid, owner)?;
        let saved = &prefs[&runtime.harness];
        if saved.is_object() && saved["model"] != json!(member.sub_model) {
            return conflict("sub_model_binding_mismatch");
        }
        sub = Some((
            member.sub_model.clone(),
            saved["effort"].clone(),
            uid,
            member.hired_ms,
        ));
        runtime
    } else {
        let state = service_settings(db)?;
        if state["version"].as_i64() != version {
            return conflict("secretary_policy_changed");
        }
        decode(state["seats"][owner].to_string())?
    };
    seat.available(db)?;
    let mut result = json!(seat);
    if let Some((model, effort, instance, hired_ms)) = sub {
        result["sub_model"] = json!(model);
        result["sub_effort"] = effort;
        result["resident_binding"] = json!(sha256_hex(
            &json!([instance, owner, hired_ms, result]).to_string()
        ));
    } else {
        result["appointment"] = service_appointment(db, owner)?
            .ok_or_else(|| Error::Conflict("stale_role_session".into()))?;
    }
    Ok(ControlOutcome::plain(result))
}

fn impact(db: &Connection, p: &ProjectRecord, id: &str) -> Result<(Value, String)> {
    let agent =
        Store::query_agent(db, id)?.ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
    let ids = |sql: &str| -> Result<Vec<String>> {
        let mut st = db.prepare(sql)?;
        let list = st
            .query_map([id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(list)
    };
    let subs=ids("SELECT id FROM subagents WHERE captain_id=? AND status IN ('queued','running') ORDER BY id")?;
    let jobs =
        ids("SELECT id FROM exec_jobs WHERE owner_agent_id=? AND status='running' ORDER BY id")?;
    let nonce = ids(
        "SELECT nonce_hash FROM session_nonces WHERE agent_id=? AND revoked=0 ORDER BY nonce_hash",
    )?;
    let fingerprint = sha256_hex(
        &json!([
            p.status,
            agent.host_session_id,
            agent.pid,
            agent.subagent_pid,
            nonce,
            subs,
            jobs
        ])
        .to_string(),
    );
    Ok((
        json!({"active_subagents":subs.len(),"active_exec_jobs":jobs.len(),"status":agent.lifecycle_status,
            "restart":agent.lifecycle_status!="stopped"}),
        fingerprint,
    ))
}

fn preview(
    db: &Connection,
    p: Option<&ProjectRecord>,
    state: &Value,
    r: &Value,
    installed: &[&str],
) -> Result<Value> {
    models::check_fields(
        r,
        &[
            "action",
            "project",
            "expected_instance",
            "version",
            "request_id",
            "preview",
            "changes",
            "expected_appointment",
        ],
    )?;
    if r["version"] != state["version"] {
        return conflict(if p.is_some() {
            "stale_catalog_version"
        } else {
            "secretary_policy_changed"
        });
    }
    let changes = r["changes"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= if p.is_some() { 256 } else { 1 })
        .ok_or_else(|| Error::Request("invalid_runtime_changes".into()))?;
    let mut seen = BTreeSet::new();
    let mut effects = Vec::new();
    let mut guards = Vec::new();
    let uid = state["instance"].as_str().unwrap_or_default();
    for change in changes {
        let id = field(change, "agent")?;
        if !seen.insert(id) {
            return invalid("duplicate_agent");
        }
        if !state["seats"].as_object().unwrap().contains_key(id) {
            return invalid("agent_not_in_project");
        }
        let mut item = change.clone();
        let mut effect = json!({"agent":id,"old":state["seats"][id]});
        if let Some(p) = p {
            let (restart, guard) = impact(db, p, id)?;
            guards.push(guard);
            item.as_object_mut().unwrap().remove("sub_model");
            item.as_object_mut().unwrap().remove("sub_effort");
            effect["impact"] = restart;
            effect["old_sub_model"] = state["sub_models"][id].clone();
            effect["old_sub_effort"] = state["sub_efforts"][id].clone();
        } else {
            effect["after_session"] = json!(true);
        }
        if p.is_none() && flag(&item, "clear")? {
            models::check_fields(&item, &["agent", "clear"])?;
            effect["new"] = Value::Null;
            effect["source"] = json!("clear");
        } else {
            let (new, source) = environment::selection(
                db,
                uid,
                if state["leader"] == id {
                    "leader"
                } else {
                    "member"
                },
                &decode(state["preferences"][id].to_string())?,
                &item,
            )?;
            if !installed.contains(&new.harness.as_str()) {
                return invalid("harness_not_installed");
            }
            effect["latest_revision"] =
                json!(new.profile.as_ref().map(|b| b.latest(db)).transpose()?);
            if p.is_some() {
                let prior = &state["sub_preferences"][id][&new.harness];
                let switching = state["seats"][id]["harness"] != new.harness
                    || state["seats"][id]["source_ref"] != json!(new.source_ref);
                effect["sub_login_changed"] = json!(switching);
                let restoring = switching && source == "preference" && prior.is_object();
                let model = match change.get("sub_model") {
                    Some(v) => json!(models::model(&json!({"model":v}))?),
                    None if restoring => prior["model"].clone(),
                    // Legacy clients omit the child override to retain its
                    // native ID. The review binds it to the new login, and
                    // an explicit level still needs a fresh decision below.
                    None => effect["old_sub_model"].clone(),
                };
                let level = match change.get("sub_effort") {
                    Some(v) => v,
                    None if restoring && model == prior["model"] => &prior["effort"],
                    None if !switching && model == effect["old_sub_model"] => {
                        &effect["old_sub_effort"]
                    }
                    None if effect["old_sub_effort"].is_string() => {
                        return conflict("reselect_sub_effort")
                    }
                    None => &Value::Null,
                };
                let level = models::effort(&new.harness, model.as_str(), level)?;
                models::check_effort_login(
                    &new.harness,
                    level.as_deref(),
                    new.source_ref.as_ref(),
                )?;
                effect["sub_effort"] = json!(level);
                effect["sub_model"] = model;
            }
            effect["new"] = json!(new);
            effect["source"] = json!(source);
        }
        effects.push(effect);
    }
    let roster = p.map(|p| {
        p.members
            .iter()
            .map(|m| (&m.agent_id, m.hired_ms, m.is_leader, &m.role))
            .collect::<Vec<_>>()
    });
    let mut result = json!({"instance":state["instance"],"project":state["project"],"version":state["version"],"changes":changes,"effects":effects});
    if let Some(expected) = r.get("expected_appointment") {
        result["expected_appointment"] = expected.clone();
    }
    result["preview"] = json!(sha256_hex(
        &json!([result, guards, roster, models::version(db)?]).to_string()
    ));
    Ok(result)
}

fn scope(r: &Value, service: bool) -> Result<&str> {
    if service {
        if r.get("project").is_some() || r.get("expected_instance").is_some() {
            return invalid("invalid_service_scope");
        }
        Ok("")
    } else {
        field(r, "expected_instance")
    }
}

pub(super) fn request(
    db: &mut Connection,
    r: &Value,
    installed: &[&str],
) -> Result<ControlOutcome> {
    if r.to_string().len() > 65536 {
        return invalid("request_too_large");
    }
    let tx = db.transaction()?;
    let (kind, action) = field(r, "action")?
        .split_once('.')
        .ok_or_else(|| Error::Request("invalid_role_action".into()))?;
    let service = match kind {
        "resident" => false,
        "service" => true,
        _ => return invalid("invalid_role_action"),
    };
    let project = if service {
        None
    } else {
        let name = field(r, "project")?;
        let p = Store::query_project(&tx, name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if !matches!(p.status.as_str(), "active" | "paused") {
            return conflict("inactive_project");
        }
        Some(p)
    };
    let uid = match &project {
        Some(p) => knowledge::uid(&tx, &p.name)?,
        None => String::new(),
    };
    if action != "list" && scope(r, service)? != uid {
        return conflict("stale_project_instance");
    }
    let write = matches!(action, "apply" | "forget");
    let key = if write { field(r, "request_id")? } else { "" };
    let digest = sha256_hex(&r.to_string());
    if write {
        validate_request_id(key)?;
        if let Some((saved, reply)) = tx
            .query_row(
                "SELECT digest,response FROM role_receipts WHERE scope=? AND request_id=?",
                params![uid, key],
                |r| Ok((r.get::<_, String>(0)?, stored_json(r.get(1)?)?)),
            )
            .optional()?
        {
            check_request_match(&saved, &digest)?;
            return Ok(ControlOutcome::plain(reply));
        }
    }
    let mut state = match &project {
        Some(p) => residents(&tx, p, &uid)?,
        None => services(&tx)?,
    };
    if action == "list" {
        if project.is_some() {
            state["runtime_defaults"] = models::defaults_preview(&tx, &uid)?;
        }
        return Ok(ControlOutcome::plain(state));
    }
    workspace::check_appointment(&tx, r, Some((kind, &uid)))?;
    let mut outcome = ControlOutcome::plain(Value::Null);
    let mut launches = Vec::new();
    let mut reply = if action == "forget" {
        models::check_fields(
            r,
            &[
                "action",
                "project",
                "expected_instance",
                "version",
                "request_id",
                "agent",
                "harness",
                "expected",
                "expected_appointment",
            ],
        )?;
        let id = field(r, "agent")?;
        let h = models::harness(r)?;
        let prior = &state["preferences"][id][&h];
        if r["version"] != state["version"] || !prior.is_object() || prior != &r["expected"] {
            return conflict("role_preference_changed");
        }
        if state["seats"][id]["harness"] == h {
            return conflict("replace_active_binding_first");
        }
        tx.execute(
            "DELETE FROM role_preferences WHERE scope=? AND owner=? AND harness=?",
            params![uid, id, h],
        )?;
        json!({"agent":id,"forgotten":prior})
    } else {
        if !matches!(action, "apply" | "preview") {
            return invalid("invalid_role_action");
        }
        let mut receipt = preview(&tx, project.as_ref(), &state, r, installed)?;
        if action == "preview" {
            return Ok(ControlOutcome::plain(receipt));
        }
        if receipt["preview"] != r["preview"] {
            return conflict("role_preview_changed");
        }
        for effect in receipt["effects"].as_array_mut().unwrap() {
            let id = field(effect, "agent")?.to_owned();
            let new: Option<Seat> = decode(effect["new"].to_string())?;
            if service {
                let profile = new.map(|s| ServiceProfile {
                    harness: s.harness,
                    model: s.model,
                    effort: s.effort,
                    profile_id: s.profile.as_ref().map(|b| b.profile_id.clone()),
                    revision: s.profile.map(|b| b.revision),
                });
                let mut profile = json!(profile);
                if profile.is_object() {
                    profile["effort"] = effect["new"]["effort"].clone();
                }
                let response = Store::secretary_tx(
                    &tx,
                    &json!({"action":"profile","role":id,"version":r["version"],"profile":profile}),
                )?;
                outcome.events.extend(response.events);
                effect["policy_version"] = json!(state["version"].as_i64().unwrap() + 1);
                effect["result"] = json!("next_session");
            } else {
                let new = new.ok_or_else(|| Error::Request("missing_runtime".into()))?;
                let switched = Store::switch_tx(
                    &tx,
                    id.clone(),
                    Some(new.harness.clone()),
                    Some(new.model.clone()),
                    Some(decode(effect["sub_model"].to_string())?),
                )?;
                remember(&tx, &uid, &id, &new)?;
                remember_sub(
                    &tx,
                    &uid,
                    &id,
                    &new.harness,
                    effect["sub_model"].as_str(),
                    effect["sub_effort"].as_str(),
                )?;
                outcome.events.extend(switched.events);
                launches.push(switched.value);
                effect["result"] = json!("pending");
            }
        }
        receipt
    };
    reply["request_id"] = json!(key);
    tx.execute(
        "INSERT INTO role_receipts VALUES (?,?,?,?,?,?)",
        params![
            uid,
            key,
            digest,
            reply.to_string(),
            launches.len() as i64,
            now_ms()
        ],
    )?;
    tx.commit()?;
    if !launches.is_empty() {
        reply["_launch"] = json!(launches);
    }
    outcome.value = reply;
    Ok(outcome)
}

pub(super) fn finish(
    db: &mut Connection,
    uid: &str,
    key: &str,
    id: &str,
    status: &str,
    reason: Option<&str>,
    observation: crate::orchestrator::ResidentObservation,
) -> Result<ControlOutcome> {
    let tx = db.transaction()?;
    let mut response: Value = tx.query_row(
        "SELECT response FROM role_receipts WHERE scope=? AND request_id=?",
        [uid, key],
        |row| stored_json(row.get(0)?),
    )?;
    let effect = response["effects"]
        .as_array_mut()
        .and_then(|effects| {
            effects
                .iter_mut()
                .find(|e| e["agent"] == id && e["result"] == "pending")
        })
        .ok_or_else(|| Error::Conflict("role_result_already_recorded".into()))?;
    effect["result"] = json!(status);
    effect["reason"] = json!(reason);
    if let Some(info) = observation.0 {
        effect["observation"] = info;
    }
    tx.execute("UPDATE role_receipts SET response=?,pending=pending-1 WHERE scope=? AND request_id=? AND pending>0",params![response.to_string(),uid,key])?;
    tx.commit()?;
    Ok(ControlOutcome::plain(response))
}

pub(super) fn recover(db: &mut Connection) -> Result<()> {
    let tx = db.transaction()?;
    {
        let mut st =
            tx.prepare("SELECT scope,request_id,response FROM role_receipts WHERE pending>0")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let mut response: Value = stored_json(r.get(2)?)?;
            for item in response["effects"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .filter(|e| e["result"] == "pending")
            {
                item["result"] = json!("interrupted");
                item["reason"] = json!("restart_not_confirmed");
            }
            tx.execute(
                "UPDATE role_receipts SET response=?,pending=0 WHERE scope=? AND request_id=?",
                params![
                    response.to_string(),
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                ],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub(in crate::store::work) fn preview_request(
    db: &Connection,
    r: &Value,
    installed: &[&str],
) -> Result<Value> {
    let (kind, action) = field(r, "action")?
        .split_once('.')
        .ok_or_else(|| Error::Request("invalid_role_action".into()))?;
    let service = match kind {
        "resident" => false,
        "service" => true,
        _ => return invalid("invalid_role_action"),
    };
    let project = if service {
        None
    } else {
        let name = field(r, "project")?;
        let p = Store::query_project(db, name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if !matches!(p.status.as_str(), "active" | "paused") {
            return conflict("inactive_project");
        }
        Some(p)
    };
    let uid = match &project {
        Some(p) => knowledge::uid(db, &p.name)?,
        None => String::new(),
    };
    if action != "list" && scope(r, service)? != uid {
        return conflict("stale_project_instance");
    }
    let mut state = match &project {
        Some(p) => residents(db, p, &uid)?,
        None => services(db)?,
    };
    if action == "list" {
        if project.is_some() {
            state["runtime_defaults"] = models::defaults_preview(db, &uid)?;
        }
        return Ok(state);
    }
    workspace::check_appointment(db, r, Some((kind, &uid)))?;
    if action != "preview" {
        return invalid("invalid_role_action");
    }
    preview(db, project.as_ref(), &state, r, installed)
}

pub(in crate::store::work) fn apply_service_or_forget_tx(
    tx: &rusqlite::Transaction<'_>,
    r: &Value,
    installed: &[&str],
) -> Result<ControlOutcome> {
    let (kind, action) = field(r, "action")?
        .split_once('.')
        .ok_or_else(|| Error::Request("invalid_role_action".into()))?;
    let service = match kind {
        "resident" if action == "forget" => false,
        "service" if action == "apply" => true,
        _ => return invalid("invalid_role_action"),
    };
    let project = if service {
        None
    } else {
        let name = field(r, "project")?;
        let p = Store::query_project(tx, name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if !matches!(p.status.as_str(), "active" | "paused") {
            return conflict("inactive_project");
        }
        Some(p)
    };
    let uid = match &project {
        Some(p) => knowledge::uid(tx, &p.name)?,
        None => String::new(),
    };
    if scope(r, service)? != uid {
        return conflict("stale_project_instance");
    }
    let key = field(r, "request_id")?;
    let digest = sha256_hex(&r.to_string());
    validate_request_id(key)?;
    if let Some((saved, reply)) = tx
        .query_row(
            "SELECT digest,response FROM role_receipts WHERE scope=? AND request_id=?",
            params![uid, key],
            |row| Ok((row.get::<_, String>(0)?, stored_json(row.get(1)?)?)),
        )
        .optional()?
    {
        check_request_match(&saved, &digest)?;
        return Ok(ControlOutcome::plain(reply));
    }
    let state = match &project {
        Some(p) => residents(tx, p, &uid)?,
        None => services(tx)?,
    };
    workspace::check_appointment(tx, r, Some((kind, &uid)))?;
    let mut outcome = ControlOutcome::plain(Value::Null);
    let mut reply = if action == "forget" {
        models::check_fields(
            r,
            &[
                "action",
                "project",
                "expected_instance",
                "version",
                "request_id",
                "agent",
                "harness",
                "expected",
                "expected_appointment",
            ],
        )?;
        let id = field(r, "agent")?;
        let h = models::harness(r)?;
        let prior = &state["preferences"][id][&h];
        if r["version"] != state["version"] || !prior.is_object() || prior != &r["expected"] {
            return conflict("role_preference_changed");
        }
        if state["seats"][id]["harness"] == h {
            return conflict("replace_active_binding_first");
        }
        tx.execute(
            "DELETE FROM role_preferences WHERE scope=? AND owner=? AND harness=?",
            params![uid, id, h],
        )?;
        json!({"agent":id,"forgotten":prior})
    } else {
        let mut receipt = preview(tx, None, &state, r, installed)?;
        if receipt["preview"] != r["preview"] {
            return conflict("role_preview_changed");
        }
        for effect in receipt["effects"].as_array_mut().unwrap() {
            let id = field(effect, "agent")?.to_owned();
            let new: Option<Seat> = decode(effect["new"].to_string())?;
            let profile = new.map(|s| ServiceProfile {
                harness: s.harness,
                model: s.model,
                effort: s.effort,
                profile_id: s.profile.as_ref().map(|b| b.profile_id.clone()),
                revision: s.profile.map(|b| b.revision),
            });
            let mut profile = json!(profile);
            if profile.is_object() {
                profile["effort"] = effect["new"]["effort"].clone();
            }
            let response = Store::secretary_tx(
                tx,
                &json!({"action":"profile","role":id,"version":r["version"],"profile":profile}),
            )?;
            outcome.events.extend(response.events);
            effect["policy_version"] = json!(state["version"].as_i64().unwrap() + 1);
            effect["result"] = json!("next_session");
        }
        receipt
    };
    reply["request_id"] = json!(key);
    tx.execute(
        "INSERT INTO role_receipts VALUES (?,?,?,?,0,?)",
        params![uid, key, digest, reply.to_string(), now_ms()],
    )?;
    outcome.value = reply;
    Ok(outcome)
}

pub(super) fn service_seat(db: &Connection, role: &str) -> Result<(i64, Seat)> {
    let state = service_settings(db)?;
    if !state["seats"][role].is_object() {
        return conflict("service_host_not_configured");
    }
    let seat: Seat = decode(state["seats"][role].to_string())?;
    seat.available(db)?;
    Ok((state["version"].as_i64().unwrap(), seat))
}
