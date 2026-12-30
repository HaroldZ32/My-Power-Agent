use super::*;

fn seed(db: &Connection, key: &str) {
    let mut req = message(db, key);
    req["text"] = json!(mint_random_hex(16).unwrap());
    req["dispatch_protocol"] = json!(2);
    begin(db, &req).unwrap();
}

fn click(v: &Value, kind: &str) -> Value {
    json!({"action":"personal.control","request_id":mint_random_hex(16).unwrap(),"activity_ref":v["activity_ref"],"version":v["version"],"action_kind":kind})
}

#[test]
fn personal_control_release_is_bound_to_the_attempt_and_replay_is_inert() {
    let mut s = store();
    let tx = s.db.transaction().unwrap();
    seed(&tx, "slot-a");
    seed(&tx, "slot-b");
    seed(&tx, "slot-c");
    let page = list(&tx, &json!({})).unwrap();
    let stale = click(&page["activity"][0], "withdraw");
    let withdraw = click(&page["activity"][2], "withdraw");
    assert_eq!(handle(&tx, &withdraw).unwrap()["state"], "withdrawn");
    let acquire = json!({"action":"personal.acquire","request_id":"slot-a"});
    assert_eq!(handle(&tx, &acquire).unwrap()["starts"], 1);
    let slot = handle(
        &tx,
        &json!({"action":"personal.host_launch","request_id":"slot-a","attempt":1}),
    )
    .unwrap();
    assert_eq!(
        handle(
            &tx,
            &json!({"action":"personal.host_running","slot":slot,"process":{"pid":7}})
        )
        .unwrap(),
        true
    );
    let changed = handle(&tx, &stale).unwrap();
    assert_eq!(changed["state"], "activity_changed");
    let stop = click(&changed["current"], "stop");
    assert_eq!(handle(&tx, &stop).unwrap()["_interrupt"]["attempt"], 1);
    assert!(handle(&tx, &stop).unwrap().get("_interrupt").is_none());
    let mut forged = stop.clone();
    forged["version"] = json!(0);
    assert_eq!(
        handle(&tx, &forged).unwrap_err().code(),
        "request_id_conflict"
    );
    let page = list(&tx, &json!({})).unwrap();
    assert_eq!(page["activity"][0]["phase"], "stopping");
    assert_eq!(page["activity"][1]["blocked_by"], stop["activity_ref"]);
    assert!(!page.to_string().contains("host_ref"));
    assert!(!ready(&tx, "slot-b").unwrap());
    let mut exit = json!({"action":"personal.host_exit","slot":slot});
    exit["slot"]["host_ref"] = json!("stale");
    assert_eq!(handle(&tx, &exit).unwrap(), false);
    let _ = handle(
        &tx,
        &json!({"action":"personal.host_reconcile","slot":slot,"delay_ms":0}),
    )
    .unwrap();
    let batch = handle(&tx, &json!({"action":"personal.host_pending"})).unwrap();
    assert_eq!(batch["slots"][0]["process_ref"]["pid"], 7);
    assert_eq!(
        list(&tx, &json!({})).unwrap()["activity"][0]["phase"],
        "reconcile"
    );
    assert!(!ready(&tx, "slot-b").unwrap());
    exit["slot"] = slot;
    assert_eq!(handle(&tx, &exit).unwrap(), true);
    assert_eq!(receipt(&tx, "slot-a").unwrap()["status"], "interrupted");
    assert_eq!(handle(&tx, &stale).unwrap(), changed);
    assert_eq!(handle(&tx, &stop).unwrap()["state"], "stopping");
    assert_eq!(handle(&tx, &withdraw).unwrap()["state"], "withdrawn");
    assert!(ready(&tx, "slot-b").unwrap());
    handle(
        &tx,
        &json!({"action":"personal.acquire","request_id":"slot-b"}),
    )
    .unwrap();
    assert_eq!(handle(&tx, &exit).unwrap(), false);
    assert_eq!(receipt(&tx, "slot-b").unwrap()["status"], "generating");
}

