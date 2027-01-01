//! Exercise the authenticated v2 transaction. The fixture contains no model
//! replies, text instructions, credentials, filesystem access or live hosts.
use super::*;

mod preference;

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

fn board(s: &Store) -> Board {
    Board::load(
        &s.db,
        &Store::query_project(&s.db, "delta").unwrap().unwrap(),
    )
    .unwrap()
}

fn work(s: &mut Store, mut args: Value) -> Value {
    args["version"] = json!(board(s).version);
    args["request_id"] = json!(opaque());
    args["expected_instance"] = json!(knowledge::uid(&s.db, "delta").unwrap());
    s.work_request("delta", "0", &args).unwrap().value
}

fn setup(op: &str) -> (Store, Value) {
    if matches!(
        op,
        "chat_goal.create" | "chat_order.create" | "chat_order.reassign"
    ) {
        use secretary_progress::manager_routing::{direct::open_direct, officer};
        let mut s = officer(2);
        if op == "chat_order.reassign" {
            s.execute_control(ControlCommand::SpawnAgent {
                id: "8383".into(),
                name: "8383".into(),
                token_hash: sha256_hex(&opaque()),
                credentials_path: "/unused".into(),
            })
            .unwrap();
            work(
                &mut s,
                json!({"action":"join","agent":"8383","harness":"codex"}),
            );
        }
        let t = open_direct(&mut s, &opaque(), "manager", None);
        return (s, t);
    }
    secretary_setup(op)
}

fn secretary_setup(op: &str) -> (Store, Value) {
    let mut s = store();
    if op == "chat_order.enable" {
        s.execute_control(ControlCommand::CreateProject {
            name: "delta".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
    } else {
        team(&mut s, "delta");
    }
    for id in ["8383", "8384", "8385"] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(&opaque()),
            credentials_path: "/unused".into(),
        })
        .unwrap();
    }
    if matches!(
        op,
        "chat_order.reassign" | "chat_group.move" | "chat_group.members"
    ) {
        work(
            &mut s,
            json!({"action":"join","agent":"8383","harness":"codex"}),
        );
    }
    if op.starts_with("chat_governance.")
        || op.starts_with("chat_person.resident_")
        || op == "chat_message.project"
    {
        s.execute_control(ControlCommand::CreateProject {
            name: "aux".into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })
        .unwrap();
        if op.starts_with("chat_governance.") {
            s.work_request(
                "aux",
                "0",
                &json!({"action":"enable","version":0,"request_id":opaque()}),
            )
            .unwrap();
        } else if matches!(
            op,
            "chat_message.project"
                | "chat_person.resident_fire"
                | "chat_person.resident_stop"
                | "chat_person.resident_switch"
                | "chat_person.resident_restart"
        ) {
            s.execute_control(ControlCommand::HireAgent {
                agent_id: "8384".into(),
                project_name: "aux".into(),
                harness: "codex".into(),
                is_leader: true,
                role: String::new(),
                model: None,
                sub_model: None,
                workspace_path: "/unused".into(),
                branch_name: "agent-8384".into(),
            })
            .unwrap();
        }
    }
    if matches!(
        op,
        "chat_assignment.dismiss"
            | "chat_assignment.staffing_delegate"
            | "chat_assignment.staffing_delegate_stop"
    ) {
        s.work_control(WorkCommand::Director{device:None,generated:None,request:json!({"action":"appoint","agent":"8385","epoch":0,"level":1,"projects":["delta"],"expires_ms":now_ms()+1_000_000})}).unwrap();
    }
    if op == "chat_model_config.runtime_clean"
        || op.starts_with("chat_staffing.")
        || matches!(
            op,
            "chat_assignment.runtime"
                | "chat_assignment.staffing_delegate"
                | "chat_assignment.staffing_delegate_stop"
        )
    {
        models::write_model(&s.db,&json!({"action":"create","request_id":opaque(),"profile_id":"sample","name":"sample","version":models::version(&s.db).unwrap(),"harness":"pi","model":"fixture/chat"})).unwrap();
    }
    if op == "chat_project.resume" {
        s.execute_control(ControlCommand::SetProjectStatusChecked {
            project_name: "delta".into(),
            status: "paused".into(),
            expected_instance: Some(knowledge::uid(&s.db, "delta").unwrap()),
            expected_status: Some("active".into()),
            expected_board_version: None,
            expected_residents: None,
            expected_active_runs: None,
            chat_request_id: None,
        })
        .unwrap();
    }
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    let key = opaque();
    let mut seed = message(&s.db, &key);
    seed["text"] = json!(opaque());
    seed["dispatch_protocol"] = json!(2);
    s.secretary(&seed).unwrap();
    let t = dispatch_v2::legacy_launch(&s.db, &key);
    assert_eq!(t["dispatch_protocol"], 2);
    assert_ne!(t["review_required"], true);
    (s, t)
}

