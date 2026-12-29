use super::*;
mod dependencies;

mod recovery_between_items;
mod report_followup;
mod scoped_requests;
mod write_limits;

fn count(db: &Connection, query: &str) -> i64 {
    db.query_row(query, [], |r| r.get(0)).unwrap()
}

fn current(s: &Store, name: &str) -> Board {
    let project = Store::query_project(&s.db, name).unwrap().unwrap();
    Board::load(&s.db, &project).unwrap()
}

fn propose(db: &Connection, key: &str, args: Value) -> Value {
    requests::tool(
        db,
        &json!({"request_id":key, "actor":secretary_id(db).unwrap(),
        "tool":"chat_goal","args":args,"platform":{"installed":["pi","codex"]}}),
    )
    .unwrap()
}

fn stop(db: &Connection, key: &str) -> Value {
    finish(
        db,
        &json!({"action":"personal.finish","request_id":key,"reason":"service_interrupted"}),
    )
    .unwrap()
}

fn ask(db: &Connection, key: &str, text: &str) {
    let mut msg = message(db, key);
    msg["text"] = json!(text);
    begin(db, &msg).unwrap();
    launch(db, key).unwrap();
}

fn next(s: &mut Store, key: &str, args: Value) -> Value {
    let p = propose(&s.db, key, args);
    assert_eq!(p["state"], "waiting", "{p}");
    let waiting = stop(&s.db, key);
    assert_eq!(waiting["manager_consultation"], p["request"], "{waiting}");
    let run = json!({"action":"personal.perform", "id":p["request"], "resume":true, "platform":{"installed":["pi","codex"]}});
    send_manager(s, &run);
    s.secretary(&advice_receipt(&run)).unwrap();
    s.secretary(&run).unwrap().value
}

fn late(s: &mut Store, id: &str) -> Value {
    let r = requests::get(&s.db, id).unwrap();
    s.secretary(
        &json!({"action":"personal.decide","decision":"approve","id":id,
        "review_id":r["review_id"],"revision":r["revision"]}),
    )
    .unwrap()
    .value
}

#[test]
fn transaction_failure_then_lost_reply_and_late_approval_keep_one_receipt() {
    let mut s = store();
    let run = pending_manager(&mut s);
    send_manager(&mut s, &run);
    let reply = advice_receipt(&run);
    s.secretary(&reply).unwrap();
    s.db.execute_batch(
        "CREATE TEMP TRIGGER lose_root BEFORE INSERT ON order_dispatch
        BEGIN SELECT RAISE(ABORT,'inject root receipt failure'); END;",
    )
    .unwrap();
    assert!(s.secretary(&run).is_err());
    assert!(current(&s, "delta").orders.is_empty());
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_actions WHERE action='root'"
        ),
        0
    );
    s.db.execute_batch("DROP TRIGGER lose_root").unwrap();
    // Commit locally, then deliberately lose the service reply.
    drop(s.secretary(&run).unwrap());
    let order = current(&s, "delta").orders[0].id.clone();
    recovery::recover_pending(&s.db).unwrap();
    assert_eq!(s.secretary(&reply).unwrap().value["replay"], true);
    let replay = s.secretary(&run).unwrap().value;
    assert_eq!(replay["state"], "done");
    assert_eq!(replay["result"]["goal"], order);
    assert!(replay["resume"].is_null());
    assert!(replay["manager_job"].is_null());
    let child: String =
        s.db.query_row(
            "SELECT operation FROM dispatch_actions WHERE action='root'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    for id in [run["id"].as_str().unwrap(), &child] {
        let saved = late(&mut s, id);
        assert_eq!(saved["replay"], true);
        assert_eq!(saved["result"], replay["result"]);
        assert!(saved["resume"].is_null());
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 1);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_attempts WHERE state='completed'"
        ),
        2
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
    assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 2);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'"
        ),
        0
    );
    assert_eq!(current(&s, "delta").orders.len(), 1);
}

#[test]
fn registration_continuation_cannot_expand_scope_or_change_route_after_commit() {
    let mut s = store();
    manager(&mut s, "My-Power-Agent");
    let text =
        "给 MPA 项目发个需求，spawn 新 Agent 时可以直接配 Harness 和模型，不非得用默认实例。";
    let done = delegate(
        &mut s,
        text,
        json!({"action":"create","project":"My-Power-Agent",
        "dispatch":"register","work_kind":"change","write_paths":["src"]}),
    );
    // Only a registration keeps the issuing turn open after creation.
    // The replay must not promote that draft or change its trusted scope.
    let id = done["result"]["goal"].as_str().unwrap();
    assert_eq!(current(&s, "My-Power-Agent").orders[0].state, "DRAFT");
    director::replace_appointment(&s.db, None, &json!({})).unwrap();
    launch(&s.db, "long").unwrap();
    let mut revised = json!({"write_paths":["src","tests","docs"],
        "outcome":"Updated proposal","scope":"A larger project","action":"create",
        "project":"My-Power-Agent","secretary_selection":true,"dispatch":"run"});
    // A retired grant request must never be translated to current execution.
    let retired = requests::tool(
        &s.db,
        &json!({"request_id":"long","actor":secretary_id(&s.db).unwrap(),
                "tool":"chat_goal","args":revised}),
    )
    .unwrap_err();
    assert_eq!(
        retired.code(),
        "goal_execution_grants_retired_upgrade_client"
    );
    assert_eq!(current(&s, "My-Power-Agent").orders[0].state, "DRAFT");
    revised["dispatch"] = json!("execute");
    let replay = call(&s.db, "chat_goal", revised);
    assert_eq!(replay["replay"], true, "{replay}");
    assert_eq!(replay["result"]["goal"], id);
    assert_eq!(
        replay["scope_changes"]["write_paths"]["original"],
        json!(["src"])
    );
    assert_eq!(
        replay["scope_changes"]["write_paths"]["ignored"],
        json!(["src", "tests", "docs"])
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 2);
    assert_eq!(current(&s, "My-Power-Agent").orders.len(), 1);
    assert_eq!(current(&s, "My-Power-Agent").orders[0].state, "DRAFT");
    let mut retry = message(&s.db, "long");
    retry["text"] = json!(text);
    retry["fingerprint"] = json!("a-new-model");
    assert!(begin(&s.db, &retry).is_ok());
    retry["text"] = json!("changed task");
    assert_eq!(
        begin(&s.db, &retry).unwrap_err().code(),
        "request_id_conflict"
    );
}

