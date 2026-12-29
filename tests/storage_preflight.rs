use rusqlite::Connection;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_agent-channel");
include!("fixtures/previous_writer.rs");

struct Fixture {
    root: PathBuf,
    state: PathBuf,
    memory: PathBuf,
    data: PathBuf,
    mailbox: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "mpa-upgrade-{}",
            agent_channel::store::mint_random_hex(8).unwrap()
        ));
        let state = root.join("state");
        let memory = root.join("memory");
        let data = root.join("data");
        let hub = data.join("workspaces/app/hub.git");
        for path in [&state, &hub, &memory.join("shared")] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .unwrap();
        }
        assert!(Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&hub)
            .status()
            .unwrap()
            .success());
        let mailbox = state.join("mailbox.sqlite3");
        let db = Connection::open(&mailbox).unwrap();
        db.execute_batch(include_str!("fixtures/m16-mailbox.sql"))
            .unwrap();
        db.execute(
            "UPDATE projects SET hub_git_path=?1",
            [hub.to_str().unwrap()],
        )
        .unwrap();
        let kb = Connection::open(memory.join("shared/kb.sqlite3")).unwrap();
        kb.execute_batch(include_str!("fixtures/m16-kb.sql"))
            .unwrap();
        for dir in ["agents/801", "work/app/app-memory/801"] {
            let dir = memory.join(dir);
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .unwrap();
            Connection::open(dir.join("memory.sqlite3"))
                .unwrap()
                .execute_batch(include_str!("fixtures/m16-memory.sql"))
                .unwrap();
        }
        Self {
            root,
            state,
            memory,
            data,
            mailbox,
        }
    }

    fn run(&self, mode: &str) -> Output {
        let mut cmd = Command::new(BIN);
        cmd.arg("--state-dir")
            .arg(&self.state)
            .arg(mode)
            .env("MPA_HOST_MODE", "off")
            .env("MPA_DATA_DIR", &self.data)
            .env("AGENT_MEMORY_DIR", &self.memory)
            .env("HOME", &self.root);
        if mode == "admin-serve" {
            cmd.args(["--listen", "127.0.0.1:0"]);
        }
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline || self.state.join("admin.sock").exists() {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.wait_with_output().unwrap()
    }
    fn report(&self, mode: &str) -> Value {
        let out = self.run(mode);
        assert!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn snapshot(&self) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        fn visit(path: &std::path::Path, files: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
            for e in fs::read_dir(path).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    visit(&p, files);
                } else if p.is_file() {
                    files.insert(p.clone(), fs::read(p).unwrap());
                }
            }
        }
        let mut files = std::collections::BTreeMap::new();
        visit(&self.root, &mut files);
        files
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn check_is_read_only_and_offline_upgrade_never_recovers_runs() {
    let f = Fixture::new();
    let before = f.snapshot();
    let report = f.report("storage-check");
    assert!(
        before == f.snapshot(),
        "read-only inspection modified the fixture"
    );
    assert_eq!(
        report["state"],
        f.state.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        report["data"],
        f.data.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        report["memory"],
        f.memory.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(report["databases"][0]["format"], 0);
    assert_eq!(report["counts"]["orders"], 1);
    assert_eq!(report["counts"]["pending_proposals"], 1);
    assert_eq!(report["counts"]["unfinished_runs"], 1);
    assert_eq!(report["counts"]["open_issues"], 1);
    assert_eq!(report["counts"]["staffing_steps"], 0);
    assert_eq!(report["counts"]["staffing_needs"], 0);
    assert_eq!(report["counts"]["goal_grants"], 0);
    assert_eq!(report["counts"]["staffing_delegations"], 0);
    assert_eq!(report["counts"]["staffing_decisions"], 0);
    for _ in 0..2 {
        let new = f.report("storage-migrate");
        assert_eq!(new["counts"], report["counts"]);
        assert!(new["databases"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["format"] == 1));
        assert!(!f.state.join("admin.sock").exists());
    }
    let db = Connection::open(&f.mailbox).unwrap();
    let row:(String,String,bool)=db.query_row("SELECT uid,status,json_extract(body,'$.automatic') FROM projects JOIN project_instances ON name=project JOIN work_boards USING(project)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(row, ("app-instance".into(), "paused".into(), false));
    assert!(db
        .execute("UPDATE work_boards SET body='{}'", [])
        .unwrap_err()
        .to_string()
        .contains("unresolved_issue_lock"));
    let kb = Connection::open(f.memory.join("shared/kb.sqlite3")).unwrap();
    assert_eq!(
        kb.query_row("SELECT content FROM kb_documents", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "preserved"
    );
}

mod v25_memory_initialization {
    use super::*;
    use std::path::Path;

    fn rolled_back_store(path: &Path) {
        assert!(!path.exists());
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(path.parent().unwrap())
            .unwrap();
        let db = Connection::open(path).unwrap();
        // Switching to WAL persists the first page even when no DDL commits.
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             BEGIN IMMEDIATE;
             CREATE TABLE first_table(id INTEGER PRIMARY KEY);
             ROLLBACK;",
        )
        .unwrap();
        assert_empty(&db, true);
    }

    fn assert_empty(db: &Connection, pristine: bool) {
        assert_eq!(
            db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let pragma = |name| {
            db.pragma_query_value(None, name, |r| r.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(pragma("user_version"), 0);
        assert_eq!(pragma("application_id"), 0);
        assert_eq!(pragma("page_count"), 1);
        assert_eq!(pragma("schema_version") == 0, pristine);
    }

    fn check_recovery(f: &Fixture, paths: &[PathBuf], kind: &str, writer: i64) {
        for path in paths {
            rolled_back_store(path);
        }
        let before = f.snapshot();
        let preview = f.report("storage-check");
        assert!(
            before == f.snapshot(),
            "preflight changed the interrupted store"
        );
        assert_eq!(preview["writable"], true);
        let migrated = f.report("storage-migrate");
        assert_eq!(
            migrated["databases"],
            f.report("storage-migrate")["databases"]
        );
        assert_eq!(
            migrated["databases"],
            f.report("storage-check")["databases"]
        );
        for path in paths {
            let path = path.canonicalize().unwrap();
            for (report, format, expected) in [(&preview, 0, 0), (&migrated, 1, writer)] {
                let entry = report["databases"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|d| d["path"] == path.to_str().unwrap())
                    .unwrap_or_else(|| panic!("missing database {}", path.display()));
                assert_eq!(entry["kind"], kind);
                assert_eq!(entry["format"], format);
                assert_eq!(entry["min_writer"], expected);
            }
        }
    }

    #[test]
    fn agent_and_work_stores_retry_after_rollback() {
        let f = Fixture::new();
        let key = agent_channel::store::mint_random_hex(16).unwrap();
        Connection::open(&f.mailbox)
            .unwrap()
            .execute(
                "UPDATE project_instances SET memory_key=? WHERE project='app'",
                [&key],
            )
            .unwrap();
        let agent = f.memory.join("agents/802/memory.sqlite3");
        let work = f
            .memory
            .join("work/app")
            .join(key)
            .join("802/memory.sqlite3");
        check_recovery(&f, &[agent, work], "memory", 3);
    }

    #[test]
    fn shared_knowledge_retries_after_rollback() {
        let f = Fixture::new();
        fs::rename(f.memory.join("shared"), f.root.join("old-shared")).unwrap();
        check_recovery(&f, &[f.memory.join("shared/kb.sqlite3")], "knowledge", 2);
    }

    fn rejected(f: &Fixture, reason: &str) {
        let before = f.snapshot();
        for mode in ["storage-check", "storage-migrate"] {
            let out = f.run(mode);
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(
                !out.status.success() && error.contains(reason),
                "{mode} {error}"
            );
            assert!(before == f.snapshot(), "{mode} changed a rejected store");
        }
    }

    #[test]
    fn a_truncated_file_is_not_a_rolled_back_first_page() {
        for relative in ["agents/801/memory.sqlite3", "shared/kb.sqlite3"] {
            let f = Fixture::new();
            fs::write(f.memory.join(relative), []).unwrap();
            rejected(&f, "unsupported_storage_format");
        }
    }

    #[test]
    fn partial_legacy_memory_is_rejected_even_without_rows() {
        let f = Fixture::new();
        let db = Connection::open(f.memory.join("agents/801/memory.sqlite3")).unwrap();
        db.execute("DROP TABLE skills", []).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM memories", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(db);
        rejected(&f, "invalid skills in memory");
    }

    #[test]
    fn dropped_schema_is_not_an_interrupted_first_open() {
        for relative in ["agents/802/memory.sqlite3", "shared/kb.sqlite3"] {
            let f = Fixture::new();
            let path = f.memory.join(relative);
            if path.exists() {
                fs::remove_file(&path).unwrap();
            }
            rolled_back_store(&path);
            let db = Connection::open(&path).unwrap();
            // VACUUM leaves a single page, just like the rolled-back case.
            db.execute_batch("CREATE TABLE prior(id); DROP TABLE prior; VACUUM;")
                .unwrap();
            assert_empty(&db, false);
            drop(db);
            rejected(&f, "unsupported_storage_format");
        }
    }

    #[test]
    fn an_empty_mailbox_still_requires_its_own_schema() {
        let f = Fixture::new();
        fs::remove_file(&f.mailbox).unwrap();
        rolled_back_store(&f.mailbox);
        rejected(&f, "unsupported_storage_format");
    }
}

#[test]
fn future_memory_format_prevents_any_mailbox_migration() {
    let f = Fixture::new();
    let kb = f.memory.join("shared/kb.sqlite3");
    Connection::open(&kb)
        .unwrap()
        .execute_batch("PRAGMA user_version=999")
        .unwrap();
    let before = fs::read(&f.mailbox).unwrap();
    for mode in ["storage-check", "storage-migrate", "serve", "admin-serve"] {
        let out = f.run(mode);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains("unsupported_storage_format"),
            "{mode}: {err}"
        );
        assert!(fs::read(&f.mailbox).unwrap() == before);
        assert!(!f.state.join("admin.sock").exists());
        assert!(!f.state.join("daemon.pid").exists());
    }
}

#[test]
fn committed_wal_frames_are_checked_without_checkpointing() {
    let f = Fixture::new();
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=700;",
    )
    .unwrap();
    let before = f.snapshot();
    assert!(
        f.state
            .join("mailbox.sqlite3-wal")
            .metadata()
            .unwrap()
            .len()
            > 0
    );
    let out = f.run("storage-check");
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported_storage_format"));
    assert!(before == f.snapshot());
}

#[test]
fn resume_after_mailbox_step_and_honor_reader_writer_limits() {
    let f = Fixture::new();
    // Simulate exit after the mailbox transaction, before opening MemOS.
    drop(agent_channel::store::Store::open(&f.mailbox, 32, Default::default()).unwrap());
    let mixed = f.report("storage-check");
    assert_eq!(mixed["databases"].as_array().unwrap().len(), 4);
    assert_eq!(mixed["databases"][0]["format"], 1);
    assert_eq!(mixed["databases"][1]["format"], 0);
    let migrated = f.report("storage-migrate");
    assert_eq!(mixed["counts"], migrated["counts"]);
    let path = f.memory.join("work/app/app-memory/801/memory.sqlite3");
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE mpa_format SET min_writer=99", [])
        .unwrap();
    let before = f.snapshot();
    assert_eq!(f.report("storage-check")["writable"], false);
    let err = f.run("storage-migrate");
    assert!(String::from_utf8_lossy(&err.stderr).contains("newer writer required"));
    assert!(before == f.snapshot());
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE mpa_format SET min_reader=99", [])
        .unwrap();
    assert!(!f.run("storage-check").status.success());
}

#[test]
fn missing_or_relocated_hub_blocks_recovery_and_offline_migration() {
    let f = Fixture::new();
    fs::rename(
        f.data.join("workspaces/app"),
        f.data.join("workspaces/removed"),
    )
    .unwrap();
    let before = f.snapshot();
    let report = f.report("storage-check");
    assert_eq!(report["workspace_errors"].as_array().unwrap().len(), 1);
    assert_eq!(report["writable"], false);
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
    assert!(String::from_utf8_lossy(&f.run("serve").stderr).contains("workspace_mismatch"));
}

// Other tests start subprocesses concurrently. A fork can briefly share a
// just-dropped open file description until exec closes inherited descriptors.
fn assert_released(dir: &std::path::Path) {
    let f = fs::File::open(dir).unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        match f.try_lock() {
            Ok(()) => {
                f.unlock().unwrap();
                return;
            }
            Err(fs::TryLockError::WouldBlock) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("{} lease not released: {e}", dir.display()),
        }
    }
}

#[tokio::test]
async fn standalone_memory_client_holds_the_same_maintenance_lock() {
    use agent_channel::admin_client::AdminClient;
    let f = Fixture::new();
    let client = AdminClient::connect_auto(&f.state, Some(f.memory.clone()))
        .await
        .unwrap();
    let clone = client.clone();
    drop(client);
    for mode in ["storage-check", "storage-migrate", "admin-serve", "serve"] {
        let out = f.run(mode);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("storage_busy"),
            "{mode}"
        );
    }
    drop(clone);
    assert_released(&f.memory);
    assert_eq!(f.report("storage-check")["writable"], true);
}

#[test]
fn symlinked_database_and_unrecognized_legacy_database_are_rejected() {
    let f = Fixture::new();
    let path = f.memory.join("agents/801/memory.sqlite3");
    fs::rename(&path, f.root.join("other")).unwrap();
    std::os::unix::fs::symlink(f.root.join("other"), &path).unwrap();
    let err = f.run("storage-migrate");
    assert!(String::from_utf8_lossy(&err.stderr).contains("unsafe_storage_file"));
    fs::remove_file(&path).unwrap();
    Connection::open(&path)
        .unwrap()
        .execute("CREATE TABLE unrelated(a)", [])
        .unwrap();
    let before = f.snapshot();
    let err = f.run("storage-migrate");
    assert!(String::from_utf8_lossy(&err.stderr).contains("unsupported_storage_format"));
    assert!(before == f.snapshot());
}

#[test]
fn similar_table_names_do_not_identify_a_legacy_database() {
    let f = Fixture::new();
    let path = f.memory.join("agents/801/memory.sqlite3");
    Connection::open(&path)
        .unwrap()
        .execute_batch("ALTER TABLE memories RENAME COLUMN agent_id TO unrelated")
        .unwrap();
    let before = f.snapshot();
    let err = f.run("storage-migrate");
    assert!(String::from_utf8_lossy(&err.stderr).contains("unsupported_storage_format"));
    assert!(before == f.snapshot());
}

#[test]
fn guard_rejects_mismatched_client_before_initialization() {
    let f = Fixture::new();
    let before = f.snapshot();
    let out = Command::new(BIN)
        .arg("--state-dir")
        .arg(&f.state)
        .args(["serve", "--require-storage-format", "88"])
        .env("MPA_HOST_MODE", "off")
        .env("MPA_DATA_DIR", &f.data)
        .env("AGENT_MEMORY_DIR", &f.memory)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("incompatible_storage_client"));
    assert!(before == f.snapshot());
}

