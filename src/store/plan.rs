//! One versioned PLAN per project. Only the store actor reads and updates it.
//! Assignments use the same durable, idempotent mailbox path as ordinary mail.
use super::*;
pub(super) mod delivery;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Task {
    pub(super) id: String,
    pub(super) owner: String,
    pub(super) outcome: String,
    pub(super) scope: String,
    pub(super) depends_on: Vec<String>,
    pub(super) acceptance: String,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Plan {
    pub(super) revision: i64,
    pub(super) tasks: Vec<Task>,
    pub(super) accepted: BTreeMap<String, String>,
}

fn single_line(text: &str) -> bool {
    !text.is_empty()
        && text.trim() == text
        && text.len() <= 1024
        && !text.chars().any(char::is_control)
        && !text.contains("```")
}

fn validate_tasks(tasks: &[Task], members: &BTreeSet<String>) -> Result<()> {
    if tasks.is_empty() || tasks.len() > 128 {
        return invalid("invalid_plan_size");
    }
    // Require topological order. Track transitive dependencies
    // so two writers of the same scope cannot be dispatched concurrently.
    let mut ancestors: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut last_writer = BTreeMap::new();
    for t in tasks {
        if !single_line(&t.id)
            || t.id.len() > 128
            || ancestors.contains_key(t.id.as_str())
            || !single_line(&t.outcome)
            || !single_line(&t.scope)
            || !single_line(&t.acceptance)
        {
            return invalid("invalid_atomic_task");
        }
        if !members.contains(&t.owner) {
            return invalid("task_owner_must_be_project_member");
        }
        let mut direct = BTreeSet::new();
        let mut prior = BTreeSet::new();
        for dep in &t.depends_on {
            if !direct.insert(dep) {
                return invalid("duplicate_task_dependency");
            }
            let Some(chain) = ancestors.get(dep.as_str()) else {
                return invalid("dependency_must_precede_task");
            };
            prior.insert(dep.as_str());
            prior.extend(chain);
        }
        if let Some(previous) = last_writer.insert(t.scope.as_str(), t.id.as_str()) {
            if !prior.contains(previous) {
                return invalid("unordered_task_scope");
            }
        }
        ancestors.insert(&t.id, prior);
    }
    Ok(())
}

impl Store {
    pub(super) fn load_plan(&self, project_name: &str) -> Result<Plan> {
        Ok(self
            .db
            .query_row(
                "SELECT plan FROM project_plans WHERE project_name = ?1",
                [&project_name],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|_| Error::Request("invalid_stored_plan".into()))?
            .unwrap_or_default())
    }