fn platform() -> Value {
    json!({"installed":["codex","pi"],"sources":[]})
}

fn call(t: &Value, tool: &str, args: Value) -> Value {
    json!({"action":"personal.tool","request_id":t["request_id"],"actor":t["to"]["id"],
        "attempt":t["starts"],"tool":tool,"args":args,"platform":platform()})
}

fn approve(s: &mut Store, card: &Value) -> Result<Value> {
    let q = requests::get(&s.db, field(card, "request")?)?;
    let mut approval = json!({"action":"personal.decide","id":q["id"],"revision":q["revision"],"decision":"approve","review_id":q["review_id"]});
    if q["effect"]["share_project"] == true {
        approval["share_project"] = json!(true);
    }
    let mut done = s.secretary(&approval)?.value;
    if done["state"] == "executing" {
        done = s
            .secretary(&json!({"action":"personal.perform","id":q["id"],"platform":platform()}))?
            .value;
    }
    if done["state"] == "done" {
        let version = board(s).version;
        let mut replay = s.secretary(&approval)?.value;
        assert_eq!(version, board(s).version);
        assert_eq!(replay["replay"], true);
        replay.as_object_mut().unwrap().remove("replay");
        assert_eq!(replay, done);
    }
    Ok(done)
}

fn seed(s: &mut Store, t: &Value, tool: &str, args: Value) -> Value {
    let card = s.secretary(&call(t, tool, args)).unwrap().value;
    assert_eq!(card["state"], "needs_review", "{tool}: {card}");
    let done = approve(s, &card).unwrap();
    assert_eq!(done["state"], "done", "{tool}: {done}");
    done["result"].clone()
}

fn goal(s: &mut Store, t: &Value, register: bool) -> Value {
    let mut args = json!({"project_ref":t["project_refs"][0]["project_ref"],"action":"create","outcome":opaque(),"work_kind":"read_only"});
    if register {
        args["dispatch"] = json!("register");
    }
    let result = s.secretary(&call(t, "chat_goal", args)).unwrap().value;
    let result = if t["model"]["origin"] == "secretary" {
        assert_eq!(result["state"], "needs_review");
        approve(s, &result).unwrap()
    } else {
        result
    };
    assert!(result["goal"].is_string(), "{result}");
    result
}

