use super::*;

fn replace_member(s: &mut Store) {
    s.execute_control(ControlCommand::KillAgent {
        id: "2".into(),
        confirm_id: "2".into(),
    })
    .unwrap();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "2".into(),
        name: "Agent 2".into(),
        token_hash: sha256_hex("replacement"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
}

fn ready_child() -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let leader = internal(&mut s, W::Next);
    complete(
        &mut s,
        &leader,
        json!({"action":"wait","note":"review","actions":[
            {"action":"create","owner":"2","scope":"unit","outcome":"check","acceptance":"verified"},
            {"action":"create","owner":"2","scope":"old","outcome":"previous assignment","acceptance":"verified"}
        ]}),
    );
    let board = user(&mut s, "a", json!({"action":"list"}));
    let child = board["orders"][1]["id"].clone();
    write(
        &mut s,
        "a",
        json!({"action":"cancel","id":board["orders"][2]["id"]}),
    );
    write(
        &mut s,
        "a",
        json!({"action":"move","id":child,"position":1}),
    );
    (f, s, child)
}

#[test]
fn promotion_handover_lists_open_children_and_wakes_the_new_leader_without_self_assignment() {
    let (f, mut s, child) = ready_child();
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    let before = user(&mut s, "a", json!({"action":"list"}));
    let preview = user(
        &mut s,
        "a",
        json!({"action":"leader.preview","agent":"2",
        "expected_instance":before["instance"]}),
    );
    assert_eq!(preview["version"], before["version"]);
    assert_eq!(preview["handover"].as_array().unwrap().len(), 1);
    assert_eq!(preview["handover"][0]["id"], child);
    assert_eq!(preview["candidates"], json!(["1"]));
    let result = write(&mut s, "a", json!({"action":"leader","agent":"2"}));
    assert_eq!(result["handover"][0]["next_actor"], "2");
    write(&mut s, "a", json!({"action":"leave","agent":"1"}));
    drop(s);
    let mut s = f.open();
    let b = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(b["orders"][0]["blockers"], json!(["needs_reassignment"]));
    assert_eq!(b["orders"][0]["assignment_required"]["next_actor"], "0");
    assert_eq!(
        b["orders"][0]["assignment_required"]["action"],
        "add_member"
    );
    assert_eq!(b["orders"][1]["state"], "READY");
    assert!(internal(&mut s, W::Next).is_null());
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"3","harness":"codex"}),
    );
    write(&mut s, "a", json!({"action":"automatic","on":true}));
    let lead = internal(&mut s, W::Next);
    assert_eq!(lead["owner"], "2");
    assert_eq!(
        lead["board"]["orders"][0]["assignment_required"]["next_actor"],
        "2"
    );
    complete(
        &mut s,
        &lead,
        json!({"action":"wait","note":"review","actions":[
        {"action":"reassign","id":child,"owner":"3"}]}),
    );
    let worker = internal(&mut s, W::Next);
    assert_eq!(worker["order_id"], child);
    assert_eq!(worker["owner"], "3");
}

#[test]
fn promotion_handover_is_atomic_and_cannot_make_the_new_leader_review_own_work() {
    let (_f, mut s, child) = ready_child();
    let b = user(&mut s, "a", json!({"action":"list"}));
    let transfer = |owner: &str| {
        json!({"action":"leader","agent":"2","version":b["version"],
        "request_id":"promote","expected_instance":b["instance"],"transfers":[{"id":child,"owner":owner}]})
    };
    let bad = ControlCommand::Work(W::User {
        project: "a".into(),
        request: transfer("2"),
    });
    assert!(s.execute_control(bad).is_err());
    assert_eq!(user(&mut s, "a", json!({"action":"list"})), b);
    let got = user(&mut s, "a", transfer("1"));
    assert_eq!(got, user(&mut s, "a", transfer("1")));
    assert_eq!(got["handover"], json!([]));
    let next = internal(&mut s, W::Next);
    assert_eq!(next["order_id"], child);
    assert_eq!(next["owner"], "1");
    complete(
        &mut s,
        &next,
        json!({"action":"submit","evidence":"checks pass"}),
    );
    let result = write(&mut s, "a", json!({"action":"leader","agent":"1"}));
    assert_eq!(result["handover"][0]["action"], "user_review");
    let lead = internal(&mut s, W::Next);
    let review = complete(
        &mut s,
        &lead,
        json!({"action":"wait","note":"review","actions":[
        {"action":"accept","id":child,"note":"self review"}]}),
    );
    assert!(review["error"].is_string());
    assert_eq!(
        user(&mut s, "a", json!({"action":"list"}))["orders"][0]["state"],
        "SUBMITTED"
    );
    write(
        &mut s,
        "a",
        json!({"action":"accept","id":child,"note":"checked by user"}),
    );
}

