use super::*;
#[path = "cards/project_execution.rs"]
mod project_execution;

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
    let r = json!({"action":"work.preview","requires":"conversation.actions.v2","project":"app","expected_instance":b["instance"],"expected_policy_version":0,
        "request_id":"original","operation":{"kind":"create","work_kind":"read_only","outcome":mint_random_hex(8).unwrap()}});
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
    req["action"] = json!("work.submit");
    if view["requires_confirm"] == true {
        req["approve"] = json!(true);
        req["operation_id"] = view["operation_id"].clone();
        req["revision"] = view["revision"].clone();
    }
    req["review_id"] = view["review_id"].clone();
    req
}
fn denied(s: &mut Store, r: Value) {
    assert!(s
        .execute_control(ControlCommand::Work(conversation(r)))
        .is_err());
}
#[test]
fn v26_project_assignee_is_client_scoped_and_binds_one_live_appointment() {
    let (fixture, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    let mut query = req.clone();
    query["request_id"] = json!("scope-query");
    query["action"] = json!("work.submit");
    query["operation"] = json!({"kind":"query"});
    let mut pair = |label, permissions| {
        let d = internal(
            &mut s,
            conversation(
                json!({"action":"pair","project":"app","label":label,"permissions":permissions}),
            ),
        );
        sha256_hex(d["token"].as_str().unwrap())
    };
    let a = pair("a", json!(["read", "create", "confirm"]));
    let b = pair("b", json!(["read", "create", "confirm"]));
    let reader = pair("r", json!(["read"]));
    let send = |request: Value, device: &str| W::Conversation {
        request,
        device: Some(device.to_owned()),
    };
    assert!(internal(&mut s, send(query.clone(), &reader))
        .get("candidates")
        .is_none());
    let roster = internal(&mut s, send(query.clone(), &a));
    let rows = roster["candidates"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0]["identity"].is_null() && rows[0]["agent"].is_null());
    req["operation"]["assignee_ref"] = rows[0]["assignee_ref"].clone();
    assert!(req["operation"]["assignee_ref"].is_string());
    assert!(s
        .execute_control(ControlCommand::Work(send(req.clone(), &b)))
        .is_err());
    let review = internal(&mut s, send(req.clone(), &a));
    assert_eq!(review["card"]["assignee_name"], rows[0]["name"]);
    write(&mut s, "app", json!({"action":"leave","agent":"2"}));
    write(
        &mut s,
        "app",
        json!({"action":"join","agent":"2","harness":"codex"}),
    );
    assert!(s
        .execute_control(ControlCommand::Work(send(approved(&req, &review), &a)))
        .is_err());
    assert!(s
        .execute_control(ControlCommand::Work(send(req.clone(), &a)))
        .is_err());
    let fresh = internal(&mut s, send(query, &a));
    req["operation"]["assignee_ref"] = fresh["candidates"][0]["assignee_ref"].clone();
    let review = internal(&mut s, send(req.clone(), &a));
    let commit = approved(&req, &review);
    let issued = internal(&mut s, send(commit.clone(), &a));
    assert_eq!(issued["status"], "done");
    assert_eq!(internal(&mut s, send(commit, &a)), issued);
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
    let id:String=fixture.db().query_row("SELECT constraints_json->>'$.resolved_assignee.agent' FROM order_dispatch WHERE order_id=?", [issued["order_id"].as_str().unwrap()],|r|r.get(0)).unwrap();
    assert_eq!(id, "2");
}

