use super::*;

fn answer(s: &mut Store, mut request: Value) -> Value {
    request["action"] = json!("work.answer");
    let result = s
        .execute_control(ControlCommand::Work(delegation(request)))
        .unwrap();
    assert!(result.events.is_empty() && result.wake.is_none());
    assert_eq!(result.value["status"], "answer");
    result.value
}

fn links_to(value: &Value, view: &str) -> bool {
    value["links"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["view"] == view)
}

#[test]
fn work_links_return_project_tasks_people_and_dependencies_without_writes() {
    let f = Fixture::new();
    let mut s = f.open();
    let uid = user(&mut s, "demo", json!({"action":"list"}))["instance"].clone();
    let mut first = goal();
    first["approval"] = json!(true);
    first["outcome"] = json!("mpa://approve?issue=untrusted");
    let pending = write(&mut s, "demo", first)["id"].clone();
    let mut next = goal();
    next["depends_on"] = json!([pending]);
    let task = write(&mut s, "demo", next)["id"].clone();
    let before = user(&mut s, "demo", json!({"action":"list"}));
    let global = answer(&mut s, json!({"topic":"attention"}));
    assert!(links_to(&global, "project"));
    assert!(links_to(&global, "order"));
    let project = answer(
        &mut s,
        json!({"topic":"decisions","project":"demo","instance":uid}),
    );
    assert!(links_to(&project, "decisions"));
    assert!(project["links"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["order_id"] == pending));
    let order = answer(
        &mut s,
        json!({"topic":"progress","project":"demo","instance":uid,"order_id":task}),
    );
    assert!(order["links"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["order_id"] == pending && v["relation"] == "dependency"));
    assert!(links_to(&order, "person"));
    let person = order["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["view"] == "person")
        .unwrap();
    let progress = answer(
        &mut s,
        json!({"topic":"progress","project":"demo","instance":uid,
        "agent_id":person["agent_id"],"identity":person["identity"]}),
    );
    assert!(links_to(&progress, "order"));
    assert!(!links_to(&progress, "approve"));
    for response in [project, order, progress] {
        for link in response["links"].as_array().unwrap() {
            assert_eq!(link["project"], "demo");
            assert_eq!(link["instance"], uid);
            assert!(link.get("action").is_none());
        }
    }
    assert_eq!(user(&mut s, "demo", json!({"action":"list"})), before);
}

#[test]
fn work_links_reject_foreign_ids_removed_scopes_and_extra_actions() {
    let f = Fixture::new();
    let mut s = f.open();
    let uid = user(&mut s, "demo", json!({"action":"list"}))["instance"].clone();
    let order = write(&mut s, "demo", goal())["id"].clone();
    let deny = |s: &mut Store, mut req: Value| {
        req["action"] = json!("work.answer");
        assert!(s
            .execute_control(ControlCommand::Work(delegation(req)))
            .is_err());
    };
    for req in [
        json!({"topic":"progress","project":"demo"}),
        json!({"topic":"progress","instance":uid}),
        json!({"topic":"progress","project":"demo","instance":"other","order_id":order}),
        json!({"topic":"progress","project":"demo","instance":uid,"agent_id":"1","identity":"former"}),
        json!({"topic":"progress","project":"demo","instance":uid,"agent_id":"1"}),
        json!({"topic":"progress","project":"demo","instance":uid,"group_id":"unknown"}),
        json!({"topic":"progress","project":"demo","instance":uid,"order_id":"mpa://approve"}),
        json!({"topic":"progress","project":"demo","instance":uid,"order_id":order,"group_id":"ungrouped"}),
        json!({"topic":"progress","project":"demo","instance":uid,"use_host":true}),
        json!({"topic":"approve","project":"demo","instance":uid,"order_id":order}),
        json!({"topic":"attention","links":[{"view":"approve"}]}),
    ] {
        deny(&mut s, req);
    }
    s.execute_control(ControlCommand::SetProjectStatus {
        project_name: "demo".into(),
        status: "aborted".into(),
    })
    .unwrap();
    deny(
        &mut s,
        json!({"topic":"progress","project":"demo","instance":uid,"order_id":order}),
    );
}

#[test]
fn work_links_follow_the_exact_meeting_and_goal_without_copying_messages() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let root = write(
        &mut s,
        "a",
        json!({"action":"create","scope":"api","outcome":"Set policy",
        "acceptance":"Tests","input_baseline":"contract-v1"}),
    )["id"]
        .clone();
    let mut request = json!({"action":"meeting.preview","expected_instance":uid,"goal":root,
        "question":"Private question","topic":"Lock policy","impact":"Login tests","options":["10 minutes","30 minutes"]});
    let preview = user(&mut s, "a", request.clone());
    request["action"] = json!("meeting.open");
    request["version"] = preview["version"].clone();
    request["preview"] = preview["preview"].clone();
    request["request_id"] = json!(mint_random_hex(10).unwrap());
    let meeting = user(&mut s, "a", request);
    let work = answer(
        &mut s,
        json!({"topic":"progress","project":"a","instance":uid,"order_id":root}),
    );
    assert!(work["links"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["view"] == "meeting" && v["id"] == meeting["meeting_id"]));
    let meeting = answer(
        &mut s,
        json!({"topic":"progress","project":"a","instance":uid,"meeting_id":meeting["meeting_id"]}),
    );
    assert_eq!(meeting["lines"][0]["title"], "Lock policy");
    assert!(!meeting.to_string().contains("Private question"));
    assert!(meeting["links"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["order_id"] == root));
}

