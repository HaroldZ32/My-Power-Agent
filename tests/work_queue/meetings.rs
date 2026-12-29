//! Exercise the same mailbox actor used by the scheduler and the signed
//! conversation. The fixture holds no credentials or native workspace.
use super::*;
#[path = "meetings/autonomy.rs"]
mod autonomy;

fn board(s: &mut Store) -> Value {
    user(s, "a", json!({"action":"list"}))
}
fn setup(count: u32) -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    for id in 3..=count {
        let agent = id.to_string();
        if id > 3 {
            spawn(&mut s, &agent);
        }
        write(
            &mut s,
            "a",
            json!({"action":"join","agent":agent,"harness":"codex"}),
        );
    }
    let goal = write(
        &mut s,
        "a",
        json!({"action":"create","scope":"login","outcome":"Lock after five failures",
        "acceptance":"Test crossed devices and release time","input_baseline":"contract-v1"}),
    );
    let b = board(&mut s);
    let preview = json!({"action":"meeting.preview","expected_instance":b["instance"],"goal":goal["id"],
        "kind":"reserved","question":"Lock for how long?","topic":"Five failed attempts","impact":"Changes two acceptance cases",
        "options":["10 minutes","30 minutes"]});
    (f, s, preview)
}
fn spawn(s: &mut Store, agent: &str) {
    s.execute_control(ControlCommand::SpawnAgent {
        id: agent.into(),
        name: agent.into(),
        token_hash: sha256_hex(agent),
        credentials_path: "/unused".into(),
    })
    .unwrap();
}
fn rejected(s: &mut Store, request: Value) {
    assert!(
        s.execute_control(ControlCommand::Work(W::User {
            project: "a".into(),
            request: request.clone()
        }))
        .is_err(),
        "{request}"
    );
}
fn prepare(s: &mut Store, spec: &Value) -> Value {
    let p = user(s, "a", spec.clone());
    let mut open = spec.clone();
    open["action"] = json!("meeting.open");
    open["version"] = p["version"].clone();
    open["preview"] = p["preview"].clone();
    open["request_id"] = json!(mint_random_hex(10).unwrap());
    open
}
fn open(s: &mut Store, spec: &Value) -> Value {
    let r = prepare(s, spec);
    user(s, "a", r)
}
fn command(m: &Value, mut r: Value) -> Value {
    r["expected_instance"] = m["instance"].clone();
    r["meeting_id"] = m["meeting_id"].clone();
    r["meeting_revision"] = m["revision"].clone();
    r["request_id"] = json!(mint_random_hex(10).unwrap());
    if matches!(
        r["action"].as_str(),
        Some("meeting.speak" | "meeting.decide" | "meeting.amend")
    ) {
        r["question_id"] = m["question"]["question_id"].clone();
        r["revision"] = m["question"]["revision"].clone();
    }
    r
}
fn op(s: &mut Store, m: &Value, r: Value) -> Value {
    user(s, "a", command(m, r))
}
fn get(s: &mut Store, m: &Value) -> Value {
    op(s, m, json!({"action":"meeting.get"}))
}
fn step(s: &mut Store, stage: &str) -> Value {
    let job = internal(s, W::Next);
    assert_eq!(job["meeting"]["stage"], stage, "{job}");
    assert!(
        job.get("snapshot").is_none()
            && job.get("hub").is_none()
            && job.get("memory_key").is_none()
            && job.get("knowledge").is_none()
    );
    job
}
fn opinion(agent: &Value) -> Value {
    json!({"action":"opinion","position":if *agent=="1"{"A"}else{"B"},"fact":"Five since the last success",
        "basis":"Counter is global","assumption":"Same account across devices","question":"Do we count simultaneous requests?",
        "impact":"Changes the concurrency test"})
}
fn collect_round(s: &mut Store, n: usize) {
    for stage in ["ready", "opinion"] {
        let mut done = std::collections::BTreeSet::new();
        for _ in 0..n {
            let job = step(s, stage);
            assert!(done.insert(job["owner"].as_str().unwrap().to_owned()));
            let result = if stage == "ready" {
                json!({"action":"ready"})
            } else {
                opinion(&job["owner"])
            };
            let receipt = complete(s, &job, result);
            assert_eq!(receipt["state"], "recorded", "{receipt}");
        }
    }
}
fn conclusion(job: &Value) -> Value {
    let m = &job["meeting"];
    let source = &m["question"]["decision"]["source"];
    let mut refs = vec![m["opinions"][0]["seq"].clone()];
    if source.is_number() {
        refs.push(source.clone());
    }
    json!({"action":"conclude","kind":"technical","conclusion":"Use atomic per-account counts",
        "conditions":"Use a monotonic deadline","basis":"Concurrent failures must be counted exactly once",
        "sources":refs,"decision_source":source,"dissent":"A is cheaper to operate"})
}

#[test]
fn meeting_prerequisite_obeys_explicit_choice_and_only_clear_opening_instructions() {
    let (_f, mut s, _) = setup(2);
    for (outcome, choice, expected) in [
        ("不用先开会，直接做", None, false),
        ("记录里写了先开会", None, false),
        ("Do not meet first", None, false),
        ("Meet firstly", None, false),
        ("先开会吗？", None, false),
        ("先开会，再做", Some(false), false),
        ("先开会，再做", None, true),
        ("test", Some(true), true),
    ] {
        let mut r = goal();
        r["outcome"] = json!(outcome);
        r["scope"] = json!("先开会");
        r["acceptance"] = json!("documentation includes meet first");
        if let Some(choice) = choice {
            r["meeting_first"] = json!(choice);
        }
        write(&mut s, "a", r);
        let b = board(&mut s);
        let row = b["orders"].as_array().unwrap().last().unwrap();
        assert_eq!(row["meeting_first"] == true, expected, "{outcome}");
    }
}

#[test]
fn meeting_prerequisite_can_be_removed_but_an_open_discussion_still_blocks_work() {
    let (_f, mut s, spec) = setup(2);
    let mut req = json!({"action":"revise","id":spec["goal"],"outcome":"work","acceptance":"works",
        "meeting_first":true});
    write(&mut s, "a", req.clone());
    assert_eq!(board(&mut s)["orders"][0]["meeting_first"], true);
    write(
        &mut s,
        "a",
        json!({"action":"revise","id":spec["goal"],"outcome":"clarified wording","acceptance":"works"}),
    );
    assert_eq!(board(&mut s)["orders"][0]["meeting_first"], true);
    req["meeting_first"] = json!(false);
    write(&mut s, "a", req.clone());
    assert_ne!(board(&mut s)["orders"][0]["meeting_first"], true);
    let m = open(&mut s, &spec);
    write(&mut s, "a", req);
    let b = board(&mut s);
    assert_eq!(b["orders"][0]["state"], "LOCKED");
    assert!(b["orders"][0]["meeting_waits"]
        .as_array()
        .unwrap()
        .contains(&m["meeting_id"]));
}

