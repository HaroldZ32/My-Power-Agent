//! One-off teams are local, reviewed as a unit and scoped to an instance.
use super::*;

fn staff(s: &mut Store, input: Value) -> Result<Value, String> {
    s.execute_control(ControlCommand::Work(W::Secretary {
        request: json!({
            "action":"staffing","input":input,"installed":["codex","pi"]
        }),
    }))
    .map(|r| r.value)
    .map_err(|e| e.to_string())
}

fn setup() -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db()
        .execute_batch("DELETE FROM project_members; UPDATE projects SET leader_id=NULL;")
        .unwrap();
    let mut s = f.open();
    let b = user(&mut s, "demo", json!({"action":"list"}));
    let query = json!({"action":"staffing","project":"demo","expected_instance":b["instance"],"step":"list"});
    (f, s, query)
}
fn approve(s: &mut Store, query: &Value, plan: Value, id: &str) -> Value {
    let mut r = query.clone();
    r["step"] = json!("preview");
    r["plan"] = plan;
    let view = staff(s, r.clone()).unwrap();
    assert!(view["review_id"].is_string(), "{view}");
    r["review_id"] = view["review_id"].clone();
    r["step"] = json!("apply");
    r["request_id"] = json!(id);
    r
}

#[test]
fn reviewed_team_is_atomic_and_replay_never_rebinds_a_member_or_changes_the_template() {
    let (f, mut s, query) = setup();
    let empty = staff(&mut s, query.clone()).unwrap();
    assert!(empty["leader"].is_null());
    assert_eq!(empty["candidates"].as_array().unwrap().len(), 3);
    let plan = json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"codex","model":"first"},
        {"agent":"2","harness":"pi"}]});
    let request = approve(&mut s, &query, plan.clone(), "setup");
    let before = user(&mut s, "demo", json!({"action":"list"}));
    assert_ne!(before["enabled"], true);
    let mut switched = request.clone();
    switched["plan"]["add"][1]["agent"] = json!("3");
    assert!(staff(&mut s, switched.clone()).is_err());
    assert_eq!(before, user(&mut s, "demo", json!({"action":"list"})));
    let receipt = staff(&mut s, request.clone()).unwrap();
    assert_eq!(receipt["leader"], "1");
    assert_eq!(receipt["ready"], true);
    assert_eq!(receipt["added"], json!(["1", "2"]));
    assert!(staff(&mut s, switched).is_err());
    drop(s);
    let mut s = f.open();
    assert_eq!(receipt, staff(&mut s, request).unwrap());
    let extra = approve(
        &mut s,
        &query,
        json!({"kind":"team","add":[{"agent":"3","harness":"pi"}]}),
        "extend",
    );
    staff(&mut s, extra).unwrap();
    let board = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(board["leader"], "1");
    assert_eq!(board["seats"]["1"]["model"], "first");
    assert_eq!(board["seats"].as_object().unwrap().len(), 3);
    assert_eq!(staff(&mut s, query).unwrap()["template"], json!([]));
}

#[test]
fn leader_alone_cannot_queue_engineering_and_new_work_never_turns_on_scheduling() {
    let (_f, mut s, query) = setup();
    let req = approve(
        &mut s,
        &query,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"pi"}]}),
        "lead",
    );
    assert_eq!(staff(&mut s, req).unwrap()["ready"], false);
    let mut goal = query.clone();
    goal["step"] = json!("preview");
    goal["plan"] = json!({"kind":"goal","outcome":"Login","acceptance":"tests","draft":false});
    assert!(staff(&mut s, goal.clone()).is_err());
    let req = approve(
        &mut s,
        &query,
        json!({"kind":"team","add":[{"agent":"2","harness":"pi"}]}),
        "member",
    );
    staff(&mut s, req).unwrap();
    let mut plan = goal["plan"].clone();
    plan["draft"] = json!(true);
    let req = approve(&mut s, &query, plan, "draft");
    let receipt = staff(&mut s, req).unwrap();
    assert_eq!(receipt["state"], "DRAFT");
    assert_eq!(receipt["owner"], "1");
    assert!(internal(&mut s, W::Next).is_null());
    let req = approve(&mut s, &query, goal["plan"].clone(), "queue");
    let receipt = staff(&mut s, req.clone()).unwrap();
    assert_eq!(receipt["state"], "READY");
    assert_eq!(staff(&mut s, req).unwrap()["id"], receipt["id"]);
    assert!(internal(&mut s, W::Next).is_null());
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    assert_eq!(staff(&mut s, goal).unwrap()["may_start"], true);
    assert_eq!(internal(&mut s, W::Next)["order_id"], receipt["id"]);
}

