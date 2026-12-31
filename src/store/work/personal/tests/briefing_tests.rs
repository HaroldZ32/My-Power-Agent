use super::*;

fn authorize(s: &mut Store, id: &Value, share: bool) {
    let mut req = json!({"action":"personal.decide","decision":"approve","id":id,"revision":1});
    if share {
        assert_eq!(
            s.secretary(&req).err().unwrap().code(),
            "explicit_project_share_required"
        );
        req["share_project"] = json!(true);
    }
    s.secretary(&req).unwrap();
}

fn apply(s: &mut Store, key: &str, args: Value) -> Value {
    let share = args["text"].is_string() || args["next"].is_string();
    let r = tool_request(&s.db, key, "chat_briefing", &args);
    assert_eq!(r["state"], "waiting", "{r}");
    let id = &r["request"];
    authorize(s, id, share);
    let run = json!({"action":"personal.perform","id":id});
    let receipt = s.secretary(&run).unwrap().value;
    assert_eq!(receipt["state"], "done", "{receipt}");
    assert_eq!(s.secretary(&run).unwrap().value, receipt);
    let result = &receipt["result"];
    assert_eq!(result["marks_read"], false);
    assert_eq!(result["work_order_changed"], false);
    result.clone()
}

#[test]
fn approved_tracking_read_expires_when_only_the_reminder_changes() {
    let mut s = store();
    team(&mut s, "delta");
    let tracked = apply(
        &mut s,
        "track",
        json!({"action":"track","project":"delta","text":"follow up"}),
    );
    let key = "read-tracking";
    let ticket = tool_request(
        &s.db,
        key,
        "chat_lookup",
        &json!({"view":"tracking","project":"delta"}),
    );
    requests::decide(
        &s.db,
        &json!({"action":"personal.decide","decision":"once",
        "id":ticket["request"],"revision":ticket["revision"]}),
    )
    .unwrap();
    let turn = receipt(&s.db, key).unwrap();
    requests::check_continuation(&s.db, &turn, TurnUse::Live).unwrap();
    s.secretary(
        &json!({"action":"cancel","project":"delta","request_id":"cancel-tracking",
        "matter_id":tracked["matter_id"],"revision":1}),
    )
    .unwrap();
    assert_eq!(
        requests::check_continuation(&s.db, &turn, TurnUse::Live)
            .unwrap_err()
            .code(),
        "project_facts_changed"
    );
}

#[test]
fn tracking_session_does_not_reuse_a_different_board_version_or_status() {
    let mut s = store();
    team(&mut s, "delta");
    let key = "session-tracking";
    let ticket = tool_request(
        &s.db,
        key,
        "chat_lookup",
        &json!({"view":"tracking","project":"delta"}),
    );
    requests::decide(
        &s.db,
        &json!({"action":"personal.decide","decision":"session",
        "id":ticket["request"],"revision":ticket["revision"]}),
    )
    .unwrap();
    let turn = receipt(&s.db, key).unwrap();
    let mut page = turn["continuation"].clone();
    assert!(requests::lookup_reusable(&s.db, &turn, &page).unwrap());
    page["version"] = json!(0);
    assert!(!requests::lookup_reusable(&s.db, &turn, &page).unwrap());
    page["version"] = turn["continuation"]["version"].clone();
    page["project_status"] = json!("archived");
    assert!(!requests::lookup_reusable(&s.db, &turn, &page).unwrap());
}