#[test]
fn meeting_prerequisite_is_rejected_before_resident_creation_and_legacy_holds_can_be_released() {
    let f = Fixture::new();
    let mut s = f.open();
    let mut req = goal();
    req["meeting_first"] = json!(true);
    req["version"] = json!(0);
    req["request_id"] = json!("unsupported");
    let err = s
        .execute_control(ControlCommand::Work(W::User {
            project: "demo".into(),
            request: req,
        }))
        .unwrap_err();
    assert_eq!(err.code(), "meeting_requires_on_demand");
    assert_eq!(user(&mut s, "demo", json!({"action":"list"}))["version"], 0);
    let mut r = goal();
    r["outcome"] = json!("不用先开会");
    let g = write(&mut s, "demo", r.clone());
    f.db().execute("UPDATE work_boards SET body=json_set(body,'$.orders[0].meeting_first',json('true')) WHERE project='demo'", []).unwrap();
    r["action"] = json!("revise");
    r["id"] = g["id"].clone();
    r["meeting_first"] = json!(false);
    write(&mut s, "demo", r);
    let b = user(&mut s, "demo", json!({"action":"list"}));
    assert_ne!(b["orders"][0]["meeting_first"], true);
    assert_eq!(b["orders"][0]["state"], "READY");
}

#[test]
fn leader_meets_first_one_slot_three_people_gated_exchange_and_versioned_minutes() {
    let (f, mut s, spec) = setup(3);
    let mut r = goal();
    r["action"] = json!("revise");
    r["id"] = spec["goal"].clone();
    r["outcome"] = json!("先开会，再处理跨设备登录");
    r["meeting_decision"] = json!(true);
    write(&mut s, "a", r);
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order"]["meeting_first"], true);
    let bad = complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"skipping meeting","actions":[
        {"action":"create","owner":"2","outcome":"implement","scope":"login","acceptance":"works"}]}),
    );
    assert_eq!(bad["error"], "meeting_required");
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
    write(&mut s, "a", json!({"action":"retry","id":spec["goal"]}));
    let job = internal(&mut s, W::Next);
    let mut spec = spec;
    spec.as_object_mut().unwrap().remove("expected_instance");
    spec["action"] = json!("meeting.open");
    let receipt = complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"confer","actions":[spec]}),
    );
    assert_eq!(receipt["state"], "READY");
    let b = board(&mut s);
    assert_eq!(b["orders"][0]["state"], "LOCKED");
    let list = user(
        &mut s,
        "a",
        json!({"action":"meeting.list","expected_instance":b["instance"]}),
    );
    let m = &list["items"][0];
    assert_eq!(m["participants"], 3);
    assert!(m["question"]["invitation"].is_number());
    assert!(s
        .execute(
            "1",
            &json!({"op":"meeting_create","meeting_id":m["meeting_id"],"participants":["1","2"]})
        )
        .is_err());
    assert!(s
        .execute(
            "1",
            &json!({"op":"meeting_get","meeting_id":m["meeting_id"]})
        )
        .is_err());
    collect_round(&mut s, 3);
    let review = step(&mut s, "review");
    let draft = &review["meeting"]["draft"];
    assert_eq!(draft["needs_verification"], true);
    assert_eq!(draft["alternatives"].as_array().unwrap().len(), 2);
    assert_eq!(draft["sources"].as_array().unwrap().len(), 3);
    let receipt = complete(&mut s, &review, conclusion(&review));
    assert_eq!(receipt["phase"], "WAITING_USER");
    assert!(internal(&mut s, W::Next).is_null());
    let decision = op(&mut s, m, json!({"action":"meeting.decide","choice":"B"}));
    let next = step(&mut s, "review");
    assert_ne!(review["order_id"], next["order_id"]);
    assert_eq!(next["meeting"]["question"]["decision"], decision);
    let receipt = complete(&mut s, &next, conclusion(&next));
    assert_eq!(receipt["phase"], "CLOSED");
    let draft = op(&mut s, m, json!({"action":"meeting.minutes","revision":1}));
    let final_copy = op(&mut s, m, json!({"action":"meeting.minutes"}));
    assert_eq!(draft["kind"], "draft");
    assert_eq!(final_copy["revision"], 2);
    assert_eq!(final_copy["question"]["decision"], decision);
    assert_eq!(final_copy["review"]["sources"][1], decision["source"]);
    for (query, found) in [
        ("Five Failed", true),
        ("跨设备登录", true),
        ("Lock after five", false),
        ("Counter is global", true),
        ("monotonic", true),
        ("never recorded", false),
        ("%_not_a_wildcard", false),
    ] {
        let result = user(
            &mut s,
            "a",
            json!({"action":"meeting.list","expected_instance":b["instance"],"search":query}),
        );
        assert_eq!(
            !result["items"].as_array().unwrap().is_empty(),
            found,
            "{query}"
        );
        if found {
            let row = &result["items"][0];
            assert_eq!(row["goal_outcome"], "先开会，再处理跨设备登录");
            assert_eq!(row["roster"].as_array().unwrap().len(), 3);
            assert!(row.get("draft").is_none());
            if query == "monotonic" {
                assert_eq!(row["matched_minutes"], 2);
            }
        }
    }
    rejected(
        &mut s,
        json!({"action":"meeting.list","expected_instance":b["instance"],"search":"x".repeat(257)}),
    );
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order_id"], spec["goal"]);
    assert!(job["order"]["meeting_first"].is_null());
    assert_eq!(job["order"]["decisions"][0]["selection"], "30 minutes");
    assert!(!job.to_string().contains("Counter is global"));
    let count = |sql| f.db().query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(
        count("SELECT count(*) FROM meeting_events WHERE kind='invitation'"),
        1
    );
    assert_eq!(
        count("SELECT count(*) FROM meeting_runs WHERE receipt IS NULL"),
        0
    );
    assert_eq!(count("SELECT count(*) FROM meeting_runs"), 8);
    assert_eq!(
        count("SELECT count(*) FROM meeting_events WHERE kind='archived'"),
        1
    );
}

#[test]
fn frozen_preview_retries_stale_and_impersonated_replies_are_not_votes() {
    let (_f, mut s, spec) = setup(3);
    let mut req = prepare(&mut s, &spec);
    req["participants"] = json!(["1", "2"]);
    rejected(&mut s, req);
    let req = prepare(&mut s, &spec);
    let m = user(&mut s, "a", req.clone());
    assert_eq!(user(&mut s, "a", req.clone()), m);
    let mut forged = req;
    forged["topic"] = json!("new");
    rejected(&mut s, forged);
    rejected(
        &mut s,
        command(&m, json!({"action":"meeting.ready","agent":"1"})),
    );
    let mut jobs = vec![];
    for _ in 0..3 {
        jobs.push(step(&mut s, "ready"));
    }
    assert!(internal(&mut s, W::Next).is_null());
    for job in &jobs[..2] {
        let reply = if job == &jobs[0] {
            opinion(&job["owner"])
        } else {
            json!({"action":"ready","agent":"3"})
        };
        let r = complete(&mut s, job, reply);
        assert_eq!(r["state"], "failed");
    }
    let ok = complete(&mut s, &jobs[2], json!({"action":"ready"}));
    let run = jobs[2]["run"].as_str().unwrap().to_owned();
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"ready"}),
        },
    );
    assert_eq!(internal(&mut s, W::Finish { run: run.clone() }), ok);
    assert!(s
        .execute_control(ControlCommand::Work(W::Stage {
            run,
            result: opinion(&json!("1"))
        }))
        .is_err());
    assert!(internal(&mut s, W::Next).is_null());
    for job in &jobs[..2] {
        let current = get(&mut s, &m);
        assert_eq!(current["opinions"], 0);
        op(
            &mut s,
            &current,
            json!({"action":"meeting.retry","run":job["run"]}),
        );
        let retry = step(&mut s, "ready");
        assert_eq!(retry["owner"], job["owner"]);
        assert_eq!(retry["order_id"], job["order_id"]);
        assert_ne!(retry["run"], job["run"]);
        complete(&mut s, &retry, json!({"action":"ready"}));
    }
    let job = step(&mut s, "opinion");
    assert!(s
        .execute_control(ControlCommand::Work(W::Knowledge {
            run: job["run"].as_str().unwrap().into(),
            actor: job["owner"].as_str().unwrap().into(),
            request: json!({"op":"project_kb_search","query":"login"})
        }))
        .is_err());
    let r = complete(&mut s, &job, opinion(&job["owner"]));
    assert_eq!(r["state"], "recorded");
    assert_eq!(get(&mut s, &m)["opinions"], 1);
    assert!(s
        .execute_control(ControlCommand::Work(W::WorkMemory {
            project: "a".into(),
            instance: m["instance"].as_str().unwrap().into(),
            agent: job["owner"].as_str().unwrap().into(),
            runs: vec![(
                job["run"].as_str().unwrap().into(),
                job["order_id"].as_str().unwrap().into()
            )]
        }))
        .is_err());
}

