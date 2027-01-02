use super::*;

fn restore(f: &Fixture, dest: &Path, digest: &str) -> Command {
    let mut c = cli(f);
    c.arg("--restore")
        .arg(f.root.join("bundle"))
        .arg("--into")
        .arg(dest)
        .args(["--digest", digest]);
    c
}

fn target(dir: &Path) -> Fixture {
    let copy = dir.canonicalize().unwrap().join("copy");
    Fixture {
        root: copy.clone(),
        state: copy.join("state"),
        memory: copy.join("memory"),
        data: copy.join("data"),
        mailbox: copy.join("state/mailbox.sqlite3"),
    }
}

#[test]
fn restore_checks_projected_counts_after_upgrading_an_older_mailbox() {
    use sha2::{Digest, Sha256};
    for (section, table) in [
        ("migration_counts", "work_groups"),
        ("migration_counts_v47", "briefing_entries"),
        ("migration_counts_v55", "chat_progress_facts"),
        ("migration_counts_v56", "dispatch_actions"),
        ("migration_counts_v57", "direct_reply_scopes"),
        ("migration_counts_v59", "dispatch_call_items"),
        ("migration_counts_v60", "staffing_drafts"),
        ("migration_counts_v61", "assignment_outbox"),
        ("migration_counts_v64", "work_retry_attempts"),
        ("migration_counts_v64", "work_retry_limits"),
        ("migration_counts_v65", "arrangement_revisions"),
        ("migration_counts_v65", "arrangement_members"),
        ("migration_counts_v66", "version_evidence"),
        ("migration_counts_v66", "publication_adoptions"),
        ("migration_counts_v66", "version_operations"),
        ("migration_counts_v68", "joint_member_grants"),
    ] {
        let f = Fixture::new();
        let bundle = f.root.join("bundle");
        save(&f, &bundle);
        let mut source = manifest(&bundle);
        assert_eq!(source["source"][section][table], 0);
        // A valid package digest alone does not establish a successful migration.
        source["source"][section][table] = Value::from(1);
        let bytes = serde_json::to_vec(&source).unwrap();
        let digest = hex::encode(Sha256::digest(&bytes));
        fs::write(bundle.join("manifest.json"), bytes).unwrap();
        fs::write(bundle.join("SHA256"), &digest).unwrap();
        assert_eq!(verify(&f, &bundle)["sha256"], digest);
        refused(
            &mut restore(&f, &f.root.join("other"), &digest),
            &format!("restore_count_changed: {table}"),
        );
    }
}

#[test]
fn restore_preserves_progress_keys_and_digests() {
    let f = Fixture::new();
    f.report("storage-migrate");
    Connection::open(&f.mailbox).unwrap().execute_batch(
        "INSERT INTO chat_progress_facts VALUES ('later',zeroblob(32)),('earlier',zeroblob(32))"
    ).unwrap();
    let saved = save(&f, &f.root.join("bundle"));
    let dest = f.root.join("other");
    let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
    assert_eq!(report["audit"]["counts"]["chat_progress_facts"], 2);
    let copy = target(&dest);
    let db = Connection::open(&copy.mailbox).unwrap();
    let count:i64=db.query_row("SELECT count(*) FROM chat_progress_facts WHERE turn IN ('later','earlier') AND digest=zeroblob(32)",[],|r|r.get(0)).unwrap();
    assert_eq!(count, 2);
}

