use super::*;

pub(super) fn overview(s: &mut Store, mut request: Value) -> Value {
    request["action"] = json!("work.overview");
    let outcome = s
        .execute_control(ControlCommand::Work(delegation(request)))
        .unwrap();
    assert!(outcome.events.is_empty() && outcome.wake.is_none());
    outcome.value
}

#[test]
fn overview_separates_modes_counts_and_private_detail() {
    let f = Fixture::new();
    let mut s = f.open();
    let id = write(&mut s, "demo", goal())["id"].clone();
    let page = overview(&mut s, json!({"view":"projects"}));
    let project = &page["items"][0];
    assert_eq!(project["mode"], "resident");
    assert_eq!(project["members"], 3);
    assert_eq!(project["counts"]["queued"], 1);
    assert!(project["orders"].is_null());
    assert!(!page.to_string().contains("/unused"));
    assert!(!page.to_string().contains("verified"));
    let instance = project["instance"].clone();
    let resident = overview(
        &mut s,
        json!({"view":"team","project":"demo","instance":instance}),
    );
    assert_eq!(resident["staffing_available"], false);
    let order = overview(
        &mut s,
        json!({"view":"order","project":"demo","instance":instance,"order_id":id}),
    );
    assert_eq!(order["order"]["acceptance"], "verified");
    assert_eq!(order["order"]["id"], id);
    assert!(s.execute_control(ControlCommand::Work(delegation(json!({
        "action":"work.overview","view":"order","project":"demo","instance":"recreated","order_id":id
    })))).is_err());
    f.db().execute("DELETE FROM project_members", []).unwrap();
    automatic(&mut s, "new");
    write(&mut s, "new", goal());
    let claimed = internal(&mut s, W::Next);
    let summary =
        |s: &mut Store| overview(s, json!({"view":"projects","query":"new"}))["items"][0].clone();
    assert_eq!(summary(&mut s)["mode"], "on_demand");
    assert_eq!(summary(&mut s)["counts"]["starting"], 1);
    complete(
        &mut s,
        &claimed,
        json!({"action":"submit","evidence":"sensitive evidence"}),
    );
    let project = summary(&mut s);
    assert_eq!(project["counts"]["user_review"], 1);
    assert_eq!(project["decisions"], 1);
    assert!(!project.to_string().contains("sensitive evidence"));
    let pending = overview(
        &mut s,
        json!({"view":"decisions","project":"new","instance":project["instance"]}),
    );
    assert_eq!(pending["items"].as_array().unwrap().len(), 1);
}

fn deny(s: &mut Store, mut req: Value) -> String {
    req["action"] = json!("work.overview");
    s.execute_control(ControlCommand::Work(delegation(req)))
        .unwrap_err()
        .code()
        .into()
}

fn task(s: &mut Store, actor: &str, mut req: Value) -> Value {
    req["version"] = user(s, "demo", json!({"action":"list"}))["version"].clone();
    req["request_id"] = json!(mint_random_hex(12).unwrap());
    s.execute(
        actor,
        &json!({"op":"project_plan","action":"work","request":req}),
    )
    .unwrap()
    .0
}

