//! Persist and authorize each delegation on the mailbox actor. Only the
//! filesystem import runs outside the transaction, with its own durable ID.
use super::*;
use crate::secretary::Policy;
use rusqlite::Transaction;
mod continuity;
mod delegation;
mod local;
mod routing;
pub(in crate::store::work) use continuity::message as meeting_message;
pub(in crate::store::work) use continuity::message as staffing_message;
pub(super) mod answers;
mod cards;
pub(super) mod inquiries;
pub(in crate::store::work) mod overview;
pub(in crate::store) use overview::initialize_overview;
pub(in crate::store::work) use overview::{
    current_cards, order_activity, people as overview_people, People as OverviewPeople,
};
mod staffing;
pub(in crate::store::work) use staffing::delegate::{
    admit as admit_delegation, nomination_pool, reconcile_delegation, retire_delegations,
};
pub(in crate::store::work) use staffing::preview_or_query_conn as staffing_preview_conn;
pub(in crate::store) use staffing::{
    delegate::initialize_delegation, initialize_proposals, initialize_staffing,
};
pub(in crate::store) mod briefing;
mod conversation;
pub(super) use conversation::actions::dispatch as api_dispatch;
mod events;
pub(super) mod followups;
pub(in crate::store) use followups::initialize_followups;
mod drafts;
pub(in crate::store) use drafts::initialize_drafts;
mod intake;
pub(in crate::store::work) use cards::Activity;
pub(super) use events::board_changes;
pub(in crate::store) use intake::initialize_secretary_goals;

pub(in crate::store::work) fn check_timezone(zone: &str) -> Result<()> {
    events::offset(zone).map(|_| ())
}

pub(in crate::store::work) fn failure_category(note: &str) -> &'static str {
    match note {
        "run timed out" => "run_timeout",
        "interrupted; inspect workspace before retry" => "run_interrupted",
        "host exited before delivery" => "host_exited",
        "result too long" | "snapshot_result_contains_reserved_fields" => "invalid_result",
        "invalid commit" | "commit not found on assigned hub branch" => "invalid_commit",
        "missing_work_host_probe" | "incompatible_work_host_protocol" => "incompatible_host",
        _ => "run_failed",
    }
}

pub(in crate::store) fn secretary_id(db: &Connection) -> rusqlite::Result<String> {
    db.query_row(
        "SELECT agent FROM secretary_service WHERE slot=1",
        [],
        |r| r.get(0),
    )
}

pub(in crate::store) fn initialize_secretary(
    db: &mut Connection,
    roster: &BTreeSet<String>,
) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    if !database::has_table(&tx, "secretary_service")? {
        tx.execute_batch(
            "CREATE TABLE secretary_service(
            slot INTEGER PRIMARY KEY CHECK(slot=1),agent TEXT NOT NULL,version INTEGER NOT NULL,
            policy TEXT NOT NULL,bindings TEXT NOT NULL);
            CREATE TABLE secretary_requests(
            op TEXT PRIMARY KEY,request_id TEXT NOT NULL UNIQUE,input TEXT NOT NULL,
            body TEXT NOT NULL,created_ms INTEGER NOT NULL);",
        )?;
        loop {
            let id: String = tx.query_row(
                "SELECT CAST(100000000000000000+(random() & 0x07ffffffffffffff) AS TEXT)",
                [],
                |r| r.get(0),
            )?;
            if !roster.contains(&id) {
                tx.execute(
                    "INSERT INTO secretary_service VALUES(1,?,0,'{}','{}')",
                    [id],
                )?;
                break;
            }
        }
        tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
            [database::SECRETARY_WRITER; 2],
        )?;
    }
    let id = secretary_id(&tx)?;
    if roster.contains(&id) || validate_ai_agent_id(&id).is_err() {
        return Err(rusqlite::Error::InvalidParameterName(
            "secretary_identity_collision".into(),
        ));
    }
    tx.commit()?;
    if !database::has_table(db, "secretary_messages")? {
        let tx = db.transaction()?;
        tx.execute_batch(include_str!("secretary/continuity.sql"))?;
        tx.execute(
            "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
            [database::CONTINUITY_WRITER; 2],
        )?;
        tx.commit()?;
    }
    conversation::initialize(db)
}

pub(in crate::store::work) fn report_access(
    db: &Connection,
    project: &str,
    uid: &str,
) -> Result<bool> {
    let service = Service::load(db)?;
    Ok(service.policy.roots.contains_key(project) && service.bindings["instances"][project] == uid)
}

pub(super) fn dispatch_access(db: &Connection, project: &str, uid: &str) -> Result<Option<i64>> {
    let s = Service::load(db)?;
    Ok(s.can_create(project, uid).then_some(s.version))
}

