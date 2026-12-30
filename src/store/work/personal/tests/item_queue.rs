//! Structured boundary only. No model or host is involved.
use super::*;

fn parent(db: &Connection) -> Value {
    let mut seed = message(db, "queue-parent");
    seed["text"] = json!(mint_random_hex(16).unwrap());
    seed["dispatch_protocol"] = json!(2);
    begin(db, &seed).unwrap();
    launch(db, "queue-parent").unwrap()
}

fn ask(db: &Connection, t: &Value) -> Value {
    requests::tool(
        db,
        &json!({"request_id":t["request_id"],"attempt":t["starts"],"actor":t["to"]["id"],
        "tool":"chat_question","args":{"question":"Q","choices":["A","B"]}}),
    )
    .unwrap()
}

fn choose(q: &Value, index: u64) -> Value {
    json!({"action":"personal.decide","decision":"answer","id":q["request"],"revision":q["revision"],"choices":[index]})
}

#[test]
fn item_queue_reverse_decisions_survive_restart_and_are_hidden() {
    let mut s = store();
    let tx = s.db.transaction().unwrap();
    let db = &*tx;
    let t = parent(db);
    let a = ask(db, &t);
    let b = ask(db, &t);
    assert_eq!(a["state"], "needs_input");
    assert_ne!(a["request"], b["request"]);
    assert_eq!(
        list(db, &json!({})).unwrap()["pending"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let rb = requests::decide(db, &choose(&b, 2)).unwrap();
    let kb = field(&rb, "resume_id").unwrap();
    assert!(!ready(db, kb).unwrap());
    assert_eq!(
        requests::decide(db, &choose(&b, 2)).unwrap()["resume_id"],
        kb
    );
    assert!(requests::decide(db, &choose(&b, 1)).is_err());
    finish(
        db,
        &json!({"action":"personal.finish","request_id":t["request_id"],"attempt":1,"answer":"P"}),
    )
    .unwrap();
    let ra = requests::decide(db, &choose(&a, 1)).unwrap();
    let ka = field(&ra, "resume_id").unwrap();
    assert_ne!(kb, ka);
    let saved = receipt(db, "queue-parent").unwrap();
    assert!(saved["continuation"].is_null() && saved["decision_id"].is_null());
    assert_eq!(saved["status"], "done");
    recover(db).unwrap();
    let jobs = requests::items::unsent(db).unwrap();
    assert_eq!(jobs[0]["request_id"], kb);
    assert_eq!(jobs[1]["request_id"], ka);
    assert_eq!(requests::items::unsent(db).unwrap(), json!([]));
    let first = launch(db, kb).unwrap();
    assert_eq!(first["continuation"]["choices"], json!(["B"]));
    assert!(!ready(db, ka).unwrap());
    // Interrupted between acquiring the reservation and the actual send.
    recover_pending(db).unwrap();
    let batch = recovery::tick(db, now_ms()).unwrap();
    assert_eq!(batch["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(batch["jobs"][0]["turn"]["request_id"], kb);
    assert_eq!(recovery::tick(db, now_ms()).unwrap()["jobs"], json!([]));
    let first = launch(db, kb).unwrap();
    recovery::dispatch(db, &json!({"request_id":kb,"attempt":first["starts"]})).unwrap();
    recover_pending(db).unwrap();
    let batch = recovery::tick(db, now_ms()).unwrap();
    assert_eq!(batch["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(receipt(db, kb).unwrap()["status"], "interrupted");
    let second = launch(db, ka).unwrap();
    assert_eq!(second["continuation"]["choices"], json!(["A"]));
    assert_eq!(second["earlier_answers"], json!([]));
    finish(
        db,
        &json!({"action":"personal.finish","request_id":ka,"attempt":1,"answer":"R"}),
    )
    .unwrap();
    let page = list(db, &json!({})).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["answer"], "P");
    let updates = &page["items"][0]["followups"];
    assert_eq!(updates.as_array().unwrap().len(), 2);
    assert_eq!(updates[0]["request"], b["request"]);
    assert_eq!(updates[0]["reason"], "service_restarted");
    assert_eq!(updates[1]["answer"], "R");
    assert_eq!(
        contacts(db, &json!({})).unwrap()["contacts"][0]["unread"],
        1
    );
    assert_eq!(seen(db, &json!({"through":10})).unwrap()["seen"], 1);
    assert!(handle(&tx, &json!({"action":"personal.receipt","request_id":kb})).is_err());
}

#[test]
fn item_queue_flip_reask_and_defer_keep_one_root() {
    let mut s = store();
    let tx = s.db.transaction().unwrap();
    let db = &*tx;
    let t = parent(db);
    let a = ask(db, &t);
    let root = field(&a, "request").unwrap();
    let page = requests::build_paged_question(
        "Q",
        (0..18).map(|n| n.to_string()).collect(),
        None,
        0,
        false,
    )
    .unwrap();
    db.execute(
        "UPDATE chat_requests SET body=json_patch(body,?) WHERE id=?",
        params![page.to_string(), root],
    )
    .unwrap();
    let mut q = a.clone();
    for i in [8, 8, 6] {
        let flip = choose(&q, i);
        let next = requests::decide(db, &flip).unwrap();
        assert_eq!(next["state"], "paged");
        assert_eq!(
            requests::decide(db, &flip).unwrap()["next_id"],
            next["next_id"]
        );
        assert_eq!(next["next_request"]["root_question_id"], root);
        q["request"] = next["next_id"].clone();
        assert_eq!(
            list(db, &json!({})).unwrap()["pending"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    let leaf = requests::decide(db, &choose(&q, 1)).unwrap();
    finish(
        db,
        &json!({"action":"personal.finish","request_id":t["request_id"],"answer":"P"}),
    )
    .unwrap();
    let first = launch(db, field(&leaf, "resume_id").unwrap()).unwrap();
    let next = ask(db, &first);
    assert_eq!(next["root_question_id"], root);
    assert_eq!(next["revision"], 2);
    let deferred = json!({"decision":"defer","id":next["request"],"revision":2});
    requests::decide(db, &deferred).unwrap();
    assert_eq!(
        list(db, &json!({})).unwrap()["pending"][0]["state"],
        "deferred"
    );
    assert_eq!(
        contacts(db, &json!({})).unwrap()["contacts"][0]["pending"],
        1
    );
    let repeat = requests::tool(
        db,
        &json!({"request_id":first["request_id"],"actor":first["to"]["id"],
        "tool":"chat_question","args":{"question":"Q","choices":["A","B"]}}),
    )
    .unwrap_err();
    assert_eq!(repeat.code(), "item_request_pending");
    let more = requests::decide(db, &choose(&next, 2)).unwrap();
    let again = receipt(db, field(&more, "resume_id").unwrap()).unwrap();
    assert_eq!(again["root_question_id"], root);
    assert_eq!(again["continuation"]["choices"], json!(["B"]));
    assert_eq!(requests::earlier_answers(db, &again).unwrap().len(), 1);
}

#[test]
fn item_queue_expiry_and_revocation_are_scoped() {
    let mut s = store();
    let tx = s.db.transaction().unwrap();
    let db = &*tx;
    let t = parent(db);
    let a = ask(db, &t);
    let b = ask(db, &t);
    let c = ask(db, &t);
    requests::decide(
        db,
        &json!({"decision":"defer","id":b["request"],"revision":1}),
    )
    .unwrap();
    let rc = requests::decide(db, &choose(&c, 1)).unwrap();
    db.execute(
        "UPDATE chat_requests SET expires_ms=0 WHERE id=?",
        [field(&a, "request").unwrap()],
    )
    .unwrap();
    requests::expire(db).unwrap();
    assert_eq!(
        requests::get(db, field(&a, "request").unwrap()).unwrap()["state"],
        "expired"
    );
    assert_eq!(
        list(db, &json!({})).unwrap()["pending"][0]["id"],
        b["request"]
    );
    assert_eq!(receipt(db, "queue-parent").unwrap()["status"], "generating");
    requests::revoke(db, &json!({"session":t["session"]})).unwrap();
    assert_eq!(
        requests::get(db, field(&b, "request").unwrap()).unwrap()["state"],
        "revoked"
    );
    assert_eq!(
        receipt(db, field(&rc, "resume_id").unwrap()).unwrap()["status"],
        "interrupted"
    );
    assert!(requests::decide(db, &choose(&b, 1)).is_err());
}

#[test]
fn item_queue_permission_preserves_answer_and_restarts_only_the_new_round() {
    let mut s = store();
    team(&mut s, "delta");
    let tx = s.db.transaction().unwrap();
    let db = &*tx;
    let t = parent(db);
    db.execute("UPDATE personal_turns SET body=json_set(body,'$.business_reads',json('false')) WHERE request_id='queue-parent'",[]).unwrap();
    let q = ask(db, &t);
    finish(
        db,
        &json!({"action":"personal.finish","request_id":t["request_id"],"answer":"P"}),
    )
    .unwrap();
    let r = requests::decide(db, &choose(&q, 1)).unwrap();
    let key = field(&r, "resume_id").unwrap();
    let turn = launch(db, key).unwrap();
    recovery::dispatch(db, &json!({"request_id":key,"attempt":turn["starts"]})).unwrap();
    let read = requests::tool(
        db,
        &json!({"request_id":key,"actor":t["to"]["id"],
        "tool":"chat_lookup","args":{"view":"progress","project":"delta"}}),
    )
    .unwrap();
    assert_eq!(read["state"], "waiting", "{read}");
    finish(
        db,
        &json!({"action":"personal.finish","request_id":key,"reason":"service_interrupted"}),
    )
    .unwrap();
    let page = list(db, &json!({})).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["pending"][0]["id"], read["request"]);
    let contact = &contacts(db, &json!({})).unwrap()["contacts"][0];
    assert_eq!(contact["pending"], 1);
    assert_eq!(contact["unread"], 1);
    let permit = requests::decide(
        db,
        &json!({"decision":"once","id":read["request"],"revision":read["revision"]}),
    )
    .unwrap();
    assert_eq!(permit["resume"]["resume_decision_id"], q["request"]);
    assert_eq!(
        contacts(db, &json!({})).unwrap()["contacts"][0]["pending"],
        0
    );
    recover_pending(db).unwrap();
    assert_eq!(
        recovery::tick(db, now_ms()).unwrap()["jobs"][0]["turn"]["request_id"],
        key
    );
    let second = launch(db, key).unwrap();
    assert_eq!(second["continuation"]["state"], "verified");
    assert_eq!(second["decision_id"], read["request"]);
    assert_eq!(second["root_question_id"], q["request"]);
    assert_eq!(second["earlier_answers"][0]["choices"], json!(["A"]));
}

#[test]
fn queue_order_is_independent_of_history_and_respects_unreleased_hosts() {
    let mut s = store();
    let tx = s.db.transaction().unwrap();
    let db = &*tx;
    for key in ["a", "b", "c"] {
        let mut seed = message(db, key);
        seed["text"] = json!(mint_random_hex(16).unwrap());
        seed["dispatch_protocol"] = json!(2);
        begin(db, &seed).unwrap();
        begin(db, &seed).unwrap();
    }
    assert_eq!(next_queue_seq(db).unwrap(), 4);
    db.execute(
        "UPDATE personal_turns SET queue_seq=4 WHERE request_id='a'",
        [],
    )
    .unwrap();
    assert!(!ready(db, "a").unwrap());
    assert!(ready(db, "b").unwrap());
    assert!(!ready(db, "c").unwrap());
    let b = launch(db, "b").unwrap();
    finish(
        db,
        &json!({"action":"personal.finish","request_id":"b","attempt":b["starts"],"answer":"P"}),
    )
    .unwrap();
    db.execute("INSERT INTO personal_host_slots(identity,request_id,round,attempt,phase,host_ref)
        SELECT identity,request_id,coalesce(body->>'round',0),body->>'starts','stopping','h' FROM personal_turns WHERE request_id='b'",[]).unwrap();
    assert!(!ready(db, "c").unwrap());
    assert_eq!(receipt(db, "a").unwrap()["seq"], 1);
    database::staffing::verify(db, 60).unwrap();
    db.execute("DELETE FROM personal_host_slots WHERE host_ref='h'", [])
        .unwrap();
    assert!(ready(db, "c").unwrap());
    db.execute(
        "UPDATE personal_turns SET body=json_set(body,'$.runner','platform') WHERE request_id='c'",
        [],
    )
    .unwrap();
    assert!(!ready(db, "c").unwrap());
    assert!(!ready(db, "a").unwrap());
}

#[test]
fn seat_cards_cannot_fall_through_to_legacy_decision_or_replay() {
    let mut s = store();
    let tx = s.db.transaction().unwrap();
    let t = parent(&tx);
    let q = ask(&tx, &t);
    let mut req = choose(&q, 1);
    let id = field(&q, "request").unwrap();
    tx.execute(
        "UPDATE chat_requests SET body=json_set(body,'$.format','staffing.seats.v1') WHERE id=?",
        [id],
    )
    .unwrap();
    for action in ["approve", "edit", "answer"] {
        req["decision"] = json!(action);
        assert_eq!(
            requests::decide(&tx, &req).unwrap_err().code(),
            "upgrade_client_to_review_plan"
        );
    }
    req["decision"] = json!("approve");
    assert_eq!(
        approve_tx(&tx, &req).err().unwrap().code(),
        "upgrade_client_to_review_plan"
    );
    req["presented_format"] = json!("staffing.seats.v1");
    assert_eq!(
        requests::decide(&tx, &req).unwrap_err().code(),
        "staffing_seats_unavailable"
    );
    assert_eq!(requests::get(&tx, id).unwrap()["state"], "pending");
}
mod activity;
