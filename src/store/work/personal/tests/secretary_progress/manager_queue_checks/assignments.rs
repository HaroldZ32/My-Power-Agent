//! Ordinary manager decisions on the third, assignment-backed provenance.
//! Opaque data exercises only the durable protocol and transaction fences.
use super::*;

fn begin_turn(s: &mut Store) -> Value {
    let key = mint_random_hex(16).unwrap();
    let mut msg = message(&s.db, &key);
    msg["dispatch_protocol"] = json!(2);
    msg["text"] = json!(mint_random_hex(16).unwrap());
    begin_with_read_policy(&s.db, &msg, true).unwrap();
    launch(&s.db, &key).unwrap()
}
fn create(s: &mut Store, t: &Value, item: i64, review: bool) -> Value {
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let mut request = dispatch_v2::tool(
        t,
        &json!({"item":item,"goal":mint_random_hex(10).unwrap(),
        "project_ref":uid,"intent":"execute","constraints":{"work_kind":"read_only","restrictions":mint_random_hex(7).unwrap(),
        "review":if review{"before_dispatch"}else{"policy"}}}),
    );
    request["tool"] = json!("assignment_create");
    s.secretary(&request).unwrap().value
}
fn lab(online: bool, access: bool) -> (Store, Value) {
    let mut s = appointment_store();
    if online {
        s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    }
    s.director(
        &json!({"action":"appoint","agent":"8921","scope":"organization","epoch":0,"level":2}),
        None,
        None,
    )
    .unwrap();
    if access {
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        s.db.execute("UPDATE secretary_service SET policy=json_set(policy,'$.allow',json_array('create'),'$.roots.delta','/unused'),
           bindings=json_set(bindings,'$.instances.delta',?) WHERE slot=1",[&uid]).unwrap();
    }
    let t = begin_turn(&mut s);
    (s, t)
}
fn advance(s: &mut Store) -> bool {
    let mut wake = false;
    for _ in 0..24 {
        let r = s
            .execute_control(ControlCommand::AdvanceAssignment)
            .unwrap()
            .value;
        wake |= r["manager_queue"] == true;
        if r["due_ms"].as_i64().is_none_or(|time| time > now_ms()) {
            return wake;
        }
    }
    panic!("unbounded assignment wake")
}
fn next(s: &mut Store, t: &Value) -> Value {
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(12).unwrap()})).unwrap();
    begin_turn(s)
}
fn edit(s: &mut Store, t: &Value, rec: &Value, withdraw: bool) -> Result<Value> {
    let mut req = dispatch_v2::tool(
        t,
        &json!({"item":1,"assignment_ref":rec["assignment_ref"],"expected_revision":rec["revision"]}),
    );
    req["tool"] = json!(if withdraw {
        "assignment_withdraw"
    } else {
        "assignment_revise"
    });
    if !withdraw {
        req["args"]["changes"] = json!({"goal":mint_random_hex(14).unwrap()});
    }
    Ok(s.secretary(&req)?.value)
}
fn ticket(s: &mut Store) -> Value {
    let p = phase(s, "pending", &Value::Null).unwrap();
    assert!(p[0].is_object(), "{p}");
    let info = phase(s, "inspect", &p[0]).unwrap();
    assert_eq!(info["ticket"]["agent"], "8381", "{info}");
    assert!(info["ticket"]["project_api"].is_null());
    assert!(info["ticket"]["assignment_ref"].is_string());
    assert!(info["context"]["item"]["outcome"].is_string());
    let t = &info["ticket"];
    phase(s, "send", t).unwrap();
    t.clone()
}
fn verify(s: &Store) {
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    database::assignments::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}
fn count(s: &Store, sql: &str) -> i64 {
    s.db.query_row(sql, [], |r| r.get(0)).unwrap()
}
fn view(s: &mut Store, rec: &Value) -> Value {
    s.secretary(
        &json!({"action":"personal.assignments","query":{"assignment_ref":rec["assignment_ref"]}}),
    )
    .unwrap()
    .value["assignment"]
        .clone()
}