#[test]
fn doctor_storage_reads_offline_without_a_checkout_or_auto_launch() {
    let f = Fixture::new();
    let before = f.snapshot();
    let output = Command::new(env!("CARGO_BIN_EXE_mpa"))
        .args(["doctor", "--storage"])
        .current_dir(&f.root)
        .env("HOME", &f.root)
        .env("AGENT_CHANNEL_STATE_DIR", &f.state)
        .env("MPA_DATA_DIR", &f.data)
        .env("AGENT_MEMORY_DIR", &f.memory)
        .env_remove("MPA_ADMIN_HTTP")
        .env_remove("AGENT_MEMORY_ADMIN_ENDPOINT")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        f.report("storage-check")
    );
    assert!(before == f.snapshot());
}

#[test]
fn v25_legacy_wait_keeps_the_original_matter_until_first_online_open() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    let mut board: Value = db
        .query_row(
            "SELECT body FROM work_boards WHERE project='app'",
            [],
            |r| Ok(serde_json::from_str(&r.get::<_, String>(0)?).unwrap()),
        )
        .unwrap();
    board["orders"][0]["parent"] = serde_json::json!("WO-2");
    let qid = format!(
        "Q-{}",
        agent_channel::store::sha256_hex(
            &serde_json::json!(["WO-2", 3, "802", "Waiting"]).to_string()
        )
    );
    board["orders"].as_array_mut().unwrap().push(serde_json::json!({
        "id":"WO-2","issuer":"0","owner":"802","outcome":"Review","scope":"src","acceptance":"pass",
        "depends_on":[],"hold":false,"approval":false,"state":"WAITING","version":3,"note":"Waiting",
        "question_id":qid,"questions":[{"id":qid,"version":3,"asked_by":"802","asked_ms":12,"question":"Waiting"}]
    }));
    db.execute(
        "UPDATE work_boards SET body=? WHERE project='app'",
        [board.to_string()],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO secretary_messages(project,uid,origin,kind,matter,body,created_ms)
         VALUES('app','app-instance','user','user','follow','{}',11);
         INSERT INTO secretary_matters(id,project,uid,revision,goal,state,waiting_for,next_action,
            timezone,order_id,source_seq,receipt,updated_ms,since_event)
         VALUES('follow','app','app-instance',1,'Review','waiting_user','0','等待答复或解除阻塞',
            'UTC','WO-2',last_insert_rowid(),'{}',12,0);",
    )
    .unwrap();
    previous_writer(&db, 55);
    let state = || {
        db.query_row(
            "SELECT state||':'||waiting_for FROM secretary_matters WHERE id='follow'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    for _ in 0..2 {
        f.report("storage-migrate");
        assert_eq!(state(), "waiting_user:0");
    }
    for _ in 0..2 {
        drop(agent_channel::store::Store::open(&f.mailbox, 16, Default::default()).unwrap());
        assert_eq!(state(), "waiting_member:802");
    }
}

