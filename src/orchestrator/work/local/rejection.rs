//! A legacy final JSON object can miss the interactive preview. Only a
//! definitive, effect-free planning rejection may prompt the same leader
//! for a corrected result before its read-only session closes.
use super::*;

fn guidance(code: &str) -> Option<&'static str> {
    Some(match code {
        "unexpected_technical_plan" => "The technical plan is already set. Omit result.plan. Keep the current scope and permissions.",
        "technical_plan_required" => "The order still requires its technical plan. Supply scope, acceptance, verification and authorized write_paths in result.plan.",
        "invalid_batch_continuation" => "Use continue only for a wait that adds work without an integration request or options.",
        "invalid_integration_request" => "Check the active integration. A new result.integrate belongs on wait without integration_id.",
        "invalid_integration_selection" => "Select the implementation child IDs in result.integrate.orders.",
        _ => return None,
    })
}

impl ControlPlaneHandle {
    pub(super) async fn leader_rejection(
        &self,
        lease: &WorkLease,
        reply: &Value,
    ) -> Option<String> {
        let job = &lease.job;
        if !lease.live()
            || !job["order"]["parent"].is_null()
            || !job["snapshot"]["write_paths"]
                .as_array()
                .is_some_and(Vec::is_empty)
            || !matches!(reply["action"].as_str(), Some("wait" | "submit"))
            || reply.get("error").is_some()
            || (reply.get("plan").is_none()
                && job["order"]["planning"] != true
                && reply.get("integrate").is_none()
                && reply.get("continue").is_none())
        {
            return None;
        }
        let run = job["run"].as_str()?;
        let decision = || self.work(W::InteractionDecision { run: run.into() });
        if !decision().await.ok()?.is_null() {
            return None;
        }
        let preview = json!({"action":"preview","result":reply});
        let code = self.interact(job, &preview).await.err()?;
        let reason = guidance(&code)?;
        // An accepted tool receipt (including a late one) always wins.
        if !decision().await.ok()?.is_null() || !lease.live() {
            return None;
        }
        Some(json!({
            "event":"project_work",
            "status":"rejected",
            "error":code,
            "reason":reason,
            "next":"No action from this result was committed. Use project_work read to check the live order. Correct this result via preview and confirm. Do not repeat earlier work."
        }).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_structural_rejections_can_request_leader_correction() {
        assert!(guidance("unexpected_technical_plan").is_some());
        assert!(guidance("invalid_integration_selection").is_some());
        for code in [
            "stale_run",
            "write_permission_changed",
            "outside_project_write_scope",
            "integration_not_selected",
            "stale_child_review",
            "retry_cost_unknown",
            "independent_verification_required",
            "run_submission_locked",
            "storage_error",
            "unexpected_technical_plan_other",
        ] {
            assert_eq!(guidance(code), None);
        }
    }
}
