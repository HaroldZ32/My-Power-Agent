//! Opaque inputs at the authenticated action boundary. No hosted turn is
//! needed to test registration, project authority or the send fence.
use super::*;

fn pair(s: &mut Store, project: &str, permissions: Value) -> (String, Value) {
    let pair = internal(
        s,
        conversation(json!({"action":"pair","project":project,
        "label":mint_random_hex(8).unwrap(),"permissions":permissions})),
    );
    (
        sha256_hex(pair["token"].as_str().unwrap()),
        pair["device_id"].clone(),
    )
}

fn send(request: &Value, device: &str) -> W {
    W::Conversation {
        request: request.clone(),
        device: Some(device.to_owned()),
    }
}

fn denied_on_device(s: &mut Store, request: &Value, device: &str) {
    let e = s
        .execute_control(ControlCommand::Work(send(request, device)))
        .unwrap_err();
    assert_eq!(e.code(), "project_execution_authorization_required");
}

fn resident(s: &mut Store, mut req: Value) -> Value {
    req["version"] = user(s, "demo", json!({"action":"list"}))["version"].clone();
    req["request_id"] = json!(mint_random_hex(8).unwrap());
    s.execute(
        "1",
        &json!({"op":"project_plan","action":"work","request":req}),
    )
    .unwrap()
    .0
}

fn demo(s: &mut Store) -> Value {
    let uid = user(s, "demo", json!({"action":"list"}))["instance"].clone();
    let auth = internal(
        s,
        delegation(json!({"action":"access","project":"demo","instance":uid,
        "enabled":true,"version":0})),
    );
    json!({"action":"work.submit","requires":"conversation.actions.v2","project":"demo",
        "expected_instance":uid,"expected_policy_version":auth["version"],
        "request_id":mint_random_hex(8).unwrap(),"operation":{"kind":"create",
        "work_kind":"read_only","scope":"s","acceptance":"a","verification":"v",
        "outcome":mint_random_hex(8).unwrap()}})
}

