use super::*;
use Action::{Manager, Root};

fn fixture() -> Connection {
    fixture_at(Path::new(":memory:"))
}

fn fixture_at(path: &Path) -> Connection {
    let mut db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
        CREATE TABLE mpa_format(slot INTEGER PRIMARY KEY,min_writer INTEGER);
        INSERT INTO mpa_format VALUES(1,55);
        CREATE TABLE project_instances(uid TEXT PRIMARY KEY);
        INSERT INTO project_instances VALUES('a'),('b');",
    )
    .unwrap();
    database::dispatch::initialize(&mut db).unwrap();
    db
}

fn request() -> Source<'static> {
    Source {
        issuer: "0",
        device: "phone",
        request: "msg-1",
        audience: "secretary-1",
        session: "s",
        original: "A project and B project, one version each",
    }
}

fn single(db: &Connection) -> String {
    let id = request().record(db).unwrap();
    first(&id)
        .freeze(db, "A project", &json!({"paths":["src"]}))
        .unwrap();
    seal(db, &id).unwrap();
    id
}

fn first(source: &str) -> Item<'_> {
    Item {
        uid: "a",
        source,
        slot: 0,
    }
}

#[test]
fn v02_v03_device_replay_requires_same_audience_and_original_frozen_items() {
    let mut db = fixture();
    assert_eq!(
        request().record(&db).unwrap_err().code(),
        "dispatch_requires_transaction"
    );
    let tx = db.transaction().unwrap();
    let source = request();
    let id = source.record(&tx).unwrap();
    assert_eq!(source.record(&tx).unwrap(), id);
    for changed in [
        Source {
            device: "laptop",
            ..source
        },
        Source {
            request: "msg-2",
            ..source
        },
        Source {
            issuer: "other",
            ..source
        },
    ] {
        assert_ne!(changed.record(&tx).unwrap(), id);
    }
    for changed in [
        Source {
            original: "B only",
            ..source
        },
        Source {
            audience: "secretary-2",
            ..source
        },
        Source {
            session: "new",
            ..source
        },
    ] {
        assert_eq!(
            changed.record(&tx).unwrap_err().code(),
            "dispatch_source_changed"
        );
    }
    let one = first(&id);
    let two = Item {
        uid: "b",
        slot: 1,
        ..one
    };
    assert!(one.freeze(&tx, "invented", &json!({})).is_err());
    one.freeze(&tx, "A project", &json!({"paths":["src"]}))
        .unwrap();
    assert!(one.reserve(&tx, Manager, "one", "try").is_err());
    two.freeze(&tx, "B project", &json!({"after":[0]})).unwrap();
    seal(&tx, &id).unwrap();
    one.freeze(&tx, "A project", &json!({"paths":["src"]}))
        .unwrap();
    assert!(one
        .freeze(&tx, "A project", &json!({"paths":["src","docs"]}))
        .is_err());
    assert!(Item {
        uid: "recreated",
        ..one
    }
    .freeze(&tx, "A project", &json!({"paths":["src"]}))
    .is_err());
    assert!(Item { slot: 2, ..one }
        .freeze(&tx, "A project", &json!({}))
        .is_err());
    assert_eq!(items(&tx, &id).unwrap().len(), 2);
    for (item, op) in [(one, "plan-1"), (two, "plan-2")] {
        assert_eq!(item.reserve(&tx, Manager, op, op).unwrap(), None);
        assert_eq!(
            by_attempt(&tx, Manager, op).unwrap().unwrap().slot,
            item.slot
        );
    }
    tx.commit().unwrap();
}