fn orders(s: &mut Store, t: &Value, row: &Row) -> Value {
    let project = &t["project_refs"][0]["project_ref"];
    let mut a = row.arguments();
    a["project_ref"] = project.clone();
    if row.operation == "chat_goal.create" {
        a["work_kind"] = json!("read_only");
        a["outcome"] = json!(opaque());
        return a;
    }
    if row.path == "retired" {
        return a;
    }
    if row.operation == "chat_order.enable" {
        a["board_version"] = json!(board(s).version);
        return a;
    }
    if row.operation == "chat_order.approve" {
        let order = work(
            s,
            json!({"action":"create","approval":true,"outcome":opaque(),"scope":opaque(),"acceptance":opaque()}),
        );
        a["order"] = order["id"].clone();
        a["board_version"] = json!(board(s).version);
        return a;
    }
    let r = goal(s, t, row.operation == "chat_goal.publish");
    let id = &r["goal"];
    let candidates = &t["project_refs"][0]["candidates"];
    if row.operation.starts_with("chat_goal.") {
        a["order_id"] = id.clone();
        if row.operation != "chat_goal.publish" {
            let job = s.work_control(WorkCommand::Next).unwrap().value;
            let run = field(&job, "run").unwrap().to_string();
            s.work_control(WorkCommand::Stage{run:run.clone(),result:json!({"action":"submit","plan":{"scope":opaque(),"acceptance":opaque(),"verification":opaque(),"write_paths":[]},"evidence":opaque()})}).unwrap();
            s.work_control(WorkCommand::Finish { run }).unwrap();
            a["note"] = json!(opaque());
        }
        a["revision"] = json!(board(s).orders[0].version);
        return a;
    }
    if row.operation == "chat_order.create" {
        return json!({"project_ref":project,"action":"create","parent":id,"parent_version":r["version"],
            "assignee_ref":candidates[0]["assignee_ref"],"work_kind":"read_only","scope":opaque(),"acceptance":opaque(),"outcome":opaque()});
    }
    if matches!(row.operation, "chat_order.move" | "chat_order.reassign") {
        let child = work(
            s,
            json!({"action":"create","parent":id,"parent_version":r["version"],"owner":"8382","outcome":opaque(),"scope":opaque(),"acceptance":opaque(),"work_kind":"read_only"}),
        );
        let b = board(s);
        a["order_id"] = child["id"].clone();
        a["revision"] = json!(b.orders[b.index(field(&child, "id").unwrap()).unwrap()].version);
        if row.operation == "chat_order.move" {
            a["position"] = json!(1);
            a["board_version"] = json!(b.version);
        } else {
            a["assignee_ref"] = candidates[1]["assignee_ref"].clone();
        }
        return a;
    }
    if matches!(row.operation, "chat_order.answer" | "chat_order.retry") {
        let job = s.work_control(WorkCommand::Next).unwrap().value;
        let run = field(&job, "run").unwrap().to_owned();
        let result = if row.operation == "chat_order.retry" {
            json!({"action":"fail","note":opaque()})
        } else {
            json!({"action":"wait","note":opaque(),"options":[opaque(),opaque()],"multiple":false})
        };
        s.work_control(WorkCommand::Stage {
            run: run.clone(),
            result,
        })
        .unwrap();
        s.work_control(WorkCommand::Finish { run }).unwrap();
    }
    if row.operation == "chat_order.release" {
        work(s, json!({"action":"hold","id":id}));
    }
    a["board_version"] = json!(board(s).version);
    match row.operation {
        "chat_order.priority" => a["priority"] = json!(78),
        "chat_order.automatic" => a["automatic"] = json!(!board(s).automatic),
        "chat_order.clear_queue" => a["orders"] = json!([id]),
        "chat_order.answer_question" => {
            a["question_id"] = json!(opaque());
            a["answer"] = json!(opaque());
        }
        _ => {
            a["order"] = id.clone();
            match row.operation {
                "chat_order.revise" => {
                    a["outcome"] = json!(opaque());
                    a["acceptance"] = json!(opaque());
                }
                "chat_order.scope_decide" => {
                    a["scope_id"] = json!(opaque());
                    a["approve"] = json!(false);
                }
                "chat_order.answer" => {
                    a["question_id"] = json!(board(s).orders[0].question_id);
                    a["choices"] = json!([1]);
                }
                "chat_order.integration_retry" => a["integration_id"] = json!(opaque()),
                _ => (),
            }
        }
    }
    a
}