#[test]
fn order_owner_captions_are_verified_per_order_for_the_admin_only() {
    let (f, mut s, child) = ready_child();
    let original = target(&mut s, "2");
    write(&mut s, "a", json!({"action":"leave","agent":"2"}));
    replace_member(&mut s);
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"2","harness":"codex"}),
    );
    let replacement = target(&mut s, "2");
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert!(board["display_names"]["2"].is_string());
    assert_eq!(board["orders"][0]["id"], child);
    assert_eq!(board["orders"][0]["owner_verified"], false);
    assert_eq!(board["orders"][1]["owner"], "1");
    assert_eq!(board["orders"][1]["owner_verified"], true);
    assert_eq!(board["orders"][2]["state"], "CANCELLED");
    assert_eq!(board["orders"][2]["owner_verified"], false);
    for person in [original, replacement] {
        assert!(!board["orders"]
            .to_string()
            .contains(person["identity"].as_str().unwrap()));
    }
    let pair = internal(
        &mut s,
        direct(json!({"action":"pair","project":"a","label":"desktop"})),
    );
    let inbox = internal(
        &mut s,
        W::Director {
            request: json!({"action":"inbox","project":"a"}),
            generated: None,
            device: Some(sha256_hex(pair["token"].as_str().unwrap())),
        },
    );
    assert_eq!(inbox["board"]["orders"][0]["id"], child);
    assert!(!inbox["board"].to_string().contains("owner_verified"));
    let report = internal(
        &mut s,
        delegation(
            json!({"action":"delegate","project":"a","request_id":"owner-report","expected_policy_version":0,"operation":{"kind":"query"}}),
        ),
    );
    assert_eq!(report["board"]["orders"][0]["id"], child);
    let saved: String = f
        .db()
        .query_row(
            "SELECT body FROM secretary_requests WHERE request_id='owner-report'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!saved.contains("owner_verified"));
    let leader = internal(&mut s, W::Next);
    assert_eq!(leader["owner"], "1");
    assert!(!leader["board"].to_string().contains("owner_verified"));
    complete(&mut s, &leader, json!({"action":"wait","note":"review"}));
    write(
        &mut s,
        "a",
        json!({"action":"reassign","id":child,"owner":"2"}),
    );
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["orders"][0]["owner_verified"], true);
    assert_eq!(board["orders"][2]["owner_verified"], false);
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order_id"], child);
    assert!(!job["board"].to_string().contains("owner_verified"));
    let body: String = f
        .db()
        .query_row(
            "SELECT body FROM work_boards WHERE project='a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!body.contains("owner_verified"));
}

#[test]
fn recycled_member_needs_reassignment_before_receiving_work_or_its_history() {
    let (_f, mut s, child) = ready_child();
    let original = target(&mut s, "2");
    write(&mut s, "a", json!({"action":"leave","agent":"2"}));
    replace_member(&mut s);
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"2","harness":"codex"}),
    );
    let new = target(&mut s, "2");
    assert_ne!(original["identity"], new["identity"]);
    assert_eq!(read(&mut s, new.clone())["counts"]["queued"], 0);
    let loads = availability::people(&mut s);
    assert_eq!(availability::person(&loads, "2")["queued"], 0);
    assert_eq!(availability::person(&loads, "2")["blocked"], 0);
    let board = user(&mut s, "a", json!({"action":"list"}));
    assert_eq!(board["orders"][0]["blockers"], json!(["invalid_owner"]));
    let parent = internal(&mut s, W::Next);
    assert_eq!(parent["owner"], "1");
    complete(&mut s, &parent, json!({"action":"wait","note":"review"}));
    assert!(internal(&mut s, W::Next).is_null());
    write(
        &mut s,
        "a",
        json!({"action":"reassign","id":child,"owner":"2"}),
    );
    assert_eq!(read(&mut s, new)["counts"]["queued"], 1);
    let job = internal(&mut s, W::Next);
    assert_eq!(job["order_id"], child);
    assert_eq!(job["board"]["orders"].as_array().unwrap().len(), 1);
    assert!(!job["board"].to_string().contains("previous assignment"));
}

#[test]
fn original_member_can_rejoin_and_claim_the_same_assignment() {
    let (_f, mut s, child) = ready_child();
    write(&mut s, "a", json!({"action":"leave","agent":"2"}));
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"2","harness":"codex"}),
    );
    let loads = availability::people(&mut s);
    assert_eq!(availability::person(&loads, "2")["queued"], 1);
    assert_eq!(internal(&mut s, W::Next)["order_id"], child);
}