#[test]
fn manager_receipt_keeps_an_independent_claim_and_uses_the_live_board_to_create() {
    for before_receipt in [true, false] {
        let mut s = store();
        manager(&mut s, "delta");
        ask(
            &s.db,
            "long",
            "请给 delta 项目安排两项独立成果，分别交给甲乙两组各做一版。",
        );
        let mut args = json!({"action":"create","project":"delta","dispatch":"execute"});
        let first = next(&mut s, "long", args.clone());
        launch(&s.db, "long").unwrap();
        args["item"] = json!(2);
        let second = propose(&s.db, "long", args);
        assert_eq!(
            stop(&s.db, "long")["manager_consultation"],
            second["request"]
        );
        let run = json!({"action":"personal.perform","id":second["request"],
            "resume":true,"platform":{"installed":["pi","codex"]}});
        send_manager(&mut s, &run);
        let id = field(&run, "id").unwrap();
        let original = requests::get(&s.db, id).unwrap();
        let reply = advice_receipt(&run);
        if !before_receipt {
            s.secretary(&reply).unwrap();
        }
        // The first independent root is really claimed between dispatch and
        // commit, on either side of the second authenticated reply.
        let job = s.work_control(WorkCommand::Next).unwrap().value;
        assert_eq!(job["order_id"], first["result"]["goal"], "{job}");
        let live = current(&s, "delta").version;
        assert!(live > original["effect"]["target"]["version"].as_u64().unwrap());
        if before_receipt {
            s.secretary(&reply).unwrap();
        }
        let done = s.secretary(&run).unwrap().value;
        assert_eq!(done["result"]["item"], 2, "{done}");
        assert_eq!(s.secretary(&reply).unwrap().value["replay"], true);
        assert_eq!(s.secretary(&run).unwrap().value["result"], done["result"]);
        let stored = requests::get(&s.db, id).unwrap();
        assert_eq!(stored["effect"], original["effect"]);
        assert_eq!(stored["envelope"], original["envelope"]);
        let issued: Value = s.db.query_row(
            "SELECT body->'effect' FROM chat_requests WHERE decision->>'decision'='manager_execute' ORDER BY seq DESC LIMIT 1",
            [], |r| stored_json(r.get(0)?),
        ).unwrap();
        assert_eq!(issued["target"]["version"], live);
        assert_eq!(issued["coordination"]["binding"]["target"]["version"], live);
        let board = current(&s, "delta");
        assert_eq!(board.orders.len(), 2);
        assert_eq!(board.orders[0].run.as_deref(), job["run"].as_str());
        assert_eq!(board.orders[1].id, done["result"]["goal"]);
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
            ),
            2
        );
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests WHERE state='pending' OR decision->>'decision'='approve'"), 0);
    }
}

#[test]
fn manager_receipt_cannot_outrun_a_pause_or_a_change_of_office() {
    for change in ["stop", "leader", "revoked"] {
        let mut s = store();
        let run = pending_manager(&mut s);
        send_manager(&mut s, &run);
        s.secretary(&advice_receipt(&run)).unwrap();
        match change {
            "stop" => change_order(&mut s, json!({"action":"automatic","on":false})),
            "leader" => change_order(&mut s, json!({"action":"leader","agent":"8382"})),
            _ => {
                director::replace_appointment(&s.db, None, &json!({})).unwrap();
            }
        }
        assert!(s.secretary(&run).is_err(), "{change}");
        assert!(current(&s, "delta").orders.is_empty());
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
            ),
            1
        );
    }
}

#[test]
fn manager_receipt_does_not_relax_a_users_review_of_the_resulting_goal() {
    let mut s = store();
    manager(&mut s, "delta");
    ask(&s.db, "long", "请给 delta 项目登记目标，先给我看方案。");
    let ask = propose(
        &s.db,
        "long",
        json!({"action":"create","project":"delta","dispatch":"register"}),
    );
    assert_eq!(stop(&s.db, "long")["manager_consultation"], ask["request"]);
    let run = json!({"action":"personal.perform","id":ask["request"],"platform":{"installed":["pi","codex"]}});
    send_manager(&mut s, &run);
    let unrelated =
        json!({"action":"create","outcome":"Other","scope":"Other","acceptance":"Other"});
    change_order(&mut s, unrelated.clone());
    s.secretary(&advice_receipt(&run)).unwrap();
    let pending = s.secretary(&run).unwrap().value;
    let review = field(&pending, "next_review").unwrap();
    let child = requests::get(&s.db, review).unwrap();
    assert_eq!(
        child["effect"]["coordination"]["binding"]["target"]["version"],
        current(&s, "delta").version
    );
    assert_eq!(late(&mut s, review)["state"], "executing");
    change_order(&mut s, unrelated);
    let perform =
        json!({"action":"personal.perform","id":review,"platform":{"installed":["pi","codex"]}});
    assert_eq!(
        s.secretary(&perform).unwrap_err().code(),
        "manager_context_changed"
    );
    assert_eq!(current(&s, "delta").orders.len(), 2);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_actions WHERE action='root'"
        ),
        0
    );
}

