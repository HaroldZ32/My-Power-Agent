//! Service tokens and the execution timer share one monotonic deadline.
//! A heartbeat, a stream delta or a repeated read never renews it.
use super::*;
use tokio::sync::watch;
use tokio::time::{sleep_until, timeout_at};

use crate::secretary::{PROBE_AFTER as SLOW, STALL_AFTER as STALLED};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    end: Instant,
    probe: Option<Instant>,
}

impl Window {
    pub(super) fn fixed(lifetime: Duration) -> watch::Sender<Self> {
        watch::channel(Self {
            end: Instant::now() + lifetime,
            probe: None,
        })
        .0
    }
    pub(super) fn thinking() -> Self {
        let now = Instant::now();
        Self {
            end: now + STALLED,
            probe: Some(now + SLOW),
        }
    }
}

impl Scope {
    pub(super) fn expires(&self) -> Instant {
        self.window.borrow().end
    }
}

impl Services {
    /// A tool-free legacy proposal can only complete or remain in the
    /// same thinking phase. Probe the original authority without opening
    /// another session, publishing a partial answer or renewing on bytes.
    pub(crate) async fn proposal_stall<F, Fut>(probe: F) -> ControlError
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<(), ControlError>>,
    {
        let (clock, rx) = watch::channel(Window::thinking());
        let reason = monitor(rx, probe).await;
        drop(clock);
        if reason.code() == "service_timeout" {
            ControlError::Internal("director_timeout".into())
        } else {
            reason
        }
    }

    // An interrupt removes the scope under this same lock. No delayed tool
    // response can reinsert a token or renew an expired attempt.
    pub(super) fn advance(&self, key: &TokenDigest) -> Result<(), ControlError> {
        let sessions = self
            .0
            .lock()
            .map_err(|_| invalid("service_session_unavailable"))?;
        let scope = sessions
            .get(key)
            .ok_or_else(|| invalid("service_interrupted"))?;
        if scope.stop.borrow().is_some() || scope.expires() <= Instant::now() {
            return Err(invalid("service_interrupted"));
        }
        scope.window.send_replace(Window::thinking());
        Ok(())
    }
}

