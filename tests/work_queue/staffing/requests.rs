use super::*;

fn goal(s: &mut Store, p: &str, scope: &str) -> Value {
    write(
        s,
        p,
        json!({"action":"create","scope":scope,"outcome":"Verify lockout","acceptance":"all tests"}),
    )
}
fn team() -> (Fixture, Store, Value, Value) {
    let (f, mut s, _) = setup();
    automatic(&mut s, "team");
    for id in ["4", "5"] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: format!("Candidate {id}"),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
    }
    let root = goal(&mut s, "team", "login");
    let b = user(&mut s, "team", json!({"action":"list"}));
    let q = json!({"action":"staffing","project":"team","expected_instance":b["instance"],"step":"list"});
    (f, s, q, root)
}
fn need(n: usize) -> Value {
    json!({"action":"staffing.request","role":"tester","count":n,"reason":"Cover two platforms","priority":"high"})
}
fn fill(id: &Value, agent: &str) -> Value {
    json!({"kind":"team","need_id":id,"add":[{"agent":agent,"harness":"pi"}]})
}
fn needs(s: &mut Store, q: &Value) -> Vec<Value> {
    staff(s, q.clone()).unwrap()["needs"]
        .as_array()
        .unwrap()
        .clone()
}
fn messages(f: &Fixture, event: &str) -> i64 {
    f.db().query_row("SELECT count(*) FROM secretary_messages WHERE kind='staffing' AND json_extract(body,'$.event')=?",[event],|r|r.get(0)).unwrap()
}

#[test]
fn partial_staffing_restarts_and_releases_only_the_named_wait() {
    let (f, mut s, q, root) = team();
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order_id"], root["id"]);
    let result = complete(&mut s, &run, need(2));
    assert_eq!(result["state"], "READY", "{result}");
    let open = needs(&mut s, &q).remove(0);
    let id = &open["id"];
    assert_eq!(open["requested_by"], "1");
    assert_eq!(open["goal"], root["id"]);
    assert_eq!(open["instance"], q["expected_instance"]);
    assert_eq!(open["remaining"], 2);
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(messages(&f, "requested"), 1);
    write(&mut s, "team", json!({"action":"hold","id":root["id"]}));
    let first = approve(&mut s, &q, fill(id, "3"), "first");
    let receipt = staff(&mut s, first.clone()).unwrap();
    assert_eq!(receipt["need"]["remaining"], 1);
    drop(s);
    let mut s = f.open();
    assert_eq!(staff(&mut s, first).unwrap(), receipt);
    assert_eq!(needs(&mut s, &q)[0]["remaining"], 1);
    assert!(internal(&mut s, W::Next).is_null());
    let second = approve(&mut s, &q, fill(id, "4"), "second");
    let done = staff(&mut s, second.clone()).unwrap();
    assert_eq!(done["need"]["state"], "filled");
    assert_eq!(done["need"]["remaining"], 0);
    assert_eq!(done, staff(&mut s, second).unwrap());
    assert_eq!(messages(&f, "filled"), 1);
    let b = user(&mut s, "team", json!({"action":"list"}));
    assert_eq!(b["orders"][0]["blockers"], json!(["manual"]));
    assert_eq!(b["seats"].as_object().unwrap().len(), 4);
    assert!(internal(&mut s, W::Next).is_null());
    write(&mut s, "team", json!({"action":"release","id":root["id"]}));
    let wake = internal(&mut s, W::Next);
    assert_eq!(wake["order_id"], root["id"]);
    assert_eq!(wake["order"]["staffing_result"]["state"], "filled");
    assert_eq!(wake["order"]["staffing_result"]["added"], json!(["3", "4"]));
}

