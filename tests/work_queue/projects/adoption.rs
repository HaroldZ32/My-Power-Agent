use super::*;
#[path = "adoption/chain.rs"]
mod chain;
#[path = "adoption/natural_expiry.rs"]
mod natural_expiry;
#[path = "adoption/revocation.rs"]
mod revocation;

fn seed(s: &mut Store, title: &str) -> Value {
    write(
        s,
        "b",
        json!({"action":"knowledge.seed","entry":{
            "kind":"contract","title":title,"content":"public-value","tests":"published-test",
            "basis":"private-basis","source":"private-source","modules":["login"],"applies_to":"v1"
        }}),
    )
}

fn publish(s: &mut Store, link: &Value, doc: &Value, fields: Value) {
    write(
        s,
        "b",
        json!({"action":"relation.publish","relation":link,"id":doc["id"],
        "revision":doc["revision"],"fields":fields}),
    );
}

fn catalog(board: &Value, link: &Value) -> Value {
    json!({"action":"relation.sources","expected_instance":board["instance"],
        "relation":link,"purpose":"contract"})
}

fn preview(board: &Value, order: usize, link: &Value, doc: &Value, fields: Value) -> Value {
    let step = &board["orders"][order];
    json!({"action":"relation.adoption.preview","expected_instance":board["instance"],
        "version":board["version"],"relation":link,"purpose":"contract",
        "id":doc["id"],"revision":doc["revision"],"fields":fields,
        "order_id":step["id"],"order_version":step["version"],"owner":step["owner"]})
}

fn refused(s: &mut Store, project: &str, request: Value, expected: &str) {
    let result = s.execute_control(ControlCommand::Work(W::User {
        project: project.into(),
        request,
    }));
    assert_eq!(result.unwrap_err().code(), expected);
}

#[test]
fn publication_catalog_and_step_preview_never_write_or_implicitly_adopt() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let first = seed(&mut s, "exported-title");
    let second = seed(&mut s, "second-title");
    let hidden = seed(&mut s, "not-published");
    publish(&mut s, &link, &first, json!(["title", "content"]));
    publish(&mut s, &link, &second, json!(["title"]));
    let provider = list(&mut s, "b");
    let root = write(&mut s, "a", goal());
    let mut member = child("consumer");
    member["parent"] = root["id"].clone();
    write(&mut s, "a", member.clone());
    let board = list(&mut s, "a");
    let db = f.db();
    let version = || {
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    let mut query = catalog(&board, &link);
    let all = user(&mut s, "a", query.clone());
    assert_eq!(all["source"]["consumer_instance"], board["instance"]);
    assert_eq!(all["source"]["provider_instance"], provider["instance"]);
    assert_eq!(all["source"]["module"], "login");
    assert_eq!(all["source"]["applies_to"], "v1");
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    assert!(all["items"].as_array().unwrap().contains(&json!({
        "id":first["id"],"revision":1,"fields":["title","content"]
    })));
    for private in [
        "exported-title",
        "second-title",
        "public-value",
        "private-source",
        hidden["id"].as_str().unwrap(),
    ] {
        assert!(!all.to_string().contains(private));
    }
    query["limit"] = json!(1);
    let page = user(&mut s, "a", query.clone());
    assert_eq!(page["items"], json!([all["items"][0]]));
    assert_eq!(page["next_offset"], 1);
    query["offset"] = page["next_offset"].clone();
    let page = user(&mut s, "a", query);
    assert_eq!(page["items"], json!([all["items"][1]]));
    assert!(page.get("next_offset").is_none());

    let req = preview(&board, 1, &link, &first, json!(["content"]));
    let result = s
        .execute_control(ControlCommand::Work(W::User {
            project: "a".into(),
            request: req.clone(),
        }))
        .unwrap();
    assert!(result.events.is_empty() && result.wake.is_none());
    let view = result.value;
    assert_eq!(view["state"], "preview");
    assert_eq!(view["source"], all["source"]);
    assert_eq!(
        view["publication"],
        json!({"id":first["id"],"revision":1,"fields":["content"]})
    );
    assert_eq!(view["step"]["recipient"]["agent_id"], "2");
    assert!(view["step"]["recipient"]["member_ref"].is_string());
    assert_eq!(view["step"]["order_id"], board["orders"][1]["id"]);
    assert_eq!(view["step"]["deliverable"], member["outcome"]);
    assert_eq!(view["step"]["acceptance"], member["acceptance"]);
    assert_eq!(view["entry"], json!({"content":"public-value"}));
    for excluded in [
        "exported-title",
        "published-test",
        "private-source",
        "private-basis",
    ] {
        assert!(!view.to_string().contains(excluded));
    }
    assert_eq!(user(&mut s, "a", req), view);
    assert_eq!(list(&mut s, "a"), board);
    assert_eq!(list(&mut s, "b"), provider);
    assert_eq!(version(), before);
}

