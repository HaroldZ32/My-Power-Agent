//! Role decisions use real personal-turn receipts. A deliberately fabricated
//! tool invocation is checked by the store even if the host never offered it.
use super::*;
mod direct;

fn appoint(s: &Store, level: i64) {
    let current = director::appointment(&s.db).unwrap();
    let request = json!({"action":"appoint","agent":"8921","projects":["delta"],
        "epoch":current["epoch"],"level":level});
    let (id, policy) = Store::manager_policy(&s.db, &request, &current).unwrap();
    director::replace_appointment(&s.db, id.as_deref(), &policy).unwrap();
}

fn officer(level: i64) -> Store {
    let s = appointment_store();
    appoint(&s, level);
    bind_chat(&s.db);
    s
}

fn bind_chat(db: &Connection) {
    models::write_model(db,&json!({"action":"create","request_id":"desk","profile_id":"desk",
        "name":"desk","version":models::version(db).unwrap(),"harness":"pi","model":"fixture/chat"})).unwrap();
    profile::bind(
        db,
        &json!({"action":"personal.bind","scope":"default","request_id":"set",
        "version":0,"binding":{"profile_id":"desk","revision":1}}),
    )
    .unwrap();
}

fn talk(db: &Connection, key: &str, text: &str, to: Value) {
    let page = list(db, &json!({"to":to})).unwrap();
    let request = json!({"action":"personal.send","request_id":key,"text":text,
        "to":page["peer"]["address"],"fingerprint":page["model"]["fingerprint"]});
    begin(db, &request).unwrap();
    launch(db, key).unwrap();
}

fn proposal(db: &Connection, key: &str, actor: &str, tool: &str, args: Value) -> Result<Value> {
    requests::tool(
        db,
        &json!({"request_id":key,"actor":actor,"tool":tool,
        "args":args,"platform":{"installed":["pi","codex"]}}),
    )
}

fn goal(db: &Connection, key: &str, actor: &str) -> Result<Value> {
    proposal(
        db,
        key,
        actor,
        "chat_goal",
        json!({"action":"create","project":"delta","outcome":"Export reliably"}),
    )
}

fn end_chat(db: &Connection, key: &str) {
    let t = finish(
        db,
        &json!({"action":"personal.finish","request_id":key,"reason":"service_interrupted"}),
    )
    .unwrap();
    assert_eq!(t["status"], "waiting", "{t}");
}

fn apply(s: &mut Store, request: &Value) -> Result<Value> {
    Ok(
        s.secretary(&json!({"action":"personal.perform","id":request["request"],
        "platform":{"installed":["pi","codex"]}}))?
            .value,
    )
}

fn board(db: &Connection) -> Board {
    Board::load(db, &Store::query_project(db, "delta").unwrap().unwrap()).unwrap()
}

fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn authenticated_manager_and_leader_chat_do_not_relay_twice() {
    for actor in ["manager", "person", "leader"] {
        let mut s = officer(2);
        let address = match actor {
            "person" => address::person(&s.db, "8921"),
            "manager" => address::role(&s.db, "0", "manager", None),
            _ => address::role(&s.db, "0", "leader", Some("delta")),
        }
        .unwrap()
        .address;
        talk(
            &s.db,
            "route",
            "请安排 delta 工程把导出问题处理好。",
            json!(address),
        );
        let request = goal(&s.db, "route", &address.id).unwrap();
        assert_eq!(request["state"], "waiting", "{request}");
        end_chat(&s.db, "route");
        let stored = requests::get(&s.db, field(&request, "request").unwrap()).unwrap();
        assert_eq!(stored["state"], "executing");
        assert_eq!(
            stored["effect"]["coordination"]["source"],
            if actor == "leader" {
                "leader"
            } else {
                "manager_chat"
            }
        );
        assert_ne!(stored["decision"]["decision"], "approve");
        let before = board(&s.db);
        let done = apply(&mut s, &request).unwrap();
        assert_eq!(done["state"], "done", "{done}");
        assert!(done["manager_job"].is_null());
        assert_eq!(apply(&mut s, &request).unwrap()["result"], done["result"]);
        let after = board(&s.db);
        assert_eq!(after.orders.len(), 1);
        assert_eq!(after.orders[0].owner, "8381");
        assert_eq!(after.orders[0].id, done["result"]["goal"]);
        assert_eq!(json!(before.appointments), json!(after.appointments));
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
            ),
            0
        );
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_requests WHERE state='pending'"
            ),
            0
        );
    }
}