#[test]
fn personal_control_stops_queued_resume_without_exposing_an_internal_turn() {
    let mut s = store();
    let tx = s.db.transaction().unwrap();
    let t = parent(&tx);
    let q = ask(&tx, &t);
    let decided = requests::decide(&tx, &choose(&q, 1)).unwrap();
    let page = list(&tx, &json!({})).unwrap();
    let queued = &page["activity"][1];
    assert_eq!(queued["parent_turn"], "queue-parent");
    assert_eq!(queued["actions"], json!(["stop"]));
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert!(!queued.to_string().contains(text_id(&decided)));
    assert_eq!(
        handle(&tx, &click(queued, "withdraw")).unwrap()["state"],
        "activity_changed"
    );
    assert_eq!(
        handle(&tx, &click(queued, "stop")).unwrap()["state"],
        "stopped"
    );
    assert_eq!(
        receipt(&tx, text_id(&decided)).unwrap()["status"],
        "interrupted"
    );
    assert_eq!(
        receipt(&tx, "queue-parent").unwrap()["status"],
        "generating"
    );
}

fn text_id(v: &Value) -> &str {
    field(v, "resume_id").unwrap()
}

#[test]
fn personal_control_lost_wakeup_and_daemon_restart_never_free_a_started_slot() {
    for launched in [false, true] {
        let mut s = store();
        let tx = s.db.transaction().unwrap();
        seed(&tx, "slot-a");
        seed(&tx, "slot-b");
        handle(
            &tx,
            &json!({"action":"personal.acquire","request_id":"slot-a"}),
        )
        .unwrap();
        if launched {
            handle(
                &tx,
                &json!({"action":"personal.host_launch","request_id":"slot-a","attempt":1}),
            )
            .unwrap();
        }
        recover_pending(&tx).unwrap();
        let batch = handle(&tx, &json!({"action":"personal.host_pending"})).unwrap();
        assert_eq!(
            batch["slots"].as_array().unwrap().len(),
            usize::from(launched)
        );
        if launched {
            let slots = list(&tx, &json!({})).unwrap()["activity"].clone();
            assert_eq!(slots[0]["phase"], "reconcile");
            assert_eq!(slots[0]["reason"], "host_exit_unconfirmed");
            let slot = &batch["slots"][0];
            assert_eq!(slot["process_ref"], json!({}));
            // No identity proof after a crash between spawn and registration.
            assert_eq!(
                handle(
                    &tx,
                    &json!({"action":"personal.host_reconcile","slot":slot})
                )
                .unwrap(),
                true
            );
            assert_eq!(
                handle(&tx, &json!({"action":"personal.host_pending"})).unwrap()["next_ms"],
                Value::Null
            );
            assert_eq!(
                list(&tx, &json!({})).unwrap()["activity"][0]["phase"],
                "reconcile"
            );
        }
    }
}

#[test]
fn personal_control_racing_a_withdrawal_replays_the_same_closed_state() {
    let mut s = store();
    let tx = s.db.transaction().unwrap();
    seed(&tx, "queue");
    let activity = list(&tx, &json!({})).unwrap()["activity"][0].clone();
    let first = click(&activity, "withdraw");
    let other = click(&activity, "withdraw");
    assert_eq!(handle(&tx, &first).unwrap()["state"], "withdrawn");
    let changed = handle(&tx, &other).unwrap();
    assert_eq!(changed["state"], "activity_changed");
    assert_eq!(changed["current"]["reason"], "message_withdrawn");
    assert_eq!(handle(&tx, &other).unwrap(), changed);
    tx.execute("DELETE FROM chat_sessions", []).unwrap();
    assert_eq!(
        handle(&tx, &first).unwrap_err().code(),
        "chat_session_revoked"
    );
}
