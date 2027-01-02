use super::*;

fn env() -> Value {
    json!({"installed":["pi"],"sources":[]})
}
fn offer(s: &mut Store) -> Value {
    for id in ["trial", "other"] {
        models::write_model(&s.db,&json!({"action":"create","request_id":mint_random_hex(8).unwrap(),"profile_id":id,"name":id,"version":models::version(&s.db).unwrap(),"harness":"pi","model":format!("fixture/{id}")})).unwrap();
    }
    drain(s);
    let job = s
        .secretary(&json!({"action":"assignment.runtime","phase":"claim","platform":env()}))
        .unwrap()
        .value;
    assert_eq!(
        job["context"]["staffing"]["profiles"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "{job}"
    );
    let t = &job["ticket"];
    let mut req = json!({"action":"assignment.runtime","phase":"submit","ticket":t,"version":job["version"],"actor":t["manager"],
        "platform":env(),"args":{"assignment_ref":t["assignment_ref"],"revision":t["revision"],"decision":"propose",
        "seats":[{"role":"leader","title":mint_random_hex(8).unwrap(),"profile_id":"trial","revision":1},
            {"role":"member","title":mint_random_hex(8).unwrap(),"profile_id":"trial","revision":1,"alternatives":[{"profile_id":"other","revision":1}]}]}});
    assert!(s.secretary(&req).is_err());
    starts(s, &job);
    req["actor"] = json!("8922");
    assert!(s.secretary(&req).is_err());
    req["actor"] = t["manager"].clone();
    let mut legacy = req.clone();
    legacy["args"].as_object_mut().unwrap().remove("seats");
    legacy["args"]["decision"] = json!("accept");
    assert!(s.secretary(&legacy).is_err());
    let mut invalid = req.clone();
    invalid["args"]["seats"][1]["revision"] = json!(2);
    assert!(s.secretary(&invalid).is_err());
    assert_eq!(
        s.db.query_row(
            "SELECT count(*) FROM chat_requests WHERE body->>'manager_proposal'=1",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let result = s.secretary(&req).unwrap().value;
    assert!(s.secretary(&req).is_err());
    call(s, "host_exit", &job).unwrap();
    drain(s);
    assert_eq!(
        detail(s, &t["assignment_ref"])["blocked"],
        "pending_approval"
    );
    let id = result["proposal"]["request"].as_str().unwrap();
    requests::get(&s.db, id).unwrap()
}

fn approve(q: &Value) -> Value {
    use crate::secretary::staffing_protocol::{appointment_decision, ExecutionChoice};
    let mut approval = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"review_id":q["review_id"],"decision":"approve",
        "presented_format":q["format"],"draft_ref":q["draft_ref"],"draft_revision":q["draft_revision"],
        "assignment_ref":q["assignment_ref"],"assignment_revision":q["assignment_revision"],
        "proposal_revision":q["effect"]["proposal"]["proposal_revision"],
        "approved_seats":[q["effect"]["people"][0]["seat_ref"],q["effect"]["people"][1]["seat_ref"]]});
    if q["effect"]["proposal"].get("execution").is_some() {
        approval["execution"] = appointment_decision(q, ExecutionChoice::TeamOnly).unwrap();
    }
    approval
}

#[test]
fn assignment_proposal_detached_from_finished_turn_checks_every_binding() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, t, _) = empty(&path, true);
    finish(&s.db,&json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(10).unwrap()})).unwrap();
    let q = offer(&mut s);
    let ok = approve(&q);
    let matters = s
        .secretary(&json!({"action":"personal.matters","lane":"decision"}))
        .unwrap()
        .value;
    assert_eq!(
        matters["items"][0]["pending"][0]["id"], q["id"],
        "{matters}"
    );
    assert_eq!(matters["items"][0]["pending"][0]["revision"], q["revision"]);
    assert_eq!(matters["items"][0]["assignment_ref"], q["assignment_ref"]);
    assert_ne!(matters["items"][0]["operation_id"], q["operation_id"]);
    for key in [
        "assignment_ref",
        "assignment_revision",
        "proposal_revision",
        "draft_ref",
        "draft_revision",
        "review_id",
        "presented_format",
        "approved_seats",
    ] {
        let mut bad = ok.clone();
        bad.as_object_mut().unwrap().remove(key);
        assert!(s.secretary(&bad).is_err(), "{key}");
    }
    let mut bad = ok.clone();
    bad["approved_seats"].as_array_mut().unwrap().pop();
    assert!(s.secretary(&bad).is_err());
    assert_eq!(s.secretary(&ok).unwrap().value["state"], "executing");
    assert_eq!(s.secretary(&ok).unwrap().value["replay"], true);
    no_work(&s);
}

