//! Real mailbox transitions with opaque test data. No host is started.
use super::*;
mod next_claim;
mod organization;

fn open(s: &mut Store) -> Value {
    open_direct(s, "direct-v2", "manager", None)
}

pub(in crate::store::work::personal::tests) fn open_direct(
    s: &mut Store,
    key: &str,
    role: &str,
    project: Option<&str>,
) -> Value {
    let addr = address::role(&s.db, "0", role, project).unwrap().address;
    let page = list(&s.db, &json!({"to":addr})).unwrap();
    s.secretary(&json!({"action":"personal.send","request_id":key,
        "text":mint_random_hex(16).unwrap(),"dispatch_protocol":2,
        "to":page["peer"]["address"],"fingerprint":page["model"]["fingerprint"]}))
        .unwrap();
    launch(&s.db, key).unwrap()
}

fn invoke(s: &mut Store, t: &Value, tool: &str, args: Value) -> Result<Value> {
    Ok(s.secretary(
        &json!({"action":"personal.tool","request_id":t["request_id"],"attempt":t["starts"],
          "actor":t["to"]["id"],"tool":tool,"args":args}),
    )?
    .value)
}

#[test]
fn organization_manager_can_be_appointed_before_any_project() {
    let mut s = manager_candidate();
    start(&s.db);
    let offer = call(
        &s.db,
        "chat_assignment",
        json!({"action":"appoint","person":"8921"}),
    );
    assert!(offer["request"].is_string(), "{offer}");
    let r = requests::get(&s.db, offer["request"].as_str().unwrap()).unwrap();
    assert_eq!(r["effect"]["policy"]["scope"], "organization");
    assert!(director::appointment(&s.db).unwrap()["agent"].is_null());
    end_chat(&s.db, "long");
    s.secretary(
        &json!({"action":"personal.decide","id":r["id"],"revision":r["revision"],
        "decision":"approve","review_id":r["review_id"]}),
    )
    .unwrap();
    let done = s
        .secretary(&json!({"action":"personal.perform","id":r["id"]}))
        .unwrap()
        .value;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["result"]["scope"], "organization");
    assert_eq!(done["receipt_summary"]["after"]["scope"], "organization");
    let office = director::appointment(&s.db).unwrap();
    assert_eq!(office["policy"]["projects"], json!({}));
    assert!(director::authority::in_term(&office["policy"], now_ms()));
    bind_chat(&s.db);
    let t = open(&mut s);
    team(&mut s, "delta");
    let refs = invoke(&mut s, &t, "chat_lookup", json!({"view":"projects"})).unwrap();
    assert_eq!(refs["total"], 0);
    let current = director::appointment(&s.db).unwrap();
    assert_eq!(current["epoch"], office["epoch"]);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    assert!(director::authority::permits_dispatch(
        &current["policy"],
        "delta",
        &uid,
        now_ms()
    ));
    assert!(!director::authority::permits_dispatch(
        &current["policy"],
        "delta",
        "old",
        now_ms()
    ));
    finish(&s.db, &json!({"action":"personal.finish","request_id":"direct-v2","reason":"service_interrupted"})).unwrap();
    let next = open_direct(&mut s, "next", "manager", None);
    let refs = invoke(&mut s, &next, "chat_lookup", json!({"view":"projects"})).unwrap();
    assert_eq!(refs["items"][0]["project_ref"], uid);
}

#[test]
fn organization_manager_renewal_preserves_the_reviewed_scope() {
    for organization in [false, true] {
        let mut s = appointment_store();
        let mut req = json!({"action":"appoint","agent":"8921","epoch":0,"level":1});
        if organization {
            req["scope"] = json!("organization");
        } else {
            req["projects"] = json!(["delta"]);
        }
        s.director(&req, None, None).unwrap();
        let terms = director::appointment_terms(&s.db).unwrap();
        start(&s.db);
        let offer = call(
            &s.db,
            "chat_assignment",
            json!({"action":"appoint","person":"8921","days":7}),
        );
        let r = requests::get(&s.db, offer["request"].as_str().unwrap()).unwrap();
        let mut proposed = r["effect"]["policy"].clone();
        assert!(proposed
            .as_object_mut()
            .unwrap()
            .remove("expires_ms")
            .unwrap()
            .is_number());
        assert_eq!(proposed, terms["policy"]);
    }
}

