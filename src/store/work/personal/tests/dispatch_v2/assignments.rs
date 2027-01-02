//! Authenticated protocol fixtures. All content is opaque.
use super::*;
mod planning;
mod projects;
fn setup() -> (Store, Value, Value) {
    super::setup_v2(true)
}

fn invoke(t: &Value, name: &str, args: &Value) -> Value {
    let mut req = tool(t, args);
    req["tool"] = json!(name);
    req
}
fn create(t: &Value, spec: &Value, i: i64) -> Value {
    invoke(
        t,
        "assignment_create",
        &json!({"item":i,"intent":"execute","project_ref":spec["project_ref"],"goal":mint_random_hex(12).unwrap(),"constraints":{"work_kind":"read_only"}}),
    )
}
fn query(s: &mut Store, args: &Value) -> Result<Value> {
    s.secretary(&json!({"action":"personal.assignments","query":args}))
        .map(|v| v.value)
}
fn next(s: &mut Store, t: &Value, attach: bool) -> Value {
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(8).unwrap()})).unwrap();
    let id = mint_random_hex(8).unwrap();
    let mut req = message(&s.db, &id);
    req["dispatch_protocol"] = json!(2);
    req["text"] = json!(mint_random_hex(8).unwrap());
    if attach {
        req["local_sources"] = json!(["/unused/a", "/unused/b"]);
    }
    s.secretary(&req).unwrap();
    launch(&s.db, &id).unwrap()
}

#[test]
fn assignment_receipt_names_the_staffing_role_without_claiming_acceptance() {
    let (mut s, t, spec) = setup();
    let mut staff = create(&t, &spec, 1);
    staff["args"]["intent"] = json!("staff");
    staff["args"]["constraints"] =
        json!({"restrictions":mint_random_hex(9).unwrap(),"review":"before_dispatch"});
    let mut note = create(&t, &spec, 2);
    note["args"]["intent"] = json!("record");
    let batch = invoke(
        &t,
        "assignment_create",
        &json!({"items":[staff["args"],note["args"],create(&t,&spec,3)["args"]]}),
    );
    let rows = s.secretary(&batch).unwrap().value["items"].clone();
    assert_eq!(rows[0]["state"], "registered");
    assert_eq!(rows[0]["intent"], "staff");
    assert_eq!(rows[1]["intent"], "record");
    assert_eq!(rows[2]["intent"], "execute");
    assert!(rows[2].get("staffing_planner_role").is_none());
    assert_eq!(rows[0]["staffing_planner_role"], "general_manager");
    assert!(rows[0].get("accepted").is_none());
    assert!(rows[0].get("manager").is_none());
    assert!(rows[1].get("staffing_planner_role").is_none());
    let revise = invoke(
        &t,
        "assignment_revise",
        &json!({
            "assignment_ref":rows[0]["assignment_ref"], "item":4, "expected_revision":1,
            "changes":{"intent":"record"}
        }),
    );
    let revised = s.secretary(&revise).unwrap().value;
    assert_eq!(revised["state"], "revised");
    assert_eq!(revised["intent"], "record");
    assert!(revised.get("staffing_planner_role").is_none());
    // Replaying the first operation must still describe the original revision.
    assert_eq!(s.secretary(&batch).unwrap().value["items"], rows);
    assert_eq!(count(&s.db, "assignment_attempts"), 0);
    assert_eq!(count(&s.db, "work_orders"), 0);
}