fn args(s: &mut Store, t: &Value, row: &Row) -> Value {
    let (tool, _) = row.selector();
    if matches!(tool, "chat_goal" | "chat_order") {
        return orders(s, t, row);
    }
    let mut a = row.arguments();
    if !matches!(tool, "chat_model_config" | "chat_import") {
        a["project"] = json!("delta");
    }
    if row
        .operation
        .starts_with("chat_assignment.staffing_delegate")
    {
        seed(
            s,
            t,
            "chat_model_config",
            json!({"action":"service_set","service_role":"manager","harness":"pi","profile":"sample"}),
        );
    }
    let fields = match row.operation {
        "chat_import" | "chat_project.create" => json!({"project":"newproject"}),
        "chat_project.git_reconcile" | "chat_project.git_revoke" => {
            json!({"operation_id":opaque()})
        }
        "chat_project.git_apply" => json!({"branch":"v26","target_ref":"refs/heads/v26"}),
        "chat_project.delete" => json!({"force":true}),
        "chat_project.version_restore" => json!({"target_revision":1}),
        "chat_staffing.mixed" => json!({"people":["8384"],"count":2,"profile":"sample"}),
        "chat_staffing.hire" | "chat_staffing.fill" => {
            json!({"profile":"sample","count":1})
        }
        "chat_staffing.transfer" => json!({"people":["8384"],"profile":"sample"}),
        "chat_assignment.leader" | "chat_person.leave" => json!({"person":"8382"}),
        "chat_assignment.appoint" => {
            json!({"person":"8384","projects":["delta"],"days":2,"level":2})
        }
        "chat_assignment.runtime" => json!({"people":["8382"],"profile":"sample"}),
        "chat_assignment.staffing_delegate" => {
            json!({"people":["8384"],"profile":"sample","roles":["tester"]})
        }
        "chat_assignment.staffing_delegate_stop" => {
            seed(
                s,
                t,
                tool,
                json!({"action":"staffing_delegate","project":"delta","people":["8384"],"profile":"sample","roles":["tester"]}),
            );
            json!({})
        }
        "chat_person.rename" => json!({"person":"8382","name":opaque()}),
        "chat_person.resident_spawn" => json!({"name":opaque()}),
        "chat_person.resident_hire" | "chat_person.resident_switch" => {
            json!({"project":"aux","person":"8384","harness":"pi"})
        }
        "chat_person.resident_kill" => json!({"person":"8384","confirm_delete_history":true}),
        "chat_person.resident_fire" => json!({"project":"aux","person":"8384"}),
        "chat_person.resident_restart" | "chat_person.resident_stop" => json!({"person":"8384"}),
        "chat_group.create" => json!({"name":opaque(),"members":["8382"]}),
        "chat_group.assign" | "chat_group.archive" | "chat_group.rename" | "chat_group.move"
        | "chat_group.members" => {
            seed(
                s,
                t,
                tool,
                json!({"action":"create","project":"delta","name":"g1","members":["8382"]}),
            );
            a["group"] = json!("g1");
            match row.operation {
                "chat_group.rename" => json!({"name":"g2"}),
                "chat_group.members" => json!({"add_members":["8383"]}),
                "chat_group.move" => {
                    seed(
                        s,
                        t,
                        tool,
                        json!({"action":"create","item":2,"project":"delta","name":"g2","members":["8383"]}),
                    );
                    json!({"member":"8383","from_group":"g2"})
                }
                "chat_group.assign" => json!({"order":goal(s,t,false)["goal"]}),
                _ => json!({}),
            }
        }
        "chat_message.project" => json!({"project":"aux","text":opaque()}),
        "chat_message.direct" => json!({"recipient":"8382","text":opaque()}),
        "chat_inquiry" => {
            s.secretary(&call(
                t,
                "chat_lookup",
                json!({"view":"attention","project":"delta"}),
            ))
            .unwrap();
            json!({"question":opaque()})
        }
        "chat_briefing.subscribe" => {
            json!({"kind":"daily","enabled":true,"minute":465,"timezone":"UTC"})
        }
        "chat_briefing.set" => json!({"enabled":true}),
        "chat_briefing.track" => json!({"text":opaque()}),
        "chat_briefing.revise" | "chat_briefing.cancel" | "chat_briefing.finish" => {
            let r = seed(
                s,
                t,
                tool,
                json!({"action":"track","project":"delta","text":opaque()}),
            );
            if row.operation == "chat_briefing.revise" {
                a["text"] = json!(opaque());
            }
            json!({"matter_id":r["matter_id"]})
        }
        "chat_briefing.track_order" => {
            json!({"briefing_id":opaque(),"order_id":goal(s,t,false)["goal"]})
        }
        "chat_meeting.policy" => json!({"enabled":false,"meeting_scope":"all_new_and_reopened"}),
        "chat_meeting.open" => {
            json!({"goal":goal(s,t,false)["goal"],"topic":opaque(),"question":opaque(),"impact":opaque(),"options":[opaque(),opaque()],"reserve_decision":true})
        }
        _ if tool == "chat_meeting" => {
            let args = args(
                s,
                t,
                &rows().find(|r| r.operation == "chat_meeting.open").unwrap(),
            );
            seed(s, t, tool, args);
            match row.operation {
                "chat_meeting.amend" => {
                    json!({"question":opaque(),"impact":opaque(),"options":[opaque(),opaque()]})
                }
                "chat_meeting.decide" => json!({"choice":1}),
                "chat_meeting.speak" => json!({"text":opaque()}),
                "chat_meeting.takeover" => {
                    json!({"conclusion":opaque(),"basis":opaque(),"conditions":opaque()})
                }
                _ => json!({}),
            }
        }
        "chat_model_config.runtime_clean" => {
            let root = goal(s, t, false);
            let job = s.work_control(WorkCommand::Next).unwrap().value;
            assert_eq!(job["order_id"], root["goal"]);
            seed(
                s,
                t,
                "chat_assignment",
                json!({"action":"runtime","project":"delta","people":["8381"],"profile":"sample"}),
            );
            json!({"project":"delta","person":"8381","clean_mode":"cancel_pending"})
        }
        "chat_model_config.profile_create" => {
            json!({"harness":"codex","name":"p1","profile_id":"p1"})
        }
        "chat_model_config.service_set" => json!({"timezone":"UTC+08:00"}),
        _ if tool == "chat_model_config" => {
            seed(
                s,
                t,
                tool,
                json!({"action":"profile_create","harness":"codex","name":"p1","profile_id":"p1"}),
            );
            match row.operation {
                "chat_model_config.profile_enable" => {
                    seed(
                        s,
                        t,
                        tool,
                        json!({"action":"profile_disable","profile":"p1"}),
                    );
                    json!({"profile":"p1"})
                }
                "chat_model_config.profile_edit" => json!({"profile":"p1","name":"p2"}),
                "chat_model_config.default_set" => json!({"harness":"codex","profile":"p1"}),
                "chat_model_config.default_clear" => {
                    seed(
                        s,
                        t,
                        tool,
                        json!({"action":"default_set","harness":"codex","profile":"p1"}),
                    );
                    json!({"harness":"codex"})
                }
                "chat_model_config.chat_bind" => json!({"person":"8382","profile":"p1"}),
                "chat_model_config.chat_unbind" => json!({"person":"8382"}),
                _ => json!({"profile":"p1"}),
            }
        }
        "chat_governance.issue_report"
        | "chat_governance.relation_grant"
        | "chat_governance.relation_revoke"
        | "chat_governance.issue_authorize" => {
            let grant = json!({"project":"aux","action":"relation_grant","provider":"delta","module":"v26","applies_to":"v1","permissions":["report","receipt","contract"],"expires_ms":now_ms()+600_000});
            if row.operation == "chat_governance.relation_grant" {
                return grant;
            }
            let link = seed(s, t, tool, grant);
            if row.operation == "chat_governance.relation_revoke" {
                return json!({"project":"aux","action":"relation_revoke","id":link["object_id"]});
            }
            let report = json!({"project":"aux","action":"issue_report","relation":link["object_id"],"category":"contract","expected":opaque(),"actual":opaque(),"impact":opaque(),"reproduce":opaque()});
            if row.operation == "chat_governance.issue_report" {
                return report;
            }
            let issue = seed(s, t, tool, report);
            json!({"id":issue["object_id"],"round":1,"serial":1})
        }
        "chat_governance.kb_seed" => {
            json!({"entry":{"kind":"contract","title":opaque(),"content":opaque(),"basis":opaque(),"modules":["v26"],"applies_to":"v1"}})
        }
        "chat_governance.kb_flag" => {
            let req = args(
                s,
                t,
                &rows()
                    .find(|r| r.operation == "chat_governance.kb_seed")
                    .unwrap(),
            );
            let prior = seed(s, t, tool, req);
            json!({"id":prior["object_id"],"revision":1,"note":opaque()})
        }
        "chat_delivery.prepare" => json!({"method":"archive","goal":goal(s,t,false)["goal"]}),
        "chat_delivery.revise" => json!({"method":"archive","delivery":opaque()}),
        _ if tool == "chat_delivery" => json!({"delivery":opaque()}),
        _ => json!({}),
    };
    if matches!(
        row.operation,
        "chat_assignment.appoint"
            | "chat_assignment.dismiss"
            | "chat_person.rename"
            | "chat_person.resident_spawn"
            | "chat_person.resident_stop"
            | "chat_person.resident_restart"
            | "chat_person.resident_kill"
    ) {
        a.as_object_mut().unwrap().remove("project");
    }
    a.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    a
}

