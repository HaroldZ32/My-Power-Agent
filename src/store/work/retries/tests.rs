use super::*;
use std::sync::{Arc, Barrier};

fn attempt(step: &'static str, input: u8, method: u8) -> Attempt<'static> {
    Attempt {
        uid: "instance",
        root: "root",
        step,
        original_requirement: None,
        input: fingerprint(json!(input)),
        method: fingerprint(json!(method)),
    }
}

fn open(path: &std::path::Path) -> Connection {
    Store::open(path, 16, Default::default()).unwrap().db
}

fn start(db: &Connection, step: &str, run: &str) {
    db.execute("INSERT INTO order_attempts(run,uid,order_id,round,owner,identity,input_version,state,started_ms)
        VALUES(?,'instance',?,1,'61','actor',1,'claimed',1)",params![run,step]).unwrap();
}

fn unsent(db: &Connection, a: &Attempt<'_>) -> Option<&'static str> {
    let tx = db.unchecked_transaction().unwrap();
    let run = mint_random_hex(12).unwrap();
    start(&tx, a.step, &run);
    if let Some(reason) = a.reserve(&tx, &run, None).unwrap() {
        return Some(reason);
    }
    settle(&tx, &run, Outcome::Unsent).unwrap();
    crate::store::dispatch::end(&tx, &run, "interrupted").unwrap();
    tx.commit().unwrap();
    None
}

fn extras(db: &Connection) -> i64 {
    db.query_row(
        "SELECT count(*) FROM work_retry_attempts WHERE predecessor IS NOT NULL",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn retry_method_input_and_tree_exhaustion_survive_reopen_and_returning_to_an_old_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("box");
    let db = open(&path);
    for _ in 0..2 {
        assert_eq!(unsent(&db, &attempt("child", 1, 1)), None);
    }
    assert_eq!(extras(&db), 1);
    assert_eq!(
        unsent(&db, &attempt("child", 1, 1)),
        Some("retry_method_exhausted")
    );
    for method in [2, 3] {
        assert_eq!(unsent(&db, &attempt("child", 1, method)), None);
    }
    assert_eq!(extras(&db), 3);
    assert_eq!(
        unsent(&db, &attempt("child", 1, 4)),
        Some("retry_input_exhausted")
    );
    assert_eq!(unsent(&db, &attempt("child", 2, 1)), None);
    drop(db);
    let db = open(&path);
    assert_eq!(
        unsent(&db, &attempt("child", 1, 4)),
        Some("retry_input_exhausted")
    );
    assert_eq!(extras(&db), 3);
    for method in [2, 3, 4] {
        assert_eq!(unsent(&db, &attempt("child", 2, method)), None);
    }
    assert_eq!(extras(&db), 6);
    assert_eq!(unsent(&db, &attempt("child", 3, 1)), None);
    assert_eq!(
        unsent(&db, &attempt("child", 3, 2)),
        Some("retry_total_exhausted")
    );
    assert_eq!(unsent(&db, &attempt("other", 3, 1)), None);
    assert_eq!(
        unsent(&db, &attempt("other", 3, 2)),
        Some("retry_total_exhausted")
    );
    assert_eq!(extras(&db), 6);
}

#[test]
fn retry_final_slot_is_shared_by_parallel_steps_and_survives_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("box");
    let db = open(&path);
    for method in 1..=4 {
        assert_eq!(unsent(&db, &attempt("a", 1, method)), None);
    }
    for method in 1..=3 {
        assert_eq!(unsent(&db, &attempt("b", 1, method)), None);
    }
    for step in ["c", "d"] {
        assert_eq!(unsent(&db, &attempt(step, 1, 1)), None);
    }
    assert_eq!(extras(&db), 5);
    {
        let tx = db.unchecked_transaction().unwrap();
        start(&tx, "c", "lost");
        assert_eq!(attempt("c", 1, 2).reserve(&tx, "lost", None).unwrap(), None);
    }
    assert_eq!(extras(&db), 5);
    drop(db);
    let gate = Arc::new(Barrier::new(2));
    let workers = ["c", "d"].map(|step| {
        let gate = gate.clone();
        let mut db = open(&path);
        std::thread::spawn(move || {
            gate.wait();
            let tx = db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            start(&tx, step, step);
            let result = attempt(step, 1, 2).reserve(&tx, step, None).unwrap();
            if result.is_none() {
                tx.commit().unwrap();
            }
            result
        })
    });
    let mut out = workers.map(|w| w.join().unwrap());
    out.sort();
    assert_eq!(out, [None, Some("retry_total_exhausted")]);
    assert_eq!(extras(&open(&path)), 6);
}

#[test]
fn retry_reservations_hold_unknown_costs_and_settle_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("box");
    let db = open(&path);
    for step in ["a", "b", "c", "d"] {
        assert_eq!(unsent(&db, &attempt(step, 1, 1)), None);
    }
    db.execute(
        "INSERT INTO work_retry_limits VALUES('instance','root','CNY',100,1,'cap',1)",
        [],
    )
    .unwrap();
    let tx = db.unchecked_transaction().unwrap();
    let a = attempt("a", 1, 2);
    start(&tx, "a", "run");
    assert_eq!(
        a.reserve(&tx, "run", None).unwrap(),
        Some("retry_cost_unknown")
    );
    assert_eq!(a.reserve(&tx, "run", Some(75)).unwrap(), None);
    assert_eq!(a.reserve(&tx, "run", Some(75)).unwrap(), None);
    assert!(a.reserve(&tx, "run", Some(80)).is_err());
    tx.commit().unwrap();
    drop(db);
    let db = open(&path);
    let tx = db.unchecked_transaction().unwrap();
    let b = attempt("b", 1, 2);
    start(&tx, "b", "other");
    assert_eq!(
        b.reserve(&tx, "other", Some(50)).unwrap(),
        Some("retry_cost_exhausted")
    );
    settle(&tx, "run", Outcome::Finished(Some(20))).unwrap();
    settle(&tx, "run", Outcome::Finished(Some(20))).unwrap();
    assert!(settle(&tx, "run", Outcome::Finished(Some(21))).is_err());
    assert_eq!(b.reserve(&tx, "other", Some(70)).unwrap(), None);
    settle(&tx, "other", Outcome::Unknown).unwrap();
    let c = attempt("c", 1, 2);
    start(&tx, "c", "last");
    assert_eq!(
        c.reserve(&tx, "last", Some(11)).unwrap(),
        Some("retry_cost_exhausted")
    );
    assert_eq!(c.reserve(&tx, "last", Some(10)).unwrap(), None);
    settle(&tx, "last", Outcome::Unsent).unwrap();
    assert_eq!(attempt("d", 1, 2).check(&tx, Some(10)).unwrap(), None);
    assert_eq!(extras(&tx), 3);
}

#[test]
fn retry_unsent_waiting_and_reassignment_preserve_the_same_method_stop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("box");
    let db = open(&path);
    let original = attempt("child", 1, 1);
    assert_eq!(unsent(&db, &original), None);
    let tx = db.unchecked_transaction().unwrap();
    let run = mint_random_hex(16).unwrap();
    start(&tx, "child", &run);
    assert_eq!(original.reserve(&tx, &run, None).unwrap(), None);
    settle(&tx, &run, Outcome::Unsent).unwrap();
    crate::store::dispatch::end(&tx, &run, "waiting").unwrap();
    tx.commit().unwrap();
    assert_eq!(unsent(&db, &original), Some("retry_method_exhausted"));
    assert_eq!(unsent(&db, &attempt("child", 1, 2)), None);
    drop(db);
    let db = open(&path);
    assert_eq!(extras(&db), 2);
}

#[test]
fn retry_snapshot_distinguishes_both_merge_base_and_project_baseline_by_content() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir.path().join("mailbox.sqlite3"));
    let id = mint_random_hex(8).unwrap();
    let order: Order = decode(
        json!({"id":id,"issuer":"1","owner":"2","owner_verified":true,
        "parent":"root","outcome":id,"scope":id,"acceptance":id,"depends_on":[],
        "hold":false,"approval":false,"state":"READY","note":"",
        "snapshot_blockers":[],"version":7,"verification_blocked":false})
        .to_string(),
    )
    .unwrap();
    let insert = |root: &str| {
        let snapshot = crate::snapshot::Snapshot {
            id: mint_random_hex(12).unwrap(),
            uid: "instance".into(),
            root: root.into(),
            format: crate::snapshot::FORMAT.into(),
            parents: vec![],
            purpose: "baseline".into(),
            source: Default::default(),
            created_ms: 10,
        };
        db.execute(
            "INSERT INTO snapshot_operations VALUES(?1,'instance',?1,'{}',?2,'available',10)",
            params![snapshot.id, serde_json::to_string(&snapshot).unwrap()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO snapshots(id,uid,format,root,parents,purpose,source,created_ms)
             VALUES(?1,'instance',?2,?3,'[]','baseline',json(?4),10)",
            params![
                snapshot.id,
                snapshot.format,
                root,
                serde_json::to_string(&snapshot.source).unwrap()
            ],
        )
        .unwrap();
        snapshot.id
    };
    let original = mint_random_hex(32).unwrap();
    let a = insert(&original);
    let copy = insert(&original);
    let b = insert(&mint_random_hex(32).unwrap());
    let key = |base: &str, baseline: &str| {
        Attempt::from_job(
            &db,
            &order,
            "instance",
            &json!({"snapshot":{"input":a,"base":base,"baseline":baseline}}),
        )
        .unwrap()
        .input
    };
    assert_eq!(key(&a, &a), key(&copy, &copy));
    assert_ne!(key(&a, &a), key(&a, &b));
    assert_ne!(key(&a, &a), key(&b, &a));
}

#[test]
fn retry_handover_commit_keeps_input_across_assignee_and_branch_changes() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir.path().join("mailbox.sqlite3"));
    let id = mint_random_hex(8).unwrap();
    let commit = mint_random_hex(20).unwrap();
    let mut order: Order = decode(
        json!({"id":id,"issuer":"1","owner":"2","owner_verified":true,
        "parent":"root","outcome":id,"scope":id,"acceptance":id,"depends_on":[],
        "hold":false,"approval":false,"state":"READY","note":"","commit":commit,
        "snapshot_blockers":[],"version":7,"verification_blocked":false})
        .to_string(),
    )
    .unwrap();
    let key = |o: &Order| {
        Attempt::from_job(
            &db,
            o,
            "test",
            &json!({"git_input":{"tree":mint_random_hex(20).unwrap()}}),
        )
        .unwrap()
        .input
    };
    let first = key(&order);
    order.handover = Some(json!({"commit":order.commit.take()}));
    order.owner = "3".into();
    order.version += 1;
    assert_eq!(first, key(&order));
    order.input_baseline = Some(mint_random_hex(16).unwrap());
    assert_ne!(first, key(&order));
}