#[test]
fn older_mailbox_is_upgraded_once_and_lost_delivery_records_block_reinitialization() {
    let f = Fixture::new();
    f.report("storage-migrate");
    // Recreate the previous preflight-only version without a delivery table.
    previous_writer(&Connection::open(&f.mailbox).unwrap(), 1);
    let old = f.report("storage-check");
    assert_eq!(old["databases"][0]["min_writer"], 1);
    let upgraded = f.report("storage-migrate");
    assert_eq!(upgraded["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(upgraded["databases"][0]["min_reader"], 1);
    assert_eq!(upgraded, f.report("storage-migrate"));
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE git_operations", [])
        .unwrap();
    let before = f.snapshot();
    let out = f.run("storage-migrate");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported_storage_format"));
    assert!(before == f.snapshot());
}

#[test]
fn resumable_imports_raise_the_mailbox_writer_and_preserve_outstanding_git_receipts() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 2);
    db.execute_batch(
        "INSERT INTO git_operations(id,uid,actor,request_id,request_hash,repository,target_ref,
             binding,digest,state,created_ms,issued_ms,candidate)
         VALUES('example','app-instance','0','prior','hash','repo','refs/heads/delivery',
             '{}','digest','issued',1,2,'tip');",
    )
    .unwrap();
    drop(db);
    let before = f.report("storage-check");
    assert_eq!(before["counts"]["git_in_flight"], 1);
    let after = f.report("storage-migrate");
    assert_eq!(after["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(after["counts"], before["counts"]);
    assert_eq!(after, f.report("storage-migrate"));
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE project_imports", [])
        .unwrap();
    let broken = f.snapshot();
    let err = f.run("storage-migrate");
    assert!(!err.status.success());
    assert!(String::from_utf8_lossy(&err.stderr).contains("unsupported_storage_format"));
    assert!(f.snapshot() == broken);
}

#[test]
fn separate_state_and_memory_roots_cannot_take_over_the_same_workspaces() {
    use agent_channel::storage::StorageGuard;
    let first = Fixture::new();
    let mut second = Fixture::new();
    second.data = first.data.clone();
    Connection::open(&second.mailbox)
        .unwrap()
        .execute(
            "UPDATE projects SET hub_git_path=?1",
            [first.data.join("workspaces/app/hub.git").to_str().unwrap()],
        )
        .unwrap();
    let owner =
        StorageGuard::start(&first.state, Some(&first.data), Some(&first.memory), true).unwrap();
    fs::write(second.state.join("channel.lock"), []).unwrap();
    let before = second.snapshot();
    for mode in ["storage-check", "storage-migrate", "serve"] {
        let err = second.run(mode);
        assert!(
            !err.status.success() && String::from_utf8_lossy(&err.stderr).contains("storage_busy"),
            "{mode} unexpectedly obtained shared workspaces: {}",
            String::from_utf8_lossy(&err.stderr)
        );
        assert!(
            before == second.snapshot(),
            "{mode} changed a database before obtaining the lease"
        );
    }
    drop(owner);
    assert_released(&first.data.join("workspaces"));
    assert_eq!(second.report("storage-check")["writable"], true);
    assert!(before == second.snapshot());
}

#[test]
fn service_migration_is_atomic_and_never_replaces_a_lost_receipt_store() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 3);
    db.execute_batch(
        "CREATE TRIGGER stop_service BEFORE UPDATE OF min_writer ON mpa_format
        WHEN new.min_writer=4 BEGIN SELECT RAISE(ABORT,'fixture interrupted'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name GLOB 'secretary_*'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_service", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE secretary_requests", []).unwrap();
    drop(db);
    let before = f.snapshot();
    let out = f.run("storage-migrate");
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("unsupported_storage_format")
    );
    assert!(before == f.snapshot());
}