#[test]
fn unproven_legacy_work_requires_reassignment() {
    let (f, mut s, child) = ready_child();
    f.db()
        .execute(
            "UPDATE work_boards SET body=json_remove(body,'$.assignments') WHERE project='a'",
            [],
        )
        .unwrap();
    let parent = internal(&mut s, W::Next);
    assert_eq!(parent["owner"], "1");
    complete(&mut s, &parent, json!({"action":"wait","note":"review"}));
    assert!(internal(&mut s, W::Next).is_null());
    write(
        &mut s,
        "a",
        json!({"action":"reassign","id":child,"owner":"2"}),
    );
    assert_eq!(internal(&mut s, W::Next)["order_id"], child);
}

#[test]
fn replacement_resident_cannot_read_or_finish_predecessors_running_order() {
    let f = Fixture::new();
    let mut s = f.open();
    let id = write(&mut s, "demo", goal())["id"].clone();
    let work = |request: Value| json!({"op":"project_plan","action":"work","request":request});
    let child = s
        .execute(
            "1",
            &work(json!({"action":"create","version":1,"request_id":"child",
        "parent":id,"owner":"2","scope":"unit","outcome":"private work","acceptance":"passes"})),
        )
        .unwrap()
        .0["id"]
        .clone();
    let start = work(json!({"action":"start","version":2,"request_id":"start","id":child}));
    let receipt = s.execute("2", &start).unwrap().0;
    assert_eq!(s.execute("2", &start).unwrap().0, receipt);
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
    replace_member(&mut s);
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
    let board = s.execute("2", &work(json!({"action":"list"}))).unwrap().0;
    assert_eq!(board["orders"], json!([]));
    assert!(s.execute("2", &start).is_err());
    let submit = work(
        json!({"action":"submit","version":board["version"],"request_id":"submit",
        "id":child,"evidence":"not my work"}),
    );
    assert!(s.execute("2", &submit).is_err());
    assert_eq!(
        user(&mut s, "demo", json!({"action":"list"}))["orders"][1]["state"],
        "RUNNING"
    );
    let reassigned = write(
        &mut s,
        "demo",
        json!({"action":"reassign","id":child,"owner":"2"}),
    );
    // Ownership changed even though the agent number is the same.
    let stale = s.execute("2", &start).map(|out| out.0);
    let board = s.execute("2", &work(json!({"action":"list"}))).unwrap().0;
    assert_eq!(board["version"], reassigned["version"]);
    assert_eq!(board["orders"][0]["id"], child);
    assert_eq!(board["orders"][0]["state"], "READY");
    assert!(
        stale.is_err(),
        "old start returned {stale:?} while the order was READY"
    );
    let resume = work(
        json!({"action":"start","version":reassigned["version"],"request_id":"new-start","id":child}),
    );
    let fresh = s.execute("2", &resume).unwrap().0;
    assert_ne!(fresh, receipt);
    assert_eq!(s.execute("2", &resume).unwrap().0, fresh);
    let board = s.execute("2", &work(json!({"action":"list"}))).unwrap().0;
    assert_eq!(board["version"], fresh["version"]);
    assert_eq!(board["orders"][0]["state"], "RUNNING");
}

#[test]
fn legacy_resident_receipts_stay_in_history_without_confirming_an_unverified_replay() {
    let f = Fixture::new();
    let mut s = f.open();
    let mut root = goal();
    root["version"] = json!(0);
    root["request_id"] = json!("root");
    let admin = user(&mut s, "demo", root.clone());
    let child = json!({"op":"project_plan","action":"work","request":{
        "action":"create","version":admin["version"],"request_id":"child","parent":admin["id"],
        "owner":"2","scope":"unit","outcome":"child","acceptance":"verified"}});
    let receipt = s.execute("1", &child).unwrap().0;
    drop(s);
    let mut s = f.open();
    assert_eq!(s.execute("1", &child).unwrap().0, receipt);
    let board = user(&mut s, "demo", json!({"action":"list"}));
    let history = user(&mut s, "demo", json!({"action":"history"}));
    assert_eq!(history["events"][1]["request"], child["request"]);
    assert_eq!(history["events"][1]["response"], receipt);

    // A pre-upgrade entry has only the reusable actor number.
    f.db()
        .execute(
            "DELETE FROM person_signatures WHERE kind LIKE 'work-receipt:%'",
            [],
        )
        .unwrap();
    assert!(s.execute("1", &child).is_err());
    assert_eq!(user(&mut s, "demo", root), admin);
    assert_eq!(user(&mut s, "demo", json!({"action":"history"})), history);
    assert_eq!(user(&mut s, "demo", json!({"action":"list"})), board);
}
