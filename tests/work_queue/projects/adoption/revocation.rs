//! Ordered mailbox transactions. Hold the wakeup until after the next read
//! to exercise the observation gap without a wall-clock timing assumption.
use super::*;

fn status(board: &Value, receipt: &Value) -> Value {
    json!({"action":"relation.adoption.status","expected_instance":board["instance"],"id":receipt["id"]})
}

fn address(board: &Value, receipt: &Value) -> (String, String) {
    (
        board["instance"].as_str().unwrap().into(),
        receipt["id"].as_str().unwrap().into(),
    )
}

#[test]
fn adoption_invalidation_stops_at_the_direct_consumer() {
    let (_f, mut s) = setup();
    automatic(&mut s, "b");
    automatic(&mut s, "c");
    let upstream = grant(&mut s, "a", "b");
    let downstream = grant(&mut s, "c", "a");
    let origin = seed(&mut s, "origin");
    publish(&mut s, &upstream, &origin, json!(["content"]));
    let local = write(
        &mut s,
        "a",
        json!({"action":"knowledge.seed","entry":{
        "kind":"contract","title":"local","content":"independent","basis":"local-basis",
        "modules":["login"],"applies_to":"v1"}}),
    );
    write(
        &mut s,
        "a",
        json!({"action":"relation.publish","relation":downstream,
        "id":local["id"],"revision":local["revision"],"fields":["content"]}),
    );
    for project in ["a", "c"] {
        write(&mut s, project, goal());
    }
    let a = list(&mut s, "a");
    let c = list(&mut s, "c");
    let first = user(&mut s, "a", binding(&a, 0, &upstream, &origin));
    let next = user(&mut s, "c", binding(&c, 0, &downstream, &local));
    let notices = s.observe_home().unwrap();
    write(
        &mut s,
        "b",
        json!({"action":"knowledge.flag","id":origin["id"],
        "revision":origin["revision"],"note":"opaque"}),
    );
    assert_eq!(
        notices.take_adoption_wakes(&s).unwrap(),
        vec![address(&a, &first)]
    );
    refused(&mut s, "c", status(&c, &first), "publication_unavailable");
    refused(&mut s, "c", check(&c, &first), "publication_unavailable");
    assert_eq!(user(&mut s, "c", status(&c, &next))["state"], "recorded");
    assert_eq!(
        user(&mut s, "c", check(&c, &next))["entry"],
        json!({"content":"independent"})
    );
    // Only a separate decision by A on its own publication reaches C.
    write(
        &mut s,
        "a",
        json!({"action":"knowledge.flag","id":local["id"],
        "revision":local["revision"],"note":"local-only"}),
    );
    assert_eq!(
        notices.take_adoption_wakes(&s).unwrap(),
        vec![address(&c, &next)]
    );
    assert_eq!(
        user(&mut s, "c", status(&c, &next))["reason"],
        "revision_inactive"
    );
}