#[test]
fn old_wal_restores_once_under_new_roots_without_running_recovery_or_services() {
    let f = Fixture::new();
    let ws = f.data.join("workspaces/app/agents/801");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("dirty"), [1, 0, 255]).unwrap();
    symlink("dirty", ws.join("link")).unwrap();
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;PRAGMA wal_autocheckpoint=0;
        INSERT INTO project_issues VALUES('pending','app','app','{\"state\":\"OPEN\"}');",
    )
    .unwrap();
    let saved = save(&f, &f.root.join("bundle"));
    let digest = saved["sha256"].as_str().unwrap();
    let original = f.snapshot();
    let dest = f.root.join("other");
    let report = ok(&mut restore(&f, &dest, digest));
    let id = report["id"].as_str().unwrap();
    assert_eq!(report["phase"], "isolated");
    assert_eq!(report["digest"], digest);
    let steps = report["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[0]["from"]["format"], 0);
    assert_eq!(steps[0]["to"]["min_writer"], CURRENT_WRITER);
    assert_eq!(steps[0]["wal_sha256"].as_str().unwrap().len(), 64);
    let t = target(&dest);
    let audit = &report["audit"];
    assert_eq!(audit["projects"]["app"]["uid"], "app-instance");
    assert_eq!(audit["counts"]["open_issues"], 2);
    assert_eq!(audit["counts"]["unfinished_runs"], 1);
    assert_eq!(audit["counts"]["pending_proposals"], 1);
    assert_eq!(audit["checked_repositories"], 1);
    assert_eq!(audit["writable"], false);
    assert_eq!(report["target"]["state"], t.state.to_str().unwrap());
    let cfg: Value =
        serde_json::from_slice(&fs::read(t.state.join("memory-config.json")).unwrap()).unwrap();
    assert_eq!(cfg["storage"]["data_dir"], t.memory.to_str().unwrap());
    assert_eq!(
        fs::read(t.data.join("workspaces/app/agents/801/link")).unwrap(),
        [1, 0, 255]
    );
    assert!(!t.state.join("admin.token").exists());
    let status = t.report("storage-check");
    assert_eq!(status["workspace_errors"], serde_json::json!([]));
    assert_eq!(status["maintenance"]["phase"], "isolated");
    assert_eq!(status["maintenance"]["id"], id);
    for cmd in ["--resume", "--abort-pause"] {
        refused(cli(&t).args([cmd, id]), "maintenance_phase");
    }
    for mode in ["serve", "admin-serve", "storage-migrate"] {
        let o = t.run(mode);
        assert!(
            !o.status.success()
                && String::from_utf8_lossy(&o.stderr).contains("maintenance_active"),
            "{o:?}"
        );
    }
    let before = t.snapshot();
    assert_eq!(report, ok(&mut restore(&f, &dest, digest)));
    assert!(before == t.snapshot());
    assert_eq!(report, ok(cli(&f).arg("--restore-status").arg(&dest)));
    let after = f.snapshot();
    for (path, bytes) in original {
        assert!(after[&path] == bytes, "{}", path.display());
    }
}

#[test]
fn refuse_wrong_bundle_existing_destination_and_replaced_files_without_overwrite() {
    let f = Fixture::new();
    let digest = save(&f, &f.root.join("bundle"))["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let dest = f.root.join("other");
    refused(&mut restore(&f, &dest, &"0".repeat(64)), "backup_digest");
    assert!(!dest.exists());
    refused(
        &mut restore(&f, &f.data.join("restore"), &digest),
        "backup_overlap",
    );
    let existing = f.root.join("unrelated");
    fs::DirBuilder::new().mode(0o700).create(&existing).unwrap();
    refused(&mut restore(&f, &existing, &digest), "restore_journal");
    assert!(existing.read_dir().unwrap().next().is_none());
    ok(&mut restore(&f, &dest, &digest));
    let lock = fs::File::open(&dest).unwrap();
    lock.try_lock().unwrap();
    refused(&mut restore(&f, &dest, &digest), "storage_busy");
    lock.unlock().unwrap();
    drop(lock);
    let t = target(&dest);
    let path = t.data.join("workspaces/app/hub.git/HEAD");
    fs::write(&path, "ref: refs/heads/other\n").unwrap();
    refused(&mut restore(&f, &dest, &digest), "restore_copy_changed");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "ref: refs/heads/other\n"
    );
    fs::remove_file(&path).unwrap();
    refused(&mut restore(&f, &dest, &digest), "restore_copy_changed");
    assert!(!path.exists());
}