#[test]
fn v13_reviewed_goal_preserves_implicit_and_explicit_meeting_choices() {
    let (_f, mut s, query) = setup();
    let team = approve(
        &mut s,
        &query,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"pi"},
            {"agent":"2","harness":"pi"}]}),
        "team",
    );
    staff(&mut s, team).unwrap();
    for (i, (text, choice, first, decision)) in [
        ("修复导出，先开会再实施", None, true, false),
        (
            "修复导出，先开会，是否切换存储方案由我决定。",
            None,
            true,
            true,
        ),
        (
            "Fix export. Meet first to decide whether to switch storage.",
            None,
            true,
            false,
        ),
        ("修复导出，先开会再实施", Some(false), false, false),
        ("修复导出", Some(true), true, false),
        ("Fix export. Do not meet first.", None, false, false),
    ]
    .into_iter()
    .enumerate()
    {
        let mut plan = json!({"kind":"goal","dispatch_protocol":"order.dispatch.v1",
            "outcome":text,"acceptance":"verified","draft":false});
        if let Some(value) = choice {
            plan["meeting_first"] = json!(value);
        }
        let mut preview = query.clone();
        preview["step"] = json!("preview");
        preview["plan"] = plan.clone();
        let checked = staff(&mut s, preview).unwrap();
        assert_eq!(checked["create"]["meeting_first"], first, "{text}");
        assert_eq!(checked["create"]["meeting_decision"], decision, "{text}");
        let request = approve(&mut s, &query, plan, &format!("meeting-{i}"));
        let applied = staff(&mut s, request.clone()).unwrap();
        assert_eq!(applied["create"], checked["create"]);
        assert_eq!(staff(&mut s, request).unwrap(), applied);
        let board = user(&mut s, "demo", json!({"action":"list"}));
        assert_eq!(board["orders"].as_array().unwrap().len(), i + 1);
        let order = &board["orders"][i];
        assert_eq!(order["id"], applied["id"]);
        assert_eq!(order["meeting_first"] == true, first);
        assert_eq!(order["meeting_decision"] == true, decision);
    }
}

#[test]
fn an_adjusted_load_or_missing_host_rejects_the_whole_staffing_review() {
    let (_f, mut s, query) = setup();
    let mut preview = query.clone();
    preview["step"] = json!("preview");
    preview["plan"] = json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"pi"},{"agent":"2","harness":"dsh"}]});
    assert!(staff(&mut s, preview.clone()).is_err());
    preview["plan"]["add"][1]["harness"] = json!("pi");
    let req = approve(&mut s, &query, preview["plan"].clone(), "try");
    automatic(&mut s, "b");
    assert!(staff(&mut s, req).is_err());
    let b = user(&mut s, "demo", json!({"action":"list"}));
    assert_ne!(b["enabled"], true);
    assert!(b["leader"].is_null());
    preview["expected_instance"] = json!("old");
    assert!(staff(&mut s, preview).is_err());
}

