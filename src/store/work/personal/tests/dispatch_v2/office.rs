use super::*;

mod choices;
mod edit;
mod platform;
mod staffing;

#[test]
fn dispatch_v2_legacy_send_only_returns_a_matching_old_receipt() {
    let mut s = store();
    let mut msg = message(&s.db, "legacy");
    msg["text"] = json!(mint_random_hex(16).unwrap());
    let mut prior = msg.clone();
    prior["action"] = json!("personal.legacy_receipt");
    assert_eq!(
        s.secretary(&prior).err().unwrap().code(),
        "upgrade_required_dispatch_v2"
    );
    assert_eq!(count(&s.db, "personal_turns"), 0);
    // Recreate an old reservation through the private storage fixture.
    begin(&s.db, &msg).unwrap();
    let replay = s.secretary(&prior).unwrap().value;
    assert_eq!(replay["replay"], true);
    prior["text"] = json!(mint_random_hex(16).unwrap());
    assert_eq!(
        s.secretary(&prior).err().unwrap().code(),
        "request_id_conflict"
    );
    assert_eq!(count(&s.db, "personal_turns"), 1);
}

#[test]
fn dispatch_v2_secretary_reviews_are_independent_and_idempotent() {
    let (mut s, t, spec) = setup();
    let mut settings = tool(
        &t,
        &json!({"action":"set","project":"delta","enabled":true}),
    );
    settings["tool"] = json!("chat_briefing");
    let first = s.secretary(&settings).unwrap().value;
    assert_eq!(first["state"], "needs_review", "{first}");
    let replay = s.secretary(&settings).unwrap().value;
    assert_eq!(replay["request"], first["request"]);
    let mut sibling = settings.clone();
    sibling["args"]["enabled"] = json!(false);
    assert_eq!(s.secretary(&sibling).unwrap().value["state"], "conflict");
    sibling["args"]["item"] = json!(2);
    sibling["args"]["enabled"] = json!(true);
    let second = s.secretary(&sibling).unwrap().value;
    assert_eq!(second["state"], "needs_review", "{second}");
    assert_ne!(second["request"], first["request"]);
    let issued = reviewed_goal(&mut s, &tool(&t, &spec));
    assert!(issued["goal"].is_string(), "{issued}");
    let key = field(&t, "request_id").unwrap();
    finish(
        &s.db,
        &json!({"request_id":key,"attempt":t["starts"],"answer":"R"}),
    )
    .unwrap();
    let state = receipt(&s.db, key).unwrap();
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    let mut approve = json!({"action":"personal.decide","id":q["id"],"decision":"approve","revision":q["revision"]});
    assert!(s.secretary(&approve).is_err());
    approve["review_id"] = q["review_id"].clone();
    let approved = s.secretary(&approve).unwrap().value;
    assert_eq!(approved["state"], "executing");
    let perform = json!({"action":"personal.perform","id":q["id"],"resume":true});
    let done = s.secretary(&perform).unwrap().value;
    assert_eq!(done["state"], "done", "{done}");
    assert!(done["resume"].is_null());
    let status = json!({"action":"briefing.settings","project":"delta"});
    assert_eq!(s.secretary(&status).unwrap().value["enabled"], true);
    assert_eq!(
        s.secretary(&perform).unwrap().value["receipt_ref"],
        done["receipt_ref"]
    );
    assert_eq!(s.secretary(&approve).unwrap().value["replay"], true);
    let denied=s.secretary(&json!({"action":"personal.decide","id":second["request"],"decision":"deny","revision":second["revision"]})).unwrap().value;
    assert_eq!(denied["state"], "denied");
    let after = receipt(&s.db, key).unwrap();
    for k in ["status", "continuation", "decision_id", "waiting"] {
        assert_eq!(state[k], after[k]);
    }
    assert_eq!(count(&s.db, "personal_turns"), 1);
}

