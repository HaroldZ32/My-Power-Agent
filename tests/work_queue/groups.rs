use super::*;

fn call(s: &mut Store, request: Value) -> Value {
    internal(s, delegation(request))
}

fn denied(s: &mut Store, request: Value) {
    assert!(s
        .execute_control(ControlCommand::Work(delegation(request)))
        .is_err());
}

fn scope(s: &mut Store, p: &str) -> Value {
    let board = user(s, p, json!({"action":"list"}));
    json!({"project":p,"instance":board["instance"]})
}

fn groups(s: &mut Store, p: &Value) -> Value {
    let mut q = p.clone();
    q["action"] = json!("groups.list");
    let response = s
        .execute_control(ControlCommand::Work(delegation(q)))
        .unwrap();
    assert!(response.events.is_empty() && response.wake.is_none());
    response.value
}

fn member(list: &Value, id: &str) -> Value {
    let m = list["roster"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["agent_id"] == id)
        .unwrap();
    json!({"agent_id":id,"identity":m["identity"],"appointment":m["appointment"]})
}

fn detail(s: &mut Store, p: &Value, id: &Value) -> Value {
    let mut q = p.clone();
    q["action"] = json!("groups.detail");
    q["group_id"] = id.clone();
    call(s, q)
}

fn preview(s: &mut Store, p: &Value, plan: Value) -> Value {
    let mut q = p.clone();
    q["action"] = json!("groups.preview");
    q["version"] = groups(s, p)["version"].clone();
    q["plan"] = plan;
    let preview = s
        .execute_control(ControlCommand::Work(delegation(q.clone())))
        .unwrap();
    assert!(preview.wake.is_none() && preview.events.is_empty());
    assert!(preview.value["review_id"].is_string());
    q["action"] = json!("groups.apply");
    q["review_id"] = preview.value["review_id"].clone();
    q["request_id"] = json!(mint_random_hex(10).unwrap());
    q
}

fn apply(s: &mut Store, p: &Value, plan: Value) -> Value {
    let q = preview(s, p, plan);
    let out = s
        .execute_control(ControlCommand::Work(delegation(q.clone())))
        .unwrap();
    assert_eq!(out.events.len(), 1);
    let replay = s
        .execute_control(ControlCommand::Work(delegation(q.clone())))
        .unwrap();
    assert!(replay.events.is_empty() && replay.wake.is_none());
    assert_eq!(replay.value, out.value);
    let mut receipt = p.clone();
    receipt["action"] = json!("groups.receipt");
    receipt["request_id"] = q["request_id"].clone();
    assert_eq!(call(s, receipt), out.value);
    out.value
}

#[test]
fn independent_named_groups_check_reviews_and_hold_no_project_authority() {
    let f = Fixture::new();
    let mut s = f.open();
    let project = scope(&mut s, "demo");
    let initial = groups(&mut s, &project);
    assert_eq!(initial["groups"], json!([]));
    let worker = member(&initial, "2");
    let create = json!({"kind":"create","name":"QA","members":[worker],"contact":"2"});
    let stale = preview(&mut s, &project, create.clone());
    assert_eq!(initial["version"], groups(&mut s, &project)["version"]);
    let one = apply(&mut s, &project, create.clone());
    denied(&mut s, stale);
    let two = apply(&mut s, &project, create.clone());
    assert_ne!(one["group_id"], two["group_id"]);
    let mut mismatch = preview(&mut s, &project, create);
    mismatch["request_id"] = one["request_id"].clone();
    denied(&mut s, mismatch);
    let mut forged = preview(
        &mut s,
        &project,
        json!({"kind":"rename","group_id":one["group_id"],"name":"Browser"}),
    );
    forged["plan"]["name"] = json!("changed");
    denied(&mut s, forged);
    let renamed = apply(
        &mut s,
        &project,
        json!({"kind":"rename","group_id":one["group_id"],"name":"Mobile"}),
    );
    assert_eq!(renamed["group_id"], one["group_id"]);
    let active = groups(&mut f.open(), &project);
    assert_eq!(active["groups"].as_array().unwrap().len(), 2);
    assert_eq!(active["groups"][0]["contact"], "2");
    let mut bad = project.clone();
    bad["action"] = json!("groups.preview");
    bad["version"] = active["version"].clone();
    bad["plan"] =
        json!({"kind":"members","group_id":one["group_id"],"members":[worker],"contact":"1"});
    denied(&mut s, bad.clone());
    bad["plan"]["contact"] = json!("2");
    bad["plan"]["members"][0]["identity"] = json!("reused");
    denied(&mut s, bad);
    let root = write(&mut s, "demo", goal());
    let request = json!({"op":"project_plan","action":"work","request":{"action":"create","parent":root["id"],"owner":"3","scope":"qa","outcome":"review","acceptance":"pass","version":1,"request_id":"not-leader"}});
    assert_eq!(
        s.execute("2", &request).unwrap_err().code(),
        "only_leader_can_delegate"
    );
    let mut invalid = project.clone();
    invalid["action"] = json!("groups.list");
    invalid["instance"] = json!("other");
    denied(&mut s, invalid);
}

