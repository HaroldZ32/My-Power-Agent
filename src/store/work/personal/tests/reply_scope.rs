use super::*;

fn legacy_receipt(db: &Connection) -> Value {
    let page = list(db, &json!({})).unwrap();
    let req = json!({"action":"personal.budget","request_id":"legacy","to":page["peer"]["address"],
        "expected":{"version":0,"started":0,"queued":0,"turns":null,"remaining":null},"turns":1});
    db.execute(
        "INSERT INTO chat_budgets(identity,request_id,digest,turns,started,created_ms)
        VALUES(?1,'legacy',?2,1,1,0)",
        params![req["to"]["identity"].as_str(), sha256_hex(&req.to_string())],
    )
    .unwrap();
    req
}

fn before_upgrade(db: &Connection) {
    db.execute(
        "UPDATE personal_turns SET body=json_remove(body,'$.reply_protocol')",
        [],
    )
    .unwrap();
}

#[test]
fn retired_setting_is_read_only_and_does_not_block_new_queued_messages() {
    let mut s = store();
    let req = legacy_receipt(&s.db);
    assert_eq!(
        s.secretary(&req).unwrap().value,
        json!({"version":1,"turns":1})
    );
    let mut changed = req.clone();
    changed["turns"] = json!(0);
    assert!(s.secretary(&changed).is_err());
    changed["request_id"] = json!("new");
    assert_eq!(
        legacy::receipt(&s.db, &changed).unwrap_err().code(),
        "upgrade_client_chat_budget_retired"
    );
    assert!(s.secretary(&changed).is_err());
    let db = &s.db;
    assert!(list(db, &json!({})).unwrap().get("budget").is_none());
    for i in 0..10 {
        let m = message(db, &format!("item-{i}"));
        assert_eq!(begin(db, &m).unwrap()["status"], "queued");
        assert_eq!(begin(db, &m).unwrap()["replay"], true);
    }
    for i in 0..10 {
        let key = format!("item-{i}");
        assert!(ready(db, &key).unwrap());
        assert_eq!(launch(db, &key).unwrap()["starts"], 1);
        assert!(launch(db, &key).is_err());
        if i != 9 {
            assert!(!ready(db, &format!("item-{}", i + 1)).unwrap());
        }
        let done = finish(db, &json!({"request_id":key,"answer":"delivered"})).unwrap();
        assert_eq!(done["status"], "done");
    }
    assert_eq!(
        db.query_row(
            "SELECT count(*),sum(started) FROM chat_budgets",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        )
        .unwrap(),
        (1, 1)
    );
    assert_eq!(
        legacy::receipt(db, &req).unwrap(),
        json!({"version":1,"turns":1})
    );
    db.execute("UPDATE chat_budgets SET identity='someone-else'", [])
        .unwrap();
    assert!(legacy::receipt(db, &req).is_err());
}