fn change(q: &Value) -> Value {
    let mut c = approve(q);
    c.as_object_mut().unwrap().remove("approved_seats");
    c.as_object_mut().unwrap().remove("execution");
    c["decision"] = json!("edit");
    c["seat_platform"] = env();
    c["seat_choice"] =
        json!({"seat_ref":q["effect"]["people"][1]["seat_ref"],"profile_id":"other","revision":1});
    c
}
#[test]
fn assignment_proposal_offered_substitution_preserves_other_seats_and_requires_fresh_review() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, t, id) = empty(&path, true);
    let q = offer(&mut s);
    let swap = change(&q);
    let mut bad = swap.clone();
    bad["seat_choice"]["seat_ref"] = q["effect"]["people"][0]["seat_ref"].clone();
    assert!(s.secretary(&bad).is_err());
    bad = swap.clone();
    bad["text"] = json!(mint_random_hex(7).unwrap());
    assert!(s.secretary(&bad).is_err());
    let next = s.secretary(&swap).unwrap().value;
    assert_eq!(next["state"], "superseded");
    assert_eq!(s.secretary(&swap).unwrap().value["replay"], true);
    assert!(s.secretary(&approve(&q)).is_err());
    let v = requests::get(&s.db, next["request"].as_str().unwrap()).unwrap();
    assert_eq!(v["draft_revision"], 2);
    assert_eq!(v["draft_ref"], q["draft_ref"]);
    assert_eq!(v["operation_id"], q["operation_id"]);
    assert_eq!(v["effect"]["people"][0], q["effect"]["people"][0]);
    assert_eq!(
        v["effect"]["people"][1]["seat_ref"],
        q["effect"]["people"][1]["seat_ref"]
    );
    assert_eq!(
        v["effect"]["people"][1]["runtime"]["binding"]["profile_id"],
        "other"
    );
    assert_ne!(v["review_id"], q["review_id"]);
    drain(&mut s);
    assert_eq!(detail(&mut s, &id)["blocked"], "pending_approval");
    revise(&mut s, &t, &id, 1, false);
    assert!(s.secretary(&approve(&v)).is_err());
    let job = claim(&mut s);
    assert_eq!(job["ticket"]["revision"], 2);
    no_work(&s);
}
#[test]
fn assignment_proposal_home_rechecks_the_approval_before_cleanup() {
    for changed in ["manager", "revocation", "generation", "project"] {
        let (mut s, _, _) = empty(Path::new(":memory:"), true);
        let card = offer(&mut s);
        let page = |s: &mut Store| {
            s.secretary(&json!({"action":"personal.matters"}))
                .unwrap()
                .value
        };
        let original = page(&mut s);
        assert_eq!(original["items"][0]["pending"][0]["id"], card["id"]);
        match changed {
            "manager"=>{ director::replace_appointment(&s.db,None,&json!({})).unwrap(); },
            "revocation"=>assert_eq!(s.db.execute("UPDATE assignment_attempts SET revoked_ms=? WHERE purpose='manager_plan'",[now_ms()]).unwrap(),1),
            "generation"=>assert_eq!(s.db.execute("UPDATE assignment_plans SET attempt_id=NULL,node_id=NULL,
                valid_until_ms=NULL,lease_epoch=lease_epoch+1,generation=generation+1 WHERE purpose='manager_plan'",[]).unwrap(),1),
            _=>assert_eq!(s.db.execute("UPDATE projects SET status='paused' WHERE name=?",[card["effect"]["proposal"]["project"].as_str()]).unwrap(),1),
        }
        let fresh = page(&mut s);
        let row = &fresh["items"][0];
        assert_eq!(row["pending"], json!([]), "{changed} {fresh}");
        assert!(!row["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("open_request")));
        if changed == "generation" {
            assert_eq!(row["reason"], "approval_unavailable", "{fresh}");
            assert_eq!(fresh["counts"]["decision"], 0, "{changed} {fresh}");
        }
        assert!(s.secretary(&approve(&card)).is_err());
        assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    }
}

#[test]
fn assignment_proposal_edit_requires_live_mandate_even_before_cleanup() {
    for office in [true, false] {
        let (mut s, _, _) = empty(Path::new(":memory:"), true);
        let q = offer(&mut s);
        let tx = s.db.transaction().unwrap();
        if office {
            director::replace_appointment(&tx, None, &json!({})).unwrap();
        } else {
            tx.execute(
                "UPDATE assignment_attempts SET revoked_ms=? WHERE purpose='manager_plan'",
                [now_ms()],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        assert!(s.secretary(&change(&q)).is_err());
        assert!(s.secretary(&approve(&q)).is_err());
        assert_eq!(count(&s.db, "staffing_drafts"), 1);
        assert_eq!(count(&s.db, "chat_requests"), 1);
        assert_eq!(count(&s.db, "chat_plan_steps"), 0);
        no_work(&s);
    }
}

#[test]
fn assignment_proposal_closed_reviews_survive_restart_and_do_not_resume() {
    for action in ["deny", "cancel", "expire"] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("box");
        let (mut s, _, id) = empty(&path, true);
        let q = offer(&mut s);
        if action == "expire" {
            s.db.execute("UPDATE chat_requests SET expires_ms=0", [])
                .unwrap();
            requests::expire(&s.db).unwrap();
        } else {
            let req = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"decision":action});
            s.secretary(&req).unwrap();
            assert_eq!(s.secretary(&req).unwrap().value["replay"], true);
        }
        drop(s);
        let mut s = Store::open(&path, 32, Default::default()).unwrap();
        assert!(s.secretary(&approve(&q)).is_err());
        drain(&mut s);
        assert_eq!(detail(&mut s, &id)["blocked"], "staffing_stopped");
        assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
        assert_eq!(count(&s.db, "personal_turns"), 1);
        no_work(&s);
    }
}

#[test]
fn assignment_proposal_rechecks_office_and_issued_scope_before_each_effect() {
    let (mut s, _, _) = empty(Path::new(":memory:"), true);
    let q = offer(&mut s);
    assert_eq!(
        s.secretary(&approve(&q)).unwrap().value["state"],
        "executing"
    );
    let run = json!({"action":"personal.perform","id":q["id"],"platform":env(),"confirmed":[]});
    let stage = s.secretary(&run).unwrap().value;
    assert_eq!(
        stage["issue"]["id"], q["effect"]["people"][0]["id"],
        "{stage}"
    );
    let mut issue = run.clone();
    issue["phase"] = json!("issue");
    issue["issue_id"] = q["effect"]["people"][0]["id"].clone();
    issue["token_hash"] = json!(sha256_hex(&mint_random_hex(10).unwrap()));
    issue["credentials_path"] = json!("/unused");
    let tx = s.db.transaction().unwrap();
    director::replace_appointment(&tx, None, &json!({})).unwrap();
    tx.commit().unwrap();
    if let Ok(out) = s.secretary(&issue) {
        assert_eq!(out.value["state"], "obsolete", "{}", out.value);
    }
    assert_eq!(count(&s.db, "chat_plan_steps"), 0);
    no_work(&s);
}

mod receipts;

#[test]
fn assignment_proposal_consent_is_separate_exact_and_atomic() {
    for choice in ["execute", "record", "defer", "team_only"] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("box");
        let (mut s, _, _) = empty(&path, true);
        let q = offer(&mut s);
        let mut request = approve(&q);
        assert_eq!(request["execution"]["choice"], "team_only");
        request["execution"]["choice"] = json!(choice);
        for k in [
            "choice",
            "format",
            "operation_id",
            "staffing_operation",
            "review_id",
            "leader_seat",
        ] {
            let mut bad = request.clone();
            bad["execution"][k] = json!(mint_random_hex(8).unwrap());
            assert!(s.secretary(&bad).is_err(), "{k}");
        }
        let mut bad = request.clone();
        bad["execution"]["limits"] = json!({});
        assert!(s.secretary(&bad).is_err());
        bad.as_object_mut().unwrap().remove("execution");
        assert!(s.secretary(&bad).is_err());
        let mut answer = request.clone();
        answer["decision"] = json!("answer");
        assert!(s.secretary(&answer).is_err());
        let deferred = json!({"action":"personal.decide","decision":"defer","id":q["id"],"revision":q["revision"]});
        assert_eq!(s.secretary(&deferred).unwrap().value["state"], "deferred");
        let id = q["id"].as_str().unwrap();
        s.db.execute_batch("CREATE TEMP TRIGGER fail_after_decision BEFORE INSERT ON assignment_outbox
            WHEN EXISTS (SELECT 1 FROM chat_requests WHERE state='executing' AND decision->>'$.execution.choice' IS NOT NULL)
            BEGIN SELECT RAISE(ABORT,'atomic_decision'); END;").unwrap();
        let error = s.secretary(&request).err().unwrap();
        assert!(error.to_string().contains("atomic_decision"), "{error:?}");
        let saved = requests::get(&s.db, id).unwrap();
        assert_eq!(saved["state"], "deferred");
        assert!(saved["decision"].is_null());
        s.db.execute_batch("DROP TRIGGER fail_after_decision")
            .unwrap();
        assert_eq!(s.secretary(&request).unwrap().value["state"], "executing");
        let mut other = Store::open(&path, 32, Default::default()).unwrap();
        let mut competing = request.clone();
        competing["execution"]["choice"] = json!(if choice == "execute" {
            "team_only"
        } else {
            "execute"
        });
        assert!(other.secretary(&competing).is_err());
        assert_eq!(other.secretary(&request).unwrap().value["replay"], true);
        assert_eq!(
            requests::get(&s.db, id).unwrap()["decision"]["execution"],
            request["execution"]
        );
        drain(&mut s);
        no_work(&s);
    }
}

#[test]
fn assignment_first_appointment_turn_queued_before_upgrade_has_no_consent_control() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let mut s = configured(&path, true, false);
    let key = mint_random_hex(8).unwrap();
    let mut input = message(&s.db, &key);
    input["text"] = json!(mint_random_hex(8).unwrap());
    input["dispatch_protocol"] = json!(2);
    s.secretary(&input).unwrap();
    s.db.execute("UPDATE personal_turns SET body=json_remove(body,'$.appointment_consent_format') WHERE request_id=?",[&key]).unwrap();
    let t = launch(&s.db, &key).unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.secretary(&create(&t, &json!({"project_ref":uid}), 1))
        .unwrap();
    let q = offer(&mut s);
    assert!(q["effect"]["proposal"].get("execution").is_none());
    let mut fake = approve(&q);
    fake["execution"] = json!({"choice":"execute"});
    assert!(s.secretary(&fake).is_err());
    assert_eq!(
        s.secretary(&approve(&q)).unwrap().value["state"],
        "executing"
    );
    no_work(&s);
}

#[test]
fn assignment_first_appointment_competing_choices_commit_exactly_one() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, _, _) = empty(&path, true);
    let q = offer(&mut s);
    let mut other = Store::open(&path, 32, Default::default()).unwrap();
    let start = std::sync::Barrier::new(2);
    let mut execute = approve(&q);
    execute["execution"]["choice"] = json!("execute");
    let team = approve(&q);
    let winner = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            start.wait();
            s.secretary(&execute).is_ok()
        });
        start.wait();
        let second = other.secretary(&team).is_ok();
        assert_ne!(first.join().unwrap(), second);
        second
    });
    let saved = requests::get(&s.db, field(&q, "id").unwrap()).unwrap();
    assert_eq!(
        saved["decision"]["execution"],
        (if winner { &team } else { &execute })["execution"]
    );
    no_work(&s);
}