pub(super) struct Service {
    id: String,
    version: i64,
    policy: Policy,
    bindings: Value,
}

impl Service {
    pub(super) fn can_create(&self, project: &str, uid: &str) -> bool {
        self.policy.allow.contains("create")
            && self.policy.roots.contains_key(project)
            && self.bindings["instances"][project] == uid
    }

    pub(super) fn version(&self) -> i64 {
        self.version
    }

    pub(super) fn load(db: &Connection) -> Result<Self> {
        let (id, version, policy, bindings) = db.query_row(
            "SELECT agent,version,policy,bindings FROM secretary_service WHERE slot=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        Ok(Self {
            id,
            version,
            policy: decode(policy)?,
            bindings: decode(bindings)?,
        })
    }

    fn status(&self) -> Value {
        json!({"agent_id":self.id,"version":self.version,"policy":self.policy,
               "bound_instances":self.bindings["instances"],
               "arrangements":{"version":1,"can_save":personal::arrangements_enabled(),
                   "manager_batch_version":1,"continuation_version":1},
               "capabilities":["secretary.v1","secretary.delegate.v1","personal.chat.v1","personal.dispatch.v2","personal.contacts.v1","direct.reply_scope.v1","personal.reply.v1","personal.requests.v1","personal.evidence.v1","personal.matters.v1","personal.plans.v1","director.proposals","manager.coordination.v1","manager.decisions.v1","secretary.continuity.v1","secretary.settings.v1","secretary.snapshots.v1","secretary.intake.v1","secretary.staffing.v1","secretary.drafts.v1","secretary.drafts.multiple.v1","secretary.drafts.controls.v2","secretary.drafts.read.v1","secretary.drafts.preview.v1","secretary.drafts.apply.v1","staffing.recommend.v1","staffing.delegation.v1","staffing.requests.v1","secretary.followups.v1","delivery.plan.v1","work.overview.v1","work.overview.events.v1","work.links.v1","secretary.team.v1","secretary.dialogue.v1","secretary.inquiries.v1","briefing.sources.v1","briefing.presence.v1","briefing.followups.v1","people.workspace.v1","work.groups.v1"]})
    }

    fn configure(&mut self, tx: &Transaction<'_>, r: &Value) -> Result<Value> {
        if r["version"] != self.version {
            return conflict("secretary_policy_changed");
        }
        let mut policy: Policy = decode(r["policy"].to_string())?;
        roles::preserve_service(
            &r["policy"]["secretary"],
            self.policy.secretary.as_ref(),
            policy.secretary.as_mut(),
        )?;
        roles::preserve_service(
            &r["policy"]["manager"],
            self.policy.manager.as_ref(),
            policy.manager.as_mut(),
        )?;
        if let Some(zone) = &policy.timezone {
            events::offset(zone)?;
        }
        let mut bindings = json!({"sources":r["sources"],"instances":{},"agents":{}});
        for (project, path) in &policy.roots {
            if let Some(p) = Store::query_project(tx, project)? {
                if Path::new(&p.location) != path {
                    return conflict("secretary_project_source_mismatch");
                }
                let uid = knowledge::uid(tx, project)?;
                if policy.snapshots.contains_key(project)
                    && !intake::matches_baseline(tx, &uid, project, path, &r["sources"][project])?
                {
                    return conflict("secretary_project_source_mismatch");
                }
                bindings["instances"][project] = json!(uid);
            }
        }
        for (i, m) in policy.team.iter_mut().enumerate() {
            if r["policy"]["team"][i].get("effort").is_none() {
                if let Some(prior) = self
                    .policy
                    .team
                    .iter()
                    .find(|p| p.agent == m.agent && p.effort.is_some())
                {
                    if prior.model != m.model
                        || prior.harness != m.harness
                        || m.inherit
                        || m.profile_id.is_some()
                    {
                        return conflict("reselect_effort");
                    }
                    m.effort.clone_from(&prior.effort);
                }
            }
            if m.profile_id.is_some() || m.revision.is_some() {
                let selected = models::Binding::from_request(&json!(m))?.resolve(tx)?;
                if m.model.is_some()
                    || m.effort.is_some()
                    || m.inherit
                    || models::harness(&json!(m))? != selected.harness
                {
                    return invalid("ambiguous_model_setting");
                }
            }
            models::effort(
                &models::harness(&json!(m))?,
                m.model.as_deref(),
                &json!(m.effort),
            )?;
            if m.inherit && (m.model.is_some() || m.effort.is_some()) {
                return invalid("ambiguous_model_setting");
            }
            bindings["agents"][&m.agent] = json!(team_member(tx, &m.agent)?);
        }
        self.version += 1;
        roles::sync_service(
            tx,
            "secretary",
            self.policy.secretary.as_ref(),
            policy.secretary.as_ref(),
        )?;
        roles::sync_service(
            tx,
            "manager",
            self.policy.manager.as_ref(),
            policy.manager.as_ref(),
        )?;
        self.policy = policy;
        self.bindings = bindings;
        self.save_settings(tx, None)
    }

    // A model change must not silently rebind a deleted project, source or
    // agent to a new instance with the same name.
    fn update_settings(&mut self, tx: &Transaction<'_>, r: &Value) -> Result<Value> {
        if r["version"] != self.version {
            return conflict("secretary_policy_changed");
        }
        let mut changed_access = None;
        if r["action"] == "timezone" {
            let next_tz = match r.get("timezone") {
                None | Some(Value::Null) => None,
                Some(_) => {
                    let z = field(r, "timezone")?.trim();
                    if z.is_empty() {
                        None
                    } else {
                        events::offset(z)?;
                        Some(z.to_owned())
                    }
                }
            };
            self.policy.timezone = next_tz;
        } else if r["action"] == "profile" {
            let mut profile: Option<crate::secretary::Profile> = decode(r["profile"].to_string())?;
            let role = field(r, "role")?;
            let slot = match role {
                "secretary" => &mut self.policy.secretary,
                "manager" => &mut self.policy.manager,
                _ => return invalid("invalid_service_role"),
            };
            roles::preserve_service(&r["profile"], slot.as_ref(), profile.as_mut())?;
            roles::sync_service(tx, role, slot.as_ref(), profile.as_ref())?;
            *slot = profile;
            if role == "manager" {
                routing::refresh_runtime(tx, self.version)?;
            }
        } else {
            let project = field(r, "project")?;
            changed_access = Some(project);
            let p = Store::query_project(tx, project)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let uid = knowledge::uid(tx, project)?;
            if r["instance"] != uid {
                return conflict("secretary_project_changed");
            }
            let retain_snapshot = r["enabled"] == true
                && self.bindings["instances"][project] == uid
                && self.policy.snapshots.contains_key(project);
            if r["enabled"] == true {
                if !self.policy.roots.contains_key(project) && self.policy.roots.len() >= 128 {
                    return invalid("invalid_secretary_grant");
                }
                // Only offer defaults on a completely new grant. An earlier
                // empty allow-list on other roots must remain empty.
                if self.policy.allow.is_empty() {
                    if !self.policy.roots.is_empty() {
                        return invalid("secretary_action_not_granted");
                    }
                    self.policy.allow = ["create", "answer", "move", "rework", "automatic"]
                        .into_iter()
                        .map(String::from)
                        .collect();
                }
                self.policy
                    .roots
                    .insert(project.to_owned(), p.location.into());
                self.bindings["instances"][project] = json!(uid);
            } else {
                self.policy.roots.remove(project);
                if let Some(items) = self.bindings["instances"].as_object_mut() {
                    items.remove(project);
                }
            }
            if !retain_snapshot {
                self.policy.snapshots.remove(project);
                if let Some(items) = self.bindings["sources"].as_object_mut() {
                    items.remove(project);
                }
            }
        }
        self.version += 1;
        self.save_settings(tx, changed_access)
    }

    fn save_settings(&mut self, tx: &Transaction<'_>, access: Option<&str>) -> Result<Value> {
        let previous = Self::load(tx)?;
        self.record_work_grants(&previous, access);
        tx.execute(
            "UPDATE secretary_service SET version=?,policy=?,bindings=? WHERE slot=1",
            params![
                self.version,
                json!(self.policy).to_string(),
                self.bindings.to_string()
            ],
        )?;
        relation::required::policy_changed(tx, &previous.policy, &self.policy)?;
        if previous.policy.allow != self.policy.allow
            || json!(previous.policy.manager) != json!(self.policy.manager)
        {
            assignment::invalidate(tx, assignment::Scope::Access(self.version))?;
        } else {
            let projects = previous
                .policy
                .roots
                .keys()
                .chain(self.policy.roots.keys())
                .collect::<BTreeSet<_>>();
            for project in projects {
                let before = &previous.bindings["instances"][project];
                let after = &self.bindings["instances"][project];
                if before != after
                    || previous.policy.roots.get(project) != self.policy.roots.get(project)
                {
                    for uid in [before, after].into_iter().filter_map(Value::as_str) {
                        assignment::invalidate(
                            tx,
                            assignment::Scope::Project {
                                uid: uid.to_owned(),
                                change: format!("settings/{}", self.version),
                            },
                        )?;
                    }
                }
            }
        }
        briefing::reconcile(tx, self)?;
        Ok(self.status())
    }

    fn authorize(&self, plan: &Value) -> Result<()> {
        let project = field(plan, "project")?;
        if plan["version"] != self.version
            || !self.policy.roots.contains_key(project)
            || plan["instance"] != self.bindings["instances"][project]
        {
            return conflict("secretary_authority_changed");
        }
        for step in plan["pending"].as_array().into_iter().flatten() {
            if !self.policy.allow.contains(field(step, "action")?) {
                return invalid("secretary_action_not_granted");
            }
            if step["action"] == "create"
                && step["write_paths"]
                    != json!(self.policy.snapshots.get(project).map(|g| &g.write_paths))
            {
                return conflict("secretary_authority_changed");
            }
        }
        Ok(())
    }
}