#[test]
fn repeated_subscription_keeps_unprocessed_alerts_without_replaying_disabled_events() {
    let mut s = store();
    team(&mut s, "delta");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let alert = json!({"action":"subscribe","project":"delta","kind":"failed","enabled":true});
    let enqueue = |s: &Store, id: &str| {
        s.db.execute(
            "INSERT INTO secretary_events(uid,project,kind,body) VALUES(?,'delta','failed',?)",
            params![uid, json!({"order_id":id,"state":"FAILED"}).to_string()],
        )
        .unwrap();
    };
    apply(&mut s, "subscribe", alert.clone());
    enqueue(&s, "first");
    apply(&mut s, "repeat", alert.clone());
    s.secretary(&json!({"action":"tick"})).unwrap();
    let mut off = alert.clone();
    off["enabled"] = json!(false);
    apply(&mut s, "disable", off);
    enqueue(&s, "while-disabled");
    apply(&mut s, "enable", alert);
    enqueue(&s, "last");
    s.secretary(&json!({"action":"tick"})).unwrap();
    s.secretary(&json!({"action":"tick"})).unwrap();
    let notified: String =
        s.db.query_row(
            "SELECT group_concat(body->>'order_id',',' ORDER BY seq) FROM secretary_messages
         WHERE uid=? AND origin='secretary' AND kind='failed'",
            [&uid],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(notified, "first,last");
}

#[test]
fn briefing_guard_and_shared_tracking_lifecycle() {
    let mut s = store();
    team(&mut s, "delta");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let settings = json!({"action":"set","project":"delta","enabled":true});
    let denied = tool_request(&s.db, "no-grant", "chat_briefing", &settings);
    assert_eq!(denied["reason"], "secretary_authority_changed");
    finish(
        &s.db,
        &json!({"request_id":"no-grant","text":"Unavailable"}),
    )
    .unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    let r = tool_request(&s.db, "review", "chat_briefing", &settings);
    let current = json!({"action":"briefing.settings","project":"delta"});
    assert_eq!(s.secretary(&current).unwrap().value["enabled"], false);
    s.secretary(
        &json!({"action":"personal.decide","id":r["request"],"revision":1,"decision":"deny"}),
    )
    .unwrap();
    assert_eq!(s.secretary(&current).unwrap().value["enabled"], false);
    let result = apply(&mut s, "enable", settings);
    assert_eq!(result["after"]["enabled"], true);
    let before = apply(
        &mut s,
        "subscribe",
        json!({"action":"subscribe","project":"delta","kind":"daily","minute":435,"timezone":"UTC+08:00","enabled":true}),
    );
    let after = apply(
        &mut s,
        "daily-off",
        json!({"action":"subscribe","project":"delta","kind":"daily","enabled":false}),
    );
    assert_eq!(after["before"], before["after"]);
    assert_eq!(after["after"]["minute"], 435);
    assert_eq!(after["after"]["timezone"], "UTC+08:00");
    assert_eq!(after["after"]["enabled"], false);
    let t = apply(
        &mut s,
        "track",
        json!({"action":"track","project":"delta","text":"public reminder","due_ms":now_ms()+3600000}),
    );
    let id = &t["matter_id"];
    let rows = json!({"action":"matters","project":"delta"});
    let shared = s.secretary(&rows).unwrap().value;
    assert_eq!(shared["matters"].as_array().unwrap().len(), 1);
    assert_eq!(shared["matters"][0]["goal"], "public reminder");
    assert!(!s
        .secretary(&json!({"action":"messages","project":"delta"}))
        .unwrap()
        .value
        .to_string()
        .contains("first"));
    let updated = apply(
        &mut s,
        "revise",
        json!({"action":"revise","project":"delta","matter_id":id,"revision":1,"text":"new public subject","clear_due":true}),
    );
    assert_eq!(updated["after"]["revision"], 2);
    assert!(updated["after"]["due_ms"].is_null());
    let cancel = apply(
        &mut s,
        "end",
        json!({"action":"cancel","project":"delta","matter_id":id,"revision":2}),
    );
    assert_eq!(cancel["after"]["state"], "cancelled");
    let stale = tool_request(
        &s.db,
        "closed",
        "chat_briefing",
        &json!({"action":"finish","project":"delta","matter_id":id}),
    );
    assert_eq!(stale["reason"], "tracking_closed");
}

#[test]
fn briefing_target_change_replaces_approval_and_order_adoption_preserves_markers() {
    let mut s = store();
    team(&mut s, "delta");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    let result = apply(
        &mut s,
        "enable",
        json!({"action":"set","project":"delta","enabled":true}),
    );
    let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let tx = s.db.transaction().unwrap();
    let order=Store::work_tx(&tx,"delta","0",&json!({"action":"create","scope":"UI","outcome":"Test UI","acceptance":"tests","request_id":"create-e5","version":Board::load(&tx,&p).unwrap().version}),None).unwrap().value;
    let b = Board::load(&tx, &p).unwrap();
    let o = &b.orders[0];
    assert_eq!(order["id"], o.id);
    let seq: i64 = tx
        .query_row(
            "SELECT max(seq) FROM briefing_sources WHERE uid=? AND kind='order'",
            [&uid],
            |r| r.get(0),
        )
        .unwrap();
    tx.execute("INSERT INTO briefings(id,epoch,since_ms,returned_ms,after_seq,through_seq) VALUES('local',1,0,?,0,?)",params![now_ms(),seq]).unwrap();
    tx.execute("INSERT INTO briefing_entries VALUES('local',?,1)", [seq])
        .unwrap();
    tx.commit().unwrap();
    let adopt = json!({"action":"track_order","project":"delta","briefing_id":"local","order_id":o.id,"version":o.version});
    let tracked = apply(&mut s, "adopt", adopt.clone());
    assert_eq!(tracked["reused"], false);
    let reused = apply(&mut s, "adopt-again", adopt);
    assert_eq!(reused["reused"], true);
    assert_eq!(tracked["matter_id"], reused["matter_id"]);
    assert!(s
        .secretary(&json!({"action":"briefing.get"}))
        .unwrap()
        .value["read_ms"]
        .is_null());
    let ended = apply(
        &mut s,
        "finish",
        json!({"action":"finish","project":"delta","matter_id":tracked["matter_id"]}),
    );
    assert_eq!(ended["after"]["state"], "done");
    assert_eq!(Board::load(&s.db, &p).unwrap().version, b.version);
    let r = tool_request(
        &s.db,
        "off",
        "chat_briefing",
        &json!({"action":"set","project":"delta","enabled":false}),
    );
    authorize(&mut s, &r["request"], false);
    s.secretary(&json!({"action":"briefing.set","project":"delta","expected_instance":uid,"version":result["after"]["version"],"policy_version":result["after"]["policy_version"],"request_id":"other","enabled":true})).unwrap();
    let changed = s
        .secretary(&json!({"action":"personal.perform","id":r["request"]}))
        .unwrap()
        .value;
    assert_eq!(changed["state"], "replaced");
    assert_eq!(
        s.secretary(&json!({"action":"briefing.settings","project":"delta"}))
            .unwrap()
            .value["enabled"],
        true
    );
}