#[test]
fn prior_delegations_migrate_once_and_missing_cursor_is_not_rebuilt() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 4);
    db.execute_batch(r#"INSERT INTO secretary_requests VALUES('op','saved',
        '{"action":"send","request_id":"saved","text":"原话"}',
        '{"status":"waiting","project":"app","operation_id":"op","pending":[{"action":"team"}],"steps":[]}',42);
        CREATE TRIGGER stop_continuity BEFORE UPDATE OF min_writer ON mpa_format
        WHEN new.min_writer=5 BEGIN SELECT RAISE(ABORT,'fixture interrupted'); END;"#).unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='secretary_messages'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_continuity", []).unwrap();
    drop(db);
    let upgraded = f.report("storage-migrate");
    assert_eq!(upgraded["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(f.report("storage-migrate"), upgraded);
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM secretary_messages WHERE op='op'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    assert_eq!(
        db.query_row(
            "SELECT goal FROM secretary_matters WHERE op='op' AND revision=1",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "原话"
    );
    db.execute("DELETE FROM secretary_cursor", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn conversation_migration_keeps_legacy_tokens_separate_after_interruption() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 5);
    db.execute_batch("INSERT INTO director_devices VALUES('digest','app','legacy');
        CREATE TRIGGER stop_conversation BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=6
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name GLOB 'conversation_*'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_conversation", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM conversation_devices", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT label FROM director_devices WHERE digest='digest'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "legacy"
    );
    db.execute("DROP VIEW conversation_private", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn snapshot_migration_is_atomic_and_refuses_partial_state() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 6);
    db.execute_batch("CREATE TRIGGER stop_snapshots BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=7
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name GLOB 'snapshot*'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_snapshots", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE snapshot_pins", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn snapshot_import_upgrade_does_not_activate_incomplete_projects() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 7);
    db.execute_batch("CREATE TRIGGER stop_baseline BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=8
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM sqlite_schema WHERE name IN ('snapshot_imports','snapshot_import_requests','snapshot_projects')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    db.execute("DROP TRIGGER stop_baseline", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE snapshot_projects", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn migration_ledger_and_writer_upgrade_are_atomic() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 8);
    db.execute_batch("CREATE TRIGGER stop_migration BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=9
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='snapshot_migrations'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_migration", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE snapshot_migrations", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn snapshot_run_ledger_and_writer_upgrade_are_atomic() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 9);
    db.execute_batch("CREATE TRIGGER stop_migration BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=10
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='snapshot_runs'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_migration", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE snapshot_runs", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn snapshot_composition_ledger_and_writer_upgrade_are_atomic() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 10);
    db.execute_batch("CREATE TRIGGER stop_migration BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=11
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='snapshot_compositions'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_migration", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE snapshot_compositions", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn snapshot_conflict_ledger_and_writer_upgrade_are_atomic() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 11);
    db.execute_batch("CREATE TRIGGER stop_migration BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=12
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='snapshot_resolutions'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_migration", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE snapshot_resolutions", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn snapshot_version_ledger_and_writer_upgrade_are_atomic() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 12);
    db.execute_batch("CREATE TRIGGER stop_migration BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=13
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='snapshot_versions'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_migration", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE snapshot_versions", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn delivery_ledger_and_writer_upgrade_are_atomic() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 13);
    db.execute_batch("CREATE TRIGGER stop_migration BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=14
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='delivery_events'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER stop_migration", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE delivery_events", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn step_upgrade_preserves_the_original_operation_without_issuing_it() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 14);
    db.execute_batch(r#"INSERT INTO delivery_orders VALUES('u','d','UNCERTAIN','archive',
        '{"uid":"u","id":"d","state":"UNCERTAIN","method":"archive","actions":["archive"],"operation_id":"op","attempt":3,"updated_ms":42}',41);
        CREATE TRIGGER interrupt_steps BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=15
        BEGIN SELECT RAISE(ABORT,'test interrupted'); END;"#).unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "select count(*) from sqlite_schema where name='delivery_steps'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER interrupt_steps", []).unwrap();
    drop(db);
    assert_eq!(f.report("storage-check")["counts"]["delivery_steps"], 1);
    assert_eq!(f.report("storage-migrate")["counts"]["delivery_steps"], 1);
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM delivery_steps WHERE uid='u' AND id='d' AND action='archive' AND operation_id='op' AND attempt=3 AND state='UNCERTAIN'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    db.execute("DROP TABLE delivery_steps", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn drift_upgrade_leaves_paused_deliveries_paused_without_synthesizing_inputs() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 15);
    db.execute_batch(
        r#"INSERT INTO delivery_orders VALUES('u','d','DRIFTED','git',
        '{"uid":"u","id":"d","state":"DRIFTED","method":"git","observed_commit":"tip"}',41);
        INSERT INTO delivery_steps VALUES('u','d','create_branch','op',1,'DRIFTED',NULL,41);
        CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=16
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;"#,
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='delivery_integrations'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report["counts"]["delivery_drift"], 1);
    assert_eq!(report["counts"]["delivery_integrations"], 0);
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT state FROM delivery_orders WHERE json_extract(body,'$.observed_commit')='tip'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "DRIFTED"
    );
    db.execute("DROP TABLE delivery_integrations", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn hosted_delivery_upgrade_never_treats_an_old_issue_as_a_remote_receipt() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 16);
    db.execute_batch(
        r#"INSERT INTO delivery_orders VALUES('u','d','ISSUED','git',
       '{"uid":"u","id":"d","state":"ISSUED","method":"git"}',41);
       INSERT INTO delivery_steps VALUES('u','d','create_branch','op',1,'ISSUED',NULL,41);
       CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=17
       BEGIN SELECT RAISE(ABORT,'interrupted'); END;"#,
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='delivery_publications'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["counts"]["delivery_publications"],
        0
    );
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT state FROM delivery_steps WHERE operation_id='op'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "ISSUED"
    );
    db.execute("DROP TABLE delivery_publications", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn receipt_upgrade_preserves_old_issues_without_inventing_a_delivery() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 17);
    db.execute_batch(
        r#"INSERT INTO project_issues VALUES('i','a','b',
         '{"state":"AWAITING_VERSION","round":1,"release":{"version":"v2","digest":"old"}}');
       CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=18
       BEGIN SELECT RAISE(ABORT,'interrupted'); END;"#,
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='issue_deliveries'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    assert_eq!(f.report("storage-migrate")["counts"]["issue_deliveries"], 0);
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT json_extract(body,'$.release.digest') FROM project_issues WHERE id='i'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "old"
    );
    db.execute("DROP TABLE issue_deliveries", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn delivery_cards_backfill_one_per_order_and_never_grant_a_device_access() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 18);
    db.execute_batch(r#"
        INSERT INTO delivery_orders
          SELECT uid,'d','WAITING_APPROVAL','directory',json_object(
            'uid',uid,'project',project,'id','d','serial',1,'state','WAITING_APPROVAL','method','directory',
            'operation_id','op','destination','/fixture','source',json_object('revision',3),
            'updated_ms',49,'authorization',json_object('id','private')),49
            FROM project_instances WHERE project='app';
        INSERT INTO delivery_steps SELECT uid,id,'restore','op',0,state,NULL,49 FROM delivery_orders;
        INSERT INTO conversation_devices SELECT 'x','d',uid,'old','["read","confirm"]',4102444800000
            FROM project_instances WHERE project='app';
        CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=19
          BEGIN SELECT RAISE(ABORT,'interrupted'); END;"#).unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='delivery_reviews'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM secretary_messages WHERE kind='delivery'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    for _ in 0..2 {
        assert_eq!(f.report("storage-migrate")["counts"]["delivery_reviews"], 0);
    }
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM secretary_messages WHERE kind='delivery' AND op='op'
        AND body NOT LIKE '%private%' AND json_extract(body,'$.state')='WAITING_APPROVAL'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT permissions FROM conversation_devices WHERE id='x'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        r#"["read","confirm"]"#
    );
    db.execute("DROP TABLE delivery_reviews", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn maintenance_fence_is_atomic_and_cannot_be_silently_recreated() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 19);
    db.execute_batch(
        "CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=20
          BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='maintenance'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute("DROP TABLE maintenance", []).unwrap();
    drop(db);
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[path = "storage/backup.rs"]
mod backup;

#[test]
fn handover_receipts_upgrade_atomically_and_cannot_disappear() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 20);
    db.execute_batch(
        "CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=21
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='handover_receipts'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE handover_receipts", [])
        .unwrap();
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn run_environments_upgrade_atomically_and_cannot_disappear() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 21);
    db.execute_batch(
        "CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=22
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='run_environments'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        CURRENT_WRITER
    );
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE run_environments", [])
        .unwrap();
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn private_batch_journal_is_atomic_and_never_recreated_when_missing() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let path = f.memory.join("agents/801/memory.sqlite3");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "DROP TABLE llm_batches; DROP TABLE llm_batch_retries; UPDATE mpa_format SET min_writer=2;
            CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=3
            BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    }
    assert!(!f.run("storage-migrate").status.success());
    {
        let db = Connection::open(&path).unwrap();
        assert!(db.prepare("SELECT * FROM llm_batches").is_err());
        assert_eq!(
            db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        db.execute_batch("DROP TRIGGER crash").unwrap();
    }
    f.report("storage-migrate");
    f.report("storage-migrate");
    Connection::open(&path)
        .unwrap()
        .execute("DROP TABLE llm_batches", [])
        .unwrap();
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn embedding_space_migration_is_atomic_and_never_labels_legacy_vectors() {
    let f = Fixture::new();
    let migrated = f.report("storage-migrate");
    assert!(migrated["databases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["kind"] != "mailbox")
        .all(|d| d["min_writer"] == if d["kind"] == "memory" { 3 } else { 2 }));
    let path = f.memory.join("agents/801/memory.sqlite3");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch("DROP TABLE llm_batches; DROP TABLE llm_batch_retries; ALTER TABLE memories DROP COLUMN embedding_space;
            ALTER TABLE skills DROP COLUMN embedding_space;
            UPDATE mpa_format SET min_writer=1;
            INSERT INTO memories(agent_id,tier,content,content_hash,embedding_model,embedding,embedding_dim,created_ms,updated_ms,last_accessed_ms)
            VALUES('801','l1','kept','legacy','old',x'0000803f',1,1,1,1);
            CREATE TRIGGER interruption BEFORE UPDATE ON mpa_format BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    }
    assert!(!f.run("storage-migrate").status.success());
    {
        let db = Connection::open(&path).unwrap();
        assert!(db.prepare("SELECT embedding_space FROM memories").is_err());
        assert!(db.prepare("SELECT embedding_space FROM skills").is_err());
        assert_eq!(
            db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        db.execute_batch("DROP TRIGGER interruption").unwrap();
    }
    for _ in 0..2 {
        assert!(f.run("storage-migrate").status.success());
    }
    {
        let db = Connection::open(&path).unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM memories WHERE content='kept' AND embedding=x'0000803f' AND embedding_model='old' AND embedding_space IS NULL",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        db.execute_batch("ALTER TABLE skills DROP COLUMN embedding_space")
            .unwrap();
    }
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn secretary_snapshot_goal_upgrade_is_atomic_and_never_invents_an_authorization() {
    let f = Fixture::new();
    let first = f.report("storage-migrate");
    assert_eq!(first["counts"]["secretary_snapshot_goals"], 0);
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 22);
    db.execute_batch(
        "CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=23
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        22
    );
    assert!(db
        .prepare("SELECT * FROM secretary_snapshot_goals")
        .is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(report["counts"]["secretary_snapshot_goals"], 0);
    assert_eq!(f.report("storage-migrate"), report);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE secretary_snapshot_goals", [])
        .unwrap();
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn secretary_followup_upgrade_is_atomic_and_never_schedules_old_messages() {
    let f = Fixture::new();
    let first = f.report("storage-migrate");
    assert_eq!(first["counts"]["secretary_followups"], 0);
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 23);
    db.execute_batch(
        "CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=24
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        23
    );
    assert!(db.prepare("SELECT * FROM secretary_followups").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(report["counts"]["secretary_followups"], 0);
    assert_eq!(f.report("storage-migrate"), report);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE secretary_followups", [])
        .unwrap();
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn delivery_plan_upgrade_is_atomic_and_preserves_existing_requests() {
    let f = Fixture::new();
    let first = f.report("storage-migrate");
    assert_eq!(first["counts"]["delivery_plans"], 0);
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 24);
    db.execute_batch(
        "CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=25
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        24
    );
    assert!(db.prepare("SELECT * FROM delivery_plans").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(report["counts"]["delivery_plans"], 0);
    assert_eq!(f.report("storage-migrate"), report);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE delivery_plans", [])
        .unwrap();
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn model_catalog_upgrade_is_atomic_and_rejects_missing_history() {
    let f = Fixture::new();
    let first = f.report("storage-migrate");
    assert_eq!(first["counts"]["model_profiles"], 0);
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 25);
    db.execute_batch(
        "CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=26
    BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM model_profiles").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let now = f.report("storage-migrate");
    assert_eq!(now["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(f.report("storage-migrate"), now);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE model_receipts", [])
        .unwrap();
    let before = f.snapshot();
    assert!(!f.run("storage-migrate").status.success());
    assert!(before == f.snapshot());
}

#[test]
fn source_aware_writer_is_required_even_if_no_sources_are_on_this_machine() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 26);
    db.execute_batch("CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=27 BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM model_profiles INDEXED BY model_profile_sources WHERE json_type(body,'$.source_ref')='object'").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(f.report("storage-migrate"), report);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX model_profile_sources", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn role_preferences_and_restart_receipts_migrate_as_one_unit() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 27);
    db.execute_batch("CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=28 BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM role_preferences").is_err());
    assert!(db.prepare("SELECT * FROM role_receipts").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(report, f.report("storage-migrate"));
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TRIGGER resident_preference_cleanup", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn meeting_ledger_upgrade_is_atomic_and_requires_exclusive_attempts() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 28);
    db.execute_batch("CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=29 BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM requirement_meetings").is_err());
    assert!(db.prepare("SELECT * FROM meeting_minutes").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(report, f.report("storage-migrate"));
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX meeting_live", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn display_names_migrate_atomically_with_a_distinct_secretary_identity() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 29);
    let label = "app-lead-app-instance";
    let lead = (u64::from_str_radix(&agent_channel::store::sha256_hex(label)[..12], 16).unwrap()
        + 1)
    .to_string();
    for (id, name) in [("41", "Custom User"), (&lead[..], label)] {
        db.execute("INSERT INTO agents(id,name,token_hash,credentials_path,lifecycle_status,created_ms,updated_ms) VALUES(?1,?2,?3,'/unused','idle',1,1)",rusqlite::params![id,name,agent_channel::store::sha256_hex(id)]).unwrap();
    }
    db.execute_batch("CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=30 BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM person_profiles").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    f.report("storage-migrate");
    let names = || {
        let db = Connection::open(&f.mailbox).unwrap();
        let mut stmt = db
            .prepare(
                "SELECT agent,display_name,origin,identity FROM person_profiles ORDER BY agent",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    let people = names();
    assert_eq!(people.len(), 3);
    assert!(people
        .iter()
        .any(|(id, n, src, _)| id == "41" && n == "Custom User" && src == "custom"));
    assert!(people
        .iter()
        .any(|(id, n, src, _)| id == &lead && n != label && src == "generated"));
    f.report("storage-migrate");
    assert_eq!(people, names());
}

#[test]
fn intake_receipts_upgrade_atomically_and_missing_ledgers_stop_open() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 30);
    db.execute_batch("CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=31 BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM intake_drafts").is_err());
    assert!(db.prepare("SELECT * FROM intake_receipts").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(report, f.report("storage-migrate"));
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE intake_receipts", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn staffing_ledger_migration_resumes_at_the_previous_writer_without_partial_receipts() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 31);
    db.execute_batch("CREATE TRIGGER crash BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=32 BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM staffing_steps").is_err());
    db.execute("DROP TRIGGER crash", []).unwrap();
    drop(db);
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM staffing_steps", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn unmet_staffing_needs_and_writer_upgrade_cannot_be_split() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 32);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=33 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM staffing_needs").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE staffing_needs", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn goal_grants_and_writer_upgrade_cannot_be_split() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 33);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=34 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM goal_grants").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE goal_grants", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn staffing_authority_and_its_audit_are_one_writer_upgrade() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 34);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=35 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    for table in ["staffing_delegations", "staffing_decisions"] {
        assert!(db.prepare(&format!("SELECT * FROM {table}")).is_err());
    }
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE staffing_decisions", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn direct_mail_upgrade_rolls_back_all_indexes_and_refuses_a_damaged_inbox() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 40);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=41 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    for table in ["direct_envelopes", "direct_parties", "direct_receipts"] {
        assert!(db.prepare(&format!("SELECT * FROM {table}")).is_err());
    }
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["direct_envelopes"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX direct_unread", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn plan_delivery_upgrade_is_atomic_and_does_not_recreate_lost_appointment_guards() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 39);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=40 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM plan_deliveries").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    assert_eq!(f.report("storage-migrate"), f.report("storage-migrate"));
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TRIGGER plan_member_left", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn local_proposals_and_replay_ledger_upgrade_together() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 35);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=36 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    for table in ["secretary_drafts", "secretary_draft_receipts"] {
        assert!(db.prepare(&format!("SELECT * FROM {table}")).is_err());
    }
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE secretary_draft_receipts", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}
#[test]
fn resident_effort_and_writer_upgrade_together() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 36);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=37 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db
        .prepare("SELECT * FROM resident_sub_preferences")
        .is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TABLE resident_sub_preferences", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn named_groups_and_assignment_history_require_one_atomic_upgrade() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 37);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=38 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    for table in [
        "work_groups",
        "work_group_members",
        "work_group_orders",
        "work_group_receipts",
    ] {
        assert!(db.prepare(&format!("SELECT * FROM {table}")).is_err());
    }
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    assert_eq!(report["counts"]["work_group_orders"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX work_group_primary", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn interactive_upgrade_rolls_back_and_requires_single_confirmation_per_run() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 42);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=43 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM work_interactions").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["work_interactions"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX one_work_confirmation", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn work_capture_upgrade_rolls_back_and_refuses_missing_retry_index() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 43);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=44 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM work_captures").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["work_captures"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX work_capture_due", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn briefing_source_upgrade_is_atomic_and_checks_the_report_trigger() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 44);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=45 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM briefing_sources").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["briefing_sources"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP TRIGGER briefing_report", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn presence_upgrade_is_atomic_and_checks_session_index() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 45);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=46 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM presence_sessions").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["presence_sessions"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX session_expiry", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn manager_review_migration_and_epoch_index_are_checked() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 46);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=47 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM manager_reviews").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["manager_reviews"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX manager_review_epoch", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn personal_chat_writer_upgrade_is_atomic_and_checks_active_index() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 47);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=48 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM personal_turns").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["personal_turns"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX personal_active", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn chat_profile_migration_is_atomic_and_checks_the_scope_index() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 48);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=49 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM chat_profiles").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["chat_profiles"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX chat_profile_scope", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn chat_request_upgrade_keeps_sessions_and_receipts_together() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 49);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=50 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM chat_requests").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["chat_requests"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX chat_one_request", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn chat_plan_upgrade_is_atomic_and_rejects_step_triggers() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 50);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=51 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM chat_plan_steps").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["chat_plan_steps"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute_batch("CREATE TRIGGER extra AFTER INSERT ON chat_plan_steps BEGIN SELECT 1; END;")
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn chat_inquiry_upgrade_is_atomic_and_requires_its_due_index() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 51);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=52 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM chat_inquiries").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["chat_inquiries"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX chat_inquiry_due", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn chat_budget_upgrade_is_atomic_and_prevents_a_partial_limit_ledger() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 52);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=53 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM chat_budgets").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["chat_budgets"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX chat_budget_owner", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn chat_open_matters_upgrade_is_atomic_and_prevents_a_partial_matter_ledger() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 53);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=54 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM chat_open_matters").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["chat_open_matters"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("DROP INDEX chat_open_matter_owner", [])
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn chat_progress_upgrade_is_atomic_and_prevents_a_partial_progress_ledger() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 54);
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=55 BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM chat_progress_facts").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["chat_progress_facts"], 0);
    Connection::open(&f.mailbox)
        .unwrap()
        .execute(
            "CREATE TRIGGER extra AFTER INSERT ON chat_progress_facts BEGIN SELECT 1; END;",
            [],
        )
        .unwrap();
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn dispatch_upgrade_is_atomic_and_a_lost_fence_is_not_recreated() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 55);
    db.execute_batch(
        "CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format
       WHEN new.min_writer=56 BEGIN SELECT RAISE(ABORT,'stop'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM dispatch_sources").is_err());
    assert!(db.prepare("SELECT * FROM order_events").is_err());
    assert_eq!(
        db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        55
    );
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["dispatch_actions"], 0);
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch("DROP INDEX order_attempt_live;
        CREATE INDEX order_attempt_live ON order_attempts(uid,order_id,round) WHERE ended_ms IS NULL;").unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
}

#[test]
fn reply_scope_upgrade_does_not_activate_old_permissions_or_lose_history() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 56);
    db.execute_batch(
        "INSERT INTO direct_permissions VALUES
           ('held','7411',8,'null',0,0,1),('old','7412',4,'{}',3,4102444800000,4);
         INSERT INTO chat_budgets(identity,request_id,digest,turns,started,created_ms)
           VALUES ('held','old-request','digest',1,1,15);
         CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format
           WHEN new.min_writer=57 BEGIN SELECT RAISE(ABORT,'stop'); END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert!(db.prepare("SELECT * FROM direct_reply_scopes").is_err());
    assert_eq!(
        db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        56
    );
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    let report = f.report("storage-migrate");
    assert_eq!(report, f.report("storage-migrate"));
    assert_eq!(report["counts"]["direct_reply_scopes"], 0);
    assert_eq!(report["counts"]["direct_permissions"], 2);
    assert_eq!(report["counts"]["chat_budgets"], 1);
    assert_eq!(report["databases"][0]["min_writer"], CURRENT_WRITER);
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch(
        "CREATE TRIGGER extra AFTER INSERT ON direct_reply_scopes BEGIN SELECT 1; END;",
    )
    .unwrap();
    drop(db);
    assert!(!f.run("storage-migrate").status.success());
}

