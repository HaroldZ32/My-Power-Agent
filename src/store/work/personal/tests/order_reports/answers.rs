//! Opaque protocol fixtures. Keep the opt-in local to the transaction,
//! without changing process-wide defaults for concurrent tests.
use super::*;
mod members;

fn work(s: &mut Store) -> Vec<Value> {
    team(s, "delta");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    for _ in 0..2 {
        let req = json!({"action":"create","expected_instance":uid,
            "version":board(&s.db).version,"request_id":mint_random_hex(8).unwrap(),
            "outcome":mint_random_hex(8).unwrap(),"scope":mint_random_hex(8).unwrap(),
            "acceptance":mint_random_hex(8).unwrap(),"meeting_first":false});
        s.work_request("delta", "0", &req).unwrap();
    }
    let note = mint_random_hex(8).unwrap();
    let opts = json!({"options":[mint_random_hex(8).unwrap(),mint_random_hex(8).unwrap()],
        "recommended":2,"multiple":true});
    change(s, |b| {
        let anchor = b.orders[0].id.clone();
        create(b, Some(&anchor), &mint_random_hex(8).unwrap());
        for order in &mut b.orders {
            order.version += 1;
            order.state = "WAITING".into();
            order.note = note.clone();
            order.attach_options(&opts).unwrap();
        }
    })
    .unwrap();
    for _ in 0..2 {
        consume(s, false).unwrap();
    }
    let page = reports(s);
    assert_eq!(page.len(), 2);
    page.iter().map(|card| {
        let mut item=s.secretary(&json!({"action":"personal.receipt","request_id":card["request_id"]})).unwrap().value;
        reports::display_with_review(&s.db,&mut item,false).unwrap();
        assert!(item["order_receipt"].get("answer_review").is_none());
        reports::display_with_review(&s.db,&mut item,true).unwrap();
        let report=&item["order_receipt"];
        assert_eq!(report["question"],note);
        assert_eq!(report["options"]["choices"],opts["options"]);
        assert_eq!(report["options"]["multiple"],true);
        assert_eq!(report["options"]["recommended"],2);
        let review=&report["answer_review"];
        assert_eq!(review["asked_by"],"8381");
        assert_eq!(review["order_id"],report["order_id"]);
        assert_eq!(review["question_id"],report["object"]);
        json!({"action":"personal.answer_order","order_report":card["request_id"],"review":review,"choices":[2]})
    }).collect()
}

fn answer(s: &mut Store, req: &Value, enabled: bool) -> Result<Value> {
    let tx = s.db.transaction()?;
    let outcome = reports::answers::answer(&tx, req, enabled)?;
    tx.commit()?;
    Ok(outcome.value)
}

fn waiting(db: &Connection, req: &Value) -> bool {
    board(db).orders.iter().any(|o| {
        req["review"]["order_id"] == o.id
            && o.state == "WAITING"
            && req["review"]["question_id"] == json!(o.question_id)
    })
}