#[test]
fn explicit_items_share_titles_but_never_reuse_an_order() {
    let mut s = store();
    manager(&mut s, "delta");
    let text = "给 delta 项目登记两项同名独立成果，分别交给甲乙两组各做一版";
    let mut args = json!({"action":"create","project":"delta","dispatch":"register"});
    ask(&s.db, "long", text);
    let first = next(&mut s, "long", args.clone());
    assert_eq!(first["result"]["item"], 1, "{first}");
    launch(&s.db, "long").unwrap();
    let again = propose(&s.db, "long", args.clone());
    assert_eq!(again["result"]["goal"], first["result"]["goal"]);
    args["item"] = json!(2);
    let second = next(&mut s, "long", args.clone());
    assert_eq!(second["result"]["item"], 2, "{second}");
    assert_ne!(second["result"]["goal"], first["result"]["goal"]);
    launch(&s.db, "long").unwrap();
    args["item"] = json!(3);
    let extra = propose(&s.db, "long", args);
    assert_eq!(extra["reason"], "outside_dispatch_items", "{extra}");
    let b = current(&s, "delta");
    assert_eq!(b.orders.len(), 2);
    assert_eq!(b.orders[0].outcome, b.orders[1].outcome);
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_sources"), 1);
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 2);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
        ),
        2
    );
}

#[test]
fn same_text_fresh_request_creates_a_new_goal_but_tests_are_acceptance() {
    let mut s = store();
    manager(&mut s, "delta");
    let text = "请给 delta 项目下单，实现并测试导出功能";
    let args = json!({"action":"create","project":"delta","dispatch":"register"});
    for key in ["long", "again"] {
        ask(&s.db, key, text);
        let root = next(&mut s, key, args.clone());
        assert!(root["result"]["goal"].is_string(), "{root}");
        launch(&s.db, key).unwrap();
        let mut extra = args.clone();
        extra["item"] = json!(2);
        assert_eq!(
            propose(&s.db, key, extra)["reason"],
            "outside_dispatch_items"
        );
        finish(&s.db, &json!({"request_id":key,"answer":"Completed."})).unwrap();
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_sources"), 2);
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
    assert_eq!(current(&s, "delta").orders.len(), 2);
}

#[test]
fn denied_item_and_project_without_leader_do_not_block_independent_work() {
    for denied in [true, false] {
        let mut s = store();
        team(&mut s, "delta");
        s.execute_control(ControlCommand::CreateProject {
            name: "omega".into(),
            location: "/omega".into(),
            hub_git_path: "/omega".into(),
        })
        .unwrap();
        let text = if denied {
            "请给 delta 项目登记两项同名独立成果，先给我看方案。"
        } else {
            "请给 omega 项目下单开发搜索。另给 delta 项目下单开发导出"
        };
        ask(&s.db, "long", text);
        let mut args = json!({"action":"create","project":if denied {"delta"} else {"omega"},"dispatch":"register",
            "outcome":"Export","scope":"Reports","acceptance":"CSV","verification":"Read CSV"});
        let first = propose(&s.db, "long", args.clone());
        if denied {
            stop(&s.db, "long");
            let req = requests::get(&s.db, first["request"].as_str().unwrap()).unwrap();
            s.secretary(
                &json!({"action":"personal.decide","decision":"deny","id":req["id"],
                "revision":req["revision"]}),
            )
            .unwrap();
            let next = launch(&s.db, "long").unwrap();
            assert_eq!(next["continuation"]["remaining_items"], json!([2]));
            assert_eq!(
                propose(&s.db, "long", args.clone())["reason"],
                "declined_dispatch_item"
            );
        } else {
            assert_eq!(first["state"], "unavailable", "{first}");
            args["project"] = json!("delta");
        }
        args["item"] = json!(2);
        let p = propose(&s.db, "long", args);
        assert_eq!(p["state"], "waiting", "{p}");
        stop(&s.db, "long");
        let id = p["request"].as_str().unwrap();
        let item = requests::get(&s.db, id).unwrap();
        if denied {
            // The user asked to see both plans. Declining the first must
            // preserve the second review as a separate decision.
            assert_eq!(item["state"], "pending", "{item}");
            late(&mut s, id);
        } else {
            // Missing leadership on omega cannot turn ordinary delegation
            // on delta into a request for human approval.
            assert_eq!(item["state"], "executing", "{item}");
            assert_eq!(item["decision"]["decision"], "dispatch");
            assert_eq!(item["decision"]["source"], "leader");
        }
        let done = s
            .secretary(&json!({"action":"personal.perform","id":id}))
            .unwrap()
            .value;
        assert!(done["result"]["goal"].is_string(), "{done}");
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 2);
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
        assert_eq!(current(&s, "delta").orders.len(), 1);
        assert!(current(&s, "omega").orders.is_empty());
    }
}

#[test]
fn only_a_live_human_choice_resolves_an_ambiguous_project_alias() {
    let mut s = store();
    manager(&mut s, "My-Power-Agent");
    s.execute_control(ControlCommand::CreateProject {
        name: "Mobile-Photo-Album".into(),
        location: "/second".into(),
        hub_git_path: "/second".into(),
    })
    .unwrap();
    ask(&s.db, "long", "请给 MPA 项目登记一个导出任务");
    let args = json!({"action":"create","project":"My-Power-Agent","dispatch":"register"});
    let question = propose(&s.db, "long", args.clone());
    assert_eq!(question["state"], "waiting", "{question}");
    let wait = stop(&s.db, "long");
    assert!(wait["manager_consultation"].is_null());
    let r = requests::get(&s.db, question["request"].as_str().unwrap()).unwrap();
    assert_eq!(
        r["choices"],
        json!(["Mobile-Photo-Album", "My-Power-Agent"])
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 0);
    s.secretary(
        &json!({"action":"personal.decide","id":r["id"],"revision":r["revision"],
        "decision":"answer","choices":[2]}),
    )
    .unwrap();
    launch(&s.db, "long").unwrap();
    let changed = propose(
        &s.db,
        "long",
        json!({"action":"create","project":"Mobile-Photo-Album","dispatch":"register"}),
    );
    assert_eq!(changed["reason"], "outside_dispatch_items", "{changed}");
    let done = next(&mut s, "long", args);
    assert_eq!(done["result"]["project"], "My-Power-Agent", "{done}");
    assert!(current(&s, "Mobile-Photo-Album").orders.is_empty());
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 1);
}

