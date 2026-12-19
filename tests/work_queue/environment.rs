use super::*;

fn instance(s: &mut Store) -> Value {
    user(s, "a", json!({"action":"list"}))["instance"].clone()
}

fn setup() -> (Fixture, Store) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    (f, s)
}

#[test]
fn pending_model_is_applied_at_finish_and_never_changes_the_current_attempt() {
    let (f, mut s) = setup();
    let uid = instance(&mut s);
    let job = internal(&mut s, W::Next);
    let req = json!({"action":"runtime.set","agent":"1","harness":"pi","model":"local/next",
        "expected_instance":uid,"version":job["board"]["version"],"request_id":"switch-1"});
    let receipt = user(&mut s, "a", req.clone());
    assert_eq!(receipt["after_run"], job["run"]);
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["seats"]["1"], job["seat"]);
    assert_eq!(board["pending_runtimes"]["1"]["model"], "local/next");
    drop(s);
    let mut s = f.open();
    let interrupted = internal(&mut s, W::Recover);
    assert_eq!(interrupted[0]["run"], job["run"]);
    assert_eq!(
        user(&mut s, "a", json!({"action":"list"}))["seats"]["1"],
        job["seat"]
    );
    internal(
        &mut s,
        W::Finish {
            run: job["run"].as_str().unwrap().into(),
        },
    );
    assert_eq!(user(&mut s, "a", req), receipt);
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["seats"]["1"]["harness"], "pi");
    assert!(board["pending_runtimes"]["1"].is_null());
    assert_eq!(board["orders"][0]["state"], "FAILED");
    write(&mut s, "a", json!({"action":"retry","id":job["order_id"]}));
    let next = internal(&mut s, W::Next);
    assert_eq!(next["seat"]["model"], "local/next");
    assert_eq!(next["order"]["acceptance"], job["order"]["acceptance"]);
    assert_ne!(next["run"], job["run"]);
    complete(
        &mut s,
        &next,
        json!({"action":"submit","evidence":"ok","environment":{"model":"forged"}}),
    );
    let report = user(
        &mut s,
        "a",
        json!({"action":"run.history","order_id":job["order_id"]}),
    );
    let rows = report["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["claim"]["harness"], "codex");
    assert!(rows[0]["host"].is_null());
    assert_eq!(rows[1]["claim"]["requested_model"], "local/next");
    assert_eq!(rows[1]["claim"]["mpa_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(rows[1]["claim"]["order_version"], next["order"]["version"]);
    assert_eq!(rows[1]["claim"]["acceptance"], "verified");
    assert!(rows[1]["ended_ms"].is_number());
    assert!(!report.to_string().contains("forged"));
    let after = user(
        &mut s,
        "a",
        json!({"action":"run.history","after":rows[0]["seq"]}),
    );
    assert_eq!(after["items"], json!([rows[1]]));
}

#[test]
fn run_history_is_project_specific_and_legacy_attempts_stay_unknown() {
    let (f, mut s) = setup();
    let job = internal(&mut s, W::Next);
    let request = json!({"action":"run.history","run":job["run"]});
    let row = user(&mut s, "a", request.clone())["items"][0].clone();
    assert_eq!(row["run"], job["run"]);
    assert!(row["ended_ms"].is_null());
    assert_eq!(row["claim"]["instance"], instance(&mut s));
    assert_eq!(user(&mut s, "demo", request.clone())["items"], json!([]));
    let op = json!({"op":"project_plan","action":"work","request":request});
    assert!(s.execute("1", &op).is_err());
    let db = f.db();
    db.execute("INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms) VALUES('legacy','a','1','one',1,2)",[]).unwrap();
    let old = user(&mut s, "a", json!({"action":"run.history","run":"legacy"}));
    assert_eq!(old["items"][0]["run"], "legacy");
    for key in ["claim", "host", "session", "mcp_protocol"] {
        assert_eq!(old["items"][0][key], Value::Null);
    }
}

#[test]
fn runtime_changes_require_the_current_instance_user_and_an_existing_seat() {
    let (_f, mut s) = setup();
    let board = user(&mut s, "a", json!({"action":"list"}));
    let req = json!({"action":"runtime.set","agent":"1","harness":"dsh","model":null,
        "expected_instance":board["instance"],"version":board["version"],"request_id":"switch"});
    for (key, v) in [
        ("agent", json!("8")),
        ("model", json!("https://example.invalid/key")),
        ("model", json!("--invalid-option")),
        ("model", json!("sk-never-log-this")),
        ("harness", json!("unavailable")),
        ("model", json!({"api_key":"ignored"})),
        ("expected_instance", json!("stale")),
        ("version", json!(0)),
        ("acceptance", json!("other")),
    ] {
        let mut bad = req.clone();
        bad[key] = v;
        assert!(
            s.execute_control(ControlCommand::Work(W::User {
                project: "a".into(),
                request: bad
            }))
            .is_err(),
            "{key}"
        );
    }
    assert_eq!(board, user(&mut s, "a", json!({"action":"list"})));
    assert!(user(&mut s, "a", req)["after_run"].is_null());
    let job = internal(&mut s, W::Next);
    assert_eq!(job["seat"]["harness"], "dsh");
    assert!(job["seat"]["model"].is_null());
    assert_eq!(job["order"]["acceptance"], "verified");
}
