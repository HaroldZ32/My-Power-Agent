use super::*;
fn setup() -> (Fixture, Store, Value) {
    setup_with_policy(false)
}

fn setup_with_policy(bound: bool) -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    if bound {
        grant_project_scope(&f);
    }
    let mut g = goal();
    g["write_paths"] = json!(["src"]);
    let root = write(&mut s, "a", g);
    let job = internal(&mut s, W::Next);
    let created = complete(
        &mut s,
        &job,
        json!({"action":"wait","note":"inspect first","actions":[
        {"action":"create","owner":"2","scope":"parser","outcome":"fix","acceptance":"test"}]}),
    );
    assert_eq!(created["state"], "WAITING");
    (f, s, root["id"].clone())
}
fn ask(s: &mut Store, paths: Value) -> (Value, Value) {
    let job = internal(s, W::Next);
    assert_eq!(job["owner"], "2");
    assert!(job["order"]["write_paths"].is_null());
    let result = complete(
        s,
        &job,
        json!({"action":"scope.request","write_paths":paths,"reason":"fix needs code","checkpoint":"read existing tests"}),
    );
    assert_eq!(result["state"], "WAITING", "{result}");
    let board = user(s, "a", json!({"action":"list"}));
    let child = &board["orders"][1];
    let request = &child["scope_request"];
    assert_eq!(request["owner"], "2");
    assert_eq!(request["version"], child["version"]);
    let answer = json!({"action":"scope.decide","id":child["id"],"scope_id":request["scope_id"],
        "approve":true,"note":"approved","expected_instance":board["instance"],"request_id":"scope-1","version":board["version"]});
    (board, answer)
}
fn decide(s: &mut Store, request: Value) -> Result<Value, String> {
    s.execute_control(ControlCommand::Work(W::User {
        project: "a".into(),
        request,
    }))
    .map(|o| o.value)
    .map_err(|e| e.code().into())
}

#[test]
fn meeting_hold_keeps_an_inflight_members_scope_request_pending() {
    let (_f, mut s, root) = setup();
    let run = internal(&mut s, W::Next);
    assert_eq!(run["owner"], "2");
    let board = user(&mut s, "a", json!({"action":"list"}));
    let mut spec = json!({"action":"meeting.preview","expected_instance":board["instance"],
        "goal":root,"affected":[run["order_id"]],"topic":"Parser","question":"Which format?",
        "impact":"Changes validation","options":["JSON","CSV"]});
    let preview = user(&mut s, "a", spec.clone());
    spec["action"] = json!("meeting.open");
    spec["preview"] = preview["preview"].clone();
    let meeting = write(&mut s, "a", spec);
    let result = complete(
        &mut s,
        &run,
        json!({"action":"scope.request","write_paths":["src/parser"],"reason":"fix needs code"}),
    );
    assert_eq!(result["state"], "WAITING", "{result}");
    let board = user(&mut s, "a", json!({"action":"list"}));
    let child = &board["orders"][1];
    assert_eq!(child["meeting_waits"], json!([meeting["meeting_id"]]));
    assert_eq!(child["scope_request"]["status"], "pending");
    assert_eq!(child["scope_request"]["run"], run["run"]);
    assert!(child["write_paths"].is_null());
}

fn approved_child() -> (Fixture, Store, Value) {
    let (f, mut s, _) = setup();
    let (board, mut answer) = ask(&mut s, json!(["src/parser"]));
    assert_eq!(board["orders"][1]["scope_request"]["requires_user"], false);
    drop(s);
    let mut s = f.open();
    let review = internal(&mut s, W::Next);
    assert_eq!(review["owner"], "1");
    answer.as_object_mut().unwrap().remove("request_id");
    let done = complete(
        &mut s,
        &review,
        json!({"action":"wait","note":"continue","actions":[answer]}),
    );
    assert_eq!(done["state"], "WAITING", "{done}");
    (f, s, answer["id"].clone())
}

#[test]
fn scope_request_resumes_only_that_child_and_only_within_the_ceiling() {
    let (_f, mut s, id) = approved_child();
    let resumed = internal(&mut s, W::Next);
    assert_eq!(resumed["order"]["write_paths"], json!(["src/parser"]));
    assert_eq!(resumed["order_id"], id);
    assert_eq!(resumed["order"]["scope_request"]["resumed"], resumed["run"]);
    assert_eq!(
        user(&mut s, "a", json!({"action":"list"}))["orders"][0]["write_paths"],
        json!(["src"])
    );
}