#[test]
fn dispatch_v2_clarified_secretary_effect_cannot_spawn_an_unrelated_item() {
    let (mut s, t, spec) = setup();
    let question = ask(&mut s, &t);
    let job = resume(&mut s, &t, &question);
    let mut proposal = tool(
        &job,
        &json!({"action":"set","project":"delta","enabled":true}),
    );
    proposal["tool"] = json!("chat_briefing");
    let card = s.secretary(&proposal).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(card["root_question_id"], question["request"]);
    assert_eq!(
        s.secretary(&proposal).unwrap().value["request"],
        card["request"]
    );
    assert!(s.secretary(&tool(&job, &spec)).is_err());
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    let approved=s.secretary(&json!({"action":"personal.decide","id":q["id"],"decision":"approve","revision":q["revision"],"review_id":q["review_id"]})).unwrap().value;
    assert_eq!(approved["state"], "executing");
    let done = s
        .secretary(&json!({"action":"personal.perform","id":q["id"],"resume":true}))
        .unwrap()
        .value;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(
        receipt(&s.db, field(&job, "request_id").unwrap()).unwrap()["status"],
        "generating"
    );
}

#[test]
fn dispatch_v2_native_staffing_checks_selection_before_and_after_review() {
    for selection in [true, false] {
        let (mut s, t, _) = setup();
        models::write_model(&s.db,&json!({"action":"create","request_id":"sample","profile_id":"sample","name":"sample","version":models::version(&s.db).unwrap(),"harness":"pi","model":"fixture/chat"})).unwrap();
        let mut req = tool(
            &t,
            &json!({"mode":"hire","harness":"pi","count":1,"standalone":true,"secretary_selection":1}),
        );
        req["tool"] = json!("chat_staffing");
        req["platform"] = json!({"installed":["pi"],"sources":[]});
        assert!(s.secretary(&req).is_err());
        req["args"]["secretary_selection"] = json!(selection);
        let card = s.secretary(&req).unwrap().value;
        assert_eq!(card["state"], "needs_review", "{card}");
        do_review(&mut s, &card, req["platform"].clone());
    }
}

fn do_review(s: &mut Store, card: &Value, platform: Value) {
    let q = requests::get(&s.db, field(card, "request").unwrap()).unwrap();
    let approval=s.secretary(&json!({"action":"personal.decide","id":q["id"],"decision":"approve","revision":q["revision"],"review_id":q["review_id"]})).unwrap().value;
    assert_eq!(approval["state"], "executing", "{approval}");
    let mut run =
        json!({"action":"personal.perform","id":q["id"],"resume":true,"platform":platform});
    let mut result = s.secretary(&run).unwrap().value;
    if !platform.is_null() {
        let id = result["issue"]["id"].clone();
        assert!(id.is_string(), "{result}");
        let mut issue = run.clone();
        issue["phase"] = json!("issue");
        issue["issue_id"] = id.clone();
        issue["token_hash"] = json!(sha256_hex(&id.to_string()));
        issue["credentials_path"] = json!("fixture-path");
        assert_eq!(s.secretary(&issue).unwrap().value["id"], id);
        assert_eq!(s.secretary(&run).unwrap().value["confirm"], id);
        run["confirmed"] = json!([id]);
        result = s.secretary(&run).unwrap().value;
    }
    assert_eq!(result["state"], "done", "{result}");
}

