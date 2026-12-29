//! Real mailbox transitions with opaque test data. No host is started.
use super::*;

fn open(s: &mut Store) -> Value {
    let addr = address::role(&s.db, "0", "manager", None).unwrap().address;
    let page = list(&s.db, &json!({"to":addr})).unwrap();
    s.secretary(&json!({"action":"personal.send","request_id":"direct-v2",
        "text":mint_random_hex(16).unwrap(),"dispatch_protocol":2,
        "to":page["peer"]["address"],"fingerprint":page["model"]["fingerprint"]}))
        .unwrap();
    launch(&s.db, "direct-v2").unwrap()
}

fn invoke(s: &mut Store, t: &Value, tool: &str, args: Value) -> Result<Value> {
    Ok(s.secretary(
        &json!({"action":"personal.tool","request_id":t["request_id"],"attempt":t["starts"],
          "actor":t["to"]["id"],"tool":tool,"args":args}),
    )?
    .value)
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
        let mut s = appointment_store();
        s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
        appoint(&s, 2);
        bind_chat(&s.db);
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
