use super::*;

#[test]
fn effort_is_bound_to_the_preview_and_frozen_for_the_attempt() {
    let (f, mut s) = setup();
    let choice = json!({"agent":"1","harness":"codex","model":"sample","effort":"high"});
    let first = preview(&mut s, "a", json!([choice]));
    assert_eq!(first["effects"][0]["new"]["effort"], "high");
    let mut changed = batch(&first, "change");
    changed["changes"][0]["effort"] = json!("low");
    assert_eq!(rejected(&mut s, "a", changed), "runtime_preview_changed");
    let apply = batch(&first, "high");
    let receipt = user(&mut s, "a", apply.clone());
    let job = internal(&mut s, W::Next);
    assert_eq!(job["seat"]["effort"], "high");
    let mut keep = choice.clone();
    keep.as_object_mut().unwrap().remove("effort");
    assert_eq!(
        preview(&mut s, "a", json!([keep]))["effects"][0]["new"]["effort"],
        "high"
    );
    let mut clear = choice;
    clear["effort"] = Value::Null;
    let next = preview(&mut s, "a", json!([clear]));
    assert_eq!(next["effects"][0]["after_run"], job["run"]);
    assert!(next["effects"][0]["new"].get("effort").is_none());
    user(&mut s, "a", batch(&next, "clear"));
    drop(s);
    let mut s = f.open();
    assert_eq!(user(&mut s, "a", apply), receipt);
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["seats"]["1"]["effort"], "high");
    assert!(board["pending_runtimes"]["1"]["effort"].is_null());
    let report = user(
        &mut s,
        "a",
        json!({"action":"run.history","run":job["run"]}),
    );
    assert_eq!(report["items"][0]["claim"]["requested_effort"], "high");
    assert!(report["items"][0]["session"].is_null());
}

#[test]
fn effort_requires_a_valid_native_selection_and_a_complete_binding() {
    let (_f, mut s) = setup();
    let r = json!({"action":"create","profile_id":"heavy","harness":"pi","name":"heavy","model":"fixture/dev","effort":"high"});
    let revision = catalog_write(&mut s, r.clone());
    assert_eq!(revision["effort"], "high");
    let mut edit = r;
    edit["action"] = json!("edit");
    edit["revision"] = json!(1);
    edit.as_object_mut().unwrap().remove("effort");
    assert_eq!(catalog_write(&mut s, edit.clone())["effort"], "high");
    edit["revision"] = json!(2);
    edit["effort"] = Value::Null;
    assert!(catalog_write(&mut s, edit)["effort"].is_null());
    let pinned = preview(
        &mut s,
        "a",
        json!([{"agent":"2","profile_id":"heavy","revision":1}]),
    );
    assert_eq!(pinned["effects"][0]["new"]["effort"], "high");
    for invalid in [
        json!({"profile_id":"heavy","revision":1,"effort":"low"}),
        json!({"harness":"dsh","model":"sample","effort":"medium"}),
        json!({"harness":"codex","model":null,"effort":"low"}),
        json!({"harness":"codex","model":"sample","effort":""}),
        json!({"harness":"codex","model":"sample","effort":true}),
        json!({"harness":"agy","model":"independent-low","effort":"low"}),
        json!({"harness":"agy","model":"gemini-3.1-pro-high","effort":"low"}),
        json!({"harness":"agy","model":"gemini-4-carbon-high","effort":"high"}),
        json!({"harness":"pi","model":"fixture/dev:low","effort":"high"}),
        json!({"harness":"pi","inherit":true,"effort":"high"}),
    ] {
        let mut change = invalid;
        change["agent"] = json!("1");
        let req = json!({"action":"runtime.preview","expected_instance":pinned["instance"],"version":pinned["version"],"changes":[change]});
        rejected(&mut s, "a", req);
    }
}

