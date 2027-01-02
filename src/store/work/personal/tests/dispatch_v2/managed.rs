use super::*;

// Stage a managed submission while two sibling operations wait for distinct
// receipts of the same root. Staging alone must never release either one.
fn staged_dispatch(valid: bool) -> (Store, Value, Value, String) {
    let (mut s, t, mut spec) = manager_setup();
    spec.as_object_mut().unwrap().remove("action");
    let waiting = |kind: &str| {
        let mut next = spec.clone();
        next["after"] = json!([{"item":1,"receipt":kind}]);
        next
    };
    let req = tool(
        &t,
        &json!({"action":"create","items":[spec,waiting("submitted"),waiting("accepted")]}),
    );
    let first = s.secretary(&req).unwrap().value;
    assert_eq!(first["items"][1]["state"], "blocked", "{first}");
    assert_eq!(first["items"][2]["state"], "blocked");
    let job = s.work_control(WorkCommand::Next).unwrap().value;
    assert_eq!(job["order_id"], first["items"][0]["goal"], "{job}");
    let run = field(&job, "run").unwrap().to_owned();
    let mut result = json!({"action":"submit","plan":{"scope":"S","acceptance":"A","verification":"V","write_paths":[]}});
    if valid {
        result["evidence"] = json!(mint_random_hex(8).unwrap());
    }
    s.work_control(WorkCommand::Stage {
        run: run.clone(),
        result,
    })
    .unwrap();
    assert_eq!(count(&s.db, "order_dispatch"), 1);
    (s, req, first, run)
}

