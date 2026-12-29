//! A short-lived, non-delegated secretary session. The reservation and
//! cancellation record are local. The provider receives only one utterance.
use super::*;
use crate::orchestrator::ServiceRole;

impl ControlPlaneHandle {
    pub(super) async fn understand_request(&self, input: Value) -> Result<Value, ControlError> {
        let mut req =
            json!({"action":"staffing","input":input,"installed":Self::installed_harnesses()});
        let status = {
            let _guard = self.lifecycle_lock.lock().await;
            let ticket = self.secretary_store(req.clone()).await?;
            if input["step"] == "interrupt" {
                self.services.interrupt_interpretation(&input);
                return Ok(ticket);
            }
            if ticket["dispatch"] != true {
                return Ok(ticket);
            }
            self.secretary_store(json!({"action":"status"})).await?
        };
        let prompt =
            json!({"instructions":proposal::interpret::INSTRUCTIONS,"utterance":input["text"]});
        let answer = self
            .guarded_turn(
                ServiceRole::Secretary,
                &status,
                prompt,
                None,
                Some(input),
                None,
            )
            .await
            .ok();
        req["answer"] = json!(answer);
        req["phase"] = json!("finish");
        self.resolve_draft(req).await
    }
}
