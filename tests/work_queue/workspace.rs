use super::*;

#[path = "owner_guard.rs"]
mod owner_guard;

fn read(s: &mut Store, request: Value) -> Value {
    let out = s
        .execute_control(ControlCommand::Work(delegation(request)))
        .unwrap();
    assert!(out.events.is_empty() && out.wake.is_none());
    out.value
}

fn target(s: &mut Store, id: &str) -> Value {
    let directory = read(s, json!({"action":"people.list","q":format!("#{id}")}));
    assert_eq!(directory["items"].as_array().unwrap().len(), 1);
    let identity = &directory["items"][0]["identity"];
    assert!(identity.is_string());
    json!({"action":"people.workspace","agent_id":id,"identity":identity})
}

fn denied(s: &mut Store, req: Value) {
    assert!(s
        .execute_control(ControlCommand::Work(delegation(req)))
        .is_err());
}

#[test]
fn directory_includes_all_roles_and_limits_scope_before_counting() {
    let f = Fixture::new();
    let mut s = f.open();
    let current = target(&mut s, "1");
    assert_eq!(
        read(&mut s, current.clone())["appointments"][0]["mode"],
        "resident"
    );
    f.db().execute("DELETE FROM project_members", []).unwrap();
    for p in ["a", "b"] {
        automatic(&mut s, p);
    }
    write(&mut s, "b", json!({"action":"leader","agent":"2"}));
    write(&mut s, "a", goal());
    let mut other = goal();
    other["outcome"] = json!("private-to-b");
    write(&mut s, "b", other);
    let people = read(&mut s, json!({"action":"people.list"}));
    assert_eq!(people["items"].as_array().unwrap().len(), 4);
    let idle = read(&mut s, json!({"action":"people.list","load":"idle"}));
    assert_eq!(idle["items"][0]["id"], "3");
    let secretary = read(&mut s, json!({"action":"people.list","role":"secretary"}));
    assert_eq!(secretary["items"][0]["appointments"][0]["mode"], "service");
    let profile = read(&mut s, current.clone());
    assert_eq!(profile["appointments"].as_array().unwrap().len(), 2);
    let a = user(&mut s, "a", json!({"action":"list"}));
    let b = user(&mut s, "b", json!({"action":"list"}));
    let mut scoped = target(&mut s, "2");
    scoped["project"] = json!("a");
    scoped["instance"] = a["instance"].clone();
    let member = read(&mut s, scoped.clone());
    assert_eq!(member["appointments"].as_array().unwrap().len(), 1);
    assert_eq!(member["appointments"][0]["role"], "member");
    assert_eq!(member["counts"]["queued"], 0);
    assert!(!member.to_string().contains("private-to-b"));
    assert!(!member.to_string().contains(b["instance"].as_str().unwrap()));
    let filtered = read(
        &mut s,
        json!({"action":"people.list","project":"a","instance":a["instance"],"role":"member"}),
    );
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["items"][0]["id"], "2");
    scoped["instance"] = b["instance"].clone();
    denied(&mut s, scoped);
    denied(&mut s, json!({"action":"people.workspace","agent_id":"2"}));
    denied(&mut s, json!({"action":"people.list","project":"a"}));
    denied(&mut s, json!({"action":"people.list","device":"forged"}));
    assert_eq!(user(&mut s, "a", json!({"action":"list"})), a);
}

#[test]
fn reassigned_and_cancelled_orders_survive_rename_without_following_recycled_numbers() {
    let f = Fixture::new();
    let mut s = f.open();
    let id = write(&mut s, "demo", goal())["id"].clone();
    let child = s
        .execute(
            "1",
            &json!({"op":"project_plan","action":"work","request":{
                "action":"create","version":1,"request_id":"child","parent":id,"owner":"2",
                "scope":"unit","outcome":"unit test","acceptance":"passes"
            }}),
        )
        .unwrap()
        .0["id"]
        .clone();
    let mut r = target(&mut s, "2");
    r["section"] = json!("orders");
    write(
        &mut s,
        "demo",
        json!({"action":"reassign","id":child,"owner":"3"}),
    );
    write(&mut s, "demo", json!({"action":"cancel","id":child}));
    f.db()
        .execute(
            "UPDATE person_profiles SET display_name='Renamed' WHERE agent='2'",
            [],
        )
        .unwrap();
    let rows = read(&mut f.open(), r.clone());
    assert_eq!(rows["person"]["display_name"], "Renamed");
    assert_eq!(rows["items"][0]["order_id"], child);
    assert_eq!(rows["items"][0]["relation"], "participant");
    assert_eq!(rows["items"][0]["state"], "CANCELLED");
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
        name: "Renamed".into(),
        token_hash: sha256_hex("new-2"),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    denied(&mut s, r);
    let new = target(&mut s, "2");
    assert_eq!(read(&mut s, new)["items"], json!([]));
}

