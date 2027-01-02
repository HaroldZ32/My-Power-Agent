use super::*;

fn batch(s: &mut Store) -> Vec<Value> {
    let job = claim(s);
    assert_eq!(job["context"]["can_clarify"], true);
    let t = &job["ticket"];
    let mut submit = json!({"action":"assignment.runtime","phase":"submit","ticket":t,"version":job["version"],"actor":t["manager"],
        "args":{"assignment_ref":t["assignment_ref"],"revision":t["revision"],"decision":"clarify","questions":[
          {"question":mint_random_hex(13).unwrap(),"choices":[mint_random_hex(7).unwrap(),mint_random_hex(8).unwrap()]},
          {"question":mint_random_hex(12).unwrap()}]}});
    assert!(s.secretary(&submit).is_err());
    starts(s, &job);
    submit["actor"] = json!("8922");
    assert!(s.secretary(&submit).is_err());
    submit["actor"] = t["manager"].clone();
    let mut invalid = submit.clone();
    invalid["args"]["questions"][1]["grant"] = json!(true);
    assert!(s.secretary(&invalid).is_err());
    assert_eq!(count(&s.db, "chat_requests"), 0);
    let result = s.secretary(&submit).unwrap().value;
    assert!(s.secretary(&submit).is_err());
    assert_eq!(result["gap"], "unanswered");
    call(s, "host_exit", &job).unwrap();
    drain(s);
    assert_eq!(detail(s, &t["assignment_ref"])["blocked"], "unanswered");
    let items = result["questions"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    items
        .iter()
        .map(|id| {
            let q = requests::get(&s.db, id.as_str().unwrap()).unwrap();
            assert_eq!(q["assignment_ref"], t["assignment_ref"]);
            assert_eq!(q["manager"], t["manager"]);
            assert_eq!(q["proposal_revision"], t["generation"]);
            assert_eq!(q["audience"], "human:0");
            q
        })
        .collect()
}
fn respond(q: &Value, decision: &str) -> Value {
    let mut r = json!({"action":"personal.decide","decision":decision,"id":q["id"],"revision":q["revision"]});
    if decision == "answer" {
        if q["choices"][0].is_string() {
            r["choices"] = json!([2]);
        } else {
            r["text"] = json!(mint_random_hex(9).unwrap());
        }
    }
    r
}
fn blocked(s: &mut Store, id: &Value, reason: &str) {
    drain(s);
    let v = detail(s, id);
    assert_eq!(v["blocked"], reason, "{v}");
    if matches!(reason, "clarification_closed" | "unanswered") {
        assert_eq!(v["handoff"]["gap"], reason, "{v}");
        let saved:String=s.db.query_row("SELECT receipt->>'gap' FROM assignment_attempts WHERE assignment_id=? AND generation=1",[id.as_str().unwrap()],|r|r.get(0)).unwrap();
        assert_eq!(saved, "unanswered");
        let rows = list(&s.db, &json!({})).unwrap();
        assert_eq!(
            rows["items"][0]["assignment_handoffs"][0]["gap"], reason,
            "{rows}"
        );
    }
    assert!(call(s, "claim", &Value::Null).unwrap().is_null());
    no_work(s);
}

#[test]
fn assignment_questions_reverse_order_restart_and_manager_outage() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, _, id) = empty(&path, true);
    let q = batch(&mut s);
    let b = respond(&q[1], "answer");
    assert_eq!(s.secretary(&b).unwrap().value["state"], "answered");
    assert_eq!(s.secretary(&b).unwrap().value["replay"], true);
    assert!(s.secretary(&respond(&q[1], "cancel")).is_err());
    blocked(&mut s, &id, "unanswered");
    drop(s);
    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    blocked(&mut s, &id, "unanswered");
    online(&mut s, false);
    let a = respond(&q[0], "answer");
    assert_eq!(s.secretary(&a).unwrap().value["state"], "answered");
    drain(&mut s);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    online(&mut s, true);
    let again = claim(&mut s);
    assert_eq!(again["context"]["answers"][0]["id"], q[0]["id"]);
    assert_eq!(
        again["context"]["answers"][0]["choices"][0],
        q[0]["choices"][1]
    );
    assert_eq!(again["context"]["answers"][1]["id"], q[1]["id"]);
    assert_eq!(again["context"]["answers"][1]["text"], b["text"]);
    assert_eq!(again["ticket"]["revision"], 1);
    assert_eq!(again["ticket"]["generation"], 2);
    starts(&mut s, &again);
    call(&mut s, "submit", &again).unwrap();
    call(&mut s, "host_exit", &again).unwrap();
    assert_eq!(s.secretary(&a).unwrap().value["replay"], true);
    drain(&mut s);
    assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
    assert_eq!(count(&s.db, "personal_turns"), 1);
    assert_eq!(count(&s.db, "assignment_attempts"), 2);
    no_work(&s);
}