#[test]
fn staged_recovery_is_idempotent_releases_the_seat_and_promotes_exactly_one_runtime() {
    let (f, mut s, spec) = setup(3);
    let m = open(&mut s, &spec);
    let staged = step(&mut s, "ready");
    let interrupted = step(&mut s, "ready");
    f.db()
        .execute(
            "UPDATE run_environments SET host=json_object('sent_ms',1) WHERE run=?",
            [interrupted["run"].as_str().unwrap()],
        )
        .unwrap();
    let pending = write(
        &mut s,
        "a",
        json!({"action":"runtime.set","agent":staged["owner"],"harness":"pi",
        "model":"fixture/bench","expected_instance":m["instance"]}),
    );
    assert_eq!(pending["after_run"], staged["run"]);
    let run = staged["run"].as_str().unwrap().to_owned();
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"ready"}),
        },
    );
    drop(s);
    let mut s = f.open();
    for _ in 0..2 {
        assert_eq!(internal(&mut s, W::Recover), json!([]));
        let b = board(&mut s);
        assert_eq!(b["active_runs"], json!([]));
        assert_eq!(
            b["seats"][staged["owner"].as_str().unwrap()]["harness"],
            "pi"
        );
        assert!(b["pending_after"].is_null());
        assert_eq!(
            internal(&mut s, W::Finish { run: run.clone() })["state"],
            "recorded"
        );
        let current = get(&mut s, &m);
        assert_eq!(current["ready"], 1);
        assert!(current.get("calls").is_none());
        assert_eq!(
            f.db()
                .query_row("SELECT count(*) FROM meeting_runs", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert!(current["cells"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["failed"] == interrupted["run"]));
    }
    let last = step(&mut s, "ready");
    complete(&mut s, &last, json!({"action":"ready"}));
    assert!(internal(&mut s, W::Next).is_null());
    let c = get(&mut s, &m);
    rejected(
        &mut s,
        command(
            &c,
            json!({"action":"meeting.retry","run":interrupted["run"]}),
        ),
    );
    op(
        &mut s,
        &c,
        json!({"action":"meeting.retry","run":interrupted["run"],"no_effect":true,"note":"Disconnected before recording attendance"}),
    );
    let retry = step(&mut s, "ready");
    assert_eq!(retry["owner"], interrupted["owner"]);
    complete(&mut s, &retry, json!({"action":"ready"}));
    let mut switched = 0;
    for _ in 0..3 {
        let job = step(&mut s, "opinion");
        if job["owner"] == staged["owner"] {
            switched += 1;
            assert_eq!(job["seat"]["model"], "fixture/bench");
        }
        let r = complete(&mut s, &job, opinion(&job["owner"]));
        assert_eq!(r["state"], "recorded");
    }
    assert_eq!(switched, 1);
    let events = op(&mut s, &m, json!({"action":"meeting.events"}));
    for (kind, n) in [
        ("ready", 3),
        ("failed", 1),
        ("summary", 1),
        ("invitation", 1),
    ] {
        assert_eq!(
            events["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == kind)
                .count(),
            n
        );
    }
}

#[test]
fn roster_larger_than_pool_does_not_reserve_slots_and_rotates_across_projects() {
    let (_f, mut s, spec) = setup(19);
    let m = open(&mut s, &spec);
    automatic(&mut s, "b");
    let other = write(&mut s, "b", goal());
    let mut wave = vec![];
    for _ in 0..16 {
        let job = step(&mut s, "ready");
        wave.push(job);
    }
    assert_eq!(get(&mut s, &m)["active"].as_array().unwrap().len(), 16);
    for job in &wave {
        complete(&mut s, job, json!({"action":"ready"}));
    }
    let mut delivered = false;
    for _ in 0..4 {
        let job = internal(&mut s, W::Next);
        if job["project"] == "b" {
            assert!(!delivered);
            assert_eq!(job["order_id"], other["id"]);
            complete(
                &mut s,
                &job,
                json!({"action":"submit","evidence":"independent"}),
            );
            delivered = true;
        } else {
            assert_eq!(job["meeting"]["stage"], "ready");
            complete(&mut s, &job, json!({"action":"ready"}));
        }
    }
    assert!(delivered);
    assert_eq!(get(&mut s, &m)["ready"], 19);
    for _ in 0..19 {
        let job = step(&mut s, "opinion");
        complete(&mut s, &job, opinion(&job["owner"]));
    }
    let current = get(&mut s, &m);
    assert_eq!(current["opinions"], 19);
    assert_eq!(current["active"], json!([]));
    assert_eq!(current["phase"], "REVIEW");
}

#[test]
fn v10_meeting_cancellation_does_not_apply_a_plan_received_during_the_hold() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let root = write(
        &mut s,
        "a",
        json!({"action":"create","outcome":"Repair login","work_kind":"change",
            "planning":true,"dispatch_intent":"execute"}),
    );
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order"]["planning"], true);
    let original = board(&mut s);
    let meeting = open(
        &mut s,
        &json!({"action":"meeting.preview","expected_instance":original["instance"],
            "goal":root["id"],"topic":"Login","question":"Which method?",
            "kind":"technical","impact":"Changes scope","options":["A","B"]}),
    );
    let stale = complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"apply old plan","evidence":"prior findings",
            "plan":{"scope":"old scope","acceptance":"old acceptance",
                "verification":"old tests","write_paths":["src"]}}),
    );
    assert_eq!(stale["state"], "READY", "{stale}");
    let held = board(&mut s);
    let order = &held["orders"][0];
    assert_eq!(order["result"], "prior findings");
    for field in ["planning", "scope", "acceptance", "write_paths"] {
        assert_eq!(order[field], original["orders"][0][field], "{field}");
    }
    assert_eq!(order["meeting_waits"], json!([meeting["meeting_id"]]));
    let current = get(&mut s, &meeting);
    assert_eq!(current["phase"], "PREPARING");
    assert!(current["redirect"].is_null());
    let cancelled = op(&mut s, &current, json!({"action":"meeting.cancel"}));
    assert_eq!(cancelled["phase"], "CANCELLED");
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(board(&mut s)["orders"][0]["planning"], true);
    let reopened = op(&mut s, &cancelled, json!({"action":"meeting.reopen"}));
    op(
        &mut s,
        &reopened,
        json!({"action":"meeting.takeover","conclusion":"Use the current plan",
        "conditions":"Recheck the scope","basis":"Stale reply"}),
    );
    let resumed = internal(&mut s, W::Next);
    assert_eq!(resumed["order_id"], root["id"]);
    assert_eq!(resumed["order"]["planning"], true);
    assert_ne!(resumed["run"], job["run"]);
}