pub(super) async fn monitor<F, Fut>(
    mut clock: watch::Receiver<Window>,
    mut probe: F,
) -> ControlError
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), ControlError>>,
{
    loop {
        let window = *clock.borrow_and_update();
        let observe = async {
            if let Some(mut due) = window.probe {
                // A successful probe confirms liveness and authority, never
                // progress. Check again before the same expiry. Use the time
                // of each observation to avoid a burst after a suspended host.
                while due < window.end {
                    sleep_until(due).await;
                    if Instant::now() >= window.end {
                        break;
                    }
                    for attempt in 0..2 {
                        let limit = window.end.min(Instant::now() + Duration::from_secs(3));
                        match timeout_at(limit, probe()).await {
                            Ok(Ok(())) => break,
                            Ok(Err(e)) => return e,
                            Err(_) if limit == window.end => return invalid("service_timeout"),
                            Err(_) if attempt == 0 => continue,
                            Err(_) => return invalid("service_probe_failed"),
                        }
                    }
                    due = Instant::now() + SLOW;
                }
            }
            sleep_until(window.end).await;
            ControlError::Conflict("service_timeout".into())
        };
        tokio::select! {
            biased;
            update=clock.changed()=>if update.is_err(){return invalid("service_interrupted")},
            reason=observe=>return reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn v20_meeting_leases_reject_replayed_nonces_expiry_and_revocation() {
        let services = Services::default();
        for harness in [
            HarnessKind::Codex,
            HarnessKind::Pi,
            HarnessKind::Dsh,
            HarnessKind::Agy,
        ] {
            let issue = |run| services.meeting("8321", harness, run, SLOW).unwrap();
            let (nonce, token, lease) = issue("active");
            let key = sha256_bytes(&token);
            assert!(!services.live(&key));
            let verify = |n: &str| {
                services.verify(
                    n,
                    Some("8321"),
                    Some(""),
                    Some("captain"),
                    Some(harness.as_str()),
                )
            };
            assert!(verify(&nonce).unwrap().is_ok());
            assert!(verify(&nonce).is_none());
            let (unused, _, old) = issue("previous");
            advance(SLOW - Duration::from_millis(1)).await;
            lease.renew().unwrap();
            advance(Duration::from_millis(1)).await;
            assert!(services.live(&key));
            assert!(verify(&unused).unwrap().is_err() && old.renew().is_err());
            for _ in 0..31 {
                advance(SLOW).await;
                lease.renew().unwrap();
                assert!(services.live(&key));
            }
            drop(lease);
            assert!(!services.live(&key));
            assert!(services.advance(&key).is_err());
            let (nonce, token, expired) = issue("expired");
            verify(&nonce).unwrap().unwrap();
            advance(SLOW).await;
            assert!(!services.live(&sha256_bytes(&token)));
            assert!(expired.renew().is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn v21_read_only_proposal_probes_twice_without_resending() {
        let start = Instant::now();
        let mut probes = vec![];
        let reason = Services::proposal_stall(|| {
            probes.push(start.elapsed());
            async { Ok(()) }
        })
        .await;
        assert_eq!(probes, [SLOW, SLOW * 2]);
        assert_eq!(start.elapsed(), STALLED);
        assert!(matches!(reason, ControlError::Internal(text) if text == "director_timeout"));
    }

    #[tokio::test(start_paused = true)]
    async fn slow_first_tool_renews_the_same_lease_past_five_minutes() {
        let clock = Window::fixed(SLOW);
        let observed = Arc::new(AtomicUsize::new(0));
        let probes = observed.clone();
        clock.send_replace(Window::thinking());
        let watch = tokio::spawn(monitor(clock.subscribe(), move || {
            probes.fetch_add(1, Ordering::Relaxed);
            async { Ok(()) }
        }));
        tokio::task::yield_now().await;
        advance(Duration::from_secs(121)).await;
        tokio::task::yield_now().await;
        assert_eq!(observed.load(Ordering::Relaxed), 1);
        for _ in 0..5 {
            assert!(Instant::now() < clock.borrow().end);
            clock.send_replace(Window::thinking());
            tokio::task::yield_now().await;
            advance(Duration::from_secs(99)).await;
            assert!(!watch.is_finished());
        }
        assert_eq!(observed.load(Ordering::Relaxed), 1);
        let cutoff = clock.borrow().end;
        assert_eq!(watch.await.unwrap().code(), "service_timeout");
        assert_eq!(Instant::now(), cutoff);
        // Two checks of the last window. A live process alone cannot
        // extend the original deadline past the lack of new evidence.
        assert_eq!(observed.load(Ordering::Relaxed), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn activity_never_renews_a_lease_and_late_progress_cannot_revive_it() {
        let services = Services::default();
        let (nonce, _, lease) = services
            .meeting("8321", HarnessKind::Pi, "test", SLOW)
            .unwrap();
        let key = lease.key;
        {
            let mut map = services.0.lock().unwrap();
            let scope = map.get_mut(&key).unwrap();
            scope.role = ServiceRole::Secretary;
            scope.context = Arc::new(json!({"personal_turn":"t","personal_attempt":1}));
        }
        services
            .verify(&nonce, Some("8321"), None, None, None)
            .unwrap()
            .unwrap();
        services.advance(&key).unwrap();
        advance(Duration::from_secs(121)).await;
        assert!(services.live(&key));
        services.advance(&key).unwrap();
        for _ in 0..5 {
            advance(Duration::from_secs(59)).await;
            assert!(services.live(&key));
        }
        advance(Duration::from_secs(5)).await;
        assert!(!services.live(&key));
        assert!(services.advance(&key).is_err());
        services.interrupt_personal("t");
        assert!(services.lookup(&key).is_none());
        assert!(services.advance(&key).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn v21_service_observes_revocation_on_the_next_probe_without_renewal() {
        let clock = Window::fixed(SLOW);
        clock.send_replace(Window::thinking());
        let mut first = true;
        let start = Instant::now();
        let reason = monitor(clock.subscribe(), || {
            let authorized = std::mem::take(&mut first);
            async move {
                if authorized {
                    Ok(())
                } else {
                    Err(invalid("appointment_changed"))
                }
            }
        })
        .await;
        assert_eq!(reason.code(), "appointment_changed");
        assert_eq!(start.elapsed(), SLOW * 2);
        assert!(Instant::now() < clock.borrow().end);
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_probe_and_revocation_are_bounded() {
        let clock = Window::fixed(SLOW);
        clock.send_replace(Window::thinking());
        let start = Instant::now();
        let reason = monitor(clock.subscribe(), std::future::pending).await;
        assert_eq!(reason.code(), "service_probe_failed");
        assert_eq!(start.elapsed(), SLOW + Duration::from_secs(6));
        clock.send_replace(Window::thinking());
        let start = Instant::now();
        let reason = monitor(clock.subscribe(), || async {
            Err(invalid("appointment_changed"))
        })
        .await;
        assert_eq!(reason.code(), "appointment_changed");
        assert_eq!(start.elapsed(), SLOW);
    }
}