#[test]
fn read_only_manager_and_ordinary_people_cannot_invoke_a_hidden_write_tool() {
    for (level, id) in [(0, "8921"), (1, "8921"), (2, "8382")] {
        let s = officer(level);
        let address = address::person(&s.db, id).unwrap().address;
        talk(
            &s.db,
            "route",
            "请给 delta 安排解决导出问题。",
            json!(address),
        );
        for response in [
            goal(&s.db, "route", id),
            proposal(
                &s.db,
                "route",
                id,
                "chat_assignment",
                json!({"action":"dismiss"}),
            ),
            proposal(
                &s.db,
                "route",
                id,
                "chat_order",
                json!({"action":"automatic","project":"delta","automatic":true}),
            ),
            proposal(
                &s.db,
                "route",
                id,
                "chat_staffing",
                json!({"project":"delta","mode":"hire","count":1}),
            ),
        ]
        .into_iter()
        .flatten()
        {
            assert_eq!(response["state"], "unavailable", "{response}");
        }
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_requests WHERE kind='plan'"
            ),
            0
        );
        assert_eq!(director::appointment(&s.db).unwrap()["agent"], "8921");
        let b = board(&s.db);
        assert!(!b.automatic && b.orders.is_empty());
    }
}

#[test]
fn a_personal_address_does_not_carry_manager_authority_across_terms() {
    for after_finish in [false, true] {
        let mut s = officer(2);
        let address = address::person(&s.db, "8921").unwrap().address;
        talk(
            &s.db,
            "route",
            "请给 delta 安排解决导出问题。",
            json!(address),
        );
        if after_finish {
            let request = goal(&s.db, "route", "8921").unwrap();
            end_chat(&s.db, "route");
            appoint(&s, 2);
            assert!(apply(&mut s, &request).is_err());
        } else {
            appoint(&s, 2);
            assert!(goal(&s.db, "route", "8921").is_err());
        }
        assert!(board(&s.db).orders.is_empty());
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 0);
    }
}

#[test]
fn secretary_uses_the_current_leader_without_promoting_an_observer_or_adviser() {
    for level in [0, 1, 2] {
        let mut s = officer(level);
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let version = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
        s.secretary(&json!({"action":"access","project":"delta","instance":uid,"version":version,"enabled":true})).unwrap();
        let mut msg = message(&s.db, "route");
        msg["text"] = json!(mint_random_hex(16).unwrap());
        msg["dispatch_protocol"] = json!(2);
        s.secretary(&msg).unwrap();
        let t = launch(&s.db, "route").unwrap();
        let route = if level == 2 { "leader" } else { "appointed" };
        let spec = json!({"action":"create","project_ref":uid,"work_kind":"read_only","route":route,"outcome":mint_random_hex(16).unwrap()});
        let result=s.secretary(&json!({"action":"personal.tool","tool":"chat_goal","actor":t["to"]["id"],"request_id":t["request_id"],"attempt":t["starts"],"args":spec})).unwrap().value;
        assert!(result["goal"].is_string(), "{result}");
        let b = board(&s.db);
        assert_eq!(b.orders.len(), 1);
        assert_eq!(b.orders[0].owner, "8381");
        assert!(b.orders[0].read_only && b.orders[0].write_paths.is_empty());
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
            ),
            0
        );
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_requests WHERE decision->>'decision'='approve'"
            ),
            0
        );
    }
}

