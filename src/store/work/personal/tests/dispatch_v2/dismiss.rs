//! Opaque protocol fixtures exercise the v2 secretary mailbox and the same
//! read, review, decision and ledger paths used by the home client.
use super::*;

fn open(s: &Store, turn: &Value, uid: &Value) -> Value {
    matters::record_proposal_outcome(
        &s.db,
        turn,
        "chat_briefing",
        &json!({}),
        matters::ProposalOutcome::Failed {
            reason: "model_source_unavailable",
            project: uid.as_str().map(|u| ("delta".to_owned(), u.to_owned())),
        },
    )
    .unwrap()
    .unwrap()
}

fn follow(turn: &Value, m: &Value, action: &str) -> Value {
    let mut req = tool(
        turn,
        &json!({"action":action,"matter_id":m["matter_id"],"revision":m["revision"]}),
    );
    req["tool"] = json!("chat_follow");
    req
}

fn decision(s: &Store, proposed: &Value) -> Value {
    let q = requests::get(&s.db, field(proposed, "request").unwrap()).unwrap();
    json!({"action":"personal.decide","decision":"approve","id":q["id"],
        "revision":q["revision"],"review_id":q["review_id"]})
}

fn stored(s: &Store, turn: &Value, m: &Value) -> Value {
    matters::read_matter_by_id(
        &s.db,
        field(&turn["to"], "identity").unwrap(),
        field(m, "matter_id").unwrap(),
    )
    .unwrap()
    .unwrap()
}

#[test]
fn v2_matter_dismiss_reviews_the_exact_private_record_and_replays_once() {
    let (mut s, t, spec) = setup();
    let matter = open(&s, &t, &spec["project_ref"]);
    let before = count(&s.db, "order_dispatch");
    let status = follow(&t, &matter, "status");
    let seen = s.secretary(&status).unwrap().value;
    assert_eq!(seen["state"], "verified", "{seen}");
    let mut request = follow(&t, &matter, "dismiss");
    request["args"]["project"] = json!("delta");
    let proposed = s.secretary(&request).unwrap().value;
    assert_eq!(proposed["state"], "needs_review", "{proposed}");
    let q = requests::get(&s.db, field(&proposed, "request").unwrap()).unwrap();
    assert_eq!(q["effect"]["kind"], "matter_dismiss");
    assert_eq!(q["effect"]["matter_id"], matter["matter_id"]);
    assert_eq!(q["effect"]["revision"], matter["revision"]);
    assert_eq!(
        q["envelope"]["review_sources"][0]["call_id"],
        seen["call_id"]
    );
    assert_eq!(q["envelope"]["review"], "before_dispatch");
    assert_eq!(
        s.secretary(&request).unwrap().value["request"],
        proposed["request"]
    );
    let mut wrong = request.clone();
    wrong["args"]["revision"] = json!(99);
    assert_eq!(s.secretary(&wrong).unwrap().value["state"], "conflict");
    let mut duplicate = request.clone();
    duplicate["args"]["item"] = json!(2);
    assert_eq!(
        s.secretary(&duplicate).unwrap_err().code(),
        "item_request_pending"
    );
    let approve = decision(&s, &proposed);
    let mut stale = approve.clone();
    stale["review_id"] = json!(mint_random_hex(16).unwrap());
    assert!(s.secretary(&stale).is_err());
    assert_eq!(stored(&s, &t, &matter), matter);
    let done = s.secretary(&approve).unwrap().value;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["operation_id"], proposed["operation_id"]);
    assert_eq!(done["matter_id"], matter["matter_id"]);
    assert_eq!(done["matter_revision"], 2);
    assert_eq!(done["status"], "cancelled");
    for replay in [&approve, &request] {
        let result = s.secretary(replay).unwrap().value;
        assert_eq!(result["replay"], true);
        assert_eq!(result["matter_revision"], 2);
        assert_eq!(result["operation_id"], proposed["operation_id"]);
    }
    let closed = stored(&s, &t, &matter);
    assert_eq!(closed["state"], "cancelled");
    assert_eq!(closed["revision"], 2);
    assert_eq!(closed["closed_reason"], "dismissed");
    assert_eq!(count(&s.db, "chat_requests"), 1);
    assert_eq!(count(&s.db, "order_dispatch"), before);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn v2_matter_dismiss_rechecks_actor_scope_revision_and_live_project_grant() {
    for revoked in [true, false] {
        let (mut s, t, spec) = setup();
        let matter = open(&s, &t, &spec["project_ref"]);
        let req = follow(&t, &matter, "dismiss");
        let mut bad = req.clone();
        bad["actor"] = json!(mint_random_hex(8).unwrap());
        assert!(s.secretary(&bad).is_err());
        for (field, invalid) in [
            ("revision", Value::Null),
            ("revision", json!(3)),
            ("matter_id", Value::Null),
            ("project", json!("del")),
            ("request", json!(mint_random_hex(16).unwrap())),
            ("approve", json!(true)),
        ] {
            bad = req.clone();
            bad["args"][field] = invalid;
            assert!(s.secretary(&bad).is_err(), "{field}");
        }
        assert_eq!(count(&s.db, "chat_requests"), 0);
        let proposed = s.secretary(&req).unwrap().value;
        let approve = decision(&s, &proposed);
        if revoked {
            let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
            s.secretary(&json!({"action":"access","project":"delta","instance":spec["project_ref"],"enabled":false,"version":v})).unwrap();
        } else {
            let updated = open(&s, &t, &spec["project_ref"]);
            assert_eq!(updated["matter_id"], matter["matter_id"]);
            assert_ne!(updated["revision"], matter["revision"]);
        }
        assert!(s.secretary(&approve).is_err());
        assert_eq!(stored(&s, &t, &matter)["state"], "open");
        assert_eq!(count(&s.db, "order_dispatch"), 0);
    }
}

#[test]
fn v2_matter_dismiss_keeps_active_decisions_and_declined_closures_intact() {
    let (mut s, t, _) = setup();
    let mut settings = tool(
        &t,
        &json!({"action":"set","project":"delta","enabled":true}),
    );
    settings["tool"] = json!("chat_briefing");
    let pending = s.secretary(&settings).unwrap().value;
    let active = matters::read_matter_by_request(
        &s.db,
        field(&t["to"], "identity").unwrap(),
        field(&pending, "request").unwrap(),
    )
    .unwrap()
    .unwrap();
    let attempt = follow(&t, &active, "dismiss");
    assert_eq!(
        s.secretary(&attempt).unwrap_err().code(),
        "use_withdraw_for_active_request"
    );
    let matter = open(&s, &t, &Value::Null);
    let request = follow(&t, &matter, "dismiss");
    let proposed = s.secretary(&request).unwrap().value;
    let deny = json!({"action":"personal.decide","id":proposed["request"],"revision":proposed["revision"],"decision":"deny"});
    assert_eq!(s.secretary(&deny).unwrap().value["state"], "denied");
    let approve = decision(&s, &proposed);
    assert!(s.secretary(&approve).is_err());
    assert_eq!(stored(&s, &t, &matter), matter);
    assert_eq!(stored(&s, &t, &active), active);
    assert_eq!(count(&s.db, "order_dispatch"), 0);
}