#[test]
fn text_acceptance_of_dispatched_read_only_work_releases_only_accepted_dependents() {
    let (mut s, _, first, run) = staged_dispatch(true);
    let end = s.work_control(WorkCommand::Finish { run }).unwrap();
    assert_eq!(end.value["state"], "SUBMITTED");
    assert_eq!(count(&s.db, "order_dispatch"), 2);
    let view = s
        .director(&json!({"action":"inbox","project":"delta"}), None, None)
        .unwrap()
        .value;
    let board = &view["board"];
    let root = board["orders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == first["items"][0]["goal"])
        .unwrap();
    assert_eq!(root["read_only"], true);
    assert_eq!(root["dispatch_scope"]["exclude"], json!([]));
    assert_eq!(root["dispatch_scope"]["local_only"], false);
    assert!(root["artifact_id"].is_null() && root["write_paths"].is_null());
    assert!(root["text_acceptance"]["review_id"].is_string());
    let accept = json!({"action":"accept","id":root["id"],"version":board["version"],
        "expected_instance":board["instance"],"request_id":mint_random_hex(8).unwrap(),
        "text_acceptance":root["text_acceptance"]});
    let receipt = s.work_request("delta", "0", &accept).unwrap().value;
    assert_eq!(receipt["id"], root["id"]);
    assert_eq!(receipt["state"], "ACCEPTED");
    assert_eq!(count(&s.db, "order_dispatch"), 3);
    assert_eq!(
        s.work_request("delta", "0", &accept).unwrap().value,
        receipt
    );
    assert_eq!(count(&s.db, "order_dispatch"), 3);
}

#[test]
fn effective_waits_dispatch_tracks_submission_and_acceptance_only_until_issuance() {
    use crate::store::work::effective_waits::{isolated, Check, Point, Wait};
    isolated(true, || {
        let (mut s, _, first, run) = staged_dispatch(true);
        let uid = knowledge::uid(&s.db, "delta").unwrap();
        let root = Point::order(&uid, first["items"][0]["goal"].as_str().unwrap());
        let reverse = |item: usize| {
            Wait(
                root.clone(),
                Point::step(
                    &uid,
                    "dispatch",
                    first["items"][item]["operation_id"].as_str().unwrap(),
                ),
            )
        };
        let tx = s.db.transaction().unwrap();
        for item in [1, 2] {
            assert!(Check::new(&tx).cyclic(&[reverse(item)]).unwrap());
        }
        tx.commit().unwrap();
        let end = s.work_control(WorkCommand::Finish { run }).unwrap();
        assert_eq!(end.value["state"], "SUBMITTED");
        assert_eq!(count(&s.db, "order_dispatch"), 2);
        let tx = s.db.transaction().unwrap();
        assert!(!Check::new(&tx).cyclic(&[reverse(1)]).unwrap());
        assert!(Check::new(&tx).cyclic(&[reverse(2)]).unwrap());
    });
}

#[test]
fn effective_waits_detects_reverse_item_and_operation_bindings_without_issues() {
    use crate::store::work::effective_waits::{check_dispatch, isolated};
    isolated(true, || {
        let (mut s, _, first, _) = staged_dispatch(true);
        let second = first["items"][1]["operation_id"].as_str().unwrap();
        let third = first["items"][2]["operation_id"].as_str().unwrap();
        let tx = s.db.transaction().unwrap();
        // Stage the same two already bound slots as a restoration would
        // see them. Test both spellings without editing the durable ledger.
        let stage = |op: &str, edge: Value| {
            assert_eq!(
                tx.execute(
                    "UPDATE dispatch_items SET constraints_json=
                json_set(constraints_json,'$.create.after',json(?)) WHERE evidence=?",
                    params![json!([edge]).to_string(), op]
                )
                .unwrap(),
                1
            );
        };
        stage(second, json!({"item":3,"receipt":"submitted"}));
        check_dispatch(&tx, second).unwrap();
        stage(third, json!({"operation_id":second,"receipt":"accepted"}));
        assert_eq!(
            check_dispatch(&tx, third).unwrap_err().code(),
            "circular_wait"
        );
        stage(third, json!({"operation_id":second,"receipt":"approved"}));
        check_dispatch(&tx, second).unwrap();
        tx.rollback().unwrap();
        assert_eq!(count(&s.db, "order_dispatch"), 1);
    });
}

#[test]
fn effective_waits_skip_recreated_dispatch_without_touching_the_original_receipt() {
    use crate::store::work::effective_waits::isolated;
    isolated(true, || {
        let (mut s, req, _, _) = staged_dispatch(true);
        let parent = req["request_id"].as_str().unwrap();
        let tx = s.db.transaction().unwrap();
        let before = receipt(&tx, parent).unwrap();
        assert_eq!(
            tx.execute(
                "UPDATE project_instances SET uid='replacement' WHERE project='delta'",
                [],
            )
            .unwrap(),
            1
        );
        let mut stale = ControlOutcome::plain(Value::Null);
        advance_dependencies(&tx, &mut stale).unwrap();
        assert!(stale.events.is_empty());
        assert_eq!(receipt(&tx, parent).unwrap(), before);
        tx.rollback().unwrap();
        assert_eq!(count(&s.db, "order_dispatch"), 1);
    });
}

#[test]
fn dispatch_v2_managed_completion_and_acceptance_release_only_their_dependents() {
    for recover in [false, true] {
        let (mut s, req, first, run) = staged_dispatch(true);
        let updated = |out: &ControlOutcome, item: usize| {
            out.events.iter().any(|ev| {
                ev.kind == "personal_dispatch_update"
                    && ev.payload["request_id"] == req["request_id"]
                    && ev.payload["operation_id"] == first["items"][item]["operation_id"]
            })
        };
        let end = s
            .work_control(if recover {
                WorkCommand::FinalizeWork {
                    run,
                    capture: false,
                }
            } else {
                WorkCommand::Finish { run }
            })
            .unwrap();
        assert_eq!(end.value["state"], "SUBMITTED", "{}", end.value);
        assert_eq!(count(&s.db, "order_dispatch"), 2);
        assert!(updated(&end, 1) && !updated(&end, 2));
        let replay = s.secretary(&req).unwrap().value;
        assert!(replay["items"][1]["goal"].is_string(), "{replay}");
        assert_eq!(replay["items"][2]["state"], "blocked");
        let version = s
            .work_request("delta", "0", &json!({"action":"list"}))
            .unwrap()
            .value["version"]
            .clone();
        let accept = json!({"action":"accept","version":version,"id":end.value["id"],"request_id":mint_random_hex(8).unwrap(),"note":"A"});
        let accepted = if recover {
            // Simulate an older writer that committed the board before it
            // could notify dependent operations.
            let tx = s.db.transaction().unwrap();
            Store::work_tx(&tx, "delta", "0", &accept, None).unwrap();
            tx.commit().unwrap();
            assert_eq!(count(&s.db, "order_dispatch"), 2);

            // A same-name replacement can contain the same local order ID.
            // It must not wake or write a receipt for the old dependency.
            let tx = s.db.transaction().unwrap();
            tx.execute(
                "UPDATE project_instances SET uid='replacement' WHERE project='delta'",
                [],
            )
            .unwrap();
            let mut stale = ControlOutcome::plain(Value::Null);
            advance_dependencies(&tx, &mut stale).unwrap();
            assert!(stale.events.is_empty());
            tx.rollback().unwrap();

            s.work_control(WorkCommand::Recover).unwrap()
        } else {
            s.work_request("delta", "0", &accept).unwrap()
        };
        assert!(updated(&accepted, 2) && !updated(&accepted, 1));
        let again = s.work_control(WorkCommand::Recover).unwrap();
        assert!(!updated(&again, 1) && !updated(&again, 2));
        assert_eq!(count(&s.db, "order_dispatch"), 3);
        database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    }
}

#[test]
fn dispatch_v2_managed_invalid_submission_cannot_release_dependents() {
    let (mut s, _, _, run) = staged_dispatch(false);
    let out = s.work_control(WorkCommand::Finish { run }).unwrap();
    assert_ne!(out.value["state"], "SUBMITTED");
    assert!(!out
        .events
        .iter()
        .any(|ev| ev.kind == "personal_dispatch_update"));
    s.work_control(WorkCommand::Recover).unwrap();
    assert_eq!(count(&s.db, "order_dispatch"), 1);
}

fn waiting_review() -> (Store, Value, Value, Value) {
    let (mut s, req, original, run) = staged_dispatch(true);
    let mut read = req.clone();
    read["tool"] = json!("chat_lookup");
    read["args"] = json!({"project_ref":knowledge::uid(&s.db,"delta").unwrap(),"view":"progress"});
    let source = s.secretary(&read).unwrap().value;
    assert_eq!(source["state"], "verified");
    // Manager progress contains only metadata. Exercise the subsequent
    // disclosure boundary against this actual logged call.
    s.db.execute("UPDATE personal_turns SET body=json_set(body,'$.review_required',json('true'),
        '$.review_sources',json_array(json_object('call_id',?, 'audience',identity))) WHERE request_id='p-root'",
        [field(&source,"call_id").unwrap()]).unwrap();
    let out = s.work_control(WorkCommand::Finish { run }).unwrap();
    assert_eq!(out.value["state"], "SUBMITTED");
    let reply = s.secretary(&req).unwrap().value;
    let waiting = &reply["items"][1];
    assert_eq!(waiting["state"], "needs_review", "{reply}");
    assert_eq!(
        waiting["operation_id"],
        original["items"][1]["operation_id"]
    );
    assert_eq!(reply["items"][2]["state"], "blocked");
    let card = requests::get(&s.db, field(waiting, "request").unwrap()).unwrap();
    assert_eq!(card["review_sources"][0]["call_id"], source["call_id"]);
    assert_eq!(card["operation_id"], waiting["operation_id"]);
    assert_eq!(card["call_id"], original["call_id"]);
    assert_eq!(card["limits"]["create"]["item"], 2);
    assert_eq!(count(&s.db, "order_dispatch"), 1);
    assert_eq!(count(&s.db, "dispatch_actions"), 1);
    let approve = json!({"action":"personal.decide","decision":"approve","id":card["id"],
        "revision":card["revision"],"review_id":card["review_id"]});
    (s, req, card, approve)
}