#[test]
fn assignment_two_existing_items_share_a_source_but_each_manager_reply_issues_once() {
    for access in [true, false] {
        let (mut s, t) = lab(true, access);
        let one = create(&mut s, &t, 1, false);
        let two = create(&mut s, &t, 3, false);
        assert_ne!(one["operation_id"], two["operation_id"]);
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_items"), 0);
        assert!(advance(&mut s), "{}", view(&mut s, &one));
        assert!(!advance(&mut s));
        assert_eq!(count(&s, "SELECT count(*) FROM assignment_plans"), 0);
        assert_eq!(count(&s,"SELECT count(*) FROM dispatch_items WHERE slot IN (0,2) AND constraints_json->>'dispatch_protocol'=3"),2);
        let a = ticket(&mut s);
        let b = ticket(&mut s);
        assert_ne!(a["operation_id"], b["operation_id"]);
        finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(12).unwrap()})).unwrap();
        for ticket in [&b, &a] {
            let mut wrong = ticket.clone();
            wrong["assignment_revision"] = json!(7);
            assert!(tool(&mut s, &wrong, "manager_submit", &submit(&wrong)).is_err());
            tool(&mut s, ticket, "manager_submit", &submit(ticket)).unwrap();
        }
        s.secretary(&json!({"action":"recover_turns"})).unwrap();
        for ticket in [&a, &b] {
            let done = phase(&mut s, "finish", ticket).unwrap();
            assert!(done["update"]["goal"].is_string(), "{done}");
            assert_eq!(phase(&mut s, "finish", ticket).unwrap()["replay"], true);
        }
        assert_eq!(orders(&s), 2);
        assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 0);
        let later = begin_turn(&mut s);
        let actual = view(&mut s, &one);
        let result = edit(&mut s, &later, &one, true).unwrap();
        assert_eq!(result["state"], "already_issued");
        assert_eq!(result["order_id"], actual["order_id"]);
        assert_eq!(actual["assigned_to"], "8381");
        assert_eq!(count(&s, "SELECT count(*) FROM assignment_revisions"), 2);
        verify(&s);
    }
}

#[test]
fn assignment_revisions_retire_known_attempts_and_freeze_unknown_results() {
    for mode in ["withdraw", "revise", "unknown", "recorded", "reserved"] {
        let (mut s, t) = lab(true, true);
        let rec = create(&mut s, &t, 2, false);
        assert!(advance(&mut s));
        let old = if mode == "reserved" {
            phase(&mut s, "pending", &Value::Null).unwrap()[0].clone()
        } else {
            ticket(&mut s)
        };
        let later = next(&mut s, &t);
        if mode == "unknown" {
            phase(&mut s, "finish", &old).unwrap();
            assert_eq!(
                edit(&mut s, &later, &rec, false).unwrap_err().code(),
                "assignment_reconcile_required"
            );
            assert!(!advance(&mut s));
            assert_eq!(orders(&s), 0);
            verify(&s);
            continue;
        }
        if mode == "recorded" {
            tool(&mut s, &old, "manager_submit", &submit(&old)).unwrap();
        }
        let updated = edit(&mut s, &later, &rec, mode == "withdraw").unwrap();
        assert_eq!(updated["revision"], 2);
        assert_eq!(updated["operation_id"], rec["operation_id"]);
        assert_eq!(phase(&mut s, "finish", &old).unwrap()["replay"], true);
        verify(&s);
        assert_eq!(advance(&mut s), mode != "withdraw");
        assert_eq!(orders(&s), 0);
        if mode != "withdraw" {
            let new = ticket(&mut s);
            assert_ne!(old["attempt"], new["attempt"]);
            assert_eq!(new["assignment_revision"], 2);
            assert!(phase(&mut s, "finish", &old).is_err());
            assert_eq!(count(&s,"SELECT count(*) FROM dispatch_attempts WHERE state='cancelled' AND receipt->>'$.prior_constraints.assignment_revision'=1"),1);
            if mode == "recorded" {
                assert_eq!(count(&s,"SELECT count(*) FROM dispatch_attempts WHERE receipt->>'$.advice.submission.recommendation'='as_requested'"),1);
            }
            tool(&mut s, &new, "manager_submit", &submit(&new)).unwrap();
            phase(&mut s, "finish", &new).unwrap();
            assert_eq!(orders(&s), 1);
        }
        verify(&s);
    }
}

