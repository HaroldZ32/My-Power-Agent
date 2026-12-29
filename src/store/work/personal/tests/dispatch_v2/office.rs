use super::*;

#[test]
fn dispatch_v2_secretary_reviews_are_independent_and_idempotent() {
    let (mut s, t, spec) = setup();
    let mut settings = tool(
        &t,
        &json!({"action":"set","project":"delta","enabled":true}),
    );
    settings["tool"] = json!("chat_briefing");
    let first = s.secretary(&settings).unwrap().value;
    assert_eq!(first["state"], "needs_review", "{first}");
    let replay = s.secretary(&settings).unwrap().value;
    assert_eq!(replay["request"], first["request"]);
    let mut sibling = settings.clone();
    sibling["args"]["enabled"] = json!(false);
    assert_eq!(s.secretary(&sibling).unwrap().value["state"], "conflict");
    sibling["args"]["item"] = json!(2);
    sibling["args"]["enabled"] = json!(true);
    let second = s.secretary(&sibling).unwrap().value;
    assert_eq!(second["state"], "needs_review", "{second}");
    assert_ne!(second["request"], first["request"]);
    let issued = s.secretary(&tool(&t, &spec)).unwrap().value;
    assert!(issued["goal"].is_string(), "{issued}");
    let key = field(&t, "request_id").unwrap();
    finish(
        &s.db,
        &json!({"request_id":key,"attempt":t["starts"],"answer":"R"}),
    )
    .unwrap();
    let state = receipt(&s.db, key).unwrap();
    let q = requests::get(&s.db, field(&first, "request").unwrap()).unwrap();
    let mut approve = json!({"action":"personal.decide","id":q["id"],"decision":"approve","revision":q["revision"]});
    assert!(s.secretary(&approve).is_err());
    approve["review_id"] = q["review_id"].clone();
    let approved = s.secretary(&approve).unwrap().value;
    assert_eq!(approved["state"], "executing");
    let perform = json!({"action":"personal.perform","id":q["id"],"resume":true});
    let done = s.secretary(&perform).unwrap().value;
    assert_eq!(done["state"], "done", "{done}");
    assert!(done["resume"].is_null());
    let status = json!({"action":"briefing.settings","project":"delta"});
    assert_eq!(s.secretary(&status).unwrap().value["enabled"], true);
    assert_eq!(
        s.secretary(&perform).unwrap().value["receipt_ref"],
        done["receipt_ref"]
    );
    assert_eq!(s.secretary(&approve).unwrap().value["replay"], true);
    let denied=s.secretary(&json!({"action":"personal.decide","id":second["request"],"decision":"deny","revision":second["revision"]})).unwrap().value;
    assert_eq!(denied["state"], "denied");
    let after = receipt(&s.db, key).unwrap();
    for k in ["status", "continuation", "decision_id", "waiting"] {
        assert_eq!(state[k], after[k]);
    }
    assert_eq!(count(&s.db, "personal_turns"), 1);
}

#[test]
fn dispatch_v2_clarified_secretary_effect_cannot_spawn_an_unrelated_item() {
    let (mut s, t, spec) = setup();
    let question = ask(&mut s, &t);
    let job = resume(&mut s, &t, &question);
    let mut proposal = tool(
        &job,
        &json!({"action":"set","project":"delta","enabled":true}),
    );
    proposal["tool"] = json!("chat_briefing");
    let card = s.secretary(&proposal).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(card["root_question_id"], question["request"]);
    assert_eq!(
        s.secretary(&proposal).unwrap().value["request"],
        card["request"]
    );
    assert!(s.secretary(&tool(&job, &spec)).is_err());
    assert_eq!(count(&s.db, "dispatch_call_items"), 1);
    let q = requests::get(&s.db, field(&card, "request").unwrap()).unwrap();
    let approved=s.secretary(&json!({"action":"personal.decide","id":q["id"],"decision":"approve","revision":q["revision"],"review_id":q["review_id"]})).unwrap().value;
    assert_eq!(approved["state"], "executing");
    let done = s
        .secretary(&json!({"action":"personal.perform","id":q["id"],"resume":true}))
        .unwrap()
        .value;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(
        receipt(&s.db, field(&job, "request_id").unwrap()).unwrap()["status"],
        "generating"
    );
}