#[test]
fn dispatch_v2_reviewed_order_uses_the_progress_reference_and_replays_the_old_key() {
    let (mut s, t, spec) = setup();
    let order = reviewed_goal(&mut s, &tool(&t, &spec))["goal"].clone();
    assert!(order.is_string());
    let board = |s: &Store| {
        Board::load(
            &s.db,
            &Store::query_project(&s.db, "delta").unwrap().unwrap(),
        )
        .unwrap()
    };
    let base = board(&s);
    let mut req = tool(
        &t,
        &json!({"action":"cancel","project_ref":spec["project_ref"],
       "order_id":order,"board_version":base.version}),
    );
    req["tool"] = json!("chat_order");
    let before = count(&s.db, "chat_requests");
    let mut bad = req.clone();
    bad["args"]["order"] = json!(mint_random_hex(16).unwrap());
    assert_eq!(
        s.secretary(&bad).unwrap_err().code(),
        "conflicting_order_references"
    );
    bad = req.clone();
    bad["args"]["board_version"] = json!(base.version + 1);
    assert_eq!(
        s.secretary(&bad).unwrap_err().code(),
        "board_version_changed"
    );
    bad = req.clone();
    bad["args"]["order_id"] = json!(mint_random_hex(16).unwrap());
    assert_eq!(s.secretary(&bad).unwrap_err().code(), "unknown_order");
    assert_eq!(count(&s.db, "chat_requests"), before);
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    let mut legacy = req.clone();
    legacy["args"].as_object_mut().unwrap().remove("order_id");
    legacy["args"]["order"] = order.clone();
    assert_eq!(
        s.secretary(&legacy).unwrap().value["request"],
        card["request"]
    );
    assert_eq!(board(&s).version, base.version);
    do_review(&mut s, &card, Value::Null);
    let changed = board(&s);
    assert_eq!(
        changed.orders[changed.index(order.as_str().unwrap()).unwrap()].state,
        "CANCELLED"
    );
    for r in [req, legacy] {
        let done = s.secretary(&r).unwrap().value;
        assert_eq!(done["request"], card["request"]);
        assert_eq!(done["state"], "done");
        assert_eq!(done["replay"], true);
    }
    assert_eq!(count(&s.db, "chat_requests"), before + 1);
    assert_eq!(board(&s).version, changed.version);
}

#[test]
fn dispatch_v2_reviewed_order_stale_sibling_has_a_terminal_receipt_and_batch_is_atomic() {
    let (mut s, t, mut spec) = setup();
    let mut goals = Vec::new();
    for item in 1..=4 {
        spec["item"] = json!(item);
        spec["outcome"] = json!(mint_random_hex(16).unwrap());
        let order = reviewed_goal(&mut s, &tool(&t, &spec))["goal"].clone();
        assert!(order.is_string());
        goals.push(order);
    }
    let board = |s: &Store| {
        Board::load(
            &s.db,
            &Store::query_project(&s.db, "delta").unwrap().unwrap(),
        )
        .unwrap()
    };
    let before = board(&s);
    let cancel = |n: usize| {
        let mut req = tool(
            &t,
            &json!({"action":"cancel","item":n+1,"project_ref":spec["project_ref"],
            "order_id":goals[n],"board_version":before.version}),
        );
        req["tool"] = json!("chat_order");
        req
    };
    let first = s.secretary(&cancel(0)).unwrap().value;
    let second = s.secretary(&cancel(1)).unwrap().value;
    assert_eq!(first["state"], "needs_review");
    assert_eq!(second["state"], "needs_review");
    do_review(&mut s, &first, Value::Null);
    let after = board(&s);
    let q = requests::get(&s.db, field(&second, "request").unwrap()).unwrap();
    let approval=s.secretary(&json!({"action":"personal.decide","id":q["id"],"decision":"approve","revision":q["revision"],"review_id":q["review_id"]})).unwrap().value;
    assert_eq!(approval["state"], "executing");
    let stale = s
        .secretary(&json!({"action":"personal.perform","id":q["id"],"resume":true}))
        .unwrap()
        .value;
    assert_eq!(stale["state"], "obsolete", "{stale}");
    assert_eq!(stale["reason"], "board_version_changed");
    assert_eq!(stale["confirmed"], false);
    assert_eq!(stale["result"]["cancelled_count"], 0);
    assert_eq!(stale["result"]["unexecuted_count"], 1);
    assert_eq!(s.secretary(&cancel(1)).unwrap().value["state"], "obsolete");
    assert_eq!(board(&s).version, after.version);
    let mut batch = tool(
        &t,
        &json!({"action":"clear_queue","project_ref":spec["project_ref"],
        "board_version":after.version,"orders":[goals[1],goals[2]]}),
    );
    batch["tool"] = json!("chat_order");
    let mut wrong = batch.clone();
    wrong["args"]["orders"][1] = json!(mint_random_hex(8).unwrap());
    assert_eq!(s.secretary(&wrong).unwrap_err().code(), "unknown_order");
    let count_before = count(&s.db, "chat_requests");
    let card = s.secretary(&batch).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(board(&s).version, after.version);
    do_review(&mut s, &card, Value::Null);
    let end = board(&s);
    assert_eq!(end.version, after.version + 1);
    for (i, id) in goals.iter().enumerate() {
        let order = &end.orders[end.index(id.as_str().unwrap()).unwrap()];
        assert_eq!(order.state, if i == 3 { "READY" } else { "CANCELLED" });
    }
    let replay = s.secretary(&batch).unwrap().value;
    assert_eq!(replay["state"], "done");
    assert_eq!(replay["replay"], true);
    assert_eq!(replay["request"], card["request"]);
    assert_eq!(board(&s).version, end.version);
    assert_eq!(count(&s.db, "chat_requests"), count_before + 1);
}