#[test]
fn v13_user_meeting_preserves_frozen_requirements_against_a_late_initial_plan() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let root = write(
        &mut s,
        "a",
        json!({"action":"create","outcome":"Repair login","work_kind":"change",
            "planning":true,"dispatch_intent":"execute"}),
    );
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order"]["planning"], true);
    let original = board(&mut s);
    let meeting = open(
        &mut s,
        &json!({"action":"meeting.preview","expected_instance":original["instance"],
            "goal":root["id"],"topic":"Login","question":"Which method?",
            "kind":"technical","impact":"Changes scope","options":["A","B"]}),
    );
    let stale = complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"apply old plan","evidence":"prior findings",
            "plan":{"scope":"old scope","acceptance":"old acceptance",
                "verification":"old tests","write_paths":["src"]}}),
    );
    assert_eq!(stale["state"], "READY", "{stale}");
    let held = board(&mut s);
    let order = &held["orders"][0];
    assert_eq!(order["result"], "prior findings");
    for field in ["planning", "scope", "acceptance", "write_paths"] {
        assert_eq!(order[field], original["orders"][0][field], "{field}");
    }
    assert_eq!(order["meeting_waits"], json!([meeting["meeting_id"]]));
    let current = get(&mut s, &meeting);
    assert_eq!(current["phase"], "PREPARING");
    assert!(current["redirect"].is_null());
    collect_round(&mut s, 2);
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "CLOSED"
    );
    let resumed = internal(&mut s, W::Next);
    assert_eq!(resumed["order_id"], root["id"]);
    assert_eq!(resumed["order"]["planning"], true);
    assert_eq!(
        resumed["order"]["decisions"][0]["meeting_id"],
        meeting["meeting_id"]
    );
}

#[test]
fn independent_holds_survive_an_inflight_goal_a_manual_queue_and_multiple_meetings() {
    let (_f, mut s, spec) = setup(2);
    let running = internal(&mut s, W::Next);
    let m = open(&mut s, &spec);
    assert!(internal(&mut s, W::Next).is_null());
    let old = complete(
        &mut s,
        &running,
        json!({"action":"submit","evidence":"prior report"}),
    );
    assert_eq!(old["state"], "READY");
    assert_eq!(board(&mut s)["orders"][0]["result"], "prior report");
    write(&mut s, "a", json!({"action":"hold","id":spec["goal"]}));
    let other = open(&mut s, &spec);
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    assert!(internal(&mut s, W::Next).is_null());
    let takeover = json!({"action":"meeting.takeover","conclusion":"Keep a shared counter",
        "conditions":"No credential logging","basis":"Account scope"});
    let done = op(&mut s, &m, takeover.clone());
    assert_eq!(done["phase"], "CLOSED");
    assert_eq!(
        board(&mut s)["orders"][0]["meeting_waits"],
        json!([other["meeting_id"]])
    );
    let cancelled = op(&mut s, &other, json!({"action":"meeting.cancel"}));
    assert_eq!(cancelled["phase"], "CANCELLED");
    let pending = get(&mut s, &cancelled)["return_receipt"].clone();
    assert_eq!(pending["pending"]["reason"], "cancelled_by_user");
    assert_eq!(pending["targets"][0]["released"], false);
    assert_eq!(pending["targets"][0]["waiting_on_meeting"], true);
    assert_eq!(
        board(&mut s)["orders"][0]["meeting_waits"],
        json!([other["meeting_id"]])
    );
    rejected(
        &mut s,
        command(&other, json!({"action":"meeting.decide","choice":"A"})),
    );
    let new = op(&mut s, &cancelled, json!({"action":"meeting.reopen"}));
    assert_eq!(new["previous"], other["meeting_id"]);
    assert_eq!(get(&mut s, &other)["redirect"], new["meeting_id"]);
    op(&mut s, &new, takeover);
    let b = board(&mut s);
    assert_eq!(b["orders"][0]["blockers"], json!(["manual"]));
    assert_eq!(b["orders"][0]["decisions"].as_array().unwrap().len(), 2);
    write(&mut s, "a", json!({"action":"release","id":spec["goal"]}));
    assert!(internal(&mut s, W::Next).is_null());
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    assert_eq!(internal(&mut s, W::Next)["order_id"], spec["goal"]);
}

fn service(s: &mut Store, role: &str) {
    let status = internal(s, delegation(json!({"action":"status"})));
    internal(
        s,
        delegation(
            json!({"action":"profile","version":status["version"],"role":role,
        "profile":{"harness":"dsh","model":"review"}}),
        ),
    );
}

fn stale_meeting_review(s: &mut Store, request: Value) {
    match s.execute_control(ControlCommand::Work(W::User {
        project: "a".into(),
        request,
    })) {
        Err(e) => assert_eq!(e.code(), "stale_meeting_preview"),
        Ok(o) => panic!("accepted stale meeting review: {}", o.value),
    }
}

#[test]
fn meeting_review_tracks_only_a_possible_summary_and_its_exact_runtime() {
    let (_f, mut s, spec) = setup(2);
    let without_dsh = |s: &mut Store| {
        internal(
            s,
            W::CheckedRuntime {
                project: "a".into(),
                request: spec.clone(),
                installed: vec!["codex"],
            },
        )
    };
    let offline = without_dsh(&mut s);
    let no_service = prepare(&mut s, &spec);
    service(&mut s, "secretary");
    assert_eq!(without_dsh(&mut s)["preview"], offline["preview"]);
    stale_meeting_review(&mut s, no_service);
    let before = prepare(&mut s, &spec);
    let select = |s: &mut Store, level: &str| {
        let status = internal(s, delegation(json!({"action":"status"})));
        internal(
            s,
            delegation(json!({"action":"profile","version":status["version"],
            "role":"secretary","profile":{"harness":"dsh","model":"review","effort":level}})),
        );
    };
    select(&mut s, "high");
    stale_meeting_review(&mut s, before);
    let fresh = user(&mut s, "a", spec.clone());
    assert_eq!(fresh["summarizer"]["runtime"]["effort"], "high");
    assert_eq!(fresh["participants"].as_array().unwrap().len(), 2);
    // A manager without an appointment does not attend this meeting.
    service(&mut s, "manager");
    assert_eq!(user(&mut s, "a", spec.clone())["preview"], fresh["preview"]);
    let version = board(&mut s)["version"].clone();
    rejected(
        &mut s,
        json!({"action":"meeting.policy","request_id":"retired",
        "expected_instance":spec["expected_instance"],"version":version,"policy":{"max_calls":4}}),
    );
    let reviewed = prepare(&mut s, &spec);
    select(&mut s, "low");
    stale_meeting_review(&mut s, reviewed);
    assert_eq!(open(&mut s, &spec)["phase"], "PREPARING");
}

