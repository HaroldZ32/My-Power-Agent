use super::*;

fn conversation(req: Value) -> W {
    W::Conversation {
        request: req,
        device: None,
    }
}
fn board(s: &mut Store) -> Value {
    user(s, "app", json!({"action":"list"}))
}
fn setup() -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "app");
    let b = board(&mut s);
    let r = json!({"action":"preview","project":"app","expected_instance":b["instance"],"expected_policy_version":0,
        "request_id":"original","text":"给登录补测试"});
    (f, s, r)
}
fn allow(s: &mut Store, r: &mut Value) {
    let v = internal(
        s,
        delegation(
            json!({"action":"access","version":0,"project":"app","instance":r["expected_instance"],"enabled":true}),
        ),
    );
    r["expected_policy_version"] = v["version"].clone();
}
fn approved(req: &Value, view: &Value) -> Value {
    let mut req = req.clone();
    req["action"] = json!("send");
    req["review_id"] = view["review_id"].clone();
    req
}
fn denied(s: &mut Store, r: Value) {
    assert!(s
        .execute_control(ControlCommand::Work(conversation(r)))
        .is_err());
}
#[test]
fn preview_is_private_and_checks_the_reviewed_message_board_and_policy() {
    let (f, mut s, mut r) = setup();
    let view = internal(&mut s, conversation(r.clone()));
    assert_eq!(view["status"], "needs_access");
    assert!(view["review_id"].is_null());
    allow(&mut s, &mut r);
    let view = internal(&mut s, conversation(r.clone()));
    assert_eq!(view["card"]["leader"], "1");
    assert_eq!(view["card"]["action"], "create");
    assert_eq!(view["card"]["outcome"], "给登录补测试");
    assert_eq!(view["card"]["may_charge"], true);
    assert!(view["card"]["acceptance"].is_string());
    assert_eq!(view, internal(&mut s, conversation(r.clone())));
    assert!(view["review_id"].is_string());
    let old = approved(&r, &view);
    let mut altered = old.clone();
    altered["text"] = json!("交办另一件事");
    denied(&mut s, altered);
    write(&mut s, "app", goal());
    denied(&mut s, old);
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM secretary_requests", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let fresh = internal(&mut s, conversation(r.clone()));
    assert_ne!(fresh["review_id"], view["review_id"]);
    let sent = approved(&r, &fresh);
    let start = internal(&mut s, conversation(sent.clone()));
    assert_eq!(start["review_id"], fresh["review_id"]);
    let done = internal(&mut s, step(&start));
    assert_eq!(done["status"], "done");
    assert_eq!(internal(&mut s, conversation(sent)), done);
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 2);
    r["request_id"] = json!("later");
    let next = internal(&mut s, conversation(r.clone()));
    internal(
        &mut s,
        delegation(
            json!({"action":"access","version":1,"project":"app","instance":r["expected_instance"],"enabled":false}),
        ),
    );
    denied(&mut s, approved(&r, &next));
}
#[test]
fn questions_reports_and_ambiguous_targets_never_create_an_action_card() {
    let (_f, mut s, mut r) = setup();
    allow(&mut s, &mut r);
    for v in [
        "你觉得要不要加个测试？",
        "成员报告：给登录补测试",
        "就按刚才说的做",
        "交办合并分支",
        "给登录补测试？",
        "开工这个目标",
    ] {
        r["text"] = json!(v);
        let view = internal(&mut s, conversation(r.clone()));
        assert_eq!(view["status"], "clarify", "{v}");
        assert!(view["review_id"].is_null());
    }
    for outcome in ["登录页面", "登录补测试"] {
        let mut job = goal();
        job["outcome"] = json!(outcome);
        write(&mut s, "app", job);
    }
    r["text"] = json!("登录做到哪了？");
    let found = internal(&mut s, conversation(r.clone()));
    assert_eq!(found["status"], "clarify");
    assert_eq!(found["choices"].as_array().unwrap().len(), 2);
    r["text"] = json!("谁在做登录页面？");
    let found = internal(&mut s, conversation(r.clone()));
    assert_eq!(found["cards"][0]["owner"], "1");
    assert!(found["review_id"].is_null());
    r["text"] = json!("暂停领取新任务");
    let stop = internal(&mut s, conversation(r.clone()));
    assert_eq!(stop["card"]["queued"], 2);
    assert_eq!(stop["card"]["on"], false);
    assert!(board(&mut s)["automatic"] == true);
}
#[test]
fn live_progress_distinguishes_queued_startup_finishing_and_user_review() {
    let (_f, mut s, r) = setup();
    let id = write(&mut s, "app", goal())["id"].clone();
    let read = |s: &mut Store| {
        internal(s,conversation(json!({"action":"progress","project":"app","expected_instance":r["expected_instance"]})))["cards"][0].clone()
    };
    let ready = read(&mut s);
    assert_eq!(ready["phase"], "queued");
    assert_eq!(ready["id"], id);
    assert!(ready["updated_ms"].is_i64());
    write(&mut s, "app", json!({"action":"automatic","on":false}));
    assert!(read(&mut s)["blockers"]
        .as_array()
        .unwrap()
        .contains(&json!("automatic_off")));
    write(&mut s, "app", json!({"action":"automatic","on":true}));
    let job = internal(&mut s, W::Next);
    assert_eq!(read(&mut s)["phase"], "starting");
    let run = job["run"].as_str().unwrap().to_owned();
    let assert_update = |s: &mut Store, cmd| {
        let events = s.execute_control(ControlCommand::Work(cmd)).unwrap().events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].project_name, "app");
        assert_eq!(events[0].kind, "work_changed");
        assert_eq!(events[0].payload, json!({}));
    };
    assert_update(
        &mut s,
        W::ObserveRun {
            run: run.clone(),
            update: agent_channel::orchestrator::environment::RunUpdate::Session(Default::default()),
        },
    );
    assert_eq!(read(&mut s)["phase"], "running");
    assert_update(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"submit","evidence":"tested"}),
        },
    );
    assert_eq!(read(&mut s)["phase"], "finishing");
    internal(&mut s, W::Finish { run });
    let review = read(&mut s);
    assert_eq!(review["id"], id);
    assert_eq!(review["phase"], "user_review");
    write(
        &mut s,
        "app",
        json!({"action":"accept","id":id,"note":"reviewed"}),
    );
    assert_eq!(read(&mut s)["phase"], "accepted");
}