#[test]
fn changed_authority_and_commit_are_ordered_at_the_mailbox() {
    for mutation in ["manager", "leader", "session", "project"] {
        for committed in [true, false] {
            let mut s = store();
            let run = pending_manager(&mut s);
            send_manager(&mut s, &run);
            let reply = advice_receipt(&run);
            let original = if committed {
                s.secretary(&reply).unwrap();
                s.secretary(&run).unwrap().value["result"].clone()
            } else {
                Value::Null
            };
            match mutation {
                "manager" => {
                    director::replace_appointment(&s.db, None, &json!({})).unwrap();
                }
                "leader" => change_order(&mut s, json!({"action":"leader","agent":"8382"})),
                "project" => {
                    s.db.execute(
                        "UPDATE project_instances SET uid='replacement' WHERE project='delta'",
                        [],
                    )
                    .unwrap();
                }
                _ => {
                    let turn = receipt(&s.db, "long").unwrap();
                    requests::revoke(&s.db, &json!({"session":turn["session"]})).unwrap();
                }
            }
            // The authenticated callback can be saved even after the issuer
            // lost authority. It never creates an order on its own.
            s.secretary(&reply).unwrap();
            let replay = s.secretary(&run);
            if committed && mutation != "project" {
                assert_eq!(replay.unwrap().value["result"], original);
            } else {
                assert!(replay.is_err(), "{mutation} committed={committed}");
            }
            assert_eq!(count(&s.db,"SELECT count(*) FROM dispatch_attempts WHERE action='manager' AND receipt IS NOT NULL"),1);
            assert_eq!(
                count(&s.db, "SELECT count(*) FROM order_dispatch"),
                i64::from(committed)
            );
            assert_eq!(
                count(
                    &s.db,
                    "SELECT count(*) FROM dispatch_actions WHERE action='root'"
                ),
                i64::from(committed)
            );
        }
    }
}

#[test]
fn new_contact_cannot_read_or_continue_a_predecessor_receipt() {
    let mut s = store();
    let run = pending_manager(&mut s);
    send_manager(&mut s, &run);
    s.secretary(&advice_receipt(&run)).unwrap();
    s.secretary(&run).unwrap();
    let req = requests::get(&s.db, run["id"].as_str().unwrap()).unwrap();
    let actor = secretary_id(&s.db).unwrap();
    s.db.execute(
        "UPDATE person_profiles SET identity='replacement' WHERE agent=?",
        [actor],
    )
    .unwrap();
    for read in [
        json!({"action":"personal.receipt","request_id":"long"}),
        json!({"action":"personal.request","id":req["id"]}),
        json!({"action":"personal.decide","id":req["id"],"revision":req["revision"],
            "decision":"approve","review_id":req["review_id"]}),
        run,
    ] {
        assert!(s.secretary(&read).is_err(), "{read}");
    }
    assert!(list(&s.db, &json!({})).unwrap()["items"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
}

#[test]
fn explicit_ordering_is_checked_before_consultation_and_saved_on_the_order() {
    let mut s = store();
    manager(&mut s, "delta");
    ask(
        &s.db,
        "long",
        "请给 delta 项目登记两项独立成果，后一项在前一项完成后再做。",
    );
    let mut args = json!({"action":"create","project":"delta","dispatch":"register","item":2});
    let blocked = propose(&s.db, "long", args.clone());
    assert_eq!(
        blocked["reason"], "dispatch_dependency_pending",
        "{blocked}"
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
    args["item"] = json!(1);
    let first = next(&mut s, "long", args.clone());
    launch(&s.db, "long").unwrap();
    args["item"] = json!(2);
    let second = next(&mut s, "long", args);
    let board = current(&s, "delta");
    assert_eq!(board.orders.len(), 2, "{second}");
    assert_eq!(
        json!(board.orders[1].depends_on),
        json!([first["result"]["goal"]])
    );
}

#[test]
fn shared_brief_requires_dispatch_permission_in_both_projects() {
    for both in [false, true] {
        let mut s = store();
        manager(&mut s, "delta");
        second_team(&mut s, both);
        ask(
            &s.db,
            "long",
            "请分别给 delta 和 omega 项目各做一版系统说明",
        );
        let mut args = json!({"action":"create","project":"delta","dispatch":"register"});
        if both {
            let first = next(&mut s, "long", args.clone());
            assert_eq!(first["result"]["item"], 1, "{first}");
            launch(&s.db, "long").unwrap();
            args["project"] = json!("omega");
            let second = next(&mut s, "long", args);
            assert_eq!(second["result"]["item"], 2, "{second}");
            assert_eq!(current(&s, "delta").orders.len(), 1);
            assert_eq!(current(&s, "omega").orders.len(), 1);
        } else {
            let pending = propose(&s.db, "long", args);
            assert_eq!(pending["state"], "waiting", "{pending}");
            let paused = stop(&s.db, "long");
            assert!(paused["manager_consultation"].is_null(), "{paused}");
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
        }
    }
}

#[test]
fn v02_executable_items_resume_only_until_the_last_independent_dispatch() {
    let mut s = store();
    manager(&mut s, "delta");
    ask(
        &s.db,
        "long",
        "请给 delta 项目下单，交办两项同名独立成果，分别交给甲乙两组各做一版。",
    );
    let args = |item| json!({"action":"create","project":"delta","dispatch":"queue","item":item});
    let first = next(&mut s, "long", args(1));
    assert_eq!(first["result"]["item"], 1, "{first}");
    assert_eq!(first["result"]["items"], 2);
    assert_eq!(receipt(&s.db, "long").unwrap()["status"], "queued");
    launch(&s.db, "long").unwrap();
    let last = next(&mut s, "long", args(2));
    assert_eq!(last["result"]["item"], 2, "{last}");
    assert_ne!(last["result"]["goal"], first["result"]["goal"]);
    assert!(last["resume"].is_null());
    recovery::recover_pending(&s.db).unwrap();
    let turn = receipt(&s.db, "long").unwrap();
    assert_eq!(turn["status"], "done");
    assert_eq!(turn["starts"], 2);
    assert!(launch(&s.db, "long").is_err());
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
        ),
        2
    );
    let b = current(&s, "delta");
    assert!(b.orders.iter().all(|o| o.state == "READY"));
    for _ in 0..2 {
        let page = list(&s.db, &json!({})).unwrap();
        let turn = &page["items"][0];
        assert_eq!(turn["business"]["result"]["goal"], last["result"]["goal"]);
        let earlier = &turn["earlier_dispatches"];
        assert_eq!(earlier.as_array().map(Vec::len), Some(1), "{earlier}");
        assert_eq!(earlier[0]["result"]["goal"], first["result"]["goal"]);
    }
}

#[test]
fn repeated_project_deliverables_need_no_number_or_colon() {
    for text in [
        "请给 delta 项目登记导出任务。另给 delta 项目登记导入任务，作为独立成果。",
        "请分别给 delta 项目登记导出功能；给 delta 项目登记导入功能",
        "Please separately register export for project delta; register import for project delta.",
    ] {
        let mut s = store();
        manager(&mut s, "delta");
        ask(&s.db, "long", text);
        let args = json!({"action":"create","project":"delta","dispatch":"register"});
        let first = next(&mut s, "long", args.clone());
        assert_eq!(
            count(&s.db, "SELECT count(*) FROM dispatch_items"),
            2,
            "{text}"
        );
        launch(&s.db, "long").unwrap();
        let mut second = args;
        second["item"] = json!(2);
        let other = next(&mut s, "long", second);
        assert_ne!(other["result"]["goal"], first["result"]["goal"]);
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
            ),
            2
        );
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
        assert_eq!(
            count(&s.db, "SELECT count(distinct evidence) FROM dispatch_items"),
            2
        );
    }
}

