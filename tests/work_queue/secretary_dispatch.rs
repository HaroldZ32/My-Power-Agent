//! Exercise the compatibility transport at each committed operation boundary.
use super::*;
#[path = "secretary_dispatch/scheduling.rs"]
mod scheduling;

fn input() -> Value {
    json!({"action":"send","project":"app","text":"给 app 下单，修好导出","request_id":"one"})
}

fn configured(online: bool) -> (Fixture, Store, Value) {
    configured_project(online, false)
}

fn configured_project(online: bool, running: bool) -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db()
        .execute_batch("DELETE FROM project_members; UPDATE projects SET leader_id=NULL")
        .unwrap();
    let mut s = f.open();
    automatic(&mut s, "app");
    if !running {
        write(&mut s, "app", json!({"action":"automatic","on":false}));
    }
    let mut policy = json!({"roots":{"app":"/tmp"},"allow":["create","move"]});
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

fn manager_progress(phase: &str) {
    let (f, mut s, plan) = configured(true);
    if phase == "planned" {
        write(&mut s, "app", goal());
    }
    let ticket = dispatch(&mut s, &plan);
    if phase == "reserved" {
        write(&mut s, "app", goal());
    }
    assert_eq!(internal(&mut s, check(&ticket))["valid"], true);
    if phase == "sent" {
        write(&mut s, "app", goal());
    }
    assert_eq!(internal(&mut s, answer(&ticket))["recorded"], true);
    if phase == "recorded" {
        write(&mut s, "app", goal());
    }
    let before = board(&mut s);
    drop(s);
    let mut s = f.open();
    internal(&mut s, delegation(json!({"action":"recover_turns"})));
    let jobs = internal(&mut s, delegation(json!({"action":"dispatch.resume"})));
    assert_eq!(jobs[0]["operation_id"], plan["operation_id"]);
    let done = internal(&mut s, step(&jobs[0]));
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["dispatcher"], "3");
    assert_eq!(done["recipient"], "1");
    assert_eq!(done["schedule"], "Today");
    assert_eq!(done["steps"][0]["version"], before["version"]);
    assert_eq!(internal(&mut s, delegation(input())), done);
    assert_eq!(internal(&mut s, step(&plan)), done);
    let after = board(&mut s);
    assert_eq!(after["stopped"], true);
    assert_eq!(after["orders"].as_array().unwrap().len(), 2);
    assert_eq!(after["orders"][0], before["orders"][0]);
    assert_eq!(after["orders"][1]["id"], done["order_id"]);
    let attempts: i64 = f
        .db()
        .query_row(
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attempts, 1);
}

#[test]
fn v11_workbench_progress_before_send() {
    manager_progress("planned");
    manager_progress("reserved");
}

#[test]
fn v11_workbench_progress_during_send() {
    manager_progress("sent");
}

#[test]
fn v11_workbench_progress_after_reply() {
    manager_progress("recorded");
}

#[test]
fn v11_workbench_progress_during_another_run() {
    let (_f, mut s, plan) = configured_project(true, true);
    write(&mut s, "app", goal());
    let ticket = dispatch(&mut s, &plan);
    internal(&mut s, check(&ticket));
    let run = internal(&mut s, W::Next);
    assert!(run["run"].is_string(), "{run}");
    assert_eq!(internal(&mut s, answer(&ticket))["recorded"], true);
    complete(&mut s, &run, json!({"action":"wait","note":"review"}));
    let done = internal(&mut s, step(&plan));
    assert_eq!(done["status"], "done");
    assert_eq!(board(&mut s)["orders"][0]["state"], "WAITING");
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 2);
}

