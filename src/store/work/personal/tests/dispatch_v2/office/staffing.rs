use super::*;
mod seats;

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
    browse_for_project(true);
}

#[test]
fn staffing_picker_without_dispatch_access() {
    browse_for_project(false);
}

#[test]
fn staffing_picker_rejects_recreated_project_without_dispatch_access() {
    let mut s = store();
    team(&mut s, "delta");
    let mut msg = message(&s.db, "pick");
    msg["text"] = json!(mint_random_hex(16).unwrap());
    msg["dispatch_protocol"] = json!(2);
    s.secretary(&msg).unwrap();
    let t = launch(&s.db, "pick").unwrap();
    assert_eq!(t["project_refs"], json!([]));
    let mut req = staffing(
        &t,
        &json!({"mode":"hire","project":"delta","count":2,"harness":"agy","choose_model":true}),
    );
    req["platform"]["discovery"] = json!({"entries":[
        {"harness":"agy","alias":"host login","source_ref":null,
            "response":{"scope":"complete","models":[{"selection":"gemini-3.1-pro-low"}]}}
    ]});
    let q = s.secretary(&req).unwrap().value;
    assert_eq!(q["state"], "needs_input", "{q}");
    let next = s.secretary(&json!({"action":"personal.decide","decision":"answer","id":q["request"],"revision":q["revision"],"choices":[1]})).unwrap().value;
    finish(
        &s.db,
        &json!({"request_id":"pick","attempt":t["starts"],"answer":"R"}),
    )
    .unwrap();
    let key = field(&next, "resume_id").unwrap();
    let job = receipt(&s.db, key).unwrap();
    current(&s.db, &job).unwrap();
    s.db.execute(
        "UPDATE project_instances SET uid=? WHERE project='delta'",
        [mint_random_hex(16).unwrap()],
    )
    .unwrap();
    assert_eq!(
        launch(&s.db, key).unwrap_err().code(),
        "stale_project_instance"
    );
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
}

fn browse_for_project(dispatch: bool) {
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
    if dispatch {
        let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
        s.secretary(
            &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
        )
        .unwrap();
    }
    saved(&s, "pi", "fixture/chat");
    saved(&s, "agy", "gemini-3.1-pro-low");
    let mut msg = message(&s.db, "mixed");
    msg["text"] = json!(mint_random_hex(16).unwrap());
    msg["dispatch_protocol"] = json!(2);
    s.secretary(&msg).unwrap();
    let t = launch(&s.db, "mixed").unwrap();
    assert_eq!(
        t["project_refs"].as_array().unwrap().len(),
        usize::from(dispatch)
    );
    let req = staffing(
        &t,
        &json!({"mode":"mixed","project":"delta","count":2,"leader":"first_hire","people":["8384"]}),
    );
    let first = s.secretary(&req).unwrap().value;
    assert_eq!(first["state"], "needs_input", "{first}");
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    let options = q["office_options"].as_array().unwrap();
    assert_eq!(options.len(), 6);
    let roster = &q["staffing_people"];
    assert_eq!(roster[0]["role"], "member");
    assert_eq!(roster[1]["role"], "leader");
    assert!(q["choices"]
        .to_string()
        .contains("Native model ID · 按完整型号运行"));
    assert!(roster[0]["identity"].is_string() && roster[1]["reference"].is_string());
    s.secretary(&json!({"action":"personal.decide","decision":"defer","id":q["id"],"revision":q["revision"]})).unwrap();
    let reopened = s
        .secretary(&json!({"action":"personal.request","id":q["id"]}))
        .unwrap()
        .value;
    assert_eq!(reopened["state"], "deferred");
    for (i, person) in roster.as_array().unwrap().iter().enumerate() {
        assert_eq!(
            reopened["staffing_people"][i],
            json!({"name":person["name"], "role":person["role"],
            "position":person["position"], "create":person["create"]})
        );
    }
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
    assert_eq!(q["staffing_people"], *roster);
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
    assert_eq!(e["people"][1]["name"], roster[1]["name"]);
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
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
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

fn bound_staffing() -> (Store, Value, Value) {
    let (mut s, t, _) = setup();
    let mut req = staffing(&t, &json!({"mode":"hire","standalone":true}));
    req["monitor"] = json!(true);
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["_monitor"]["advanced"], true);
    let original = receipt(&s.db, field(&t, "request_id").unwrap()).unwrap();
    assert_eq!(original["status"], "generating");
    assert!(original["waiting"].is_null());
    assert!(original["staffing_resume"].is_null());
    let job = resume(&mut s, &t, &card);
    assert_eq!(job["staffing_resume"]["standalone"], true);
    (s, t, job)
}

