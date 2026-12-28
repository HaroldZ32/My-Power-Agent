//! Recovery may retry a local spawn failure or reopen a session known to
//! be absent. A transport timeout is ambiguous, including after cancellation.
use super::{HostError, HostHandle, SessionSpec};
use crate::orchestrator::SessionStartInfo;
use std::time::Duration;
use tokio::time::timeout;

pub(super) fn unsent(error: &HostError) -> bool {
    matches!(
        error,
        HostError::SessionNotFound(_) | HostError::SpawnFailed(_)
    )
}

pub(super) async fn launching<T>(
    op: impl std::future::Future<Output = Result<T, HostError>>,
) -> Result<T, HostError> {
    timeout(crate::secretary::PROBE_AFTER, op)
        .await
        .unwrap_or_else(|_| Err(HostError::Protocol("dispatch_receipt_unknown".into())))
}

impl HostHandle {
    pub(super) async fn bounded_resume(
        &self,
        sid: &str,
        external: Option<&str>,
        prompt: &str,
    ) -> Result<SessionStartInfo, HostError> {
        launching(self.resume_session(sid, external, prompt)).await
    }
    pub(super) async fn bounded_start(
        &self,
        spec: &SessionSpec,
    ) -> Result<SessionStartInfo, HostError> {
        launching(self.start_session(spec)).await
    }
    pub(super) async fn bounded_cancel(&self, sid: &str) -> Result<(), HostError> {
        timeout(
            crate::orchestrator::liveness::PROBE_TIMEOUT,
            self.cancel_session(sid),
        )
        .await
        .unwrap_or_else(|_| Err(HostError::Protocol("cancellation_not_confirmed".into())))
    }
    pub(super) async fn bounded_stop(&self) -> Result<(), HostError> {
        timeout(Duration::from_secs(15), self.stop_host())
            .await
            .unwrap_or_else(|_| Err(HostError::Protocol("shutdown_not_confirmed".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn v22_timeout_and_ambiguous_failures_never_authorize_another_dispatch() {
        let err = launching::<()>(std::future::pending()).await.unwrap_err();
        assert!(!unsent(&err));
        assert!(!unsent(&HostError::ExecutionFailed("overloaded".into())));
        assert!(!unsent(&HostError::HostStopped("closed".into())));
        assert!(unsent(&HostError::SessionNotFound("missing".into())));
        assert!(unsent(&HostError::SpawnFailed("no process".into())));
    }
}
