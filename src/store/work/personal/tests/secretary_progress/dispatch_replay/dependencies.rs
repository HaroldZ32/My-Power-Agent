use super::*;
mod english;
mod ordinals;

const REQUEST: &str = "请先给 delta 项目下单，做导出功能，验收后再给 omega 项目下单，做导入功能。";

fn create(item: u64, project: &str) -> Value {
    json!({"action":"create", "project":project,"item":item,
        "work_kind":"read_only","scope":"Export","acceptance":"Report","verification":"Inspect"})
}

fn ordered() -> (Store, Value) {
    ordered_in(store(), create(1, "delta"))
}

fn projects(s: &mut Store) {
    team(s, "delta");
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    // Use a real disposable roster so reopening also checks the writer fence.
    s.execute_control(ControlCommand::SpawnAgent {
        id: "8921".into(),
        name: "Alex".into(),
        token_hash: sha256_hex("8921"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    director::replace_appointment(
        &s.db,
        Some("8921"),
        &json!({"level":2,"projects":{"delta":uid}}),
    )
    .unwrap();
    second_team(s, true);
}

fn ordered_in(mut s: Store, args: Value) -> (Store, Value) {
    projects(&mut s);
    ask(&s.db, "long", REQUEST);
    let first = next(&mut s, "long", args);
    assert_eq!(first["result"]["items"], 2, "{first}");
    assert_eq!(first["result"]["item"], 1, "{first}");
    let turn = receipt(&s.db, "long").unwrap();
    assert_eq!(turn["status"], "done");
    assert!(first["resume"].is_null());
    assert!(launch(&s.db, "long").is_err());
    assert!(current(&s, "omega").orders.is_empty());
    assert_eq!(turn["dispatch_wait"][0]["order"], first["result"]["goal"]);
    assert_eq!(turn["dispatch_wait"][0]["item"], 2);
    let home = list(&s.db, &json!({})).unwrap();
    assert_eq!(home["items"][0]["dispatch_wait"], turn["dispatch_wait"]);
    assert_eq!(count(&s.db,"SELECT count(*) FROM order_events WHERE kind='dispatch_dependency' AND state='pending'"),1);
    (s, first)
}

pub(super) fn write(s: &mut Store, project: &str, mut op: Value) -> Result<()> {
    op["version"] = json!(current(s, project).version);
    op["request_id"] = json!(mint_random_hex(16)?);
    let tx = s.db.transaction()?;
    Store::work_tx(&tx, project, "0", &op, None)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn submit(s: &mut Store) {
    let job = s.next_work(None).unwrap().value;
    assert_eq!(job["project"], "delta", "{job}");
    let run = field(&job, "run").unwrap().to_owned();
    s.execute_control(ControlCommand::Work(WorkCommand::Stage {
        run: run.clone(),
        result: json!({"action":"submit","evidence":"export checked"}),
    }))
    .unwrap();
    let done = s.finish_work(&run, false).unwrap().value;
    assert_eq!(done["state"], "SUBMITTED", "{done}");
}

fn decide(s: &mut Store, first: &Value, action: &str) -> Result<()> {
    write(
        s,
        "delta",
        json!({"action":action,"id":first["result"]["goal"],"note":"review"}),
    )
}

fn idle(s: &Store) {
    assert_eq!(recovery::tick(&s.db, i64::MAX).unwrap()["jobs"], json!([]));
    assert!(current(s, "omega").orders.is_empty());
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
        ),
        1
    );
}

fn resume_once(s: &mut Store) {
    let sync = s
        .secretary(&json!({"action":"tick","reports":true}))
        .unwrap()
        .value;
    assert_eq!(sync["reports"], true);
    let jobs = recovery::tick(&s.db, now_ms()).unwrap()["jobs"].clone();
    assert_eq!(jobs.as_array().map(Vec::len), Some(1), "{jobs}");
    let turn = &jobs[0]["turn"];
    assert_eq!(turn["request_id"], "long");
    assert_eq!(turn["continuation"]["dispatch_ready"]["item"], 2);
    assert_eq!(turn["continuation"]["dispatch_ready"]["project"], "omega");
    idle(s);
    launch(&s.db, "long").unwrap();
    let second = next(s, "long", create(2, "omega"));
    assert_eq!(second["result"]["item"], 2);
    assert!(second["resume"].is_null());
    assert_eq!(current(s, "omega").orders.len(), 1);
    assert_eq!(receipt(&s.db, "long").unwrap()["status"], "done");
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
        ),
        2
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'"
        ),
        0
    );
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM order_events WHERE kind='dispatch_dependency' AND state='acked'"
        ),
        1
    );
}