fn mapped(s: &Store) -> i64 {
    s.db.query_row("SELECT count(*) FROM dispatch_call_items", [], |r| r.get(0))
        .unwrap()
}

fn exercise(row: &Row) -> String {
    let (mut s, t) = setup(row.operation);
    let req = call(&t, row.selector().0, args(&mut s, &t, row));
    if let Some((field, value)) = row.selector().1 {
        assert_eq!(req["args"][field], value);
    }
    let before = board(&s);
    let items = mapped(&s);
    let changes = s.db.total_changes();
    for (key, value) in [("actor", json!("8384")), ("attempt", json!(-1))] {
        let mut invalid = req.clone();
        invalid[key] = value;
        assert_eq!(
            s.secretary(&invalid).err().unwrap().code(),
            "personal_turn_inactive"
        );
        assert_eq!(s.db.total_changes(), changes);
    }
    let ticket = match s.secretary(&req) {
        Ok(out) => out.value,
        Err(e) => {
            assert_eq!(board(&s).version, before.version);
            assert_eq!(mapped(&s), items);
            assert_eq!(s.secretary(&req).err().unwrap().code(), e.code());
            if row.path == "retired" {
                assert_eq!(
                    s.db.query_row("SELECT count(*) FROM dispatch_sources", [], |r| r
                        .get::<_, i64>(0))
                        .unwrap(),
                    0
                );
                return format!("retired:{}", e.code());
            }
            return format!("rejected:{}", e.code());
        }
    };
    let replay = s.secretary(&req).unwrap().value;
    if let Some(op) = ticket["local_inspection"]["operation"].as_str() {
        assert_eq!(replay["local_inspection"], ticket["local_inspection"]);
        assert_eq!(mapped(&s), items);
        return format!("inspection:{op}");
    }
    if ticket["state"] == "unavailable" {
        assert_eq!(replay["reason"], ticket["reason"]);
        assert_eq!(board(&s).version, before.version);
        assert_eq!(mapped(&s), items);
        return format!("unavailable:{}", field(&ticket, "reason").unwrap());
    }
    assert_eq!(mapped(&s), items + 1);
    assert!(ticket["operation_id"].is_string());
    assert_eq!(replay["operation_id"], ticket["operation_id"]);
    if row.operation == "chat_goal.create" {
        assert_eq!(ticket["state"], "READY");
        assert_eq!(replay["goal"], ticket["goal"]);
        let mut results = Vec::new();
        root_replays(&mut s.db, &mut results);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0][4], ticket["operation_id"]);
        return "direct_replay".to_owned();
    }
    if row.path == "direct" {
        assert_eq!(ticket["state"], "done");
        assert_eq!(replay["replay"], true);
        assert_eq!(replay["result"], ticket["result"]);
        assert_eq!(board(&s).version, before.version + 1);
        assert_eq!(board(&s).appointments, before.appointments);
        assert!(ticket["request"].is_null());
        let mut results = Vec::new();
        order_replays(&mut s.db, &mut results);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0][0], row.codes);
        assert_eq!(results[0][4], ticket["operation_id"]);
        return "direct_replay".to_owned();
    }
    assert_eq!(ticket["state"], "needs_review");
    assert_eq!(replay["request"], ticket["request"]);
    assert_eq!(before.version, board(&s).version);
    let q = requests::get(&s.db, field(&ticket, "request").unwrap()).unwrap();
    let raw: String =
        s.db.query_row(
            "SELECT state FROM chat_requests WHERE id=?",
            [field(&ticket, "request").unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, "item_pending");
    assert_eq!(q["state"], "pending");
    assert_eq!(q["dispatch_protocol"], 2);
    assert_eq!(q["tool"], req["tool"]);
    assert_eq!(q["operation_id"], ticket["operation_id"]);
    assert_eq!(check_pending(&mut s.db, &q), "review");
    let done = approve(&mut s, &ticket).unwrap();
    for kind in ["person_job", "project_job", "issue"] {
        if done[kind].is_object() {
            if kind == "issue" {
                assert!(done[kind]["id"].is_string());
            } else {
                assert_eq!(done[kind]["action"], req["args"]["action"]);
            }
            return format!("handoff:{kind}");
        }
    }
    assert_eq!(done["state"], "done");
    let saved = requests::get(&s.db, field(&ticket, "request").unwrap()).unwrap();
    assert_eq!(saved["state"], "done");
    assert_eq!(saved["receipt"], done);
    assert_eq!(mapped(&s), items + 1);
    "review_replay".to_owned()
}

