//! Host lifetime is independent of both a caller's wait and the business
//! result. Persist process identity before dispatch and retain ownership of
//! startup and shutdown even when the service select is interrupted.
use super::*;
use crate::orchestrator::{host::HarnessHost, now_ms};
use tokio::sync::{broadcast, oneshot, watch, Notify};

#[derive(Default)]
pub(super) struct Pending {
    tasks: Mutex<BTreeMap<String, tokio::task::JoinHandle<()>>>,
    changed: Notify,
}

pub(super) struct Owner {
    cp: ControlPlaneHandle,
    slot: Value,
    ready: oneshot::Receiver<bool>,
    stop: oneshot::Sender<bool>,
    done: oneshot::Receiver<()>,
}

fn boot() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    (!id.trim().is_empty()).then(|| id.trim().to_owned())
}

fn process(pid: u32) -> std::io::Result<(u64, bool)> {
    let stat = std::fs::read(format!("/proc/{pid}/stat"))?;
    // comm may contain whitespace, ')' or non-UTF8 bytes. Field 22 is
    // starttime in ticks since boot, field 3 is the process state.
    let mut fields = stat
        .rsplitn(2, |c| *c == b')')
        .next()
        .unwrap_or_default()
        .split(|c| c.is_ascii_whitespace())
        .filter(|f| !f.is_empty());
    let zombie = matches!(fields.next(), Some(b"Z" | b"X"));
    let start = fields
        .nth(18)
        .and_then(|v| std::str::from_utf8(v).ok())
        .and_then(|v| v.parse().ok())
        .ok_or(std::io::ErrorKind::InvalidData)?;
    Ok((start, zombie))
}

fn identity(pid: Option<u32>) -> Value {
    let Some(pid) = pid else { return json!({}) };
    json!({"pid":pid,"boot":boot(),"start":process(pid).ok().map(|p|p.0)})
}

// Unknown evidence is never a release authorization after restart.
pub(super) fn gone(saved: &Value) -> Option<bool> {
    let pid = u32::try_from(saved["pid"].as_u64()?).ok()?;
    let start = saved["start"].as_u64()?;
    if saved["boot"].as_str()? != boot()? {
        return Some(true);
    }
    match process(pid) {
        Ok((current, zombie)) => Some(zombie || start != current),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(true),
        Err(_) => None,
    }
}

fn host_event(slot: &Value, phase: &str) -> Value {
    if slot["assignment_ref"].is_string() {
        json!({"action":"assignment.runtime","phase":phase,"slot":slot})
    } else {
        json!({"action":format!("personal.{phase}"),"slot":slot})
    }
}

impl Owner {
    pub(super) fn launch(
        cp: ControlPlaneHandle,
        slot: Value,
        host: Arc<dyn HarnessHost>,
        config: HostConfig,
        sid: String,
        base: std::path::PathBuf,
    ) -> Self {
        let (started, ready) = oneshot::channel();
        let (stop, stopping) = oneshot::channel();
        let (finished, done) = oneshot::channel();
        let owner = Self {
            cp: cp.clone(),
            slot: slot.clone(),
            ready,
            stop,
            done,
        };
        let reference = slot["host_ref"].as_str().unwrap().to_owned();
        let pending = cp.services.2.clone();
        let task = tokio::spawn(async move {
            let mut events = host.subscribe_events();
            let outcome = host.start_host(&config).await;
            let process = identity(
                outcome
                    .as_ref()
                    .ok()
                    .and_then(|v| v.pid)
                    .or_else(|| host.pid()),
            );
            let mut registration = host_event(&slot, "host_running");
            registration["process"] = process.clone();
            let registered = cp.secretary_store(registration).await;
            let ok = registered.is_ok_and(|v| v == true)
                && outcome.is_ok_and(|info| info.mode == HostExecutionMode::Multiplexed);
            let _ = started.send(ok);
            // Dropping guarded_turn also requests cancellation.
            let cancel = stopping.await.unwrap_or(true);
            let _ = cp.secretary_store(host_event(&slot, "host_stopping")).await;
            if cancel {
                let _ =
                    tokio::time::timeout(Duration::from_secs(3), host.cancel_session(&sid)).await;
            }
            let teardown = host.stop_host();
            tokio::pin!(teardown);
            let exited = async {
                loop {
                    match events.recv().await {
                        Ok(HostEvent::HostExited { .. }) => return,
                        Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
                        _ => {}
                    }
                }
            };
            tokio::pin!(exited);
            let mut released = false;
            let stopped = tokio::select! {
                reply=&mut teardown=>reply.is_ok(),
                _=&mut exited=>{
                    if gone(&process)!=Some(false){released=cp.release_slot(&slot).await;}
                    teardown.await.is_ok()
                }
            };
            let verified = released || gone(&process).unwrap_or(stopped);
            if verified {
                let _ = std::fs::remove_dir_all(base);
            }
            if !released && (!verified || !cp.release_slot(&slot).await) {
                cp.reconcile_slot(&slot).await;
            }
            let _ = finished.send(());
            cp.services.2.changed.notify_one();
        });
        pending.tasks.lock().unwrap().insert(reference, task);
        owner
    }