fn v25_executable_orders() -> Fixture {
    let f = Fixture::new();
    Connection::open(&f.mailbox)
        .unwrap()
        .execute_batch(
            "INSERT INTO agents(id,name,token_hash,credentials_path,created_ms,updated_ms)
             VALUES('801','Lead','test','/unused',1,1);",
        )
        .unwrap();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 55);
    db.execute_batch(
        r#"UPDATE projects SET status='active',leader_id='801';
           UPDATE work_boards SET body=json_set(body,'$.automatic',json('true'),
              '$.leader','801','$.seats.801',json('{"harness":"codex"}'));
           UPDATE secretary_service SET policy='{"snapshots":{"app":{"write_paths":["tests"]}}}';"#,
    )
    .unwrap();
    // WO-2 predates policy bindings. WO-4 is still planning in read-only mode.
    for (id, path) in [("WO-2", "src/lib.rs"), ("WO-3", "tests/a"), ("WO-4", "src")] {
        let mut order = serde_json::json!({"id":id,"issuer":"0","owner":"801","state":"READY",
            "outcome":id,"scope":path,"write_paths":[path],"acceptance":"ok","note":"",
            "depends_on":[],"hold":false,"approval":false,"version":1});
        if id != "WO-2" {
            order["bound_to_policy"] = true.into();
        }
        if id == "WO-4" {
            order["planning"] = true.into();
        }
        db.execute(
            "UPDATE work_boards SET body=json_insert(body,'$.orders[#]',json(?))",
            [order.to_string()],
        )
        .unwrap();
        db.execute(
            r#"INSERT INTO work_log(project,actor,request_id,request,response,created_ms)
               VALUES('app','0',?1,'{"action":"create"}',json_object('id',?1),8)"#,
            [id],
        )
        .unwrap();
    }
    drop(db);
    f
}

