use super::*;
mod dispatch_replay;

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
        json!({"view":"grants","project":"delta"}),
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
    s.secretary(&json!({"action":"personal.manager_receipt","id":run["id"],"reply":{"outcome":"Show local date","scope":"Clock","acceptance":"Correct date","verification":"Unit test"}})).unwrap();
    let done = s.secretary(&run).unwrap().value;
    let replay = s.secretary(&run).unwrap().value;
    assert!(replay["resume"].is_null());
    done
}

#[test]
fn manager_may_queue_scoped_goal_once_but_cannot_grant_new_runs() {
    let name = "My-Power-Agent";
    for mode in ["queue", "execute"] {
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
            s.secretary(&json!({"action":"personal.manager_receipt","id":run["id"],"reply":{"outcome":"Show date","scope":"Clock","acceptance":"Correct date","verification":"Test clock"}})).unwrap();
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
    assert_eq!(r["effect"]["policy"]["advice_per_matter"], true);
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
    let changes = db.total_changes();
    let canonical = &requests::get(db, r["id"].as_str().unwrap()).unwrap()["decision"];
    assert_eq!(
        requests::decide(db, canonical).unwrap_err().code(),
        "explicit_advice_review_required"
    );
    let mut stale = approval.clone();
    stale["review_id"] = json!("stale");
    assert_eq!(
        requests::decide(db, &stale).unwrap_err().code(),
        "stale_review"
    );
    let replay = requests::decide(db, &approval).unwrap();
    assert_eq!(replay["replay"], true);
    assert_eq!(replay["result"], end["result"]);
    assert_eq!(db.total_changes(), changes);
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
    s.secretary(&json!({"action":"personal.manager_receipt","id":run["id"],"reply":{"outcome":"Show date","scope":"Clock","acceptance":"Correct date","verification":"Test clock"}})).unwrap();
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

fn dispatch(db: &Connection, attempt: usize) {
    let req = json!({"request_id":"long","attempt":attempt});
    recovery::dispatch(db, &req).unwrap();
    assert!(recovery::dispatch(db, &req).is_err());
}

fn fail(db: &Connection, attempt: usize, reason: &str) -> Value {
    finish(db,&json!({"action":"personal.finish","request_id":"long","attempt":attempt,"reason":reason,"recovery":true})).unwrap()
}

fn repeated_page(db: &Connection) {
    for n in 0..=8 {
        let r = call(
            db,
            "chat_lookup",
            json!({"view":"history","query":format!("unknown item {n}")}),
        );
        assert_eq!(r["state"], "verified");
    }
}

#[test]
fn v20_independent_failures_after_verified_progress_can_recover_again() {
    let s = store();
    let db = &s.db;
    start(db);
    for attempt in 1..=4 {
        dispatch(db, attempt);
        let evidence = json!({"state":"verified","source":{"view":"progress","instance":"uid"},
            "orders":[{"id":format!("new-{attempt}"),"state":"ready"}]});
        let p = progress::observe(db, "long", &evidence).unwrap();
        assert!(p["recovered_causes"].is_null());
        assert_eq!(p["stalls"], 0);
        repeated_page(db);
        let pause = fail(db, attempt, "secretary_no_progress_loop");
        assert_eq!(pause["status"], "queued", "{pause}");
        let due = pause["progress"]["wait"]["check_ms"].as_i64().unwrap();
        assert_eq!(
            recovery::tick(db, due).unwrap()["jobs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let fresh = launch(db, "long").unwrap();
        assert_eq!(fresh["starts"], attempt + 1);
    }
}

#[test]
fn stall_survives_restart_with_one_rebuild_and_no_duplicate_wakeup() {
    let s = store();
    let db = &s.db;
    start(db);
    dispatch(db, 1);
    repeated_page(db);
    let first = fail(db, 1, "secretary_no_progress_loop");
    assert_eq!(first["status"], "queued", "{first}");
    assert_eq!(first["progress"]["stage"], "rebuilding");
    assert_eq!(first["round"], 1);
    assert!(ready_round(db, "long", Some(1)).is_err());
    recovery::recover_pending(db).unwrap();
    let due = first["progress"]["wait"]["check_ms"].as_i64().unwrap();
    assert_eq!(recovery::tick(db, due - 1).unwrap()["jobs"], json!([]));
    let job = recovery::tick(db, due).unwrap();
    assert_eq!(job["jobs"][0]["turn"]["request_id"], "long");
    assert_eq!(recovery::tick(db, due).unwrap()["jobs"], json!([]));
    let fresh = launch_round(db, "long", Some(1)).unwrap();
    assert_eq!(fresh["starts"], 2);
    assert_eq!(fresh["progress"]["rebuilt"], true);
    assert_eq!(fresh["prompt"], first["prompt"]);
    assert!(!fresh["checked_scopes"].as_array().unwrap().is_empty());
    assert!(recovery::dispatch(db, &json!({"request_id":"long","attempt":1})).is_err());
    dispatch(db, 2);
    assert_eq!(
        fail(db, 1, "secretary_no_progress_loop")["status"],
        "generating"
    );
    call(
        db,
        "chat_lookup",
        json!({"view":"history","query":"unknown again"}),
    );
    let stopped = fail(db, 2, "secretary_no_progress_loop");
    assert_eq!(stopped["status"], "interrupted");
    assert_eq!(stopped["progress"]["stage"], "reported");
    recovery::recover_pending(db).unwrap();
    assert_eq!(recovery::tick(db, i64::MAX).unwrap()["jobs"], json!([]));
    assert!(launch(db, "long").is_err());
}

#[test]
fn reserved_sent_and_cancelled_turns_have_distinct_outcomes() {
    for phase in ["reserved", "sent", "empty", "cancelled", "invalid"] {
        let s = store();
        let db = &s.db;
        start(db);
        if phase != "reserved" {
            dispatch(db, 1);
        }
        if phase == "cancelled" {
            finish(
                db,
                &json!({"action":"personal.interrupt","request_id":"long"}),
            )
            .unwrap();
        }
        if phase == "empty" {
            let ended = finish(
                db,
                &json!({"action":"personal.finish","request_id":"long",
                "attempt":1,"answer":"","recovery":true}),
            )
            .unwrap();
            assert_eq!(ended["progress"]["stage"], "reported");
        }
        if phase == "invalid" {
            repeated_page(db);
            progress::activity(db, &json!({"request_id":"long","attempt":1,"failed":true}))
                .unwrap();
            fail(db, 1, "secretary_no_progress_loop");
        }
        recovery::recover_pending(db).unwrap();
        let t = receipt(db, "long").unwrap();
        let batch = recovery::tick(db, now_ms() + 2000).unwrap();
        if phase == "reserved" {
            assert_eq!(t["status"], "queued");
            assert_eq!(batch["jobs"].as_array().unwrap().len(), 1);
            launch(db, "long").unwrap();
            recovery::recover_pending(db).unwrap();
            assert!(launch(db, "long").is_err());
        } else {
            assert_eq!(t["status"], "interrupted", "{phase}");
            assert_eq!(t["starts"], 1);
            assert_eq!(batch["jobs"], json!([]));
            assert_eq!(
                t["reason"],
                match phase {
                    "sent" => "personal_result_unknown",
                    "empty" => "empty_service_reply",
                    "cancelled" => "service_interrupted",
                    _ => "secretary_no_progress_loop",
                }
            );
        }
    }
}

fn pending_manager(s: &mut Store) -> Value {
    manager(s, "delta");
    start(&s.db);
    dispatch(&s.db, 1);
    let ask = requests::tool(
        &s.db,
        &json!({"request_id":"long","actor":secretary_id(&s.db).unwrap(),
        "tool":"chat_goal","args":{"project":"delta","action":"create","dispatch":"register"},
        "platform":{"installed":["pi","codex"]}}),
    )
    .unwrap();
    assert_eq!(ask["state"], "waiting", "{ask}");
    let t = fail(&s.db, 1, "service_interrupted");
    assert_eq!(t["manager_consultation"], ask["request"], "{t}");
    json!({"action":"personal.perform","id":ask["request"],"resume":true,"platform":{"installed":["pi","codex"]}})
}

fn send_manager(s: &mut Store, run: &Value) -> Value {
    let job = s.secretary(run).unwrap().value;
    assert!(job["manager_job"].is_object(), "{job}");
    let mut check = run.clone();
    check["phase"] = json!("manager_check");
    check["manager_attempt"] = job["manager_job"]["attempt"].clone();
    if check["manager_attempt"] != run["id"] {
        let mut stale = check.clone();
        stale["manager_attempt"] = run["id"].clone();
        assert_eq!(
            s.secretary(&stale).unwrap_err().code(),
            "stale_dispatch_attempt"
        );
    }
    assert_eq!(s.secretary(&check).unwrap().value["valid"], true);
    assert!(s.secretary(&check).is_err());
    check["manager_attempt"].take()
}

fn advice_receipt(run: &Value) -> Value {
    json!({"action":"personal.manager_receipt","id":run["id"],"reply":{"outcome":"Show date","scope":"Clock",
        "acceptance":"Correct date","verification":"Test clock"}})
}

#[test]
fn old_consultations_keep_their_step_records_and_cannot_relaunch() {
    for dispatched in [false, true] {
        let mut s = store();
        let run = pending_manager(&mut s);
        if dispatched {
            send_manager(&mut s, &run);
        }
        let count = |s: &Store| {
            s.db.query_row(
                "SELECT count(*) FROM chat_plan_steps WHERE request=?",
                [run["id"].as_str().unwrap()],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        let steps = count(&s);
        s.db.execute(
            "UPDATE personal_turns SET body=json_remove(body,'$.reply_protocol')",
            [],
        )
        .unwrap();
        for _ in 0..2 {
            recovery::recover_pending(&s.db).unwrap();
            assert_eq!(
                recovery::tick(&s.db, now_ms() + 2000).unwrap()["jobs"],
                json!([])
            );
            assert_eq!(
                receipt(&s.db, "long").unwrap()["reason"],
                "review_required_after_upgrade"
            );
            assert!(s.secretary(&run).is_err());
            assert_eq!(count(&s), steps);
        }
    }
}

#[test]
fn manager_reconciles_once_before_or_after_wakeup_and_keeps_unknown_charges() {
    for phase in [
        "before_send",
        "missing",
        "before_restart",
        "after_restart",
        "cancelled",
        "revoked",
    ] {
        let mut s = store();
        let run = pending_manager(&mut s);
        let mut reply = advice_receipt(&run);
        assert!(s.secretary(&reply).is_err());
        if phase == "before_send" {
            assert!(s.secretary(&run).unwrap().value["manager_job"].is_object());
            recovery::recover_pending(&s.db).unwrap();
            assert!(director::appointment(&s.db).unwrap()["policy"]["advice_used"].is_null());
            assert_eq!(
                recovery::tick(&s.db, now_ms() + 2000).unwrap()["jobs"][0]["plan"],
                run["id"]
            );
        }
        let attempt = send_manager(&mut s, &run);
        if phase == "before_send" {
            assert_ne!(attempt, run["id"]);
            assert_eq!(
                s.secretary(&reply).unwrap_err().code(),
                "stale_dispatch_attempt"
            );
        }
        reply["manager_attempt"] = attempt;
        if phase == "before_restart" || phase == "before_send" {
            s.secretary(&reply).unwrap();
        }
        recovery::recover_pending(&s.db).unwrap();
        let wait = receipt(&s.db, "long").unwrap()["progress"]["wait"].clone();
        let due = wait["check_ms"].as_i64().unwrap();
        if matches!(phase, "missing" | "after_restart" | "cancelled" | "revoked") {
            assert_eq!(recovery::tick(&s.db, due - 1).unwrap()["jobs"], json!([]));
            recovery::recover_pending(&s.db).unwrap();
            assert_eq!(
                receipt(&s.db, "long").unwrap()["progress"]["wait"]["check_ms"],
                due
            );
            if phase == "cancelled" {
                finish(
                    &s.db,
                    &json!({"action":"personal.interrupt","request_id":"long"}),
                )
                .unwrap();
            }
            if phase == "revoked" {
                director::replace_appointment(&s.db, None, &json!({})).unwrap();
            }
            if phase != "missing" {
                s.secretary(&reply).unwrap();
            }
        }
        let batch = recovery::tick(&s.db, due).unwrap();
        assert_eq!(recovery::tick(&s.db, due + 1).unwrap()["jobs"], json!([]));
        if phase == "missing" || phase == "cancelled" {
            assert_eq!(batch["jobs"], json!([]));
            let t = receipt(&s.db, "long").unwrap();
            assert_eq!(t["status"], "interrupted");
            if phase == "missing" {
                assert_eq!(t["reason"], "manager_result_unknown");
                s.secretary(&reply).unwrap();
            }
            assert!(s.secretary(&run).is_err());
        } else if phase == "revoked" {
            assert!(s.secretary(&run).is_err());
        } else {
            assert_eq!(batch["jobs"][0]["plan"], run["id"], "{phase}: {batch}");
            assert_eq!(s.secretary(&reply).unwrap().value["replay"], true);
            let mut other = reply.clone();
            other["reply"]["scope"] = json!("Other");
            assert!(s.secretary(&other).is_err());
            let done = s.secretary(&run).unwrap().value;
            assert_eq!(done["result"]["managed_by"]["agent"], "8921", "{done}");
            assert!(!done["completed"].to_string().contains("Test clock"));
            assert!(s.secretary(&run).unwrap().value["resume"].is_null());
            recovery::recover_pending(&s.db).unwrap();
            assert_eq!(
                receipt(&s.db, "long").unwrap()["progress"]["local_report"],
                true
            );
        }
        let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
        let count = usize::from(!matches!(phase, "cancelled" | "missing" | "revoked"));
        assert_eq!(
            Board::load(&s.db, &p).unwrap().orders.len(),
            count,
            "{phase}"
        );
        if phase != "revoked" {
            assert_eq!(
                director::appointment(&s.db).unwrap()["policy"]["advice_used"],
                1
            );
        }
    }
}

#[test]
fn recovery_rechecks_local_approval_and_does_not_skip_a_deferred_decision() {
    for state in ["pending", "deferred", "approve", "deny", "revoke"] {
        let mut s = store();
        team(&mut s, "delta");
        start(&s.db);
        let ask = call(
            &s.db,
            "chat_goal",
            json!({"action":"create","project":"delta","dispatch":"register",
            "outcome":"Show date","scope":"Clock","acceptance":"Correct date","verification":"Unit test"}),
        );
        fail(&s.db, 1, "service_interrupted");
        let id = ask["request"].as_str().unwrap();
        let r = requests::get(&s.db, id).unwrap();
        if state != "pending" {
            let action = match state {
                "deferred" => "defer",
                "deny" => "deny",
                _ => "approve",
            };
            let mut decide = json!({"action":"personal.decide","decision":action,"id":id,"revision":r["revision"]});
            if action == "approve" {
                decide["review_id"] = r["review_id"].clone();
            }
            s.secretary(&decide).unwrap();
        }
        if state == "revoke" {
            let page = list(&s.db, &json!({})).unwrap();
            s.secretary(&json!({"action":"personal.revoke","to":page["peer"]["address"],"session":page["session"]})).unwrap();
        }
        recovery::recover_pending(&s.db).unwrap();
        let run = json!({"action":"personal.perform","id":id,"resume":true});
        if state == "approve" {
            assert_eq!(s.secretary(&run).unwrap().value["replay"], true);
        }
        let batch = recovery::tick(&s.db, now_ms() + 2000).unwrap();
        assert_eq!(recovery::tick(&s.db, i64::MAX).unwrap()["jobs"], json!([]));
        if state == "approve" {
            assert_eq!(batch["jobs"][0]["plan"], id);
            let applied = s.secretary(&run).unwrap().value;
            assert_eq!(applied["result"]["state"], "DRAFT");
            assert!(s.secretary(&run).unwrap().value["resume"].is_null());
            recovery::recover_pending(&s.db).unwrap();
            let done = receipt(&s.db, "long").unwrap();
            assert_eq!(done["status"], "done");
            assert_eq!(done["business"]["id"], id);
            assert_eq!(done["starts"], 1);
        } else {
            assert_eq!(batch["jobs"], json!([]));
            assert!(s.secretary(&run).is_err());
        }
        let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
        assert_eq!(
            Board::load(&s.db, &p).unwrap().orders.len(),
            usize::from(state == "approve")
        );
    }
}

#[test]
fn manager_before_send_and_timeout_reconcile_under_the_original_id() {
    let mut s = store();
    manager(&mut s, "delta");
    start(&s.db);
    let ask = requests::tool(
        &s.db,
        &json!({"request_id":"long","actor":secretary_id(&s.db).unwrap(),
        "tool":"chat_goal","args":{"project":"delta","action":"create","dispatch":"register"},
        "platform":{"installed":["pi","codex"]}}),
    )
    .unwrap();
    let id = ask["request"].as_str().unwrap();
    recovery::recover_pending(&s.db).unwrap();
    assert!(director::appointment(&s.db).unwrap()["policy"]["advice_used"].is_null());
    let batch = recovery::tick(&s.db, now_ms() + 2000).unwrap();
    assert_eq!(batch["jobs"][0]["plan"], id);
    let run = json!({"action":"personal.perform","id":id,"platform":{"installed":["pi","codex"]}});
    send_manager(&mut s, &run);
    let pause = s
        .secretary(
            &json!({"action":"personal.pause","reason":"service_timeout","id":id,"recovery":true}),
        )
        .unwrap()
        .value;
    assert_eq!(pause["recover"], true);
    assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
    assert_eq!(s.secretary(&run).unwrap().value["replay"], true);
    s.secretary(&advice_receipt(&run)).unwrap();
    let batch = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(batch["jobs"][0]["plan"], id);
    assert_eq!(s.secretary(&run).unwrap().value["result"]["state"], "DRAFT");
    assert_eq!(
        director::appointment(&s.db).unwrap()["policy"]["advice_used"],
        1
    );
}

fn register_order(s: &mut Store) -> (Value, Value) {
    team(s, "delta");
    let req = tool_request(
        &s.db,
        "order-source",
        "chat_goal",
        &json!({"action":"create","project":"delta","dispatch":"register",
        "outcome":"Show date","scope":"Clock","acceptance":"Correct date","verification":"Unit test"}),
    );
    let id = req["request"].as_str().unwrap();
    let r = requests::get(&s.db, id).unwrap();
    s.secretary(&json!({"action":"personal.decide","id":id,"revision":r["revision"],"review_id":r["review_id"],"decision":"approve"})).unwrap();
    let applied = s
        .secretary(&json!({"action":"personal.perform","id":id}))
        .unwrap()
        .value;
    (r["id"].clone(), applied["result"]["goal"].clone())
}

fn change_order(s: &mut Store, mut action: Value) {
    let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
    action["version"] = json!(Board::load(&s.db, &p).unwrap().version);
    action["request_id"] = json!(mint_random_hex(8).unwrap());
    s.work_control(WorkCommand::User {
        project: "delta".into(),
        request: action,
    })
    .unwrap();
}

#[test]
fn order_events_are_scoped_and_wake_once_across_subscription_and_restart() {
    for phase in [
        "before",
        "teardown",
        "during",
        "restart",
        "cancel",
        "timeout",
        "changed_after_timeout",
        "review",
        "recreated",
    ] {
        let mut s = store();
        let (id, order) = register_order(&mut s);
        let mut msg = message(&s.db, "long");
        msg["text"] = json!("等 delta 工单状态变化后告诉我");
        if phase == "review" {
            reviewed_begin(&s.db, &msg).unwrap();
        } else {
            begin(&s.db, &msg).unwrap();
        }
        launch(&s.db, "long").unwrap();
        let change = json!({"action":"publish","id":order});
        if phase == "before" {
            change_order(&mut s, change.clone());
        }
        let args = json!({"action":"status","request":id,"wait_for_change":true});
        let follow = |db: &Connection| {
            requests::tool(
                db,
                &json!({"request_id":"long","actor":secretary_id(db).unwrap(),
            "tool":"chat_follow","args":args}),
            )
        };
        if phase == "review" {
            assert_eq!(follow(&s.db).unwrap_err().code(), "order_wait_unavailable");
            continue;
        }
        let result = follow(&s.db).unwrap();
        if phase == "before" {
            assert_eq!(result["state"], "verified");
            assert_ne!(result["order"]["status"], "DRAFT");
            continue;
        }
        assert_eq!(result["state"], "waiting_for_order", "{result}");
        assert!(follow(&s.db).is_err());
        if phase == "teardown" {
            change_order(&mut s, change.clone());
        }
        if phase == "restart" {
            recovery::recover_pending(&s.db).unwrap();
        } else {
            fail(&s.db, 1, "service_interrupted");
        }
        let waiting = receipt(&s.db, "long").unwrap();
        assert_eq!(waiting["status"], "waiting");
        assert_eq!(waiting["progress"]["wait"]["order"]["order_id"], order);
        assert_eq!(waiting["starts"], 1);
        if phase != "teardown" {
            change_order(
                &mut s,
                json!({"action":"create","scope":"other","outcome":"other","acceptance":"other"}),
            );
            let batch = recovery::tick(&s.db, now_ms()).unwrap();
            assert_eq!(batch["jobs"], json!([]));
            assert_eq!(batch["projects"], json!(["delta"]));
            let next = recovery::tick(&s.db, batch["next_ms"].as_i64().unwrap()).unwrap();
            assert_eq!(batch["changed"], false);
            assert!(next["next_ms"].as_i64() > batch["next_ms"].as_i64());
            assert_eq!(next["changed"], true);
            assert_eq!(
                next["next_ms"],
                receipt(&s.db, "long").unwrap()["progress"]["wait"]["check_ms"]
            );
            assert_eq!(
                recovery::tick(&s.db, batch["next_ms"].as_i64().unwrap()).unwrap()["changed"],
                false
            );
            assert_eq!(receipt(&s.db, "long").unwrap()["starts"], 1);
            if phase == "cancel" {
                finish(
                    &s.db,
                    &json!({"action":"personal.interrupt","request_id":"long"}),
                )
                .unwrap();
            }
            if phase == "timeout" {
                recovery::tick(&s.db, i64::MAX).unwrap();
                assert_eq!(
                    receipt(&s.db, "long").unwrap()["reason"],
                    "order_wait_timeout"
                );
            }
            if phase == "recreated" {
                s.db.execute(
                    "UPDATE project_instances SET uid='different' WHERE project='delta'",
                    [],
                )
                .unwrap();
            } else {
                change_order(&mut s, change);
            }
            if phase == "changed_after_timeout" {
                recovery::recover_pending(&s.db).unwrap();
                let deadline = waiting["progress"]["wait"]["expires_ms"].as_i64().unwrap();
                let expired = recovery::tick(&s.db, deadline).unwrap();
                assert_eq!(expired["jobs"], json!([]));
                let t = receipt(&s.db, "long").unwrap();
                assert_eq!(t["reason"], "order_wait_timeout");
                assert_eq!(t["starts"], 1);
                assert!(t["order_receipt"].is_null());
            }
            if phase == "restart" {
                recovery::recover_pending(&s.db).unwrap();
            }
        }
        let batch = recovery::tick(&s.db, now_ms()).unwrap();
        assert_eq!(recovery::tick(&s.db, i64::MAX).unwrap()["jobs"], json!([]));
        let t = receipt(&s.db, "long").unwrap();
        if matches!(
            phase,
            "cancel" | "timeout" | "changed_after_timeout" | "recreated"
        ) {
            assert_eq!(t["status"], "interrupted", "{phase}");
            assert_eq!(batch["jobs"], json!([]));
        } else {
            assert_eq!(t["order_receipt"]["order_id"], order);
            assert_ne!(t["order_receipt"]["status"], "DRAFT");
            assert_eq!(batch["jobs"].as_array().unwrap().len(), 1);
            assert_eq!(launch(&s.db, "long").unwrap()["starts"], 2);
        }
    }
}

#[test]
fn queued_and_backoff_recover_after_three_days_without_expiring() {
    for phase in ["queue", "legacy", "backoff"] {
        let s = store();
        let db = &s.db;
        let original = begin(db, &message(db, "long")).unwrap();
        assert!(original["progress"]["wait"]["check_ms"].is_null());
        if phase == "legacy" {
            db.execute(
                "UPDATE personal_turns SET body=json_set(body,'$.progress.wait.check_ms',0)
                WHERE request_id='long'",
                [],
            )
            .unwrap();
        }
        if phase == "backoff" {
            launch(db, "long").unwrap();
            let scheduled = fail(db, 1, "service_timeout");
            let due = scheduled["progress"]["wait"]["check_ms"].as_i64().unwrap();
            assert_eq!(recovery::tick(db, due - 1).unwrap()["jobs"], json!([]));
        }
        recovery::recover_pending(db).unwrap();
        recovery::recover_pending(db).unwrap();
        let later = now_ms() + 72 * 3_600_000;
        let batch = recovery::tick(db, later).unwrap();
        assert_eq!(batch["jobs"].as_array().unwrap().len(), 1);
        let turn = &batch["jobs"][0]["turn"];
        assert_eq!(turn["request_id"], "long");
        assert!(turn["progress"]["wait"]["check_ms"].is_null());
        assert_eq!(recovery::tick(db, later).unwrap()["jobs"], json!([]));
        assert_eq!(
            launch(db, "long").unwrap()["starts"],
            if phase == "backoff" { 2 } else { 1 }
        );
    }
}
