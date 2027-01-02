mod acceptance;
mod answers;
mod authorization;
mod disclosure;
mod waits;

use super::*;
use crate::store::{
    dispatch::{seal, Action, Item, Source},
    test_clock,
};
use std::time::Duration;

fn board(db: &Connection) -> Board {
    let p = Store::query_project(db, "delta").unwrap().unwrap();
    Board::load(db, &p).unwrap()
}

fn change(s: &mut Store, f: impl FnOnce(&mut Board)) -> Result<()> {
    let tx = s.db.transaction()?;
    let mut b = board(&tx);
    f(&mut b);
    b.version += 1;
    b.save(&tx, "delta")?;
    tx.commit()?;
    Ok(())
}

fn create(b: &mut Board, parent: Option<&str>, scope: &str) -> String {
    let mut a = json!({"outcome":"Project export","scope":scope,"acceptance":"Complete"});
    if let Some(root) = parent {
        a["parent"] = json!(root);
        a["owner"] = json!("8382");
    }
    b.create("0", &a).unwrap()
}

// Exercise the same sealed item and root transaction as the issuing path,
// with no dependency on the model's chosen wording or the daemon.
fn legacy_dispatch(s: &mut Store, items: u64) -> Vec<String> {
    team(s, "delta");
    let mut user = message(&s.db, "issue");
    user["text"] = json!(mint_random_hex(16).unwrap());
    begin_with_read_policy(&s.db, &user, true).unwrap();
    let t = launch(&s.db, "issue").unwrap();
    let tx = s.db.transaction().unwrap();
    let uid = knowledge::uid(&tx, "delta").unwrap();
    let src = Source {
        issuer: "0",
        device: "local",
        request: "issue",
        audience: field(&t["to"], "identity").unwrap(),
        session: field(&t, "session").unwrap(),
        original: field(&user, "text").unwrap(),
    }
    .record(&tx)
    .unwrap();
    let item = |slot| Item {
        uid: &uid,
        source: &src,
        slot,
    };
    for slot in 0..items {
        item(slot)
            .freeze(&tx, field(&user, "text").unwrap(), &json!({}))
            .unwrap();
    }
    seal(&tx, &src).unwrap();
    let mut b = board(&tx);
    let mut ids = vec![];
    for slot in (0..items).rev() {
        let root = create(&mut b, None, &format!("format {slot}"));
        let attempt = format!("root-{slot}");
        item(slot)
            .reserve(&tx, Action::Root, &attempt, &attempt)
            .unwrap();
        let receipt = json!({"goal":root,"state":"READY","items":items});
        item(slot)
            .complete(&tx, Action::Root, &attempt, &receipt)
            .unwrap();
        let mut plan = json!({"effect":{"kind":"goal","action":"create","dispatch":"queue","dispatch_item":{"source":src,"slot":slot}}});
        assert_eq!(orders::handed_off(&tx, &plan, &receipt).unwrap(), slot == 0);
        plan["effect"]["action"] = json!("consult_manager");
        assert!(!orders::handed_off(&tx, &plan, &receipt).unwrap());
        ids.push(root);
    }
    b.version += 1;
    b.save(&tx, "delta").unwrap();
    tx.commit().unwrap();
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":"issue","answer":"dispatched"}),
    )
    .unwrap();
    assert_eq!(receipt(&s.db, "issue").unwrap()["status"], "done");
    ids
}