#[test]
fn meeting_review_tracks_the_summary_profile_without_rebinding_it() {
    let (_f, mut s, spec) = setup(2);
    let catalog = |s: &mut Store, mut request: Value| {
        request["version"] = internal(
            s,
            W::Models {
                request: json!({"action":"list"}),
            },
        )["version"]
            .clone();
        request["request_id"] = json!(mint_random_hex(8).unwrap());
        internal(s, W::Models { request })
    };
    catalog(
        &mut s,
        json!({"action":"create","name":"review","profile_id":"minutes",
        "harness":"dsh","model":"review","effort":"high"}),
    );
    let status = internal(&mut s, delegation(json!({"action":"status"})));
    internal(
        &mut s,
        delegation(json!({"action":"profile","version":status["version"],
        "role":"secretary","profile":{"harness":"dsh","model":"review","effort":"high",
        "profile_id":"minutes","revision":1}})),
    );
    let before = prepare(&mut s, &spec);
    catalog(
        &mut s,
        json!({"action":"edit","name":"review","profile_id":"minutes","revision":1,
        "harness":"dsh","model":"review","effort":"low"}),
    );
    stale_meeting_review(&mut s, before);
    let fresh = user(&mut s, "a", spec.clone());
    assert_eq!(fresh["summarizer"]["catalog_revision"], 2);
    assert_eq!(fresh["summarizer"]["runtime"]["revision"], 1);
    let approved = prepare(&mut s, &spec);
    catalog(
        &mut s,
        json!({"action":"create","name":"unrelated","profile_id":"other",
        "harness":"dsh","model":"review","effort":"max"}),
    );
    user(&mut s, "a", approved);
    collect_round(&mut s, 2);
    assert_eq!(
        step(&mut s, "summary")["seat"],
        fresh["summarizer"]["runtime"]
    );
}

fn appoint(s: &mut Store, coordinator: bool) {
    spawn(s, "5");
    service(s, "manager");
    internal(
        s,
        direct(
            json!({"action":"appoint","agent":"5","projects":["a"],"level":if coordinator {2}else{1},"epoch":0,
        "expires_ms":4102444800000i64}),
        ),
    );
}

#[test]
fn meeting_runtime_requires_a_configured_manager_before_locks_and_can_resume_the_same_roster() {
    let (f, mut s, mut spec) = setup(2);
    spec["include_manager"] = json!(true);
    spawn(&mut s, "5");
    internal(
        &mut s,
        direct(
            json!({"action":"appoint","agent":"5","projects":["a"],"level":1,
        "epoch":0,"expires_ms":4102444800000i64}),
        ),
    );
    let p = user(&mut s, "a", spec.clone());
    let attempted = prepare(&mut s, &spec);
    rejected(&mut s, attempted);
    assert_eq!(p["can_open"], false);
    assert_eq!(p["missing_runtime"][0]["role"], "manager");
    assert_eq!(p["missing_runtime"][0]["agent"], "5");
    assert_eq!(
        p["missing_runtime"][0]["unavailable"],
        "service_host_not_configured"
    );
    assert_eq!(board(&mut s)["orders"][0]["state"], "READY");
    let job = internal(&mut s, W::Next);
    let mut spec2 = spec.clone();
    spec2.as_object_mut().unwrap().remove("expected_instance");
    spec2["action"] = json!("meeting.open");
    spec2["kind"] = json!("technical");
    let bad = complete(&mut s, &job, spec2);
    assert_eq!(bad["error"], "meeting_participant_unavailable");
    write(&mut s, "a", json!({"action":"retry","id":spec["goal"]}));
    service(&mut s, "manager");
    let m = open(&mut s, &spec);
    f.db()
        .execute(
            "UPDATE secretary_service SET policy=json_remove(policy,'$.manager'),version=version+1",
            [],
        )
        .unwrap();
    let blocked = get(&mut s, &m);
    assert_eq!(blocked["unavailable"]["5"], "service_host_not_configured");
    assert_eq!(
        blocked["recovery"]["actions"],
        json!(["meeting.resume", "meeting.cancel"])
    );
    rejected(
        &mut s,
        command(&blocked, json!({"action":"meeting.resume"})),
    );
    drop(s);
    let mut s = f.open();
    service(&mut s, "manager");
    let req = command(&blocked, json!({"action":"meeting.resume"}));
    assert_eq!(
        s.execute_control(ControlCommand::Work(W::CheckedRuntime {
            project: "a".into(),
            request: req.clone(),
            installed: vec![],
        }))
        .unwrap_err()
        .code(),
        "meeting_participant_unavailable"
    );
    let resumed = user(&mut s, "a", req.clone());
    assert_eq!(resumed, user(&mut s, "a", req));
    assert_eq!(resumed["meeting_id"], m["meeting_id"]);
    let active = get(&mut s, &resumed);
    assert_eq!(active["participants"], blocked["participants"]);
    assert_eq!(active["unavailable"], json!({}));
    let job = step(&mut s, "ready");
    assert_eq!(job["meeting"]["meeting_id"], m["meeting_id"]);
}

