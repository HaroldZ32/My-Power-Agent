//! Opaque transaction tests. Inject the opt-in at the tool boundary rather
//! than mutating a process-wide environment shared by parallel tests.
use super::*;
mod continuation;
mod partial;

fn example() -> (Store, Value, Value) {
    let mut s = appointment_store();
    s.secretary(&json!({"action":"profile","role":"manager","profile":{"harness":"pi","model":"fixture/lead"},"version":1})).unwrap();
    manager_routing::direct::add_project(&mut s, "omega");
    s.director(
        &json!({"action":"appoint","agent":"8921","scope":"organization","epoch":0,"level":2}),
        None,
        None,
    )
    .unwrap();
    let a = knowledge::uid(&s.db, "delta").unwrap();
    let b = knowledge::uid(&s.db, "omega").unwrap();
    scope::access(&mut s, "delta", true);
    scope::access(&mut s, "omega", true);
    let mut t = begin_turn(&mut s);
    t["arrangement_format"] = json!(1);
    let data = || mint_random_hex(10).unwrap();
    let args = json!({"items":[
        {"item":7,"goal":data(),"project_ref":a,"intent":"execute","constraints":{"work_kind":"read_only"}},
        {"item":31,"goal":data(),"project_ref":b,"intent":"execute","constraints":{"work_kind":"change","delivery":"local_only"}}
    ],"arrangement":{"purpose":data(),"anchor_item":7,"members":[
        {"item":31,"required":false,"deliverable":data()},
        {"item":7,"required":true,"deliverable":data()}],
        "joint_checks":[{"inputs":[31,7],"verifier_item":31}]}});
    (s, t, args)
}

fn register(s: &mut Store, t: &Value, args: &Value, enabled: bool) -> Result<Value> {
    let mut req = dispatch_v2::tool(t, args);
    req["tool"] = json!("assignment_create");
    let tx = s.db.transaction()?;
    let out = requests::v2::tool_inner(&tx, &req, s.capacity, t, enabled)?.value;
    tx.commit()?;
    Ok(out)
}

fn ready_pair(s: &mut Store, t: &Value, args: &Value) -> (Value, Value) {
    let receipt = register(s, t, args, true).unwrap();
    // Stop at the first wake. The queue must not race a second consumer.
    for _ in 0..8 {
        let wake = s
            .execute_control(ControlCommand::AdvanceAssignment)
            .unwrap()
            .value;
        if wake["manager_queue"] == true {
            break;
        }
    }
    let pending = phase(s, "pending", &Value::Null).unwrap();
    assert_eq!(pending.as_array().unwrap().len(), 2, "{pending}");
    let inspected = phase(s, "inspect", &pending[0]).unwrap();
    let contexts = inspected["context"]["items"].as_array().unwrap();
    assert_eq!(contexts.len(), 2);
    assert!(contexts.iter().any(|c| c["project"] == "delta"));
    assert!(contexts.iter().any(|c| c["project"] == "omega"));
    assert!(!inspected["context"]
        .to_string()
        .contains(args["arrangement"]["purpose"].as_str().unwrap()));
    assert_eq!(inspected["context"]["author"], "8921");
    assert_eq!(orders(s), 0);
    (receipt, inspected["ticket"].clone())
}

fn decision(batch: &Value) -> Value {
    json!({"items":[submit(&batch["tickets"][1]),submit(&batch["tickets"][0])]})
}

