//! Faults at actual SQLite commit boundaries. No host is run. Each restart
//! reopens the mailbox and explicitly drives the relevant recovery command.
use super::*;
use agent_channel::orchestrator::environment::{AttemptUpdate as U, RunUpdate};

fn abort(f: &Fixture, s: &mut Store, edge: &str, command: W) {
    let db = f.db();
    db.execute_batch(&format!(
        "CREATE TRIGGER cut AFTER {edge} BEGIN SELECT RAISE(ABORT,'v22_cut'); END"
    ))
    .unwrap();
    let error = s
        .execute_control(ControlCommand::Work(command))
        .err()
        .unwrap();
    assert_eq!(error.code(), "storage_error");
    assert!(error.to_string().contains("v22_cut"), "{error}");
    db.execute_batch("DROP TRIGGER cut").unwrap();
}

#[test]
fn v22_root_receipt_abort_leaves_no_dispatch_and_the_original_key_can_retry() {
    let (f, mut s) = setup();
    let before = board(&mut s);
    let mut request = task(&mint_random_hex(12).unwrap());
    request["version"] = before["version"].clone();
    request["request_id"] = json!("v22-create");
    // Fail only after the order, its dispatch and its replay receipt exist.
    abort(
        &f,
        &mut s,
        "INSERT ON work_log WHEN NEW.request_id='v22-create'
             AND EXISTS(SELECT 1 FROM order_dispatch WHERE order_id=NEW.response->>'id')",
        W::User {
            project: "a".into(),
            request: request.clone(),
        },
    );
    drop(s);
    let mut s = f.open();
    assert_eq!(internal(&mut s, W::Recover), json!([]));
    assert_eq!(board(&mut s)["version"], before["version"]);
    assert_eq!(board(&mut s)["orders"], json!([]));
    assert!(next(&mut s).is_null());
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM work_log WHERE request_id='v22-create'"
        ),
        0
    );
    for table in [
        "order_dispatch",
        "work_runs",
        "order_attempts",
        "run_environments",
        "order_events",
    ] {
        assert_eq!(
            count(&f, &format!("SELECT count(*) FROM {table}")),
            0,
            "{table}"
        );
    }
    let receipt = call(&mut s, request.clone()).unwrap();
    assert_eq!(call(&mut s, request).unwrap(), receipt);
    assert_eq!(board(&mut s)["orders"].as_array().unwrap().len(), 1);
    assert_eq!(next(&mut s)["order_id"], receipt["id"]);
    assert!(next(&mut s).is_null());
    assert_eq!(count(&f, "SELECT count(*) FROM order_dispatch"), 1);
    assert_eq!(count(&f, "SELECT count(*) FROM work_runs"), 1);
}

fn observe(job: &Value, signal: U) -> W {
    W::ObserveRun {
        run: job["run"].as_str().unwrap().to_owned(),
        update: RunUpdate::Attempt(signal),
    }
}

#[test]
fn v22_aborted_send_marker_retries_the_same_dispatch_without_reusing_the_claim() {
    let (f, mut s) = setup();
    let root = write(&mut s, "a", task(&mint_random_hex(12).unwrap()));
    let first = next(&mut s);
    internal(&mut s, observe(&first, U::Prepared(23456)));
    abort(
        &f,
        &mut s,
        "UPDATE OF state ON order_attempts WHEN NEW.state='sent'",
        observe(&first, U::Sending(None)),
    );
    drop(s);
    let mut s = f.open();
    let lost = internal(&mut s, W::Recover);
    assert_eq!(lost.as_array().unwrap().len(), 1);
    assert_eq!(lost[0]["run"], first["run"]);
    assert_eq!(lost[0]["host_group"], 23456);
    assert_eq!(lost[0]["reply"]["error"], "interrupted_before_send");
    let closed = internal(
        &mut s,
        W::Finish {
            run: first["run"].as_str().unwrap().into(),
        },
    );
    assert_eq!(closed["state"], "READY");
    drop(s);
    // Advance only the stored retry deadline, never a product or host clock.
    assert_eq!(
        f.db()
            .execute(
                "UPDATE order_attempts SET retry_ms=1
          WHERE state='interrupted' AND retry_ms IS NOT NULL AND ended_ms IS NOT NULL",
                []
            )
            .unwrap(),
        1
    );
    let mut s = f.open();
    assert_eq!(internal(&mut s, W::Recover), json!([]));
    assert_eq!(internal(&mut s, W::RetryDeadline), 0);
    let retry = next(&mut s);
    assert_eq!(retry["order_id"], root["id"]);
    assert_ne!(retry["run"], first["run"]);
    assert!(s
        .execute_control(ControlCommand::Work(observe(&first, U::Sending(None))))
        .is_err());
    internal(&mut s, observe(&retry, U::Sending(None)));
    submit(&mut s, &retry);
    assert!(next(&mut s).is_null());
    assert_eq!(count(&f, "SELECT count(*) FROM order_dispatch"), 1);
    assert_eq!(count(&f, "SELECT count(*) FROM order_attempts"), 2);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_attempts a JOIN order_attempts b
        USING(uid,order_id,round,identity) WHERE a.state='interrupted' AND b.state='completed'"
        ),
        1
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE kind='root_submitted'"
        ),
        1
    );
}

