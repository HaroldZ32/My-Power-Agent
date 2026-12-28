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

fn seed_history(db: &Connection) {
    let m = message(db, "seed");
    db.execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1000)
      INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms)
      SELECT ?1,'previous-'||i,'seed','done',json_object('prompt','entry '||i,'answer','ok'),i,i FROM n",
      [m["to"]["identity"].as_str()]).unwrap();
}

fn hundred_pages(db: &Connection) {
    let mut args = json!({"view":"history"});
    for page in 1..=100 {
        let r = call(db, "chat_lookup", args.clone());
        assert_eq!(r["items"].as_array().unwrap().len(), 10);
        let p = receipt(db, "long").unwrap()["progress"].clone();
        assert_eq!(p["version"], page);
        assert_eq!(p["stalls"], 0);
        assert_eq!(p["attempt"], 1);
        assert_eq!(r["cursor"].is_object(), page < 100);
        args["cursor"] = r["cursor"].clone();
    }
    assert!(receipt(db, "long").unwrap()["progress"].to_string().len() < 512);
}

#[test]
fn hundred_valid_pages_then_one_goal_with_or_without_a_manager() {
    for appointed in [false, true] {
        let mut s = store();
        if appointed {
            manager(&mut s, "delta")
        } else {
            team(&mut s, "delta")
        }
        seed_history(&s.db);
        let mut msg = message(&s.db, "long");
        msg["text"] = json!("给 delta 工程登记一个任务，让 Agent 能看到当前日期");
        begin(&s.db, &msg).unwrap();
        launch(&s.db, "long").unwrap();
        hundred_pages(&s.db);
        let platform = json!({"installed":["pi","codex"]});
        let proposal=requests::tool(&s.db,&json!({"request_id":"long","actor":secretary_id(&s.db).unwrap(),"tool":"chat_goal",
            "args":{"action":"create","project":"delta","dispatch":"queue","work_kind":"change","write_paths":["src"],
             "outcome":"Show date","scope":"clock","acceptance":"Correct date","verification":"Test clock"},
            "platform":platform})).unwrap();
        let waiting = finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":"long","reason":"service_interrupted"}),
        )
        .unwrap();
        let id = &proposal["request"];
        assert_eq!(waiting["progress"]["wait"]["id"], *id);
        let mut run =
            json!({"action":"personal.perform","id":id,"platform":platform,"resume":true});
        if appointed {
            assert_eq!(waiting["progress"]["wait"]["kind"], "manager");
            assert_eq!(waiting["manager_consultation"], *id);
            assert!(s.secretary(&run).unwrap().value["manager_job"].is_object());
            run["phase"] = json!("manager_check");
            s.secretary(&run).unwrap();
            run.as_object_mut().unwrap().remove("phase");
            run["manager_reply"] = json!({"outcome":"Show date","scope":"Clock","acceptance":"Correct date","verification":"Test clock"});
        } else {
            assert_eq!(waiting["progress"]["wait"]["kind"], "plan");
            let r = requests::get(&s.db, id.as_str().unwrap()).unwrap();
            s.secretary(&json!({"action":"personal.decide","id":id,"revision":r["revision"],"decision":"approve","review_id":r["review_id"]})).unwrap();
        }
        let result = s.secretary(&run).unwrap().value;
        assert_eq!(result["state"], "done", "{result}");
        assert!(s.secretary(&run).unwrap().value["resume"].is_null());
        let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
        let b = Board::load(&s.db, &p).unwrap();
        assert!(!b.automatic);
        assert_eq!(b.orders.len(), 1);
        let approvals: i64 =
            s.db.query_row(
                "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(approvals, i64::from(!appointed));
        let next = launch(&s.db, "long").unwrap();
        assert_eq!(next["continuation"]["confirmed"], true);
        assert_eq!(next["progress"]["attempt"], 2);
        assert_eq!(next["progress"]["last_kind"], "receipt");
        assert!(next["progress"]["wait"].is_null());
    }
}