fn named_pair() -> (Store, Value, Value) {
    let (s, t, mut args) = example();
    for (entry, name) in args["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(["delta", "omega"])
    {
        entry.as_object_mut().unwrap().remove("project_ref");
        entry["project_name"] = json!(name);
    }
    (s, t, args)
}

#[test]
fn assignment_target_matches_each_name_to_the_frozen_instance_and_its_receipt() {
    let (mut s, mut t, args) = named_pair();
    t["project_refs"].as_array_mut().unwrap().reverse();
    let (receipt, _) = ready_pair(&mut s, &t, &args);
    let replay = register(&mut s, &t, &args, true).unwrap();
    for (i, name) in ["delta", "omega"].into_iter().enumerate() {
        assert_eq!(receipt["items"][i]["project_name"], name);
        assert_eq!(replay["items"][i]["project_name"], name);
        let uid = knowledge::uid(&s.db, name).unwrap();
        assert!(s
            .db
            .prepare(
                "SELECT 1 FROM assignments a JOIN assignment_revisions r ON a.id=r.assignment_id
             WHERE a.id=? AND a.bound_uid=? AND r.project_uid=? AND r.project=? AND r.revision=1"
            )
            .unwrap()
            .exists(params![
                receipt["items"][i]["assignment_ref"].as_str().unwrap(),
                uid,
                uid,
                name
            ])
            .unwrap());
    }
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 2);
}

#[test]
fn assignment_target_mismatch_or_stale_directory_rolls_back_every_item() {
    let (mut s, t, args) = named_pair();
    for invalid in [
        "wrong_ref",
        "absent",
        "duplicate",
        "recreated",
        "malformed",
        "new",
        "revoked",
    ] {
        let mut req = args.clone();
        let mut turn = t.clone();
        let other = knowledge::uid(&s.db, "delta").unwrap();
        match invalid {
            "wrong_ref" => req["items"][1]["project_ref"] = json!(other),
            "absent" => req["items"][1]["project_name"] = json!(mint_random_hex(12).unwrap()),
            "duplicate" | "recreated" => {
                let entries = turn["project_refs"].as_array_mut().unwrap();
                let old = entries
                    .iter_mut()
                    .find(|e| e["project"] == "omega")
                    .unwrap();
                let mut prior = old.clone();
                prior["project_ref"] = json!(mint_random_hex(16).unwrap());
                if invalid == "duplicate" {
                    entries.push(prior)
                } else {
                    *old = prior
                }
            }
            "malformed" => req["items"][1]["project_name"] = Value::Null,
            "new" => req["items"][1]["new_project"] = json!("omega"),
            "revoked" => scope::access(&mut s, "omega", false),
            _ => unreachable!(),
        }
        assert!(register(&mut s, &turn, &req, true).is_err(), "{invalid}");
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 0);
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM chat_calls WHERE tool='assignment_create'"
            ),
            0
        );
        assert_eq!(orders(&s), 0);
    }
}

