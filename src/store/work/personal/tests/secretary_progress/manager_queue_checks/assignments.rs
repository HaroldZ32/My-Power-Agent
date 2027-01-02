//! Ordinary manager decisions on the third, assignment-backed provenance.
//! Opaque data exercises only the durable protocol and transaction fences.
use super::*;
mod attention;
mod coordinated;
mod disclosed;
mod execution;
mod scope;
mod write_limits;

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
fn assignment_deliverable_reaches_manager_and_leader_with_only_its_registered_limits() {
    check_deliverable("read_only", true);
}

#[test]
fn assignment_work_kind_change_survives_manager_dispatch_without_explicit_paths() {
    check_deliverable("change", false);
}

fn check_deliverable(work_kind: &str, read_only: bool) {
    let (mut s, t) = lab(true, false);
    let goal = mint_random_hex(12).unwrap();
    let limits = mint_random_hex(16).unwrap();
    let expected = format!("{goal}\n{limits}");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let mut request = dispatch_v2::tool(
        &t,
        &json!({"item":1,"goal":goal,"project_ref":uid,"intent":"execute",
        "constraints":{"work_kind":work_kind,"restrictions":limits,"review":"policy"}}),
    );
    request["tool"] = json!("assignment_create");
    let receipt = s.secretary(&request).unwrap().value;
    assert!(advance(&mut s));
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    let inspected = phase(&mut s, "inspect", &pending[0]).unwrap();
    assert_eq!(inspected["context"]["item"]["outcome"], expected);
    assert_eq!(inspected["context"]["item"]["work_kind"], work_kind);
    let job = &inspected["ticket"];
    assert_eq!(job["operation_id"], receipt["operation_id"]);
    phase(&mut s, "send", job).unwrap();
    tool(&mut s, job, "manager_submit", &submit(job)).unwrap();
    let issued = phase(&mut s, "finish", job).unwrap();
    let work = s.next_work(None).unwrap().value;
    assert_eq!(work["order_id"], issued["update"]["goal"]);
    assert_eq!(work["order"]["outcome"], expected);
    let root: Order = serde_json::from_value(work["order"].clone()).unwrap();
    assert_eq!(root.read_only, read_only);
    assert_eq!(root.write_paths.is_empty(), read_only);
}

#[test]
fn assignment_claim_receipt_on_the_original_turn_does_not_grant_project_reads() {
    let (mut s, t) = lab(true, false);
    let rec = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    let read = |s: &Store| {
        let page = list(&s.db, &json!({})).unwrap();
        assert_eq!(page["items"][0]["request_id"], t["request_id"]);
        page["items"][0]["assignment_handoffs"].clone()
    };
    assert!(read(&s).is_null());
    tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
    let order = phase(&mut s, "finish", &job).unwrap()["update"]["goal"].clone();
    assert!(order.is_string());
    assert_eq!(view(&mut s, &rec)["claimed"], false);
    let issued = read(&s);
    assert_eq!(issued[0]["order_id"], order);
    assert_eq!(issued[0]["claimed"], false);
    assert_eq!(issued[0]["operation_id"], rec["operation_id"]);
    assert_eq!(issued[0]["route"], "manager");
    assert!(issued[0]["progress"].is_null());
    let work = s.next_work(None).unwrap().value;
    assert_eq!(work["order_id"], order, "{work}");
    let claimed = read(&s);
    assert_eq!(claimed[0]["claimed"], true);
    assert_eq!(issued[0]["local_status"]["phase"], "queued", "{issued}");
    assert!(issued[0]["local_status"]["issued_ms"].is_number());
    assert_eq!(claimed[0]["local_status"]["phase"], "claimed", "{claimed}");
    assert!(view(&mut s, &rec).get("local_status").is_none());
    let mut expected = issued;
    expected[0]["claimed"] = json!(true);
    expected[0]["local_status"]["phase"] = json!("claimed");
    expected[0]["local_status"]["order_version"] = json!(2);
    assert_eq!(claimed, expected);
    assert_eq!(orders(&s), 1);
    s.db.execute(
        "UPDATE chat_sessions SET session=?",
        [mint_random_hex(16).unwrap()],
    )
    .unwrap();
    assert!(read(&s).is_null());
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

fn disposition(s: &Store, rec: &Value) -> Value {
    let audit = crate::storage::StorageGuard::test_inventory_copy(&s.db);
    let decisions = audit["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["operation"], rec["operation_id"]);
    decisions[0]["disposition"].clone()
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
            assert_eq!(disposition(&s, &rec)["status"], "reconcile");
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
            assert_eq!(disposition(&s, &rec)["status"], "continue_or_withdraw");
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
            assert_eq!(disposition(&s, &rec)["reason"], "issued_root");
        } else {
            assert_eq!(disposition(&s, &rec)["reason"], "withdrawn");
        }
        verify(&s);
    }
}