#[test]
fn cross_project_dispatch_waits_for_the_original_acceptance() {
    // Regression input from the queue-only client. A pending cross-project
    // item must never turn that old queue request into a runnable root.
    let (mut s, _) = ordered_in(
        store(),
        json!({"action":"create","project":"delta","dispatch":"queue","item":1}),
    );
    assert!(s.next_work(None).unwrap().value.is_null());
    idle(&s);
}

#[test]
fn v02_accepted_predecessor_resumes_the_remaining_item_after_two_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.sqlite3");
    let open = || Store::open(&path, 16, Default::default()).unwrap();
    let mut fresh = open();
    fresh.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/bench"},"version":0})).unwrap();
    let (s, first) = ordered_in(fresh, create(1, "delta"));
    drop(s);
    let mut s = open();
    recovery::recover_pending(&s.db).unwrap();
    idle(&s);
    submit(&mut s);
    idle(&s);
    decide(&mut s, &first, "rework").unwrap();
    idle(&s);
    submit(&mut s);
    idle(&s);
    let before = receipt(&s.db, "long").unwrap();
    // A closed first dispatch is a receipt, not a new grant with a timeout.
    s.db.execute(
        "UPDATE chat_requests SET expires_ms=0 WHERE id=?",
        [before["decision_id"].as_str().unwrap()],
    )
    .unwrap();
    decide(&mut s, &first, "accept").unwrap();
    drop(s);
    let mut s = open();
    recovery::recover_pending(&s.db).unwrap();
    recovery::recover_pending(&s.db).unwrap();
    assert_eq!(
        receipt(&s.db, "long").unwrap()["business"],
        before["business"]
    );
    resume_once(&mut s);
    recovery::recover_pending(&s.db).unwrap();
    assert_eq!(recovery::tick(&s.db, i64::MAX).unwrap()["jobs"], json!([]));
}

#[test]
fn v10_cross_project_dispatch_preserves_the_target_pause_and_replays_only_once() {
    let (mut s, first) = ordered();
    write(&mut s, "omega", json!({"action":"automatic","on":false})).unwrap();
    submit(&mut s);
    decide(&mut s, &first, "accept").unwrap();
    idle(&s);
    recovery::recover_pending(&s.db).unwrap();
    idle(&s);
    assert_eq!(
        receipt(&s.db, "long").unwrap()["dispatch_wait"][0]["accepted"],
        true
    );
    write(&mut s, "omega", json!({"action":"automatic","on":true})).unwrap();
    resume_once(&mut s);
}

#[test]
fn v03_cross_project_dispatch_cannot_follow_a_revoked_office_or_session() {
    for failure in ["manager", "session", "cancel"] {
        let (mut s, first) = ordered();
        if failure == "cancel" {
            decide(&mut s, &first, "cancel").unwrap();
        } else {
            submit(&mut s);
            if failure == "manager" {
                director::replace_appointment(&s.db, None, &json!({})).unwrap();
            } else {
                s.db.execute("DELETE FROM chat_sessions", []).unwrap();
            }
            decide(&mut s, &first, "accept").unwrap();
        }
        recovery::recover_pending(&s.db).unwrap();
        idle(&s);
        assert_eq!(
            receipt(&s.db, "long").unwrap()["status"],
            "interrupted",
            "{failure}"
        );
        assert_eq!(count(&s.db,"SELECT count(*) FROM order_events WHERE kind='dispatch_dependency' AND state='withheld'"),1);
    }
}

#[test]
fn v22_cross_project_wake_and_acceptance_share_the_transaction() {
    let (mut s, first) = ordered();
    submit(&mut s);
    s.db.execute_batch(
        "CREATE TEMP TRIGGER lose_dependency BEFORE UPDATE ON order_events
          WHEN NEW.kind='dispatch_dependency' BEGIN SELECT RAISE(ABORT,'power loss'); END;",
    )
    .unwrap();
    assert!(decide(&mut s, &first, "accept").is_err());
    assert_eq!(current(&s, "delta").orders[0].state, "SUBMITTED");
    idle(&s);
    s.db.execute_batch("DROP TRIGGER lose_dependency").unwrap();
    decide(&mut s, &first, "accept").unwrap();
    resume_once(&mut s);
}