#[test]
fn organization_manager_expansion_is_explicit_and_pending_review() {
    let s = officer(2);
    let original = director::appointment(&s.db).unwrap();
    start(&s.db);
    let args = json!({"action":"appoint","person":"8921","scope":"organization"});
    assert_eq!(
        requests::safe_args("chat_assignment", &args),
        Some(args.clone())
    );
    let offer = call(&s.db, "chat_assignment", args);
    let r = requests::get(&s.db, offer["request"].as_str().unwrap()).unwrap();
    assert_eq!(r["effect"]["before"], original);
    assert_eq!(r["effect"]["policy"]["scope"], "organization");
    assert_eq!(director::appointment(&s.db).unwrap(), original);
}

#[test]
fn organization_manager_rejects_ambiguous_or_relation_only_mandates() {
    let mut s = appointment_store();
    for mut req in [
        json!({"scope":"organization","projects":["delta"]}),
        json!({"scope":"organization","project":"delta"}),
        json!({"projects":["delta"],"project":"delta"}),
        json!({"projects":["delta"],"project":null}),
        json!({"scope":"organization","level":3}),
        json!({"scope":"other"}),
        json!({"projects":[]}),
    ] {
        req["action"] = json!("appoint");
        req["agent"] = json!("8921");
        req["epoch"] = json!(0);
        assert!(s.director(&req, None, None).is_err());
        assert_eq!(director::appointment(&s.db).unwrap()["epoch"], 0);
    }
}

