//! Resident processes and the two restricted services share the local model
//! directory. They have separate receipts and restart boundaries.
use super::*;
use crate::orchestrator::{sources::SourceRef, HostConfig, HostRole};
use crate::store::WorkCommand as W;

/// Avoid retaining the whole orchestrator in its own host registry.
#[derive(Clone)]
pub(crate) struct ResidentGuard(mpsc::WeakSender<WorkerJob>);

impl ResidentGuard {
    pub(crate) async fn resolve(&self, cfg: &HostConfig) -> Result<Option<SourceRef>, String> {
        let jobs = self.0.upgrade().ok_or("resident_control_unavailable")?;
        let (tx, rx) = oneshot::channel();
        jobs.send(WorkerJob {
            kind: WorkerOp::Control(ControlCommand::Work(W::RoleLaunch {
                project: Some(cfg.project.clone()),
                owner: cfg.agent_id.clone(),
                version: None,
            })),
            response: tx,
        })
        .await
        .map_err(|_| "resident_control_unavailable")?;
        let WorkerReply::Control(result) = rx.await.map_err(|_| "resident_control_unavailable")?
        else {
            return Err("resident_control_unavailable".into());
        };
        let seat = result.map_err(|e| e.code().to_owned())?;
        if seat["harness"] != cfg.harness.as_str()
            || (cfg.role == HostRole::Captain && seat["model"] != json!(cfg.model))
        {
            return Err("resident_selection_changed".into());
        }
        serde_json::from_value(seat["source_ref"].clone()).map_err(|_| "invalid_source_ref".into())
    }

    pub(crate) async fn check(&self, cfg: &HostConfig) -> Result<(), String> {
        if self.resolve(cfg).await? != cfg.source_ref {
            return Err("resident_selection_changed".into());
        }
        Ok(())
    }
}

impl ControlPlaneHandle {
    pub(crate) fn resident_guard(&self) -> ResidentGuard {
        ResidentGuard(self.jobs.downgrade())
    }

    pub(super) async fn role_models(&self, request: Value) -> Result<Value, ControlError> {
        // The operation belongs to its durable request ID. Closing the CLI
        // after the commit must not abandon later members of the batch.
        if request["action"] == "resident.apply" {
            let cp = self.clone();
            return tokio::spawn(async move { cp.apply_roles(request).await })
                .await
                .map_err(|_| ControlError::Internal("resident_switch_interrupted".into()))?;
        }
        self.apply_roles(request).await
    }

    async fn apply_roles(&self, request: Value) -> Result<Value, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        let installed = [
            HarnessKind::Codex,
            HarnessKind::Dsh,
            HarnessKind::Pi,
            HarnessKind::Agy,
        ]
        .into_iter()
        .filter(|h| {
            self.orchestrator.hooks().has_host_override(*h)
                || ensure_harness_binary_available(*h).is_ok()
        })
        .map(|h| h.as_str())
        .collect();
        let mut response = self
            .send_control(ControlCommand::Work(W::RoleModels { request, installed }))
            .await?;
        let Some(Value::Array(launches)) =
            response.as_object_mut().and_then(|r| r.remove("_launch"))
        else {
            return Ok(response);
        };
        let instance = response["instance"].as_str().unwrap().to_owned();
        let key = response["request_id"].as_str().unwrap().to_owned();
        let mut failure = None;
        for value in launches {
            let agent = value["agent"]["id"].as_str().unwrap().to_owned();
            let result = self.finish_switch(&agent, value).await;
            let (status, reason) = match result {
                Ok(rec) if rec.lifecycle_status == "paused" => ("paused", None),
                Ok(rec) if rec.lifecycle_status == "degraded" => ("degraded", rec.last_error),
                Ok(_) if self.orchestrator.hooks().is_host_running(&agent) => ("started", None),
                Ok(_) => ("configured", Some("host_offline".into())),
                Err(e) => ("degraded", Some(e.to_string())),
            };
            let reason = reason.map(|s| crate::memory::service::automatic::clean(&s, 512));
            match self
                .send_control(ControlCommand::Work(W::RoleResult {
                    instance: instance.clone(),
                    key: key.clone(),
                    agent,
                    status: status.into(),
                    reason,
                }))
                .await
            {
                Ok(receipt) => response = receipt,
                Err(e) => failure = Some(e),
            }
        }
        failure.map_or(Ok(response), Err)
    }
}