#[test]
fn coordinated_intake_is_atomic_and_binds_only_explicit_item_numbers() {
    let (mut s, t, args) = example();
    assert_eq!(
        register(&mut s, &t, &args, false).unwrap_err().code(),
        "arrangements_disabled"
    );
    let mut old = t.clone();
    old.as_object_mut().unwrap().remove("arrangement_format");
    assert_eq!(
        register(&mut s, &old, &args, true).unwrap_err().code(),
        "arrangements_disabled"
    );
    let mut disclosed = t.clone();
    disclosed["review_required"] = json!(true);
    assert_eq!(
        register(&mut s, &disclosed, &args, true)
            .unwrap_err()
            .code(),
        "review_required"
    );
    for mode in [
        "unknown",
        "duplicate",
        "verifier",
        "required",
        "override",
        "forged",
    ] {
        let mut bad = args.clone();
        match mode {
            "unknown" => bad["arrangement"]["members"][0]["item"] = json!(3),
            "duplicate" => bad["arrangement"]["members"][0]["item"] = json!(7),
            "verifier" => bad["arrangement"]["joint_checks"][0]["verifier_item"] = json!(3),
            "required" => bad["arrangement"]["members"][1]["required"] = json!(false),
            "override" => bad["items"][0]["constraints"]["route"] = json!("leader"),
            _ => {
                bad["arrangement"]["members"][0]["assignment_ref"] =
                    json!(mint_random_hex(16).unwrap())
            }
        }
        assert!(register(&mut s, &t, &bad, true).is_err(), "{mode}");
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_sources"), 0);
    }
    let receipt = register(&mut s, &t, &args, true).unwrap();
    let a = &receipt["items"][0];
    let b = &receipt["items"][1];
    assert_eq!(
        receipt["arrangement"]["assignment_ref"],
        a["assignment_ref"]
    );
    assert_eq!(receipt["arrangement"]["arrangement_revision"], 1);
    assert!(receipt["arrangement"]["members"].is_null());
    let proposal = s
        .secretary(
            &json!({"action":"personal.arrangement.get","assignment_ref":a["assignment_ref"],
        "operation_id":a["operation_id"],"revision":1}),
        )
        .unwrap()
        .value;
    assert_eq!(
        proposal["joint_checks"][0]["verifier_ref"],
        b["assignment_ref"]
    );
    assert_eq!(
        proposal["members"][0]["assignment_ref"],
        b["assignment_ref"]
    );
    assert_eq!(
        proposal["members"][1]["assignment_ref"],
        a["assignment_ref"]
    );
    let replay = register(&mut s, &t, &args, false).unwrap();
    assert_eq!(receipt["items"], replay["items"]);
    assert_eq!(receipt["arrangement"], replay["arrangement"]);
    let mut changed = args.clone();
    changed["arrangement"]["purpose"] = json!(mint_random_hex(10).unwrap());
    let mut extra = args["items"][0].clone();
    extra["item"] = json!(99);
    for request in [extra, changed] {
        assert_eq!(
            register(&mut s, &t, &request, true).unwrap_err().code(),
            "assignment_source_sealed"
        );
    }
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 1);
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_call_items"), 2);
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_attempts"), 0);
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    verify(&s);
}

