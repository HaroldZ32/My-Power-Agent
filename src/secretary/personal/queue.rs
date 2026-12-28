//! A waiting dispatch keeps its FIFO ticket as unrelated events arrive.
//! Cancellation drops the ticket. The caller checks the durable identity
//! again inside the send transaction, after acquiring the service.
use serde_json::Value;
use std::future::Future;
use tokio::sync::{broadcast, Mutex, MutexGuard};

pub(in crate::secretary) async fn acquire<'a, F, Check, E>(
    gate: &'a Mutex<()>,
    mut events: broadcast::Receiver<Value>,
    mut live: F,
) -> Result<Option<MutexGuard<'a, ()>>, E>
where
    F: FnMut() -> Check,
    Check: Future<Output = Result<bool, E>>,
{
    let turn = gate.lock();
    tokio::pin!(turn);
    loop {
        // Subscribe before this read. On lag re-read the original request
        // rather than treating a missed update as continued authority.
        if !live().await? {
            return Ok(None);
        }
        loop {
            tokio::select! {
                biased;
                guard = &mut turn => return Ok(live().await?.then_some(guard)),
                event = events.recv() => match event {
                    Ok(v) if v["text"].is_string() => continue,
                    Err(broadcast::error::RecvError::Closed) => return Ok(None),
                    _ => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn a_busy_manager_preserves_arrival_order_across_status_events() {
        let gate = Mutex::new(());
        let active = gate.lock().await;
        let (tx, _rx) = broadcast::channel(4);
        let available = || async { Ok::<_, ()>(true) };
        let first = acquire(&gate, tx.subscribe(), available);
        let next = acquire(&gate, tx.subscribe(), available);
        tokio::pin!(first, next);
        tokio::select! {
            biased;
            _ = &mut first => panic!("manager still busy"),
            _ = &mut next => panic!("manager still busy"),
            _ = tokio::task::yield_now() => (),
        }
        tokio::time::advance(Duration::from_secs(180)).await;
        tx.send(json!({"unrelated":true})).unwrap();
        tokio::select! {
            biased;
            _ = &mut first => panic!("manager still busy"),
            _ = tokio::task::yield_now() => (),
        }
        drop(active);
        tokio::select! {
            biased;
            _ = &mut next => panic!("lost first waiter's place"),
            guard = &mut first => drop(guard.unwrap().unwrap()),
        }
        assert!(next.await.unwrap().is_some());
    }

    #[tokio::test]
    async fn cancellation_and_lag_wake_a_queued_dispatch_without_lock_release() {
        let gate = Mutex::new(());
        let _active = gate.lock().await;
        let live = AtomicBool::new(true);
        let (tx, rx) = broadcast::channel(1);
        let wait = acquire(&gate, rx, || async {
            Ok::<_, ()>(live.load(Ordering::Acquire))
        });
        tokio::pin!(wait);
        tokio::select! {
            biased;
            _ = &mut wait => panic!("manager still busy"),
            _ = tokio::task::yield_now() => (),
        }
        live.store(false, Ordering::Release);
        tx.send(json!({"cancelled":true})).unwrap();
        tx.send(json!({"text":"other contact"})).unwrap();
        assert!(wait.await.unwrap().is_none());
    }
}
