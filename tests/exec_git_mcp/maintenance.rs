use super::*;
use std::process::Output;
const MPA: &str = env!("CARGO_BIN_EXE_mpa");

fn doctor(p: &TestProject, args: &[&str]) -> Command {
    let mut command = Command::new(MPA);
    command
        .arg("doctor")
        .args(args)
        .current_dir(&p.ws.root)
        .env("HOME", &p.ws.root)
        .env("AGENT_CHANNEL_STATE_DIR", p.ws.state_dir())
        .env("MPA_DATA_DIR", p.ws.data_dir())
        .env("AGENT_MEMORY_DIR", p.ws.memory_dir())
        .env_remove("MPA_ADMIN_HTTP")
        .env_remove("AGENT_MEMORY_ADMIN_ENDPOINT")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn report(o: Output) -> Value {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn wait(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !check() {
        assert!(
            Instant::now() < deadline,
            "maintenance transition timed out"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn pause_finishes_the_claimed_run_blocks_new_work_and_requires_an_exact_resume() {
    let p = TestProject::new();
    let started = p.ws.root.join("started");
    let release = p.ws.root.join("release");
    p.assignment(&format!(
        r#"
    import time
    Path({:?}).touch()
    for _ in range(500):
        if Path({:?}).exists():break
        time.sleep(0.05)
    else: raise RuntimeError("run not released")
    assert call("whoami")["agent_id"]==job["owner"]
    return dict(action="submit",evidence="checked during maintenance")
"#,
        started, release
    ));
    let mut daemon = p.start();
    p.setup("first");
    p.write(json!({"action":"create","outcome":"second","scope":"source","acceptance":"check"}));
    p.write(json!({"action":"automatic","on":true}));
    wait(|| started.exists());
    assert!(!doctor(&p, &["--pause"])
        .env("AGENT_MEMORY_DIR", p.ws.root.join("wrong"))
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(p.board()["active_runs"].as_array().unwrap().len(), 1);
    let mut request = doctor(&p, &["--pause"]).spawn().unwrap();
    let db = p.db();
    wait(|| {
        assert!(
            request.try_wait().unwrap().is_none(),
            "doctor exited before the in-flight Run"
        );
        db.query_row(
            "SELECT count(*) FROM maintenance WHERE phase='draining'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .ok()
            == Some(1)
    });
    let refused = run_cli(
        MPA_PROJECT_BIN,
        &p.ws.state_dir(),
        &p.ws.memory_dir(),
        &p.ws.data_dir(),
        &["work", "--name", "snap", r#"{"action":"list"}"#],
        Some(&p.path),
    );
    assert!(!refused.status.success());
    assert!(request.try_wait().unwrap().is_none());
    drop(db);
    let retries: Vec<_> = (0..4)
        .map(|_| doctor(&p, &["--pause"]).spawn().unwrap())
        .collect();
    fs::write(&release, "").unwrap();
    wait(|| request.try_wait().unwrap().is_some());
    let paused = report(request.wait_with_output().unwrap());
    for mut retry in retries {
        wait(|| retry.try_wait().unwrap().is_some());
        assert_eq!(report(retry.wait_with_output().unwrap()), paused);
    }
    let pause = &paused["maintenance"];
    assert_eq!(pause["phase"], "paused");
    assert_eq!(pause["projects"]["snap"]["automatic"], true);
    assert_eq!(pause["projects"]["snap"]["status"], "active");
    let id = pause["id"].as_str().unwrap();
    assert_eq!(paused["writable"], false);
    assert!(daemon.child.as_mut().unwrap().wait().unwrap().success());
    daemon.child.take();
    let db = p.db();
    assert_eq!(
        db.query_row("SELECT count(*) FROM work_runs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT phase FROM snapshot_runs", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "cleaned"
    );
    drop(db);
    assert_eq!(report(doctor(&p, &["--storage"]).output().unwrap()), paused);
    assert_eq!(report(doctor(&p, &["--pause"]).output().unwrap()), paused);
    assert!(!doctor(&p, &["--resume", "wrong"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!doctor(&p, &["--resume", id])
        .env("MPA_DATA_DIR", p.ws.root.join("other"))
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(report(doctor(&p, &["--storage"]).output().unwrap()), paused);
    let resumed = report(doctor(&p, &["--resume", id]).output().unwrap());
    assert!(resumed["maintenance"].is_null() && resumed["writable"] == true);
    assert!(!p.ws.state_dir().join("admin.sock").exists());
    assert!(!doctor(&p, &["--resume", id])
        .output()
        .unwrap()
        .status
        .success());
    let _daemon = p.start();
    let board = p.until(|b| b["orders"][1]["state"] == "SUBMITTED");
    assert_eq!(board["orders"][0]["result"], "checked during maintenance");
    assert_eq!(
        p.db()
            .query_row("SELECT count(*) FROM work_runs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
}

use agent_channel::storage::{maintenance::Roots, StorageGuard};

#[tokio::test]
async fn maintenance_is_local_and_guards_all_three_roots_without_expanding_policy() {
    let p = TestProject::new();
    let w = &p.ws;
    let state = w.state_dir();
    let memory = w.memory_dir();
    let data = w.data_dir();
    let mut daemon = DaemonGuard::spawn(&state, &memory, &data, Some(&p.path));
    let secret = fs::read_to_string(state.join("admin.token")).unwrap();
    let client = agent_channel::admin_client::AdminClient::connect_http(
        &daemon.admin_http,
        Some(secret.trim().into()),
    )
    .unwrap();
    let roots = Roots::resolve(&state, Some(&data), Some(&memory)).unwrap();
    assert!(client
        .pause(&roots)
        .await
        .unwrap_err()
        .contains("local daemon socket"));
    assert!(client.health().await.unwrap().ok);
    p.setup("parked");
    let paused = report(doctor(&p, &["--pause"]).output().unwrap());
    assert!(daemon.child.take().unwrap().wait().unwrap().success());
    let m = &paused["maintenance"];
    assert_eq!(m["host_mode_off"], true);
    assert_eq!(m["projects"]["snap"]["automatic"], false);
    let id = m["id"].as_str().unwrap();
    let other = TempWorkspace::new("other");
    for (s, d, mem) in [
        (state.clone(), other.data_dir(), other.memory_dir()),
        (other.state_dir(), data.clone(), other.memory_dir()),
        (other.state_dir(), other.data_dir(), memory.clone()),
    ] {
        for manage in [false, true] {
            // A concurrent fork may hold the preceding probe's lock until
            // exec. A busy lease alone does not prove the marker is honored.
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let reason = StorageGuard::start(&s, Some(&d), Some(&mem), manage)
                    .err()
                    .expect("paused roots must never admit a writer")
                    .to_string();
                if reason.starts_with("storage_busy:") && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                assert!(
                    reason.contains("maintenance_active"),
                    "{s:?} {d:?} {mem:?} manage={manage} {reason}"
                );
                break;
            }
        }
    }
    let autolaunch = run_cli(
        MPA_PROJECT_BIN,
        &state,
        &memory,
        &data,
        &["list"],
        Some(&p.path),
    );
    assert!(!autolaunch.status.success());
    assert!(String::from_utf8_lossy(&autolaunch.stderr).contains("maintenance_active"));
    assert!(!state.join("daemon.log").exists());
    assert!(StorageGuard::offline(&state, Some(&data), Some(&memory), true).is_err());
    let marker = memory.join(".mpa-maintenance");
    fs::write(&marker, "0".repeat(32)).unwrap();
    assert!(StorageGuard::resume(&roots, id, false).is_err());
    assert!(state.join(".mpa-maintenance").is_file());
    fs::write(marker, id).unwrap();
    assert!(StorageGuard::resume(&roots, id, true).is_err());
    let resumed = report(doctor(&p, &["--resume", id]).output().unwrap());
    assert_eq!(resumed["writable"], true);
    let _daemon = p.start();
    assert_eq!(p.board()["automatic"], false);
}

#[test]
fn interrupted_drain_stays_locked_and_a_partial_release_is_retryable() {
    let p = TestProject::new();
    let mut daemon = p.start();
    p.db()
        .execute_batch(
            "CREATE TRIGGER interruption BEFORE UPDATE OF phase ON maintenance
        WHEN new.phase IN ('paused','released') BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    assert!(!doctor(&p, &["--pause"]).output().unwrap().status.success());
    assert!(!daemon.child.take().unwrap().wait().unwrap().success());
    let inspect = || report(doctor(&p, &["--storage"]).output().unwrap());
    let draining = inspect();
    assert_eq!(draining["maintenance"]["phase"], "draining");
    let id = draining["maintenance"]["id"].as_str().unwrap();
    for args in [
        &["--resume", id][..],
        &["--pause"],
        &["--abort-pause", "wrong"],
    ] {
        assert!(!doctor(&p, args).output().unwrap().status.success());
    }
    assert_eq!(inspect(), draining);
    assert!(!doctor(&p, &["--abort-pause", id])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(inspect()["maintenance"]["phase"], "aborting");
    assert_eq!(inspect()["writable"], false);
    p.db().execute("DROP TRIGGER interruption", []).unwrap();
    assert_eq!(
        report(doctor(&p, &["--abort-pause", id]).output().unwrap())["writable"],
        true
    );
}

#[path = "handover.rs"]
mod handover;

#[test]
fn pause_preserves_scoped_authentication_for_claimed_meeting_runs_only() {
    let p = TestProject::new();
    let started = p.ws.root.join("attending");
    let release = p.ws.root.join("finish");
    let custom = format!(
        r#"
    if os.environ.get("MPA_PROJECT_ROLE")!="meeting":
        return dict(action="meeting.open",topic="Login",question="Duration?",impact="Lock",options=["10 min","30 min"])
    import time
    Path({started:?}).touch()
    for _ in range(500):
        if Path({release:?}).exists():break
        time.sleep(.05)
    else: raise RuntimeError("expected maintenance")
    assert call("whoami")["role"]=="meeting"
    for op in ("project_info","secretary_context","memory_add","send"):
        assert call(op)["error"]=="service_operation_denied"
    return dict(action="ready")
"#
    );
    let (before, _) = HOST.split_once("def assignment():").unwrap();
    let tail = HOST.rfind("for line in sys.stdin:").unwrap();
    fs::write(
        p.ws.root.join("stub-bin/codex"),
        format!("{before}def assignment():\n{custom}\n{}", &HOST[tail..]),
    )
    .unwrap();
    let mut daemon = p.start();
    p.setup("r1");
    p.write(json!({"action":"revise","id":p.board()["orders"][0]["id"],"outcome":"r1","acceptance":"verified","meeting_first":true}));
    p.write(json!({"action":"automatic","on":true}));
    wait(|| started.exists());
    let mut request = doctor(&p, &["--pause"]).spawn().unwrap();
    wait(|| p.ws.state_dir().join(".mpa-maintenance").exists());
    assert!(request.try_wait().unwrap().is_none());
    fs::write(release, "").unwrap();
    wait(|| request.try_wait().unwrap().is_some());
    let paused = report(request.wait_with_output().unwrap());
    assert_eq!(paused["maintenance"]["phase"], "paused");
    assert!(daemon.child.take().unwrap().wait().unwrap().success());
    let db = p.db();
    let count = |sql| db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
    let runs = count("SELECT count(*) FROM meeting_runs");
    assert!((1..=2).contains(&runs));
    assert_eq!(
        count("SELECT count(*) FROM meeting_events WHERE kind='ready'"),
        runs
    );
    assert_eq!(count("SELECT count(*) FROM meeting_runs WHERE stage='ready' AND json_extract(receipt,'$.state')='recorded'"), runs);
    assert_eq!(
        count("SELECT count(*) FROM work_runs WHERE ended_ms IS NULL"),
        0
    );
}