// The same operations stay direct for an authenticated manager above.
// The secretary may only propose the exact effect for human approval.
#[test]
fn v26_secretary_assignments_require_approval_even_with_standing_access() {
    for op in [
        "chat_goal.create",
        "chat_order.create",
        "chat_order.reassign",
    ] {
        let row = rows().find(|r| r.operation == op).unwrap();
        let (mut s, t) = secretary_setup(op);
        let req = call(&t, row.selector().0, args(&mut s, &t, &row));
        let before = board(&s).version;
        let card = s.secretary(&req).unwrap().value;
        assert_eq!(card["state"], "needs_review", "{op}: {card}");
        assert_eq!(s.secretary(&req).unwrap().value["request"], card["request"]);
        assert_eq!(board(&s).version, before);
        let done = approve(&mut s, &card).unwrap();
        assert!(
            done["goal"].is_string() || done["order_id"].is_string(),
            "{op}: {done}"
        );
        assert_eq!(board(&s).version, before + 1);
    }
}

#[test]
fn v26_authenticated_protocol() {
    // This fixture is separate from the immutable M71 requirements. A real
    // review replay is not a substitute for a required direct receipt.
    const EXPECTED: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/e2e/v26_protocol.tsv"
    ));
    let observed = rows()
        .map(|r| {
            eprintln!("{}", r.operation);
            (r.operation, exercise(&r))
        })
        .collect::<Vec<_>>();
    let expected = EXPECTED
        .lines()
        .skip(1)
        .map(|line| {
            let (op, evidence) = line.split_once('\t').unwrap();
            (op, evidence.to_string())
        })
        .collect::<Vec<_>>();
    assert_eq!(observed.len(), 108);
    assert_eq!(observed.len(), expected.len());
    for (got, want) in observed.iter().zip(expected) {
        assert_eq!(got, &want);
    }
}

