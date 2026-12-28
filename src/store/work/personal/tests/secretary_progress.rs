use super::*;

fn call(db: &Connection, tool: &str, args: Value) -> Value {
    requests::tool(
        db,
        &json!({"request_id":"long","actor":secretary_id(db).unwrap(),
        "tool":tool,"args":args}),
    )
    .unwrap()
}

fn start(db: &Connection) {
    let mut msg = message(db, "long");
    msg["text"] = json!("给 delta 建一个任务，做一个导出功能");
    begin(db, &msg).unwrap();
    launch(db, "long").unwrap();
}

fn resume(db: &Connection, request: &Value, decision: Value) -> Value {
    let stop = finish(
        db,
        &json!({"action":"personal.finish","request_id":"long","reason":"service_interrupted"}),
    )
    .unwrap();
    assert_eq!(stop["status"], "waiting");
    let mut req = decision;
    req["id"] = request["request"].clone();
    req["revision"] = request["revision"].clone();
    requests::decide(db, &req).unwrap();
    launch(db, "long").unwrap()
}

#[test]
fn secretary_can_propose_after_many_lookups_and_keep_the_latest_evidence() {
    let mut s = store();
    team(&mut s, "delta");
    start(&s.db);
    for n in 0..24 {
        let r = call(
            &s.db,
            "chat_lookup",
            json!({"view":"history","query":format!("item {n}")}),
        );
        assert_eq!(r["state"], "verified");
    }
    let goal = call(
        &s.db,
        "chat_goal",
        json!({"action":"create","project":"delta",
        "work_kind":"change","write_paths":["src"],"outcome":"Report export",
        "scope":"reports","acceptance":"CSV opens","verification":"test quoting"}),
    );
    assert_eq!(goal["state"], "waiting");
    let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
    assert!(Board::load(&s.db, &project).unwrap().orders.is_empty());
    let waiting = finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":"long","reason":"service_interrupted"}),
    )
    .unwrap();
    assert_eq!(waiting["status"], "waiting");
    let pending = requests::get(&s.db, goal["request"].as_str().unwrap()).unwrap();
    let approve = json!({"action":"personal.decide","id":goal["request"],"revision":goal["revision"],
        "review_id":pending["review_id"],"decision":"approve"});
    s.secretary(&approve).unwrap();
    let run = json!({"action":"personal.perform","id":goal["request"],"resume":true});
    let done = s.secretary(&run).unwrap().value;
    assert_eq!(done["state"], "done");
    let replay = s.secretary(&run).unwrap().value;
    assert_eq!(replay["result"], done["result"]);
    assert!(replay.get("resume").is_none());
    assert_eq!(Board::load(&s.db, &project).unwrap().orders.len(), 1);
    let next = launch(&s.db, "long").unwrap();
    assert_eq!(next["continuation"]["confirmed"], true);
    assert_eq!(
        next["checked_scopes"].as_array().unwrap().last().unwrap()["call_id"],
        goal["call_id"]
    );
    finish(
        &s.db,
        &json!({"request_id":"long","answer":"Report queued."}),
    )
    .unwrap();
    begin(&s.db, &message(&s.db, "next")).unwrap();
    let history = launch(&s.db, "next").unwrap()["history"].clone();
    assert_eq!(
        history[0]["evidence"].as_array().unwrap().last().unwrap()["call_id"],
        goal["call_id"]
    );
}