#[test]
fn publication_preview_never_unions_fields_or_enumerates_hidden_projects() {
    let (_f, mut s) = setup();
    automatic(&mut s, "b");
    automatic(&mut s, "c");
    let first = grant(&mut s, "a", "b");
    let second = write(
        &mut s,
        "a",
        json!({"action":"relation.grant","provider":"b",
        "module":"login","applies_to":"v1","permissions":["contract","development"],
        "expires_ms":4102444800000_i64}),
    )["id"]
        .clone();
    let doc = seed(&mut s, "one");
    publish(&mut s, &first, &doc, json!(["content"]));
    publish(&mut s, &second, &doc, json!(["title", "tests"]));
    write(&mut s, "a", goal());
    let a = list(&mut s, "a");
    for project in ["b", "c"] {
        let board = list(&mut s, project);
        for id in [&first, &json!("unknown")] {
            refused(
                &mut s,
                project,
                catalog(&board, id),
                "publication_unavailable",
            );
        }
    }
    let mut wrong = catalog(&a, &first);
    wrong["purpose"] = json!("development");
    refused(&mut s, "a", wrong, "publication_unavailable");
    let mixed = preview(&a, 0, &first, &doc, json!(["tests", "content"]));
    assert_eq!(
        user(&mut s, "a", mixed),
        json!({"state":"missing_fields","missing_fields":["tests"]})
    );
    let mixed = preview(&a, 0, &second, &doc, json!(["content", "tests"]));
    assert_eq!(
        user(&mut s, "a", mixed),
        json!({"state":"missing_fields","missing_fields":["content"]})
    );
    let valid = preview(&a, 0, &second, &doc, json!(["tests"]));
    assert_eq!(
        user(&mut s, "a", valid.clone())["entry"],
        json!({"tests":"published-test"})
    );
    for fields in [
        json!([]),
        json!(["basis"]),
        json!(["title", "title"]),
        json!([null]),
    ] {
        refused(
            &mut s,
            "a",
            preview(&a, 0, &second, &doc, fields),
            "invalid_publication_request",
        );
    }
    for key in [
        "_device",
        "provider",
        "acceptance",
        "deliverable",
        "agent_id",
    ] {
        let mut forged = valid.clone();
        forged[key] = json!("unverified");
        refused(&mut s, "a", forged, "invalid_publication_request");
    }
    for key in ["owner", "order_id", "order_version", "version"] {
        let mut forged = valid.clone();
        forged[key] = json!("other");
        refused(&mut s, "a", forged, "adoption_step_changed");
    }
}

#[test]
fn publication_preview_rechecks_exact_revision_after_restart_and_review() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let first = seed(&mut s, "before");
    publish(&mut s, &link, &first, json!(["content"]));
    write(&mut s, "a", goal());
    let board = list(&mut s, "a");
    let req = preview(&board, 0, &link, &first, json!(["content"]));
    let read = catalog(&board, &link);
    let before = user(&mut s, "a", req.clone());
    drop(s);
    let mut s = f.open();
    assert_eq!(user(&mut s, "a", req.clone()), before);
    let second = write(
        &mut s,
        "b",
        json!({"action":"knowledge.seed","id":first["id"],
        "base":1,"entry":first["entry"]}),
    );
    refused(&mut s, "a", req.clone(), "publication_unavailable");
    assert_eq!(user(&mut s, "a", read.clone())["items"], json!([]));
    publish(&mut s, &link, &second, json!(["content"]));
    refused(&mut s, "a", req, "publication_unavailable");
    let req = preview(&board, 0, &link, &second, json!(["content"]));
    assert_eq!(user(&mut s, "a", req.clone())["publication"]["revision"], 2);
    write(
        &mut s,
        "b",
        json!({"action":"knowledge.flag","id":second["id"],"revision":2,"note":"review"}),
    );
    refused(&mut s, "a", req, "publication_unavailable");
    assert_eq!(user(&mut s, "a", read)["items"], json!([]));
}