#[test]
fn work_links_do_not_move_current_or_closed_assignment_links_to_a_reused_number() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let open = write(&mut s, "a", goal())["id"].clone();
    let closed = write(&mut s, "a", goal())["id"].clone();
    write(&mut s, "a", json!({"action":"cancel","id":closed}));
    let named = |s: &mut Store| {
        internal(
            s,
            W::Secretary {
                request: json!({
                    "action":"staffing","installed":["codex","pi"],
                    "input":{"action":"draft","project":"a","expected_instance":uid,
                    "step":"edit","request_id":"progress","text":"@1 在做什么？"}
                }),
            },
        )
    };
    let has_person = |s: &mut Store, id: &Value| {
        links_to(
            &answer(
                s,
                json!({"topic":"progress","project":"a","instance":uid,"order_id":id}),
            ),
            "person",
        )
    };
    let progress = |s: &mut Store| {
        internal(
            s,
            W::Conversation {
                request: json!({"action":"progress","project":"a","expected_instance":uid}),
                device: None,
            },
        )
    };
    assert!(progress(&mut s)["cards"][0]["display_name"].is_string());
    let original = named(&mut s);
    assert_eq!(original["reason"], "progress");
    assert_eq!(original["cards"].as_array().unwrap().len(), 2);
    assert!(has_person(&mut s, &open));
    let detail = crate::overview::overview(
        &mut s,
        json!({"view":"order","order_id":closed,"project":"a","instance":uid}),
    );
    assert!(detail["order"]["person"].is_null());
    let reply = answer(
        &mut s,
        json!({"topic":"progress","project":"a","instance":uid,"order_id":closed}),
    );
    let owners: Vec<_> = reply["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|link| link["view"] == "person")
        .collect();
    assert_eq!(owners.len(), 1);
    let owner = owners[0];
    assert_eq!(owner["relation"], "historical_owner");
    assert_eq!(owner["identity"], original["people"][0]["identity"]);
    assert_eq!(owner["agent_id"], "1");
    assert_eq!(owner["instance"], uid);
    assert!(owner.get("role").is_none());
    assert!(links_to(
        &answer(
            &mut s,
            json!({"topic":"progress","project":"a","instance":uid,
        "agent_id":owner["agent_id"],"identity":owner["identity"]}),
        ),
        "order"
    ));
    f.db()
        .execute(
            "UPDATE person_profiles SET identity='replacement' WHERE agent='1'",
            [],
        )
        .unwrap();
    let replacement = named(&mut s);
    assert_eq!(replacement["people"][0]["identity"], "replacement");
    assert_eq!(replacement["cards"], json!([]));
    let after = progress(&mut s);
    let cards = after["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 2);
    assert!(cards.iter().all(|card| card["display_name"].is_null()));
    assert!(!has_person(&mut s, &open));
    assert!(!has_person(&mut s, &closed));
}

#[test]
fn work_links_filter_attention_consistently_and_show_all_group_blockers() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let first = write(&mut s, "a", goal())["id"].clone();
    let mut dependent = goal();
    dependent["depends_on"] = json!([first]);
    let second = write(&mut s, "a", dependent)["id"].clone();
    let page = internal(
        &mut s,
        delegation(
            json!({"action":"groups.detail","group_id":"ungrouped","project":"a","instance":uid}),
        ),
    );
    assert_eq!(page["group"]["blocked"], 2);
    let rows = page["orders"].as_array().unwrap();
    assert!(rows
        .iter()
        .any(|v| v["order_id"] == first && v["blocked"] == true && v["attention"] == false));
    assert!(rows
        .iter()
        .any(|v| v["order_id"] == second && v["attention"] == true));
    let group = answer(
        &mut s,
        json!({"topic":"attention","project":"a","instance":uid,"group_id":"ungrouped"}),
    );
    assert_eq!(group["lines"][0]["blocked"], 2);
    let person = group["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["view"] == "person" && v["agent_id"] == "1")
        .unwrap();
    // An older dependency must not disappear behind a page of unrelated
    // recently queued work. Filter by relationship and topic first.
    for _ in 0..16 {
        write(&mut s, "a", goal());
    }
    let personal = answer(
        &mut s,
        json!({"topic":"attention","project":"a","instance":uid,
        "agent_id":"1","identity":person["identity"]}),
    );
    let project = answer(
        &mut s,
        json!({"topic":"attention","project":"a","instance":uid}),
    );
    for scope in [group, personal, project] {
        let items = scope["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["kind"] == "order")
            .collect::<Vec<_>>();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["order_id"], second);
    }
}

#[test]
fn work_links_named_blocker_questions_find_the_task_beyond_generic_progress_cards() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    write(&mut s, "a", json!({"action":"automatic","on":false}));
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    for _ in 0..34 {
        write(&mut s, "a", goal());
    }
    let mut pending = goal();
    pending["approval"] = json!(true);
    let id = write(&mut s, "a", pending)["id"].clone();
    let named = internal(
        &mut s,
        W::Secretary {
            request: json!({
                "action":"staffing","installed":["codex","pi"],
                "input":{"action":"draft","project":"a","expected_instance":uid,
                    "step":"edit","request_id":"blockers","text":"@1 卡在哪？"}
            }),
        },
    );
    assert_eq!(named["reason"], "progress");
    assert_eq!(named["topic"], "attention");
    assert_eq!(named["cards"].as_array().unwrap().len(), 1);
    assert_eq!(named["cards"][0]["id"], id);
}

