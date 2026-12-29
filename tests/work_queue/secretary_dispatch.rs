//! Exercise the compatibility transport at each committed operation boundary.
use super::*;

fn input() -> Value {
    json!({"action":"send","project":"app","text":"给 app 下单，修好导出","request_id":"one"})
}

fn configured(online: bool) -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db()
        .execute_batch("DELETE FROM project_members; UPDATE projects SET leader_id=NULL")
        .unwrap();
    let mut s = f.open();
    automatic(&mut s, "app");
    write(&mut s, "app", json!({"action":"automatic","on":false}));
    let mut policy = json!({"roots":{"app":"/tmp"},"allow":["create"]});
    if online {
        policy["manager"] = json!({"harness":"pi","model":"fixture/manager"});
    }
    internal(
        &mut s,
        delegation(json!({"action":"configure","version":0,"policy":policy})),
    );
    internal(
        &mut s,
        direct(json!({"action":"appoint","epoch":0,"agent":"3","projects":["app"]})),
    );
    let plan = internal(&mut s, delegation(input()));
    assert_eq!(plan["status"], "running", "{plan}");
    assert!(plan.get("_manager").is_none() && plan.get("_dispatch_source").is_none());
    (f, s, plan)
}

fn dispatch(s: &mut Store, plan: &Value) -> Value {
    let job = internal(s, step(plan));
    let ctx = &job["manager_job"]["context"];
    assert_eq!(ctx["author"], "3");
    assert_eq!(ctx["leader"], "1");
    assert_eq!(ctx["user"], input()["text"]);
    assert_eq!(ctx["task"], "goal");
    job["manager_job"]["ticket"].clone()
}

fn check(ticket: &Value) -> W {
    delegation(json!({"action":"dispatch.check","ticket":ticket}))
}

fn answer(ticket: &Value) -> W {
    delegation(
        json!({"action":"dispatch.reply","ticket":ticket,"reply":{"outcome":"Export","recipient":"1","schedule":"Today"}}),
    )
}

fn board(s: &mut Store) -> Value {
    user(s, "app", json!({"action":"list"}))
}

#[test]
fn v04_legacy_order_checks_the_dispatcher_before_and_after_sending() {
    for phase in ["reserve", "sent", "reply", "accepted"] {
        let (_f, mut s, plan) = configured(true);
        let ticket = dispatch(&mut s, &plan);
        assert_eq!(internal(&mut s, step(&plan))["reason"], "manager_pending");
        if phase == "reserve" {
            internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
            assert!(s
                .execute_control(ControlCommand::Work(check(&ticket)))
                .is_err());
        } else {
            assert_eq!(internal(&mut s, check(&ticket))["valid"], true);
            assert!(s
                .execute_control(ControlCommand::Work(check(&ticket)))
                .is_err());
            if phase == "sent" {
                internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
                assert_eq!(internal(&mut s, answer(&ticket))["recorded"], false);
            } else {
                assert_eq!(internal(&mut s, answer(&ticket))["recorded"], true);
                if phase == "reply" {
                    write(&mut s, "app", json!({"action":"leader","agent":"2"}));
                } else {
                    let done = internal(&mut s, step(&plan));
                    assert_eq!(done["status"], "done");
                    assert_eq!(done["dispatcher"], "3");
                    assert_eq!(done["recipient"], "1");
                    assert_eq!(done["schedule"], "Today");
                    assert_eq!(internal(&mut s, delegation(input())), done);
                    assert_eq!(internal(&mut s, step(&plan)), done);
                    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
                    continue;
                }
            }
        }
        assert!(
            s.execute_control(ControlCommand::Work(step(&plan)))
                .is_err(),
            "{phase}"
        );
        assert_eq!(board(&mut s)["orders"], json!([]), "{phase}");
    }
}

#[test]
fn v04_explicit_goal_review_precedes_the_workbench_manager_and_replays_once() {
    let (_f, mut s, _) = configured(true);
    let before = board(&mut s);
    for (key, condition) in [
        ("review", "先给我审核"),
        ("after", "审批后再办"),
        ("english", "Only after I review"),
    ] {
        let mut request = input();
        request["request_id"] = json!(key);
        request["text"] = json!(format!("给 app 下单，修好导出，{condition}"));
        let pending = internal(&mut s, delegation(request.clone()));
        assert_eq!(pending["status"], "confirm", "{pending}");
        assert!(pending["personnel_changes"].is_null());
        assert_eq!(internal(&mut s, step(&pending)), pending);
        let decline = delegation(
            json!({"action":"confirm","operation_id":pending["operation_id"],
            "version":pending["version"],"approve":false}),
        );
        let denied = internal(&mut s, decline.clone());
        assert_eq!(denied["status"], "declined");
        assert_eq!(internal(&mut s, decline), denied);
        assert_eq!(internal(&mut s, delegation(request)), denied);
    }
    for (key, verb) in [("approve", "批准发布"), ("deploy", "批准后部署到生产")] {
        let result = internal(
            &mut s,
            delegation(json!({"action":"send","project":"app",
            "request_id":key,"text":format!("给 app 下单，修好导出，{verb}")})),
        );
        assert_eq!(result["status"], "clarify");
    }
    assert_eq!(board(&mut s), before);
    let request = delegation(
        json!({"action":"send","project":"app","request_id":"review-and-send",
        "text":"给 app 下单，修好导出。先给我审核，批准后再办。"}),
    );
    let pending = internal(&mut s, request.clone());
    assert_eq!(pending["status"], "confirm", "{pending}");
    let approve = delegation(
        json!({"action":"confirm","operation_id":pending["operation_id"],
        "version":pending["version"],"approve":true}),
    );
    let confirmed = internal(&mut s, approve.clone());
    let dispatch = internal(&mut s, step(&confirmed));
    assert_eq!(
        dispatch["manager_job"]["context"]["user"],
        "给 app 下单，修好导出。先给我审核，批准后再办。"
    );
    let ticket = &dispatch["manager_job"]["ticket"];
    assert_eq!(internal(&mut s, check(ticket))["valid"], true);
    assert_eq!(internal(&mut s, answer(ticket))["recorded"], true);
    let done = internal(&mut s, step(&confirmed));
    assert_eq!(done["status"], "done");
    assert_eq!(internal(&mut s, approve), done);
    assert_eq!(internal(&mut s, request), done);
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
}

