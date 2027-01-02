//! One-off goals remain private receipts, even when the local owner links
//! several deliveries. All content crossing the protocol is opaque.
use super::*;

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

fn no_project_grant(s: &Store, project: &str) {
    let uid = knowledge::uid(&s.db, project).unwrap();
    assert_eq!(
        secretary::dispatch_access(&s.db, project, &uid).unwrap(),
        None
    );
    assert!(!secretary::report_access(&s.db, project, &uid).unwrap());
}

fn issue_one(s: &mut Store, rec: &Value, excluded: &[&str]) -> Value {
    assert!(advance(s));
    let p = phase(s, "pending", &Value::Null).unwrap();
    assert_eq!(p.as_array().unwrap().len(), 1);
    assert_eq!(p[0]["operation_id"], rec["operation_id"]);
    let info = phase(s, "inspect", &p[0]).unwrap();
    assert!(info["ticket"].get("tickets").is_none());
    assert_eq!(info["ticket"]["assignment_ref"], rec["assignment_ref"]);
    for value in excluded {
        assert!(!info.to_string().contains(*value));
    }
    let job = &info["ticket"];
    phase(s, "send", job).unwrap();
    tool(s, job, "manager_submit", &submit(job)).unwrap();
    let order = phase(s, "finish", job).unwrap()["update"]["goal"].clone();
    assert!(order.is_string());
    assert_eq!(phase(s, "pending", &Value::Null).unwrap(), json!([]));
    order
}

fn issued() -> (Store, Value, Value) {
    let (mut s, t) = lab(true, false);
    assert_eq!(t["project_refs"], json!([]));
    assert_eq!(t["goal_refs"][0]["goal_only"], true);
    let anchor = create(&mut s, &t, 1, false);
    issue_one(&mut s, &anchor, &[]);
    manager_routing::direct::add_project(&mut s, "omega");
    let t2 = later(&mut s, &t);
    (s, t2, anchor)
}

fn addition(s: &Store, project: &str, pin: &Value) -> Value {
    let mut args = json!({"items":[{"item":5,"intent":"execute","goal":opaque(),
        "project_ref":knowledge::uid(&s.db,project).unwrap(),"constraints":{"work_kind":"read_only"}}],
        "arrangement":{"continue_from":pin,"additions":[{"item":5,"required":true,"deliverable":opaque()}]}});
    if pin["arrangement_revision"] == 0 {
        args["arrangement"]["start"] = json!({"purpose":opaque(),"original_deliverable":opaque()});
    }
    args
}

fn read_pin(s: &mut Store, t: &Value, anchor: &Value, revision: i64) -> Value {
    let mut request = dispatch_v2::tool(t, &json!({"assignment_ref":anchor["assignment_ref"]}));
    request["tool"] = json!("assignment_read");
    let tx = s.db.transaction().unwrap();
    let baseline = requests::v2::tool_inner(&tx, &request, s.capacity, t, false)
        .unwrap()
        .value;
    tx.commit().unwrap();
    let mut read = details(s, t, anchor);
    let pin = read
        .as_object_mut()
        .unwrap()
        .remove("continue_from")
        .expect("private continuation");
    assert_eq!(
        pin,
        json!({"assignment_ref":anchor["assignment_ref"],"revision":1,"arrangement_revision":revision})
    );
    assert_eq!(read, baseline["assignment"]);
    assert!(read["leader"].is_null());
    for field in [
        "progress",
        "execution",
        "local_status",
        "result",
        "arrangement",
        "owner",
    ] {
        assert!(read.get(field).is_none(), "{field}");
    }
    let saved = receipt(&s.db, field(t, "request_id").unwrap()).unwrap();
    assert_ne!(saved["review_required"], true);
    assert_eq!(saved["review_sources"], t["review_sources"]);
    pin
}

fn local(s: &mut Store, a: &Value) -> Value {
    s.secretary(&json!({"action":"personal.matter","include_arrangement":true,
        "assignment_ref":a["assignment_ref"],"revision":a["revision"],"operation_id":a["operation_id"]})).unwrap().value
}