#[test]
fn dispatch_v2_native_board_control_requires_current_board_and_review() {
    let (mut s, t, spec) = setup();
    let board = |s: &Store| {
        Board::load(
            &s.db,
            &Store::query_project(&s.db, "delta").unwrap().unwrap(),
        )
        .unwrap()
    };
    let initial = board(&s);
    let mut req = tool(
        &t,
        &json!({"action":"automatic","project_ref":spec["project_ref"],"board_version":initial.version+1,"automatic":!initial.automatic}),
    );
    req["tool"] = json!("chat_order");
    assert!(s.secretary(&req).is_err());
    req["args"]["board_version"] = json!(initial.version);
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(board(&s).automatic, initial.automatic);
    do_review(&mut s, &card, Value::Null);
    assert_ne!(board(&s).automatic, initial.automatic);
}

#[test]
fn dispatch_v2_staffing_consumes_only_the_answered_model_choice() {
    for (flag, null_effort) in [
        (None, false),
        (Some(false), false),
        (Some(false), true),
        (None, true),
    ] {
        let (mut s, t, _) = setup();
        models::write_model(&s.db,&json!({"action":"create","request_id":"sample","profile_id":"sample","name":"sample","version":models::version(&s.db).unwrap(),"harness":"pi","model":"fixture/chat"})).unwrap();
        let models=["chat","other"].map(|id|json!({"provider":"fixture","id":id,"display_name":id,"selection":format!("fixture/{id}"),"current":id=="chat","effort":{"kind":"parameter","levels":["low"]}}));
        let mut req = tool(
            &t,
            &json!({"mode":"hire","harness":"pi","standalone":true,"count":1,"choose_model":true}),
        );
        req["tool"] = json!("chat_staffing");
        req["platform"] = json!({"installed":["pi"],"sources":[],"discovery":{"entries":[{"alias":"host login","harness":"pi","source_ref":null,"response":{"harness":"pi","scope":"complete","truncated":false,"reason":null,"observed_ms":now_ms(),"verified_ms":null,"models":models}}],"omitted_targets":0}});
        let first = s.secretary(&req).unwrap().value;
        assert_eq!(first["state"], "needs_input", "{first}");
        let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
        assert_eq!(q["choice_options"].as_array().unwrap().len(), 2);
        let levels = s
            .secretary(&json!({"action":"personal.decide","decision":"answer",
            "id":q["id"],"revision":q["revision"],"choices":[1]}))
            .unwrap()
            .value;
        assert_eq!(levels["state"], "paged");
        assert_eq!(count(&s.db, "personal_turns"), 1);
        let q = &levels["next_request"];
        assert_eq!(q["choice_options"][1]["effort"], "low");
        let index = usize::from(flag.is_some());
        let selected = &q["choice_options"][index];
        let next = s
            .secretary(&json!({"action":"personal.decide","decision":"answer",
            "id":q["id"],"revision":q["revision"],"choices":[index+1]}))
            .unwrap()
            .value;
        finish(
            &s.db,
            &json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":"R"}),
        )
        .unwrap();
        let job = launch(&s.db, field(&next, "resume_id").unwrap()).unwrap();
        assert_eq!(
            job["continuation"]["prior_input"]["effort"],
            selected["effort"]
        );
        let mut args = req["args"].take();
        args.as_object_mut().unwrap().remove("choose_model");
        if let Some(v) = flag {
            args["choose_model"] = json!(v);
        }
        if null_effort {
            args["effort"] = Value::Null;
        }
        args["candidate_ref"] = selected["candidate_ref"].clone();
        args["choice_list_version"] = q["list_version"].clone();
        let mut answer = tool(&job, &args);
        answer["tool"] = req["tool"].clone();
        answer["platform"] = req["platform"].clone();
        for (key, v) in [
            ("count", json!(2)),
            (
                "candidate_ref",
                q["choice_options"][1 - index]["candidate_ref"].clone(),
            ),
            ("choice_list_version", json!("stale")),
            ("effort", json!("high")),
        ] {
            let mut wrong = answer.clone();
            wrong["args"][key] = v;
            assert_eq!(
                s.secretary(&wrong).err().unwrap().code(),
                "dispatch_item_changed"
            );
        }
        let card = s.secretary(&answer).unwrap().value;
        assert_eq!(card["state"], "needs_review", "{card}");
        let plan = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
        assert_eq!(
            plan["effect"]["people"][0]["runtime"]["effort"],
            selected["effort"]
        );
        assert_eq!(card["operation_id"], first["operation_id"]);
        assert_eq!(card["root_question_id"], first["request"]);
        assert_eq!(
            s.secretary(&answer).unwrap().value["request"],
            card["request"]
        );
        assert_eq!(count(&s.db, "dispatch_call_items"), 1);
        do_review(&mut s, &card, json!({"installed":["pi"],"sources":[]}));
    }
}