#[test]
fn publication_preview_revocation_and_cancellation_are_consumer_scoped() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    automatic(&mut s, "c");
    let a = grant(&mut s, "a", "b");
    let c = grant(&mut s, "c", "b");
    let doc = seed(&mut s, "one");
    for (project, link) in [("a", &a), ("c", &c)] {
        publish(&mut s, link, &doc, json!(["content"]));
        write(&mut s, project, goal());
    }
    let current = |s: &mut Store, name: &str, link: &Value| {
        preview(&list(s, name), 0, link, &doc, json!(["content"]))
    };
    let original = current(&mut s, "a", &a);
    let other = current(&mut s, "c", &c);
    let first = user(&mut s, "a", original.clone());
    let second = user(&mut s, "c", other.clone());
    assert_ne!(
        first["source"]["consumer_instance"],
        second["source"]["consumer_instance"]
    );
    write(&mut s, "a", json!({"action":"leader","agent":"2"}));
    refused(&mut s, "a", original.clone(), "adoption_step_changed");
    let updated = current(&mut s, "a", &a);
    assert_eq!(
        user(&mut s, "a", updated)["step"]["recipient"]["agent_id"],
        "2"
    );
    write(
        &mut s,
        "a",
        json!({"action":"cancel","id":original["order_id"]}),
    );
    let closed = current(&mut s, "a", &a);
    refused(&mut s, "a", closed, "adoption_step_changed");
    write(&mut s, "a", json!({"action":"relation.revoke","id":a}));
    refused(&mut s, "a", original, "publication_unavailable");
    assert_eq!(user(&mut s, "c", other.clone()), second);
    s.execute_control(ControlCommand::SetProjectStatus {
        project_name: "b".into(),
        status: "paused".into(),
    })
    .unwrap();
    refused(&mut s, "c", other.clone(), "publication_unavailable");
    s.execute_control(ControlCommand::SetProjectStatus {
        project_name: "b".into(),
        status: "active".into(),
    })
    .unwrap();
    assert_eq!(user(&mut s, "c", other.clone()), second);
    // Advance only the stored expiry, without simulating elapsed wall time.
    f.db()
        .execute(
            "UPDATE project_links SET expires=1,body=json_set(body,'$.expires_ms',1) WHERE id=?",
            [c.as_str().unwrap()],
        )
        .unwrap();
    refused(&mut s, "c", other, "publication_unavailable");
}

