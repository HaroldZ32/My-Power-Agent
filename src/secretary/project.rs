//! M68 E1: Control-plane local inspection and execution helpers for `chat_project`.
//! All filesystem and Git checks run outside SQLite transactions and never return
//! raw file listings, repository paths, or unapproved mutations to the model.
use super::*;
use crate::control_plane::GitAction;
use crate::memory::config::ensure_private_dir;
use crate::orchestrator::{
    ensure_project_git_ready,
    git::delivery::{self, Intent as GitIntent, Operation as GitOp},
    inspect_git_workspace,
};
use crate::store::sha256_hex;
use std::path::Path;

fn conflict(code: &str) -> ControlError {
    ControlError::Conflict(code.to_owned())
}

impl ControlPlaneHandle {
    pub(super) async fn chat_project_inspection(
        &self,
        request: &Value,
    ) -> Result<Value, ControlError> {
        match request["operation"].as_str() {
            Some("project_create_check") => {
                let project = request["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                validate_project_name(project)?;
                let claim_ok = self.orchestrator().claim_workspaces().is_ok();
                let ws_clear = self
                    .orchestrator()
                    .paths
                    .project_workspace_root(project)
                    .is_ok_and(|ws| !ws.exists());
                Ok(json!({
                    "request": request,
                    "workspace_clear": claim_ok && ws_clear,
                }))
            }
            Some("project_source") => {
                let project = request["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                validate_project_name(project)?;
                let raw_loc = request["location"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project_source"))?;
                let snapshot = request["snapshot"] == true;
                let loc_path = Path::new(raw_loc);
                if !loc_path.is_absolute() || !loc_path.symlink_metadata().is_ok_and(|m| m.is_dir())
                {
                    return Ok(json!({
                        "request": request,
                        "unavailable": "source_not_directory",
                    }));
                }
                let Ok(canonical) = loc_path.canonicalize() else {
                    return Ok(json!({
                        "request": request,
                        "unavailable": "source_not_directory",
                    }));
                };
                if let Err(e) = self.check_snapshot_location(&canonical).await {
                    return Ok(json!({
                        "request": request,
                        "unavailable": e.code(),
                    }));
                }
                if self.orchestrator().claim_workspaces().is_err()
                    || !self
                        .orchestrator()
                        .paths
                        .project_workspace_root(project)
                        .is_ok_and(|ws| !ws.exists())
                {
                    return Ok(json!({
                        "request": request,
                        "unavailable": "unclaimed_project_workspace",
                    }));
                }
                let canonical_for_git = canonical.clone();
                let git_info = tokio::task::spawn_blocking(move || {
                    let is_git = canonical_for_git.join(".git").exists();
                    if is_git {
                        match inspect_git_workspace(&canonical_for_git, None) {
                            Ok(st) => Ok((true, st.has_head, st.dirty_files.len())),
                            Err(e) => Err(e),
                        }
                    } else {
                        Ok((false, false, 0usize))
                    }
                })
                .await
                .map_err(|_| invalid("local_inspection_failed"))?;
                let (is_git_repo, has_head, dirty_count) = match git_info {
                    Ok(tuple) => tuple,
                    Err(_) => {
                        return Ok(json!({
                            "request": request,
                            "unavailable": "invalid_project_source",
                        }));
                    }
                };
                if !snapshot && (!is_git_repo || !has_head) {
                    return Ok(json!({
                        "request": request,
                        "unavailable": "source_requires_git_commit",
                    }));
                }
                let Some(canonical_str) = canonical.to_str() else {
                    return Ok(json!({
                        "request": request,
                        "unavailable": "invalid_project_source",
                    }));
                };
                Ok(json!({
                    "request": request,
                    "canonical_location": canonical_str,
                    "is_git_repo": is_git_repo,
                    "has_head": has_head,
                    "dirty_count": dirty_count,
                }))
            }
            Some("project_git_review") => {
                let project_name = request["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let uid = request["instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let branch = request["branch"]
                    .as_str()
                    .ok_or_else(|| invalid("git_invalid_source_branch"))?;
                let target_ref = request["target_ref"]
                    .as_str()
                    .ok_or_else(|| invalid("git_invalid_target_ref"))?;
                let project = self.get_project(project_name).await?;
                if project.snapshot_id.is_some() || project.hub_git_path.is_empty() {
                    return Ok(json!({
                        "request": request,
                        "unavailable": "snapshot_requires_version_delivery",
                    }));
                }
                let try_ops: Vec<GitOp> = match request["git_mode"].as_str() {
                    Some("create_branch") => vec![GitOp::CreateBranch],
                    Some("merge") => vec![GitOp::Merge],
                    _ => vec![GitOp::Merge, GitOp::CreateBranch],
                };
                let mut last_err = "git_review_unavailable";
                let mut chosen: Option<(GitOp, delivery::Binding)> = None;
                for op in try_ops {
                    let intent = GitIntent {
                        operation: op,
                        branch: branch.to_owned(),
                        target_ref: target_ref.to_owned(),
                    };
                    match delivery::review(&project, intent, uid.to_owned()).await {
                        Ok(binding) => {
                            chosen = Some((op, binding));
                            break;
                        }
                        Err(code) => {
                            last_err = code;
                        }
                    }
                }
                let Some((op, binding)) = chosen else {
                    return Ok(json!({
                        "request": request,
                        "unavailable": last_err,
                    }));
                };
                let digest = sha256_hex(&json!(binding).to_string());
                let mode_str = match op {
                    GitOp::CreateBranch => "create_branch",
                    GitOp::Merge => "merge",
                };
                // Never include `binding.repository` raw filesystem path in model-visible effect.
                Ok(json!({
                    "request": request,
                    "review": {
                        "git_mode": mode_str,
                        "branch": binding.intent.branch,
                        "target_ref": binding.intent.target_ref,
                        "repository_id": binding.repository_id,
                        "hub_id": binding.hub_id,
                        "source_commit": binding.source_commit,
                        "expected_old": binding.expected_old,
                        "checkout": binding.checkout,
                        "checkout_commit": binding.checkout_commit,
                        "digest": digest,
                    }
                }))
            }
            _ => Err(invalid("unknown_local_inspection")),
        }
    }

    /// Execute a `chat_project` job while the caller already holds `self.lifecycle_lock`,
    /// keeping authorization, workspace allocation, business mutation, and receipt
    /// completion serialized against concurrent cancellations or same-name recreations.
    pub(super) async fn execute_chat_project_job_locked(
        &self,
        job: &Value,
    ) -> Result<Value, ControlError> {
        let req_id = job["request_id"]
            .as_str()
            .ok_or_else(|| invalid("invalid_project_job"))?;
        let action = job["action"]
            .as_str()
            .ok_or_else(|| invalid("invalid_project_job"))?;

        let result = match action {
            "create" => {
                let name = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                validate_project_name(name)?;
                let mode = job["workspace_mode"].as_str().unwrap_or("managed_empty");
                let pending_staffing = job
                    .get("pending_staffing")
                    .filter(|v| v.is_object())
                    .cloned();
                let record = if mode == "managed_snapshot" {
                    self.create_empty_snapshot_locked(name, req_id).await?;
                    self.get_project(name).await?
                } else if mode == "local_git_hub" {
                    let loc = job["location"]
                        .as_str()
                        .ok_or_else(|| invalid("invalid_project_source"))?;
                    let path = Path::new(loc);
                    let snapshot = job["snapshot"] == true;
                    self.check_snapshot_location(path).await?;
                    self.create_project_locked(
                        name,
                        path,
                        snapshot,
                        !snapshot,
                        Some((req_id, mode, pending_staffing)),
                    )
                    .await?
                } else {
                    let ws_root = self
                        .orchestrator()
                        .paths
                        .project_workspace_root(name)
                        .map_err(ControlError::Invalid)?;
                    if ws_root.exists() {
                        return Err(conflict("unclaimed_project_workspace"));
                    }
                    let origin_dir = ws_root.join("origin");
                    ensure_private_dir(&origin_dir).map_err(|e| {
                        ControlError::Internal(format!("managed origin dir failed: {e}"))
                    })?;
                    let origin_for_git = origin_dir.clone();
                    if let Err(e) = tokio::task::spawn_blocking(move || {
                        let init =
                            crate::orchestrator::git::run_git(&["init"], Some(&origin_for_git))?;
                        if !init.status.success() {
                            return Err(format!(
                                "git init failed: {}",
                                String::from_utf8_lossy(&init.stderr).trim()
                            ));
                        }
                        ensure_project_git_ready(&origin_for_git, true)
                    })
                    .await
                    .map_err(|e| ControlError::Internal(format!("git init task failed: {e}")))?
                    {
                        let _ = std::fs::remove_dir_all(&ws_root);
                        return Err(conflict(&e));
                    }
                    match self
                        .create_project_locked(
                            name,
                            &origin_dir,
                            false,
                            false,
                            Some((req_id, mode, pending_staffing)),
                        )
                        .await
                    {
                        Ok(rec) => rec,
                        Err(err) => {
                            let _ = std::fs::remove_dir_all(&ws_root);
                            return Err(err);
                        }
                    }
                };
                let board = self
                    .work(WorkCommand::User {
                        project: name.to_owned(),
                        request: json!({"action": "list"}),
                    })
                    .await?;
                json!({
                    "kind": "project",
                    "action": "create",
                    "project": record.name,
                    "instance": board["instance"],
                    "status": record.status,
                    "workspace_mode": mode,
                    "automatic": false,
                    "board_version": board["version"],
                })
            }
            "pause" | "resume" | "abort" => {
                let name = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let before_status = job["before_status"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let after_status = job["after_status"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_board_version = job["expected_board_version"].as_u64();
                let expected_residents = job["expected_residents"].as_u64().map(|n| n as usize);
                let expected_active_runs = job["expected_active_runs"].as_u64().map(|n| n as usize);
                let updated = self
                    .set_project_status_locked(
                        name,
                        after_status,
                        Some(expected_instance),
                        Some(before_status),
                        expected_board_version,
                        expected_residents,
                        expected_active_runs,
                        Some(req_id),
                    )
                    .await?;
                let board = self
                    .work(WorkCommand::User {
                        project: name.to_owned(),
                        request: json!({"action": "list"}),
                    })
                    .await?;
                json!({
                    "kind": "project",
                    "action": action,
                    "project": updated.name,
                    "instance": expected_instance,
                    "before_status": before_status,
                    "status": updated.status,
                    "board_version": board["version"],
                })
            }
            "delete" => {
                let name = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_status = job["expected_status"].as_str();
                let expected_board_version = job["expected_board_version"].as_u64();
                let expected_residents = job["expected_residents"].as_u64().map(|n| n as usize);
                let force = job["force"] == true;
                let deleted = self
                    .delete_project_locked(
                        name,
                        force,
                        Some(expected_instance),
                        expected_status,
                        expected_board_version,
                        expected_residents,
                        Some(req_id),
                    )
                    .await?;
                json!({
                    "kind": "project",
                    "action": "delete",
                    "project": name,
                    "instance": expected_instance,
                    "deleted": deleted["deleted"] == true,
                    "status": "deleted",
                    "force": force,
                })
            }
            "git_apply" => {
                let name = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let git_req_id = job["git_request_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project_job"))?
                    .to_owned();
                let branch = job["branch"]
                    .as_str()
                    .ok_or_else(|| invalid("git_invalid_source_branch"))?
                    .to_owned();
                let target_ref = job["target_ref"]
                    .as_str()
                    .ok_or_else(|| invalid("git_invalid_target_ref"))?
                    .to_owned();
                let expected_digest = job["digest"]
                    .as_str()
                    .ok_or_else(|| invalid("git_invalid_binding"))?
                    .to_owned();
                let operation = match job["git_mode"].as_str() {
                    Some("create_branch") => GitOp::CreateBranch,
                    Some("merge") => GitOp::Merge,
                    _ => return Err(invalid("invalid_git_mode")),
                };
                let prepared = self
                    .prepare_git_locked(
                        name,
                        git_req_id,
                        branch.clone(),
                        target_ref.clone(),
                        operation,
                        Some(expected_instance),
                    )
                    .await?;
                let op_id = prepared["operation_id"]
                    .as_str()
                    .ok_or_else(|| conflict("git_invalid_binding"))?
                    .to_owned();
                if prepared["digest"].as_str() != Some(expected_digest.as_str()) {
                    if prepared["state"] == "pending" {
                        let _ = self
                            .git_operation(
                                name,
                                GitAction::Revoke {
                                    operation_id: op_id,
                                },
                            )
                            .await;
                    }
                    return Err(conflict("git_target_changed"));
                }
                if prepared["state"] == "pending" {
                    self.git_operation(
                        name,
                        GitAction::Approve {
                            operation_id: op_id.clone(),
                            digest: expected_digest.clone(),
                        },
                    )
                    .await?;
                }
                let executed = self.execute_delivery_locked(name, op_id.clone()).await?;
                let git_state = executed["state"].as_str().unwrap_or("unknown");
                let uncertain = git_state == "issued" || executed["needs_reconciliation"] == true;
                let mut out = json!({
                    "kind": "project",
                    "action": "git_apply",
                    "project": name,
                    "instance": expected_instance,
                    "operation_id": op_id,
                    "status": if uncertain { "ISSUED" } else if git_state == "applied" { "APPLIED" } else { "FAILED" },
                    "git_state": git_state,
                    "git_mode": job["git_mode"],
                    "branch": branch,
                    "target_ref": target_ref,
                    "candidate": executed["candidate"],
                    "digest": expected_digest,
                    "confirmed": git_state == "applied" && !uncertain,
                });
                if uncertain {
                    out["reconcile_required"] = json!(true);
                }
                out
            }
            "git_revoke" => {
                let name = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let op_id = job["operation_id"]
                    .as_str()
                    .ok_or_else(|| invalid("missing_git_operation_id"))?
                    .to_owned();
                let board = self
                    .work(WorkCommand::User {
                        project: name.to_owned(),
                        request: json!({"action": "list"}),
                    })
                    .await?;
                if board["instance"].as_str() != Some(expected_instance) {
                    return Err(conflict("stale_project_instance"));
                }
                let revoked = self
                    .git_operation(
                        name,
                        GitAction::Revoke {
                            operation_id: op_id.clone(),
                        },
                    )
                    .await?;
                json!({
                    "kind": "project",
                    "action": "git_revoke",
                    "project": name,
                    "instance": expected_instance,
                    "operation_id": op_id,
                    "status": "REVOKED",
                    "git_state": revoked["state"],
                })
            }
            "git_reconcile" => {
                let name = job["project"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let expected_instance = job["expected_instance"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid_project"))?;
                let op_id = job["operation_id"]
                    .as_str()
                    .ok_or_else(|| invalid("missing_git_operation_id"))?
                    .to_owned();
                let board = self
                    .work(WorkCommand::User {
                        project: name.to_owned(),
                        request: json!({"action": "list"}),
                    })
                    .await?;
                if board["instance"].as_str() != Some(expected_instance) {
                    return Err(conflict("stale_project_instance"));
                }
                let reconciled = self
                    .git_operation(
                        name,
                        GitAction::Status {
                            operation_id: op_id.clone(),
                        },
                    )
                    .await?;
                let git_state = reconciled["state"].as_str().unwrap_or("unknown");
                let uncertain = git_state == "issued" || reconciled["needs_reconciliation"] == true;
                let mut out = json!({
                    "kind": "project",
                    "action": "git_reconcile",
                    "project": name,
                    "instance": expected_instance,
                    "operation_id": op_id,
                    "status": if uncertain { "ISSUED" } else { git_state },
                    "git_state": git_state,
                    "candidate": reconciled["candidate"],
                    "confirmed": !uncertain && git_state != "failed",
                });
                if uncertain {
                    out["reconcile_required"] = json!(true);
                }
                out
            }
            _ => return Err(invalid("invalid_project_action")),
        };

        Ok(json!({
            "request_id": req_id,
            "action": action,
            "result": result,
        }))
    }
}