#[test]
fn dispatch_v2_follow_requires_the_exact_live_project() {
    let (mut s, t, spec) = setup();
    for project in ["elt", "DELTA", "ｄｅｌｔａ"] {
        let args = json!({"action":"status","project":project});
        assert!(matters::resolve_project_from_args(&s.db, &args).is_none());
        let mut req = tool(&t, &args);
        req["tool"] = json!("chat_follow");
        let result = s.secretary(&req).unwrap().value;
        assert_eq!(result["reason"], "project_not_found", "{result}");
    }
    let exact = matters::resolve_project_from_args(&s.db, &json!({"project":"delta"})).unwrap();
    assert_eq!(exact.0, "delta");
    assert_eq!(exact.1, spec["project_ref"]);
}

#[test]
fn dispatch_v2_staff_title_never_confers_manager_authority() {
    let (mut s, t, _) = setup();
    models::write_model(&s.db,&json!({"action":"create","request_id":"sample","profile_id":"sample","name":"sample","version":models::version(&s.db).unwrap(),"harness":"pi","model":"fixture/chat"})).unwrap();
    let title = "Project lead and General Manager candidate";
    let mut req = tool(
        &t,
        &json!({"mode":"hire","harness":"pi","project":"delta","position":title}),
    );
    req["tool"] = json!("chat_staffing");
    req["platform"] = json!({"installed":["pi"],"sources":[]});
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    let person = &q["effect"]["people"][0];
    assert_eq!(person["position"], title);
    assert_eq!(person["role"], "member");
    let before = director::appointment(&s.db).unwrap();
    do_review(&mut s, &card, req["platform"].clone());
    assert_eq!(director::appointment(&s.db).unwrap(), before);
    let mut appoint = tool(
        &t,
        &json!({"action":"appoint","person":person["id"],"projects":["delta"]}),
    );
    appoint["tool"] = json!("chat_assignment");
    assert_eq!(
        s.secretary(&appoint).err().unwrap().code(),
        "manager_requires_free_agent"
    );
    assert_eq!(director::appointment(&s.db).unwrap(), before);
}

