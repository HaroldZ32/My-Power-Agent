//! M68 E2: Control-plane local inspection and execution helpers for `chat_person`
//! and resident leader appointment in `chat_assignment`.
//! Never returns credentials, token digests, session nonces, or filesystem paths.
use super::*;
use crate::control_plane::HireAgentRequest;
use crate::orchestrator::check_agent_fire_git_safety;
use crate::store::{ControlCommand, FireGuardStatus};

fn conflict(code: &str) -> ControlError {
    ControlError::Conflict(code.to_owned())
}

fn classify_git_fire_issue(err: &str) -> &'static str {
    let lower = err.to_ascii_lowercase();
    if lower.contains("dirty")
        || lower.contains("uncommitted")
        || lower.contains("untracked")
        || lower.contains("modified")
    {
        "resident_workspace_dirty"
    } else {
        "resident_branch_unpushed"
    }
}

impl ControlPlaneHandle {
    pub(super) async fn chat_person_inspection(
        &self,
        request: &Value,
    ) -> Result<Value, ControlError> {
        match request["operation"].as_str() {
            Some("resident_fire_check") => {
                let agent_id = request["agent_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_agent_id"))?;
                let project_name = request["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                validate_ai_agent_id(agent_id)?;
                validate_project_name(project_name)?;
                let guard_val = self.orchestrator_fire_guards(agent_id).await?;
                if guard_val.project_name.as_deref() != Some(project_name) {
                    return Ok(json!({
                        "request": request,
                        "unavailable": "agent_not_hired",
                    }));
                }
                if !guard_val.busy_reasons.is_empty() {
                    return Ok(json!({
                        "request": request,
                        "busy": true,
                        "busy_reasons_count": guard_val.busy_reasons.len(),
                    }));
                }
                let mut clean = true;
                let mut git_issue: Option<&'static str> = None;
                if let Some(ws) = guard_val.workspace_path {
                    let proj = self.get_project(project_name).await?;
                    if !proj.hub_git_path.is_empty() {
                        let ws_path = PathBuf::from(ws);
                        let hub_path = PathBuf::from(proj.hub_git_path);
                        let branch_owned = guard_val.branch_name;
                        let safety = tokio::task::spawn_blocking(move || {
                            check_agent_fire_git_safety(
                                &ws_path,
                                Some(&hub_path),
                                branch_owned.as_deref(),
                            )
                        })
                        .await
                        .map_err(|_| invalid("local_inspection_failed"))?;
                        if let Err(err) = safety {
                            clean = false;
                            git_issue = Some(classify_git_fire_issue(&err));
                        }
                    }
                }
                Ok(json!({
                    "request": request,
                    "busy": false,
                    "clean": clean,
                    "git_issue": git_issue,
                }))
            }
            _ => Err(invalid("unknown_local_inspection")),
        }
    }

