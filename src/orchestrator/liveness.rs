//! Probe the current attempt, never the length of the stream. A process
//! check can extend custody of a live token only inside the progress window.
use super::environment::AttemptFault;
use crate::secretary::{PROBE_AFTER, STALL_AFTER};
use crate::store::sha256_hex;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub(crate) struct WorkLease {
    pub(super) job: Value,
    // A content-free wakeup scoped to this Run. An MCP connection may
    // finish its bounded wait while its read-only assistant is still busy.
    pub(super) helpers: tokio::sync::watch::Sender<()>,
    end: Arc<Mutex<Instant>>,
}

impl WorkLease {
    pub(super) fn new(job: Value) -> Self {
        Self {
            job,
            helpers: tokio::sync::watch::channel(()).0,
            end: Arc::new(Mutex::new(Instant::now() + STALL_AFTER)),
        }
    }

    pub(super) fn live(&self) -> bool {
        self.end.lock().is_ok_and(|end| *end > Instant::now())
    }

    pub(super) fn renew(&self) -> Result<(), String> {
        let mut end = self.end.lock().map_err(|_| "stale_run")?;
        let now = Instant::now();
        if *end <= now {
            return Err("stale_run".into());
        }
        *end = now + STALL_AFTER;
        Ok(())
    }
}

pub(super) struct Window {
    probe: Instant,
    stall: Instant,
    model_limit: Instant,
    checkpoint: Option<String>,
}

impl Window {
    pub(super) fn new() -> Self {
        let now = Instant::now();
        Self {
            probe: now + PROBE_AFTER,
            stall: now + STALL_AFTER,
            model_limit: now + 2 * STALL_AFTER,
            checkpoint: None,
        }
    }
    pub(super) fn active_command(&mut self) {
        // Evidence of CPU work permits another probe. It is not a work
        // checkpoint and does not count as a completed operation.
        // Still sample the original diagnostic threshold. CPU usage does
        // not suppress inspection of a possible spin at that boundary.
        let now = Instant::now();
        if self.stall <= now {
            self.stall = now + PROBE_AFTER;
        }
    }
    pub(super) fn due(&self) -> Instant {
        self.probe.min(self.stall)
    }
    // A model can spend the entire initial window on one inference, before
    // any tool runs. A recent streamed delta buys at most one probe from
    // its own timestamp, with one extra stall window in total. A live
    // socket, a repeated sample or a stream that never ends cannot reset
    // the hard limit. Only a new checkpoint below can do that.
    pub(super) fn model_activity(&mut self, observed: Option<Instant>) {
        let now = Instant::now();
        if self.stall <= now && now < self.model_limit {
            if let Some(at) = observed.filter(|at| *at <= now) {
                self.stall = self.stall.max((at + PROBE_AFTER).min(self.model_limit));
            }
        }
    }
    pub(super) fn checked(&mut self, checkpoint: Option<&str>) -> Result<(), AttemptFault> {
        let now = Instant::now();
        if let Some(key) = checkpoint.filter(|k| Some(*k) != self.checkpoint.as_deref()) {
            self.stall = now + STALL_AFTER;
            self.model_limit = self.stall + STALL_AFTER;
            self.checkpoint = Some(key.to_owned());
        }
        self.probe = now + PROBE_AFTER;
        if self.stall <= now {
            return Err(AttemptFault::Silent);
        }
        Ok(())
    }
}

// Adapter errors can contain private account data. Only a category enters
// the public health record. Never treat the category as proof of non-delivery.
pub(super) fn fault(error: &str) -> AttemptFault {
    let text = error.to_ascii_lowercase();
    if ["429", "rate limit", "rate_limit", "too many requests"]
        .iter()
        .any(|s| text.contains(s))
    {
        AttemptFault::RateLimit
    } else if [
        "401",
        "403",
        "unauthorized",
        "forbidden",
        "access denied",
        "invalid api key",
    ]
    .iter()
    .any(|s| text.contains(s))
    {
        AttemptFault::Account
    } else {
        AttemptFault::Lost
    }
}