fn approval(q: &Value) -> Value {
    json!({"action":"personal.decide","decision":"approve","id":q["id"],"revision":q["revision"],
       "review_id":q["review_id"],"presented_format":q["effect"]["assignment_format"]})
}

#[test]
fn assignment_inventory_keeps_a_paused_revision_open_after_revocation() {
    let (mut s, t) = lab(true, true);
    let rec = create(&mut s, &t, 1, true);
    assert!(advance(&mut s));
    let original = review_card(&s);
    let toggle = |s: &mut Store, turn: &Value, r: &Value, paused: bool| {
        let mut req = dispatch_v2::tool(
            turn,
            &json!({"item":1,"assignment_ref":r["assignment_ref"],"expected_revision":r["revision"],
                "changes":{"paused":paused}}),
        );
        req["tool"] = json!("assignment_revise");
        s.secretary(&req).unwrap().value
    };
    let later = next(&mut s, &t);
    let paused = toggle(&mut s, &later, &rec, true);
    assert_eq!(paused["revision"], 2);
    assert!(!advance(&mut s));
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM chat_requests WHERE state='revoked'"
        ),
        1
    );
    assert!(s.secretary(&approval(&original)).is_err());
    let decision = disposition(&s, &rec);
    assert_eq!(decision["status"], "continue_or_withdraw", "{decision}");
    assert_eq!(decision["reason"], "paused");
    assert_eq!(orders(&s), 0);

    let last = next(&mut s, &later);
    let resumed = toggle(&mut s, &last, &paused, false);
    assert_eq!(resumed["revision"], 3);
    assert_eq!(disposition(&s, &rec)["status"], "continue_or_withdraw");
    assert!(advance(&mut s));
    let replacement = review_card(&s);
    assert_ne!(replacement["id"], original["id"]);
    assert!(s.secretary(&approval(&original)).is_err());
    assert_eq!(review_card(&s)["id"], replacement["id"]);
    let decision = disposition(&s, &rec);
    assert_eq!(decision["status"], "continue_or_withdraw");
    assert_eq!(decision["reason"], "unfinished_reservation");
    assert_eq!(orders(&s), 0);
    s.secretary(&approval(&replacement)).unwrap();
    let new = ticket(&mut s);
    tool(&mut s, &new, "manager_submit", &submit(&new)).unwrap();
    phase(&mut s, "finish", &new).unwrap();
    assert_eq!(orders(&s), 1);
    verify(&s);
    assert_eq!(disposition(&s, &rec)["reason"], "issued_root");
}