#[test]
fn paired_automatic_cannot_grant_execution_or_release_local_pause() {
    let (f, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    let b = write(&mut s, "app", json!({"action":"automatic","on":false}));
    req["operation"] = json!({"kind":"automatic","expected_version":b["version"],"on":true});
    for permissions in [
        json!(["read", "automatic", "confirm"]),
        json!(["read", "automatic", "confirm", "model"]),
    ] {
        let (d, _) = pair(&mut s, "app", permissions);
        denied_on_device(&mut s, &req, &d);
        let mut stale = req.clone();
        stale["action"] = json!("work.submit");
        stale["approve"] = json!(true);
        denied_on_device(&mut s, &stale, &d);
    }
    assert_eq!(board(&mut s)["automatic"], false);
    assert_eq!(
        f.db()
            .query_row(
                "SELECT count(*) FROM project_pauses WHERE actor='0'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn paired_responses_and_rework_require_a_project_executor() {
    let f = Fixture::new();
    let mut s = f.open();
    let mut req = demo(&mut s);
    let (d, _) = pair(&mut s, "demo", json!(["read", "answer", "rework"]));
    let q = s
        .execute(
            "1",
            &json!({"op":"ask_human","prompt":mint_random_hex(12).unwrap()}),
        )
        .unwrap()
        .0;
    req["operation"] = json!({"kind":"answer","question_id":q["question_id"],"revision":q["submission_id"],"note":"v"});
    denied_on_device(&mut s, &req, &d);
    let id = write(&mut s, "demo", goal())["id"].clone();
    let start = resident(&mut s, json!({"action":"start","id":id}));
    resident(
        &mut s,
        json!({"action":"wait","id":id,"attempt":start["attempt"],"note":"n"}),
    );
    let wait = user(&mut s, "demo", json!({"action":"list"}))["orders"][0].clone();
    let mut answer = req.clone();
    answer["request_id"] = json!("a");
    answer["operation"] =
        json!({"kind":"answer","order_id":id,"order_version":wait["version"],"note":"a"});
    denied_on_device(&mut s, &answer, &d);
    write(
        &mut s,
        "demo",
        json!({"action":"answer","id":id,"note":"a"}),
    );
    let start = resident(&mut s, json!({"action":"start","id":id}));
    resident(
        &mut s,
        json!({"action":"submit","id":id,"attempt":start["attempt"],"evidence":"e"}),
    );
    let report = user(&mut s, "demo", json!({"action":"list"}))["orders"][0].clone();
    let mut rework = req.clone();
    rework["request_id"] = json!("r");
    rework["operation"] =
        json!({"kind":"rework","order_id":id,"submission_version":report["version"],"note":"r"});
    denied_on_device(&mut s, &rework, &d);
    write(&mut s, "demo", json!({"action":"automatic","on":false}));
    denied_on_device(&mut s, &req, &d);
    denied_on_device(&mut s, &rework, &d);
    assert_eq!(
        user(&mut s, "demo", json!({"action":"list"}))["orders"][0]["state"],
        "SUBMITTED"
    );
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    let result = s
        .execute_control(ControlCommand::Work(send(&req, &d)))
        .unwrap();
    assert!(result.wake.is_some());
    assert!(s
        .execute_control(ControlCommand::Work(send(&req, &d)))
        .unwrap()
        .wake
        .is_none());
    let updated = s
        .execute_control(ControlCommand::Work(send(&rework, &d)))
        .unwrap();
    assert_eq!(
        updated
            .events
            .iter()
            .filter(|e| e.kind == "work_inbox")
            .count(),
        1
    );
}

#[test]
fn resident_api_wait_resumes_once_after_local_start_and_fences_revoked_device() {
    let f = Fixture::new();
    let mut s = f.open();
    let r = demo(&mut s);
    let (d, _) = pair(&mut s, "demo", json!(["read", "create"]));
    let (revoked, id) = pair(&mut s, "demo", json!(["read", "create"]));
    let first = internal(&mut s, send(&r, &d));
    assert_eq!(first["status"], "waiting");
    let old = internal(&mut s, send(&r, &revoked));
    assert_eq!(old["status"], "waiting");
    internal(
        &mut s,
        conversation(json!({"action":"unpair","project":"demo","device_id":id})),
    );
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    assert_eq!(internal(&mut s, send(&r, &d)), first);
    let pending = || W::ResidentPending {
        project: "demo".into(),
        agent: "1".into(),
    };
    assert_eq!(internal(&mut s, pending())["work"], false);
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    let result = internal(&mut s, send(&r, &d));
    assert_eq!(result["operation_id"], first["operation_id"]);
    assert_eq!(result["status"], "done", "{result}");
    assert!(result["order_id"].is_string());
    internal(&mut s, W::Recover);
    assert_eq!(internal(&mut s, send(&r, &d)), result);
    assert_eq!(
        user(&mut s, "demo", json!({"action":"list"}))["orders"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(internal(&mut s, pending())["work"], true);
    let start = resident(&mut s, json!({"action":"start","id":result["order_id"]}));
    assert!(start["attempt"].is_string());
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn api_dependencies_follow_actual_submission_and_acceptance_in_original_scope() {
    let (f, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    let (d, _) = pair(&mut s, "app", json!(["read", "create"]));
    let (other, _) = pair(&mut s, "app", json!(["read", "create"]));
    req["action"] = json!("work.submit");
    req["operation"]["scope"] = json!("s");
    req["operation"]["acceptance"] = json!("a");
    req["operation"]["verification"] = json!("v");
    let root = internal(&mut s, send(&req, &d));
    let dep = |kind: &str| {
        let mut op = req.clone();
        op["request_id"] = json!(kind);
        op["operation"]["after"] = json!([{"operation_id":root["operation_id"],"receipt":kind}]);
        op
    };
    let (a, b) = (dep("submitted"), dep("accepted"));
    assert!(s
        .execute_control(ControlCommand::Work(send(&a, &other)))
        .is_err());
    let first = internal(&mut s, send(&a, &d));
    let second = internal(&mut s, send(&b, &d));
    assert_eq!(first["blocked"], "dependency_receipt_required");
    unrelated(&mut s);
    assert_eq!(internal(&mut s, send(&a, &d)), first);
    assert_eq!(internal(&mut s, send(&b, &d)), second);
    let job = internal(&mut s, W::Next);
    let run = job["run"].as_str().unwrap().to_owned();
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"submit","evidence":"e"}),
        },
    );
    assert_eq!(internal(&mut s, send(&a, &d)), first);
    internal(&mut s, W::Finish { run });
    let submitted = internal(&mut s, send(&a, &d));
    assert_eq!(submitted["operation_id"], first["operation_id"]);
    assert!(submitted["order_id"].is_string(), "{submitted}");
    assert_eq!(internal(&mut s, send(&b, &d)), second);
    write(
        &mut s,
        "app",
        json!({"action":"accept","id":root["order_id"],"note":"a"}),
    );
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    let accepted = internal(&mut s, send(&b, &d));
    assert_eq!(accepted["operation_id"], second["operation_id"]);
    assert!(accepted["order_id"].is_string(), "{accepted}");
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 3);
}

fn managed() -> (Fixture, Store, Value, String, Value) {
    let (f, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    let auth = internal(
        &mut s,
        delegation(
            json!({"action":"profile","role":"manager","version":req["expected_policy_version"],
        "profile":{"harness":"pi","model":"fixture/manager"}}),
        ),
    );
    req["expected_policy_version"] = auth["version"].clone();
    internal(
        &mut s,
        direct(json!({"action":"appoint","epoch":0,"agent":"3","projects":["app"]})),
    );
    let (d, id) = pair(&mut s, "app", json!(["read", "create", "confirm"]));
    req["action"] = json!("work.submit");
    (f, s, req, d, id)
}

fn manager(s: &mut Store, phase: &str, ticket: &Value) -> Value {
    internal(
        s,
        delegation(json!({"action":"manager.queue","phase":phase,"ticket":ticket})),
    )
}

#[test]
fn manager_uses_project_authority_and_original_api_attempt_across_restarts() {
    for review in [false, true] {
        let (f, mut s, mut req, d, _) = managed();
        write(&mut s, "app", json!({"action":"automatic","on":false}));
        let mut preview = req.clone();
        preview["action"] = json!("work.preview");
        let card = internal(&mut s, send(&preview, &d));
        req = approved(&preview, &card);
        let waiting = internal(&mut s, send(&req, &d));
        assert_eq!(waiting["status"], "waiting");
        assert_eq!(manager(&mut s, "pending", &Value::Null), json!([]));
        write(&mut s, "app", json!({"action":"automatic","on":true}));
        let registered = internal(&mut s, send(&req, &d));
        assert_eq!(registered["operation_id"], waiting["operation_id"]);
        assert_eq!(
            registered["status"], "dispatched_to_manager",
            "{registered}"
        );
        let target = manager(&mut s, "pending", &Value::Null)[0].clone();
        drop(s);
        let mut s = f.open();
        let ticket = manager(&mut s, "inspect", &target)["ticket"].clone();
        assert_eq!(ticket["project_api"], true);
        assert_eq!(ticket["operation_id"], registered["operation_id"]);
        assert_eq!(manager(&mut s, "send", &ticket)["sent"], true);
        assert!(s
            .execute_control(ControlCommand::Work(delegation(
                json!({"action":"manager.queue","phase":"send","ticket":ticket})
            )))
            .is_err());
        let submit = json!({"action":"manager.queue","phase":"tool","ticket":ticket,
            "actor":ticket["manager"],"tool":"manager_submit","args":{"operation_id":ticket["operation_id"],
            "assignee_ref":ticket["assignee_ref"],"recommendation":if review{"needs_review"}else{"as_requested"}}});
        assert_eq!(
            internal(&mut s, delegation(submit.clone()))["recorded"],
            true
        );
        drop(s);
        let mut s = f.open();
        let saved = manager(&mut s, "pending", &Value::Null)[0].clone();
        assert_eq!(saved["received"], true);
        manager(&mut s, "finish", &saved);
        if review {
            let card = internal(&mut s, send(&preview, &d));
            assert_eq!(card["requires_confirm"], true);
            assert_eq!(card["revision"], 2);
            assert_eq!(board(&mut s)["orders"], json!([]));
            let mut vote = approved(&preview, &card);
            let accepted = internal(&mut s, send(&vote, &d));
            assert_eq!(accepted, internal(&mut s, send(&vote, &d)));
            vote["approve"] = json!(false);
            assert!(s
                .execute_control(ControlCommand::Work(send(&vote, &d)))
                .is_err());
        }
        assert_eq!(internal(&mut s, delegation(submit))["replay"], true);
        manager(&mut s, "finish", &saved);
        let done = internal(&mut s, send(&req, &d));
        assert_eq!(done["status"], "done", "{done}");
        assert_eq!(done["operation_id"], waiting["operation_id"]);
        assert_eq!(board(&mut s)["orders"][0]["id"], done["order_id"]);
        assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
        assert_eq!(manager(&mut s, "pending", &Value::Null), json!([]));
    }
}

#[test]
fn manager_never_sends_after_project_stop_or_revocation() {
    let (_f, mut s, req, d, id) = managed();
    internal(&mut s, send(&req, &d));
    let target = manager(&mut s, "pending", &Value::Null)[0].clone();
    let ticket = manager(&mut s, "inspect", &target)["ticket"].clone();
    write(&mut s, "app", json!({"action":"automatic","on":false}));
    let send_again =
        || delegation(json!({"action":"manager.queue","phase":"send","ticket":ticket}));
    assert!(s
        .execute_control(ControlCommand::Work(send_again()))
        .is_err());
    assert_eq!(
        manager(&mut s, "inspect", &target)["update"]["status"],
        "waiting"
    );
    write(&mut s, "app", json!({"action":"automatic","on":true}));
    internal(
        &mut s,
        conversation(json!({"action":"unpair","project":"app","device_id":id})),
    );
    assert!(s
        .execute_control(ControlCommand::Work(send_again()))
        .is_err());
    let blocked = manager(&mut s, "inspect", &target);
    assert_eq!(blocked["update"]["status"], "denied");
    assert_eq!(manager(&mut s, "pending", &Value::Null), json!([]));
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(board(&mut s)["orders"], json!([]));
}

fn setting(s: &mut Store, mut action: Value) -> Value {
    action["version"] = internal(s, delegation(json!({"action":"status"})))["version"].clone();
    internal(s, delegation(action))["version"].clone()
}

fn unrelated(s: &mut Store) -> Value {
    setting(s, json!({"action":"timezone","timezone":"UTC+08:00"}));
    setting(
        s,
        json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/secretary"}}),
    );
    let uid = user(s, "demo", json!({"action":"list"}))["instance"].clone();
    setting(
        s,
        json!({"action":"access","project":"demo","instance":uid,"enabled":true}),
    )
}

#[test]
fn api_grants_survive_unrelated_settings_for_waiting_and_issued_work_only() {
    let (f, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    req["action"] = json!("work.submit");
    let (d, _) = pair(&mut s, "app", json!(["read", "create"]));
    let issued = internal(&mut s, send(&req, &d));
    write(&mut s, "app", json!({"action":"automatic","on":false}));
    let mut later = req.clone();
    later["request_id"] = json!("later");
    let waiting = internal(&mut s, send(&later, &d));
    assert_eq!(
        waiting["blocked"],
        "project_execution_authorization_required"
    );
    let current = unrelated(&mut s);
    assert_eq!(internal(&mut s, send(&later, &d)), waiting);
    assert_eq!(internal(&mut s, send(&req, &d)), issued);
    let mut stale = req.clone();
    stale["request_id"] = json!("new");
    assert!(s
        .execute_control(ControlCommand::Work(send(&stale, &d)))
        .is_err());
    let mut changed = req.clone();
    changed["expected_policy_version"] = current.clone();
    changed["operation"]["outcome"] = json!(mint_random_hex(8).unwrap());
    assert!(s
        .execute_control(ControlCommand::Work(send(&changed, &d)))
        .is_err());
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    assert!(internal(&mut s, W::Next).is_null());
    write(&mut s, "app", json!({"action":"automatic","on":true}));
    let done = internal(&mut s, send(&later, &d));
    assert_eq!(done["operation_id"], waiting["operation_id"]);
    assert_eq!(done["status"], "done", "{done}");
    req["expected_policy_version"] = current;
    assert_eq!(internal(&mut s, send(&req, &d)), issued);
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 2);
    assert_eq!(internal(&mut s, W::Next)["order"]["id"], issued["order_id"]);
}

#[test]
fn api_grants_revoke_and_restore_never_revive_a_root_or_its_waiter() {
    for project in [true, false] {
        let (f, mut s, mut req) = setup();
        allow(&mut s, &mut req);
        req["action"] = json!("work.submit");
        let (d, _) = pair(&mut s, "app", json!(["read", "create"]));
        let issued = internal(&mut s, send(&req, &d));
        assert!(issued["order_id"].is_string());
        let mut later = req.clone();
        later["request_id"] = json!("later");
        later["operation"]["after"] =
            json!([{"operation_id":issued["operation_id"],"receipt":"submitted"}]);
        let waiting = internal(&mut s, send(&later, &d));
        assert_eq!(waiting["status"], "waiting");
        for enabled in [false, true] {
            let action = if project {
                json!({"action":"access","project":"app","instance":req["expected_instance"],"enabled":enabled})
            } else {
                json!({"action":"configure","policy":{"roots":{"app":"/tmp"},
                       "allow":if enabled{vec!["create"]}else{vec!["move"]}}})
            };
            req["expected_policy_version"] = setting(&mut s, action);
        }
        drop(s);
        let mut s = f.open();
        internal(&mut s, W::Recover);
        for r in [&req, &later] {
            assert!(s
                .execute_control(ControlCommand::Work(send(r, &d)))
                .is_err());
        }
        assert!(internal(&mut s, W::Next).is_null());
        assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
        req["request_id"] = json!("fresh");
        let fresh = internal(&mut s, send(&req, &d));
        assert_eq!(internal(&mut s, W::Next)["order"]["id"], fresh["order_id"]);
    }
}

#[test]
fn api_grants_first_manager_profile_unblocks_but_replacement_does_not_retarget() {
    for replace in [false, true] {
        let (f, mut s, mut req) = setup();
        allow(&mut s, &mut req);
        internal(
            &mut s,
            direct(json!({"action":"appoint","epoch":0,"agent":"3","projects":["app"]})),
        );
        let (d, _) = pair(&mut s, "app", json!(["read", "create", "confirm"]));
        req["action"] = json!("work.submit");
        let waiting = internal(&mut s, send(&req, &d));
        assert_eq!(
            waiting["blocked"], "manager_authorization_required",
            "{waiting}"
        );
        assert_eq!(manager(&mut s, "pending", &Value::Null), json!([]));
        unrelated(&mut s);
        assert_eq!(internal(&mut s, send(&req, &d)), waiting);
        let profile = |name| json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":name}});
        setting(&mut s, profile("fixture/manager"));
        let registered = internal(&mut s, send(&req, &d));
        assert_eq!(
            registered["status"], "dispatched_to_manager",
            "{registered}"
        );
        assert_eq!(registered["operation_id"], waiting["operation_id"]);
        let target = manager(&mut s, "pending", &Value::Null)[0].clone();
        assert_eq!(target["operation_id"], waiting["operation_id"]);
        drop(s);
        let mut s = f.open();
        internal(&mut s, W::Recover);
        if replace {
            setting(&mut s, profile("fixture/other"));
            setting(&mut s, profile("fixture/manager"));
            let denied = manager(&mut s, "inspect", &target);
            assert_eq!(denied["update"]["status"], "denied", "{denied}");
            assert_eq!(board(&mut s)["orders"], json!([]));
        } else {
            let inspected = manager(&mut s, "inspect", &target);
            let ticket = &inspected["ticket"];
            assert_eq!(
                inspected["service_version"],
                internal(&mut s, delegation(json!({"action":"status"})))["version"]
            );
            assert_eq!(manager(&mut s, "send", ticket)["sent"], true);
            setting(&mut s, json!({"action":"timezone","timezone":"UTC+01:00"}));
            assert_eq!(manager(&mut s, "live", ticket)["valid"], true);
            let submit = json!({"action":"manager.queue","phase":"tool","ticket":ticket,
                "actor":ticket["manager"],"tool":"manager_submit","args":{"operation_id":ticket["operation_id"],
                "assignee_ref":ticket["assignee_ref"],"recommendation":"needs_review"}});
            assert_eq!(internal(&mut s, delegation(submit))["recorded"], true);
            manager(&mut s, "finish", &target);
            let mut preview = req.clone();
            preview["action"] = json!("work.preview");
            preview["expected_policy_version"] =
                setting(&mut s, json!({"action":"timezone","timezone":"UTC+02:00"}));
            let card = internal(&mut s, send(&preview, &d));
            assert_eq!(card["policy_version"], preview["expected_policy_version"]);
            let submit = approved(&preview, &card);
            let done = internal(&mut s, send(&submit, &d));
            assert_eq!(done["status"], "done");
            assert_eq!(done["operation_id"], waiting["operation_id"]);
            assert_eq!(internal(&mut s, send(&req, &d)), done);
            assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
        }
        assert_eq!(manager(&mut s, "pending", &Value::Null), json!([]));
    }
}

#[test]
fn api_grants_repairing_the_same_device_permissions_cannot_claim_old_roots() {
    let (f, mut s, mut req) = setup();
    allow(&mut s, &mut req);
    req["action"] = json!("work.submit");
    let permissions = json!(["read", "create"]);
    let (d, id) = pair(&mut s, "app", permissions.clone());
    let old = internal(&mut s, send(&req, &d));
    internal(
        &mut s,
        conversation(json!({"action":"unpair","project":"app","device_id":id})),
    );
    drop(s);
    let mut s = f.open();
    let (new, _) = pair(&mut s, "app", permissions);
    assert!(s
        .execute_control(ControlCommand::Work(send(&req, &d)))
        .is_err());
    assert!(internal(&mut s, W::Next).is_null());
    let fresh = internal(&mut s, send(&req, &new));
    assert_ne!(fresh["operation_id"], old["operation_id"]);
    assert_ne!(fresh["order_id"], old["order_id"]);
    assert_eq!(internal(&mut s, W::Next)["order"]["id"], fresh["order_id"]);
}
