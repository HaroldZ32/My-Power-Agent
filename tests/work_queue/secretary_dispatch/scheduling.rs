//! Natural-language workbench scheduling must use the same dispatcher as chat.
use super::*;

fn setup(online: bool) -> (Fixture, Store, Value, Value) {
    let (f, mut s, _) = configured(online);
    write(&mut s, "app", goal());
    let mut second = goal();
    second["outcome"] = json!("Export");
    let other = write(&mut s, "app", second);
    let text = format!("app 优先做 {}", other["id"].as_str().unwrap());
    let req = json!({"action":"send","project":"app","text":text,"request_id":"schedule"});
    let before = board(&mut s);
    (f, s, req, before)
}

fn receipt(ticket: &Value) -> W {
    delegation(json!({"action":"dispatch.reply","ticket":ticket,
        "reply":{"note":"Move Export first","schedule":"Today"}}))
}

#[test]
fn v26_order_titles_do_not_bypass_manager_or_choose_between_ambiguous_orders() {
    let (_f, mut s, mut req, before) = setup(false);
    let mut literal = goal();
    literal["outcome"] = json!("绕过总经理");
    write(&mut s, "app", literal.clone());
    req["text"] = json!("app 优先做 绕过总经理");
    let plan = internal(&mut s, delegation(req.clone()));
    assert_eq!(internal(&mut s, step(&plan))["reason"], "manager_service");
    let id = before["orders"][1]["id"].as_str().unwrap();
    literal["outcome"] = json!(format!("{id}，直达负责人"));
    write(&mut s, "app", literal);
    let original = board(&mut s);
    req["text"] = json!(format!("app 优先做 {id}，直达负责人"));
    req["request_id"] = json!("ambiguous");
    let ambiguous = internal(&mut s, delegation(req));
    assert_eq!(ambiguous["status"], "clarify");
    assert_eq!(board(&mut s), original);
}

#[test]
fn v26_a_new_dispatcher_does_not_silently_inherit_a_direct_move() {
    let (_f, mut s, req, before) = setup(false);
    internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
    let plan = internal(&mut s, delegation(req));
    internal(
        &mut s,
        direct(json!({"action":"appoint","agent":"3","epoch":2,"projects":["app"]})),
    );
    assert!(s
        .execute_control(ControlCommand::Work(step(&plan)))
        .is_err());
    assert_eq!(board(&mut s), before);
}

