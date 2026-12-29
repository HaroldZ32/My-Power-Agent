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
    liveness::sent(&mut s, &job);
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
    assert_eq!(board["orders"][0]["state"], "WAITING");
    write(
        &mut s,
        "a",
        json!({"action":"run.reconcile","id":job["order_id"],"expected_instance":uid,
        "run":job["run"],"no_effect":true,"note":"Verified original operation did not take effect"}),
    );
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

fn rejected(s: &mut Store, project: &str, r: Value) -> String {
    match s.execute_control(ControlCommand::Work(W::User {
        project: project.into(),
        request: r,
    })) {
        Err(e) => e.code().to_string(),
        Ok(out) => panic!("unexpected success: {}", out.value),
    }
}
fn preview(s: &mut Store, project: &str, changes: Value) -> Value {
    let view = user(s, project, json!({"action":"list"}));
    user(
        s,
        project,
        json!({"action":"runtime.preview","changes":changes,"expected_instance":view["instance"],"version":view["version"]}),
    )
}
fn batch(preview: &Value, key: &str) -> Value {
    json!({"action":"runtime.batch","expected_instance":preview["instance"],"version":preview["version"],"changes":preview["changes"],"preview":preview["preview"],"request_id":key})
}

#[test]
fn runtime_batch_is_bound_atomic_retryable_and_project_local() {
    let (f, mut s) = setup();
    automatic(&mut s, "b");
    let original = user(&mut s, "b", json!({"action":"list"}));
    let job = internal(&mut s, W::Next);
    let changes = json!([{"agent":"1","harness":"pi","model":"local/next"},{"agent":"2","harness":"dsh","model":null}]);
    let board = user(&mut s, "a", json!({"action":"list"}));
    let proposal = preview(&mut s, "a", changes.clone());
    assert_eq!(proposal["effects"][0]["after_run"], job["run"]);
    assert_eq!(proposal["effects"][0]["old"], job["seat"]);
    assert_eq!(proposal["effects"][1]["new"]["harness"], "dsh");
    assert_eq!(proposal["effects"][1]["after_run"], Value::Null);
    let req = batch(&proposal, "a1");
    for (k, v) in [
        ("agent", json!("1")),
        ("agent", json!("3")),
        ("harness", json!("unknown")),
        ("model", json!("--invalid")),
        ("api_key", json!("invalid")),
    ] {
        let mut bad = req.clone();
        bad["changes"][1][k] = v;
        rejected(&mut s, "a", bad);
    }
    let mut bad = req.clone();
    bad["changes"][0]["model"] = json!("other");
    rejected(&mut s, "a", bad.clone());
    assert_eq!(user(&mut s, "a", json!({"action":"list"})), board);
    let receipt = user(&mut s, "a", req.clone());
    assert_eq!(user(&mut s, "a", req.clone()), receipt);
    assert_eq!(rejected(&mut s, "a", bad), "request_id_conflict");
    let changed = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(
        changed["version"].as_u64(),
        board["version"].as_u64().map(|v| v + 1)
    );
    assert_eq!(changed["seats"]["2"]["harness"], "dsh");
    assert_eq!(changed["seats"]["1"], job["seat"]);
    assert_eq!(changed["pending_runtimes"]["1"]["model"], "local/next");
    assert_eq!(changed["pending_after"]["1"], job["run"]);
    assert_eq!(user(&mut s, "b", json!({"action":"list"})), original);
    let stale = preview(&mut s, "a", changes);
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    internal(
        &mut s,
        W::Finish {
            run: job["run"].as_str().unwrap().to_owned(),
        },
    );
    assert_eq!(user(&mut s, "a", req), receipt);
    assert_eq!(
        rejected(&mut s, "a", batch(&stale, "a2")),
        "stale_work_version"
    );
    let changed = user(&mut s, "a", json!({"action":"list"}));
    assert!(changed["pending_runtimes"]["1"].is_null());
    assert_eq!(changed["seats"]["1"]["model"], "local/next");
    assert_eq!(changed["preferences"]["1"]["codex"], job["seat"]);
    assert_eq!(user(&mut s, "b", json!({"action":"list"})), original);
}

