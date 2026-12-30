use super::*;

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
                "outcome":"opaque:78","scope":if i<5 {"tests"} else {"src"},"acceptance":"ok",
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
                WHEN new.min_writer=59 BEGIN SELECT RAISE(ABORT,'stop'); END;",
        )
        .unwrap();
        drop(db);
        let before = f.snapshot();
        let report = f.report("storage-check");
        assert!(before == f.snapshot());
        let group = &report["dispatch_inventory"][0];
        assert_eq!(group["instance"], "app-instance");
        assert_eq!(group["project_stopped"], true);
        assert_eq!(group["reconcile"].as_array().unwrap().len(), 2);
        assert_eq!(group["held"].as_array().unwrap().len(), 4);
        assert_eq!(group["retired"]["finite_goal_permissions"][0], "WO-2");
        assert!(!group.to_string().contains("opaque:78"));
        assert!(!f.run("storage-migrate").status.success());
        let db = Connection::open(&f.mailbox).unwrap();
        assert_eq!(
            db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            57
        );
        assert!(db.prepare("SELECT * FROM dispatch_call_items").is_err());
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

#[test]
fn v25_experimental_mailbox_is_read_only_and_never_migrated() {
    let f = Fixture::new();
    f.report("storage-migrate");
    previous_writer(&Connection::open(&f.mailbox).unwrap(), 58);
    let before = f.snapshot();
    let report = f.report("storage-check");
    assert_eq!(report["databases"][0]["min_writer"], 58);
    assert_eq!(report["writable"], false);
    assert!(report.get("dispatch_inventory").is_none());
    assert!(before == f.snapshot());
    for mode in ["storage-migrate", "serve", "admin-serve"] {
        let output = f.run(mode);
        assert!(!output.status.success(), "{mode}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("experimental mailbox writer 58"),
            "{mode}: {error}"
        );
    }
    assert!(agent_channel::store::Store::open(&f.mailbox, 16, Default::default()).is_err());
    // The server can acquire its process lock before checking compatibility.
    let mut after = f.snapshot();
    after.remove(&f.state.join("channel.lock"));
    assert!(before == after);
}

#[test]
fn v25_canonical_schema_is_identical_and_mixed_or_lost_ledgers_are_refused() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    let schema = || {
        db.query_row(
            "SELECT sql FROM sqlite_schema WHERE name='dispatch_call_items'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    let canonical = schema();
    for writer in [54, 55, 56, 57] {
        previous_writer(&db, writer);
        f.report("storage-migrate");
        assert_eq!(schema(), canonical);
    }
    for change in [
        "UPDATE mpa_format SET min_writer=57",
        "UPDATE mpa_format SET min_writer=58",
        "DROP TABLE dispatch_call_items",
        "DROP TABLE dispatch_call_items; CREATE TABLE dispatch_call_items(source_id TEXT)",
        "CREATE TRIGGER drift AFTER INSERT ON dispatch_call_items BEGIN SELECT 1; END",
        "DROP TABLE dispatch_call_items; DROP TABLE dispatch_attempts; UPDATE mpa_format SET min_writer=57",
    ] {
        let broken = Fixture::new();
        broken.report("storage-migrate");
        Connection::open(&broken.mailbox).unwrap().execute_batch(change).unwrap();
        let before = broken.snapshot();
        for mode in ["storage-check","storage-migrate"] {
            assert!(!broken.run(mode).status.success(), "{change}: {mode}");
        }
        assert!(agent_channel::store::Store::open(&broken.mailbox,16,Default::default()).is_err());
        assert_eq!(before,broken.snapshot(),"{change}");
    }
}

fn mapped() -> Fixture {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    db.execute_batch(r#"
        INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms) VALUES
          ('a','t','d','done','{"dispatch_protocol":2,"session":"ss","text":"x","source":"local_human_composer","to":{"identity":"a"}}',1,1),
          ('a','u','d','done','{"parent_turn":"t","session":"ss","resume_id":"u","root_question_id":"root"}',1,1),
          ('a','v','d','done','{"dispatch_protocol":2,"session":"ss"}',1,1);
        INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms) VALUES
          ('ask','ss','t','chat_question','k','{}','{}',1),
          ('call','ss','u','chat_goal','k','{}','{}',2),
          ('second','ss','t','chat_goal','k','{}','{}',2);
        INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body) VALUES
          ('root','a','ss','t','ask','question',1,'k','superseded',1,5,'{"root_question_id":"root"}'),
          ('leaf','a','ss','t','ask','question',2,'k','answered',1,5,'{"root_question_id":"root"}');
        INSERT INTO dispatch_sources VALUES
          ('s','0','local','t','a','ss','x',1,1),
          ('api','0','dev','t','b','api-session','{"kind":"create"}',1,1);
        INSERT INTO secretary_requests VALUES
          ('api-op','dev-key','{"kind":"create"}','{"dispatch_protocol":2,"source_id":"api","issuer":"0","device":"dev","request_id":"t","session":"api-session","audience":"b"}',1);
        INSERT INTO dispatch_call_items VALUES
          ('s',2,'root',1,'op1','call',NULL,'root'),
          ('s',2,'root',2,'op2','second',NULL,NULL),
          ('s',2,'root',3,'op3','second',NULL,NULL),
          ('api',2,'root',1,'op4',NULL,'api-op',NULL);
        INSERT INTO dispatch_items VALUES('s',0,'app-instance','op1','{"dispatch_protocol":2}');
    "#).unwrap();
    f
}