#[test]
fn stale_decision_after_another_run_is_never_an_automatic_join() {
    let (_f, mut s, q, _) = team();
    let run = internal(&mut s, W::Next);
    complete(&mut s, &run, need(1));
    let id = needs(&mut s, &q)[0]["id"].clone();
    let reviewed = approve(&mut s, &q, fill(&id, "3"), "old");
    let other = goal(&mut s, "team", "independent");
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order_id"], other["id"]);
    assert!(staff(&mut s, reviewed.clone()).is_err());
    let mut pending = q.clone();
    pending["step"] = json!("preview");
    pending["plan"] = fill(&id, "3");
    let wait = staff(&mut s, pending.clone()).unwrap();
    assert_eq!(wait["status"], "closing");
    assert!(wait["review_id"].is_null());
    assert_eq!(needs(&mut s, &q)[0]["remaining"], 1);
    complete(
        &mut s,
        &run,
        json!({"action":"submit","evidence":"independent done"}),
    );
    assert!(staff(&mut s, reviewed).is_err());
    automatic(&mut s, "other");
    write(
        &mut s,
        "other",
        json!({"action":"join","agent":"3","harness":"pi"}),
    );
    write(&mut s, "other", json!({"action":"leader","agent":"3"}));
    goal(&mut s, "other", "other");
    assert_eq!(internal(&mut s, W::Next)["owner"], "3");
    assert!(staff(&mut s, pending).is_err());
    assert!(user(&mut s, "team", json!({"action":"list"}))["seats"]["3"].is_null());
    assert_eq!(needs(&mut s, &q)[0]["remaining"], 1);
}