#[test]
fn publication_preview_does_not_follow_a_reused_project_name() {
    let (_f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let doc = seed(&mut s, "first");
    publish(&mut s, &link, &doc, json!(["title"]));
    write(&mut s, "a", goal());
    let board = list(&mut s, "a");
    let old = preview(&board, 0, &link, &doc, json!(["title"]));
    assert_eq!(user(&mut s, "a", old.clone())["entry"]["title"], "first");
    let recreate = |s: &mut Store, name: &str| {
        s.execute_control(ControlCommand::DeleteProject {
            project_name: name.into(),
            force: true,
        })
        .unwrap();
        automatic(s, name);
    };
    recreate(&mut s, "b");
    let replacement = grant(&mut s, "a", "b");
    let new = seed(&mut s, "first");
    publish(&mut s, &replacement, &new, json!(["title"]));
    refused(&mut s, "a", old, "publication_unavailable");
    let mut stale = preview(&list(&mut s, "a"), 0, &replacement, &doc, json!(["title"]));
    refused(&mut s, "a", stale.clone(), "publication_unavailable");
    stale["id"] = new["id"].clone();
    assert_eq!(user(&mut s, "a", stale.clone())["entry"]["title"], "first");
    recreate(&mut s, "a");
    refused(&mut s, "a", stale, "stale_project_instance");
}

fn binding(board: &Value, index: usize, relation: &Value, doc: &Value) -> Value {
    let target = &board["orders"][index];
    json!({"action":"relation.adoption.bind","expected_instance":board["instance"],
        "request_id":mint_random_hex(12).unwrap(),"version":board["version"],
        "owner":target["owner"],"order_id":target["id"],"order_version":target["version"],
        "source":{"kind":"knowledge","relation":relation,"purpose":"contract",
            "id":doc["id"],"revision":doc["revision"],"fields":["content"]}})
}

fn check(board: &Value, receipt: &Value) -> Value {
    json!({"action":"relation.adoption.check","expected_instance":board["instance"],"id":receipt["id"]})
}

#[test]
fn publication_binding_is_explicit_idempotent_and_per_consumer() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    automatic(&mut s, "c");
    let a = grant(&mut s, "a", "b");
    let c = grant(&mut s, "c", "b");
    let doc = seed(&mut s, "private-title");
    for (name, link) in [("a", &a), ("c", &c)] {
        publish(&mut s, link, &doc, json!(["title", "content"]));
        write(&mut s, name, goal());
    }
    let left = list(&mut s, "a");
    let right = list(&mut s, "c");
    user(&mut s, "a", preview(&left, 0, &a, &doc, json!(["content"])));
    let count = || {
        f.db()
            .query_row("SELECT count(*) FROM publication_adoptions", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(count(), 0);
    let req = binding(&left, 0, &a, &doc);
    let receipt = user(&mut s, "a", req.clone());
    assert_eq!(receipt["recorded"], true);
    assert_eq!(receipt.as_object().unwrap().len(), 2);
    assert_eq!(user(&mut s, "a", req.clone()), receipt);
    let mut reuse = req.clone();
    reuse["source"]["fields"] = json!(["title"]);
    refused(&mut s, "a", reuse, "request_id_conflict");
    let other = user(&mut s, "c", binding(&right, 0, &c, &doc));
    assert_eq!(count(), 2);
    let before = check(&left, &receipt);
    let second = check(&right, &other);
    let view = user(&mut s, "a", before.clone());
    assert_eq!(view["entry"], json!({"content":"public-value"}));
    assert_eq!(view["kind"], "knowledge");
    assert!(!view.to_string().contains("private-title"));
    refused(
        &mut s,
        "c",
        check(&right, &receipt),
        "publication_unavailable",
    );
    assert_eq!(list(&mut s, "a"), left);
    let cancel = json!({"action":"relation.adoption.cancel","expected_instance":left["instance"],
        "version":left["version"],"request_id":"cancel-adoption","id":receipt["id"]});
    let cancelled = user(&mut s, "a", cancel.clone());
    assert_eq!(user(&mut s, "a", cancel), cancelled);
    drop(s);
    let mut s = f.open();
    assert_eq!(user(&mut s, "a", req), receipt);
    refused(&mut s, "a", before, "publication_unavailable");
    assert_eq!(user(&mut s, "c", second.clone())["entry"], view["entry"]);
    write(&mut s, "c", json!({"action":"relation.revoke","id":c}));
    drop(s);
    let mut s = f.open();
    refused(&mut s, "c", second, "publication_unavailable");
    let db = f.db();
    for (item, reason) in [(&receipt, "cancelled"), (&other, "relation_revoked")] {
        let invalid: String = db
            .query_row(
                "SELECT invalid FROM publication_adoptions WHERE id=?",
                [item["id"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(invalid, reason);
    }
    assert!(!db
        .prepare("SELECT 1 FROM work_log WHERE request->>'action' LIKE 'relation.adoption.%'")
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn publication_binding_rechecks_knowledge_identity_and_parent() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let doc = seed(&mut s, "initial");
    publish(&mut s, &link, &doc, json!(["content"]));
    let root = write(&mut s, "a", goal());
    let mut task = child("consumer");
    task["parent"] = root["id"].clone();
    write(&mut s, "a", task);
    let board = list(&mut s, "a");
    let req = binding(&board, 1, &link, &doc);
    for (key, value, code) in [
        ("version", json!(1.5), "stale_work_version"),
        ("order_version", json!(1.5), "adoption_step_changed"),
        ("owner", json!("0"), "adoption_step_changed"),
        ("_device", json!("local"), "invalid_version_evidence"),
        (
            "expected_instance",
            json!("former"),
            "stale_project_instance",
        ),
    ] {
        let mut bad = req.clone();
        bad[key] = value;
        refused(&mut s, "a", bad, code);
    }
    let mut bad = req.clone();
    bad["source"]["fields"] = json!(["content", "title"]);
    refused(&mut s, "a", bad, "publication_unavailable");
    let receipt = user(&mut s, "a", req.clone());
    let read = check(&board, &receipt);
    let db = f.db();
    let original: String = db
        .query_row("SELECT body FROM work_boards WHERE project='a'", [], |r| {
            r.get(0)
        })
        .unwrap();
    for replacement in [
        "json_set(body,'$.orders[0].planning',json('true'))",
        // Loading a live root takes its owner from the current appointment.
        "json_set(body,'$.leader','2')",
        "json_set(body,'$.orders[1].acceptance','')",
        "json_set(body,'$.orders[1].owner','1')",
    ] {
        db.execute(
            &format!("UPDATE work_boards SET body={replacement} WHERE project='a'"),
            [],
        )
        .unwrap();
        refused(&mut s, "a", read.clone(), "publication_unavailable");
        db.execute(
            "UPDATE work_boards SET body=? WHERE project='a'",
            [&original],
        )
        .unwrap();
    }
    assert_eq!(
        user(&mut s, "a", read.clone())["entry"]["content"],
        "public-value"
    );
    write(
        &mut s,
        "b",
        json!({"action":"knowledge.flag","id":doc["id"],"revision":1,"note":"review"}),
    );
    assert_eq!(user(&mut s, "a", req), receipt);
    refused(&mut s, "a", read.clone(), "publication_unavailable");
    // Even reverting the state in this disposable fixture cannot revive a
    // previously invalidated adoption.
    db.execute(
        "UPDATE project_knowledge SET state='ACTIVE' WHERE id=?",
        [doc["id"].as_str().unwrap()],
    )
    .unwrap();
    refused(&mut s, "a", read, "publication_unavailable");
}

#[test]
fn publication_binding_follows_neither_a_superseding_revision_nor_a_replacement_owner() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    let link = grant(&mut s, "a", "b");
    let first = seed(&mut s, "old");
    publish(&mut s, &link, &first, json!(["content"]));
    write(&mut s, "a", goal());
    let board = list(&mut s, "a");
    let receipt = user(&mut s, "a", binding(&board, 0, &link, &first));
    let old = check(&board, &receipt);
    write(&mut s, "a", json!({"action":"priority","priority":90}));
    assert_eq!(
        user(&mut s, "a", old.clone())["entry"]["content"],
        "public-value"
    );
    let next = write(
        &mut s,
        "b",
        json!({"action":"knowledge.seed","id":first["id"],
        "base":1,"entry":first["entry"]}),
    );
    publish(&mut s, &link, &next, json!(["content"]));
    refused(&mut s, "a", old, "publication_unavailable");
    let board = list(&mut s, "a");
    let receipt = user(&mut s, "a", binding(&board, 0, &link, &next));
    write(&mut s, "a", json!({"action":"leader","agent":"2"}));
    refused(
        &mut s,
        "a",
        check(&board, &receipt),
        "publication_unavailable",
    );
    let current = list(&mut s, "a");
    let latest = user(&mut s, "a", binding(&current, 0, &link, &next));
    f.db()
        .execute(
            "UPDATE project_links SET expires=1,body=json_set(body,'$.expires_ms',1) WHERE id=?",
            [link.as_str().unwrap()],
        )
        .unwrap();
    refused(
        &mut s,
        "a",
        check(&current, &latest),
        "publication_unavailable",
    );
}