#[test]
fn resident_review_warns_of_direct_dispatch_with_automatic_off() {
    let f = Fixture::new();
    let mut s = f.open();
    let b = user(&mut s, "demo", json!({"action":"list"}));
    let policy = internal(
        &mut s,
        delegation(
            json!({"action":"access","version":0,"project":"demo","instance":b["instance"],"enabled":true}),
        ),
    );
    let r = json!({"action":"preview","project":"demo","expected_instance":b["instance"],"expected_policy_version":policy["version"],"request_id":"direct","text":"给登录补测试"});
    let view = internal(&mut s, conversation(r));
    assert_eq!(view["status"], "review", "{view}");
    assert_eq!(view["card"]["mode"], "resident");
    assert_eq!(view["card"]["automatic"], false);
    assert_eq!(view["card"]["may_charge"], true);
}

#[test]
fn recover_dialogue_fences_late_requests_and_keeps_existing_receipts() {
    let (fixture, mut s, scope) = setup();
    let mut recovery = json!({"action":"recover_dialogue","request_id":"absent","expected_instance":scope["expected_instance"],"project":"app"});
    let mut chat = json!({"action":"chat","request_id":"absent","project":"app","text":"literal question","expected_instance":scope["expected_instance"]});
    let closed = internal(&mut s, conversation(recovery.clone()));
    assert_eq!(closed["reason"], "dialogue_not_reserved");
    drop(s);
    let mut s = fixture.open();
    assert_eq!(internal(&mut s, conversation(recovery.clone())), closed);
    assert_eq!(
        s.execute_control(ControlCommand::Work(conversation(chat.clone())))
            .unwrap_err()
            .code(),
        "request_id_conflict"
    );
    assert_eq!(
        fixture
            .db()
            .query_row("SELECT count(*) FROM secretary_messages", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    chat["request_id"] = json!("resumed");
    recovery["request_id"] = json!("resumed");
    let actual = internal(&mut s, conversation(chat));
    let saved = internal(&mut s, conversation(recovery));
    assert_eq!(saved["operation_id"], actual["operation_id"]);
    assert_ne!(saved["reason"], "dialogue_not_reserved");
}
