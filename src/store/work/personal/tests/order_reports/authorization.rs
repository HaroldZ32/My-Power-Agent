//! Original source, current role and live read permissions.
use super::*;

#[test]
fn a_private_order_reference_observes_the_same_locks_as_the_board() {
    let mut s = store();
    let ids = dispatch(&mut s, 1);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    for held in [true, false] {
        change(&mut s, |b| {
            b.orders[0].hold = held;
            b.orders[0].version += 1;
        })
        .unwrap();
        let p = Store::query_project(&s.db, "delta").unwrap().unwrap();
        let view = board(&s.db).view(&p, "0");
        let order = &view["orders"][0];
        let key = json!({"order_id":ids[0], "version":order["version"], "project":"delta","instance":uid});
        let item = direct::check_reference(&s.db, "0", &key).unwrap().unwrap();
        assert_eq!(item["state"], order["state"]);
        if held {
            assert_eq!(item["state"], "LOCKED");
        }
        assert_eq!(item["source"], key);
        assert!(item["blockers"].is_null());
        assert!(direct::check_reference(&s.db, "8382", &key)
            .unwrap()
            .is_none());
    }
}

#[test]
fn v19_only_local_human_manual_creations_have_a_local_route() {
    let mut s = store();
    team(&mut s, "delta");
    for key in ["browser", "device-too-late"] {
        let v = board(&s.db).version;
        let req = json!({"action":"create","request_id":key,"version":v,"scope":key,"outcome":"Manual","acceptance":"Complete"});
        s.work_control(WorkCommand::User {
            project: "delta".into(),
            request: req,
        })
        .unwrap();
    }
    change(&mut s, |b| {
        submit(&mut b.orders[0], "manual");
        submit(&mut b.orders[1], "no device proof");
    })
    .unwrap();
    consume(&mut s, true).unwrap();
    let page = reports(&s);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0]["order_receipt"]["evidence"], "manual");
    assert!(page[0]["starts"].is_null());
    assert_eq!(count(&s.db, "withheld"), 1);
}

#[test]
fn v19_revoke_also_protects_late_interrupts_and_request_id_replays() {
    let mut s = store();
    dispatch(&mut s, 1);
    change(&mut s, |b| submit(&mut b.orders[0], "evidence")).unwrap();
    consume(&mut s, true).unwrap();
    let first = reports(&s).pop().unwrap();
    let key = field(&first, "request_id").unwrap();
    recovery::tick(&s.db, now_ms()).unwrap();
    launch(&s.db, key).unwrap();
    let callback =
        json!({"action":"personal.finish","request_id":key,"attempt":1,"answer":"private summary"});
    let done = finish(&s.db, &callback).unwrap();
    assert_eq!(done["answer"], "private summary");
    let mut replay = message(&s.db, key);
    replay["text"] = json!("");
    requests::revoke(&s.db, &json!({"session":done["session"]})).unwrap();
    assert_eq!(
        begin(&s.db, &replay).unwrap_err().code(),
        "request_id_conflict"
    );
    for request in [
        callback,
        json!({"action":"personal.interrupt","request_id":key}),
    ] {
        let view = finish(&s.db, &request).unwrap();
        assert_eq!(view["order_receipt"], json!({"status":"unavailable"}));
        assert!(view["answer"].is_null());
    }
}

fn issue_from_role(s: &mut Store, address: address::Address, binding: Value) {
    let tx = s.db.transaction().unwrap();
    let mut t = receipt(&tx, "issue").unwrap();
    let identity = &address.identity;
    tx.execute(
        "UPDATE chat_sessions SET identity=? WHERE session=?",
        params![identity, t["session"].as_str()],
    )
    .unwrap();
    tx.execute(
        "UPDATE dispatch_sources SET audience=? WHERE request='issue'",
        [identity],
    )
    .unwrap();
    t["to"] = json!(address);
    t.as_object_mut()
        .unwrap()
        .extend(binding.as_object().unwrap().clone());
    tx.execute(
        "UPDATE personal_turns SET identity=?,body=? WHERE request_id='issue'",
        params![identity, t.to_string()],
    )
    .unwrap();
    tx.commit().unwrap();
}