#[test]
fn v11_workbench_progress_after_confirmed_appointments() {
    let f = Fixture::new();
    f.db()
        .execute_batch("DELETE FROM project_members; UPDATE projects SET leader_id=NULL")
        .unwrap();
    let mut s = f.open();
    internal(
        &mut s,
        delegation(json!({"action":"configure","version":0,"policy":{
            "roots":{"demo":"/unused"},"team":[{"agent":"1","harness":"pi"}],
            "allow":["team","create"],"manager":{"harness":"pi","model":"fixture/manager"}}})),
    );
    internal(
        &mut s,
        direct(json!({"action":"appoint","agent":"3","epoch":0,"projects":["demo"]})),
    );
    let send = delegation(
        json!({"action":"send","request_id":"take","text":"接管 demo，让团队补登录测试"}),
    );
    let approval = internal(&mut s, send.clone());
    let approved = accept_team(&mut s, &approval);
    let next = internal(&mut s, step(&approved));
    assert_eq!(next["next"]["action"], "create");
    let sibling = write(&mut s, "demo", goal());
    let job = internal(&mut s, step(&next));
    let ticket = &job["manager_job"]["ticket"];
    assert_eq!(internal(&mut s, check(ticket))["valid"], true);
    assert_eq!(internal(&mut s, answer(ticket))["recorded"], true);
    let done = internal(&mut s, step(&next));
    assert_eq!(done["dispatcher"], "3");
    assert_eq!(done["steps"][1]["version"], sibling["version"]);
    assert_eq!(internal(&mut s, send), done);
}

#[test]
fn v04_workbench_older_tickets_require_the_original_board_version() {
    for progressed in [true, false] {
        let (f, mut s, plan) = configured(true);
        let ticket = dispatch(&mut s, &plan);
        internal(&mut s, check(&ticket));
        f.db().execute(
            "UPDATE secretary_requests SET body=json_remove(body,'$._manager.goal_binding') WHERE op=?",
            [plan["operation_id"].as_str().unwrap()],
        ).unwrap();
        if progressed {
            write(&mut s, "app", goal());
        }
        assert_eq!(internal(&mut s, answer(&ticket))["recorded"], !progressed);
        if progressed {
            assert!(s
                .execute_control(ControlCommand::Work(step(&plan)))
                .is_err());
        } else {
            assert_eq!(internal(&mut s, step(&plan))["status"], "done");
        }
        assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn v04_workbench_rechecks_scope_even_for_a_recorded_reply() {
    for phase in ["sent", "recorded"] {
        for change in [
            "stop",
            "leader",
            "manager",
            "runtime",
            "workspace",
            "instance",
            "revoke",
            "rollback",
        ] {
            let (f, mut s, plan) = configured_project(true, true);
            let ticket = dispatch(&mut s, &plan);
            internal(&mut s, check(&ticket));
            if phase == "recorded" {
                assert_eq!(internal(&mut s, answer(&ticket))["recorded"], true);
            }
            match change {
                "stop" => {
                    write(&mut s, "app", json!({"action":"automatic","on":false}));
                }
                "leader" => {
                    write(&mut s, "app", json!({"action":"leader","agent":"2"}));
                }
                "manager" => {
                    internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
                }
                "runtime" => {
                    write(
                        &mut s,
                        "app",
                        json!({"action":"runtime.set","agent":"1",
                        "expected_instance":plan["instance"],"harness":"pi","model":"local/next"}),
                    );
                }
                "workspace" => {
                    f.db()
                        .execute(
                            "UPDATE projects SET hub_git_path='/another' WHERE name='app'",
                            [],
                        )
                        .unwrap();
                }
                "instance" => {
                    f.db()
                        .execute(
                            "UPDATE project_instances SET uid='replacement' WHERE project='app'",
                            [],
                        )
                        .unwrap();
                }
                "revoke" => {
                    internal(
                        &mut s,
                        delegation(json!({"action":"configure","version":1,"policy":{}})),
                    );
                }
                "rollback" => {
                    f.db().execute(
                        "UPDATE work_boards SET body=json_set(body,'$.version',0) WHERE project='app'",
                        [],
                    ).unwrap();
                }
                _ => unreachable!(),
            }
            if phase == "sent" {
                assert_eq!(
                    internal(&mut s, answer(&ticket))["recorded"],
                    false,
                    "{change}"
                );
            }
            assert!(
                s.execute_control(ControlCommand::Work(step(&plan)))
                    .is_err(),
                "{phase} {change}"
            );
            assert_eq!(board(&mut s)["orders"], json!([]), "{phase} {change}");
        }
    }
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
    let other = write(&mut s, "app", goal());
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
    let after = board(&mut s);
    assert_eq!(after["orders"].as_array().unwrap().len(), 2);
    assert_eq!(after["orders"][0]["id"], other["id"]);
    assert_eq!(after["orders"][1]["id"], result["order_id"]);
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