#[test]
fn direct_manager_directory_only_includes_in_term_instances_and_members() {
    let mut s = officer(2);
    s.execute_control(ControlCommand::CreateProject {
        name: "private".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    let hidden = knowledge::uid(&s.db, "private").unwrap();
    let t = open(&mut s);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    assert_eq!(t["dispatch_role"], "manager");
    let refs = invoke(&mut s, &t, "chat_lookup", json!({"view":"projects"})).unwrap();
    assert_eq!(refs["total"], 1, "{refs}");
    assert!(refs.get("board_version").is_none());
    assert_eq!(refs["items"][0]["project_ref"], uid);
    assert!(!refs.to_string().contains(&hidden));
    let people = invoke(
        &mut s,
        &t,
        "chat_lookup",
        json!({"view":"people","project_ref":uid}),
    )
    .unwrap();
    assert_eq!(people["total"], 2);
    assert!(people["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == "8382" && m["assignee_ref"].is_string()));
    for view in [
        "people",
        "coordination",
        "reports",
        "progress",
        "meetings",
        "candidates",
    ] {
        assert!(invoke(
            &mut s,
            &t,
            "chat_lookup",
            json!({"view":view,"project_ref":hidden})
        )
        .is_err());
        let result = invoke(
            &mut s,
            &t,
            "chat_lookup",
            json!({"view":view,"project_ref":uid}),
        )
        .unwrap();
        assert_eq!(result["state"], "verified");
        assert_eq!(result["board_version"], board(&s.db).version, "{view}");
        assert!(!result.to_string().contains(&hidden));
    }
    assert!(receipt(&s.db, "direct-v2").unwrap()["review_required"].is_null());
    appoint(&s, 2);
    assert!(invoke(&mut s, &t, "chat_lookup", json!({"view":"projects"})).is_err());
}

#[test]
fn direct_manager_catalog_and_store_exclude_appointments_and_arbitrary_candidates() {
    let mut s = officer(2);
    let t = open(&mut s);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let tools = catalog::personal_chat_tools("direct_manager", true, true);
    for name in [
        "chat_goal",
        "chat_question",
        "chat_lookup",
        "chat_meeting",
        "chat_staffing",
        "chat_coordination",
    ] {
        assert!(tools.iter().any(|tool| tool["name"] == name));
    }
    assert!(!tools
        .iter()
        .any(|tool| tool["name"] == "manager_submit" || tool["name"] == "chat_assignment"));
    for (tool, args) in [
        (
            "chat_assignment",
            json!({"action":"leader","project_ref":uid}),
        ),
        ("chat_staffing", json!({"action":"hire","project_ref":uid})),
        (
            "chat_staffing",
            json!({"action":"recommend","project_ref":uid,"candidate_ref":"8382"}),
        ),
        ("chat_meeting", json!({"action":"decide","project_ref":uid})),
        (
            "chat_coordination",
            json!({"action":"move","conflict_ref":"fake","project_ref":uid}),
        ),
        (
            "chat_coordination",
            json!({"action":"wait","conflict_ref":"fake","project_ref":uid,"priority":10}),
        ),
        ("chat_lookup", json!({"view":"history"})),
        ("manager_submit", json!({"operation_id":"fake"})),
    ] {
        assert!(invoke(&mut s, &t, tool, args).is_err(), "{tool}");
    }
    assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_sources"), 0);
    assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
    let tools = catalog::personal_chat_tools("direct_manager", true, false);
    assert!(tools
        .iter()
        .all(|t| matches!(t["name"].as_str(), Some("chat_lookup" | "chat_question"))));
}

#[test]
fn direct_manager_hold_keeps_the_member_reference_and_reports_the_blocker() {
    let mut s = officer(2);
    let t = open(&mut s);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let members = invoke(
        &mut s,
        &t,
        "chat_lookup",
        json!({"view":"people","project_ref":uid}),
    )
    .unwrap();
    let member = members["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "8382")
        .unwrap();
    let args = json!({"action":"create","project_ref":uid,"outcome":mint_random_hex(16).unwrap(),
        "assignee_ref":member["assignee_ref"],"dispatch":"hold","work_kind":"read_only"});
    let data = s
        .secretary(
            &json!({"action":"personal.tool","request_id":t["request_id"],"attempt":t["starts"],
          "actor":t["to"]["id"],"tool":"chat_goal","args":args,"finish_handoff":true}),
        )
        .unwrap()
        .value;
    assert_eq!(data["handoff_finished"], true, "{data}");
    assert_eq!(data["execution"], "hold");
    assert_eq!(data["claimed"], false);
    let before = receipt(&s.db, field(&t, "request_id").unwrap()).unwrap();
    let message = field(&before, "answer").unwrap();
    assert!(
        message.contains("LOCKED") && message.contains("hold") && !message.contains("READY"),
        "{message}"
    );
    recover(&s.db).unwrap();
    let b = board(&s.db);
    assert_eq!(b.orders.len(), 1);
    let order = &b.orders[0];
    assert_eq!(data["goal"], order.id);
    assert_eq!(order.owner, "8381");
    assert_eq!(
        order.dispatch_scope.as_ref().unwrap().assignee.as_deref(),
        Some("8382")
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
        ),
        0
    );
    assert_eq!(count(&s.db, "SELECT count(*) FROM work_runs"), 0);
}

#[test]
fn direct_manager_goal_goes_to_the_leader_and_never_reserves_its_own_office() {
    for level in [0, 1, 2] {
        let mut s = officer(level);
        let t = open(&mut s);
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let args = json!({"action":"create","project_ref":uid,"outcome":mint_random_hex(16).unwrap(),"work_kind":"read_only"});
        let result = invoke(&mut s, &t, "chat_goal", args);
        if level == 2 {
            let data = result.unwrap();
            assert!(data["goal"].is_string(), "{data}");
            assert_eq!(board(&s.db).orders[0].owner, "8381");
        } else {
            assert!(!result.is_ok_and(|r| r["goal"].is_string()));
            assert!(invoke(
                &mut s,
                &t,
                "chat_staffing",
                json!({"action":"recommend","project_ref":uid,"candidate_ref":"unknown"})
            )
            .is_err());
        }
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM dispatch_actions WHERE action='manager'"
            ),
            0
        );
    }
}

#[test]
fn direct_manager_meeting_revalidates_the_appointment_and_replays_one_decision() {
    for expire in [false, true] {
        let mut s = configured_manager();
        appoint(&s, 2);
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let version = board(&s.db).version;
        let tx = s.db.transaction().unwrap();
        let goal=Store::work_tx(&tx,"delta","0",&json!({"action":"create","request_id":mint_random_hex(16).unwrap(),"version":version,
          "expected_instance":uid,"scope":"P","acceptance":"A","outcome":mint_random_hex(8).unwrap()}),None).unwrap().value;
        tx.commit().unwrap();
        let t = open(&mut s);
        let args = json!({"action":"open","project_ref":uid,"goal":goal["id"],"topic":"T","impact":"I","question":"Q","options":["A","B"]});
        let a = invoke(&mut s, &t, "chat_meeting", args.clone()).unwrap();
        assert_eq!(a["state"], "needs_review", "{a}");
        assert_eq!(
            invoke(&mut s, &t, "chat_meeting", args).unwrap()["request"],
            a["request"]
        );
        assert_eq!(count(&s.db, "SELECT count(*) FROM requirement_meetings"), 0);
        let q = requests::get(&s.db, field(&a, "request").unwrap()).unwrap();
        let approve = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"decision":"approve","review_id":q["review_id"]});
        if expire {
            appoint(&s, 2);
            assert!(s.secretary(&approve).is_err());
            assert_eq!(count(&s.db, "SELECT count(*) FROM requirement_meetings"), 0);
        } else {
            let response = s.secretary(&approve).unwrap().value;
            assert!(response["meeting_id"].is_string(), "{response}");
            assert_eq!(
                s.secretary(&approve).unwrap().value["meeting_id"],
                response["meeting_id"]
            );
            assert_eq!(count(&s.db, "SELECT count(*) FROM requirement_meetings"), 1);
            let meetings = invoke(
                &mut s,
                &t,
                "chat_lookup",
                json!({"view":"meetings","project_ref":uid}),
            )
            .unwrap();
            assert_eq!(meetings["items"][0]["meeting_id"], response["meeting_id"]);
            assert!(meetings["items"][0]["question"].is_null());
        }
    }
}