#[test]
fn v25_mapping_is_unique_per_root_and_verified_beyond_foreign_keys() {
    let f = mapped();
    let report = f.report("storage-check");
    assert_eq!(report["counts"]["dispatch_call_items"], 4);
    let db = Connection::open(&f.mailbox).unwrap();
    for row in [
        "'s',2,'root',4,'other','second',NULL,'root'",
        "'s',2,'root',2,'other','second',NULL,NULL",
        "'s',2,'root',4,'op1','second',NULL,NULL",
        "'s',2,'root',0,'other','second',NULL,NULL",
        "'s',2,'root',4,'other','second','api-op',NULL",
        "'s',2,'root',4,'other',NULL,'api-op','leaf'",
        "'s',1,'root',4,'other','second',NULL,NULL",
    ] {
        assert!(
            db.execute(
                &format!("INSERT INTO dispatch_call_items VALUES({row})"),
                []
            )
            .is_err(),
            "{row}"
        );
    }
    for change in [
        "UPDATE dispatch_call_items SET question_id='leaf' WHERE question_id='root'",
        "UPDATE dispatch_sources SET sealed=0 WHERE id='s'",
        "UPDATE dispatch_sources SET audience='b' WHERE id='s'",
        "UPDATE chat_calls SET turn='v' WHERE id='call'",
        "UPDATE chat_requests SET turn='v' WHERE id='root'",
        "UPDATE chat_calls SET tool='chat_lookup' WHERE id='call'",
        "UPDATE secretary_requests SET body=json_set(body,'$.device','other')",
        "DELETE FROM dispatch_call_items WHERE source_id='api'",
        "DELETE FROM dispatch_call_items WHERE operation_id='op1'",
        "UPDATE dispatch_items SET evidence='op2'",
        "PRAGMA foreign_keys=OFF; DELETE FROM chat_calls WHERE id='call'",
    ] {
        let broken = mapped();
        Connection::open(&broken.mailbox)
            .unwrap()
            .execute_batch(change)
            .unwrap();
        for mode in ["storage-check", "storage-migrate"] {
            assert!(!broken.run(mode).status.success(), "{change}: {mode}");
        }
    }
}

#[test]
fn writer_60_migration_is_atomic_and_does_not_reassign_a_rescheduled_turn() {
    let f = Fixture::new();
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    previous_writer(&db, 59);
    db.execute_batch("INSERT INTO personal_turns(seq,identity,request_id,digest,status,body,created_ms,updated_ms)
        VALUES(10,'a','t','d','queued','{}',1,1),(11,'a','u','d','queued','{}',1,1),(12,'a','v','d','queued','{}',1,1);
        CREATE TRIGGER stop BEFORE UPDATE OF min_writer ON mpa_format WHEN new.min_writer=60
        BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    drop(db);
    let before = f.snapshot();
    assert_eq!(f.report("storage-check")["databases"][0]["min_writer"], 59);
    assert_eq!(before, f.snapshot());
    assert!(!f.run("storage-migrate").status.success());
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row("SELECT min_writer FROM mpa_format", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        59
    );
    assert!(db.prepare("SELECT queue_seq FROM personal_turns").is_err());
    assert!(db.prepare("SELECT * FROM personal_queue_clock").is_err());
    db.execute("DROP TRIGGER stop", []).unwrap();
    drop(db);
    assert_eq!(
        f.report("storage-migrate")["databases"][0]["min_writer"],
        60
    );
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row("SELECT last_seq FROM personal_queue_clock", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        12
    );
    db.execute_batch(
        "BEGIN; UPDATE personal_queue_clock SET last_seq=13;
        UPDATE personal_turns SET queue_seq=13 WHERE request_id='t'; COMMIT;",
    )
    .unwrap();
    for (sql,index) in [
        ("SELECT request_id FROM personal_turns WHERE identity='a' AND status='queued' ORDER BY queue_seq LIMIT 1","personal_queue"),
        ("SELECT host_ref FROM personal_host_slots WHERE phase='stopping' AND next_check_ms<2","personal_host_checks"),
        ("SELECT id FROM chat_requests WHERE identity='a' AND session='s' AND turn='t' AND body->>'operation_id'='op' AND kind='plan'","chat_staffing_plan_history")
    ] {
        let plan:String=db.query_row(&format!("EXPLAIN QUERY PLAN {sql}"),[],|r|r.get(3)).unwrap();
        assert!(plan.contains(index),"{plan}");
    }
    drop(db);
    f.report("storage-migrate");
    let db = Connection::open(&f.mailbox).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT group_concat(seq,',' ORDER BY queue_seq) FROM personal_turns",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "11,12,10"
    );
}

