#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

const INSTALLER: &str = env!("CARGO_BIN_EXE_mpa");

fn command(home: &Path, bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("MPA_HOST_MODE", "off")
        .current_dir(home);
    cmd
}

fn install(home: &Path, args: &[&str]) -> String {
    install_with_mode(home, args, "off")
}

fn install_with_mode(home: &Path, args: &[&str], mode: &str) -> String {
    let out = command(home, Path::new(INSTALLER))
        .env("MPA_HOST_MODE", mode)
        .args(["install", "--no-plugins"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn check_paused_modes(state: &Path, expected: &[bool]) {
    let db = rusqlite::Connection::open(state.join("mailbox.sqlite3")).unwrap();
    let mut stmt = db
        .prepare("SELECT json_extract(body,'$.host_mode_off') FROM maintenance ORDER BY rowid")
        .unwrap();
    let modes = stmt
        .query_map([], |row| row.get::<_, bool>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(modes, expected);
}

#[test]
fn install_replaces_only_changed_managed_daemons_and_preserves_state() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let state = home.join(".local/state/my-power-agent");
    let bin = home.join(".local/bin");
    let channel = bin.join("agent-channel");
    let mpa = bin.join("mpa");
    let pid = || fs::read_to_string(state.join("daemon.pid")).unwrap();
    install(home, &[]);
    assert!(!state.exists());
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&state)
        .unwrap();
    let cfg = state.join("memory-config.json");
    let saved = br#"{"llm":{"model":"disposable","max_tokens":131072}}"#;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&cfg)
        .unwrap()
        .write_all(saved)
        .unwrap();
    // Simulate an older build with the same package version.
    fs::OpenOptions::new()
        .append(true)
        .open(&channel)
        .unwrap()
        .write_all(b"previous build")
        .unwrap();
    let status = || {
        command(home, &mpa)
            .args(["memory", "status"])
            .output()
            .unwrap()
    };
    let start = status();
    assert!(start.status.success(), "{start:?}");
    let old = pid();
    install(home, &["--no-restart"]);
    assert_eq!(old, pid());
    let report = install_with_mode(home, &[], "on");
    assert!(report.contains("Verified backup"), "{report}");
    let new = pid();
    assert_ne!(old, new);
    assert_eq!(fs::read(&cfg).unwrap(), saved);
    assert!(status().status.success());
    assert!(!install(home, &[]).contains("Verified backup"));
    assert_eq!(new, pid());
    let stopped = command(home, &mpa)
        .args(["doctor", "--pause"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{stopped:?}");
    let marker = state.join(".mpa-maintenance");
    let id = fs::read(&marker).unwrap();
    install(home, &[]);
    assert_eq!(fs::read(marker).unwrap(), id);
    check_paused_modes(&state, &[true, true]);
}

#[test]
fn install_leaves_manual_serve_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let state = home.join(".local/state/my-power-agent");
    install(home, &[]);
    let mut child = command(home, &home.join(".local/bin/agent-channel"))
        .arg("--state-dir")
        .arg(&state)
        .arg("serve")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let out = command(home, Path::new(INSTALLER))
        .args(["install", "--no-plugins"])
        .output()
        .unwrap();
    let live = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    child.wait().unwrap();
    assert!(line.contains("Listening on"), "{line}");
    assert!(live);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Restart it separately"),
        "{out:?}"
    );
}

#[tokio::test]
async fn upgrade_defers_busy_jobs_and_recovers_before_migration_on_copy_failure() {
    use agent_channel::orchestrator::exec::{BashStartRequest, ExecClient};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let state = home.join(".local/state/my-power-agent");
    let bin = home.join(".local/bin");
    let channel = bin.join("agent-channel");
    let mpa = bin.join("mpa");
    install(home, &[]);
    fs::OpenOptions::new()
        .append(true)
        .open(&channel)
        .unwrap()
        .write_all(b"old")
        .unwrap();
    let size = fs::metadata(&channel).unwrap().len();
    assert!(command(home, &mpa)
        .env("MPA_HOST_MODE", "on")
        .args(["memory", "status"])
        .output()
        .unwrap()
        .status
        .success());
    let pid = || fs::read_to_string(state.join("daemon.pid")).unwrap();
    let initial = pid();
    let failed_install = || {
        let out = command(home, Path::new(INSTALLER))
            .args(["install", "--no-plugins"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(fs::metadata(&channel).unwrap().len(), size);
        assert!(!state.join(".mpa-maintenance").exists());
        String::from_utf8(out.stderr).unwrap()
    };
    let db = rusqlite::Connection::open(state.join("mailbox.sqlite3")).unwrap();
    db.execute_batch("INSERT INTO agents(id,name,token_hash,credentials_path,created_ms,updated_ms)
        VALUES ('92','disposable',hex(zeroblob(32)),'unused',1,1);
        INSERT INTO person_profiles VALUES('92','temporary-92','disposable','custom',1);
        INSERT INTO exec_jobs(id,owner_agent_id,command,cwd,status,last_output_ms,timeout_sec,created_ms)
        VALUES('sample','92','sample','/','running',1,1,1);").unwrap();
    let busy = failed_install();
    assert!(busy.contains("upgrade_busy"), "{busy}");
    assert_eq!(pid(), initial);
    db.execute(
        "UPDATE exec_jobs SET status='completed',finished_ms=2 WHERE id='sample'",
        [],
    )
    .unwrap();
    drop(db);

    // The failed database check must reopen admission. An ownerless socket
    // job never gets an exec_jobs row, but must still prevent replacement.
    let exec = ExecClient::connect_unix(state.join("exec.sock"))
        .await
        .unwrap();
    let job = exec
        .bash_start(BashStartRequest {
            command: "while [ ! -e finish ]; do sleep 0.05; done".into(),
            cwd: Some(home.to_owned()),
            timeout_sec: Some(30),
            ..Default::default()
        })
        .await
        .unwrap();
    let busy = failed_install();
    assert!(busy.contains("upgrade_busy"), "{busy}");
    assert_eq!(pid(), initial);
    assert_eq!(
        exec.bash_status(&job.job_id).await.unwrap().state,
        "running"
    );
    fs::write(home.join("finish"), b"").unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = exec.bash_status(&job.job_id).await.unwrap();
            if status.state != "running" {
                assert_eq!(status.state, "exited");
                assert_eq!(status.exit_code, Some(0));
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("ownerless job did not finish");
    drop(exec);

    // A malformed destination forces a copy error after the verified backup.
    let plugin = home.join(".local/share/my-power-agent/plugins/agy");
    fs::rename(&plugin, plugin.with_extension("saved")).unwrap();
    fs::write(&plugin, b"blocked").unwrap();
    let failed = failed_install();
    assert!(failed.contains("previous service restored"), "{failed}");
    assert_ne!(pid(), initial);
    fs::remove_file(&plugin).unwrap();
    fs::rename(plugin.with_extension("saved"), &plugin).unwrap();
    assert!(install(home, &[]).contains("Verified backup"));
    let stopped = command(home, &mpa)
        .args(["doctor", "--pause"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{stopped:?}");
    // The original, restored and upgraded daemons all ran with hosts enabled
    // even though both installer invocations had MPA_HOST_MODE=off.
    check_paused_modes(&state, &[false, false, false]);
    let db = rusqlite::Connection::open(state.join("mailbox.sqlite3")).unwrap();
    let job: String = db
        .query_row(
            "SELECT status FROM exec_jobs WHERE id='sample' AND owner_agent_id='92'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(job, "completed");
}
