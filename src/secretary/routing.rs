//! Release the lifecycle lock before queueing or starting a model. All
//! identity, appointment and send checks take place in mailbox transactions.
use super::*;
use crate::orchestrator::ServiceRole;

impl ControlPlaneHandle {
    /// Own the claim, authenticated send and second transaction together.
    /// A closed HTTP connection must not leave an accepted dispatch waiting
    /// indefinitely for the client to poll. Device grants and local runtime
    /// tokens are verified again, in addition to the durable origin.
    pub(super) async fn advance_workbench(
        &self,
        plan: &Value,
        token: Option<&crate::control_plane::TokenDigest>,
        device: Option<&str>,
    ) -> Result<Value, ControlError> {
        let cp = self.clone();
        let plan = plan.clone();
        let token = token.copied();
        let device = device.map(str::to_owned);
        tokio::spawn(async move {
            let advance = || async {
                if let Some(scoped) = device.as_deref() {
                    let _guard = cp.lifecycle_lock.lock().await;
                    cp.conversation_store(
                        json!({"action":"advance","project":plan["project"],
                        "operation_id":plan["operation_id"],"step":plan["next"]["id"]}),
                        Some(scoped),
                    )
                    .await
                } else {
                    cp.advance_locked_step(&plan, token.as_ref()).await
                }
            };
            let first = advance().await?;
            let Some(job) = first.get("manager_job") else {
                return Ok(first);
            };
            if let Err(error) = cp.send_workbench(job).await {
                let _ = cp
                    .secretary_store(json!({"action":"dispatch.failed","ticket":job["ticket"]}))
                    .await;
                return Err(error);
            }
            let after = advance().await?;
            if after.get("manager_job").is_some() {
                return Err(invalid("manager_request_changed"));
            }
            Ok(after)
        })
        .await
        .map_err(|_| invalid("secretary_step_interrupted"))?
    }

    async fn send_workbench(&self, job: &Value) -> Result<(), ControlError> {
        let ticket = &job["ticket"];
        let _guard = personal::manager_turn(
            &self.manager_lock,
            self.event_bus().subscribe_personal(),
            || async {
                let checked = self
                    .secretary_store(json!({"action":"dispatch.live","ticket":ticket}))
                    .await?;
                Ok::<_, ControlError>(checked["valid"] == true)
            },
        )
        .await?
        .ok_or_else(|| invalid("manager_request_expired"))?;
        let status = self.secretary_store(json!({"action":"status"})).await?;
        if status["version"] != job["version"] {
            return Err(invalid("manager_service_changed"));
        }
        let prompt = json!({"context":job["context"],"workbench_dispatch":ticket,
            "instructions":personal::manager_prompt(&job["context"])});
        self.service_turn(ServiceRole::Manager, &status, prompt, None)
            .await?;
        Ok(())
    }

    pub(super) async fn resume_workbench(&self) {
        let Ok(mut batch) = self
            .secretary_store(json!({"action":"dispatch.resume"}))
            .await
        else {
            return;
        };
        for job in batch.as_array_mut().into_iter().flatten() {
            let plan = job.take();
            let cp = self.clone();
            tokio::spawn(async move {
                if let Err(error) = cp.secretary_advance_for(&plan, None).await {
                    let _ = cp.secretary_wait(&plan, error.code()).await;
                }
            });
        }
    }
}