fn tick() -> W {
    delegation(json!({"action":"tick","reports":true}))
}

fn reopen(f: &Fixture) -> Store {
    let mut s = f.open();
    assert_eq!(internal(&mut s, W::Recover), json!([]));
    internal(
        &mut s,
        delegation(json!({"action":"recover_turns","recovery":true})),
    );
    assert!(next(&mut s).is_null());
    s
}

#[test]
fn v22_lost_wake_and_aborted_publish_then_ack_only_recover_one_local_card() {
    let (f, mut s) = setup();
    let root = write(&mut s, "a", task(&mint_random_hex(12).unwrap()));
    let job = next(&mut s);
    internal(&mut s, observe(&job, U::Sending(None)));
    submit(&mut s, &job);
    // Discard the notification wake after the real completion transaction.
    drop(s);
    let pending = "SELECT count(*) FROM order_events WHERE kind='root_submitted'
        AND state='pending' AND visible_ref IS NULL AND ack_ms IS NULL";
    assert_eq!(count(&f, pending), 1);
    assert_eq!(count(&f, "SELECT count(*) FROM personal_turns"), 0);

    let mut s = reopen(&f);
    abort(
        &f,
        &mut s,
        "UPDATE ON order_events WHEN NEW.state='visible'",
        tick(),
    );
    assert_eq!(count(&f, pending), 1);
    assert_eq!(count(&f, "SELECT count(*) FROM personal_turns"), 0);
    drop(s);
    let mut s = reopen(&f);
    assert_eq!(internal(&mut s, tick())["reports"], true);
    let card = |s: &mut Store| {
        let page = internal(s, delegation(json!({"action":"personal.list"})));
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        page["items"][0].clone()
    };
    let first = card(&mut s);
    assert_eq!(first["status"], "done");
    assert_eq!(first["source"], "order_result");
    assert!(first["starts"].is_null());
    let receipt = &first["order_receipt"];
    assert_eq!(receipt["status"], "current");
    assert_eq!(receipt["order_id"], root["id"]);
    assert_eq!(receipt["submission"]["run"], job["run"]);
    abort(
        &f,
        &mut s,
        "UPDATE ON order_events WHEN NEW.state='acked'",
        tick(),
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM order_events WHERE state='visible' AND ack_ms IS NULL"
        ),
        1
    );
    drop(s);
    for expected_ack in [true, false] {
        let mut s = reopen(&f);
        assert_eq!(internal(&mut s, tick())["reports"] == true, expected_ack);
        assert_eq!(card(&mut s), first);
        assert_eq!(
            count(
                &f,
                "SELECT count(*) FROM order_events e JOIN personal_turns p
            ON e.seq=p.body->>'result_event' AND e.visible_ref=p.request_id
            WHERE e.state='acked' AND e.ack_ms IS NOT NULL"
            ),
            1
        );
        for table in [
            "order_dispatch",
            "work_runs",
            "order_attempts",
            "order_events",
            "personal_turns",
        ] {
            assert_eq!(
                count(&f, &format!("SELECT count(*) FROM {table}")),
                1,
                "{table}"
            );
        }
        assert_eq!(count(&f, "SELECT count(*) FROM chat_sessions"), 0);
    }
}