#[test]
fn adoption_revocation_cannot_be_overtaken_or_forwarded() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    automatic(&mut s, "c");
    let a = grant(&mut s, "a", "b");
    let c = grant(&mut s, "c", "b");
    let doc = seed(&mut s, "provider-title");
    for (consumer, link) in [("a", &a), ("c", &c)] {
        publish(&mut s, link, &doc, json!(["content"]));
        write(&mut s, consumer, goal());
    }
    let left = list(&mut s, "a");
    let right = list(&mut s, "c");
    let notices = s.observe_home().unwrap();
    let first = user(&mut s, "a", binding(&left, 0, &a, &doc));
    let other = user(&mut s, "c", binding(&right, 0, &c, &doc));
    let query = status(&left, &first);
    let initial = user(&mut s, "a", query.clone());
    assert_eq!(
        initial,
        json!({"id":first["id"],"order_id":left["orders"][0]["id"],
        "order_version":left["orders"][0]["version"],"expires_ms":4102444800000_i64,
        "state":"recorded","reason":null})
    );
    refused(
        &mut s,
        "c",
        status(&right, &first),
        "publication_unavailable",
    );
    let mut forged = query.clone();
    forged["provider"] = json!("b");
    refused(&mut s, "a", forged, "invalid_version_evidence");
    assert!(notices.take_adoption_wakes(&s).unwrap().is_empty());

    let revoke = json!({"action":"relation.revoke","version":left["version"],
        "request_id":"remove-a","id":a});
    // Abort after invalidation but before committing the business receipt.
    let db = f.db();
    db.execute_batch(
        "CREATE TRIGGER fail_link_receipt BEFORE INSERT ON work_log
        WHEN NEW.request_id='remove-a' BEGIN SELECT RAISE(ABORT,'fixture'); END;",
    )
    .unwrap();
    let failed = s.execute_control(ControlCommand::Work(W::User {
        project: "a".into(),
        request: revoke.clone(),
    }));
    assert!(failed.is_err());
    db.execute_batch("DROP TRIGGER fail_link_receipt").unwrap();
    assert!(notices.take_adoption_wakes(&s).unwrap().is_empty());
    assert_eq!(user(&mut s, "a", query.clone()), initial);
    assert_eq!(
        user(&mut s, "a", check(&left, &first))["state"],
        "available"
    );

    let revoked = user(&mut s, "a", revoke.clone());
    refused(&mut s, "a", check(&left, &first), "publication_unavailable");
    let mut withdrawn = initial.clone();
    withdrawn["state"] = json!("needs_review");
    withdrawn["reason"] = json!("relation_revoked");
    assert_eq!(user(&mut s, "a", query.clone()), withdrawn);
    assert_eq!(
        notices.take_adoption_wakes(&s).unwrap(),
        vec![address(&left, &first)]
    );
    assert_eq!(user(&mut s, "a", revoke), revoked);
    assert!(notices.take_adoption_wakes(&s).unwrap().is_empty());
    assert_eq!(
        user(&mut s, "c", check(&right, &other))["state"],
        "available"
    );
    drop(s);
    let mut s = f.open();
    assert_eq!(user(&mut s, "a", query.clone()), withdrawn);
    refused(&mut s, "a", check(&left, &first), "publication_unavailable");
    assert_eq!(
        user(&mut s, "c", check(&right, &other))["state"],
        "available"
    );
    s.execute_control(ControlCommand::DeleteProject {
        project_name: "a".into(),
        force: true,
    })
    .unwrap();
    automatic(&mut s, "a");
    refused(&mut s, "a", query, "stale_project_instance");
    let replacement = list(&mut s, "a");
    refused(
        &mut s,
        "a",
        status(&replacement, &first),
        "publication_unavailable",
    );
}

#[test]
fn adoption_expiry_and_revision_notices_are_scoped_to_a_single_use() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let current = seed(&mut s, "one");
    let other = seed(&mut s, "two");
    for doc in [&current, &other] {
        publish(&mut s, &link, doc, json!(["content"]));
    }
    write(&mut s, "a", goal());
    let board = list(&mut s, "a");
    let mut notices = s.observe_home().unwrap();
    let one = user(&mut s, "a", binding(&board, 0, &link, &current));
    let cancelled = user(&mut s, "a", binding(&board, 0, &link, &current));
    let two = user(&mut s, "a", binding(&board, 0, &link, &other));
    assert!(notices.finish(None).is_none());
    user(
        &mut s,
        "a",
        json!({"action":"relation.adoption.cancel","version":board["version"],
        "request_id":"cancel","expected_instance":board["instance"],"id":cancelled["id"]}),
    );
    assert!(notices.finish(None).is_none());
    assert_eq!(
        notices.take_adoption_wakes(&s).unwrap(),
        vec![address(&board, &cancelled)]
    );
    write(
        &mut s,
        "b",
        json!({"action":"knowledge.flag","id":current["id"],"revision":1,"note":"opaque"}),
    );
    assert_eq!(
        notices.take_adoption_wakes(&s).unwrap(),
        vec![address(&board, &one)]
    );
    assert_eq!(
        user(&mut s, "a", status(&board, &one))["reason"],
        "revision_inactive"
    );
    assert_eq!(
        user(&mut s, "a", status(&board, &cancelled))["state"],
        "cancelled"
    );
    assert_eq!(user(&mut s, "a", check(&board, &two))["state"], "available");
    // Advance only this fixture's stored adoption deadline. No writer event
    // reaches the daemon and the source and its other grants remain intact.
    f.db()
        .execute(
            "UPDATE publication_adoptions SET created_ms=1,expires_ms=2 WHERE id=?",
            [two["id"].as_str().unwrap()],
        )
        .unwrap();
    assert!(notices.take_adoption_wakes(&s).unwrap().is_empty());
    assert_eq!(user(&mut s, "a", status(&board, &two))["reason"], "expired");
    refused(&mut s, "a", check(&board, &two), "publication_unavailable");
    assert_eq!(list(&mut s, "a"), board);
}