#[test]
fn only_new_facts_or_first_end_count_across_activity_drift_and_errors() {
    let s = store();
    start(&s.db);
    let db = &s.db;
    let page = |i, items: Value, cursor: Value| {
        json!({"state":"verified","source":{"view":"progress","instance":"uid"},
        "observed_ms":i,"query":i,"sort_order":i,"version":i,"offset":i,"cursor":cursor,"orders":items})
    };
    let initial = page(
        1,
        json!([{"id":"first","state":"ready"},{"id":"second"}]),
        json!({"offset":2}),
    );
    let first = progress::observe(db, "long", &initial).unwrap();
    let activity = json!({"request_id":"long","attempt":1});
    progress::activity(db, &activity).unwrap();
    assert!(progress::activity(db, &json!({"request_id":"long","attempt":2})).is_err());
    for i in 1..=7 {
        let data = page(
            i,
            json!([{"id":"second"},{"id":"first","state":"ready"}]),
            json!({"offset":i}),
        );
        let p = progress::observe(db, "long", &data).unwrap();
        assert_eq!(p["last_progress_ms"], first["last_progress_ms"]);
        assert_eq!(p["stalls"], i);
        assert_eq!(p["version"], 1);
    }
    let mut error = activity;
    error["failed"] = json!(true);
    assert_eq!(progress::activity(db, &error).unwrap()["stage"], "rebuild");
    let last = page(9, json!([{"id":"second"}]), Value::Null);
    assert_eq!(progress::observe(db, "long", &last).unwrap()["version"], 2);
    assert_eq!(progress::observe(db, "long", &last).unwrap()["stalls"], 1);
    let changed = page(10, json!([{"id":"second","owner":"new"}]), Value::Null);
    assert_eq!(
        progress::observe(db, "long", &changed).unwrap()["version"],
        3
    );
    let mut recreated = changed;
    recreated["source"]["instance"] = json!("new-uid");
    assert_eq!(
        progress::observe(db, "long", &recreated).unwrap()["version"],
        4
    );
}

#[test]
fn line_only_group_pages_and_changed_contacts_are_real_facts() {
    let s = store();
    start(&s.db);
    let page = |group: &str, contact: &str| {
        json!({
            "state":"verified","source":{"view":"groups","instance":"uid"},
            "lines":[{"kind":"group","group_id":group,"contact":contact,"members":1}],
            "cursor":{"offset":12}
        })
    };
    for (group, contact, version) in [("a", "1", 1), ("b", "1", 2), ("a", "1", 2), ("b", "2", 3)] {
        let p = progress::observe(&s.db, "long", &page(group, contact)).unwrap();
        assert_eq!(p["version"], version);
    }
}

#[test]
fn business_deadline_count_and_version_rows_survive_selector_normalization() {
    let s = store();
    start(&s.db);
    let seen = |item: Value| {
        let mut item = item;
        item["state"] = json!("verified");
        item["source"] = json!({"instance":"demo","view":item["topic"]});
        progress::observe(&s.db, "long", &item).unwrap()["version"]
            .as_u64()
            .unwrap()
    };
    for (i, expected) in [(1, 1), (2, 2), (2, 2)] {
        assert_eq!(
            seen(json!({"topic":"tracking","items":[{"id":"x","due_ms":i}]})),
            expected
        );
    }
    for (i, expected) in [(1, 3), (2, 4), (2, 4)] {
        assert_eq!(
            seen(json!({"topic":"team_count","total":i,"leaders":1})),
            expected
        );
    }
    for revision in 10..20 {
        assert_eq!(
            seen(json!({"topic":"versions","matched":false,"items":[],"target_revision":revision})),
            5
        );
    }
    for (target, expected) in [(1, 6), (2, 7), (2, 7)] {
        assert_eq!(
            seen(
                json!({"topic":"versions","matched":true,"items":[{"target_revision":target,"revision":3,"is_head":true}]})
            ),
            expected
        );
    }
}