#[test]
fn restore_detects_provider_secrets_and_missing_fences_on_reinspection() {
    let f = Fixture::new();
    let digest = save(&f, &f.root.join("bundle"))["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let dest = f.root.join("other");
    ok(&mut restore(&f, &dest, &digest));
    let t = target(&dest);
    let config = t.state.join("memory-config.json");
    let bytes = fs::read(&config).unwrap();
    let mut cfg: Value = serde_json::from_slice(&bytes).unwrap();
    cfg["llm"]["api_key"] = "disposable".into();
    fs::write(&config, cfg.to_string()).unwrap();
    refused(&mut restore(&f, &dest, &digest), "restore_copy_changed");
    fs::write(&config, bytes).unwrap();
    fs::remove_file(t.memory.join(".mpa-maintenance")).unwrap();
    refused(
        &mut restore(&f, &dest, &digest),
        "maintenance_marker_missing",
    );
}

#[test]
fn restore_stops_on_unexplained_locks_or_missing_commit_evidence() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let lock = f.data.join("workspaces/app/hub.git/index.lock");
    fs::write(&lock, "held").unwrap();
    let bundle = f.root.join("bundle");
    let digest = save(&f, &bundle)["sha256"].as_str().unwrap().to_owned();
    let dest = f.root.join("other");
    refused(&mut restore(&f, &dest, &digest), "restore_git_lock");
    assert!(!dest.exists());
    fs::remove_file(lock).unwrap();
    fs::rename(&bundle, f.root.join("locked")).unwrap();
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch("INSERT INTO git_operations(id,uid,actor,request_id,request_hash,repository,target_ref,binding,digest,state,created_ms)
    VALUES ('pending','app-instance','0','request','hash','/old/source','refs/heads/test',
        '{\"source_commit\":\"0000000000000000000000000000000000000000\"}','digest','approved',1)").unwrap();
    drop(db);
    let digest = save(&f, &bundle)["sha256"].as_str().unwrap().to_owned();
    refused(&mut restore(&f, &dest, &digest), "restore_missing_commit");
    let t = target(&dest);
    assert!(!t.report("storage-check")["writable"].as_bool().unwrap());
    assert_eq!(
        ok(cli(&f).arg("--restore-status").arg(&dest))["phase"],
        "verifying"
    );
}

#[test]
fn restore_rebinds_a_recorded_hub_alias_offline_but_rejects_a_separate_push_target() {
    let f = Fixture::new();
    let alias = f.root.join("mounted-data");
    symlink(&f.data, &alias).unwrap();
    let old = alias.join("workspaces/app/hub.git");
    Connection::open(&f.mailbox)
        .unwrap()
        .execute(
            "UPDATE projects SET hub_git_path=?",
            [old.to_str().unwrap()],
        )
        .unwrap();
    let workspace = f.data.join("workspaces/app/agents/801");
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .env("HOME", &f.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", workspace.to_str().unwrap()]);
    let w = workspace.to_str().unwrap();
    git(&["-C", w, "remote", "add", "origin", old.to_str().unwrap()]);
    let bundle = f.root.join("bundle");
    let digest = save(&f, &bundle)["sha256"].as_str().unwrap().to_owned();
    fs::remove_file(&alias).unwrap();
    let dest = f.root.join("isolated");
    ok(&mut restore(&f, &dest, &digest));
    let t = target(&dest);
    let moved = t.data.join("workspaces/app/agents/801");
    assert_eq!(
        git(&[
            "-C",
            moved.to_str().unwrap(),
            "remote",
            "get-url",
            "--push",
            "origin"
        ]),
        t.data.join("workspaces/app/hub.git").to_str().unwrap()
    );
    symlink(&f.data, &alias).unwrap();
    git(&[
        "-C",
        w,
        "config",
        "remote.origin.pushurl",
        "/original-target",
    ]);
    fs::rename(&bundle, f.root.join("original")).unwrap();
    let digest = save(&f, &bundle)["sha256"].as_str().unwrap().to_owned();
    refused(
        &mut restore(&f, &f.root.join("other"), &digest),
        "restore_origin_mismatch",
    );
}

#[test]
fn restore_checks_commits_referenced_only_by_legacy_work_history() {
    let missing = "a".repeat(40);
    for sql in [
        "UPDATE work_boards SET body=json_set(body,'$.orders[0].commit',?1,'$.orders[0].state','ACCEPTED')",
        "UPDATE work_boards SET body=json_set(body,'$.orders[0].handover',json_object('commit',?1))",
        "UPDATE work_runs SET result=json_object('commit',?1),ended_ms=20",
        "INSERT INTO work_log VALUES(1,'app','801','old',json_object('action','submit','id','WO-1','commit',?1),'{}',20)",
        "INSERT INTO project_knowledge VALUES(1,'app-instance','K',1,'ACTIVE','801',json_object('origin',json_object('commit',?1)))",
        "INSERT INTO issue_events SELECT 1,id,'801','release',json_object('release',json_object('commit',?1)),20 FROM project_issues WHERE provider='app-instance'",
    ] {
        let f=Fixture::new();
        f.report("storage-migrate");
        let db=Connection::open(&f.mailbox).unwrap();
        db.execute("UPDATE project_issues SET provider='app-instance'",[]).unwrap();
        assert_eq!(db.execute(sql,[&missing]).unwrap(),1);
        drop(db);
        let digest=save(&f,&f.root.join("bundle"))["sha256"].as_str().unwrap().to_owned();
        let dest=f.root.join("other");
        refused(&mut restore(&f,&dest,&digest),"restore_missing_commit");
        assert_eq!(ok(cli(&f).arg("--restore-status").arg(&dest))["phase"],"verifying");
    }
}

#[test]
fn restore_deduplicates_hub_history_without_requiring_the_external_merge_commit() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&f.root)
            .env("HOME", &f.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@mpa.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "source"]);
    git(&["-C", "source", "commit", "--allow-empty", "-qm", "base"]);
    let base = git(&["-C", "source", "rev-parse", "HEAD"]);
    git(&["-C", "source", "commit", "--allow-empty", "-qm", "work"]);
    let oid = git(&["-C", "source", "rev-parse", "HEAD"]);
    git(&[
        "-C",
        "source",
        "push",
        "../data/workspaces/app/hub.git",
        "HEAD:refs/heads/develop",
    ]);
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute(
        "UPDATE work_boards SET body=json_set(body,'$.orders[0].commit',?1)",
        [&base],
    )
    .unwrap();
    db.execute(
        "UPDATE work_runs SET result=json_object('commit',?1)",
        [&base],
    )
    .unwrap();
    let binding = serde_json::json!({"project_uid":"app-instance","source_commit":oid,
        "repository":"/unmounted","repository_id":"elsewhere"})
    .to_string();
    let digest = agent_channel::store::sha256_hex(&binding);
    let receipt =
        serde_json::json!({"operation_id":"done","project_uid":"app-instance","digest":digest,
        "source_commit":oid,"commit":"e".repeat(40),"target_ref":"refs/heads/other"})
        .to_string();
    db.execute("INSERT INTO git_operations(id,uid,actor,request_id,request_hash,repository,target_ref,binding,digest,state,created_ms,receipt)
        VALUES ('done','app-instance','0','request','hash','/unmounted','refs/heads/other',?1,?2,'applied',1,?3)",
        [&binding,&digest,&receipt]).unwrap();
    drop(db);
    let digest = save(&f, &f.root.join("bundle"))["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let status = ok(&mut restore(&f, &f.root.join("copy-on-new-host"), &digest));
    assert_eq!(status["audit"]["checked_commits"], 2);
    assert!(status["audit"]["external"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["record"] == "done"));
}