#[test]
fn member_can_complete_distinct_calls_and_decisions_in_one_turn() {
    let mut s = store();
    team(&mut s, "delta");
    let db = &s.db;
    models::write_model(
        db,
        &json!({"action":"create","request_id":"source","profile_id":"team","name":"team",
        "version":models::version(db).unwrap(),"harness":"pi","model":"fixture/chat"}),
    )
    .unwrap();
    profile::bind(
        db,
        &json!({"action":"personal.bind","scope":"default","request_id":"choose","version":0,
        "binding":{"profile_id":"team","revision":1}}),
    )
    .unwrap();
    let to = json!(address::person(db, "8382").unwrap().address);
    let info = list(db, &json!({"to":to})).unwrap();
    let key = "member";
    begin(
        db,
        &json!({"action":"personal.send","to":to,"request_id":key,"text":"Coordinate dates",
        "fingerprint":info["model"]["fingerprint"]}),
    )
    .unwrap();
    let mut turn = launch(db, key).unwrap();
    assert_ne!(turn["model"]["origin"], "secretary");
    for revision in 1..=10 {
        let id = mint_random_hex(16).unwrap();
        let req = json!({"action":"personal.native.open","request_id":key,"id":id,"actor":"8382",
            "harness":"pi","host_session":"member-host","details":{"ttl_ms":60000,"call":"native","origin":id,
            "prompt":{"kind":"question","question":format!("Which room on floor {revision}?"),"choices":["A","B"]}}});
        requests::native::handle(db, &req).unwrap();
        assert_eq!(
            requests::native::handle(db, &req).unwrap_err().code(),
            "duplicate_native_request"
        );
        let answer = json!({"id":id,"revision":revision,"decision":"answer","choices":[1]});
        let accepted = requests::decide(db, &answer).unwrap();
        assert_eq!(accepted["native_dispatch"]["reply"], answer);
        requests::native::handle(db,&json!({"action":"personal.native.sent","sent":true,"id":id,"host_session":"member-host"})).unwrap();
        assert_eq!(requests::decide(db, &answer).unwrap()["replay"], true);
    }
    for revision in 1..=25 {
        let call = json!({"request_id":key,"attempt":revision,"actor":"8382","tool":"chat_question",
            "args":{"question":format!("What time on day {revision}?"),"choices":[]}});
        let question = requests::tool(db, &call).unwrap();
        assert_eq!(question["state"], "waiting");
        assert!(requests::tool(db, &call).is_err());
        finish(
            db,
            &json!({"request_id":key,"reason":"service_interrupted"}),
        )
        .unwrap();
        let answer = json!({"id":question["request"],"revision":revision,"decision":"answer","text":"09:00"});
        assert_eq!(requests::decide(db, &answer).unwrap()["state"], "answered");
        assert_eq!(requests::decide(db, &answer).unwrap()["replay"], true);
        turn = launch(db, key).unwrap();
        assert_eq!(turn["starts"], revision + 1);
        assert_eq!(
            turn["earlier_answers"].as_array().unwrap().len(),
            revision - 1
        );
        assert!(requests::tool(db, &call).is_err());
    }
    assert_eq!(
        db.query_row(
            "SELECT count(DISTINCT args) FROM chat_calls WHERE turn=?",
            [key],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        25
    );
    let done = finish(db, &json!({"request_id":key,"answer":"Confirmed"})).unwrap();
    assert_eq!(done["status"], "done");
}

#[test]
fn permission_decision_after_upgrade_is_explicit_and_revocable() {
    for allow in [false, true] {
        let mut s = store();
        team(&mut s, "delta");
        legacy_receipt(&s.db);
        let db = &s.db;
        let waiting = tool_request(
            db,
            "lookup",
            "chat_lookup",
            &json!({"view":"progress","project":"delta"}),
        );
        before_upgrade(db);
        recovery::recover_pending(db).unwrap();
        assert_eq!(recovery::tick(db, now_ms()).unwrap()["jobs"], json!([]));
        let req =
            json!({"id":waiting["request"],"revision":1,"decision":if allow{"once"}else{"deny"}});
        let result = requests::decide(db, &req).unwrap();
        assert_eq!(requests::decide(db, &req).unwrap()["replay"], true);
        if allow {
            assert_eq!(result["state"], "allowed_once");
            let continued = launch(db, "lookup").unwrap();
            assert_eq!(continued["starts"], 2);
            requests::revoke(db,&json!({"action":"personal.revoke","session":continued["session"],"to":continued["to"]})).unwrap();
            assert!(current(db, &continued).is_err());
        } else {
            assert_eq!(result["state"], "denied");
            assert!(launch(db, "lookup").is_err());
        }
    }
}

#[test]
fn upgrade_does_not_relaunch_a_queued_sent_or_waiting_turn() {
    for status in ["queued", "sent", "waiting"] {
        let s = store();
        let db = &s.db;
        begin(db, &message(db, "before")).unwrap();
        if status == "sent" {
            launch(db, "before").unwrap();
            recovery::dispatch(db, &json!({"request_id":"before","attempt":1})).unwrap();
        }
        if status == "waiting" {
            db.execute("UPDATE personal_turns SET status='waiting',body=json_set(body,'$.progress.wake','order','$.progress.wait.kind','order')",[]).unwrap();
        }
        before_upgrade(db);
        assert!(launch(db, "before").is_err());
        for _ in 0..2 {
            assert_eq!(recovery::tick(db, now_ms()).unwrap()["jobs"], json!([]));
            recovery::recover_pending(db).unwrap();
            assert_eq!(
                receipt(db, "before").unwrap()["reason"],
                "review_required_after_upgrade"
            );
        }
        begin(db, &message(db, "after")).unwrap();
        assert_eq!(launch(db, "after").unwrap()["starts"], 1);
    }
}

#[test]
fn old_plans_allow_rejection_but_cannot_gain_new_approval_or_run() {
    for approve in [false, true] {
        let mut s = store();
        people::insert(&s.db, "8141", "Alex").unwrap();
        director::replace_appointment(&s.db, Some("8141"), &json!({"level":1})).unwrap();
        let plan = tool_request(
            &s.db,
            "old-plan",
            "chat_assignment",
            &json!({"action":"dismiss"}),
        );
        let id = &plan["request"];
        let decision =
            json!({"action":"personal.decide","id":id,"revision":1,"decision":"approve"});
        if approve {
            s.secretary(&decision).unwrap();
        }
        before_upgrade(&s.db);
        recovery::recover_pending(&s.db).unwrap();
        assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
        if !approve {
            assert_eq!(
                requests::decide(&s.db, &decision).unwrap_err().code(),
                "review_required_after_upgrade"
            );
            let denied = json!({"action":"personal.decide","id":id,"revision":1,"decision":"deny"});
            assert_eq!(s.secretary(&denied).unwrap().value["state"], "denied");
        }
        assert!(s
            .secretary(&json!({"action":"personal.perform","id":id,"resume":true}))
            .is_err());
        assert_eq!(director::appointment(&s.db).unwrap()["agent"], "8141");
    }
}

#[test]
fn verified_business_receipt_survives_upgrade_without_another_invocation() {
    let mut s = store();
    legacy_receipt(&s.db);
    people::insert(&s.db, "8141", "Alex").unwrap();
    director::replace_appointment(&s.db, Some("8141"), &json!({"level":1})).unwrap();
    let plan = tool_request(
        &s.db,
        "last",
        "chat_assignment",
        &json!({"action":"dismiss"}),
    );
    let id = &plan["request"];
    s.secretary(&json!({"action":"personal.decide","id":id,"revision":1,"decision":"approve"}))
        .unwrap();
    let run = json!({"action":"personal.perform","id":id,"resume":true});
    let done = s.secretary(&run).unwrap().value;
    assert_eq!(done["state"], "done");
    assert_eq!(done["resume"]["status"], "queued");
    before_upgrade(&s.db);
    recovery::recover_pending(&s.db).unwrap();
    assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
    let turn = receipt(&s.db, "last").unwrap();
    assert_eq!(turn["status"], "done");
    assert_eq!(turn["business"], s.secretary(&run).unwrap().value);
    assert_eq!(turn["business"]["receipt_ref"], done["receipt_ref"]);
}

#[test]
fn explicit_reply_hold_keeps_the_receipt_without_queuing_another_prompt() {
    let mut s = store();
    people::insert(&s.db, "8141", "Alex").unwrap();
    director::replace_appointment(&s.db, Some("8141"), &json!({"level":1})).unwrap();
    let plan = tool_request(
        &s.db,
        "held",
        "chat_assignment",
        &json!({"action":"dismiss"}),
    );
    let id = &plan["request"];
    s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.prompt','Dismiss the manager. Do not reply.') WHERE request_id='held'",[]).unwrap();
    s.secretary(&json!({"action":"personal.decide","id":id,"revision":1,"decision":"approve"}))
        .unwrap();
    let run = json!({"action":"personal.perform","id":id,"resume":true});
    let done = s.secretary(&run).unwrap().value;
    assert_eq!(done["state"], "done");
    assert!(done.get("resume").is_none());
    assert_eq!(receipt(&s.db, "held").unwrap()["status"], "done");
    assert!(launch(&s.db, "held").is_err());
    assert_eq!(
        s.secretary(&run).unwrap().value["receipt_ref"],
        done["receipt_ref"]
    );
}
