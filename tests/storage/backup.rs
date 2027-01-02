use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;

const CLI: &str = env!("CARGO_BIN_EXE_mpa");

fn cli(f: &Fixture) -> Command {
    let mut c = Command::new(CLI);
    c.current_dir(&f.root)
        .arg("doctor")
        .env("HOME", &f.root)
        .env("AGENT_CHANNEL_STATE_DIR", &f.state)
        .env("AGENT_MEMORY_DIR", &f.memory)
        .env("MPA_DATA_DIR", &f.data)
        .env_remove("MPA_ADMIN_HTTP")
        .env_remove("AGENT_MEMORY_ADMIN_ENDPOINT");
    c
}

fn ok(cmd: &mut Command) -> Value {
    let o = cmd.output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn refused(cmd: &mut Command, code: &str) {
    let o = cmd.output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains(code), "{err}");
}

fn save(f: &Fixture, dest: &Path) -> Value {
    ok(cli(f).arg("--backup").arg(dest))
}

fn verify(f: &Fixture, dest: &Path) -> Value {
    ok(cli(f).arg("--verify-backup").arg(dest))
}

fn manifest(dest: &Path) -> Value {
    serde_json::from_slice(&fs::read(dest.join("manifest.json")).unwrap()).unwrap()
}

#[test]
fn upgrade_backup_preserves_only_counts_known_to_the_source_mailbox() {
    // v0.2.2 through v0.4.0 verify every manifest count by name during
    // isolated restore. Even a zero for a future table breaks rollback.
    for writer in [
        38,
        35,
        29,
        36,
        37,
        39,
        40,
        41,
        42,
        43,
        44,
        45,
        46,
        47,
        48,
        49,
        50,
        51,
        52,
        53,
        54,
        55,
        56,
        57,
        59,
        60,
        63,
        64,
        65,
        66,
        67,
        CURRENT_WRITER,
    ] {
        let f = Fixture::new();
        f.report("storage-migrate");
        if writer < CURRENT_WRITER {
            previous_writer(&Connection::open(&f.mailbox).unwrap(), writer);
        }
        let before = f.report("storage-check");
        let dest = f.root.join("before-upgrade");
        let saved = save(&f, &dest);
        assert_eq!(saved, verify(&f, &dest));
        assert_eq!(before, f.report("storage-check"));
        let mut expected = before["counts"].as_object().unwrap().clone();
        // Even writer 54 releases predate deferred drafts. Expose the zero
        // in preflight but keep both manifest count sections absent.
        let key = "secretary_deferred_drafts";
        assert_eq!(expected.remove(key), Some(Value::from(0)));
        assert!(saved["source"]["counts"].get(key).is_none());
        assert!(saved["source"].get("optional_draft_counts").is_none());
        for (since, name) in [
            (30, "person_profiles"),
            (30, "person_signatures"),
            (30, "person_receipts"),
            (31, "intake_drafts"),
            (31, "intake_receipts"),
            (32, "staffing_steps"),
            (33, "staffing_needs"),
            (34, "goal_grants"),
            (35, "staffing_delegations"),
            (35, "staffing_decisions"),
            (36, "secretary_drafts"),
            (36, "secretary_draft_receipts"),
            (37, "resident_sub_preferences"),
            (38, "work_groups"),
            (38, "work_group_members"),
            (38, "work_group_orders"),
            (40, "plan_deliveries"),
            (41, "direct_envelopes"),
            (41, "direct_parties"),
            (41, "direct_receipts"),
            (42, "direct_permissions"),
            (42, "direct_turns"),
            (43, "work_interactions"),
            (44, "work_captures"),
            (45, "briefing_settings"),
            (45, "briefing_sources"),
            (46, "presence_sessions"),
            (46, "presence_state"),
            (46, "briefings"),
            (46, "briefing_entries"),
            (47, "manager_reviews"),
            (49, "chat_profiles"),
            (50, "chat_requests"),
            (50, "chat_calls"),
            (50, "chat_sessions"),
            (51, "chat_plan_steps"),
            (52, "chat_inquiries"),
            (53, "chat_budgets"),
            (54, "chat_open_matters"),
            (55, "chat_progress_facts"),
            (56, "dispatch_sources"),
            (56, "dispatch_items"),
            (56, "dispatch_actions"),
            (56, "dispatch_attempts"),
            (56, "order_dispatch"),
            (56, "project_pauses"),
            (56, "order_attempts"),
            (56, "order_checkpoints"),
            (56, "order_events"),
            (57, "direct_reply_scopes"),
            (59, "dispatch_call_items"),
            (60, "personal_queue_clock"),
            (60, "staffing_drafts"),
            (60, "personal_control_receipts"),
            (60, "personal_host_slots"),
            (61, "assignments"),
            (61, "assignment_revisions"),
            (61, "assignment_outbox"),
            (61, "assignment_plans"),
            (61, "assignment_attempts"),
            (61, "assignment_hosts"),
            (64, "work_retry_limits"),
            (64, "work_retry_attempts"),
            (65, "arrangement_revisions"),
            (65, "arrangement_members"),
            (66, "version_evidence"),
            (66, "publication_adoptions"),
            (66, "version_operations"),
            (68, "joint_member_grants"),
            (48, "personal_turns"),
            (38, "work_group_receipts"),
        ] {
            assert!(expected.contains_key(name));
            if writer < since {
                let projected = expected.remove(name).unwrap();
                // A 0.4.0 restore also reads migration_counts, but knows
                // none of the tables introduced after writer 38.
                let section = if since > 66 {
                    assert!(saved["source"]["migration_counts_v66"].get(name).is_none());
                    "migration_counts_v68"
                } else if since > 65 {
                    assert!(saved["source"]["migration_counts_v65"].get(name).is_none());
                    "migration_counts_v66"
                } else if since > 64 {
                    assert!(saved["source"]["migration_counts_v64"].get(name).is_none());
                    "migration_counts_v65"
                } else if since > 63 {
                    assert!(saved["source"]["migration_counts_v61"].get(name).is_none());
                    "migration_counts_v64"
                } else if since > 60 {
                    "migration_counts_v61"
                } else if since > 59 {
                    "migration_counts_v60"
                } else if since > 57 {
                    assert!(saved["source"]["migration_counts_v57"].get(name).is_none());
                    "migration_counts_v59"
                } else if since > 56 {
                    assert!(saved["source"]["migration_counts_v56"].get(name).is_none());
                    "migration_counts_v57"
                } else if since > 55 {
                    assert!(saved["source"]["migration_counts_v55"].get(name).is_none());
                    "migration_counts_v56"
                } else if since > 54 {
                    assert!(saved["source"]["migration_counts_v54"].get(name).is_none());
                    "migration_counts_v55"
                } else if since > 53 {
                    assert!(saved["source"]["migration_counts_v53"].get(name).is_none());
                    "migration_counts_v54"
                } else if since > 52 {
                    assert!(saved["source"]["migration_counts_v52"].get(name).is_none());
                    "migration_counts_v53"
                } else if since > 51 {
                    assert!(saved["source"]["migration_counts_v51"].get(name).is_none());
                    "migration_counts_v52"
                } else if since > 50 {
                    assert!(saved["source"]["migration_counts_v50"].get(name).is_none());
                    "migration_counts_v51"
                } else if since > 49 {
                    assert!(saved["source"]["migration_counts_v49"].get(name).is_none());
                    "migration_counts_v50"
                } else if since > 48 {
                    assert!(saved["source"]["migration_counts_v48"].get(name).is_none());
                    "migration_counts_v49"
                } else if since > 47 {
                    assert!(saved["source"]["migration_counts_v47"].get(name).is_none());
                    "migration_counts_v48"
                } else if since > 38 {
                    assert!(
                        saved["source"]["migration_counts"].get(name).is_none(),
                        "{name}"
                    );
                    "migration_counts_v47"
                } else {
                    "migration_counts"
                };
                assert_eq!(saved["source"][section][name], projected);
                assert!(
                    saved["source"]["counts"].get(name).is_none(),
                    "writer {writer} cannot restore {name}"
                );
            }
        }
        assert_eq!(saved["source"]["counts"], Value::Object(expected));
        if writer >= 38 {
            assert!(saved["source"].get("migration_counts").is_none());
        }
        if writer == CURRENT_WRITER {
            assert!(saved["source"].get("migration_counts_v47").is_none());
        }
    }
}