fn team_member(tx: &Connection, id: &str) -> Result<String> {
    let Some(token) = tx
        .query_row(
            "SELECT token_hash FROM agents WHERE id=? AND NOT EXISTS (SELECT 1 FROM project_members WHERE agent_id=agents.id)
            AND NOT EXISTS (SELECT 1 FROM director_manager WHERE agent=?)",
            [id, id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return conflict("secretary_team_member_unavailable");
    };
    Ok(sha256_hex(&token))
}

fn lookup(db: &Connection, request_id: &str) -> Result<Option<(Value, Value)>> {
    let existing = db
        .query_row(
            "SELECT input,body FROM secretary_requests WHERE request_id=?",
            [request_id],
            |r| Ok((stored_json(r.get(0)?)?, stored_json(r.get(1)?)?)),
        )
        .optional()?;
    // Assistant receipts are scoped to one device, instance and grant.
    // Legacy lookup, replay and workbench code must never return them.
    if existing
        .as_ref()
        .is_some_and(|(input, _)| input["action"] == "assist.submit")
    {
        return conflict("request_id_conflict");
    }
    Ok(existing)
}

fn public(mut plan: Value) -> Value {
    if let Some(fields) = plan.as_object_mut() {
        fields.remove("_dispatch_source");
        fields.remove("_constraints");
        fields.remove("_manager");
    }
    if let Some(pending) = plan.as_object_mut().and_then(|o| o.remove("pending")) {
        if let Some(step) = pending.get(0) {
            plan["next"] = json!({"action":step["action"],"id":step["idempotency_key"]});
        }
    }
    plan
}

fn save_plan(tx: &Transaction<'_>, plan: &Value) -> Result<()> {
    tx.execute(
        "UPDATE secretary_requests SET body=? WHERE op=?",
        params![plan.to_string(), field(plan, "operation_id")?],
    )?;
    continuity::sync_plan(tx, plan)
}

fn read_plan(tx: &Transaction<'_>, req: &Value) -> Result<Value> {
    tx.query_row(
        "SELECT body FROM secretary_requests WHERE op=? AND input->>'action' IS NOT 'assist.submit'",
        [field(req, "operation_id")?],
        |r| stored_json(r.get(0)?),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound("unknown_secretary_operation".into()))
}

impl Service {
    fn appointments(&self, db: &Connection, project: &str) -> Result<Vec<Value>> {
        self.policy.team.iter().enumerate().map(|(i,m)|{
            if self.bindings["agents"][&m.agent] != team_member(db,&m.agent)? {
                return conflict("secretary_team_member_changed");
            }
            let person=address::person(db,&m.agent)?;
            let role=if i==0 {"leader"}else{"member"};
            Ok(json!({"project":project, "id":m.agent,"agent":m.agent,"from":null,"to":role,
                "before":null,"after":{"id":m.agent,"identity":person.address.identity,"role":role}}))
        }).collect()
    }

    fn confirm(&self, tx: &Transaction<'_>, req: &Value) -> Result<Value> {
        let mut plan = read_plan(tx, req)?;
        if req["version"] != plan["version"] || !req["approve"].is_boolean() {
            return conflict("secretary_confirmation_changed");
        }
        if plan["decision"].is_boolean() {
            if plan["decision"] == req["approve"] {
                return Ok(plan);
            }
            return conflict("secretary_already_decided");
        }
        if plan["status"] != "confirm" {
            return invalid("secretary_confirmation_not_requested");
        }
        self.authorize(&plan)?;
        if req["approve"] == true
            && plan["personnel_changes"].is_array()
            && plan["personnel_changes"] != json!(self.appointments(tx, field(&plan, "project")?)?)
        {
            return conflict("secretary_team_member_changed");
        }
        plan["decision"] = req["approve"].clone();
        continuity::message(tx, &plan, "user", "decision", req, now_ms())?;
        if req["approve"] == true {
            plan["status"] = json!("running");
        } else {
            plan["status"] = json!("declined");
            plan["summary"] = json!(if plan["personnel_changes"].is_array() {
                "已拒绝，未安排团队。"
            } else if plan["_constraints"]["review"] == true {
                "已拒绝，未交办目标。"
            } else {
                "已拒绝，自动执行设置未变。"
            });
            plan["pending"] = json!([]);
        }
        save_plan(tx, &plan)?;
        Ok(plan)
    }

    fn commit_import(
        &self,
        tx: &Transaction<'_>,
        plan: &mut Value,
        step: &Value,
        receipt: &str,
    ) -> Result<Value> {
        let project = field(plan, "project")?;
        let path = &self.policy.roots[project];
        let uid = knowledge::uid(tx, project)?;
        let mut outcome = json!({"import_id":receipt,"instance":uid});
        if let Some(grant) = self.policy.snapshots.get(project) {
            self.verify_origin(
                tx,
                project,
                &uid,
                field(step, "idempotency_key")?,
                Some(receipt),
            )?;
            outcome["digest"] = json!(grant.digest);
        } else {
            let verified:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM project_imports WHERE id=? AND actor='0'
            AND request_id=? AND name=? AND location=? AND state='created' AND uid=? AND source_id=? AND snapshot=0)",
            params![receipt,format!("internal:{}",field(step,"idempotency_key")?),project,path.to_str(),uid,self.bindings["sources"][project].as_str()],|r|r.get(0))?;
            if !verified {
                return conflict("secretary_import_receipt_mismatch");
            }
        }
        let mut bindings = self.bindings.clone();
        bindings["instances"][project] = json!(uid);
        tx.execute(
            "UPDATE secretary_service SET bindings=? WHERE slot=1",
            [bindings.to_string()],
        )?;
        plan["instance"] = json!(uid);
        Ok(outcome)
    }

    fn set_team(&self, tx: &Transaction<'_>, p: &ProjectRecord, b: &mut Board) -> Result<Value> {
        let Some(leader) = self.policy.team.first() else {
            return invalid("secretary_team_required");
        };
        if b.leader.is_some() || !b.seats.is_empty() {
            return conflict("existing_team_needs_review");
        }
        if !b.enabled {
            b.apply(p, "0", &json!({"action":"enable"}))?;
        }
        for member in &self.policy.team {
            let mut selection = json!(member);
            selection["role"] = json!(if member.agent == leader.agent {
                "leader"
            } else {
                "member"
            });
            if member.profile_id.is_some() || member.inherit {
                selection.as_object_mut().unwrap().remove("model");
            }
            b.join_runtime(tx, p, &selection)?;
        }
        b.apply(p, "0", &json!({"action":"leader","agent":leader.agent}))?;
        Ok(json!({"leader":leader.agent,"members":b.seats.keys().collect::<Vec<_>>() }))
    }

    fn advance(&self, tx: &Transaction<'_>, req: &Value) -> Result<ControlOutcome> {
        let mut plan = read_plan(tx, req)?;
        let mut step = plan["pending"][0].clone();
        if plan["status"] != "running" || req["step"] != step["idempotency_key"] {
            return Ok(ControlOutcome::plain(public(plan)));
        }
        self.authorize(&plan)?;
        conversation::check_origin(tx, &plan)?;
        let original_step = step.clone();
        let action = field(&original_step, "action")?;
        if matches!(action, "import" | "team")
            && plan["pending"]
                .as_array()
                .is_some_and(|steps| steps.iter().any(|s| s["action"] == "team"))
            && (plan["decision"] != true
                || plan["personnel_changes"]
                    != json!(self.appointments(tx, field(&plan, "project")?)?))
        {
            return conflict("secretary_team_member_changed");
        }
        let key = field(&original_step, "idempotency_key")?;
        let project = field(&plan, "project")?.to_owned();
        let before = plan["expected_version"].clone();
        let mut result = ControlOutcome::plain(Value::Null);
        let receipt = if action == "import" {
            let Some(receipt) = req["receipt"].as_str() else {
                if self.policy.snapshots.contains_key(&project)
                    && Store::query_project(tx, &project)?.is_some()
                {
                    self.verify_origin(tx, &project, &knowledge::uid(tx, &project)?, key, None)?;
                }
                return Ok(ControlOutcome::plain(
                    json!({"action":"import","id":key,"project":project,
                    "snapshot":self.policy.snapshots.get(&project),
                    "path":self.policy.roots[&project],"source":self.bindings["sources"][&project]}),
                ));
            };
            self.commit_import(tx, &mut plan, &step, receipt)?
        } else {
            let p = Store::query_project(tx, &project)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if p.status != "active"
                || knowledge::uid(tx, &project)? != plan["instance"]
                || Path::new(&p.location) != self.policy.roots[&project]
            {
                return conflict("secretary_project_changed");
            }
            let mut board = Board::load(tx, &p)?;
            if conversation::device_origin(tx, field(&plan, "operation_id")?)?.is_some()
                && (action == "automatic" && step["on"] == true
                    || matches!(action, "create" | "answer" | "rework")
                        && !admission::project_execution(tx, &project, &board)?)
            {
                return conflict("project_execution_authorization_required");
            }
            if before != board.version {
                return conflict("stale_work_version");
            }
            if let Some(id) = step["id"].as_str() {
                if step["order_version"] != board.orders[board.index(id)?].version {
                    return conflict("stale_work_order");
                }
            }
            if action == "create" {
                if let Some(reply) = routing::before_root(tx, self, &mut plan, &board)? {
                    return Ok(ControlOutcome::plain(reply));
                }
                routing::constrain(&plan, &mut step);
            }
            let targets = board.resident_targets(&p);
            let mut delivery = None;
            let dispatch = (action == "create")
                .then(|| delegation::reserve(tx, &plan, key))
                .transpose()?;
            let mut outcome = match action {
                "team" if plan["decision"] == true && plan["personnel_changes"].is_array() => {
                    self.set_team(tx, &p, &mut board)?
                }
                "answer" if step["question_id"].is_string() && !board.enabled => {
                    if let Some(revision) = step["revision"].as_i64() {
                        let q = Store::query_question(tx, &project, field(&step, "question_id")?)?;
                        if q.is_none_or(|q| q.submission_id != Some(revision) || q.kind == "alert")
                        {
                            return conflict("stale_question");
                        }
                    }
                    let sent = Store::answer_question_tx(
                        tx,
                        project.clone(),
                        field(&step, "question_id")?.to_owned(),
                        field(&step, "note")?.to_owned(),
                        None,
                        None,
                    )?;
                    let receipt = json!({"question_id":step["question_id"],"delivered_to":sent.value["delivered_to"],
                        "submission_id":sent.value["submission_id"]});
                    delivery = Some(sent);
                    receipt
                }
                "create" | "answer" | "move" | "rework" => board.apply(&p, "0", &step)?,
                "automatic" if plan["decision"] == true => board.apply(&p, "0", &step)?,
                _ => return invalid("secretary_action_denied"),
            };
            if action == "create" && p.snapshot_id.is_some() {
                intake::record(tx, &plan, &board, &mut outcome)?;
            }
            if action == "create" && plan["follow_up"].is_object() {
                followups::record(tx, &plan, &outcome)?;
            }
            board.after_action(tx, &p, "0", &step)?;
            board.version += 1;
            outcome["version"] = json!(board.version);
            board.save(tx, &project)?;
            if let Some(item) = dispatch {
                item.complete(tx, crate::store::dispatch::Action::Root, key, &json!({
                    "goal":outcome["id"], "project":project, "operation_id":plan["operation_id"],
                    "result":outcome
                }))?;
            }
            let mut audit = step.clone();
            audit["delegation"] = plan["operation_id"].clone();
            audit["expected_version"] = before.clone();
            audit["version"] = before.clone();
            log(tx, &project, &self.id, key, &audit, &outcome)?;
            plan["expected_version"] = json!(board.version);
            if let Some(id) = outcome["id"].as_str().or_else(|| step["id"].as_str()) {
                plan["order_id"] = json!(id);
                plan["link"] = json!(format!("mpa://project/{project}/orders/{id}"));
            }
            result = board.notify(&p, targets, Value::Null);
            if let Some(sent) = delivery {
                result.wake = sent.wake;
                result.events.extend(sent.events);
            }
            outcome
        };
        let entry = json!({"action":action,"operation_id":key,"version":before,"instance":plan["instance"],"receipt":receipt});
        plan["steps"].as_array_mut().unwrap().push(entry);
        plan["pending"].as_array_mut().unwrap().remove(0);
        if plan["pending"].as_array().unwrap().is_empty() {
            plan["status"] = json!("done");
            plan["summary"] = json!(match plan["order_id"].as_str() {
                Some(id) => format!(
                    "{project} 已办理工单 {id}。{}",
                    followups::summary(&plan["follow_up"])
                ),
                None if action == "automatic" && step["on"] == false =>
                    format!("{project} 已暂停领取新任务。正在运行的任务继续收尾。"),
                None if action == "automatic" => format!("{project} 已开启自动执行。"),
                None => format!("{project} 已安排团队。"),
            });
        }
        save_plan(tx, &plan)?;
        result.value = public(plan);
        Ok(result)
    }
}

