use super::*;
mod restored;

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
    let (s, _, _) = empty(path, true);
    finalize_team(path, s, "team_only", true)
}
fn finalize_team(path: &Path, mut s: Store, choice: &str, edit: bool) -> (Store, Value) {
    let q = offer(&mut s);
    let q = if edit {
        let next = s.secretary(&change(&q)).unwrap().value;
        let q = requests::get(&s.db, next["request"].as_str().unwrap()).unwrap();
        q
    } else {
        q
    };
    let mut consent = approve(&q);
    consent["execution"]["choice"] = json!(choice);
    assert_eq!(s.secretary(&consent).unwrap().value["state"], "executing");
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
    // Lose the process immediately after commit, before the advance.
    no_work(&s);
    if choice != "team_only" {
        drop(s);
        return (Store::open(path, 32, Default::default()).unwrap(), q);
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
fn arrangement_journal_first_appointment_only_fills_its_own_vacancy() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, turn, id) = empty(&path, true);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let mut other = create(&turn, &json!({"project_ref":uid}), 2);
    other["args"]["intent"] = json!("record");
    let other = s.secretary(&other).unwrap().value;
    let first = detail(&mut s, &id);
    let member = |a: &Value| {
        json!({"assignment_ref":a["assignment_ref"],"operation_id":a["operation_id"],
            "revision":a["revision"],"required":true,"deliverable":mint_random_hex(8).unwrap()})
    };
    let req = json!({"action":"personal.arrangement.save","assignment_ref":id,
        "operation_id":first["operation_id"],"revision":first["revision"],
        "request_id":mint_random_hex(16).unwrap(),"expected_revision":0,
        "purpose":mint_random_hex(8).unwrap(),"members":[member(&first),member(&other)]});
    let read = json!({"action":"personal.arrangement.get","assignment_ref":id,
        "operation_id":first["operation_id"],"revision":first["revision"]});
    let invoke = |s: &mut Store, input: &Value, enabled: bool| {
        let tx = s.db.transaction().unwrap();
        let who = crate::store::work::personal::peer(&tx, &Value::Null).unwrap();
        let view = assignment::arrangement(&tx, &who.address.identity, input, enabled).unwrap();
        tx.commit().unwrap();
        view
    };
    let initial = invoke(&mut s, &req, true);
    assert_eq!(initial["members"][0]["owner_status"], "unassigned");
    assert!(initial["members"][0]["owner"].is_null());
    let (mut s, card) = finalize_team(&path, s, "team_only", false);
    let verify = |view: &Value| {
        let members = &view["members"];
        assert_eq!(members[0]["owner_status"], "verified");
        assert_eq!(
            members[0]["owner"]["agent"],
            card["effect"]["target"]["leader"]
        );
        // Same board and current term, but no receipt for this other assignment.
        assert_eq!(members[1]["owner_status"], "stale");
        assert!(members[1]["owner"].is_null());
    };
    let before = s.db.total_changes();
    for input in [&read, &req] {
        let view = invoke(&mut s, input, false);
        assert_eq!(view["arrangement_revision"], 1);
        verify(&view);
    }
    assert_eq!(s.db.total_changes(), before);
    let mut second = req.clone();
    second["expected_revision"] = json!(1);
    second["request_id"] = json!(mint_random_hex(16).unwrap());
    verify(&invoke(&mut s, &second, true));
    // Changing the term invalidates even the original vacancy's receipt.
    s.db.execute(
        "UPDATE work_boards SET body=json_set(body,'$.appointments.'||?1,?2) WHERE project='delta'",
        params![
            card["effect"]["target"]["leader"].as_str(),
            mint_random_hex(16).unwrap()
        ],
    )
    .unwrap();
    let before = s.db.total_changes();
    for input in [&read, &req, &second] {
        let view = invoke(&mut s, input, false);
        assert_eq!(view["members"][0]["owner_status"], "stale");
        assert!(view["members"][0]["owner"].is_null());
    }
    assert_eq!(s.db.total_changes(), before);
    no_work(&s);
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

fn queue(s: &mut Store, phase: &str, t: &Value) -> Value {
    s.secretary(&json!({"action":"manager.queue","phase":phase,"ticket":t}))
        .unwrap()
        .value
}
fn authorize_goal(s: &mut Store, t: &Value) -> Result<Value> {
    Ok(s.secretary(&json!({"action":"manager.queue","phase":"tool","ticket":t,"actor":"8921","tool":"manager_submit",
        "args":{"operation_id":t["operation_id"],"assignee_ref":t["assignee_ref"],"recommendation":"needs_review"}}))?.value)
}
fn decision(s: &mut Store, q: &Value) -> Value {
    let id = &q["assignment_ref"];
    for _ in 0..2 {
        drain(s);
    }
    let d = detail(s, id);
    let jobs = queue(s, "pending", &Value::Null);
    assert_eq!(jobs.as_array().unwrap().len(), 1, "{jobs} {d}");
    assert_eq!(jobs[0]["operation_id"], d["operation_id"]);
    let info = queue(s, "inspect", &jobs[0]);
    let t = &info["ticket"];
    assert_eq!(t["assignment_ref"], *id);
    assert_eq!(t["agent"], q["effect"]["target"]["leader"]);
    assert_eq!(count(&s.db, "order_dispatch"), 0);
    queue(s, "send", t);
    t.clone()
}

#[test]
fn assignment_first_appointment_recovers_into_one_manager_decision_then_one_root() {
    for fresh in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("box");
        let initial = if fresh {
            projects::new_execution(&path)
        } else {
            empty(&path, true).0
        };
        let (mut s, q) = finalize_team(&path, initial, "execute", !fresh);
        let t = decision(&mut s, &q);
        authorize_goal(&mut s, &t).unwrap();
        drop(s);
        let mut s = Store::open(&path, 32, Default::default()).unwrap();
        s.secretary(&json!({"action":"recover_turns"})).unwrap();
        let done = queue(&mut s, "finish", &t);
        team_context(&mut s, &q, &done["update"]["goal"]);
        assert!(done["update"]["goal"].is_string(), "{done}");
        assert_eq!(queue(&mut s, "finish", &t)["replay"], true);
        drain(&mut s);
        let d = detail(&mut s, &q["assignment_ref"]);
        assert_eq!(d["state"], "issued", "{d}");
        assert_eq!(d["assigned_to"], t["agent"]);
        assert_eq!(d["claimed"], false);
        let mut turns = [json!({"request_id":q["turn"]})];
        assignment::handoffs(
            &s.db,
            field(&q["requester"], "identity").unwrap(),
            &mut turns,
        )
        .unwrap();
        assert_eq!(
            turns[0]["assignment_handoffs"][0]["order_id"],
            d["order_id"]
        );
        let uid = field(&d, "project_ref").unwrap();
        let project = field(&d, "project").unwrap();
        let access = |s: &mut Store, enabled: bool| {
            let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
            s.secretary(&json!({"action":"access","version":v,"project":project,"instance":uid,"enabled":enabled})).unwrap();
        };
        if !secretary::report_access(&s.db, project, uid).unwrap() {
            assert!(d["progress"].is_null());
            access(&mut s, true);
        }
        let read = |s: &Store| {
            let mut turns = [json!({"request_id":q["turn"]})];
            assignment::handoffs(
                &s.db,
                field(&q["requester"], "identity").unwrap(),
                &mut turns,
            )
            .unwrap();
            turns[0]["assignment_handoffs"][0]["progress"].clone()
        };
        let status = &read(&s);
        assert_eq!(status["phase"], "queued");
        assert_eq!(*status, detail(&mut s, &q["assignment_ref"])["progress"]);
        let link = json!({"instance":uid,"project":project,"order_id":d["order_id"],"version":status["version"]});
        let mail = crate::store::work::direct::check_reference(&s.db, "0", &link)
            .unwrap()
            .unwrap();
        assert_eq!(mail["progress"], *status);
        assert_eq!(status.as_object().unwrap().len(), 3);
        let mut stale = link;
        stale["version"] = json!(0);
        assert!(
            crate::store::work::direct::check_reference(&s.db, "0", &stale)
                .unwrap()
                .is_none()
        );

        access(&mut s, false);
        assert!(read(&s).is_null());
        assert_eq!(count(&s.db, "order_dispatch"), 1);
        assert_eq!(count(&s.db, "chat_requests"), 2);
        assert_eq!(count(&s.db, "work_runs"), 0);
        database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
        database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    }
}