#[test]
fn assignment_inventory_binds_an_approved_handoff_to_its_archived_revision() {
    let (mut s, t) = lab(true, true);
    let rec = create(&mut s, &t, 1, true);
    assert!(advance(&mut s));
    let original = review_card(&s);
    let result = s.secretary(&approval(&original)).unwrap().value;
    assert_eq!(result["state"], "dispatched_to_manager");
    let later = next(&mut s, &t);
    let changed = edit(&mut s, &later, &rec, false).unwrap();
    assert_eq!(changed["revision"], 2);
    assert_eq!(changed["operation_id"], rec["operation_id"]);
    assert!(advance(&mut s));
    assert_eq!(disposition(&s, &rec)["status"], "continue_or_withdraw");
    let replacement = review_card(&s);
    assert_ne!(replacement["manager_attempt"], original["manager_attempt"]);
    s.secretary(&approval(&replacement)).unwrap();
    let new = ticket(&mut s);
    tool(&mut s, &new, "manager_submit", &submit(&new)).unwrap();
    phase(&mut s, "finish", &new).unwrap();
    assert_eq!(orders(&s), 1);
    verify(&s);
    assert_eq!(disposition(&s, &rec)["reason"], "issued_root");

    let replace_attempt = |t: &Value| {
        assert_eq!(
            s.db.execute(
                "UPDATE chat_requests SET body=json_set(body,'$.manager_attempt',?1) WHERE id=?2",
                params![t["manager_attempt"].as_str(), original["id"].as_str()]
            )
            .unwrap(),
            1
        );
    };
    replace_attempt(&replacement);
    assert_eq!(disposition(&s, &rec)["reason"], "receipt_mismatch");
    replace_attempt(&original);
    assert_eq!(disposition(&s, &rec)["reason"], "issued_root");

    // Removing the original approval from the archived constraints cannot
    // be repaired by another approved attempt on this operation.
    s.db.execute(
        "UPDATE dispatch_attempts SET receipt=json_remove(receipt,'$.prior_constraints.reviewed')
        WHERE action='manager' AND attempt=?",
        [original["manager_attempt"].as_str().unwrap()],
    )
    .unwrap();
    assert_eq!(disposition(&s, &rec)["reason"], "receipt_mismatch");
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
                    assert_eq!(disposition(&s, &rec)["status"], "continue_or_withdraw");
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
        if matches!(mode, "before" | "manager") {
            assert_eq!(disposition(&s, &rec)["reason"], "issued_root");
        }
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
        assert!(turn["answer"].as_str().unwrap().contains(" · delta · "));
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

fn direct_setup(occupied: bool) -> (Store, Value) {
    let (mut s, t) = lab(true, true);
    if occupied {
        return (s, t);
    }
    director::replace_appointment(&s.db, None, &json!({})).unwrap();
    let fresh = next(&mut s, &t);
    (s, fresh)
}
fn direct_item(s: &Store, t: &Value, occupied: bool, item: i64) -> Value {
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let mut args = json!({"item":item,"project_ref":uid,"intent":"execute","goal":mint_random_hex(10).unwrap(),
        "constraints":{"work_kind":"read_only","delivery":"local_only"}});
    if occupied {
        args["constraints"]["route"] = json!("leader");
        args["constraints"]["override_manager"] = json!(true);
        args["constraints"]["override_source"] = t["request_id"].clone();
    }
    args
}
fn direct_call(t: &Value, args: &Value) -> Value {
    let mut q = dispatch_v2::tool(t, args);
    q["tool"] = json!("assignment_create");
    q
}
fn direct_card(s: &mut Store, rec: &Value) -> Value {
    advance(s);
    let id =
        s.db.query_row(
            "SELECT id FROM chat_requests WHERE state='item_pending' AND body->>'operation_id'=?",
            [rec["operation_id"].as_str().unwrap()],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .unwrap();
    let Some(id) = id else {
        panic!("card missing {}", view(s, rec))
    };
    requests::get(&s.db, &id).unwrap()
}
fn direct_consent(q: &Value) -> Value {
    json!({"action":"personal.decide","decision":"approve","id":q["id"],"revision":q["revision"],
          "review_id":q["review_id"],"presented_format":crate::secretary::ASSIGNMENT_DIRECT_FORMAT})
}

#[test]
fn assignment_direct_office_vacant_and_explicit_bypass_issue_only_after_exact_review() {
    for occupied in [false, true] {
        let (mut s, t) = direct_setup(occupied);
        let req = direct_call(&t, &direct_item(&s, &t, occupied, 1));
        let rec = s.secretary(&req).unwrap().value;
        let q = direct_card(&mut s, &rec);
        assert_eq!(q["effect"]["secretary_direct"], true);
        assert_eq!(q["effect"]["leader"], "8381");
        assert_eq!(q["effect"]["bypassed_manager"].is_string(), occupied);
        let decision = direct_consent(&q);
        for k in ["presented_format", "review_id", "revision"] {
            let mut bad = decision.clone();
            bad[k] = json!(mint_random_hex(10).unwrap());
            assert!(s.secretary(&bad).is_err());
        }
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_actions"), 0);
        let out = s.secretary(&decision).unwrap().value;
        assert!(out["goal"].is_string(), "{out}");
        assert_eq!(out["operation_id"], rec["operation_id"]);
        assert_eq!(s.secretary(&decision).unwrap().value["replay"], true);
        advance(&mut s);
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_actions"), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM order_dispatch"), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 1);
        let issued = view(&mut s, &rec);
        assert_eq!(issued["state"], "issued");
        assert_eq!(issued["issued_via"], "secretary_direct");
        assert_eq!(issued["assigned_role_at_issue"], "project_leader");
        let page = list(&s.db, &json!({})).unwrap();
        let handoff = &page["items"].as_array().unwrap().last().unwrap()["assignment_handoffs"][0];
        assert_eq!(handoff["order_id"], out["goal"]);
        assert_eq!(handoff["route"], "secretary_direct");
        verify(&s);
        assert_eq!(disposition(&s, &rec)["reason"], "issued_root");
        s.db.execute(
            "UPDATE chat_requests SET receipt=json_set(receipt,'$.state','execution_authorized')",
            [],
        )
        .unwrap();
        assert_eq!(disposition(&s, &rec)["reason"], "direct_approval_mismatch");
    }
}

