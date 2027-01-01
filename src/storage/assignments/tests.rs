use super::*;

impl StorageGuard {
    /// Exercise the real offline path on a private copy of a protocol test.
    pub(crate) fn test_inventory_copy(db: &Connection) -> Value {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&state)
            .unwrap();
        db.execute(
            "VACUUM INTO ?",
            [state.join("mailbox.sqlite3").to_str().unwrap()],
        )
        .unwrap();
        Self::assignment_inventory(
            &state,
            Some(&root.path().join("data")),
            Some(&root.path().join("memory")),
        )
        .unwrap()
    }
}

#[test]
fn assignment_inventory_only_reads_an_offline_mailbox() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let state = home.join("state");
    let data = home.join("data");
    let memory = home.join("memory");
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    let path = state.join("mailbox.sqlite3");
    let read = || StorageGuard::assignment_inventory(&state, Some(&data), Some(&memory));
    assert!(read().is_err());
    assert!(!path.exists());
    Store::migrate_offline(&path).unwrap();
    let before = fs::read(&path).unwrap();
    let lock = StorageGuard::acquire(&state, Some(&data), Some(&memory), true, true).unwrap();
    assert!(read().unwrap_err().to_string().contains("storage_busy"));
    drop(lock);
    let a = read().unwrap();
    assert_eq!(a["decisions"], json!([]));
    assert_eq!(a["planning"], json!([]));
    assert_eq!(read().unwrap(), a);
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn inherited_descriptors_do_not_extend_storage_leases() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let data = root.path().join("data");
    let memory = root.path().join("memory");
    let workspace = data.join("workspaces");
    for path in [&state, &data, &workspace, &memory] {
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    fs::write(state.join("channel.lock"), []).unwrap();
    let acquire = || StorageGuard::acquire(&state, Some(&data), Some(&memory), true, true);
    let mut first = acquire().unwrap();
    let workspaces = first.workspaces.clone();
    let lease = first.take_memory_lock(&memory).unwrap();
    // Like fork before exec, dup keeps the open file description alive.
    let inherited = [
        first._state.0.try_clone().unwrap(),
        first._channel.as_ref().unwrap().0.try_clone().unwrap(),
        workspaces
            .0
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .0
            .try_clone()
            .unwrap(),
        lease.0.try_clone().unwrap(),
    ];
    assert!(acquire().is_err());
    drop(first);
    let busy = |p: &Path| {
        matches!(
            File::open(p).unwrap().try_lock(),
            Err(fs::TryLockError::WouldBlock)
        )
    };
    assert!(!busy(&state));
    assert!(!busy(&state.join("channel.lock")));
    assert!(busy(&workspace) && busy(&memory));
    drop(workspaces);
    assert!(!busy(&workspace));
    assert!(busy(&memory));
    drop(lease);
    let second = acquire().unwrap();
    drop(inherited);
    assert!(busy(&state) && busy(&workspace) && busy(&memory));
    drop(second);
    acquire().unwrap();
}

#[test]
fn assignment_inventory_uses_only_matched_completed_receipts() {
    let op = json!({"operation":"op","source":"s","item":2,"kind":"root","protocol":2});
    let slot = json!({"operation":"op","source":"s","item":2,"uid":"u","order_id":"order","same_constraints":1});
    let mut t = json!({"operation":"op","action":"root","uid":"u","source":"s","item":2,
        "attempt":"a","current":1,"state":"completed","receipt":1,
        "receipt_operation":"op","receipt_uid":"u","order_id":"order"});
    let check = |r: &Value| {
        Evidence {
            mapping: Some(&op),
            slot: Some(&slot),
            root: Some(r),
            attempts: vec![r],
            ..Default::default()
        }
        .decision("op")
        .status
    };
    assert_eq!(check(&t), "receipt_only");
    for field in ["order_id", "receipt_operation", "receipt_uid"] {
        for invalid in [json!("other"), Value::Null] {
            let mut bad = t.clone();
            bad[field] = invalid;
            assert_eq!(check(&bad), "reconcile");
        }
    }
    let mut delegated = slot.clone();
    delegated["manager_required"] = json!(1);
    let missing = Evidence {
        mapping: Some(&op),
        slot: Some(&delegated),
        root: Some(&t),
        attempts: vec![&t],
        ..Default::default()
    }
    .decision("op");
    assert_eq!(missing.reason, "missing_manager_receipt");
    for state in ["unknown", "sent", "cancelled", "reserved"] {
        t["state"] = json!(state);
        assert_eq!(check(&t), "reconcile");
    }
}