#[test]
fn coordinated_manager_never_adopts_a_later_journal_save_as_a_dispatch() {
    let (mut s, t, mut args) = example();
    args.as_object_mut().unwrap().remove("arrangement");
    let registered = register(&mut s, &t, &args, true).unwrap();
    let a = &registered["items"][0];
    let members=registered["items"].as_array().unwrap().iter().map(|m|json!({
        "assignment_ref":m["assignment_ref"],"operation_id":m["operation_id"],"revision":m["revision"],
        "required":true,"deliverable":mint_random_hex(8).unwrap()
    })).collect::<Vec<_>>();
    let req = json!({"action":"personal.arrangement.save","assignment_ref":a["assignment_ref"],
        "operation_id":a["operation_id"],"revision":1,"expected_revision":0,
        "request_id":registered["call_id"],"purpose":mint_random_hex(12).unwrap(),"members":members});
    let tx = s.db.transaction().unwrap();
    crate::store::work::assignment::arrangement(
        &tx,
        t["to"]["identity"].as_str().unwrap(),
        &req,
        true,
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_attempts"), 0);
    assert!(advance(&mut s));
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    for p in pending.as_array().unwrap() {
        let info = phase(&mut s, "inspect", p).unwrap();
        assert_eq!(info["ticket"]["operation_id"], p["operation_id"]);
        assert!(info["ticket"]["tickets"].is_null());
    }
    assert_eq!(orders(&s), 0);
    verify(&s);
}

#[test]
fn coordinated_tool_contract_preserves_the_original_roles_and_single_item_schemas() {
    let mut intake = crate::store::assignment_tools();
    assert!(intake[0]["inputSchema"]["properties"]["arrangement"].is_null());
    crate::store::configure_coordinated_tools("personal_secretary", &mut intake);
    assert!(intake[0]["inputSchema"]["oneOf"][1]["properties"]["arrangement"].is_object());
    let mut delegated = catalog::personal_chat_tools("delegated_manager", true, true);
    let prior = delegated[1]["inputSchema"].clone();
    crate::store::configure_coordinated_tools("delegated_manager", &mut delegated);
    assert_eq!(delegated.len(), 2);
    assert_eq!(
        delegated[1]["inputSchema"]["properties"]["items"]["items"],
        prior
    );
    let mut unrelated = catalog::personal_chat_tools("planning_manager", true, true);
    let before = unrelated.clone();
    crate::store::configure_coordinated_tools("planning_manager", &mut unrelated);
    assert_eq!(unrelated, before);
}

#[test]
fn coordinated_tool_contract_keeps_new_arrangements_and_single_additions_exclusive() {
    let mut tools = crate::store::assignment_tools();
    crate::store::configure_coordinated_tools("personal_secretary", &mut tools);
    let create = tools
        .iter()
        .find(|t| t["name"] == "assignment_create")
        .unwrap();
    let batch = &create["inputSchema"];
    assert_eq!(batch["properties"]["items"]["minItems"], 1);
    let arrangement = &batch["properties"]["arrangement"];
    assert!(arrangement.get("required").is_none());
    assert_eq!(arrangement["additionalProperties"], false);
    let fields = &arrangement["properties"];
    assert_eq!(fields["members"]["minItems"], 2);
    assert_eq!(fields["additions"]["minItems"], 1);
    assert_eq!(fields["additions"]["items"], fields["members"]["items"]);
    assert_eq!(
        fields["continue_from"]["required"],
        json!(["assignment_ref", "revision", "arrangement_revision"])
    );
    assert_eq!(
        fields["start"]["required"],
        json!(["purpose", "original_deliverable"])
    );
    // A mixed object must fail both branches, even if all new-arrangement
    // fields are present alongside a valid continuation.
    assert_eq!(
        arrangement["oneOf"],
        json!([
            {"required":["anchor_item","purpose","members"],"not":{"anyOf":[
                {"required":["continue_from"]},{"required":["start"]},{"required":["additions"]}
            ]}},
            {"required":["continue_from","additions"],"additionalProperties":false,
             "properties":{"continue_from":{},"additions":{},"start":{}}}
        ])
    );
}

#[test]
fn coordinated_manager_never_sees_unrelated_or_pending_items() {
    let (mut s, t, mut args) = example();
    for (id, review) in [(41, "before_dispatch"), (52, "policy")] {
        let mut item = args["items"][0].clone();
        item["item"] = json!(id);
        item["goal"] = json!(mint_random_hex(12).unwrap());
        item["constraints"]["review"] = json!(review);
        args["items"].as_array_mut().unwrap().push(item);
    }
    args["arrangement"]["members"]
        .as_array_mut()
        .unwrap()
        .push(json!({"item":41,"required":true,"deliverable":mint_random_hex(9).unwrap()}));
    let receipt = register(&mut s, &t, &args, true).unwrap();
    assert!(advance(&mut s));
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    assert_eq!(pending.as_array().unwrap().len(), 3);
    let target = |index: usize| {
        pending
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["operation_id"] == receipt["items"][index]["operation_id"])
            .unwrap()
    };
    let joint = phase(&mut s, "inspect", target(0)).unwrap();
    let separate = phase(&mut s, "inspect", target(3)).unwrap();
    assert_eq!(joint["context"]["items"].as_array().unwrap().len(), 2);
    assert!(separate["ticket"]["tickets"].is_null());
    for item in [2, 3] {
        assert!(!joint
            .to_string()
            .contains(receipt["items"][item]["operation_id"].as_str().unwrap()));
        assert!(!joint
            .to_string()
            .contains(args["items"][item]["goal"].as_str().unwrap()));
    }
    let mut forged = joint["ticket"].clone();
    forged["tickets"][1] = separate["ticket"].clone();
    assert!(phase(&mut s, "send", &forged).is_err());
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE state='sent'"
        ),
        0
    );
    let batch = &joint["ticket"];
    phase(&mut s, "send", batch).unwrap();
    assert!(tool(
        &mut s,
        batch,
        "chat_lookup",
        &json!({"operation_id":separate["ticket"]["operation_id"],"view":"item"})
    )
    .is_err());
    tool(&mut s, batch, "manager_submit", &decision(batch)).unwrap();
    for member in batch["tickets"].as_array().unwrap() {
        phase(&mut s, "finish", member).unwrap();
    }
    assert_eq!(
        review_card(&s)["assignment_ref"],
        receipt["items"][2]["assignment_ref"]
    );
    assert_eq!(orders(&s), 2);
    verify(&s);
}

