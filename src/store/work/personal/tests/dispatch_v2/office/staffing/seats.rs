use super::*;

fn fixture() -> (Store, Value) {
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
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    saved(&s, "pi", "fixture/chat");
    saved(&s, "agy", "gemini-3.1-pro-low");
    saved(&s, "codex", "fixture-new");
    let key = mint_random_hex(16).unwrap();
    let mut msg = message(&s.db, &key);
    msg["text"] = json!(mint_random_hex(16).unwrap());
    msg["dispatch_protocol"] = json!(2);
    s.secretary(&msg).unwrap();
    let t = launch(&s.db, &key).unwrap();
    (s, t)
}
fn hire(role: &str, profile: &str) -> Value {
    json!({"op":"add","source":"hire","role":role,"runtime":{"policy":"set","profile_id":profile,"revision":1}})
}
fn create(t: &Value, rows: Value) -> Value {
    staffing(
        t,
        &json!({"mode":"seats","project":"delta","base_revision":0,"seats":rows}),
    )
}

#[test]
fn segments_replay_preserves_one_operation_and_three_bindings() {
    let (mut s, t) = fixture();
    let mut start = create(&t, json!([hire("leader", "pi"), hire("member", "pi")]));
    start["args"]["final"] = json!(false);
    let first = s.secretary(&start).unwrap().value;
    assert_eq!(first["state"], "editing");
    assert_eq!(first["draft_revision"], 1);
    assert_eq!(count(&s.db, "dispatch_call_items"), 0);
    assert_eq!(count(&s.db, "chat_requests"), 0);
    let member = &first["seats"][1]["seat_ref"];
    let again = s.secretary(&start).unwrap().value;
    assert_eq!(again["seats"], first["seats"]);
    let mut other = start.clone();
    other["args"]["seats"][1] = hire("member", "agy");
    assert!(s.secretary(&other).is_err());
    let mut req = staffing(
        &t,
        &json!({"mode":"seats","draft_ref":first["draft_ref"],"base_revision":1,
        "seats":[{"op":"keep","seat_ref":member}],"final":false}),
    );
    assert_eq!(s.secretary(&req).unwrap().value["draft_revision"], 1);
    req["args"]["seats"] = json!([{"op":"update","seat_ref":member,"runtime":{"policy":"set","profile_id":"agy","revision":1}},hire("member","codex")]);
    req["args"]["final"] = json!(true);
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(card["draft_revision"], 2);
    assert_eq!(s.secretary(&req).unwrap().value["request"], card["request"]);
    assert_eq!(s.secretary(&start).unwrap().value["draft_revision"], 1);
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    assert_eq!(q["format"], "staffing.seats.v1");
    let people = &q["effect"]["people"];
    for (i, profile) in ["pi", "agy", "codex"].iter().enumerate() {
        assert_eq!(people[i]["runtime"]["binding"]["profile_id"], *profile);
    }
    assert_eq!(people[1]["seat_ref"], *member);
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
}