#[test]
fn v01_v22_manager_send_fence_and_root_are_separate_durable_actions() {
    let mut db = fixture();
    let tx = db.transaction().unwrap();
    let id = single(&tx);
    let item = first(&id);
    item.reserve(&tx, Manager, "delegate", "m1").unwrap();
    item.unsent(&tx, Manager, "m1").unwrap();
    item.retry(&tx, Manager, "m1", "m2").unwrap();
    assert!(item.sent(&tx, Manager, "m1").is_err());
    item.sent(&tx, Manager, "m2").unwrap();
    tx.commit().unwrap();
    let tx = db.transaction().unwrap();
    assert!(item.sent(&tx, Manager, "m2").is_err());
    item.unknown(&tx, Manager, "m2").unwrap();
    assert!(item.retry(&tx, Manager, "m2", "m3").is_err());
    assert!(item.unsent(&tx, Manager, "m2").is_err());
    let replay = item
        .reserve(&tx, Manager, "new-plan", "other")
        .unwrap()
        .unwrap();
    assert_eq!(replay.state, "unknown");
    assert_eq!(replay.attempt, "m2");
    let result = json!({"route":"leader"});
    item.record_reply(&tx, Manager, "m2", &result).unwrap();
    item.complete(&tx, Manager, "m2", &result).unwrap();
    assert!(item
        .record_reply(&tx, Manager, "m2", &json!({"route":"other"}))
        .is_err());
    tx.commit().unwrap();
    // Losing a root transaction must neither re-open the sent action nor
    // leave an orphan order link, receipt or outbox row.
    let event = OrderEvent {
        uid: "a",
        order_id: "wo",
        kind: "submitted",
        object: "delivery",
        version: 1,
        audience: "secretary-1",
    };
    let receipt = json!({"goal":"wo"});
    for rollback in [true, false] {
        let tx = db.transaction().unwrap();
        assert!(item.reserve(&tx, Root, "create", "r1").unwrap().is_none());
        item.complete(&tx, Root, "r1", &receipt).unwrap();
        assert!(event.enqueue(&tx).unwrap());
        if rollback {
            tx.rollback().unwrap()
        } else {
            tx.commit().unwrap()
        }
    }
    let tx = db.transaction().unwrap();
    for (action, expected) in [(Manager, result), (Root, receipt)] {
        let saved = item
            .reserve(&tx, action, "replay", "late")
            .unwrap()
            .unwrap();
        assert_eq!(saved.receipt, Some(expected));
        assert_eq!(saved.state, "completed");
    }
    assert!(!event.enqueue(&tx).unwrap());
    assert_eq!(
        tx.query_row(
            "SELECT count(*) FROM order_dispatch WHERE source=? AND slot=0 AND order_id='wo'",
            [id],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    tx.commit().unwrap();
}

#[test]
fn v03_cancelled_result_is_a_receipt_only_and_recreated_project_has_no_authority() {
    let mut db = fixture();
    let tx = db.transaction().unwrap();
    let id = single(&tx);
    let item = first(&id);
    item.reserve(&tx, Manager, "op", "attempt").unwrap();
    item.sent(&tx, Manager, "attempt").unwrap();
    item.cancel(&tx, Manager, "attempt").unwrap();
    let late = json!({"route":"leader"});
    item.record_reply(&tx, Manager, "attempt", &late).unwrap();
    assert!(item.complete(&tx, Manager, "attempt", &late).is_err());
    assert_eq!(
        item.lookup(&tx, Manager).unwrap().unwrap().state,
        "cancelled"
    );
    tx.execute("UPDATE project_instances SET uid='new' WHERE uid='a'", [])
        .unwrap();
    assert!(item.reserve(&tx, Root, "root", "r").is_err());
    assert!(Item { uid: "new", ..item }
        .reserve(&tx, Root, "root", "r")
        .is_err());
    tx.commit().unwrap();
}

#[test]
fn v17_v19_outbox_deduplicates_object_versions_for_each_recipient() {
    let mut db = fixture();
    let tx = db.transaction().unwrap();
    let first = OrderEvent {
        uid: "a",
        order_id: "wo",
        kind: "question",
        object: "q1",
        version: 1,
        audience: "s1",
    };
    for event in [
        first,
        OrderEvent {
            object: "q2",
            ..first
        },
        OrderEvent {
            version: 2,
            ..first
        },
        OrderEvent {
            audience: "s2",
            ..first
        },
    ] {
        assert!(event.enqueue(&tx).unwrap());
        assert!(!event.enqueue(&tx).unwrap());
    }
    tx.commit().unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM order_events WHERE state='pending'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        4
    );
}

#[test]
fn v20_claims_are_fenced_and_a_heartbeat_is_not_a_checkpoint() {
    let mut db = fixture();
    let tx = db.transaction().unwrap();
    let claim = Claim {
        run: "run-1",
        uid: "a",
        order_id: "wo",
        round: 1,
        owner: "leader",
        identity: "leader-1",
        input_version: 2,
    };
    claim.begin(&tx).unwrap();
    let replacement = Claim {
        run: "run-2",
        ..claim
    };
    assert_eq!(
        replacement.begin(&tx).unwrap_err().code(),
        "order_already_claimed"
    );
    observe(&tx, "run-1", Observation::Sending).unwrap();
    assert!(observe(&tx, "run-1", Observation::Sending).is_err());
    observe(&tx, "run-1", Observation::Connected).unwrap();
    observe(&tx, "run-1", Observation::Heartbeat).unwrap();
    assert_eq!(
        tx.query_row("SELECT progress_ms FROM order_attempts", [], |r| r
            .get::<_, Option<i64>>(0))
            .unwrap(),
        None
    );
    observe(&tx, "run-1", Observation::Progress("unit-tests")).unwrap();
    tx.execute("UPDATE order_attempts SET progress_ms=1", [])
        .unwrap();
    observe(&tx, "run-1", Observation::Progress("unit-tests")).unwrap();
    assert_eq!(
        tx.query_row("SELECT progress_ms FROM order_attempts", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    end(&tx, "run-1", "interrupted").unwrap();
    replacement.begin(&tx).unwrap();
    assert!(observe(&tx, "run-1", Observation::Progress("late")).is_err());
    assert!(end(&tx, "run-1", "completed").is_err());
    observe(&tx, "run-2", Observation::Waiting("dependency")).unwrap();
    tx.commit().unwrap();
}

#[test]
fn v22_invalid_root_receipt_cannot_leave_a_completed_action() {
    let mut db = fixture();
    let tx = db.transaction().unwrap();
    let source = single(&tx);
    let item = first(&source);
    item.reserve(&tx, Root, "op", "try").unwrap();
    assert!(item
        .complete(&tx, Root, "try", &json!({"id":"no goal"}))
        .is_err());
    assert_eq!(item.lookup(&tx, Root).unwrap().unwrap().state, "reserved");
    item.complete(&tx, Root, "try", &json!({"goal":"wo"}))
        .unwrap();
    tx.commit().unwrap();
}

#[test]
fn v21_checkpoint_cycle_after_restart_does_not_resume_dependency_wait() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("attempt.db");
    let mut db = fixture_at(&path);
    let tx = db.transaction().unwrap();
    let claim = Claim {
        run: "original",
        uid: "a",
        order_id: "wo",
        round: 1,
        owner: "leader",
        identity: "i1",
        input_version: 1,
    };
    claim.begin(&tx).unwrap();
    for key in ["A", "B"] {
        observe(&tx, "original", Observation::Progress(key)).unwrap();
    }
    observe(&tx, "original", Observation::Waiting("dependency")).unwrap();
    tx.execute("UPDATE order_attempts SET progress_ms=1", [])
        .unwrap();
    tx.commit().unwrap();
    drop(db);

    let mut db = Connection::open(path).unwrap();
    let tx = db.transaction().unwrap();
    let status = || {
        tx.query_row(
        "SELECT checkpoint,progress_ms,state,waiting_for FROM order_attempts WHERE run='original'",
        [],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?))
    ).unwrap()
    };
    for key in ["B", "A", "B", "A"] {
        observe(&tx, "original", Observation::Progress(key)).unwrap();
        assert_eq!(
            status(),
            ("B".into(), 1, "waiting".into(), Some("dependency".into()))
        );
    }
    observe(&tx, "original", Observation::Progress("C")).unwrap();
    let (last, progress, state, waiting) = status();
    assert_eq!(last, "C");
    assert!(progress > 1);
    assert_eq!(state, "running");
    assert_eq!(waiting, None);
    end(&tx, "original", "completed").unwrap();
    assert!(observe(&tx, "original", Observation::Progress("A")).is_err());
    Claim {
        run: "next",
        round: 2,
        ..claim
    }
    .begin(&tx)
    .unwrap();
    observe(&tx, "next", Observation::Progress("A")).unwrap();
    assert_eq!(
        tx.query_row("SELECT count(*) FROM order_checkpoints", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        4
    );
    tx.commit().unwrap();
}