fn approval(q: &Value) -> Value {
    json!({"action":"personal.decide","decision":"approve","id":q["id"],"revision":q["revision"],
       "review_id":q["review_id"],"presented_format":q["effect"]["assignment_format"]})
}

#[test]
fn assignment_review_is_bound_to_one_attempt_and_the_actual_effect() {
    for mode in ["before", "manager", "stale", "deny", "withdraw"] {
        let (mut s, t) = lab(true, true);
        let rec = create(&mut s, &t, 1, mode != "manager");
        assert!(advance(&mut s));
        if mode == "manager" {
            let ticket = ticket(&mut s);
            let mut advice = submit(&ticket);
            advice["recommendation"] = json!("needs_review");
            tool(&mut s, &ticket, "manager_submit", &advice).unwrap();
            phase(&mut s, "finish", &ticket).unwrap();
        }
        assert_eq!(orders(&s), 0);
        assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
        let q = review_card(&s);
        assert_eq!(q["assignment_ref"], rec["assignment_ref"]);
        assert_eq!(q["effect"]["leader"], "8381");
        let request = approval(&q);
        let mut old = request.clone();
        old.as_object_mut().unwrap().remove("presented_format");
        assert!(s.secretary(&old).is_err());
        match mode {
            "deny" => {
                s.secretary(&json!({"action":"personal.decide","decision":"deny","id":q["id"],"revision":q["revision"]})).unwrap();
                assert!(!advance(&mut s));
                assert!(s.secretary(&request).is_err());
            }
            "stale" => {
                s.db.execute("UPDATE director_manager SET epoch=epoch+1", [])
                    .unwrap();
                assert!(s.secretary(&request).is_err());
                assert_eq!(
                    count(&s, "SELECT count(*) FROM chat_requests WHERE state='done'"),
                    0
                );
            }
            "withdraw" => {
                let later = next(&mut s, &t);
                edit(&mut s, &later, &rec, true).unwrap();
                assert!(s.secretary(&request).is_err());
                assert_eq!(
                    count(
                        &s,
                        "SELECT count(*) FROM chat_requests WHERE state='revoked'"
                    ),
                    1
                );
            }
            _ => {
                let result = s.secretary(&request).unwrap().value;
                assert_eq!(s.secretary(&request).unwrap().value["replay"], true);
                if mode == "before" {
                    assert_eq!(result["state"], "dispatched_to_manager");
                    let ticket = ticket(&mut s);
                    let mut advice = submit(&ticket);
                    advice["recommendation"] = json!("needs_review");
                    tool(&mut s, &ticket, "manager_submit", &advice).unwrap();
                    phase(&mut s, "finish", &ticket).unwrap();
                }
            }
        }
        assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 1);
        assert_eq!(
            orders(&s),
            i64::from(matches!(mode, "before" | "manager")),
            "{mode}"
        );
        verify(&s);
    }
}
#[test]
fn assignment_known_reply_is_atomic_and_rechecks_current_authority() {
    for mode in [
        "fail",
        "epoch",
        "leader",
        "session",
        "source",
        "wrong_project",
        "write",
    ] {
        let (mut s, t) = lab(true, true);
        create(&mut s, &t, 1, false);
        assert!(advance(&mut s));
        let a = ticket(&mut s);
        tool(&mut s, &a, "manager_submit", &submit(&a)).unwrap();
        s.db.execute_batch(match mode{
            "fail"=>"CREATE TEMP TRIGGER refuse BEFORE INSERT ON order_dispatch BEGIN SELECT raise(ABORT,'fixture'); END;",
            "epoch"=>"UPDATE director_manager SET epoch=epoch+1",
            "leader"=>"UPDATE work_boards SET body=json_set(body,'$.appointments.8381','other')",
            "session"=>"DELETE FROM chat_sessions",
            "source"=>"UPDATE dispatch_sources SET session='foreign'",
            "wrong_project"=>"UPDATE dispatch_items SET constraints_json=json_set(constraints_json,'$.project_ref','foreign')",
            _=>"UPDATE dispatch_items SET constraints_json=json_set(constraints_json,'$.create.work_kind','change')"
        }).unwrap();
        let result = phase(&mut s, "finish", &a);
        assert_eq!(orders(&s), 0, "{mode}");
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_actions WHERE action='root'"
            ),
            0
        );
        if mode == "fail" {
            assert!(result.is_err());
            s.db.execute_batch("DROP TRIGGER refuse;").unwrap();
            phase(&mut s, "finish", &a).unwrap();
            assert_eq!(orders(&s), 1);
            verify(&s);
        }
    }
}