#[test]
fn legacy_edit_freezes_references_and_mapping() {
    let (mut s, t) = fixture();
    let legacy = staffing(
        &t,
        &json!({"mode":"hire","project":"delta","profile":"pi","count":2,"leader":"first"}),
    );
    let first = s.secretary(&legacy).unwrap().value;
    let old = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    finish(&s.db,&json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
    let edit = json!({"action":"personal.decide","decision":"edit","id":old["id"],"revision":old["revision"],"review_id":old["review_id"],"text":mint_random_hex(8).unwrap()});
    let revised = s.secretary(&edit).unwrap().value;
    let turn = launch(&s.db, field(&revised, "resume_id").unwrap()).unwrap();
    let seats =
        s.db.query_row(
            "SELECT seats FROM staffing_drafts WHERE draft_ref=? AND draft_revision=1",
            [field(&turn, "draft_ref").unwrap()],
            |r| stored_json(r.get(0)?),
        )
        .unwrap();
    let change = staffing(
        &turn,
        &json!({"mode":"seats","draft_ref":turn["draft_ref"],"base_revision":turn["draft_revision"],
        "seats":[{"op":"update","seat_ref":seats[1]["seat_ref"],"runtime":{"policy":"set","profile_id":"agy","revision":1}},hire("member","codex")]}),
    );
    let card = s.secretary(&change).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(card["operation_id"], first["operation_id"]);
    let new = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    for i in 0..2 {
        assert_eq!(
            new["effect"]["people"][i]["reference"],
            old["effect"]["people"][i]["reference"]
        );
        assert_eq!(new["effect"]["people"][i]["seat_ref"], seats[i]["seat_ref"]);
    }
    assert_eq!(
        new["effect"]["people"][0]["runtime"],
        old["effect"]["people"][0]["runtime"]
    );
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    assert_eq!(
        s.db.query_row("SELECT op_kind FROM dispatch_call_items", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "chat_staffing:hire"
    );
}

#[test]
fn choices_collect_all_gaps_and_target_only_one_seat() {
    let (mut s, t) = fixture();
    let mut rows = json!([
        hire("leader", "pi"),
        hire("member", "pi"),
        hire("member", "pi")
    ]);
    for i in 1..3 {
        rows[i]["runtime"] = json!({"policy":"choose"});
    }
    let q = s.secretary(&create(&t, rows)).unwrap().value;
    assert_eq!(q["state"], "needs_input", "{q}");
    let question = requests::get(&s.db, field(&q, "request").unwrap()).unwrap();
    assert_eq!(question["remaining"], 1);
    let mut body = json!({});
    let option = &question["office_options"][0];
    assert!(requests::plans::seats::select(
        &s.db,
        &question,
        &json!({"field":"profile"}),
        &mut body
    )
    .is_err());
    requests::plans::seats::select(&s.db, &question, option, &mut body).unwrap();
    assert_eq!(body["draft_revision"], 2);
    let seats =
        s.db.query_row(
            "SELECT seats FROM staffing_drafts WHERE draft_revision=2",
            [],
            |r| stored_json(r.get(0)?),
        )
        .unwrap();
    assert_eq!(seats[1]["seat_ref"], question["seat_ref"]);
    assert_eq!(seats[1]["runtime"]["harness"], option["value"]);
    assert_eq!(seats[2]["runtime"], json!({"policy":"choose"}));
}

#[test]
fn invalid_patch_and_oversized_segments_never_open_a_card() {
    let (mut s, t) = fixture();
    let mut req = create(&t, json!([hire("leader", "pi")]));
    for entry in [
        json!({"op":"keep","seat_ref":mint_random_hex(8).unwrap()}),
        json!({"op":"add","source":"hire","role":"leader","runtime":{"policy":"default","account":null}}),
        json!({"op":"add","source":"transfer","role":"leader","runtime":{"policy":"default"},"person_ref":mint_random_hex(8).unwrap()}),
        json!({"op":"add","source":"hire","role":"member","runtime":{"policy":"set","profile_id":"pi","revision":1,"model":"other"}}),
    ] {
        req["args"]["seats"] = json!([entry]);
        assert!(s.secretary(&req).is_err())
    }
    req["args"]["seats"] = json!([hire("leader", "pi")]);
    req["args"]["count"] = json!(1);
    assert!(s.secretary(&req).is_err());
    req["args"]["seats"] = json!(vec![hire("member", "pi"); 100]);
    let response = s.secretary(&req).unwrap().value;
    assert_eq!(response["max_bytes"], 8192);
    assert_eq!(count(&s.db, "staffing_drafts"), 0);
    assert_eq!(count(&s.db, "chat_requests"), 0);
}

fn discovered(targets: &Value, selection: &str) -> Value {
    json!({"entries":targets.as_array().unwrap().iter().map(|t|json!({
        "target_ref":t["target_ref"],"alias":t["alias"],"harness":t["harness"],"source_ref":t["source_ref"],
        "response":{"scope":"complete","models":[{"selection":selection}]}
    })).collect::<Vec<_>>()})
}

#[test]
fn discovery_batches_deduplicate_only_matching_roles_and_never_split_approval() {
    let (mut s, t) = fixture();
    let mut rows = json!([
        hire("leader", "pi"),
        hire("member", "pi"),
        hire("member", "pi")
    ]);
    for i in 0..3 {
        rows[i]["runtime"] = json!({"policy":"set","model":"fixture-new"});
    }
    let mut req = create(&t, rows);
    req["platform"]["sources"]=json!((0..2).map(|i|json!({"harness":"codex","alias":format!("source-{i}"),"source_ref":mint_random_hex(8).unwrap(),"available":true})).collect::<Vec<_>>());
    let batch = s.secretary(&req).unwrap().value["model_discovery"]["targets"].clone();
    assert_eq!(batch.as_array().unwrap().len(), 8);
    assert_eq!(batch[0]["request"]["role"], "leader");
    assert_eq!(batch[5]["request"]["role"], "member");
    assert_eq!(batch[5]["seat_refs"].as_array().unwrap().len(), 2);
    assert_ne!(batch[0]["target_ref"], batch[5]["target_ref"]);
    req["platform"]["discovery"] = discovered(&batch, "fixture-new");
    let pending = s.secretary(&req).unwrap().value;
    assert_eq!(pending["state"], "discovery_pending", "{pending}");
    assert_eq!(pending["completed_targets"], 8);
    assert_eq!(count(&s.db, "staffing_drafts"), 1);
    assert_eq!(count(&s.db, "chat_requests"), 0);
    assert_eq!(count(&s.db, "dispatch_call_items"), 0);
    let mut next = staffing(
        &t,
        &json!({"mode":"seats","draft_ref":pending["draft_ref"],"base_revision":pending["draft_revision"],
        "discovery_cursor":pending["discovery_cursor"]}),
    );
    next["platform"]["sources"] = req["platform"]["sources"].clone();
    let mut tamper = next.clone();
    tamper["args"]["seats"] = json!([]);
    assert!(s.secretary(&tamper).is_err());
    let final_batch = s.secretary(&next).unwrap().value["model_discovery"]["targets"].clone();
    assert_eq!(final_batch.as_array().unwrap().len(), 2);
    next["platform"]["discovery"] = discovered(&final_batch, "fixture-new");
    let question = s.secretary(&next).unwrap().value;
    assert_eq!(question["state"], "needs_input", "{question}");
    assert_eq!(question["draft_revision"], 1);
    assert_eq!(count(&s.db, "chat_requests"), 1);
    assert_eq!(
        s.secretary(&next).unwrap().value["request"],
        question["request"]
    );
    assert_eq!(
        s.secretary(&req).unwrap().value["discovery_cursor"],
        pending["discovery_cursor"]
    );
}

#[test]
fn mixed_planned_and_existing_recheck_all_profiles_before_writes() {
    let (mut s, t) = fixture();
    let mut rows = json!([hire("leader", "pi"), hire("member", "pi")]);
    rows[1]["runtime"] = json!({"policy":"set","harness":"codex","model":"fixture-other"});
    let mut req = create(&t, rows);
    let batch = s.secretary(&req).unwrap().value["model_discovery"]["targets"].clone();
    req["platform"]["discovery"] = discovered(&batch, "fixture-other");
    let card = s.secretary(&req).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    assert_eq!(q["effect"]["create_profiles"].as_array().unwrap().len(), 1);
    let approved = json!({"action":"personal.decide","id":q["id"],"decision":"approve","review_id":q["review_id"],"revision":q["revision"],"presented_format":"staffing.seats.v1"});
    assert_eq!(s.secretary(&approved).unwrap().value["state"], "executing");
    let version = models::version(&s.db).unwrap();
    let res=s.secretary(&json!({"action":"personal.perform","id":q["id"],"platform":{"installed":["codex"],"sources":[]}})).unwrap().value;
    assert_eq!(res["state"], "obsolete", "{res}");
    assert_eq!(
        res["drift_diff"][0]["seat_ref"],
        q["effect"]["people"][0]["seat_ref"]
    );
    assert_eq!(models::version(&s.db).unwrap(), version);
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
}

#[test]
fn execute_mixed_profiles_once_for_the_whole_reviewed_team() {
    let (mut s, t) = fixture();
    let mut rows = json!([
        hire("leader", "pi"),
        hire("member", "agy"),
        hire("member", "codex")
    ]);
    rows[2]["runtime"] = json!({"policy":"set","harness":"codex","model":"fixture-other"});
    let mut req = create(&t, rows);
    let batch = s.secretary(&req).unwrap().value["model_discovery"]["targets"].clone();
    req["platform"]["discovery"] = discovered(&batch, "fixture-other");
    let card = s.secretary(&req).unwrap().value;
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    assert_eq!(
        super::super::super::super::action_matrix::check_pending(&mut s.db, &q),
        "review"
    );
    let approved = json!({"action":"personal.decide","id":q["id"],"decision":"approve","review_id":q["review_id"],"revision":q["revision"],"presented_format":"staffing.seats.v1"});
    assert_eq!(s.secretary(&approved).unwrap().value["state"], "executing");
    let mut run = json!({"action":"personal.perform","id":q["id"],"platform":{"installed":["codex","agy","pi"],"sources":[]},"confirmed":[]});
    let version = models::version(&s.db).unwrap();
    for person in q["effect"]["people"].as_array().unwrap() {
        let result = s.secretary(&run).unwrap().value;
        let id = &person["id"];
        assert_eq!(result["issue"]["id"], *id, "{result}");
        let mut issue = run.clone();
        issue["phase"] = json!("issue");
        issue["issue_id"] = id.clone();
        issue["token_hash"] = json!(sha256_hex(&id.to_string()));
        issue["credentials_path"] = json!("/unused");
        let result = s.secretary(&issue).unwrap().value;
        assert_eq!(result["id"], *id, "{result}");
        let result = s.secretary(&run).unwrap().value;
        assert_eq!(result["confirm"], *id, "{result}");
        run["confirmed"].as_array_mut().unwrap().push(id.clone());
    }
    let done = s.secretary(&run).unwrap().value;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["result"]["joined"], 3);
    assert_eq!(s.secretary(&run).unwrap().value["state"], "done");
    assert_eq!(models::version(&s.db).unwrap(), version + 1);
    assert_eq!(count(&s.db, "chat_plan_steps"), 5);
}

#[test]
fn legacy_stopped_edit_recovers_once_without_replaying_authority() {
    let (mut s, t) = fixture();
    let req = staffing(
        &t,
        &json!({"mode":"hire","project":"delta","profile":"pi","count":2,"leader":"first"}),
    );
    let r = s.secretary(&req).unwrap().value;
    let q = requests::get(&s.db, field(&r, "request").unwrap()).unwrap();
    finish(&s.db,&json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
    let result=s.secretary(&json!({"action":"personal.decide","decision":"edit","id":q["id"],"revision":q["revision"],"review_id":q["review_id"],"text":mint_random_hex(8).unwrap()})).unwrap().value;
    let id = field(&result, "resume_id").unwrap();
    // Historical rows contain a signed plan and decision but no draft.
    s.db.execute("UPDATE personal_turns SET status='interrupted',body=json_remove(body,'$.draft_ref','$.draft_revision') WHERE request_id=?",[id]).unwrap();
    s.db.execute("DELETE FROM staffing_drafts", []).unwrap();
    recover(&s.db).unwrap();
    let restored = receipt(&s.db, id).unwrap();
    assert_eq!(restored["status"], "interrupted");
    assert_eq!(restored["draft_revision"], 1);
    assert_eq!(restored["staffing_resume"]["seats"][0]["harness"], "pi");
    assert_eq!(
        restored["staffing_resume"]["seats"][0]["person_ref"],
        q["effect"]["people"][0]["reference"]
    );
    recovery::recover_pending(&s.db).unwrap();
    assert_eq!(count(&s.db, "staffing_drafts"), 1);
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    database::staffing::verify(&s.db, 60).unwrap();
}

#[test]
fn staged_pages_bind_revision_and_new_requests_only_read_unsubmitted_drafts() {
    let (mut s, t) = fixture();
    let mut req = create(&t, json!(vec![hire("member", "pi"); 17]));
    req["args"]["final"] = json!(false);
    let first = s.secretary(&req).unwrap().value;
    let mut read = tool(
        &t,
        &json!({"view":"staffing","draft_ref":first["draft_ref"],"draft_revision":1}),
    );
    read["tool"] = json!("chat_lookup");
    let page = s.secretary(&read).unwrap().value;
    assert_eq!(page["next_offset"], 16);
    assert_eq!(page["seats"][0]["seat_ref"], first["seats"][0]["seat_ref"]);
    read["args"]["offset"] = page["next_offset"].clone();
    assert_eq!(
        s.secretary(&read).unwrap().value["seats"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    read["args"]["draft_revision"] = json!(2);
    assert!(s.secretary(&read).is_err());
    assert_ne!(
        receipt(&s.db, field(&t, "request_id").unwrap()).unwrap()["review_required"],
        true
    );
    finish(
        &s.db,
        &json!({"request_id":t["request_id"],"attempt":t["starts"],"reason":"service_restarted"}),
    )
    .unwrap();
    let key = mint_random_hex(16).unwrap();
    let mut msg = message(&s.db, &key);
    msg["text"] = json!(mint_random_hex(16).unwrap());
    msg["dispatch_protocol"] = json!(2);
    s.secretary(&msg).unwrap();
    let fresh = launch(&s.db, &key).unwrap();
    let mut lookup = tool(&fresh, &json!({"view":"staffing","turn":t["request_id"]}));
    lookup["tool"] = json!("chat_lookup");
    let prior = s.secretary(&lookup).unwrap().value;
    assert_eq!(
        prior["drafts"][0]["draft_ref"], first["draft_ref"],
        "{prior}"
    );
    assert_eq!(receipt(&s.db, &key).unwrap()["review_required"], true);
    lookup["args"]["draft_ref"] = first["draft_ref"].clone();
    lookup["args"]["draft_revision"] = json!(1);
    assert_eq!(s.secretary(&lookup).unwrap().value["read_only"], true);
    lookup["args"].as_object_mut().unwrap().remove("turn");
    assert!(s.secretary(&lookup).is_err());
    let mut denied = staffing(
        &fresh,
        &json!({"mode":"seats","draft_ref":first["draft_ref"],"base_revision":1}),
    );
    assert!(s.secretary(&denied).is_err());
    denied["args"]["item"] = json!(1);
    assert!(s.secretary(&denied).is_err());
    assert_eq!(count(&s.db, "chat_requests"), 0);
    assert_eq!(count(&s.db, "personal_turns"), 2);
}