#[test]
fn order_answer_out_of_order_replay_keeps_the_other_root_and_child_waiting() {
    let mut s = store();
    let cards = work(&mut s);
    let original = board(&s.db);
    let child = &original.orders[2];
    let first = &cards[0];
    let mut second = cards[1].clone();
    second["text"] = json!(mint_random_hex(8).unwrap());
    assert_ne!(
        first["review"]["question_id"],
        second["review"]["question_id"]
    );
    assert_eq!(
        answer(&mut s, first, false).unwrap_err().code(),
        "question_receipts_disabled"
    );
    let saved = answer(&mut s, &second, true).unwrap();
    assert_eq!(saved["status"], "answered");
    assert_eq!(saved["question"], second["review"]);
    assert_eq!(saved["choices"], json!([2]));
    assert!(waiting(&s.db, first) && !waiting(&s.db, &second));
    let after = board(&s.db);
    let order = &after.orders[after
        .index(second["review"]["order_id"].as_str().unwrap())
        .unwrap()];
    let chosen =
        original.orders[0].open_question_summary().unwrap()["options"]["choices"][1].clone();
    assert_eq!(
        order.note,
        format!(
            "{}\n{}",
            chosen.as_str().unwrap(),
            second["text"].as_str().unwrap()
        )
    );
    assert_eq!(order.state, "READY");
    assert_eq!(after.version, original.version + 1);
    let decided = answer(&mut s, first, true).unwrap();
    assert_eq!(decided["question"], first["review"]);
    let current = board(&s.db);
    assert_eq!(current.version, original.version + 2);
    assert_eq!(json!(&current.orders[2]), json!(child));
    let mut restored = receipt(&s.db, second["order_report"].as_str().unwrap()).unwrap();
    reports::display_with_review(&s.db, &mut restored, true).unwrap();
    let history = &restored["order_receipt"];
    assert_eq!(history["status"], "superseded");
    assert_eq!(history["answer_receipt"]["status"], "answered");
    assert_eq!(history["answer_receipt"]["choices"], json!([2]));
    assert_eq!(history["answer_receipt"]["has_text"], true);
    assert_eq!(history["answer_receipt"]["version"], saved["version"]);
    assert!(history.get("answer_review").is_none() && history.get("question").is_none());
    assert!(!history
        .to_string()
        .contains(second["text"].as_str().unwrap()));
    let before = s.db.total_changes();
    assert_eq!(s.secretary(&second).unwrap().value, saved);
    for on in [true, false] {
        assert_eq!(answer(&mut s, &second, on).unwrap(), saved);
        assert_eq!(answer(&mut s, first, on).unwrap(), decided);
    }
    // Entering the same visible label as text is a different decision.
    let mut different = first.clone();
    different["choices"] = json!([]);
    different["text"] = chosen;
    assert_eq!(
        answer(&mut s, &different, true).unwrap_err().code(),
        "request_id_conflict"
    );
    assert_eq!(s.db.total_changes(), before);
}

#[test]
fn order_answer_rollback_has_no_receipt_and_a_replacement_is_not_an_answer() {
    let mut s = store();
    let mut first = work(&mut s).remove(0);
    first["choices"] = json!([]);
    first["text"] = json!(mint_random_hex(8).unwrap());
    fault(&s.db, "INSERT ON work_log");
    assert!(answer(&mut s, &first, true).is_err());
    resume(&s.db);
    assert!(waiting(&s.db, &first));
    let mut row = receipt(&s.db, first["order_report"].as_str().unwrap()).unwrap();
    reports::display_with_review(&s.db, &mut row, true).unwrap();
    assert_eq!(row["order_receipt"]["answer_review"], first["review"]);
    change(&mut s, |b| {
        let i = b
            .index(first["review"]["order_id"].as_str().unwrap())
            .unwrap();
        let root = &mut b.orders[i];
        root.version += 1;
        root.question_id = None;
        root.attach_options(&json!({"options":[]})).unwrap();
    })
    .unwrap();
    reports::display_with_review(&s.db, &mut row, true).unwrap();
    assert_eq!(row["order_receipt"]["status"], "superseded");
    assert!(row["order_receipt"].get("answer_receipt").is_none());
    assert_eq!(
        answer(&mut s, &first, true).unwrap_err().code(),
        "stale_child_question"
    );
}

