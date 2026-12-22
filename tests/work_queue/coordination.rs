use super::*;

fn appointment(s: &mut Store, epoch: i64, level: i64, contact: bool) -> Value {
    internal(
        s,
        direct(
            json!({"action":"appoint","agent":"3","projects":["a","b"],"epoch":epoch,
        "level":level,"expires_ms":4102444800000i64,"watch":true,"contact":contact}),
        ),
    )
}

fn view(s: &mut Store) -> Value {
    internal(s, direct(json!({"action":"coordination.list"})))
}

fn review(view: &Value) -> Value {
    json!({"action":"coordination.review","epoch":view["epoch"],"problem":view["conflicts"][0]["problem"]})
}

fn model(r: &Value, generated: Value) -> W {
    W::Director {
        device: None,
        request: r.clone(),
        generated: Some(generated),
    }
}

fn reserve(s: &mut Store, r: &Value) -> Value {
    internal(s, model(r, json!({"reserve":true,"watch":true})))
}

fn conflict_fixture(f: &Fixture) -> Store {
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    for p in ["a", "b"] {
        automatic(&mut s, p);
        write(&mut s, p, goal());
        let lead = internal(&mut s, W::Next);
        assert_eq!(lead["project"], p);
        complete(
            &mut s,
            &lead,
            json!({"action":"wait","note":"private instruction","actions":[
            {"action":"create","owner":"2","outcome":"hidden details","scope":"src","acceptance":"verified"}]}),
        );
        write(&mut s, p, json!({"action":"automatic","on":false}));
    }
    for p in ["a", "b"] {
        write(&mut s, p, json!({"action":"automatic","on":true}));
    }
    write(&mut s, "b", goal());
    s
}

#[test]
fn only_actual_competing_demand_crosses_the_project_boundary() {
    let f = Fixture::new();
    let mut s = conflict_fixture(&f);
    automatic(&mut s, "private");
    write(&mut s, "private", goal());
    assert_eq!(view(&mut s)["status"], "user");
    appointment(&mut s, 0, 1, false);
    let first = view(&mut s);
    let item = &first["conflicts"][0];
    assert_eq!(first["conflicts"].as_array().unwrap().len(), 1, "{first}");
    assert_eq!(item["agent"], "2");
    assert_eq!(item["requests"].as_array().unwrap().len(), 2);
    assert_eq!(item["options"]["move"]["candidate"]["project"], "b");
    assert_eq!(item["options"]["move"]["candidate"]["owner"], "1");
    for project in first["projects"].as_array().unwrap() {
        assert_eq!(project["counts"]["normal_wait"], 1, "{project}");
    }
    for marker in [
        "private",
        "hidden details",
        "/unused",
        "credentials",
        "token",
    ] {
        assert!(!first.to_string().contains(marker));
    }
    let mut held = goal();
    held["hold"] = json!(true);
    write(&mut s, "a", held);
    assert_eq!(review(&first), review(&view(&mut s)));
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    assert_eq!(view(&mut s)["conflicts"], json!([]));
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let worker = internal(&mut s, W::Next);
    assert_eq!(worker["owner"], "2");
    let active = view(&mut s);
    assert_eq!(active["conflicts"][0]["requests"][0]["phase"], "running");
    assert_ne!(review(&active), review(&first));
    complete(
        &mut s,
        &worker,
        json!({"action":"wait","note":"private worker question"}),
    );
    let waiting = view(&mut s);
    // The member is waiting for an answer. The *leader* now has two
    // schedulable duties (answer A and start B's independent goal).
    assert_eq!(waiting["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(waiting["conflicts"][0]["agent"], "1");
    assert_eq!(
        waiting["projects"][0]["counts"]["leader_action"], 1,
        "{waiting}"
    );
    assert!(!waiting.to_string().contains("private"));
}

#[test]
fn one_manager_review_survives_restart_and_only_explicit_availability_is_relayed() {
    let f = Fixture::new();
    let mut s = conflict_fixture(&f);
    appointment(&mut s, 0, 1, true);
    let r = review(&view(&mut s));
    let reserved = reserve(&mut s, &r);
    assert!(reserved["ticket"].is_string());
    let response = json!({"ticket":reserved["ticket"],"reply":{"choice":"wait","ask":true,
        "recipient":"0","operation":{"action":"cancel"},"text":"forged private message"}});
    let sent = internal(&mut s, model(&r, response.clone()));
    assert_eq!(sent["contact"]["status"], "delivered");
    drop(s);
    let mut s = f.open();
    assert_eq!(reserve(&mut s, &r), sent);
    assert!(s
        .execute_control(ControlCommand::Work(model(&r, response)))
        .is_err());
    let list = s
        .execute("2", &json!({"op":"direct","request":{"action":"list"}}))
        .unwrap()
        .0;
    let messages = list["items"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    let question = &messages[0];
    assert_eq!(question["from"]["address"]["id"], "3");
    assert!(!question["text"].as_str().unwrap().contains("forged"));
    let reply = |s: &mut Store, key: &str, text: &str| {
        s.execute(
            "2",
            &json!({"op":"direct","request":{"action":"send","request_id":key,
           "text":text,"reply_to":question["message_id"],"to":[question["from"]["address"]]}}),
        )
        .unwrap();
    };
    reply(&mut s, "first", "do not forward");
    assert_eq!(reserve(&mut s, &r), sent);
    reply(&mut s, "second", "忙碌");
    let receipt = reserve(&mut s, &r);
    assert_eq!(receipt["contact"]["availability"], "busy");
    assert!(!receipt.to_string().contains("do not forward"));
    assert_eq!(
        internal(&mut s, direct(json!({"action":"inbox","project":"a"})))["entries"],
        json!([])
    );
    appointment(&mut s, 1, 1, false);
    assert!(s
        .execute_control(ControlCommand::Work(model(&r, json!({"reserve":true}))))
        .is_err());
    assert_ne!(r, review(&view(&mut s)));
}

#[test]
fn manager_review_is_bound_to_its_term_contact_grant_and_exact_work() {
    let f = Fixture::new();
    let mut s = conflict_fixture(&f);
    appointment(&mut s, 0, 0, false);
    let r = review(&view(&mut s));
    let reserved = reserve(&mut s, &r);
    let answer = json!({"ticket":reserved["ticket"],"reply":{"choice":"move","ask":true}});
    let observation = internal(&mut s, model(&r, answer));
    assert_eq!(observation["status"], "observation");
    assert!(observation["contact"].is_null());
    appointment(&mut s, 1, 1, true);
    let r = review(&view(&mut s));
    let attempt = reserve(&mut s, &r);
    write(&mut s, "b", json!({"action":"priority","priority":2}));
    assert!(s
        .execute_control(ControlCommand::Work(model(
            &r,
            json!({"ticket":attempt["ticket"],"reply":{"choice":"move","ask":true}})
        )))
        .is_err());
    let fresh = review(&view(&mut s));
    let pending = reserve(&mut s, &fresh);
    internal(&mut s, direct(json!({"action":"dismiss","epoch":2})));
    assert!(s
        .execute_control(ControlCommand::Work(model(
            &fresh,
            json!({"ticket":pending["ticket"],"reply":{"choice":"wait","ask":true}})
        )))
        .is_err());
    assert_eq!(view(&mut s)["next"], "user_or_leader");
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM direct_envelopes", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}
