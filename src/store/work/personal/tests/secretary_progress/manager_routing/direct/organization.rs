use super::*;

fn appoint_organization(s: &mut Store, level: u8) {
    s.director(
        &json!({"action":"appoint","agent":"8921","epoch":0,"scope":"organization","level":level}),
        None,
        None,
    )
    .unwrap();
}

#[test]
fn unrelated_projects_preserve_a_pending_move_and_delegation_history() {
    let mut s = configured_manager();
    appoint_organization(&mut s, 1);
    add_project(&mut s, "omega");
    competing_goals(&mut s, &["delta", "omega"], true);
    start(&s.db);
    let page = call(
        &s.db,
        "chat_lookup",
        json!({"view":"delegations","project":"delta"}),
    );
    assert_eq!(page["state"], "verified", "{page}");
    let turn = receipt(&s.db, "long").unwrap();
    let view = s
        .director(&json!({"action":"coordination.list"}), None, None)
        .unwrap()
        .value;
    let request = json!({"action":"coordination.review","epoch":view["epoch"],"problem":view["conflicts"][0]["problem"]});
    let reserved = s
        .director(&request, Some(json!({"reserve":true})), None)
        .unwrap()
        .value;
    create_project(&mut s, "unrelated");
    let pending = s
        .director(
            &request,
            Some(json!({"ticket":reserved["ticket"],"reply":{"choice":"move"}})),
            None,
        )
        .unwrap()
        .value;
    assert_eq!(pending["status"], "pending", "{pending}");
    assert!(requests::lookup_reusable(&s.db, &turn, &page).unwrap());
    create_project(&mut s, "temporary");
    s.db.execute("DELETE FROM projects WHERE name='temporary'", [])
        .unwrap();
    s.db.execute(
        "UPDATE projects SET status='aborted' WHERE name='unrelated'",
        [],
    )
    .unwrap();
    create_project(&mut s, "another");
    let decision = json!({"action":"coordination.decide","problem":request["problem"],"epoch":request["epoch"],"proposal_id":pending["proposal_id"],"approve":true});
    let applied = s.director(&decision, None, None).unwrap().value;
    assert_eq!(applied["status"], "applied", "{applied}");
    assert!(!requests::lookup_reusable(&s.db, &turn, &page).unwrap());
}

#[test]
fn empty_views_require_the_same_live_dispatch_term() {
    for edit in ["renew", "dismiss", "expire", "downgrade"] {
        let mut s = manager_candidate();
        appoint_organization(&mut s, 2);
        bind_chat(&s.db);
        let t = open(&mut s);
        let pages = ["projects", "coordination"].map(|view| {
            let page = invoke(&mut s, &t, "chat_lookup", json!({"view":view})).unwrap();
            assert_eq!(page["total"], 0);
            assert!(requests::lookup_reusable(&s.db, &t, &page).unwrap());
            page
        });
        match edit {
            "renew" => {
                s.director(
                    &json!({"action":"appoint","agent":"8921","epoch":1,"scope":"organization"}),
                    None,
                    None,
                )
                .unwrap();
            }
            "dismiss" => {
                s.director(&json!({"action":"dismiss","epoch":1}), None, None)
                    .unwrap();
            }
            "expire" => {
                s.db.execute(
                    "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',1)",
                    [],
                )
                .unwrap();
            }
            _ => {
                s.db.execute(
                    "UPDATE director_manager SET policy=json_set(policy,'$.level',1)",
                    [],
                )
                .unwrap();
            }
        }
        for page in pages {
            assert!(
                !requests::lookup_reusable(&s.db, &t, &page).unwrap(),
                "{edit} {}",
                page["view"]
            );
        }
    }
}

fn link(s: &mut Store, from: &str, to: &str) -> Value {
    change(
        s,
        from,
        json!({"action":"relation.grant","module":"M","applies_to":"V",
        "provider":to,"permissions":["report","receipt"],"expires_ms":now_ms()+60_000}),
    )
}

#[test]
fn overview_uses_the_project_linked_to_both_sides_without_authorizing_a_move_elsewhere() {
    for alternative in [false, true] {
        let mut s = configured_manager();
        appoint_organization(&mut s, 2);
        add_project(&mut s, "gamma");
        add_project(&mut s, "omega");
        competing_goals(&mut s, &["delta", "gamma", "omega"], alternative);
        link(&mut s, "gamma", "delta");
        link(&mut s, "gamma", "omega");
        let t = open(&mut s);
        let uid = knowledge::uid(&s.db, "gamma").unwrap();
        let overview = invoke(
            &mut s,
            &t,
            "chat_lookup",
            json!({"view":"coordination","project_ref":null}),
        )
        .unwrap();
        let middle = invoke(
            &mut s,
            &t,
            "chat_lookup",
            json!({"view":"coordination","project_ref":uid}),
        )
        .unwrap();
        assert_eq!(overview["total"], 1);
        assert_eq!(overview["items"], middle["items"]);
        let row = &overview["items"][0];
        assert_eq!(row["project_ref"], uid);
        assert_eq!(row["requests"].as_array().unwrap().len(), 3);
        assert_eq!(row["runnable"], false);
        let mut act = json!({"action":"move","project_ref":uid,"conflict_ref":row["conflict_ref"]});
        assert!(invoke(&mut s, &t, "chat_coordination", act.clone()).is_err());
        act["action"] = json!("wait");
        assert_eq!(
            invoke(&mut s, &t, "chat_coordination", act).unwrap()["decision"],
            "wait"
        );
    }
}

