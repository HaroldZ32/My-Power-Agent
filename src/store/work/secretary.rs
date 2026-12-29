//! Persist and authorize each delegation on the mailbox actor. Only the
//! filesystem import runs outside the transaction, with its own durable ID.
use super::*;
use crate::secretary::{intent, Policy};
use rusqlite::Transaction;
mod continuity;
mod delegation;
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
    admit as admit_delegation, reconcile_delegation, retire_delegations,
};
pub(in crate::store::work) use staffing::preview_or_query_conn as staffing_preview_conn;
pub(in crate::store) use staffing::{
    delegate::initialize_delegation, initialize_proposals, initialize_staffing,
};
pub(in crate::store) mod briefing;
mod conversation;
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

struct Service {
    id: String,
    version: i64,
    policy: Policy,
    bindings: Value,
}

impl Service {
    fn load(db: &Connection) -> Result<Self> {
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
               "capabilities":[protocol::DISPATCH,"secretary.v1","personal.chat.v1","personal.contacts.v1","direct.reply_scope.v1","personal.reply.v1","personal.requests.v1","personal.evidence.v1","personal.plans.v1","director.proposals","manager.coordination.v1","manager.decisions.v1","secretary.continuity.v1","secretary.settings.v1","secretary.snapshots.v1","secretary.intake.v1","secretary.staffing.v1","secretary.drafts.v1","secretary.drafts.multiple.v1","secretary.interpret.v1","secretary.drafts.read.v1","secretary.drafts.preview.v1","secretary.drafts.apply.v1","staffing.recommend.v1","staffing.delegation.v1","staffing.requests.v1","secretary.followups.v1","delivery.plan.v1","work.overview.v1","work.overview.events.v1","work.links.v1","secretary.team.v1","secretary.dialogue.v1","secretary.inquiries.v1","briefing.sources.v1","briefing.presence.v1","briefing.followups.v1","people.workspace.v1","work.groups.v1"]})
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
        self.save_settings(tx)
    }

    // A model change must not silently rebind a deleted project, source or
    // agent to a new instance with the same name.
    fn update_settings(&mut self, tx: &Transaction<'_>, r: &Value) -> Result<Value> {
        if r["version"] != self.version {
            return conflict("secretary_policy_changed");
        }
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
        self.save_settings(tx)
    }

    fn save_settings(&self, tx: &Transaction<'_>) -> Result<Value> {
        tx.execute(
            "UPDATE secretary_service SET version=?,policy=?,bindings=? WHERE slot=1",
            params![
                self.version,
                json!(self.policy).to_string(),
                self.bindings.to_string()
            ],
        )?;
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
            if step["action"] == "create" {
                let grant = self
                    .policy
                    .snapshots
                    .get(project)
                    .map(|g| g.write_paths.as_slice());
                // Older plans captured only the project grant. New plans
                // pin the narrower selection through review and handoff.
                let expected = plan["_constraints"]
                    .get("write_paths")
                    .cloned()
                    .unwrap_or_else(|| json!(grant));
                let paths = runs::grants(step, None)?;
                if step["write_paths"] != expected
                    || grant.is_some_and(|p| {
                        paths.iter().any(|path| !crate::snapshot::includes(p, path))
                    })
                {
                    return conflict("secretary_authority_changed");
                }
            }
        }
        Ok(())
    }

    fn prepare(&self, tx: &Transaction<'_>, input: &Value) -> Result<Value> {
        let request_id = field(input, "request_id")?;
        validate_request_id(request_id)?;
        field(input, "text")?;
        if let Some((saved, mut plan)) = lookup(tx, request_id)? {
            if input["action"] == "preview" {
                return conflict("request_id_conflict");
            }
            check_request_match(&saved, input)?;
            if plan["status"] == "waiting"
                && plan["reason"] != "manager_service"
                && plan["reason"] != "manager_reply_unknown"
            {
                self.authorize(&plan)?;
                plan["status"] = json!("running");
                plan.as_object_mut().unwrap().remove("reason");
                plan.as_object_mut().unwrap().remove("summary");
                save_plan(tx, &plan)?;
            }
            return Ok(plan);
        }
        let mut names: BTreeSet<_> = self.policy.roots.keys().cloned().collect();
        names.extend(Store::query_all_projects(tx)?.into_iter().map(|p| p.name));
        let intent = intent::parse(input, &names);
        let mut operation = intent.operation;
        let Some(project) = intent.project else {
            return Ok(json!({"status":"clarify","choices":names,"summary":"请指定一个项目。"}));
        };
        if intent.invalid_follow_up {
            return Ok(
                json!({"status":"clarify","project":project,"summary":"请核对后续要求。可登记验收后的源码包、向指定分支提 PR 和明早汇报进度。合并或发布需另行决定。"}),
            );
        }
        let action = operation["action"].as_str().unwrap_or_default().to_owned();
        if action.is_empty() {
            return Ok(
                json!({"status":"clarify","reason":"not_understood","project":project,"summary":"请说明要查询的进度或要交办的具体目标。授权、删除、提案审批和外部写入需要用户另行决定。"}),
            );
        }
        let mut pending = Vec::new();
        let mut push = |mut operation: Value| -> Result<()> {
            operation["idempotency_key"] = json!(mint_random_hex(16)?);
            pending.push(operation);
            Ok(())
        };
        let mut uid = Value::Null;
        let mut expected = 0;
        let mut needs_team = true;
        let existing = Store::query_project(tx, &project)?;
        if intent
            .follow_up
            .as_ref()
            .is_some_and(|f| !f.deliveries.is_empty())
            && !existing.as_ref().map_or_else(
                || self.policy.snapshots.contains_key(&project),
                |p| p.snapshot_id.is_some(),
            )
        {
            return Ok(
                json!({"status":"clarify","project":project,"summary":"验收后交付需要快照项目。请先核对目录或提交的快照预览。"}),
            );
        }
        if let Some(p) = existing {
            uid = json!(knowledge::uid(tx, &project)?);
            let b = Board::load(tx, &p)?;
            expected = b.version;
            if action == "query" {
                if input["action"] == "preview" {
                    return cards::progress(
                        tx,
                        &project,
                        operation["target"].as_str().unwrap_or(""),
                    );
                }
                let active = b
                    .orders
                    .iter()
                    .filter(|o| !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED"))
                    .count();
                let board = b.shared_view(tx, &p)?;
                return Ok(
                    json!({"status":"done","project":project,"instance":uid,"board":board,
                    "summary":format!("{project} 共 {} 张工单，{active} 张尚未结束。",b.orders.len())}),
                );
            }
            if p.status != "active" {
                return conflict("project_not_active");
            }
            needs_team = b.leader.is_none();
            if needs_team && intent.takeover && !b.seats.is_empty() {
                return conflict("existing_team_needs_review");
            }
            if matches!(action.as_str(), "move" | "answer" | "rework") {
                let target = operation["target"].as_str().unwrap_or("");
                let direct = target.rsplit_once(['，', ',']).filter(|(id, clause)| {
                    action == "move"
                        && b.orders.iter().any(|o| o.id == id.trim())
                        && director::authority::direct_leader_clause(clause)
                });
                if direct.is_some() && b.orders.iter().any(|o| o.outcome == target) {
                    return Ok(json!({"status":"clarify","project":project,"instance":uid,
                        "summary":"指定的工单编号和直达要求与另一张工单的标题相同，请核对工单。"}));
                }
                let target = direct.map_or(target, |(id, _)| id.trim());
                let addressed_leader = direct.is_some();
                let mut choices: Vec<_> = b
                    .orders
                    .iter()
                    .filter(|o| {
                        let eligible = match action.as_str() {
                            "answer" => o.state == "WAITING",
                            "rework" => o.state == "SUBMITTED",
                            _ => o.state == "READY",
                        };
                        eligible && (target.is_empty() || o.id == target || o.outcome == target)
                    })
                    .map(|o| json!({"id":o.id,"outcome":o.outcome,"version":o.version}))
                    .collect();
                if action == "answer" && !b.enabled {
                    choices.extend(
                        Store::query_questions(tx, &project, Some("pending"))?
                            .into_iter()
                            .filter(|q| {
                                q.kind != "alert"
                                    && (target.is_empty() || q.id == target || q.prompt == target)
                            })
                            .map(|q| json!({"question_id":q.id,"outcome":q.prompt})),
                    );
                }
                if choices.len() != 1 {
                    return Ok(
                        json!({"project":project,"instance":uid,"status":"clarify","choices":choices,
                        "summary":"请指定一张符合条件的工单。"}),
                    );
                }
                if action == "move" {
                    operation["direct_to_leader"] = json!(addressed_leader);
                }
                if choices[0]["question_id"].is_string() {
                    operation["question_id"] = choices[0]["question_id"].clone();
                } else {
                    operation["id"] = choices[0]["id"].clone();
                    operation["order_version"] = choices[0]["version"].clone();
                }
                operation.as_object_mut().unwrap().remove("target");
            }
        } else if intent.takeover {
            push(json!({"action":"import"}))?;
        } else {
            return Ok(
                json!({"status":"clarify","project":project,"summary":"项目尚未接入，请确认来源。"}),
            );
        }
        if needs_team && intent.takeover {
            if self.policy.team.is_empty() {
                return invalid("secretary_team_required");
            }
            push(json!({"action":"team"}))?;
        }
        let constraints = if action == "create" {
            let raw = field(input, "text")?;
            let Some(mut c) = personal::workbench_constraints(raw, &operation) else {
                return Ok(
                    json!({"status":"clarify","project":project,"instance":uid,"reason":"no_delegation","summary":"没有收到明确的交办要求。"}),
                );
            };
            let grant = self
                .policy
                .snapshots
                .get(&project)
                .map(|g| g.write_paths.as_slice());
            let paths = if c["read_only"] == true {
                Some(Vec::new())
            } else {
                match personal::write_limits::resolve([raw], grant, &[]) {
                    Ok(paths) => paths.or_else(|| grant.map(<[_]>::to_vec)),
                    Err(reason) => {
                        return Ok(json!({"status":"clarify","project":project,
                        "instance":uid,"reason":reason,"summary":"请核对本项目允许修改的文件或目录。"}))
                    }
                }
            };
            if let Some(paths) = paths {
                operation["write_paths"] = json!(paths);
                c["write_paths"] = operation["write_paths"].clone();
            }
            c
        } else {
            Value::Null
        };
        if action != "team" {
            push(operation)?;
        }
        let appoint = pending.iter().any(|s| s["action"] == "team");
        let automatic = action == "automatic";
        let review = constraints["review"] == true;
        let mut plan = json!({
            "project":project,"instance":uid,"version":self.version,"expected_version":expected,
            "status":if automatic||appoint||review{"confirm"}else{"running"},"pending":pending,"steps":[],"_constraints":constraints});
        self.authorize(&plan)?;
        if let Some(f) = intent.follow_up {
            plan["follow_up"] = json!({"deliveries":f.deliveries});
            if f.morning {
                plan["follow_up"]["timezone"] =
                    json!(self.policy.timezone.as_deref().unwrap_or("UTC"));
            }
        }
        if appoint {
            let changes = self.appointments(tx, &project)?;
            let names = changes
                .iter()
                .map(|c| {
                    format!(
                        "{} @{}",
                        if c["to"] == "leader" {
                            "负责人"
                        } else {
                            "成员"
                        },
                        c["agent"].as_str().unwrap()
                    )
                })
                .collect::<Vec<_>>()
                .join("，");
            plan["summary"] = json!(format!("请核对 {project} 的新增任职。{names}。"));
            plan["personnel_changes"] = json!(changes);
        } else if automatic {
            plan["summary"] = json!(if pending.last().is_some_and(|step| step["on"] == false) {
                format!("只暂停 {project} 领取新任务，已开始的工作会继续。")
            } else {
                format!("只恢复 {project} 的自动执行，保留单项暂缓，不授予额外的外部写入权限。")
            });
        } else if review {
            let goal = field(pending.last().unwrap(), "outcome")?;
            plan["summary"] = json!(format!(
                "请审核 {project} 的目标「{goal}」。确认后才会交办。"
            ));
        } else if pending.is_empty() {
            plan["status"] = json!("done");
            plan["summary"] = json!("项目已有团队。");
        }
        Ok(plan)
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
    Ok(db
        .query_row(
            "SELECT input,body FROM secretary_requests WHERE request_id=?",
            [request_id],
            |r| Ok((stored_json(r.get(0)?)?, stored_json(r.get(1)?)?)),
        )
        .optional()?)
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
        "SELECT body FROM secretary_requests WHERE op=?",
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
        let mut before = plan["expected_version"].clone();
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
            let manager_dispatch =
                matches!(action, "create" | "move") && plan["_manager"].is_object();
            if before != board.version && !(manager_dispatch && action == "create") {
                return conflict("stale_work_version");
            }
            if let Some(id) = step["id"].as_str() {
                if step["order_version"] != board.orders[board.index(id)?].version {
                    return conflict("stale_work_order");
                }
            }
            if action == "move" && !manager_dispatch {
                routing::check_direct_move(tx, &plan, &board)?;
            }
            if manager_dispatch {
                if let Some(reply) = routing::before_work(tx, self, &mut plan, &p, &board)? {
                    return Ok(ControlOutcome::plain(reply));
                }
                // The receipt and audit describe the actual pre-write board.
                before = json!(board.version);
            }
            if action == "create" {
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
            if action == "team" && plan["_manager"].is_object() {
                // The approved appointment has only just supplied the recipient.
                routing::bind_goal(tx, &mut plan, &p, &board)?;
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
        let outcome = if matches!(
            req["action"].as_str(),
            Some("inquiry.preview" | "inquiry.send")
        ) {
            inquiries::handle(&tx, req, self.capacity)?
        } else if req["action"] == "personal.tool" {
            ControlOutcome::plain(personal::tool_with_capacity(&tx, req, self.capacity)?)
        } else if req["action"] == "personal.perform" {
            personal::perform(&tx, req, self.capacity)?
        } else {
            Self::secretary_tx(&tx, req)?
        };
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
        Self::secretary_tx_from(tx, req, None)
    }

    fn secretary_tx_from(
        tx: &Transaction<'_>,
        req: &Value,
        origin: Option<(&str, &str)>,
    ) -> Result<ControlOutcome> {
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
                if req["recovery"] == true {
                    personal::recover_pending(tx)?;
                } else {
                    personal::recover(tx)?;
                }
                director::coordination::interrupted(tx)?;
                routing::interrupted(tx)?;
                continuity::recover_turns(tx)?
            }
            "context" => continuity::context(tx, req)?,
            "matters" => continuity::matters(tx, req)?,
            "messages" => continuity::messages(tx, req)?,
            "subscriptions" => events::subscriptions(tx, req)?,
            "send" => {
                let mut plan = service.prepare(tx, req)?;
                // Read-only and ambiguous utterances consume their key too.
                // A replay must never turn a clarification into a write.
                if plan.get("operation_id").is_none() {
                    if req.get("review_id").is_some()
                        && (!plan["pending"].is_array()
                            || cards::review(tx, req, &mut plan)?["status"] != "review")
                    {
                        return conflict("action_review_changed");
                    }
                    if plan["status"] == "clarify" && plan["instance"].is_null() {
                        if let Some(p) = plan["project"].as_str() {
                            if Store::query_project(tx, p)?.is_some() {
                                plan["instance"] = json!(knowledge::uid(tx, p)?);
                            }
                        }
                    }
                    plan["operation_id"] = json!(mint_random_hex(16)?);
                    plan["request_id"] = req["request_id"].clone();
                    plan["agent_id"] = json!(service.id);
                    delegation::begin(tx, req, &mut plan, origin)?;
                    continuity::begin(tx, req, &mut plan)?;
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
