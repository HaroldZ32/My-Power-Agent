use super::*;

fn suggest(q: &Value, members: i64) -> Value {
    let mut r = q.clone();
    r["step"] = json!("recommend");
    r["plan"] = json!({"kind":"recommend","members":members,"harness":"pi"});
    r
}
fn profile(s: &mut Store, id: &str, source: Option<Value>) {
    let version = internal(
        s,
        W::Models {
            request: json!({"action":"list"}),
        },
    )["version"]
        .clone();
    let mut request = json!({"action":"create","profile_id":id,"name":id,"harness":"pi","model":"fixture/same","version":version,"request_id":id});
    if let Some(source) = source {
        request["source_ref"] = source;
    }
    internal(s, W::Models { request });
}
fn priced() -> Value {
    json!({"currency":"CNY","max_per_call_micros":200,
        "quotes":[{"profile_id":"a","revision":1,"micros_per_call":201},
                  {"profile_id":"b","revision":1,"micros_per_call":200}]})
}

#[test]
fn recommendations_compare_per_revision_quotes_without_writing_or_guessing_prices() {
    let (_f, mut s, q) = setup();
    for id in ["a", "b", "c"] {
        profile(&mut s, id, None);
    }
    let before = staff(&mut s, q.clone()).unwrap();
    let mut r = suggest(&q, 1);
    r["plan"]["budget"] = priced();
    let choice = staff(&mut s, r.clone()).unwrap();
    assert_eq!(choice["status"], "suggested", "{choice}");
    assert_eq!(choice["suggestion"]["add"][0]["profile_id"], "b");
    assert_eq!(choice["suggestion"]["add"][1]["profile_id"], "b");
    assert_eq!(choice["suggestion"]["budget"], priced());
    assert_eq!(choice["models"][0]["issue"], "over_budget");
    assert_eq!(choice["models"][2]["issue"], "price_unknown");
    assert_eq!(choice["people"].as_array().unwrap().len(), 3);
    assert_eq!(choice["people"][2]["selected"], false);
    assert_eq!(staff(&mut s, q.clone()).unwrap(), before);
    r["plan"]["budget"]["quotes"][1]["revision"] = json!(2);
    let none = staff(&mut s, r.clone()).unwrap();
    assert_eq!(none["status"], "waiting");
    assert!(none["suggestion"].is_null());
    let mut tamper = q.clone();
    tamper["step"] = json!("preview");
    tamper["plan"] = choice["suggestion"].clone();
    tamper["plan"]["add"][0]["profile_id"] = json!("a");
    assert!(staff(&mut s, tamper).is_err());
    let ok = approve(&mut s, &q, choice["suggestion"].clone(), "selected");
    assert_eq!(staff(&mut s, ok).unwrap()["ready"], true);
    let board = user(&mut s, "demo", json!({"action":"list"}));
    assert_ne!(board["automatic"], true);
    assert_eq!(board["seats"]["1"]["profile_id"], "b");
}

#[test]
fn load_changes_reorder_suggestions_and_an_approved_team_cannot_be_replaced() {
    let (_f, mut s, q) = setup();
    let initial = staff(&mut s, suggest(&q, 1)).unwrap();
    assert_eq!(initial["suggestion"]["leader"], "1");
    assert!(initial["models"][0]["micros_per_call"].is_null());
    let request = approve(&mut s, &q, initial["suggestion"].clone(), "before-load");
    automatic(&mut s, "b");
    write(&mut s, "b", goal());
    let running = internal(&mut s, W::Next);
    assert_eq!(running["order"]["owner"], "1");
    assert!(staff(&mut s, request).is_err());
    let changed = staff(&mut s, suggest(&q, 2)).unwrap();
    assert_eq!(changed["suggestion"]["leader"], "3");
    assert_eq!(changed["suggestion"]["add"][1]["agent"], "2");
    assert_eq!(changed["missing"], 1);
    assert_eq!(changed["excluded"][0]["id"], "1");
    let choose = approve(&mut s, &q, changed["suggestion"].clone(), "partial");
    staff(&mut s, choose).unwrap();
    let unchanged = staff(&mut s, suggest(&q, 2)).unwrap();
    assert_eq!(unchanged["status"], "waiting");
    assert!(unchanged["suggestion"].is_null());
    assert_eq!(unchanged["team"].as_array().unwrap().len(), 2);
    assert_eq!(staff(&mut s, q).unwrap()["leader"], "3");
}