#[test]
fn v25_dispatch_inventory_rechecks_current_project_write_permissions() {
    let f = v25_executable_orders();
    let check = |report: &Value, blocked: &str, allowed: &str| {
        let project = &report["dispatch_inventory"][0];
        assert_eq!(project["held"][0]["id"], blocked, "{project}");
        assert_eq!(project["held"].as_array().unwrap().len(), 1);
        assert_eq!(project["held"][0]["reason"], "write_permission_changed");
        assert_eq!(project["continue"].as_array().unwrap().len(), 2);
        assert_eq!(project["continue"][0]["id"], allowed);
        assert_eq!(project["continue"][1]["id"], "WO-4");
    };
    let preview = f.report("storage-check");
    check(&preview, "WO-2", "WO-3");
    let migrated = f.report("storage-migrate");
    assert_eq!(
        preview["dispatch_inventory"],
        migrated["dispatch_inventory"]
    );

    // Removing the project permission revokes only the bound write.
    Connection::open(&f.mailbox)
        .unwrap()
        .execute("UPDATE secretary_service SET policy='{}'", [])
        .unwrap();
    check(&f.report("storage-check"), "WO-3", "WO-2");
}

#[test]
fn v25_dispatch_inventory_holds_orders_with_a_missing_model_profile() {
    let f = v25_executable_orders();
    Connection::open(&f.mailbox)
        .unwrap()
        .execute(
            r#"UPDATE work_boards SET body=json_set(body,
               '$.seats.801.profile_id','retired','$.seats.801.revision',1)"#,
            [],
        )
        .unwrap();
    let before = f.snapshot();
    let preview = f.report("storage-check");
    assert!(before == f.snapshot(), "preflight changed stored files");
    let inventory = &preview["dispatch_inventory"][0];
    assert_eq!(inventory["continue"], serde_json::json!([]), "{inventory}");
    let held = inventory["held"].as_array().unwrap();
    assert_eq!(held.len(), 3);
    assert!(held.iter().all(|o| o["reason"] == "profile_not_found"));
    assert_eq!(
        preview["dispatch_inventory"],
        f.report("storage-migrate")["dispatch_inventory"]
    );
}