#[test]
fn authorized_manager_votes_are_scoped_and_can_never_change_acceptance() {
    for (appointed, coordinator, reserved) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let (f, mut s, mut spec) = setup(2);
        if appointed {
            appoint(&mut s, coordinator);
        } else {
            service(&mut s, "manager");
        }
        service(&mut s, "secretary");
        spec["kind"] = json!(if reserved { "reserved" } else { "technical" });
        spec["include_manager"] = json!(appointed);
        let m = open(&mut s, &spec);
        assert_eq!(m["manager"].is_object(), appointed);
        assert_eq!(m["question"]["required"], reserved);
        assert_eq!(m["question"]["invitation"].is_number(), reserved);
        collect_round(&mut s, if appointed { 3 } else { 2 });
        let job = step(&mut s, "summary");
        assert_eq!(job["meeting"]["role"], "secretary");
        // A service cannot turn its role into a decision or a new order.
        let forged = complete(
            &mut s,
            &job,
            json!({"action":"conclude","decision":"approve","sources":[99999]}),
        );
        assert_eq!(forged["state"], "recorded");
        let review = step(&mut s, "review");
        assert_eq!(review["meeting"]["draft"]["needs_verification"], true);
        assert_eq!(review["meeting"]["requires_user_decision"], reserved);
        complete(&mut s, &review, conclusion(&review));
        let c = get(&mut s, &m);
        assert_eq!(c["phase"], if reserved { "WAITING_USER" } else { "CLOSED" });
        let invitations = f
            .db()
            .query_row(
                "SELECT count(*) FROM meeting_events WHERE kind='invitation'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(invitations, i64::from(reserved));
        assert_eq!(
            board(&mut s)["orders"][0]["acceptance"],
            "Test crossed devices and release time"
        );
        assert_eq!(
            f.db()
                .query_row("SELECT count(*) FROM director_entries", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[test]
fn dismissing_or_expiring_a_manager_disqualifies_their_live_reply_and_replaces_the_roster() {
    for expiry in [true, false] {
        let (f, mut s, mut spec) = setup(2);
        appoint(&mut s, true);
        spec["kind"] = json!("technical");
        spec["include_manager"] = json!(true);
        let m = open(&mut s, &spec);
        let manager = loop {
            let job = step(&mut s, "ready");
            if job["owner"] == "5" {
                break job;
            }
            complete(&mut s, &job, json!({"action":"ready"}));
        };
        let run = manager["run"].as_str().unwrap().to_string();
        assert_eq!(manager["meeting"]["role"], "manager");
        assert_eq!(manager["seat"]["model"], "review");
        internal(
            &mut s,
            W::Stage {
                run: run.clone(),
                result: json!({"action":"ready"}),
            },
        );
        if expiry {
            f.db().execute_batch("UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',1);
                UPDATE requirement_meetings SET due_ms=1,body=json_set(body,'$.manager.expires_ms',1)").unwrap();
            assert_eq!(internal(&mut s, W::MeetingDeadline), 0);
            internal(&mut s, W::MeetingExpire);
        } else {
            internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
        }
        assert_eq!(internal(&mut s, W::Active { run: run.clone() }), false);
        assert_eq!(internal(&mut s, W::Finish { run })["state"], "stale");
        let old = get(&mut s, &m);
        assert_eq!(old["phase"], "CANCELLED");
        assert_eq!(old["ready"], 2);
        let next = user(
            &mut s,
            "a",
            json!({"action":"meeting.get","meeting_id":old["redirect"],"expected_instance":m["instance"]}),
        );
        assert_eq!(next["previous"], m["meeting_id"]);
        assert!(next["manager"].is_null());
        assert_eq!(next["participants"], 2);
        assert_eq!(next["ready"], 0);
        assert!(next["question"]["invitation"].is_null());
        assert_eq!(
            board(&mut s)["orders"][0]["meeting_waits"],
            json!([next["meeting_id"]])
        );
        rejected(
            &mut s,
            command(&m, json!({"action":"meeting.decide","choice":"A"})),
        );
    }
}

#[test]
fn late_material_supersedes_reviews_without_a_call_limit() {
    let (f, mut s, spec) = setup(2);
    let version = board(&mut s)["version"].clone();
    rejected(
        &mut s,
        json!({"action":"meeting.policy","expected_instance":spec["expected_instance"],
        "request_id":"old-policy","version":version,"policy":{"max_rounds":2,"max_calls":10}}),
    );
    let m = open(&mut s, &spec);
    collect_round(&mut s, 2);
    let first = step(&mut s, "review");
    let reply = op(
        &mut s,
        &m,
        json!({"action":"meeting.speak","kind":"comment","text":"Use server time."}),
    );
    assert_eq!(
        complete(&mut s, &first, conclusion(&first))["state"],
        "superseded"
    );
    let follow = step(&mut s, "review");
    let question = json!({"action":"round","question":"What if the clock shifts?","impact":"deadline",
        "agent":"2","sources":[reply["source"],follow["meeting"]["opinions"][1]["seq"]]});
    assert_eq!(complete(&mut s, &follow, question)["phase"], "PREPARING");
    let now = get(&mut s, &m);
    assert_eq!(now["round"], 2);
    assert_eq!(now["ready"], 0);
    let run = first["run"].as_str().unwrap().into();
    assert_eq!(internal(&mut s, W::Finish { run })["state"], "superseded");
    collect_round(&mut s, 2);
    let c = get(&mut s, &m);
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM meeting_runs", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        10
    );
    assert!(c["stopped"].is_null());
    assert_eq!(c["draft"]["fallback"], "secretary_unavailable");
    assert_eq!(c["draft"]["round"], 2);
    let next = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &next, conclusion(&next))["phase"],
        "WAITING_USER"
    );
    rejected(&mut s, command(&c, json!({"action":"meeting.retry"})));
    assert_eq!(
        op(&mut s, &m, json!({"action":"meeting.minutes","revision":2}))["kind"],
        "draft"
    );
    assert_eq!(
        op(
            &mut s,
            &m,
            json!({"action":"meeting.events","message_id":reply["message_id"]})
        )["items"][0]["body"]["message"]["text"],
        "Use server time."
    );
}

#[test]
fn meeting_holds_cover_wakeups_without_repeated_blocked_subscriptions_and_recheck_requirements() {
    let (f, mut s, spec) = setup(3);
    internal(
        &mut s,
        delegation(
            json!({"action":"subscribe","project":"a","request_id":"blocked","kind":"blocked","enabled":true}),
        ),
    );
    let job = internal(&mut s, W::Next);
    let children = json!([{"action":"create","scope":"login","outcome":"login","owner":"2","acceptance":"tested"},
        {"action":"create","scope":"help","outcome":"help","owner":"3","acceptance":"reviewed"}]);
    complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"review","actions":children}),
    );
    let b = board(&mut s);
    let login = &b["orders"][1]["id"];
    let help = &b["orders"][2]["id"];
    let mut spec = spec;
    spec["affected"] = json!([login]);
    spec["participants"] = json!(["1", "2"]);
    let counts = || {
        f.db()
            .query_row(
                "SELECT count(*) FROM secretary_events WHERE kind='blocked'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    let before = counts();
    let m = open(&mut s, &spec);
    let b = board(&mut s);
    rejected(
        &mut s,
        json!({"action":"answer","id":spec["goal"],"version":b["version"],"request_id":"bypass","note":"approved"}),
    );
    let mut claims = vec![];
    for _ in 0..3 {
        claims.push(internal(&mut s, W::Next));
    }
    let independent = claims.iter().find(|job| job["order_id"] == *help).unwrap();
    assert_eq!(
        complete(
            &mut s,
            independent,
            json!({"action":"submit","evidence":"help ready"})
        )["state"],
        "SUBMITTED"
    );
    let fresh = board(&mut s);
    assert_eq!(fresh["orders"][0]["state"], "LOCKED");
    assert_eq!(fresh["orders"][1]["state"], "LOCKED");
    assert_eq!(get(&mut s, &m)["phase"], "PREPARING");
    assert_eq!(before, counts());
    write(
        &mut s,
        "a",
        json!({"action":"reassign","id":login,"owner":"3"}),
    );
    assert_eq!(get(&mut s, &m)["phase"], "PREPARING");
    write(
        &mut s,
        "a",
        json!({"action":"revise","id":spec["goal"],"input_baseline":"contract-v2",
        "outcome":"Lock after five failures","acceptance":"Test crossed devices and release time"}),
    );
    let prior = get(&mut s, &m);
    assert_eq!(prior["phase"], "CANCELLED");
    let new = user(
        &mut s,
        "a",
        json!({"action":"meeting.get","meeting_id":prior["redirect"],"expected_instance":m["instance"]}),
    );
    assert_eq!(
        new["targets"][spec["goal"].as_str().unwrap()]["requirement"]["baseline"],
        "contract-v2"
    );
    assert!(new["question"]["decision"].is_null());
    assert_eq!(
        board(&mut s)["orders"][0]["meeting_waits"],
        json!([new["meeting_id"]])
    );
    for job in claims.iter().filter(|job| job["meeting"].is_object()) {
        assert_eq!(
            complete(&mut s, job, json!({"action":"ready"}))["state"],
            "stale"
        );
    }
    assert_eq!(get(&mut s, &new)["ready"], 0);
    assert_eq!(before, counts());
}

#[test]
fn paused_project_and_expired_deadline_do_not_replace_a_missing_participant() {
    let (f, mut s, spec) = setup(3);
    let m = open(&mut s, &spec);
    let j = step(&mut s, "ready");
    let status = |status: &str| ControlCommand::SetProjectStatus {
        project_name: "a".into(),
        status: status.into(),
    };
    s.execute_control(status("paused")).unwrap();
    assert_eq!(
        complete(&mut s, &j, json!({"action":"ready"}))["state"],
        "recorded"
    );
    assert!(internal(&mut s, W::Next).is_null());
    f.db()
        .execute_batch(
            "UPDATE requirement_meetings SET due_ms=1,body=json_set(body,'$.user_deadline_ms',1)",
        )
        .unwrap();
    internal(&mut s, W::MeetingExpire);
    assert_eq!(internal(&mut s, W::MeetingDeadline), Value::Null);
    let c = get(&mut s, &m);
    assert_eq!(c["stopped"], "user_deadline");
    assert_eq!(c["ready"], 1);
    assert_eq!(c["waiting_for"].as_array().unwrap().len(), 2);
    s.execute_control(status("active")).unwrap();
    assert!(internal(&mut s, W::Next).is_null());
    rejected(&mut s, command(&c, json!({"action":"meeting.retry"})));
    op(
        &mut s,
        &c,
        json!({"action":"meeting.retry","deadline_ms":4102444800000i64}),
    );
    let j2 = step(&mut s, "ready");
    assert_ne!(j2["owner"], j["owner"]);
    s.execute_control(status("aborted")).unwrap();
    assert_eq!(
        internal(
            &mut s,
            W::Active {
                run: j2["run"].as_str().unwrap().into()
            }
        ),
        false
    );
    assert_eq!(
        complete(&mut s, &j2, json!({"action":"ready"}))["state"],
        "stale"
    );
    assert_eq!(get(&mut s, &m)["phase"], "CANCELLED");
}

#[test]
fn superseded_chairs_and_same_named_projects_never_receive_old_authority() {
    let (f, mut s, spec) = setup(3);
    let m = open(&mut s, &spec);
    write(&mut s, "a", json!({"action":"leader","agent":"2"}));
    let old = get(&mut s, &m);
    assert_eq!(old["phase"], "CANCELLED");
    let other = user(
        &mut s,
        "a",
        json!({"action":"meeting.get","meeting_id":old["redirect"],"expected_instance":m["instance"]}),
    );
    assert_eq!(other["leader"], "2");
    write(&mut s, "a", json!({"action":"leave","agent":"3"}));
    let replaced = get(&mut s, &other);
    assert_eq!(replaced["phase"], "CANCELLED");
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"3","harness":"pi"}),
    );
    let last = user(
        &mut s,
        "a",
        json!({"action":"meeting.get","meeting_id":replaced["redirect"],"expected_instance":m["instance"]}),
    );
    assert_eq!(last["participants"], 2);
    s.execute_control(ControlCommand::DeleteProject {
        project_name: "a".into(),
        force: true,
    })
    .unwrap();
    automatic(&mut s, "a");
    let other_uid = board(&mut s)["instance"].clone();
    assert_ne!(m["instance"], other_uid);
    rejected(
        &mut s,
        command(&last, json!({"action":"meeting.decide","choice":"A"})),
    );
    rejected(
        &mut s,
        json!({"action":"meeting.get","meeting_id":last["meeting_id"],"expected_instance":other_uid}),
    );
    assert_eq!(
        user(
            &mut s,
            "a",
            json!({"action":"meeting.list","expected_instance":other_uid})
        )["items"],
        json!([])
    );
    assert_eq!(
        f.db()
            .query_row(
                "SELECT count(*) FROM requirement_meetings WHERE phase='CANCELLED'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        3
    );
}

