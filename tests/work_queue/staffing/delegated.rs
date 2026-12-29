use super::*;

fn configure() -> (Fixture, Store, Value, Value) {
    let (f, mut s, q) = setup();
    for id in ["4", "5", "6"] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
    }
    let join = approve(
        &mut s,
        &q,
        json!({"kind":"team","leader":"1","add":[{"agent":"1","harness":"pi"},{"agent":"2","harness":"pi"}]}),
        "join",
    );
    staff(&mut s, join).unwrap();
    internal(
        &mut s,
        delegation(
            json!({"action":"profile","version":0,"role":"manager","profile":{"harness":"pi","model":"review"}}),
        ),
    );
    internal(
        &mut s,
        direct(
            json!({"action":"appoint","agent":"3","level":1,"epoch":0,"projects":["demo"],"expires_ms":4102444800000i64}),
        ),
    );
    write(&mut s, "demo", json!({"action":"automatic","on":true}));
    let plan = json!({"kind":"delegate","agent":"3","epoch":1,"roles":["tester","reviewer"],
        "pool":[{"agent":"4","harness":"pi"},{"agent":"5","harness":"codex"}]});
    (f, s, q, plan)
}
fn enable(s: &mut Store, q: &Value, plan: Value) -> Value {
    let req = approve(s, q, plan, "delegate-once");
    let done = staff(s, req.clone()).unwrap();
    assert_eq!(done["kind"], "delegate");
    assert_eq!(staff(s, req).unwrap(), done);
    done
}
fn request(s: &mut Store, q: &Value, role: &str, n: usize) -> Value {
    let goal = write(s, "demo", goal());
    let run = internal(s, W::Next);
    assert_eq!(run["order_id"], goal["id"]);
    complete(
        s,
        &run,
        json!({"action":"staffing.request","role":role,"count":n,"priority":"normal","reason":"Tests required"}),
    );
    staff(s, q.clone()).unwrap()["needs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["goal"] == goal["id"])
        .unwrap()
        .clone()
}
fn take(s: &mut Store) -> Value {
    internal(
        s,
        delegation(json!({"action":"staffing_claim","installed":["pi","codex"]})),
    )
}
fn finish(s: &mut Store, ticket: &Value, answer: Value) -> Value {
    internal(
        s,
        delegation(
            json!({"action":"staffing_finish","ticket":ticket,"answer":answer,"installed":["pi","codex"]}),
        ),
    )
}
fn ledger(s: &mut Store, q: &Value) -> Value {
    let mut r = q.clone();
    r["step"] = json!("delegations");
    staff(s, r).unwrap()
}
fn answer() -> Value {
    json!({"members":["4"]})
}

#[test]
fn explicit_delegation_only_covers_new_requests_and_preserves_the_existing_queue() {
    let (_f, mut s, q, plan) = configure();
    let first = request(&mut s, &q, "tester", 1);
    assert!(take(&mut s).is_null());
    let rule = enable(&mut s, &q, plan);
    assert!(take(&mut s).is_null());
    let need = request(&mut s, &q, "tester", 1);
    let ticket = take(&mut s);
    assert_eq!(ticket["context"]["need"]["id"], need["id"]);
    assert_eq!(ticket["context"]["delegation_id"], rule["delegation_id"]);
    for secret in [
        "source_ref",
        "token",
        "identity",
        "profile_id",
        "/unused",
        "private",
    ] {
        assert!(!ticket["context"].to_string().contains(secret), "{secret}");
    }
    assert!(take(&mut s).is_null());
    let check = internal(
        &mut s,
        delegation(
            json!({"action":"staffing_check","context":ticket["context"],"installed":["pi","codex"]}),
        ),
    );
    assert_eq!(check["eligible"], true);
    let done = finish(&mut s, &ticket, answer());
    assert_eq!(done["state"], "proposed", "{done}");
    assert_eq!(done["members"], json!(["4"]));
    assert_eq!(done, finish(&mut s, &ticket, answer()));
    let b = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(b["automatic"], true);
    assert_eq!(b["leader"], "1");
    assert!(b["seats"]["4"].is_null());
    assert_eq!(b["staffing_needs"].as_array().unwrap().len(), 2);
    let audit = ledger(&mut s, &q);
    assert_eq!(audit["decisions"][0]["state"], "proposed");
    assert_eq!(audit["active"]["review_required"], true);
    assert!(audit["active"].get("deadline_ms").is_none());
    assert!(audit["active"].get("calls_used").is_none());
    let accepted = approve(
        &mut s,
        &q,
        json!({"kind":"team","need_id":need["id"],
        "add":[{"agent":"4","harness":"pi"}]}),
        "accept-nomination",
    );
    let receipt = staff(&mut s, accepted.clone()).unwrap();
    assert_eq!(receipt["added"], json!(["4"]));
    assert_eq!(staff(&mut s, accepted).unwrap(), receipt);
    let b = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(b["seats"]["4"]["harness"], "pi");
    assert_eq!(b["staffing_needs"][0]["id"], first["id"]);
    let run = internal(&mut s, W::Next);
    assert_eq!(run["order_id"], need["goal"]);
    complete(&mut s, &run, json!({"action":"submit","evidence":"OK"}));
    let second = request(&mut s, &q, "tester", 1);
    let next = take(&mut s);
    assert_eq!(next["context"]["need"]["id"], second["id"]);
    assert_eq!(next["context"]["candidates"][0]["id"], "5");
}

#[test]
fn a_missing_term_changed_runtime_or_overbroad_review_never_grants_authority() {
    let (_f, mut s, q, plan) = configure();
    for (k, v) in [
        ("roles", json!(["leader"])),
        ("agent", json!("1")),
        ("epoch", json!(0)),
        ("max_calls", json!(0)),
        ("deadline_ms", json!(4102444900000i64)),
        ("max_people", json!(3)),
        ("automatic", json!(true)),
        ("pool", json!([{"agent":"1","harness":"pi"}])),
        ("pool", json!([{"agent":"3","harness":"pi"}])),
        (
            "pool",
            json!([{"agent":"4","harness":"pi","write_paths":["/"]}]),
        ),
    ] {
        let mut bad = q.clone();
        bad["step"] = json!("preview");
        bad["plan"] = plan.clone();
        bad["plan"][k] = v;
        assert!(staff(&mut s, bad).is_err(), "{k}");
    }
    let checked = approve(&mut s, &q, plan.clone(), "changed");
    internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
    assert!(staff(&mut s, checked).is_err());
    let mut p = q.clone();
    p["plan"] = plan;
    p["step"] = json!("preview");
    assert!(staff(&mut s, p).is_err());
    assert!(ledger(&mut s, &q)["active"].is_null());
}

#[test]
fn an_unauthorized_role_or_insufficient_idle_candidates_is_returned_without_a_manager_call() {
    for mode in [
        "role",
        "count",
        "large_shortage",
        "cross_project",
        "expiry",
        "revoked",
    ] {
        let (f, mut s, q, plan) = configure();
        enable(&mut s, &q, plan);
        if mode == "cross_project" {
            automatic(&mut s, "b");
            for agent in ["4", "5"] {
                write(
                    &mut s,
                    "b",
                    json!({"action":"join","agent":agent,"harness":"pi"}),
                );
            }
            write(&mut s, "b", json!({"action":"automatic","on":false}));
        }
        let need = request(
            &mut s,
            &q,
            if mode == "role" {
                "documentation"
            } else {
                "tester"
            },
            match mode {
                "count" => 3,
                "large_shortage" => 65,
                _ => 1,
            },
        );
        if mode == "expiry" {
            f.db()
                .execute("UPDATE staffing_delegations SET expires_ms=1", [])
                .unwrap();
        }
        if mode == "revoked" {
            internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
        }
        assert!(take(&mut s).is_null(), "{mode}");
        let audit = ledger(&mut s, &q);
        assert_eq!(audit["decisions"][0]["state"], "manual", "{mode} {audit}");
        assert!(audit["decisions"][0]["sent_ms"].is_null());
        assert_eq!(staff(&mut s, q).unwrap()["needs"][0]["id"], need["id"]);
        if mode == "cross_project" {
            let b = user(&mut s, "b", json!({"action":"list"}));
            assert_eq!(b["seats"]["4"]["harness"], "pi");
            assert_eq!(b["automatic"], false);
        }
    }
}

#[test]
fn withdrawal_expiry_or_an_untrusted_reply_cannot_apply_out_of_scope_changes() {
    for mode in [
        "stop",
        "dismiss",
        "expiry",
        "moved",
        "new_profile",
        "outside",
        "extra",
        "duplicate",
        "failure",
        "null",
    ] {
        let (f, mut s, q, plan) = configure();
        let rule = enable(&mut s, &q, plan);
        request(&mut s, &q, "tester", 1);
        let ticket = take(&mut s);
        let mut a = answer();
        match mode {
            "stop" => {
                let stop = approve(
                    &mut s,
                    &q,
                    json!({"kind":"delegate.stop","delegation_id":rule["delegation_id"]}),
                    "stop",
                );
                let v = staff(&mut s, stop.clone()).unwrap();
                assert_eq!(staff(&mut s, stop).unwrap(), v);
                assert!(ledger(&mut s, &q)["active"].is_null());
            }
            "dismiss" => {
                internal(&mut s, direct(json!({"action":"dismiss","epoch":1})));
            }
            "expiry" => {
                f.db()
                    .execute("UPDATE staffing_delegations SET expires_ms=1", [])
                    .unwrap();
            }
            "moved" => {
                automatic(&mut s, "b");
                write(
                    &mut s,
                    "b",
                    json!({"action":"join","agent":"4","harness":"pi"}),
                );
            }
            "new_profile" => {
                internal(
                    &mut s,
                    delegation(
                        json!({"action":"profile","version":1,"role":"manager","profile":{"harness":"codex","model":"new"}}),
                    ),
                );
            }
            "outside" => a = json!({"members":["6"]}),
            "extra" => a["operation"] = json!({"action":"automatic","on":false}),
            "duplicate" => a = json!({"members":["4","4"]}),
            "failure" => a = json!({"members":[]}),
            _ => a = Value::Null,
        }
        let result = finish(&mut s, &ticket, a);
        assert_eq!(result["state"], "manual", "{mode} {result}");
        assert_eq!(finish(&mut s, &ticket, answer()), result);
        let b = user(&mut s, "demo", json!({"action":"list"}));
        assert_eq!(b["leader"], "1");
        assert_eq!(b["seats"].as_object().unwrap().len(), 2);
        assert_eq!(b["staffing_needs"].as_array().unwrap().len(), 1);
        assert!(ledger(&mut s, &q)["decisions"][0]["sent_ms"].is_number());
        assert!(take(&mut s).is_null());
    }
}

#[test]
fn revised_effort_in_an_approved_pool_fences_a_manager_reply() {
    let (_f, mut s, q, mut plan) = configure();
    let mut profile = json!({"action":"create","version":0,"request_id":"low","harness":"pi","name":"pool",
        "model":"fixture/bench","effort":"low","profile_id":"pool"});
    internal(
        &mut s,
        W::Models {
            request: profile.clone(),
        },
    );
    plan["pool"] = json!([{"agent":"4","harness":"pi","profile_id":"pool","revision":1}]);
    let rule = enable(&mut s, &q, plan);
    assert_eq!(rule["pool"][0]["runtime"]["effort"], "low");
    request(&mut s, &q, "tester", 1);
    let ticket = take(&mut s);
    assert_eq!(ticket["context"]["candidates"][0]["id"], "4");
    profile["revision"] = json!(1);
    profile["action"] = json!("edit");
    profile["version"] = json!(1);
    profile["request_id"] = json!("high");
    profile["effort"] = json!("high");
    internal(&mut s, W::Models { request: profile });
    let result = finish(&mut s, &ticket, answer());
    assert_eq!(result["state"], "manual");
    assert_eq!(finish(&mut s, &ticket, answer()), result);
    assert!(user(&mut s, "demo", json!({"action":"list"}))["seats"]["4"].is_null());
}

#[test]
fn dispatch_is_durable_and_a_failed_receipt_cannot_change_the_team() {
    let (f, mut s, q, plan) = configure();
    enable(&mut s, &q, plan);
    request(&mut s, &q, "tester", 1);
    let ticket = take(&mut s);
    drop(s);
    let mut s = f.open();
    assert!(take(&mut s).is_null());
    assert_eq!(ledger(&mut s, &q)["decisions"][0]["state"], "unknown");
    f.db().execute_batch("CREATE TRIGGER broken_assignment BEFORE UPDATE OF state ON staffing_decisions WHEN NEW.state='proposed' BEGIN SELECT RAISE(ABORT,'audit failed'); END").unwrap();
    let cmd = delegation(
        json!({"action":"staffing_finish","ticket":ticket,"answer":answer(),"installed":["pi","codex"]}),
    );
    assert!(s.execute_control(ControlCommand::Work(cmd)).is_err());
    let b = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(b["seats"].as_object().unwrap().len(), 2);
    assert_eq!(b["staffing_needs"].as_array().unwrap().len(), 1);
    assert!(ledger(&mut s, &q)["decisions"][0]["sent_ms"].is_number());
    assert!(take(&mut s).is_null());
}

#[test]
fn revoking_on_a_paused_project_and_replacing_a_term_close_unsent_requests() {
    for revoke in [true, false] {
        let (f, mut s, q, plan) = configure();
        let d = enable(&mut s, &q, plan);
        request(&mut s, &q, "reviewer", 1);
        let watch = internal(
            &mut s,
            direct(json!({"action":"manager","include_staffing":true})),
        );
        assert_eq!(watch["staffing_pending"], true);
        if revoke {
            s.execute_control(ControlCommand::SetProjectStatus {
                project_name: "demo".into(),
                status: "paused".into(),
            })
            .unwrap();
            let stop = approve(
                &mut s,
                &q,
                json!({"kind":"delegate.stop","delegation_id":d["delegation_id"]}),
                "paused-revoke",
            );
            assert_eq!(staff(&mut s, stop).unwrap()["state"], "revoked");
        } else {
            internal(
                &mut s,
                direct(
                    json!({"action":"appoint","agent":"3","level":1,"epoch":1,"projects":["demo"],"expires_ms":4102444800000i64}),
                ),
            );
        }
        let states:(String,String)=f.db().query_row("SELECT d.state,w.state FROM staffing_delegations d JOIN staffing_decisions w ON w.delegation_id=d.id",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(states.1, "manual");
        assert_eq!(
            states.0,
            if revoke {
                "revoked"
            } else {
                "appointment_changed"
            }
        );
        assert!(!internal(
            &mut s,
            direct(json!({"action":"manager","include_staffing":true}))
        )["staffing_pending"]
            .as_bool()
            .unwrap());
        assert!(take(&mut s).is_null());
        let report = ledger(&mut s, &q);
        assert!(report["active"].is_null());
        assert!(report["decisions"][0]["sent_ms"].is_null());
    }
}

#[test]
fn manual_fulfillment_invalidates_a_late_response_but_permits_a_new_shortage() {
    let (_f, mut s, q, plan) = configure();
    enable(&mut s, &q, plan);
    let need = request(&mut s, &q, "tester", 1);
    let first = take(&mut s);
    let manual = approve(
        &mut s,
        &q,
        json!({"kind":"team","need_id":need["id"],
        "add":[{"agent":"6","harness":"pi"}]}),
        "human-filled",
    );
    staff(&mut s, manual).unwrap();
    let stale = finish(&mut s, &first, answer());
    assert_eq!(stale["state"], "manual");
    let run = internal(&mut s, W::Next);
    complete(&mut s, &run, json!({"action":"submit","evidence":"OK"}));
    request(&mut s, &q, "reviewer", 1);
    let last = take(&mut s);
    let done = finish(&mut s, &last, answer());
    assert_eq!(done["state"], "proposed");
    assert_eq!(done["members"], json!(["4"]));
    let audit = ledger(&mut s, &q);
    assert_eq!(audit["decisions"].as_array().unwrap().len(), 2);
    assert_eq!(audit["active"]["state"], "active");
    assert!(user(&mut s, "demo", json!({"action":"list"}))["seats"]["4"].is_null());
    assert!(take(&mut s).is_null());
}

#[test]
fn a_leader_transfer_closes_the_approved_term_even_if_the_original_leader_returns() {
    for stage in ["new", "pending", "claimed"] {
        let (_f, mut s, q, plan) = configure();
        enable(&mut s, &q, plan);
        if stage != "new" {
            request(&mut s, &q, "tester", 1);
        }
        let in_flight = (stage == "claimed").then(|| take(&mut s));
        // No ledger read, dispatch or other request between transfers.
        write(&mut s, "demo", json!({"action":"leader","agent":"2"}));
        write(&mut s, "demo", json!({"action":"leader","agent":"1"}));
        let audit = ledger(&mut s, &q);
        assert!(audit["active"].is_null());
        assert_eq!(audit["history"][0]["state"], "leader_changed");
        assert_eq!(
            audit["decisions"][0]["sent_ms"].is_number(),
            in_flight.is_some()
        );
        if let Some(ticket) = in_flight {
            assert_eq!(finish(&mut s, &ticket, answer())["state"], "manual");
        }
        if stage != "new" {
            assert_eq!(audit["decisions"][0]["state"], "manual");
            assert_eq!(audit["decisions"][0]["reason"], "leader_changed");
        } else {
            request(&mut s, &q, "tester", 1);
        }
        assert!(take(&mut s).is_null());
        assert_eq!(
            staff(&mut s, q).unwrap()["team"].as_array().unwrap().len(),
            2
        );
    }
}

#[test]
fn large_nominations_keep_all_reviewed_identities_including_the_last_seat() {
    let (f, mut s, q, mut plan) = configure();
    let mut pool = Vec::new();
    let mut ids = Vec::new();
    for index in 100..165 {
        let id = index.to_string();
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.clone(),
            name: format!("Reviewer {id}"),
            token_hash: sha256_hex(&id),
            credentials_path: "/unused".into(),
        })
        .unwrap();
        pool.push(json!({"agent":id,"harness":"pi"}));
        ids.push(id);
    }
    plan["pool"] = json!(pool);
    let delegation = enable(&mut s, &q, plan);
    assert_eq!(delegation["pool"].as_array().unwrap().len(), ids.len());
    let need = request(&mut s, &q, "tester", ids.len());
    let ticket = take(&mut s);
    assert_eq!(
        ticket["context"]["candidates"].as_array().unwrap().len(),
        ids.len()
    );
    let answer = json!({"members":ids});
    let nomination = finish(&mut s, &ticket, answer.clone());
    assert_eq!(nomination["state"], "proposed", "{nomination}");
    assert_eq!(nomination["members"], json!(ids));
    assert_eq!(finish(&mut s, &ticket, answer), nomination);
    let before = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(before["seats"].as_object().unwrap().len(), 2);
    let request = approve(
        &mut s,
        &q,
        json!({"kind":"team","need_id":need["id"],"add":pool}),
        "accept-all",
    );
    let mut switched = request.clone();
    switched["plan"]["add"][64]["agent"] = json!("6");
    assert!(staff(&mut s, switched).is_err());
    assert_eq!(before, user(&mut s, "demo", json!({"action":"list"})));
    let receipt = staff(&mut s, request.clone()).unwrap();
    let added = receipt["added"].as_array().unwrap();
    assert_eq!(added.len(), ids.len());
    assert!(ids.iter().all(|id| added.contains(&json!(id))));
    drop(s);
    let mut s = f.open();
    assert_eq!(staff(&mut s, request).unwrap(), receipt);
    let current = user(&mut s, "demo", json!({"action":"list"}));
    assert_eq!(current["seats"].as_object().unwrap().len(), 67);
    assert!(ids.iter().all(|id| current["seats"][id]["harness"] == "pi"));
}