#[test]
fn coordinated_manager_pins_one_seat_across_unrelated_access_changes() {
    let (mut s, turn, args) = example();
    let (_, batch) = ready_pair(&mut s, &turn, &args);
    manager_routing::direct::add_project(&mut s, "epsilon");
    scope::access(&mut s, "epsilon", true);
    let (version, _) = roles::service_seat(&s.db, "manager").unwrap();
    let launch = roles::launch(&s.db, None, "manager", Some(version))
        .unwrap()
        .value;
    // The frozen grant continues, but the launch revision must be current.
    assert!(phase(&mut s, "send", &batch).is_err());
    s.secretary(&json!({"action":"manager.queue","phase":"send",
        "ticket":batch,"service_version":version}))
        .unwrap();
    scope::access(&mut s, "epsilon", false);
    assert_eq!(phase(&mut s, "live", &batch).unwrap()["seat"], launch);
    scope::access(&mut s, "omega", false);
    assert_eq!(phase(&mut s, "live", &batch).unwrap()["seat"], launch);
    scope::access(&mut s, "delta", false);
    assert!(phase(&mut s, "live", &batch).is_err());
    assert_eq!(orders(&s), 0);
    verify(&s);
}

#[test]
fn coordinated_manager_rechecks_each_authority_before_send_and_before_issuance() {
    for moment in ["intake", "send", "effect", "manager"] {
        let (mut s, t, args) = example();
        if moment == "intake" {
            s.db.execute(
                "UPDATE director_manager SET policy=json_set(policy,'$.level',3)",
                [],
            )
            .unwrap();
            assert_eq!(
                register(&mut s, &t, &args, true).unwrap_err().code(),
                "appointment_changed"
            );
            assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 0);
            continue;
        }
        let (receipt, batch) = ready_pair(&mut s, &t, &args);
        if moment != "send" {
            phase(&mut s, "send", &batch).unwrap();
        }
        if moment == "manager" {
            s.db.execute("UPDATE director_manager SET epoch=epoch+1", [])
                .unwrap();
            assert!(phase(&mut s, "live", &batch).is_err());
            tool(&mut s, &batch, "manager_submit", &decision(&batch)).unwrap();
            for member in batch["tickets"].as_array().unwrap() {
                phase(&mut s, "finish", member).unwrap();
            }
            assert_eq!(orders(&s), 0);
            verify(&s);
            continue;
        }
        s.db.execute("UPDATE work_boards SET body=json_set(body,'$.appointments.8381',?) WHERE project='omega'",
            [mint_random_hex(12).unwrap()]).unwrap();
        if moment == "send" {
            assert!(phase(&mut s, "send", &batch).is_err());
            assert_eq!(
                count(
                    &s,
                    "SELECT count(*) FROM dispatch_attempts WHERE state='reserved'"
                ),
                2
            );
            assert_eq!(orders(&s), 0);
        } else {
            assert_eq!(phase(&mut s, "live", &batch).unwrap()["valid"], true);
            for i in [0, 1] {
                let lookup =
                    json!({"operation_id":receipt["items"][i]["operation_id"],"view":"item"});
                assert_eq!(tool(&mut s, &batch, "chat_lookup", &lookup).is_ok(), i == 0);
            }
            tool(&mut s, &batch, "manager_submit", &decision(&batch)).unwrap();
            for member in batch["tickets"].as_array().unwrap() {
                phase(&mut s, "finish", member).unwrap();
            }
            assert_eq!(orders(&s), 1);
            assert_eq!(count(&s,"SELECT count(*) FROM order_dispatch WHERE constraints_json->>'project'='delta'"),1);
        }
        verify(&s);
    }
}

