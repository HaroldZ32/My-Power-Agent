use super::*;

// Stage a managed submission while two sibling operations wait for distinct
// receipts of the same root. Staging alone must never release either one.
fn staged_dispatch(valid: bool) -> (Store, Value, Value, String) {
    let (mut s, t, mut spec) = setup();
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
        database::dispatch::verify(&s.db, 59).unwrap();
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