#[test]
fn secretary_keeps_recent_answers_past_eight_decisions() {
    let s = store();
    start(&s.db);
    for i in 1..=11 {
        let question = call(
            &s.db,
            "chat_question",
            json!({"question":format!("Format {i}?"),"choices":["CSV","PDF"]}),
        );
        assert_eq!(question["revision"], i);
        let updated = resume(&s.db, &question, json!({"decision":"answer","choices":[1]}));
        assert_eq!(updated["continuation"]["question"], format!("Format {i}?"));
        if i > 1 {
            assert_eq!(
                updated["earlier_answers"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()["question"],
                format!("Format {}?", i - 1)
            );
        }
    }
}

#[test]
fn interleaved_new_work_is_not_an_identical_read_loop() {
    let s = store();
    start(&s.db);
    for i in 0..10 {
        let list = call(&s.db, "chat_lookup", json!({"view":"projects"}));
        assert_eq!(list["state"], "verified");
        let r = call(
            &s.db,
            "chat_lookup",
            json!({"view":"history","query":format!("item {i}")}),
        );
        assert_eq!(r["state"], "verified");
    }
}

#[test]
fn business_views_require_no_new_host_or_grant_and_memory_stays_out_of_lookup() {
    let mut s = store();
    team(&mut s, "delta");
    start(&s.db);
    for view in [
        "attention",
        "progress",
        "delegations",
        "reports",
        "decisions",
        "grants",
        "groups",
        "meetings",
    ] {
        let result = call(&s.db, "chat_lookup", json!({"view":view,"project":"delta"}));
        assert_eq!(result["state"], "verified", "{view} {result}");
    }
    let reused = call(
        &s.db,
        "chat_lookup",
        json!({"view":"progress","project":"delta","filter":"all"}),
    );
    assert_eq!(reused["reused"], true);
    for args in [
        json!({"view":"memory_get","project":"delta"}),
        json!({"view":"progress","project":"delta","agent_id":"8381"}),
    ] {
        assert!(requests::tool(&s.db,&json!({"request_id":"long","actor":secretary_id(&s.db).unwrap(),"tool":"chat_lookup","args":args})).is_err());
    }
    assert_eq!(list(&s.db, &json!({})).unwrap()["pending"], json!([]));
    let p = call(
        &s.db,
        "chat_inquiry",
        json!({"project":"delta","question":"What is left?"}),
    );
    assert_eq!(p["state"], "waiting");
    assert_eq!(p["revision"], 1);
}

fn manager(store: &mut Store, name: &str) {
    team(store, name);
    store.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    people::insert(&store.db, "8921", "Alex").unwrap();
    let uid = knowledge::uid(&store.db, name).unwrap();
    director::replace_appointment(
        &store.db,
        Some("8921"),
        &json!({"level":2,"projects":{(name):uid},"expires_ms":now_ms()+60000,"advice_calls":4}),
    )
    .unwrap();
}

fn delegate(s: &mut Store, text: &str, args: Value) -> Value {
    let mut msg = message(&s.db, "long");
    msg["text"] = json!(text);
    begin(&s.db, &msg).unwrap();
    launch(&s.db, "long").unwrap();
    let p = requests::tool(
        &s.db,
        &json!({"request_id":"long","actor":secretary_id(&s.db).unwrap(),
        "tool":"chat_goal","args":args,"platform":{"installed":["pi","codex"]}}),
    )
    .unwrap();
    assert_eq!(p["state"], "waiting", "{p}");
    let turn = finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":"long","reason":"service_interrupted"}),
    )
    .unwrap();
    if turn["manager_consultation"].is_null() {
        return p;
    }
    let mut run = json!({"action":"personal.perform","id":p["request"],"platform":{"installed":["pi","codex"]},"resume":true});
    assert!(s.secretary(&run).unwrap().value["manager_job"].is_object());
    run["phase"] = json!("manager_check");
    assert_eq!(s.secretary(&run).unwrap().value["valid"], true);
    run.as_object_mut().unwrap().remove("phase");
    run["manager_reply"] = json!({"outcome":"Show local date","scope":"Clock","acceptance":"Correct date","verification":"Unit test"});
    let done = s.secretary(&run).unwrap().value;
    let replay = s.secretary(&run).unwrap().value;
    assert!(replay["resume"].is_null());
    done
}

#[test]
fn manager_may_queue_scoped_goal_once_but_cannot_grant_new_runs() {
    let name = "My-Power-Agent";
    for mode in ["queue", "run"] {
        let mut s = store();
        manager(&mut s, name);
        let done = delegate(
            &mut s,
            "给MPA工程下个指令，让AGENT能看见日期",
            json!({"action":"create","project":name,"work_kind":"change","write_paths":["src"],"dispatch":mode}),
        );
        let p = Store::query_project(&s.db, name).unwrap().unwrap();
        let b = Board::load(&s.db, &p).unwrap();
        if mode == "queue" {
            assert_eq!(done["result"]["managed_by"]["agent"], "8921", "{done}");
            assert_eq!(done["result"]["queue_only"], true);
            assert_eq!(done["resume"]["status"], "queued");
            assert_eq!(b.orders.len(), 1);
            assert!(list(&s.db, &json!({})).unwrap()["pending"]
                .as_array()
                .unwrap()
                .is_empty());
        } else {
            assert!(done["next_review"].is_string(), "{done}");
            assert!(b.orders.is_empty());
            let page = list(&s.db, &json!({})).unwrap();
            assert_eq!(page["pending"].as_array().unwrap().len(), 1);
            assert_eq!(
                page["pending"][0]["effect"]["order"]["outcome"],
                "Show local date"
            );
        }
        assert!(!b.automatic);
    }
}

#[test]
fn secretary_selection_needs_one_complete_review_with_or_without_a_manager() {
    for appointed in [true, false] {
        let mut s = store();
        if appointed {
            manager(&mut s, "delta")
        } else {
            team(&mut s, "delta")
        }
        let pending = delegate(
            &mut s,
            "请秘书给 delta 登记一个任务",
            json!({"action":"create","project":"delta","dispatch":"register",
            "secretary_selection":true,"outcome":"Export","scope":"Reports","acceptance":"CSV","verification":"Run tests"}),
        );
        let page = list(&s.db, &json!({})).unwrap();
        let request = &page["pending"][0];
        assert_eq!(request["revision"], 1);
        assert_eq!(request["effect"]["action"], "create");
        assert_eq!(request["effect"]["order"]["outcome"], "Export");
        assert!(director::appointment(&s.db).unwrap()["policy"]["advice_used"].is_null());
        s.secretary(&json!({"action":"personal.decide","id":pending["request"],"revision":1,"review_id":request["review_id"],"decision":"approve"})).unwrap();
        let applied=s.secretary(&json!({"action":"personal.perform","id":pending["request"],"platform":{"installed":["pi","codex"]}})).unwrap().value;
        assert_eq!(applied["result"]["state"], "DRAFT", "{applied}");
        assert_eq!(list(&s.db, &json!({})).unwrap()["pending"], json!([]));
    }
}