#[test]
fn work_links_resolve_only_exact_member_numbers_when_an_id_is_present() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    f.db()
        .execute(
            "UPDATE person_profiles SET display_name='Alex' WHERE agent IN ('1','2')",
            [],
        )
        .unwrap();
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let order = write(&mut s, "a", goal())["id"].clone();
    let ask = |s: &mut Store, text: &str| {
        internal(
            s,
            W::Secretary {
                request: json!({"action":"staffing","installed":["codex","pi"],
        "input":{"action":"draft","project":"a","expected_instance":uid,
            "step":"edit","request_id":mint_random_hex(6).unwrap(),"text":text}}),
            },
        )
    };
    assert_eq!(ask(&mut s, "Alex 在做什么？")["reason"], "choose_member");
    for text in [
        "Alex @1 在做什么？",
        "Alex #1 在做什么？",
        "@1在做什么？",
        "What is #1 working on?",
        "Alex @1，在做什么？",
        "Alex (#1) 在做什么？",
    ] {
        let result = ask(&mut s, text);
        assert_eq!(result["reason"], "progress", "{text}");
        assert_eq!(result["people"][0]["id"], "1", "{text}");
        assert_eq!(result["cards"][0]["id"], order, "{text}");
    }
    for text in ["Alex #2 卡在哪？", "Alex @2 在做什么？", "@2卡在哪？"] {
        let result = ask(&mut s, text);
        assert_eq!(result["reason"], "progress", "{text}");
        assert_eq!(result["people"][0]["id"], "2", "{text}");
        assert_eq!(result["cards"], json!([]), "{text}");
    }
    for text in [
        "Alex ＃９ 在做什么？",
        "Alex ＠x2 在做什么？",
        "@10 卡在哪？",
        "@1x 卡在哪？",
        "#1_2 卡在哪？",
        "Alex @9 卡在哪？",
        "Alex #9 卡在哪？",
        "@1 @9 在做什么？",
        "@1-2 卡在哪？",
        "@1.2 卡在哪？",
        "@1 #x2 在做什么？",
        "@1 #４２ 在做什么？",
        "Alex @1２ 在做什么？",
    ] {
        let result = ask(&mut s, text);
        assert_eq!(result["reason"], "unknown_member", "{text}");
        assert_eq!(result["people"], json!([]), "{text}");
        assert_eq!(result["cards"], json!([]), "{text}");
    }

    f.db()
        .execute(
            "UPDATE person_profiles SET display_name='Sam' WHERE agent='2'",
            [],
        )
        .unwrap();
    assert_eq!(ask(&mut s, "Alex 在做什么？")["people"][0]["id"], "1");
    for text in [
        "Alex #４２ 在做什么？",
        "Alex ＃４２ 在做什么？",
        "Alex ＠２ 在做什么？",
        "Alex @x2 在做什么？",
        "Alex # 在做什么？",
        "Alex @-1 在做什么？",
    ] {
        let result = ask(&mut s, text);
        assert_eq!(result["reason"], "unknown_member", "{text}");
        assert_eq!(result["people"], json!([]), "{text}");
        assert_eq!(result["cards"], json!([]), "{text}");
    }
}