#[test]
fn order_answer_rejects_mismatched_sources_options_and_reappointments() {
    let mut s = store();
    let cards = work(&mut s);
    let first = &cards[0];
    let mut crossed = first.clone();
    crossed["order_report"] = cards[1]["order_report"].clone();
    assert_eq!(
        answer(&mut s, &crossed, true).unwrap_err().code(),
        "stale_child_question"
    );
    for key in [
        "review_id",
        "instance",
        "asked_by",
        "order_id",
        "order_version",
        "question_id",
        "revision",
    ] {
        let mut wrong = first.clone();
        wrong["review"][key] = json!(mint_random_hex(8).unwrap());
        assert_eq!(
            answer(&mut s, &wrong, true).unwrap_err().code(),
            "stale_child_question"
        );
    }
    for key in ["_device", "to", "actor", "id", "grant", "version"] {
        let mut forged = first.clone();
        forged[key] = json!(mint_random_hex(8).unwrap());
        assert!(answer(&mut s, &forged, true).is_err());
    }
    let mut wrong = first.clone();
    wrong["choices"] = json!([3]);
    assert_eq!(
        answer(&mut s, &wrong, true).unwrap_err().code(),
        "invalid_choice"
    );
    // Preserve the IDs and board version while changing the option mapping.
    s.db.execute(
        "UPDATE work_boards SET body=json_set(body,
        '$.orders[0].questions[0].options.choices[0]',?1,
        '$.orders[1].questions[0].options.choices[0]',?1) WHERE project='delta'",
        [mint_random_hex(8).unwrap()],
    )
    .unwrap();
    assert_eq!(
        answer(&mut s, first, true).unwrap_err().code(),
        "stale_child_question"
    );
    let mut refreshed = s
        .secretary(&json!({"action":"personal.receipt",
        "request_id":first["order_report"]}))
        .unwrap()
        .value;
    reports::display_with_review(&s.db, &mut refreshed, true).unwrap();
    let mut latest = first.clone();
    latest["review"] = refreshed["order_receipt"]["answer_review"].clone();
    assert_ne!(latest["review"], first["review"]);
    s.db.execute(
        "UPDATE work_boards SET body=json_set(body,'$.appointments.8381',?)
        WHERE project='delta'",
        [mint_random_hex(8).unwrap()],
    )
    .unwrap();
    assert_eq!(
        answer(&mut s, &latest, true).unwrap_err().code(),
        "stale_child_question"
    );
    assert!(cards.iter().all(|request| waiting(&s.db, request)));
}

#[test]
fn order_answer_sealed_dispatch_keeps_the_review_local_and_rechecks_the_session() {
    let mut s = store();
    let ids = dispatch(&mut s, 1);
    change(&mut s, |b| {
        let root = &mut b.orders[0];
        root.state = "WAITING".into();
        root.version += 1;
        root.note = mint_random_hex(8).unwrap();
        root.attach_options(&json!({"options":[mint_random_hex(8).unwrap()]}))
            .unwrap();
    })
    .unwrap();
    consume(&mut s, false).unwrap();
    let mut row = reports(&s).pop().unwrap();
    reports::display_with_review(&s.db, &mut row, true).unwrap();
    let review = &row["order_receipt"]["answer_review"];
    assert_eq!(review["order_id"], ids[0]);
    let facts = reports::validate(&s.db, &row).unwrap();
    assert_eq!(facts["object"], review["question_id"]);
    assert!(facts.get("answer_review").is_none());
    let req = json!({"action":"personal.answer_order","order_report":row["request_id"],
        "review":review,"choices":[1]});
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert_eq!(
        answer(&mut s, &req, true).unwrap_err().code(),
        "report_unavailable"
    );
    reports::display_with_review(&s.db, &mut row, true).unwrap();
    assert_eq!(row["order_receipt"], json!({"status":"unavailable"}));
    assert!(waiting(&s.db, &req));
}

#[test]
fn order_answer_rechecks_access_on_write_and_replay_without_releasing_a_new_question() {
    let mut s = store();
    let mut cards = work(&mut s);
    cards[0]["choices"] = json!([]);
    cards[0]["text"] = json!(mint_random_hex(8).unwrap());
    let first = &cards[0];
    let saved = answer(&mut s, first, true).unwrap();
    assert_eq!(saved["choices"], json!([]));
    assert_eq!(answer(&mut s, first, false).unwrap(), saved);
    change(&mut s, |b| {
        let i = b
            .index(first["review"]["order_id"].as_str().unwrap())
            .unwrap();
        let root = &mut b.orders[i];
        root.version += 1;
        root.state = "WAITING".into();
        root.note = mint_random_hex(8).unwrap();
        root.attach_options(&json!({"options":[]})).unwrap();
    })
    .unwrap();
    let before = board(&s.db);
    assert_eq!(answer(&mut s, first, true).unwrap(), saved);
    assert_eq!(board(&s.db).version, before.version);
    assert_eq!(s.db.execute(
        "DELETE FROM work_log WHERE project='delta' AND actor='0' AND request->>'action'='create'",[]
    ).unwrap(),2);
    for req in cards {
        assert_eq!(
            answer(&mut s, &req, true).unwrap_err().code(),
            "report_unavailable"
        );
    }
    assert_eq!(json!(board(&s.db).orders), json!(before.orders));
}