#[test]
fn assignment_first_appointment_narrower_choices_cannot_reserve_after_restart() {
    for choice in ["team_only", "record", "defer"] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("box");
        let (mut s, q) = finalize_team(&path, empty(&path, true).0, choice, false);
        drain(&mut s);
        let d = detail(&mut s, &q["assignment_ref"]);
        assert_eq!(d["execution_choice"], choice, "{d}");
        assert_eq!(d["paused"], choice == "defer");
        if choice == "record" {
            assert_eq!(d["state"], "registered");
        }
        no_work(&s);
    }
}

#[test]
fn assignment_first_appointment_offline_notifies_once_before_dispatch() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, q) = finalize_team(&path, empty(&path, true).0, "execute", false);
    online(&mut s, false);
    drain(&mut s);
    let alerts = |s: &Store| list(&s.db, &json!({})).unwrap()["assignment_alerts"].clone();
    let first = alerts(&s);
    assert_eq!(first[0]["assignment_ref"], q["assignment_ref"], "{first}");
    assert_eq!(
        detail(&mut s, &q["assignment_ref"])["blocked"],
        "manager_offline"
    );
    s = restart(s, &path);
    assert_eq!(alerts(&s), first);
    assert_eq!(
        s.db.query_row(
            "SELECT count(*) FROM assignment_outbox WHERE kind='notify' AND receipt->>'inbox'=1",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    online(&mut s, true);
    drain(&mut s);
    assert_eq!(alerts(&s), json!([]));
    decision(&mut s, &q);
}

#[test]
fn assignment_first_appointment_fences_drift_before_and_after_manager_submit() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, q) = finalize_team(&path, empty(&path, true).0, "execute", false);
    let t = decision(&mut s, &q);
    let saved =
        s.db.query_row("SELECT constraints_json FROM dispatch_items", [], |r| {
            stored_json(r.get(0)?)
        })
        .unwrap();
    let leader = field(&t, "agent").unwrap();
    for sql in [
        "UPDATE work_boards SET body=json_set(body,'$.appointments.'||?1,'reappointed')",
        "UPDATE secretary_service SET policy=json_set(policy,'$.snapshots.delta',json_object('digest','fixture','write_paths',json_array('narrow'))) WHERE ?1 IS NOT NULL",
        "UPDATE person_profiles SET identity='replacement' WHERE agent=?1",
        "UPDATE chat_requests SET decision=json_set(decision,'$.execution.choice','team_only') WHERE body->>'manager_proposal'=1 AND ?1 IS NOT NULL",
        "UPDATE assignment_attempts SET revoked_ms=1 WHERE purpose='manager_plan' AND ?1 IS NOT NULL",
        "UPDATE secretary_service SET bindings='{}' WHERE ?1 IS NOT NULL",
        "UPDATE assignment_revisions SET goal='changed' WHERE ?1 IS NOT NULL"
    ]{
        let tx=s.db.transaction().unwrap();
        assert_eq!(tx.execute(sql,[leader]).unwrap(),1);
        assert!(assignment::issuance::validate(&tx,field(&t,"operation_id").unwrap(),&saved,false).is_err(),"{sql}");
        tx.rollback().unwrap();
    }
    authorize_goal(&mut s, &t).unwrap();
    s.db.execute(
        "UPDATE work_boards SET body=json_set(body,'$.appointments.'||?1,'reappointed')",
        [leader],
    )
    .unwrap();
    let _ = s.secretary(&json!({"action":"manager.queue","phase":"finish","ticket":t}));
    drain(&mut s);
    assert_eq!(count(&s.db, "order_dispatch"), 0);
    assert_eq!(count(&s.db, "dispatch_actions"), 1);
    assert_eq!(
        detail(&mut s, &q["assignment_ref"])["execution_change"],
        "appointment"
    );
}