#[test]
fn dispatch_v2_waiting_review_uses_the_bound_item_after_disclosure() {
    let (mut s, req, card, approve) = waiting_review();
    s.secretary(&json!({"action":"personal.decide","decision":"defer",
        "id":card["id"],"revision":card["revision"]}))
        .unwrap();
    s.work_control(WorkCommand::Recover).unwrap();
    let replay = s.secretary(&req).unwrap().value;
    assert_eq!(replay["items"][1]["request"], card["id"]);
    assert_eq!(count(&s.db, "chat_requests"), 1);
    let mut stale = approve.clone();
    stale["review_id"] = json!(mint_random_hex(16).unwrap());
    assert!(s.secretary(&stale).is_err());
    assert_eq!(count(&s.db, "dispatch_actions"), 1);
    let issued = s.secretary(&approve).unwrap().value;
    assert!(issued["goal"].is_string(), "{issued}");
    assert_eq!(issued["operation_id"], card["operation_id"]);
    assert_eq!(s.secretary(&approve).unwrap().value["goal"], issued["goal"]);
    let replay = s.secretary(&req).unwrap().value;
    assert_eq!(replay["items"][1]["goal"], issued["goal"]);
    s.work_control(WorkCommand::Recover).unwrap();
    assert_eq!(count(&s.db, "dispatch_items"), 3);
    assert_eq!(count(&s.db, "dispatch_call_items"), 3);
    assert_eq!(count(&s.db, "order_dispatch"), 2);
    assert_eq!(count(&s.db, "chat_requests"), 1);
    database::dispatch::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn dispatch_v2_waiting_review_declined_expired_or_changed_never_issues() {
    for state in ["denied", "expired", "changed"] {
        let (mut s, req, card, approve) = waiting_review();
        match state {
            "denied" => {
                s.secretary(&json!({"action":"personal.decide","decision":"deny",
                    "id":card["id"],"revision":card["revision"]}))
                    .unwrap();
            }
            "expired" => {
                s.db.execute("UPDATE chat_requests SET expires_ms=0", [])
                    .unwrap();
                requests::expire(&s.db).unwrap();
            }
            _ => {
                s.db.execute("UPDATE dispatch_items SET constraints_json=json_set(constraints_json,'$.create.outcome','other') WHERE slot=1",[]).unwrap();
            }
        }
        s.work_control(WorkCommand::Recover).unwrap();
        assert!(s.secretary(&approve).is_err());
        if state != "changed" {
            assert_eq!(s.secretary(&req).unwrap().value["items"][1]["state"], state);
        }
        assert_eq!(count(&s.db, "chat_requests"), 1);
        assert_eq!(count(&s.db, "order_dispatch"), 1);
        assert_eq!(count(&s.db, "dispatch_actions"), 1);
    }
}

#[test]
fn dispatch_v2_waiting_review_rechecks_submission_after_rework() {
    let (mut s, req, card, approve) = waiting_review();
    let first = s.secretary(&req).unwrap().value["items"][0]["goal"].clone();
    let version = s
        .work_request("delta", "0", &json!({"action":"list"}))
        .unwrap()
        .value["version"]
        .clone();
    s.work_request(
        "delta",
        "0",
        &json!({"action":"rework","id":first,"version":version,
        "request_id":mint_random_hex(8).unwrap(),"note":"R"}),
    )
    .unwrap();
    let blocked = s.secretary(&approve).unwrap().value;
    assert_eq!(blocked["reason"], "waiting_for_dependency");
    assert_eq!(count(&s.db, "order_dispatch"), 1);
    let job = s.work_control(WorkCommand::Next).unwrap().value;
    let run = field(&job, "run").unwrap().to_owned();
    s.work_control(WorkCommand::Stage {
        run: run.clone(),
        result: json!({"action":"submit","evidence":"E"}),
    })
    .unwrap();
    s.work_control(WorkCommand::Finish { run }).unwrap();
    let issued = s.secretary(&req).unwrap().value["items"][1].clone();
    assert!(issued["goal"].is_string(), "{issued}");
    assert_eq!(issued["operation_id"], card["operation_id"]);
    assert_eq!(count(&s.db, "chat_requests"), 1);
    assert_eq!(count(&s.db, "order_dispatch"), 2);
}
