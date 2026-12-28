//! Service tokens and the execution timer share one monotonic deadline.
//! A heartbeat, a stream delta or a repeated read never renews it.
use super::*;
use tokio::sync::watch;
use tokio::time::{sleep_until, timeout};

const SLOW: Duration = Duration::from_secs(120);
const STALLED: Duration = Duration::from_secs(300);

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
            if let Some(slow) = window.probe {
                sleep_until(slow).await;
                for attempt in 0..2 {
                    match timeout(Duration::from_secs(3), probe()).await {
                        Ok(Ok(())) => break,
                        Ok(Err(e)) => return e,
                        Err(_) if attempt == 0 => continue,
                        Err(_) => return invalid("service_probe_failed"),
                    }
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
        assert_eq!(observed.load(Ordering::Relaxed), 2);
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
