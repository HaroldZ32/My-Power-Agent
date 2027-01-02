//! Opaque assignment and manager protocol tests. No real provider or clock wait.
use super::*;

fn alerts(s: &Store) -> Value {
    list(&s.db, &json!({})).unwrap()["assignment_alerts"].clone()
}

#[test]
fn assignment_attention_acknowledging_an_unbound_brief_never_releases_or_dispatches() {
    let (mut s, t) = lab(false, false);
    let mut req = dispatch_v2::tool(
        &t,
        &json!({"item":1,"goal":mint_random_hex(12).unwrap(),
        "intent":"execute","constraints":{"work_kind":"read_only"}}),
    );
    req["tool"] = json!("assignment_create");
    s.secretary(&req).unwrap();
    advance(&mut s);
    let alert = alerts(&s)[0].clone();
    assert_eq!(alert["kind"], "manager_attention");
    let ack = |stage: &str| {
        json!({"action":"personal.notice_ack","stage":stage,"notice_id":alert["notice_id"],
        "assignment_ref":alert["assignment_ref"], "revision":alert["revision"], "operation_id":alert["operation_id"]})
    };
    assert!(s.secretary(&ack("read")).is_err());
    let displayed = s.secretary(&ack("displayed")).unwrap().value;
    assert_eq!(s.secretary(&ack("displayed")).unwrap().value, displayed);
    s.secretary(&ack("read")).unwrap();
    advance(&mut s);
    let read = alerts(&s)[0].clone();
    assert!(read["displayed_ms"].is_i64() && read["read_ms"].is_i64());
    assert_eq!(read["notice_id"], alert["notice_id"]);
    assert_eq!(orders(&s), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_attempts"), 0);
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert!(s.secretary(&ack("displayed")).is_err());
}

#[test]
fn assignment_attention_unbound_and_unavailable_manager_needs_no_project_or_root() {
    let (mut s, t) = lab(false, false);
    let goal = mint_random_hex(12).unwrap();
    let mut req = dispatch_v2::tool(
        &t,
        &json!({"item":1,"goal":goal,"intent":"execute",
        "constraints":{"work_kind":"read_only"}}),
    );
    req["tool"] = json!("assignment_create");
    let rec = s.secretary(&req).unwrap().value;
    advance(&mut s);
    let first = alerts(&s);
    assert_eq!(first.as_array().unwrap().len(), 1, "{first} {rec}");
    assert_eq!(first[0]["reason"], "manager_offline");
    assert_eq!(first[0]["operation_id"], rec["operation_id"]);
    assert!(first[0]["project"].is_null());
    assert_eq!(first[0]["options"], json!(["wait", "configure"]));
    assert!(!first.to_string().contains(&goal));
    assert_eq!(assignment::alerts(&s.db, "foreign").unwrap(), json!([]));
    for _ in 0..2 {
        s.secretary(&json!({"action":"recover_turns","recovery":true}))
            .unwrap();
        advance(&mut s);
        assert_eq!(alerts(&s), first);
    }
    // Simulate an interrupted local publication. Restoring the service
    // must invalidate this owner before another occurrence can be sent.
    assert_eq!(
        s.db.execute(
            "UPDATE assignment_outbox SET state='leased',holder='previous',
        lease_version=version,attempt_id=?,lease_epoch=lease_epoch+1,due_ms=?,receipt=NULL
        WHERE dedup=? AND kind='notify' AND target->>'$.notify.event'='manager_attention'",
            params![
                mint_random_hex(16).unwrap(),
                now_ms() + 60_000,
                first[0]["notice_id"].as_str()
            ]
        )
        .unwrap(),
        1
    );
    let service = secretary::Service::load(&s.db).unwrap().version();
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":service})).unwrap();
    advance(&mut s);
    assert_eq!(alerts(&s), json!([]));
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM assignment_outbox WHERE kind='notify'
        AND holder IS NULL AND state='done' AND receipt->>'resolved_ms' IS NOT NULL"
        ),
        1
    );
    assert_eq!(
        s.db.execute(
            "UPDATE assignment_outbox SET receipt='{}' WHERE holder='previous'
        AND state='leased' AND dedup=?",
            [first[0]["notice_id"].as_str()]
        )
        .unwrap(),
        0
    );
    // No recovery, expiry or assignment edit between these transitions.
    let service = secretary::Service::load(&s.db).unwrap().version();
    s.secretary(&json!({"action":"profile","role":"manager","profile":null,"version":service}))
        .unwrap();
    advance(&mut s);
    let removed = alerts(&s);
    assert_eq!(removed[0]["reason"], "manager_offline", "{removed}");
    assert_ne!(removed[0]["notice_id"], first[0]["notice_id"]);
    director::replace_appointment(&s.db, None, &json!({})).unwrap();
    advance(&mut s);
    let changed = alerts(&s);
    assert_eq!(changed[0]["reason"], "manager_changed", "{changed}");
    assert_eq!(changed[0]["operation_id"], rec["operation_id"]);
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_attempts"), 0);
    assert_eq!(orders(&s), 0);
    verify(&s);
}