#[test]
fn a_missing_private_source_never_turns_into_the_same_label_at_host_default() {
    use agent_channel::orchestrator::sources::{import_source, SourceKind};
    use std::{fs, os::unix::fs::PermissionsExt};
    let (f, mut s, q) = setup();
    let root = f.0.parent().unwrap();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let key = root.join("auth.json");
    fs::write(&key, r#"{"unused":"fixture-secret"}"#).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let source = import_source(root, SourceKind::Pi, "one", root, None)
        .unwrap()
        .source_ref;
    profile(&mut s, "private", Some(json!(source)));
    let r = suggest(&q, 1);
    let good = staff(&mut s, r.clone()).unwrap();
    assert_eq!(good["models"][0]["runtime"]["source_ref"], json!(source));
    assert!(!good.to_string().contains("fixture-secret"));
    assert!(!good.to_string().contains(root.to_str().unwrap()));
    let reviewed = approve(&mut s, &q, good["suggestion"].clone(), "missing");
    fs::remove_dir_all(root.join("model-sources").join(source.source_id)).unwrap();
    assert!(staff(&mut s, reviewed).is_err());
    let missing = staff(&mut s, r).unwrap();
    assert_eq!(missing["models"][0]["issue"], "model_source_unavailable");
    assert_eq!(missing["status"], "waiting");
    assert!(missing["suggestion"].is_null());
    assert!(staff(&mut s, q).unwrap()["team"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn only_a_recent_exact_session_and_a_successful_submission_improve_the_comparison() {
    let (f, mut s, q) = setup();
    for id in ["a", "b"] {
        profile(&mut s, id, None);
    }
    let join = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"pi","profile_id":"b","revision":1}]}),
        "lead",
    );
    staff(&mut s, join).unwrap();
    write(&mut s, "demo", goal());
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    let run = internal(&mut s, W::Next);
    let id = run["run"].as_str().unwrap();
    let db = f.db();
    let set = |model: &str| {
        db.execute(
            "UPDATE run_environments SET session=? WHERE run=?",
            params![json!({"model":model}).to_string(), id],
        )
        .unwrap()
    };
    assert_eq!(set("fixture/same"), 1);
    assert_eq!(
        complete(
            &mut s,
            &run,
            json!({"action":"submit","evidence":"private submission"})
        )["state"],
        "SUBMITTED"
    );
    let r = suggest(&q, 1);
    let observed = staff(&mut s, r.clone()).unwrap();
    assert_eq!(observed["suggestion"]["add"][0]["profile_id"], "b");
    assert_eq!(observed["models"][1]["verified_submissions"], 1);
    assert_eq!(observed["models"][0]["verified_submissions"], 0);
    assert!(!observed.to_string().contains("private submission"));
    set("fixture/different");
    assert_eq!(
        staff(&mut s, r.clone()).unwrap()["models"][1]["verified_submissions"],
        0
    );
    set("fixture/same");
    db.execute("UPDATE work_runs SET ended_ms=1 WHERE id=?", [id])
        .unwrap();
    assert_eq!(
        staff(&mut s, r).unwrap()["models"][1]["verified_submissions"],
        0
    );
}

