use super::*;

fn appointment(s: &mut Store, id: &str, project: &str) -> Value {
    let list = internal(
        s,
        delegation(json!({"action":"people.list","q":format!("#{id}")})),
    );
    let who = &list["items"][0];
    let current = who["appointments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["project"] == project)
        .unwrap();
    let mut target = json!({});
    for key in [
        "project",
        "instance",
        "mode",
        "role",
        "agent_id",
        "person_id",
        "identity",
        "appointment",
        "version",
    ] {
        target[key] = current[key].clone();
    }
    target
}

fn preview(target: &Value) -> Value {
    let mut r = json!({"version":target["version"],"expected_appointment":target,
        "changes":[{"agent":target["agent_id"],"harness":"pi","model":"local/blue"}]});
    if target["mode"] == "service" {
        r["action"] = json!("service.preview");
    } else {
        r["expected_instance"] = target["instance"].clone();
        if target["mode"] == "resident" {
            r["project"] = target["project"].clone();
            r["action"] = json!("resident.preview");
        } else {
            r["action"] = json!("runtime.preview");
        }
    }
    r
}

fn reject(s: &mut Store, cmd: W, code: &str) {
    assert_eq!(
        s.execute_control(ControlCommand::Work(cmd))
            .unwrap_err()
            .code(),
        code
    );
}

#[test]
fn stale_resident_panel_cannot_preview_or_save_for_a_reused_number() {
    let f = Fixture::new();
    let mut s = f.open();
    assert!(models(&mut s, json!({"action":"list"}))["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("models.appointment.v1")));
    let old = appointment(&mut s, "2", "demo");
    s.execute_control(ControlCommand::UpdateAgentRuntime {
        id: "2".into(),
        lifecycle_status: Some("idle".into()),
        pid: None,
        host_session_id: None,
        last_error: None,
    })
    .unwrap();
    s.execute_control(ControlCommand::FireAgent { id: "2".into() })
        .unwrap();
    s.execute_control(ControlCommand::KillAgent {
        id: "2".into(),
        confirm_id: "2".into(),
    })
    .unwrap();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "2".into(),
        name: "Replacement".into(),
        token_hash: sha256_hex("replacement-2"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    s.execute_control(ControlCommand::HireAgent {
        agent_id: "2".into(),
        project_name: "demo".into(),
        harness: "codex".into(),
        is_leader: false,
        role: String::new(),
        model: None,
        sub_model: None,
        workspace_path: "/unused".into(),
        branch_name: "agent-2".into(),
    })
    .unwrap();
    let current = appointment(&mut s, "2", "demo");
    assert_ne!(current["identity"], old["identity"]);
    assert_eq!(current["version"], old["version"]);
    // A generic seat edit is still possible. Only the old personal edit must fail.
    let mut generic = preview(&old);
    generic
        .as_object_mut()
        .unwrap()
        .remove("expected_appointment");
    internal(&mut s, role_models(generic));
    reject(
        &mut s,
        role_models(preview(&old)),
        "appointment_changed_refresh_people",
    );
    let mut save = json!({"action":"create","profile_id":"private-choice","harness":"pi","name":"Blue",
        "model":"local/blue","version":old["version"],"request_id":"profile","expected_appointment":old});
    reject(
        &mut s,
        W::Models {
            request: save.clone(),
        },
        "appointment_changed_refresh_people",
    );
    assert_eq!(
        models(&mut s, json!({"action":"list"}))["profiles"],
        json!([])
    );
    save["expected_appointment"] = current.clone();
    let saved = models(&mut s, save.clone());
    assert_eq!(models(&mut s, save), saved);
    let renewed = appointment(&mut s, "2", "demo");
    assert_eq!(renewed["version"], saved["version"]);
    let mut req = preview(&renewed);
    let verified = internal(&mut s, role_models(req.clone()));
    req["action"] = json!("resident.apply");
    req["request_id"] = json!("fresh");
    req["preview"] = verified["preview"].clone();
    let receipt = internal(&mut s, role_models(req.clone()));
    assert_eq!(receipt["_launch"].as_array().unwrap().len(), 1);
    assert!(internal(&mut s, role_models(req)).get("_launch").is_none());
}

fn advisors(s: &mut Store) {
    for id in ["4", "5"] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: "Advisor".into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
    }
}

fn appoint(s: &mut Store, id: &str, epoch: u64) {
    internal(
        s,
        direct(json!({
            "action":"appoint","agent":id,"projects":["demo"],"epoch":epoch,"level":1,"expires_ms":4102444800000i64
        })),
    );
}

#[test]
fn personal_service_review_expires_with_the_manager_even_if_the_policy_did_not_change() {
    let f = Fixture::new();
    let mut s = f.open();
    advisors(&mut s);
    appoint(&mut s, "4", 0);
    let old = appointment(&mut s, "4", "");
    let mut req = preview(&old);
    let review = internal(&mut s, role_models(req.clone()));
    req["action"] = json!("service.apply");
    req["preview"] = review["preview"].clone();
    req["request_id"] = json!("change-manager");
    appoint(&mut s, "5", 1);
    let new = appointment(&mut s, "5", "");
    assert_eq!(new["version"], old["version"]);
    assert_ne!(new["appointment"], old["appointment"]);
    reject(
        &mut s,
        role_models(req.clone()),
        "appointment_changed_refresh_people",
    );
    req["expected_appointment"] = new.clone();
    reject(&mut s, role_models(req.clone()), "role_preview_changed");
    req.as_object_mut().unwrap().remove("expected_appointment");
    reject(&mut s, role_models(req.clone()), "role_preview_changed");
    assert!(
        internal(&mut s, role_models(json!({"action":"service.list"})))["seats"]["manager"]
            .is_null()
    );
    let fresh = internal(&mut s, role_models(preview(&new)));
    req["expected_appointment"] = new;
    req["preview"] = fresh["preview"].clone();
    let done = internal(&mut s, role_models(req.clone()));
    assert_eq!(done["effects"][0]["result"], "next_session");
    internal(&mut s, direct(json!({"action":"dismiss","epoch":2})));
    assert_eq!(internal(&mut s, role_models(req)), done);
}

#[test]
fn personal_runtime_review_binds_one_current_assignment_and_project() {
    let (_f, mut s) = setup();
    automatic(&mut s, "b");
    let a = appointment(&mut s, "2", "a");
    let b = appointment(&mut s, "2", "b");
    let before = user(&mut s, "b", json!({"action":"list"}));
    let mut req = preview(&a);
    let command = |request| W::User {
        project: "a".into(),
        request,
    };
    for mut altered in [a.clone(), b] {
        if altered == a {
            altered["appointment"] = json!("previous");
        }
        let mut wrong = req.clone();
        wrong["expected_appointment"] = altered;
        reject(&mut s, command(wrong), "appointment_changed_refresh_people");
    }
    let mut expanded = req.clone();
    expanded["changes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"agent":"1","harness":"pi"}));
    reject(
        &mut s,
        command(expanded),
        "appointment_changed_refresh_people",
    );
    let review = internal(&mut s, command(req.clone()));
    req["action"] = json!("runtime.batch");
    req["request_id"] = json!("switch");
    req["preview"] = review["preview"].clone();
    let mut stripped = req.clone();
    stripped
        .as_object_mut()
        .unwrap()
        .remove("expected_appointment");
    reject(&mut s, command(stripped), "runtime_preview_changed");
    internal(&mut s, command(req));
    assert_eq!(user(&mut s, "b", json!({"action":"list"})), before);
    let here = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(here["seats"]["2"]["model"], "local/blue");
    assert!(here["seats"]["1"]["model"].is_null());
    let current = appointment(&mut s, "2", "a");
    let mut forget = json!({"action":"runtime.forget","harness":"codex","agent":"1",
        "request_id":"forget","expected_instance":current["instance"],"version":current["version"],
        "expected_appointment":current});
    reject(
        &mut s,
        command(forget.clone()),
        "appointment_changed_refresh_people",
    );
    forget["agent"] = json!("2");
    assert_eq!(internal(&mut s, command(forget))["agent"], "2");
}

fn configure_service(s: &mut Store, role: &str) {
    let status = internal(s, delegation(json!({"action":"status"})));
    internal(
        s,
        delegation(json!({
            "action":"profile","role":role,"version":status["version"],
            "profile":{"harness":"codex","model":"sample"}
        })),
    );
}

fn service_runtime(s: &mut Store, id: &str) -> Value {
    let list = internal(
        s,
        delegation(json!({"action":"people.list","q":format!("#{id}")})),
    );
    let who = &list["items"][0];
    let runtime = &who["appointments"][0]["runtime"];
    let page = internal(
        s,
        delegation(json!({"action":"people.workspace","agent_id":id,"identity":who["identity"]})),
    );
    assert_eq!(page["appointments"][0]["runtime"], *runtime);
    assert_eq!(runtime["model"], "sample");
    runtime.clone()
}

fn pending_report(s: &mut Store, role: &str, session: &str) -> W {
    let version = internal(s, delegation(json!({"action":"status"})))["version"].as_i64();
    let launch = internal(
        s,
        W::RoleLaunch {
            project: None,
            owner: role.into(),
            version,
        },
    );
    assert_eq!(launch["model"], "sample");
    W::RoleObserved {
        project: None,
        owner: role.into(),
        version,
        appointment: launch.get("appointment").cloned(),
        session: session.into(),
        report: Default::default(),
    }
}

#[test]
fn service_observations_are_local_to_one_manager_appointment() {
    let f = Fixture::new();
    let mut s = f.open();
    advisors(&mut s);
    configure_service(&mut s, "manager");
    appoint(&mut s, "4", 0);
    let first = pending_report(&mut s, "manager", "first");
    internal(&mut s, first);
    f.db()
        .execute(
            "UPDATE role_observations SET body=json_set(body,'$.actual','sample')
             WHERE scope='' AND owner='manager'",
            [],
        )
        .unwrap();
    let available = |s: &mut Store, id: &str| {
        let people = crate::availability::people(s);
        crate::availability::person(&people, id)["appointments"][0]["runtime"]["actual"].clone()
    };
    assert_eq!(service_runtime(&mut s, "4")["actual"], "sample");
    assert_eq!(available(&mut s, "4"), "sample");
    appoint(&mut s, "5", 1);
    assert!(service_runtime(&mut s, "5")["observed_ms"].is_null());
    assert!(available(&mut s, "5").is_null());
    let second = pending_report(&mut s, "manager", "second");
    internal(&mut s, second);
    appoint(&mut s, "5", 2);
    assert!(service_runtime(&mut s, "5")["observed_ms"].is_null());
}

#[test]
fn service_observations_reject_a_late_report_even_when_the_manager_is_reappointed() {
    let f = Fixture::new();
    let mut s = f.open();
    advisors(&mut s);
    configure_service(&mut s, "manager");
    appoint(&mut s, "4", 0);
    let late = pending_report(&mut s, "manager", "late");
    appoint(&mut s, "4", 1);
    let fresh = pending_report(&mut s, "manager", "fresh");
    internal(&mut s, fresh);
    reject(&mut s, late, "stale_role_session");
    let roles = internal(&mut s, role_models(json!({"action":"service.list"})));
    assert_eq!(roles["runtime_observations"]["manager"]["run"], "fresh");
}

#[test]
fn service_observations_without_an_appointment_do_not_identify_a_person() {
    let f = Fixture::new();
    let mut s = f.open();
    advisors(&mut s);
    appoint(&mut s, "4", 0);
    let status = internal(&mut s, delegation(json!({"action":"status"})));
    for (role, id) in [
        ("manager", "4"),
        ("secretary", status["agent_id"].as_str().unwrap()),
    ] {
        configure_service(&mut s, role);
        let legacy =
            json!({"harness":"codex","requested":"sample","actual":"legacy","observed_ms":1});
        f.db()
            .execute(
                "INSERT INTO role_observations VALUES('',?,?)",
                params![role, legacy.to_string()],
            )
            .unwrap();
        let mut unbound = pending_report(&mut s, role, "unbound");
        if let W::RoleObserved { appointment, .. } = &mut unbound {
            *appointment = None;
        }
        reject(&mut s, unbound, "stale_role_session");
        assert!(service_runtime(&mut s, id)["actual"].is_null());
        let people = crate::availability::people(&mut s);
        let current = crate::availability::person(&people, id);
        assert!(current["appointments"][0]["runtime"]["actual"].is_null());
    }
}

#[test]
fn service_observations_reject_expired_and_dismissed_manager_sessions() {
    let f = Fixture::new();
    let mut s = f.open();
    advisors(&mut s);
    configure_service(&mut s, "manager");
    appoint(&mut s, "4", 0);
    let expired = pending_report(&mut s, "manager", "expired");
    f.db()
        .execute(
            "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',1)",
            [],
        )
        .unwrap();
    reject(&mut s, expired, "stale_role_session");
    appoint(&mut s, "4", 1);
    let dismissed = pending_report(&mut s, "manager", "dismissed");
    internal(&mut s, direct(json!({"action":"dismiss","epoch":2})));
    reject(&mut s, dismissed, "stale_role_session");
    let roles = internal(&mut s, role_models(json!({"action":"service.list"})));
    assert_eq!(roles["seats"]["manager"]["model"], "sample");
    assert_eq!(roles["preferences"]["manager"]["codex"]["model"], "sample");
    assert!(roles["runtime_observations"]["manager"].is_null());
}

#[test]
fn service_observations_survive_renaming_but_not_a_change_of_secretary_identity() {
    let f = Fixture::new();
    let mut s = f.open();
    configure_service(&mut s, "secretary");
    let status = internal(&mut s, delegation(json!({"action":"status"})));
    let id = status["agent_id"].as_str().unwrap();
    let first = pending_report(&mut s, "secretary", "first");
    internal(&mut s, first);
    drop(s);
    f.db()
        .execute(
            "UPDATE person_profiles SET display_name='Renamed' WHERE agent=?",
            [id],
        )
        .unwrap();
    let mut s = f.open();
    assert!(service_runtime(&mut s, id)["observed_ms"].is_i64());
    let roles = internal(&mut s, role_models(json!({"action":"service.list"})));
    let report = &roles["runtime_observations"]["secretary"];
    assert_eq!(report["run"], "first");
    assert!(report.get("appointment").is_none());
    let late = pending_report(&mut s, "secretary", "late");
    f.db()
        .execute(
            "UPDATE person_profiles SET identity='replacement' WHERE agent=?",
            [id],
        )
        .unwrap();
    reject(&mut s, late, "stale_role_session");
    assert!(service_runtime(&mut s, id)["observed_ms"].is_null());
}