#[test]
fn repeated_project_reference_in_acceptance_does_not_add_an_item() {
    for text in [
        "请给 delta 项目实现并测试导出功能；在 delta 项目验证",
        "Please implement and test export for project delta; verify the change in project delta.",
        "请分别给 delta 项目实现并测试导出功能；不要给 delta 项目登记导入功能",
        "Please separately register export for project delta; do not register import for project delta.",
        "请分别给 delta 项目登记导出功能；参考“给 delta 项目登记导入功能”",
    ] {
        let mut s=store();
        manager(&mut s, "delta");
        ask(&s.db,"long",text);
        let q=propose(&s.db,"long",json!({"action":"create","project":"delta","dispatch":"register"}));
        let items=count(&s.db, "SELECT count(*) FROM dispatch_items");
        assert!(items <= 1, "{text} {q}");
        if q["state"]=="waiting" {
            assert_eq!(items,1,"{text} {q}");
        }
    }
}

fn edited_manager_plan(s: &mut Store) -> (Value, Value) {
    manager(s, "delta");
    let original = delegate(
        s,
        "请给 delta 项目登记两项同名独立成果，先给我看方案",
        json!({"project":"delta","action":"create","dispatch":"register","item":2}),
    );
    let r = requests::get(
        &s.db,
        original["next_review"]
            .as_str()
            .unwrap_or_else(|| panic!("expected pending review {original}")),
    )
    .unwrap();
    assert_eq!(r["effect"]["action"], "create");
    let edit = s
        .secretary(
            &json!({"action":"personal.decide","id":r["id"],"revision":r["revision"],
        "decision":"edit","text":"把成果改为导出 CSV，作为草稿登记。"}),
        )
        .unwrap()
        .value;
    assert_eq!(edit["state"], "superseded");
    launch(&s.db, "long").unwrap();
    let mut args = r["input"].clone();
    assert_eq!(r["effect"]["dispatch_item"]["slot"], 1);
    args.as_object_mut().unwrap().remove("item");
    args["outcome"] = json!("Export CSV");
    (r, args)
}

#[test]
fn editing_a_pending_goal_keeps_the_completed_consultation() {
    let mut s = store();
    let (old, args) = edited_manager_plan(&mut s);
    let revised = propose(&s.db, "long", args);
    assert_eq!(revised["state"], "waiting", "{revised}");
    let waiting = stop(&s.db, "long");
    assert!(waiting["manager_consultation"].is_null());
    let id = revised["request"].as_str().unwrap();
    let r = requests::get(&s.db, id).unwrap();
    assert_eq!(r["replaces"], old["id"]);
    assert_eq!(r["effect"]["dispatch_item"], old["effect"]["dispatch_item"]);
    assert_eq!(r["effect"]["coordination"], old["effect"]["coordination"]);
    assert_eq!(r["effect"]["order"]["outcome"], "Export CSV");
    assert!(current(&s, "delta").orders.is_empty());
    assert!(s
        .secretary(
            &json!({"action":"personal.decide","decision":"approve","id":old["id"],
        "review_id":old["review_id"],"revision":old["revision"]})
        )
        .is_err());
    assert_eq!(late(&mut s, id)["state"], "executing");
    let run = json!({"action":"personal.perform","id":id,"platform":{"installed":["pi","codex"]}});
    let result = s.secretary(&run).unwrap().value;
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(current(&s, "delta").orders[0].outcome, "Export CSV");
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
        ),
        1
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 2);
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
}