#[test]
fn assignment_offline_has_one_notice_and_resumes_without_staffing_or_new_input() {
    let (mut s, t) = lab(false, true);
    let one = create(&mut s, &t, 1, false);
    assert!(!advance(&mut s));
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_items"), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM assignment_attempts"), 0);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM assignment_outbox WHERE kind='notify' AND receipt->>'inbox'=1"
        ),
        1
    );
    let version = secretary::Service::load(&s.db).unwrap().version();
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":version})).unwrap();
    assert!(advance(&mut s), "{}", view(&mut s, &one));
    let ticket = ticket(&mut s);
    tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
    phase(&mut s, "finish", &ticket).unwrap();
    assert_eq!(orders(&s), 1);
    assert_eq!(count(&s, "SELECT count(*) FROM assignment_attempts"), 0);
    verify(&s);
}

#[test]
fn assignment_dispatch_verifies_its_own_mapping_alongside_an_older_staffing_call() {
    let (mut s, t) = lab(true, true);
    let rec = create(&mut s, &t, 4, false);
    s.db.execute_batch(
        "INSERT INTO chat_calls(id,session,turn,tool,scope,args,result,created_ms)
        SELECT 'hr',session,request,'chat_staffing','k','{}','{}',1 FROM dispatch_sources;
        INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,call_id)
        SELECT id,2,'chat_staffing:hire',4,'old-hire','hr' FROM dispatch_sources;",
    )
    .unwrap();
    assert!(advance(&mut s));
    verify(&s);
    for mutation in [
        "UPDATE dispatch_items SET slot=5",
        "UPDATE dispatch_sources SET session='wrong'",
        "UPDATE dispatch_items SET constraints_json=json_set(constraints_json,'$.dispatch_protocol',2)",
        "UPDATE dispatch_items SET evidence='old-hire'",
        "UPDATE dispatch_items SET constraints_json=json_set(constraints_json,'$.assignment_ref','other')"
    ]{
        let tx=s.db.transaction().unwrap();
        tx.execute_batch("PRAGMA defer_foreign_keys=ON;").unwrap();
        tx.execute(mutation,[]).unwrap();
        assert!(database::dispatch::verify(&tx,database::MAILBOX_WRITER).is_err(),"{mutation}");
        tx.rollback().unwrap();
    }
    for mutation in [
        "UPDATE dispatch_call_items SET assignment_ref=NULL WHERE protocol=3",
        "UPDATE dispatch_call_items SET call_id='hr' WHERE protocol=3",
    ] {
        assert!(s.db.execute(mutation, []).is_err());
    }
    let mut duplicate = dispatch_v2::tool(
        &t,
        &json!({"action":"create","item":4,"project_ref":knowledge::uid(&s.db,"delta").unwrap(),"outcome":mint_random_hex(8).unwrap(),"work_kind":"read_only"}),
    );
    assert_eq!(
        s.secretary(&duplicate).unwrap_err().code(),
        "assignment_item_reserved"
    );
    duplicate["args"]["item"] = json!(1);
    assert_eq!(
        s.secretary(&duplicate).unwrap_err().code(),
        "assignment_item_reserved"
    );
    let ticket = ticket(&mut s);
    assert_eq!(ticket["operation_id"], rec["operation_id"]);
    tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
    phase(&mut s, "finish", &ticket).unwrap();
    assert_eq!(orders(&s), 1);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_call_items WHERE protocol=2 AND operation_id='old-hire'"
        ),
        1
    );
    verify(&s);
}

