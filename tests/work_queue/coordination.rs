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
fn one_manager_review_survives_restart_without_sending_or_reading_private_mail() {
    let f = Fixture::new();
    let mut s = conflict_fixture(&f);
    appointment(&mut s, 0, 1, true);
    let r = review(&view(&mut s));
    let reserved = reserve(&mut s, &r);
    assert!(reserved["ticket"].is_string());
    let response = json!({"ticket":reserved["ticket"],"reply":{"choice":"wait","ask":true,
        "recipient":"0","operation":{"action":"cancel"},"text":"forged private message"}});
    let sent = internal(&mut s, model(&r, response.clone()));
    assert_eq!(sent["contact"]["status"], "unknown");
    let snapshot = view(&mut s);
    let loads = snapshot["loads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|person| person["agent"] == "2")
        .unwrap();
    assert_eq!(loads["assignments"].as_array().unwrap().len(), 2);
    for assignment in loads["assignments"].as_array().unwrap() {
        assert_eq!(assignment["ready"], 1);
        assert_eq!(assignment["claimed"], false);
        assert_eq!(assignment["runtime"], "unknown");
        assert_eq!(assignment["willingness"], "unknown");
    }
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
    assert!(messages.is_empty());
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM direct_envelopes", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(reserve(&mut s, &r), sent);
    assert!(sent["contact"]["availability"].is_null());
    // A private reply to an old message stays unread for the recipient.
    let address = |s: &mut Store, id: &str| {
        internal(
            s,
            W::Contacts {
                request: json!({"id":id}),
            },
        )["contacts"][0]["address"]
            .clone()
    };
    let manager = address(&mut s, "3");
    let member = address(&mut s, "2");
    let msg=s.execute("3",&json!({"op":"direct","request":{"action":"send","request_id":"legacy-q","to":[member],"text":mint_random_hex(12).unwrap()}})).unwrap().0;
    let reference = msg["message_id"].as_str().unwrap();
    f.db().execute("UPDATE manager_reviews SET body=json_set(body,'$.contact',json(?)) WHERE problem=?",params![
        json!({"status":"delivered","message_id":reference,"thread_id":msg["thread_id"],"from":manager["identity"],"to":member["identity"]}).to_string(),r["problem"].as_str()]).unwrap();
    let private = mint_random_hex(16).unwrap();
    s.execute("2",&json!({"op":"direct","request":{"action":"send","request_id":"private-r","to":[manager],"reply_to":reference,"text":private}})).unwrap();
    let historical = reserve(&mut s, &r);
    assert_eq!(historical["contact"]["status"], "delivered");
    assert!(!historical.to_string().contains(&private));
    assert_eq!(
        s.execute("3", &json!({"op":"direct","request":{"action":"inbox"}}))
            .unwrap()
            .0["pending"],
        1
    );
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

fn recommended(s: &mut Store, level: i64) -> (Value, Value) {
    internal(
        s,
        delegation(
            json!({"action":"profile","version":0,"role":"manager","profile":{"harness":"codex","model":"review"}}),
        ),
    );
    appointment(s, 0, level, false);
    let r = review(&view(s));
    let reserved = reserve(s, &r);
    // Operation, project and position must be derived from the verified facts.
    let reply = json!({"ticket":reserved["ticket"],"reply":{"choice":"move","action":"cancel","project":"a","position":1}});
    let result = internal(s, model(&r, reply));
    (r, result)
}
fn decide(req: &Value, plan: &Value, approve: bool) -> Value {
    json!({"action":"coordination.decide","epoch":req["epoch"],"problem":req["problem"],
        "proposal_id":plan["proposal_id"],"approve":approve})
}
fn board(s: &mut Store) -> Value {
    user(s, "b", json!({"action":"list"}))
}
#[test]
fn manager_can_only_move_the_verified_ready_alternative_once() {
    for level in [0, 1, 2] {
        let f = Fixture::new();
        let mut s = conflict_fixture(&f);
        let before = board(&mut s);
        let elsewhere = user(&mut s, "a", json!({"action":"list"}));
        let (req, proposal) = recommended(&mut s, level);
        let confirm = decide(&req, &proposal, true);
        if level == 0 {
            assert_eq!(proposal["status"], "observation");
            assert_eq!(before, board(&mut s));
            assert!(s
                .execute_control(ControlCommand::Work(direct(confirm)))
                .is_err());
            continue;
        }
        let receipt = if level == 1 {
            assert_eq!(proposal["status"], "pending", "{proposal}");
            assert_eq!(before, board(&mut s));
            drop(s);
            s = f.open();
            let receipt = internal(&mut s, direct(confirm.clone()));
            assert_eq!(receipt["mode"], "confirmed", "{receipt}");
            assert_eq!(internal(&mut s, direct(confirm)), receipt);
            receipt
        } else {
            assert_eq!(proposal["mode"], "automatic", "{proposal}");
            assert!(s
                .execute_control(ControlCommand::Work(direct(confirm)))
                .is_err());
            proposal
        };
        assert_eq!(receipt["status"], "applied");
        let after = board(&mut s);
        assert_eq!(
            after["version"].as_u64().unwrap(),
            before["version"].as_u64().unwrap() + 1
        );
        assert_eq!(after["priority"], before["priority"]);
        assert_eq!(after["seats"], before["seats"]);
        assert_eq!(after["orders"][1]["id"], before["orders"][2]["id"]);
        assert_eq!(after["orders"][2]["id"], before["orders"][1]["id"]);
        assert_eq!(user(&mut s, "a", json!({"action":"list"})), elsewhere);
        assert_eq!(
            internal(
                &mut s,
                direct(json!({"action":"coordination.receipt","problem":req["problem"]}))
            ),
            receipt
        );
        assert_eq!(review(&view(&mut s)), req);
        assert_eq!(reserve(&mut s, &req), receipt);
    }
}

#[test]
fn changed_board_returns_a_new_proposal_and_never_reuses_the_old_confirmation() {
    let f = Fixture::new();
    let mut s = conflict_fixture(&f);
    let (req, plan) = recommended(&mut s, 1);
    let approve = decide(&req, &plan, true);
    let mut held = goal();
    held["hold"] = json!(true);
    write(&mut s, "a", held);
    let before = board(&mut s);
    let stale = internal(&mut s, direct(approve.clone()));
    assert_eq!(stale["status"], "stale");
    assert!(stale["changed"]
        .as_array()
        .unwrap()
        .contains(&json!("boards")));
    assert_eq!(stale["replacement"]["status"], "pending");
    assert_ne!(stale["replacement"]["proposal_id"], plan["proposal_id"]);
    assert!(s
        .execute_control(ControlCommand::Work(direct(approve)))
        .is_err());
    assert_eq!(board(&mut s), before);
    let next = decide(&req, &stale["replacement"], true);
    assert_eq!(internal(&mut s, direct(next))["status"], "applied");
}

#[test]
fn stale_delegation_assignment_model_budget_and_expiry_fall_back_to_the_user() {
    for fault in [
        "term",
        "withdraw",
        "project",
        "owner",
        "load",
        "model",
        "missing_host",
        "expiry",
        "mandate",
    ] {
        let f = Fixture::new();
        let mut s = conflict_fixture(&f);
        let (req, plan) = recommended(&mut s, 1);
        let apply = decide(&req, &plan, true);
        assert_eq!(plan["status"], "pending", "{plan}");
        let mut generated = None;
        match fault {
            "term" => {
                appointment(&mut s, 1, 0, false);
            }
            "withdraw" => {
                let stop = decide(&req, &plan, false);
                assert_eq!(internal(&mut s, direct(stop))["status"], "withdrawn");
                assert!(s
                    .execute_control(ControlCommand::Work(direct(apply)))
                    .is_err());
                continue;
            }
            "project" => {
                s.execute_control(ControlCommand::DeleteProject {
                    project_name: "a".into(),
                    force: true,
                })
                .unwrap();
                automatic(&mut s, "a");
            }
            "owner" => {
                s.execute_control(ControlCommand::SpawnAgent {
                    id: "4".into(),
                    name: "Replacement".into(),
                    token_hash: sha256_hex("4"),
                    credentials_path: "/unused".into(),
                })
                .unwrap();
                write(
                    &mut s,
                    "a",
                    json!({"action":"join","agent":"4","harness":"codex"}),
                );
                write(&mut s, "a", json!({"action":"leader","agent":"4"}));
            }
            "load" => {
                automatic(&mut s, "other");
                write(&mut s, "other", goal());
            }
            "model" => {
                internal(
                    &mut s,
                    delegation(
                        json!({"action":"profile","version":1,"role":"manager","profile":{"harness":"pi","model":"new"}}),
                    ),
                );
            }
            "missing_host" => generated = Some(json!({"installed":[]})),
            "expiry" => {
                f.db()
                    .execute(
                        "UPDATE manager_reviews SET body=json_set(body,'$.result.expires_ms',0)",
                        [],
                    )
                    .unwrap();
            }
            "mandate" => {
                f.db().execute("INSERT INTO staffing_delegations SELECT uid,'new-delegation','active',4102444800000,
                    json_object('deadline_ms',4102444800000,'roles',json_array('tester')),1 FROM project_instances WHERE project='a'",[]).unwrap();
            }
            _ => unreachable!(),
        }
        let before = board(&mut s);
        let out = internal(
            &mut s,
            W::Director {
                request: apply.clone(),
                generated,
                device: None,
            },
        );
        assert_eq!(out["status"], "stale", "{fault}: {out}");
        assert_eq!(out["next"], "user_or_leader");
        assert!(out["changed"].as_array().is_some_and(|a| !a.is_empty()));
        assert_eq!(board(&mut s), before);
        assert!(s
            .execute_control(ControlCommand::Work(direct(apply)))
            .is_err());
        if fault == "mandate" {
            assert!(out["changed"]
                .as_array()
                .unwrap()
                .contains(&json!("mandates")));
        }
    }
}

#[test]
fn local_owner_can_move_one_current_candidate_without_a_manager_or_remote_delegate() {
    let f = Fixture::new();
    let mut s = conflict_fixture(&f);
    let local = json!({"action":"coordination.owner"});
    let snapshot = internal(&mut s, direct(local.clone()));
    let row = &snapshot["conflicts"][0];
    assert_eq!(row["manager_in_scope"], false);
    assert_eq!(view(&mut s)["conflicts"], json!([]));
    let raw = json!({"action":"coordination.preview","problem":row["problem"]});
    let pre = internal(&mut s, direct(raw.clone()));
    assert_eq!(pre["runnable"], true, "{pre}");
    let mut op = json!({"action":"coordination.move","problem":row["problem"],"review_id":"stale","request_id":"one-move"});
    let before = board(&mut s);
    let other = user(&mut s, "a", json!({"action":"list"}));
    assert!(s
        .execute_control(ControlCommand::Work(direct(op.clone())))
        .is_err());
    let unavailable = internal(&mut s, model(&raw, json!({"installed":[]})));
    assert_eq!(unavailable["runnable"], false);
    op["review_id"] = pre["review_id"].clone();
    for request in [local, raw, op.clone()] {
        assert!(s
            .execute_control(ControlCommand::Work(W::Director {
                request,
                device: Some("paired".into()),
                generated: None
            }))
            .is_err());
    }
    assert_eq!(board(&mut s), before);
    let receipt = internal(&mut s, direct(op.clone()));
    assert_eq!(receipt["actor"], "0");
    assert_eq!(receipt["candidate"]["order"], before["orders"][2]["id"]);
    let after = board(&mut s);
    assert_eq!(after["orders"][1]["id"], before["orders"][2]["id"]);
    assert_eq!(after["priority"], before["priority"]);
    assert_eq!(user(&mut s, "a", json!({"action":"list"})), other);
    assert!(s.execute_control(ControlCommand::Work(direct(op))).is_err());
    assert_eq!(board(&mut s), after);
}