#[test]
fn v25_dispatch_inventory_uses_the_original_model_source_with_committed_wal() {
    use agent_channel::orchestrator::sources::{import_source, SourceKind};
    use std::os::unix::fs::PermissionsExt;

    let f = v25_executable_orders();
    let key = f.root.join("auth.json");
    fs::write(&key, r#"{"unused":"private-test-key"}"#).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let reference = import_source(&f.state, SourceKind::Pi, "fixture", &f.root, None)
        .unwrap()
        .source_ref;
    // A v55 seat pins the same immutable revision and source as its profile.
    let seat = serde_json::json!({"profile_id":"pi-test","revision":1,
        "harness":"pi","model":"fixture/model","source_ref":reference});
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute(
        r#"INSERT INTO model_profiles(id,revision,body) VALUES('pi-test',1,
           json_set(?,'$.name','Fixture','$.disabled',json('false'),'$.deleted',json('false')))"#,
        [seat.to_string()],
    )
    .unwrap();
    db.execute(
        "UPDATE work_boards SET body=json_set(body,'$.seats.801',json(?)) WHERE project='app'",
        [seat.to_string()],
    )
    .unwrap();
    drop(db);

    let check = || {
        let before = f.snapshot();
        let report = f.report("storage-check");
        assert!(before == f.snapshot(), "preflight changed stored files");
        let text = report.to_string();
        for hidden in ["private-test-key", &reference.source_id, "source_ref"] {
            assert!(!text.contains(hidden));
        }
        report["dispatch_inventory"][0].clone()
    };
    let wal = f.state.join("mailbox.sqlite3-wal");
    assert!(!wal.exists());
    let plain = check();
    assert_eq!(plain["held"][0]["version"], 1);
    assert_eq!(plain["continue"].as_array().unwrap().len(), 2, "{plain}");
    assert_eq!(plain["continue"][0]["id"], "WO-3");
    assert_eq!(plain["continue"][1]["id"], "WO-4");

    // Change only the version of an already held order. Seeing this revision
    // proves that the inspector read the WAL rather than just the main file.
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         UPDATE work_boards SET body=json_set(body,'$.orders[1].version',2) WHERE project='app';",
    )
    .unwrap();
    assert!(wal.metadata().unwrap().len() > 32);
    let pending = check();
    assert_eq!(pending["held"][0]["id"], "WO-2");
    assert_eq!(pending["held"][0]["version"], 2);

    fs::remove_dir_all(f.state.join("model-sources").join(&reference.source_id)).unwrap();
    let missing = check();
    drop(db);
    assert!(!wal.exists());
    assert_eq!(missing, check());
    assert_eq!(missing["continue"], serde_json::json!([]));
    let held = missing["held"].as_array().unwrap();
    assert_eq!(held.len(), 3);
    assert!(held
        .iter()
        .all(|o| o["reason"] == "model_source_unavailable"));
    assert_eq!(pending["continue"], plain["continue"], "{pending}");
}