#[test]
fn a_submission_counts_only_for_the_verified_requested_and_sent_level() {
    let (f, mut s, q) = setup();
    for (i, level) in ["high", "low"].iter().enumerate() {
        let request = json!({"action":"create","profile_id":level,"name":level,"harness":"pi","model":"fixture/same",
            "effort":level,"version":i,"request_id":level});
        internal(&mut s, W::Models { request });
    }
    let join = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[
        {"agent":"1","harness":"pi","profile_id":"high","revision":1}]}),
        "lead",
    );
    staff(&mut s, join).unwrap();
    write(&mut s, "demo", goal());
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    let run = internal(&mut s, W::Next);
    complete(&mut s, &run, json!({"action":"submit","evidence":"done"}));
    let db = f.db();
    for (sent, reported, status, count) in [
        ("high", "high", "verified", 1),
        ("low", "high", "verified", 0),
        ("high", "low", "mismatch", 0),
        ("high", "high", "unverified", 0),
    ] {
        let session = json!({"model":"fixture/same","sent_effort":sent,"effort":reported,"effort_status":status});
        db.execute(
            "UPDATE run_environments SET session=? WHERE run=?",
            params![session.to_string(), run["run"].as_str().unwrap()],
        )
        .unwrap();
        let observed = staff(&mut s, suggest(&q, 1)).unwrap();
        for model in observed["models"].as_array().unwrap() {
            let expected = if model["runtime"]["effort"] == "high" {
                count
            } else {
                0
            };
            assert_eq!(
                model["verified_submissions"], expected,
                "{model} · {session}"
            );
        }
    }
}

#[test]
fn recommendations_preserve_manual_picks_and_reject_unavailable_targets_and_bad_quotes() {
    let (_f, mut s, q) = setup();
    let mut r = suggest(&q, 2);
    r["plan"]["reserved"] = json!(["3", "1"]);
    r["plan"]["leader"] = json!("3");
    let v = staff(&mut s, r.clone()).unwrap();
    assert_eq!(
        v["suggestion"]["add"],
        json!([{"agent":"2","harness":"pi","model":null}])
    );
    assert!(v["suggestion"]["leader"].is_null());
    r["plan"]["harness"] = json!("agy");
    assert_eq!(staff(&mut s, r.clone()).unwrap()["status"], "waiting");
    r["plan"]["budget"] = priced();
    r["plan"]["budget"]["quotes"][1]["profile_id"] = json!("a");
    assert!(staff(&mut s, r).is_err());
}

