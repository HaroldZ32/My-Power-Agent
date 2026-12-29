use super::*;

fn item(n: u32) -> Value {
    json!({"action":"create","project":"delta","dispatch":"queue","item":n})
}

fn partial(slot: u32) -> (Store, Value) {
    let mut s = store();
    manager(&mut s, "delta");
    ask(
        &s.db,
        "long",
        "请给 delta 项目下单，交办两项同名独立成果，分别交给甲乙两组各做一版。",
    );
    let first = next(&mut s, "long", item(slot));
    assert_eq!(first["result"]["item"], slot);
    assert_eq!(first["result"]["items"], 2);
    assert_eq!(receipt(&s.db, "long").unwrap()["status"], "queued");
    (s, first)
}

#[test]
fn v02_restart_keeps_the_second_dispatch_queued_and_replays_neither_root() {
    for (issued, remaining) in [(1, 2), (2, 1)] {
        let (mut s, first) = partial(issued);
        recovery::recover_pending(&s.db).unwrap();
        recovery::recover_pending(&s.db).unwrap();
        let turn = receipt(&s.db, "long").unwrap();
        assert_eq!(turn["status"], "queued");
        assert_eq!(turn["business"]["result"]["goal"], first["result"]["goal"]);
        let jobs = recovery::tick(&s.db, now_ms()).unwrap();
        assert_eq!(jobs["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(jobs["jobs"][0]["turn"]["request_id"], "long");
        assert_eq!(recovery::tick(&s.db, i64::MAX).unwrap()["jobs"], json!([]));
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
        launch(&s.db, "long").unwrap();
        let replay = propose(&s.db, "long", item(issued));
        assert_eq!(replay["replay"], true);
        assert_eq!(replay["result"]["goal"], first["result"]["goal"]);
        let last = next(&mut s, "long", item(remaining));
        assert_eq!(last["result"]["item"], remaining);
        assert_ne!(last["result"]["goal"], first["result"]["goal"]);
        recovery::recover_pending(&s.db).unwrap();
        assert_eq!(receipt(&s.db, "long").unwrap()["status"], "done");
        assert_eq!(recovery::tick(&s.db, i64::MAX).unwrap()["jobs"], json!([]));
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
            ),
            2
        );
    }
}

#[test]
fn v02_restart_requeues_a_reserved_continuation_only_once() {
    let (s, _) = partial(1);
    launch(&s.db, "long").unwrap();
    recovery::recover_pending(&s.db).unwrap();
    let turn = receipt(&s.db, "long").unwrap();
    assert_eq!(turn["status"], "queued");
    let due = turn["progress"]["wait"]["check_ms"].as_i64().unwrap();
    assert_eq!(recovery::tick(&s.db, due - 1).unwrap()["jobs"], json!([]));
    assert_eq!(
        recovery::tick(&s.db, due).unwrap()["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(recovery::tick(&s.db, due).unwrap()["jobs"], json!([]));
    launch(&s.db, "long").unwrap();
    recovery::recover_pending(&s.db).unwrap();
    assert_eq!(receipt(&s.db, "long").unwrap()["status"], "interrupted");
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
}

#[test]
fn v02_unconfirmed_second_send_does_not_replay_an_existing_root() {
    let (s, first) = partial(1);
    launch(&s.db, "long").unwrap();
    dispatch(&s.db, 2);
    recovery::recover_pending(&s.db).unwrap();
    let turn = receipt(&s.db, "long").unwrap();
    assert_eq!(turn["status"], "interrupted");
    assert_eq!(turn["reason"], "personal_result_unknown");
    assert_eq!(turn["business"]["result"]["goal"], first["result"]["goal"]);
    assert_eq!(recovery::tick(&s.db, i64::MAX).unwrap()["jobs"], json!([]));
    assert!(launch(&s.db, "long").is_err());
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
}

#[test]
fn v02_an_old_dispatch_receipt_is_not_an_expiring_grant_for_the_next_item() {
    let (mut s, first) = partial(1);
    let turn = receipt(&s.db, "long").unwrap();
    let id = field(&turn, "decision_id").unwrap();
    s.db.execute(
        "UPDATE chat_requests SET expires_ms=? WHERE id=?",
        params![now_ms() - 72 * 60 * 60 * 1000, id],
    )
    .unwrap();
    let stored = requests::get(&s.db, id).unwrap();
    assert_eq!(
        requests::plans::delegation::saved(&s.db, &stored)
            .unwrap()
            .as_ref(),
        Some(&turn["business"])
    );
    let mut mismatched = turn.clone();
    mismatched["business"]["confirmed"] = json!(false);
    assert!(requests::check_continuation(&s.db, &mismatched).is_err());
    recovery::recover_pending(&s.db).unwrap();
    let job = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(job["jobs"][0]["turn"]["request_id"], "long");
    launch(&s.db, "long").unwrap();
    let last = next(&mut s, "long", item(2));
    assert_ne!(last["result"]["goal"], first["result"]["goal"]);
    assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 2);
    assert!(requests::check_continuation(&s.db, &turn).is_err());
}