#[test]
fn v25_dispatch_inventory_and_stop_are_read_only_atomic_and_replayable() {
    for version in [54, 55, 56, 57] {
        let f = Fixture::new();
        f.report("storage-migrate");
        let db = Connection::open(&f.mailbox).unwrap();
        db.execute_batch("DELETE FROM order_dispatch; DELETE FROM project_pauses;")
            .unwrap();
        previous_writer(&db, version);
        db.execute_batch(r#"UPDATE projects SET status='active' WHERE name='app';
            INSERT INTO work_log(project,actor,request_id,request,response,created_ms)
                VALUES('app','0','stop-uid','{"action":"automatic","on":false,"expected_instance":"app-instance"}','{"version":5}',9);
            INSERT INTO goal_grants VALUES('app-instance','finite','WO-2','exhausted',10,'{}',1);"#).unwrap();
        let original: String = db
            .query_row("SELECT body FROM work_boards", [], |r| r.get(0))
            .unwrap();
        let mut b: Value = serde_json::from_str(&original).unwrap();
        for i in 2..=6 {
            let id = format!("WO-{i}");
            let item = serde_json::json!({"id":id,"issuer":"0","owner":"801","state":"READY","note":"",
                "outcome":"private user instruction","scope":if i<5 {"tests"} else {"src"},"acceptance":"ok",
                "depends_on":[],"hold":i==5,"approval":i==6,"version":1});
            b["orders"].as_array_mut().unwrap().push(item);
            db.execute(
                "INSERT INTO work_log(project,actor,request_id,request,response,created_ms)
                VALUES('app','0',?,'{\"action\":\"create\"}',?,8)",
                [&id, &serde_json::json!({"id":id}).to_string()],
            )
            .unwrap();
        }
        db.execute("UPDATE work_boards SET body=?", [b.to_string()])
            .unwrap();
        db.execute_batch(
            "CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format
                WHEN new.min_writer=58 BEGIN SELECT RAISE(ABORT,'stop'); END;",
        )
        .unwrap();
        drop(db);
        let before = f.snapshot();
        let report = f.report("storage-check");
        assert_eq!(before, f.snapshot());
        let group = &report["dispatch_inventory"][0];
        assert_eq!(group["instance"], "app-instance");
        assert_eq!(group["project_stopped"], true);
        assert_eq!(group["reconcile"].as_array().unwrap().len(), 2);
        assert_eq!(group["held"].as_array().unwrap().len(), 4);
        assert_eq!(group["retired"]["finite_goal_permissions"][0], "WO-2");
        assert!(!group.to_string().contains("private user instruction"));
        assert!(!f.run("storage-migrate").status.success());
        let db = Connection::open(&f.mailbox).unwrap();
        assert_eq!(
            db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            57
        );
        for table in ["order_dispatch", "project_pauses"] {
            assert_eq!(
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
        db.execute("DROP TRIGGER stop", []).unwrap();
        drop(db);
        let after = f.report("storage-migrate");
        assert_eq!(after["dispatch_inventory"], report["dispatch_inventory"]);
        assert_eq!(after, f.report("storage-migrate"));
        assert_eq!(after["counts"], report["counts"]);
        let db = Connection::open(&f.mailbox).unwrap();
        assert_eq!(
            db.query_row("SELECT body FROM work_boards", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            b.to_string()
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM order_dispatch WHERE intent='reconcile'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM project_pauses WHERE uid='app-instance'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM order_attempts", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