#[test]
fn decline_resumes_for_replanning_once_without_repeated_reminders() {
    let (f, mut s, q, _) = team();
    let run = internal(&mut s, W::Next);
    complete(&mut s, &run, need(1));
    let need_id = needs(&mut s, &q)[0]["id"].clone();
    let refuse = approve(
        &mut s,
        &q,
        json!({"kind":"decline","need_id":need_id}),
        "decline",
    );
    let result = staff(&mut s, refuse.clone()).unwrap();
    assert_eq!(staff(&mut s, refuse).unwrap(), result);
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order"]["staffing_result"]["state"], "declined");
    let mut repeat = need(2);
    repeat["reason"] = json!("Trying to repeat the request");
    assert_eq!(complete(&mut s, &run, repeat)["state"], "WAITING");
    assert_eq!(messages(&f, "requested"), 1);
    assert_eq!(messages(&f, "declined"), 1);
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn member_cannot_apply_and_leader_cannot_lock_an_unrelated_goal() {
    let (f, mut s, q, _) = team();
    let run = internal(&mut s, W::Next);
    complete(
        &mut s,
        &run,
        json!({"action":"wait","note":"delegated","actions":[
        {"action":"create","owner":"2","scope":"a","outcome":"work","acceptance":"test"}]}),
    );
    let task = internal(&mut s, W::Next);
    assert_eq!(task["owner"], "2");
    assert_eq!(complete(&mut s, &task, need(1))["state"], "FAILED");
    let run = internal(&mut s, W::Next);
    let unrelated = goal(&mut s, "team", "unrelated");
    let mut forged = need(1);
    forged["affected"] = json!([unrelated["id"]]);
    assert_eq!(complete(&mut s, &run, forged)["state"], "FAILED");
    assert!(needs(&mut s, &q).is_empty());
    assert_eq!(messages(&f, "requested"), 0);
}

#[test]
fn revision_invalidates_approved_additions_and_retains_the_original_seats() {
    let (_f, mut s, q, root) = team();
    let run = internal(&mut s, W::Next);
    complete(&mut s, &run, need(1));
    let id = needs(&mut s, &q)[0]["id"].clone();
    let prior = approve(&mut s, &q, fill(&id, "3"), "reviewed");
    write(
        &mut s,
        "team",
        json!({"action":"revise","id":root["id"],"outcome":"Different goal","acceptance":"v2"}),
    );
    assert!(staff(&mut s, prior).is_err());
    assert!(needs(&mut s, &q).is_empty());
    let b = user(&mut s, "team", json!({"action":"list"}));
    assert_eq!(b["seats"].as_object().unwrap().len(), 2);
    assert_eq!(b["orders"][0]["state"], "READY");
}

#[test]
fn filling_the_gap_keeps_meeting_hold_approval_and_child_dependencies() {
    let (_f, mut s, q, root) = team();
    let leader = internal(&mut s, W::Next);
    complete(
        &mut s,
        &leader,
        json!({"action":"wait","note":"await child","actions":[
        {"action":"create","owner":"2","scope":"a","outcome":"work","acceptance":"test","ref":"a"},
        {"action":"create","owner":"2","scope":"b","outcome":"pending","acceptance":"test","approval":true,"depends_on":["a"]}]}),
    );
    let worker = internal(&mut s, W::Next);
    assert_eq!(worker["owner"], "2");
    complete(
        &mut s,
        &worker,
        json!({"action":"submit","evidence":"test result"}),
    );
    let leader = internal(&mut s, W::Next);
    assert_eq!(leader["order_id"], root["id"]);
    let b = user(&mut s, "team", json!({"action":"list"}));
    let child = &b["orders"][2]["id"];
    let mut spec = json!({"action":"meeting.preview","expected_instance":b["instance"],"goal":root["id"],
        "question":"How long?","topic":"Timeout","impact":"Changes tests","options":["10 minutes","30 minutes"]});
    let review = user(&mut s, "team", spec.clone());
    spec["action"] = json!("meeting.open");
    spec["preview"] = review["preview"].clone();
    let meeting = write(&mut s, "team", spec);
    let mut r = need(1);
    r["affected"] = json!([child]);
    let result = complete(&mut s, &leader, r);
    assert_eq!(result["state"], "READY", "{result}");
    let requests = needs(&mut s, &q);
    assert_eq!(
        requests.len(),
        1,
        "meeting hold must retain the staffing request"
    );
    let id = requests[0]["id"].clone();
    write(&mut s, "team", json!({"action":"hold","id":root["id"]}));
    let before = user(&mut s, "team", json!({"action":"list"}));
    let apply = approve(&mut s, &q, fill(&id, "3"), "add");
    let done = staff(&mut s, apply).unwrap();
    assert_eq!(done["need"]["state"], "filled");
    let after = user(&mut s, "team", json!({"action":"list"}));
    for i in [0, 2] {
        let mut previous = before["orders"][i]["blockers"].as_array().unwrap().clone();
        let staffing = json!(format!("staffing:{}", id.as_str().unwrap()));
        assert!(previous.contains(&staffing));
        previous.retain(|block| block != &staffing);
        assert_eq!(after["orders"][i]["blockers"], json!(previous));
    }
    assert_eq!(
        after["orders"][0]["meeting_waits"],
        json!([meeting["meeting_id"]])
    );
    assert_eq!(after["orders"][0]["hold"], true);
    assert_eq!(after["orders"][2]["approval"], true);
    assert_eq!(
        after["orders"][2]["depends_on"],
        json!([worker["order_id"]])
    );
}

#[test]
fn partial_join_lost_before_fulfilment_is_discounted_and_receipt_failure_rolls_back() {
    let (f, mut s, q, _) = team();
    let run = internal(&mut s, W::Next);
    complete(&mut s, &run, need(2));
    let id = needs(&mut s, &q)[0]["id"].clone();
    let first = approve(&mut s, &q, fill(&id, "3"), "add-three");
    staff(&mut s, first).unwrap();
    let prior = approve(&mut s, &q, fill(&id, "4"), "stale");
    write(&mut s, "team", json!({"action":"leave","agent":"3"}));
    assert!(staff(&mut s, prior).is_err());
    assert_eq!(needs(&mut s, &q)[0]["remaining"], 2);
    let both = approve(
        &mut s,
        &q,
        json!({"kind":"team","need_id":id,"add":[
        {"agent":"4","harness":"pi"},{"agent":"5","harness":"pi"}]}),
        "retry",
    );
    f.db().execute_batch("CREATE TRIGGER stop_join BEFORE INSERT ON staffing_steps BEGIN SELECT RAISE(ABORT,'fault'); END").unwrap();
    assert!(staff(&mut s, both.clone()).is_err());
    assert_eq!(messages(&f, "filled"), 0);
    assert_eq!(needs(&mut s, &q)[0]["remaining"], 2);
    assert_eq!(
        user(&mut s, "team", json!({"action":"list"}))["seats"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    f.db().execute_batch("DROP TRIGGER stop_join").unwrap();
    let done = staff(&mut s, both.clone()).unwrap();
    assert_eq!(done, staff(&mut s, both).unwrap());
    assert_eq!(done["need"]["added"], json!(["4", "5"]));
    assert_eq!(messages(&f, "filled"), 1);
}

#[test]
fn attaching_or_declining_a_staffing_wait_preserves_an_inflight_snapshot_delivery() {
    // Model the capture worker committing a stopped, unchanged workspace.
    // Both admission and Finish use the real snapshot order/version checks.
    fn captured(f: &Fixture, s: &mut Store, job: &Value, mut reply: Value) -> Value {
        let db = f.db();
        let run = job["run"].as_str().unwrap();
        let input = job["snapshot"]["input"].as_str().unwrap();
        reply["snapshot_id"] = json!(input);
        reply["_changed_paths"] = json!([]);
        assert_eq!(db.execute("UPDATE snapshot_runs SET phase='captured',output=? WHERE run=? AND phase='claimed'",params![input,run]).unwrap(),1);
        assert_eq!(
            db.execute(
                "UPDATE work_runs SET result=? WHERE id=? AND result IS NULL",
                params![reply.to_string(), run]
            )
            .unwrap(),
            1
        );
        internal(s, W::Finish { run: run.into() })
    }
    for decline in [true, false] {
        let (f, mut s, _) = setup();
        snapshot_project(&f, &mut s, "snap");
        write(
            &mut s,
            "snap",
            json!({"action":"join","agent":"3","harness":"pi"}),
        );
        goal(&mut s, "snap", "auth");
        let lead = internal(&mut s, W::Next);
        let r = captured(
            &f,
            &mut s,
            &lead,
            json!({"action":"wait","note":"parallel","actions":[
            {"action":"create","owner":"2","outcome":"first","scope":"A","acceptance":"report"},
            {"action":"create","owner":"3","outcome":"second","scope":"B","acceptance":"report"}]}),
        );
        assert_eq!(r["state"], "WAITING", "{r}");
        let done = internal(&mut s, W::Next);
        let inflight = internal(&mut s, W::Next);
        let submit = json!({"action":"submit","evidence":"verified"});
        let r = captured(&f, &mut s, &done, submit.clone());
        assert_eq!(r["state"], "SUBMITTED", "{r}");
        let review = internal(&mut s, W::Next);
        assert_eq!(review["owner"], "1");
        let mut ask = need(1);
        ask["affected"] = json!([inflight["order_id"]]);
        let r = captured(&f, &mut s, &review, ask);
        assert_eq!(r["state"], "READY", "{r}");
        let b = user(&mut s, "snap", json!({"action":"list"}));
        let q = json!({"action":"staffing","step":"list","project":"snap","expected_instance":b["instance"]});
        let id = needs(&mut s, &q)[0]["id"].clone();
        if decline {
            let req = approve(
                &mut s,
                &q,
                json!({"kind":"decline","need_id":id}),
                "early-decline",
            );
            staff(&mut s, req).unwrap();
        }
        let r = captured(&f, &mut s, &inflight, submit);
        assert_eq!(r["state"], "SUBMITTED", "early decline={decline} {r}");
        assert_eq!(needs(&mut s, &q).is_empty(), decline);
    }
}

#[test]
fn overview_counts_a_staffing_need_once_and_opening_it_does_not_assign_anyone() {
    let (_f, mut s, q, root) = team();
    let job = internal(&mut s, W::Next);
    complete(&mut s, &job, need(2));
    let id = needs(&mut s, &q)[0]["id"].clone();
    let item = overview::overview(
        &mut s,
        json!({"view":"order","project":"team","instance":q["expected_instance"],"order_id":root["id"]}),
    );
    assert_eq!(item["order"]["staffing"], json!([id]));
    assert_eq!(item["order"]["next"], "staffing");
    let pending = overview::overview(
        &mut s,
        json!({"view":"decisions","project":"team","instance":q["expected_instance"]}),
    );
    assert_eq!(pending["items"].as_array().unwrap().len(), 1);
    assert_eq!(pending["items"][0]["id"], id);
    assert_eq!(needs(&mut s, &q)[0]["remaining"], 2);
}

#[test]
fn a_staffing_draft_links_only_an_explicit_need_and_previews_the_remaining_wait() {
    let (f, mut s, q, root) = team();
    let run = internal(&mut s, W::Next);
    complete(&mut s, &run, need(1));
    let open = needs(&mut s, &q).remove(0);
    let draft = |shortage: bool, key: &str| {
        json!({"action":"draft","project":"team","expected_instance":q["expected_instance"],
        "step":"edit","request_id":key,"text":"opaque","intent":{"count":1,"shortage":shortage}})
    };
    let normal = staff(&mut s, draft(false, "normal")).unwrap();
    assert_eq!(normal["status"], "review");
    assert!(normal["preview"]["need"].is_null());
    let mut cancel = json!({"action":"draft","project":"team","expected_instance":q["expected_instance"],"step":"cancel","request_id":"cancel"});
    cancel["draft_id"] = normal["draft_id"].clone();
    cancel["revision"] = normal["revision"].clone();
    staff(&mut s, cancel).unwrap();
    let d = staff(&mut s, draft(true, "fill")).unwrap();
    assert_eq!(d["preview"]["need"]["id"], open["id"]);
    assert_eq!(d["preview"]["remaining_after"], 0);
    assert_eq!(d["may_start"], true);
    assert_eq!(needs(&mut s, &q), [open]);
    let confirm = json!({"action":"draft","project":"team","expected_instance":q["expected_instance"],
        "step":"apply","request_id":"fill-one","draft_id":d["draft_id"],"revision":d["revision"],"review_id":d["review_id"]});
    let result = staff(&mut s, confirm.clone()).unwrap();
    assert_eq!(result["receipt"]["need"]["state"], "filled");
    assert_eq!(result, staff(&mut s, confirm).unwrap());
    assert_eq!(messages(&f, "filled"), 1);
    assert!(needs(&mut s, &q).is_empty());
    assert_eq!(internal(&mut s, W::Next)["order_id"], root["id"]);
}

#[test]
fn reworked_goal_can_request_staffing_only_from_the_current_run() {
    let (f, mut s, q, root) = team();
    let v1 = internal(&mut s, W::Next);
    let receipt = complete(
        &mut s,
        &v1,
        json!({"action":"submit","evidence":"tested original"}),
    );
    assert_eq!(receipt["state"], "SUBMITTED");
    write(
        &mut s,
        "team",
        json!({"action":"rework","id":root["id"],"note":"need another test"}),
    );
    let next = internal(&mut s, W::Next);
    assert_ne!(next["run"], v1["run"]);
    let stage = |run: &Value| {
        ControlCommand::Work(W::Stage {
            run: run["run"].as_str().unwrap().into(),
            result: need(1),
        })
    };
    assert_eq!(
        s.execute_control(stage(&v1)).unwrap_err().code(),
        "stale_run"
    );
    assert!(needs(&mut s, &q).is_empty());
    s.execute_control(stage(&next)).unwrap();
    drop(s);
    let mut s = f.open();
    let finish = || W::Finish {
        run: next["run"].as_str().unwrap().into(),
    };
    let done = internal(&mut s, finish());
    assert_eq!(done["state"], "READY", "{done}");
    assert!(s.execute_control(ControlCommand::Work(finish())).is_err());
    assert_eq!(messages(&f, "requested"), 1);
    let open = needs(&mut s, &q);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["goal"], root["id"]);
    assert_eq!(open[0]["role"], "tester");
    assert_eq!(
        f.db()
            .query_row(
                "SELECT result->>'evidence' FROM work_runs WHERE id=? AND ended_ms IS NOT NULL",
                [v1["run"].as_str().unwrap()],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "tested original"
    );
    assert!(internal(&mut s, W::Next).is_null());
}