#[test]
fn v19_leader_binding_survives_board_progress_but_not_a_new_appointment() {
    let mut s = store();
    legacy_dispatch(&mut s, 1);
    let address = address::role(&s.db, "0", "leader", Some("delta"))
        .unwrap()
        .address;
    let appointment = board(&s.db).appointments[&address.id].clone();
    issue_from_role(&mut s, address, json!({"leader_appointment":appointment}));
    change(&mut s, |b| submit(&mut b.orders[0], "leader report")).unwrap();
    consume(&mut s, true).unwrap();
    let page = reports(&s);
    assert_eq!(page[0]["order_receipt"]["evidence"], "leader report");
    assert_eq!(page[0]["status"], "done");
    change(&mut s, |b| {
        b.appointments.insert("8381".into(), "later".into());
    })
    .unwrap();
    consume(&mut s, true).unwrap();
    assert_eq!(count(&s.db, "withheld"), 1);
    assert!(!reports(&s)[0].to_string().contains("leader report"));
}

#[test]
fn v19_manager_reports_check_the_specific_term_level_and_project() {
    for role in ["manager", "person"] {
        let mut s = store();
        legacy_dispatch(&mut s, 1);
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let policy = json!({"level":2,"projects":{"delta":uid},"expires_ms":now_ms()+120_000});
        s.db.execute(
            "UPDATE director_manager SET agent='8382',epoch=4,policy=?",
            [policy.to_string()],
        )
        .unwrap();
        let addr = if role == "manager" {
            address::role(&s.db, "0", "manager", None)
        } else {
            address::person(&s.db, "8382")
        }
        .unwrap()
        .address;
        issue_from_role(&mut s, addr, json!({"manager":true,"manager_epoch":4}));
        change(&mut s, |b| submit(&mut b.orders[0], "manager report")).unwrap();
        consume(&mut s, true).unwrap();
        assert_eq!(
            reports(&s)[0]["order_receipt"]["evidence"],
            "manager report"
        );
        for change in [
            "UPDATE director_manager SET policy=json_set(policy,'$.level',3)",
            "UPDATE director_manager SET policy=json_set(policy,'$.projects.delta','different')",
            "UPDATE director_manager SET epoch=5",
            "UPDATE personal_turns SET body=json_remove(body,'$.manager_epoch') WHERE request_id='issue'"
        ]{
            s.db.execute("UPDATE director_manager SET epoch=4,policy=?",[policy.to_string()]).unwrap();
            s.db.execute(change,[]).unwrap();
            assert!(!reports(&s)[0].to_string().contains("manager report"));
        }
        consume(&mut s, true).unwrap();
        assert_eq!(count(&s.db, "withheld"), 1);
    }
}

#[test]
fn v19_local_admin_requires_the_matching_project_receipt_and_never_borrows_a_chat() {
    let mut s = store();
    let roots = legacy_dispatch(&mut s, 1);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.db.execute("UPDATE dispatch_sources SET device='local-admin',session=?1,audience=?1 WHERE request='issue'",[&uid]).unwrap();
    s.db.execute(
        "INSERT INTO work_log(project,actor,request_id,request,response,created_ms)
        VALUES('delta','0','issue',?, ?, ?)",
        params![
            json!({"action":"create"}).to_string(),
            json!({"id":roots[0]}).to_string(),
            now_ms()
        ],
    )
    .unwrap();
    change(&mut s, |b| submit(&mut b.orders[0], "local only")).unwrap();
    consume(&mut s, true).unwrap();
    let page = reports(&s);
    assert_eq!(page[0]["order_receipt"]["evidence"], "local only");
    assert_eq!(page[0]["status"], "done");
    assert!(page[0]["model"].is_null());
    s.db.execute(
        "UPDATE dispatch_sources SET session='other' WHERE request='issue'",
        [],
    )
    .unwrap();
    assert_eq!(
        reports(&s)[0]["order_receipt"],
        json!({"status":"unavailable"})
    );
    s.db.execute(
        "UPDATE dispatch_sources SET session=? WHERE request='issue'",
        [&uid],
    )
    .unwrap();
    s.db.execute(
        "UPDATE work_log SET request_id='other' WHERE request_id='issue'",
        [],
    )
    .unwrap();
    consume(&mut s, true).unwrap();
    assert_eq!(count(&s.db, "withheld"), 1);
}