#[test]
fn assignment_inventory_preserves_unbound_and_legacy_evidence() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE dispatch_items(uid,source,slot,evidence,constraints_json);
        CREATE TABLE dispatch_actions(uid,source,slot,action,operation);
        CREATE TABLE order_dispatch(uid,source,slot,order_id,intent,constraints_json);
        INSERT INTO dispatch_items VALUES('u','s',0,'private','{}'),('u','s',1,'private','{}');
        INSERT INTO order_dispatch VALUES('u',NULL,NULL,'o1','hold','{}'),
            ('u','s',0,'o2','hold','{}');
        CREATE TABLE chat_requests(seq,id,revision,kind,state,body,decision,receipt,call_id);
        INSERT INTO chat_requests VALUES(1,'r',2,'plan','pending','{\"text\":\"private\"}',NULL,NULL,NULL);
        PRAGMA query_only=ON;").unwrap();
    let audit = inventory(&db).unwrap();
    let retained = list(&audit, "without_operation");
    assert_eq!(retained.len(), 4);
    assert_eq!(retained[0]["disposition"]["status"], "reconcile");
    assert_eq!(retained[1]["disposition"]["status"], "unlinked");
    assert_eq!(retained[2]["order_id"], "o1");
    assert_eq!(retained[3]["disposition"]["status"], "continue_or_withdraw");
    assert!(list(&audit, "decisions").is_empty());
    assert!(!audit.to_string().contains("private"));
}

#[test]
fn assignment_inventory_honors_unresolved_attempts_even_after_withdrawal() {
    let m =
        json!({"operation":"op","source":"s","item":1,"kind":"root","protocol":3,"assignment":"a"});
    let a = json!({"assignment":"a","uid":"u","source":"s","item":1,"withdrawn":1});
    let s = json!({"source":"s","item":1,"assignment":"a","uid":"u"});
    let mut e = Evidence {
        assignment: Some(&a),
        mapping: Some(&m),
        slot: Some(&s),
        ..Default::default()
    };
    assert_eq!(e.decision("op").status, "closed");
    let unknown =
        json!({"state":"unknown","source":"s","item":1,"uid":"u","current":1,"action":"manager"});
    e.attempts.push(&unknown);
    assert_eq!(e.decision("op").reason, "unconfirmed_send");
    e.attempts.clear();
    let host = json!({"phase":"reconcile","revoked":1});
    e.planning.push(&host);
    assert_eq!(e.decision("op").reason, "manager_host_unknown");
}