#[test]
fn coordinated_private_continuation_adds_only_new_goals_without_disclosing_the_first_result() {
    let (mut s, mut t, anchor) = issued();
    // Exercise a real work result. Neither the manager for the addition
    // nor a private assignment lookup receives this project's evidence.
    let work = s.next_work(None).unwrap().value;
    let run = field(&work, "run").unwrap();
    let evidence = opaque();
    let scope = opaque();
    s.work_control(WorkCommand::Stage {
        run: run.into(),
        result: json!({
            "action":"submit","evidence":evidence,
            "plan":{"scope":scope,"acceptance":opaque(),"verification":opaque(),"write_paths":[]}
        }),
    })
    .unwrap();
    assert_eq!(
        s.finish_work(run, false).unwrap().value["state"],
        "SUBMITTED"
    );
    let first = matters::detail(&mut s, &anchor).unwrap();
    assert_eq!(first["state"], "submitted");
    assert_eq!(first["target"]["order_id"], work["order_id"]);
    let original_goal = view(&mut s, &anchor)["goal"].clone();
    let mut purpose = Value::Null;
    for (previous, project) in [(0, "omega"), (1, "epsilon")] {
        assert_eq!(t["project_refs"], json!([]));
        assert!(t["goal_refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["goal_only"] == true && r["project"] == project));
        let pin = read_pin(&mut s, &t, &anchor, previous);
        let args = addition(&s, project, &pin);
        if previous == 0 {
            purpose = args["arrangement"]["start"]["purpose"].clone();
        }
        let added = register(&mut s, &t, &args, true).unwrap();
        let rec = &added["items"][0];
        assert_eq!(
            added["arrangement"],
            json!({"state":"proposed","assignment_ref":anchor["assignment_ref"],
            "arrangement_revision":previous+1})
        );
        assert_eq!(
            register(&mut s, &t, &args, false).unwrap()["arrangement"],
            added["arrangement"]
        );
        assert_eq!(orders(&s), previous + 1);
        let excluded = [
            evidence.as_str(),
            scope.as_str(),
            field(&anchor, "assignment_ref").unwrap(),
            original_goal.as_str().unwrap(),
            purpose.as_str().unwrap(),
        ];
        if previous == 0 {
            manager_routing::direct::add_project(&mut s, "epsilon");
            t = later(&mut s, &t);
            // This new turn has no registered slots. An unissued private
            // sibling still cannot serve as proof of a manager dispatch.
            assert!(details(&mut s, &t, &anchor).get("continue_from").is_none());
        }
        issue_one(&mut s, rec, &excluded);
        assert_eq!(orders(&s), previous + 2);
        let detail = local(&mut s, &anchor);
        assert_eq!(detail["target"], first["target"]);
        assert_eq!(detail["origin_turn"], first["origin_turn"]);
        let proposal = &detail["arrangement"];
        assert_eq!(proposal["arrangement_revision"], previous + 1);
        assert_eq!(proposal["purpose"], purpose);
        let members = proposal["members"].as_array().unwrap();
        assert_eq!(members.len() as i64, previous + 2);
        assert_eq!(members[0]["assignment_ref"], anchor["assignment_ref"]);
        assert_eq!(
            members.last().unwrap()["assignment_ref"],
            rec["assignment_ref"]
        );
        for member in members {
            assert_eq!(member["owner_status"], "restricted");
            assert!(member["owner"].is_null());
            assert_eq!(member["needs_reconciliation"], false);
        }
        assert!(!detail.to_string().contains(&evidence));
        assert!(!detail.to_string().contains(&scope));
        no_project_grant(&s, project);
        no_project_grant(&s, "delta");
    }
    for marker in [&evidence, &scope, purpose.as_str().unwrap()] {
        let leaked: i64 =
            s.db.query_row(
                "SELECT count(*) FROM chat_calls WHERE instr(result,?)>0",
                [marker],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leaked, 0);
    }
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM assignments WHERE authority->>'$.project.goal_only'=1"
        ),
        3
    );
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
        ),
        3
    );
    assert_eq!(
        count(&s, "SELECT count(*) FROM dispatch_sources WHERE sealed=1"),
        3
    );
    assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 0);
    verify(&s);
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn coordinated_private_continuation_rejects_unissued_and_secretary_direct_goals() {
    for direct in [false, true] {
        let (mut s, t) = lab(true, false);
        let anchor = if direct {
            let request = direct_call(&t, &direct_item(&s, &t, true, 1));
            let rec = s.secretary(&request).unwrap().value;
            let card = direct_card(&mut s, &rec);
            assert!(s.secretary(&direct_consent(&card)).unwrap().value["goal"].is_string());
            rec
        } else {
            create(&mut s, &t, 1, false)
        };
        let t2 = later(&mut s, &t);
        let read = details(&mut s, &t2, &anchor);
        assert_eq!(read["assignment_ref"], anchor["assignment_ref"]);
        assert!(read.get("continue_from").is_none());
        assert_eq!(orders(&s), i64::from(direct));
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
            ),
            0
        );
        no_project_grant(&s, "delta");
        verify(&s);
    }
}

#[test]
fn coordinated_private_continuation_rechecks_original_authority_and_issued_root_on_append() {
    for change in ["manager", "leader", "session", "instance", "receipt"] {
        let (mut s, t, anchor) = issued();
        let pin = read_pin(&mut s, &t, &anchor, 0);
        let args = addition(&s, "omega", &pin);
        match change {
            "manager" => {
                let office = director::appointment(&s.db).unwrap();
                s.director(
                    &json!({"action":"appoint","agent":"8921","epoch":office["epoch"],
                    "level":2,"projects":["omega"]}),
                    None,
                    None,
                )
                .unwrap();
            }
            "leader" => {
                s.db.execute("UPDATE work_boards SET body=json_set(body,'$.appointments.8381',?) WHERE project='delta'",[opaque()]).unwrap();
            }
            "session" => {
                s.db.execute(
                    "UPDATE chat_sessions SET session=?",
                    [mint_random_hex(16).unwrap()],
                )
                .unwrap();
            }
            "instance" => {
                let old = knowledge::uid(&s.db, "delta").unwrap();
                s.execute_control(ControlCommand::DeleteProject {
                    project_name: "delta".into(),
                    force: true,
                })
                .unwrap();
                manager_routing::direct::add_project(&mut s, "delta");
                assert_ne!(knowledge::uid(&s.db, "delta").unwrap(), old);
            }
            _ => {
                assert_eq!(s.db.execute("UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.operation_id',?) WHERE action='root'",[opaque()]).unwrap(),1);
            }
        }
        assert!(register(&mut s, &t, &args, true).is_err(), "{change}");
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 0);
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
            ),
            1
        );
        assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
        if !matches!(change, "session" | "instance") {
            let read = details(&mut s, &t, &anchor);
            assert_eq!(read["assignment_ref"], anchor["assignment_ref"]);
            assert!(read.get("continue_from").is_none(), "{change}");
        }
    }
}