#[test]
fn l3_needs_a_fresh_relation_only_when_remaining_at_l3() {
    for level in [0, 1, 2] {
        let mut s = appointment_store();
        add_project(&mut s, "omega");
        let grant = link(&mut s, "delta", "omega");
        s.director(&json!({"action":"appoint","agent":"8921","epoch":0,"level":3,"contact":true,"scope":null,
            "projects":["delta","omega"],"delegation":{"provider":"omega","relation":grant["id"],"category":"Q"}}),None,None).unwrap();
        start(&s.db);
        let mut req = json!({"action":"personal.tool","request_id":"long","actor":secretary_id(&s.db).unwrap(),"tool":"chat_assignment",
            "args":{"action":"appoint","person":"8921","scope":"organization","projects":null}});
        assert_eq!(
            requests::tool(&s.db, &req).unwrap_err().code(),
            "invalid_manager_scope"
        );
        req["args"]["scope"] = Value::Null;
        assert_eq!(
            requests::tool(&s.db, &req).unwrap_err().code(),
            "explicit_delegation_required"
        );
        let offer = call(
            &s.db,
            "chat_assignment",
            json!({"action":"appoint","person":"8921","scope":"organization",
            "projects":null,"level":level,"delegation":null}),
        );
        let r = requests::get(&s.db, field(&offer, "request").unwrap()).unwrap();
        assert_eq!(r["effect"]["policy"]["level"], level);
        assert_eq!(r["effect"]["policy"]["scope"], "organization");
        assert!(r["effect"]["policy"].get("delegation").is_none());
        assert_eq!(r["effect"]["policy"]["contact"] == true, level > 0);
        assert_eq!(director::appointment(&s.db).unwrap()["policy"]["level"], 3);
    }
}

#[test]
fn expired_restricted_renewal_never_rebinds_a_removed_project() {
    for recreate in [false, true] {
        let mut s = officer(1);
        s.db.execute(
            "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',1)",
            [],
        )
        .unwrap();
        s.db.execute("DELETE FROM projects WHERE name='delta'", [])
            .unwrap();
        if recreate {
            create_project(&mut s, "delta");
        }
        start(&s.db);
        let err = requests::tool(&s.db,&json!({"action":"personal.tool","request_id":"long","actor":secretary_id(&s.db).unwrap(),
            "tool":"chat_assignment","args":{"action":"appoint","person":"8921","days":1,"projects":null,"scope":null}})).unwrap_err();
        assert_eq!(err.code(), "stale_project_instance");
        assert_eq!(director::appointment(&s.db).unwrap()["epoch"], 1);
    }
}

#[test]
fn directory_reports_only_term_metadata_and_organization_excludes_retired_instances() {
    let mut s = appointment_store();
    s.director(&json!({"action":"appoint","agent":"8921","scope":"organization","projects":null,"epoch":0}),None,None).unwrap();
    start(&s.db);
    let people = call(
        &s.db,
        "chat_lookup",
        json!({"view":"people","role":"manager"}),
    );
    let seat = &people["items"][0]["appointments"][0];
    assert_eq!(seat["scope"], "organization", "{people}");
    assert_eq!(seat["epoch"], 1);
    assert_eq!(seat["level"], 2);
    assert_eq!(seat.get("expires_ms"), Some(&Value::Null));
    assert!(seat.get("projects").is_none());
    let settings = call(
        &s.db,
        "chat_lookup",
        json!({"view":"staff_config","role":"manager"}),
    );
    let role = settings["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["mode"] == "service")
        .unwrap();
    for key in ["scope", "epoch", "level", "expires_ms"] {
        assert_eq!(role.get(key), seat.get(key));
    }
    for (state, covered) in [
        ("active", true),
        ("paused", true),
        ("aborted", false),
        ("deleted", false),
    ] {
        s.db.execute("UPDATE projects SET status=? WHERE name='delta'", [state])
            .unwrap();
        assert_eq!(
            director::appointment(&s.db).unwrap()["policy"]["projects"]["delta"].is_string(),
            covered
        );
    }
}

#[test]
fn overview_keeps_a_blocked_worker_visible_only_on_the_second_project() {
    let mut s = configured_manager();
    appoint_organization(&mut s, 2);
    create_project(&mut s, "alpha");
    change(&mut s, "alpha", json!({"action":"enable"}));
    change(
        &mut s,
        "alpha",
        json!({"action":"join","agent":"8381","harness":"codex"}),
    );
    change(&mut s, "alpha", json!({"action":"leader","agent":"8381"}));
    let t = open(&mut s);
    // The worker's new alpha seat was never part of this turn.
    change(
        &mut s,
        "alpha",
        json!({"action":"join","agent":"8382","harness":"codex"}),
    );
    let text = mint_random_hex(8).unwrap();
    for name in ["alpha", "delta"] {
        change(&mut s, name, json!({"action":"automatic","on":true}));
        let root = change(
            &mut s,
            name,
            json!({"action":"create","outcome":text,"scope":"S","acceptance":"A"}),
        );
        change(
            &mut s,
            name,
            json!({"action":"create","outcome":text,"scope":"S","acceptance":"A","parent":root["id"],"owner":"8382"}),
        );
    }
    let lookup = |s: &mut Store, project: Option<&str>| {
        let uid = project.map(|p| knowledge::uid(&s.db, p).unwrap());
        let page = invoke(
            s,
            &t,
            "chat_lookup",
            json!({"view":"coordination","project_ref":uid}),
        )
        .unwrap();
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["agent"] == "8382")
            .cloned()
    };
    let expected = Some(json!({"agent":"8382","blocked":true}));
    assert_eq!(lookup(&mut s, Some("delta")), expected);
    assert_eq!(lookup(&mut s, None), expected);
    assert_eq!(lookup(&mut s, Some("alpha")), None);
}
