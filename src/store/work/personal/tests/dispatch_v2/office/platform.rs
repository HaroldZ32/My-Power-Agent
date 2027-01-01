//! Structured decision/queue integration. No host, prompt or credentials.
use super::*;
use crate::secretary::staffing_protocol::FORMAT;

fn env() -> Value {
    json!({"installed":["pi"],"sources":[]})
}

fn create(s: &mut Store, t: &Value, n: usize, profiles: usize, choose: bool) -> Value {
    for i in 0..profiles {
        models::write_model(
            &s.db,
            &json!({"action":"create","profile_id":format!("p{i}"),
            "request_id":format!("p{i}"),"version":models::version(&s.db).unwrap(),"harness":"pi",
            "model":format!("fixture/{i}"),"name":format!("P{i}")}),
        )
        .unwrap();
    }
    let runtime = if choose {
        json!({"policy":"choose"})
    } else {
        json!({"policy":"set","profile_id":"p0","revision":1})
    };
    let mut call = tool(
        t,
        &json!({"mode":"seats","project":"delta","base_revision":0,
         "seats":vec![json!({"op":"add","role":"member","source":"hire","runtime":runtime});n]}),
    );
    call["tool"] = json!("chat_staffing");
    call["platform"] = env();
    let r = s.secretary(&call).unwrap().value;
    assert!(r["request"].is_string(), "{r}");
    finish(&s.db,&json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(16).unwrap()})).unwrap();
    requests::get(&s.db, field(&r, "request").unwrap()).unwrap()
}

fn choice(q: &Value, n: usize) -> Value {
    json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"decision":"answer",
         "presented_format":FORMAT,"seat_ref":q["seat_ref"],"field":q["field"],"list_version":q["list_version"],"choices":[n]})
}

fn profile_choice(q: &Value) -> Value {
    let index = q["office_options"]
        .as_array()
        .unwrap()
        .iter()
        .position(|o| o["staffing_binding"] == true)
        .unwrap();
    choice(q, index + 1)
}

fn acquire(s: &mut Store, r: &Value) -> Value {
    let id = field(r, "resume_id").unwrap();
    let t = receipt(&s.db, id).unwrap();
    assert_eq!(t["runner"], "platform");
    assert!(!ready_round(&s.db, id, None).unwrap());
    let mut step = s
        .secretary(
            &json!({"action":"personal.platform.acquire","request_id":id,"round":t["round"]}),
        )
        .unwrap()
        .value;
    assert!(step["attempt"].is_number(), "{step}");
    assert_eq!(count(&s.db, "personal_host_slots"), 0);
    step["action"] = json!("personal.platform.step");
    step["platform"] = env();
    step
}

fn advance(s: &mut Store, step: &Value) -> Value {
    let out = s.secretary(step).unwrap().value;
    assert!(out["request"].is_string(), "{out}");
    let q = requests::get(&s.db, field(&out, "request").unwrap()).unwrap();
    assert_eq!(q["call_turn"], step["request_id"]);
    let done = receipt(&s.db, field(step, "request_id").unwrap()).unwrap();
    assert_eq!(done["status"], "done");
    assert_eq!(done["resume_card"]["request"], q["id"]);
    assert!(done["reason"].is_null());
    database::staffing::verify(&s.db, 60).unwrap();
    q
}