#[test]
fn v04_legacy_outage_holds_original_term_until_the_manager_returns() {
    let (f, mut s, plan) = configured(false);
    let waiting = internal(&mut s, step(&plan));
    assert_eq!(waiting["reason"], "manager_service");
    assert_eq!(internal(&mut s, delegation(input())), waiting);
    drop(s);
    let mut s = f.open();
    internal(&mut s, delegation(json!({"action":"recover_turns"})));
    let resume = delegation(json!({"action":"dispatch.resume"}));
    assert_eq!(internal(&mut s, resume.clone()), json!([]));
    internal(
        &mut s,
        delegation(
            json!({"action":"profile","role":"manager","version":1,"profile":{"harness":"pi","model":"fixture/manager"}}),
        ),
    );
    let jobs = internal(&mut s, resume.clone());
    assert_eq!(jobs[0]["operation_id"], plan["operation_id"]);
    assert_eq!(internal(&mut s, resume), json!([]));
    let ticket = dispatch(&mut s, &jobs[0]);
    internal(&mut s, check(&ticket));
    internal(&mut s, answer(&ticket));
    let result = internal(&mut s, step(&jobs[0]));
    assert_eq!(result["status"], "done");
    assert_eq!(result["dispatcher"], "3");
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
}

#[test]
fn v04_workbench_restart_only_retries_an_unsent_request() {
    for phase in ["reserved", "sent", "completed"] {
        let (f, mut s, plan) = configured(true);
        let first = dispatch(&mut s, &plan);
        if phase != "reserved" {
            internal(&mut s, check(&first));
        }
        if phase == "completed" {
            internal(&mut s, answer(&first));
        }
        drop(s);
        let mut s = f.open();
        internal(&mut s, delegation(json!({"action":"recover_turns"})));
        let jobs = internal(&mut s, delegation(json!({"action":"dispatch.resume"})));
        if phase == "sent" {
            assert_eq!(jobs, json!([]));
            assert_eq!(
                internal(&mut s, delegation(input()))["reason"],
                "manager_reply_unknown"
            );
            assert_eq!(internal(&mut s, answer(&first))["recorded"], false);
            assert_eq!(board(&mut s)["orders"], json!([]));
            continue;
        }
        assert_eq!(jobs[0]["operation_id"], plan["operation_id"]);
        if phase == "reserved" {
            let next = dispatch(&mut s, &jobs[0]);
            assert_ne!(next["attempt"], first["attempt"]);
            assert!(s
                .execute_control(ControlCommand::Work(check(&first)))
                .is_err());
            internal(&mut s, check(&next));
            internal(&mut s, answer(&next));
        }
        let done = internal(&mut s, step(&jobs[0]));
        assert_eq!(done["status"], "done", "{phase} {done}");
        assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn v06_team_confirmation_checks_exact_identity_at_decision_and_apply() {
    for phase in ["denied", "decision", "commit"] {
        let f = Fixture::new();
        f.db()
            .execute_batch("DELETE FROM project_members; UPDATE projects SET leader_id=NULL")
            .unwrap();
        let mut s = f.open();
        internal(
            &mut s,
            delegation(json!({"action":"configure","version":0,"policy":{
            "roots":{"demo":"/unused"},"team":[{"agent":"1","harness":"pi"},{"agent":"2","harness":"pi"}],
            "allow":["create","team"]}})),
        );
        let send = delegation(
            json!({"action":"send","request_id":"hire","text":"接管 demo，让团队补登录测试"}),
        );
        let pending = internal(&mut s, send.clone());
        assert_eq!(pending["status"], "confirm", "{pending}");
        assert_eq!(pending["personnel_changes"].as_array().unwrap().len(), 2);
        assert_eq!(pending["personnel_changes"][1]["after"]["role"], "member");
        let decide = delegation(
            json!({"action":"confirm","operation_id":pending["operation_id"],
                                      "version":pending["version"],"approve":phase!="denied"}),
        );
        if phase == "denied" {
            let result = internal(&mut s, decide.clone());
            assert_eq!(result["status"], "declined");
            assert_eq!(internal(&mut s, send), result);
            assert_eq!(internal(&mut s, decide), result);
        } else {
            if phase == "commit" {
                let _ = accept_team(&mut s, &pending);
            }
            internal(
                &mut s,
                direct(json!({"action":"appoint","agent":"2","epoch":0,"projects":["demo"]})),
            );
            let stale = if phase == "decision" {
                decide
            } else {
                step(&pending)
            };
            assert!(s.execute_control(ControlCommand::Work(stale)).is_err());
        }
        let result = user(&mut s, "demo", json!({"action":"list"}));
        assert!(result["orders"].as_array().is_some_and(Vec::is_empty));
        assert!(result["seats"]
            .as_object()
            .is_none_or(|seats| seats.is_empty()));
    }
}
