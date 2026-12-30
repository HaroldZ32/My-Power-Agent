use super::*;

fn staffing(t: &Value, args: &Value) -> Value {
    let mut req = tool(t, args);
    req["tool"] = json!("chat_staffing");
    req["platform"] = json!({"installed":["codex","dsh","agy","pi"],"sources":[]});
    req
}

fn saved(s: &Store, host: &str, model: &str) {
    models::write_model(
        &s.db,
        &json!({
            "action":"create", "profile_id":host, "request_id":host, "name":host,
            "version":models::version(&s.db).unwrap(), "harness":host, "model":model
        }),
    )
    .unwrap();
}

#[test]
fn dispatch_v2_staffing_mixed_team_can_browse_an_unconfigured_harness() {
    let mut s = store();
    s.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    s.work_request(
        "delta",
        "0",
        &json!({"action":"enable","version":0,"request_id":"enable"}),
    )
    .unwrap();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "8384".into(),
        name: "8384".into(),
        token_hash: sha256_hex("8384"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    saved(&s, "pi", "fixture/chat");
    saved(&s, "agy", "gemini-3.1-pro-low");
    let mut msg = message(&s.db, "mixed");
    msg["text"] = json!(mint_random_hex(16).unwrap());
    msg["dispatch_protocol"] = json!(2);
    s.secretary(&msg).unwrap();
    let t = launch(&s.db, "mixed").unwrap();
    let req = staffing(
        &t,
        &json!({"mode":"mixed","project":"delta","count":2,"leader":"first_hire","people":["8384"]}),
    );
    let first = s.secretary(&req).unwrap().value;
    assert_eq!(first["state"], "needs_input", "{first}");
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    let options = q["office_options"].as_array().unwrap();
    assert_eq!(options.len(), 6);
    for (option, host) in options.iter().zip(["codex", "dsh", "agy", "pi"]) {
        assert_eq!(
            option,
            &json!({"field":"harness","value":host,"choose_model":true})
        );
    }
    assert!(options[4..].iter().all(|o| o["staffing_binding"] == true));
    let selecting = resume(&mut s, &t, &first);
    let mut browse = staffing(&selecting, &selecting["continuation"]["prior_input"]);
    assert_eq!(browse["args"]["harness"], "codex");
    assert_eq!(browse["args"]["choose_model"], true);
    for (k, v) in [
        ("harness", json!("pi")),
        ("count", json!(3)),
        ("profile", json!("agy")),
    ] {
        let mut wrong = browse.clone();
        wrong["args"][k] = v;
        assert_eq!(
            s.secretary(&wrong).err().unwrap().code(),
            "dispatch_item_changed"
        );
    }
    let plan = s.secretary(&browse).unwrap().value;
    let targets = plan["model_discovery"]["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["request"]["harness"], "codex");
    assert_eq!(targets[0]["request"]["role"], "leader");
    assert_eq!(targets[0]["request"]["instance"], uid);
    browse["platform"]["discovery"] = json!({"entries":[
        {"harness":"codex","alias":"host login","source_ref":null,
            "response":{"scope":"complete","models":[{"selection":"fixture-new"}]}},
        {"harness":"pi","alias":"host login","source_ref":null,
            "response":{"scope":"complete","models":[{"selection":"fixture/unrelated"}]}}
    ]});
    let second = s.secretary(&browse).unwrap().value;
    assert_eq!(second["state"], "needs_input", "{second}");
    let q = requests::get(&s.db, field(&second, "request").unwrap()).unwrap();
    assert_eq!(q["choice_options"].as_array().unwrap().len(), 1);
    let chosen = resume(&mut s, &selecting, &second);
    let answer = &chosen["continuation"];
    assert_eq!(answer["selected_option"]["selection"], "fixture-new");
    let mut args = answer["prior_input"].clone();
    args.as_object_mut().unwrap().remove("choose_model");
    args["candidate_ref"] = answer["selected_option"]["candidate_ref"].clone();
    args["choice_list_version"] = answer["list_version"].clone();
    let mut review = staffing(&chosen, &args);
    review["platform"] = browse["platform"].clone();
    let mut wrong = review.clone();
    wrong["args"]["harness"] = json!("dsh");
    assert_eq!(
        s.secretary(&wrong).err().unwrap().code(),
        "dispatch_item_changed"
    );
    let card = s.secretary(&review).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(card["operation_id"], first["operation_id"]);
    assert_eq!(card["root_question_id"], first["request"]);
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    let e = &q["effect"];
    assert_eq!(e["create_profiles"].as_array().unwrap().len(), 1);
    assert_eq!(e["create_profiles"][0]["harness"], "codex");
    assert_eq!(e["create_profiles"][0]["model"], "fixture-new");
    assert_eq!(e["people"][0]["id"], "8384");
    assert_eq!(e["people"][1]["role"], "leader");
    assert_eq!(count(&s.db, "model_profiles"), 2);
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    let board = |s: &Store| {
        Board::load(
            &s.db,
            &Store::query_project(&s.db, "delta").unwrap().unwrap(),
        )
        .unwrap()
    };
    assert!(board(&s).seats.is_empty());
    do_review(&mut s, &card, req["platform"].clone());
    let after = board(&s);
    assert_eq!(after.seats.len(), 2);
    assert_eq!(after.leader.as_deref(), e["people"][1]["id"].as_str());
    assert!(after
        .seats
        .values()
        .all(|p| p.harness == "codex" && p.model.as_deref() == Some("fixture-new")));
    assert_eq!(count(&s.db, "model_profiles"), 3);
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    database::dispatch::verify(&s.db, 59).unwrap();
}

#[test]
fn dispatch_v2_staffing_zero_or_one_saved_profile_keeps_other_hosts_reachable() {
    for has_saved in [false, true] {
        let (mut s, t, _) = setup();
        if has_saved {
            saved(&s, "pi", "fixture/chat");
        }
        let req = staffing(&t, &json!({"mode":"hire","standalone":true}));
        let first = s.secretary(&req).unwrap().value;
        assert_eq!(first["state"], "needs_input", "{first}");
        let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
        let options = q["office_options"].as_array().unwrap();
        assert_eq!(options.len(), 4 + usize::from(has_saved));
        assert_eq!(options[1]["value"], "dsh");
        if has_saved {
            let choice = s.secretary(&json!({"action":"personal.decide","decision":"answer","id":q["id"],"revision":q["revision"],"choices":[5]})).unwrap().value;
            finish(
                &s.db,
                &json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":"R"}),
            )
            .unwrap();
            let job = launch(&s.db, field(&choice, "resume_id").unwrap()).unwrap();
            let req = staffing(&job, &job["continuation"]["prior_input"]);
            let card = s.secretary(&req).unwrap().value;
            assert_eq!(card["state"], "needs_review", "{card}");
            let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
            assert!(q["effect"]["create_profiles"].is_null());
            assert_eq!(
                q["effect"]["people"][0]["runtime"]["binding"],
                json!({"profile_id":"pi","revision":1})
            );
        }
    }
}

#[test]
fn dispatch_v2_staffing_host_choices_honor_account_and_effort() {
    let (mut s, t, _) = setup();
    let mut req = staffing(
        &t,
        &json!({"mode":"hire","standalone":true,"account":"work","effort":"medium"}),
    );
    req["platform"]["sources"] = json!([
        {"harness":"pi","alias":"work","available":true},
        {"harness":"codex","alias":"work","available":true},
        {"harness":"agy","alias":"other","available":true},
        {"harness":"agy","alias":"work","available":false},
        {"harness":"dsh","alias":"work","available":true}
    ]);
    let first = s.secretary(&req).unwrap().value;
    assert_eq!(first["state"], "needs_input", "{first}");
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    assert_eq!(
        q["office_options"],
        json!([
            {"field":"harness","value":"codex","choose_model":true},
            {"field":"harness","value":"pi","choose_model":true}
        ])
    );
    let job = resume(&mut s, &t, &first);
    let args = &job["continuation"]["prior_input"];
    assert_eq!(args["account"], "work");
    assert_eq!(args["effort"], "medium");
    let mut wrong = staffing(&job, args);
    wrong["args"]["account"] = json!("host login");
    assert_eq!(
        s.secretary(&wrong).err().unwrap().code(),
        "dispatch_item_changed"
    );
    assert_eq!(count(&s.db, "model_profiles"), 0);
}

#[test]
fn dispatch_v2_staffing_requested_host_without_profiles_probes_only_that_host() {
    let (mut s, t, _) = setup();
    saved(&s, "pi", "fixture/chat");
    let mut req = staffing(
        &t,
        &json!({"mode":"hire","standalone":true,"harness":"dsh"}),
    );
    let probe = s.secretary(&req).unwrap().value;
    let targets = probe["model_discovery"]["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["harness"], "dsh");
    req["platform"]["discovery"] = json!([{"harness":"dsh","error":"discovery_timeout"}]);
    let failure = s.secretary(&req).unwrap().value;
    assert_eq!(failure["reason"], "discovery_timeout");
    assert_eq!(count(&s.db, "chat_requests"), 0);
    assert_eq!(count(&s.db, "model_profiles"), 1);
}
mod seats;