#[test]
fn assignment_inventory_requires_the_same_manager_ticket_but_allows_direct_issuance() {
    let m =
        json!({"operation":"op","source":"s","item":1,"kind":"root","protocol":3,"assignment":"a"});
    let a = json!({"assignment":"a","uid":"u","source":"s","item":1,"revision":3});
    let mut s = json!({"source":"s","item":1,"assignment":"a","uid":"u","order_id":"o","revision":3,"same_constraints":1});
    let r = json!({"operation":"op","action":"root","uid":"u","source":"s","item":1,
        "attempt":"b","current":1,"state":"completed","receipt":1,
        "receipt_operation":"op","receipt_uid":"u","order_id":"o"});
    let t = json!({"operation":"op","action":"manager","uid":"u","source":"s","item":1,
        "attempt":"c","current":1,"state":"completed","receipt":1,
        "ticket_matches":true,"manager_operation":"op","manager_revision":3,"manager_assignment":"a","manager_attempt":"c","same_assignee":1});
    let check = |slot: &Value, t: Option<&Value>| {
        let mut attempts = vec![&r];
        attempts.extend(t);
        Evidence {
            assignment: Some(&a),
            mapping: Some(&m),
            slot: Some(slot),
            root: Some(&r),
            attempts,
            ..Default::default()
        }
        .decision("op")
        .status
    };
    assert_eq!(check(&s, Some(&t)), "receipt_only");
    for field in [
        "uid",
        "manager_revision",
        "manager_assignment",
        "ticket_matches",
        "manager_attempt",
        "manager_operation",
        "same_assignee",
    ] {
        let mut bad = t.clone();
        bad[field] = Value::Null;
        assert_eq!(check(&s, Some(&bad)), "reconcile");
    }
    assert_eq!(check(&s, None), "reconcile");
    s["direct"] = json!(1);
    assert_eq!(check(&s, None), "reconcile");
    s["direct_request"] = json!("q");
    s["direct_revision"] = json!(2);
    s["direct_review"] = json!("rev");
    let q = json!({"request":"q","revision":2,"review":"rev","direct":1,
         "state":"done","receipt":1,"receipt_state":"done","receipt_id":"q","receipt_revision":2,
         "assignment":"a","assignment_revision":3,"uid":"u","decision":"approve",
         "decision_review":"rev","decision_id":"q","decision_revision":2});
    let mut e = Evidence {
        assignment: Some(&a),
        mapping: Some(&m),
        slot: Some(&s),
        root: Some(&r),
        attempts: vec![&r],
        reviews: vec![&q],
        ..Default::default()
    };
    assert_eq!(e.decision("op").status, "receipt_only");
    let mut bad = q.clone();
    bad["decision_revision"] = json!(1);
    e.reviews = vec![&bad];
    assert_eq!(e.decision("op").status, "reconcile");
}

#[test]
fn appointment_links_use_the_recorded_selection_and_immutable_proof() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE assignments(id);CREATE TABLE chat_plan_steps(request,step,body);
         CREATE TABLE chat_requests(id,decision);
         INSERT INTO chat_requests VALUES('q','{\"approved_seats\":[\"s\"]}');",
    )
    .unwrap();
    let team = json!({"request":"q","assignment_ref":"a","assignment_revision":3,"operation_id":"hire",
        "review_id":"r","project_ref":"u","draft_ref":"d","draft_revision":1,
        "seats":[{"seat_ref":"s","id":"4","role":"leader","appointment":"e","identity":"private"}],
        "execution":{"choice":"execute","operation_id":"op"}});
    let body = json!({"appointments":team});
    db.execute(
        "INSERT INTO chat_plan_steps VALUES('q','team',?)",
        [body.to_string()],
    )
    .unwrap();
    let mut audit = json!({"slots":[{"approval":"q","staffing_operation":"hire","operation":"op",
        "uid":"u","assignment":"a","revision":3,"draft":"d","draft_revision":1,
        "appointment_review":"r","appointment_digest":crate::store::sha256_hex(&team.to_string())}],
        "reviews":[{"request":"q","review":"r","operation":"hire","draft":"d","draft_revision":1,
        "uid":"u","assignment":"a","assignment_revision":3,"revision":1,"state":"done","decision":"approve",
        "decision_id":"q","decision_revision":1,"receipt":1,"receipt_state":"done","receipt_review":"r","receipt_id":"q","receipt_revision":1}]});
    approvals::bind(&db, &mut audit).unwrap();
    assert_eq!(audit["slots"][0]["appointment_bound"], true);
    assert!(!audit.to_string().contains("private"));
    db.execute(
        "UPDATE chat_requests SET decision='{\"approved_seats\":[\"x\"]}'",
        [],
    )
    .unwrap();
    approvals::bind(&db, &mut audit).unwrap();
    assert_eq!(audit["slots"][0]["appointment_bound"], false);
    db.execute(
        "UPDATE chat_requests SET decision='{\"approved_seats\":[\"s\"]}'",
        [],
    )
    .unwrap();
    db.execute("UPDATE chat_plan_steps SET body=json_set(body,'$.appointments.seats[0].appointment','other')",[]).unwrap();
    approvals::bind(&db, &mut audit).unwrap();
    assert_eq!(audit["slots"][0]["appointment_bound"], false);
}