#[test]
fn v26_directory_reference_survives_pause_without_a_duplicate_question() {
    let (mut s, t) = setup("chat_project.resume");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let progress = call(&t, "chat_lookup", json!({"view":"progress","project":uid}));
    assert_eq!(
        s.secretary(&progress).unwrap().value["reason"],
        "no_visible_match"
    );
    let directory = s
        .secretary(&call(&t, "chat_lookup", json!({"view":"projects"})))
        .unwrap()
        .value;
    assert!(directory["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["project_ref"] == uid && item["status"] == "paused"));
    let view = s.secretary(&progress).unwrap().value;
    assert_eq!(view["state"], "verified", "{view}");
    assert_eq!(view["source"]["project"], "delta");
    assert_eq!(view["source"]["instance"], uid);
    let plan = s
        .secretary(&call(
            &t,
            "chat_project",
            json!({"action":"resume","project":uid}),
        ))
        .unwrap()
        .value;
    assert_eq!(plan["state"], "needs_review", "{plan}");
    let card = requests::get(&s.db, field(&plan, "request").unwrap()).unwrap();
    assert_eq!(card["effect"]["target"]["project"], "delta");
    assert_eq!(card["effect"]["target"]["instance"], uid);
    assert_eq!(
        s.db.query_row(
            "SELECT count(*) FROM chat_requests WHERE kind='question'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let job = approve(&mut s, &plan).unwrap()["project_job"].clone();
    assert_eq!(job["expected_instance"], uid);
    assert_eq!(job["project"], "delta");
    assert_eq!(job["before_status"], "paused");
    assert_eq!(job["after_status"], "active");
    assert_eq!(job["action"], "resume");
}

#[test]
fn v26_directory_reference_never_aliases_a_different_live_name() {
    let (mut s, t) = setup("chat_project.resume");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.secretary(&call(&t, "chat_lookup", json!({"view":"projects"})))
        .unwrap();
    s.execute_control(ControlCommand::CreateProject {
        name: uid.clone(),
        location: "/unused/collision".into(),
        hub_git_path: "/unused/collision".into(),
    })
    .unwrap();
    let req = call(&t, "chat_project", json!({"action":"resume","project":uid}));
    let e = s
        .secretary(&req)
        .expect_err("ambiguous project must be rejected");
    assert_eq!(e.code(), "ambiguous_project_reference");
    assert_eq!(
        s.db.query_row("SELECT count(*) FROM chat_requests", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn v26_meeting_policy_does_not_broaden_a_partial_request() {
    for scope in [None, Some("automatic_only"), Some("manual_only")] {
        let (mut s, t) = secretary_setup("chat_meeting.policy");
        let mut args = json!({"action":"policy","project":"delta","enabled":false});
        if let Some(scope) = scope {
            args["meeting_scope"] = json!(scope);
        }
        let before = board(&s).version;
        let req = call(&t, "chat_meeting", args);
        let result = s.secretary(&req).unwrap().value;
        assert_eq!(result["state"], "unavailable", "{scope:?} {result}");
        assert_eq!(result["reason"], "meeting_policy_all_or_none");
        assert_eq!(board(&s).version, before);
        for table in ["meeting_policy", "chat_requests"] {
            assert_eq!(
                s.db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }
}

#[test]
fn v26_meeting_policy_never_asks_for_a_target_before_validating_scope() {
    let (mut s, t) = secretary_setup("chat_meeting.policy");
    s.execute_control(ControlCommand::CreateProject {
        name: "aux".into(),
        location: "/unused/aux".into(),
        hub_git_path: "/unused/aux".into(),
    })
    .unwrap();
    // A prior unresolved topic asks the secretary to clarify among live projects.
    s.db.execute(
        "INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms)
        VALUES(?1,?2,?3,'chat_lookup','','{}',?4,?5)",
        params![
            opaque(),
            t["session"].as_str(),
            t["request_id"].as_str(),
            json!({"state":"verified","source":{"unresolved_topic_project":opaque()}}).to_string(),
            now_ms()
        ],
    )
    .unwrap();
    let mut args = json!({"action":"policy","enabled":false,"meeting_scope":"automatic_only"});
    let r = s
        .secretary(&call(&t, "chat_meeting", args.clone()))
        .unwrap()
        .value;
    assert_eq!(r["reason"], "meeting_policy_all_or_none", "{r}");
    for table in ["meeting_policy", "chat_requests", "chat_open_matters"] {
        assert_eq!(
            s.db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    args["meeting_scope"] = json!("all_new_and_reopened");
    let r = s.secretary(&call(&t, "chat_meeting", args)).unwrap().value;
    assert!(r["request"].is_string(), "{r}");
    assert_eq!(
        s.db.query_row("SELECT kind FROM chat_requests", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "question"
    );
}