// No call IDs, timing or transport counters. In particular project_work
// receipts contain fresh timestamps even for identical progress reports.
// Only the store can attribute a project checkpoint.
pub(super) fn evidence(name: &str, status: &str, observation: &str) -> Option<String> {
    if !matches!(status, "running" | "completed")
        || !matches!(
            super::host::normalize_tool_name(name).as_str(),
            "bash"
                | "shell"
                | "exec_command"
                | "commandexecution"
                | "read"
                | "read_file"
                | "grep"
                | "search"
                | "test"
        )
    {
        return None;
    }
    let text = observation.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() || text.starts_with("exit code ") {
        return None;
    }
    Some(sha256_hex(&text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn active_generation_is_bounded_and_never_creates_a_checkpoint() {
        let mut w = Window::new();
        let start = Instant::now();
        let lease = WorkLease::new(json!({"run":"streaming"}));
        loop {
            tokio::time::sleep_until(w.due()).await;
            w.model_activity(Some(Instant::now()));
            let checked = w.checked(None);
            assert!(w.checkpoint.is_none());
            if start.elapsed() >= STALL_AFTER * 2 {
                assert_eq!(start.elapsed(), STALL_AFTER * 2);
                assert!(matches!(checked, Err(AttemptFault::Silent)));
                break;
            }
            checked.unwrap();
            lease.renew().unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_model_sample_cannot_purchase_another_probe() {
        let mut w = Window::new();
        advance(STALL_AFTER).await;
        for sample in [
            None,
            Some(Instant::now() - PROBE_AFTER),
            Some(Instant::now() + PROBE_AFTER),
        ] {
            w.model_activity(sample);
            assert!(matches!(w.checked(None), Err(AttemptFault::Silent)));
        }
        let sample = Instant::now() - Duration::from_secs(3);
        w.model_activity(Some(sample));
        w.checked(None).unwrap();
        assert_eq!(w.due(), sample + PROBE_AFTER);
        tokio::time::sleep_until(w.due()).await;
        w.model_activity(Some(sample));
        assert!(matches!(w.checked(None), Err(AttemptFault::Silent)));
    }

    #[tokio::test(start_paused = true)]
    async fn only_new_evidence_replenishes_the_model_allowance() {
        let mut w = Window::new();
        w.checked(Some("one")).unwrap();
        let limit = w.model_limit;
        advance(STALL_AFTER).await;
        w.model_activity(Some(Instant::now()));
        w.checked(Some("one")).unwrap();
        assert_eq!(w.model_limit, limit);
        w.checked(Some("two")).unwrap();
        assert_eq!(w.model_limit, limit + STALL_AFTER);
        advance(2 * STALL_AFTER).await;
        w.active_command();
        w.model_activity(Some(Instant::now()));
        w.checked(Some("two")).unwrap();
        assert_eq!(w.due(), Instant::now() + PROBE_AFTER);
    }

    #[tokio::test(start_paused = true)]
    async fn v20_long_reasoning_and_tests_renew_only_the_current_live_credential() {
        let mut w = Window::new();
        let lease = WorkLease::new(json!({"run":"same"}));
        let other = WorkLease::new(json!({"run":"previous"}));
        let start = Instant::now();
        for i in 0..96 {
            advance(PROBE_AFTER).await;
            assert_eq!(Instant::now(), w.due());
            let evidence = if i % 2 == 0 {
                None
            } else {
                Some(format!("batch {i}"))
            };
            w.checked(evidence.as_deref()).unwrap();
            lease.renew().unwrap();
            assert!(lease.live());
        }
        assert!(start.elapsed() > Duration::from_secs(3600));
        assert!(!other.live() && other.renew().is_err());
        advance(STALL_AFTER).await;
        assert!(!lease.live() && lease.renew().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn v20_active_child_keeps_long_tests_alive_without_forging_a_checkpoint() {
        let mut w = Window::new();
        for _ in 0..40 {
            tokio::time::sleep_until(w.due()).await;
            w.active_command();
            assert!(w.checked(None).is_ok());
            assert!(w.checkpoint.is_none());
        }
        tokio::time::sleep_until(w.due()).await;
        assert!(matches!(w.checked(None), Err(AttemptFault::Silent)));
    }

    #[tokio::test(start_paused = true)]
    async fn v21_repeated_read_cannot_hide_a_stall_and_no_heartbeat_is_evidence() {
        let mut w = Window::new();
        let key = evidence("read", "completed", "same  document").unwrap();
        assert_eq!(evidence("read", "completed", "same document").unwrap(), key);
        assert!(evidence("project_work", "completed", "ticket 1").is_none());
        assert!(evidence("heartbeat", "running", "1").is_none());
        w.checked(Some(&key)).unwrap();
        for _ in 0..2 {
            advance(PROBE_AFTER).await;
            w.checked(Some(&key)).unwrap();
        }
        tokio::time::sleep_until(w.due()).await;
        assert!(matches!(w.checked(Some(&key)), Err(AttemptFault::Silent)));
        assert!(matches!(
            fault("Too many requests (429)"),
            AttemptFault::RateLimit
        ));
        assert!(matches!(fault("Unauthorized"), AttemptFault::Account));
        assert!(matches!(fault("closed"), AttemptFault::Lost));
    }
}