#[test]
fn reusing_an_agent_number_does_not_inherit_another_persons_model_history() {
    let (f, mut s, q) = setup();
    profile(&mut s, "exact", None);
    let team = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[
            {"agent":"1","harness":"pi","profile_id":"exact","revision":1},
            {"agent":"2","harness":"pi"}]}),
        "initial",
    );
    staff(&mut s, team).unwrap();
    write(&mut s, "demo", goal());
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    let run = internal(&mut s, W::Next);
    let id = run["run"].as_str().unwrap();
    f.db()
        .execute(
            "UPDATE run_environments SET session=? WHERE run=?",
            params![json!({"model":"fixture/same"}).to_string(), id],
        )
        .unwrap();
    complete(&mut s, &run, json!({"action":"submit","evidence":"proof"}));
    write(
        &mut s,
        "demo",
        json!({"action":"accept","id":run["order_id"],"note":"checked"}),
    );
    write(&mut s, "demo", json!({"action":"leader","agent":"2"}));
    write(&mut s, "demo", json!({"action":"leave","agent":"1"}));
    let compare = |s: &mut Store| {
        let v = staff(s, suggest(&q, 1)).unwrap();
        assert_eq!(v["models"][0]["verified_submissions"], 1);
        v["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "1")
            .unwrap()["member"]["verified_submissions"]
            .clone()
    };
    assert_eq!(compare(&mut s), 1);
    let db = f.db();
    let claim: String = db
        .query_row(
            "SELECT claim FROM run_environments WHERE run=?",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE run_environments SET claim=json_remove(claim,'$.owner_identity') WHERE run=?",
        [id],
    )
    .unwrap();
    assert_eq!(compare(&mut s), 0);
    db.execute(
        "UPDATE run_environments SET claim=? WHERE run=?",
        params![claim, id],
    )
    .unwrap();
    db.execute(
        "UPDATE person_profiles SET display_name='Updated', revision=revision+1 WHERE agent='1'",
        [],
    )
    .unwrap();
    assert_eq!(compare(&mut s), 1);
    s.execute_control(ControlCommand::KillAgent {
        id: "1".into(),
        confirm_id: "1".into(),
    })
    .unwrap();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "1".into(),
        name: "Second incarnation".into(),
        token_hash: sha256_hex("new-person"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    assert_eq!(compare(&mut s), 0);
    let rejoin = approve(
        &mut s,
        &q,
        json!({"kind":"team","add":[{"agent":"1","harness":"pi","profile_id":"exact","revision":1}]}),
        "replacement",
    );
    staff(&mut s, rejoin).unwrap();
    let roster = staff(&mut s, q).unwrap();
    let person = roster["team"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "1")
        .unwrap();
    assert_eq!(person["observed"]["model_state"], "unverified");
    let board = user(&mut s, "demo", json!({"action":"list"}));
    assert!(board["runtime_observations"]["1"].is_null());
    let log = user(&mut s, "demo", json!({"action":"run.history","run":id}));
    assert_eq!(log["items"][0]["session"]["model"], "fixture/same");
}

#[test]
fn verified_acp_current_level_counts_without_an_unnecessary_set_request() {
    use agent_channel::orchestrator::sources::{import_source, SourceKind};
    use std::{fs, os::unix::fs::PermissionsExt};
    for (h, model) in [("dsh", "fixture/same"), ("agy", "gemini-3.1-pro-high")] {
        let (f, mut s, q) = setup();
        let source = (h == "agy").then(|| {
            let root = f.0.parent().unwrap();
            fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
            let key = root.join("gemini.key");
            fs::write(&key, "fixture-only").unwrap();
            fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
            import_source(root, SourceKind::AgyGemini, "test", root, None)
                .unwrap()
                .source_ref
        });
        internal(
            &mut s,
            W::Models {
                request: json!({"action":"create","profile_id":"native","name":"native",
            "harness":h,"model":model,"effort":"high","source_ref":source,"version":0,"request_id":"create"}),
            },
        );
        let secretary = |s: &mut Store, input: &Value| {
            internal(
                s,
                W::Secretary {
                    request: json!({"action":"staffing","input":input,"installed":[h]}),
                },
            )
        };
        let mut plan = q.clone();
        plan["step"] = json!("preview");
        plan["plan"] = json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":h,"profile_id":"native","revision":1}]});
        let review = secretary(&mut s, &plan);
        plan["step"] = json!("apply");
        plan["request_id"] = json!("lead");
        plan["review_id"] = review["review_id"].clone();
        secretary(&mut s, &plan);
        write(&mut s, "demo", goal());
        write(&mut s, "demo", json!({"action":"automatic","on":true}));
        let run = internal(&mut s, W::Next);
        complete(&mut s, &run, json!({"action":"submit","evidence":"done"}));
        let db = f.db();
        let mut input = suggest(&q, 1);
        input["plan"]["harness"] = json!(h);
        for (sent, reported, status, count) in [
            (None, "high", "verified", 1),
            (Some("low"), "high", "verified", 0),
            (None, "low", "verified", 0),
            (None, "high", "unverified", 0),
        ] {
            let session =
                json!({"model":model,"sent_effort":sent,"effort":reported,"effort_status":status});
            db.execute(
                "UPDATE run_environments SET session=? WHERE run=?",
                params![session.to_string(), run["run"].as_str().unwrap()],
            )
            .unwrap();
            let observed = secretary(&mut s, &input);
            let profile = observed["models"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["runtime"]["profile_id"] == "native")
                .unwrap();
            assert_eq!(profile["verified_submissions"], count, "{h} · {session}");
        }
    }
}