#[test]
fn runtime_withdrawal_and_rehire_are_bound_to_the_preview() {
    let (_f, mut s) = setup();
    let job = internal(&mut s, W::Next);
    let first = preview(
        &mut s,
        "a",
        json!([{"agent":"1","harness":"pi","model":null}]),
    );
    user(&mut s, "a", batch(&first, "switch"));
    let withdraw = preview(&mut s, "a", json!([{"agent":"1","cancel_pending":true}]));
    assert_eq!(withdraw["effects"][0]["pending"]["harness"], "pi");
    user(&mut s, "a", batch(&withdraw, "withdraw"));
    complete(&mut s, &job, json!({"action":"submit","evidence":"ok"}));
    let before = preview(
        &mut s,
        "a",
        json!([{"agent":"2","harness":"pi","model":null}]),
    );
    write(&mut s, "a", json!({"action":"leave","agent":"2"}));
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"2","harness":"dsh"}),
    );
    assert_eq!(
        rejected(&mut s, "a", batch(&before, "stale")),
        "stale_work_version"
    );
    let b = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(b["seats"]["1"], job["seat"]);
    assert!(b["preferences"]["2"]["codex"].is_null());
}

fn models(s: &mut Store, r: Value) -> Value {
    internal(s, W::Models { request: r })
}
fn catalog_write(s: &mut Store, mut r: Value) -> Value {
    r["version"] = models(s, json!({"action":"list"}))["version"].clone();
    r["request_id"] = json!(mint_random_hex(8).unwrap());
    models(s, r)
}
#[test]
fn profiles_preserve_personal_choices_defaults_and_pinned_revisions() {
    let (f, mut s) = setup();
    let create = json!({"action":"create","version":0,"profile_id":"daily","name":"日常","harness":"pi","model":"mock/dev","request_id":"create"});
    let profile = models(&mut s, create.clone());
    assert_eq!(profile["revision"], 1);
    assert_eq!(models(&mut s, create), profile);
    let choice = json!({"agent":"1","profile_id":"daily","revision":1});
    let proposal = preview(&mut s, "a", json!([choice]));
    let newer = catalog_write(
        &mut s,
        json!({"action":"edit","profile_id":"daily","revision":1,"name":"新版","harness":"pi","model":"mock/v2"}),
    );
    assert_eq!(newer["revision"], 2);
    assert_eq!(
        rejected(&mut s, "a", batch(&proposal, "changed")),
        "runtime_preview_changed"
    );
    let proposal = preview(&mut s, "a", json!([choice]));
    user(&mut s, "a", batch(&proposal, "apply"));
    let uid = instance(&mut s);
    write(
        &mut s,
        "a",
        json!({"action":"runtime.set","agent":"1","expected_instance":uid,"harness":"dsh","model":"low"}),
    );
    drop(s);
    let mut s = f.open();
    let back = preview(&mut s, "a", json!([{"agent":"1","harness":"pi"}]));
    assert_eq!(back["effects"][0]["new"]["model"], "mock/dev");
    assert_eq!(back["effects"][0]["new"]["revision"], 1);
    user(&mut s, "a", batch(&back, "restore"));
    catalog_write(
        &mut s,
        json!({"action":"default.set","harness":"pi","profile_id":"daily","revision":2}),
    );
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"3","harness":"pi"}),
    );
    let b = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(b["seats"]["3"]["model"], "mock/v2");
    assert_eq!(b["seats"]["1"]["model"], "mock/dev");
    catalog_write(
        &mut s,
        json!({"action":"default.set","harness":"pi","project":"a","expected_instance":uid,"role":"member","profile_id":"daily","revision":1}),
    );
    let defaults = preview(
        &mut s,
        "a",
        json!([{"agent":"3","harness":"pi","inherit":true},{"agent":"2","harness":"pi","model":null}]),
    );
    assert_eq!(defaults["effects"][0]["source"], "project_default");
    assert_eq!(defaults["effects"][0]["new"]["revision"], 1);
    assert!(defaults["effects"][1]["new"]["profile_id"].is_null());
    let refs = models(&mut s, json!({"action":"references","profile_id":"daily"}));
    assert!(refs["references"].as_array().unwrap().len() >= 4);
    let v = models(&mut s, json!({"action":"list"}))["version"].clone();
    assert!(s.execute_control(ControlCommand::Work(W::Models{request:json!({"action":"delete","request_id":"del","profile_id":"daily","revision":2,"version":v})})).is_err());
    let job = internal(&mut s, W::Next);
    assert_eq!(job["seat"]["profile_id"], "daily");
    assert_eq!(job["seat"]["revision"], 1);
    catalog_write(
        &mut s,
        json!({"action":"disable","profile_id":"daily","revision":2}),
    );
    complete(&mut s, &job, json!({"action":"fail","error":"interrupted"}));
    let history = user(&mut s, "a", json!({"action":"run.history"}));
    assert_eq!(history["items"][0]["claim"]["profile_id"], "daily");
    assert_eq!(history["items"][0]["claim"]["profile_revision"], 1);
    write(&mut s, "a", json!({"action":"retry","id":job["order_id"]}));
    assert!(internal(&mut s, W::Next).is_null());
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["runtime_errors"]["1"], "profile_disabled");
    let explicit = preview(
        &mut s,
        "a",
        json!([{"agent":"1","harness":"pi","model":null}]),
    );
    user(&mut s, "a", batch(&explicit, "native"));
    let next = internal(&mut s, W::Next);
    assert!(next["seat"]["model"].is_null());
    assert!(next["seat"]["profile_id"].is_null());
}