#[test]
fn assignment_attention_known_unsent_outage_clears_on_send_but_unknown_is_not_a_bypass() {
    let (mut s, t) = lab(true, false);
    let rec = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    let info = phase(&mut s, "inspect", &pending[0]).unwrap();
    let job = &info["ticket"];
    assert_eq!(
        phase(&mut s, "finish", job).unwrap()["update"]["reason"],
        "manager_offline"
    );
    advance(&mut s);
    let offline = alerts(&s);
    assert_eq!(offline[0]["reason"], "manager_service", "{offline}");
    assert_eq!(offline[0]["assignment_ref"], rec["assignment_ref"]);
    assert_eq!(orders(&s), 0);
    phase(&mut s, "finish", job).unwrap();
    advance(&mut s);
    assert_eq!(alerts(&s), offline);
    phase(&mut s, "send", job).unwrap();
    assert_eq!(alerts(&s), json!([]));
    s.secretary(&json!({"action":"recover_turns","recovery":true}))
        .unwrap();
    advance(&mut s);
    let unknown = alerts(&s);
    assert_eq!(unknown.as_array().unwrap().len(), 1, "{unknown}");
    assert_eq!(unknown[0]["reason"], "manager_reply_unknown");
    assert_ne!(unknown[0]["notice_id"], offline[0]["notice_id"]);
    assert_eq!(unknown[0]["options"], json!(["wait", "inspect"]));
    assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 0);
    assert_eq!(orders(&s), 0);
    let mut forged = job.clone();
    forged["epoch"] = json!(0);
    assert!(tool(&mut s, &forged, "manager_submit", &submit(&forged)).is_err());
    assert!(phase(&mut s, "send", job).is_err());
    assert_eq!(alerts(&s), unknown);
    tool(&mut s, job, "manager_submit", &submit(job)).unwrap();
    assert!(phase(&mut s, "send", job).is_err());
    assert_eq!(
        tool(&mut s, job, "manager_submit", &submit(job)).unwrap()["replay"],
        true
    );
    let mut different = submit(job);
    different["recommendation"] = json!("needs_review");
    assert!(tool(&mut s, job, "manager_submit", &different).is_err());
    assert_eq!(orders(&s), 0);
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    assert_eq!(
        phase(&mut s, "pending", &Value::Null).unwrap()[0]["received"],
        true
    );
    phase(&mut s, "finish", job).unwrap();
    phase(&mut s, "finish", job).unwrap();
    advance(&mut s);
    assert_eq!(orders(&s), 1);
    assert_eq!(alerts(&s), json!([]));
    verify(&s);
}

#[test]
fn assignment_attention_expiry_wakes_without_new_input_and_does_not_dispatch() {
    let (mut s, t) = lab(true, false);
    let until = now_ms() + 60_000;
    s.db.execute(
        "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',?)",
        [until],
    )
    .unwrap();
    let rec = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    assert_eq!(alerts(&s), json!([]));
    assert_eq!(count(&s,"SELECT count(*) FROM assignment_outbox WHERE target->>'$.notify.event'='manager_expiry' AND state='pending'"),1);
    // Move the term and its clock wake together past the boundary.
    s.db.execute(
        "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',1)",
        [],
    )
    .unwrap();
    s.db.execute(
        "UPDATE assignment_outbox SET due_ms=1 WHERE target->>'$.notify.event'='manager_expiry'",
        [],
    )
    .unwrap();
    advance(&mut s);
    let expired = alerts(&s);
    assert_eq!(expired.as_array().unwrap().len(), 1, "{expired}");
    assert_eq!(expired[0]["reason"], "manager_expired");
    assert_eq!(expired[0]["operation_id"], rec["operation_id"]);
    assert_eq!(expired[0]["options"], json!(["wait", "appointment"]));
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    advance(&mut s);
    assert_eq!(alerts(&s), expired);
    s.db.execute(
        "UPDATE director_manager SET epoch=epoch+1,agent=NULL,policy='{}'",
        [],
    )
    .unwrap();
    assert_eq!(alerts(&s), json!([]));
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    advance(&mut s);
    let changed = alerts(&s);
    assert_eq!(changed[0]["reason"], "manager_changed");
    assert_ne!(expired[0]["notice_id"], changed[0]["notice_id"]);
    assert_eq!(orders(&s), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 0);
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert_eq!(alerts(&s), json!([]));
}

#[test]
fn assignment_attention_offline_expiry_replaces_the_earlier_occurrence() {
    let (mut s, t) = lab(false, false);
    s.db.execute(
        "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',?)",
        [now_ms() + 60_000],
    )
    .unwrap();
    let rec = create(&mut s, &t, 1, false);
    advance(&mut s);
    let offline = alerts(&s);
    assert_eq!(offline[0]["reason"], "manager_offline");
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM assignment_plans WHERE blocked_since_ms IS NOT NULL"
        ),
        1
    );
    let boundary = now_ms();
    s.db.execute(
        "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',?)",
        [boundary],
    )
    .unwrap();
    s.db.execute(
        "UPDATE assignment_outbox SET due_ms=? WHERE target->>'$.notify.event'='manager_expiry'",
        [boundary],
    )
    .unwrap();
    advance(&mut s);
    let expired = alerts(&s);
    assert_eq!(expired.as_array().unwrap().len(), 1, "{expired}");
    assert_eq!(expired[0]["reason"], "manager_expired");
    assert_ne!(offline[0]["notice_id"], expired[0]["notice_id"]);
    assert_eq!(expired[0]["assignment_ref"], rec["assignment_ref"]);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM assignment_plans WHERE blocked_since_ms IS NOT NULL"
        ),
        0
    );
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    advance(&mut s);
    assert_eq!(alerts(&s), expired);
    assert_eq!(orders(&s), 0);
    verify(&s);
}

#[test]
fn assignment_attention_late_reply_cannot_sign_for_a_new_term() {
    let (mut s, t) = lab(true, false);
    create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    s.db.execute("UPDATE director_manager SET epoch=epoch+1", [])
        .unwrap();
    tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
    let result = phase(&mut s, "finish", &job).unwrap();
    assert!(!result["update"]["goal"].is_string());
    advance(&mut s);
    let changed = alerts(&s);
    assert_eq!(changed[0]["reason"], "manager_changed", "{changed}");
    assert_eq!(orders(&s), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 0);
    verify(&s);
}
