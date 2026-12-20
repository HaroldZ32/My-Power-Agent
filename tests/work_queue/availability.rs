use super::*;

pub(super) fn people(s: &mut Store) -> Value {
    s.execute_control(ControlCommand::People(json!({"action":"availability"})))
        .unwrap()
        .value
}

pub(super) fn person<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

#[test]
fn availability_is_one_observation_of_all_roles_and_unfinished_work() {
    let f = Fixture::new();
    let mut s = f.open();
    let screen = people(&mut s);
    assert_eq!(person(&screen, "1")["reason"], "resident_assignment");
    assert_eq!(person(&screen, "1")["availability"], "ineligible");
    assert!(screen["observed_ms"].is_i64());
    assert!(screen["people"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["role"] == "secretary" && p["eligible"] == false));
    f.db().execute("DELETE FROM project_members", []).unwrap();
    for p in ["a", "b"] {
        automatic(&mut s, p);
    }
    let screen = people(&mut s);
    assert_eq!(person(&screen, "1")["availability"], "shareable");
    assert_eq!(
        person(&screen, "2")["appointments"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(person(&screen, "3")["availability"], "idle");
    assert_eq!(person(&screen, "3")["model_state"], "unconfigured");
    assert_eq!(screen["observation"], people(&mut s)["observation"]);
    for p in ["a", "b"] {
        write(&mut s, p, goal());
    }
    let scheduled = people(&mut s);
    assert_ne!(scheduled["observation"], screen["observation"]);
    assert_eq!(person(&scheduled, "1")["availability"], "scheduled");
    assert_eq!(person(&scheduled, "1")["queued"], 2);
    let job = internal(&mut s, W::Next);
    let running = people(&mut s);
    assert_eq!(person(&running, "1")["availability"], "running");
    assert_eq!(person(&running, "1")["active"], 1);
    assert_eq!(person(&running, "1")["queued"], 1);
    assert_eq!(person(&running, "1")["active_kind"], "work");
    assert!(internal(&mut s, W::Next).is_null());
    let run = job["run"].as_str().unwrap().to_owned();
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"wait","note":"private question"}),
        },
    );
    let staged = people(&mut s);
    assert_eq!(person(&staged, "1")["finishing"], true);
    assert_ne!(running["observation"], staged["observation"]);
    internal(&mut s, W::Finish { run });
    let pending = people(&mut s);
    assert_eq!(person(&pending, "1")["waiting"], 1);
    assert_eq!(person(&pending, "1")["active"], 0);
    assert!(!pending.to_string().contains("private question"));
    internal(
        &mut s,
        direct(
            json!({"action":"appoint","agent":"3","projects":["a"],"epoch":0,"level":1,"expires_ms":4102444800000i64}),
        ),
    );
    assert_eq!(
        person(&people(&mut s), "3")["reason"],
        "manager_appointment"
    );
}

#[test]
fn availability_join_rechecks_other_projects_before_changing_the_board() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    s.execute_control(ControlCommand::CreateProject {
        name: "new".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    write(&mut s, "new", json!({"action":"enable"}));
    let board = user(&mut s, "new", json!({"action":"list"}));
    let query = json!({"action":"availability","project":"new","expected_instance":board["instance"],"role":"member","harness":"codex"});
    let load = |s: &mut Store| {
        s.execute_control(ControlCommand::People(query.clone()))
            .unwrap()
            .value
    };
    let current = load(&mut s);
    let review = &person(&current, "1")["review"];
    assert!(review["observation"].is_string());
    let mut req = json!({"action":"join","harness":"codex","agent":"1","role":"member","person_review":review,"request_id":"once","version":board["version"],"expected_instance":board["instance"]});
    write(&mut s, "a", goal());
    internal(&mut s, W::Next);
    let rejected = s.execute_control(ControlCommand::Work(W::User {
        project: "new".into(),
        request: req.clone(),
    }));
    assert!(matches!(rejected,Err(e) if e.to_string().contains("person_changed")));
    assert_eq!(
        user(&mut s, "new", json!({"action":"list"}))["version"],
        board["version"]
    );
    req["person_review"] = person(&load(&mut s), "1")["review"].clone();
    let saved = user(&mut s, "new", req.clone());
    assert_eq!(user(&mut s, "new", req), saved);
}

#[test]
fn availability_separates_host_requirements_from_workload_and_rejects_stale_queries() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let query = json!({"action":"availability","harness":"pi"});
    let unavailable = s
        .execute_control(ControlCommand::CheckedAvailability {
            request: query.clone(),
            installed: vec!["codex"],
        })
        .unwrap()
        .value;
    assert_eq!(unavailable["candidates"], json!([]));
    assert_eq!(person(&unavailable, "3")["reason"], "host_unavailable");
    assert_eq!(person(&unavailable, "3")["model_state"], "unconfigured");
    let offered = s
        .execute_control(ControlCommand::CheckedAvailability {
            request: query,
            installed: vec!["codex", "pi"],
        })
        .unwrap()
        .value;
    assert_eq!(offered["candidates"], json!(["1", "2", "3"]));
    assert_eq!(offered["requirement"]["model_state"], "host_default");
    let target = s
        .execute_control(ControlCommand::People(
            json!({"action":"availability","project":"a","role":"member"}),
        ))
        .unwrap()
        .value;
    assert_eq!(target["candidates"], json!(["3"]));
    assert_eq!(person(&target, "1")["reason"], "already_on_team");
    assert!(s
        .execute_control(ControlCommand::People(
            json!({"action":"availability","project":"a","expected_instance":"old"})
        ))
        .is_err());
    write(&mut s, "a", goal());
    assert!(s.execute_control(ControlCommand::People(json!({"action":"availability","project":"a","expected_observation":target["observation"]}))).is_err());
}

#[test]
fn availability_counts_runnable_resident_work() {
    let f = Fixture::new();
    let mut s = f.open();
    write(&mut s, "demo", goal());
    // A resident appointment can postdate the last saved work board.
    f.db()
        .execute(
            "UPDATE work_boards SET body=json_set(body,'$.seats',json('{}')) WHERE project='demo'",
            [],
        )
        .unwrap();
    let screen = people(&mut s);
    assert_eq!(person(&screen, "1")["queued"], 1);
    assert_eq!(person(&screen, "1")["blocked"], 0);
}