fn supplement_card(s: &mut Store, t: &Value, q: &Value) -> Value {
    let id = &q["assignment_ref"];
    let found = s
        .secretary(&invoke(t, "assignment_read", &json!({"assignment_ref":id})))
        .unwrap()
        .value;
    assert_eq!(found["assignment"]["assignment_ref"], *id, "{found}");
    let mut edit = invoke(
        t,
        "assignment_revise",
        &json!({"item":1,"assignment_ref":id,
        "expected_revision":q["assignment_revision"],"changes":{"request_execution":true}}),
    );
    let mut bad = edit.clone();
    bad["args"]["changes"]["paused"] = json!(false);
    assert!(s.secretary(&bad).is_err());
    let card = s.secretary(&edit).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    let mut other = edit.clone();
    other["call_id"] = json!(mint_random_hex(12).unwrap());
    other["args"]["changes"] = json!({"paused":true});
    assert_eq!(
        s.secretary(&other).unwrap_err().code(),
        "assignment_item_changed"
    );
    edit["call_id"] = json!(mint_random_hex(12).unwrap());
    assert_eq!(
        s.secretary(&edit).unwrap().value["request"],
        card["request"]
    );
    let v = requests::get(&s.db, card["request"].as_str().unwrap()).unwrap();
    assert_eq!(v["effect"]["staffing_operation"], q["operation_id"]);
    assert_eq!(v["effect"]["leader"], q["effect"]["target"]["leader"]);
    json!({"action":"personal.decide","decision":"approve","id":v["id"],"review_id":v["review_id"],
         "revision":v["revision"],"presented_format":crate::secretary::SUPPLEMENT_REVIEW_FORMAT})
}

