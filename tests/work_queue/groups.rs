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
    let profile = call(
        &mut s,
        json!({"action":"people.workspace","agent_id":"2","identity":worker["identity"],
        "project":"demo","instance":project["instance"]}),
    );
    let member_groups = profile["appointments"][0]["groups"].as_array().unwrap();
    assert_eq!(member_groups.len(), 2);
    assert!(member_groups.iter().all(|group| group["contact"] == true));
    // Loading service roles for the global view must not move group
    // hydration out of the project-scoped path.
    let global = call(
        &mut s,
        json!({"action":"people.workspace","agent_id":"2","identity":worker["identity"]}),
    );
    let same_assignment = global["appointments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|seat| seat["instance"] == project["instance"])
        .unwrap();
    assert_eq!(
        same_assignment["groups"],
        profile["appointments"][0]["groups"]
    );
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
    // Even as the contact of the assigned group, agent 2 cannot accept
    // work delegated by the project leader to agent 3.
    let child = s.execute("1", &request).unwrap().0["id"].clone();
    apply(
        &mut s,
        &project,
        json!({"kind":"assign","group_id":one["group_id"],"order_id":child}),
    );
    let op = |action: &str, version: u64| {
        json!({"op":"project_plan","action":"work","request":{
        "action":action,"version":version,"id":child,"request_id":action,"note":"ok","evidence":"checked"}})
    };
    s.execute("3", &op("start", 2)).unwrap();
    s.execute("3", &op("submit", 3)).unwrap();
    assert!(s.execute("2", &op("accept", 4)).is_err());
    assert_eq!(
        detail(&mut s, &project, &one["group_id"])["orders"][0]["state"],
        "SUBMITTED"
    );
    s.execute("1", &op("accept", 4)).unwrap();
    assert_eq!(
        detail(&mut s, &project, &one["group_id"])["orders"][0]["state"],
        "ACCEPTED"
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
    assert_eq!(other["order_history"][0]["order_id"], root);
    assert!(other["order_history"][0]["assigned_ms"].is_i64());
    assert_eq!(current["collaborating"][0]["order_id"], root);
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
fn group_review_includes_open_collaborations_without_double_counting_orders() {
    let f = Fixture::new();
    let mut s = f.open();
    let p = scope(&mut s, "demo");
    let mut create = |name: &str| {
        apply(
            &mut s,
            &p,
            json!({"kind":"create","name":name,"members":[]}),
        )["group_id"]
            .clone()
    };
    let primary = create("API");
    let support = create("QA");
    let open = write(&mut s, "demo", goal())["id"].clone();
    let closed = write(&mut s, "demo", goal())["id"].clone();
    for order in [&open, &closed] {
        apply(
            &mut s,
            &p,
            json!({"kind":"assign","group_id":primary,"order_id":order,"collaborators":[support]}),
        );
    }
    write(&mut s, "demo", json!({"action":"cancel","id":closed}));
    let mut q = p.clone();
    q["action"] = json!("groups.preview");
    q["version"] = groups(&mut s, &p)["version"].clone();
    q["plan"] = json!({"kind":"archive","group_id":support});
    let review = call(&mut s, q.clone());
    assert_eq!(review["unfinished"].as_array().unwrap().len(), 1);
    assert_eq!(review["unfinished"][0]["order_id"], open);
    q["plan"] = json!({"kind":"assign","group_id":support,"order_id":open});
    assert_eq!(call(&mut s, q)["unfinished"], review["unfinished"]);
}

#[test]
fn roster_or_order_changes_expire_the_review_and_rollback_does_not_issue_a_receipt() {
    let f = Fixture::new();
    let mut s = f.open();
    let p = scope(&mut s, "demo");
    let original = member(&groups(&mut s, &p), "2");
    let plan = json!({"kind":"create","name":"Build","members":[original],"contact":"2"});
    let stale = preview(&mut s, &p, plan.clone());
    let root = write(&mut s, "demo", goal());
    denied(&mut s, stale);
    let q = preview(&mut s, &p, plan);
    f.db().execute_batch("CREATE TRIGGER deny_receipt BEFORE INSERT ON work_group_receipts BEGIN SELECT RAISE(ABORT,'simulated receipt failure'); END;").unwrap();
    denied(&mut s, q.clone());
    assert_eq!(groups(&mut s, &p)["groups"], json!([]));
    f.db().execute_batch("DROP TRIGGER deny_receipt;").unwrap();
    let id = call(&mut s, q)["group_id"].clone();
    let child = s
        .execute(
            "1",
            &json!({"op":"project_plan","action":"work","request":{
                "action":"create","parent":root["id"],"owner":"2","scope":"build",
                "outcome":"compile","acceptance":"ok","version":1,"request_id":"delegate"}}),
        )
        .unwrap()
        .0["id"]
        .clone();
    let mut assignment = p.clone();
    assignment["action"] = json!("groups.preview");
    assignment["version"] = groups(&mut s, &p)["version"].clone();
    assignment["plan"] = json!({"kind":"assign","group_id":id,"order_id":child});
    let before = call(&mut s, assignment.clone());
    assert_eq!(before["affected"][0]["identity"], original["identity"]);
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
    s.execute_control(ControlCommand::KillAgent {
        id: "2".into(),
        confirm_id: "2".into(),
    })
    .unwrap();
    s.execute_control(ControlCommand::SpawnAgent {
        id: "2".into(),
        name: "Agent 2".into(),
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
        branch_name: "replacement".into(),
    })
    .unwrap();
    let list = groups(&mut s, &p);
    let replacement = member(&list, "2");
    assert_ne!(original["identity"], replacement["identity"]);
    assert_eq!(detail(&mut s, &p, &id)["members"], json!([]));
    assignment["version"] = list["version"].clone();
    let after = call(&mut s, assignment.clone());
    assert_eq!(after["affected"], json!([]));
    assignment["plan"] = json!({"kind":"members","group_id":id,"members":[replacement]});
    assert_eq!(call(&mut s, assignment.clone())["unfinished"], json!([]));
    write(
        &mut s,
        "demo",
        json!({"action":"reassign","id":child,"owner":"2"}),
    );
    assert_eq!(call(&mut s, assignment)["unfinished"][0]["order_id"], child);
    let mut stale = p.clone();
    stale["action"] = json!("groups.preview");
    stale["version"] = list["version"].clone();
    stale["plan"] = json!({"kind":"members","group_id":id,"members":[original]});
    denied(&mut s, stale);
    apply(
        &mut s,
        &p,
        json!({"kind":"members","group_id":id,"members":[replacement]}),
    );
    let current = detail(&mut s, &p, &id);
    assert_eq!(current["members"][0]["identity"], replacement["identity"]);
    assert_eq!(
        current["membership_history"][0]["identity"],
        original["identity"]
    );
}

#[test]
fn cross_group_dependencies_and_user_decisions_match_the_original_order() {
    let f = Fixture::new();
    let mut s = f.open();
    let p = scope(&mut s, "demo");
    let create = |s: &mut Store, name: &str| {
        apply(s, &p, json!({"kind":"create","name":name,"members":[]}))["group_id"].clone()
    };
    let one = create(&mut s, "Core");
    let two = create(&mut s, "Tests");
    let root = write(&mut s, "demo", goal())["id"].clone();
    let child = |s: &mut Store, owner: &str, scope: &str, needs: Value, version: u64| {
        let cmd = json!({"op":"project_plan","action":"work","request":{
            "action":"create","parent":root,"owner":owner,"scope":scope,"acceptance":"ok","outcome":scope,
            "depends_on":needs,"version":version,"request_id":scope,"approval":owner=="3"}});
        s.execute("1", &cmd).unwrap().0["id"].clone()
    };
    let api = child(&mut s, "2", "code", json!([]), 1);
    let tests = child(&mut s, "3", "tests", json!([api]), 2);
    for (group, order) in [(&one, &api), (&two, &tests)] {
        apply(
            &mut s,
            &p,
            json!({"kind":"assign","group_id":group,"order_id":order}),
        );
    }
    let primary = detail(&mut s, &p, &one);
    let person = member(&groups(&mut s, &p), "2");
    let current = call(
        &mut s,
        json!({"action":"people.workspace","agent_id":"2","identity":person["identity"],
            "project":"demo","instance":p["instance"],"section":"orders"}),
    );
    let order = call(
        &mut s,
        json!({"action":"work.overview","view":"order","project":"demo",
            "instance":p["instance"],"order_id":api}),
    );
    assert_eq!(order["order"]["actor"], "2");
    for item in [&current["items"][0], &primary["orders"][0]] {
        assert_eq!(item["order_id"], api);
        assert_eq!(item["actor"], order["order"]["actor"]);
    }
    let b = detail(&mut s, &p, &two);
    assert_eq!(b["orders"].as_array().unwrap().len(), 1);
    let selected = &b["orders"][0];
    assert_eq!(selected["parent"], root);
    assert_eq!(selected["depends_on"], json!([api]));
    assert_eq!(b["group"]["blocked"], 1);
    assert_eq!(b["group"]["decisions"], 1);
    let original = call(
        &mut s,
        json!({"action":"work.overview","view":"order","project":"demo",
        "instance":p["instance"],"order_id":tests}),
    );
    for key in ["phase", "decision", "actor", "blockers"] {
        assert_eq!(selected[key], original["order"][key], "{key}");
    }
    let link = call(
        &mut s,
        json!({"action":"groups.list","project":"demo","instance":p["instance"],"order_id":api}),
    );
    assert_eq!(link["owner_group_id"], one);
    let mut invalid = json!({"action":"groups.preview","project":"demo","instance":p["instance"],"version":link["version"],
      "plan":{"kind":"assign","group_id":one,"order_id":tests,"collaborators":[one]}});
    denied(&mut s, invalid.clone());
    invalid["plan"]["collaborators"] = json!([two, two]);
    denied(&mut s, invalid);
    apply(
        &mut s,
        &p,
        json!({"kind":"assign","group_id":"ungrouped","order_id":tests}),
    );
    let ungrouped = detail(&mut s, &p, &json!("ungrouped"));
    assert_eq!(ungrouped["orders"].as_array().unwrap().len(), 2);
    assert_eq!(
        detail(&mut s, &p, &two)["order_history"][0]["order_id"],
        tests
    );
}

#[test]
fn a_deleted_or_recreated_project_cannot_replay_old_group_links_or_receipts() {
    let f = Fixture::new();
    let mut s = f.open();
    let scope = scope(&mut s, "demo");
    let create = preview(
        &mut s,
        &scope,
        json!({"kind":"create","name":"Old private label","members":[]}),
    );
    let receipt = call(&mut s, create.clone());
    let link = json!({"action":"groups.detail","project":"demo","instance":scope["instance"],"group_id":receipt["group_id"]});
    let mut receipt_request = json!({"action":"groups.receipt","project":"demo","instance":scope["instance"],"request_id":receipt["request_id"]});
    let mut forged = link.clone();
    forged["actor"] = json!("0");
    denied(&mut s, forged);
    s.execute_control(ControlCommand::SetProjectStatus {
        project_name: "demo".into(),
        status: "deleted".into(),
    })
    .unwrap();
    denied(&mut s, link.clone());
    denied(&mut s, create.clone());
    denied(&mut s, receipt_request.clone());
    s.execute_control(ControlCommand::DeleteProject {
        project_name: "demo".into(),
        force: true,
    })
    .unwrap();
    automatic(&mut s, "demo");
    let new = user(&mut s, "demo", json!({"action":"list"}));
    assert_ne!(new["instance"], scope["instance"]);
    denied(&mut s, create);
    denied(&mut s, link.clone());
    let mut forged = link;
    forged["instance"] = new["instance"].clone();
    denied(&mut s, forged);
    receipt_request["instance"] = new["instance"].clone();
    denied(&mut s, receipt_request);
    let list = groups(
        &mut s,
        &json!({"project":"demo","instance":new["instance"]}),
    );
    assert_eq!(list["groups"], json!([]));
    assert!(!list.to_string().contains("Old private label"));
}

#[test]
fn resident_leadership_changes_have_one_current_leader_across_rosters() {
    let f = Fixture::new();
    // Reproduce the two defaults used by the public hire endpoint and a
    // custom job title. Changing leaders must not rewrite the hire record.
    f.db()
        .execute(
            "UPDATE project_members SET role=CASE agent_id WHEN '1' THEN 'leader'
         WHEN '2' THEN 'peer' ELSE 'reviewer' END",
            [],
        )
        .unwrap();
    let mut s = f.open();
    let project = scope(&mut s, "demo");
    for (leader, member_id) in [("2", "1"), ("1", "2")] {
        s.execute_control(ControlCommand::SetProjectLeader {
            project_name: "demo".into(),
            agent_id: leader.into(),
        })
        .unwrap();
        let roster = groups(&mut s, &project);
        let availability = availability::people(&mut s);
        for (id, role) in [(leader, "leader"), (member_id, "member"), ("3", "reviewer")] {
            let mut req = project.clone();
            req["action"] = json!("people.list");
            req["role"] = json!(role);
            let page = call(&mut s, req);
            let rows = page["items"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "{role}");
            assert_eq!(rows[0]["id"], id);
            let entry = roster["roster"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["agent_id"] == id)
                .unwrap();
            assert_eq!(entry["role"], role);
            let candidate = availability::person(&availability, id);
            assert_eq!(candidate["role"], role);
            assert_eq!(candidate["appointments"][0]["role"], role);
        }
    }
}