impl Store {
    pub(super) fn secretary(&mut self, req: &Value) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        let mut outcome = if matches!(
            req["action"].as_str(),
            Some("inquiry.preview" | "inquiry.send" | "inquiry.recover")
        ) {
            inquiries::handle(&tx, req, self.capacity)?
        } else if req["action"] == "assignment.runtime" {
            ControlOutcome::plain(assignment::runtime(&tx, req)?)
        } else if req["action"] == "manager.queue" {
            personal::manager_queue::handle(&tx, req)?
        } else if matches!(
            req["action"].as_str(),
            Some(
                "personal.platform.acquire"
                    | "personal.platform.step"
                    | "personal.platform.block"
                    | "personal.platform.live"
            )
        ) {
            ControlOutcome::plain(personal::platform::handle(&tx, req, self.capacity)?)
        } else if req["action"] == "personal.tool" {
            let mut result = personal::tool_tx(&tx, req, self.capacity)?;
            personal::finalize_card(&tx, req, &mut result.value)?;
            result
        } else if req["action"] == "personal.decide" && req["decision"] == "approve" {
            let out = personal::approve_tx(&tx, req)?;
            if out.value["verify_submission"].is_object() {
                // A read-only preflight cannot advance dependencies.
                return Ok(out);
            }
            out
        } else if req["action"] == "personal.perform" {
            personal::perform(&tx, req, self.capacity)?
        } else {
            Self::secretary_tx(&tx, req)?
        };
        if matches!(
            req["action"].as_str(),
            Some("personal.decide" | "personal.perform" | "personal.reconcile")
        ) {
            personal::advance_dependencies(&tx, &mut outcome)?;
        }
        if matches!(
            req["action"].as_str(),
            Some(
                "personal.decide"
                    | "personal.perform"
                    | "personal.reconcile"
                    | "advance"
                    | "recover_turns"
                    | "configure"
                    | "profile"
                    | "access"
            )
        ) {
            api_dispatch::advance(&tx, &mut outcome)?;
        }
        if matches!(
            req["action"].as_str(),
            Some("personal.revoke" | "recover_turns" | "configure" | "profile" | "access")
        ) {
            personal::reports::members::reconcile_access(&tx, &mut outcome)?;
        }
        tx.commit()?;
        if matches!(
            req["action"].as_str(),
            Some("staffing" | "personal.perform")
        ) && req["phase"] == "issue"
        {
            if let Some(id) = outcome.value["id"].as_str() {
                self.roster.insert(id.to_owned());
            }
        }
        Ok(outcome)
    }

    pub(super) fn secretary_tx(tx: &Transaction<'_>, req: &Value) -> Result<ControlOutcome> {
        let action = field(req, "action")?;
        if matches!(
            action,
            "groups.list" | "groups.detail" | "groups.preview" | "groups.apply" | "groups.receipt"
        ) {
            return groups::handle(tx, req);
        }
        if matches!(action, "people.list" | "people.workspace") {
            return workspace::query(tx, req).map(ControlOutcome::plain);
        }
        if action.starts_with("presence.")
            || matches!(
                action,
                "briefing.get" | "briefing.read" | "briefing.received"
            )
        {
            return briefing::presence::request(tx, req);
        }
        if action.starts_with("briefing.") {
            return briefing::request(tx, req);
        }
        if action == "personal.answer_order" {
            return personal::reports::answers::answer(
                tx,
                req,
                personal::reports::answers::enabled(),
            );
        }
        if action.starts_with("personal.") {
            return personal::handle(tx, req).map(ControlOutcome::plain);
        }
        if action == "tool.team" {
            return answers::tool_team(tx, req).map(ControlOutcome::plain);
        }
        if action == "work.answer" {
            return answers::read(tx, req).map(ControlOutcome::plain);
        }
        if action == "work.overview" {
            return overview::read(tx, req).map(ControlOutcome::plain);
        }
        let mut service = Service::load(tx)?;
        let watermark = || {
            tx.query_row(
                "SELECT coalesce(max(seq),0) FROM secretary_messages",
                [],
                |r| r.get::<_, i64>(0),
            )
        };
        let before = watermark()?;
        let mut outcome = ControlOutcome::plain(Value::Null);
        let value = match action {
            "intake" => return drafts::handle(tx, &service, req),
            "status" => service.status(),
            "staffing_claim" | "staffing_finish" => {
                outcome = staffing::delegate::dispatch(tx, &service, req)?;
                outcome.value.take()
            }
            "staffing_check" if req["context"]["delegation_id"].is_string() => {
                staffing::delegate::check(tx, &service, req)?
            }
            "staffing_check" => staffing::check_dispatch(tx, &service, &req["context"])?,
            "staffing" => {
                outcome = staffing::handle(tx, &service, req)?;
                outcome.value.take()
            }
            "configure" => service.configure(tx, req)?,
            "profile" | "access" | "timezone" => service.update_settings(tx, req)?,
            "tick" => {
                let now = req["now_ms"].as_i64().unwrap_or_else(now_ms);
                let mut batch = events::tick(tx, now)?;
                personal::reports::members::reconcile_access(tx, &mut outcome)?;
                if personal::reports::consume(tx, req["reports"] == true)? {
                    batch["reports"] = json!(true);
                    batch["next_ms"] = json!(now);
                }
                batch
            }
            "track" | "revise" | "cancel" | "finish" | "subscribe" | "chat" | "remember" => {
                continuity::request(tx, req, &service.id)?
            }
            "finish_turn" => continuity::finish_turn(tx, req)?,
            "recover_turns" => {
                personal::manager_queue::recover(tx)?;
                if req["recovery"] == true {
                    personal::recover_pending(tx)?;
                } else {
                    personal::recover(tx)?;
                }
                personal::reports::origin::recover(tx)?;
                director::coordination::interrupted(tx)?;
                routing::interrupted(tx)?;
                conversation::recover_assist(tx)?;
                continuity::recover_turns(tx)?
            }
            "context" => continuity::context(tx, req)?,
            "matters" => continuity::matters(tx, req)?,
            "messages" => continuity::messages(tx, req)?,
            "subscriptions" => events::subscriptions(tx, req)?,
            "send" | "preview" => return conversation::local_legacy_receipt(tx, req),
            "resume" => {
                models::check_fields(req, &["action", "request_id", "operation_id"])?;
                let (saved, plan) = lookup(tx, field(req, "request_id")?)?
                    .ok_or_else(|| Error::NotFound("unknown_secretary_request".into()))?;
                if saved["action"] != "send"
                    || !saved["_device"].is_null()
                    || field(req, "operation_id")? != plan["operation_id"]
                {
                    return invalid("secretary_action_denied");
                }
                let plan = service.resume_plan(tx, plan)?;
                if plan["status"] == "running" {
                    service.authorize(&plan)?;
                }
                json!({"input":saved,"receipt":public(plan)})
            }
            "delegate" => {
                let mut plan = service.prepare(tx, req)?;
                if plan.get("operation_id").is_none() {
                    plan["operation_id"] = json!(mint_random_hex(16)?);
                    plan["request_id"] = req["request_id"].clone();
                    plan["agent_id"] = json!(service.id);
                    delegation::begin(tx, req, &mut plan)?;
                    let mut message = req.clone();
                    if message["text"].is_null() {
                        message["text"] = req["operation"]["kind"].clone();
                    }
                    continuity::begin(tx, &message, &mut plan)?;
                    tx.execute(
                        "INSERT INTO secretary_requests VALUES(?,?,?,?,?)",
                        params![
                            field(&plan, "operation_id")?,
                            field(req, "request_id")?,
                            req.to_string(),
                            plan.to_string(),
                            now_ms()
                        ],
                    )?;
                }
                public(plan)
            }
            "wait" => {
                let mut plan = read_plan(tx, req)?;
                if plan["status"] == "running"
                    && plan["pending"][0]["idempotency_key"] == req["step"]
                {
                    let reason = field(req, "reason")?;
                    plan["status"] = json!("waiting");
                    plan["reason"] = json!(reason);
                    plan["summary"] = json!(format!(
                        "已完成 {} 步。暂停办理，原因是 {reason}。",
                        plan["steps"].as_array().map_or(0, Vec::len)
                    ));
                    save_plan(tx, &plan)?;
                }
                public(plan)
            }
            "receipt" => public(
                lookup(tx, field(req, "request_id")?)?
                    .ok_or_else(|| Error::NotFound("unknown_secretary_request".into()))?
                    .1,
            ),
            "confirm" => public(service.confirm(tx, req)?),
            // Only the local control plane can resume the original hosted
            // turn. A confirmation never chooses a different brief or host.
            "confirmed_input" => {
                let plan = read_plan(tx, req)?;
                if plan["decision"] != true
                    || (!plan["personnel_changes"].is_array()
                        && plan["_constraints"]["review"] != true)
                    || plan["status"] != "running"
                {
                    Value::Null
                } else {
                    service.authorize(&plan)?;
                    let (input, _) = lookup(tx, field(&plan, "request_id")?)?
                        .ok_or_else(|| Error::Conflict("unknown_secretary_request".into()))?;
                    if input["use_host"] == true && input["_device"].is_null() {
                        input
                    } else {
                        Value::Null
                    }
                }
            }
            "dispatch.check" | "dispatch.live" | "dispatch.reply" | "dispatch.failed" => {
                routing::ticket(tx, &service, req)?
            }
            "dispatch.resume" => routing::resume(tx, &service)?,
            "advance" => {
                outcome = service.advance(tx, req)?;
                outcome.value.take()
            }
            _ => return invalid("invalid_secretary_operation"),
        };
        if watermark()? > before {
            outcome.events.push(StoreEvent {
                kind: if action == "tick" {
                    "secretary_notifications"
                } else {
                    "secretary_changed"
                }
                .into(),
                project_name: String::new(),
                agent_id: None,
                payload: json!({}),
            });
        }
        outcome.value = value;
        Ok(outcome)
    }
}