fn appointment_store() -> Store {
    let mut s = store();
    team(&mut s, "delta");
    s.execute_control(ControlCommand::SpawnAgent {
        id: "8921".into(),
        name: "Alex".into(),
        token_hash: sha256_hex("8921"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    s
}

#[test]
fn advice_modes_preserve_legacy_limits_and_never_refund_used_calls() {
    let s = appointment_store();
    let empty = director::appointment(&s.db).unwrap();
    let mut req = json!({"action":"appoint","epoch":empty["epoch"],"level":2,"agent":"8921","projects":["delta"],"expires_ms":now_ms()+60000});
    let preview = |req: &Value, m: &Value| Store::manager_policy(&s.db, req, m).unwrap().1;
    let manual = preview(&req, &empty);
    assert!(manual["advice_per_matter"].is_null() && manual["advice_calls"].is_null());
    req["advice_calls"] = json!(0);
    assert_eq!(manual, preview(&req, &empty));
    req["advice_per_matter"] = json!(true);
    assert!(Store::manager_policy(&s.db, &req, &empty).is_err());
    req.as_object_mut().unwrap().remove("advice_per_matter");
    req["advice_calls"] = json!(4);
    let mut existing = json!({"epoch":req["epoch"],"agent":"8921","policy":preview(&req,&empty)});
    existing["policy"]["advice_used"] = json!(4);
    req.as_object_mut().unwrap().remove("advice_calls");
    assert_eq!(preview(&req, &existing), existing["policy"]);
    req["advice_calls"] = json!(0);
    existing["policy"] = preview(&req, &existing);
    assert!(existing["policy"]["advice_calls"].is_null());
    assert_eq!(existing["policy"]["advice_used"], 4);
    req.as_object_mut().unwrap().remove("advice_calls");
    req["advice_per_matter"] = json!(true);
    existing["policy"] = preview(&req, &existing);
    assert_eq!(existing["policy"]["advice_per_matter"], true);
    assert_eq!(existing["policy"]["advice_used"], 4);
    req["level"] = json!(0);
    assert!(Store::manager_policy(&s.db, &req, &existing).is_err());
    req["level"] = json!(1);
    req.as_object_mut().unwrap().remove("advice_per_matter");
    assert_eq!(preview(&req, &existing)["advice_per_matter"], true);
    req["advice_calls"] = json!(4);
    let capped = preview(&req, &existing);
    assert!(capped["advice_per_matter"].is_null());
    assert_eq!(capped["advice_used"], 4);
    req.as_object_mut().unwrap().remove("advice_calls");
    req["expires_ms"] = json!(now_ms() + 90000);
    assert!(preview(&req, &existing)["advice_per_matter"].is_null());
}

#[test]
fn automatic_advice_requires_visible_review_and_stops_at_one_per_instruction() {
    let mut s = appointment_store();
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    let offer = tool_request(
        &s.db,
        "appoint-one",
        "chat_assignment",
        &json!({"action":"appoint","person":"8921","projects":["delta"],"days":7,"level":2}),
    );
    let r = requests::get(&s.db, offer["request"].as_str().unwrap()).unwrap();
    assert_eq!(r["envelope"]["cost_bound"]["advice_per_matter"], true);
    let mut approval = json!({"action":"personal.decide","id":r["id"],"revision":1,"decision":"approve","review_id":r["review_id"]});
    assert_eq!(
        s.secretary(&approval).unwrap_err().code(),
        "explicit_advice_review_required"
    );
    approval["advice_per_matter"] = json!(true);
    s.secretary(&approval).unwrap();
    let end = s
        .secretary(&json!({"action":"personal.perform","id":r["id"]}))
        .unwrap()
        .value;
    assert_eq!(end["state"], "done", "{end}");
    let db = &s.db;
    let mut input = message(db, "task");
    input["text"] = json!("给 delta 工程登记一个任务，让 Agent 能看到当前日期");
    begin(db, &input).unwrap();
    launch(db, "task").unwrap();
    let propose = |db: &Connection, tool: &str, args: Value| {
        let ask = requests::tool(
            db,
            &json!({"request_id":"task","actor":secretary_id(db).unwrap(),"tool":tool,
        "args":args,
        "platform":{"installed":["pi","codex"]}}),
        )
        .unwrap();
        assert_eq!(ask["state"], "waiting", "{ask}");
        finish(
            db,
            &json!({"action":"personal.finish","request_id":"task","reason":"service_interrupted"}),
        )
        .unwrap()
    };
    let first = propose(
        db,
        "chat_goal",
        json!({"action":"create","project":"delta","dispatch":"register"}),
    );
    let id = &first["manager_consultation"];
    assert!(id.is_string(), "{first}");
    let mut run = json!({"action":"personal.perform","id":id,"platform":{"installed":["pi","codex"]},"resume":true});
    assert!(s.secretary(&run).unwrap().value["manager_job"].is_object());
    run["phase"] = json!("manager_check");
    s.secretary(&run).unwrap();
    assert!(s.secretary(&run).is_err());
    run.as_object_mut().unwrap().remove("phase");
    run["manager_reply"] = json!({"outcome":"Show date","scope":"Clock","acceptance":"Correct date","verification":"Test clock"});
    let applied = s.secretary(&run).unwrap().value;
    assert_eq!(applied["resume"]["status"], "queued", "{applied}");
    launch(&s.db, "task").unwrap();
    let again = propose(
        &s.db,
        "chat_staffing",
        json!({"mode":"hire","count":1,"project":"delta","harness":"pi"}),
    );
    assert_eq!(again["status"], "waiting");
    assert!(again["manager_consultation"].is_null());
    assert_eq!(
        director::appointment(&s.db).unwrap()["policy"]["advice_used"],
        1
    );
}