#[test]
fn v26_preview_is_private_and_checks_the_reviewed_operation_board_and_policy() {
    let (f, mut s, mut r) = setup();
    denied(&mut s, r.clone());
    allow(&mut s, &mut r);
    let view = internal(&mut s, conversation(r.clone()));
    assert_eq!(view["card"]["action"], "create");
    assert_eq!(view["card"]["outcome"], r["operation"]["outcome"]);
    assert_eq!(view["card"]["may_start"], true);
    assert_eq!(view, internal(&mut s, conversation(r.clone())));
    assert!(view["review_id"].is_string());
    let old = approved(&r, &view);
    let mut altered = old.clone();
    altered["operation"]["outcome"] = json!(mint_random_hex(10).unwrap());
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
    let done = internal(&mut s, conversation(sent.clone()));
    assert_eq!(done["review_id"], fresh["review_id"]);
    drop(s);
    let mut s = f.open();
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
fn v26_legacy_receipt_is_read_only_and_new_legacy_text_is_rejected() {
    let (f, mut s, mut r) = setup();
    allow(&mut s, &mut r);
    let old = json!({"action":"send","project":"app","text":mint_random_hex(20).unwrap(),"use_host":false,"request_id":"legacy"});
    let saved = json!({"instance":r["expected_instance"],"request_id":"legacy","project":"app","operation_id":"prior","status":"running",
        "pending":[{"action":"create","idempotency_key":"existing"}]});
    for action in ["preview", "send"] {
        let mut req = old.clone();
        req["action"] = json!(action);
        assert_eq!(
            s.execute_control(ControlCommand::Work(conversation(req)))
                .unwrap_err()
                .code(),
            "structured_action_required"
        );
    }
    f.db()
        .execute(
            "INSERT INTO secretary_requests VALUES('prior','legacy',?,?,0)",
            params![old.to_string(), saved.to_string()],
        )
        .unwrap();
    for action in ["send", "preview"] {
        let mut req = old.clone();
        req["action"] = json!(action);
        let view = internal(&mut s, conversation(req));
        assert_eq!(view["status"], "running");
        assert_eq!(view["operation_id"], "prior");
    }
    assert_eq!(board(&mut s)["orders"], json!([]));
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM dispatch_sources", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn v26_operation_rejects_unbound_targets_and_separates_decision_from_preview() {
    let (_f, mut s, mut r) = setup();
    allow(&mut s, &mut r);
    for op in [
        json!({"kind":"answer","order_id":"x","order_version":1,"question_id":"q","revision":1,"note":"n"}),
        json!({"kind":"query","project":"app"}),
        json!({"kind":"create","outcome":"a","project_ref":r["expected_instance"],"work_kind":"read_only"}),
        json!({"kind":"create","outcome":"a","work_kind":"read_only","write_scope":{"mode":"restricted","allow":["."]}}),
        json!({"kind":"move","order_id":"x","order_version":1,"position":1}),
        json!({"kind":"runtime.set"}),
    ] {
        let mut invalid = r.clone();
        invalid["operation"] = op;
        denied(&mut s, invalid);
    }
    for key in [
        "use_host",
        "id",
        "project_read",
        "_device",
        "expected_version",
    ] {
        let mut invalid = r.clone();
        invalid[key] = json!(true);
        denied(&mut s, invalid);
    }
    let current = board(&mut s);
    r["operation"] = json!({"kind":"automatic","expected_version":current["version"],"on":false});
    let view = internal(&mut s, conversation(r.clone()));
    assert_eq!(view["requires_confirm"], true);
    assert_eq!(board(&mut s)["automatic"], true);
    let sent = approved(&r, &view);
    for key in ["approve", "operation_id", "revision", "review_id"] {
        let mut wrong = sent.clone();
        wrong.as_object_mut().unwrap().remove(key);
        denied(&mut s, wrong);
    }
    let done = internal(&mut s, conversation(sent.clone()));
    assert_eq!(done["approved"], true);
    assert_eq!(board(&mut s)["automatic"], false);
    assert_eq!(internal(&mut s, conversation(sent.clone())), done);
    let mut reversed = sent;
    reversed["approve"] = json!(false);
    denied(&mut s, reversed);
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
        .contains(&json!("project_stopped")));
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
fn v26_resident_or_paused_projects_never_wake_from_a_device_grant() {
    let (f, mut s, mut r) = setup();
    allow(&mut s, &mut r);
    write(&mut s, "app", json!({"action":"automatic","on":false}));
    let pair = internal(
        &mut s,
        conversation(
            json!({"action":"pair","project":"app","label":"p","permissions":["read","create"]}),
        ),
    );
    let send = |request: Value| W::Conversation {
        request,
        device: Some(sha256_hex(pair["token"].as_str().unwrap())),
    };
    let review = internal(&mut s, send(r.clone()));
    assert_eq!(review["card"]["may_start"], false);
    let submit = approved(&r, &review);
    denied(&mut s, submit.clone());
    let out = s
        .execute_control(ControlCommand::Work(send(submit.clone())))
        .unwrap();
    assert!(out.wake.is_none() && out.events.is_empty());
    assert_eq!(out.value["status"], "waiting");
    assert_eq!(
        out.value["blocked"],
        "project_execution_authorization_required"
    );
    assert!(internal(&mut s, W::Next).is_null());
    drop(s);
    let mut s = f.open();
    assert_eq!(out.value, internal(&mut s, send(submit)));
    assert!(internal(&mut s, W::Next).is_null());
    let count = f
        .db()
        .query_row(
            "SELECT count(*) FROM dispatch_call_items m JOIN dispatch_sources s ON s.id=m.source_id
      WHERE s.sealed=1 AND m.api_ref IS NOT NULL AND s.device=?",
            [pair["device_id"].as_str().unwrap()],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(board(&mut s)["orders"], json!([]));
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

fn inquiry(s: &mut Store, scope: &Value, key: &str) -> Value {
    let mut q = json!({"action":"inquiry.preview","request_id":key,"project":"app",
        "expected_instance":scope["expected_instance"],"text":format!("question {key}")});
    let preview = internal(s, delegation(q.clone()));
    assert_eq!(preview["source"]["leader"]["address"]["id"], "1");
    q["action"] = json!("inquiry.send");
    q["confirm"] = json!(true);
    q["review_id"] = preview["review_id"].clone();
    q
}
fn respond(s: &mut Store, item: &Value, text: &str) -> Value {
    let q = json!({"action":"send","text":text,"request_id":text,"to":[item["source"]["secretary"]["address"]],
        "reply_to":item["delivery"]["message_id"]});
    s.execute("1", &json!({"op":"direct","request":q}))
        .unwrap()
        .0
}
#[test]
fn inquiry_threads_require_fresh_confirmation_and_only_forward_the_first_exact_reply() {
    let (f, mut s, mut scope) = setup();
    let preview = json!({"action":"inquiry.preview","request_id":"no","project":"app",
        "expected_instance":scope["expected_instance"],"text":"ignored"});
    assert!(s
        .execute_control(ControlCommand::Work(delegation(preview)))
        .is_err());
    allow(&mut s, &mut scope);
    let first = inquiry(&mut s, &scope, "alpha");
    for (attr, val) in [
        ("confirm", json!(false)),
        ("request_id", json!("different")),
        ("text", json!("new")),
    ] {
        let mut stale = first.clone();
        stale[attr] = val;
        assert!(s
            .execute_control(ControlCommand::Work(delegation(stale)))
            .is_err());
    }
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM direct_envelopes", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let a = internal(&mut s, delegation(first.clone()));
    assert_eq!(a["status"], "waiting_member");
    let second = inquiry(&mut s, &scope, "beta");
    let b = internal(&mut s, delegation(second));
    assert_ne!(a["matter_id"], b["matter_id"]);
    drop(s);
    let mut s = f.open();
    assert_eq!(a, internal(&mut s, delegation(first)));
    let private = internal(
        &mut s,
        conversation(
            json!({"action":"pair","label":"desk","project":"app","permissions":["read"]}),
        ),
    );
    let remote = |op: &str| W::Conversation {
        request: json!({"action":op,"project":"app"}),
        device: Some(sha256_hex(private["token"].as_str().unwrap())),
    };
    let waiting = internal(
        &mut s,
        conversation(json!({"action":"matters","project":"app"})),
    );
    assert_eq!(waiting["matters"].as_array().unwrap().len(), 2);
    assert!(!internal(&mut s, remote("matters"))
        .to_string()
        .contains("question alpha"));
    let reply = respond(&mut s, &b, "beta private answer");
    respond(&mut s, &b, "not part of initial answer");
    let messages = |item: &Value| {
        conversation(json!({"action":"messages","project":"app","matter_id":item["matter_id"]}))
    };
    let returned = internal(&mut s, messages(&b));
    assert_eq!(returned["messages"].as_array().unwrap().len(), 3);
    let body = &returned["messages"][2]["body"];
    assert_eq!(body["author"]["address"]["id"], "1");
    assert_eq!(body["reply_to"], b["message_id"]);
    assert_eq!(body["observed_ms"], reply["created_ms"]);
    assert!(body["text"]
        .as_str()
        .unwrap()
        .contains("beta private answer"));
    for out in [
        internal(&mut s, messages(&a)),
        internal(&mut s, remote("messages")),
        internal(&mut s, remote("matters")),
        internal(
            &mut s,
            delegation(json!({"action":"context","project":"app"})),
        ),
    ] {
        assert!(!out.to_string().contains("beta private answer"));
    }
    let result = internal(
        &mut s,
        conversation(json!({"action":"cancel","project":"app",
        "request_id":"stop","matter_id":a["matter_id"],"revision":1})),
    );
    assert_eq!(result["state"], "cancelled");
    assert_eq!(result["receipt"]["delivery"], a["delivery"]);
    respond(&mut s, &a, "late answer");
    assert!(!internal(&mut s, messages(&a))
        .to_string()
        .contains("late answer"));
    assert_eq!(board(&mut s)["orders"], json!([]));
}
#[test]
fn inquiry_turns_do_not_cross_a_change_of_appointment_or_authority() {
    let (_f, mut s, mut scope) = setup();
    allow(&mut s, &mut scope);
    let q = inquiry(&mut s, &scope, "sent");
    let a = internal(&mut s, delegation(q));
    let stale = inquiry(&mut s, &scope, "stale");
    write(&mut s, "app", json!({"action":"leader","agent":"2"}));
    assert!(s
        .execute_control(ControlCommand::Work(delegation(stale)))
        .is_err());
    respond(&mut s, &a, "old office");
    write(&mut s, "app", json!({"action":"leader","agent":"1"}));
    let q = inquiry(&mut s, &scope, "after");
    let b = internal(&mut s, delegation(q));
    internal(
        &mut s,
        delegation(json!({"action":"access","enabled":false,"project":"app",
        "instance":scope["expected_instance"],"version":scope["expected_policy_version"]})),
    );
    respond(&mut s, &b, "revoked");
    let messages = internal(
        &mut s,
        conversation(json!({"action":"messages","project":"app"})),
    );
    assert!(!messages.to_string().contains("old office"));
    assert!(!messages.to_string().contains("revoked"));
}

#[test]
fn v26_versions_bind_move_answer_and_rework_to_the_right_order() {
    let (_fixture, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    let first = write(&mut s, "app", goal());
    let second = write(&mut s, "app", goal());
    req["action"] = json!("work.submit");
    req["operation"] = json!({"kind":"query"});
    let initial = internal(&mut s, conversation(req.clone()));
    let id = second["id"].clone();
    assert_eq!(initial["orders"][0]["order_id"], first["id"]);
    assert_eq!(initial["orders"][1]["order_id"], id);
    req["request_id"] = json!("move");
    req["operation"] = json!({"kind":"move","order_id":id,"position":1,
        "order_version":initial["orders"][1]["order_version"],"board_version":initial["board_version"]});
    let mut stale = req.clone();
    stale["operation"]["order_version"] = json!(999);
    denied(&mut s, stale);
    let moved = internal(&mut s, conversation(req.clone()));
    assert_eq!(moved["id"], id);
    assert_eq!(moved, internal(&mut s, conversation(req.clone())));
    req["request_id"] = json!("again");
    denied(&mut s, req.clone());
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order"]["id"], id);
    complete(&mut s, &job, json!({"action":"wait","note":"f"}));
    let waiting = board(&mut s)["orders"][0].clone();
    assert_eq!(waiting["state"], "WAITING");
    req["request_id"] = json!("answer");
    req["operation"] =
        json!({"kind":"answer","order_id":id,"order_version":waiting["version"],"note":"a"});
    let answered = internal(&mut s, conversation(req.clone()));
    assert_eq!(answered["id"], id);
    assert_eq!(answered, internal(&mut s, conversation(req.clone())));
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order"]["id"], id);
    complete(&mut s, &job, json!({"action":"submit","evidence":"e"}));
    req["request_id"] = json!("progress");
    req["operation"] = json!({"kind":"query"});
    let status = internal(&mut s, conversation(req.clone()));
    let submission = &status["orders"][0]["submission_version"];
    assert!(submission.is_number());
    req["request_id"] = json!("rework");
    req["operation"] = json!({"kind":"rework","order_id":id,"submission_version":0,"note":"r"});
    denied(&mut s, req.clone());
    req["operation"]["submission_version"] = submission.clone();
    let rework = internal(&mut s, conversation(req.clone()));
    assert_eq!(rework["id"], id);
    assert_eq!(rework, internal(&mut s, conversation(req)));
    assert_eq!(board(&mut s)["orders"][0]["state"], "READY");
}

#[test]
fn v26_project_execution_is_rechecked_after_dispatch_before_child_claim() {
    let (fixture, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    let pair = internal(
        &mut s,
        conversation(
            json!({"action":"pair","project":"app","label":"p","permissions":["read","create"]}),
        ),
    );
    req["action"] = json!("work.submit");
    req["operation"] = json!({"kind":"create","work_kind":"read_only","outcome":"a",
        "scope":"s","acceptance":"a","verification":"v"});
    let done = internal(
        &mut s,
        W::Conversation {
            request: req.clone(),
            device: Some(sha256_hex(pair["token"].as_str().unwrap())),
        },
    );
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order"]["id"], done["order_id"]);
    complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"w","actions":[
        {"action":"create","owner":"2","outcome":"c","scope":"c","acceptance":"v"}]}),
    );
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 2);
    internal(
        &mut s,
        delegation(
            json!({"action":"access","version":1,"project":"app","instance":req["expected_instance"],"enabled":false}),
        ),
    );
    drop(s);
    let mut s = fixture.open();
    assert!(internal(&mut s, W::Next).is_null());
    let current = board(&mut s);
    assert!(
        current["orders"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["dispatch_blocker"] == "project_execution_authorization_required"),
        "{current}"
    );
}

#[test]
fn v26_before_dispatch_requires_the_original_device_and_confirm() {
    let (fixture, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    req["operation"]["review"] = json!("before_dispatch");
    let mut pair = |label, permissions| {
        let d = internal(
            &mut s,
            conversation(
                json!({"action":"pair","project":"app","label":label,"permissions":permissions}),
            ),
        );
        sha256_hex(d["token"].as_str().unwrap())
    };
    let creator = pair("c", json!(["read", "create"]));
    let authorized = pair("a", json!(["read", "create", "confirm"]));
    let other = pair("b", json!(["read", "create", "confirm"]));
    let send = |request: Value, device: &str| W::Conversation {
        request,
        device: Some(device.to_owned()),
    };
    let preview = internal(&mut s, send(req.clone(), &creator));
    assert!(s
        .execute_control(ControlCommand::Work(send(
            approved(&req, &preview),
            &creator
        )))
        .is_err());
    let view = internal(&mut s, send(req.clone(), &authorized));
    let mut decision = approved(&req, &view);
    assert!(s
        .execute_control(ControlCommand::Work(send(decision.clone(), &other)))
        .is_err());
    drop(s);
    let mut s = fixture.open();
    assert!(s
        .execute_control(ControlCommand::Work(send(decision.clone(), &authorized)))
        .is_err());
    let fresh = internal(&mut s, send(req.clone(), &authorized));
    decision = approved(&req, &fresh);
    decision["approve"] = json!(false);
    let declined = internal(&mut s, send(decision.clone(), &authorized));
    assert_eq!(declined["status"], "declined");
    assert_eq!(
        declined,
        internal(&mut s, send(decision.clone(), &authorized))
    );
    decision["approve"] = json!(true);
    assert!(s
        .execute_control(ControlCommand::Work(send(decision, &authorized)))
        .is_err());
    assert_eq!(board(&mut s)["orders"], json!([]));
}

#[test]
fn v26_signed_question_requires_current_revision_and_text_answer_wakes_once() {
    let fixture = Fixture::new();
    let mut s = fixture.open();
    let q = s
        .execute(
            "1",
            &json!({"op":"ask_human","prompt":mint_random_hex(12).unwrap()}),
        )
        .unwrap()
        .0;
    let uid = user(&mut s, "demo", json!({"action":"list"}))["instance"].clone();
    let access = internal(
        &mut s,
        delegation(
            json!({"action":"access","project":"demo","instance":uid,"enabled":true,"version":0}),
        ),
    );
    let mut req = json!({"action":"work.submit","requires":"conversation.actions.v2",
        "project":"demo","expected_instance":uid,"expected_policy_version":access["version"],
        "request_id":"answer-q","operation":{"kind":"answer","question_id":q["question_id"],
        "revision":999,"note":mint_random_hex(12).unwrap()}});
    denied(&mut s, req.clone());
    req["operation"]["revision"] = q["submission_id"].clone();
    let answer = s
        .execute_control(ControlCommand::Work(conversation(req.clone())))
        .unwrap();
    assert_eq!(answer.value["status"], "answered");
    assert!(answer.wake.is_some());
    drop(s);
    let mut s = fixture.open();
    let replay = s
        .execute_control(ControlCommand::Work(conversation(req)))
        .unwrap();
    assert_eq!(answer.value, replay.value);
    assert!(replay.wake.is_none());
}

#[test]
fn v26_execution_scope_blocks_preview_and_receipt_before_first_claim() {
    let (_fixture, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    write(&mut s, "app", json!({"action":"leave","agent":"2"}));
    req["operation"]["work_kind"] = json!("change");
    let review = internal(&mut s, conversation(req.clone()));
    assert_eq!(review["card"]["may_start"], false);
    assert_eq!(review["card"]["blocked"], "missing_implementation_member");
    let sent = approved(&req, &review);
    let issued = internal(&mut s, conversation(sent.clone()));
    assert_eq!(issued["blocked"], review["card"]["blocked"]);
    assert_eq!(issued["claimed"], false);
    assert_eq!(
        board(&mut s)["orders"][0]["dispatch_blocker"],
        issued["blocked"]
    );
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(issued, internal(&mut s, conversation(sent)));
}

#[test]
fn v26_reviewed_timing_and_reserved_decision_are_persisted_on_the_actual_root() {
    let (_f, mut s, mut r) = setup();
    allow(&mut s, &mut r);
    r["operation"]["meeting_when"] = json!("after_work");
    r["operation"]["reserve_decision"] = json!(true);
    let view = internal(&mut s, conversation(r.clone()));
    let mut changed = approved(&r, &view);
    changed["operation"]["reserve_decision"] = json!(false);
    denied(&mut s, changed);
    let sent = approved(&r, &view);
    let receipt = internal(&mut s, conversation(sent));
    let b = board(&mut s);
    let order = &b["orders"][0];
    assert_eq!(order["id"], receipt["order_id"]);
    assert_eq!(order["meeting_after"], true);
    assert_eq!(order["meeting_decision"], true);
}

#[test]
fn inquiry_recovery_fences_a_delayed_send_and_replays_an_issued_receipt() {
    let (f, mut s, mut scope) = setup();
    allow(&mut s, &mut scope);
    let recover = |q: &Value| {
        json!({"action":"inquiry.recover","project":"app",
        "expected_instance":scope["expected_instance"],"request_id":q["request_id"]})
    };
    let late = inquiry(&mut s, &scope, "early-recovery");
    let mut foreign = recover(&late);
    foreign["expected_instance"] = json!("recreated");
    assert!(s
        .execute_control(ControlCommand::Work(delegation(foreign)))
        .is_err());
    let retired = internal(&mut s, delegation(recover(&late)));
    assert_eq!(retired["reason"], "inquiry_not_reserved");
    drop(s);
    let mut s = f.open();
    assert_eq!(internal(&mut s, delegation(recover(&late))), retired);
    assert!(s
        .execute_control(ControlCommand::Work(delegation(late)))
        .is_err());
    let issued = inquiry(&mut s, &scope, "late-recovery");
    let receipt = internal(&mut s, delegation(issued.clone()));
    assert_eq!(internal(&mut s, delegation(recover(&issued))), receipt);
    assert_eq!(internal(&mut s, delegation(issued)), receipt);
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM direct_envelopes", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}