#[test]
fn appointment_defaults_are_visible_and_old_policy_writes_are_rejected() {
    let s = appointment_store();
    let current = director::appointment(&s.db).unwrap();
    let request =
        json!({"action":"appoint","agent":"8921","projects":["delta"],"epoch":current["epoch"]});
    let (_, default) = Store::manager_policy(&s.db, &request, &current).unwrap();
    assert_eq!(default["level"], 2);
    assert_eq!(
        default["projects"]["delta"],
        knowledge::uid(&s.db, "delta").unwrap()
    );
    assert!(default.get("expires_ms").is_none());
    for k in ["advice_calls", "advice_used", "advice_per_matter"] {
        let mut old = request.clone();
        old[k] = json!(1);
        assert!(Store::manager_policy(&s.db, &old, &current).is_err());
    }
    let mut timed = request;
    timed["expires_ms"] = json!(now_ms() + 60_000);
    let (_, explicit) = Store::manager_policy(&s.db, &timed, &current).unwrap();
    assert_eq!(explicit["expires_ms"], timed["expires_ms"]);
    assert_eq!(director::appointment(&s.db).unwrap(), current);
    talk(
        &s.db,
        "route",
        "请任命 Alex 为总经理，负责 delta 项目。",
        Value::Null,
    );
    let review = proposal(
        &s.db,
        "route",
        &secretary_id(&s.db).unwrap(),
        "chat_assignment",
        json!({"action":"appoint","person":"8921","projects":["delta"]}),
    )
    .unwrap();
    let r = requests::get(&s.db, field(&review, "request").unwrap()).unwrap();
    assert_eq!(r["effect"]["policy"], default);
    assert_eq!(
        r["effect"]["personnel_changes"][0]["after"]["role"],
        "manager"
    );
    end_chat(&s.db, "route");
    assert_eq!(director::appointment(&s.db).unwrap(), current);
}

#[test]
fn roadmap_alias_belongs_to_the_human_not_to_the_managers_level() {
    let name = "My-Power-Agent";
    let text =
        "给 MPA 项目发个需求，spawn 新 Agent 时可以直接配 Harness 和模型，不非得用默认实例。";
    for level in [None, Some(0), Some(1), Some(2)] {
        for selector in [Some(name), Some("MPA"), None] {
            let mut s = store();
            if let Some(level) = level {
                manager(&mut s, name);
                let uid = knowledge::uid(&s.db, name).unwrap();
                director::replace_appointment(
                    &s.db,
                    Some("8921"),
                    &json!({"level":level,"projects":{(name):uid}}),
                )
                .unwrap();
            } else {
                team(&mut s, name);
            }
            let mut args =
                json!({"action":"create","outcome":"Configure Harness and model at spawn"});
            if let Some(project) = selector {
                args["project"] = json!(project);
            }
            let done = delegate(&mut s, text, args);
            assert_eq!(done["state"], "done", "{level:?} {selector:?} {done}");
            assert_eq!(list(&s.db, &json!({})).unwrap()["pending"], json!([]));
            let managed = level == Some(2);
            assert_eq!(
                count(
                    &s.db,
                    "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
                ),
                i64::from(managed)
            );
            let p = Store::query_project(&s.db, name).unwrap().unwrap();
            let board = Board::load(&s.db, &p).unwrap();
            assert_eq!(board.orders.len(), 1);
            assert_eq!(board.orders[0].owner, "8381");
        }
    }
}