fn configured_manager() -> Store {
    let mut s = appointment_store();
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    bind_chat(&s.db);
    s
}

#[test]
fn direct_manager_can_only_nominate_a_currently_delegated_idle_candidate() {
    for withdraw in [true, false] {
        let mut s = configured_manager();
        appoint(&s, 2);
        for id in ["8922", "8923"] {
            s.execute_control(ControlCommand::SpawnAgent {
                id: id.into(),
                name: id.into(),
                token_hash: sha256_hex(id),
                credentials_path: "/unused".into(),
            })
            .unwrap();
        }
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let manager = director::appointment(&s.db).unwrap();
        let staffing = |s: &mut Store, plan: Value| {
            let mut req = json!({"action":"staffing","installed":["pi","codex"],"input":{
                "action":"staffing","step":"preview","project":"delta","expected_instance":uid,"plan":plan}});
            let v = s.secretary(&req).unwrap().value;
            req["input"]["step"] = json!("apply");
            req["input"]["review_id"] = v["review_id"].clone();
            req["input"]["request_id"] = json!(mint_random_hex(16).unwrap());
            s.secretary(&req).unwrap().value
        };
        let mandate = staffing(
            &mut s,
            json!({"kind":"delegate","agent":"8921","epoch":manager["epoch"],
            "roles":["tester"],"pool":[{"agent":"8922","harness":"pi"}]}),
        );
        let t = open(&mut s);
        let candidates = invoke(
            &mut s,
            &t,
            "chat_lookup",
            json!({"view":"candidates","project_ref":uid}),
        )
        .unwrap();
        assert_eq!(candidates["total"], 1, "{candidates}");
        assert_eq!(candidates["items"][0]["id"], "8922");
        assert!(!candidates.to_string().contains("\"8923\""));
        let query = invoke(
            &mut s,
            &t,
            "chat_question",
            json!({"question":"Q","choices":["A","B"]}),
        )
        .unwrap();
        let answer=s.secretary(&json!({"action":"personal.decide","id":query["request"],"revision":query["revision"],
            "decision":"answer","choices":[1]})).unwrap().value;
        finish(
            &s.db,
            &json!({"request_id":t["request_id"],"attempt":t["starts"],"answer":"R"}),
        )
        .unwrap();
        let child = launch(&s.db, field(&answer, "resume_id").unwrap()).unwrap();
        let args = json!({"action":"recommend","project_ref":uid,"candidate_ref":candidates["items"][0]["candidate_ref"]});
        let r = invoke(&mut s, &child, "chat_staffing", args.clone()).unwrap();
        assert_eq!(r["state"], "needs_review");
        assert_eq!(r["root_question_id"], query["request"]);
        assert_eq!(
            invoke(&mut s, &child, "chat_staffing", args).unwrap()["request"],
            r["request"]
        );
        database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
        let q = requests::get(&s.db, field(&r, "request").unwrap()).unwrap();
        let approve = json!({"action":"personal.decide","decision":"approve","id":q["id"],"revision":q["revision"],"review_id":q["review_id"]});
        if withdraw {
            staffing(
                &mut s,
                json!({"kind":"delegate.stop","delegation_id":mandate["delegation_id"]}),
            );
            assert!(s.secretary(&approve).is_err());
        } else {
            let result = s.secretary(&approve).unwrap().value;
            assert_eq!(result["state"], "recommendation_recorded");
            assert_eq!(result["roster_changed"], false);
        }
        assert_eq!(board(&s.db).seats.len(), 2);
        assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_call_items"), 1);
    }
}

fn change(s: &mut Store, project: &str, mut req: Value) -> Value {
    let tx = s.db.transaction().unwrap();
    let p = Store::query_project(&tx, project).unwrap().unwrap();
    req["version"] = json!(Board::load(&tx, &p).unwrap().version);
    req["request_id"] = json!(mint_random_hex(8).unwrap());
    let value = Store::work_tx(&tx, project, "0", &req, None).unwrap().value;
    tx.commit().unwrap();
    value
}