#[test]
fn assignment_manager_reply_survives_pause_between_send_and_submit() {
    let (mut s, t) = lab(true, true);
    create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let a = ticket(&mut s);
    s.db.execute_batch(
        "INSERT INTO project_pauses(uid,actor,reason,created_ms)
        SELECT uid,'0','explicit_stop',1 FROM dispatch_items",
    )
    .unwrap();
    for key in [
        "identity",
        "agent",
        "appointment",
        "version",
        "epoch",
        "assignment_ref",
        "assignment_revision",
        "assignee_ref",
    ] {
        let mut bad = a.clone();
        bad[key] = json!(mint_random_hex(7).unwrap());
        assert!(
            tool(&mut s, &bad, "manager_submit", &submit(&bad)).is_err(),
            "{key}"
        );
    }
    assert!(tool(
        &mut s,
        &a,
        "chat_lookup",
        &json!({"operation_id":a["operation_id"],"view":"item"})
    )
    .is_err());
    assert_eq!(
        tool(&mut s, &a, "manager_submit", &submit(&a)).unwrap()["recorded"],
        true
    );
    assert_eq!(
        phase(&mut s, "finish", &a).unwrap()["update"]["reason"],
        "manager_project_paused"
    );
    assert_eq!(orders(&s), 0);
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    assert_eq!(pending[0]["received"], true);
    assert_eq!(pending[0]["attempt"], a["attempt"]);
    s.db.execute_batch("DELETE FROM project_pauses").unwrap();
    assert!(phase(&mut s, "finish", &pending[0]).unwrap()["update"]["goal"].is_string());
    assert_eq!(phase(&mut s, "finish", &a).unwrap()["replay"], true);
    assert_eq!(orders(&s), 1);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
        ),
        1
    );
    verify(&s);
}

#[test]
fn assignment_abandoned_sources_permit_retirement_but_never_issue() {
    for change in ["cancel", "move"] {
        for withdraw in [false, true] {
            let (mut s, t) = lab(true, true);
            let rec = create(&mut s, &t, 1, false);
            assert!(advance(&mut s));
            let old = ticket(&mut s);
            if change == "move" {
                s.db.execute(
                    "UPDATE temp.assignment_installation SET node=?",
                    [mint_random_hex(16).unwrap()],
                )
                .unwrap();
            }
            let later = next(&mut s, &t);
            if change == "cancel" {
                s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.reason','cancelled') WHERE request_id=?",[t["request_id"].as_str().unwrap()]).unwrap();
            }
            let out = edit(&mut s, &later, &rec, withdraw).unwrap();
            assert_eq!(out["revision"], 2);
            assert_eq!(out["operation_id"], rec["operation_id"]);
            assert!(tool(&mut s, &old, "manager_submit", &submit(&old)).is_err());
            assert!(!advance(&mut s));
            assert_eq!(count(&s,"SELECT count(*) FROM dispatch_attempts WHERE action='manager' AND state='cancelled'"),1);
            assert_eq!(orders(&s), 0);
            verify(&s);
        }
    }
}

