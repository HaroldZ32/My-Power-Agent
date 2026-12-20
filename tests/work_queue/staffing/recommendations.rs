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