#[test]
fn v25_restore_hashes_original_receipts_across_backfill_and_registered_conversion() {
    for registered in [false, true] {
        let f = Fixture::new();
        f.report("storage-migrate");
        let db = Connection::open(&f.mailbox).unwrap();
        previous_writer(&db, 57);
        db.execute_batch(r#"INSERT INTO work_log(project,actor,request_id,request,response,created_ms)
                VALUES('app','0','stop-id','{"action":"automatic","on":false,"expected_instance":"app-instance"}','{}',9);"#).unwrap();
        if registered {
            db.execute_batch(r#"
                INSERT INTO dispatch_sources VALUES ('legacy','0','local','r','a','s','o',1,1);
                INSERT INTO dispatch_items VALUES ('legacy',0,'app-instance','o','{"legacy":true}');
                INSERT INTO order_dispatch VALUES ('app-instance','WO-1','legacy',0,'registered','{"legacy":true}',NULL,3,4);
            "#).unwrap();
        }
        drop(db);
        let saved = save(&f, &f.root.join("bundle"));
        let dest = f.root.join("other");
        let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
        assert_eq!(report["steps"][0]["to"]["min_writer"], CURRENT_WRITER);
        let restored = target(&dest);
        let db = Connection::open(&restored.mailbox).unwrap();
        let order: (Option<String>, String, String, i64) = db.query_row(
            "SELECT source,intent,constraints_json,updated_ms FROM order_dispatch WHERE order_id='WO-1'",
            [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        ).unwrap();
        assert_eq!(order.1, "reconcile");
        if registered {
            assert_eq!(order.0.as_deref(), Some("legacy"));
            assert_eq!(order.2, r#"{"legacy":true}"#);
            assert_eq!(order.3, 4);
        }
        assert!(db
            .prepare("SELECT 1 FROM project_pauses WHERE uid='app-instance'")
            .unwrap()
            .exists([])
            .unwrap());
    }
}

#[test]
fn writer_60_restore_preserves_clock_reordering_and_legacy_history() {
    for version in [59, 60, CURRENT_WRITER] {
        let f = Fixture::new();
        f.report("storage-migrate");
        let db = Connection::open(&f.mailbox).unwrap();
        db.execute_batch("INSERT INTO personal_turns(seq,identity,request_id,digest,status,body,created_ms,updated_ms,queue_seq)
          VALUES(10,'a','t','d','queued','{}',1,1,13),(11,'a','u','d','queued','{}',1,1,11);
          UPDATE personal_queue_clock SET last_seq=13;").unwrap();
        if version < CURRENT_WRITER {
            previous_writer(&db, version);
        }
        drop(db);
        let saved = save(&f, &f.root.join("bundle"));
        let dest = f.root.join("other");
        let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
        assert_eq!(report["audit"]["counts"]["personal_queue_clock"], 1);
        let copy = target(&dest);
        let db = Connection::open(&copy.mailbox).unwrap();
        let actual:(i64,i64)=db.query_row("SELECT queue_seq,last_seq FROM personal_turns,personal_queue_clock WHERE seq=10 AND request_id='t'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(actual, if version == 59 { (10, 11) } else { (13, 13) });
    }
}

#[test]
fn writer_61_restore_preserves_every_chat_and_api_mapping_column_and_rowid() {
    let f = dispatch_writer::writer_60_with_gaps();
    let before = dispatch_writer::mappings(&Connection::open(&f.mailbox).unwrap());
    let saved = save(&f, &f.root.join("bundle"));
    let dest = f.root.join("other");
    let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
    assert_eq!(report["audit"]["counts"]["dispatch_call_items"], 4);
    assert_eq!(report["audit"]["counts"]["assignments"], 0);
    let copy = target(&dest);
    let db = Connection::open(&copy.mailbox).unwrap();
    assert_eq!(before, dispatch_writer::mappings(&db));
    assert!(!db
        .prepare("SELECT 1 FROM dispatch_call_items WHERE assignment_ref IS NOT NULL")
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn writer_65_restore_preserves_references_without_reserving_or_dispatching() {
    let f = arrangement_writer::with_arrangement();
    let saved = save(&f, &f.root.join("bundle"));
    let dest = f.root.join("other");
    let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
    for (table, n) in [
        ("arrangement_revisions", 1),
        ("arrangement_members", 2),
        ("assignment_outbox", 2),
        ("dispatch_call_items", 7),
        ("dispatch_items", 1),
        ("dispatch_attempts", 0),
    ] {
        assert_eq!(report["audit"]["counts"][table], n, "{table}");
    }
    let copy = target(&dest);
    let db = Connection::open(&copy.mailbox).unwrap();
    assert!(db
        .prepare(
            "SELECT 1 FROM arrangement_revisions r
        JOIN arrangement_members m USING(anchor_id,revision)
        WHERE r.anchor_id='aa' AND r.revision=1 AND r.request_id='req' AND r.purpose='p'
          AND r.joint_checks->>'$[0].verifier_ref'=m.assignment_id
          AND m.assignment_id='ab' AND m.operation_id='op6' AND m.required=0 AND m.owner IS NULL
          AND m.owner_vacant=1"
        )
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn writer_61_restore_keeps_assignments_without_creating_dispatch_slots() {
    let f = dispatch_writer::with_planning_ledger();
    let saved = save(&f, &f.root.join("bundle"));
    let dest = f.root.join("other");
    let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
    for (table, n) in [
        ("dispatch_call_items", 7),
        ("assignments", 2),
        ("assignment_revisions", 2),
        ("assignment_outbox", 5),
        ("assignment_plans", 1),
        ("assignment_attempts", 1),
        ("assignment_hosts", 1),
        ("dispatch_items", 1),
        ("dispatch_attempts", 0),
    ] {
        assert_eq!(report["audit"]["counts"][table], n, "{table}");
    }
    let copy = target(&dest);
    let db = Connection::open(&copy.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM dispatch_call_items d JOIN assignment_revisions r
         ON r.assignment_id=d.assignment_ref JOIN assignment_outbox o USING(assignment_id)
         WHERE o.state='pending' AND o.kind='advance' AND r.goal='q' AND d.protocol=3",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[test]
fn writer_66_restore_keeps_retired_references_and_never_revives_access() {
    let f = evidence_writer::with_evidence();
    let saved = save(&f, &f.root.join("bundle"));
    let dest = f.root.join("other");
    let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
    for (table, count) in [
        ("version_evidence", 1),
        ("publication_adoptions", 1),
        ("version_operations", 2),
    ] {
        assert_eq!(report["audit"]["counts"][table], count);
    }
    let copy = target(&dest);
    let db = Connection::open(&copy.mailbox).unwrap();
    assert!(db
        .prepare(
            "SELECT 1 FROM publication_adoptions a JOIN version_evidence g ON a.grant_id=g.id
            JOIN version_operations o ON o.object_id=a.id
          WHERE a.invalid='relation_revoked' AND g.invalid='relation_revoked' AND a.id='a'
            AND a.consumer='app-instance' AND g.provider='former' AND o.request_id='q2'"
        )
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn writer_67_restore_keeps_withdrawn_input_required_across_reopen() {
    use agent_channel::store::{ControlCommand, Store, WorkCommand};
    let f = required_input_writer::with_withdrawn_input();
    let saved = save(&f, &f.root.join("bundle"));
    let dest = f.root.join("other");
    let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
    assert_eq!(report["audit"]["counts"]["publication_adoptions"], 1);
    let copy = target(&dest);
    for _ in 0..2 {
        let mut mailbox = Store::open(&copy.mailbox, 16, Default::default()).unwrap();
        let current=mailbox.execute_control(ControlCommand::Work(WorkCommand::User{
            project:"app".into(),
            request:serde_json::json!({"action":"relation.input.get","expected_instance":"app-instance","order_id":"WO-1"}),
        })).unwrap().value;
        assert_eq!(current["id"], "PA-x");
        assert_eq!(current["state"], "requires_review");
        assert!(current["entry"].is_null());
    }
}

#[test]
fn writer_68_restore_keeps_revoked_and_unclaimed_grants_separate() {
    let f = joint_member_writer::with_grants();
    let saved = save(&f, &f.root.join("bundle"));
    assert_eq!(saved["source"]["counts"]["joint_member_grants"], 2);
    let dest = f.root.join("other");
    let report = ok(&mut restore(&f, &dest, saved["sha256"].as_str().unwrap()));
    assert_eq!(report["audit"]["counts"]["joint_member_grants"], 2);
    let copy = target(&dest);
    for _ in 0..2 {
        drop(agent_channel::store::Store::open(&copy.mailbox, 16, Default::default()).unwrap());
        let db = Connection::open(&copy.mailbox).unwrap();
        for condition in [
            "revoked_ms=30 AND run='joint-run' AND observation->>'fixture'=1
             AND delivery='{}' AND review->>'fixture'=2",
            "revoked_ms IS NULL AND run IS NULL AND observation IS NULL
             AND delivery IS NULL AND review IS NULL",
        ] {
            assert!(db
                .prepare(&format!(
                    "SELECT 1 FROM joint_member_grants WHERE {condition}"
                ))
                .unwrap()
                .exists([])
                .unwrap());
        }
    }
}