#[test]
fn default_preview_cannot_change_during_setup_and_unused_bindings_can_be_cleared() {
    let (_f, mut s) = setup();
    let old = user(&mut s, "a", json!({"action":"list"}));
    let mut join = json!({"action":"join","agent":"3","role":"leader","harness":"pi","request_id":"first",
        "version":old["version"],"expected_instance":old["instance"],"expected_default":old["runtime_defaults"]["leader"]["pi"]});
    assert_eq!(join["expected_default"]["source"], "host_default");
    let create = json!({"action":"create","profile_id":"team","name":"Team","harness":"pi","model":"p/model"});
    catalog_write(&mut s, create);
    let set = json!({"action":"default.set","harness":"pi","project":"a","role":"leader","expected_instance":old["instance"],"profile_id":"team","revision":1});
    catalog_write(&mut s, set);
    assert_eq!(rejected(&mut s, "a", join.clone()), "default_changed");
    let now = user(&mut s, "a", json!({"action":"list"}));
    join["expected_default"] = now["runtime_defaults"]["leader"]["pi"].clone();
    assert_eq!(user(&mut s, "a", join)["source"], "project_default");
    catalog_write(
        &mut s,
        json!({"action":"default.set","harness":"pi","project":"a","role":"leader","expected_instance":old["instance"],"profile_id":null}),
    );
    let next = preview(
        &mut s,
        "a",
        json!([{"agent":"3","harness":"codex","model":null}]),
    );
    user(&mut s, "a", batch(&next, "codex"));
    let refs = models(&mut s, json!({"action":"references","profile_id":"team"}));
    assert_eq!(refs["references"][0]["kind"], "preference");
    let b = user(&mut s, "a", json!({"action":"list"}));
    let forget = json!({"action":"runtime.forget","agent":"3","harness":"pi","expected_instance":b["instance"],"version":b["version"],"request_id":"forget"});
    assert_eq!(user(&mut s, "a", forget)["forgotten"]["profile_id"], "team");
    let removed = catalog_write(
        &mut s,
        json!({"action":"delete","profile_id":"team","revision":1}),
    );
    assert_eq!(removed["deleted"], true);
    assert_eq!(
        models(
            &mut s,
            json!({"action":"get","profile_id":"team","revision":1})
        )["profile"]["model"],
        "p/model"
    );
    assert_eq!(
        models(&mut s, json!({"action":"list"}))["profiles"],
        json!([])
    );
}

