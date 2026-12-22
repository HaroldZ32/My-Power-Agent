use super::*;

fn call(s: &mut Store, r: Value) -> Value {
    internal(s, delegation(r))
}

fn set(s: &mut Store, enabled: bool) -> Value {
    let current = call(s, json!({"action":"briefing.settings","project":"demo"}));
    json!({"action":"briefing.set","project":"demo","expected_instance":current["instance"],
        "policy_version":current["policy_version"],"version":current["version"],"enabled":enabled,"request_id":mint_random_hex(8).unwrap()})
}

fn setup() -> (Fixture, Store) {
    let f = Fixture::new();
    let mut s = f.open();
    let no_authority = set(&mut s, true);
    assert!(s
        .execute_control(ControlCommand::Work(delegation(no_authority)))
        .is_err());
    call(
        &mut s,
        json!({"action":"configure","version":0,"policy":{"roots":{"demo":"/unused"},"allow":["create"]}}),
    );
    assert_eq!(
        call(
            &mut s,
            json!({"action":"briefing.settings","project":"demo"})
        )["enabled"],
        false
    );
    let enable = set(&mut s, true);
    let receipt = call(&mut s, enable.clone());
    assert_eq!(receipt["enabled"], true);
    assert_eq!(call(&mut s, enable), receipt);
    (f, s)
}

fn private(s: &mut Store) {
    let me = internal(
        s,
        W::Contacts {
            request: json!({"id":"0"}),
        },
    )["me"]["address"]
        .clone();
    s.execute(
        "2",
        &json!({"op":"direct","request":{"action":"send","to":[me],
        "text":"SECRET MESSAGE","request_id":"direct"}}),
    )
    .unwrap();
}

fn report(s: &mut Store) {
    s.execute(
        "1",
        &json!({"op":"send","to":"0","request_id":"progress","payload":"report body"}),
    )
    .unwrap();
}

fn events(s: &mut Store) -> Value {
    call(s, json!({"action":"briefing.sources"}))
}

#[test]
fn briefing_replays_without_subscriptions_and_never_copies_private_data() {
    let (f, mut s) = setup();
    let id = write(&mut s, "demo", goal())["id"].clone();
    let frozen = events(&mut s);
    assert_eq!(frozen["items"][0]["object"], id);
    for (action, version) in [("start", 1), ("wait", 2)] {
        s.execute(
            "1",
            &json!({"op":"project_plan","action":"work","request":{"action":action,
            "request_id":action,"id":id,"note":"check this","version":version}}),
        )
        .unwrap();
    }
    private(&mut s);
    report(&mut s);
    call(
        &mut s,
        json!({"action":"track","project":"demo","request_id":"track","text":"remember to verify","waiting_for":"2"}),
    );
    call(&mut s, json!({"action":"tick"}));
    drop(s);
    let mut s = f.open();
    for table in ["secretary_events", "secretary_subscriptions"] {
        assert_eq!(
            f.db()
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    let again = call(
        &mut s,
        json!({"action":"briefing.sources","through":frozen["through"]}),
    );
    assert_eq!(frozen, again);
    let after = events(&mut s);
    let rows = after["items"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{after}");
    assert_eq!(rows[0]["kind"], "order");
    assert_eq!(rows[0]["changes"], 3);
    assert_eq!(rows[0]["source"]["board"], 3);
    assert_eq!(rows[1]["kind"], "unread");
    assert_eq!(rows[1]["source"], json!({}));
    assert_eq!(rows[2]["kind"], "report");
    assert_eq!(rows[3]["kind"], "matter");
    assert!(rows.iter().all(|r| r["created_ms"].as_i64().unwrap() > 0));
    for private in [
        "SECRET MESSAGE",
        "report body",
        "check this",
        "remember to verify",
        "thread_id",
        "sender",
    ] {
        assert!(!after.to_string().contains(private));
    }
    let first = call(&mut s, json!({"action":"briefing.sources","limit":2}));
    let rest = call(
        &mut s,
        json!({"action":"briefing.sources","after":first["next"],"through":first["through"]}),
    );
    assert_eq!(first["items"], json!(rows[..2]));
    assert_eq!(rest["items"], json!(rows[2..]));
    assert!(rest["next"].is_null());
}

#[test]
fn briefing_revocation_invalidates_the_preview_and_regrant_cannot_replay_old_sources() {
    let (f, mut s) = setup();
    let stale = set(&mut s, true);
    private(&mut s);
    write(&mut s, "demo", goal());
    assert_eq!(events(&mut s)["items"].as_array().unwrap().len(), 2);
    call(
        &mut s,
        json!({"action":"configure","version":1,"policy":{}}),
    );
    assert_eq!(events(&mut s)["items"], json!([]));
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM briefing_sources", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    call(
        &mut s,
        json!({"action":"configure","version":2,"policy":{"roots":{"demo":"/unused"},"allow":["create"]}}),
    );
    assert!(s
        .execute_control(ControlCommand::Work(delegation(stale)))
        .is_err());
    report(&mut s);
    let start = set(&mut s, true);
    call(&mut s, start);
    assert_eq!(events(&mut s)["items"], json!([]));
    write(&mut s, "demo", goal());
    f.db()
        .execute("UPDATE briefing_sources SET created_ms=0", [])
        .unwrap();
    call(&mut s, json!({"action":"tick"}));
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM briefing_sources", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn briefing_source_failure_rolls_back_the_business_decision_and_request() {
    let (f, mut s) = setup();
    f.db().execute_batch("CREATE TRIGGER fault BEFORE INSERT ON briefing_sources BEGIN SELECT raise(ABORT,'fault'); END;").unwrap();
    let mut r = goal();
    r["request_id"] = json!("retry");
    r["version"] = json!(0);
    assert!(s
        .execute_control(ControlCommand::Work(W::User {
            project: "demo".into(),
            request: r.clone()
        }))
        .is_err());
    assert_eq!(user(&mut s, "demo", json!({"action":"list"}))["version"], 0);
    assert!(s
        .execute(
            "1",
            &json!({"op":"send","to":"0","request_id":"progress","payload":"report body"})
        )
        .is_err());
    f.db().execute_batch("DROP TRIGGER fault").unwrap();
    let created = user(&mut s, "demo", r.clone());
    assert_eq!(user(&mut s, "demo", r), created);
    report(&mut s);
    assert_eq!(events(&mut s)["items"].as_array().unwrap().len(), 2);
}

#[test]
fn paging_does_not_shrink_the_change_count_of_a_later_briefing_item() {
    let (_f, mut s) = setup();
    let first = write(&mut s, "demo", goal());
    let second = write(&mut s, "demo", goal());
    write(&mut s, "demo", json!({"action":"hold","id":first["id"]}));
    let full = events(&mut s);
    let left = call(&mut s, json!({"action":"briefing.sources","limit":1}));
    assert_eq!(left["items"][0]["object"], second["id"]);
    let right = call(
        &mut s,
        json!({"action":"briefing.sources","limit":1,
        "through":left["through"],"after":left["next"]}),
    );
    assert_eq!(right["items"][0]["object"], first["id"]);
    assert_eq!(full["items"][1]["changes"], 2);
    assert_eq!(right["items"][0], full["items"][1]);
}