#[test]
fn assignment_inventory_checks_imports_by_operation_and_instance() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"
        CREATE TABLE snapshot_imports(id,uid,state,response);
        INSERT INTO snapshot_imports VALUES
            ('s1','u','created','{"uid":"u","operation_id":"s1","state":"created","snapshot":{"id":"s1"}}'),
            ('s2','v','created','{"uid":"u","operation_id":"s2","state":"created","snapshot":{"id":"s2"}}'),
            ('s3','w','pending',null), ('s4','x','cancelled',null);
        CREATE TABLE project_imports(id,uid,state,response,request_id,digest);
        INSERT INTO project_imports VALUES
            ('p','y','created','{"state":"created","operation_id":"p","project_uid":"y","request_id":"private","digest":"z"}','private','z'),
            ('q',null,'ready',null,'private','z');
        CREATE TABLE chat_requests(seq,id,revision,kind,state,body,decision,receipt,call_id);
        INSERT INTO chat_requests VALUES(1,'r',1,'plan','done',
            '{"tool":"chat_import","operation_id":"op","review_id":"v","import_approval":{"request_id":"k","draft_id":"d","review_id":"i"}}',
            '{"id":"r","decision":"approve","revision":1}',
            '{"id":"r","state":"done","revision":1,"review_id":"v","completed":[{"kind":"imported","instance":"u","snapshot_id":"s1"}]}','call');
        CREATE TABLE chat_plan_steps(request,step,body);
        INSERT INTO chat_plan_steps VALUES('r','import','{"kind":"imported","instance":"u","snapshot_id":"s1"}');
        CREATE TABLE intake_receipts(owner,request_id,draft_id,reply);
        INSERT INTO intake_receipts VALUES('0','k','d',
            '{"status":"imported","draft_id":"d","review_id":"i","instance":"u","steps":[{"action":"import","instance":"u","snapshot_id":"s1","request_id":"k"}]}');
    "#).unwrap();
    let audit = inventory(&db).unwrap();
    let status = |k: &str| {
        list(&audit, k)
            .iter()
            .map(|v| v["disposition"]["status"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        status("snapshots"),
        ["receipt_only", "reconcile", "reconcile", "closed"]
    );
    assert_eq!(status("projects"), ["receipt_only", "reconcile"]);
    assert_eq!(audit["reviews"][0]["uid"], "u");
    assert_eq!(audit["reviews"][0]["import_bound"], true);
    assert!(!audit.to_string().contains("private"));
    // Keep the good approval first. Every later approval with the same
    // operation must still prove its own intake and step.
    db.execute_batch("INSERT INTO chat_requests SELECT 2,'later',revision,kind,state,
        json_set(body,'$.import_approval.draft_id','other'),
        json_set(decision,'$.id','later'),json_set(receipt,'$.id','later'),'later-call' FROM chat_requests WHERE id='r';
        INSERT INTO chat_plan_steps SELECT 'later',step,body FROM chat_plan_steps WHERE request='r'").unwrap();
    let pair = inventory(&db).unwrap();
    assert_eq!(pair["reviews"][0]["import_bound"], true);
    assert!(approvals::approved(&pair["reviews"][1]));
    assert_ne!(pair["reviews"][1]["import_bound"], true);
    assert_eq!(
        pair["decisions"][0]["disposition"]["reason"],
        "import_receipt_mismatch"
    );
    // An approved review alone is not evidence that the correct draft ran.
    db.execute(
        "UPDATE intake_receipts SET reply=json_set(reply,'$.steps[0].instance','v')",
        [],
    )
    .unwrap();
    let changed = inventory(&db).unwrap();
    assert_ne!(changed["reviews"][0]["import_bound"], true);
    assert_eq!(
        changed["decisions"][0]["disposition"]["reason"],
        "import_receipt_mismatch"
    );
}

#[test]
fn partial_steps_and_unconfirmed_receipts_never_close_the_operation() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"
        CREATE TABLE dispatch_call_items(source_id,item,protocol,op_kind,operation_id,call_id,api_ref,question_id);
        INSERT INTO dispatch_call_items VALUES('source',1,2,'staffing','op','call',NULL,NULL);
        CREATE TABLE chat_requests(seq,id,revision,kind,state,body,decision,receipt,call_id);
        CREATE TABLE chat_plan_steps(request,step,body);
        INSERT INTO chat_requests VALUES(1,'r',1,'plan','done',
            '{"tool":"chat_staffing","operation_id":"op","review_id":"v"}',
            '{"id":"r","decision":"approve","revision":1}',
            '{"id":"r","state":"done","revision":1,"review_id":"v","confirmed":true,"completed":[{"kind":"created","name":"private"}]}','call');
        INSERT INTO chat_plan_steps VALUES('r','one','{"name":"private","kind":"created"}');
        INSERT INTO chat_plan_steps VALUES('r','manager_result','{"name":"private"}');
        INSERT INTO chat_requests VALUES(2,'legacy',1,'plan','cancelled','{}',NULL,NULL,NULL);
        INSERT INTO chat_plan_steps VALUES('legacy','a','{"kind":"created","name":"private"}');
    "#).unwrap();
    let inspect = || {
        let audit = inventory(&db).unwrap();
        assert!(!audit.to_string().contains("private"));
        assert_eq!(
            audit["without_operation"][0]["disposition"]["status"],
            "reconcile"
        );
        audit["decisions"][0]["disposition"]["status"].clone()
    };
    assert_eq!(inspect(), "receipt_only");
    for change in [
        "receipt=json_set(receipt,'$.id','other')",
        "receipt=json_set(receipt,'$.revision',2)",
        "receipt=json_set(receipt,'$.state','cancelled')",
        "receipt=json_set(receipt,'$.review_id','other')",
        "receipt=json_remove(receipt,'$.review_id')",
        "decision=json_set(decision,'$.id','other')",
        "decision=json_set(decision,'$.revision',2)",
        "decision=json_set(decision,'$.review_id','other')",
        "receipt=json_set(receipt,'$.confirmed',json('false'))",
        "receipt=json_set(receipt,'$.reconcile_required',json('true'))",
        "receipt=json_set(receipt,'$.unified_state','partially_completed')",
        "receipt=json_set(receipt,'$.completed[0].name','different')",
        "receipt=json_remove(receipt,'$.completed[0]')",
        "receipt=json_remove(receipt,'$.completed')",
        "state='cancelled'",
    ] {
        db.execute_batch("SAVEPOINT trial").unwrap();
        db.execute(
            &format!("UPDATE chat_requests SET {change} WHERE id='r'"),
            [],
        )
        .unwrap();
        assert_eq!(inspect(), "reconcile", "{change}");
        db.execute_batch("ROLLBACK TO trial; RELEASE trial")
            .unwrap();
    }
    db.execute(
        "DELETE FROM chat_plan_steps WHERE request='r' AND step='one'",
        [],
    )
    .unwrap();
    assert_eq!(inspect(), "reconcile");
}

#[test]
fn assignment_inventory_lists_pre_dispatch_roots_and_orphan_steps_once() {
    let mut audit = json!({"orders":[
        {"uid":"a","order_id":"one","parent":null},
        {"uid":"a","order_id":"child","parent":"one"},
        {"uid":"b","order_id":"one","parent":null}],
        "roots":[{"uid":"b","order_id":"one","source":null}],
        "reviews":[{"request":"x","operation":"op"}],
        "steps":[{"request":"missing","step":"one"},{"request":"x","step":"two"}]});
    separate(&mut audit);
    let rows = list(&audit, "without_operation");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["uid"], "b");
    assert_eq!(rows[0]["disposition"]["reason"], "no_dispatch_source");
    assert_eq!(rows[1]["uid"], "a");
    assert_eq!(rows[1]["order_id"], "one");
    assert_eq!(rows[1]["disposition"]["reason"], "no_dispatch_record");
    assert_eq!(rows[2]["request"], "missing");
    assert_eq!(rows[2]["disposition"]["status"], "reconcile");
}