#[test]
fn overview_drills_into_exact_child_sets_and_distinguishes_who_decides() {
    let f = Fixture::new();
    let mut s = f.open();
    let uid = user(&mut s, "demo", json!({"action":"list"}))["instance"].clone();
    let g = write(&mut s, "demo", goal())["id"].clone();
    let second = write(&mut s, "demo", goal())["id"].clone();
    let child = |s: &mut Store, owner: &str, name: &str, deps: Value| {
        task(s,"1",json!({"action":"create",
        "owner":owner,"outcome":name,"scope":name,"acceptance":"verify","parent":g,"depends_on":deps}))["id"].clone()
    };
    let upstream = child(&mut s, "2", "upstream", json!([]));
    let dependent = child(&mut s, "3", "downstream", json!([upstream]));
    let obsolete = child(&mut s, "2", "not required", json!([]));
    write(&mut s, "demo", json!({"action":"cancel","id":obsolete}));
    let card = |s: &mut Store, id: &Value| {
        overview(
            s,
            json!({"view":"order","project":"demo","instance":uid,"order_id":id}),
        )["order"]
            .clone()
    };
    let blocked = card(&mut s, &dependent);
    assert_eq!(blocked["actor"], "2");
    assert_eq!(blocked["next"], "dependency");
    assert_eq!(blocked["dependencies"], json!([upstream]));
    let members = overview(
        &mut s,
        json!({"view":"team","project":"demo","instance":uid,"goal":g}),
    );
    assert_eq!(members["items"].as_array().unwrap().len(), 3);
    assert_eq!(members["items"][0]["role"], "leader");
    assert_eq!(members["items"][2]["current"]["id"], dependent);
    let decisions = |s: &mut Store| {
        overview(
            s,
            json!({"view":"decisions","project":"demo","instance":uid}),
        )["items"]
            .clone()
    };
    task(&mut s, "1", json!({"action":"start","id":g}));
    task(
        &mut s,
        "1",
        json!({"action":"wait","id":g,"note":"Needs children"}),
    );
    assert_eq!(decisions(&mut s), json!([]));
    assert_eq!(card(&mut s, &g)["next"], "children");
    task(&mut s, "2", json!({"action":"start","id":upstream}));
    task(
        &mut s,
        "2",
        json!({"action":"submit","id":upstream,"evidence":"build passed"}),
    );
    assert_eq!(card(&mut s, &upstream)["phase"], "leader_review");
    assert_eq!(decisions(&mut s), json!([]));
    task(
        &mut s,
        "1",
        json!({"action":"accept","id":upstream,"note":"reviewed"}),
    );
    let root = card(&mut s, &g);
    assert_eq!(root["accepted"], 1);
    assert_eq!(root["children"], 2);
    assert_eq!(root["cancelled"], 1);
    for (filter, expected) in [("cancelled", obsolete), ("accepted", upstream)] {
        let list = overview(
            &mut s,
            json!({"view":"orders","project":"demo","instance":uid,"parent":g,"filter":filter}),
        );
        assert_eq!(list["items"].as_array().unwrap().len(), 1);
        assert_eq!(list["items"][0]["id"], expected);
    }
    assert_eq!(card(&mut s, &second)["children"], 0);
    task(&mut s, "1", json!({"action":"start","id":second}));
    task(
        &mut s,
        "1",
        json!({"action":"wait","id":second,"note":"Need a decision"}),
    );
    assert_eq!(decisions(&mut s)[0]["id"], second);
    let board = user(&mut s, "demo", json!({"action":"list"}));
    for view in ["history", "deliveries", "meetings", "project", "team"] {
        let r = overview(&mut s, json!({"view":view,"project":"demo","instance":uid}));
        assert_eq!(r["version"], board["version"]);
    }
    assert_eq!(user(&mut s, "demo", json!({"action":"list"})), board);
}