fn dispatch(s: &mut Store, items: u64) -> Vec<String> {
    team(s, "delta");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    let mut user = message(&s.db, "issue");
    user["dispatch_protocol"] = json!(2);
    user["text"] = json!(mint_random_hex(16).unwrap());
    s.secretary(&user).unwrap();
    let turn = dispatch_v2::legacy_launch(&s.db, "issue");
    let spec =
        json!({"project_ref":uid,"work_kind":"change","outcome":mint_random_hex(16).unwrap()});
    let mut args = json!({"action":"create"});
    if items == 1 {
        args.as_object_mut()
            .unwrap()
            .extend(spec.as_object().unwrap().clone());
    } else {
        args["items"] = json!(vec![spec; items as usize]);
    }
    let reply=s.secretary(&json!({"action":"personal.tool","request_id":"issue","tool":"chat_goal","actor":turn["to"]["id"],"attempt":turn["starts"],"args":args})).unwrap().value;
    let proposals = reply["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(&reply));
    let roots = proposals
        .iter()
        .map(|card| {
            let issued = dispatch_v2::approve_dispatch(s, card);
            field(&issued, "goal").unwrap().to_owned()
        })
        .collect();
    finish(&s.db,&json!({"action":"personal.finish","request_id":"issue","answer":mint_random_hex(8).unwrap()})).unwrap();
    roots
}

fn submit(o: &mut Order, evidence: &str) {
    o.version += 1;
    o.state = "SUBMITTED".into();
    o.result = Some(evidence.into());
    o.delivery_run = Some(format!("run-{}-{}", o.id, o.version));
}

fn consume(s: &mut Store, enabled: bool) -> Result<Value> {
    Ok(s.secretary(&json!({"action":"tick","reports":enabled}))?
        .value)
}

fn reports(s: &Store) -> Vec<Value> {
    list(&s.db, &json!({})).unwrap()["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["source"] == "order_result")
        .cloned()
        .collect()
}

fn count(db: &Connection, state: &str) -> i64 {
    db.query_row(
        "SELECT count(*) FROM order_events WHERE state=?",
        [state],
        |r| r.get(0),
    )
    .unwrap()
}

fn fault(db: &Connection, at: &str) {
    db.execute_batch(&format!(
        "CREATE TRIGGER power_loss BEFORE {at} BEGIN SELECT RAISE(ABORT,'power_loss'); END;"
    ))
    .unwrap();
}

fn resume(db: &Connection) {
    db.execute_batch("DROP TRIGGER power_loss").unwrap();
}

#[test]
fn v16_sealed_dispatch_ends_in_any_order_without_arming_a_timer() {
    test_clock::at(now_ms(), || {
        let mut s = store();
        let ids = dispatch(&mut s, 2);
        change(&mut s, |b| {
            let child = create(b, Some(&ids[0]), "child");
            let i = b.index(&child).unwrap();
            submit(&mut b.orders[i], "internal");
            b.orders[0].state = "RUNNING".into();
        })
        .unwrap();
        change(&mut s, |b| {
            b.orders[0].state = "WAITING".into();
            b.orders[0].meeting_waits.insert("internal".into());
        })
        .unwrap();
        consume(&mut s, true).unwrap();
        assert!(reports(&s).is_empty());
        change(&mut s, |b| {
            b.orders[0].meeting_waits.clear();
            b.orders[0].state = "READY".into();
            b.orders[2].state = "READY".into();
            b.orders[2].version += 1;
        })
        .unwrap();
        let now = test_clock::advance(Duration::from_secs(72 * 3600));
        recovery::recover_pending(&s.db).unwrap();
        let jobs = recovery::tick(&s.db, now).unwrap();
        assert!(jobs["next_ms"].is_null() && jobs["jobs"] == json!([]));
        assert_eq!(count(&s.db, "pending"), 0);
        assert!(reports(&s).is_empty());
        begin(&s.db, &message(&s.db, "fresh")).unwrap();
        launch(&s.db, "fresh").unwrap();
        let obsolete=requests::tool(&s.db,&json!({"request_id":"fresh","actor":secretary_id(&s.db).unwrap(),
            "tool":"chat_follow","args":{"action":"status","request":"gone","wait_for_change":true}})).unwrap_err();
        assert_eq!(obsolete.code(), "upgrade_client_order_results_automatic");
        assert_eq!(receipt(&s.db, "issue").unwrap()["starts"], 1);
    });
}

#[test]
fn v17_replay_after_transaction_faults_delivers_once_and_only_sends_verified_context() {
    let mut s = store();
    let ids = dispatch(&mut s, 1);
    fault(&s.db, "INSERT ON order_events");
    assert!(change(&mut s, |b| submit(&mut b.orders[0], "lost")).is_err());
    assert_eq!(board(&s.db).orders[0].state, "READY");
    assert_eq!(count(&s.db, "pending"), 0);
    resume(&s.db);
    change(&mut s, |b| submit(&mut b.orders[0], "passed checks")).unwrap();
    for at in [
        "INSERT ON personal_turns WHEN NEW.body->>'source'='order_result'",
        "UPDATE ON order_events WHEN NEW.state='visible'",
    ] {
        fault(&s.db, at);
        assert!(consume(&mut s, true).is_err());
        assert!(reports(&s).is_empty());
        assert_eq!(count(&s.db, "pending"), 1);
        resume(&s.db);
    }
    recovery::recover_pending(&s.db).unwrap();
    consume(&mut s, true).unwrap();
    assert_eq!(count(&s.db, "visible"), 1);
    assert_eq!(reports(&s).len(), 1);
    fault(&s.db, "UPDATE ON order_events WHEN NEW.state='acked'");
    assert!(consume(&mut s, true).is_err());
    resume(&s.db);
    for _ in 0..2 {
        recovery::recover_pending(&s.db).unwrap();
        consume(&mut s, true).unwrap();
        assert_eq!(count(&s.db, "acked"), 1);
        assert_eq!(reports(&s).len(), 1);
    }
    let first = reports(&s).pop().unwrap();
    assert_eq!(first["order_receipt"]["order_id"], ids[0]);
    let key = field(&first, "request_id").unwrap();
    let batch = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(batch["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
    let turn = launch(&s.db, key).unwrap();
    assert_eq!(turn["order_report"]["evidence"], "passed checks");
    assert!(!turn
        .to_string()
        .contains(field(&receipt(&s.db, "issue").unwrap(), "text").unwrap()));
    for key in ["history", "open_matters", "continuation", "earlier_answers"] {
        assert!(turn[key].is_null());
    }
    assert!(launch(&s.db, key).is_err());
    let req = json!({"request_id":key,"actor":secretary_id(&s.db).unwrap(),"attempt":1,
        "tool":"chat_goal","args":{"action":"create","project":"delta"}});
    assert!(requests::tool(&s.db, &req).is_err());
    finish(&s.db,&json!({"action":"personal.finish","request_id":key,"attempt":1,"answer":"Ready to review."})).unwrap();
    recovery::recover_pending(&s.db).unwrap();
    consume(&mut s, true).unwrap();
    assert_eq!(reports(&s)[0]["answer"], "Ready to review.");
    assert_eq!(reports(&s)[0]["starts"], 1);
    assert_eq!(board(&s.db).orders.len(), 1);
}

#[test]
fn v18_late_results_never_restore_accepted_cancelled_or_reworked_submissions() {
    let mut s = store();
    dispatch(&mut s, 2);
    change(&mut s, |b| {
        submit(&mut b.orders[0], "first");
        submit(&mut b.orders[1], "second");
    })
    .unwrap();
    consume(&mut s, true).unwrap();
    let mut late = reports(&s)
        .into_iter()
        .map(|v| v["request_id"].clone())
        .collect::<Vec<_>>();
    change(&mut s, |b| {
        b.orders[0].state = "ACCEPTED".into();
        b.orders[1].state = "READY".into();
        b.orders[1].version += 1;
    })
    .unwrap();
    assert_eq!(count(&s.db, "accepted"), 1);
    assert_eq!(count(&s.db, "superseded"), 1);
    assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
    change(&mut s, |b| submit(&mut b.orders[1], "new submission")).unwrap();
    consume(&mut s, false).unwrap();
    let page = reports(&s);
    assert_eq!(page.len(), 3);
    let current = page
        .iter()
        .find(|t| t["order_receipt"]["status"] == "current")
        .unwrap();
    assert_eq!(current["order_receipt"]["evidence"], "new submission");
    assert_eq!(current["status"], "done");
    late.push(current["request_id"].clone());
    change(&mut s, |b| b.orders[1].state = "CANCELLED".into()).unwrap();
    consume(&mut s, true).unwrap();
    for key in late.into_iter().rev() {
        finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":key,"answer":"stale"}),
        )
        .unwrap();
    }
    for t in reports(&s) {
        assert!(t["answer"].is_null());
        assert!(t["order_receipt"]["evidence"].is_null());
        assert_ne!(t["order_receipt"]["status"], "current");
    }
}

#[test]
fn v19_distinct_first_revision_requests_and_terminal_failure_are_delivered_once() {
    let mut s = store();
    let ids = dispatch(&mut s, 1);
    change(&mut s, |b| {
        for slot in 0..3 {
            let child = create(b, Some(&ids[0]), &format!("dir-{slot}"));
            let i = b.index(&child).unwrap();
            let o = &mut b.orders[i];
            o.state = "WAITING".into();
            o.note = "Review internal scope".into();
            o.scope_request = json!({"status":"pending","scope_id":format!("scope-{slot}"),
                "version":1,"requires_user":slot!=2,"reason":"Need expanded scope"});
        }
    })
    .unwrap();
    for _ in 0..3 {
        consume(&mut s, true).unwrap();
    }
    let page = reports(&s);
    assert_eq!(page.len(), 2);
    assert_ne!(
        page[0]["order_receipt"]["object"],
        page[1]["order_receipt"]["object"]
    );
    assert!(page
        .iter()
        .all(|t| t["order_receipt"]["revision"] == 1 && t["starts"].is_null()));
    change(&mut s, |b| {
        let o = &mut b.orders[0];
        o.state = "FAILED".into();
        o.note = "Final failure".into();
        o.version += 1;
    })
    .unwrap();
    for _ in 0..2 {
        consume(&mut s, true).unwrap();
    }
    assert_eq!(reports(&s).len(), 3);
    assert_eq!(count(&s.db, "acked"), 3);
    let batch = recovery::tick(&s.db, now_ms()).unwrap();
    let jobs = batch["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 3);
    for (i, job) in jobs.iter().enumerate() {
        let key = field(&job["turn"], "request_id").unwrap();
        let report = launch(&s.db, key).unwrap();
        assert_eq!(
            report["order_report"]["kind"],
            if i < 2 { "root_scope" } else { "root_failed" }
        );
        finish(&s.db,&json!({"action":"personal.finish","request_id":key,"attempt":1,"answer":"Review the decision"})).unwrap();
    }
    assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    for t in reports(&s) {
        assert_eq!(t["order_receipt"], json!({"status":"unavailable"}));
        assert!(!t.to_string().contains("Final failure"));
        assert!(t["answer"].is_null());
    }
}

#[test]
fn v17_busy_reopen_and_loss_after_send_leave_one_readable_local_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("channel.sqlite3");
    let open = || Store::open(&path, 16, Default::default()).unwrap();
    let mut s = open();
    s.secretary(&json!({"action":"profile","role":"secretary","profile":{"harness":"pi","model":"fixture/bench"},"version":0})).unwrap();
    dispatch(&mut s, 1);
    change(&mut s, |b| submit(&mut b.orders[0], "committed")).unwrap();
    drop(s);
    let mut s = open();
    begin(&s.db, &message(&s.db, "busy")).unwrap();
    launch(&s.db, "busy").unwrap();
    consume(&mut s, true).unwrap();
    let first = reports(&s).pop().unwrap();
    let key = field(&first, "request_id").unwrap();
    assert_eq!(first["order_receipt"]["evidence"], "committed");
    assert_eq!(
        recovery::tick(&s.db, now_ms()).unwrap()["jobs"][0]["turn"]["request_id"],
        key
    );
    assert!(!ready(&s.db, key).unwrap());
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":"busy","answer":"done"}),
    )
    .unwrap();
    launch(&s.db, key).unwrap();
    recovery::dispatch(&s.db, &json!({"request_id":key,"attempt":1})).unwrap();
    drop(s);
    for _ in 0..2 {
        let mut s = open();
        recovery::recover_pending(&s.db).unwrap();
        consume(&mut s, true).unwrap();
        assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
        let page = reports(&s);
        assert_eq!(page.len(), 1);
        assert_eq!(page[0]["request_id"], key);
        assert_eq!(page[0]["order_receipt"]["evidence"], "committed");
        assert_eq!(page[0]["status"], "done");
        assert_eq!(page[0]["starts"], 1);
        assert!(page[0]["answer"].is_null());
    }
}

#[test]
fn v17_missing_visible_card_repairs_locally_without_repeating_a_prompt() {
    let mut s = store();
    dispatch(&mut s, 1);
    change(&mut s, |b| submit(&mut b.orders[0], "recover from board")).unwrap();
    consume(&mut s, true).unwrap();
    assert_eq!(count(&s.db, "visible"), 1);
    s.db.execute(
        "DELETE FROM personal_turns WHERE body->>'source'='order_result'",
        [],
    )
    .unwrap();
    for _ in 0..2 {
        consume(&mut s, true).unwrap();
    }
    let page = reports(&s);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0]["order_receipt"]["evidence"], "recover from board");
    assert_eq!(page[0]["status"], "done");
    assert!(page[0]["starts"].is_null());
    assert_eq!(count(&s.db, "acked"), 1);
}