#[test]
fn assignment_inventory_requires_evidence_of_a_retired_manager_revision() {
    let m =
        json!({"operation":"op","kind":"root","protocol":3,"assignment":"a","source":"s","item":1});
    let a = json!({"assignment":"a","source":"s","item":1,"revision":4,"uid":"u"});
    let s = json!({"assignment":"a","source":"s","item":1,"revision":3,"uid":"u"});
    let old = json!({"operation":"op","source":"s","item":1,"uid":"u","current":0,
        "state":"cancelled","action":"manager","receipt":1,"prior_protocol":3,
        "prior_assignment":"a","prior_uid":"u","prior_revision":2});
    let check = |t: &Value| {
        Evidence {
            mapping: Some(&m),
            assignment: Some(&a),
            slot: Some(&s),
            attempts: vec![t],
            ..Default::default()
        }
        .decision("op")
        .status
    };
    assert_eq!(check(&old), "continue_or_withdraw");
    for (field, value) in [
        ("state", json!("unknown")),
        ("state", json!("sent")),
        ("action", json!("root")),
        ("receipt", json!(0)),
        ("prior_protocol", json!(2)),
        ("prior_assignment", json!("b")),
        ("prior_uid", json!("v")),
        ("prior_revision", json!(3)),
        ("prior_revision", Value::Null),
    ] {
        let mut conflict = old.clone();
        conflict[field] = value;
        assert_eq!(check(&conflict), "reconcile", "{field}");
    }
}

