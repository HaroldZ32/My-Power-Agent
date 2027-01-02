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

// One slot shared by all authenticated connections of this Run. Dropping the
// lease forgets the uncommitted preview, never an accepted durable receipt.
type WorkPreview = Arc<tokio::sync::Mutex<Option<(String, Value)>>>;

#[derive(Clone)]
pub(crate) struct WorkLease {
    pub(super) job: Value,
    // Chosen by the daemon from the admitted job, never from MCP arguments.
    pub(super) member_submit_once: bool,
    pub(super) work_preview: Option<WorkPreview>,
    // A content-free wakeup scoped to this Run. An MCP connection may
    // finish its bounded wait while its read-only assistant is still busy.
    pub(super) helpers: tokio::sync::watch::Sender<()>,
    end: Arc<Mutex<Instant>>,
}

impl WorkLease {
    pub(super) fn new(job: Value) -> Self {
        Self {
            job,
            member_submit_once: false,
            work_preview: None,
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
    last_probe: Instant,
    stall: Instant,
    model_limit: Instant,
    checkpoint: Option<String>,
}

impl Window {
    pub(super) fn new() -> Self {
        let now = Instant::now();
        Self {
            last_probe: now,
            stall: now + STALL_AFTER,
            model_limit: now + 2 * STALL_AFTER,
            checkpoint: None,
        }
    }
    pub(super) fn due(&self) -> Instant {
        (self.last_probe + PROBE_AFTER).min(self.stall)
    }
    pub(super) fn checked(&mut self, checkpoint: Option<&str>) -> Result<(), AttemptFault> {
        let now = Instant::now();
        self.check_at(now, checkpoint.map(|key| (key, now)), false, None)
    }
    pub(super) fn checked_work(
        &mut self,
        probe: &Value,
        wall_ms: i64,
        command: bool,
        activity: Option<Instant>,
    ) -> Result<(), AttemptFault> {
        let now = Instant::now();
        let checkpoint = probe["checkpoint"].as_str().map(|key| {
            // A newly observed key was committed between probes. Map its
            // stored time into that monotonic interval once. Clock jumps,
            // missing or future timestamps fall back to the earlier bound.
            let elapsed = now.saturating_duration_since(self.last_probe);
            let age = probe["progress_ms"]
                .as_i64()
                .and_then(|at| wall_ms.checked_sub(at))
                .and_then(|ms| u64::try_from(ms).ok())
                .map(Duration::from_millis)
                .unwrap_or(elapsed)
                .min(elapsed);
            (key, now - age)
        });
        self.check_at(now, checkpoint, command, activity)
    }
    fn check_at(
        &mut self,
        now: Instant,
        checkpoint: Option<(&str, Instant)>,
        command: bool,
        activity: Option<Instant>,
    ) -> Result<(), AttemptFault> {
        if let Some((key, at)) = checkpoint.filter(|(k, _)| Some(*k) != self.checkpoint.as_deref())
        {
            self.stall = at + STALL_AFTER;
            self.model_limit = self.stall + STALL_AFTER;
            self.checkpoint = Some(key.to_owned());
        }
        self.last_probe = now;
        if self.stall <= now {
            // Verified CPU activity is reviewed independently of the model
            // limit. Neither signal can create a checkpoint or reset the cap.
            if command {
                self.stall = now + PROBE_AFTER;
            } else if let Some(at) = activity.filter(|at| *at <= now && now < self.model_limit) {
                self.stall = self.stall.max((at + PROBE_AFTER).min(self.model_limit));
            }
        }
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

#[cfg(all(test, target_os = "linux"))]
mod live_probe;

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
            let checked = w.checked_work(&Value::Null, 0, false, Some(Instant::now()));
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
            assert!(matches!(
                w.checked_work(&Value::Null, 0, false, sample),
                Err(AttemptFault::Silent)
            ));
        }
        let sample = Instant::now() - Duration::from_secs(3);
        w.checked_work(&Value::Null, 0, false, Some(sample))
            .unwrap();
        assert_eq!(w.due(), sample + PROBE_AFTER);
        tokio::time::sleep_until(w.due()).await;
        assert!(matches!(
            w.checked_work(&Value::Null, 0, false, Some(sample)),
            Err(AttemptFault::Silent)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn only_new_evidence_replenishes_the_model_allowance() {
        let mut w = Window::new();
        w.checked(Some("one")).unwrap();
        let limit = w.model_limit;
        advance(STALL_AFTER).await;
        let one = json!({"checkpoint":"one","progress_ms":0});
        w.checked_work(&one, 300_000, false, Some(Instant::now()))
            .unwrap();
        assert_eq!(w.model_limit, limit);
        w.checked(Some("two")).unwrap();
        assert_eq!(w.model_limit, limit + STALL_AFTER);
        advance(2 * STALL_AFTER).await;
        let two = json!({"checkpoint":"two","progress_ms":300_000});
        w.checked_work(&two, 900_000, true, Some(Instant::now()))
            .unwrap();
        assert_eq!(w.due(), Instant::now() + PROBE_AFTER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_checkpoint_written_at_121_and_seen_at_240_caps_generation_at_721() {
        let mut w = Window::new();
        let start = Instant::now();
        advance(PROBE_AFTER).await;
        w.checked_work(&Value::Null, 120_000, false, None).unwrap();
        let proof = json!({"checkpoint":crate::store::mint_random_hex(12).unwrap(),
                           "progress_ms":121_000});
        advance(PROBE_AFTER).await;
        w.checked_work(&proof, 240_000, false, None).unwrap();
        let recorded = start + Duration::from_secs(121);
        assert_eq!(w.stall, recorded + STALL_AFTER);
        let limit = start + Duration::from_secs(721);
        assert_eq!(w.model_limit, limit);
        loop {
            tokio::time::sleep_until(w.due()).await;
            let now = Instant::now();
            // Even a wall-clock rollback after the first sample cannot move
            // the monotonic deadline for this same key.
            let result = w.checked_work(&proof, 0, false, Some(now));
            assert_eq!(w.model_limit, limit);
            if now >= limit {
                assert_eq!(now, limit);
                assert!(matches!(result, Err(AttemptFault::Silent)));
                break;
            }
            result.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn skewed_checkpoint_times_stay_inside_the_monotonic_probe_interval() {
        for (wall, written) in [
            (100, json!(101)),
            (i64::MAX, json!(0)),
            (i64::MIN, json!(1)),
            (100, Value::Null),
        ] {
            let mut w = Window::new();
            advance(PROBE_AFTER).await;
            w.checked_work(&Value::Null, 0, false, None).unwrap();
            let previous = Instant::now();
            advance(PROBE_AFTER).await;
            let proof = json!({"checkpoint":crate::store::mint_random_hex(12).unwrap(),
                               "progress_ms":written});
            w.checked_work(&proof, wall, false, None).unwrap();
            assert_eq!(w.stall, previous + STALL_AFTER);
            assert_eq!(w.model_limit, previous + 2 * STALL_AFTER);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_probe_crossing_the_stall_boundary_checks_recent_activity_before_expiry() {
        let mut w = Window::new();
        let mut silent = Window::new();
        advance(STALL_AFTER - Duration::from_millis(1)).await;
        let sample = Instant::now();
        // The store replies just after the old stall deadline.
        advance(Duration::from_millis(2)).await;
        w.checked_work(&Value::Null, 300_001, false, Some(sample))
            .unwrap();
        assert_eq!(w.due(), sample + PROBE_AFTER);
        assert!(w.checkpoint.is_none());
        assert!(matches!(
            silent.checked_work(&Value::Null, 300_001, false, None),
            Err(AttemptFault::Silent)
        ));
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
            assert!(w.checked_work(&Value::Null, 0, true, None).is_ok());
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
