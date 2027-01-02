use super::*;
use reports::members::{apply, offer};

fn waiting_team(s: &mut Store) {
    let root = dispatch(s, 1).remove(0);
    let note = mint_random_hex(8).unwrap();
    let opts = json!({"options":[mint_random_hex(8).unwrap(),mint_random_hex(8).unwrap()],
        "recommended":2,"multiple":true});
    change(s, |b| {
        b.orders[0].meeting_first = false;
        b.orders[0].state = "WAITING".into();
        b.orders[0].note = mint_random_hex(8).unwrap();
        for i in 0..4 {
            create(b, Some(&root), &mint_random_hex(8).unwrap());
            let child = b.orders.last_mut().unwrap();
            if i < 3 {
                child.state = "WAITING".into();
                child.note = note.clone();
                if i < 2 {
                    child.attach_options(&opts).unwrap();
                }
            }
        }
    })
    .unwrap();
    assert!(reports(s).is_empty());
}

// Use the ordinary immutable run claim and the same save transaction as
// completion. A local switch avoids mutating process settings for other tests.
fn refer(s: &mut Store, op: &str, indices: &[usize], enabled: bool, stale: bool) -> Result<()> {
    let tx = s.db.transaction()?;
    let mut b = board(&tx);
    let p = Store::query_project(&tx, "delta")?.unwrap();
    let root = &b.orders[0];
    let run = mint_random_hex(12)?;
    let mut job = json!({"run":run,"owner":root.owner,"order":root,"board":b.agent_page(&p,&root.owner,&Value::Null)?,
        "seat":b.seats[&root.owner],"appointment":b.appointments[&root.owner]});
    offer(&tx, &p, &b, root, &mut job)?;
    let offered = job["member_questions"].as_array().unwrap();
    assert_eq!(offered.len(), 2);
    for (q, child) in offered.iter().zip(&b.orders[1..3]) {
        assert_eq!(q["id"], child.id);
        assert_eq!(q["question_id"], json!(child.question_id));
        assert!(q["raised"].is_boolean());
        assert!(q.get("question").is_none());
    }
    tx.execute(
        "INSERT INTO work_runs(id,project,owner,order_id,started_ms) VALUES(?,'delta',?,?,?)",
        params![run, root.owner, root.id, now_ms()],
    )?;
    environment::claim(&tx, &p, &job)?;
    let actions: Vec<_> = indices
        .iter()
        .map(|i| {
            json!({"action":op,"id":b.orders[*i].id,
        "question_id":b.orders[*i].question_id})
        })
        .collect();
    let reply = json!({"action":"wait","note":mint_random_hex(8)?,"actions":actions});
    if stale {
        b.orders[*indices.last().unwrap()].version += 1;
    }
    for a in &actions {
        apply(&tx, &p, &mut b, &run, &reply, a, enabled)?;
    }
    b.version += 1;
    b.save(&tx, "delta")?;
    tx.execute(
        "UPDATE work_runs SET ended_ms=? WHERE id=?",
        params![now_ms(), run],
    )?;
    tx.commit()?;
    Ok(())
}

fn cards(s: &mut Store) -> Vec<Value> {
    consume(s, true).unwrap();
    consume(s, true).unwrap();
    reports(s)
        .into_iter()
        .filter_map(|mut row| {
            reports::display_with_review(&s.db, &mut row, false).unwrap();
            assert_eq!(row["order_receipt"]["status"], "unavailable");
            reports::display_with_review(&s.db, &mut row, true).unwrap();
            let r = &row["order_receipt"];
            if r["status"] != "current" {
                return None;
            }
            assert_eq!(row["status"], "done");
            assert!(reports::validate(&s.db, &row).is_err());
            assert_eq!(r["kind"], "member_question");
            assert_eq!(r["forwarded_by"], "8381");
            assert_eq!(r["owner"], "8382");
            let b = board(&s.db);
            let original = &b.orders[b.index(field(r, "order_id").unwrap()).unwrap()];
            let q = original.reportable_question().unwrap();
            assert_eq!(r["root_order_id"], b.orders[0].id);
            assert_eq!(r["target"], original.id);
            assert_eq!(r["question"], q["question"]);
            assert_eq!(r["object"], q["question_id"]);
            assert_eq!(r["revision"], q["version"]);
            assert_eq!(r["options"], q["options"]);
            assert_eq!(r["answer_review"]["asked_by"], "8382");
            Some(
                json!({"action":"personal.answer_order","order_report":row["request_id"],
            "review":r["answer_review"],"choices":[2,1]}),
            )
        })
        .collect()
}

