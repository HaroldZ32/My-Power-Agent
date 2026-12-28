use super::*;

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
    let replay = call(
        &s.db,
        "chat_goal",
        json!({"write_paths":["src","tests","docs"],
        "outcome":"Updated proposal","scope":"A larger project","action":"create",
        "project":"My-Power-Agent","secretary_selection":true,"dispatch":"run"}),
    );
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
            "请给 delta 项目登记两项同名独立成果"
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
        late(&mut s, id);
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
        s.execute_control(ControlCommand::CreateProject {
            name: "omega".into(),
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
            let p = Store::query_project(&tx, "omega").unwrap().unwrap();
            r["version"] = json!(Board::load(&tx, &p).unwrap().version);
            r["request_id"] = json!(mint_random_hex(8).unwrap());
            Store::work_tx(&tx, "omega", "0", &r, None).unwrap();
        }
        tx.commit().unwrap();
        if both {
            let mut policy = director::appointment(&s.db).unwrap()["policy"].clone();
            policy["projects"]["omega"] = json!(knowledge::uid(&s.db, "omega").unwrap());
            director::replace_appointment(&s.db, Some("8921"), &policy).unwrap();
        }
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
}