#[test]
fn v19_local_workbench_never_uses_the_private_chat_model() {
    let mut s = store();
    legacy_dispatch(&mut s, 1);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    s.db.execute(
        "UPDATE dispatch_sources SET session='operation' WHERE request='issue'",
        [],
    )
    .unwrap();
    s.db.execute(
        "INSERT INTO secretary_requests VALUES('operation','issue',?,'{}',?)",
        params![json!({"project":"delta"}).to_string(), now_ms()],
    )
    .unwrap();
    change(&mut s, |b| submit(&mut b.orders[0], "workbench only")).unwrap();
    consume(&mut s, true).unwrap();
    let page = reports(&s);
    assert_eq!(page[0]["order_receipt"]["evidence"], "workbench only");
    assert_eq!(page[0]["status"], "done");
    assert!(page[0]["model"].is_null());
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":false}),
    )
    .unwrap();
    assert_eq!(
        reports(&s)[0]["order_receipt"],
        json!({"status":"unavailable"})
    );
}

#[test]
fn v19_device_grants_are_checked_again_before_acknowledgment_and_display() {
    let mut s = store();
    legacy_dispatch(&mut s, 1);
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let v = s.secretary(&json!({"action":"status"})).unwrap().value["version"].clone();
    s.secretary(
        &json!({"action":"access","version":v,"project":"delta","instance":uid,"enabled":true}),
    )
    .unwrap();
    let request = format!(
        "device-{}",
        sha256_hex(&json!(["phone", "issue"]).to_string())
    );
    let tx = s.db.transaction().unwrap();
    tx.execute(
        "UPDATE dispatch_sources SET device='phone',session='operation' WHERE request='issue'",
        [],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO conversation_devices VALUES('phone','test',?,'local test','[\"read\",\"delivery_read\"]',?)",
        params![uid, now_ms() + 100000],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO secretary_requests VALUES('operation',?,?,'{}',?)",
        params![
            request,
            json!({"project":"delta","_device":"phone"}).to_string(),
            now_ms()
        ],
    )
    .unwrap();
    tx.commit().unwrap();
    change(&mut s, |b| submit(&mut b.orders[0], "private evidence")).unwrap();
    consume(&mut s, true).unwrap();
    let page = reports(&s);
    assert_eq!(page[0]["order_receipt"]["evidence"], "private evidence");
    assert_eq!(page[0]["status"], "done");
    s.db.execute(
        "UPDATE conversation_devices SET permissions='[\"read\"]'",
        [],
    )
    .unwrap();
    assert!(!reports(&s)[0].to_string().contains("private evidence"));
    s.db.execute(
        "UPDATE conversation_devices SET permissions='[\"read\",\"delivery_read\"]'",
        [],
    )
    .unwrap();
    assert_eq!(
        reports(&s)[0]["order_receipt"]["evidence"],
        "private evidence"
    );
    s.db.execute("DELETE FROM conversation_devices", [])
        .unwrap();
    consume(&mut s, true).unwrap();
    assert_eq!(count(&s.db, "withheld"), 1);
    assert_eq!(
        reports(&s)[0]["order_receipt"],
        json!({"status":"unavailable"})
    );
    assert!(!reports(&s)[0].to_string().contains("private evidence"));
}