fn advise(s: &mut Store, req: &Value, model: Value) -> Value {
    internal(
        s,
        W::Secretary {
            request: json!({"action":"staffing","input":req,"installed":["pi","codex"],"phase":"finish","answer":model}),
        },
    )
}
fn with_manager(s: &mut Store, query: &Value) -> Value {
    internal(
        s,
        delegation(
            json!({"action":"profile","version":0,"role":"manager","profile":{"harness":"pi","model":"review"}}),
        ),
    );
    let mut ask = query.clone();
    ask["step"] = json!("preview");
    ask["plan"] = json!({"kind":"advice","harness":"pi","count":1,"goal":"Only this project"});
    assert!(staff(s, ask.clone()).is_err());
    s.execute_control(ControlCommand::CreateProject {
        name: "another".into(),
        location: "/secret/other".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    internal(
        s,
        direct(
            json!({"action":"appoint","agent":"3","level":1,"epoch":0,"projects":["another"],"expires_ms":4102444800000i64}),
        ),
    );
    assert!(staff(s, ask.clone()).is_err());
    let extend = approve(s, query, json!({"kind":"manager_scope"}), "extend");
    let initial = staff(s, extend.clone()).unwrap();
    assert_eq!(initial, staff(s, extend).unwrap());
    assert_eq!(initial["epoch"], 2);
    approve(s, query, ask["plan"].clone(), "consult")
}
fn proposal() -> Value {
    json!({"leader":"1","members":["2"],"alternatives":[],"reason":"Available","impact":"No pending work"})
}

#[test]
fn an_appointed_adviser_never_writes_seats_and_adoption_requires_the_same_term() {
    let (_f, mut s, query) = setup();
    let ask = with_manager(&mut s, &query);
    let first = staff(&mut s, ask.clone()).unwrap();
    assert!(first["dispatch"].is_object(), "{first}");
    for private in ["another", "/secret", "source_ref", "profile_id", "identity"] {
        assert!(!first["dispatch"].to_string().contains(private));
    }
    assert_eq!(staff(&mut s, ask.clone()).unwrap()["status"], "unknown");
    let advice = advise(&mut s, &ask, proposal());
    assert_eq!(advice["status"], "done", "{advice}");
    assert_eq!(advice["remaining"], 0);
    assert_eq!(advice, staff(&mut s, ask).unwrap());
    assert!(user(&mut s, "demo", json!({"action":"list"}))["leader"].is_null());
    let req = approve(
        &mut s,
        &query,
        json!({"kind":"team","advice_id":"consult"}),
        "assign",
    );
    internal(&mut s, direct(json!({"action":"dismiss","epoch":2})));
    assert!(staff(&mut s, req).is_err());
    assert!(user(&mut s, "demo", json!({"action":"list"}))["leader"].is_null());
}
#[test]
fn a_late_or_untrusted_manager_reply_only_returns_to_manual_selection() {
    for mode in ["expired", "dismiss", "invalid", "timeout", "valid"] {
        let (f, mut s, query) = setup();
        let ask = with_manager(&mut s, &query);
        staff(&mut s, ask.clone()).unwrap();
        let mut reply = proposal();
        match mode {
            "expired" => {
                f.db()
                    .execute(
                        "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',1)",
                        [],
                    )
                    .unwrap();
            }
            "dismiss" => {
                internal(&mut s, direct(json!({"action":"dismiss","epoch":2})));
            }
            "invalid" => {
                reply["members"] = json!(["3"]);
                reply["automatic"] = json!(true);
            }
            "timeout" => reply = Value::Null,
            _ => {}
        }
        let result = advise(&mut s, &ask, reply);
        assert!(user(&mut s, "demo", json!({"action":"list"}))["leader"].is_null());
        if mode == "valid" {
            let submit = approve(
                &mut s,
                &query,
                json!({"kind":"team","advice_id":"consult"}),
                "apply",
            );
            assert_eq!(staff(&mut s, submit).unwrap()["leader"], "1");
        } else {
            assert_ne!(result["status"], "done", "{mode}");
            assert_eq!(result["next"], "choose");
            assert!(result["suggestion"].is_null());
            assert!(staff(&mut s, ask).unwrap()["dispatch"].is_null());
        }
    }
}

#[test]
fn issuance_and_recovery_share_a_transaction_and_never_admit_public_auth_fields() {
    let (f, mut s, query) = setup();
    let plan = json!({"kind":"person","agent":"905","name":"Robin"});
    let request = approve(&mut s, &query, plan, "hire");
    let mut forged = request.clone();
    forged["phase"] = json!("issue");
    forged["token_hash"] = json!("spoofed");
    assert!(staff(&mut s, forged).is_err());
    assert_eq!(
        staff(&mut s, request.clone()).unwrap()["issue"]["id"],
        "905"
    );
    let issue = || {
        ControlCommand::Work(W::Secretary {
            request: json!({
                "action":"staffing","input":request,"phase":"issue","installed":["codex","pi"],
                "token_hash":"test-only","credentials_path":"test-only"
            }),
        })
    };
    f.db().execute_batch("CREATE TRIGGER fail_staff BEFORE INSERT ON staffing_steps BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
    assert!(s.execute_control(issue()).is_err());
    f.db().execute_batch("DROP TRIGGER fail_staff;").unwrap();
    assert_eq!(
        staff(&mut s, request.clone()).unwrap()["issue"]["id"],
        "905"
    );
    let result = s.execute_control(issue()).unwrap().value;
    let receipt = staff(&mut s, request.clone()).unwrap();
    assert_eq!(receipt["identity"], result["identity"]);
    assert!(!receipt.to_string().contains("test-only"));
    assert_eq!(receipt["on_team"], false);
    drop(s);
    assert_eq!(staff(&mut f.open(), request).unwrap(), receipt);
}

#[test]
fn approved_intake_caps_goal_scope_and_rolls_back_both_step_and_order_on_a_receipt_fault() {
    let (f, mut s, _) = setup();
    let snapshot = snapshot_project(&f, &mut s, "fresh");
    let board = user(&mut s, "fresh", json!({"action":"list"}));
    let d = json!({"draft_id":"local","instance":board["instance"],"project":"fresh","status":"imported","revision":4,
        "policy_version":0,"expected_version":board["version"],"write_paths":["tests"],"goal":"Login tests",
        "steps":[{"action":"import","snapshot_id":snapshot}]});
    let db = f.db();
    db.execute(
        "INSERT INTO intake_drafts VALUES('local','0',?,1)",
        [d.to_string()],
    )
    .unwrap();
    let query = json!({"action":"staffing","project":"fresh","expected_instance":board["instance"],
        "draft_id":"local","revision":4,"step":"list"});
    let plan = json!({"kind":"goal","outcome":"Meet first then test","acceptance":"Check two devices",
        "draft":false,"write_paths":["tests/subdir"]});
    let mut invalid = query.clone();
    invalid["step"] = json!("preview");
    invalid["plan"] = plan.clone();
    invalid["plan"]["write_paths"] = json!(["tests-neighbor"]);
    assert!(staff(&mut s, invalid.clone()).is_err());
    invalid["plan"] = plan.clone();
    invalid["plan"]["meeting_first"] = json!(false);
    assert_eq!(
        staff(&mut s, invalid.clone()).unwrap()["create"]["meeting_first"],
        false
    );
    invalid["plan"] = plan.clone();
    let preview = staff(&mut s, invalid).unwrap();
    assert_eq!(preview["may_start"], true);
    assert_eq!(preview["create"]["meeting_first"], true);
    let original = approve(&mut s, &query, plan.clone(), "queue");
    let mut unlinked = original.clone();
    for k in ["draft_id", "revision"] {
        unlinked.as_object_mut().unwrap().remove(k);
    }
    assert!(staff(&mut s, unlinked).is_err());
    db.execute_batch("CREATE TRIGGER staff_fault BEFORE INSERT ON staffing_steps BEGIN SELECT RAISE(ABORT,'receipt'); END;").unwrap();
    assert!(staff(&mut s, original.clone()).is_err());
    db.execute_batch("DROP TRIGGER staff_fault").unwrap();
    let read = || {
        serde_json::from_str::<Value>(
            &db.query_row("SELECT body FROM intake_drafts WHERE id='local'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(read(), d);
    assert_eq!(board, user(&mut s, "fresh", json!({"action":"list"})));
    let done = staff(&mut s, original.clone()).unwrap();
    assert_eq!(done["draft_revision"], 5);
    assert_eq!(done["id"], read()["order"]);
    assert_eq!(read()["members"].as_array().unwrap().len(), 2);
    assert_eq!(done, staff(&mut f.open(), original).unwrap());
    let mut another = query;
    another["revision"] = json!(5);
    another["step"] = json!("preview");
    another["plan"] = plan;
    assert!(staff(&mut s, another).is_err());
    assert_eq!(
        user(&mut s, "fresh", json!({"action":"list"}))["orders"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[path = "staffing/requests.rs"]
mod requests;

#[path = "staffing/recommendations.rs"]
mod recommendations;

#[path = "staffing/delegated.rs"]
mod delegated;
#[path = "staffing/drafts.rs"]
mod drafts;
