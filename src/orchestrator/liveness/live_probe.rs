//! Real Linux child, monotonic clock and queue transactions. Only the test
//! Window has a short deadline. No harness, conversation or model is involved.
use super::{AttemptFault, Window, WorkLease, PROBE_TIMEOUT};
use crate::orchestrator::{
    commands::Commands,
    environment::{AttemptUpdate, RunUpdate},
    host::now_ms,
};
use crate::store::{mint_random_hex, sha256_hex, ControlCommand, Store, WorkCommand as W};
use serde_json::{json, Value};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::{sleep_until, timeout, Instant},
};

fn nonce() -> String {
    mint_random_hex(12).unwrap()
}

fn work(store: &mut Store, command: W) -> Value {
    store
        .execute_control(ControlCommand::Work(command))
        .unwrap()
        .value
}

fn user(store: &mut Store, request: Value) -> Value {
    work(
        store,
        W::User {
            project: "probe".into(),
            request,
        },
    )
}

fn write(store: &mut Store, mut request: Value) {
    request["version"] = user(store, json!({"action":"list"}))["version"].clone();
    request["request_id"] = json!(nonce());
    user(store, request);
}

fn complete(store: &mut Store, job: &Value, result: Value) -> Value {
    let run = job["run"].as_str().unwrap().to_owned();
    work(
        store,
        W::Stage {
            run: run.clone(),
            result,
        },
    );
    work(store, W::Finish { run })
}

fn queue() -> Store {
    let mut store = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
    store
        .execute_control(ControlCommand::CreateProject {
            name: "probe".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
    write(&mut store, json!({"action":"enable"}));
    for id in ["1", "2", "3", "4"] {
        store
            .execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: id.into(),
                token_hash: sha256_hex(&nonce()),
                credentials_path: "/unused".into(),
            })
            .unwrap();
        write(
            &mut store,
            json!({"action":"join","agent":id,"harness":"codex"}),
        );
    }
    write(&mut store, json!({"action":"leader","agent":"1"}));
    let order = |paths: &[&str]| {
        json!({"action":"create","outcome":nonce(),
        "scope":nonce(),"acceptance":nonce(),"write_paths":paths})
    };
    let mut root = order(&["src", "docs"]);
    root["dispatch_intent"] = json!("execute");
    write(&mut store, root);
    let leader = work(&mut store, W::Next);
    let child = |id: &str, path: &str| {
        let mut request = order(&[path]);
        request["owner"] = json!(id);
        request
    };
    let result = json!({"action":"wait","note":nonce(),"actions":[
        child("2","src"), child("3","src/mod"), child("4","docs")
    ]});
    assert_eq!(complete(&mut store, &leader, result)["state"], "WAITING");
    store
}

// Take the baseline before forking the foreground tool. Each '+' acknowledges
// at least 50 ms of *new CPU time*, then the tool keeps working until the next
// gate. Closing stdin releases both processes even on a failed assertion.
const HOST: &str = r#"
import os, select, signal, time
signal.alarm(10)
assert os.read(0, 1) == b'!'
if os.fork():
    os._exit(0 if os.wait()[1] == 0 else 1)
signal.alarm(8)
os.write(1, b'!')
while os.read(0, 1) == b'+':
    until = time.process_time() + .05
    while time.process_time() < until:
        sum(range(4096))
    os.write(1, b'+')
    while not select.select([0], [], [], 0)[0]:
        sum(range(4096))
"#;

#[tokio::test]
async fn v04_live_foreground_keeps_one_writer_and_allows_disjoint_work() {
    let mut store = queue();
    let job = work(&mut store, W::Next);
    assert_eq!(job["owner"], "2");
    let lease = WorkLease::new(job.clone());
    let run = job["run"].as_str().unwrap();
    let active = || W::Active { run: run.into() };
    let observe = |update| W::ObserveRun {
        run: run.into(),
        update: RunUpdate::Attempt(update),
    };
    let history = |store: &mut Store| {
        user(store, json!({"action":"run.history","run":run}))["items"][0]["attempt"].clone()
    };
    let mut host = Command::new("python3")
        .args(["-I", "-S", "-B", "-c", HOST])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let group = host.id();
    let mut gate = host.stdin.take().unwrap();
    let mut events = host.stdout.take().unwrap();
    let mut commands = Commands::new(group).await;
    work(&mut store, observe(AttemptUpdate::Sending(group)));
    work(&mut store, observe(AttemptUpdate::Connected(group)));
    commands.started("exec_command", None);
    gate.write_u8(b'!').await.unwrap();
    assert_eq!(events.read_u8().await.unwrap(), b'!');

    let mut window = Window::new();
    let start = Instant::now();
    for round in 0..2 {
        let previous_expiry = *lease.end.lock().unwrap();
        window.stall = Instant::now() + Duration::from_millis(30);
        let mut quiet = Window {
            stall: window.stall,
            ..Window::new()
        };
        gate.write_u8(b'+').await.unwrap();
        sleep_until(window.due()).await;
        assert_eq!(events.read_u8().await.unwrap(), b'+');
        assert!(Instant::now() >= window.stall);
        let busy = commands.busy(group).await;
        assert!(busy);
        let probe = work(&mut store, observe(AttemptUpdate::Probe(busy)));
        assert_eq!(probe, json!({"checkpoint":null,"progress_ms":null}));
        assert!(matches!(
            quiet.checked_work(&probe, now_ms(), false, None),
            Err(AttemptFault::Silent)
        ));
        window.checked_work(&probe, now_ms(), busy, None).unwrap();
        assert!(window.due() > Instant::now());
        lease.renew().unwrap();
        assert!(lease.live());
        assert!(*lease.end.lock().unwrap() > previous_expiry);
        assert_eq!(work(&mut store, active()), true);
        let attempt = history(&mut store);
        assert_eq!(attempt["state"], "running");
        assert!(attempt["last_active_command_ms"].is_i64());
        assert!(attempt["ended_ms"].is_null());
        let board = user(&mut store, json!({"action":"list"}));
        assert_eq!(board["orders"][1]["run"], run);
        assert_eq!(board["orders"][2]["owner"], "3");
        assert!(board["orders"][2]["run"].is_null());
        assert_eq!(board["orders"][2]["blockers"], json!(["write_conflict"]));
        if round == 0 {
            assert_eq!(work(&mut store, W::Next)["owner"], "4");
        }
        assert!(work(&mut store, W::Next).is_null());
        assert!(host.try_wait().unwrap().is_none());
    }
    let release = Instant::now();
    drop(gate);
    assert!(timeout(PROBE_TIMEOUT, host.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert!(!commands.busy(group).await);
    commands.update("exec_command", None, "completed");
    let receipt = complete(
        &mut store,
        &job,
        json!({"action":"submit","evidence":nonce()}),
    );
    assert_eq!(receipt["state"], "SUBMITTED");
    assert_eq!(history(&mut store)["state"], "completed");
    assert_eq!(work(&mut store, active()), false);
    assert_eq!(
        store
            .execute_control(ControlCommand::Work(observe(AttemptUpdate::Probe(true))))
            .unwrap_err()
            .code(),
        "stale_order_attempt"
    );
    let mut next = work(&mut store, W::Next);
    if next["owner"] == "1" {
        next = work(&mut store, W::Next);
    }
    assert_eq!(next["owner"], "3");
    let handoff = release.elapsed();
    assert!(handoff < PROBE_TIMEOUT, "handoff took {handoff:?}");
    eprintln!(
        "V04 foreground {:?}, release to next writer {handoff:?}",
        release - start
    );
}