#[test]
fn assignments_keep_their_first_operation_and_use_immutable_revision_receipts() {
    let (mut s, t, spec) = setup();
    let first = create(&t, &spec, 1);
    let args = json!({"items":[first["args"],create(&t,&spec,2)["args"]]});
    let batch = invoke(&t, "assignment_create", &args);
    let rows = s.secretary(&batch).unwrap().value["items"].clone();
    assert_ne!(rows[0]["assignment_ref"], rows[1]["assignment_ref"]);
    assert_ne!(rows[0]["operation_id"], rows[1]["operation_id"]);
    assert_eq!(s.secretary(&batch).unwrap().value["items"], rows);
    assert_eq!(
        s.secretary(&first).unwrap().value["assignment_ref"],
        rows[0]["assignment_ref"]
    );
    assert_eq!(
        s.secretary(&create(&t, &spec, 1)).unwrap_err().code(),
        "assignment_item_changed"
    );
    for i in [1, 3] {
        let mut req = tool(&t, &spec);
        req["args"]["item"] = json!(i);
        assert_eq!(
            s.secretary(&req).unwrap_err().code(),
            "assignment_item_reserved"
        );
    }
    let t = next(&mut s, &t, false);
    assert_eq!(t["assignments"]["items"].as_array().unwrap().len(), 2);
    let id = &rows[0]["assignment_ref"];
    let change = invoke(
        &t,
        "assignment_revise",
        &json!({"item":1,"assignment_ref":id,"expected_revision":1,
        "changes":{"paused":true,"constraints":{"delivery":"local_only"}}}),
    );
    let result = s.secretary(&change).unwrap().value;
    assert_eq!(result["revision"], 2);
    assert_eq!(result["operation_id"], rows[0]["operation_id"]);
    let mut stale = change.clone();
    stale["args"]["item"] = json!(2);
    assert_eq!(
        s.secretary(&stale).unwrap_err().code(),
        "assignment_revision_changed"
    );
    let view = query(&mut s, &json!({"assignment_ref":id})).unwrap();
    assert_eq!(view["assignment"]["blocked"], "paused");
    assert_eq!(view["assignment"]["constraints"]["work_kind"], "read_only");
    let cancel = invoke(
        &t,
        "assignment_withdraw",
        &json!({"item":1,"assignment_ref":id,"expected_revision":2}),
    );
    assert_eq!(s.secretary(&cancel).unwrap().value["revision"], 3);
    assert_eq!(s.secretary(&cancel).unwrap().value["revision"], 3);
    assert_eq!(s.secretary(&change).unwrap().value["revision"], 2);
    let more = s.secretary(&create(&t, &spec, 1)).unwrap().value;
    assert_ne!(&more["assignment_ref"], id);
    let page = query(&mut s, &json!({})).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        query(&mut s, &json!({"assignment_ref":id})).unwrap()["assignment"]["state"],
        "withdrawn"
    );
    for (table, expected) in [
        ("assignments", 3),
        ("assignment_revisions", 5),
        ("dispatch_call_items", 3),
        ("dispatch_sources", 2),
        ("chat_open_matters", 0),
        ("secretary_matters", 0),
        ("dispatch_items", 0),
        ("order_dispatch", 0),
    ] {
        assert_eq!(count(&s.db, table), expected, "{table}");
    }
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn assignments_page_is_read_only_has_a_stable_upper_bound_and_rechecks_access() {
    let (mut s, t, spec) = setup();
    let mut ids = vec![];
    for i in 0..=25 {
        if i > 0 {
            let mut req = create(&t, &spec, i);
            req["args"]["goal"] = json!("界".repeat(175));
            ids.push(s.secretary(&req).unwrap().value["assignment_ref"].clone());
        }
        if [0, 1, 8, 9, 25].contains(&i) {
            let before = s.db.total_changes();
            let view = query(&mut s, &json!({})).unwrap();
            assert_eq!(s.db.total_changes(), before);
            assert_eq!(view["items"].as_array().unwrap().len() as i64, i.min(8));
            assert_eq!(view["more"], i > 8);
            if i > 0 {
                assert_eq!(view["items"][0]["truncated"], true);
                assert_eq!(
                    field(&view["items"][0], "summary").unwrap().chars().count(),
                    160
                );
            }
        }
    }
    let start = query(&mut s, &json!({"selected_ref":ids[0]})).unwrap();
    assert_eq!(start["items"][0]["assignment_ref"], ids[0]);
    let old = json!({"cursor":start["cursor"]});
    let mut bad = old.clone();
    bad["cursor"] = json!(format!("{}x", field(&old, "cursor").unwrap()));
    assert_eq!(
        query(&mut s, &bad).unwrap_err().code(),
        "assignment_cursor_expired"
    );
    let later = s.secretary(&create(&t, &spec, 26)).unwrap().value;
    let mut page = start;
    let mut observed = vec![];
    loop {
        for r in page["items"].as_array().unwrap() {
            assert!(!observed.contains(&r["assignment_ref"]));
            observed.push(r["assignment_ref"].clone());
        }
        if page["more"] != true {
            break;
        }
        page = query(&mut s, &json!({"cursor":page["cursor"]})).unwrap();
    }
    assert_eq!(observed.len(), 25);
    assert!(ids.iter().all(|id| observed.contains(id)));
    assert!(!observed.contains(&later["assignment_ref"]));
    let t = next(&mut s, &t, false);
    let change = invoke(
        &t,
        "assignment_revise",
        &json!({"item":1,"assignment_ref":ids[0],"expected_revision":1,"changes":{"paused":true}}),
    );
    assert_eq!(
        s.secretary(&change).unwrap_err().code(),
        "assignment_reference_required"
    );
    let target = json!({"assignment_ref":ids[0]});
    let lookup = s
        .secretary(&invoke(&t, "assignment_read", &target))
        .unwrap()
        .value;
    assert_eq!(lookup["assignment"]["goal"], "界".repeat(175));
    let evidence = json!({"action":"personal.evidence","request_id":t["request_id"],"call_id":lookup["call_id"]});
    assert_eq!(
        s.secretary(&evidence).unwrap().value["result"]["assignment"]["goal"],
        lookup["assignment"]["goal"]
    );
    assert_eq!(s.secretary(&change).unwrap().value["revision"], 2);
    let version = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(&json!({"action":"access","version":version,"project":"delta","instance":spec["project_ref"],"enabled":false})).unwrap();
    assert_eq!(
        query(&mut s, &old).unwrap_err().code(),
        "assignment_cursor_expired"
    );
    assert!(query(&mut s, &target).is_err());
    let writes = count(&s.db, "assignment_revisions");
    let calls = count(&s.db, "chat_calls");
    let mut edit = change.clone();
    edit["args"]["item"] = json!(2);
    edit["args"]["expected_revision"] = json!(2);
    let cancel = invoke(
        &t,
        "assignment_withdraw",
        &json!({"item":3,"assignment_ref":ids[0],"expected_revision":2}),
    );
    for req in [&change, &edit, &cancel] {
        assert_eq!(s.secretary(req).unwrap_err().code(), "assignment_not_found");
    }
    assert_eq!(count(&s.db, "assignment_revisions"), writes);
    assert_eq!(count(&s.db, "chat_calls"), calls);
    assert_eq!(
        s.secretary(&evidence).unwrap_err().code(),
        "assignment_not_found"
    );
    assert_eq!(query(&mut s, &json!({})).unwrap()["items"], json!([]));
}

