//! Local human watches only. No project event, agent inbox or subscription
//! to the provider's activity is created by a version reference.
use super::*;
use std::future::Future;
use std::sync::Weak;
use std::time::Duration;
use tokio::sync::Notify;

type Address = (String, String); // consumer instance, adoption id
type Listeners = BTreeMap<Address, Weak<Notify>>;

#[derive(Clone, Default)]
pub(super) struct AdoptionWaiters(Arc<std::sync::Mutex<Listeners>>);

impl EventBus {
    pub fn wake_adoptions(&self, addresses: Vec<Address>) {
        if addresses.is_empty() {
            return;
        }
        let mut listeners = self.adoptions.0.lock().unwrap_or_else(|e| e.into_inner());
        for key in addresses {
            if let Some(signal) = listeners.remove(&key).and_then(|v| v.upgrade()) {
                signal.notify_waiters();
            }
        }
    }

    fn adoption_signal(&self, key: Address) -> Arc<Notify> {
        let mut listeners = self.adoptions.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = listeners.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        listeners.retain(|_, v| v.strong_count() > 0);
        let signal = Arc::new(Notify::new());
        listeners.insert(key, Arc::downgrade(&signal));
        signal
    }

    async fn wait_adoption<F, R>(
        &self,
        key: Address,
        wait_ms: u64,
        clock: fn() -> i64,
        read: F,
    ) -> Result<Value, ControlError>
    where
        F: Fn() -> R,
        R: Future<Output = Result<Value, ControlError>>,
    {
        // Register before the first read. notify_waiters also covers an
        // invalidation between that read's commit and delivery of its reply.
        let signal = self.adoption_signal(key);
        let changed = signal.notified();
        let first = read().await?;
        if first["state"] != "recorded" || wait_ms == 0 {
            return Ok(first);
        }
        let expires = first["expires_ms"].as_i64().unwrap_or_default();
        let remaining = expires.saturating_sub(clock()).max(0) as u64;
        let _ = tokio::time::timeout(Duration::from_millis(wait_ms.min(remaining)), changed).await;
        // Neither an alarm nor an event is an authority or a cached result.
        read().await
    }
}

impl ControlPlaneHandle {
    pub(crate) async fn adoption_status(
        &self,
        project: String,
        mut request: Value,
    ) -> Result<Value, ControlError> {
        let invalid = || ControlError::Invalid("invalid_version_evidence".into());
        if request["action"] != "relation.adoption.status" {
            return Err(invalid());
        }
        let wait = request
            .as_object_mut()
            .ok_or_else(invalid)?
            .remove("wait_ms")
            .and_then(|n| n.as_u64())
            .filter(|n| *n <= 30_000)
            .ok_or_else(invalid)?;
        let address = |key: &str| {
            request[key]
                .as_str()
                .filter(|s| s.len() <= 128)
                .map(str::to_owned)
                .ok_or_else(invalid)
        };
        let key = (address("expected_instance")?, address("id")?);
        self.event_bus
            .wait_adoption(key, wait, now_ms, || {
                self.work(crate::store::WorkCommand::User {
                    project: project.clone(),
                    request: request.clone(),
                })
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::future::ready;
    use tokio::time::Instant;

    #[tokio::test(start_paused = true)]
    async fn adoption_wakes_only_its_waiters_even_before_the_first_read_returns() {
        let bus = EventBus::new(1);
        let mut public = bus.subscribe();
        let address = ("scope".into(), "adoption".into());
        let other = bus.adoption_signal(("different".into(), "adoption".into()));
        let unrelated = other.notified();
        let same = bus.adoption_signal(address.clone());
        let concurrent = same.notified();
        let reads = Cell::new(0);
        let start = Instant::now();
        let result = bus
            .wait_adoption(
                address.clone(),
                500,
                || 0,
                || {
                    reads.set(reads.get() + 1);
                    if reads.get() == 1 {
                        bus.wake_adoptions(vec![address.clone(), address.clone()]);
                        ready(Ok(json!({"state":"recorded","expires_ms":5000})))
                    } else {
                        ready(Ok(
                            json!({"state":"needs_review","reason":"version_revoked"}),
                        ))
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(result["state"], "needs_review");
        assert_eq!(reads.get(), 2);
        tokio::time::timeout(Duration::from_millis(1), concurrent)
            .await
            .unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert!(tokio::time::timeout(Duration::from_millis(1), unrelated)
            .await
            .is_err());
        assert!(public.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn adoption_alarm_rereads_at_the_earlier_deadline_without_polling() {
        for (wait, until, elapsed) in [(100, 40, 30), (20, 40, 20)] {
            let bus = EventBus::new(1);
            let reads = Cell::new(0);
            let start = Instant::now();
            let result = bus
                .wait_adoption(
                    ("a".into(), "id".into()),
                    wait,
                    || 10,
                    || {
                        reads.set(reads.get() + 1);
                        if start.elapsed() >= Duration::from_millis(30) {
                            ready(Ok(json!({"state":"needs_review","reason":"expired"})))
                        } else {
                            ready(Ok(json!({"state":"recorded","expires_ms":until})))
                        }
                    },
                )
                .await
                .unwrap();
            // Tokio may round its virtual alarm up to the next millisecond.
            assert!(
                (Duration::from_millis(elapsed)..=Duration::from_millis(elapsed + 1))
                    .contains(&start.elapsed())
            );
            assert_eq!(reads.get(), 2);
            assert_eq!(result["reason"] == "expired", elapsed == 30);
        }
    }
}