fn create_project(s: &mut Store, name: &str) {
    s.execute_control(ControlCommand::CreateProject {
        name: name.into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
}

pub(in crate::store::work::personal::tests) fn add_project(s: &mut Store, name: &str) {
    create_project(s, name);
    for op in [
        json!({"action":"enable"}),
        json!({"action":"join","agent":"8381","harness":"codex"}),
        json!({"action":"join","agent":"8382","harness":"codex"}),
        json!({"action":"leader","agent":"8381"}),
    ] {
        change(s, name, op);
    }
}

fn competing_goals(s: &mut Store, projects: &[&str], alternative: bool) -> String {
    let text = mint_random_hex(16).unwrap();
    for &name in projects {
        change(s, name, json!({"action":"automatic","on":true}));
        let root = change(
            s,
            name,
            json!({"action":"create","outcome":text,"scope":"S","acceptance":"A"}),
        );
        if alternative && name == "delta" {
            change(
                s,
                name,
                json!({"action":"create","outcome":text,"scope":"S","acceptance":"A","parent":root["id"],"owner":"8382"}),
            );
        }
    }
    text
}

#[test]
fn direct_manager_coordination_requires_both_appointments_a_live_link_and_unchanged_boards() {
    check_coordination(true);
    check_coordination(false);
}

fn check_coordination(organization: bool) {
    let mut s = configured_manager();
    if organization {
        s.director(
            &json!({"action":"appoint","agent":"8921","epoch":0,"scope":"organization"}),
            None,
            None,
        )
        .unwrap();
    }
    add_project(&mut s, "omega");
    let text = competing_goals(&mut s, &["delta", "omega"], true);
    if !organization {
        s.director(
            &json!({"action":"appoint","agent":"8921","epoch":0,"projects":["delta","omega"]}),
            None,
            None,
        )
        .unwrap();
    }
    let t = open(&mut s);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let view = |s: &mut Store| {
        invoke(
            s,
            &t,
            "chat_lookup",
            json!({"view":"coordination","project_ref":uid}),
        )
        .unwrap()
    };
    let overview =
        |s: &mut Store| invoke(s, &t, "chat_lookup", json!({"view":"coordination"})).unwrap();
    let unseen = view(&mut s);
    assert_eq!(overview(&mut s)["items"], unseen["items"]);
    assert_eq!(unseen["items"][0]["blocked"], true, "{unseen}");
    assert!(!unseen.to_string().contains("omega"));
    let grant = |s: &mut Store| {
        change(
            s,
            "delta",
            json!({"action":"relation.grant","module":"M","applies_to":"V",
        "provider":"omega","permissions":["report","receipt"],"expires_ms":now_ms()+60_000}),
        )
    };
    let first = grant(&mut s);
    let related = view(&mut s);
    assert_eq!(related["items"][0]["runnable"], true, "{related}");
    let all = overview(&mut s);
    assert_eq!(all["total"], 1);
    assert_eq!(all["items"], related["items"]);
    assert_eq!(all["items"][0]["project_ref"], uid);
    assert!(!related.to_string().contains(&text));
    let op = |row: &Value| json!({"action":"move","project_ref":uid,"conflict_ref":row["items"][0]["conflict_ref"]});
    change(
        &mut s,
        "delta",
        json!({"action":"relation.revoke","id":first["id"]}),
    );
    assert!(invoke(&mut s, &t, "chat_coordination", op(&related)).is_err());
    grant(&mut s);
    let again = view(&mut s);
    assert_ne!(
        again["items"][0]["conflict_ref"],
        related["items"][0]["conflict_ref"]
    );
    change(&mut s, "omega", json!({"action":"priority","priority":5}));
    assert!(invoke(&mut s, &t, "chat_coordination", op(&again)).is_err());
    let live = overview(&mut s);
    if organization {
        create_project(&mut s, "unrelated");
        assert_eq!(overview(&mut s)["items"], live["items"]);
    }
    let before = board(&s.db);
    let mut wait = op(&live);
    wait["action"] = json!("wait");
    wait["item"] = json!(2);
    let waiting = invoke(&mut s, &t, "chat_coordination", wait).unwrap();
    assert_eq!(waiting["decision"], "wait");
    assert_eq!(board(&s.db).version, before.version);
    if organization {
        s.db.execute(
            "UPDATE projects SET status='aborted' WHERE name='unrelated'",
            [],
        )
        .unwrap();
    }
    let receipt = invoke(&mut s, &t, "chat_coordination", op(&live)).unwrap();
    assert_eq!(receipt["state"], "applied", "{receipt}");
    assert_eq!(
        invoke(&mut s, &t, "chat_coordination", op(&live)).unwrap()["operation_id"],
        receipt["operation_id"]
    );
    let after = board(&s.db);
    assert_eq!(after.version, before.version + 1);
    assert_eq!(after.priority, before.priority);
    assert_eq!(after.orders[0].id, before.orders[1].id);
    assert_eq!(after.orders[0].owner, before.orders[1].owner);
}

#[test]
fn direct_manager_order_changes_use_the_revision_observed_without_a_conflict() {
    let mut s = officer(2);
    for i in 0..2 {
        s.work_request("delta","0",&json!({"action":"create","request_id":mint_random_hex(8).unwrap(),
            "version":board(&s.db).version,"outcome":mint_random_hex(8).unwrap(),"scope":format!("s{i}"),"acceptance":"a"})).unwrap();
    }
    let t = open(&mut s);
    let refs = invoke(&mut s, &t, "chat_lookup", json!({"view":"projects"})).unwrap();
    let uid = &refs["items"][0]["project_ref"];
    let lookup = |s: &mut Store, view: &str| {
        invoke(s, &t, "chat_lookup", json!({"view":view,"project_ref":uid})).unwrap()
    };
    assert_eq!(lookup(&mut s, "coordination")["total"], 0);
    let progress = lookup(&mut s, "progress");
    assert_eq!(progress["total"], 2);
    let item = &progress["items"][1];
    let moved=invoke(&mut s,&t,"chat_order",json!({"action":"move","project_ref":uid,
        "order_id":item["order_id"],"revision":item["revision"],"position":1,"board_version":progress["board_version"]})).unwrap();
    assert_eq!(moved["state"], "done");
    assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
    assert_eq!(board(&s.db).orders[0].id, item["order_id"]);
    let mut priority = json!({"action":"priority","project_ref":uid,"priority":77,"board_version":progress["board_version"]});
    let before = board(&s.db);
    assert_eq!(
        invoke(&mut s, &t, "chat_order", priority.clone())
            .unwrap_err()
            .code(),
        "stale_work_version"
    );
    assert_eq!(board(&s.db).version, before.version);
    let current = lookup(&mut s, "people");
    assert_eq!(current["board_version"], before.version);
    priority["board_version"] = current["board_version"].clone();
    let proposed = invoke(&mut s, &t, "chat_order", priority).unwrap();
    assert_eq!(proposed["state"], "done");
    assert_eq!(count(&s.db, "SELECT count(*) FROM chat_requests"), 0);
    assert_eq!(board(&s.db).version, before.version + 1);
    assert_eq!(board(&s.db).priority, 77);
}

#[test]
fn manager_history_rechecks_metadata_and_ends_at_reappointment() {
    let mut s = officer(2);
    let t = open(&mut s);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let people = invoke(
        &mut s,
        &t,
        "chat_lookup",
        json!({"view":"people","project_ref":uid}),
    )
    .unwrap();
    let answer = mint_random_hex(16).unwrap();
    finish(
        &s.db,
        &json!({"request_id":t["request_id"],"attempt":1,"answer":answer}),
    )
    .unwrap();
    let next = open_direct(&mut s, "direct-next", "manager", None);
    assert_eq!(next["history"][0]["user"], t["prompt"]);
    assert_eq!(next["history"][0]["reply"], answer);
    assert_eq!(next["history"][0]["evidence"][0]["source"]["instance"], uid);
    assert_eq!(
        next["history"][0]["evidence"][0]["call_id"],
        people["call_id"]
    );
    let refs = next["recent_references"]["people"].as_array().unwrap();
    assert_eq!(refs.len(), 2);
    assert!(refs
        .iter()
        .any(|p| p["id"] == "8382" && p["assignee_ref"].is_string()));
    finish(
        &s.db,
        &json!({"request_id":next["request_id"],"attempt":1,"answer":mint_random_hex(16).unwrap()}),
    )
    .unwrap();
    appoint(&s, 2);
    let replaced = open_direct(&mut s, "direct-replaced", "manager", None);
    assert_eq!(replaced["history"], json!([]));
    assert_eq!(replaced["recent_references"], json!({}));
}

#[test]
fn leader_history_keeps_call_ids_without_reusing_a_one_time_read() {
    for permission in ["once", "session"] {
        let mut s = officer(2);
        let t = open_direct(&mut s, "leader-read", "leader", Some("delta"));
        let read = invoke(
            &mut s,
            &t,
            "chat_lookup",
            json!({"view":"team_names","project":"delta"}),
        )
        .unwrap();
        assert_eq!(read["state"], "waiting");
        end_chat(&s.db, "leader-read");
        requests::decide(
            &s.db,
            &json!({"id":read["request"],"revision":read["revision"],"decision":permission}),
        )
        .unwrap();
        launch(&s.db, "leader-read").unwrap();
        let answer = mint_random_hex(16).unwrap();
        finish(
            &s.db,
            &json!({"request_id":"leader-read","attempt":2,"answer":answer}),
        )
        .unwrap();
        let next = open_direct(&mut s, "leader-next", "leader", Some("delta"));
        let old = &next["history"][0];
        assert_eq!(old["user"], t["prompt"]);
        assert_eq!(old["evidence"][0]["call_id"], read["call_id"]);
        if permission == "once" {
            assert_eq!(old["reply_withheld"], "verifiable_references_only");
            assert!(!old.to_string().contains(&answer));
            assert_eq!(next["recent_references"], json!({}));
        } else {
            assert_eq!(old["reply"], answer, "{old}");
            assert_eq!(
                next["recent_references"]["people"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
        }
    }
}

#[test]
fn bound_leader_can_finish_a_held_root_on_running_and_stopped_boards() {
    for stopped in [false, true] {
        let mut s = officer(2);
        if stopped {
            change(&mut s, "delta", json!({"action":"automatic","on":false}));
        }
        let t = open_direct(&mut s, "leader-hold", "leader", Some("delta"));
        let args = json!({"action":"create","outcome":mint_random_hex(16).unwrap(),
            "dispatch":"hold","work_kind":"read_only"});
        let request = json!({"action":"personal.tool","request_id":t["request_id"],"attempt":t["starts"],
            "actor":t["to"]["id"],"tool":"chat_goal","args":args,"finish_handoff":true,"monitor":true});
        if stopped {
            let mut invalid = request.clone();
            invalid["args"]["write_scope"] = json!({"mode":"restricted","allow":["src"]});
            assert_eq!(
                s.secretary(&invalid).unwrap_err().code(),
                "read_only_goal_has_writes"
            );
            assert!(board(&s.db).orders.is_empty());
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_call_items"), 0);
        }
        let result = s.secretary(&request).unwrap().value;
        assert_eq!(result["handoff_finished"], true, "{result}");
        assert_eq!(result["execution"], "hold");
        assert_eq!(result["claimed"], false);
        let b = board(&s.db);
        assert_eq!(b.orders.len(), 1);
        assert_eq!(b.orders[0].owner, "8381");
        assert!(b.orders[0]
            .dispatch_scope
            .as_ref()
            .unwrap()
            .assignee
            .is_none());
        assert_eq!(count(&s.db, "SELECT count(*) FROM work_runs"), 0);
    }
}

#[test]
fn bound_leader_receipt_does_not_authorize_a_later_board_version() {
    for handover in [false, true] {
        let mut s = officer(2);
        let t = open_direct(&mut s, "owner-turn", "leader", Some("delta"));
        let args = json!({"action":"create","outcome":mint_random_hex(16).unwrap(),
            "work_kind":"read_only","dispatch":"hold"});
        let first = invoke(&mut s, &t, "chat_goal", args.clone()).unwrap();
        assert!(first["goal"].is_string(), "{first}");
        let stored = receipt(&s.db, "owner-turn").unwrap();
        assert_eq!(stored["to"], t["to"]);
        assert_ne!(stored["issued_term"], t["to"]["term"]);
        let view = list(
            &s.db,
            &json!({"to":address::role(&s.db,"0","leader",Some("delta")).unwrap().address}),
        )
        .unwrap();
        assert!(view["leader_appointment"].is_string());
        assert_eq!(view["leader_appointment"], t["leader_appointment"]);
        assert_eq!(peer(&s.db, &t).err().unwrap().code(), "contact_changed");
        current(&s.db, &stored).unwrap();
        let update = if handover {
            json!({"action":"leader","agent":"8382"})
        } else {
            json!({"action":"automatic","on":false})
        };
        change(&mut s, "delta", update);
        let live = address::role(&s.db, "0", "leader", Some("delta"))
            .unwrap()
            .address;
        let current_page = list(&s.db, &json!({"to":live})).unwrap();
        assert_eq!(
            current_page["leader_appointment"] == t["leader_appointment"],
            !handover
        );
        assert!(list(&s.db, &json!({"to":view["peer"]["address"]})).is_err());
        assert_eq!(
            invoke(&mut s, &t, "chat_goal", args).unwrap_err().code(),
            "contact_changed"
        );
        assert_eq!(board(&s.db).orders.len(), 1);
    }
}

#[test]
fn bound_leader_batch_tracks_the_last_issued_board_term() {
    for close in [true, false] {
        let mut s = officer(2);
        let key = "leader-batch";
        let t = open_direct(&mut s, key, "leader", Some("delta"));
        let item = || json!({"outcome":mint_random_hex(16).unwrap(),"work_kind":"read_only","dispatch":"hold"});
        let args = json!({"action":"create","items":[item(),item()]});
        let batch = s
            .secretary(&json!({"action":"personal.tool","request_id":key,
            "attempt":t["starts"],"actor":t["to"]["id"],"tool":"chat_goal",
            "args":args,"finish_handoff":close}))
            .unwrap()
            .value;
        let results = batch["items"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_ne!(results[0]["goal"], results[1]["goal"]);
        let lookup = json!({"action":"personal.receipt","request_id":key});
        let turn = s.secretary(&lookup).unwrap().value;
        assert_eq!(turn["to"], t["to"]);
        let request = json!({"action":"personal.send","to":t["to"],"request_id":key,"text":t["text"],
            "fingerprint":t["model"]["fingerprint"],"dispatch_protocol":2});
        let replay = s.secretary(&request).unwrap().value;
        assert_eq!(replay["replay"], true);
        assert_eq!(replay["to"], t["to"]);
        let mut new = request.clone();
        new["request_id"] = json!("fresh-leader-batch");
        assert_eq!(s.secretary(&new).err().unwrap().code(), "contact_changed");
        let fresh = address::role(&s.db, "0", "leader", Some("delta")).unwrap();
        assert_eq!(turn["issued_term"], json!(fresh.address.term));
        if close {
            assert_eq!(turn["status"], "done");
            let answer = field(&turn, "answer").unwrap();
            for result in results {
                assert!(answer.contains(field(result, "goal").unwrap()));
            }
        } else {
            let replay = invoke(&mut s, &t, "chat_goal", args.clone()).unwrap();
            assert_eq!(replay["items"][0]["goal"], results[0]["goal"]);
            assert_eq!(replay["items"][1]["goal"], results[1]["goal"]);
            change(&mut s, "delta", json!({"action":"automatic","on":false}));
            assert_eq!(
                invoke(&mut s, &t, "chat_goal", args).unwrap_err().code(),
                "contact_changed"
            );
        }
        if close {
            change(&mut s, "delta", json!({"action":"leader","agent":"8382"}));
        }
        for rejected in [&lookup, &request] {
            assert_eq!(
                s.secretary(rejected).err().unwrap().code(),
                "contact_changed"
            );
        }
        assert_eq!(board(&s.db).orders.len(), 2);
        assert_eq!(count(&s.db, "SELECT count(*) FROM work_runs"), 0);
    }
}

#[test]
fn bound_leader_dispatch_after_authorized_lookup() {
    for (permission, dispatch) in [
        ("once", "execute"),
        ("session", "execute"),
        ("once", "hold"),
        ("session", "hold"),
    ] {
        let mut s = officer(2);
        let key = "leader-lookup-handoff";
        let t = open_direct(&mut s, key, "leader", Some("delta"));
        let read = invoke(
            &mut s,
            &t,
            "chat_lookup",
            json!({"view":"team_members","project":"delta"}),
        )
        .unwrap();
        assert_eq!(read["state"], "waiting");
        end_chat(&s.db, key);
        requests::decide(
            &s.db,
            &json!({"id":read["request"],"revision":read["revision"],"decision":permission}),
        )
        .unwrap();
        let live = launch(&s.db, key).unwrap();
        let mut req = json!({"action":"personal.tool","request_id":key,"attempt":t["starts"],"actor":t["to"]["id"],
            "tool":"chat_goal","args":{"action":"create","outcome":mint_random_hex(16).unwrap(),
            "dispatch":dispatch,"work_kind":"read_only"},"monitor":true,"finish_handoff":true});
        assert_eq!(
            s.secretary(&req).unwrap_err().code(),
            "personal_turn_inactive"
        );
        assert!(board(&s.db).orders.is_empty());
        req["attempt"] = live["starts"].clone();
        let result = s.secretary(&req).unwrap().value;
        assert_eq!(result["handoff_finished"], true, "{result}");
        let saved = receipt(&s.db, key).unwrap();
        assert_eq!(saved["status"], "done");
        assert_eq!(saved["continuation"], live["continuation"]);
        assert_eq!(
            current(&s.db, &saved).unwrap_err().code(),
            "project_facts_changed"
        );
        assert_eq!(board(&s.db).orders.len(), 1);
        assert!(s.secretary(&req).is_err());
        assert_eq!(board(&s.db).orders.len(), 1);
    }
}