#[test]
fn aborted_project_preserves_read_only_evidence_from_both_people_links() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let id = write(&mut s, "a", goal())["id"].clone();
    let run = internal(&mut s, W::Next);
    complete(
        &mut s,
        &run,
        json!({"action":"submit","evidence":"Reviewed patch"}),
    );
    write(&mut s, "a", json!({"action":"accept","id":id,"note":"ok"}));
    s.execute_control(ControlCommand::SetProjectStatus {
        project_name: "a".into(),
        status: "aborted".into(),
    })
    .unwrap();

    let mut person = target(&mut s, "1");
    for section in ["orders", "runs"] {
        person["section"] = json!(section);
        let link = read(&mut s, person.clone())["items"][0].clone();
        assert_eq!(link["order_id"], id);
        let mut q = json!({"action":"work.overview","view":"order","project":link["project"],
            "instance":link["instance"],"order_id":link["order_id"]});
        let detail = read(&mut s, q.clone());
        assert_eq!(detail["historical"], true);
        assert_eq!(detail["order"]["evidence"], "Reviewed patch");
        q["view"] = json!("runs");
        let attempts = read(&mut s, q.clone());
        assert_eq!(attempts["historical"], true);
        assert_eq!(attempts["items"][0]["id"], run["run"]);
        for view in ["runs", "order"] {
            q["view"] = json!(view);
            q["instance"] = json!("replacement");
            denied(&mut s, q.clone());
        }
        for view in ["team", "decisions", "project", "orders"] {
            denied(
                &mut s,
                json!({"action":"work.overview","view":view,
                "project":link["project"],"instance":link["instance"]}),
            );
        }
    }
}

#[test]
fn runs_are_attributed_by_claim_and_instance_and_never_expose_raw_results() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let id = write(&mut s, "a", goal())["id"].clone();
    let mut req = target(&mut s, "1");
    req["section"] = json!("runs");
    let first = internal(&mut s, W::Next);
    let running = read(&mut s, req.clone());
    assert_eq!(running["items"][0]["run"], first["run"]);
    assert!(running["items"][0]["ended_ms"].is_null());
    complete(&mut s, &first, json!({"error":"secret-model-output"}));
    write(&mut s, "a", json!({"action":"retry","id":id}));
    let second = internal(&mut s, W::Next);
    write(
        &mut s,
        "a",
        json!({"action":"runtime.set","agent":"1","harness":"pi","model":"next","expected_instance":running["appointments"][0]["instance"]}),
    );
    let pending = read(&mut s, req.clone());
    assert_eq!(pending["appointments"][0]["pending"]["model"], "next");
    complete(
        &mut s,
        &second,
        json!({"action":"submit","evidence":"secret-tool-output"}),
    );
    write(&mut s, "a", json!({"action":"accept","id":id,"note":"ok"}));
    write(&mut s, "a", json!({"action":"leader","agent":"2"}));
    write(&mut s, "a", json!({"action":"leave","agent":"1"}));
    let report = read(&mut s, req.clone());
    assert_eq!(report["items"].as_array().unwrap().len(), 2);
    assert_eq!(report["items"][0]["state"], "SUBMITTED");
    assert_eq!(report["items"][1]["state"], "FAILED");
    assert!(report["items"][0]["ended_ms"].is_i64());
    assert_eq!(report["items"][0]["harness"], "codex");
    assert_eq!(report["appointments"], json!([]));
    assert_eq!(report["counts"]["accepted"], 1);
    for sensitive in [
        "secret-model-output",
        "secret-tool-output",
        "/unused",
        "source_ref",
    ] {
        assert!(!report.to_string().contains(sensitive));
    }
    f.db()
        .execute(
            "UPDATE run_environments SET claim=json_remove(claim,'$.owner_identity') WHERE run=?",
            [first["run"].as_str().unwrap()],
        )
        .unwrap();
    f.db()
        .execute(
            "UPDATE run_environments SET claim=json_set(claim,'$.instance','old') WHERE run=?",
            [second["run"].as_str().unwrap()],
        )
        .unwrap();
    assert_eq!(read(&mut s, req.clone())["items"], json!([]));
    req["identity"] = json!("other");
    denied(&mut s, req);
}