#[test]
fn v02_cross_project_order_depends_on_the_users_link_not_the_models_chosen_item() {
    for (text, ordered) in [
        (REQUEST, true),
        ("Please assign export to project delta. Please strengthen project omega by adding tests.",false),
        ("Please assign export to project delta. Then, please assign import to project omega.",true),
        ("Please assign export to project delta. After acceptance, please assign import to project omega. Do not wait for a demo.",true),
        (
            "请先给 delta 项目下单做导出验收后再给 omega 项目下单做导入。",
            true,
        ),
        (
            "Please assign export to project delta then assign import to project omega.",
            true,
        ),
        (
            "请先给 delta 项目做导出，验收后，再给 omega 项目做导入。",
            true,
        ),
        (
            "请给 delta 项目下单做导出；另给 omega 项目下单做导入，然后补测试。",
            false,
        ),
        (
            "请给 delta 项目做导出；给 omega 项目做导入，不用等前一项。",
            false,
        ),
        (
            "Please assign export to project delta; then assign import to project omega.",
            true,
        ),
    ] {
        let mut s = store();
        projects(&mut s);
        ask(&s.db, "long", text);
        let p = propose(&s.db, "long", create(2, "omega"));
        if ordered {
            assert_eq!(p["reason"], "dispatch_dependency_pending", "{text}: {p}");
        } else {
            assert_eq!(p["state"], "waiting", "{text}: {p}");
        }
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_actions"), 0);
        assert!(current(&s, "omega").orders.is_empty());
    }
}

#[test]
fn v03_replacing_the_target_or_losing_the_upstream_receipt_cannot_wake_the_dispatch() {
    for mutation in ["recreated", "unknown", "mismatch", "reconcile"] {
        let (mut s, first) = ordered();
        submit(&mut s);
        if mutation == "recreated" {
            s.db.execute(
                "UPDATE project_instances SET uid='replacement' WHERE project='omega'",
                [],
            )
            .unwrap();
        } else if mutation == "mismatch" {
            s.db.execute(
                "UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.item',99) WHERE action='root'",
                [],
            )
            .unwrap();
        } else if mutation == "reconcile" {
            s.db.execute(
                "UPDATE chat_requests SET receipt=json_set(receipt,'$.reconcile_required',json('true'))",
                [],
            )
            .unwrap();
        } else {
            s.db.execute(
                "UPDATE dispatch_attempts SET state='unknown' WHERE action='root'",
                [],
            )
            .unwrap();
        }
        decide(&mut s, &first, "accept").unwrap();
        recovery::recover_pending(&s.db).unwrap();
        idle(&s);
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
        let turn = receipt(&s.db, "long").unwrap();
        assert_eq!(turn["status"], "interrupted");
        if mutation != "recreated" {
            assert_eq!(turn["reason"], "dispatch_dependency_unknown");
        }
    }
}

#[test]
fn v03_role_change_after_acceptance_cannot_redirect_the_deferred_item() {
    let (mut s, first) = ordered();
    submit(&mut s);
    decide(&mut s, &first, "accept").unwrap();
    assert_eq!(
        recovery::tick(&s.db, now_ms()).unwrap()["jobs"][0]["turn"]["request_id"],
        "long"
    );
    launch(&s.db, "long").unwrap();
    director::replace_appointment(&s.db, None, &json!({})).unwrap();
    let mut args = create(2, "omega");
    args["outcome"] = json!("Import");
    let p = propose(&s.db, "long", args);
    assert_eq!(p["reason"], "manager_context_changed", "{p}");
    idle(&s);
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
}

#[test]
fn v02_a_blocked_item_still_allows_an_independent_item_in_the_same_instruction() {
    let mut s = store();
    projects(&mut s);
    ask(
        &s.db,
        "long",
        "请分别给 delta 项目下单做导出，验收后再给 omega 项目下单做导入。另给 delta 项目下单补文档。",
    );
    let first = next(&mut s, "long", create(1, "delta"));
    assert_eq!(first["result"]["items"], 3);
    assert_eq!(first["resume"]["status"], "queued");
    launch(&s.db, "long").unwrap();
    let premature = propose(&s.db, "long", create(2, "omega"));
    assert_eq!(premature["reason"], "dispatch_dependency_pending");
    let other = next(
        &mut s,
        "long",
        json!({"action":"create","project":"delta","item":3,"dispatch":"queue"}),
    );
    assert!(other["resume"].is_null());
    let parked = receipt(&s.db, "long").unwrap();
    assert_eq!(parked["status"], "done");
    assert_eq!(parked["dispatch_wait"][0]["order"], first["result"]["goal"]);
    assert_eq!(current(&s, "delta").orders.len(), 2);
    assert!(current(&s, "omega").orders.is_empty());
    submit(&mut s);
    decide(&mut s, &first, "accept").unwrap();
    let jobs = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(
        jobs["jobs"][0]["turn"]["continuation"]["dispatch_ready"]["item"],
        2
    );
    launch(&s.db, "long").unwrap();
    let last = next(&mut s, "long", create(2, "omega"));
    assert!(last["resume"].is_null());
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 3);
    assert_eq!(current(&s, "omega").orders.len(), 1);
}

