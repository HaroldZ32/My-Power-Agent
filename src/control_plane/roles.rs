//! Resident processes and the two restricted services share the local model
//! directory. They have separate receipts and restart boundaries.
use super::*;
use crate::orchestrator::{sources::SourceRef, HostConfig, HostRole};
use crate::store::WorkCommand as W;

/// Avoid retaining the whole orchestrator in its own host registry.
#[derive(Clone)]
pub(crate) struct ResidentGuard(mpsc::WeakSender<WorkerJob>, EventBus);

#[derive(serde::Deserialize)]
struct ResidentSelection {
    source_ref: Option<SourceRef>,
    effort: Option<String>,
    sub_effort: Option<String>,
}

// Resident recovery can hand off while an old host is stuck in its RPC.
// Only private replies take the exclusive side of this gate.
// The host can report completion before the dispatch RPC itself returns.
// Release the gate first and signal again so that fast completions cannot
// leave an unread message waiting indefinitely.
pub(crate) struct ResidentDispatch(Option<tokio::sync::OwnedRwLockReadGuard<()>>, EventBus);

impl Drop for ResidentDispatch {
    fn drop(&mut self) {
        drop(self.0.take());
        self.1.direct_changed(&[]);
    }
}

impl ResidentGuard {
    pub(crate) async fn dispatch(&self, actor: &str) -> ResidentDispatch {
        ResidentDispatch(
            Some(self.1.dispatch_gate(actor).read_owned().await),
            self.1.clone(),
        )
    }

    async fn resolve(&self, cfg: &HostConfig) -> Result<ResidentSelection, String> {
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
            || (seat.get("sub_model").is_some() && seat["sub_model"] != json!(cfg.sub_model))
        {
            return Err("resident_selection_changed".into());
        }
        serde_json::from_value(seat).map_err(|_| "invalid_resident_selection".into())
    }

    pub(crate) async fn bind(&self, cfg: &mut HostConfig) -> Result<(), String> {
        let current = self.resolve(cfg).await?;
        cfg.source_ref = current.source_ref;
        cfg.effort = current.effort;
        cfg.sub_effort = current.sub_effort;
        Ok(())
    }

    pub(crate) async fn check(&self, cfg: &HostConfig) -> Result<(), String> {
        let current = self.resolve(cfg).await?;
        if current.source_ref != cfg.source_ref
            || (cfg.role == HostRole::Captain && current.effort != cfg.effort)
            || current.sub_effort != cfg.sub_effort
        {
            return Err("resident_selection_changed".into());
        }
        Ok(())
    }
}

impl ControlPlaneHandle {
    pub(crate) fn resident_guard(&self) -> ResidentGuard {
        ResidentGuard(self.jobs.downgrade(), self.event_bus().clone())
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
        self.apply_roles_locked(request).await
    }

    pub(crate) async fn apply_roles_locked(&self, request: Value) -> Result<Value, ControlError> {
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
        self.event_bus().personal_event(json!({"recover":true}));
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
            let mut observation = Default::default();
            let result = self.finish_switch(&agent, value, &mut observation).await;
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
                    observation,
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
