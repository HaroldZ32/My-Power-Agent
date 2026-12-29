//! Structured mailbox tests. User payloads are opaque and no host is started.
use super::*;

fn pair(s: &mut Store, grants: &[&str]) -> String {
    let p = s
        .conversation(
            json!({"action":"pair","project":"delta","label":mint_random_hex(6).unwrap(),
        "permissions":grants}),
            None,
        )
        .unwrap()
        .value;
    sha256_hex(field(&p, "token").unwrap())
}

fn setup(grants: &[&str]) -> (Store, String, Value) {
    let mut s = Store::open(Path::new(":memory:"), 16, Default::default()).unwrap();
    s.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    s.secretary(&json!({"action":"profile","role":"secretary","version":0,
        "profile":{"harness":"pi","model":"fixture/project"}}))
        .unwrap();
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.secretary(
        &json!({"action":"access","project":"delta","instance":uid,"enabled":true,"version":1}),
    )
    .unwrap();
    let token = pair(&mut s, grants);
    let request = json!({"action":"assist.preview","requires":CAPABILITY,"project":"delta",
        "expected_instance":uid,"expected_policy_version":2,"request_id":mint_random_hex(10).unwrap(),
        "use_host":true,"text":mint_random_hex(16).unwrap(),"share":"project"});
    (s, token, request)
}

fn consent(s: &mut Store, token: Option<&str>, mut req: Value) -> Value {
    let preview = s.conversation(req.clone(), token).unwrap().value;
    assert_eq!(preview["status"], "review");
    assert_eq!(
        preview["recipient"],
        json!({"harness":"pi","model":"fixture/project"})
    );
    assert_eq!(preview, s.conversation(req.clone(), token).unwrap().value);
    assert!(preview["_input"].is_null());
    req["action"] = json!("assist.submit");
    req["approve"] = json!(true);
    for key in ["operation_id", "review_id", "revision"] {
        req[key] = preview[key].clone();
    }
    req
}

fn follow(req: &Value, action: &str) -> Value {
    let mut next = json!({"action":action,"requires":CAPABILITY,"project":"delta","request_id":req["request_id"],
        "expected_instance":req["expected_instance"],"expected_policy_version":req["expected_policy_version"]});
    if !matches!(action, "assist.receipt" | "assist.cancel") {
        next["operation_id"] = req["operation_id"].clone();
    }
    next
}