#[test]
fn secretary_template_reuses_pinned_profiles_without_granting_more_actions() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    s.execute_control(ControlCommand::CreateProject {
        name: "app".into(),
        location: "/source".into(),
        hub_git_path: "/work".into(),
    })
    .unwrap();
    catalog_write(
        &mut s,
        json!({"action":"create","profile_id":"p","name":"Pi","harness":"pi","model":"test/v1"}),
    );
    let policy = json!({"roots":{"app":"/source"},"team":[
        {"agent":"1","harness":"pi","profile_id":"p","revision":1},
        {"agent":"2","harness":"pi","inherit":true}],
        "allow":["team","create"]});
    internal(
        &mut s,
        delegation(json!({"action":"configure","version":0,"policy":policy})),
    );
    catalog_write(
        &mut s,
        json!({"action":"edit","profile_id":"p","revision":1,"name":"Pi","harness":"pi","model":"test/v2"}),
    );
    catalog_write(
        &mut s,
        json!({"action":"default.set","profile_id":"p","revision":2,"harness":"pi"}),
    );
    let first = internal(
        &mut s,
        delegation(
            json!({"action":"delegate","project":"app","request_id":"teams","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true},"text":"o1"}),
        ),
    );
    let first = accept_team(&mut s, &first);
    let done = internal(&mut s, step(&first));
    assert_eq!(done["steps"][0]["receipt"]["leader"], "1");
    let board = user(&mut s, "app", json!({"action":"list"}));
    assert_eq!(board["seats"]["1"]["model"], "test/v1");
    assert_eq!(board["seats"]["2"]["model"], "test/v2");
    assert_eq!(board["automatic"], false);
    let refs = models(&mut s, json!({"action":"references","profile_id":"p"}));
    assert!(refs["references"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["kind"] == "template" && v["agent"] == "1"));
}

#[test]
fn a_private_source_binds_an_immutable_revision_and_same_alias_is_not_a_fallback() {
    use agent_channel::orchestrator::sources::{import_source, SourceKind};
    use std::{fs, os::unix::fs::PermissionsExt};
    let (f, mut s) = setup();
    let root = f.0.parent().unwrap();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let key = root.join("auth.json");
    fs::write(&key, r#"{"unused":"private-test-key"}"#).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let reference = import_source(root, SourceKind::Pi, "one", root, None)
        .unwrap()
        .source_ref;
    let make = json!({"action":"create","profile_id":"pi-1","harness":"pi","name":"daily","model":"fixture/same","source_ref":reference});
    let saved = catalog_write(&mut s, make);
    assert_eq!(saved["source_ref"], json!(reference));
    let change = preview(
        &mut s,
        "a",
        json!([{"agent":"1","profile_id":"pi-1","revision":1}]),
    );
    user(&mut s, "a", batch(&change, "private"));
    let job = internal(&mut s, W::Next);
    assert_eq!(job["seat"]["source_ref"], json!(reference));
    assert!(!job.to_string().contains("private-test-key"));
    fs::remove_dir_all(root.join("model-sources").join(&reference.source_id)).unwrap();
    let replacement = import_source(root, SourceKind::Pi, "one", root, None)
        .unwrap()
        .source_ref;
    assert_ne!(reference.source_id, replacement.source_id);
    complete(&mut s, &job, json!({"action":"fail","error":"interrupted"}));
    let row = user(&mut s, "a", json!({"action":"run.history"}))["items"][0].clone();
    assert_eq!(row["claim"]["source_ref"], json!(reference));
    write(&mut s, "a", json!({"action":"retry","id":job["order_id"]}));
    assert!(internal(&mut s, W::Next).is_null());
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["runtime_errors"]["1"], "model_source_unavailable");
    let list = availability::people(&mut s);
    let member = availability::person(&list, "1");
    assert_eq!(member["model_state"], "unavailable");
    assert_eq!(
        member["appointments"][0]["runtime"]["model_issue"],
        "model_source_unavailable"
    );
    for hidden in [
        "private-test-key",
        "source_ref",
        root.to_str().unwrap(),
        &reference.source_id,
    ] {
        assert!(!list.to_string().contains(hidden));
    }
    assert!(!board.to_string().contains(root.to_str().unwrap()));
    let edit = json!({"action":"edit","profile_id":"pi-1","revision":1,"harness":"pi","name":"daily","model":"fixture/same","source_ref":replacement});
    catalog_write(&mut s, edit);
    assert!(internal(&mut s, W::Next).is_null());
    let change = preview(
        &mut s,
        "a",
        json!([{"agent":"1","profile_id":"pi-1","revision":2}]),
    );
    user(&mut s, "a", batch(&change, "repair"));
    assert_eq!(
        internal(&mut s, W::Next)["seat"]["source_ref"],
        json!(replacement)
    );
}

fn role_models(request: Value) -> W {
    W::RoleModels {
        request,
        installed: vec!["pi", "dsh", "agy", "codex"],
    }
}

#[test]
fn service_model_changes_check_policy_keep_preferences_and_cannot_restore_a_manager_epoch() {
    let f = Fixture::new();
    let mut s = f.open();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "4".into(),
        token_hash: sha256_hex("4"),
        name: "advisor".into(),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    internal(
        &mut s,
        direct(
            json!({"action":"appoint","agent":"4","projects":["demo"],"epoch":0,"level":1,"expires_ms":4102444800000i64}),
        ),
    );
    catalog_write(
        &mut s,
        json!({"action":"create","profile_id":"role","harness":"pi","name":"role","model":"test/review"}),
    );
    let old = internal(&mut s, delegation(json!({"action":"status"})));
    let preview = role_models(
        json!({"action":"service.preview","version":old["version"],"changes":[{"agent":"secretary","profile_id":"role","revision":1}]}),
    );
    let draft = internal(&mut s, preview.clone());
    let apply = |d: &Value, key: &str| {
        role_models(
            json!({"action":"service.apply","version":d["version"],"changes":d["changes"],"preview":d["preview"],"request_id":key}),
        )
    };
    internal(
        &mut s,
        delegation(
            json!({"action":"profile","role":"manager","version":old["version"],"profile":{"harness":" DsH ","model":"old"}}),
        ),
    );
    assert!(s
        .execute_control(ControlCommand::Work(apply(&draft, "stale")))
        .is_err());
    let select = |s: &mut Store, c: Value| {
        let v = internal(s, role_models(json!({"action":"service.list"})));
        internal(
            s,
            role_models(json!({"action":"service.preview","version":v["version"],"changes":[c]})),
        )
    };
    let draft = select(
        &mut s,
        json!({"agent":"secretary","profile_id":"role","revision":1}),
    );
    let updated = internal(&mut s, apply(&draft, "secretary"));
    assert_eq!(updated["effects"][0]["result"], "next_session");
    let entry = internal(&mut s, delegation(json!({"action":"status"})));
    assert_eq!(entry["policy"]["allow"], old["policy"]["allow"]);
    assert_eq!(entry["policy"]["roots"], old["policy"]["roots"]);
    assert_eq!(entry["policy"]["secretary"]["model"], "test/review");
    assert_eq!(entry["policy"]["manager"]["model"], "old");
    assert_eq!(
        internal(&mut s, role_models(json!({"action":"service.list"})))["seats"]["manager"]
            ["harness"],
        "dsh"
    );
    let launch = || W::RoleLaunch {
        project: None,
        owner: "secretary".into(),
        version: entry["version"].as_i64(),
    };
    assert_eq!(internal(&mut s, launch())["profile_id"], "role");
    let manager = select(
        &mut s,
        json!({"agent":"manager","profile_id":"role","revision":1}),
    );
    internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
    internal(&mut s, apply(&manager, "manager"));
    let unauthorized =
        direct(json!({"action":"advise","project":"demo","text":"help","request_id":"gone"}));
    assert!(s
        .execute_control(ControlCommand::Work(unauthorized))
        .is_err());
    assert!(s.execute_control(ControlCommand::Work(launch())).is_err());
    assert_eq!(internal(&mut s, apply(&draft, "secretary")), updated);
    let prior = select(&mut s, json!({"agent":"manager","harness":"dsh"}));
    assert_eq!(prior["effects"][0]["new"]["model"], "old");
    internal(&mut s, apply(&prior, "restore"));
    let refs = models(&mut s, json!({"action":"references","profile_id":"role"}));
    assert_eq!(refs["references"].as_array().unwrap().len(), 2);
    let version =
        internal(&mut s, role_models(json!({"action":"service.list"})))["version"].as_i64();
    catalog_write(
        &mut s,
        json!({"action":"disable","profile_id":"role","revision":1}),
    );
    assert!(s
        .execute_control(ControlCommand::Work(W::RoleLaunch {
            project: None,
            owner: "secretary".into(),
            version
        }))
        .is_err());
}

#[test]
fn interrupted_resident_switch_never_restarts_from_a_replay_or_leaves_a_preference_after_fire() {
    let f = Fixture::new();
    let mut s = f.open();
    let list = || role_models(json!({"action":"resident.list","project":"demo"}));
    let state = internal(&mut s, list());
    let mut r = json!({"action":"resident.preview","project":"demo","expected_instance":state["instance"],
        "version":state["version"],"changes":[{"agent":"2","harness":"pi","model":"test/blue"}]});
    let preview = internal(&mut s, role_models(r.clone()));
    r["action"] = json!("resident.apply");
    r["preview"] = preview["preview"].clone();
    r["request_id"] = json!("power-loss");
    let committed = internal(&mut s, role_models(r.clone()));
    assert_eq!(committed["_launch"].as_array().unwrap().len(), 1);
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    let replay = internal(&mut s, role_models(r));
    assert!(replay.get("_launch").is_none());
    assert_eq!(replay["effects"][0]["result"], "interrupted");
    assert_eq!(internal(&mut s, list())["seats"]["2"]["model"], "test/blue");
    let db = f.db();
    db.execute("DELETE FROM project_members WHERE agent_id='2'", [])
        .unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM role_preferences WHERE owner='2'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[path = "appointment_models.rs"]
mod appointments;
#[path = "environment_effort.rs"]
mod effort;