#[test]
fn explicit_user_review_waits_through_a_deferral_then_resumes_or_can_be_cancelled() {
    let (_f, mut s, spec) = setup(2);
    let m = open(&mut s, &spec);
    collect_round(&mut s, 2);
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "WAITING_USER"
    );
    op(
        &mut s,
        &m,
        json!({"action":"meeting.speak","kind":"defer","text":"check tomorrow"}),
    );
    rejected(
        &mut s,
        command(&m, json!({"action":"meeting.decide","choice":"A"})),
    );
    let now = get(&mut s, &m);
    assert_eq!(now["phase"], "WAITING_USER");
    assert!(now["question"]["decision"].is_null());
    op(
        &mut s,
        &now,
        json!({"action":"meeting.decide","choice":"custom","text":"15 minutes"}),
    );
    let capped = get(&mut s, &m);
    assert!(capped["stopped"].is_null());
    assert_eq!(capped["question"]["decision"]["selection"], "15 minutes");
    let job = step(&mut s, "review");
    let latest = get(&mut s, &capped);
    op(&mut s, &latest, json!({"action":"meeting.cancel"}));
    assert_eq!(complete(&mut s, &job, conclusion(&job))["state"], "stale");
    write(&mut s, "a", json!({"action":"cancel","id":spec["goal"]}));
    let latest = internal(
        &mut s,
        delegation(json!({"action":"matters","project":"a","matter_id":m["meeting_id"]})),
    );
    assert_eq!(latest["matters"][0]["state"], "cancelled");
    assert!(board(&mut s)["orders"][0]["meeting_waits"].is_null());
}

#[test]
fn decision_letters_select_by_position_even_if_a_different_option_is_named_a() {
    let (_f, mut s, mut spec) = setup(2);
    spec["options"] = json!(["Only this device", "A"]);
    let m = open(&mut s, &spec);
    let decision = op(&mut s, &m, json!({"action":"meeting.decide","choice":"A"}));
    assert_eq!(decision["selection"], "Only this device");
}

#[test]
fn single_slot_leader_alternates_between_attendance_and_independent_work() {
    let (_f, mut s, spec) = setup(2);
    let m = open(&mut s, &spec);
    let help = write(
        &mut s,
        "a",
        json!({"action":"create","outcome":"Review help page",
        "scope":"help","acceptance":"No change to login"}),
    );
    for _ in 0..2 {
        let current = step(&mut s, "ready");
        complete(&mut s, &current, json!({"action":"ready"}));
    }
    let independent = internal(&mut s, W::Next);
    assert_eq!(independent["order_id"], help["id"]);
    complete(
        &mut s,
        &independent,
        json!({"action":"submit","evidence":"help reviewed"}),
    );
    let current = get(&mut s, &m);
    assert_eq!(current["phase"], "EXCHANGE");
    assert_eq!(current["opinions"], 0);
    for _ in 0..2 {
        let job = step(&mut s, "opinion");
        complete(&mut s, &job, opinion(&job["owner"]));
    }
    assert_eq!(step(&mut s, "review")["owner"], "1");
}

#[path = "meeting_crash.rs"]
mod crash;