#[test]
fn v18_retiring_an_open_report_invalidates_the_terminal_and_drops_late_callbacks() {
    let mut s = store();
    dispatch(&mut s, 1);
    change(&mut s, |b| submit(&mut b.orders[0], "first")).unwrap();
    consume(&mut s, true).unwrap();
    consume(&mut s, true).unwrap();
    let first = reports(&s).pop().unwrap();
    let key = field(&first, "request_id").unwrap();
    recovery::tick(&s.db, now_ms()).unwrap();
    launch(&s.db, key).unwrap();
    change(&mut s, |b| b.orders[0].state = "ACCEPTED".into()).unwrap();
    assert_eq!(consume(&mut s, true).unwrap()["reports"], true);
    assert_eq!(consume(&mut s, true).unwrap()["reports"], false);
    assert!(recovery::dispatch(&s.db, &json!({"request_id":key,"attempt":1})).is_err());
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":key,"attempt":1,"answer":"stale"}),
    )
    .unwrap();
    assert_eq!(reports(&s)[0]["order_receipt"]["status"], "accepted");
    assert!(reports(&s)[0]["answer"].is_null());
}

#[test]
fn v16_old_explicit_order_wait_never_replays_the_issuing_prompt() {
    for enabled in [true, false] {
        let s = store();
        begin(&s.db, &message(&s.db, "retired")).unwrap();
        s.db.execute("UPDATE personal_turns SET status='waiting',body=json_set(body,'$.progress.wait.kind','order','$.progress.wake','order') WHERE request_id='retired'",[]).unwrap();
        if enabled {
            recovery::recover_pending(&s.db).unwrap();
        } else {
            recover(&s.db).unwrap();
        }
        assert_eq!(receipt(&s.db, "retired").unwrap()["status"], "interrupted");
        assert_eq!(recovery::tick(&s.db, now_ms()).unwrap()["jobs"], json!([]));
    }
}