#[test]
fn v18_leader_handover_and_restart_do_not_reissue_a_submission() {
    for manual in [false, true] {
        let mut s = store();
        dispatch(&mut s, 1);
        change(&mut s, |b| {
            submit(&mut b.orders[0], "review this version");
            if manual {
                b.orders[0].delivery_run = None;
            }
        })
        .unwrap();
        consume(&mut s, true).unwrap();
        consume(&mut s, true).unwrap();
        let first = reports(&s)[0]["order_receipt"].clone();
        let b = board(&s.db);
        let version = b.version;
        let order = &b.orders[0];
        assert_eq!(order.report_version, Some(order.version));
        if manual {
            // Older writers did not store a separate submission revision.
            s.db.execute("UPDATE work_boards SET body=json_remove(body,'$.orders[0].report_version') WHERE project='delta'",[]).unwrap();
        }
        s.work_control(WorkCommand::User {
            project: "delta".into(),
            request: json!({"action":"leader","agent":"8382","version":version,"request_id":"new-leader"}),
        }).unwrap();
        recovery::recover_pending(&s.db).unwrap();
        consume(&mut s, true).unwrap();
        let updated = reports(&s);
        assert_eq!(updated.len(), 1);
        let report = &updated[0]["order_receipt"];
        assert_eq!(report["status"], "current");
        assert_eq!(report["owner"], "8382");
        assert_ne!(report["version"], first["version"]);
        assert_eq!(report["result_ref"], first["result_ref"]);
        assert_eq!(report["revision"], order.version);
        assert_eq!(count(&s.db, "superseded"), 0);
        assert_eq!(count(&s.db, "acked"), 1);
        change(&mut s, |b| {
            b.orders[0].state = "READY".into();
            b.orders[0].version += 1;
        })
        .unwrap();
        assert!(board(&s.db).orders[0].report_version.is_none());
        change(&mut s, |b| submit(&mut b.orders[0], "new evidence")).unwrap();
        consume(&mut s, true).unwrap();
        assert_eq!(reports(&s).len(), 2);
        assert_eq!(count(&s.db, "superseded"), 1);
    }
}

#[test]
fn v19_handover_cannot_reissue_a_failure_or_misattribute_it_to_an_old_successful_run() {
    for unknown in [false, true] {
        let mut s = store();
        let ids = dispatch(&mut s, 1);
        change(&mut s, |b| {
            let o = &mut b.orders[0];
            o.delivery_run = Some("previous-success".into());
            if unknown {
                o.reconciliation = Some("unknown-outcome".into());
                o.state = "WAITING".into();
            } else {
                o.state = "FAILED".into();
            }
            o.version += 1;
        })
        .unwrap();
        consume(&mut s, true).unwrap();
        let first = reports(&s)[0]["order_receipt"].clone();
        if unknown {
            assert_eq!(first["object"], "unknown-outcome");
        } else {
            assert_eq!(first["object"], ids[0]);
        }
        let version = board(&s.db).version;
        s.work_control(WorkCommand::User {
            project: "delta".into(),
            request: json!({"action":"leader","agent":"8382","version":version,"request_id":"replacement"}),
        }).unwrap();
        consume(&mut s, true).unwrap();
        let updated = reports(&s);
        assert_eq!(updated.len(), 1);
        assert_eq!(
            updated[0]["order_receipt"]["result_ref"],
            first["result_ref"]
        );
        assert_eq!(count(&s.db, "acked"), 1);
    }
}