    pub(super) fn project_plan(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let SenderScope::ManagedProject {
            project_name,
            is_leader,
        } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        if req["op"] == "project_plan" && req["action"] == "work" {
            let out = self.work_request(&project_name, agent, &req["request"])?;
            return Ok((out.value, out.wake, out.events));
        }
        if req["op"] == "project_plan" && req["action"] == "queue" {
            let owner = (!is_leader).then_some(agent);
            return Ok((self.work_queue(&project_name, owner)?, None, vec![]));
        }
        let mut plan = self.load_plan(&project_name)?;
        let action = if req["op"] == "project_assign" {
            "assign"
        } else {
            match req["action"].as_str() {
                Some(a @ ("read" | "save" | "accept" | "submit")) => a,
                _ => return invalid("invalid_plan_action"),
            }
        };
        if action == "read" {
            return Ok((json!(plan), None, vec![]));
        }
        if !is_leader && action != "submit" {
            return invalid("only_leader_can_manage_plan");
        }
        if req["revision"].as_i64() != Some(plan.revision) {
            return conflict("stale_plan_revision");
        }
        let project = Self::query_project(&self.db, &project_name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if project.status != "active" || Self::is_project_leader_degraded(&self.db, &project_name)?
        {
            return conflict("project_not_active");
        }
        let members: BTreeSet<_> = project
            .members
            .iter()
            .filter(|m| !m.is_leader)
            .map(|m| m.agent_id.clone())
            .collect();
        if action == "save" {
            let tasks = req
                .get("tasks")
                .ok_or_else(|| Error::Request("missing_tasks".into()))?;
            let revised: Vec<Task> = serde_json::from_value(tasks.clone())
                .map_err(|_| Error::Request("invalid_atomic_task".into()))?;
            validate_tasks(&revised, &members)?;
            // Validation gives topological order. Keep an acceptance only if
            // both the task and every transitive prerequisite are unchanged.
            let mut kept = BTreeMap::new();
            for task in &revised {
                if plan.tasks.contains(task)
                    && task.depends_on.iter().all(|id| kept.contains_key(id))
                {
                    if let Some(evidence) = plan.accepted.get(&task.id) {
                        kept.insert(task.id.clone(), evidence.clone());
                    }
                }
            }
            plan.accepted = kept;
            plan.tasks = revised;
            plan.revision += 1;
        } else {
            let id = name(req.get("task_id"), "invalid_task_id")?;
            let Some(task) = plan.tasks.iter().find(|t| t.id == id) else {
                return invalid("unknown_plan_task");
            };
            if !members.contains(&task.owner) {
                return invalid("task_owner_must_be_project_member");
            }
            if action == "submit" && agent != task.owner {
                return invalid("only_assigned_member_can_submit");
            }
            if !task
                .depends_on
                .iter()
                .all(|dep| plan.accepted.contains_key(dep))
            {
                return conflict("task_dependencies_pending");
            }
            let (request_id, assignment) = task.assignment(&project, plan.revision);
            let receipt =
                self.plan_receipt(&project_name, &task.owner, &request_id, &assignment)?;
            if action == "assign" {
                if plan.accepted.contains_key(id) {
                    return conflict("task_already_accepted");
                }
                if let Some((submission_id, _)) = receipt {
                    let status = delivery::status(&self.db, submission_id)?;
                    if matches!(status, delivery::Status::Stale) {
                        return conflict("stale_plan_assignment");
                    }
                    if let Some(confirm) = req.get("confirm_owner") {
                        if confirm != &task.owner {
                            return conflict("stale_plan_assignment");
                        }
                        if matches!(status, delivery::Status::Legacy) {
                            let tx = self.db.transaction()?;
                            delivery::bind(&tx, &project_name, submission_id, &assignment)?;
                            let mut out = Self::mail_receipt(&tx, submission_id, submission_id)?;
                            tx.commit()?;
                            out.2.push(StoreEvent {
                                project_name,
                                agent_id: Some(task.owner.clone()),
                                kind: "work_inbox".into(),
                                payload: json!({"plan":true}),
                            });
                            return Ok(out);
                        }
                    }
                    return Self::mail_receipt(&self.db, submission_id, submission_id);
                }
                return self.send(
                    agent,
                    &json!({
                        "to":task.owner, "request_id":request_id,
                        "payload":assignment
                    }),
                );
            }
            let (dispatch, _) =
                receipt.ok_or_else(|| Error::Conflict("task_not_assigned".into()))?;
            if action == "submit" {
                return delivery::submit(&mut self.db, &project, task, dispatch, req);
            }
            let evidence = req["evidence"]
                .as_str()
                .filter(|s| single_line(s))
                .ok_or_else(|| Error::Request("invalid_acceptance_evidence".into()))?;
            let proof = match delivery::status(&self.db, dispatch)? {
                delivery::Status::Submitted(proof) => proof,
                delivery::Status::Stale => return conflict("stale_plan_assignment"),
                delivery::Status::Legacy | delivery::Status::Awaiting => {
                    return conflict("task_delivery_required")
                }
            };
            if req["delivery_id"] != proof["delivery_id"] {
                return conflict("review_delivery_required");
            }
            if let Some(previous) = plan.accepted.get(id) {
                if previous != evidence {
                    return conflict("task_already_accepted");
                }
                return Ok((json!(plan), None, vec![]));
            }
            plan.accepted.insert(id.to_owned(), evidence.to_owned());
        }
        let tx = self.db.transaction()?;
        if action == "save" {
            plan.record_revision(&tx, &project_name)?;
        } else {
            let id = name(req.get("task_id"), "invalid_task_id")?;
            let changed = tx.execute(
                "UPDATE work_order_versions SET evidence=? WHERE revision=? AND order_id=(
                 SELECT id FROM work_orders WHERE project_name=? AND task_id=?)",
                params![plan.accepted[id], plan.revision, project_name, id],
            )?;
            if changed != 1 {
                return conflict("missing_work_order_version");
            }
        }
        tx.execute(
            "INSERT INTO project_plans(project_name,plan) VALUES (?1,?2)
             ON CONFLICT(project_name) DO UPDATE SET plan=excluded.plan",
            params![project_name, json!(plan).to_string()],
        )?;
        tx.commit()?;
        Ok((json!(plan), None, vec![]))
    }
}