#[test]
fn coordinated_replay_after_member_revision_returns_only_the_original_proposal_receipt() {
    for withdraw in [true, false] {
        let (mut s, t, mut args) = example();
        args["items"][0]["constraints"]["review"] = json!("before_dispatch");
        let first = register(&mut s, &t, &args, true).unwrap();
        let original = &first["items"][0];
        let revised = edit(&mut s, &t, original, withdraw).unwrap();
        assert_eq!(revised["revision"], 2);
        let replay = register(&mut s, &t, &args, false).unwrap();
        assert_eq!(replay["items"], first["items"]);
        assert_eq!(replay["arrangement"], first["arrangement"]);
        assert_ne!(replay["call_id"], first["call_id"]);
        assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM assignment_revisions"), 3);
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_call_items"), 2);
        assert_eq!(orders(&s), 0);
        verify(&s);
    }
}

#[test]
fn coordinated_approved_direct_replacement_does_not_block_the_live_manager_sibling() {
    let (mut s, t, args) = example();
    let (receipt, batch) = ready_pair(&mut s, &t, &args);
    phase(&mut s, "send", &batch).unwrap();
    let later = next(&mut s, &t);
    let replaced = &receipt["items"][0];
    let mut q = dispatch_v2::tool(
        &later,
        &json!({"item":1,"assignment_ref":replaced["assignment_ref"],
        "expected_revision":1,"changes":{"constraints":{"route":"leader","override_source":later["request_id"],"override_manager":true}}}),
    );
    q["tool"] = json!("assignment_revise");
    let updated = s.secretary(&q).unwrap().value;
    let consent = direct_card(&mut s, &updated);
    assert!(s.secretary(&direct_consent(&consent)).unwrap().value["goal"].is_string());
    assert_eq!(orders(&s), 1);
    assert_eq!(phase(&mut s, "live", &batch).unwrap()["valid"], true);
    let reply = tool(&mut s, &batch, "manager_submit", &decision(&batch)).unwrap();
    for item in reply["items"].as_array().unwrap() {
        assert_eq!(
            item["recorded"],
            item["operation_id"] != replaced["operation_id"]
        );
    }
    let active = batch["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["operation_id"] == receipt["items"][1]["operation_id"])
        .unwrap();
    phase(&mut s, "finish", active).unwrap();
    advance(&mut s);
    assert_eq!(orders(&s), 2);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM order_dispatch WHERE constraints_json->>'assignment_revision'=2"
        ),
        1
    );
    verify(&s);
}

#[test]
fn coordinated_manager_original_reply_cannot_issue_a_replacement_or_lose_the_other_item() {
    for withdraw in [true, false] {
        let (mut s, t, args) = example();
        let (receipt, batch) = ready_pair(&mut s, &t, &args);
        phase(&mut s, "send", &batch).unwrap();
        let later = next(&mut s, &t);
        let old = &receipt["items"][1];
        edit(&mut s, &later, old, withdraw).unwrap();
        advance(&mut s);
        assert_eq!(phase(&mut s, "live", &batch).unwrap()["valid"], true);
        let reply = tool(&mut s, &batch, "manager_submit", &decision(&batch)).unwrap();
        assert_eq!(reply["recorded"], true);
        for item in reply["items"].as_array().unwrap() {
            assert_eq!(
                item["recorded"],
                item["operation_id"] != old["operation_id"]
            );
        }
        let active = batch["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|target| target["operation_id"] == receipt["items"][0]["operation_id"])
            .unwrap();
        phase(&mut s, "finish", active).unwrap();
        assert_eq!(orders(&s), 1);
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM order_dispatch WHERE constraints_json->>'project'='delta'"
            ),
            1
        );
        if !withdraw {
            let replacement = ticket(&mut s);
            assert_eq!(replacement["assignment_revision"], 2);
            assert_eq!(replacement["operation_id"], old["operation_id"]);
        }
        verify(&s);
    }
}