#[test]
fn moving_members_keeps_single_order_ownership_archive_and_history() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let p = scope(&mut s, "a");
    let root = write(&mut s, "a", goal())["id"].clone();
    let another = write(&mut s, "a", goal())["id"].clone();
    let start = groups(&mut s, &p);
    assert_eq!(start["ungrouped"]["orders"], 2);
    let member = member(&start, "1");
    let one = apply(
        &mut s,
        &p,
        json!({"kind":"create","name":"API","members":[member],"contact":"1"}),
    )["group_id"]
        .clone();
    let two = apply(
        &mut s,
        &p,
        json!({"kind":"create","name":"UX","members":[]}),
    )["group_id"]
        .clone();
    apply(
        &mut s,
        &p,
        json!({"kind":"assign","group_id":one,"order_id":root,"collaborators":[two]}),
    );
    apply(
        &mut s,
        &p,
        json!({"kind":"move","from":one,"group_id":two,"member":member}),
    );
    let old = detail(&mut s, &p, &one);
    assert_eq!(old["members"], json!([]));
    assert!(old["group"]["contact"].is_null());
    assert_eq!(old["orders"][0]["order_id"], root);
    assert!(old["membership_history"][0]["ended_ms"].is_i64());
    let current = detail(&mut s, &p, &two);
    assert_eq!(current["members"][0]["agent_id"], "1");
    assert_eq!(current["orders"], json!([]));
    let other = detail(&mut s, &p, &json!("ungrouped"));
    assert_eq!(other["orders"][0]["order_id"], another);
    assert_eq!(other["orders"][0]["suggested_group"], two);
    apply(&mut s, &p, json!({"kind":"archive","group_id":one}));
    assert_eq!(detail(&mut s, &p, &one)["group"]["archived"], true);
    apply(
        &mut s,
        &p,
        json!({"kind":"assign","group_id":two,"order_id":root}),
    );
    assert_eq!(
        detail(&mut s, &p, &one)["order_history"][0]["order_id"],
        root
    );
    let list = groups(&mut s, &p);
    assert_eq!(
        list["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["orders"].as_u64().unwrap())
            .sum::<u64>()
            + list["ungrouped"]["orders"].as_u64().unwrap(),
        2
    );
    write(&mut s, "a", json!({"action":"leader","agent":"2"}));
    write(&mut s, "a", json!({"action":"leave","agent":"1"}));
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"1","harness":"codex"}),
    );
    assert_eq!(detail(&mut s, &p, &two)["members"], json!([]));
}

#[test]
fn roster_or_order_changes_expire_the_review_and_rollback_does_not_issue_a_receipt() {
    let f = Fixture::new();
    let mut s = f.open();
    let p = scope(&mut s, "demo");
    let plan = json!({"kind":"create","name":"Build","members":[member(&groups(&mut s,&p),"2")],"contact":"2"});
    let stale = preview(&mut s, &p, plan.clone());
    write(&mut s, "demo", goal());
    denied(&mut s, stale);
    let q = preview(&mut s, &p, plan);
    f.db().execute_batch("CREATE TRIGGER deny_receipt BEFORE INSERT ON work_group_receipts BEGIN SELECT RAISE(ABORT,'simulated receipt failure'); END;").unwrap();
    denied(&mut s, q.clone());
    assert_eq!(groups(&mut s, &p)["groups"], json!([]));
    f.db().execute_batch("DROP TRIGGER deny_receipt;").unwrap();
    let id = call(&mut s, q)["group_id"].clone();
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
    let ended = detail(&mut f.open(), &p, &id);
    assert_eq!(ended["members"], json!([]));
    assert!(ended["group"]["contact"].is_null());
}