#[test]
fn v03_a_wake_does_not_authorize_a_dependency_with_a_later_unconfirmed_receipt() {
    let (mut s, first) = ordered();
    submit(&mut s);
    decide(&mut s, &first, "accept").unwrap();
    let jobs = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(jobs["jobs"][0]["turn"]["request_id"], "long");
    launch(&s.db, "long").unwrap();
    s.db.execute(
        "UPDATE chat_requests SET receipt=json_set(receipt,'$.reconcile_required',json('true'))",
        [],
    )
    .unwrap();
    let p = propose(&s.db, "long", create(2, "omega"));
    assert_eq!(p["reason"], "unconfirmed_dispatch_receipt", "{p}");
    idle(&s);
}

#[test]
fn v10_a_late_stop_rearms_the_same_dependency_until_explicit_resume() {
    let (mut s, first) = ordered();
    submit(&mut s);
    decide(&mut s, &first, "accept").unwrap();
    assert_eq!(receipt(&s.db, "long").unwrap()["status"], "queued");
    write(&mut s, "omega", json!({"action":"automatic","on":false})).unwrap();
    let tx = s.db.transaction().unwrap();
    assert_eq!(recovery::tick(&tx, now_ms()).unwrap()["jobs"], json!([]));
    tx.commit().unwrap();
    recovery::recover_pending(&s.db).unwrap();
    idle(&s);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM order_events WHERE kind='dispatch_dependency'"
        ),
        1
    );
    assert_eq!(receipt(&s.db, "long").unwrap()["status"], "done");
    write(&mut s, "omega", json!({"action":"automatic","on":true})).unwrap();
    resume_once(&mut s);
}

#[test]
fn v03_acknowledging_the_wake_does_not_bypass_reconciliation_before_launch() {
    let (mut s, first) = ordered();
    submit(&mut s);
    decide(&mut s, &first, "accept").unwrap();
    s.db.execute(
        "UPDATE dispatch_attempts SET state='unknown' WHERE action='root'",
        [],
    )
    .unwrap();
    idle(&s);
    let turn = receipt(&s.db, "long").unwrap();
    assert_eq!(turn["status"], "interrupted");
    assert_eq!(turn["reason"], "dispatch_dependency_unknown");
    recovery::recover_pending(&s.db).unwrap();
    idle(&s);
}

#[test]
fn v02_cancelling_one_prerequisite_does_not_cancel_an_independent_sequence() {
    let mut s = store();
    projects(&mut s);
    ask(
        &s.db,
        "long",
        "请分别给 delta 项目下单做导出，验收后再给 omega 项目下单做导入。另给 delta 项目下单补文档，验收后再给 omega 项目下单做翻译。",
    );
    let first = next(&mut s, "long", create(1, "delta"));
    assert_eq!(first["result"]["items"], 4);
    launch(&s.db, "long").unwrap();
    let third = next(&mut s, "long", create(3, "delta"));
    assert!(third["resume"].is_null());
    decide(&mut s, &first, "cancel").unwrap();
    submit(&mut s);
    decide(&mut s, &third, "accept").unwrap();
    recovery::recover_pending(&s.db).unwrap();
    let jobs = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(
        jobs["jobs"][0]["turn"]["continuation"]["dispatch_ready"]["item"],
        4
    );
    launch(&s.db, "long").unwrap();
    let last = next(&mut s, "long", create(4, "omega"));
    assert!(last["resume"].is_null());
    assert_eq!(current(&s, "omega").orders.len(), 1);
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 3);
    let turn = receipt(&s.db, "long").unwrap();
    assert_eq!(turn["status"], "done");
    assert!(turn["dispatch_wait"].is_null());
    assert_eq!(turn["dispatch_blocked"][0]["item"], 2);
}