#[test]
fn dispatch_v2_shared_tracking_preserves_reviewed_business_text() {
    let (mut s, t, _) = setup();
    let text = "/api/v1/conversation";
    let next = "password=";
    let mut req = tool(
        &t,
        &json!({"action":"track","project":"delta","text":text,"next":next}),
    );
    req["tool"] = json!("chat_briefing");
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    assert_eq!(q["effect"]["input"]["text"], text);
    assert_eq!(q["effect"]["input"]["next"], next);
    let mut approve = json!({"action":"personal.decide","id":q["id"],"decision":"approve","revision":q["revision"],"review_id":q["review_id"]});
    assert_eq!(
        s.secretary(&approve).err().unwrap().code(),
        "explicit_project_share_required"
    );
    approve["share_project"] = json!(true);
    assert_eq!(s.secretary(&approve).unwrap().value["state"], "executing");
    let done = s
        .secretary(&json!({"action":"personal.perform","id":q["id"],"resume":true}))
        .unwrap()
        .value;
    assert_eq!(done["state"], "done", "{done}");
    assert!(done["result"]["after"]["text"].is_null());
    let mut read = tool(&t, &json!({"view":"tracking","project":"delta"}));
    read["tool"] = json!("chat_lookup");
    let reply = s.secretary(&read).unwrap().value;
    assert_eq!(reply["items"][0]["text"], text, "{reply}");
    assert_eq!(reply["items"][0]["next"], next);
}

#[test]
fn dispatch_v2_governance_keeps_content_and_protects_knowledge_paths() {
    let (mut s, t, _) = setup();
    let entry = json!({"kind":"lesson","title":"/api/v1","basis":"X","content":"password="});
    let mut req = tool(
        &t,
        &json!({"action":"kb_seed","project":"delta","entry":entry}),
    );
    req["tool"] = json!("chat_governance");
    let mut invalid = req.clone();
    invalid["args"]["entry"]["paths"] = json!(["../config"]);
    assert!(s.secretary(&invalid).is_err());
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    assert_eq!(q["effect"]["input"]["entry"], entry);
    do_review(&mut s, &card, Value::Null);
    let mut read = tool(&t, &json!({"view":"project_knowledge","project":"delta"}));
    read["tool"] = json!("chat_lookup");
    let reply = s.secretary(&read).unwrap().value;
    assert_eq!(
        reply["items"][0]["entry"]["title"], entry["title"],
        "{reply}"
    );
    assert_eq!(reply["items"][0]["entry"]["content"], entry["content"]);
}
mod control;

#[test]
fn dispatch_v2_reviewed_order_revise_rejects_extra_fields_before_one_approval() {
    let (mut s, t, spec) = setup();
    let order = reviewed_goal(&mut s, &tool(&t, &spec))["goal"].clone();
    let board = |s: &Store| {
        Board::load(
            &s.db,
            &Store::query_project(&s.db, "delta").unwrap().unwrap(),
        )
        .unwrap()
    };
    let base = board(&s);
    let index = base.index(order.as_str().unwrap()).unwrap();
    let acceptance = mint_random_hex(16).unwrap();
    let mut req = tool(
        &t,
        &json!({"action":"revise","project_ref":spec["project_ref"],
       "order_id":order,"board_version":base.version,"acceptance":acceptance}),
    );
    req["tool"] = json!("chat_order");
    let before = count(&s.db, "chat_requests");
    for (key, value) in [
        ("revision", json!(1)),
        ("scope", json!(mint_random_hex(16).unwrap())),
        ("automatic", json!(true)),
    ] {
        let mut bad = req.clone();
        bad["args"][key] = value;
        assert_eq!(
            s.secretary(&bad).unwrap_err().code(),
            "invalid_order_control_fields"
        );
    }
    assert_eq!(count(&s.db, "chat_requests"), before);
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(board(&s).version, base.version);
    do_review(&mut s, &card, Value::Null);
    let updated = board(&s);
    assert_eq!(updated.orders[index].acceptance, acceptance);
    assert_eq!(updated.orders[index].outcome, base.orders[index].outcome);
    assert_eq!(updated.orders[index].scope, base.orders[index].scope);
    assert!(updated.orders[index].run.is_none());
    let replay = s.secretary(&req).unwrap().value;
    assert_eq!(replay["request"], card["request"]);
    assert_eq!(replay["replay"], true);
    assert_eq!(replay["state"], "done");
    assert_eq!(board(&s).version, updated.version);
}
