use super::*;

fn restart(s: Store, path: &Path) -> Store {
    drop(s);
    let mut s = Store::open(path, 32, Default::default()).unwrap();
    drain(&mut s);
    no_work(&s);
    s
}

fn run(q: &Value) -> Value {
    json!({"action":"personal.perform","id":q["id"],"platform":env(),"confirmed":[]})
}

fn issue(s: &mut Store, request: &Value, person: &Value) {
    let stage = s.secretary(request).unwrap().value;
    assert_eq!(stage["issue"]["id"], person["id"], "{stage}");
    let mut cmd = request.clone();
    cmd["phase"] = json!("issue");
    cmd["issue_id"] = person["id"].clone();
    cmd["token_hash"] = json!(sha256_hex(&mint_random_hex(10).unwrap()));
    cmd["credentials_path"] = json!("/unused");
    let result = s.secretary(&cmd).unwrap().value;
    assert_eq!(result["id"], person["id"], "{result}");
    assert!(s.secretary(&cmd).is_err());
}

fn verify_contact(s: &mut Store, request: &mut Value, p: &Value) {
    let result = s.secretary(request).unwrap().value;
    assert_eq!(result["confirm"], p["id"], "{result}");
    request["confirmed"]
        .as_array_mut()
        .unwrap()
        .push(p["id"].clone());
}

fn hire(path: &Path) -> (Store, Value) {
    let (mut s, _, _) = empty(path, true);
    let q = offer(&mut s);
    let next = s.secretary(&change(&q)).unwrap().value;
    let q = requests::get(&s.db, next["request"].as_str().unwrap()).unwrap();
    assert_eq!(
        s.secretary(&approve(&q)).unwrap().value["state"],
        "executing"
    );
    let mut request = run(&q);
    let people = q["effect"]["people"].as_array().unwrap();
    for (i, p) in people.iter().enumerate() {
        issue(&mut s, &request, p);
        s = restart(s, path);
        let status = detail(&mut s, &q["assignment_ref"]);
        assert_eq!(status["blocked"], "staffing_active", "{status}");
        let rows = &status["staffing"]["profiles"];
        assert_eq!(rows[i]["profile"], "issued");
        if i > 0 {
            assert_eq!(rows[i - 1]["profile"], "confirmed");
        }
        request = run(&q);
        for contact in &people[..=i] {
            verify_contact(&mut s, &mut request, contact);
        }
    }
    let done = s.secretary(&request).unwrap().value;
    assert_eq!(done["state"], "done", "{done}");
    let facts = &done["result"]["appointments"];
    assert_eq!(facts["leader"]["id"], people[0]["id"]);
    for (i, p) in people.iter().enumerate() {
        assert_eq!(facts["seats"][i]["identity"], p["reference"]);
        assert_eq!(facts["seats"][i]["profile"], p["runtime"]["binding"]);
        assert!(facts["seats"][i]["appointment"].is_string());
    }
    s = restart(s, path);
    let after = detail(&mut s, &q["assignment_ref"]);
    let public = &after["staffing"]["appointments"];
    assert_eq!(public["leader"], facts["leader"]["id"]);
    for (i, seat) in people.iter().enumerate() {
        assert_eq!(public["seats"][i]["id"], seat["id"]);
        assert!(public["seats"][i]["identity"].is_null());
        assert!(public["seats"][i]["appointment"].is_null());
    }
    assert_eq!(after["needs_appointment"], true);
    assert_eq!(after["blocked"], "execution_required", "{after}");
    assert_eq!(s.secretary(&run(&q)).unwrap().value, done);
    assert_eq!(count(&s.db, "chat_plan_steps"), 5);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    no_work(&s);
    (s, q)
}

#[test]
fn assignment_seat_receipts_confirm_again_after_each_restart() {
    let tmp = tempfile::tempdir().unwrap();
    hire(&tmp.path().join("box"));
}

