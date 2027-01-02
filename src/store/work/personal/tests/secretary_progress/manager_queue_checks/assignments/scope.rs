//! Exercise policy writes through the same settings path as the local client.
use super::*;

fn version(s: &mut Store) -> i64 {
    s.secretary(&json!({"action":"status"})).unwrap().value["version"]
        .as_i64()
        .unwrap()
}

pub(super) fn access(s: &mut Store, project: &str, enabled: bool) {
    let instance = knowledge::uid(&s.db, project).unwrap();
    let revision = version(s);
    s.secretary(
        &json!({"action":"access","project":project,"instance":instance,
        "enabled":enabled,"version":revision}),
    )
    .unwrap();
    assert_eq!(version(s), revision + 1);
}

fn model(s: &mut Store, name: &str) {
    let revision = version(s);
    s.secretary(&json!({"action":"profile","role":"manager","profile":{
        "harness":"pi","model":name},"version":revision}))
        .unwrap();
}

fn send(s: &mut Store, ticket: &Value, service: &Value) -> Result<Value> {
    Ok(s.secretary(&json!({"action":"manager.queue","phase":"send",
        "ticket":ticket,"service_version":service}))?
        .value)
}

fn reserved() -> (Store, Value) {
    let mut s = appointment_store();
    s.execute_control(ControlCommand::CreateProject {
        name: "epsilon".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    model(&mut s, "fixture/lead");
    s.director(
        &json!({"action":"appoint","agent":"8921","scope":"organization","epoch":0,"level":2}),
        None,
        None,
    )
    .unwrap();
    access(&mut s, "delta", true);
    let t = begin_turn(&mut s);
    let a = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    assert_eq!(pending[0]["operation_id"], a["operation_id"]);
    (s, pending[0].clone())
}

#[test]
fn assignment_scoped_authority_preserves_an_unrelated_reservation() {
    let (mut s, pending) = reserved();
    let before = phase(&mut s, "inspect", &pending).unwrap();
    let ticket = &before["ticket"];
    assert_eq!(ticket["version"], version(&mut s));
    access(&mut s, "epsilon", true);
    let after = phase(&mut s, "inspect", &pending).unwrap();
    assert_eq!(after["ticket"], *ticket, "{after}");
    assert_eq!(after["service_version"], version(&mut s));
    assert!(send(&mut s, ticket, &before["service_version"]).is_err());
    let mut changed = ticket.clone();
    changed["version"] = after["service_version"].clone();
    assert!(send(&mut s, &changed, &after["service_version"]).is_err());
    assert_eq!(
        send(&mut s, ticket, &after["service_version"]).unwrap()["sent"],
        true
    );
    access(&mut s, "epsilon", false);
    let live = phase(&mut s, "live", ticket).unwrap();
    assert_eq!(live["valid"], true);
    assert_eq!(live["service_version"], version(&mut s));
    tool(&mut s, ticket, "manager_submit", &submit(ticket)).unwrap();
    access(&mut s, "epsilon", true);
    let done = phase(&mut s, "finish", ticket).unwrap();
    assert!(done["update"]["goal"].is_string(), "{done}");
    assert_eq!(phase(&mut s, "finish", ticket).unwrap()["replay"], true);
    assert_eq!(orders(&s), 1);
    verify(&s);
}

#[test]
fn assignment_scoped_authority_checks_the_running_seat_in_the_ticket_transaction() {
    for revoke in [false, true] {
        let (mut s, pending) = reserved();
        let info = phase(&mut s, "inspect", &pending).unwrap();
        let ticket = &info["ticket"];
        let revision = version(&mut s);
        let launched = roles::launch(&s.db, None, "manager", Some(revision))
            .unwrap()
            .value;
        phase(&mut s, "send", ticket).unwrap();
        let live = phase(&mut s, "live", ticket).unwrap();
        // A different project changes after live. The old two-call
        // heartbeat would expire the host even though its seat is unchanged.
        access(&mut s, "epsilon", true);
        assert!(roles::launch(&s.db, None, "manager", Some(revision)).is_err());
        assert_eq!(live["seat"], launched);
        assert_eq!(phase(&mut s, "live", ticket).unwrap()["seat"], launched);
        if revoke {
            access(&mut s, "delta", false);
            access(&mut s, "delta", true);
        } else {
            model(&mut s, "fixture/other");
            model(&mut s, "fixture/lead");
        }
        assert!(phase(&mut s, "live", ticket).is_err());
        // A reply already in flight can be recorded for reconciliation,
        // but it must not issue a root order under the replacement grant.
        tool(&mut s, ticket, "manager_submit", &submit(ticket)).unwrap();
        let done = phase(&mut s, "finish", ticket).unwrap();
        assert!(!done["update"]["goal"].is_string(), "{done}");
        assert_eq!(orders(&s), 0);
        verify(&s);
    }
}

#[test]
fn assignment_scoped_authority_rejects_regrants_and_model_replacements() {
    for project in [true, false] {
        let (mut s, pending) = reserved();
        let info = phase(&mut s, "inspect", &pending).unwrap();
        let ticket = &info["ticket"];
        assert!(ticket["operation_id"].is_string(), "{info}");
        if project {
            access(&mut s, "delta", false);
            access(&mut s, "delta", true);
        } else {
            model(&mut s, "fixture/other");
            model(&mut s, "fixture/lead");
        }
        access(&mut s, "epsilon", true);
        let current = json!(version(&mut s));
        assert!(send(&mut s, ticket, &current).is_err());
        assert_eq!(orders(&s), 0);
        verify(&s);
    }
}

#[test]
fn assignment_scoped_authority_rechecks_the_grant_at_approval() {
    for revoke in [false, true] {
        let (mut s, pending) = reserved();
        let info = phase(&mut s, "inspect", &pending).unwrap();
        let ticket = &info["ticket"];
        phase(&mut s, "send", ticket).unwrap();
        let mut advice = submit(ticket);
        advice["recommendation"] = json!("needs_review");
        tool(&mut s, ticket, "manager_submit", &advice).unwrap();
        phase(&mut s, "finish", ticket).unwrap();
        let decision = approval(&review_card(&s));
        if revoke {
            access(&mut s, "delta", false);
            access(&mut s, "delta", true);
        }
        access(&mut s, "epsilon", true);
        if revoke {
            assert!(s.secretary(&decision).is_err());
            assert_eq!(orders(&s), 0);
        } else {
            s.secretary(&decision).unwrap();
            assert_eq!(s.secretary(&decision).unwrap().value["replay"], true);
            assert_eq!(orders(&s), 1);
        }
        verify(&s);
    }
}

#[test]
fn assignment_scoped_authority_never_backfills_missing_history() {
    for path in [
        "$.work_grants.projects.delta.assignment",
        "$.work_grants.version",
        "$.work_grants.projects.delta.create",
        "$.work_grants.manager",
    ] {
        let (mut s, pending) = reserved();
        // Simulate a writer with incomplete continuity metadata. The
        // original exact version must still work before the first change.
        s.db.execute(
            "UPDATE secretary_service SET bindings=json_remove(bindings,?) WHERE slot=1",
            [path],
        )
        .unwrap();
        let info = phase(&mut s, "inspect", &pending).unwrap();
        let ticket = &info["ticket"];
        assert!(ticket["operation_id"].is_string(), "{info}");
        access(&mut s, "epsilon", true);
        let current = json!(version(&mut s));
        assert!(send(&mut s, ticket, &current).is_err(), "{path}");
        assert_eq!(orders(&s), 0);
        verify(&s);
    }
}