#[test]
fn assignment_one_off_goal_cannot_transfer_a_staffing_brief_or_upgrade_old_intake() {
    for capability in ["manager_plan", "intake", assignment::CAPABILITY] {
        let (mut s, t) = lab(true, false);
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let mut req = dispatch_v2::tool(
            &t,
            &json!({"item":1,"goal":mint_random_hex(12).unwrap(),"intent":"staff"}),
        );
        req["tool"] = json!("assignment_create");
        s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.assignment_capability',?) WHERE request_id=?",
            params![capability,t["request_id"].as_str()]).unwrap();
        let rec = s.secretary(&req).unwrap().value;
        let later = next(&mut s, &t);
        let mut binding = dispatch_v2::tool(
            &later,
            &json!({"item":1,"assignment_ref":rec["assignment_ref"],
            "expected_revision":1,"changes":{"project_ref":uid}}),
        );
        binding["tool"] = json!("assignment_revise");
        let result = s.secretary(&binding);
        let current = capability == assignment::CAPABILITY;
        if current {
            assert_eq!(result.unwrap().value["revision"], 2);
        } else {
            assert_eq!(result.unwrap_err().code(), "assignment_project_unavailable");
        }
        let detail = view(&mut s, &rec);
        assert_eq!(detail["revision"], if current { 2 } else { 1 });
        assert!(detail["leader"].is_null());
        assert!(!advance(&mut s));
        assert_eq!(count(&s, "SELECT count(*) FROM assignment_plans"), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_items"), 0);
        assert_eq!(orders(&s), 0);
        verify(&s);
    }
}

fn handoff(s: &mut Store, t: &Value, mode: &str) -> Value {
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let first = json!({"item":1,"goal":mint_random_hex(10).unwrap(),"project_ref":uid,
        "intent":"execute","constraints":{"work_kind":"read_only"}});
    let mut last = first.clone();
    last["item"] = json!(2);
    match mode {
        "review" => last["constraints"]["review"] = json!("before_dispatch"),
        "paused" => last["paused"] = json!(true),
        "mixed" => last["intent"] = json!("record"),
        "staff" => last["intent"] = json!("staff"),
        "missing" => {
            last.as_object_mut().unwrap().remove("project_ref");
        }
        "prior" => {
            create(s, t, 3, false);
        }
        _ => {}
    }
    let args = if mode == "single" {
        first
    } else {
        json!({"items":[first,last]})
    };
    let mut req = dispatch_v2::tool(t, &args);
    req["tool"] = json!("assignment_create");
    req["finish_handoff"] = json!(true);
    s.secretary(&req).unwrap().value
}

#[test]
fn assignment_final_handoff_survives_late_exit_before_manager_dispatch() {
    for mode in ["single", "batch"] {
        let (mut s, t) = lab(true, true);
        let key = t["request_id"].as_str().unwrap();
        let result = handoff(&mut s, &t, mode);
        assert_eq!(result["handoff_finished"], true, "{result}");
        let turn = receipt(&s.db, key).unwrap();
        assert_eq!(turn["status"], "done");
        let items = result["items"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(&result));
        for item in items {
            assert!(turn["answer"]
                .as_str()
                .unwrap()
                .contains(item["assignment_ref"].as_str().unwrap()));
        }
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_items"), 0);
        let late=finish(&s.db,&json!({"action":"personal.finish","request_id":key,"attempt":t["starts"],"reason":"service_interrupted","recovery":true})).unwrap();
        assert_eq!(late["answer"], turn["answer"]);
        recover(&s.db).unwrap();
        assert_eq!(receipt(&s.db, key).unwrap()["answer"], turn["answer"]);
        assert!(advance(&mut s));
        for _ in items {
            let a = ticket(&mut s);
            tool(&mut s, &a, "manager_submit", &submit(&a)).unwrap();
            phase(&mut s, "finish", &a).unwrap();
            assert_eq!(phase(&mut s, "finish", &a).unwrap()["replay"], true);
        }
        assert_eq!(orders(&s) as usize, items.len());
        verify(&s);
    }
}

#[test]
fn assignment_final_handoff_keeps_other_decisions_and_mixed_batches_open() {
    for mode in [
        "review", "paused", "mixed", "missing", "staff", "offline", "prior",
    ] {
        let (mut s, t) = lab(mode != "offline", true);
        let result = handoff(&mut s, &t, mode);
        assert!(result["handoff_finished"].is_null(), "{mode} {result}");
        assert_eq!(
            receipt(&s.db, t["request_id"].as_str().unwrap()).unwrap()["status"],
            "generating"
        );
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_items"), 0);
        verify(&s);
    }
}