fn legacy_child() -> (Fixture, Store, Value) {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let leader = internal(&mut s, W::Next);
    complete(
        &mut s,
        &leader,
        json!({"action":"wait","note":"review",
        "actions":[{"action":"create","owner":"2","outcome":"check","scope":"unit","acceptance":"verified"}]}),
    );
    let child = internal(&mut s, W::Next);
    assert_eq!(child["owner"], "2");
    // v0.3.0 stored Run claims but no per-order assignment records.
    drop(s);
    f.db()
        .execute(
            "UPDATE work_boards SET body=json_remove(body,'$.assignments') WHERE project='a'",
            [],
        )
        .unwrap();
    let reopened = f.open();
    (f, reopened, child)
}

#[test]
fn legacy_owner_overview_excludes_a_reused_number_from_person_links_and_team_work() {
    let (f, mut s, child) = legacy_child();
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let view = |s: &mut Store, mut req: Value| {
        req["project"] = json!("a");
        req["instance"] = uid.clone();
        crate::overview::overview(s, req)
    };
    let detail = json!({"view":"order","order_id":child["order_id"]});
    let runs = json!({"view":"runs","order_id":child["order_id"]});
    let original = view(&mut s, detail.clone());
    assert_eq!(original["order"]["person"]["agent_id"], "2");
    let identity = &original["order"]["person"]["identity"];
    let assigned = view(
        &mut s,
        json!({"view":"orders","owner":"2","identity":identity}),
    );
    assert_eq!(assigned["items"][0]["id"], child["order_id"]);
    f.db()
        .execute(
            "UPDATE person_profiles SET identity='replacement',display_name='Successor'
             WHERE agent='2'",
            [],
        )
        .unwrap();
    let card = &view(&mut s, detail)["order"];
    assert_eq!(card["owner"], "2");
    assert_ne!(card["actor"], "2");
    assert!(card["person"].is_null() && card["display_name"].is_null());
    assert_eq!(card["owner_verified"], false);
    assert_eq!(original["order"]["owner_verified"], true);
    let attempt = &view(&mut s, runs)["items"][0];
    assert_eq!(attempt["id"], child["run"]);
    assert_eq!(attempt["owner"], "2");
    assert_eq!(attempt["owner_verified"], false);
    let team = view(&mut s, json!({"view":"team"}));
    let replacement = team["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["agent_id"] == "2")
        .unwrap();
    assert_eq!(replacement["work"], 0);
    assert!(replacement["current"].is_null());
    for query in [
        json!({"view":"orders","owner":"2","identity":"replacement"}),
        json!({"view":"orders","query":"Successor"}),
        json!({"view":"team","goal":card["parent"],"query":"Successor"}),
    ] {
        assert_eq!(view(&mut s, query)["items"], json!([]));
    }
}

#[test]
fn legacy_owner_overview_requires_a_claim_for_children_and_runs_but_not_live_leadership() {
    let (f, mut s, child) = legacy_child();
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let order = |s: &mut Store, id: &Value| {
        crate::overview::overview(
            s,
            json!({"view":"order","order_id":id,"project":"a","instance":uid}),
        )["order"]
            .clone()
    };
    let runs = json!({"view":"runs","order_id":child["order_id"],"project":"a","instance":uid});
    let first = crate::overview::overview(&mut s, runs.clone());
    f.db()
        .execute(
            "UPDATE run_environments SET claim=json_remove(claim,'$.owner_identity')",
            [],
        )
        .unwrap();
    let card = order(&mut s, &child["order_id"]);
    assert!(card["person"].is_null());
    assert_eq!(card["owner_verified"], false);
    let root = order(&mut s, &card["parent"]);
    assert_eq!(root["owner_verified"], true);
    assert_eq!(root["person"]["agent_id"], "1");
    assert_eq!(first["items"][0]["owner_verified"], true);
    let unverified = crate::overview::overview(&mut s, runs.clone());
    assert_eq!(unverified["items"][0]["owner_verified"], false);
    f.db()
        .execute(
            "UPDATE run_environments SET claim=json_set(claim,'$.instance','old')",
            [],
        )
        .unwrap();
    assert_eq!(crate::overview::overview(&mut s, runs)["items"], json!([]));
}

#[test]
fn legacy_owner_overview_distinguishes_verified_closed_work_from_a_live_person_link() {
    let (_f, mut s, child) = legacy_child();
    complete(&mut s, &child, json!({"action":"submit","evidence":"done"}));
    write(
        &mut s,
        "a",
        json!({"action":"accept","id":child["order_id"],"note":"ok"}),
    );
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let order = crate::overview::overview(
        &mut s,
        json!({"view":"order","order_id":child["order_id"],"project":"a","instance":uid}),
    );
    assert!(order["order"]["person"].is_null());
    assert_eq!(order["order"]["owner_verified"], true);
}

#[test]
fn legacy_claim_counts_once_in_the_directory_and_workspace_without_backfilling_the_board() {
    let (f, mut s, child) = legacy_child();
    let mut request = target(&mut s, "2");
    request["section"] = json!("orders");
    let dir = json!({"action":"people.list","q":"#2"});
    let page = read(&mut s, request.clone());
    let person = read(&mut s, dir.clone())["items"][0].clone();
    assert_eq!(page["counts"]["active"], 1);
    assert_eq!(person["counts"], page["counts"]);
    assert_eq!(person["current"]["order_id"], child["order_id"]);
    assert_eq!(person["current"], page["current"]);
    assert_eq!(page["items"][0]["relation"], "owner");
    complete(&mut s, &child, json!({"action":"submit","evidence":"done"}));
    assert_eq!(read(&mut s, dir.clone())["items"][0]["counts"]["review"], 1);
    write(
        &mut s,
        "a",
        json!({"action":"accept","id":child["order_id"],"note":"ok"}),
    );
    let accepted = read(&mut s, request.clone());
    assert_eq!(accepted["counts"]["accepted"], 1);
    assert_eq!(accepted["items"][0]["relation"], "owner");
    assert_eq!(read(&mut s, dir)["items"][0]["counts"], accepted["counts"]);
    let body: String = f
        .db()
        .query_row("SELECT body FROM work_boards WHERE project='a'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(!body.contains("assignments"));
    assert!(!body.contains(request["identity"].as_str().unwrap()));
    f.db()
        .execute(
            "UPDATE person_profiles SET identity=lower(hex(randomblob(16))) WHERE agent='2'",
            [],
        )
        .unwrap();
    denied(&mut s, request);
    let mut successor = target(&mut s, "2");
    successor["section"] = json!("orders");
    let fresh = read(&mut s, successor);
    assert_eq!(fresh["counts"]["accepted"], 0);
    assert_eq!(fresh["items"], json!([]));
}

#[test]
fn legacy_retry_needs_its_own_claim_and_the_live_instance() {
    let (f, mut s, child) = legacy_child();
    let mut request = target(&mut s, "2");
    request["section"] = json!("orders");
    complete(&mut s, &child, json!({"error":"failed"}));
    let leader = internal(&mut s, W::Next);
    assert_eq!(leader["owner"], "1");
    complete(
        &mut s,
        &leader,
        json!({"action":"wait","note":"retry",
        "actions":[{"action":"retry","id":child["order_id"]}]}),
    );
    let retry = internal(&mut s, W::Next);
    assert_eq!(retry["order_id"], child["order_id"]);
    assert_ne!(retry["run"], child["run"]);
    f.db()
        .execute(
            "UPDATE run_environments SET claim=json_set(claim,'$.instance','old') WHERE run=?",
            [retry["run"].as_str().unwrap()],
        )
        .unwrap();
    let page = read(&mut s, request.clone());
    assert_eq!(page["items"][0]["relation"], "participant");
    assert_eq!(page["counts"]["active"], 0);
    assert!(page["current"].is_null());
    complete(&mut s, &retry, json!({"error":"failed"}));
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"3","harness":"codex"}),
    );
    write(
        &mut s,
        "a",
        json!({"action":"reassign","owner":"3","id":child["order_id"]}),
    );
    assert_eq!(
        read(&mut s, request.clone())["items"][0]["relation"],
        "participant"
    );
    let assigned = target(&mut s, "3");
    assert_eq!(read(&mut s, assigned)["counts"]["queued"], 1);
    f.db()
        .execute(
            "UPDATE run_environments SET claim=json_remove(claim,'$.owner_identity') WHERE run=?",
            [child["run"].as_str().unwrap()],
        )
        .unwrap();
    assert_eq!(read(&mut s, request)["items"], json!([]));
}