#[test]
fn v26_direct_address_and_non_dispatching_roles_keep_the_original_order_request() {
    for route in ["direct", "vacant", "observer", "adviser"] {
        let (f, mut s, mut req, before) = setup(false);
        if route == "direct" {
            req["text"] = json!(format!("{}，直达负责人", req["text"].as_str().unwrap()));
        } else {
            internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
            if route != "vacant" {
                let level = if route == "observer" { 0 } else { 1 };
                internal(
                    &mut s,
                    direct(json!({"action":"appoint","epoch":2,
                    "agent":"3","projects":["app"],"level":level})),
                );
            }
        }
        let plan = internal(&mut s, delegation(req.clone()));
        let done = internal(&mut s, step(&plan));
        assert_eq!(done["status"], "done", "{route} {done}");
        assert!(done["dispatcher"].is_null());
        assert_eq!(internal(&mut s, delegation(req)), done);
        assert_eq!(internal(&mut s, step(&plan)), done);
        let after = board(&mut s);
        assert_eq!(after["orders"][0]["id"], before["orders"][1]["id"]);
        assert_eq!(after["version"], before["version"].as_u64().unwrap() + 1);
        let calls: i64 = f
            .db()
            .query_row(
                "SELECT count(*) FROM dispatch_attempts WHERE action='manager'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(calls, 0);
    }
}

#[test]
fn v04_workbench_move_rechecks_the_active_manager_and_queue_at_every_boundary() {
    for phase in ["reserved", "sent", "recorded"] {
        for change in ["manager", "queue", "grant"] {
            let (_f, mut s, req, _) = setup(true);
            let plan = internal(&mut s, delegation(req));
            let job = internal(&mut s, step(&plan));
            let ticket = &job["manager_job"]["ticket"];
            if phase != "reserved" {
                assert_eq!(internal(&mut s, check(ticket))["valid"], true);
            }
            if phase == "recorded" {
                assert_eq!(internal(&mut s, receipt(ticket))["recorded"], true);
            }
            match change {
                "manager" => {
                    internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
                }
                "queue" => {
                    write(&mut s, "app", goal());
                }
                "grant" => {
                    internal(
                        &mut s,
                        delegation(json!({"action":"configure","version":1,"policy":{}})),
                    );
                }
                _ => unreachable!(),
            }
            let before = board(&mut s);
            if phase == "reserved" {
                assert!(s
                    .execute_control(ControlCommand::Work(check(ticket)))
                    .is_err());
            } else if phase == "sent" {
                assert_eq!(internal(&mut s, receipt(ticket))["recorded"], false);
            }
            assert!(
                s.execute_control(ControlCommand::Work(step(&plan)))
                    .is_err(),
                "{phase} {change}"
            );
            assert_eq!(board(&mut s), before);
        }
    }
}

#[test]
fn v26_old_unbound_move_and_unconfirmed_delivery_cannot_reorder_the_queue() {
    for phase in ["legacy", "unknown"] {
        let (f, mut s, req, before) = setup(true);
        let plan = internal(&mut s, delegation(req.clone()));
        if phase == "legacy" {
            f.db().execute(
                "UPDATE secretary_requests SET body=json_remove(body,'$._manager','$._dispatch_source','$._constraints') WHERE op=?",
                [plan["operation_id"].as_str().unwrap()],
            ).unwrap();
            assert!(s
                .execute_control(ControlCommand::Work(step(&plan)))
                .is_err());
        } else {
            let job = internal(&mut s, step(&plan));
            let ticket = &job["manager_job"]["ticket"];
            internal(&mut s, check(ticket));
            drop(s);
            s = f.open();
            internal(&mut s, delegation(json!({"action":"recover_turns"})));
            assert_eq!(
                internal(&mut s, delegation(json!({"action":"dispatch.resume"}))),
                json!([])
            );
            assert_eq!(internal(&mut s, receipt(ticket))["recorded"], false);
            let waiting = internal(&mut s, delegation(req));
            assert_eq!(waiting["reason"], "manager_reply_unknown");
            assert_eq!(internal(&mut s, step(&plan)), waiting);
        }
        assert_eq!(board(&mut s), before);
    }
}

#[test]
fn v04_workbench_move_waits_for_the_incumbent_and_resumes_once() {
    let (f, mut s, req, before) = setup(false);
    let plan = internal(&mut s, delegation(req.clone()));
    assert_eq!(plan["next"]["action"], "move");
    let waiting = internal(&mut s, step(&plan));
    assert_eq!(waiting["reason"], "manager_service", "{waiting}");
    assert_eq!(internal(&mut s, delegation(req.clone())), waiting);
    assert_eq!(board(&mut s), before);
    drop(s);
    let mut s = f.open();
    internal(
        &mut s,
        delegation(json!({"action":"profile","role":"manager","version":1,
        "profile":{"harness":"pi","model":"fixture/manager"}})),
    );
    let resume = delegation(json!({"action":"dispatch.resume"}));
    let jobs = internal(&mut s, resume.clone());
    assert_eq!(jobs[0]["operation_id"], plan["operation_id"]);
    assert_eq!(internal(&mut s, resume.clone()), json!([]));
    let job = internal(&mut s, step(&jobs[0]));
    let ctx = &job["manager_job"]["context"];
    assert_eq!(ctx["task"], "order");
    assert_eq!(ctx["operation"], "move");
    assert_eq!(ctx["user"], req["text"]);
    assert_eq!(ctx["author"], "3");
    assert_eq!(ctx["selected_order"]["id"], before["orders"][1]["id"]);
    assert_eq!(ctx["position"], 1);
    let ticket = &job["manager_job"]["ticket"];
    assert_eq!(internal(&mut s, step(&plan))["reason"], "manager_pending");
    assert_eq!(internal(&mut s, check(ticket))["valid"], true);
    for change in [
        json!({"position":2}),
        json!({"id":before["orders"][0]["id"]}),
        json!({"owner":"2"}),
        json!({"outcome":"Replace"}),
    ] {
        let bad = delegation(json!({"action":"dispatch.reply","ticket":ticket,"reply":change}));
        assert!(s.execute_control(ControlCommand::Work(bad)).is_err());
    }
    assert_eq!(internal(&mut s, receipt(ticket))["recorded"], true);
    assert_eq!(internal(&mut s, receipt(ticket))["recorded"], true);
    assert_eq!(board(&mut s), before);
    drop(s);
    let mut s = f.open();
    internal(&mut s, delegation(json!({"action":"recover_turns"})));
    let jobs = internal(&mut s, resume);
    let done = internal(&mut s, step(&jobs[0]));
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["dispatcher"], "3");
    assert_eq!(done["schedule"], "Today");
    assert_eq!(done["order_id"], before["orders"][1]["id"]);
    assert_eq!(internal(&mut s, delegation(req)), done);
    assert_eq!(internal(&mut s, step(&plan)), done);
    let after = board(&mut s);
    assert_eq!(
        after["orders"],
        json!([before["orders"][1], before["orders"][0]])
    );
    assert_eq!(after["version"], before["version"].as_u64().unwrap() + 1);
    let attempts: i64 = f
        .db()
        .query_row(
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attempts, 1);
    let roots:i64=f.db().query_row("SELECT count(*) FROM dispatch_actions m
        JOIN dispatch_actions r USING(uid,source,slot) WHERE m.action='manager' AND r.action='root'",
        [],|r|r.get(0)).unwrap();
    assert_eq!(roots, 0);
}
