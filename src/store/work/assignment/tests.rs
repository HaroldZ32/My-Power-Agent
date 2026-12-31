//! Opaque protocol fixtures, with real mailbox transactions and clocks passed
//! to the queue explicitly. No host or human conversation is simulated.
use super::*;
use outbox::delivery::{self, Target};

fn mailbox(path: &Path) -> (Store, Value) {
    let mut s = Store::open(path, 32, Default::default()).unwrap();
    s.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/bench"},"version":0})).unwrap();
    let home = s
        .secretary(&json!({"action":"personal.list"}))
        .unwrap()
        .value;
    let key = mint_random_hex(12).unwrap();
    s.secretary(&json!({"action":"personal.send","to":home["peer"]["address"],"fingerprint":home["model"]["fingerprint"],
        "request_id":key,"dispatch_protocol":2,"text":mint_random_hex(16).unwrap()})).unwrap();
    let t = s
        .secretary(&json!({"action":"personal.acquire","request_id":key}))
        .unwrap()
        .value;
    let req = json!({"action":"personal.tool","actor":t["to"]["id"],"request_id":key,"attempt":t["starts"],"tool":"assignment_create",
        "args":{"item":1,"goal":mint_random_hex(16).unwrap(),"intent":"execute"}});
    (s, req)
}
fn n(s: &Store, sql: &str) -> i64 {
    s.db.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn register_failure_rolls_back_the_whole_fact_and_no_wakeup_can_lose_it() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mailbox.sqlite3");
    let (mut s, req) = mailbox(&path);
    let views = s.observe_home().unwrap();
    s.db.execute_batch("CREATE TEMP TRIGGER fail BEFORE INSERT ON assignment_outbox BEGIN SELECT raise(ABORT,'fixture'); END;").unwrap();
    assert!(s.secretary(&req).is_err());
    for table in [
        "assignments",
        "assignment_revisions",
        "dispatch_sources",
        "dispatch_call_items",
        "chat_calls",
        "assignment_outbox",
    ] {
        assert_eq!(
            n(&s, &format!("SELECT count(*) FROM {table}")),
            0,
            "{table}"
        );
    }
    s.db.execute_batch("DROP TRIGGER fail;").unwrap();
    let receipt = s.secretary(&req).unwrap().value;
    assert!(views.take_assignment_wake());
    assert!(!views.take_assignment_wake());
    let node = origin(&s.db).unwrap();
    drop(s);
    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    assert_eq!(node, origin(&s.db).unwrap());
    assert_eq!(
        n(
            &s,
            "SELECT count(*) FROM assignment_outbox WHERE state='pending'"
        ),
        1
    );
    let now = now_ms();
    s.db.execute_batch("CREATE TEMP TRIGGER fail BEFORE UPDATE ON assignment_outbox WHEN new.state='done' BEGIN SELECT raise(ABORT,'fixture'); END;").unwrap();
    let retry = consume(&mut s.db, now).unwrap();
    assert_eq!(retry["due_ms"], now + 500);
    assert_eq!(
        facts::load(&s.db, receipt["assignment_ref"].as_str().unwrap())
            .unwrap()
            .revision,
        1
    );
    assert_eq!(n(&s, "SELECT failures FROM assignment_outbox"), 1);
    assert_eq!(consume(&mut s.db, now + 499).unwrap(), retry);
    s.db.execute_batch("DROP TRIGGER fail;").unwrap();
    let id = field(&receipt, "assignment_ref").unwrap();
    let key = format!("item/{id}");
    outbox::register(&s.db, id).unwrap();
    advance::backoff(&s.db, &key, 1, now, "fixture").unwrap();
    assert_eq!(n(&s, "SELECT failures FROM assignment_outbox"), 0);
    // A newer fact arriving during an advance must win over completion.
    s.db.execute_batch("CREATE TEMP TRIGGER supersede AFTER UPDATE ON assignment_outbox WHEN new.state='done' BEGIN
        UPDATE assignment_outbox SET version=version+1,state='pending',receipt=NULL WHERE dedup=new.dedup; END;").unwrap();
    consume(&mut s.db, now_ms()).unwrap();
    assert_eq!(
        n(
            &s,
            "SELECT version FROM assignment_outbox WHERE state='pending'"
        ),
        3
    );
    s.db.execute_batch("DROP TRIGGER supersede;").unwrap();
    assert!(consume(&mut s.db, now_ms()).unwrap()["due_ms"].is_null());
    let before = s.db.total_changes();
    assert!(consume(&mut s.db, now_ms()).unwrap()["due_ms"].is_null());
    assert_eq!(before, s.db.total_changes());
    for table in [
        "dispatch_items",
        "dispatch_actions",
        "assignment_plans",
        "assignment_attempts",
        "assignment_hosts",
        "order_dispatch",
    ] {
        assert_eq!(n(&s, &format!("SELECT count(*) FROM {table}")), 0);
    }
}

#[test]
fn scan_commits_its_cursor_and_children_together_excludes_later_rows_and_resumes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("inbox");
    let (mut s, mut req) = mailbox(&path);
    let session =
        s.db.query_row("SELECT session FROM chat_sessions", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap();
    for i in 1..=34 {
        req["args"]["item"] = json!(i);
        s.secretary(&req).unwrap();
    }
    s.db.execute("UPDATE assignment_outbox SET state='done'", [])
        .unwrap();
    invalidate(&s.db, Scope::Session(session.clone())).unwrap();
    invalidate(&s.db, Scope::Session(session)).unwrap();
    req["args"]["item"] = json!(35);
    s.secretary(&req).unwrap();
    s.db.execute(
        "UPDATE assignment_outbox SET due_ms=0 WHERE assignment_id IS NULL",
        [],
    )
    .unwrap();
    s.db.execute_batch("CREATE TEMP TRIGGER fail BEFORE UPDATE OF cursor ON assignment_outbox BEGIN SELECT raise(ABORT,'fixture'); END;").unwrap();
    consume(&mut s.db, 0).unwrap();
    assert_eq!(
        n(&s, "SELECT count(*) FROM assignment_outbox WHERE version=2"),
        0
    );
    assert_eq!(
        n(
            &s,
            "SELECT cursor FROM assignment_outbox WHERE assignment_id IS NULL"
        ),
        0
    );
    s.db.execute_batch("DROP TRIGGER fail;").unwrap();
    consume(&mut s.db, 500).unwrap();
    assert_eq!(
        n(
            &s,
            "SELECT cursor FROM assignment_outbox WHERE assignment_id IS NULL"
        ),
        32
    );
    assert_eq!(
        n(&s, "SELECT count(*) FROM assignment_outbox WHERE version=2"),
        32
    );
    drop(s);
    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    consume(&mut s.db, 500).unwrap();
    assert_eq!(
        n(&s, "SELECT count(*) FROM assignment_outbox WHERE version=2"),
        34
    );
    assert_eq!(n(&s,"SELECT count(*) FROM assignment_outbox WHERE assignment_id IS NULL AND cursor=34 AND state='done'"),1);
    assert_eq!(
        n(
            &s,
            "SELECT count(*) FROM assignment_outbox WHERE assignment_id IS NOT NULL AND version=1"
        ),
        1
    );
}

#[test]
fn expired_external_delivery_is_reconciled_and_late_owners_cannot_confirm_a_successor() {
    let (mut s, req) = mailbox(Path::new(":memory:"));
    let reply = s.secretary(&req).unwrap().value;
    let id = field(&reply, "assignment_ref").unwrap();
    for (kind, target) in [
        (
            "plan",
            Target::Plan {
                revision: 1,
                generation: 1,
                purpose: "plan",
            },
        ),
        (
            "notify",
            Target::Notify {
                object: id,
                event: "evt",
                version: 1,
                audience: "test",
            },
        ),
        (
            "stop",
            Target::Stop {
                attempt: "a",
                generation: 1,
                session: "s",
                host: "h",
            },
        ),
    ] {
        let tx = s.db.transaction().unwrap();
        let key = delivery::register(&tx, id, &target, 1).unwrap();
        assert_eq!(delivery::register(&tx, id, &target, 1).unwrap(), key);
        let old = delivery::claim(&tx, kind, "one", 1, 5).unwrap().unwrap();
        assert!(!old.reconcile);
        tx.commit().unwrap();
        let tx = s.db.transaction().unwrap();
        assert!(delivery::claim(&tx, kind, "two", 4, 10).unwrap().is_none());
        let new = delivery::claim(&tx, kind, "two", 5, 10).unwrap().unwrap();
        assert!(new.reconcile);
        assert_eq!(old.attempt, new.attempt);
        assert!(!delivery::confirm(&tx, &old, &json!({})).unwrap());
        tx.execute(
            "UPDATE assignment_outbox SET version=version+1 WHERE kind=? AND dedup=?",
            params![kind, key],
        )
        .unwrap();
        assert!(delivery::confirm(&tx, &new, &json!({})).unwrap());
        let successor = delivery::claim(&tx, kind, "two", 6, 12).unwrap().unwrap();
        assert!(!successor.reconcile);
        assert_ne!(new.attempt, successor.attempt);
        assert!(!delivery::confirm(&tx, &new, &json!({})).unwrap());
        assert!(delivery::confirm(&tx, &successor, &json!({})).unwrap());
        tx.commit().unwrap();
    }
}

#[test]
fn same_format_does_not_mean_forward_execution_authority() {
    let (mut s, req) = mailbox(Path::new(":memory:"));
    let reply = s.secretary(&req).unwrap().value;
    s.db.execute(
        "UPDATE assignment_outbox SET target=json_object('consumer','future')",
        [],
    )
    .unwrap();
    let n0 = s.db.total_changes();
    outbox::register(&s.db, field(&reply, "assignment_ref").unwrap()).unwrap();
    assert!(consume(&mut s.db, now_ms()).unwrap()["due_ms"].is_null());
    assert_eq!(s.db.total_changes(), n0);
    assert_eq!(n(&s,"SELECT version FROM assignment_outbox WHERE state='pending' AND target->>'consumer'='future'"),1);
}

#[test]
fn installation_belongs_to_the_local_directory_never_the_mailbox_copy() {
    use std::os::unix::fs::symlink;
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("origin");
    let (mut s, req) = mailbox(&path);
    s.secretary(&req).unwrap();
    let node = origin(&s.db).unwrap();
    drop(s);
    let copy = base.path().join("destination");
    std::fs::copy(&path, &copy).unwrap();
    let restored = Store::open(&copy, 32, Default::default()).unwrap();
    assert_ne!(origin(&restored.db).unwrap(), node);
    let alias = base.path().join("alias");
    symlink(
        base.path().join("origin.installation"),
        base.path().join("alias.installation"),
    )
    .unwrap();
    assert!(Store::open(&alias, 32, Default::default()).is_err());
}