#[test]
fn assignment_seat_receipts_do_not_depend_on_headcount_or_board_version() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut s, q) = hire(&tmp.path().join("box"));
    let member = q["effect"]["people"][1]["id"].as_str().unwrap();
    let id = &q["assignment_ref"];
    s.db.execute(
        "UPDATE work_boards SET body=json_set(body,'$.version',body->>'version'+1)",
        [],
    )
    .unwrap();
    assert_eq!(detail(&mut s, id)["blocked"], "execution_required");
    for sql in [
        "UPDATE work_boards SET body=json_set(body,'$.appointments.'||?1,'another')",
        "UPDATE work_boards SET body=json_set(body,'$.leader',?1)",
        "UPDATE work_boards SET body=json_set(body,'$.seats.'||?1||'.revision',2)",
        "UPDATE person_profiles SET identity='replacement' WHERE agent=?1",
        "UPDATE chat_plan_steps SET body=json_remove(body,'$.appointments') WHERE step='team' AND ?1 IS NOT NULL",
        "DELETE FROM chat_plan_steps WHERE step LIKE 'confirmed:%' AND body->>'id'=?1",
        "UPDATE staffing_drafts SET phase='editing' WHERE phase='applied' AND ?1 IS NOT NULL"
    ] {
        let tx=s.db.transaction().unwrap();
        assert_eq!(tx.execute(sql,[member]).unwrap(),1);
        let reply=crate::store::work::assignment::page(&tx,q["requester"]["identity"].as_str().unwrap(),&json!({"assignment_ref":id})).unwrap();
        assert_eq!(reply["assignment"]["blocked"],"reconcile","{sql} {reply}");
        tx.rollback().unwrap();
    }
    no_work(&s);
}

#[test]
fn assignment_seat_receipts_missing_creation_never_reissue_or_skip() {
    let (mut s, _, id) = empty(Path::new(":memory:"), true);
    let q = offer(&mut s);
    s.secretary(&approve(&q)).unwrap();
    let request = run(&q);
    issue(&mut s, &request, &q["effect"]["people"][0]);
    s.db.execute(
        "DELETE FROM chat_plan_steps WHERE request=?",
        [q["id"].as_str().unwrap()],
    )
    .unwrap();
    assert_eq!(detail(&mut s, &id)["blocked"], "reconcile");
    if let Ok(reply) = s.secretary(&request) {
        assert!(reply.value["issue"].is_null() && reply.value["confirm"].is_null());
    }
    drain(&mut s);
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    no_work(&s);
}

#[test]
fn assignment_seat_receipts_revised_roster_retains_only_previous_unissued_hires() {
    let (mut s, t, id) = empty(Path::new(":memory:"), true);
    let q = offer(&mut s);
    let shown = detail(&mut s, &id)["proposal_seats"].clone();
    assert_eq!(shown[0]["name"], q["effect"]["people"][0]["name"]);
    assert!(shown[0]["reference"].is_null());
    let t = revise(&mut s, &t, &id, 1, false);
    assert!(s.secretary(&approve(&q)).is_err());
    drain(&mut s);
    let job = s
        .secretary(&json!({"action":"assignment.runtime","phase":"claim","platform":env()}))
        .unwrap()
        .value;
    let prior = &job["context"]["staffing"]["previous_seats"];
    assert_eq!(*prior, shown);
    let ticket = &job["ticket"];
    let mut req = json!({"action":"assignment.runtime","phase":"submit","ticket":ticket,"version":job["version"],"actor":ticket["manager"],
        "platform":env(),"args":{"assignment_ref":id,"revision":2,"decision":"propose","seats":[
        {"previous_seat_ref":prior[0]["seat_ref"],"role":"leader","title":prior[0]["title"],"profile_id":"other","revision":1},
        {"previous_seat_ref":prior[1]["seat_ref"],"role":"member","title":prior[1]["title"],"profile_id":"trial","revision":1},
        {"role":"member","title":mint_random_hex(8).unwrap(),"profile_id":"other","revision":1}]}});
    starts(&mut s, &job);
    for bad in [
        prior[1]["seat_ref"].clone(),
        json!(mint_random_hex(16).unwrap()),
    ] {
        req["args"]["seats"][0]["previous_seat_ref"] = bad;
        assert!(s.secretary(&req).is_err());
    }
    req["args"]["seats"][0]["previous_seat_ref"] = prior[0]["seat_ref"].clone();
    let proposal = s.secretary(&req).unwrap().value;
    call(&mut s, "host_exit", &job).unwrap();
    let card = requests::get(&s.db, field(&proposal["proposal"], "request").unwrap()).unwrap();
    assert_eq!(card["turn"], t["request_id"]);
    assert_ne!(card["draft_ref"], q["draft_ref"]);
    assert_ne!(card["operation_id"], q["operation_id"]);
    let seats = &card["effect"]["people"];
    assert_eq!(seats.as_array().unwrap().len(), 3);
    for i in 0..2 {
        for k in ["id", "reference", "name", "seat_ref", "role"] {
            assert_eq!(seats[i][k], q["effect"]["people"][i][k], "{k}");
        }
    }
    assert_eq!(seats[0]["runtime"]["binding"]["profile_id"], "other");
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    no_work(&s);
}