    async fn orchestrator_fire_guards(
        &self,
        agent_id: &str,
    ) -> Result<FireGuardStatus, ControlError> {
        let val = self
            .send_control_for_secretary(ControlCommand::CheckFireGuards {
                id: agent_id.to_owned(),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid fire guard status: {e}")))
    }

    /// Execute a `chat_person` (or resident `chat_assignment`) job while the caller
    /// already holds `self.lifecycle_lock`, keeping execution and completion serialized
    /// against concurrent cancellations or project state changes.
    pub(super) async fn execute_chat_person_job_locked(
        &self,
        job: &Value,
    ) -> Result<Value, ControlError> {
        let req_id = job["request_id"]
            .as_str()
            .ok_or_else(|| invalid("invalid_person_job"))?;
        let action = job["action"]
            .as_str()
            .ok_or_else(|| invalid("invalid_person_job"))?;

        let result = match action {
            "resident_leader" => {
                let project = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let agent_id = job["agent_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_agent_id"))?;
                let expected_leader = job["expected_leader"].as_str().map(str::to_owned);
                let _updated = self
                    .set_leader_locked(
                        project,
                        agent_id,
                        Some(expected_instance),
                        Some(expected_leader.clone()),
                        Some(req_id),
                    )
                    .await?;
                json!({
                    "kind": "assignment",
                    "action": "leader",
                    "resident_mode": true,
                    "agent": agent_id,
                    "project": project,
                    "instance": expected_instance,
                    "previous_leader": expected_leader,
                    "count": 0,
                    "created_profiles": 0,
                    "after_run": 0,
                })
            }
            "resident_hire" => {
                let agent_id = job["agent_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_agent_id"))?
                    .to_owned();
                let project = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?
                    .to_owned();
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let harness_str = job["harness"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_harness"))?;
                let harness = HarnessKind::parse(harness_str).map_err(ControlError::Invalid)?;
                let is_leader = job["is_leader"] == true;
                let role = job["role"]
                    .as_str()
                    .unwrap_or(if is_leader { "leader" } else { "member" })
                    .to_owned();
                let model = job["model"].as_str().map(str::to_owned);
                let sub_model = job["sub_model"].as_str().map(str::to_owned);
                let seat_pref = job
                    .get("seat_preference")
                    .filter(|v| v.is_object())
                    .cloned();
                let expected_status = job["expected_status"].as_str();
                let expected_members = job["expected_members_count"].as_u64().map(|n| n as usize);
                let hired = self
                    .hire_agent_locked(
                        HireAgentRequest {
                            agent_id: agent_id.clone(),
                            project_name: project.clone(),
                            harness,
                            is_leader,
                            role: role.clone(),
                            model,
                            sub_model,
                        },
                        seat_pref,
                        Some(expected_instance),
                        expected_status,
                        expected_members,
                        Some(req_id),
                    )
                    .await?;
                json!({
                    "kind": "person",
                    "action": "resident_hire",
                    "agent": hired.agent.id,
                    "identity": hired.agent.identity,
                    "name": hired.agent.display_name,
                    "project": project,
                    "instance": expected_instance,
                    "role": role,
                    "is_leader": is_leader,
                    "harness": hired.agent.harness,
                    "model": hired.agent.model,
                    "sub_model": hired.agent.sub_model,
                    "status": hired.agent.lifecycle_status,
                    "host_running": self.orchestrator().hooks().is_host_running(&agent_id),
                })
            }
            "resident_switch" => {
                let agent_id = job["agent_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_agent_id"))?;
                let project = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                if let Some(create_spec) = job.get("create_profile").filter(|v| v.is_object()) {
                    let mut spec = create_spec.clone();
                    spec["request_id"] = json!(format!("chat-{req_id}-rsave"));
                    let _ = self
                        .send_control_for_secretary(ControlCommand::Work(WorkCommand::Models {
                            request: spec,
                        }))
                        .await?;
                }
                let mut role_req = job["role_apply"].clone();
                if !role_req.is_object() {
                    return Err(invalid("invalid_person_job"));
                }
                role_req["request_id"] = json!(format!("chat-{req_id}-rswitch"));
                let applied = self.apply_roles_locked(role_req).await?;
                let updated = self.get_agent(agent_id).await?;
                let switch_res = applied["effects"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|e| e["result"].as_str())
                    .unwrap_or("configured");
                json!({
                    "kind": "person",
                    "action": "resident_switch",
                    "agent": updated.id,
                    "identity": updated.identity,
                    "name": updated.display_name,
                    "project": project,
                    "instance": expected_instance,
                    "harness": updated.harness,
                    "model": updated.model,
                    "sub_model": updated.sub_model,
                    "status": updated.lifecycle_status,
                    "switch_result": switch_res,
                    "host_running": self.orchestrator().hooks().is_host_running(agent_id),
                })
            }
            "resident_fire" => {
                let agent_id = job["agent_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_agent_id"))?;
                let project = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let force = job["force"] == true;
                let fired = self
                    .fire_agent_locked(agent_id, force, Some((project, expected_instance, req_id)))
                    .await?;
                json!({
                    "kind": "person",
                    "action": "resident_fire",
                    "agent": fired.agent.id,
                    "identity": fired.agent.identity,
                    "name": fired.agent.display_name,
                    "project": fired.project_name,
                    "instance": expected_instance,
                    "status": fired.agent.lifecycle_status,
                    "force": force,
                    "preserves_identity": true,
                    "preserves_history": true,
                })
            }
            "resident_stop" => {
                let agent_id = job["agent_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_agent_id"))?;
                let project = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let stopped = self
                    .stop_agent_locked(
                        agent_id,
                        Some((project, expected_instance)),
                        Some(req_id),
                        None,
                    )
                    .await?;
                json!({
                    "kind": "person",
                    "action": "resident_stop",
                    "agent": stopped.id,
                    "identity": stopped.identity,
                    "name": stopped.display_name,
                    "project": project,
                    "instance": expected_instance,
                    "before_status": job["before_status"],
                    "status": stopped.lifecycle_status,
                    "keeps_project_assignment": true,
                    "preserves_identity": true,
                    "preserves_history": true,
                })
            }
            "resident_restart" => {
                let agent_id = job["agent_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_agent_id"))?;
                let project = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let restarted = self
                    .restart_agent_locked(
                        agent_id,
                        Some((project, expected_instance, req_id, &job["before_status"])),
                    )
                    .await?;
                if restarted.project_name.as_deref() != Some(project) {
                    return Err(conflict("agent_project_changed"));
                }
                json!({
                    "kind": "person",
                    "action": "resident_restart",
                    "agent": restarted.id,
                    "identity": restarted.identity,
                    "name": restarted.display_name,
                    "project": project,
                    "instance": expected_instance,
                    "before_status": job["before_status"],
                    "status": restarted.lifecycle_status,
                    "host_running": self.orchestrator().hooks().is_host_running(agent_id),
                })
            }
            "resident_kill" => {
                let agent_id = job["agent_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_agent_id"))?;
                let expected_identity = job["expected_identity"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_person_job"))?;
                let expected_revision = job["expected_revision"]
                    .as_i64()
                    .ok_or_else(|| invalid("invalid_person_job"))?;
                let killed = self
                    .kill_agent_locked(
                        agent_id,
                        agent_id,
                        Some((expected_identity, expected_revision, req_id)),
                    )
                    .await?;
                json!({
                    "kind": "person",
                    "action": "resident_kill",
                    "agent": agent_id,
                    "identity": expected_identity,
                    "name": job["name"],
                    "status": "killed",
                    "killed": killed["killed"] == true,
                })
            }
            _ => return Err(invalid("invalid_person_action")),
        };

        Ok(json!({
            "request_id": req_id,
            "action": action,
            "result": result,
        }))
    }
}
