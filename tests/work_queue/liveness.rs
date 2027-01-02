//! Isolated, real mailbox transactions. Clock movement only changes the
//! recovery alarm. It never changes the user operation or model assignment.
use super::*;
use agent_channel::orchestrator::environment::{AttemptFault, AttemptUpdate as U, RunUpdate};

fn setup() -> (Fixture, Store) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    (f, s)
}

fn observation(job: &Value, update: U) -> W {
    W::ObserveRun {
        run: job["run"].as_str().unwrap().into(),
        update: RunUpdate::Attempt(update),
    }
}

pub(super) fn sent(s: &mut Store, job: &Value) {
    internal(s, observation(job, U::Sending(Some(23456))));
}

fn state(f: &Fixture, job: &Value) -> String {
    f.db()
        .query_row(
            "SELECT state FROM order_attempts WHERE run=?",
            [job["run"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap()
}

fn finish(s: &mut Store, job: &Value) -> Value {
    internal(
        s,
        W::Finish {
            run: job["run"].as_str().unwrap().into(),
        },
    )
}

fn progress(s: &mut Store, job: &Value, n: usize, text: &str) -> Result<Value, String> {
    s.execute_control(ControlCommand::Work(W::Interact {
        run: job["run"].as_str().unwrap().into(),
        actor: job["owner"].as_str().unwrap().into(),
        request: json!({"action":"progress","request_id":format!("p{n}"),"text":text}),
        observed: Value::Null,
    }))
    .map(|o| o.value)
    .map_err(|e| e.code().into())
}

#[test]
fn v20_many_distinct_checkpoints_and_no_stale_tool_or_heartbeat_after_completion() {
    let (f, mut s) = setup();
    let job = internal(&mut s, W::Next);
    sent(&mut s, &job);
    internal(&mut s, observation(&job, U::Connected(Some(23456))));
    for n in 0..259 {
        assert_eq!(
            progress(&mut s, &job, n, &format!("batch {n}")).unwrap()["status"],
            "recorded"
        );
    }
    assert_eq!(
        internal(&mut s, observation(&job, U::Probe(false))),
        json!({"checkpoint":null,"progress_ms":null})
    );
    for n in 0..259 {
        internal(
            &mut s,
            observation(&job, U::Evidence(format!("sample-{n}"))),
        );
    }
    let recorded = f
        .db()
        .query_row(
            "SELECT checkpoint,progress_ms FROM order_attempts WHERE run=?",
            [job["run"].as_str().unwrap()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap();
    let probe = internal(&mut s, observation(&job, U::Probe(false)));
    assert_eq!(
        probe,
        json!({"checkpoint":recorded.0,"progress_ms":recorded.1})
    );
    internal(&mut s, observation(&job, U::Evidence("sample-1".into())));
    progress(&mut s, &job, 260, " batch     1 ").unwrap();
    assert_eq!(internal(&mut s, observation(&job, U::Probe(false))), probe);
    assert!(internal(&mut s, W::Next).is_null());
    let report = user(
        &mut s,
        "a",
        json!({"action":"run.history","run":job["run"]}),
    );
    assert_eq!(report["items"][0]["attempt"]["state"], "running");
    assert_eq!(report["items"][0]["attempt"]["checkpoint_kind"], "tool");
    assert!(report["items"][0]["attempt"]["last_report_ms"].is_i64());
    assert!(!report.to_string().contains("batch 1"));
    assert!(!report.to_string().contains("host_group"));
    complete(
        &mut s,
        &job,
        json!({"action":"submit","evidence":"verified"}),
    );
    assert_eq!(state(&f, &job), "completed");
    assert!(progress(&mut s, &job, 261, "late").is_err());
    for signal in [
        U::Probe(false),
        U::Authorize,
        U::Discover("2025-06-18".into()),
        U::Connected(None),
    ] {
        assert!(s
            .execute_control(ControlCommand::Work(observation(&job, signal)))
            .is_err());
    }
}

#[test]
fn v20_active_command_diagnostics_do_not_advance_or_terminate_the_order() {
    let (f, mut s) = setup();
    let job = internal(&mut s, W::Next);
    sent(&mut s, &job);
    internal(&mut s, observation(&job, U::Connected(Some(23456))));
    let sample = |s: &mut Store| {
        s.execute_control(ControlCommand::Work(observation(&job, U::Probe(true))))
            .unwrap()
    };
    assert!(sample(&mut s).events.is_empty());
    f.db().execute("UPDATE order_attempts SET started_ms=started_ms-310000,heartbeat_ms=started_ms-60000 WHERE run=?",
        [job["run"].as_str().unwrap()]).unwrap();
    let alert = sample(&mut s);
    assert_eq!(alert.events.len(), 1);
    assert_eq!(alert.events[0].kind, "work_command_review");
    assert!(sample(&mut s).events.is_empty());
    let health = |s: &mut Store| {
        user(s, "a", json!({"action":"run.history","run":job["run"]}))["items"][0]["attempt"]
            .clone()
    };
    let before = health(&mut s);
    assert_eq!(before["diagnostic"], "active_command_without_checkpoint");
    assert_eq!(before["state"], "running");
    assert!(before["progress_ms"].is_null() && before["ended_ms"].is_null());
    assert!(internal(&mut s, W::Next).is_null());
    progress(&mut s, &job, 1, "verified test group completed").unwrap();
    let reported = health(&mut s);
    assert_eq!(reported["diagnostic"], before["diagnostic"]);
    assert!(reported["progress_ms"].is_null());
    assert!(reported["last_report_ms"].is_i64());
    assert_eq!(reported["last_active_command_ms"], before["heartbeat_ms"]);
    internal(&mut s, observation(&job, U::Evidence("native-test".into())));
    let after = health(&mut s);
    assert!(after["diagnostic"].is_null() && after["progress_ms"].is_i64());
}

#[test]
fn active_command_observation_survives_an_idle_probe_and_reopen() {
    for host in [true, false] {
        retained_command_observation(host);
    }
}

fn retained_command_observation(host: bool) {
    let (f, mut s) = setup();
    let job = internal(&mut s, W::Next);
    sent(&mut s, &job);
    internal(&mut s, observation(&job, U::Connected(Some(23456))));
    let db = f.db();
    let run = job["run"].as_str().unwrap();
    if host {
        assert_eq!(
            db.execute(
                "UPDATE run_environments SET host=json_object('managed_process',1) WHERE run=?",
                [run]
            )
            .unwrap(),
            1
        );
    }
    // Fix only the first probe's observed heartbeat. The second must use
    // a distinct value, even if both probes run in the same millisecond.
    db.execute_batch(
        "CREATE TRIGGER fixed_heartbeat AFTER UPDATE OF heartbeat_ms ON order_attempts
        WHEN NEW.heartbeat_ms != 42 BEGIN
            UPDATE order_attempts SET heartbeat_ms=42 WHERE run=NEW.run;
        END;",
    )
    .unwrap();
    let history =
        |s: &mut Store| user(s, "a", json!({"action":"run.history","run":run}))["items"][0].clone();
    internal(&mut s, observation(&job, U::Probe(true)));
    db.execute_batch("DROP TRIGGER fixed_heartbeat;").unwrap();
    let busy = history(&mut s);
    assert_eq!(busy["attempt"]["waiting_for"], "active_command");
    assert_eq!(busy["attempt"]["heartbeat_ms"], 42);
    assert_eq!(busy["attempt"]["last_active_command_ms"], 42);
    internal(&mut s, observation(&job, U::Probe(false)));
    drop(s);
    let idle = history(&mut f.open());
    assert!(idle["attempt"]["waiting_for"].is_null());
    assert!(idle["attempt"]["heartbeat_ms"].as_i64().unwrap() > 42);
    assert_eq!(idle["host"].is_object(), host);
    assert_eq!(busy["host"], idle["host"]);
    assert!(idle["host"].get("last_active_command_ms").is_none());
    assert_eq!(idle["attempt"]["last_active_command_ms"], 42);
    assert!(idle["attempt"]["progress_ms"].is_null());
}

#[test]
fn v21_waiting_dependency_sleeps_until_an_answer_and_resumes_once() {
    let (f, mut s) = setup();
    let first = internal(&mut s, W::Next);
    sent(&mut s, &first);
    complete(
        &mut s,
        &first,
        json!({"action":"wait","note":"What is the expected retention period?"}),
    );
    assert_eq!(state(&f, &first), "waiting");
    drop(s);
    let mut s = f.open();
    assert!(internal(&mut s, W::Recover).as_array().unwrap().is_empty());
    assert!(internal(&mut s, W::RetryDeadline).is_null());
    assert!(internal(&mut s, W::Next).is_null());
    write(
        &mut s,
        "a",
        json!({"action":"answer","id":first["order_id"],"note":"three months"}),
    );
    let next = internal(&mut s, W::Next);
    assert_eq!(next["order_id"], first["order_id"]);
    assert_eq!(next["order"]["note"], "three months");
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn v21_faults_are_local_diagnostics_never_approval_to_switch_or_resend() {
    for reason in [
        AttemptFault::RateLimit,
        AttemptFault::Account,
        AttemptFault::Silent,
        AttemptFault::Probe,
        AttemptFault::Lost,
    ] {
        let (f, mut s) = setup();
        let job = internal(&mut s, W::Next);
        sent(&mut s, &job);
        internal(&mut s, observation(&job, U::Fault(reason)));
        assert!(progress(&mut s, &job, 1, "buffered after fault").is_err());
        assert!(s
            .execute_control(ControlCommand::Work(observation(&job, U::Authorize)))
            .is_err());
        let closed = complete(&mut s, &job, json!({"error":"transport failure"}));
        assert_eq!(closed["state"], "WAITING");
        assert_eq!(state(&f, &job), "unknown");
        assert!(internal(&mut s, W::Next).is_null());
        assert!(internal(&mut s, W::Recover).as_array().unwrap().is_empty());
        assert_eq!(
            user(&mut s, "a", json!({"action":"list"}))["seats"]["1"],
            job["seat"]
        );
    }
    let (f, mut s) = setup();
    let job = internal(&mut s, W::Next);
    sent(&mut s, &job);
    // The model cannot create an unsent failure by imitating a fault string.
    complete(&mut s, &job, json!({"error":"host_start_failed"}));
    assert_eq!(state(&f, &job), "failed");
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn retry_cost_limit_blocks_only_an_automatic_extra_before_creating_a_run() {
    let (f, mut s) = setup();
    let board = user(&mut s, "a", json!({"action":"list"}));
    let policy = json!({"action":"run.retry_limit","expected_instance":board["instance"],
        "id":board["orders"][0]["id"],"cap_micros":1000,"currency":"CNY",
        "version":board["version"],"request_id":mint_random_hex(8).unwrap()});
    for (k, v) in [
        ("cap_micros", json!(-1)),
        ("expected_instance", json!("other")),
        ("_device", json!("device")),
        ("currency", json!(null)),
        ("upper", json!(0)),
    ] {
        let mut bad = policy.clone();
        bad[k] = v;
        assert!(s
            .execute_control(ControlCommand::Work(W::User {
                project: "a".into(),
                request: bad
            }))
            .is_err());
    }
    let saved = user(&mut s, "a", policy.clone());
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved, user(&mut s, "a", policy));
    let first = internal(&mut s, W::Next);
    assert!(first["run"].is_string(), "{first}");
    internal(&mut s, observation(&first, U::Fault(AttemptFault::Startup)));
    assert_eq!(
        complete(&mut s, &first, json!({"error":mint_random_hex(8).unwrap()}))["state"],
        "READY"
    );
    f.db()
        .execute("UPDATE order_attempts SET retry_ms=1", [])
        .unwrap();
    drop(s);
    let mut s = f.open();
    let stopped = internal(&mut s, W::Next);
    assert_eq!(stopped["reason"], "retry_cost_unknown", "{stopped}");
    assert!(internal(&mut s, W::Next).is_null());
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["orders"][0]["state"], "WAITING");
    assert!(board["orders"][0]["run"].is_null());
    for table in [
        "work_runs",
        "run_environments",
        "order_attempts",
        "work_retry_attempts",
    ] {
        assert_eq!(
            f.db()
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1,
            "{table}"
        );
    }
    let history = user(&mut s, "a", json!({"action":"run.history"}));
    let charge = &history["items"][0]["attempt"]["retry"];
    assert_eq!(charge["extra"], false, "{charge}");
    assert_eq!(charge["phase"], "unsent");
    assert_eq!(charge["spent_micros"], 0);
    assert_eq!(charge["cap_micros"], 1000);
    write(&mut s, "a", goal());
    let other = internal(&mut s, W::Next);
    assert!(other["run"].is_string());
    assert_ne!(other["order_id"], first["order_id"]);
}

#[test]
fn v22_before_send_recovers_with_the_original_order_then_waits_for_the_same_dependency() {
    let (f, mut s) = setup();
    let first = internal(&mut s, W::Next);
    drop(s);
    let mut s = f.open();
    let pending = internal(&mut s, W::Recover);
    assert_eq!(pending[0]["reply"]["error"], "interrupted_before_send");
    assert_eq!(finish(&mut s, &first)["state"], "READY");
    assert_eq!(state(&f, &first), "interrupted");
    assert!(internal(&mut s, W::Next).is_null());
    assert!(internal(&mut s, W::RetryDeadline).as_u64().is_some());
    f.db()
        .execute("UPDATE order_attempts SET retry_ms=1", [])
        .unwrap();
    assert_eq!(internal(&mut s, W::RetryDeadline), 0);
    assert!(internal(&mut s, W::RetryDeadline).is_null());
    let second = internal(&mut s, W::Next);
    assert_eq!(second["order_id"], first["order_id"]);
    assert_ne!(second["run"], first["run"]);
    assert!(s
        .execute_control(ControlCommand::Work(observation(&first, U::Sending(None))))
        .is_err());
    internal(&mut s, W::Recover);
    assert_eq!(finish(&mut s, &second)["state"], "WAITING");
    assert_eq!(state(&f, &second), "waiting");
    let history = user(&mut s, "a", json!({"action":"run.history"}));
    assert_eq!(history["items"][0]["attempt"]["retry"]["extra"], false);
    assert_eq!(history["items"][1]["attempt"]["retry"]["extra"], true);
    assert_eq!(history["items"][1]["attempt"]["retry"]["spent_micros"], 0);
    let board = user(&mut s, "a", json!({"action":"list"}));
    let root = &board["orders"][0];
    assert_eq!(root["note"], "host_unavailable_review_required");
    assert!(root["question_id"].is_string() && root["reconciliation"].is_null());
    assert!(internal(&mut s, W::RetryDeadline).is_null());
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn v22_sent_unknown_is_fenced_before_recovery_and_cannot_be_dispatched_twice() {
    let (f, mut s) = setup();
    let job = internal(&mut s, W::Next);
    sent(&mut s, &job);
    assert!(s
        .execute_control(ControlCommand::Work(observation(&job, U::Sending(None))))
        .is_err());
    drop(s);
    let mut s = f.open();
    let pending = internal(&mut s, W::Recover);
    assert_eq!(pending[0]["host_group"], 23456);
    assert_eq!(
        pending[0]["reply"]["error"],
        "delivery_unknown_verify_receipt"
    );
    assert!(s
        .execute_control(ControlCommand::Work(observation(&job, U::Authorize)))
        .is_err());
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(finish(&mut s, &job)["state"], "WAITING");
    assert_eq!(state(&f, &job), "unknown");
    assert!(internal(&mut s, W::Next).is_null());
    assert!(internal(&mut s, W::Recover).as_array().unwrap().is_empty());
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["orders"][0]["reconciliation"], job["run"]);
    assert!(board["orders"][0]["question_id"].is_null());
    let mut request = json!({"action":"run.reconcile","expected_instance":board["instance"],
        "version":board["version"],"request_id":"checked","run":job["run"],"id":job["order_id"],
        "no_effect":true,"note":"Checked the original request, no effect"});
    for (k, v) in [
        ("no_effect", json!(false)),
        ("run", json!("stale")),
        ("expected_instance", json!("recreated")),
        ("note", json!("")),
        ("action", json!("answer")),
    ] {
        let original = request[k].clone();
        request[k] = v;
        assert!(s
            .execute_control(ControlCommand::Work(W::User {
                project: "a".into(),
                request: request.clone()
            }))
            .is_err());
        request[k] = original;
        assert!(internal(&mut s, W::Next).is_null());
    }
    let receipt = user(&mut s, "a", request.clone());
    assert_eq!(user(&mut s, "a", request), receipt);
    let resumed = internal(&mut s, W::Next);
    assert_eq!(resumed["order_id"], job["order_id"]);
    assert_ne!(resumed["run"], job["run"]);
    assert!(internal(&mut s, W::Next).is_null());
}

fn reject_revision(s: &mut Store, upstream: &Value) {
    let before = user(s, "a", json!({"action":"list"}));
    let result = s.execute_control(ControlCommand::Work(W::User {
        project: "a".into(),
        request: json!({"action":"revise","expected_instance":before["instance"],
                        "version":before["version"],"request_id":"revise-upstream",
                        "id":upstream,"outcome":"new plan","acceptance":"new test"}),
    }));
    assert_eq!(
        result.err().unwrap().code(),
        "work_receipt_requires_reconciliation"
    );
    let after = user(s, "a", json!({"action":"list"}));
    assert_eq!(after["version"], before["version"]);
    assert_eq!(after["orders"], before["orders"]);
    assert!(internal(s, W::Next).is_null());
}

fn lose_receipt(s: &mut Store, job: &Value) {
    sent(s, job);
    internal(s, observation(job, U::Fault(AttemptFault::Lost)));
    assert_eq!(
        complete(s, job, json!({"error":"transport lost"}))["state"],
        "WAITING"
    );
}

#[test]
fn v22_unknown_child_cannot_prompt_parent_or_be_bypassed_by_a_revision() {
    let (_f, mut s) = setup();
    let parent = internal(&mut s, W::Next);
    let delegated = complete(
        &mut s,
        &parent,
        json!({
            "action":"wait","note":"delegated","actions":[
              {"action":"create","owner":"2","scope":"parser","outcome":"fix","acceptance":"test"}
            ]
        }),
    );
    assert_eq!(delegated["state"], "WAITING");
    let child = internal(&mut s, W::Next);
    assert_eq!(child["owner"], "2");
    lose_receipt(&mut s, &child);
    assert!(internal(&mut s, W::Next).is_null());
    reject_revision(&mut s, &parent["order_id"]);
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["orders"][1]["reconciliation"], child["run"]);
    write(
        &mut s,
        "a",
        json!({"action":"cancel","id":child["order_id"]}),
    );
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["orders"][1]["state"], "CANCELLED");
}

#[test]
fn v22_reopening_a_dependency_cannot_hide_an_unknown_receipt() {
    let (_f, mut s) = setup();
    let first = internal(&mut s, W::Next);
    let mut dependent = goal();
    dependent["depends_on"] = json!([first["order_id"]]);
    let second = write(&mut s, "a", dependent);
    complete(
        &mut s,
        &first,
        json!({"action":"submit","evidence":"checked"}),
    );
    write(
        &mut s,
        "a",
        json!({"action":"accept","id":first["order_id"],"note":"verified"}),
    );
    let next = internal(&mut s, W::Next);
    assert_eq!(next["order_id"], second["id"]);
    lose_receipt(&mut s, &next);
    reject_revision(&mut s, &first["order_id"]);
    let board = user(&mut s, "a", json!({"action":"list"}));
    write(
        &mut s,
        "a",
        json!({"action":"run.reconcile","expected_instance":board["instance"],
          "id":second["id"],"run":next["run"],"no_effect":true,"note":"Checked the original operation"}),
    );
    assert_eq!(internal(&mut s, W::Next)["order_id"], second["id"]);
}

#[test]
fn v22_failed_claim_leaves_no_run_and_failed_commit_replays_only_the_staged_receipt() {
    let (f, mut s) = setup();
    let db = f.db();
    db.execute_batch("CREATE TRIGGER reject_claim BEFORE INSERT ON order_attempts BEGIN SELECT RAISE(ABORT,'reject'); END;").unwrap();
    assert!(s.execute_control(ControlCommand::Work(W::Next)).is_err());
    for table in ["work_runs", "order_attempts", "run_environments"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    db.execute_batch("DROP TRIGGER reject_claim").unwrap();
    let job = internal(&mut s, W::Next);
    sent(&mut s, &job);
    let run = job["run"].as_str().unwrap().to_owned();
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"submit","evidence":"verified once"}),
        },
    );
    db.execute_batch("CREATE TRIGGER reject_end BEFORE UPDATE OF ended_ms ON work_runs BEGIN SELECT RAISE(ABORT,'reject'); END;").unwrap();
    assert!(s
        .execute_control(ControlCommand::Work(W::Finish { run }))
        .is_err());
    assert_eq!(state(&f, &job), "sent");
    assert_eq!(
        user(&mut s, "a", json!({"action":"list"}))["orders"][0]["state"],
        "RUNNING"
    );
    db.execute_batch("DROP TRIGGER reject_end").unwrap();
    drop(s);
    let mut s = f.open();
    assert_eq!(
        internal(&mut s, W::Recover)[0]["reply"]["evidence"],
        "verified once"
    );
    assert_eq!(finish(&mut s, &job)["state"], "SUBMITTED");
    assert_eq!(state(&f, &job), "completed");
    assert!(internal(&mut s, W::Recover).as_array().unwrap().is_empty());
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(
        db.query_row("SELECT count(*) FROM work_runs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

fn claim_git(s: &mut Store, tree: &str) -> Value {
    let schedule = |git_input| W::Schedule {
        installed: vec!["codex"],
        deferred: vec![],
        reserved: None,
        git_input,
    };
    let first = internal(s, schedule(None));
    let target = &first["probe_git"];
    assert!(target["owner"].is_string(), "{first}");
    let id = mint_random_hex(20).unwrap();
    let input = json!({"head":id,"tree":tree,"base":id});
    internal(s, schedule(Some(json!({"target":target, "input":input}))))
}

fn fail_before_send(f: &Fixture, s: &mut Store, job: &Value) -> Value {
    internal(s, observation(job, U::Fault(AttemptFault::Startup)));
    let closed = complete(s, job, json!({"error":mint_random_hex(8).unwrap()}));
    f.db()
        .execute(
            "UPDATE order_attempts SET retry_ms=1 WHERE retry_ms IS NOT NULL",
            [],
        )
        .unwrap();
    closed
}

#[test]
fn retry_git_tree_and_authorized_requirement_control_the_first_attempt() {
    for mode in ["same", "tree", "revise", "reopen"] {
        let (f, mut s) = setup();
        let board = user(&mut s, "a", json!({"action":"list"}));
        let order = &board["orders"][0];
        write(
            &mut s,
            "a",
            json!({"action":"run.retry_limit","expected_instance":board["instance"],
            "id":order["id"],"currency":"CNY","cap_micros":1}),
        );
        let first_tree = mint_random_hex(20).unwrap();
        let job = claim_git(&mut s, &first_tree);
        assert!(job["run"].is_string(), "{job}");
        assert_eq!(fail_before_send(&f, &mut s, &job)["state"], "READY");
        if matches!(mode, "revise" | "reopen") {
            let mut req = json!({"action":"revise","id":order["id"],"outcome":order["outcome"],"acceptance":order["acceptance"]});
            if mode == "revise" {
                req["input_baseline"] = json!(mint_random_hex(16).unwrap());
            }
            write(&mut s, "a", req);
        }
        let tree = if mode == "tree" {
            mint_random_hex(20).unwrap()
        } else {
            first_tree.clone()
        };
        let next = claim_git(&mut s, &tree);
        let log = user(&mut s, "a", json!({"action":"run.history"}));
        assert_eq!(log["items"][0]["claim"]["git_input"]["tree"], first_tree);
        if matches!(mode, "same" | "reopen") {
            assert_eq!(next["reason"], "retry_cost_unknown", "{mode}: {next}");
            assert_eq!(log["items"].as_array().unwrap().len(), 1);
        } else {
            assert!(next["run"].is_string(), "{mode}: {next}");
            assert_eq!(log["items"][1]["attempt"]["retry"]["extra"], false);
        }
    }
}

#[test]
fn retry_upgrade_preserves_legacy_interruption_and_currency_when_withdrawn() {
    let (f, mut s) = setup();
    let first = internal(&mut s, W::Next);
    assert_eq!(fail_before_send(&f, &mut s, &first)["state"], "READY");
    drop(s);
    let db = f.db();
    db.execute_batch(include_str!("../fixtures/remove-writer-68.sql"))
        .unwrap();
    db.execute_batch(include_str!("../fixtures/remove-writer-67.sql"))
        .unwrap();
    db.execute_batch(include_str!("../fixtures/remove-writer-66.sql"))
        .unwrap();
    db.execute_batch(include_str!("../fixtures/remove-writer-65.sql"))
        .unwrap();
    db.execute_batch(include_str!("../fixtures/remove-writer-64.sql"))
        .unwrap();
    db.execute("UPDATE mpa_format SET min_writer=63 WHERE slot=1", [])
        .unwrap();
    drop(db);
    let mut s = f.open();
    let board = user(&mut s, "a", json!({"action":"list"}));
    let mut req = json!({"action":"run.retry_limit","expected_instance":board["instance"],
        "id":first["order_id"],"currency":"CNY","cap_micros":1});
    write(&mut s, "a", req.clone());
    req["cap_micros"] = Value::Null;
    let cleared = write(&mut s, "a", req.clone());
    assert_eq!(cleared["revision"], 2);
    assert!(cleared["cap_micros"].is_null());
    req["currency"] = json!("USD");
    req["version"] = cleared["version"].clone();
    req["request_id"] = json!(mint_random_hex(16).unwrap());
    assert!(s
        .execute_control(ControlCommand::Work(W::User {
            project: "a".into(),
            request: req
        }))
        .is_err());
    let next = internal(&mut s, W::Next);
    assert!(next["run"].is_string(), "{next}");
    let log = user(&mut s, "a", json!({"action":"run.history"}));
    assert_eq!(log["items"][1]["attempt"]["retry"]["extra"], true, "{log}");
}

#[test]
fn retry_legacy_interruption_only_charges_a_revisited_requirement_after_upgrade() {
    let (f, mut s) = setup();
    let first = internal(&mut s, W::Next);
    assert_eq!(fail_before_send(&f, &mut s, &first)["state"], "READY");
    drop(s);
    let db = f.db();
    db.execute_batch(include_str!("../fixtures/remove-writer-68.sql"))
        .unwrap();
    db.execute_batch(include_str!("../fixtures/remove-writer-67.sql"))
        .unwrap();
    db.execute_batch(include_str!("../fixtures/remove-writer-66.sql"))
        .unwrap();
    db.execute_batch(include_str!("../fixtures/remove-writer-65.sql"))
        .unwrap();
    db.execute_batch(include_str!("../fixtures/remove-writer-64.sql"))
        .unwrap();
    db.execute("UPDATE mpa_format SET min_writer=63 WHERE slot=1", [])
        .unwrap();
    drop(db);
    let mut s = f.open();
    let b = user(&mut s, "a", json!({"action":"list"}));
    let order = &b["orders"][0];
    let id = &order["id"];
    write(
        &mut s,
        "a",
        json!({"action":"run.retry_limit","expected_instance":b["instance"],
        "id":id,"currency":"CNY","cap_micros":1}),
    );
    let original = json!({"action":"revise","id":id,"outcome":order["outcome"],"acceptance":order["acceptance"]});
    write(&mut s, "a", original.clone());
    assert_eq!(internal(&mut s, W::Next)["reason"], "retry_cost_unknown");
    let mut changed = original.clone();
    changed["outcome"] = json!(mint_random_hex(8).unwrap());
    write(&mut s, "a", changed);
    drop(s);
    let mut s = f.open();
    let job = internal(&mut s, W::Next);
    assert!(job["run"].is_string(), "{job}");
    let history = user(&mut s, "a", json!({"action":"run.history"}));
    assert_eq!(history["items"][1]["attempt"]["retry"]["extra"], false);
    fail_before_send(&f, &mut s, &job);
    write(&mut s, "a", original);
    assert_eq!(internal(&mut s, W::Next)["reason"], "retry_cost_unknown");
}

#[test]
fn retry_cancel_before_recovery_never_resettles_or_releases_an_active_worker() {
    for staged in [false, true] {
        let (f, mut s) = setup();
        let job = internal(&mut s, W::Next);
        sent(&mut s, &job);
        let run = job["run"].as_str().unwrap();
        if staged {
            internal(
                &mut s,
                W::Stage {
                    run: run.into(),
                    result: json!({"action":"wait","note":mint_random_hex(8).unwrap()}),
                },
            );
        }
        write(&mut s, "a", json!({"action":"cancel","id":job["order_id"]}));
        let status = || {
            f.db().query_row(
            "SELECT t.phase,t.closed_ms,w.ended_ms IS NULL FROM work_retry_attempts t JOIN work_runs w ON w.id=t.run WHERE t.run=?",
            [run],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,bool>(2)?))
        ).unwrap()
        };
        let closed = status();
        assert_eq!(closed.0, "unknown");
        assert!(closed.2);
        drop(s);
        let mut s = f.open();
        let pending = internal(&mut s, W::Recover);
        assert_eq!(pending.as_array().unwrap().len(), 1);
        assert_eq!(status(), closed);
        assert_eq!(finish(&mut s, &job)["state"], "CANCELLED");
        assert_eq!(status(), (closed.0, closed.1, false));
        assert!(internal(&mut s, W::Recover).as_array().unwrap().is_empty());
        assert_eq!(state(&f, &job), "cancelled");
        assert!(internal(&mut s, W::Next).is_null());
    }
}