#[test]
fn assignment_supplement_only_approves_execution_on_the_original_operation() {
    for choice in ["team_only", "record", "defer"] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("box");
        let (s, first, _) = empty(&path, true);
        let (mut s, q) = finalize_team(&path, s, choice, false);
        let t = next(&mut s, &first, false);
        let req = supplement_card(&mut s, &t, &q);
        for key in ["presented_format", "review_id", "revision"] {
            let mut bad = req.clone();
            bad[key] = json!(mint_random_hex(8).unwrap());
            assert!(s.secretary(&bad).is_err());
        }
        no_work(&s);
        let ok = s.secretary(&req).unwrap().value;
        assert_eq!(ok["state"], "execution_authorized");
        let disposition = |s: &Store| {
            let audit = crate::storage::StorageGuard::test_inventory_copy(&s.db);
            let d = audit["decisions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["operation"] == ok["operation_id"])
                .unwrap();
            d["disposition"].clone()
        };
        assert_eq!(disposition(&s)["reason"], "approved_without_issuance");
        assert_eq!(s.secretary(&req).unwrap().value["replay"], true);
        let prior = requests::get(&s.db, q["id"].as_str().unwrap()).unwrap();
        assert_eq!(prior["decision"]["execution"]["choice"], choice);
        assert_eq!(
            detail(&mut s, &q["assignment_ref"])["execution_choice"],
            "execute"
        );
        drop(s);
        let mut s = Store::open(&path, 32, Default::default()).unwrap();
        let ticket = decision(&mut s, &q);
        assert_eq!(ticket["operation_id"], ok["operation_id"]);
        authorize_goal(&mut s, &ticket).unwrap();
        let order = queue(&mut s, "finish", &ticket)["update"]["goal"].clone();
        team_context(&mut s, &q, &order);
        drain(&mut s);
        assert_eq!(count(&s.db, "chat_plan_steps"), 5);
        assert_eq!(count(&s.db, "order_dispatch"), 1);
        assert_eq!(count(&s.db, "assignments"), 1);
        assert_eq!(count(&s.db, "assignment_revisions"), 1);
        assert_eq!(count(&s.db, "chat_requests"), 2);
        assert_eq!(disposition(&s)["reason"], "issued_root");
        s.db.execute(
            "UPDATE chat_requests SET receipt=json_set(receipt,'$.state','done') WHERE id=?",
            [req["id"].as_str().unwrap()],
        )
        .unwrap();
        assert_eq!(disposition(&s)["reason"], "appointment_mismatch");
    }
}