#[test]
fn m76_replay_keeps_two_decisions_and_failure_separate_and_checks_grants_on_answer() {
    let mut s = store();
    team(&mut s, "delta");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let data = mint_random_hex(8).unwrap();
    for i in 0..3 {
        s.work_request(
            "delta",
            "0",
            &json!({"action":"create","expected_instance":uid,
          "version":board(&s.db).version,"request_id":format!("r{i}"),"outcome":data,
          "scope":"x","acceptance":"y","meeting_first":false}),
        )
        .unwrap();
    }
    change(&mut s, |b| {
        for (i, o) in b.orders.iter_mut().enumerate() {
            o.state = if i == 2 { "FAILED" } else { "WAITING" }.into();
            o.note = data.clone();
            o.version += 1;
        }
    })
    .unwrap();
    fault(&s.db, "UPDATE ON order_events WHEN NEW.state='visible'");
    assert!(consume(&mut s, false).is_err());
    assert!(reports(&s).is_empty());
    assert_eq!(count(&s.db, "pending"), 3);
    resume(&s.db);
    for _ in 0..3 {
        consume(&mut s, false).unwrap();
    }
    assert_eq!(count(&s.db, "acked"), 3);
    let mut cards = reports(&s);
    assert_eq!(cards.len(), 3);
    cards.retain(|c| c["order_receipt"]["kind"] == "root_question");
    assert_eq!(cards.len(), 2);
    let answer = |s: &Store, i: usize| {
        let q = &cards[i]["order_receipt"];
        json!({"action":"answer","request_id":format!("a{i}"),"version":board(&s.db).version,
          "expected_instance":q["instance"],"id":q["order_id"],"question_id":q["object"],
          "order_report":cards[i]["request_id"],"question_revision":q["revision"],"note":"u"})
    };
    let first = answer(&s, 0);
    let mut wrong = first.clone();
    wrong["order_report"] = cards[1]["request_id"].clone();
    assert!(s.work_request("delta", "0", &wrong).is_err());
    wrong = first.clone();
    wrong["question_revision"] = json!(99);
    assert!(s.work_request("delta", "0", &wrong).is_err());
    let saved = s.work_request("delta", "0", &first).unwrap().value;
    assert_eq!(s.work_request("delta", "0", &first).unwrap().value, saved);
    let next = answer(&s, 1);
    // Simulate losing the authorizing receipt after the card was displayed.
    assert_eq!(
        s.db.execute(
            "DELETE FROM work_log WHERE project='delta' AND actor='0'
        AND request->>'action'='create' AND response->>'id'=?",
            [field(&next, "id").unwrap()]
        )
        .unwrap(),
        1
    );
    assert!(s.work_request("delta", "0", &next).is_err());
    let b = board(&s.db);
    assert_eq!(b.orders.iter().filter(|o| o.state == "WAITING").count(), 1);
    assert_eq!(b.orders.iter().filter(|o| o.note == "u").count(), 1);
}

#[test]
fn assignment_delivery_revalidates_the_same_source_before_delivery_and_on_read() {
    for sql in [
        "UPDATE assignments SET withdrawn_ms=1",
        "UPDATE dispatch_items SET constraints_json=json_set(constraints_json,'$.assignment_revision',2);
         UPDATE order_dispatch SET constraints_json=json_set(constraints_json,'$.assignment_revision',2)",
        "UPDATE secretary_service SET bindings=json_remove(bindings,'$.instances.delta')",
        "UPDATE assignments SET bound_uid=NULL",
        "UPDATE assignments SET audience=lower(hex(randomblob(16)))",
        "UPDATE secretary_service SET version=version+1",
        "UPDATE dispatch_attempts SET receipt=json_remove(receipt,'$.goal') WHERE action='root'",
    ] {
        for visible in [false, true] {
            let (mut s, _) = issued_assignment();
            let evidence = mint_random_hex(24).unwrap();
            change(&mut s, |b| submit(&mut b.orders[0], &evidence)).unwrap();
            if visible {
                consume(&mut s, false).unwrap();
                assert_eq!(reports(&s)[0]["order_receipt"]["evidence"], evidence);
            }
            s.db.execute_batch(sql).unwrap();
            assert_eq!(s.db.changes(), 1, "{sql}");
            consume(&mut s, false).unwrap();
            let page = reports(&s);
            assert!(!json!(page).to_string().contains(&evidence), "{sql}");
            if visible {
                assert_eq!(
                    page[0]["order_receipt"],
                    json!({"status":"unavailable"}),
                    "{sql}"
                );
                assert!(page[0]["answer"].is_null());
            } else {
                assert!(page.is_empty(), "{sql}");
                assert_eq!(count(&s.db, "withheld"), 1, "{sql}");
            }
        }
    }
}