#[test]
fn assignment_questions_restart_at_day_boundary_preserves_only_timely_answers() {
    use crate::store::test_clock;
    use std::time::Duration;

    // The synchronous store clock alone drives the persisted clarification deadline.
    for offset in [-1, 0, 1] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("box");
        let (mut s, _, id) = empty(&path, true);
        let q = batch(&mut s);
        let deadline = q[0]["expires_ms"].as_i64().unwrap();
        assert_eq!(q[1]["expires_ms"], deadline);
        assert_eq!(
            deadline - q[0]["created_ms"].as_i64().unwrap(),
            Duration::from_secs(24 * 3600).as_millis() as i64
        );
        let first = respond(&q[0], "answer");
        let last = respond(&q[1], "answer");
        test_clock::at(deadline - 2, || {
            assert_eq!(s.secretary(&first).unwrap().value["state"], "answered");
            drop(s);
            test_clock::advance(Duration::from_millis((offset + 2) as u64));
            let mut s = Store::open(&path, 32, Default::default()).unwrap();
            let result = s.secretary(&last);
            if offset < 0 {
                assert_eq!(result.unwrap().value["state"], "answered");
                drain(&mut s);
                let next = claim(&mut s);
                assert_eq!(next["context"]["answers"][1]["text"], last["text"]);
            } else {
                assert!(result.is_err());
                requests::expire(&s.db).unwrap();
                blocked(&mut s, &id, "clarification_closed");
                assert!(call(&mut s, "claim", &Value::Null).unwrap().is_null());
            }
            assert_eq!(s.secretary(&first).unwrap().value["replay"], true);
            no_work(&s);
        });
    }
}

#[test]
fn assignment_questions_rejected_or_expired_cannot_reopen() {
    for action in ["deny", "cancel", "expire"] {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _, id) = empty(&tmp.path().join("box"), true);
        let q = batch(&mut s);
        if action == "expire" {
            s.db.execute(
                "UPDATE chat_requests SET expires_ms=0 WHERE id=?",
                [q[0]["id"].as_str().unwrap()],
            )
            .unwrap();
            requests::expire(&s.db).unwrap();
        } else {
            let req = respond(&q[0], action);
            s.secretary(&req).unwrap();
            assert_eq!(s.secretary(&req).unwrap().value["replay"], true);
        }
        assert!(s.secretary(&respond(&q[0], "answer")).is_err());
        s.secretary(&respond(&q[1], "answer")).unwrap();
        blocked(&mut s, &id, "clarification_closed");
    }
}

#[test]
fn assignment_questions_late_revision_and_lost_office_block_replies() {
    for revoked in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, t, id) = empty(&tmp.path().join("box"), true);
        let q = batch(&mut s);
        s.secretary(&respond(&q[0], "answer")).unwrap();
        if revoked {
            director::replace_appointment(&s.db, None, &json!({})).unwrap();
        } else {
            revise(&mut s, &t, &id, 1, false);
        }
        assert!(s.secretary(&respond(&q[1], "answer")).is_err());
        drain(&mut s);
        assert_eq!(
            requests::get(&s.db, q[1]["id"].as_str().unwrap()).unwrap()["state"],
            "revoked"
        );
        if !revoked {
            let job = claim(&mut s);
            assert_eq!(job["context"]["answers"], json!([]));
            assert_eq!(job["ticket"]["revision"], 2);
        }
        no_work(&s);
    }
}

#[test]
fn assignment_questions_racing_answer_and_cancel_choose_exactly_one() {
    use std::sync::{Arc, Barrier};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("box");
    let (mut s, _, id) = empty(&path, true);
    let q = batch(&mut s);
    let barrier = Arc::new(Barrier::new(2));
    let threads = ["answer", "cancel"].map(|choice| {
        let req = respond(&q[0], choice);
        let barrier = barrier.clone();
        let path = path.clone();
        std::thread::spawn(move || {
            let mut db = Connection::open(&path).unwrap();
            assignment::install(&db, &path).unwrap();
            barrier.wait();
            let tx = db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let result = requests::decide(&tx, &req);
            tx.commit().unwrap();
            match result {
                Ok(receipt) => Some(receipt),
                Err(Error::Conflict(code)) if code == "request_id_conflict" => None,
                Err(e) => panic!("unexpected decision failure: {e:?}"),
            }
        })
    });
    let wins: Vec<_> = threads
        .into_iter()
        .filter_map(|j| j.join().unwrap())
        .collect();
    assert_eq!(wins.len(), 1);
    let saved = requests::get(&s.db, q[0]["id"].as_str().unwrap()).unwrap();
    assert_eq!(saved["receipt"], wins[0]);
    assert!(matches!(
        saved["state"].as_str(),
        Some("cancelled" | "answered")
    ));
    let expected = if saved["state"] == "cancelled" {
        "clarification_closed"
    } else {
        "unanswered"
    };
    blocked(&mut s, &id, expected);
}
#[test]
fn assignment_questions_do_not_treat_missing_or_foreign_answers_as_clearance() {
    for missing in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _, id) = empty(&tmp.path().join("box"), true);
        let q = batch(&mut s);
        s.secretary(&respond(&q[0], "answer")).unwrap();
        s.secretary(&respond(&q[1], "answer")).unwrap();
        let sql = if missing {
            "DELETE FROM chat_requests WHERE id=?"
        } else {
            "UPDATE chat_requests SET receipt=json_set(receipt,'$.manager_epoch',-1) WHERE id=?"
        };
        assert_eq!(
            s.db.execute(sql, [q[0]["id"].as_str().unwrap()]).unwrap(),
            1
        );
        blocked(&mut s, &id, "reconcile");
    }
}
