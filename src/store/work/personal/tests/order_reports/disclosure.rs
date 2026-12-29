//! Structured mailbox tests. No host, generated speech or fixtures acting as
//! a model; the source and the post-commit side effects are the assertions.
use super::*;

fn open(s: &Store, key: &str) -> Value {
    let mut req = message(&s.db, key);
    req["text"] = json!(mint_random_hex(16).unwrap());
    begin_with_read_policy(&s.db, &req, true).unwrap();
    launch(&s.db, key).unwrap()
}

fn lookup(s: &mut Store, turn: &Value, args: Value) -> Result<Value> {
    Ok(
        s.secretary(&json!({"action":"personal.tool","tool":"chat_lookup",
        "request_id":turn["request_id"],"actor":turn["to"]["id"],"attempt":turn["starts"],
        "args":args}))?
            .value,
    )
}

#[test]
fn disclosure_delivered_report_requires_one_version_bound_review() {
    let mut s = store();
    let order = dispatch(&mut s, 1).pop().unwrap();
    change(&mut s, |b| submit(&mut b.orders[0], "body-canary")).unwrap();
    consume(&mut s, false).unwrap();
    let report = reports(&s).pop().unwrap();
    let turn = open(&s, "check-body");
    let key = &report["request_id"];
    assert_eq!(turn["report_references"][0]["report_ref"], *key);
    assert_eq!(turn["report_references"][0]["order_id"], order);
    assert!(!turn.to_string().contains("body-canary"));
    let queue = lookup(&mut s, &turn, json!({"project":"delta","view":"progress"})).unwrap();
    assert!(queue["orders"][0]["title"].is_null());
    assert!(queue["lines"][1]["title"].is_null());
    assert!(receipt(&s.db, "check-body").unwrap()["review_required"].is_null());
    let args = json!({"project":"delta","view":"reports","report_ref":key});
    fault(
        &s.db,
        "UPDATE ON personal_turns WHEN NEW.body->>'review_required'=1",
    );
    assert!(lookup(&mut s, &turn, args.clone()).is_err());
    resume(&s.db);
    assert!(receipt(&s.db, "check-body").unwrap()["review_required"].is_null());
    let result = lookup(&mut s, &turn, args.clone()).unwrap();
    assert_eq!(result["items"][0]["evidence"], "body-canary");
    let current = receipt(&s.db, "check-body").unwrap();
    assert_eq!(current["review_required"], true);
    assert_eq!(current["review_sources"][0]["report_ref"], *key);
    assert_eq!(current["review_sources"][0]["call_id"], result["call_id"]);
    assert!(!current["review_sources"]
        .to_string()
        .contains("body-canary"));
    assert_eq!(board(&s.db).orders[0].state, "SUBMITTED");
    let proposal = s
        .secretary(&json!({"action":"personal.tool","tool":"chat_goal",
        "request_id":turn["request_id"],"actor":turn["to"]["id"],"attempt":1,
        "args":{"action":"rework","project":"delta","goal":order,"note":"fix-01"}}))
        .unwrap()
        .value;
    let id = field(&proposal, "request").unwrap();
    let end = finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":turn["request_id"],"attempt":1}),
    )
    .unwrap();
    assert!(end["manager_consultation"].is_null());
    assert_eq!(board(&s.db).orders[0].state, "SUBMITTED");
    let review = requests::get(&s.db, id).unwrap();
    assert_eq!(review["envelope"]["review"], "before_dispatch");
    assert_eq!(
        review["envelope"]["review_sources"],
        current["review_sources"]
    );
    assert_eq!(
        review["effect"]["order"]["version"],
        report["order_receipt"]["version"]
    );
    assert_eq!(
        list(&s.db, &json!({})).unwrap()["pending"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut decision = json!({"action":"personal.decide","id":id,"revision":review["revision"],
        "decision":"approve","review_id":"stale"});
    assert!(s.secretary(&decision).is_err());
    decision["review_id"] = review["review_id"].clone();
    s.secretary(&decision).unwrap();
    let perform = json!({"action":"personal.perform","id":id});
    let applied = s.secretary(&perform).unwrap().value;
    assert_eq!(applied["state"], "done");
    let b = board(&s.db);
    assert_ne!(b.orders[0].state, "SUBMITTED");
    s.secretary(&perform).unwrap();
    assert_eq!(board(&s.db).version, b.version);
    let fresh = open(&s, "fresh-item");
    assert!(fresh["review_required"].is_null());
    assert!(!fresh["history"].to_string().contains("body-canary"));
    assert!(fresh["report_references"].as_array().unwrap().is_empty());
    assert!(lookup(&mut s, &fresh, args).is_err());
}

#[test]
fn disclosure_revoked_or_replaced_report_never_falls_through_to_another_version() {
    let mut s = store();
    dispatch(&mut s, 1);
    change(&mut s, |b| submit(&mut b.orders[0], "earlier")).unwrap();
    consume(&mut s, false).unwrap();
    let turn = open(&s, "stale-report");
    let key = &turn["report_references"][0]["report_ref"];
    assert!(key.is_string());
    change(&mut s, |b| submit(&mut b.orders[0], "later")).unwrap();
    consume(&mut s, false).unwrap();
    let args = json!({"project":"delta","view":"reports","report_ref":key});
    assert!(lookup(&mut s, &turn, args).is_err());
    let fresh = reports(&s)
        .into_iter()
        .find(|t| t["order_receipt"]["status"] == "current")
        .unwrap();
    assert_ne!(fresh["request_id"], *key);
    let args = json!({"project":"delta","view":"reports","report_ref":fresh["request_id"]});
    s.db.execute(
        "UPDATE personal_turns SET identity='other' WHERE request_id=?",
        [fresh["request_id"].as_str()],
    )
    .unwrap();
    assert!(lookup(&mut s, &turn, args).is_err());
    assert!(receipt(&s.db, "stale-report").unwrap()["review_required"].is_null());
}

#[test]
fn disclosure_parent_and_queued_siblings_share_the_authentication_boundary() {
    let mut s = store();
    let order = dispatch(&mut s, 1).pop().unwrap();
    let parent = open(&s, "parent-request");
    s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.dispatch_protocol',2) WHERE request_id='parent-request'",[]).unwrap();
    let mut ask = || {
        s.secretary(&json!({"action":"personal.tool","tool":"chat_question",
            "request_id":parent["request_id"],"actor":parent["to"]["id"],"attempt":1,
            "args":{"question":mint_random_hex(8).unwrap(),"choices":["A","B"]}}))
            .unwrap()
            .value
    };
    let a = ask();
    let b = ask();
    finish(&s.db,&json!({"action":"personal.finish","request_id":parent["request_id"],"attempt":1,"answer":"a"})).unwrap();
    let mut choose = |q: &Value| {
        s.secretary(&json!({"action":"personal.decide","decision":"answer",
            "id":q["request"],"revision":q["revision"],"choices":[1]}))
            .unwrap()
            .value
    };
    let first_id = choose(&a);
    let second_id = choose(&b);
    let second_key = field(&second_id, "resume_id").unwrap();
    let first = launch(&s.db, field(&first_id, "resume_id").unwrap()).unwrap();
    let lookup_result = lookup(
        &mut s,
        &first,
        json!({"project":"delta","view":"progress","order_id":order}),
    )
    .unwrap();
    let original = receipt(&s.db, "parent-request").unwrap();
    assert_eq!(original["review_required"], true);
    assert_eq!(
        original["review_sources"][0]["call_id"],
        lookup_result["call_id"]
    );
    assert_eq!(
        receipt(&s.db, second_key).unwrap()["review_sources"],
        original["review_sources"]
    );
    assert_eq!(original["status"], "done");
    s.db.execute(
        "UPDATE personal_turns SET identity='other' WHERE request_id='parent-request'",
        [],
    )
    .unwrap();
    assert!(receipt(&s.db, second_key).is_err());
}

#[test]
fn disclosure_v2_permission_does_not_include_legacy_queue_titles() {
    let mut s = store();
    dispatch(&mut s, 1);
    let mut req = message(&s.db, "queue-only");
    req["text"] = json!(mint_random_hex(16).unwrap());
    begin_with_read_policy(&s.db, &req, false).unwrap();
    s.db.execute(
        "UPDATE personal_turns SET body=json_set(body,'$.dispatch_protocol',2)
        WHERE request_id='queue-only'",
        [],
    )
    .unwrap();
    let turn = launch(&s.db, "queue-only").unwrap();
    let page = lookup(&mut s, &turn, json!({"view":"progress","project":"delta"})).unwrap();
    assert_eq!(page["state"], "waiting");
    finish(
        &s.db,
        &json!({"request_id":"queue-only","reason":"service_interrupted"}),
    )
    .unwrap();
    let grant = requests::decide(
        &s.db,
        &json!({"id":page["request"],"revision":1,"decision":"once"}),
    )
    .unwrap();
    let data = &grant["resume"]["continuation"];
    assert!(data["orders"][0]["order_id"].is_string());
    assert!(data["orders"][0]["title"].is_null());
    assert!(receipt(&s.db, "queue-only").unwrap()["review_required"].is_null());
}

#[test]
fn disclosure_frozen_plan_survives_a_later_sibling_read_before_or_after_approval() {
    for approved in [false, true] {
        let mut s = store();
        let order = dispatch(&mut s, 1).pop().unwrap();
        change(&mut s, |b| submit(&mut b.orders[0], "v1")).unwrap();
        consume(&mut s, false).unwrap();
        let report = reports(&s).pop().unwrap();
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
        s.secretary(
            &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
        )
        .unwrap();
        let mut msg = message(&s.db, "pending-review");
        msg["text"] = json!(mint_random_hex(16).unwrap());
        msg["dispatch_protocol"] = json!(2);
        begin_with_read_policy(&s.db, &msg, true).unwrap();
        let parent = launch(&s.db, "pending-review").unwrap();
        let revision = board(&s.db).orders[0].version;
        let q = s
            .secretary(&json!({"action":"personal.tool","tool":"chat_question",
            "request_id":parent["request_id"],"actor":parent["to"]["id"],"attempt":1,
            "args":{"question":mint_random_hex(8).unwrap(),"choices":["A","B"]}}))
            .unwrap()
            .value;
        let source = lookup(
            &mut s,
            &parent,
            json!({"project":"delta","view":"reports","report_ref":report["request_id"]}),
        )
        .unwrap();
        let plan=s.secretary(&json!({"action":"personal.tool","tool":"chat_goal",
            "request_id":parent["request_id"],"actor":parent["to"]["id"],"attempt":1,
            "args":{"action":"rework","project_ref":uid,"order_id":order,"revision":revision,"note":mint_random_hex(8).unwrap()}})).unwrap().value;
        let id = field(&plan, "request").unwrap();
        finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":parent["request_id"],"attempt":1}),
        )
        .unwrap();
        let frozen = requests::get(&s.db, id).unwrap();
        assert_eq!(
            frozen["envelope"]["review_sources"][0]["call_id"],
            source["call_id"]
        );
        let decision = json!({"action":"personal.decide","id":id,"revision":frozen["revision"],
            "decision":"approve","review_id":frozen["review_id"]});
        if approved {
            s.secretary(&decision).unwrap();
        }
        let resume = s
            .secretary(&json!({"action":"personal.decide","decision":"answer",
            "id":q["request"],"revision":q["revision"],"choices":[1]}))
            .unwrap()
            .value;
        let child = launch(&s.db, field(&resume, "resume_id").unwrap()).unwrap();
        let detail = lookup(
            &mut s,
            &child,
            json!({"project":"delta","view":"progress","order_id":order}),
        )
        .unwrap();
        let current = receipt(&s.db, "pending-review").unwrap();
        assert_eq!(current["review_sources"][1]["call_id"], detail["call_id"]);
        if !approved {
            let mut stale = decision.clone();
            stale["review_id"] = json!("other");
            assert!(s.secretary(&stale).is_err());
            s.secretary(&decision).unwrap();
        }
        let req = json!({"action":"personal.perform","id":id});
        let done = s.secretary(&req).unwrap().value;
        assert_eq!(done["state"], "done", "{done}");
        let b = board(&s.db);
        assert_ne!(b.orders[0].state, "SUBMITTED");
        s.secretary(&req).unwrap();
        assert_eq!(board(&s.db).version, b.version);
        assert_eq!(
            receipt(&s.db, "pending-review").unwrap()["review_sources"],
            current["review_sources"]
        );
    }
}