#[test]
fn editing_a_goal_never_reactivates_an_expired_or_revoked_manager() {
    for expiry in [false, true] {
        let mut s = store();
        let (_, args) = edited_manager_plan(&mut s);
        if expiry {
            s.db.execute(
                "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',1)",
                [],
            )
            .unwrap();
        } else {
            director::replace_appointment(&s.db, None, &json!({})).unwrap();
        }
        let result = requests::tool(
            &s.db,
            &json!({"request_id":"long","actor":secretary_id(&s.db).unwrap(),
            "tool":"chat_goal","args":args,"platform":{"installed":["pi","codex"]}}),
        );
        if let Ok(value) = result {
            assert_eq!(value["state"], "unavailable", "{value}");
        }
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
            ),
            1
        );
        assert!(current(&s, "delta").orders.is_empty());
    }
}

fn second_team(s: &mut Store, both: bool) {
    another_team(s, both, "omega");
}

fn another_team(s: &mut Store, both: bool, name: &str) {
    s.execute_control(ControlCommand::CreateProject {
        name: name.into(),
        location: "/omega".into(),
        hub_git_path: "/omega".into(),
    })
    .unwrap();
    let tx = s.db.transaction().unwrap();
    for mut r in [
        json!({"action":"enable"}),
        json!({"action":"join","agent":"8381","harness":"codex"}),
        json!({"action":"leader","agent":"8381"}),
    ] {
        let p = Store::query_project(&tx, name).unwrap().unwrap();
        r["version"] = json!(Board::load(&tx, &p).unwrap().version);
        r["request_id"] = json!(mint_random_hex(8).unwrap());
        Store::work_tx(&tx, name, "0", &r, None).unwrap();
    }
    tx.commit().unwrap();
    if both {
        let mut policy = director::appointment(&s.db).unwrap()["policy"].clone();
        policy["projects"][name] = json!(knowledge::uid(&s.db, name).unwrap());
        director::replace_appointment(&s.db, Some("8921"), &policy).unwrap();
    }
}

#[test]
fn politeness_does_not_turn_an_explanation_into_a_dispatch() {
    for text in [
        "请介绍 delta 项目的架构",
        "秘书，麻烦你解释一下 delta 项目的运行机制？",
        "Please describe the architecture of project delta.",
        "Could you explain how project delta works?",
    ] {
        let mut s = store();
        manager(&mut s, "delta");
        ask(&s.db, "long", text);
        let q = propose(
            &s.db,
            "long",
            json!({"action":"create","project":"delta","dispatch":"register"}),
        );
        assert_ne!(q["state"], "waiting", "{text}: {q}");
        assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
        assert!(current(&s, "delta").orders.is_empty());
    }
}

#[test]
fn supported_versions_are_a_constraint_on_one_deliverable() {
    for text in [
        "请给 delta 项目登记一个任务，支持 Python 3 版本。",
        "Please register a task for project delta that supports 2 versions of the API.",
        "Please register a task for project delta supporting two versions of the API.",
    ] {
        let mut s = store();
        manager(&mut s, "delta");
        ask(&s.db, "long", text);
        let args = json!({"action":"create","project":"delta","dispatch":"register"});
        let first = next(&mut s, "long", args.clone());
        assert!(first["result"]["goal"].is_string(), "{first}");
        assert_eq!(
            count(&s.db, "SELECT count(*) FROM dispatch_items"),
            1,
            "{text}"
        );
        launch(&s.db, "long").unwrap();
        let mut extra = args;
        extra["item"] = json!(2);
        assert_eq!(
            propose(&s.db, "long", extra)["reason"],
            "outside_dispatch_items"
        );
    }
}

#[test]
fn a_project_investigation_does_not_limit_a_different_project() {
    let mut s = store();
    manager(&mut s, "delta");
    second_team(&mut s, true);
    let user = "请给 delta 项目登记只读调查成果。另给 omega 项目开发导出功能。";
    ask(&s.db, "long", user);
    let mut args = json!({"action":"create","project":"delta","work_kind":"change","write_paths":["src"],"dispatch":"queue"});
    let denied = propose(&s.db, "long", args.clone());
    assert_ne!(denied["state"], "waiting", "{denied}");
    args["project"] = json!("omega");
    let second = next(&mut s, "long", args);
    assert_eq!(second["result"]["item"], 2, "{second}");
    assert_eq!(current(&s, "omega").orders[0].write_paths, ["src"]);
    launch(&s.db, "long").unwrap();
    let first = next(
        &mut s,
        "long",
        json!({"action":"create","project":"delta","work_kind":"read_only","dispatch":"queue"}),
    );
    assert_eq!(first["result"]["item"], 1, "{first}");
    assert!(current(&s, "delta").orders[0].write_paths.is_empty());
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_items WHERE constraints_json->>'read_only'=1"
        ),
        1
    );
}