    pub(super) async fn ready(&mut self) -> bool {
        (&mut self.ready).await.unwrap_or(false)
    }

    pub(super) async fn stop(self, cancel: bool) {
        let _ = self.stop.send(cancel);
        let wait = Duration::from_secs(if cancel { 13 } else { 10 });
        if !matches!(tokio::time::timeout(wait, self.done).await, Ok(Ok(()))) {
            self.cp.reconcile_slot(&self.slot).await;
        }
    }
}

impl ControlPlaneHandle {
    async fn release_slot(&self, slot: &Value) -> bool {
        match self.secretary_store(host_event(slot, "host_exit")).await {
            Ok(v) => {
                if v == true {
                    self.event_bus()
                        .personal_event(json!({"activity_changed":true}));
                }
                true
            }
            Err(_) => false,
        }
    }

    async fn reconcile_slot(&self, slot: &Value) {
        let mut check = host_event(slot, "host_reconcile");
        check["delay_ms"] = json!(0);
        let reply = self.secretary_store(check).await;
        if reply.is_ok_and(|v| v == true) {
            self.event_bus()
                .personal_event(json!({"activity_changed":true}));
            self.services.2.changed.notify_one();
        }
    }

    pub(in crate::secretary) async fn watch_personal_teardown(
        &self,
        mut stop: watch::Receiver<bool>,
    ) {
        let pending = &self.services.2;
        let mut events = self.event_bus().subscribe_personal();
        let mut backoff = BTreeMap::<String, i64>::new();
        while !*stop.borrow() {
            let changed = pending.changed.notified();
            pending
                .tasks
                .lock()
                .unwrap()
                .retain(|_, task| !task.is_finished());
            let delay = match self
                .secretary_store(json!({"action":"personal.host_pending"}))
                .await
            {
                Ok(batch) => {
                    let mut failed = false;
                    for slot in batch["slots"].as_array().into_iter().flatten() {
                        let reference = slot["host_ref"].as_str().unwrap_or_default();
                        if gone(&slot["process_ref"]) == Some(true) {
                            backoff.remove(reference);
                            failed |= !self.release_slot(slot).await;
                            continue;
                        }
                        let delay = slot["process_ref"]["start"].as_u64().map(|_| {
                            *backoff
                                .entry(reference.to_owned())
                                .and_modify(|ms| *ms = (*ms * 2).min(60_000))
                                .or_insert(1_000)
                        });
                        failed|=self.secretary_store(json!({"action":"personal.host_reconcile","slot":slot,"delay_ms":delay})).await.is_err();
                    }
                    if failed {
                        Some(1_000)
                    } else {
                        batch["next_ms"]
                            .as_i64()
                            .map(|due| due.saturating_sub(now_ms()).max(0))
                    }
                }
                Err(_) => Some(1_000),
            };
            tokio::select! {
                _=stop.changed()=>return,
                _=changed=>{},
                _=async{
                    loop {
                        match events.recv().await{
                            Ok(event) if event["activity_changed"]==true=>break,
                            Err(broadcast::error::RecvError::Lagged(_))=>break,
                            Err(broadcast::error::RecvError::Closed)=>std::future::pending().await,
                            _=>{}
                        }
                    }
                }=>{},
                _=async{match delay{Some(ms)=>tokio::time::sleep(Duration::from_millis(ms as u64)).await,None=>std::future::pending().await}}=>{}
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn host_slot_exit_needs_process_identity() {
    let mut saved = identity(Some(std::process::id()));
    assert_eq!(gone(&saved), Some(false));
    assert_eq!(gone(&json!({"pid":std::process::id()})), None);
    saved["start"] = json!(saved["start"].as_u64().unwrap() + 1);
    assert_eq!(gone(&saved), Some(true));
}