#[test]
fn coordinated_manager_unknown_after_send_has_no_retry_and_accepts_exact_late_decisions() {
    let (mut s, t, args) = example();
    let (_, batch) = ready_pair(&mut s, &t, &args);
    phase(&mut s, "send", &batch).unwrap();
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(12).unwrap()})).unwrap();
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE state='unknown'"
        ),
        2
    );
    assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
    assert!(phase(&mut s, "send", &batch).is_err());
    let mut wrong = batch.clone();
    wrong["tickets"][0]["attempt"] = json!(mint_random_hex(16).unwrap());
    assert!(tool(&mut s, &wrong, "manager_submit", &decision(&wrong)).is_err());
    tool(&mut s, &batch, "manager_submit", &decision(&batch)).unwrap();
    for member in batch["tickets"].as_array().unwrap() {
        phase(&mut s, "finish", member).unwrap();
    }
    assert_eq!(orders(&s), 2);
    verify(&s);
}

#[test]
fn coordinated_manager_records_one_decision_then_recovers_each_receipt_once() {
    let (mut s, t, args) = example();
    let (receipt, batch) = ready_pair(&mut s, &t, &args);
    let choices = decision(&batch);
    assert!(tool(&mut s, &batch, "manager_submit", &choices).is_err());
    phase(&mut s, "send", &batch).unwrap();
    assert!(phase(&mut s, "send", &batch).is_err());
    phase(&mut s, "live", &batch).unwrap();
    let selected = &batch["tickets"][1];
    assert_eq!(
        tool(
            &mut s,
            &batch,
            "chat_lookup",
            &json!({"operation_id":selected["operation_id"],"view":"assignee"})
        )
        .unwrap()["assignee"]["assignee_ref"],
        selected["assignee_ref"]
    );
    let mut wrong = choices.clone();
    wrong["items"][1]["assignee_ref"] = choices["items"][0]["assignee_ref"].clone();
    let repeated = json!({"items":[choices["items"][0],choices["items"][0]]});
    for bad in [wrong, repeated, choices["items"][0].clone()] {
        assert!(tool(&mut s, &batch, "manager_submit", &bad).is_err());
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_attempts WHERE receipt IS NOT NULL"
            ),
            0
        );
    }
    let mut requested = choices;
    requested["items"][0]["recommendation"] = json!("needs_review");
    let recorded = tool(&mut s, &batch, "manager_submit", &requested).unwrap();
    assert_eq!(recorded["recorded"], true);
    assert_eq!(orders(&s), 0);
    assert_eq!(
        tool(&mut s, &batch, "manager_submit", &requested).unwrap()["items"][1]["replay"],
        true
    );
    assert!(tool(&mut s, &batch, "manager_submit", &decision(&batch)).is_err());
    finish(&s.db,&json!({"action":"personal.finish","request_id":t["request_id"],"attempt":t["starts"],"answer":mint_random_hex(12).unwrap()})).unwrap();
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    assert_eq!(pending.as_array().unwrap().len(), 2);
    for target in pending.as_array().unwrap() {
        assert_eq!(target["received"], true);
        phase(&mut s, "finish", target).unwrap();
        assert_eq!(phase(&mut s, "finish", target).unwrap()["replay"], true);
    }
    assert_eq!(orders(&s), 1);
    let q = review_card(&s);
    assert_eq!(q["assignment_ref"], selected["assignment_ref"]);
    s.secretary(&approval(&q)).unwrap();
    assert_eq!(s.secretary(&approval(&q)).unwrap().value["replay"], true);
    assert_eq!(orders(&s), 2);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
        ),
        2
    );
    assert_eq!(count(&s,"SELECT count(*) FROM order_dispatch WHERE constraints_json->>'$.create.delivery'='local_only'"),1);
    for item in receipt["items"].as_array().unwrap() {
        assert!(view(&mut s, item)["order_id"].is_string());
    }
    assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
    verify(&s);
}