#[test]
fn unmapped_workbench_keeps_active_obligations_and_checks_the_original_receipt() {
    let mut ledger = json!({"operation":"op","source":"s","uid":"u","receipt":1,
        "source_matches":true,"receipt_operation":"op","state":"waiting"});
    let check = |w: &Value, attempt: Option<&Value>, review: Option<&Value>| {
        Evidence {
            ledger: Some(w),
            attempts: attempt.into_iter().collect(),
            reviews: review.into_iter().collect(),
            ..Default::default()
        }
        .decision("op")
    };
    assert_eq!(check(&ledger, None, None).reason, "workbench_waiting");
    let sent = json!({"current":1,"state":"sent","action":"manager"});
    let pending = json!({"state":"pending"});
    let executing = json!({"state":"executing"});
    assert_eq!(check(&ledger, Some(&sent), None).reason, "unconfirmed_send");
    assert_eq!(check(&ledger, None, Some(&pending)).reason, "open_decision");
    assert_eq!(
        check(&ledger, None, Some(&executing)).reason,
        "unverified_decision"
    );
    ledger["state"] = json!("done");
    assert_eq!(
        check(&ledger, None, None).reason,
        "missing_workbench_mapping"
    );
    ledger["creates_root"] = json!(1);
    assert_eq!(check(&ledger, None, None).reason, "receipt_mismatch");
    ledger["state"] = json!("waiting");
    for field in ["source_matches", "receipt", "receipt_operation"] {
        let mut bad = ledger.clone();
        bad[field] = Value::Null;
        assert_eq!(
            check(&bad, None, None).reason,
            "receipt_mismatch",
            "{field}"
        );
    }
    let mut manager = json!({"action":"manager","current":1,"state":"completed","receipt":1,
        "attempt":"a","manager_operation":"op","manager_attempt":"a","ticket_matches":true,
        "same_assignee":1,"review_requested":1});
    ledger["state"] = json!("needs_review");
    ledger["review"] = json!("id");
    ledger["revision"] = json!(2);
    ledger["requires_confirm"] = json!(1);
    assert_eq!(check(&ledger, Some(&manager), None).reason, "open_decision");
    manager["ticket_matches"] = json!(false);
    assert_eq!(
        check(&ledger, Some(&manager), None).reason,
        "manager_receipt_mismatch"
    );
}