#[test]
fn platform_seats_two_decisions_restart_both_paths_and_replay() {
    let (mut s, t, _) = setup();
    let q = create(&mut s, &t, 2, 2, true);
    assert_eq!(q["format"], FORMAT);
    let answer = profile_choice(&q);
    for (k, v) in [
        ("seat_ref", json!("x")),
        ("field", json!("x")),
        ("list_version", Value::Null),
        ("presented_format", Value::Null),
        ("choices", json!([1, 2])),
        ("text", Value::Null),
        ("offset", json!(1)),
    ] {
        let mut bad = answer.clone();
        bad[k] = v;
        assert!(s.secretary(&bad).is_err(), "{k}");
    }
    assert_eq!(count(&s.db, "personal_turns"), 1);
    let a = s.secretary(&answer).unwrap().value;
    assert_eq!(
        s.secretary(&answer).unwrap().value["resume_id"],
        a["resume_id"]
    );
    let step = acquire(&mut s, &a);
    let b = advance(&mut s, &step);
    assert_ne!(b["seat_ref"], q["seat_ref"]);
    assert_ne!(b["list_version"], q["list_version"]);
    let c = s.secretary(&profile_choice(&b)).unwrap().value;
    assert_ne!(a["resume_id"], c["resume_id"]);
    let stale = acquire(&mut s, &c);
    recovery::recover_pending(&s.db).unwrap();
    let tick = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(tick["jobs"][0]["turn"]["request_id"], c["resume_id"]);
    assert!(s.secretary(&stale).is_err());
    let reserved = acquire(&mut s, &c);
    recover(&s.db).unwrap();
    assert_eq!(
        requests::items::unsent(&s.db).unwrap()[0]["request_id"],
        c["resume_id"]
    );
    assert!(s.secretary(&reserved).is_err());
    let fresh = acquire(&mut s, &c);
    assert_ne!(fresh["round"], reserved["round"]);
    let plan = advance(&mut s, &fresh);
    assert_eq!(plan["kind"], "plan");
    assert_eq!(plan["effect"]["people"].as_array().unwrap().len(), 2);
    assert_eq!(plan["operation_id"], q["operation_id"]);
    assert_eq!(count(&s.db, "personal_turns"), 3);
    let mut approve = json!({"action":"personal.decide","id":plan["id"],"decision":"approve","review_id":plan["review_id"],"revision":plan["revision"]});
    assert_eq!(
        s.secretary(&approve).err().unwrap().code(),
        "upgrade_client_to_review_plan"
    );
    approve["presented_format"] = json!(FORMAT);
    assert_eq!(s.secretary(&approve).unwrap().value["state"], "executing");
}

#[test]
fn platform_seats_paging_is_not_a_decision() {
    let (mut s, t, _) = setup();
    let q = create(&mut s, &t, 1, 10, true);
    let turn = choice(&q, 8);
    let page = s.secretary(&turn).unwrap().value;
    assert_eq!(page["state"], "paged");
    assert!(page["next_request"].get("office_options").is_none());
    assert_eq!(
        s.secretary(&turn).unwrap().value["next_id"],
        page["next_id"]
    );
    assert!(s.secretary(&choice(&q, 2)).is_err());
    let middle = requests::get(&s.db, field(&page, "next_id").unwrap()).unwrap();
    let prev = middle["paged_nav"]
        .as_array()
        .unwrap()
        .iter()
        .position(|v| v == 0)
        .unwrap();
    let back = s.secretary(&choice(&middle, prev + 1)).unwrap().value;
    assert_ne!(back["next_request"]["list_version"], q["list_version"]);
    assert_eq!(back["next_request"]["root_question_id"], q["id"]);
    let next = s
        .secretary(&choice(&back["next_request"], 8))
        .unwrap()
        .value;
    assert_eq!(count(&s.db, "personal_turns"), 1);
    let a = s
        .secretary(&choice(&next["next_request"], 1))
        .unwrap()
        .value;
    let step = acquire(&mut s, &a);
    let plan = advance(&mut s, &step);
    assert_eq!(
        plan["effect"]["people"][0]["runtime"]["binding"]["profile_id"],
        middle["office_options"][7]["value"]
    );
}

fn control(s: &Store, t: &Value, action: &str) -> Value {
    let mut view = json!({"peer":{"address":t["to"]},"session":t["session"]});
    activity::page(&s.db, &mut view).unwrap();
    let act = view["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["actions"].as_array().unwrap().contains(&json!(action)))
        .unwrap_or_else(|| panic!("{view}"));
    let mut req = json!({"action":"personal.control","request_id":mint_random_hex(12).unwrap(),"action_kind":action,
        "activity_ref":act["activity_ref"],"version":act["version"]});
    if action == "repreview" || action == "resume_draft" {
        req["draft_ref"] = act["draft_ref"].clone();
        req["draft_revision"] = act["draft_revision"].clone();
    }
    if action == "repreview" {
        req["card_ref"] = act["card_ref"].clone();
    }
    req
}

fn approve(s: &mut Store, q: &Value) -> Value {
    let req = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"decision":"approve",
        "presented_format":FORMAT,"review_id":q["review_id"]});
    let r = s.secretary(&req).unwrap().value;
    assert_eq!(r["state"], "executing", "{r}");
    json!({"action":"personal.perform","id":q["id"],"platform":env()})
}