#[test]
fn project_assist_requires_exact_consent_and_resumes_only_the_receipt() {
    let (mut s, d, p) = setup(&["read", "chat", "model"]);
    let token = Some(d.as_str());
    let submit = consent(&mut s, token, p);
    for (key, value) in [
        ("share", json!("history")),
        ("approve", json!(false)),
        ("use_host", json!(false)),
        ("text", json!(mint_random_hex(8).unwrap())),
        ("operation_id", json!("other")),
        ("review_id", json!("other")),
        ("expected_policy_version", json!(1)),
        ("expected_instance", json!("other")),
        ("role", json!("secretary")),
    ] {
        let mut bad = submit.clone();
        bad[key] = value;
        assert!(s.conversation(bad, token).is_err(), "{key}");
    }
    assert!(s.conversation(submit.clone(), None).is_err());
    let started = s.conversation(submit.clone(), token).unwrap().value;
    assert_eq!(started["_launch"], true);
    assert_eq!(started["_input"]["user"], submit["text"]);
    let replay = s.conversation(submit.clone(), token).unwrap().value;
    assert!(replay
        .as_object()
        .unwrap()
        .keys()
        .all(|k| !k.starts_with('_')));
    assert_eq!(replay["status"], "generating");
    assert!(s
        .conversation(
            json!({"action":"receipt","project":"delta","request_id":submit["request_id"]}),
            token
        )
        .is_err());
    let (i, b): (String, String) =
        s.db.query_row("SELECT input,body FROM secretary_requests", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    for raw in [i, b] {
        for secret in [
            field(&submit, "text").unwrap(),
            field(&submit, "review_id").unwrap(),
            &d,
        ] {
            assert!(!raw.contains(secret));
        }
    }
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    let interrupted = s.conversation(submit.clone(), token).unwrap().value;
    assert_eq!(interrupted["status"], "interrupted");
    assert!(interrupted["_launch"].is_null());
    assert!(s
        .conversation(follow(&submit, "assist.check"), token)
        .is_err());
}

#[test]
fn project_assist_read_grants_and_one_message_cannot_enable_writes() {
    let (mut s, d, mut p) = setup(&["read", "chat", "model"]);
    for grants in [vec!["read"], vec!["read", "model"], vec!["read", "chat"]] {
        let denied = pair(&mut s, &grants);
        let caps = s
            .conversation(
                json!({"action":"capabilities","project":"delta"}),
                Some(&denied),
            )
            .unwrap()
            .value;
        assert!(!caps["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(CAPABILITY)));
        assert!(s.conversation(p.clone(), Some(&denied)).is_err());
    }
    for share in ["message", "project"] {
        p["share"] = json!(share);
        p["request_id"] = json!(mint_random_hex(8).unwrap());
        let submit = consent(&mut s, Some(&d), p.clone());
        let launch = s.conversation(submit.clone(), Some(&d)).unwrap().value;
        let check = s
            .conversation(follow(&submit, "assist.check"), Some(&d))
            .unwrap()
            .value;
        assert_eq!(check["allowed"], json!([]));
        assert_eq!(check["propose"], false);
        assert_eq!(check["lookup"], share == "project");
        let mut proposal = follow(&submit, "assist.propose");
        proposal["args"] =
            json!({"operation":{"kind":"create","work_kind":"read_only","outcome":"X"}});
        assert!(s.conversation(proposal, Some(&d)).is_err());
        let mut lookup = follow(&submit, "assist.lookup");
        lookup["args"] = json!({"view":"progress"});
        if share == "message" {
            assert_eq!(launch["_input"]["context"], json!({}));
            assert!(s.conversation(lookup, Some(&d)).is_err());
        } else {
            let page = s.conversation(lookup.clone(), Some(&d)).unwrap().value;
            assert!(page["orders"].is_array());
            lookup["args"]["instance"] = json!("other");
            assert!(s.conversation(lookup, Some(&d)).is_err());
        }
    }
}

#[test]
fn project_assist_proposal_is_only_visible_to_its_client_and_never_submitted() {
    let (mut s, d, mut p) = setup(&["read", "chat", "model", "create"]);
    let submit = consent(&mut s, Some(&d), p.clone());
    s.conversation(submit.clone(), Some(&d)).unwrap();
    let mut req = follow(&submit, "assist.propose");
    req["args"] = json!({"operation":{"kind":"create","work_kind":"read_only","outcome":mint_random_hex(8).unwrap()}});
    let result = s.conversation(req.clone(), Some(&d)).unwrap().value;
    assert_eq!(result.as_object().unwrap().len(), 2);
    assert_eq!(result["status"], "review");
    assert_eq!(s.conversation(req.clone(), Some(&d)).unwrap().value, result);
    req["args"]["operation"]["route"] = json!("leader");
    assert!(s.conversation(req, Some(&d)).is_err());
    let mut done = follow(&submit, "assist.finish");
    done["summary"] = json!(mint_random_hex(8).unwrap());
    let receipt = s.conversation(done.clone(), Some(&d)).unwrap().value;
    assert_eq!(receipt["status"], "done");
    assert_eq!(receipt["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(
        receipt["proposals"][0]["operation_id"],
        result["operation_id"]
    );
    assert!(receipt["proposals"][0]["review_id"].is_string());
    assert_eq!(
        s.db.query_row("SELECT COUNT(*) FROM dispatch_actions", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let other = pair(&mut s, &["read", "chat", "model", "create"]);
    for token in [None, Some(other.as_str()), Some(d.as_str())] {
        let status = s.conversation(follow(&submit, "assist.receipt"), token);
        if token == Some(d.as_str()) {
            assert_eq!(status.unwrap().value, receipt);
        } else {
            assert!(status.is_err());
        }
        p["request_id"] = json!(mint_random_hex(8).unwrap());
        p["share"] = json!("history");
        let consent = consent(&mut s, token, p.clone());
        let launch = s.conversation(consent, token).unwrap().value;
        let expected = if token == Some(d.as_str()) {
            json!([done["summary"]])
        } else {
            json!([])
        };
        assert_eq!(launch["_input"]["context"]["history"], expected);
        assert!(!launch["_input"]
            .to_string()
            .contains(field(&receipt["proposals"][0], "review_id").unwrap()));
    }
}

#[test]
fn project_assist_rechecks_the_issuer_and_expires_cancelled_previews() {
    for phase in ["preview", "active", "revoke", "policy"] {
        let (mut s, d, p) = setup(&["read", "chat", "model"]);
        let submit = consent(&mut s, Some(&d), p);
        if phase != "preview" {
            s.conversation(submit.clone(), Some(&d)).unwrap();
        }
        match phase {
            "preview" | "active" => {
                let stopped = s
                    .conversation(follow(&submit, "assist.cancel"), Some(&d))
                    .unwrap()
                    .value;
                assert_eq!(stopped["status"], "cancelled");
                assert_eq!(stopped["operation_id"], submit["operation_id"]);
            }
            "revoke" => {
                s.db.execute("DELETE FROM conversation_devices", [])
                    .unwrap();
            }
            _ => {
                s.db.execute("UPDATE secretary_service SET version=version+1", [])
                    .unwrap();
            }
        }
        assert!(s
            .conversation(follow(&submit, "assist.check"), Some(&d))
            .is_err());
        let mut late = follow(&submit, "assist.finish");
        late["summary"] = json!("late");
        assert!(s.conversation(late, Some(&d)).is_err());
        assert!(!s
            .conversation(submit, Some(&d))
            .is_ok_and(|r| r.value["_launch"] == true));
    }
}

#[test]
fn project_assist_old_policy_allows_only_a_scoped_receipt_header() {
    let (mut s, d, p) = setup(&["read", "chat", "model", "create"]);
    let submit = consent(&mut s, Some(&d), p);
    s.conversation(submit.clone(), Some(&d)).unwrap();
    let mut done = follow(&submit, "assist.finish");
    done["summary"] = json!(mint_random_hex(8).unwrap());
    s.conversation(done, Some(&d)).unwrap();
    s.secretary(&json!({"action":"profile","role":"secretary","version":2,"profile":null}))
        .unwrap();
    let query = follow(&submit, "assist.receipt");
    let retired = s.conversation(query.clone(), Some(&d)).unwrap().value;
    assert_eq!(retired["operation_id"], submit["operation_id"]);
    assert_eq!(retired["status"], "done");
    assert_eq!(retired["reason"], "secretary_policy_changed");
    assert_eq!(retired["proposals"], json!([]));
    assert!(retired["summary"].is_null() && retired["recipient"].is_null());
    assert!(s.conversation(submit, Some(&d)).is_err());
    s.secretary(&json!({"action":"access","project":"delta","version":3,"instance":query["expected_instance"],"enabled":false})).unwrap();
    assert!(s.conversation(query, Some(&d)).is_err());
}

#[test]
fn project_assist_cannot_share_with_an_unspecified_recipient_model() {
    let (mut s, d, mut preview) = setup(&["read", "chat", "model"]);
    s.secretary(&json!({"action":"profile","role":"secretary","version":2,
        "profile":{"harness":"codex","model":null}}))
        .unwrap();
    preview["expected_policy_version"] = json!(3);
    assert!(matches!(s.conversation(preview, Some(&d)),
        Err(Error::Conflict(reason)) if reason == "service_host_not_configured"));
}