#[test]
fn unmapped_root_still_checks_office_project_and_assignment_approvals() {
    let mut slot = json!({"uid":"u","source":"s","item":1,"order_id":"o","same_constraints":1});
    let root = json!({"uid":"u","source":"s","item":1,"current":1,"state":"completed",
        "action":"root","order_id":"o","receipt":1,"receipt_operation":"op","receipt_uid":"u"});
    let check = |slot: &Value, assignment: Option<&Value>, review: Option<&Value>| {
        Evidence {
            slot: Some(slot),
            root: Some(&root),
            attempts: vec![&root],
            assignment,
            reviews: review.into_iter().collect(),
            ..Default::default()
        }
        .decision("op")
    };
    assert_eq!(check(&slot, None, None).reason, "missing_root_mapping");
    assert_eq!(
        check(&slot, None, Some(&json!({"uid":"other"}))).reason,
        "project_mismatch"
    );
    slot["manager_required"] = json!(1);
    assert_eq!(check(&slot, None, None).reason, "missing_manager_receipt");
    slot["manager_required"] = json!(0);
    slot["direct"] = json!(1);
    slot["assignment"] = json!("a");
    slot["revision"] = json!(1);
    let mut a = json!({"assignment":"a","uid":"u","source":"s","item":1,"revision":1});
    assert_eq!(
        check(&slot, Some(&a), None).reason,
        "direct_approval_mismatch"
    );
    a["needs_appointment"] = json!(1);
    assert_eq!(check(&slot, Some(&a), None).reason, "appointment_mismatch");
}

#[test]
fn assignment_inventory_applies_only_current_review_closures() {
    let a = json!({"assignment":"a","revision":2});
    for state in ["declined", "denied", "expired", "revoked", "cancelled"] {
        let check = |id: &str, rev: i64| {
            let review = json!({"assignment":id,"assignment_revision":rev,"state":state});
            Evidence {
                assignment: Some(&a),
                reviews: vec![&review],
                ..Default::default()
            }
            .decision("op")
            .reason
        };
        assert_eq!(check("a", 2), "decision_closed");
        assert_eq!(check("a", 1), "unissued");
        assert_eq!(check("b", 2), "unissued");
    }
}

#[test]
fn assignment_inventory_keeps_legacy_slots_across_mapping_migration() {
    for writer in [56, 57] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mailbox.sqlite3");
        Store::migrate_offline(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        previous_writer(&db, writer);
        db.execute_batch(
            r#"
            BEGIN;
            INSERT INTO dispatch_sources VALUES ('s','0','local','r','aud','session','private',1,1);
            INSERT INTO dispatch_items VALUES ('s',0,'u','private','{}');
            INSERT INTO dispatch_actions VALUES ('u','s',0,'root','op','a');
            INSERT INTO dispatch_attempts VALUES ('root','op','a','completed','{"goal":"o"}',1,1);
            INSERT INTO order_dispatch VALUES ('u','o','s',0,'hold','{}',NULL,1,1);
            COMMIT;"#,
        )
        .unwrap();
        let check = |db: &Connection| {
            let audit = inventory(db).unwrap();
            assert!(list(&audit, "operations").is_empty());
            assert!(list(&audit, "without_operation").is_empty());
            let [d] = list(&audit, "decisions") else {
                panic!("expected one legacy operation")
            };
            assert_eq!(d["operation"], "op");
            assert_eq!(d["order_id"], "o");
            assert_eq!(d["disposition"]["status"], "unlinked");
            assert_eq!(d["disposition"]["reason"], "missing_root_mapping");
            assert!(!audit.to_string().contains("private"));
            d.clone()
        };
        let before = check(&db);
        drop(db);
        Store::migrate_offline(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        assert_eq!(check(&db), before);

        // A current protocol slot requires an exact map even if an action
        // survives. Probe the projection on a deliberately incomplete copy.
        for protocol in [2, 3] {
            db.execute(
                "UPDATE dispatch_items SET constraints_json=json_object('dispatch_protocol',?)",
                [protocol],
            )
            .unwrap();
            let audit = inventory(&db).unwrap();
            assert!(audit["slots"][0]["operation"].is_null());
            assert_eq!(
                audit["without_operation"][0]["disposition"]["reason"],
                "root_without_operation"
            );
            assert_eq!(audit["decisions"][0]["disposition"]["status"], "reconcile");
        }
    }
}

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/previous_writer.rs"
));
