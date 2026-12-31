use super::*;
mod manager_queue_checks;
pub(super) mod manager_routing;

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
    msg["text"] = json!(mint_random_hex(16).unwrap());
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
    let mut s = manager_candidate();
    team(&mut s, "delta");
    s
}

fn manager_candidate() -> Store {
    let mut s = store();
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
fn appointment_proposal_offers_daily_dispatch_while_preserving_existing_terms() {
    let s = appointment_store();
    let empty = director::appointment(&s.db).unwrap();
    let req =
        json!({"action":"appoint","epoch":empty["epoch"],"agent":"8921","projects":["delta"]});
    let proposed = Store::manager_policy(&s.db, &req, &empty).unwrap().1;
    assert_eq!(proposed["level"], 2);
    assert!(proposed.get("expires_ms").is_none());
    for key in ["advice_calls", "advice_used", "advice_per_matter", "quota"] {
        let mut old = req.clone();
        old[key] = json!(1);
        assert_eq!(
            Store::manager_policy(&s.db, &old, &empty)
                .unwrap_err()
                .code(),
            "retired_manager_limits_upgrade_client"
        );
        assert_eq!(director::appointment(&s.db).unwrap(), empty);
    }
    let until = now_ms() + 60_000;
    for level in [0, 1, 2] {
        let old = json!({"epoch":req["epoch"],"agent":"8921","policy":{"level":level,"expires_ms":until,
                  "projects":proposed["projects"],"advice_calls":1,"advice_used":1}});
        let edited = Store::manager_policy(&s.db, &req, &old).unwrap().1;
        assert_eq!(edited["level"], level);
        assert_eq!(edited["expires_ms"], until);
        assert!(!director::authority::retired_parameters(&edited));
    }
}

#[test]
fn a_reviewed_new_appointment_permits_duty_without_new_endorsement() {
    let mut s = appointment_store();
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    let offer = tool_request(
        &s.db,
        "appoint-one",
        "chat_assignment",
        &json!({"action":"appoint","person":"8921","projects":["delta"]}),
    );
    let r = requests::get(&s.db, offer["request"].as_str().unwrap()).unwrap();
    assert_eq!(r["effect"]["policy"]["level"], 2);
    assert!(r["effect"]["policy"].get("expires_ms").is_none());
    assert!(r["effect"]["personnel_changes"].is_array());
    let approval = json!({"action":"personal.decide","id":r["id"],"revision":1,"decision":"approve","review_id":r["review_id"]});
    let mut old = approval.clone();
    old["advice_per_matter"] = json!(true);
    assert!(s.secretary(&old).is_err());
    s.secretary(&approval).unwrap();
    let end = s
        .secretary(&json!({"action":"personal.perform","id":r["id"]}))
        .unwrap()
        .value;
    assert_eq!(end["state"], "done", "{end}");
    let db = &s.db;
    let changes = db.total_changes();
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
    let policy = &director::appointment(&s.db).unwrap()["policy"];
    assert!(!director::authority::retired_parameters(policy));
    assert_eq!(policy["level"], 2);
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
fn reserved_sent_and_cancelled_turns_have_distinct_outcomes() {
    for phase in ["reserved", "sent", "empty", "cancelled", "invalid"] {
        let s = store();
        let db = &s.db;
        let mut input = message(db, "long");
        input["dispatch_protocol"] = json!(2);
        begin(db, &input).unwrap();
        launch(db, "long").unwrap();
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

#[test]
fn recovery_rechecks_local_approval_and_does_not_skip_a_deferred_decision() {
    for state in ["pending", "deferred", "approve", "deny", "revoke"] {
        let mut s = store();
        team(&mut s, "delta");
        let mut msg = message(&s.db, "long");
        msg["text"] = json!(mint_random_hex(16).unwrap());
        begin(&s.db, &msg).unwrap();
        launch(&s.db, "long").unwrap();
        historical_root(&s.db, "long", "delta");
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
fn queued_and_backoff_recover_after_three_days_without_expiring() {
    for phase in ["queue", "legacy", "backoff"] {
        let s = store();
        let db = &s.db;
        let mut input = message(db, "long");
        input["dispatch_protocol"] = json!(2);
        let original = begin(db, &input).unwrap();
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

#[test]
fn progress_separates_project_lifecycle_and_dispatch_on_an_empty_board() {
    let mut s = store();
    team(&mut s, "delta");
    start(&s.db);
    for on in [false, true] {
        change_order(&mut s, json!({"action":"automatic","on":on}));
        for topic in ["progress", "attention"] {
            let read = || {
                call(
                    &s.db,
                    "chat_lookup",
                    json!({"view":topic,"project":"delta"}),
                )
            };
            let current = read();
            assert_eq!(current["state"], "verified", "{current}");
            assert_eq!(current["project_status"], "active");
            assert_eq!(current["board_total"], 0);
            assert_eq!(current["board_enabled"], true);
            assert_eq!(current["dispatch_paused"], !on);
            assert_eq!(current["automatic"], on);
            let again = read();
            assert_eq!(again["reused"], true);
            assert_eq!(again["dispatch_paused"], !on);
            assert_eq!(again["version"], current["version"]);
        }
    }
}

#[test]
fn personnel_lookups_keep_project_mode_separate_from_pause() {
    for enabled in [false, true] {
        let mut s = store();
        if enabled {
            team(&mut s, "delta");
        } else {
            s.execute_control(ControlCommand::CreateProject {
                name: "delta".into(),
                location: "/unused".into(),
                hub_git_path: "/unused".into(),
            })
            .unwrap();
            s.execute_control(ControlCommand::SetProjectStatus {
                project_name: "delta".into(),
                status: "paused".into(),
            })
            .unwrap();
        }
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let version = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
        s.secretary(&json!({"action":"access","version":version,"project":"delta","instance":uid,"enabled":true})).unwrap();
        start(&s.db);
        for topic in ["team_names", "team_leader", "candidates"] {
            let read = || {
                call(
                    &s.db,
                    "chat_lookup",
                    json!({"view":topic,"project":"delta"}),
                )
            };
            let current = read();
            assert_eq!(current["state"], "verified", "{current}");
            assert_eq!(current["project_kind"], "git_hub");
            assert_eq!(current["board_enabled"], enabled);
            assert_eq!(
                current["project_status"],
                if enabled { "active" } else { "paused" }
            );
            let again = read();
            assert_eq!(again["board_enabled"], enabled);
            assert_eq!(again["project_kind"], "git_hub");
        }
    }
}