#[test]
fn assignment_supplement_loses_authority_on_drift_or_source_loss() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (s, first, _) = empty(&path, true);
    let (mut s, q) = finalize_team(&path, s, "team_only", false);
    let t = next(&mut s, &first, false);
    let req = supplement_card(&mut s, &t, &q);
    let leader = field(&q["effect"]["target"], "leader").unwrap();
    let change = "UPDATE work_boards SET body=json_set(body,'$.appointments.'||?1,?2)";
    let appointment:String=s.db.query_row("SELECT json_extract(body,'$.appointments.'||?1) FROM work_boards WHERE project='delta'",[leader],|r|r.get(0)).unwrap();
    s.db.execute(change, [leader, "new"]).unwrap();
    assert!(s.secretary(&req).is_err());
    no_work(&s);
    s.db.execute(change, [leader, &appointment]).unwrap();
    s.secretary(&req).unwrap();
    let ticket = decision(&mut s, &q);
    let saved =
        s.db.query_row("SELECT constraints_json FROM dispatch_items", [], |r| {
            stored_json(r.get(0)?)
        })
        .unwrap();
    assert_eq!(
        saved["appointment_consent"]["supplement"]["request"],
        req["id"]
    );
    for sql in [
        "UPDATE chat_requests SET decision=json_set(decision,'$.presented_format','obsolete') WHERE id=?1",
        "UPDATE chat_requests SET state='denied' WHERE id=?1",
        "UPDATE personal_turns SET body=json_set(body,'$.source','changed') WHERE request_id=(SELECT turn FROM chat_requests WHERE id=?1)",
        "UPDATE chat_calls SET result='{}' WHERE id=(SELECT call_id FROM chat_requests WHERE id=?1)",
        "UPDATE chat_requests SET body=json_set(body,'$.effect.draft_revision',911) WHERE id=?1",
    ]{
        let tx=s.db.transaction().unwrap();
        assert_eq!(tx.execute(sql,[req["id"].as_str().unwrap()]).unwrap(),1);
        assert!(assignment::issuance::validate(&tx,field(&ticket,"operation_id").unwrap(),&saved,false).is_err(),"{sql}");
        tx.rollback().unwrap();
    }
    authorize_goal(&mut s, &ticket).unwrap();
    s.db.execute(change, [leader, "another"]).unwrap();
    let _ = s.secretary(&json!({"action":"manager.queue","phase":"finish","ticket":ticket}));
    drain(&mut s);
    assert_eq!(count(&s.db, "order_dispatch"), 0);
}

fn team_context(s: &mut Store, q: &Value, order: &Value) {
    let id = order.as_str().unwrap();
    let uid = field(&q["effect"]["proposal"], "project_ref").unwrap();
    let leader = field(&q["effect"]["target"], "leader").unwrap();
    let people = q["effect"]["people"].as_array().unwrap();
    let seats = people
        .iter()
        .map(|p| json!({"agent":p["id"],"role":p["role"],"position":p["position"]}))
        .collect::<Vec<_>>();
    let brief = assignment::team::brief(&s.db, uid, id, leader).unwrap();
    assert_eq!(
        brief,
        Some(
            json!({"manager":q["effect"]["proposal"]["manager"],"manager_epoch":q["effect"]["proposal"]["manager_epoch"],
        "staffing_approved":true,"execution_authorized":true,"seats":seats})
        )
    );
    for (other_uid, other_order, other_owner) in [
        ("x", id, leader),
        (uid, "x", leader),
        (uid, id, people[1]["id"].as_str().unwrap()),
    ] {
        assert!(
            assignment::team::brief(&s.db, other_uid, other_order, other_owner)
                .unwrap()
                .is_none()
        );
    }
    for sql in [
        "UPDATE work_boards SET body=json_set(body,'$.appointments.'||?1,'reappointed')",
        "UPDATE chat_requests SET decision=json_set(decision,'$.execution.choice','invalid') WHERE body->>'manager_proposal'=1 AND state='done' AND ?1 IS NOT NULL",
        "UPDATE chat_requests SET body=json_set(body,'$.effect.people[1].position','wrong') WHERE body->>'manager_proposal'=1 AND state='done' AND ?1 IS NOT NULL",
        // A new project starts with a one-off creation receipt and no ACL.
        if q["effect"]["target"]["project"]=="delta" {
            "UPDATE secretary_service SET bindings='{}' WHERE ?1 IS NOT NULL"
        }else{
            "UPDATE assignment_attempts SET revoked_ms=1 WHERE purpose='manager_plan' AND ?1 IS NOT NULL"
        },
        "UPDATE chat_sessions SET session='other' WHERE ?1 IS NOT NULL",
        "UPDATE order_dispatch SET constraints_json=json_remove(constraints_json,'$.appointment_consent') WHERE ?1 IS NOT NULL"
    ]{
        let tx=s.db.transaction().unwrap();
        assert_eq!(tx.execute(sql,[leader]).unwrap(),1,"{sql}");
        assert!(assignment::team::brief(&tx,uid,id,leader).unwrap().is_none(),"{sql}");
        tx.rollback().unwrap();
    }
}
