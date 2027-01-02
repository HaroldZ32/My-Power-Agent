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

#[test]
fn adoption_isolation_reciprocal_references_leave_both_orders_claimable() {
    let (_f, mut s) = setup();
    automatic(&mut s, "b");
    seat(&mut s, "b", "4");
    write(&mut s, "b", json!({"action":"leader","agent":"4"}));
    let ab = grant(&mut s, "a", "b");
    let ba = grant(&mut s, "b", "a");
    let source_b = seed(&mut s, &mint_random_hex(10).unwrap());
    publish(&mut s, &ab, &source_b, json!(["content"]));
    let source_a = write(
        &mut s,
        "a",
        json!({"action":"knowledge.seed","entry":{
        "kind":"contract","title":mint_random_hex(10).unwrap(),"content":mint_random_hex(10).unwrap(),
        "basis":mint_random_hex(10).unwrap(),"modules":["login"],"applies_to":"v1"}}),
    );
    write(
        &mut s,
        "a",
        json!({"action":"relation.publish","relation":ba,
        "id":source_a["id"],"revision":source_a["revision"],"fields":["content"]}),
    );

    for name in ["a", "b"] {
        write(&mut s, name, goal());
    }
    let a = list(&mut s, "a");
    let b = list(&mut s, "b");
    let first = user(&mut s, "a", binding(&a, 0, &ab, &source_b));
    let second = user(&mut s, "b", binding(&b, 0, &ba, &source_a));
    for (name, board, item) in [("a", &a, &first), ("b", &b, &second)] {
        assert_eq!(user(&mut s, name, check(board, item))["state"], "available");
        assert_eq!(list(&mut s, name), *board);
    }

    // Claim both before either finishes. No provider acceptance, extra
    // order, or transfer of the adopted projection to a host is implied.
    let left = next(&mut s, "1");
    let right = next(&mut s, "4");
    for (job, board, foreign) in [(&left, &a, &source_b), (&right, &b, &source_a)] {
        assert_eq!(job["order_id"], board["orders"][0]["id"]);
        assert_eq!(job["dependencies"], json!([]));
        let payload = job.to_string();
        for hidden in [&foreign["id"], &foreign["entry"]["content"]] {
            assert!(!payload.contains(hidden.as_str().unwrap()));
        }
    }
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn adoption_isolation_shared_revision_survives_one_cancelled_goal_and_one_revoked_link() {
    let (f, mut s) = setup();
    for project in ["b", "c", "d"] {
        automatic(&mut s, project);
    }
    let doc = seed(&mut s, &mint_random_hex(12).unwrap());
    let a = grant(&mut s, "a", "b");
    let c = grant(&mut s, "c", "b");
    let d = write(
        &mut s,
        "d",
        json!({"action":"relation.grant","provider":"b",
        "module":"login","applies_to":"v1","permissions":["contract","development"],
        "expires_ms":4102444800000_i64}),
    )["id"]
        .clone();
    for (link, field) in [(&a, "content"), (&c, "title"), (&d, "tests")] {
        publish(&mut s, link, &doc, json!([field]));
    }
    for project in ["a", "a", "c", "d"] {
        let mut order = goal();
        order["outcome"] = json!(mint_random_hex(12).unwrap());
        write(&mut s, project, order);
    }
    let left = list(&mut s, "a");
    let middle = list(&mut s, "c");
    let right = list(&mut s, "d");
    let provider = list(&mut s, "b");
    let notices = s.observe_home().unwrap();
    let first = user(&mut s, "a", binding(&left, 0, &a, &doc));
    let request = binding(&left, 1, &a, &doc);
    let second = user(&mut s, "a", request.clone());
    assert_ne!(first["id"], second["id"]);
    let mut title = binding(&middle, 0, &c, &doc);
    let mut tests = binding(&right, 0, &d, &doc);
    for (name, r) in [("c", &title), ("d", &tests)] {
        refused(&mut s, name, r.clone(), "publication_unavailable");
    }
    title["source"]["fields"] = json!(["title"]);
    tests["source"]["fields"] = json!(["tests"]);
    let third = user(&mut s, "c", title);
    let fourth = user(&mut s, "d", tests);
    let selected =
        |s: &mut Store, name: &str, board: &Value, index: usize, item: &Value, entry: Value| {
            let order = &board["orders"][index];
            assert_eq!(
                user(s, name, check(board, item)),
                json!({"state":"available","id":item["id"],
            "kind":"knowledge","order_id":order["id"],"order_version":order["version"],
            "expires_ms":4102444800000_i64,"entry":entry})
            );
        };
    let others = |s: &mut Store| {
        selected(
            s,
            "c",
            &middle,
            0,
            &third,
            json!({"title":doc["entry"]["title"]}),
        );
        selected(
            s,
            "d",
            &right,
            0,
            &fourth,
            json!({"tests":"published-test"}),
        );
        for (name, board, foreign) in [
            ("a", &left, &third),
            ("b", &provider, &second),
            ("c", &middle, &fourth),
            ("d", &right, &second),
        ] {
            refused(s, name, check(board, foreign), "publication_unavailable");
            refused(s, name, status(board, foreign), "publication_unavailable");
        }
    };
    selected(
        &mut s,
        "a",
        &left,
        0,
        &first,
        json!({"content":"public-value"}),
    );
    selected(
        &mut s,
        "a",
        &left,
        1,
        &second,
        json!({"content":"public-value"}),
    );
    others(&mut s);
    assert!(notices.take_adoption_wakes(&s).unwrap().is_empty());

    // Cancelling the work invalidates the live step immediately. Retire
    // its reference explicitly and check the second goal remains usable.
    let closed = write(
        &mut s,
        "a",
        json!({"action":"cancel","id":left["orders"][0]["id"]}),
    );
    refused(&mut s, "a", check(&left, &first), "publication_unavailable");
    let cancel = json!({"action":"relation.adoption.cancel","expected_instance":left["instance"],
        "version":closed["version"],"request_id":mint_random_hex(12).unwrap(),"id":first["id"]});
    let done = user(&mut s, "a", cancel.clone());
    assert_eq!(
        notices.take_adoption_wakes(&s).unwrap(),
        vec![address(&left, &first)]
    );
    assert_eq!(user(&mut s, "a", cancel), done);
    assert!(notices.take_adoption_wakes(&s).unwrap().is_empty());
    selected(
        &mut s,
        "a",
        &left,
        1,
        &second,
        json!({"content":"public-value"}),
    );
    others(&mut s);

    let revoke = json!({"action":"relation.revoke","expected_instance":left["instance"],
        "version":closed["version"],"request_id":mint_random_hex(12).unwrap(),"id":a});
    let removed = user(&mut s, "a", revoke.clone());
    refused(
        &mut s,
        "a",
        check(&left, &second),
        "publication_unavailable",
    );
    others(&mut s);
    assert_eq!(
        notices.take_adoption_wakes(&s).unwrap(),
        vec![address(&left, &second)]
    );
    drop(s);
    let mut s = f.open();
    let notices = s.observe_home().unwrap();
    assert_eq!(user(&mut s, "a", revoke), removed);
    assert_eq!(user(&mut s, "a", request), second);
    assert_eq!(
        user(&mut s, "a", status(&left, &first))["state"],
        "cancelled"
    );
    assert_eq!(
        user(&mut s, "a", status(&left, &second))["reason"],
        "relation_revoked"
    );
    refused(
        &mut s,
        "a",
        check(&left, &second),
        "publication_unavailable",
    );
    others(&mut s);
    assert!(notices.take_adoption_wakes(&s).unwrap().is_empty());
    let db = f.db();
    for (board, binds, cancels) in [
        (&left, 2, 1),
        (&middle, 1, 0),
        (&right, 1, 0),
        (&provider, 0, 0),
    ] {
        let counts: (i64, i64) = db
            .query_row(
                "SELECT count(*) FILTER(WHERE action='relation.adoption.bind'),
                        count(*) FILTER(WHERE action='relation.adoption.cancel')
                 FROM version_operations WHERE uid=?",
                [board["instance"].as_str().unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (binds, cancels));
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM work_runs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}