#[test]
fn member_question_only_the_observing_leader_can_refer_an_explicit_question() {
    let mut s = store();
    waiting_team(&mut s);
    let b = board(&s.db);
    let action = json!({"action":"raise_question","id":b.orders[1].id,
        "question_id":b.orders[1].question_id,"request_id":mint_random_hex(8).unwrap(),
        "expected_instance":knowledge::uid(&s.db,"delta").unwrap(),"version":b.version});
    assert!(s.work_request("delta", "8382", &action).is_err());
    assert_eq!(count(&s.db, "pending"), 0);
    assert_eq!(
        refer(&mut s, "raise_question", &[1], false, false)
            .unwrap_err()
            .code(),
        "question_receipts_disabled"
    );
    for (indices, stale) in [([1, 2], true), ([1, 3], false), ([1, 1], false)] {
        assert!(refer(&mut s, "raise_question", &indices, true, stale).is_err());
        assert_eq!(count(&s.db, "pending"), 0);
    }
    refer(&mut s, "raise_question", &[1, 2], true, false).unwrap();
    assert!(refer(&mut s, "raise_question", &[1], true, false).is_err());
    let requests = cards(&mut s);
    assert_eq!(requests.len(), 2);
    let mut crossed = requests[0].clone();
    crossed["order_report"] = requests[1]["order_report"].clone();
    assert!(answer(&mut s, &crossed, true).is_err());
    assert!(answer(&mut s, &requests[1], false).is_err());
    let mut second = requests[1].clone();
    second["choices"] = json!([]);
    second["text"] = json!(mint_random_hex(8).unwrap());
    let saved = answer(&mut s, &second, true).unwrap();
    let b = board(&s.db);
    assert_eq!(b.orders[0].state, "WAITING");
    assert!(waiting(&s.db, &requests[0]));
    assert_eq!(b.orders[3].state, "WAITING");
    assert_eq!(b.orders[4].state, "READY");
    let child = &b.orders[b.index(field(&saved, "id").unwrap()).unwrap()];
    assert_eq!(child.state, "READY");
    let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
    let context = continuation::context(&s.db, &p, &b, child).unwrap();
    assert_eq!(
        context["questions"][0]["id"],
        second["review"]["question_id"]
    );
    assert_eq!(context["questions"][0]["answered_by"], "0");
    assert_eq!(context["questions"][0]["answer"], second["text"]);
    change(&mut s, |b| b.wake_parent(&b.orders[0].id.clone())).unwrap();
    let first = answer(&mut s, &requests[0], true).unwrap();
    let b = board(&s.db);
    let child = &b.orders[b.index(field(&first, "id").unwrap()).unwrap()];
    let q = continuation::context(&s.db, &p, &b, child).unwrap();
    let choices = &q["questions"][0]["options"]["choices"];
    assert_eq!(
        child.note,
        format!(
            "{}\n{}",
            choices[1].as_str().unwrap(),
            choices[0].as_str().unwrap()
        )
    );
    assert_eq!(answer(&mut s, &second, false).unwrap(), saved);
    assert!(answer(&mut s, &requests[1], true).is_err());
    assert_eq!(board(&s.db).version, b.version);
    for mut row in reports(&s) {
        reports::display_with_review(&s.db, &mut row, true).unwrap();
        let r = &row["order_receipt"];
        assert_eq!(r["answer_receipt"]["status"], "answered");
        assert_eq!(r["answer_receipt"]["question_id"], r["object"]);
        assert!(r.get("question").is_none());
    }
}

#[test]
fn member_question_withdrawal_reappointment_and_revocation_reject_late_answers() {
    let mut s = store();
    waiting_team(&mut s);
    refer(&mut s, "raise_question", &[1], true, false).unwrap();
    let first = cards(&mut s).remove(0);
    refer(&mut s, "withdraw_question", &[1], true, false).unwrap();
    assert_eq!(board(&s.db).orders[0].state, "READY");
    assert!(waiting(&s.db, &first));
    assert!(answer(&mut s, &first, true).is_err());
    refer(&mut s, "raise_question", &[1], true, false).unwrap();
    let next = cards(&mut s).remove(0);
    assert_ne!(next["order_report"], first["order_report"]);
    assert_eq!(
        next["review"]["question_id"],
        first["review"]["question_id"]
    );
    assert!(answer(&mut s, &first, true).is_err());
    for who in ["8381", "8382"] {
        let current = cards(&mut s).remove(0);
        change(&mut s, |b| {
            b.appointments
                .insert(who.into(), mint_random_hex(12).unwrap());
        })
        .unwrap();
        assert!(answer(&mut s, &current, true).is_err());
        assert!(waiting(&s.db, &current));
        refer(&mut s, "raise_question", &[1], true, false).unwrap();
    }
    let latest = cards(&mut s).remove(0);
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert_eq!(
        answer(&mut s, &latest, true).unwrap_err().code(),
        "report_unavailable"
    );
    assert!(waiting(&s.db, &latest));
}