#[test]
fn writer_60_refuses_partial_migration_and_invalid_queue_or_card() {
    for change in [
        "UPDATE mpa_format SET min_writer=59",
        "DROP TABLE personal_host_slots",
        "DROP INDEX personal_queue; CREATE INDEX personal_queue ON personal_turns(identity,queue_seq) WHERE status='queued'",
        "DROP INDEX personal_queue; CREATE UNIQUE INDEX personal_queue ON personal_turns(identity,seq) WHERE status='queued'",
        "DROP INDEX personal_queue; CREATE UNIQUE INDEX personal_queue ON personal_turns(identity,queue_seq) WHERE status='generating'",
        "DELETE FROM personal_queue_clock",
        "UPDATE personal_turns SET status='queued' WHERE request_id='t'",
        "UPDATE personal_turns SET queue_seq=5 WHERE request_id='t'",
        "UPDATE chat_requests SET body=json_set(body,'$.format','staffing.seats.v1','$.draft_ref','unknown') WHERE id='root'",
    ] {
        let f=mapped();
        Connection::open(&f.mailbox).unwrap().execute_batch(change).unwrap();
        let before=f.snapshot();
        for mode in ["storage-check","storage-migrate"] {
            assert!(!f.run(mode).status.success(),"{change}: {mode}");
        }
        assert_eq!(before,f.snapshot(),"{change}");
    }
}

#[test]
fn writer_60_checks_draft_card_and_control_ownership_beyond_foreign_keys() {
    let f = mapped();
    let open = || Connection::open(&f.mailbox).unwrap();
    open().execute_batch(r#"
        INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms)
          VALUES('team','ss','t','chat_staffing','k','{}','{}',3);
        INSERT INTO chat_requests(id,identity,session,turn,call_id,kind,revision,scope,state,created_ms,expires_ms,body)
          VALUES('card','a','ss','t','team','plan',1,'k','obsolete',3,5,
            '{"operation_id":"team-op","root_question_id":"card","audience":"human:0","format":"staffing.seats.v1","draft_ref":"d","draft_revision":1}');
        INSERT INTO dispatch_call_items VALUES('s',2,'chat_staffing:hire',1,'team-op','team',NULL,'card');
        INSERT INTO staffing_drafts(draft_ref,draft_revision,source_id,op_kind,item,identity,session,audience,
          parent_turn,instance,operation_id,root_question_id,format,phase,seats,selections,patch_digest,created_ms)
          VALUES('d',1,'s','chat_staffing:hire',1,'a','ss','human:0','t','app-instance','team-op','card',
          'staffing.seats.v1','obsolete','[]','{}','hash',3);
        INSERT INTO personal_control_receipts(identity,request_id,control_id,session,audience,digest,action_kind,
          activity_ref,version,parent_turn,draft_ref,draft_revision,card_ref,result,created_ms)
          VALUES('a','request','control','ss','human:0','digest','repreview','activity',1,'t','d',1,'card','{}',5);
    "#).unwrap();
    f.report("storage-check");
    for (change, undo) in [
        (
            "UPDATE staffing_drafts SET session='other'",
            "UPDATE staffing_drafts SET session='ss'",
        ),
        (
            "UPDATE staffing_drafts SET operation_id='op1'",
            "UPDATE staffing_drafts SET operation_id='team-op'",
        ),
        (
            "UPDATE personal_control_receipts SET card_ref='root'",
            "UPDATE personal_control_receipts SET card_ref='card'",
        ),
        (
            "UPDATE personal_control_receipts SET resume_id='u'",
            "UPDATE personal_control_receipts SET resume_id=NULL",
        ),
        (
            "UPDATE chat_requests SET body=json_set(body,'$.draft_revision',2) WHERE id='card'",
            "UPDATE chat_requests SET body=json_set(body,'$.draft_revision',1) WHERE id='card'",
        ),
    ] {
        open().execute_batch(change).unwrap();
        assert!(!f.run("storage-check").status.success(), "{change}");
        open().execute_batch(undo).unwrap();
    }
    f.report("storage-check");
}
