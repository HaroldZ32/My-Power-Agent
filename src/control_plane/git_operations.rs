//! Human-only delivery flow. The client chooses an intent and approves the
//! digest. It cannot supply a repository path, project UID, or candidate SHA.
use super::{ControlCommand, ControlError, ControlPlaneHandle};
use crate::orchestrator::git::delivery::{self, Binding, Candidate, Intent, Operation};
use crate::store::GitCommand;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitAction {
    InFlight,
    Prepare {
        request_id: String,
        branch: String,
        target_ref: String,
        operation: Operation,
    },
    Approve {
        operation_id: String,
        digest: String,
    },
    Revoke {
        operation_id: String,
    },
    Execute {
        operation_id: String,
    },
    Status {
        operation_id: String,
    },
}

fn conflict(code: &str) -> ControlError {
    ControlError::Conflict(code.to_owned())
}
fn binding(op: &Value) -> Result<Binding, ControlError> {
    serde_json::from_value(op["binding"].clone()).map_err(|_| conflict("git_invalid_binding"))
}

impl ControlPlaneHandle {
    pub(super) async fn git_record(
        &self,
        name: &str,
        command: GitCommand,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::GitOperation {
            project: name.to_owned(),
            command,
        })
        .await
    }

    pub async fn git_operation(
        &self,
        name: &str,
        action: GitAction,
    ) -> Result<Value, ControlError> {
        match action {
            GitAction::InFlight => self.git_record(name, GitCommand::InFlight).await,
            GitAction::Prepare {
                request_id,
                branch,
                target_ref,
                operation,
            } => {
                let _guard = self.lifecycle_lock.lock().await;
                self.prepare_git_locked(name, request_id, branch, target_ref, operation, None)
                    .await
            }
            GitAction::Approve {
                operation_id: id,
                digest,
            } => {
                self.git_record(name, GitCommand::Approve { id, digest })
                    .await
            }
            GitAction::Revoke { operation_id } => {
                self.git_record(name, GitCommand::Revoke(operation_id))
                    .await
            }
            GitAction::Status { operation_id } => {
                let op = self.git_record(name, GitCommand::Get(operation_id)).await?;
                self.reconcile(name, op).await
            }
            GitAction::Execute { operation_id } => self.execute_delivery(name, operation_id).await,
        }
    }

    pub(crate) async fn prepare_git_locked(
        &self,
        name: &str,
        request_id: String,
        branch: String,
        target_ref: String,
        operation: Operation,
        expected_instance: Option<&str>,
    ) -> Result<Value, ControlError> {
        let intent = Intent {
            branch,
            target_ref,
            operation,
        };
        intent
            .validate()
            .map_err(|code| ControlError::Invalid(code.into()))?;
        let prior = self
            .git_record(
                name,
                GitCommand::Lookup {
                    request_id: request_id.clone(),
                    intent: intent.clone(),
                },
            )
            .await?;
        if let Some(want_uid) = expected_instance {
            if prior["project_uid"].as_str() != Some(want_uid) {
                return Err(conflict("stale_project_instance"));
            }
        }
        if prior["operation_id"].is_string() {
            return Ok(prior);
        }
        let uid = prior["project_uid"]
            .as_str()
            .ok_or_else(|| conflict("stale_project_instance"))?;
        let project = self.get_project(name).await?;
        let binding = delivery::review(&project, intent, uid.to_owned())
            .await
            .map_err(conflict)?;
        self.git_record(
            name,
            GitCommand::Prepare {
                request_id,
                binding: Box::new(binding),
            },
        )
        .await
    }

    async fn reconcile(&self, name: &str, op: Value) -> Result<Value, ControlError> {
        if op["state"] != "issued" {
            return Ok(op);
        }
        let id = op["operation_id"]
            .as_str()
            .ok_or_else(|| conflict("git_invalid_binding"))?;
        let candidate = op["candidate"]
            .as_str()
            .ok_or_else(|| conflict("git_invalid_binding"))?;
        let project = self.get_project(name).await?;
        if delivery::confirmed(&project, &binding(&op)?, id, candidate)
            .await
            .unwrap_or(false)
        {
            return self
                .git_record(name, GitCommand::Complete(id.to_owned()))
                .await;
        }
        Ok(op)
    }

    async fn execute_delivery(&self, name: &str, id: String) -> Result<Value, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.execute_delivery_locked(name, id).await
    }

    pub(crate) async fn execute_delivery_locked(
        &self,
        name: &str,
        id: String,
    ) -> Result<Value, ControlError> {
        let op = self.git_record(name, GitCommand::Get(id.clone())).await?;
        match op["state"].as_str() {
            Some("issued" | "applied" | "failed") => return self.reconcile(name, op).await,
            Some("approved" | "reserved") => {}
            Some("revoked") => return Err(conflict("git_grant_revoked")),
            _ => return Err(conflict("git_grant_required")),
        }
        let b = binding(&op)?;
        let p = self.get_project(name).await?;
        let candidate = Candidate::stage(&self.state_dir, &p, &b)
            .await
            .map_err(conflict)?;
        self.git_record(name, GitCommand::Reserve(id.clone()))
            .await?;
        // A revoke can win even during staging or after reservation. Issue
        // checks the live grant in the same transaction that records the SHA.
        let issued = self
            .git_record(
                name,
                GitCommand::Issue {
                    id: id.clone(),
                    candidate: candidate.commit.clone(),
                },
            )
            .await?;
        let ready = match candidate.ready(&b, &id).await {
            Ok(ready) => ready,
            Err(reason) => {
                self.git_record(
                    name,
                    GitCommand::Failed {
                        id,
                        reason: reason.into(),
                    },
                )
                .await?;
                return Err(conflict(reason));
            }
        };
        if ready.commit().await.is_err() {
            return self.reconcile(name, issued).await;
        }
        self.git_record(name, GitCommand::Complete(id)).await
    }
}