#[test]
fn assignment_direct_never_infers_a_bypass_or_revives_an_old_turn() {
    for case in [
        "flag",
        "source",
        "wrong",
        "attachment",
        "old",
        "preference",
        "foreign",
    ] {
        let (mut s, mut t) = direct_setup(true);
        if case == "attachment" {
            finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(9).unwrap()})).unwrap();
            let key = mint_random_hex(14).unwrap();
            let mut msg = message(&s.db, &key);
            msg["dispatch_protocol"] = json!(2);
            msg["text"] = json!(mint_random_hex(8).unwrap());
            msg["local_sources"] = json!(["/unused"]);
            begin_with_read_policy(&s.db, &msg, true).unwrap();
            t = launch(&s.db, &key).unwrap();
        }
        let mut args = direct_item(&s, &t, true, 1);
        let l = &mut args["constraints"];
        match case {
            "flag" => {
                l.as_object_mut().unwrap().remove("override_manager");
            }
            "source" => {
                l.as_object_mut().unwrap().remove("override_source");
            }
            "wrong" => l["override_source"] = json!(mint_random_hex(10).unwrap()),
            "attachment" => args["source_indices"] = json!([]),
            "old" => {
                s.db.execute("UPDATE personal_turns SET body=json_remove(body,'$.assignment_direct_format') WHERE request_id=?",[t["request_id"].as_str().unwrap()]).unwrap();
            }
            "foreign" => {
                s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.source','external') WHERE request_id=?",[t["request_id"].as_str().unwrap()]).unwrap();
            }
            _ => {
                l.as_object_mut().unwrap().remove("override_manager");
                l.as_object_mut().unwrap().remove("override_source");
            }
        }
        let _ = s.secretary(&direct_call(&t, &args));
        advance(&mut s);
        for table in ["chat_requests", "dispatch_actions", "order_dispatch"] {
            assert_eq!(
                count(&s, &format!("SELECT count(*) FROM {table}")),
                0,
                "{case} {table}"
            );
        }
    }
}