#[test]
fn a_code_restriction_keeps_named_documentation_in_its_own_project() {
    let mut s = store();
    manager(&mut s, "Orchid-b254");
    another_team(&mut s, true, "Kestrel-4266");
    let user = "明天新人要同时接手两个项目，麻烦让两个团队各写一张中文速查卡。Orchid-b254 在项目根目录放一份 SPAWN.md，展示默认调用和同时指定 runner、model 的用法，提醒只能用关键字传这两项。Kestrel-4266 在自己的根目录放一份 TIME.md，演示 36 小时换成天和负半天换回小时。两边都要给出运行结果，实际试过例子再交给我，各自只加自己的文档，别改代码。";
    ask(&s.db, "long", user);
    for (i, (project, file, other)) in [
        ("Orchid-b254", "SPAWN.md", "TIME.md"),
        ("Kestrel-4266", "TIME.md", "SPAWN.md"),
    ]
    .into_iter()
    .enumerate()
    {
        let args = |path: &str| {
            json!({"action":"create","project":project,
            "work_kind":"change","write_paths":[path]})
        };
        if i > 0 {
            launch(&s.db, "long").unwrap();
        }
        for forbidden in [other, "src", "factory.py", "EXTRA.md"] {
            let blocked = propose(&s.db, "long", args(forbidden));
            assert_eq!(blocked["state"], "blocked_by_turn_intent", "{blocked}");
        }
        let done = next(&mut s, "long", args(file));
        assert_eq!(done["result"]["item"], i + 1, "{done}");
        let b = current(&s, project);
        assert_eq!(b.orders.len(), 1);
        assert_eq!(b.orders[0].write_paths, [file]);
        assert_eq!(b.orders[0].state, "READY");
        assert_document_details(&s, project, file, other, i);
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
}

#[test]
fn v05_final_acceptance_does_not_require_a_second_decision_to_start_work() {
    let mut s = store();
    manager(&mut s, "Orchid-e9f7");
    another_team(&mut s, true, "Kestrel-5e63");
    let user = "手上有两件小改动，请让两边同时开工，各自做完各自交给我看。Orchid-e9f7 这边，我建 Agent 的时候想按需指定 harness 和 model，两个可以单独选，也可以一起选。只填名字还得跟现在一样，没填的那一项也要沿用原来的默认值。Kestrel-5e63 那边想加个把分钟数换成小时数的函数，叫 hours_from_minutes，算出来保留小数，比如 90 分钟是 1.5 小时，负数也照算，原来的天数换算别受影响。两边都请补自动化测试，跑过后给我看改了什么、测试命令和结果。只在本地做，等我验收。";
    ask(&s.db, "parallel", user);
    for (i, project) in ["Orchid-e9f7", "Kestrel-5e63"].into_iter().enumerate() {
        if i > 0 {
            launch(&s.db, "parallel").unwrap();
        }
        let done = next(
            &mut s,
            "parallel",
            json!({"action":"create","project":project,
            "work_kind":"change","dispatch":"execute"}),
        );
        let b = current(&s, project);
        assert_eq!(b.orders.len(), 1, "unexpected review on project {project}");
        assert_eq!(done["result"]["item"], i + 1);
        assert_eq!(b.orders[0].state, "READY");
        let brief = orders::leader_brief(&s.db, project, &b.orders[0].id)
            .unwrap()
            .unwrap();
        let text = brief["user"].as_str().unwrap();
        assert!(text.contains(["harness", "90 分钟"][i]), "{text}");
        assert!(!text.contains(["90 分钟", "harness"][i]), "{text}");
        assert!(text.contains("自动化测试"), "{text}");
        assert!(text.contains("只在本地"), "{text}");
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
}

#[test]
fn two_named_documents_are_the_only_exceptions_to_the_other_files_restriction() {
    let mut s = store();
    manager(&mut s, "Orchid-d2c0");
    another_team(&mut s, true, "Kestrel-b11e");
    let user = "请同时安排两边各写一份给新同事看的中文速查文档，做完分别交我验收。Orchid-d2c0 只新增根目录的 AGENT_QUICKSTART.md，举例说明新建 Agent 只给名字、单选 Harness、单选模型和两项都选时的默认值与结果。Kestrel-b11e 只新增根目录的 TIME_UNITS.md，说明天数和小时怎么双向换算，用半天和 36 小时各举一个例子。两边各交这一份文档就好，都不要改代码、测试或任何其他文件。";
    ask(&s.db, "long", user);
    for (i, (project, file, other)) in [
        ("Orchid-d2c0", "AGENT_QUICKSTART.md", "TIME_UNITS.md"),
        ("Kestrel-b11e", "TIME_UNITS.md", "AGENT_QUICKSTART.md"),
    ]
    .into_iter()
    .enumerate()
    {
        let args = |path: &str| {
            json!({"action":"create","project":project,
            "work_kind":"change","write_paths":[path]})
        };
        if i > 0 {
            launch(&s.db, "long").unwrap();
        }
        for forbidden in [other, "src", "factory.py", "EXTRA.md", "test_units.py"] {
            let blocked = propose(&s.db, "long", args(forbidden));
            assert_eq!(blocked["state"], "blocked_by_turn_intent", "{blocked}");
        }
        let done = next(&mut s, "long", args(file));
        assert_eq!(done["result"]["item"], i + 1, "{done}");
        let b = current(&s, project);
        assert_eq!(b.orders.len(), 1);
        assert_eq!(b.orders[0].write_paths, [file]);
        assert_eq!(b.orders[0].state, "READY");
        let brief = orders::leader_brief(&s.db, project, &b.orders[0].id)
            .unwrap()
            .unwrap();
        let text = brief["user"].as_str().unwrap();
        for phrase in [
            file,
            "中文速查文档",
            "不要改代码",
            ["Harness", "36 小时"][i],
        ] {
            assert!(text.contains(phrase), "{phrase}: {text}");
        }
        assert!(
            !text.contains(other) && !text.contains(["36 小时", "Harness"][i]),
            "{text}"
        );
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
}

fn assert_document_details(s: &Store, project: &str, file: &str, other: &str, i: usize) {
    let message:String=s.db.query_row("SELECT body->>'$.effect.context.user' FROM chat_requests WHERE decision->>'decision'='manager_advice' AND body->>'$.effect.target.project'=? ORDER BY seq DESC LIMIT 1", [project], |r| r.get(0)).unwrap();
    let b = current(s, project);
    let root = &b.orders[0];
    let work = orders::leader_brief(&s.db, project, &root.id)
        .unwrap()
        .unwrap()["user"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        orders::leader_brief(&s.db, ["Kestrel-4266", "Orchid-b254"][i], &root.id)
            .unwrap()
            .is_none()
    );
    for details in [message, work] {
        for phrase in [file, "中文速查卡", "运行结果", ["关键字", "36 小时"][i]] {
            assert!(
                details.contains(phrase),
                "missing {phrase} for {project}: {details}"
            );
        }
        assert!(!details.contains(other), "mixed projects: {details}");
        assert!(
            !details.contains(["负半天", "runner"][i]),
            "mixed projects: {details}"
        );
    }
}

#[test]
fn a_private_schedule_does_not_erase_the_leaders_own_instruction() {
    for (schedule, allowed) in [
        ("After the smoke tests", true),
        ("After OMEGA is accepted", false),
        ("先等 omega 的导出结果", false),
        ("After omega-next is ready", true),
        ("/tmp/schedule-fixture", false),
    ] {
        let mut s = store();
        manager(&mut s, "delta");
        another_team(&mut s, true, "omega");
        let text = "请给 delta 项目做导入，保留 UTF-8 编码。";
        ask(&s.db, "long", text);
        let request = propose(&s.db, "long", json!({"project":"delta","action":"create"}));
        let waiting = stop(&s.db, "long");
        assert_eq!(
            waiting["manager_consultation"], request["request"],
            "{waiting}"
        );
        let run = json!({"action":"personal.perform","id":request["request"],"resume":true,
                         "platform":{"installed":["pi","codex"]}});
        send_manager(&mut s, &run);
        let mut advice = advice_receipt(&run);
        advice["reply"]["schedule"] = json!(schedule);
        s.secretary(&advice).unwrap();
        s.secretary(&run).unwrap();
        let order = &current(&s, "delta").orders[0];
        let brief = orders::leader_brief(&s.db, "delta", &order.id)
            .unwrap()
            .expect(schedule);
        assert!(
            brief["user"]
                .as_str()
                .is_some_and(|user| user.contains("保留 UTF-8")),
            "{brief}"
        );
        assert_eq!(
            brief["schedule"].as_str(),
            allowed.then_some(schedule),
            "{brief}"
        );
        assert!(orders::leader_brief(&s.db, "omega", &order.id)
            .unwrap()
            .is_none());
    }
}

#[test]
fn explicit_reference_preserves_only_the_previous_project_brief() {
    let mut s = store();
    manager(&mut s, "Orchid-b254");
    another_team(&mut s, true, "Kestrel-4266");
    let prior = "明天新人要同时接手两个项目，麻烦让两个团队各写一张中文速查卡。Orchid-b254 在项目根目录放一份 SPAWN.md，展示默认调用和同时指定 runner、model 的用法，提醒只能用关键字传这两项。Kestrel-4266 在自己的根目录放一份 TIME.md，演示 36 小时换成天和负半天换回小时。两边都要给出运行结果，实际试过例子再交给我，各自只加自己的文档，别改代码。";
    ask(&s.db, "earlier", prior);
    let pairs = [
        ("Orchid-b254", "SPAWN.md", "TIME.md"),
        ("Kestrel-4266", "TIME.md", "SPAWN.md"),
    ];
    let args = |project: &str, path: &str| json!({"action":"create","project":project,"work_kind":"change","write_paths":[path]});
    // Replay a previous client that withheld both assignments under a code hold.
    for (project, file, _) in pairs {
        let mut prev = args(project, file);
        prev["write_paths"] = json!([file, "src"]);
        assert_eq!(
            propose(&s.db, "earlier", prev)["state"],
            "blocked_by_turn_intent"
        );
    }
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":"earlier","answer":"No orders created."}),
    )
    .unwrap();
    ask(&s.db,"long","明天是新人使用的时间，今天就要交付。请现在同时把上面两张速查卡安排给各自团队，Orchid-b254 做 SPAWN.md，Kestrel-4266 做 TIME.md，示例和范围都按上一条来。");
    for (i, (project, file, other)) in pairs.into_iter().enumerate() {
        if i > 0 {
            launch(&s.db, "long").unwrap();
        }
        let done = next(&mut s, "long", args(project, file));
        assert_eq!(done["result"]["item"], i + 1);
        assert_document_details(&s, project, file, other, i);
    }
}

#[test]
fn global_file_restrictions_hold_for_every_item() {
    let mut s = store();
    manager(&mut s, "delta");
    second_team(&mut s, true);
    ask(
        &s.db,
        "long",
        "请给 delta 项目调查导出失败。另给 omega 项目调查导入失败。两项都只读，不要改文件。",
    );
    for project in ["delta", "omega"] {
        let q = propose(
            &s.db,
            "long",
            json!({"action":"create","project":project,"work_kind":"change","write_paths":["src"],"dispatch":"queue"}),
        );
        assert_ne!(q["state"], "waiting", "{q}");
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
}

#[test]
fn the_picker_scopes_a_shared_project_alias_to_its_actual_clause() {
    for shared in [true, false] {
        let mut s = store();
        manager(&mut s, "My-Power-Agent");
        second_team(&mut s, true);
        s.execute_control(ControlCommand::CreateProject {
            name: "Mobile-Photo-Album".into(),
            location: "/second".into(),
            hub_git_path: "/second".into(),
        })
        .unwrap();
        let user = if shared {
            "请分别给 MPA 项目和 omega 项目各做一版系统说明"
        } else {
            "请给 omega 项目登记导出功能。另给 MPA 项目登记导入功能。"
        };
        ask(&s.db, "long", user);
        let args = json!({"action":"create","project":"My-Power-Agent","dispatch":"register"});
        let q = propose(&s.db, "long", args.clone());
        stop(&s.db, "long");
        let r = requests::get(&s.db, q["request"].as_str().unwrap()).unwrap();
        assert_eq!(
            r["choices"],
            json!(["Mobile-Photo-Album", "My-Power-Agent"])
        );
        s.secretary(
            &json!({"action":"personal.decide","id":r["id"],"revision":r["revision"],
            "decision":"answer","choices":[2]}),
        )
        .unwrap();
        launch(&s.db, "long").unwrap();
        let selected = next(&mut s, "long", args);
        assert_eq!(
            selected["result"]["item"],
            if shared { 1 } else { 2 },
            "{selected}"
        );
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 2);
        assert!(current(&s, "Mobile-Photo-Album").orders.is_empty());
        launch(&s.db, "long").unwrap();
        let other = next(
            &mut s,
            "long",
            json!({"action":"create","project":"omega","dispatch":"register"}),
        );
        assert_eq!(other["result"]["item"], if shared { 2 } else { 1 });
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
    }
}
