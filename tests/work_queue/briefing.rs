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

fn enter(s: &mut Store, session: &str) -> Value {
    call(
        s,
        json!({"action":"presence.open","session":session,"client":"terminal"}),
    )
}
fn leave(s: &mut Store, session: &str) {
    assert_eq!(
        call(s, json!({"action":"presence.close","session":session}))["closed"],
        true
    );
}
fn depart(f: &Fixture, s: &mut Store) {
    let key = mint_random_hex(32).unwrap();
    assert!(enter(s, &key)["issued"].is_null());
    leave(s, &key);
    f.db()
        .execute("UPDATE presence_state SET left_ms=left_ms-14000", [])
        .unwrap();
}

#[test]
fn briefing_only_after_last_terminal_left_and_filters_short_reconnections() {
    let (f, mut s) = setup();
    let (a, b) = (mint_random_hex(32).unwrap(), mint_random_hex(32).unwrap());
    for attempted in [
        json!({"action":"presence.open","session":a,"client":"background"}),
        json!({"action":"presence.pulse","session":b}),
        json!({"action":"presence.open","session":"short","client":"terminal"}),
        json!({"action":"presence.open","session":b,"client":"terminal","now":0}),
    ] {
        assert!(s
            .execute_control(ControlCommand::Work(delegation(attempted)))
            .is_err());
    }
    assert_eq!(enter(&mut s, &a)["notify"], false);
    enter(&mut s, &b);
    leave(&mut s, &a);
    write(&mut s, "demo", goal());
    assert!(enter(&mut s, &a)["issued"].is_null());
    leave(&mut s, &b);
    leave(&mut s, &a);
    report(&mut s);
    assert!(enter(&mut s, &b)["issued"].is_null());
    leave(&mut s, &b);
    f.db()
        .execute("UPDATE presence_state SET left_ms=left_ms-14000", [])
        .unwrap();
    assert!(enter(&mut s, &a)["issued"].is_null());
    let stored: String = f
        .db()
        .query_row("SELECT digest FROM presence_sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, sha256_hex(&a));
    // Expire offline after a crash. No daemon heartbeat should renew this lease.
    f.db()
        .execute(
            "UPDATE presence_sessions SET expires_ms=expires_ms-61000",
            [],
        )
        .unwrap();
    private(&mut s);
    let issued = enter(&mut s, &b);
    assert!(issued["issued"].is_string(), "{issued}");
    assert_eq!(issued["issued"], issued["latest"]);
    let b = call(&mut s, json!({"action":"briefing.get"}));
    assert_eq!(b["items"][0]["kind"], "unread");
    assert!(!b.to_string().contains("SECRET MESSAGE"));
}

#[test]
fn briefing_two_sessions_and_lost_receipts_reuse_the_frozen_window_across_restart() {
    let (f, mut s) = setup();
    depart(&f, &mut s);
    write(&mut s, "demo", goal());
    report(&mut s);
    let (a, b) = (mint_random_hex(32).unwrap(), mint_random_hex(32).unwrap());
    let first = enter(&mut s, &a);
    assert!(first["issued"].is_string(), "{first}");
    let id = first["issued"].clone();
    drop(s); // no delivery acknowledgement
    let mut s = f.open();
    private(&mut s);
    let other = enter(&mut s, &b);
    assert!(other["issued"].is_null());
    assert_eq!(other["latest"], id);
    assert_eq!(other["notify"], true);
    let first_page = call(&mut s, json!({"action":"briefing.get","limit":1}));
    assert_eq!(first_page["id"], id);
    assert!(first_page["delivered_ms"].is_null());
    assert_eq!(first_page["items"][0]["kind"], "report");
    let second_page = call(
        &mut s,
        json!({"action":"briefing.get","briefing_id":id,"offset":first_page["next"]}),
    );
    assert_eq!(second_page["items"][0]["kind"], "order");
    assert!(second_page["next"].is_null());
    let before = queue(&mut s);
    let ack = json!({"action":"briefing.received","briefing_id":id,"session":b});
    let delivered = call(&mut s, ack.clone());
    assert!(delivered["read_ms"].is_null());
    drop(s);
    let mut s = f.open();
    assert_eq!(call(&mut s, ack), delivered);
    let read = json!({"action":"briefing.read","briefing_id":id,"session":a});
    let opened = call(&mut s, read.clone());
    assert_eq!(opened["delivered_ms"], delivered["delivered_ms"]);
    assert!(opened["read_ms"].is_number());
    assert_eq!(queue(&mut s), before);
    assert_eq!(enter(&mut s, &b)["notify"], false);
    leave(&mut s, &a);
    assert!(s
        .execute_control(ControlCommand::Work(delegation(read)))
        .is_err());
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM briefings", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    let disable = set(&mut s, false);
    call(&mut s, disable);
    assert!(call(&mut s, json!({"action":"briefing.get"}))["id"].is_null());
    let old = json!({"action":"briefing.get","briefing_id":id});
    assert!(s
        .execute_control(ControlCommand::Work(delegation(old)))
        .is_err());
}

#[test]
fn briefing_device_needs_a_separate_grant_and_only_sees_its_project_orders() {
    let (f, mut s) = setup();
    depart(&f, &mut s);
    write(&mut s, "demo", goal());
    report(&mut s);
    private(&mut s);
    let id = enter(&mut s, &mint_random_hex(32).unwrap())["issued"].clone();
    let get = json!({"action":"briefing.get","project":"demo","briefing_id":id});
    let read = |s: &mut Store, grant: bool| {
        let permissions = if grant {
            json!(["read", "briefing_read"])
        } else {
            json!(["read"])
        };
        let pair = internal(
            s,
            W::Conversation {
                device: None,
                request: json!({"action":"pair","project":"demo",
            "label":if grant {"phone"}else{"other"},"permissions":permissions}),
            },
        );
        let device = Some(sha256_hex(pair["token"].as_str().unwrap()));
        for request in [
            json!({"action":"presence.open","session":mint_random_hex(32).unwrap(),"client":"terminal","project":"demo"}),
            json!({"action":"briefing.read","briefing_id":id,"project":"demo"}),
        ] {
            assert!(s
                .execute_control(ControlCommand::Work(W::Conversation {
                    device: device.clone(),
                    request
                }))
                .is_err());
        }
        s.execute_control(ControlCommand::Work(W::Conversation {
            device,
            request: get.clone(),
        }))
    };
    assert!(read(&mut s, false).is_err());
    let scoped = read(&mut s, true).unwrap().value;
    assert_eq!(scoped["id"], id);
    assert_eq!(scoped["items"].as_array().unwrap().len(), 1);
    assert_eq!(scoped["items"][0]["kind"], "order");
    for word in [
        "unread",
        "report",
        "source",
        "read_ms",
        "delivered_ms",
        "since_ms",
        "returned_ms",
        "event_id",
    ] {
        assert!(!scoped.to_string().contains(word), "{scoped}");
    }
    assert!(s
        .execute_control(ControlCommand::Work(W::Conversation {
            device: None,
            request: get
        }))
        .is_err());
}

#[test]
fn briefing_rechecks_the_original_item_after_a_decision_without_rewriting_history() {
    let (f, mut s) = setup();
    depart(&f, &mut s);
    let id = write(&mut s, "demo", goal())["id"].clone();
    for (action, version) in [("start", 1), ("wait", 2)] {
        s.execute(
            "1",
            &json!({"op":"project_plan","action":"work","request":{"action":action,
            "id":id,"request_id":action,"note":"which sample?","version":version}}),
        )
        .unwrap();
    }
    let issued = enter(&mut s, &mint_random_hex(32).unwrap());
    let first = call(&mut s, json!({"action":"briefing.get"}))["items"][0].clone();
    assert_eq!(first["object"], id);
    assert_eq!(first["category"], "decision", "{first}");
    assert_eq!(first["current"]["actor"], "user");
    assert_eq!(first["current"]["next"], "answer");
    let query = json!({"action":"briefing.get","briefing_id":issued["issued"],"event_id":first["event_id"]});
    write(
        &mut s,
        "demo",
        json!({"action":"answer","id":id,"note":"use the fixture"}),
    );
    let after = call(&mut s, query.clone())["items"][0].clone();
    assert_eq!(after["category"], "progress", "{after}");
    assert_eq!(after["changed_since"], true);
    assert_eq!(after["version"], first["version"]);
    assert_eq!(after["source"], first["source"]);
    assert_eq!(after["current"]["actor"], "1");
    assert_ne!(after["current"]["version"], first["version"]);
    for (action, version) in [("start", 4), ("submit", 5)] {
        s.execute(
            "1",
            &json!({"op":"project_plan","action":"work","request":{"action":action,
            "id":id,"request_id":format!("next-{action}"),"evidence":"checked","version":version}}),
        )
        .unwrap();
    }
    assert_eq!(
        call(&mut s, query.clone())["items"][0]["current"]["phase"],
        "user_review"
    );
    write(
        &mut s,
        "demo",
        json!({"action":"accept","id":id,"note":"verified"}),
    );
    let done = call(&mut s, query.clone())["items"][0].clone();
    assert_eq!(done["category"], "complete");
    assert_eq!(done["current"]["phase"], "accepted");
    assert_eq!(done["current"]["actor"], "");
    let mut outside = query;
    outside["event_id"] = json!(first["event_id"].as_i64().unwrap() + 1);
    assert!(s
        .execute_control(ControlCommand::Work(delegation(outside)))
        .is_err());
}

#[test]
fn briefing_matter_uses_the_same_closure_as_followups_and_keeps_reports_separate() {
    let (f, mut s) = setup();
    depart(&f, &mut s);
    report(&mut s);
    private(&mut s);
    call(
        &mut s,
        json!({"action":"track","project":"demo","request_id":"track",
        "text":"review the change","waiting_for":"0"}),
    );
    enter(&mut s, &mint_random_hex(32).unwrap());
    let b = call(&mut s, json!({"action":"briefing.get"}));
    let item = &b["items"][0];
    assert_eq!(item["category"], "decision", "{b}");
    assert_eq!(b["items"][1]["category"], "unread");
    assert_eq!(b["items"][2]["current"]["phase"], "reported");
    assert!(!b.to_string().contains("report body") && !b.to_string().contains("SECRET MESSAGE"));
    call(
        &mut s,
        json!({"action":"finish","project":"demo","request_id":"finished",
        "matter_id":item["object"],"revision":item["current"]["version"]}),
    );
    let done = call(
        &mut s,
        json!({"action":"briefing.get","briefing_id":b["id"],"event_id":item["event_id"]}),
    );
    assert_eq!(done["items"][0]["category"], "complete", "{done}");
    assert!(done["items"][0]["current"]["actor"].is_null());
}

#[test]
fn briefing_track_reuses_open_matter_and_preserves_deadlines_after_replay() {
    for previous in [true, false] {
        let (f, mut s) = setup();
        depart(&f, &mut s);
        let id = write(&mut s, "demo", goal())["id"].clone();
        let existing = if previous {
            call(
                &mut s,
                json!({"action":"track","project":"demo","request_id":"follow",
                "text":"independent check","order_id":id,"due_ms":4_102_444_800_000i64}),
            )
        } else {
            Value::Null
        };
        enter(&mut s, &mint_random_hex(32).unwrap());
        let b = call(&mut s, json!({"action":"briefing.get"}));
        let row = b["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["kind"] == "order")
            .unwrap();
        let track = json!({"action":"briefing.track","briefing_id":b["id"],"event_id":row["event_id"],
            "project":"demo","expected_instance":row["instance"],"order_id":id,"version":row["current"]["version"]});
        let before = queue(&mut s);
        let receipt = call(&mut s, track.clone());
        assert_eq!(call(&mut s, track.clone()), receipt);
        assert_eq!(queue(&mut s), before);
        let list = call(&mut s, json!({"action":"matters","project":"demo"}));
        assert_eq!(list["matters"].as_array().unwrap().len(), 1);
        if previous {
            assert_eq!(receipt["matter_id"], existing["matter_id"]);
            assert_eq!(list["matters"][0]["due_ms"], 4_102_444_800_000i64);
        }
        s.execute(
            "1",
            &json!({"op":"project_plan","action":"work","request":{
            "action":"start","id":id,"request_id":"start","version":1}}),
        )
        .unwrap();
        assert!(s
            .execute_control(ControlCommand::Work(delegation(track)))
            .is_err());
    }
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

#[test]
fn briefing_pagination_after_revocation_keeps_every_other_projects_unseen_order() {
    let (f, mut s) = setup();
    s.execute_control(ControlCommand::CreateProject {
        name: "other".into(),
        location: "/other".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    call(
        &mut s,
        json!({"action":"configure","version":1,"policy":{"roots":{"demo":"/unused","other":"/other"},"allow":["create"]}}),
    );
    let settings = call(
        &mut s,
        json!({"action":"briefing.settings","project":"other"}),
    );
    call(
        &mut s,
        json!({"action":"briefing.set","project":"other","expected_instance":settings["instance"],
        "policy_version":settings["policy_version"],"version":settings["version"],"enabled":true,"request_id":"enable-other"}),
    );

    depart(&f, &mut s);
    let oldest = write(&mut s, "demo", goal());
    let newest = write(&mut s, "demo", goal());
    call(
        &mut s,
        json!({"action":"track","project":"other","request_id":"follow-other","text":"withdraw this project"}),
    );
    let id = enter(&mut s, &mint_random_hex(32).unwrap())["issued"].clone();
    let first = call(&mut s, json!({"action":"briefing.get","limit":1}));
    assert_eq!(first["items"][0]["project"], "other");
    assert!(first["next"].is_number());
    let resume = json!({"action":"briefing.get","briefing_id":id,"offset":first["next"],"limit":1});
    let expected = call(&mut s, resume.clone());
    assert_eq!(expected["items"][0]["object"], newest["id"]);

    // Another terminal withdraws the project on the first page. Its events
    // must disappear without shifting the unread page of the remaining one.
    call(
        &mut s,
        json!({"action":"configure","version":2,"policy":{"roots":{"demo":"/unused"},"allow":["create"]}}),
    );
    drop(s);
    let mut s = f.open();
    let second = call(&mut s, resume);
    assert_eq!(second["items"][0]["object"], newest["id"]);
    assert_eq!(second, expected);
    assert!(second["next"].is_number());
    let last = call(
        &mut s,
        json!({"action":"briefing.get","briefing_id":id,"offset":second["next"]}),
    );
    assert_eq!(last["items"][0]["object"], oldest["id"]);
    assert!(last["next"].is_null());
    assert!(last["read_ms"].is_null());
    let remaining = call(&mut s, json!({"action":"briefing.get","briefing_id":id}));
    assert_eq!(
        remaining["items"],
        json!([second["items"][0], last["items"][0]])
    );
}