#[test]
fn v25_dispatch_inventory_rechecks_approved_scope_after_rejoin() {
    use super::projects::verification_inventory::offline_inventory;

    let (f, mut s, id) = approved_child();
    // Leaving wakes the parent. Keep the child first so the next claim
    // rechecks the approval against the member's new appointment.
    write(&mut s, "a", json!({"action":"move","id":id,"position":1}));
    assert_eq!(offline_inventory(&f, "a")["continue"][0]["id"], id);
    write(&mut s, "a", json!({"action":"leave","agent":"2"}));
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"2","harness":"codex"}),
    );
    let board = user(&mut s, "a", json!({"action":"list"}));
    let child = &board["orders"][0];
    assert_eq!(child["id"], id);
    assert_eq!(child["owner_verified"], true);
    assert_eq!(child["scope_request"]["status"], "approved");
    assert!(child["scope_request"]["resumed"].is_null());

    let inventory = offline_inventory(&f, "a");
    assert_eq!(internal(&mut s, W::Next)["stale"], true);
    let board = user(&mut s, "a", json!({"action":"list"}));
    let child = &board["orders"][0];
    assert_eq!(child["state"], "WAITING");
    assert_eq!(child["scope_request"]["status"], "stale");
    assert!(child["write_paths"].is_null());
    assert_eq!(child["note"], "scope_baseline_changed");
    assert_eq!(internal(&mut s, W::Next)["order_id"], child["parent"]);

    assert_eq!(inventory["held"][0]["id"], id, "{inventory}");
    assert_eq!(inventory["held"][0]["reason"], child["note"]);
    assert_eq!(inventory["continue"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["continue"][0]["id"], child["parent"]);
}

#[test]
fn scope_request_outside_ceiling_needs_explicit_human_expansion_and_replays_once() {
    let (_f, mut s, _) = setup();
    let (board, mut answer) = ask(&mut s, json!(["."]));
    assert_eq!(board["orders"][1]["scope_request"]["requires_user"], true);
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(
        decide(&mut s, answer.clone()).unwrap_err(),
        "scope_requires_goal_approval"
    );
    answer["extend_goal"] = json!(true);
    let mut stale = answer.clone();
    stale["scope_id"] = json!("not-this-request");
    assert_eq!(decide(&mut s, stale).unwrap_err(), "stale_scope_request");
    let done = decide(&mut s, answer.clone()).unwrap();
    assert_eq!(done, decide(&mut s, answer).unwrap());
    assert_eq!(
        internal(&mut s, W::Next)["order"]["write_paths"],
        json!(["."])
    );
}

#[test]
fn scope_request_decline_preserves_read_only_and_cannot_be_reused_after_revision() {
    let (_f, mut s, _) = setup();
    let (_, mut answer) = ask(&mut s, json!(["tests"]));
    answer["approve"] = json!(false);
    answer["note"] = json!("only diagnose");
    let result = decide(&mut s, answer.clone()).unwrap();
    assert_eq!(result["approved"], false);
    assert_eq!(result["write_paths"], json!([]));
    answer["request_id"] = json!("late");
    answer["version"] = result["version"].clone();
    answer["approve"] = json!(true);
    assert_eq!(decide(&mut s, answer).unwrap_err(), "stale_scope_request");
    let resumed = internal(&mut s, W::Next);
    assert_eq!(resumed["order"]["note"], "only diagnose");
    assert!(resumed["order"]["write_paths"].is_null());
}

#[test]
fn v10_releasing_a_project_pause_does_not_expand_the_requested_scope() {
    let (_f, mut s, _) = setup();
    let (board, mut answer) = ask(&mut s, json!(["tests"]));
    assert_eq!(board["orders"][1]["scope_request"]["requires_user"], true);
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    answer["version"] = user(&mut s, "a", json!({"action":"list"}))["version"].clone();
    answer["extend_goal"] = json!(true);
    decide(&mut s, answer).unwrap();
    assert!(internal(&mut s, W::Next).is_null());
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order"]["write_paths"], json!(["tests"]));
}

fn grant_project_scope(f: &Fixture) {
    f.db()
        .execute(
            "UPDATE secretary_service SET policy=json_set(policy,'$.snapshots.a',json(?))",
            [json!({"digest":"scope","write_paths":["src"]}).to_string()],
        )
        .unwrap();
}

#[test]
fn v10_revoking_project_scope_fences_a_child_granted_writes_after_inspection() {
    let (f, mut s, _) = setup_with_policy(true);
    let (_, mut approval) = ask(&mut s, json!(["src/parser"]));
    let review = internal(&mut s, W::Next);
    assert_eq!(review["owner"], "1");
    approval.as_object_mut().unwrap().remove("request_id");
    let result = complete(
        &mut s,
        &review,
        json!({"action":"wait","note":"continue","actions":[approval]}),
    );
    assert_eq!(result["state"], "WAITING");
    let revoke = || {
        f.db()
            .execute(
                "UPDATE secretary_service SET policy=json_remove(policy,'$.snapshots.a')",
                [],
            )
            .unwrap();
    };
    revoke();
    assert!(internal(&mut s, W::Next).is_null());
    let blocked = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(
        blocked["orders"][1]["dispatch_blocker"],
        "write_permission_changed"
    );

    grant_project_scope(&f);
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order_id"], approval["id"]);
    assert_eq!(job["order"]["write_paths"], json!(["src/parser"]));
    let active = || W::Active {
        run: job["run"].as_str().unwrap().into(),
    };
    assert_eq!(internal(&mut s, active()), true);
    revoke();
    assert_eq!(internal(&mut s, active()), false);
    let late = complete(
        &mut s,
        &job,
        json!({"action":"submit","evidence":"old scope"}),
    );
    assert_eq!(late["state"], "FAILED");
    assert_eq!(late["error"], "write_permission_changed");
}