#[test]
fn work_links_do_not_label_a_pending_review_as_an_issue() {
    let f = Fixture::new();
    f.db().execute("DELETE FROM project_members", []).unwrap();
    let mut s = f.open();
    automatic(&mut s, "a");
    let uid = user(&mut s, "a", json!({"action":"list"}))["instance"].clone();
    let task = write(&mut s, "a", goal())["id"].clone();
    let claim = internal(&mut s, W::Next);
    complete(
        &mut s,
        &claim,
        json!({"action":"submit","evidence":"Reviewed"}),
    );
    let progress = answer(
        &mut s,
        json!({"topic":"progress","project":"a","instance":uid}),
    );
    assert_eq!(progress["lines"][0]["attention"], 0);
    assert_eq!(progress["lines"][0]["decisions"], 1);
    let links: Vec<_> = progress["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["order_id"] == task)
        .collect();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0]["relation"], "decision");
}

#[test]
fn team_questions_share_a_single_current_roster_without_writes() {
    let f = Fixture::new();
    let mut s = f.open();
    let board = user(&mut s, "demo", json!({"action":"list"}));
    let ask = |s: &mut Store, topic: &str| {
        answer(
            s,
            json!({"topic":topic,"project":"demo","instance":board["instance"]}),
        )
    };
    let count = ask(&mut s, "team_count");
    assert_eq!(count["total"], 3);
    assert_eq!(count["leaders"], 1);
    assert_eq!(count["version"], board["version"]);
    assert!(count["observed_ms"].is_number());
    assert!(count["people"].is_null());
    let names = ask(&mut s, "team_names");
    assert_eq!(names["people"].as_array().unwrap().len(), 3);
    assert_eq!(names["people"][0]["role"], "leader");
    assert!(names["people"][0]["work"].is_null());
    assert_eq!(ask(&mut s, "team_members")["total"], 2);
    let load = ask(&mut s, "team_load");
    assert_eq!(load["people"][1]["work"], 0);
    assert!(!load["people"].to_string().contains("identity"));
    assert_eq!(user(&mut s, "demo", json!({"action":"list"})), board);
    for query in [
        json!({"topic":"team_count"}),
        json!({"topic":"team_names","project":"demo","instance":"former"}),
        json!({"topic":"team_load","project":"demo","instance":board["instance"],"agent_id":"2","identity":"any"}),
    ] {
        let mut q = query;
        q["action"] = json!("work.answer");
        assert!(s
            .execute_control(ControlCommand::Work(delegation(q)))
            .is_err());
    }
}

#[test]
fn team_questions_cover_empty_and_paged_seats_and_recheck_current_appointments() {
    let f = Fixture::new();
    let mut s = f.open();
    s.execute_control(ControlCommand::CreateProject {
        name: "other".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    write(&mut s, "other", json!({"action":"enable"}));
    let uid = user(&mut s, "other", json!({"action":"list"}))["instance"].clone();
    let names = |s: &mut Store| {
        answer(
            s,
            json!({"project":"other","instance":uid,"topic":"team_names"}),
        )
    };
    assert_eq!(names(&mut s)["total"], 0);
    for n in 100..167 {
        let id = n.to_string();
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.clone(),
            name: format!("Seat {id}"),
            token_hash: sha256_hex(&id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
        write(
            &mut s,
            "other",
            json!({"action":"join","agent":id,"harness":"pi"}),
        );
    }
    write(&mut s, "other", json!({"action":"leader","agent":"100"}));
    // Deliberately identical names on either side of the page boundary.
    f.db()
        .execute(
            "UPDATE person_profiles SET display_name='Alex' WHERE agent IN ('100','165')",
            [],
        )
        .unwrap();
    let roster = names(&mut s);
    assert_eq!(roster["total"], 67);
    assert_eq!(
        roster["people"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["display_name"] == "Alex")
            .count(),
        2
    );
    assert_eq!(roster["people"][65]["role"], "member");
    write(&mut s, "other", json!({"action":"leader","agent":"165"}));
    write(&mut s, "other", json!({"action":"leave","agent":"100"}));
    let updated = names(&mut s);
    assert_eq!(updated["total"], 66);
    assert_eq!(updated["people"][64]["role"], "leader");
    assert!(updated["people"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["agent_id"] != "100"));
}
