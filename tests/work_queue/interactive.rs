use super::*;

fn setup() -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let job = internal(&mut s, W::Next);
    (f, s, job)
}
fn tool(s: &mut Store, job: &Value, r: Value) -> Result<Value, String> {
    s.execute_control(ControlCommand::Work(W::Interact {
        run: job["run"].as_str().unwrap().into(),
        actor: job["owner"].as_str().unwrap().into(),
        request: r,
        observed: Value::Null,
    }))
    .map(|o| o.value)
    .map_err(|e| e.code().into())
}
fn selected(s: &mut Store, job: &Value) -> Value {
    internal(
        s,
        W::InteractionDecision {
            run: job["run"].as_str().unwrap().into(),
        },
    )
}
#[test]
fn interactive_unicode_evidence_survives_confirmation_replay_and_board_completion() {
    let (f, mut s, job) = setup();
    let report = "界🟩".repeat(2048);
    let draft =
        |value: &str| json!({"action":"preview","result":{"action":"submit","evidence":value}});
    assert_eq!(
        tool(&mut s, &job, draft(&(report.clone() + "a"))).unwrap_err(),
        "evidence_too_long"
    );
    assert!(selected(&mut s, &job).is_null());
    let mut send = draft(&report);
    let preview = tool(&mut s, &job, send.clone()).unwrap();
    send["review_id"] = preview["review_id"].clone();
    send["request_id"] = json!("confirm-one");
    send["action"] = json!("confirm");
    let mut altered = send.clone();
    altered["result"]["evidence"] = json!("🟩界".repeat(2048));
    assert_eq!(
        tool(&mut s, &job, altered).unwrap_err(),
        "work_preview_changed"
    );
    let ack = tool(&mut s, &job, send.clone()).unwrap();
    assert_eq!(ack["status"], "accepted");
    drop(s);
    let mut s = f.open();
    assert_eq!(tool(&mut s, &job, send).unwrap(), ack);
    let chosen = selected(&mut s, &job);
    assert_eq!(chosen["result"]["evidence"], report);
    assert_eq!(
        complete(&mut s, &job, chosen["result"].clone())["state"],
        "SUBMITTED"
    );
    assert_eq!(
        user(&mut s, "a", json!({"action":"list"}))["orders"][0]["result"],
        report
    );
}

#[test]
fn interactive_preview_rolls_back_batches_then_accepts_one_request_and_commits_one_receipt() {
    let (f, mut s, job) = setup();
    let live = |s: &mut Store| tool(s, &job, json!({"action":"read"})).unwrap();
    let board = live(&mut s);
    let progress = json!({"action":"progress","text":"outlining","request_id":"one"});
    let ack = tool(&mut s, &job, progress.clone()).unwrap();
    assert_eq!(ack["status"], "recorded");
    assert_eq!(tool(&mut s, &job, progress.clone()).unwrap(), ack);
    assert_eq!(live(&mut s)["receipts"][0], ack);
    assert_eq!(
        user(&mut s, "a", json!({"action":"list"}))["orders"][0]["progress"]["text"],
        "outlining"
    );
    let mut board = board;
    board["orders"][0]["progress"] = live(&mut s)["orders"][0]["progress"].clone();
    assert_eq!(
        selected(&mut s, &job)["result"]["error"],
        "interactive_result_not_confirmed"
    );
    let create = |name: &str| json!({"action":"create","ref":name,"owner":"2","outcome":name,"scope":name,"acceptance":"checks"});
    let mut draft = json!({"action":"preview","result":{"action":"wait","note":"review","actions":[create("first"),create("second")]}});
    draft["result"]["actions"][1]["depends_on"] = json!(["missing"]);
    assert!(tool(&mut s, &job, draft.clone()).is_err());
    draft["result"]["actions"][1]["depends_on"] = json!(["first"]);
    let checked = tool(&mut s, &job, draft.clone()).unwrap();
    assert_eq!(checked["status"], "preflight");
    assert_eq!(live(&mut s)["orders"], board["orders"]);
    draft["action"] = json!("confirm");
    draft["review_id"] = checked["review_id"].clone();
    draft["request_id"] = json!("two");
    let mut changed = draft.clone();
    changed["result"]["note"] = json!("different");
    assert_eq!(
        tool(&mut s, &job, changed.clone()).unwrap_err(),
        "work_preview_changed"
    );
    let receipt = tool(&mut s, &job, draft.clone()).unwrap();
    assert_eq!(receipt["status"], "accepted");
    assert!(tool(&mut s, &job, changed).is_err());
    drop(s);
    let mut s = f.open();
    assert_eq!(tool(&mut s, &job, draft).unwrap(), receipt);
    assert_eq!(live(&mut s)["orders"], board["orders"]);
    assert_eq!(
        tool(
            &mut s,
            &job,
            json!({"action":"progress","text":"late","request_id":"three"})
        )
        .unwrap_err(),
        "run_submission_locked"
    );
    let final_result = selected(&mut s, &job);
    assert_eq!(
        complete(&mut s, &job, final_result["result"].clone())["state"],
        "WAITING"
    );
    let view = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(view["orders"].as_array().unwrap().len(), 3);
    assert_eq!(view["orders"][2]["depends_on"][0], view["orders"][1]["id"]);
    let completed = user(
        &mut s,
        "a",
        json!({"action":"run.receipt","ticket":receipt["ticket"]}),
    );
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["outcome"]["version"], view["version"]);
    assert!(tool(&mut s, &job, progress).is_err());
    let child = internal(&mut s, W::Next);
    assert_eq!(
        tool(
            &mut s,
            &child,
            json!({"action":"receipt","ticket":receipt["ticket"]})
        )
        .unwrap_err(),
        "work_receipt_not_found"
    );
}

