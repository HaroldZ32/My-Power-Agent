//! A legacy final JSON object can miss the interactive preview. Only a
//! definitive, effect-free planning rejection may prompt the same leader
//! for a corrected result before its read-only session closes.
use super::*;

// Preview is optional and can queue behind a snapshot writer. Cancel only
// that read at the existing deadline and let the original result finalize.
pub(super) async fn before_probe(
    window: &liveness::Window,
    preview: impl Future<Output = Option<String>>,
) -> Option<String> {
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(window.due()) => None,
        feedback = preview => feedback,
    }
}

fn guidance(code: &str) -> Option<&'static str> {
    Some(match code {
        "unexpected_technical_plan" => "The technical plan is already set. Omit result.plan. Keep the current scope and permissions.",
        "technical_plan_required" => "The order still requires its technical plan. Supply scope, acceptance, verification and authorized write_paths in result.plan.",
        "invalid_batch_continuation" => "Use continue only for a wait that adds work without an integration request or options.",
        "invalid_integration_request" => "Check the active integration. A new result.integrate belongs on wait without integration_id.",
        "invalid_integration_selection" => "Select the implementation child IDs in result.integrate.orders.",
        "misplaced_integration_field" => INTEGRATION_FIELD_GUIDANCE,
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
                && reply.get("integration").is_none()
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
        for code in [
            "unexpected_technical_plan",
            "technical_plan_required",
            "invalid_batch_continuation",
            "invalid_integration_request",
            "invalid_integration_selection",
            "misplaced_integration_field",
        ] {
            assert!(guidance(code).is_some(), "{code}");
        }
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

    #[tokio::test(start_paused = true)]
    async fn blocked_preview_cannot_extend_the_current_probe_window() {
        use tokio::time::{advance, Instant};

        let window = liveness::Window::new();
        let due = window.due();
        let ready = || async { Some("rejected".to_owned()) };
        assert_eq!(
            before_probe(&window, ready()).await.as_deref(),
            Some("rejected")
        );
        // Enter the preview with one second left on this window. The
        // snapshot writer stays locked until the optional read is dropped.
        advance(due - Instant::now() - Duration::from_secs(1)).await;
        let lock = tokio::sync::RwLock::new(());
        let writer = lock.write().await;
        let mut polled = false;
        let preview = async {
            polled = true;
            let _reader = lock.read().await;
            ready().await
        };
        assert_eq!(before_probe(&window, preview).await, None);
        assert!(polled);
        assert!((due..=due + Duration::from_millis(1)).contains(&Instant::now()));
        drop(writer);
        assert_eq!(before_probe(&window, ready()).await, None);
    }
}