#[test]
fn v19_check_the_original_run_only_when_the_outcome_is_unknown() {
    let mut s = store();
    let ids = dispatch(&mut s, 1);
    change(&mut s, |b| {
        let child = create(b, Some(&ids[0]), "retry");
        let i = b.index(&child).unwrap();
        b.orders[i].note = "transient error".into();
        b.orders[i].state = "READY".into();
    })
    .unwrap();
    consume(&mut s, true).unwrap();
    assert!(reports(&s).is_empty());
    change(&mut s, |b| {
        b.orders[1].state = "WAITING".into();
        b.orders[1].reconciliation = Some("unknown-run".into());
    })
    .unwrap();
    consume(&mut s, true).unwrap();
    let page = reports(&s);
    assert_eq!(page.len(), 1);
    let report = &page[0]["order_receipt"];
    assert_eq!(report["kind"], "root_reconcile");
    assert_eq!(report["object"], "unknown-run");
    assert_eq!(report["order_id"], ids[0]);
    assert_eq!(report["reconcile_required"], true);
    assert!(report["question"].is_null() && report["failure"].is_null());
}

#[test]
fn v17_replay_backlog_respects_the_consumer_page_and_keeps_resident_wakes_separate() {
    let mut s = store();
    team(&mut s, "delta");
    for n in 0..34 {
        let version = board(&s.db).version;
        let req = json!({"action":"create","request_id":format!("root-{n}"),"version":version,
            "scope":format!("input-{n}"),"outcome":"Manual","acceptance":"Complete"});
        s.work_control(WorkCommand::User {
            project: "delta".into(),
            request: req,
        })
        .unwrap();
    }
    change(&mut s, |b| {
        for o in &mut b.orders {
            submit(o, "manual")
        }
    })
    .unwrap();
    s.db.execute("INSERT INTO order_events(uid,order_id,kind,object,version,audience,created_ms)
        SELECT uid,order_id,'resident_inbox',object,version,'human:0',created_ms FROM order_events LIMIT 1",[]).unwrap();
    consume(&mut s, false).unwrap();
    assert_eq!(count(&s.db, "visible"), 32);
    for _ in 0..3 {
        consume(&mut s, false).unwrap();
    }
    assert_eq!(count(&s.db, "acked"), 34);
    assert_eq!(count(&s.db, "pending"), 1);
    assert_eq!(
        s.db.query_row(
            "SELECT count(DISTINCT body->>'result_event') FROM personal_turns",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        34
    );
}

#[test]
fn v17_result_evidence_keeps_a_complete_digest_and_the_final_caveat() {
    let mut s = store();
    dispatch(&mut s, 1);
    let evidence = format!(
        "{} SHA-256 {}. Check rounding before publication.",
        "Compatibility verified. ".repeat(30),
        "0123456789abcdef".repeat(4)
    );
    assert!(evidence.len() > 768);
    change(&mut s, |b| submit(&mut b.orders[0], &evidence)).unwrap();
    consume(&mut s, true).unwrap();
    let card = reports(&s).remove(0);
    assert_eq!(card["order_receipt"]["evidence"], evidence);
    let key = field(&card, "request_id").unwrap();
    let batch = recovery::tick(&s.db, now_ms()).unwrap();
    assert_eq!(batch["jobs"].as_array().unwrap().len(), 1);
    let t = launch(&s.db, key).unwrap();
    assert_eq!(t["order_report"]["evidence"], evidence);
    assert!(t["order_report"]["outcome"].is_null());

    let mut other = store();
    dispatch(&mut other, 1);
    let sensitive = format!("{} password=redaction-fixture", "checked ".repeat(100));
    change(&mut other, |b| submit(&mut b.orders[0], &sensitive)).unwrap();
    consume(&mut other, true).unwrap();
    let withheld = reports(&other).remove(0);
    assert_eq!(withheld["order_receipt"]["evidence"], "[withheld]");
    assert!(!withheld.to_string().contains("redaction-fixture"));
}

// Start at the current composer and issue a real root. Only subsequent
// worker results are injected, at the same boundary as the v2 cases above.
fn issued_assignment() -> (Store, String) {
    let (mut s, t, spec) = dispatch_v2::setup_v2(true);
    let mut call = dispatch_v2::tool(
        &t,
        &json!({"item":1,"intent":"execute","project_ref":spec["project_ref"],
        "goal":spec["outcome"],"constraints":{"work_kind":"read_only","delivery":"local_only"}}),
    );
    call["tool"] = json!("assignment_create");
    let rec = s.secretary(&call).unwrap().value;
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],
        "answer":mint_random_hex(8).unwrap()}),
    )
    .unwrap();
    for _ in 0..12 {
        let out = s
            .execute_control(ControlCommand::AdvanceAssignment)
            .unwrap()
            .value;
        if out["due_ms"].as_i64().is_none_or(|due| due > now_ms()) {
            break;
        }
    }
    let id: String =
        s.db.query_row(
            "SELECT id FROM chat_requests WHERE state='item_pending' AND body->>'operation_id'=?",
            [rec["operation_id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    let q = requests::get(&s.db, &id).unwrap();
    let receipt=s.secretary(&json!({"action":"personal.decide","id":id,"revision":q["revision"],
         "decision":"approve","review_id":q["review_id"],"presented_format":crate::secretary::ASSIGNMENT_DIRECT_FORMAT})).unwrap().value;
    let root:String=s.db.query_row("SELECT d.order_id FROM order_dispatch d JOIN dispatch_items i USING(source,slot,uid)
        JOIN dispatch_call_items m ON m.operation_id=i.evidence WHERE m.protocol=3 AND m.assignment_ref=? AND i.evidence=?",
        params![rec["assignment_ref"].as_str(),rec["operation_id"].as_str()],|row|row.get(0)).unwrap();
    assert_eq!(receipt["goal"], root);
    (s, root)
}

#[test]
fn assignment_delivery_rework_has_one_report_per_version_and_no_self_wakes() {
    let (mut s, root) = issued_assignment();
    // A wake can upsert an existing row. A row count alone would miss it.
    s.db.execute_batch("CREATE TEMP TRIGGER no_insert_advance BEFORE INSERT ON assignment_outbox WHEN NEW.kind='advance'
        BEGIN SELECT RAISE(ABORT,'unexpected_insert'); END;
        CREATE TEMP TRIGGER no_update_advance BEFORE UPDATE ON assignment_outbox WHEN NEW.kind='advance'
        BEGIN SELECT RAISE(ABORT,'unexpected_update'); END;").unwrap();
    assert_eq!(board(&s.db).orders[0].id, root);
    let mut revisions = vec![];
    for pass in 1..=2 {
        let evidence = mint_random_hex(24).unwrap();
        change(&mut s, |b| submit(&mut b.orders[0], &evidence)).unwrap();
        let version = board(&s.db).orders[0].version;
        revisions.push(version);
        for _ in 0..2 {
            change(&mut s, |_| {}).unwrap();
            consume(&mut s, false).unwrap();
        }
        let page = reports(&s);
        assert_eq!(page.len(), pass);
        let current: Vec<_> = page
            .iter()
            .map(|r| &r["order_receipt"])
            .filter(|r| r["status"] == "current")
            .collect();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0]["order_id"], root);
        assert_eq!(current[0]["revision"], version);
        assert_eq!(current[0]["evidence"], evidence);
        change(&mut s, |b| {
            let o = &mut b.orders[0];
            o.state = if pass == 1 { "READY" } else { "ACCEPTED" }.into();
            o.version += 1;
        })
        .unwrap();
        assert!(reports(&s)
            .iter()
            .all(|r| r["order_receipt"]["evidence"].is_null() && r["answer"].is_null()));
    }
    assert!(revisions[1] > revisions[0]);
    assert_eq!(count(&s.db, "superseded"), 1);
    assert_eq!(count(&s.db, "accepted"), 1);
    let counts:(i64,i64,i64)=s.db.query_row("SELECT (SELECT count(*) FROM order_dispatch),
        (SELECT count(*) FROM order_events),count(DISTINCT version) FROM order_events
        WHERE order_id=? AND kind='root_submitted' AND audience='human:0' AND visible_ref IS NOT NULL",
        [root],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(counts, (1, 2, 2));
}