#[test]
fn overview_cursor_is_bounded_and_project_instance_is_never_inferred_from_name() {
    let f = Fixture::new();
    let mut s = f.open();
    for n in 0..74 {
        s.execute_control(ControlCommand::CreateProject {
            name: format!("p{n:03}"),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
    }
    let first = overview(&mut s, json!({"view":"projects","limit":16}));
    assert_eq!(first["items"].as_array().unwrap().len(), 16);
    let uid = first["items"][0]["instance"].clone();
    let mut seen = std::collections::BTreeSet::new();
    s.execute_control(ControlCommand::CreateProject {
        name: "aaa".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    let mut page = first.clone();
    loop {
        for entry in page["items"].as_array().unwrap() {
            assert!(seen.insert(entry["instance"].to_string()));
        }
        if page["cursor"].is_null() {
            break;
        }
        page = overview(
            &mut s,
            json!({"view":"projects","limit":16,"cursor":page["cursor"]}),
        );
    }
    assert_eq!(seen.len(), 75);
    for invalid in [
        json!({"view":"projects","limit":0}),
        json!({"view":"projects","limit":65}),
        json!({"view":"projects","cursor":first["cursor"],"limit":16,"query":"p"}),
        json!({"view":"orders","project":"demo"}),
        json!({"view":"projects","project":"demo"}),
        json!({"view":"team","project":"demo","instance":uid,"use_host":true}),
        json!({"view":"orders","project":"demo","instance":uid,"owner":"1","identity":"alien"}),
        json!({"view":"orders","project":"demo","instance":uid,"filter":"unknown"}),
        json!({"view":"order","project":"demo","instance":uid,"link":"mpa://approve"}),
    ] {
        deny(&mut s, invalid);
    }
    s.execute_control(ControlCommand::SetProjectStatus {
        project_name: "demo".into(),
        status: "aborted".into(),
    })
    .unwrap();
    assert_eq!(
        deny(
            &mut s,
            json!({"view":"team","project":"demo","instance":uid})
        ),
        "stale_project_instance"
    );
}

#[test]
fn overview_failures_pauses_and_approvals_use_the_same_read_only_projection() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let mut pending = goal();
    pending["approval"] = json!(true);
    let held = write(&mut s, "a", pending)["id"].clone();
    let id = write(&mut s, "a", goal())["id"].clone();
    let run = internal(&mut s, W::Next);
    complete(
        &mut s,
        &run,
        json!({"error":"fixture_failure","private":"not projected"}),
    );
    let query =
        |s: &mut Store, view: &str| overview(s, json!({"view":view,"project":"a","instance":uid}));
    assert_eq!(query(&mut s, "team")["staffing_available"], true);
    assert_eq!(query(&mut s, "project")["counts"]["failed"], 1);
    assert_eq!(query(&mut s, "decisions")["items"][0]["id"], held);
    let runs = overview(
        &mut s,
        json!({"view":"runs","project":"a","instance":uid,"order_id":id,"run_id":run["run"]}),
    );
    assert_eq!(runs["items"][0]["state"], "failed");
    assert!(!runs.to_string().contains("not projected"));
    let detail = overview(
        &mut s,
        json!({"view":"order","project":"a","instance":uid,"order_id":id}),
    );
    assert_eq!(detail["order"]["failure"], "run_failed");
    assert!(!detail.to_string().contains("fixture_failure"));
    deny(
        &mut s,
        json!({"view":"runs","project":"a","instance":uid,"order_id":held,"run_id":run["run"]}),
    );
    s.execute_control(ControlCommand::SetProjectStatus {
        project_name: "a".into(),
        status: "paused".into(),
    })
    .unwrap();
    let waiting = overview(
        &mut s,
        json!({"view":"order","project":"a","instance":uid,"order_id":held}),
    );
    assert!(waiting["order"]["blockers"]
        .as_array()
        .unwrap()
        .contains(&json!("project_paused")));
    assert_eq!(waiting["order"]["next"], "approval");
    assert_eq!(query(&mut s, "project")["status"], "paused");
    assert_eq!(query(&mut s, "team")["staffing_available"], false);
}

#[test]
fn run_decisions_survive_retry_rework_and_missing_finish() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let id = write(&mut s, "a", goal())["id"].clone();
    let run = internal(&mut s, W::Next);
    let rejected = complete(
        &mut s,
        &run,
        json!({"action":"submit","commit":"b".repeat(40),"evidence":"private claim"}),
    );
    assert_eq!(rejected["error"], "commit_not_from_accepted_child");
    write(&mut s, "a", json!({"action":"retry","id":id}));
    let waiting = internal(&mut s, W::Next);
    complete(&mut s, &waiting, json!({"action":"wait","note":"question"}));
    write(&mut s, "a", json!({"action":"answer","id":id,"note":"go"}));
    let first = internal(&mut s, W::Next);
    complete(
        &mut s,
        &first,
        json!({"action":"submit","evidence":"initial"}),
    );
    write(
        &mut s,
        "a",
        json!({"action":"rework","id":id,"note":"check again"}),
    );
    let last = internal(&mut s, W::Next);
    complete(
        &mut s,
        &last,
        json!({"action":"submit","evidence":"updated"}),
    );
    write(&mut s, "a", json!({"action":"accept","id":id,"note":"ok"}));
    f.db()
        .execute(
            "DELETE FROM work_log WHERE request_id='internal:finish-'||?",
            [last["run"].as_str().unwrap()],
        )
        .unwrap();
    let runs = overview(
        &mut s,
        json!({"view":"runs","project":"a","instance":uid,"order_id":id}),
    );
    let items = &runs["items"];
    assert_eq!(items.as_array().unwrap().len(), 4);
    for (i, (job, result)) in [
        (&run, "failed"),
        (&waiting, "wait"),
        (&first, "submit"),
        (&last, "unknown"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(items[3 - i]["id"], job["run"]);
        assert_eq!(items[3 - i]["state"], result);
    }
    assert!(!runs.to_string().contains("private claim"));
}

#[test]
fn run_wait_reports_queued_when_a_child_has_already_woken_the_leader() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let id = write(&mut s, "a", goal())["id"].clone();
    let first = internal(&mut s, W::Next);
    complete(
        &mut s,
        &first,
        json!({"action":"wait","note":"review",
        "actions":[{"action":"create","owner":"2","outcome":"check","scope":"t","acceptance":"verified"}]}),
    );
    let child = internal(&mut s, W::Next);
    write(
        &mut s,
        "a",
        json!({"action":"answer","id":id,"note":"continue"}),
    );
    let parent = internal(&mut s, W::Next);
    assert_eq!(parent["order_id"], id);
    complete(
        &mut s,
        &child,
        json!({"action":"submit","evidence":"checked"}),
    );
    let result = complete(
        &mut s,
        &parent,
        json!({"action":"wait","note":"await child"}),
    );
    assert_eq!(result["state"], "READY");
    let runs = overview(
        &mut s,
        json!({"view":"runs","project":"a","instance":uid,"order_id":id}),
    );
    assert_eq!(runs["items"][0]["state"], "queued");
    assert_eq!(runs["items"][1]["state"], "wait");
}

#[test]
fn retry_does_not_publish_the_previous_host_diagnostic_as_a_task_note() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let id = write(&mut s, "a", goal())["id"].clone();
    let detail = |s: &mut Store| {
        overview(
            s,
            json!({"view":"order","project":"a","instance":uid,"order_id":id}),
        )
    };
    let first = internal(&mut s, W::Next);
    complete(
        &mut s,
        &first,
        json!({"error":"private diagnostic".repeat(100)}),
    );
    write(&mut s, "a", json!({"action":"retry","id":id}));
    assert!(!detail(&mut s).to_string().contains("private diagnostic"));
    let second = internal(&mut s, W::Next);
    complete(
        &mut s,
        &second,
        json!({"action":"wait","note":"project question"}),
    );
    assert_eq!(detail(&mut s)["order"]["note"], "project question");
}

#[test]
fn overview_keeps_questions_and_alerts_separate_without_exposing_the_mailbox() {
    let f = Fixture::new();
    let mut s = f.open();
    for (id, kind) in [("pending", "decision"), ("watch", "alert")] {
        s.execute(
            "1",
            &json!({"op":"ask_human","kind":kind,"question_id":id,
            "prompt":"Review this change","metadata":{"private":"do not copy"}}),
        )
        .unwrap();
    }
    let p = &overview(&mut s, json!({"view":"projects","filter":"decisions"}))["items"][0];
    assert_eq!(p["decisions"], 1);
    assert!(!p.to_string().contains("Review this change"));
    let q = overview(
        &mut s,
        json!({"view":"decisions","project":"demo","instance":p["instance"]}),
    );
    assert_eq!(q["items"][0]["kind"], "question");
    assert_eq!(q["items"][0]["id"], "pending");
    assert!(!q.to_string().contains("do not copy"));
}

#[test]
fn overview_recreated_project_rejects_old_ids_and_cursors() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let old = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let id = write(&mut s, "a", goal())["id"].clone();
    write(&mut s, "a", goal());
    let orders = overview(
        &mut s,
        json!({"view":"orders","project":"a","instance":old,"limit":1}),
    );
    s.execute_control(ControlCommand::DeleteProject {
        project_name: "a".into(),
        force: true,
    })
    .unwrap();
    automatic(&mut s, "a");
    let new = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    assert_ne!(old, new);
    assert_eq!(
        deny(
            &mut s,
            json!({"view":"order","project":"a","instance":old,"order_id":id})
        ),
        "stale_project_instance"
    );
    assert_eq!(
        deny(
            &mut s,
            json!({"view":"order","project":"a","instance":new,"order_id":id})
        ),
        "unknown_work_order"
    );
    assert_eq!(
        deny(
            &mut s,
            json!({"view":"orders","project":"a","instance":new,"limit":1,"cursor":orders["cursor"]})
        ),
        "work_cursor_expired"
    );
    let history = overview(
        &mut s,
        json!({"view":"history","project":"a","instance":new}),
    );
    assert!(!history.to_string().contains(id.as_str().unwrap()));
}

#[test]
fn overview_opens_pending_questions_beyond_the_inbox_limit_in_the_same_instance() {
    let f = Fixture::new();
    let mut s = f.open();
    let uid = user(&mut s, "demo", json!({"action":"list"}))["instance"].clone();
    for n in 0..105 {
        s.execute(
            "1",
            &json!({"op":"ask_human","kind":"decision","question_id":format!("q-{n:03}"),
            "prompt":format!("Review change {n}")}),
        )
        .unwrap();
    }
    let mut req = json!({"action":"inbox","project":"demo","expected_instance":uid});
    assert_eq!(
        internal(&mut s, direct(req.clone()))["questions"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    req["focus_question"] = json!("q-104");
    let inbox = internal(&mut s, direct(req.clone()));
    assert_eq!(inbox["questions"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["questions"][0]["prompt"], "Review change 104");
    req["expected_instance"] = json!("retired");
    assert_eq!(
        s.execute_control(ControlCommand::Work(direct(req.clone())))
            .unwrap_err()
            .code(),
        "stale_project_instance"
    );
    req.as_object_mut().unwrap().remove("expected_instance");
    assert!(s
        .execute_control(ControlCommand::Work(direct(req)))
        .is_err());
}
