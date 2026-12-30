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