#[test]
fn assignments_same_name_is_not_the_same_instance_even_between_pages() {
    let (mut s, t, spec) = setup();
    let mut id = Value::Null;
    for i in 1..=9 {
        id = s.secretary(&create(&t, &spec, i)).unwrap().value["assignment_ref"].clone();
    }
    let old = query(&mut s, &json!({})).unwrap();
    let tx = s.db.transaction().unwrap();
    tx.execute("DELETE FROM project_instances WHERE project='delta'", [])
        .unwrap();
    tx.execute(
        "INSERT INTO project_instances VALUES('delta',?,?)",
        params![mint_random_hex(16).unwrap(), mint_random_hex(16).unwrap()],
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(
        query(&mut s, &json!({"cursor":old["cursor"]})).unwrap()["items"],
        json!([])
    );
    assert!(query(&mut s, &json!({"assignment_ref":id})).is_err());
    assert!(s.secretary(&create(&t, &spec, 10)).is_err());
}

#[test]
fn assignments_selected_sources_are_scoped_ordered_locators_never_paths() {
    let (mut s, t, spec) = setup();
    let t = next(&mut s, &t, true);
    let mut req = create(&t, &spec, 1);
    req["args"]["source_indices"] = json!([2, 2]);
    assert!(s.secretary(&req).is_err());
    req["args"]["source_indices"] = json!([2, 1]);
    let id = s.secretary(&req).unwrap().value["assignment_ref"].clone();
    let t2 = next(&mut s, &t, false);
    assert!(!t2["assignments"].to_string().contains("/unused"));
    let delta = invoke(
        &t2,
        "assignment_revise",
        &json!({"assignment_ref":id,"item":1,"expected_revision":1,"changes":{"goal":mint_random_hex(8).unwrap()}}),
    );
    s.secretary(&delta).unwrap();
    let detail = query(&mut s, &json!({"assignment_ref":id})).unwrap()["assignment"].clone();
    assert!(!detail.to_string().contains("/unused"));
    assert_eq!(
        detail["sources"][0]["locator"],
        json!({"turn":t["request_id"],"index":2,"version":1})
    );
    assert_eq!(detail["sources"][1]["locator"]["index"], 1);
    assert!(detail["sources"][1]["digest"].is_null());
    assert_eq!(detail["sources_ready"], false);
    assert_eq!(detail["blocked"], "source_unavailable");
    database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    let t3 = next(&mut s, &t2, true);
    let replacement = invoke(
        &t3,
        "assignment_revise",
        &json!({"assignment_ref":id,"item":1,"expected_revision":2,
        "changes":{"replace_sources":true,"source_indices":[1]}}),
    );
    s.secretary(&replacement).unwrap();
    let updated = query(&mut s, &json!({"assignment_ref":id})).unwrap();
    let sources = &updated["assignment"]["sources"];
    assert_eq!(sources.as_array().unwrap().len(), 1);
    assert_eq!(sources[0]["locator"]["turn"], t3["request_id"]);
    let prior: String =
        s.db.query_row(
            "SELECT sources FROM assignment_revisions WHERE revision=2",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&prior).unwrap(),
        detail["sources"]
    );
    database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    let mut fake = create(&t3, &spec, 1);
    fake["args"]["origin_node"] = json!(mint_random_hex(16).unwrap());
    assert!(s.secretary(&fake).is_err());
}