#[test]
fn platform_seats_partial_issuance_repreview_reuses_verified_steps() {
    let (mut s, t, _) = setup();
    let q = create(&mut s, &t, 1, 1, false);
    let mut run = approve(&mut s, &q);
    let planned = s.secretary(&run).unwrap().value;
    let id = &planned["issue"]["id"];
    assert!(id.is_string(), "{planned}");
    let mut issue = run.clone();
    issue["phase"] = json!("issue");
    issue["issue_id"] = id.clone();
    issue["token_hash"] = json!(sha256_hex(&mint_random_hex(16).unwrap()));
    issue["credentials_path"] = json!("/unused");
    assert_eq!(s.secretary(&issue).unwrap().value["id"], *id);
    assert_eq!(count(&s.db, "chat_plan_steps"), 1);
    run["platform"]["installed"] = json!([]);
    let stale = s.secretary(&run).unwrap().value;
    assert_eq!(stale["state"], "obsolete", "{stale}");
    assert_eq!(stale["completed"][0]["request"], q["id"]);
    let audit = |s: &Store| {
        let copy = crate::storage::StorageGuard::test_inventory_copy(&s.db);
        let decision = copy["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["operation"] == q["operation_id"])
            .unwrap();
        let original = copy["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["request"] == q["id"])
            .unwrap();
        (
            decision["disposition"].clone(),
            original["accounted_by"].clone(),
        )
    };
    assert_eq!(audit(&s).0["status"], "reconcile");
    let repreview = control(&s, &t, "repreview");
    let r = s.secretary(&repreview).unwrap().value;
    assert_eq!(r["state"], "queued", "{r}");
    assert_eq!(
        r["control_id"],
        s.secretary(&repreview).unwrap().value["control_id"]
    );
    assert_eq!(count(&s.db, "personal_turns"), 2);
    let step = acquire(&mut s, &r["_resume"]);
    let fresh = advance(&mut s, &step);
    assert_eq!(fresh["operation_id"], q["operation_id"]);
    assert_eq!(fresh["kind"], "plan");
    assert_ne!(fresh["review_id"], q["review_id"]);
    assert_eq!(fresh["completed"][0]["request"], q["id"]);
    assert_eq!(audit(&s).0["status"], "reconcile");
    assert!(s.secretary(&run).is_err());
    assert_eq!(
        requests::get(&s.db, field(&q, "id").unwrap()).unwrap()["receipt"],
        stale
    );
    let mut again = approve(&mut s, &fresh);
    let confirm = s.secretary(&again).unwrap().value;
    assert_eq!(confirm["confirm"], *id, "{confirm}");
    again["confirmed"] = json!([id]);
    let done = s.secretary(&again).unwrap().value;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["completed"][0]["request"], q["id"]);
    assert_eq!(done["completed"][1]["request"], fresh["id"]);
    assert_eq!(count(&s.db, "chat_plan_steps"), 2);
    database::staffing::verify(&s.db, 60).unwrap();
    let (closed, replacement) = audit(&s);
    assert_eq!(closed["status"], "receipt_only", "{closed}");
    assert_eq!(replacement, fresh["id"]);
    assert_eq!(count(&s.db, "chat_plan_steps"), 2);
    // The replacement can no longer attest to the first step.
    s.db.execute(
        "UPDATE chat_requests SET receipt=json_remove(receipt,'$.completed[0]') WHERE id=?",
        [fresh["id"].as_str().unwrap()],
    )
    .unwrap();
    let (blocked, replacement) = audit(&s);
    assert_eq!(blocked["status"], "reconcile");
    assert!(replacement.is_null());
}

#[test]
fn platform_seats_stop_discovery_discards_late_reply() {
    let (mut s, t, _) = setup();
    let q = create(&mut s, &t, 1, 1, true);
    let i = q["office_options"]
        .as_array()
        .unwrap()
        .iter()
        .position(|o| o["choose_model"] == true)
        .unwrap();
    let answer = s.secretary(&choice(&q, i + 1)).unwrap().value;
    let initial = acquire(&mut s, &answer);
    let probing = s.secretary(&initial).unwrap().value;
    assert!(probing["probe"]["targets"].is_array(), "{probing}");
    assert!(s.secretary(&initial).is_err());
    let stop = control(&s, &t, "stop");
    assert_eq!(s.secretary(&stop).unwrap().value["state"], "stopping");
    let mut late = probing["reservation"].clone();
    late["action"] = json!("personal.platform.step");
    late["platform"] = env();
    late["platform"]["discovery"] = json!({"entries":[]});
    assert_eq!(s.secretary(&late).err().unwrap().code(), "cancelled");
    late["action"] = json!("personal.platform.block");
    late["reason"] = json!("cancelled");
    assert_eq!(s.secretary(&late).unwrap().value["reason"], "cancelled");
    assert_eq!(count(&s.db, "chat_requests"), 1);
    assert_eq!(count(&s.db, "personal_host_slots"), 0);
    let restart = control(&s, &t, "resume_draft");
    let queued = s.secretary(&restart).unwrap().value;
    assert_eq!(queued["_resume"]["request_id"], answer["resume_id"]);
    assert_eq!(queued["state"], "queued");
    let again = acquire(&mut s, &answer);
    assert_ne!(again["attempt"], initial["attempt"]);
    assert!(s.secretary(&late).is_err());
    assert!(s.secretary(&again).unwrap().value["probe"].is_object());
}

fn model_reply(s: &mut Store, step: &Value) -> Value {
    let batch = s.secretary(step).unwrap().value;
    let targets = batch["probe"]["targets"]
        .as_array()
        .unwrap_or_else(|| panic!("{batch}"));
    assert_eq!(targets.len(), 1);
    let target = &targets[0];
    let mut answer = batch["reservation"].clone();
    answer["action"] = json!("personal.platform.step");
    answer["platform"] = env();
    let models = (0..10).chain([7])
        .map(|i| json!({"selection":format!("fixture/live{i}"),"effort":{"kind":"parameter","levels":["low","high"]}}))
        .collect::<Vec<_>>();
    answer["platform"]["discovery"] = json!({"entries":[{"harness":target["harness"],"source_ref":target["source_ref"],
        "target_ref":target["target_ref"],"alias":target["alias"],"response":{"scope":"complete","models":models}}]});
    answer
}

#[test]
fn platform_seats_model_page_binds_current_seat_and_new_profile() {
    let (mut s, t, _) = setup();
    let q = create(&mut s, &t, 1, 1, true);
    let i = q["office_options"]
        .as_array()
        .unwrap()
        .iter()
        .position(|o| o["choose_model"] == true)
        .unwrap();
    let r = s.secretary(&choice(&q, i + 1)).unwrap().value;
    let step = acquire(&mut s, &r);
    let late = model_reply(&mut s, &step);
    recovery::recover_pending(&s.db).unwrap();
    recovery::tick(&s.db, now_ms()).unwrap();
    assert!(s.secretary(&late).is_err());
    let reserved = acquire(&mut s, &r);
    let result = model_reply(&mut s, &reserved);
    let first = advance(&mut s, &result);
    assert_eq!(first["field"], "model");
    assert_eq!(first["seat_ref"], q["seat_ref"]);
    let flip = s.secretary(&choice(&first, 8)).unwrap().value;
    let second = requests::get(&s.db, field(&flip, "next_id").unwrap()).unwrap();
    assert_ne!(second["list_version"], first["list_version"]);
    assert!(flip["next_request"].get("choice_options").is_none());
    let next = s.secretary(&choice(&second, 1)).unwrap().value;
    let effort = &next["next_request"];
    assert_eq!(effort["seat_ref"], q["seat_ref"]);
    assert_eq!(effort["staffing_people"][0]["role"], "member");
    assert_ne!(effort["list_version"], second["list_version"]);
    let back = s.secretary(&choice(effort, 4)).unwrap().value;
    let again = &back["next_request"];
    assert_eq!(again["choices"], second["choices"]);
    assert_eq!(again["paged_offset"], 7);
    assert_ne!(again["list_version"], second["list_version"]);
    assert!(s.secretary(&choice(effort, 3)).is_err());
    let next = s.secretary(&choice(again, 1)).unwrap().value;
    let a = s
        .secretary(&choice(&next["next_request"], 3))
        .unwrap()
        .value;
    let step = acquire(&mut s, &a);
    let answer = model_reply(&mut s, &step);
    let plan = advance(&mut s, &answer);
    let expected = &second["choice_options"][0]["selection"];
    assert_eq!(plan["effect"]["people"][0]["runtime"]["model"], *expected);
    assert_eq!(plan["effect"]["create_profiles"][0]["model"], *expected);
    assert_eq!(plan["effect"]["create_profiles"][0]["effort"], "high");
    assert_eq!(plan["effect"]["people"][0]["runtime"]["effort"], "high");
    let view = s
        .secretary(&json!({"action":"personal.request","id":plan["id"]}))
        .unwrap()
        .value;
    assert!(view["effect"]["create_profiles"][0].get("spec").is_none());
    assert_eq!(count(&s.db, "personal_turns"), 3);
    let run = approve(&mut s, &plan);
    let issue = s.secretary(&run).unwrap().value;
    assert!(issue["issue"].is_object(), "{issue}");
    assert_eq!(count(&s.db, "chat_plan_steps"), 1);
    assert_eq!(s.secretary(&run).unwrap().value["issue"], issue["issue"]);
    assert_eq!(count(&s.db, "chat_plan_steps"), 1);
}