#[test]
fn backup_includes_live_wal_dirty_files_and_private_configuration_without_keys() {
    let f = Fixture::new();
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;PRAGMA wal_autocheckpoint=0;
        INSERT INTO project_issues VALUES('test','app','app','{\"state\":\"OPEN\"}');",
    )
    .unwrap();
    let private = "disposable-secret-canary";
    let config = f.state.join("memory-config.json");
    fs::write(
        &config,
        serde_json::json!({
            "llm":{"api_key":private,"model":"visible-model","extra_body":{"variant":"private-params"}},
            "embedding":{"api_key":private,"base_url":format!("https://{private}@localhost/v1")},
            "rerank":{"api_key":private}
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    fs::create_dir(f.state.join("credentials")).unwrap();
    for name in [
        "credentials/801.json",
        "admin.token",
        "daemon.log",
        "credentials.github.json",
    ] {
        fs::write(f.state.join(name), private).unwrap();
    }
    let ws = f.data.join("workspaces/app/agents/801");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("dirty"), "not committed").unwrap();
    symlink("dirty", ws.join("relative")).unwrap();
    let artifact = f.data.join("artifacts");
    fs::create_dir(&artifact).unwrap();
    fs::write(artifact.join("sample"), [0, 1, 0xff]).unwrap();
    let dest = f.root.join("backup");
    let saved = save(&f, &dest);
    let digest = saved["sha256"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    assert_eq!(saved["source"]["counts"]["open_issues"], 2);
    assert_eq!(saved["source"]["databases"][0]["format"], 0);
    assert_eq!(saved["source"]["counts"]["unfinished_runs"], 1);
    assert_eq!(saved["projects"]["app"]["uid"], "app-instance");
    assert!(!saved["external"].as_array().unwrap().is_empty());
    assert!(saved["rebind"].to_string().contains("github"));
    assert_eq!(saved, verify(&f, &dest));
    assert_eq!(
        saved,
        ok(cli(&f)
            .arg("--verify-backup")
            .arg(&dest)
            .args(["--digest", digest]))
    );
    refused(
        cli(&f)
            .arg("--verify-backup")
            .arg(&dest)
            .args(["--digest", &"f".repeat(64)]),
        "backup_digest",
    );
    assert_eq!(dest.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let m = manifest(&dest);
    let entries = m["entries"].as_array().unwrap();
    for name in [
        "mailbox.sqlite3",
        "mailbox.sqlite3-wal",
        "shared/kb.sqlite3",
        "agents/801/memory.sqlite3",
        "work/app/app-memory/801/memory.sqlite3",
        "workspaces/app/hub.git/HEAD",
        "workspaces/app/agents/801/dirty",
        "workspaces/app/agents/801/relative",
        "artifacts/sample",
        "memory-config.json",
    ] {
        assert!(entries.iter().any(|e| e["path"] == name), "{name}");
    }
    assert!(!entries.iter().any(|e| e["path"] == "mailbox.sqlite3-shm"));
    for file in fs::read_dir(&dest).unwrap() {
        let path = file.unwrap().path();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!fs::read(&path)
            .unwrap()
            .windows(private.len())
            .any(|c| c == private.as_bytes()));
    }
    assert!(!fs::read(dest.join("payload"))
        .unwrap()
        .windows(b"private-params".len())
        .any(|w| w == b"private-params"));
    assert!(fs::read(dest.join("payload"))
        .unwrap()
        .windows(13)
        .any(|c| c == b"visible-model"));
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(db);
    assert_eq!(saved, verify(&f, &dest));
}

#[test]
fn backup_is_offline_private_atomic_and_rejects_aliases_and_unsafe_sources() {
    let f = Fixture::new();
    let dest = f.root.join("bundle");
    let original = f.snapshot();
    let lease = fs::File::open(&f.memory).unwrap();
    lease.try_lock().unwrap();
    refused(cli(&f).arg("--backup").arg(&dest), "storage_busy");
    // Concurrent test subprocesses can briefly inherit this open file
    // description before exec. Release our deliberate lock explicitly.
    lease.unlock().unwrap();
    drop(lease);
    assert!(!dest.exists());
    let alias = f.root.join("alias");
    symlink(&f.data, &alias).unwrap();
    for root in [&f.data, &f.state, &f.memory, &alias] {
        refused(
            cli(&f).arg("--backup").arg(root.join("copy")),
            "backup_overlap",
        );
        assert!(!root.join("copy").exists());
    }
    fs::remove_file(alias).unwrap();
    assert!(original == f.snapshot());
    let link = f.data.join("workspaces/app/exit");
    symlink("../../../state", &link).unwrap();
    refused(cli(&f).arg("--backup").arg(&dest), "unsafe_backup_link");
    assert!(!dest.exists());
    fs::remove_file(link).unwrap();
    let path = f
        .data
        .join("workspaces/app/hub.git/objects/info/alternates");
    fs::write(&path, "/elsewhere/objects").unwrap();
    refused(cli(&f).arg("--backup").arg(&dest), "external_git_storage");
    fs::remove_file(path).unwrap();
    let report = save(&f, &dest);
    refused(cli(&f).arg("--backup").arg(&dest), "backup_exists");
    assert_eq!(verify(&f, &dest), report);
    let payload = dest.join("payload");
    fs::set_permissions(&payload, fs::Permissions::from_mode(0o644)).unwrap();
    refused(cli(&f).arg("--verify-backup").arg(&dest), "unsafe_backup");
    fs::set_permissions(&payload, fs::Permissions::from_mode(0o600)).unwrap();
    let mut bytes = fs::read(&payload).unwrap();
    bytes[0] ^= 1;
    fs::write(&payload, &bytes).unwrap();
    refused(
        cli(&f).arg("--verify-backup").arg(&dest),
        "backup_file_digest",
    );
    bytes[0] ^= 1;
    fs::write(&payload, &bytes[..bytes.len() - 1]).unwrap();
    refused(
        cli(&f).arg("--verify-backup").arg(&dest),
        "backup_truncated",
    );
    fs::write(&payload, bytes).unwrap();
    fs::write(dest.join("manifest.json"), "{}").unwrap();
    refused(cli(&f).arg("--verify-backup").arg(&dest), "backup_digest");
}

#[test]
fn backup_supports_nested_memory_once_and_refuses_missing_active_hub() {
    let mut f = Fixture::new();
    f.report("storage-migrate");
    let nested = f.data.join("memory");
    fs::rename(&f.memory, &nested).unwrap();
    f.memory = nested;
    let dest = f.root.join("first");
    let saved = save(&f, &dest);
    assert!(!saved["overlaps"].as_array().unwrap().is_empty());
    assert_eq!(
        manifest(&dest)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["path"].as_str().unwrap().ends_with("shared/kb.sqlite3"))
            .count(),
        1
    );
    let hub = f.data.join("workspaces/app/hub.git");
    fs::rename(hub, f.root.join("moved")).unwrap();
    refused(
        cli(&f).arg("--backup").arg(f.root.join("second")),
        "workspace_mismatch",
    );
    assert_eq!(verify(&f, &dest), saved);
}

#[test]
fn backup_refuses_an_available_snapshot_whose_ref_went_missing() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch("INSERT INTO snapshot_operations VALUES('11111111111111111111111111111111','22222222222222222222222222222222','r','{}','{}','available',1);
    INSERT INTO snapshots SELECT id,uid,'1','r','[]','input','{}',1 FROM snapshot_operations;").unwrap();
    drop(db);
    let dest = f.root.join("bundle");
    refused(
        cli(&f).arg("--backup").arg(&dest),
        "backup_missing_snapshot",
    );
    assert!(!dest.exists());
}

#[test]
fn backup_verification_never_trusts_manifest_paths_or_a_replaced_payload() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let dest = f.root.join("bundle");
    save(&f, &dest);
    let original = manifest(&dest);
    for path in [
        "/outside",
        "workspaces/../escape",
        "workspaces//alias",
        "mailbox.sqlite3/child",
        "credentials/key",
    ] {
        let mut changed = original.clone();
        changed["entries"][0]["path"] = serde_json::json!(path);
        let bytes = serde_json::to_vec(&changed).unwrap();
        fs::write(dest.join("manifest.json"), &bytes).unwrap();
        fs::write(dest.join("SHA256"), hex::encode(Sha256::digest(&bytes))).unwrap();
        refused(
            cli(&f).arg("--verify-backup").arg(&dest),
            "unsafe_backup_path",
        );
    }
    let bytes = serde_json::to_vec(&original).unwrap();
    fs::write(dest.join("manifest.json"), &bytes).unwrap();
    fs::write(dest.join("SHA256"), hex::encode(Sha256::digest(&bytes))).unwrap();
    let copy = f.root.join("copy");
    fs::rename(dest.join("payload"), &copy).unwrap();
    symlink(&copy, dest.join("payload")).unwrap();
    assert!(!cli(&f)
        .arg("--verify-backup")
        .arg(&dest)
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn backup_links_cannot_cross_an_agent_or_a_retained_run_boundary() {
    let f = Fixture::new();
    for (p, target) in [
        (f.data.join("workspaces/app/agents/801/link"), "../802/file"),
        (f.data.join("snapshots/runs/uid/run/link"), "../other/file"),
        (f.memory.join("agents/801/link"), "../802/memory.sqlite3"),
    ] {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        symlink(target, &p).unwrap();
        refused(
            cli(&f).arg("--backup").arg(f.root.join("package")),
            "unsafe_backup_link",
        );
        fs::remove_file(p).unwrap();
    }
}

#[path = "restore.rs"]
mod restore;