#[test]
fn availability_counts_live_meeting_once_and_includes_other_invitees() {
    let (_f, mut s, spec) = setup(3);
    open(&mut s, &spec);
    let job = step(&mut s, "ready");
    let list = availability::people(&mut s);
    let live = availability::person(&list, job["owner"].as_str().unwrap());
    assert_eq!(live["active"], 1);
    assert_eq!(live["active_kind"], "meeting");
    assert_eq!(live["meetings"], 1);
    assert_eq!(live["availability"], "running");
    let other = if job["owner"] == "2" { "3" } else { "2" };
    let invited = availability::person(&list, other);
    assert_eq!(invited["availability"], "scheduled");
    assert_eq!(invited["meetings"], 1);
    assert!(!list.to_string().contains("failed attempts"));
}

#[test]
fn availability_describes_service_hosts_without_making_them_engineering_candidates() {
    let (_f, mut s, _) = setup(3);
    service(&mut s, "secretary");
    appoint(&mut s, false);
    let list = availability::people(&mut s);
    for role in ["secretary", "manager"] {
        let row = list["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["role"] == role)
            .unwrap();
        assert_eq!(row["eligible"], false);
        assert_eq!(row["model_state"], "unverified");
        assert_eq!(row["appointments"][0]["runtime"]["model"], "review");
    }
}

#[test]
fn return_receipt_reloads_archive_and_separates_release_eligibility_and_real_progress() {
    let (f, mut s, spec) = setup(2);
    let m = open(&mut s, &spec);
    let pending = get(&mut s, &m);
    assert_eq!(
        pending["return_receipt"]["pending"]["question_id"],
        m["question"]["question_id"]
    );
    op(
        &mut s,
        &m,
        json!({"action":"meeting.speak","kind":"comment","text":"transcript-only xyz"}),
    );
    let m = get(&mut s, &m);
    write(&mut s, "a", json!({"action":"hold","id":spec["goal"]}));
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    let close = json!({"action":"meeting.takeover","conclusion":"Lock for 15 min","conditions":"Allow reset","basis":"private reasoning xyz"});
    let request = command(&m, close);
    let result = user(&mut s, "a", request.clone());
    assert_eq!(result["phase"], "CLOSED");
    drop(s);
    let mut s = f.open();
    assert_eq!(user(&mut s, "a", request), result);
    let receipt = get(&mut s, &m)["return_receipt"].clone();
    assert_eq!(receipt["goal"], spec["goal"]);
    assert_eq!(receipt["minutes"], result["minutes"]);
    assert_eq!(receipt["decided_by"], "0");
    assert_eq!(receipt["conditions"], "Allow reset");
    assert!(receipt["source"].is_number());
    assert!(!receipt.to_string().contains("xyz"));
    assert!(receipt["pending"].is_null());
    let cards = op(&mut s, &m, json!({"action":"meeting.list"}));
    assert_eq!(
        cards["items"][0]["return_receipt"]["source"],
        receipt["source"]
    );
    let target = &receipt["targets"][0];
    assert_eq!(target["id"], spec["goal"]);
    assert_eq!(target["released"], true);
    assert_eq!(target["claimable"], false);
    assert_eq!(target["phase"], "queued");
    for blocker in ["manual", "project_stopped"] {
        assert!(target["blockers"]
            .as_array()
            .unwrap()
            .contains(&json!(blocker)));
    }
    let stored:String=f.db().query_row("SELECT body FROM secretary_messages WHERE origin='meeting' AND json_extract(body,'$.event')='closed'",[],|r|r.get(0)).unwrap();
    assert!(!stored.contains("xyz"));
    assert_eq!(
        serde_json::from_str::<Value>(&stored).unwrap()["data"]["return_receipt"]["source"],
        receipt["source"]
    );
    write(&mut s, "a", json!({"action":"release","id":spec["goal"]}));
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let eligible = get(&mut s, &m)["return_receipt"]["targets"][0].clone();
    assert_eq!(
        eligible["claimable"],
        !agent_channel::orchestrator::is_host_mode_off_env()
    );
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order_id"], spec["goal"]);
    let started = get(&mut s, &m)["return_receipt"]["targets"][0].clone();
    assert_eq!(started["claimable"], false);
    assert_eq!(started["phase"], "starting");
    assert_eq!(
        board(&mut s)["orders"][0]["decisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(board(&mut s)["orders"][0]["decisions"][0]["return_receipt"].is_null());
}

#[test]
fn v10_order_pause_keeps_meeting_evidence_and_defers_only_new_claims() {
    let (_f, mut s, spec) = setup(2);
    let m = open(&mut s, &spec);
    let current = step(&mut s, "ready");
    write(&mut s, "a", json!({"action":"hold","id":spec["goal"]}));
    assert!(internal(&mut s, W::Next).is_null());
    let done = complete(&mut s, &current, json!({"action":"ready"}));
    assert_eq!(done["state"], "recorded", "{done}");
    let paused = get(&mut s, &m);
    assert_eq!(paused["ready"], 1);
    assert_eq!(paused["project_paused"], false);
    assert_eq!(paused["dispatched"], false);
    assert_eq!(
        board(&mut s)["orders"][0]["meeting_waits"],
        json!([m["meeting_id"]])
    );
    assert!(internal(&mut s, W::Next).is_null());
    write(&mut s, "a", json!({"action":"release","id":spec["goal"]}));
    let next = step(&mut s, "ready");
    assert_ne!(current["owner"], next["owner"]);
    complete(&mut s, &next, json!({"action":"ready"}));
    assert_eq!(get(&mut s, &m)["ready"], 2);
}

#[test]
fn v10_project_pause_controls_meetings_without_a_separate_approval() {
    let (_f, mut s, spec) = setup(2);
    let m = open(&mut s, &spec);
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    assert!(internal(&mut s, W::Next).is_null());
    let paused = get(&mut s, &m);
    assert_eq!(paused["ready"], 0);
    assert_eq!(paused["project_paused"], true);
    assert_eq!(paused["dispatched"], false);
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let resumed = get(&mut s, &m);
    assert_eq!(resumed["project_paused"], false);
    assert_eq!(resumed["dispatched"], true);
    for _ in 0..2 {
        let job = step(&mut s, "ready");
        assert!(job.get("grant_id").is_none());
        complete(&mut s, &job, json!({"action":"ready"}));
    }
    assert_eq!(get(&mut s, &m)["ready"], 2);
}

#[test]
fn overview_links_meeting_holds_to_a_single_user_decision() {
    let (_f, mut s, spec) = setup(2);
    let m = open(&mut s, &spec);
    let order = overview::overview(
        &mut s,
        json!({"view":"order","project":"a","instance":spec["expected_instance"],"order_id":spec["goal"]}),
    );
    assert_eq!(order["order"]["next"], "meeting");
    let meetings = overview::overview(
        &mut s,
        json!({"view":"meetings","project":"a","instance":spec["expected_instance"],"order_id":spec["goal"]}),
    );
    assert_eq!(meetings["items"][0]["id"], m["meeting_id"]);
    collect_round(&mut s, 2);
    let job = step(&mut s, "review");
    let result = complete(&mut s, &job, conclusion(&job));
    assert_eq!(result["phase"], "WAITING_USER");
    let decisions = overview::overview(
        &mut s,
        json!({"view":"decisions","project":"a","instance":spec["expected_instance"]}),
    );
    assert_eq!(decisions["items"].as_array().unwrap().len(), 1);
    assert_eq!(decisions["items"][0]["id"], m["meeting_id"]);
    assert_eq!(get(&mut s, &m)["phase"], "WAITING_USER");
}