#[test]
fn resident_inherited_login_matches_the_default_used_for_sub_model_review() {
    use agent_channel::orchestrator::sources::{import_source, SourceKind};
    use std::{fs, os::unix::fs::PermissionsExt};
    let f = Fixture::new();
    let mut s = f.open();
    let root = f.0.parent().unwrap();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let key = root.join("auth.json");
    fs::write(&key, r#"{"unused":"fixture"}"#).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let login = import_source(root, SourceKind::Codex, "work", root, None)
        .unwrap()
        .source_ref;
    let list = || role_models(json!({"action":"resident.list","project":"demo"}));
    let uid = internal(&mut s, list())["instance"].clone();
    catalog_write(
        &mut s,
        json!({"action":"create","profile_id":"private","name":"main",
        "harness":"codex","model":"bench","source_ref":login,"effort":"high"}),
    );
    catalog_write(
        &mut s,
        json!({"action":"default.set","project":"demo","expected_instance":uid,
        "role":"member","harness":"codex","profile_id":"private","revision":1}),
    );
    let state = internal(&mut s, list());
    let defaults = &state["runtime_defaults"];
    assert_eq!(defaults["member"]["codex"]["source"], "project_default");
    assert_eq!(
        defaults["member"]["codex"]["runtime"]["source_ref"],
        json!(login)
    );
    assert_eq!(defaults["leader"]["codex"]["source"], "host_default");
    let review = internal(
        &mut s,
        role_models(json!({"action":"resident.preview","project":"demo",
        "expected_instance":uid,"version":state["version"],"changes":[{"agent":"2","harness":"codex",
        "inherit":true,"sub_model":"child","sub_effort":"low"}]})),
    );
    let effect = &review["effects"][0];
    assert_eq!(effect["new"], defaults["member"]["codex"]["runtime"]);
    assert_eq!(effect["sub_login_changed"], true);
    assert_eq!(effect["sub_effort"], "low");
    assert_eq!(internal(&mut s, list()), state);
}

#[test]
fn resident_effort_failure_rejects_replaced_and_revoked_launches() {
    let f = Fixture::new();
    let mut s = f.open();
    let mint = |s: &mut Store| {
        let receipt = s
            .execute_control(ControlCommand::MintSessionNonce {
                agent_id: "1".into(),
                project_name: "demo".into(),
                role: "captain".into(),
                harness: "codex".into(),
                ttl_ms: 60_000,
            })
            .unwrap()
            .value;
        sha256_hex(receipt["nonce"].as_str().unwrap())
    };
    let stale = |s: &mut Store, nonce_hash| {
        let cmd = W::ResidentLaunchFailed {
            project: "demo".into(),
            owner: "1".into(),
            session: "old".into(),
            nonce_hash,
            report: Default::default(),
        };
        match s.execute_control(ControlCommand::Work(cmd)) {
            Err(e) => assert_eq!(e.code(), "stale_role_session"),
            Ok(_) => panic!("outdated launch replaced the current observation"),
        }
    };
    f.db()
        .execute(
            "UPDATE agents SET host_session_id='active' WHERE id='1'",
            [],
        )
        .unwrap();
    internal(
        &mut s,
        W::RoleObserved {
            project: Some("demo".into()),
            owner: "1".into(),
            version: None,
            appointment: None,
            session: "active".into(),
            report: Default::default(),
        },
    );
    let older = mint(&mut s);
    let newer = mint(&mut s);
    stale(&mut s, older);
    s.execute_control(ControlCommand::RevokeSessionNonces {
        agent_id: "1".into(),
    })
    .unwrap();
    stale(&mut s, newer);
    let state = internal(
        &mut s,
        role_models(json!({"action":"resident.list","project":"demo"})),
    );
    assert_eq!(state["runtime_observations"]["1"]["run"], "active");
}

#[test]
fn resident_effort_survives_recovery_and_is_separate_for_subagents() {
    let f = Fixture::new();
    let mut s = f.open();
    let list = || role_models(json!({"action":"resident.list","project":"demo"}));
    let state = internal(&mut s, list());
    let mut r = json!({"action":"resident.preview","project":"demo","expected_instance":state["instance"],
        "version":state["version"],"changes":[{"agent":"2","harness":"codex","model":"sample","effort":"high","sub_model":"fast","sub_effort":"low"}]});
    let preview = internal(&mut s, role_models(r.clone()));
    r["action"] = json!("resident.apply");
    r["preview"] = preview["preview"].clone();
    r["request_id"] = json!("separate");
    internal(&mut s, role_models(r));
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    let after = internal(&mut s, list());
    assert_eq!(after["seats"]["2"]["effort"], "high");
    assert_eq!(after["sub_efforts"]["2"], "low");
    let launch = internal(
        &mut s,
        W::RoleLaunch {
            project: Some("demo".into()),
            owner: "2".into(),
            version: None,
        },
    );
    assert_eq!(launch["effort"], "high");
    assert_eq!(launch["sub_model"], "fast");
    assert_eq!(launch["sub_effort"], "low");
    let mut change = json!({"action":"resident.preview","project":"demo","expected_instance":after["instance"],
        "version":after["version"],"changes":[{"agent":"2","harness":"pi","model":"fixture/new","effort":null}]});
    let refusal = s
        .execute_control(ControlCommand::Work(role_models(change.clone())))
        .err()
        .unwrap();
    assert_eq!(refusal.code(), "reselect_sub_effort");
    change["changes"][0]["sub_effort"] = Value::Null;
    let preview = internal(&mut s, role_models(change));
    assert_eq!(preview["effects"][0]["sub_model"], "fast");
    assert_eq!(preview["effects"][0]["sub_login_changed"], true);
    assert!(preview["effects"][0]["sub_effort"].is_null());
    assert_eq!(internal(&mut s, list())["sub_efforts"]["2"], "low");
}

#[test]
fn service_effort_omission_keeps_an_explicit_value_and_null_restores_default() {
    let f = Fixture::new();
    let mut s = f.open();
    let list = || role_models(json!({"action":"service.list"}));
    for (value, expected) in [
        (Some(json!("low")), json!("low")),
        (None, json!("low")),
        (Some(Value::Null), Value::Null),
    ] {
        let version = internal(&mut s, list())["version"].clone();
        let mut profile = json!({"harness":"codex","model":"sample"});
        if let Some(value) = value {
            profile["effort"] = value;
        }
        internal(
            &mut s,
            delegation(
                json!({"action":"profile","role":"secretary","version":version,"profile":profile}),
            ),
        );
        let state = internal(&mut s, list());
        let launch = internal(
            &mut s,
            W::RoleLaunch {
                project: None,
                owner: "secretary".into(),
                version: state["version"].as_i64(),
            },
        );
        assert_eq!(launch["effort"], expected);
        assert!(state["seats"]["manager"].is_null());
    }
}

#[test]
fn effort_binds_service_policy_to_an_immutable_revision_and_harness_preference() {
    let f = Fixture::new();
    let mut s = f.open();
    catalog_write(
        &mut s,
        json!({"action":"create","profile_id":"deep","name":"Deep","harness":"dsh","model":"sample","effort":"max"}),
    );
    let list = || role_models(json!({"action":"service.list"}));
    for (n, change) in [
        json!({"agent":"manager","profile_id":"deep","revision":1}),
        json!({"agent":"manager","harness":"pi","model":"local/dev","effort":"low"}),
        json!({"agent":"manager","harness":"dsh"}),
    ]
    .into_iter()
    .enumerate()
    {
        let version = internal(&mut s, list())["version"].clone();
        let mut r = json!({"action":"service.preview","version":version,"changes":[change]});
        let draft = internal(&mut s, role_models(r.clone()));
        r["action"] = json!("service.apply");
        r["preview"] = draft["preview"].clone();
        r["request_id"] = json!(format!("switch-{n}"));
        internal(&mut s, role_models(r));
        let next = internal(&mut s, list());
        let level = if n == 1 { "low" } else { "max" };
        assert_eq!(next["seats"]["manager"]["effort"], level);
        assert_eq!(next["preferences"]["manager"]["dsh"]["effort"], "max");
        assert!(next["seats"]["secretary"].is_null());
    }
}

#[test]
fn explicit_legacy_switch_detaches_the_profile_even_when_the_model_matches() {
    use agent_channel::orchestrator::sources::{import_source, SourceKind};
    use std::{fs, os::unix::fs::PermissionsExt};
    for return_to_pi in [false, true] {
        let f = Fixture::new();
        let mut s = f.open();
        let root = f.0.parent().unwrap();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let key = root.join("auth.json");
        fs::write(&key, r#"{"unused":"fixture"}"#).unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        let source = import_source(root, SourceKind::Pi, "one", root, None)
            .unwrap()
            .source_ref;
        catalog_write(
            &mut s,
            json!({"action":"create","profile_id":"private","name":"one",
            "harness":"pi","model":"fixture/bench","source_ref":source,"effort":"high"}),
        );
        let list = || role_models(json!({"action":"resident.list","project":"demo"}));
        let state = internal(&mut s, list());
        let mut req = json!({"action":"resident.preview","project":"demo","expected_instance":state["instance"],
            "version":state["version"],"changes":[{"agent":"2","profile_id":"private","revision":1}]});
        let preview = internal(&mut s, role_models(req.clone()));
        req["action"] = json!("resident.apply");
        req["preview"] = preview["preview"].clone();
        req["request_id"] = json!("bind");
        internal(&mut s, role_models(req));
        let switch =
            |s: &mut Store, harness: Option<&str>, model: Option<&str>, sub: Option<&str>| {
                s.execute_control(ControlCommand::SwitchAgent {
                    agent_id: "2".into(),
                    harness: harness.map(String::from),
                    model: model.map(|m| Some(m.to_string())),
                    sub_model: sub.map(|m| Some(m.to_string())),
                })
                .unwrap();
            };
        switch(&mut s, None, None, Some("fixture/child"));
        let after_sub = internal(&mut s, list());
        assert_eq!(after_sub["seats"]["2"]["source_ref"], json!(source));
        assert_eq!(after_sub["seats"]["2"]["effort"], "high");
        if return_to_pi {
            switch(&mut s, Some("codex"), None, None);
            assert!(internal(&mut s, list())["seats"]["2"]["effort"].is_null());
            switch(&mut s, Some("pi"), None, None);
        } else {
            switch(&mut s, None, Some("fixture/bench"), None);
        }
        let current = internal(&mut s, list());
        let seat = &current["seats"]["2"];
        assert!(
            seat["profile_id"].is_null() && seat["source_ref"].is_null(),
            "{seat}"
        );
        assert_eq!(seat["effort"], "high");
        assert_eq!(seat["model"], "fixture/bench");
        assert_eq!(current["sub_models"]["2"], "fixture/child");
        switch(&mut s, None, Some("fixture/different"), None);
        assert!(internal(&mut s, list())["seats"]["2"]["effort"].is_null());
    }
}