#[test]
fn people_run_stages_follow_the_session_and_final_receipt() {
    use agent_channel::orchestrator::environment::RunUpdate;

    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let job = internal(&mut s, W::Next);
    let run = job["run"].as_str().unwrap().to_owned();
    let mut req = target(&mut s, "1");
    req["section"] = json!("runs");
    let check = |s: &mut Store, state: &str, excluded: &str| {
        let row = read(s, req.clone())["items"][0].clone();
        assert_eq!(row["run"], job["run"]);
        assert_eq!(row["state"], state);
        let mut filtered = req.clone();
        filtered["state"] = json!(state);
        assert_eq!(read(s, filtered.clone())["items"], json!([row]));
        filtered["state"] = json!(excluded);
        assert_eq!(read(s, filtered)["items"], json!([]));
        row
    };
    assert_eq!(check(&mut s, "STARTING", "RUNNING")["host_observed"], false);
    f.db()
        .execute("UPDATE run_environments SET host='{}' WHERE run=?", [&run])
        .unwrap();
    assert_eq!(check(&mut s, "STARTING", "RUNNING")["host_observed"], true);
    internal(
        &mut s,
        W::ObserveRun {
            run: run.clone(),
            update: RunUpdate::Session(Default::default()),
        },
    );
    assert!(check(&mut s, "RUNNING", "STARTING")["actual"].is_null());
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"submit","evidence":"tested"}),
        },
    );
    assert!(check(&mut s, "FINISHING", "RUNNING")["ended_ms"].is_null());
    internal(&mut s, W::Finish { run });
    assert!(check(&mut s, "SUBMITTED", "FINISHING")["ended_ms"].is_i64());
}