#[test]
fn v22_confirmed_non_git_delivery_replays_locally_after_a_connected_host_dies() {
    use agent_channel::orchestrator::environment::{AttemptUpdate, RunUpdate};
    let (f, mut s, job) = setup();
    liveness::sent(&mut s, &job);
    let run = job["run"].as_str().unwrap().to_owned();
    internal(
        &mut s,
        W::ObserveRun {
            run: run.clone(),
            update: RunUpdate::Attempt(AttemptUpdate::Connected(Some(23456))),
        },
    );
    let mut ask = json!({"action":"preview","result":{"action":"submit","evidence":"first"}});
    ask["review_id"] = tool(&mut s, &job, ask.clone()).unwrap()["review_id"].clone();
    ask["request_id"] = json!("original");
    ask["action"] = json!("confirm");
    let ticket = tool(&mut s, &job, ask).unwrap();
    drop(s);
    let mut s = f.open();
    assert_eq!(
        internal(&mut s, W::Recover)[0]["reply"]["evidence"],
        "first"
    );
    assert_eq!(internal(&mut s, W::Finish { run })["state"], "SUBMITTED");
    assert!(internal(&mut s, W::Recover).as_array().unwrap().is_empty());
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(
        user(
            &mut s,
            "a",
            json!({"action":"run.receipt","ticket":ticket["ticket"]})
        )["status"],
        "completed"
    );
}

#[test]
fn interactive_accepted_request_survives_daemon_failure_without_inventing_a_delivery() {
    let (f, mut s, job) = setup();
    let mut ask = json!({"action":"preview","result":{"action":"submit","evidence":"first"}});
    let review = tool(&mut s, &job, ask.clone()).unwrap();
    ask["review_id"] = review["review_id"].clone();
    ask["request_id"] = json!("key");
    ask["action"] = json!("confirm");
    let ticket = tool(&mut s, &job, ask).unwrap();
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    let failed = internal(
        &mut s,
        W::Finish {
            run: job["run"].as_str().unwrap().into(),
        },
    );
    assert_eq!(failed["state"], "FAILED");
    let receipt = user(
        &mut s,
        "a",
        json!({"action":"run.receipt","ticket":ticket["ticket"]}),
    );
    assert_eq!(receipt["status"], "failed");
    assert_eq!(receipt["next"], "inspect_run_and_retry");
    assert!(receipt["snapshot_id"].is_null());
}