#[test]
fn manager_chat_resolves_only_visible_project_aliases_without_board_access() {
    for other in [None, Some(false), Some(true)] {
        let mut s = store();
        let name = "My-Power-Agent";
        let second = "Mobile-Photo-Album";
        manager(&mut s, name);
        bind_chat(&s.db);
        if let Some(visible) = other {
            s.execute_control(ControlCommand::CreateProject {
                name: second.into(),
                location: "/second".into(),
                hub_git_path: "/second".into(),
            })
            .unwrap();
            if visible {
                let mut policy = director::appointment(&s.db).unwrap()["policy"].clone();
                policy["projects"][second] = json!(knowledge::uid(&s.db, second).unwrap());
                director::replace_appointment(&s.db, Some("8921"), &policy).unwrap();
            }
        }
        let peer = address::role(&s.db, "0", "manager", None).unwrap().address;
        talk(
            &s.db,
            "long",
            "请给 MPA 项目登记一个导出任务。",
            json!(peer),
        );
        let args = json!({"action":"create","project":"MPA","outcome":"Verify export"});
        let ask =
            |db: &Connection| proposal(db, "long", "8921", "chat_goal", args.clone()).unwrap();
        let mut request = ask(&s.db);
        if other == Some(false) {
            assert_eq!(request["reason"], "narrow_project_reference", "{request}");
            assert!(!request.to_string().contains(second));
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 0);
            continue;
        }
        if other == Some(true) {
            let q = requests::get(&s.db, field(&request, "request").unwrap()).unwrap();
            assert_eq!(q["kind"], "question");
            assert_eq!(q["choices"], json!([second, name]));
            assert_eq!(count(&s.db, "SELECT count(*) FROM dispatch_items"), 0);
            resume(&s.db, &request, json!({"decision":"answer", "choices":[2]}));
            let changed = proposal(
                &s.db,
                "long",
                "8921",
                "chat_goal",
                json!({"action":"create","project":second,"outcome":"Verify export"}),
            )
            .unwrap();
            assert_eq!(changed["reason"], "outside_dispatch_items");
            request = ask(&s.db);
        }
        end_chat(&s.db, "long");
        let done = apply(&mut s, &request).unwrap();
        assert_eq!(done["result"]["project"], name, "{done}");
        assert_eq!(count(&s.db, "SELECT count(*) FROM order_dispatch"), 1);
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
            ),
            0
        );
    }
}

#[test]
fn a_unique_project_can_receive_a_direct_unscoped_read_only_investigation() {
    for assigned in [true, false] {
        for selected in [true, false] {
            let mut s = store();
            if assigned {
                manager(&mut s, "delta");
            } else {
                team(&mut s, "delta");
            }
            let mut args = json!({"action":"create","outcome":"Investigate export failures"});
            if selected {
                args["project"] = json!("delta");
            }
            let done = delegate(&mut s, "请调查导出失败的原因，只读，不要改文件。", args);
            assert_eq!(done["state"], "done", "{assigned} {selected} {done}");
            let kind:String=s.db.query_row("SELECT body->>'$.effect.input.work_kind' FROM chat_requests WHERE body->>'$.effect.action'='create'",[],|row|row.get(0)).unwrap();
            assert_eq!(kind, "read_only");
            assert_eq!(board(&s.db).orders.len(), 1);
            assert_eq!(
                count(
                    &s.db,
                    "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
                ),
                i64::from(assigned)
            );
        }
    }
    for text in [
        "请调查 omega 工程导出失败的原因，只读。",
        "请调查导出失败的原因，只读。",
    ] {
        let mut s = store();
        manager(&mut s, "delta");
        if !text.contains("omega") {
            s.execute_control(ControlCommand::CreateProject {
                name: "other".into(),
                location: "/unused-other".into(),
                hub_git_path: "/unused-other".into(),
            })
            .unwrap();
        }
        let _ = delegate(
            &mut s,
            text,
            json!({"action":"create","project":"delta","outcome":"Investigate export failures"}),
        );
        assert!(board(&s.db).orders.is_empty());
        assert_eq!(
            count(
                &s.db,
                "SELECT count(*) FROM chat_plan_steps WHERE step='manager_sent'"
            ),
            0
        );
    }
}
