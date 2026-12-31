//! The terminal is absent. Drive the actual secretary watchers with
//! a paused Tokio timer and the same thread's store clock. All worker traffic
//! goes through this channel, including any accidental periodic reads.
use super::*;
use crate::control_plane::{ControlPlaneHandle, EventBus, WorkerJob, WorkerOp, WorkerReply};
use crate::memory::service::MemoryService;
use crate::orchestrator::{ManagedPaths, OrchestratorState};
use crate::store::{test_clock, WorkCommand};
use futures_util::FutureExt;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

#[test]
fn v16_no_secretary_poll_between_board_events_for_72_hours() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    test_clock::at(now_ms(), || runtime.block_on(exercise()));
}

async fn exercise() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state");
    crate::memory::config::ensure_private_dir(&state).unwrap();
    let paths = ManagedPaths::resolve(&state, Some(&home.path().join("data")));
    let memory =
        MemoryService::open(&state, Some(home.path().join("memory")), Default::default()).unwrap();
    let (tx, mut rx) = mpsc::channel::<WorkerJob>(8);
    let cp = ControlPlaneHandle::new(
        state,
        tx,
        Default::default(),
        Default::default(),
        EventBus::new(32),
        memory,
        std::sync::Arc::new(OrchestratorState::new(paths)),
    );
    let (mut s, turn, spec) = manager_setup();
    let mut call = tool(&turn, &spec);
    call["finish_handoff"] = json!(true);
    let goal = s.secretary(&call).unwrap().value;
    let root = field(&goal, "goal").unwrap();
    assert_eq!(goal["handoff_finished"], true);
    assert_eq!(receipt(&s.db, "p-root").unwrap()["status"], "done");
    let before = count(&s.db, "chat_calls");
    let (stop, rx_stop) = watch::channel(false);
    let watch = cp.secretary_watch(rx_stop);
    tokio::pin!(watch);
    let mut drain = |store: &mut Store| {
        let mut actions = Vec::new();
        loop {
            assert!(watch.as_mut().now_or_never().is_none());
            let Ok(job) = rx.try_recv() else {
                break;
            };
            let WorkerOp::Control(ControlCommand::Work(WorkCommand::Secretary { request })) =
                job.kind
            else {
                panic!("unexpected host or other worker request")
            };
            let mut action = field(&request, "action").unwrap().to_owned();
            if action == "assignment.runtime" {
                action.push('/');
                action.push_str(field(&request, "phase").unwrap());
            }
            assert!(
                matches!(
                    action.as_str(),
                    "tick"
                        | "personal.reconcile"
                        | "manager.queue"
                        | "assignment.runtime/recover"
                        | "assignment.runtime/pending"
                        | "dispatch.resume"
                        | "personal.host_pending"
                ),
                "{action}"
            );
            let outcome = store.secretary(&request).unwrap();
            assert!(outcome.value["next_ms"].is_null());
            assert!(outcome.value["jobs"].as_array().is_none_or(Vec::is_empty));
            assert_ne!(outcome.value["reports"], true);
            assert!(job
                .response
                .send(WorkerReply::Control(Ok(outcome.value)))
                .is_ok());
            actions.push(action);
            assert!(actions.len() <= 8);
        }
        actions
    };
    let init = drain(&mut s);
    for action in ["tick", "personal.reconcile", "manager.queue"] {
        assert!(init.iter().any(|a| a == action), "{init:?}");
    }
    let planning = init
        .iter()
        .filter(|a| a.starts_with("assignment.runtime/"))
        .map(String::as_str)
        .collect::<Vec<_>>();
    // Startup reconciliation and discovery may read once. The hour-by-hour
    // checks below reject every recurring read, including both of these.
    assert!(
        matches!(
            planning.as_slice(),
            ["assignment.runtime/recover"]
                | ["assignment.runtime/recover", "assignment.runtime/pending"]
        ),
        "{planning:?}"
    );
    let start = tokio::time::Instant::now();
    let mut child = String::new();
    for step in 0..4 {
        let tx = s.db.transaction().unwrap();
        let project = Store::query_project(&tx, "delta").unwrap().unwrap();
        let mut b = Board::load(&tx, &project).unwrap();
        let i = b.index(root).unwrap();
        match step {
            0 => {
                b.orders[i].state = "RUNNING".into();
                child=b.create("0",&json!({"parent":root,"owner":"8382","scope":mint_random_hex(6).unwrap(),"outcome":mint_random_hex(6).unwrap(),"acceptance":mint_random_hex(6).unwrap()})).unwrap();
            }
            1 => {
                let j = b.index(&child).unwrap();
                b.orders[j].state = "SUBMITTED".into();
                b.orders[j].version += 1;
                b.orders[j].result = Some(mint_random_hex(6).unwrap());
            }
            2 => {
                b.orders[i].state = "WAITING".into();
                b.orders[i]
                    .meeting_waits
                    .insert(mint_random_hex(6).unwrap());
            }
            _ => {
                b.orders[i].state = "READY".into();
                b.orders[i].meeting_waits.clear();
                let j = b.index(&child).unwrap();
                b.orders[j].version += 1;
                b.orders[j].state = "READY".into();
            }
        }
        b.version += 1;
        b.save(&tx, "delta").unwrap();
        tx.commit().unwrap();
        cp.event_bus()
            .publish("delta", "work_changed", None, json!({}));
        assert_eq!(drain(&mut s), ["tick"]);
        for _ in 0..18 {
            let hour = Duration::from_secs(3600);
            test_clock::advance(hour);
            tokio::time::advance(hour).await;
            assert_eq!(drain(&mut s), Vec::<String>::new());
        }
    }
    assert_eq!(start.elapsed(), Duration::from_secs(72 * 3600));
    let done = receipt(&s.db, field(&turn, "request_id").unwrap()).unwrap();
    assert_eq!(done["starts"], 1);
    assert_eq!(done["status"], "done");
    assert_eq!(count(&s.db, "chat_calls"), before);
    assert_eq!(count(&s.db, "personal_turns"), 1);
    stop.send(true).unwrap();
    watch.await;
    let mut fresh = message(&s.db, "fresh");
    fresh["text"] = json!(mint_random_hex(16).unwrap());
    fresh["dispatch_protocol"] = json!(2);
    s.secretary(&fresh).unwrap();
    assert_eq!(launch(&s.db, "fresh").unwrap()["starts"], 1);
}