fn question(job: &Value) -> Value {
    let mut q = tool(
        job,
        &json!({"question":mint_random_hex(8).unwrap(),"choices":[mint_random_hex(8).unwrap()]}),
    );
    q["tool"] = json!("chat_question");
    q["monitor"] = json!(true);
    q
}

#[test]
fn staffing_resume_pushes_one_card_or_rolls_back_every_write() {
    let (mut s, parent, job) = bound_staffing();
    let id = field(&job, "request_id").unwrap();
    let root = field(&parent, "request_id").unwrap();
    let q = question(&job);
    let calls = count(&s.db, "chat_calls");
    let cards = count(&s.db, "chat_requests");
    s.db.execute(
        "INSERT INTO personal_host_slots(identity,request_id,round,attempt,phase,host_ref)
        VALUES(?,?,?,?,'running',?)",
        params![
            job["to"]["identity"].as_str(),
            id,
            job["round"].as_i64(),
            job["starts"].as_i64(),
            mint_random_hex(8).unwrap()
        ],
    )
    .unwrap();
    s.db.execute_batch(
        "CREATE TRIGGER fail_parent BEFORE UPDATE ON personal_turns
        WHEN NEW.body->'followups' IS NOT NULL BEGIN SELECT RAISE(ABORT,'rollback'); END;",
    )
    .unwrap();
    assert!(s.secretary(&q).is_err());
    assert_eq!(count(&s.db, "chat_calls"), calls);
    assert_eq!(count(&s.db, "chat_requests"), cards);
    assert_eq!(receipt(&s.db, id).unwrap()["status"], "generating");
    s.db.execute_batch("DROP TRIGGER fail_parent").unwrap();
    let result = s.secretary(&q).unwrap().value;
    assert_eq!(result["state"], "needs_input");
    assert_eq!(result["_monitor"]["advanced"], true);
    assert_eq!(result["_resume_done"]["request"], result["request"]);
    assert!(result.get("_card_commit").is_none());
    assert_eq!(
        s.db.query_row(
            "SELECT phase FROM personal_host_slots WHERE request_id=?",
            [id],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "stopping"
    );
    let late=finish(&s.db,&json!({"action":"personal.finish","request_id":id,"attempt":job["starts"],"reason":"service_interrupted"})).unwrap();
    assert_eq!(late["status"], "done");
    assert_eq!(late["resume_card"]["request"], result["request"]);
    assert_eq!(result["_resume_done"]["attempt"], job["starts"]);
    assert!(late["reason"].is_null());
    let p = receipt(&s.db, root).unwrap();
    assert_eq!(p["status"], "done");
    assert_eq!(p["followups"][0]["card"], late["resume_card"]);
    assert_eq!(s.secretary(&q).unwrap().value["replay"], true);
    assert_eq!(count(&s.db, "chat_requests"), cards + 1);
}

#[test]
fn staffing_resume_recovery_verifies_the_page_chain_and_current_state() {
    for broken in [false, true] {
        let (mut s, parent, job) = bound_staffing();
        let id = field(&job, "request_id").unwrap();
        let root = field(&parent, "request_id").unwrap();
        let q = question(&job);
        let first = s.secretary(&q).unwrap().value;
        let page = requests::build_paged_question(
            &mint_random_hex(8).unwrap(),
            (0..18).map(|i| i.to_string()).collect(),
            None,
            0,
            false,
        )
        .unwrap();
        s.db.execute(
            "UPDATE chat_requests SET body=json_patch(body,?) WHERE id=?",
            params![page.to_string(), first["request"].as_str()],
        )
        .unwrap();
        let flip=s.secretary(&json!({"action":"personal.decide","decision":"answer","id":first["request"],"revision":first["revision"],"choices":[8]})).unwrap().value;
        assert_eq!(flip["state"], "paged");
        s.secretary(&json!({"action":"personal.decide","decision":"answer","id":flip["next_id"],"revision":first["revision"],"choices":[2]})).unwrap();
        if broken {
            s.db.execute(
                "UPDATE chat_requests SET receipt=json_set(receipt,'$.next_id',?) WHERE id=?",
                params![mint_random_hex(8).unwrap(), first["request"].as_str()],
            )
            .unwrap();
        }
        s.db.execute("UPDATE personal_turns SET status='generating',body=json_set(json_remove(body,'$.resume_card'),'$.progress.dispatch.phase','sent') WHERE request_id=?",[id]).unwrap();
        s.db.execute(
            "UPDATE personal_turns SET body=json_remove(body,'$.followups') WHERE request_id=?",
            [root],
        )
        .unwrap();
        for arm in [false, true] {
            requests::items::recover(&s.db, arm).unwrap();
            let t = receipt(&s.db, id).unwrap();
            if broken {
                assert_eq!(t["status"], "interrupted");
                assert_eq!(t["reason"], "resume_reconcile");
            } else {
                assert_eq!(t["status"], "done");
                assert_eq!(t["resume_card"]["request"], flip["next_id"]);
                assert_eq!(t["resume_card"]["state"], "answered");
            }
            let p = receipt(&s.db, root).unwrap();
            assert_eq!(p["followups"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn staffing_resume_rejections_survive_read_progress_and_expire_at_card_commit() {
    let (mut s, _, job) = bound_staffing();
    let id = field(&job, "request_id").unwrap();
    for (name, args, code) in [
        ("chat_staffing", json!({"item":9}), "resume_item_forbidden"),
        ("chat_goal", json!({"items":[]}), "resume_item_forbidden"),
        ("chat_goal", json!({}), "resume_operation_mismatch"),
        (
            "chat_lookup",
            json!({"view":"people"}),
            "resume_operation_mismatch",
        ),
        (
            "chat_lookup",
            json!({"view":"candidates","project":"delta"}),
            "resume_operation_mismatch",
        ),
        (
            "chat_follow",
            json!({"action":"dismiss"}),
            "resume_operation_mismatch",
        ),
    ] {
        let mut call = tool(&job, &args);
        call["tool"] = json!(name);
        assert_eq!(s.secretary(&call).err().unwrap().code(), code);
    }
    let mut stale = question(&job);
    stale["attempt"] = json!(30);
    assert_eq!(
        s.secretary(&stale).err().unwrap().code(),
        "personal_turn_inactive"
    );
    for n in 1..=8 {
        let p = progress::activity(
            &s.db,
            &json!({"request_id":id,"attempt":job["starts"],"failed":true,"write":true,
            "code":if n%2==0{"resume_item_forbidden"}else{"resume_operation_mismatch"}}),
        )
        .unwrap();
        assert_eq!(p["write_rejections"], n);
        assert_eq!(
            p["stage"],
            match n {
                1 | 2 => "observing",
                3 | 4 => "remind",
                5..=7 => "correct",
                _ => "rebuild",
            }
        );
        let mut read = tool(&job, &json!({"action":"status"}));
        read["tool"] = json!("chat_follow");
        read["monitor"] = json!(true);
        let result = s.secretary(&read).unwrap().value;
        assert_eq!(result["_monitor"]["write_rejections"], n);
        assert_eq!(result["state"], "verified");
    }
    let result = s.secretary(&question(&job)).unwrap().value;
    assert_eq!(result["_monitor"]["advanced"], true);
    assert!(receipt(&s.db, id).unwrap()["progress"]["write_rejections"].is_null());
}

#[test]
fn staffing_resume_sent_without_a_card_is_never_relaunched() {
    let (s, _, job) = bound_staffing();
    let id = field(&job, "request_id").unwrap();
    recovery::dispatch(&s.db, &json!({"request_id":id,"attempt":job["starts"]})).unwrap();
    requests::items::recover(&s.db, true).unwrap();
    let t = receipt(&s.db, id).unwrap();
    assert_eq!(t["reason"], "resume_reconcile");
    assert_eq!(t["progress"]["stage"], "reconcile");
    assert_eq!(requests::items::unsent(&s.db).unwrap(), json!([]));
}

#[test]
fn staffing_resume_reconstructs_picker_constraints_after_generic_answers() {
    let (mut s, t, _) = setup();
    let names: Vec<_> = (0..17).map(|_| mint_random_hex(8).unwrap()).collect();
    let args = json!({"mode":"hire","count":17,"names":names,"standalone":true,"harness":"pi","choose_model":true});
    let mut req = staffing(&t, &args);
    req["platform"]["discovery"] = json!({"entries":[{"alias":"host login","harness":"pi","source_ref":null,
        "response":{"scope":"complete","models":[{"selection":"fixture/one"},{"selection":"fixture/two"}]}}]});
    let picker = s.secretary(&req).unwrap().value;
    assert_eq!(picker["state"], "needs_input");
    let selected = resume(&mut s, &t, &picker);
    let option = &selected["continuation"]["selected_option"];
    assert!(option["candidate_ref"].is_string());
    let first = question(&selected);
    let first_card = s.secretary(&first).unwrap().value;
    let second_job = resume(&mut s, &selected, &first_card);
    let second = question(&second_job);
    let card = s.secretary(&second).unwrap().value;
    let next = s
        .secretary(
            &json!({"action":"personal.decide","decision":"answer","id":card["request"],
        "revision":card["revision"],"choices":[1]}),
        )
        .unwrap()
        .value;
    // Some stored clarification receipts predate carry-forward of the input.
    s.db.execute(
        "UPDATE chat_calls SET result=json_remove(result,'$.prior_input') WHERE id=?",
        [card["call_id"].as_str()],
    )
    .unwrap();
    let job = launch(&s.db, field(&next, "resume_id").unwrap()).unwrap();
    let answer = &job["continuation"];
    assert_eq!(answer["prior_input"], args);
    assert_eq!(answer["selected_option"], *option);
    assert_eq!(
        answer["list_version"],
        selected["continuation"]["list_version"]
    );
    assert_eq!(answer["question"], second["args"]["question"]);
    assert_eq!(answer["choices"], second["args"]["choices"]);
    let earlier: Vec<_> = job["earlier_answers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["origin"] == "chat_question")
        .collect();
    assert_eq!(earlier.len(), 1);
    assert_eq!(earlier[0]["question"], first["args"]["question"]);
    assert_eq!(earlier[0]["choices"], first["args"]["choices"]);
}

#[test]
fn staffing_picker_uses_native_agy_ids_and_keeps_the_batch_through_review() {
    let mut s = store();
    team(&mut s, "delta");
    let mut msg = message(&s.db, "agy-pick");
    msg["text"] = json!(mint_random_hex(16).unwrap());
    msg["dispatch_protocol"] = json!(2);
    s.secretary(&msg).unwrap();
    let t = launch(&s.db, "agy-pick").unwrap();
    let mut req = staffing(
        &t,
        &json!({"mode":"hire","project":"delta","count":2,
        "positions":["P1","P2"],"choose_model":true,"harness":"agy"}),
    );
    let ids = [
        "gemini-4-neon-high",
        "gemini-4-carbon",
        "gemini-4-neon",
        "gemini-4-neon-low",
        "gemini-4-carbon-low",
    ];
    req["platform"]["discovery"] = json!({"entries":[
        {"harness":"agy","alias":"host login","source_ref":null,
            "response":{"scope":"complete","models":ids.map(|id|json!({"selection":id,"provider":"agy-oauth"}))}}
    ]});
    let first = s.secretary(&req).unwrap().value;
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    assert_eq!(q["choices"].as_array().unwrap().len(), 2);
    let decide = |q: &Value, n: usize| {
        json!({"action":"personal.decide","id":q["id"],
        "revision":q["revision"],"decision":"answer","choices":[n]})
    };
    let effort = s.secretary(&decide(&q, 1)).unwrap().value;
    let page = &effort["next_request"];
    assert_eq!(page["staffing_people"][1]["position"], "P2");
    assert!(page["staffing_people"][1].get("reference").is_none());
    assert_eq!(page["choice_options"][0]["selection"], ids[2]);
    assert_eq!(page["choice_options"][1]["selection"], ids[3]);
    assert_eq!(page["choice_options"][2]["selection"], ids[0]);
    let back = s.secretary(&decide(page, 4)).unwrap().value;
    let again = &back["next_request"];
    assert_eq!(again["choices"], q["choices"]);
    assert_ne!(again["list_version"], q["list_version"]);
    assert!(s.secretary(&decide(page, 2)).is_err());
    let levels = s.secretary(&decide(again, 1)).unwrap().value;
    assert_eq!(count(&s.db, "personal_turns"), 1);
    let next = s
        .secretary(&decide(&levels["next_request"], 3))
        .unwrap()
        .value;
    finish(
        &s.db,
        &json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":"R"}),
    )
    .unwrap();
    let job = launch(&s.db, field(&next, "resume_id").unwrap()).unwrap();
    let answer = &job["continuation"];
    let mut args = answer["prior_input"].clone();
    args.as_object_mut().unwrap().remove("choose_model");
    args["candidate_ref"] = answer["selected_option"]["candidate_ref"].clone();
    args["choice_list_version"] = answer["list_version"].clone();
    let mut review = staffing(&job, &args);
    review["platform"] = req["platform"].clone();
    let result = s.secretary(&review).unwrap().value;
    assert_eq!(result["state"], "needs_review", "{result}");
    let plan = requests::get(&s.db, field(&result, "request").unwrap()).unwrap();
    for (i, p) in plan["effect"]["people"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        assert_eq!(p["name"], q["staffing_people"][i]["name"]);
        assert_eq!(p["runtime"]["model"], ids[0]);
        assert!(p["runtime"]["effort"].is_null());
    }
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    assert_eq!(count(&s.db, "model_profiles"), 0);
}

#[test]
fn staffing_project_choice_and_batch_edit_without_dispatch() {
    let mut s = store();
    for name in ["delta", "other"] {
        s.execute_control(ControlCommand::CreateProject {
            name: name.into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        s.work_request(
            name,
            "0",
            &json!({"action":"enable","version":0,"request_id":name}),
        )
        .unwrap();
    }
    saved(&s, "pi", "fixture/a");
    saved(&s, "codex", "fixture-b");
    let mut msg = message(&s.db, "projects");
    msg["text"] = json!(mint_random_hex(16).unwrap());
    msg["dispatch_protocol"] = json!(2);
    s.secretary(&msg).unwrap();
    let t = launch(&s.db, "projects").unwrap();
    assert_eq!(t["project_refs"], json!([]));
    let req = staffing(
        &t,
        &json!({"mode":"hire","count":2,"profile":"pi","leader":"first"}),
    );
    let first = s.secretary(&req).unwrap().value;
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    assert_eq!(q["office_options"][0]["instance"], uid);
    assert!(q["resource"]["topic_instance"].is_null());
    let job = resume(&mut s, &t, &first);
    assert_eq!(job["staffing_resume"]["project_ref"], uid);
    let args = &job["continuation"]["prior_input"];
    assert_eq!(args["project"], "delta");
    let card = s.secretary(&staffing(&job, args)).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    let old = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    let edit = json!({"action":"personal.decide","decision":"edit","id":old["id"],"revision":old["revision"],"review_id":old["review_id"],"text":mint_random_hex(8).unwrap()});
    let result = s.secretary(&edit).unwrap().value;
    let revision = launch(&s.db, field(&result, "resume_id").unwrap()).unwrap();
    let mut patch = staffing(
        &revision,
        &json!({"mode":"seats","draft_ref":revision["draft_ref"],"base_revision":revision["draft_revision"],
        "seats":[{"op":"update","seat_ref":revision["staffing_resume"]["seats"][1]["seat_ref"],
        "runtime":{"policy":"set","profile_id":"codex","revision":1}}]}),
    );
    patch["args"]["project"] = json!("other");
    assert!(s.secretary(&patch).is_err());
    patch["args"].as_object_mut().unwrap().remove("project");
    let result = s.secretary(&patch).unwrap().value;
    assert_eq!(result["state"], "needs_review", "{result}");
    let new = requests::get(&s.db, field(&result, "request").unwrap()).unwrap();
    assert_eq!(new["operation_id"], old["operation_id"]);
    assert_eq!(new["effect"]["target"]["instance"], uid);
    assert_eq!(new["effect"]["people"][1]["runtime"]["model"], "fixture-b");
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    let approval = json!({"action":"personal.decide","decision":"approve","id":new["id"],"revision":new["revision"],"review_id":new["review_id"],"presented_format":new["format"]});
    assert_eq!(s.secretary(&approval).unwrap().value["state"], "executing");
    let run = json!({"action":"personal.perform","id":new["id"],"platform":req["platform"]});
    let run = s.secretary(&run).unwrap().value;
    assert!(run["issue"].is_object(), "{run}");
    assert!(secretary::dispatch_access(&s.db, "delta", &uid)
        .unwrap()
        .is_none());
}

#[test]
fn staffing_clarification_fills_only_missing_roster_details() {
    for titles in [
        json!({"position":null}),
        json!({"position":"X"}),
        json!({"positions":["P","Q"]}),
    ] {
        let (mut s, t, _) = setup();
        let mut req = staffing(
            &t,
            &json!({"mode":"hire","project":"delta","count":2,"names":[],"positions":[],"harness":"pi","choose_model":true}),
        );
        req["platform"]["discovery"] = json!({"entries":[{"alias":"host login","harness":"pi","source_ref":null,
            "response":{"scope":"complete","models":[{"selection":"fixture/one"}]}}]});
        let picker = s.secretary(&req).unwrap().value;
        let q = requests::get(&s.db, field(&picker, "request").unwrap()).unwrap();
        let selected = resume(&mut s, &t, &picker);
        let ask = s.secretary(&question(&selected)).unwrap().value;
        let job = resume(&mut s, &selected, &ask);
        let mut args = job["continuation"]["prior_input"].clone();
        args.as_object_mut().unwrap().remove("choose_model");
        args["candidate_ref"] = job["continuation"]["selected_option"]["candidate_ref"].clone();
        args["choice_list_version"] = job["continuation"]["list_version"].clone();
        args["names"] = json!([mint_random_hex(8).unwrap(), mint_random_hex(8).unwrap()]);
        args.as_object_mut()
            .unwrap()
            .extend(titles.as_object().unwrap().clone());
        let mut review = staffing(&job, &args);
        review["platform"] = req["platform"].clone();
        let mut wrong = review.clone();
        wrong["args"]["count"] = json!(3);
        assert_eq!(
            s.secretary(&wrong).err().unwrap().code(),
            "dispatch_item_changed"
        );
        let result = s.secretary(&review).unwrap().value;
        assert_eq!(result["state"], "needs_review", "{result}");
        let plan = requests::get(&s.db, field(&result, "request").unwrap()).unwrap();
        for i in 0..2 {
            let p = &plan["effect"]["people"][i];
            assert_eq!(p["name"], args["names"][i]);
            assert_eq!(p["generated"], false);
            assert_eq!(
                &p["position"],
                if titles["positions"].is_array() {
                    &titles["positions"][i]
                } else if titles["position"].is_string() {
                    &titles["position"]
                } else {
                    &q["staffing_people"][i]["position"]
                }
            );
            assert_eq!(p["reference"], q["staffing_people"][i]["reference"]);
            assert_eq!(p["role"], q["staffing_people"][i]["role"]);
        }
    }
}

#[test]
fn staffing_long_effort_pages_keep_back_separate_and_matters_small() {
    for levels in [
        crate::orchestrator::discovery::effort::PI,
        crate::orchestrator::discovery::effort::CODEX,
    ] {
        let host = if levels.len() == 7 { "pi" } else { "codex" };
        let (mut s, t, _) = setup();
        let mut req = staffing(
            &t,
            &json!({"mode":"hire","project":"delta","count":1,"harness":host,"choose_model":true}),
        );
        let models=(0..10).map(|i|json!({"selection":format!("fixture/live{i}"),"effort":{"kind":"parameter","levels":levels}})).collect::<Vec<_>>();
        req["platform"]["discovery"] = json!({"entries":[{"alias":"host login","harness":host,"source_ref":null,
            "response":{"scope":"complete","models":models}}]});
        let result = s.secretary(&req).unwrap().value;
        let q = requests::get(&s.db, field(&result, "request").unwrap()).unwrap();
        let check_summary = |s: &Store, q: &Value| {
            let m = matters::read_matter_by_request(
                &s.db,
                field(&t["to"], "identity").unwrap(),
                field(q, "id").unwrap(),
            )
            .unwrap()
            .unwrap();
            assert_eq!(m["option_order"].as_array().unwrap().len(), 7);
            assert!(!m["option_order"].to_string().contains("effort_options"));
            let summary = matters::summary_for_turn(&s.db, &t).unwrap().to_string();
            assert!(summary.len() <= 4096 && summary.contains("fixture/live0"));
        };
        check_summary(&s, &q);
        let page = |s: &mut Store, q: &Value, n: usize| {
            let r = s
                .secretary(&json!({"action":"personal.decide","decision":"answer",
                "id":q["id"],"revision":q["revision"],"choices":[n]}))
                .unwrap()
                .value;
            assert_eq!(r["state"], "paged");
            r["next_request"].clone()
        };
        let first = page(&mut s, &q, 1);
        assert_eq!(first["paged_total"], levels.len() + 1);
        assert_eq!(first["choices"].as_array().unwrap().len(), 8);
        assert_eq!(first["allow_text"], false);
        let again = page(&mut s, &first, 7);
        assert_eq!(again["choices"], q["choices"]);
        check_summary(&s, &again);
        let first = page(&mut s, &again, 2);
        let last = page(&mut s, &first, 8);
        assert_eq!(last["paged_offset"], 6);
        assert_eq!(last["choice_options"][0]["effort"], levels[5]);
        let n = last["choices"].as_array().unwrap().len();
        let prev = page(&mut s, &last, n);
        assert_eq!(prev["choices"], first["choices"]);
        let last = page(&mut s, &prev, 8);
        let back = page(&mut s, &last, n - 1);
        assert_eq!(back["choices"], q["choices"]);
        assert_eq!(count(&s.db, "personal_turns"), 1);
    }
}

#[test]
fn dispatch_v2_staffing_preserves_reviewed_history_but_rechecks_the_live_transfer() {
    for changed in [false, true] {
        let (mut s, t, _) = setup_v2(true);
        s.execute_control(ControlCommand::SpawnAgent {
            id: "8384".into(),
            name: "Seat8384".into(),
            token_hash: sha256_hex("8384"),
            credentials_path: "/unused".into(),
        })
        .unwrap();
        saved(&s, "pi", "fixture/chat");
        let q = ask(&mut s, &t);
        let job = resume(&mut s, &t, &q);
        let identity = address::person(&s.db, "8384").unwrap().address.identity;
        // The live identity was seen on a prior turn in a different appointment.
        let refs = json!({"people":[{"id":"8384","identity":identity,"appointment_changed":true}]});
        s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.recent_references',json(?)) WHERE request_id=?",
            params![refs.to_string(),field(&job,"request_id").unwrap()]).unwrap();
        let req = staffing(
            &job,
            &json!({"mode":"transfer","project":"delta","people":["8384"],"count":1,
            "leader":"8381","profile":"pi","harness":"pi"}),
        );
        let card = s.secretary(&req).unwrap().value;
        assert_eq!(card["state"], "needs_review", "{card}");
        let proposal = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
        assert_eq!(
            proposal["effect"]["reference_diffs"][0]["identity"], identity,
            "{proposal}"
        );
        finish(&s.db,&json!({"request_id":job["request_id"],"attempt":job["starts"],"answer":mint_random_hex(4).unwrap()})).unwrap();
        assert_eq!(approve_dispatch(&mut s, &card)["state"], "executing");
        if changed {
            assert_eq!(
                s.db.execute(
                    "UPDATE person_profiles SET identity=? WHERE agent='8384'",
                    [mint_random_hex(16).unwrap()]
                )
                .unwrap(),
                1
            );
        }
        let perform =
            json!({"action":"personal.perform","id":card["request"],"platform":req["platform"]});
        let done = s.secretary(&perform).unwrap().value;
        assert_eq!(
            done["state"],
            if changed { "obsolete" } else { "done" },
            "{done}"
        );
        let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
        let b = Board::load(&s.db, &p).unwrap();
        assert_eq!(b.appointments.contains_key("8384"), !changed);
        assert_eq!(b.leader.as_deref(), Some("8381"));
        if !changed {
            assert_eq!(s.secretary(&perform).unwrap().value["state"], "done");
        }
    }
}