#[test]
fn assignments_only_from_current_authenticated_composer_and_all_or_none() {
    let (mut s, t, spec) = setup();
    let mut req = create(&t, &spec, 1);
    let mut other = req["args"].clone();
    other["item"] = json!(2);
    other["source"] = json!("test");
    let batch = invoke(
        &t,
        "assignment_create",
        &json!({"items":[req["args"],other]}),
    );
    assert!(s.secretary(&batch).is_err());
    req["actor"] = json!("0");
    assert!(s.secretary(&req).is_err());
    req["actor"] = t["to"]["id"].clone();
    req["attempt"] = json!(42);
    assert!(s.secretary(&req).is_err());
    req["attempt"] = t["starts"].clone();
    s.db.execute(
        "UPDATE personal_turns SET body=json_set(body,'$.review_required',json('true'))",
        [],
    )
    .unwrap();
    assert_eq!(s.secretary(&req).unwrap_err().code(), "review_required");
    for table in [
        "assignments",
        "assignment_revisions",
        "dispatch_sources",
        "dispatch_call_items",
        "assignment_outbox",
    ] {
        assert_eq!(count(&s.db, table), 0);
    }
}

#[test]
fn assignments_manager_epoch_and_session_revocation_are_transactional() {
    let (mut s, t, spec) = setup();
    let id = s.secretary(&create(&t, &spec, 1)).unwrap().value["assignment_ref"].clone();
    let mut unbound = create(&t, &spec, 2);
    unbound["args"]
        .as_object_mut()
        .unwrap()
        .remove("project_ref");
    s.secretary(&unbound).unwrap();
    let version = |s: &Store| {
        s.db.query_row(
            "SELECT version FROM assignment_outbox WHERE assignment_id=?",
            [id.as_str()],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let original = director::appointment(&s.db).unwrap();
    s.db.execute_batch("CREATE TEMP TRIGGER fail BEFORE INSERT ON assignment_outbox BEGIN SELECT raise(ABORT,'failure'); END;").unwrap();
    {
        let tx = s.db.transaction().unwrap();
        assert!(director::replace_appointment(&tx, None, &json!({})).is_err());
    }
    assert_eq!(director::appointment(&s.db).unwrap(), original);
    let revoke = json!({"action":"personal.revoke","session":t["session"]});
    assert!(s.secretary(&revoke).is_err());
    assert_eq!(count(&s.db, "chat_sessions"), 1);
    s.db.execute_batch("DROP TRIGGER fail;").unwrap();
    let tx = s.db.transaction().unwrap();
    director::replace_appointment(&tx, None, &json!({})).unwrap();
    tx.commit().unwrap();
    let drain = |s: &mut Store| {
        for _ in 0..12 {
            if s.execute_control(ControlCommand::AdvanceAssignment)
                .unwrap()
                .value["due_ms"]
                .is_null()
            {
                return;
            }
        }
        panic!("unbounded drain")
    };
    drain(&mut s);
    assert_eq!(version(&s), 2);
    assert_eq!(
        s.db.query_row(
            "SELECT count(*) FROM assignment_outbox WHERE assignment_id IS NOT NULL AND version=1",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    s.secretary(&revoke).unwrap();
    assert_eq!(
        query(&mut s, &json!({"assignment_ref":id})).unwrap()["assignment"]["authorized"],
        false
    );
    drain(&mut s);
    assert_eq!(version(&s), 3);
    assert_eq!(count(&s.db, "dispatch_items"), 0);
}

#[test]
fn assignments_reject_a_fresh_legacy_goal_even_before_the_first_registration() {
    let (mut s, t, spec) = setup();
    assert_eq!(
        s.secretary(&tool(&t, &spec)).unwrap_err().code(),
        "assignment_intake_required"
    );
    for table in [
        "dispatch_sources",
        "dispatch_call_items",
        "dispatch_items",
        "chat_requests",
        "chat_calls",
        "order_dispatch",
    ] {
        assert_eq!(count(&s.db, table), 0);
    }
    s.secretary(&create(&t, &spec, 1)).unwrap();
}

#[test]
fn assignments_clarification_preserves_the_original_human_source_through_reask() {
    let (mut s, t, spec) = setup();
    let parent = next(&mut s, &t, true);
    let q = ask(&mut s, &parent);
    let first = resume(&mut s, &parent, &q);
    let q2 = ask(&mut s, &first);
    assert!(s.secretary(&create(&first, &spec, 1)).is_err());
    let leaf = resume(&mut s, &first, &q2);
    assert!(leaf["assignments"]["items"].is_array());
    assert_eq!(leaf["parent_turn"], parent["request_id"]);
    assert_eq!(leaf["root_question_id"], q["request"]);
    assert!(s.secretary(&tool(&leaf, &spec)).is_err());
    let mut req = create(&leaf, &spec, 1);
    req["args"]["source_indices"] = json!([1]);
    let a = s.secretary(&req).unwrap().value;
    let replay = s.secretary(&req).unwrap().value;
    assert_ne!(replay["call_id"], a["call_id"]);
    for key in [
        "assignment_ref",
        "operation_id",
        "revision",
        "item",
        "state",
    ] {
        assert_eq!(replay[key], a[key])
    }
    assert_eq!(
        s.secretary(&create(&leaf, &spec, 2)).unwrap_err().code(),
        "resume_already_consumed"
    );
    assert!(s
        .secretary(&invoke(
            &leaf,
            "chat_question",
            &json!({"question":"Q","choices":["A","B"]})
        ))
        .is_err());
    let (turn,source,answer,call):(String,String,String,String)=s.db.query_row(
          "SELECT a.origin_turn,r.sources->>'$[0].locator.turn',r.authority->>'$.answer.question',c.turn
           FROM assignments a JOIN assignment_revisions r ON r.assignment_id=a.id
           JOIN chat_calls c ON c.id=r.authority->>'$.answer.call' AND c.tool='assignment_create'
           WHERE r.turn=a.origin_turn AND r.call_id IS NULL",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(turn, parent["request_id"]);
    assert_eq!(source, turn);
    assert_eq!(answer, q2["request"]);
    assert_eq!(call, leaf["request_id"]);
    assert_eq!(count(&s.db, "assignment_revisions"), 1);
    assert_eq!(count(&s.db, "order_dispatch"), 0);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn assignments_clarification_reprojects_the_current_revision_and_does_not_authorize_disclosures() {
    let (mut s, t, spec) = setup();
    let a = s.secretary(&create(&t, &spec, 1)).unwrap().value;
    let parent = next(&mut s, &t, false);
    let q = ask(&mut s, &parent);
    let leaf = resume(&mut s, &parent, &q);
    assert_eq!(
        leaf["assignments"]["items"][0]["assignment_ref"],
        a["assignment_ref"]
    );
    let edit = invoke(
        &leaf,
        "assignment_revise",
        &json!({"assignment_ref":a["assignment_ref"],"item":1,"expected_revision":1,
        "changes":{"paused":true}}),
    );
    let revised = s.secretary(&edit).unwrap().value;
    assert_eq!(revised["revision"], 2);
    assert_eq!(revised["operation_id"], a["operation_id"]);
    let next_turn = next(&mut s, &leaf, false);
    let q = ask(&mut s, &next_turn);
    let leaf = resume(&mut s, &next_turn, &q);
    s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.review_required',json('true')) WHERE request_id=?",[next_turn["request_id"].as_str().unwrap()]).unwrap();
    assert_eq!(
        s.secretary(&invoke(
            &leaf,
            "assignment_withdraw",
            &json!({"assignment_ref":a["assignment_ref"],"item":1,"expected_revision":2})
        ))
        .unwrap_err()
        .code(),
        "review_required"
    );
    assert_eq!(count(&s.db, "assignment_revisions"), 2);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn assignments_attachments_are_explicit_per_item_and_idempotent_on_edit() {
    let (mut s, t, spec) = setup();
    let a = s.secretary(&create(&t, &spec, 1)).unwrap().value["assignment_ref"].clone();
    let t = next(&mut s, &t, true);
    let mut req = create(&t, &spec, 1);
    assert_eq!(
        s.secretary(&req).unwrap_err().code(),
        "select_assignment_sources"
    );
    req["args"]["source_indices"] = json!([2]);
    let b = s.secretary(&req).unwrap().value["assignment_ref"].clone();
    let edit = |n, p: Value| {
        invoke(
            &t,
            "assignment_revise",
            &json!({"item":n,"assignment_ref":a,"expected_revision":n,"changes":p}),
        )
    };
    s.secretary(&edit(1, json!({"paused":true}))).unwrap();
    let read = |s: &mut Store, id: &Value| {
        query(s, &json!({"assignment_ref":id})).unwrap()["assignment"]["sources"].clone()
    };
    assert_eq!(read(&mut s, &a), json!([]));
    assert_eq!(read(&mut s, &b)[0]["locator"]["index"], 2);
    s.secretary(&edit(2, json!({"source_indices":[1]})))
        .unwrap();
    s.secretary(&edit(
        3,
        json!({"goal":mint_random_hex(10).unwrap(),"source_indices":[1]}),
    ))
    .unwrap();
    let selected = read(&mut s, &a);
    assert_eq!(selected.as_array().unwrap().len(), 1);
    assert_eq!(selected[0]["locator"]["index"], 1);
    assert!(s
        .secretary(&edit(4, json!({"replace_sources":true})))
        .is_err());
    s.secretary(&edit(
        4,
        json!({"replace_sources":true,"source_indices":[]}),
    ))
    .unwrap();
    assert_eq!(read(&mut s, &a), json!([]));
    assert_eq!(read(&mut s, &b).as_array().unwrap().len(), 1);
    database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn assignments_legacy_turn_cannot_gain_intake_capabilities() {
    let (mut s, t, spec) = super::setup();
    assert!(t["assignments"].is_null());
    let id = mint_random_hex(16).unwrap();
    for request in [
        create(&t, &spec, 1),
        invoke(
            &t,
            "assignment_revise",
            &json!({"item":2,"assignment_ref":id,"expected_revision":1,"changes":{"paused":true}}),
        ),
        invoke(
            &t,
            "assignment_withdraw",
            &json!({"item":3,"assignment_ref":id,"expected_revision":1}),
        ),
        invoke(&t, "assignment_read", &json!({})),
    ] {
        assert_eq!(
            s.secretary(&request).unwrap_err().code(),
            "assignment_secretary_required"
        );
    }
    for table in [
        "assignments",
        "assignment_revisions",
        "assignment_outbox",
        "chat_calls",
        "dispatch_sources",
        "dispatch_call_items",
        "order_dispatch",
    ] {
        assert_eq!(count(&s.db, table), 0, "{table}");
    }
    database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn assignments_late_binding_preserves_the_receiving_appointment_and_ceiling() {
    let (mut s, t, spec) = setup();
    let mut req = create(&t, &spec, 1);
    req["args"].as_object_mut().unwrap().remove("project_ref");
    let id = s.secretary(&req).unwrap().value["assignment_ref"].clone();
    let turn = next(&mut s, &t, false);
    let binding = invoke(
        &turn,
        "assignment_revise",
        &json!({"item":1,"assignment_ref":id,"expected_revision":1,
        "changes":{"project_ref":spec["project_ref"]}}),
    );
    s.secretary(&binding).unwrap();
    let detail = json!({"assignment_ref":id});
    assert_eq!(
        query(&mut s, &detail).unwrap()["assignment"]["needs_appointment"],
        false
    );
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    let tx = s.db.transaction().unwrap();
    let project = Store::query_project(&tx, "delta").unwrap().unwrap();
    let board = Board::load(&tx, &project).unwrap();
    Store::work_tx(
        &tx,
        "delta",
        "0",
        &json!({"action":"leader","agent":"8382","version":board.version,
        "request_id":mint_random_hex(8).unwrap()}),
        None,
    )
    .unwrap();
    tx.commit().unwrap();
    let next_turn = next(&mut s, &turn, false);
    let mut repeat = invoke(&next_turn, "assignment_revise", &binding["args"]);
    repeat["args"]["expected_revision"] = json!(2);
    s.secretary(&repeat).unwrap();
    let current = query(&mut s, &detail).unwrap();
    assert_eq!(current["assignment"]["blocked"], "leader_changed");
    assert_eq!(current["assignment"]["leader"], "8382");
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    assert_eq!(count(&s.db, "dispatch_items"), 0);
}

#[test]
fn assignments_active_reservation_wins_over_inactive_sibling_actions() {
    for (manager, root) in [
        ("cancelled", "reserved"),
        ("reserved", "unsent"),
        ("completed", "reserved"),
    ] {
        let (mut s, t, spec) = setup();
        let id = s.secretary(&create(&t, &spec, 1)).unwrap().value["assignment_ref"].clone();
        let tx = s.db.transaction().unwrap();
        tx.execute("INSERT INTO dispatch_items SELECT source_id,item-1,bound_uid,operation_id,
              json_object('assignment_ref',id,'assignment_revision',revision,'project_ref',bound_uid) FROM assignments",[]).unwrap();
        for (action, state) in [("manager", manager), ("root", root)] {
            tx.execute(
                "INSERT INTO dispatch_actions SELECT uid,source,slot,?1,?1,?1 FROM dispatch_items",
                [action],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO dispatch_attempts VALUES(?1,?1,?1,?2,NULL,1,1)",
                params![action, state],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let view = query(&mut s, &json!({"assignment_ref":id})).unwrap();
        assert_eq!(view["assignment"]["blocked"], "dispatch_reserved");
        let request = invoke(
            &t,
            "assignment_withdraw",
            &json!({"assignment_ref":id,"expected_revision":1,"item":2}),
        );
        assert_eq!(
            s.secretary(&request).unwrap_err().code(),
            "assignment_reconcile_required"
        );
        assert_eq!(count(&s.db, "assignment_revisions"), 1);
    }
}

#[test]
fn assignment_field_errors_allow_the_same_item_to_be_corrected_without_reserving_it() {
    let (mut s, t, spec) = setup();
    let mut req = create(&t, &spec, 1);
    let limit = mint_random_hex(13).unwrap();
    req["args"]["intent"] = json!("staff");
    req["args"]["constraints"] = json!({"restrictions":limit});
    let calls = count(&s.db, "chat_calls");
    for (key, value, code) in [
        (
            "intent",
            json!(mint_random_hex(4).unwrap()),
            "invalid_assignment_intent",
        ),
        ("intent", json!({"staff":null}), "invalid_assignment_intent"),
        ("item", json!(0), "invalid_assignment_item"),
        (
            "constraints",
            json!({"restrictions":[limit]}),
            "invalid_assignment_constraints",
        ),
        (
            "constraints",
            json!({"unknown":1}),
            "invalid_assignment_constraints",
        ),
        ("unknown", json!(1), "invalid_assignment_fields"),
        ("items", json!([req["args"]]), "invalid_assignment_batch"),
    ] {
        let mut bad = req.clone();
        bad["args"][key] = value;
        assert_eq!(s.secretary(&bad).unwrap_err().code(), code);
    }
    let mut missing = req.clone();
    missing["args"].as_object_mut().unwrap().remove("item");
    assert_eq!(
        s.secretary(&missing).unwrap_err().code(),
        "invalid_assignment_item"
    );
    assert_eq!(count(&s.db, "chat_calls"), calls);
    assert_eq!(count(&s.db, "assignments"), 0);
    let row = s.secretary(&req).unwrap().value;
    assert_eq!(
        s.secretary(&req).unwrap().value["operation_id"],
        row["operation_id"]
    );
    let detail = query(&mut s, &json!({"assignment_ref":row["assignment_ref"]})).unwrap();
    assert_eq!(detail["assignment"]["constraints"]["restrictions"], limit);
    assert_eq!(count(&s.db, "assignments"), 1);
    assert_eq!(count(&s.db, "order_dispatch"), 0);
}

#[test]
fn assignment_target_revision_never_backfills_the_unbound_receipt() {
    let (mut s, t, spec) = setup();
    let mut first = create(&t, &spec, 1);
    first["args"].as_object_mut().unwrap().remove("project_ref");
    let initial = s.secretary(&first).unwrap().value;
    assert_eq!(initial["blocked"], "project_required");
    assert!(initial.get("project_name").is_none());
    let revision = invoke(
        &t,
        "assignment_revise",
        &json!({
            "item":1, "assignment_ref":initial["assignment_ref"],"expected_revision":1,
            "changes":{"project_name":"delta"}
        }),
    );
    let revised = s.secretary(&revision).unwrap().value;
    assert_eq!(revised["project_name"], "delta");
    assert_eq!(revised["revision"], 2);
    assert_eq!(revised["operation_id"], initial["operation_id"]);
    let replay = s.secretary(&first).unwrap().value;
    assert_eq!(replay["revision"], 1);
    assert!(replay.get("project_name").is_none());
    assert_eq!(count(&s.db, "assignment_revisions"), 2);
}

#[test]
fn assignment_receipt_requires_a_project_for_delegation_and_resumes_the_same_item() {
    for intent in ["record", "staff", "execute", "create"] {
        let (mut s, t, spec) = setup();
        let mut request = create(&t, &spec, 1);
        let args = request["args"].as_object_mut().unwrap();
        args.remove("project_ref");
        args.insert("intent".into(), json!(intent));
        let receipt = s.secretary(&request).unwrap().value;
        assert_eq!(receipt["state"], "registered");
        planning::drain(&mut s);
        assert_eq!(count(&s.db, "assignment_attempts"), 0);
        assert_eq!(count(&s.db, "work_orders"), 0);
        if intent == "record" {
            assert!(receipt.get("blocked").is_none());
            assert!(receipt.get("next").is_none());
            continue;
        }
        assert_eq!(receipt["blocked"], "project_required");
        let next = &receipt["next"];
        assert_eq!(next["tool"], "assignment_revise");
        assert_eq!(next["assignment_ref"], receipt["assignment_ref"]);
        assert_eq!(next["expected_revision"], 1);
        let q = ask(&mut s, &t);
        let leaf = resume(&mut s, &t, &q);
        let revision = invoke(
            &leaf,
            "assignment_revise",
            &json!({
                "item":1, "assignment_ref":next["assignment_ref"], "expected_revision":1,
                "changes":{"project_ref":spec["project_ref"]}
            }),
        );
        let bound = s.secretary(&revision).unwrap().value;
        assert_eq!(bound["operation_id"], receipt["operation_id"]);
        assert_eq!(bound["assignment_ref"], receipt["assignment_ref"]);
        assert_eq!(bound["revision"], 2);
        assert!(bound.get("next").is_none());
        assert!(bound.get("blocked").is_none());
        assert_eq!(count(&s.db, "assignments"), 1);
        assert_eq!(count(&s.db, "assignment_revisions"), 2);
        assert_eq!(count(&s.db, "work_orders"), 0);
    }
}