#[test]
fn run_rejected_commit_is_not_projected_as_evidence() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let job = internal(&mut s, W::Next);
    let finished = complete(
        &mut s,
        &job,
        json!({"action":"submit","evidence":"private output","commit":"b".repeat(40)}),
    );
    assert_eq!(finished["error"], "commit_not_from_accepted_child");
    let mut req = target(&mut s, "1");
    req["section"] = json!("runs");
    let row = &read(&mut s, req)["items"][0];
    assert_eq!(row["state"], "FAILED");
    assert!(row["commit"].is_null());
    assert_eq!(row["evidence"], false);
    assert_eq!(row["reason"], "commit_not_from_accepted_child");
    assert!(!row.to_string().contains("private output"));
}

#[test]
fn run_commit_requires_a_confirmed_submission_for_this_attempt() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", goal());
    let leader = internal(&mut s, W::Next);
    complete(
        &mut s,
        &leader,
        json!({"action":"wait","note":"review",
        "actions":[{"action":"create","owner":"2","outcome":"check","scope":"t","acceptance":"verified"}]}),
    );
    let job = internal(&mut s, W::Next);
    let run = job["run"].as_str().unwrap().to_owned();
    let mut req = target(&mut s, "2");
    req["section"] = json!("runs");
    let commit = "a".repeat(40);
    internal(
        &mut s,
        W::Stage {
            run: run.clone(),
            result: json!({"action":"submit","evidence":"private output","commit":commit}),
        },
    );
    let pending = &read(&mut s, req.clone())["items"][0];
    assert_eq!(pending["state"], "FINISHING");
    assert!(pending["commit"].is_null());
    assert_eq!(pending["evidence"], false);
    internal(&mut s, W::Finish { run: run.clone() });
    let submitted = &read(&mut s, req.clone())["items"][0];
    assert_eq!(submitted["state"], "SUBMITTED");
    assert_eq!(submitted["commit"], commit);
    assert_eq!(submitted["evidence"], true);
    assert!(!submitted.to_string().contains("private output"));
    f.db()
        .execute(
            "DELETE FROM work_log WHERE request_id='internal:finish-'||?",
            [run],
        )
        .unwrap();
    let unknown = &read(&mut s, req)["items"][0];
    assert_eq!(unknown["state"], "UNKNOWN");
    assert!(unknown["commit"].is_null());
    assert_eq!(unknown["evidence"], false);
}