#[test]
fn assignment_direct_fences_expired_denied_changed_and_unauthorized_review() {
    for case in [
        "expired",
        "denied",
        "effect",
        "permissions",
        "office",
        "term",
        "call",
        "unsealed",
        "old",
    ] {
        let (mut s, t) = direct_setup(true);
        let req = direct_call(&t, &direct_item(&s, &t, true, 1));
        let rec = s.secretary(&req).unwrap().value;
        let q = direct_card(&mut s, &rec);
        let decision = direct_consent(&q);
        match case {
            "expired" => {
                s.db.execute("UPDATE chat_requests SET expires_ms=1", [])
                    .unwrap();
            }
            "denied" => {
                let mut deny = decision.clone();
                deny["decision"] = json!("deny");
                deny.as_object_mut().unwrap().remove("presented_format");
                deny.as_object_mut().unwrap().remove("review_id");
                s.secretary(&deny).unwrap();
            }
            "effect" => {
                s.db.execute(
                    "UPDATE chat_requests SET body=json_set(body,'$.effect.leader','8910')",
                    [],
                )
                .unwrap();
            }
            "permissions" => {
                s.db.execute("UPDATE secretary_service SET bindings='{}'", [])
                    .unwrap();
            }
            "office" => {
                director::replace_appointment(&s.db, None, &json!({})).unwrap();
            }
            "term" => {
                s.db.execute(
                    "UPDATE work_boards SET body=json_set(body,'$.appointments.8381','new')",
                    [],
                )
                .unwrap();
            }
            "call" => {
                s.db.execute(
                    "UPDATE chat_calls SET args=json_remove(args,'$.constraints.override_manager')",
                    [],
                )
                .unwrap();
            }
            "unsealed" => {
                s.db.execute("UPDATE dispatch_sources SET sealed=0", [])
                    .unwrap();
            }
            _ => {
                s.db.execute(
                    "UPDATE personal_turns SET body=json_remove(body,'$.assignment_direct_format')",
                    [],
                )
                .unwrap();
            }
        }
        assert!(s.secretary(&decision).is_err(), "{case}");
        advance(&mut s);
        assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 1, "{case}");
        assert_eq!(
            count(&s, "SELECT count(*) FROM order_dispatch"),
            0,
            "{case}"
        );
    }
}

#[test]
fn assignment_direct_retires_manager_then_reuses_the_original_slot() {
    for prior in ["reserved", "sent", "unknown"] {
        let (mut s, t) = lab(true, true);
        let rec = create(&mut s, &t, 1, false);
        advance(&mut s);
        if prior != "reserved" {
            let _ = ticket(&mut s);
        }
        if prior == "unknown" {
            s.db.execute("UPDATE dispatch_attempts SET state='unknown'", [])
                .unwrap();
        }
        let t = next(&mut s, &t);
        let mut read = dispatch_v2::tool(&t, &json!({"assignment_ref":rec["assignment_ref"]}));
        read["tool"] = json!("assignment_read");
        s.secretary(&read).unwrap();
        let mut req = dispatch_v2::tool(
            &t,
            &json!({"item":1,"assignment_ref":rec["assignment_ref"],"expected_revision":1,
          "changes":{"constraints":{"route":"leader","override_source":t["request_id"],"override_manager":true}}}),
        );
        req["tool"] = json!("assignment_revise");
        let update = s.secretary(&req);
        if prior == "unknown" {
            assert!(update.is_err());
            assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 0);
            continue;
        }
        let updated = update.unwrap().value;
        assert_eq!(updated["operation_id"], rec["operation_id"]);
        let q = direct_card(&mut s, &updated);
        assert_eq!(count(&s,"SELECT count(*) FROM dispatch_attempts WHERE action='manager' AND state='cancelled'"),1);
        let out = s.secretary(&direct_consent(&q)).unwrap().value;
        assert!(out["goal"].is_string(), "{out}");
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_items"), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM order_dispatch"), 1);
        assert_eq!(count(&s,"SELECT count(*) FROM dispatch_attempts WHERE receipt->>'prior_constraints' IS NOT NULL"),1);
        let fresh = next(&mut s, &t);
        let replay = edit(&mut s, &fresh, &updated, false).unwrap();
        assert_eq!(replay["state"], "already_issued");
        assert_eq!(count(&s, "SELECT count(*) FROM order_dispatch"), 1);
        verify(&s);
    }
}

