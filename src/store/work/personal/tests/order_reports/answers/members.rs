use super::*;
use reports::answers::test_receipts;
use reports::members::{apply, offer};

fn waiting_team(s: &mut Store) {
    waiting_children(s, 4);
}

fn waiting_children(s: &mut Store, children: usize) {
    let root = dispatch(s, 1).remove(0);
    let note = mint_random_hex(8).unwrap();
    let opts = json!({"options":[mint_random_hex(8).unwrap(),mint_random_hex(8).unwrap()],
        "recommended":2,"multiple":true});
    change(s, |b| {
        b.orders[0].meeting_first = false;
        b.orders[0].state = "WAITING".into();
        b.orders[0].note = mint_random_hex(8).unwrap();
        for i in 0..children {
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
    let _guard = test_receipts(true);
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
        assert!(reports::validate(&s.db, &row).is_err());
        let child = &b.orders[b.index(field(r, "order_id").unwrap()).unwrap()];
        assert_eq!(r["state"], child.state);
        assert_eq!(r["version"], child.version);
        assert_eq!(r["answer_receipt"]["status"], "answered");
        assert_eq!(r["answer_receipt"]["question_id"], r["object"]);
        assert!(r.get("question").is_none());
    }
}

fn complete_referral(s: &mut Store, withdraw: bool, recover: bool) {
    use crate::orchestrator::environment::{AttemptUpdate, RunUpdate};
    change(s, |b| b.wake_parent(&b.orders[0].id.clone())).unwrap();
    let job = s.work_control(WorkCommand::Next).unwrap().value;
    assert_eq!(job["owner"], "8381", "{job}");
    let run = field(&job, "run").unwrap().to_owned();
    let q = &job["member_questions"][0];
    assert_eq!(q["raised"], withdraw, "{job}");
    let op = if withdraw {
        "withdraw_question"
    } else {
        "raise_question"
    };
    let mut result = json!({"action":"wait","note":mint_random_hex(8).unwrap(),
        "actions":[{"action":op,"id":q["id"],"question_id":q["question_id"]}]});
    if withdraw {
        result["options"] = Value::Null;
    }
    s.work_control(WorkCommand::ObserveRun {
        run: run.clone(),
        update: RunUpdate::Attempt(AttemptUpdate::Sending(None)),
    })
    .unwrap();
    let interact = |s: &mut Store, request| {
        s.work_control(WorkCommand::Interact {
            run: run.clone(),
            actor: "8381".into(),
            request,
            observed: Value::Null,
        })
        .unwrap()
        .value
    };
    let preview = interact(s, json!({"action":"preview","result":result}));
    let receipt = interact(
        s,
        json!({"action":"confirm","review_id":preview["review_id"],
        "request_id":mint_random_hex(8).unwrap(),"result":result}),
    );
    assert_eq!(receipt["status"], "accepted");
    s.work_control(WorkCommand::Stage {
        run: run.clone(),
        result,
    })
    .unwrap();
    assert_eq!(board(&s.db).orders[0].state, "RUNNING");
    let final_op = if recover {
        WorkCommand::FinalizeWork {
            run: run.clone(),
            capture: false,
        }
    } else {
        WorkCommand::Finish { run: run.clone() }
    };
    let out = s.work_control(final_op).unwrap().value;
    assert!(out.get("error").is_none(), "{out}");
    let b = board(&s.db);
    let state = if withdraw { "READY" } else { "WAITING" };
    assert_eq!(b.orders[0].state, state);
    assert_eq!(out["state"], state);
    assert_eq!(out["version"], b.version);
    assert_eq!(b.orders[1].state, "WAITING");
    assert_eq!(q["question_id"], json!(b.orders[1].question_id));
    let logged =
        s.db.query_row(
            "SELECT response FROM work_log WHERE project='delta' AND request_id=?",
            [format!("internal:finish-{run}")],
            |r| stored_json(r.get(0)?),
        )
        .unwrap();
    assert_eq!(logged, out);
    let settled = s
        .work_request(
            "delta",
            "0",
            &json!({"action":"run.receipt","ticket":receipt["ticket"]}),
        )
        .unwrap()
        .value;
    assert_eq!(settled["status"], "completed");
    assert_eq!(settled["outcome"], out);
    assert_eq!(settled["order_version"], b.orders[0].version);
    let (attempt, wait): (String, Option<String>) =
        s.db.query_row(
            "SELECT state,waiting_for FROM order_attempts WHERE run=? AND ended_ms IS NOT NULL",
            [&run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    if withdraw {
        assert_eq!(attempt, "completed");
        assert!(wait.is_none());
    } else {
        assert_eq!(attempt, "waiting");
        assert_eq!(wait.as_deref(), Some("dependency"));
    }
}

#[test]
fn member_question_disable_after_restart_returns_each_delivery_stage_once() {
    let _on = test_receipts(true);
    for (ticks, state) in ["pending", "visible", "acked"].into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("channel.sqlite3");
        let open = || Store::open(&path, 16, Default::default()).unwrap();
        let mut s = open();
        s.secretary(&json!({"action":"profile","role":"secretary",
            "profile":{"harness":"pi","model":"fixture/bench"},"version":0}))
            .unwrap();
        waiting_children(&mut s, 1);
        complete_referral(&mut s, false, false);
        for _ in 0..ticks {
            consume(&mut s, true).unwrap();
        }
        assert_eq!(count(&s.db, state), 1);
        let before = board(&s.db);
        let prior = reports(&s).pop().map(|mut row| {
            reports::display_with_review(&s.db, &mut row, true).unwrap();
            assert_eq!(row["order_receipt"]["status"], "current");
            json!({"action":"personal.answer_order","order_report":row["request_id"],
                "review":row["order_receipt"]["answer_review"],"choices":[1]})
        });
        assert_eq!(prior.is_some(), ticks > 0);
        drop(s);

        {
            let _off = test_receipts(false);
            let mut s = open();
            if let Some(req) = &prior {
                assert!(s.secretary(req).is_err());
                let mut row = reports(&s).pop().unwrap();
                reports::display_with_review(&s.db, &mut row, true).unwrap();
                assert_eq!(row["order_receipt"], json!({"status":"unavailable"}));
            }
            let out = s
                .secretary(&json!({"action":"tick","reports":true}))
                .unwrap();
            assert!(out
                .events
                .iter()
                .any(|e| e.kind == "work_changed" && e.project_name == "delta"));
            assert_eq!(count(&s.db, "withheld"), 1);
            let after = board(&s.db);
            assert_eq!(after.orders[0].state, "READY");
            assert_eq!(after.orders[0].version, before.orders[0].version + 1);
            assert_eq!(json!(after.orders[1]), json!(before.orders[1]));
            assert_eq!(reports(&s).len(), usize::from(ticks > 0));
            consume(&mut s, true).unwrap();
            assert_eq!(board(&s.db).version, after.version);
        }
        let mut s = open();
        consume(&mut s, true).unwrap();
        assert_eq!(count(&s.db, "withheld"), 1);
        assert_eq!(reports(&s).len(), usize::from(ticks > 0));
        if let Some(req) = &prior {
            assert!(s.secretary(req).is_err());
        }
        let next = s.work_control(WorkCommand::Next).unwrap().value;
        assert_eq!(next["order_id"], before.orders[0].id);
        assert_eq!(next["member_questions"][0]["raised"], false);
        assert_eq!(
            next["member_questions"][0]["question_id"],
            json!(before.orders[1].question_id)
        );
    }
}

#[test]
fn member_question_answer_resumes_the_member_then_wakes_the_leader() {
    let _guard = test_receipts(true);
    let mut s = store();
    waiting_children(&mut s, 1);
    complete_referral(&mut s, false, false);
    let request = cards(&mut s).remove(0);
    let saved = s.secretary(&request).unwrap().value;
    assert_eq!(saved["status"], "answered");
    let answered = board(&s.db);
    assert_eq!(answered.orders[0].state, "WAITING");
    assert_eq!(answered.orders[1].state, "READY");
    {
        let _off = test_receipts(false);
        consume(&mut s, true).unwrap();
        assert_eq!(s.secretary(&request).unwrap().value, saved);
        assert_eq!(board(&s.db).version, answered.version);
    }
    let job = s.work_control(WorkCommand::Next).unwrap().value;
    assert_eq!(job["owner"], "8382");
    assert_eq!(job["order_id"], saved["id"]);
    let q = &job["continuation"]["questions"][0];
    assert_eq!(q["id"], request["review"]["question_id"]);
    assert_eq!(q["answered_by"], "0");
    assert_eq!(q["answer"], answered.orders[1].note);
    assert_eq!(board(&s.db).orders[0].state, "WAITING");
    let run = field(&job, "run").unwrap().to_owned();
    s.work_control(WorkCommand::Stage {
        run: run.clone(),
        result: json!({"action":"submit","evidence":mint_random_hex(8).unwrap()}),
    })
    .unwrap();
    let out = s.work_control(WorkCommand::Finish { run }).unwrap().value;
    assert_eq!(out["state"], "SUBMITTED", "{out}");
    let completed = board(&s.db);
    assert_eq!(completed.orders[1].state, "SUBMITTED");
    assert_eq!(completed.orders[0].state, "READY");
    let next = s.work_control(WorkCommand::Next).unwrap().value;
    assert_eq!(next["owner"], "8381");
    assert_eq!(next["order_id"], answered.orders[0].id);
}

#[test]
fn member_question_withdrawal_settles_the_actual_run_and_its_receipt() {
    reports::answers::with_receipts(|| {
        for recover in [false, true] {
            let mut s = store();
            waiting_team(&mut s);
            complete_referral(&mut s, false, recover);
            let request = cards(&mut s).remove(0);
            complete_referral(&mut s, true, recover);
            assert!(waiting(&s.db, &request));
            assert!(answer(&mut s, &request, true).is_err());
            let next = s.work_control(WorkCommand::Next).unwrap().value;
            assert_eq!(next["owner"], "8381", "{next}");
            assert_eq!(next["member_questions"][0]["raised"], false);
        }
    });
}

#[test]
fn member_question_withdrawal_reappointment_and_revocation_reject_late_answers() {
    let _guard = test_receipts(true);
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
    consume(&mut s, false).unwrap();
    assert_eq!(count(&s.db, "withheld"), 1);
}

#[test]
fn member_question_requires_both_live_identities_at_answer_time() {
    let _guard = test_receipts(true);
    for who in ["8381", "8382"] {
        let mut s = store();
        waiting_team(&mut s);
        refer(&mut s, "raise_question", &[1], true, false).unwrap();
        let request = cards(&mut s).remove(0);
        let mut row = reports(&s).remove(0);
        s.db.execute(
            "UPDATE person_profiles SET identity=? WHERE agent=?",
            params![mint_random_hex(16).unwrap(), who],
        )
        .unwrap();
        assert!(answer(&mut s, &request, true).is_err());
        reports::display_with_review(&s.db, &mut row, true).unwrap();
        assert_eq!(row["order_receipt"], json!({"status":"unavailable"}));
        assert!(waiting(&s.db, &request));
        consume(&mut s, false).unwrap();
        assert_eq!(board(&s.db).orders[0].state, "READY");
    }
}

#[test]
fn member_question_revocation_returns_pending_visible_and_acked_questions_once() {
    let _guard = test_receipts(true);
    for ticks in 0..=2 {
        let mut s = store();
        waiting_team(&mut s);
        refer(&mut s, "raise_question", &[1, 2], true, false).unwrap();
        for _ in 0..ticks {
            consume(&mut s, true).unwrap();
        }
        let before = board(&s.db);
        assert_eq!(count(&s.db, ["pending", "visible", "acked"][ticks]), 2);
        let prior = if ticks == 2 { cards(&mut s) } else { vec![] };
        let t = receipt(&s.db, "issue").unwrap();
        let out = s
            .secretary(&json!({"action":"personal.revoke","session":t["session"]}))
            .unwrap();
        assert!(out
            .events
            .iter()
            .any(|e| e.kind == "work_changed" && e.project_name == "delta"));
        assert_eq!(count(&s.db, "withheld"), 2);
        let after = board(&s.db);
        assert_eq!(after.orders[0].state, "READY");
        assert_eq!(after.orders[0].version, before.orders[0].version + 1);
        for i in [1, 2] {
            assert_eq!(after.orders[i].state, "WAITING");
            assert_eq!(after.orders[i].question_id, before.orders[i].question_id);
        }
        for request in prior {
            assert!(answer(&mut s, &request, true).is_err());
        }
        consume(&mut s, true).unwrap();
        assert_eq!(board(&s.db).version, after.version);
    }
}

#[test]
fn member_question_count_signals_following_pages_on_the_real_run() {
    reports::answers::with_receipts(|| {
        let mut s = store();
        waiting_team(&mut s);
        change(&mut s, |b| {
            let root = b.orders[0].id.clone();
            for _ in 0..65 {
                create(b, Some(&root), &mint_random_hex(8).unwrap());
            }
            let questions: Vec<_> = b.orders.drain(1..3).collect();
            b.orders.extend(questions);
            b.wake_parent(&root);
        })
        .unwrap();
        let job = s.work_control(WorkCommand::Next).unwrap().value;
        assert_eq!(job["owner"], "8381");
        assert_eq!(job["member_question_count"], 2);
        assert_eq!(job["member_questions"], json!([]));
        assert!(job.get("member_question_refs").is_none());
        let mut view = job["board"].clone();
        let mut seen = 0;
        while let Some(cursor) = view["next_after"].as_str() {
            view = s
                .work_control(WorkCommand::Interact {
                    run: field(&job, "run").unwrap().into(),
                    actor: "8381".into(),
                    request: json!({"action":"read","after":cursor}),
                    observed: Value::Null,
                })
                .unwrap()
                .value;
            assert_eq!(view["member_question_count"], 2);
            assert!(view.get("member_question_refs").is_none());
            seen += view["member_questions"].as_array().unwrap().len();
        }
        assert_eq!(seen, 2);
    });
}