#[test]
fn order_pages_are_filter_bound_and_do_not_shift_on_insert() {
    let f = Fixture::new();
    let mut s = f.open();
    let mut req = target(&mut s, "1");
    req["section"] = json!("orders");
    req["limit"] = json!(2);
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..5 {
        ids.insert(
            write(&mut s, "demo", goal())["id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let mut page = read(&mut s, req.clone());
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    let cursor = page["next_cursor"].clone();
    assert!(cursor.is_string());
    write(&mut s, "demo", goal());
    loop {
        for row in page["items"].as_array().unwrap() {
            assert!(ids.remove(row["order_id"].as_str().unwrap()));
        }
        if page["next_cursor"].is_null() {
            break;
        }
        req["cursor"] = page["next_cursor"].clone();
        page = read(&mut s, req.clone());
    }
    assert!(ids.is_empty());
    req["q"] = json!("parse");
    req["cursor"] = cursor;
    denied(&mut s, req.clone());
    req.as_object_mut().unwrap().remove("cursor");
    req["state"] = json!("CANCELLED");
    assert_eq!(read(&mut s, req.clone())["items"], json!([]));
    req["state"] = json!("READY");
    req["from_ms"] = json!(4102444800000i64);
    assert_eq!(read(&mut s, req)["items"], json!([]));
}

#[test]
fn order_cursor_expires_when_its_anchor_moves_behind_unread_orders() {
    check_closed_order_cursor(1);
}

#[test]
fn order_cursor_expires_when_an_earlier_order_moves_past_its_anchor() {
    check_closed_order_cursor(0);
}

fn check_closed_order_cursor(index: usize) {
    let f = Fixture::new();
    let mut s = f.open();
    let mut req = target(&mut s, "1");
    req["section"] = json!("orders");
    req["limit"] = json!(2);
    for _ in 0..5 {
        write(&mut s, "demo", goal());
    }
    let first = read(&mut s, req.clone());
    let moved = &first["items"][index]["order_id"];
    write(&mut s, "demo", json!({"action":"cancel","id":moved}));
    req["cursor"] = first["next_cursor"].clone();
    let error = s
        .execute_control(ControlCommand::Work(delegation(req.clone())))
        .expect_err("reordered results must invalidate the cursor");
    assert_eq!(error.code(), "stale_people_cursor");

    req.as_object_mut().unwrap().remove("cursor");
    let mut ids = std::collections::BTreeSet::new();
    loop {
        let page = read(&mut s, req.clone());
        for row in page["items"].as_array().unwrap() {
            assert!(ids.insert(row["order_id"].as_str().unwrap().to_owned()));
        }
        if page["next_cursor"].is_null() {
            assert_eq!(page["items"][0]["order_id"], *moved);
            break;
        }
        req["cursor"] = page["next_cursor"].clone();
    }
    assert_eq!(ids.len(), 5);
}

#[test]
fn reports_are_scoped_after_the_cursor_advances_but_messages_stay_private() {
    let f = Fixture::new();
    let mut s = f.open();
    let who = target(&mut s, "1");
    s.execute(
        "1",
        &json!({"op":"send","to":"0","request_id":"local-report","payload":"private-report-text"}),
    )
    .unwrap();
    s.execute(
        "1",
        &json!({"op":"send","to":"2","request_id":"private-mail","payload":"mail-body"}),
    )
    .unwrap();
    let before = read(&mut s, who.clone());
    assert_eq!(before["reports"].as_array().unwrap().len(), 1);
    assert!(!before.to_string().contains("private-report-text"));
    assert!(!before.to_string().contains("mail-body"));
    internal(&mut s, delegation(json!({"action":"tick"})));
    let after = read(&mut f.open(), who);
    assert_eq!(after["reports"], before["reports"]);
    f.db()
        .execute(
            "UPDATE person_profiles SET identity='replacement' WHERE agent='1'",
            [],
        )
        .unwrap();
    let new = target(&mut s, "1");
    assert_eq!(read(&mut s, new)["reports"], json!([]));
}

#[test]
fn meeting_runs_link_the_work_order_instead_of_a_cell_and_show_only_verified_effort() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let root = write(&mut s, "a", goal());
    let instance = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let mut open = json!({"action":"meeting.preview","expected_instance":instance,
        "goal":root["id"],"question":"When?","topic":"Proposed release","impact":"Publication deadline","options":["Today","Tomorrow"]});
    let preview = user(&mut s, "a", open.clone());
    open["action"] = json!("meeting.open");
    open["preview"] = preview["preview"].clone();
    let meeting = write(&mut s, "a", open);
    let run = internal(&mut s, W::Next);
    assert_eq!(run["meeting"]["stage"], "ready");
    complete(&mut s, &run, json!({"action":"ready"}));
    let mut who = target(&mut s, run["owner"].as_str().unwrap());
    who["section"] = json!("runs");
    let old = read(&mut s, who.clone());
    assert_eq!(old["items"][0]["state"], "RECORDED");
    assert_eq!(old["items"][0]["order_id"], root["id"]);
    assert_eq!(old["items"][0]["meeting_id"], meeting["meeting_id"]);
    assert!(old["items"][0]["reported_effort"].is_null());
    f.db().execute("UPDATE run_environments SET claim=json_set(claim,'$.requested_effort','high'),session=? WHERE run=?",
        params![json!({"sent_effort":"high","effort":"medium","effort_status":"mismatch","raw":"never expose"}).to_string(),run["run"].as_str().unwrap()]).unwrap();
    let record = read(&mut s, who);
    let item = &record["items"][0];
    assert_eq!(item["effort"], "high");
    assert_eq!(item["sent_effort"], "high");
    assert_eq!(item["reported_effort"], "medium");
    assert_eq!(item["effort_status"], "mismatch");
    assert!(!record.to_string().contains("never expose"));
}

#[test]
fn a_reused_owner_number_never_inherits_active_or_closed_history() {
    let f = Fixture::new();
    let mut s = f.open();
    let a = write(&mut s, "demo", goal());
    let b = write(&mut s, "demo", goal());
    write(&mut s, "demo", json!({"action":"cancel","id":b["id"]}));
    let old = target(&mut s, "1");
    assert_eq!(
        read(&mut s, old.clone())["items"].as_array().unwrap().len(),
        2
    );
    f.db()
        .execute(
            "UPDATE person_profiles SET identity='replacement' WHERE agent='1'",
            [],
        )
        .unwrap();
    denied(&mut s, old);
    let new = target(&mut s, "1");
    let data = read(&mut s, new);
    assert!(data["current"].is_null());
    assert_eq!(data["counts"]["cancelled"], 0);
    assert_eq!(data["items"], json!([]));
    let board = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(board["orders"][0]["id"], a["id"]);
    // A recorded identity mismatch overrides even a live root's leader fallback.
    let history = crate::overview::overview(
        &mut s,
        json!({"view":"orders","project":"demo","instance":board["instance"]}),
    );
    let cards = history["items"].as_array().unwrap();
    assert_eq!(cards.len(), 2);
    for card in cards {
        assert_eq!(card["owner_verified"], false);
        assert!(card["person"].is_null());
    }
}

#[test]
fn observations_follow_the_selected_role_and_never_copy_opaque_host_fields() {
    let f = Fixture::new();
    let mut s = f.open();
    let person = target(&mut s, "1");
    let uid = read(&mut s, person.clone())["appointments"][0]["instance"].clone();
    let observation = json!({"harness":"codex","requested":null,"report":{"model":"host-native","sent_effort":"medium","effort":"high","effort_status":"mismatch","private":"opaque host response"}});
    f.db()
        .execute(
            "INSERT INTO role_observations VALUES(?,?,?)",
            params![uid.as_str().unwrap(), "1", observation.to_string()],
        )
        .unwrap();
    let data = read(&mut s, person.clone());
    let runtime = &data["appointments"][0]["runtime"];
    assert_eq!(runtime["actual"], "host-native");
    assert_eq!(runtime["effort_status"], "mismatch");
    assert_eq!(runtime["reported_effort"], "high");
    assert!(!data.to_string().contains("opaque host response"));
    f.db()
        .execute(
            "UPDATE role_observations SET body=json_set(body,'$.requested','old-model')",
            [],
        )
        .unwrap();
    let stale = read(&mut s, person);
    assert!(stale["appointments"][0]["runtime"]["reported_effort"].is_null());
}