#[test]
fn effective_waits_assignment_uses_only_the_live_bound_source_and_revision() {
    use crate::store::work::effective_waits::{isolated, Check, Point, Wait};
    isolated(true, || {
        let (mut s, t) = direct_setup(false);
        let first = direct_item(&s, &t, false, 1);
        let mut second = direct_item(&s, &t, false, 2);
        second["constraints"]["after"] = json!([{"item":1,"receipt":"accepted"}]);
        let rec = s
            .secretary(&direct_call(&t, &json!({"items":[first,second]})))
            .unwrap()
            .value;
        let parent = direct_consent(&direct_card(&mut s, &rec["items"][0]));
        let child = direct_consent(&direct_card(&mut s, &rec["items"][1]));
        assert_eq!(
            s.secretary(&child).unwrap().value["reason"],
            "waiting_for_dependency"
        );
        let goal = s.secretary(&parent).unwrap().value;
        assert!(goal["goal"].is_string());
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let operation = rec["items"][1]["operation_id"].as_str().unwrap();
        let reverse = [Wait(
            Point::order(&uid, goal["goal"].as_str().unwrap()),
            Point::step(&uid, "dispatch", operation),
        )];
        for column in ["withdrawn_ms=1", "revision=revision+1"] {
            let tx = s.db.transaction().unwrap();
            assert!(Check::new(&tx).cyclic(&reverse).unwrap());
            // Simulate an old source during recovery without committing
            // an inconsistent assignment or creating another operation.
            assert_eq!(
                tx.execute(
                    &format!("UPDATE assignments SET {column} WHERE operation_id=?"),
                    [operation]
                )
                .unwrap(),
                1
            );
            assert!(!Check::new(&tx).cyclic(&reverse).unwrap());
            tx.rollback().unwrap();
        }
        assert_eq!(count(&s, "SELECT count(*) FROM order_dispatch"), 1);
        verify(&s);
    });
}

#[test]
fn assignment_direct_dependencies_recheck_the_approved_item_on_every_wake() {
    for occupied in [false, true] {
        let (mut s, t) = direct_setup(occupied);
        let first = direct_item(&s, &t, occupied, 1);
        let mut second = direct_item(&s, &t, occupied, 2);
        second["constraints"]["after"] = json!([{"item":1,"receipt":"approved"}]);
        let rec = s
            .secretary(&direct_call(&t, &json!({"items":[first,second]})))
            .unwrap()
            .value;
        let parent = direct_consent(&direct_card(&mut s, &rec["items"][0]));
        let child = direct_consent(&direct_card(&mut s, &rec["items"][1]));
        let blocked = s.secretary(&child).unwrap().value;
        assert_eq!(blocked["reason"], "waiting_for_dependency", "{blocked}");
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_actions"), 0);

        let id = child["id"].as_str().unwrap();
        let original: String =
            s.db.query_row(
                "SELECT decision FROM chat_requests WHERE id=?",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        s.db.execute(
            "UPDATE chat_requests SET decision=json_set(decision,'$.review_id',?) WHERE id=?",
            params![mint_random_hex(10).unwrap(), id],
        )
        .unwrap();
        let issued = s.secretary(&parent).unwrap().value;
        assert!(issued["goal"].is_string(), "{issued}");
        assert_eq!(count(&s, "SELECT count(*) FROM order_dispatch"), 1);
        s.db.execute(
            "UPDATE chat_requests SET decision=? WHERE id=?",
            params![original, id],
        )
        .unwrap();
        for _ in 0..2 {
            assert_eq!(s.secretary(&parent).unwrap().value["replay"], true);
            assert_eq!(count(&s, "SELECT count(*) FROM order_dispatch"), 2);
            assert_eq!(count(&s, "SELECT count(*) FROM dispatch_actions"), 2);
        }
        verify(&s);
        let inventory = crate::storage::StorageGuard::test_inventory_copy(&s.db);
        let rows = inventory["decisions"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row["disposition"]["reason"], "issued_root");
        }
    }
}

#[test]
fn assignment_direct_unknown_or_cyclic_dependencies_roll_back_the_entire_batch() {
    for dep in [
        json!({"item":3,"receipt":"approved"}),
        json!({"operation_id":mint_random_hex(16).unwrap(),"receipt":"submitted"}),
        json!({"item":2,"receipt":"accepted"}),
    ] {
        let (mut s, t) = direct_setup(false);
        let mut first = direct_item(&s, &t, false, 1);
        let mut second = direct_item(&s, &t, false, 2);
        first["constraints"]["after"] = json!([dep]);
        second["constraints"]["after"] = json!([{"item":1,"receipt":"approved"}]);
        assert!(s
            .secretary(&direct_call(&t, &json!({"items":[first,second]})))
            .is_err());
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_actions"), 0);
    }
}

mod inbox;
mod matters;
