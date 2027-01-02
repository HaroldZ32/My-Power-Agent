//! Exercise the actual origin log and local decision with opaque data.
use super::*;

fn disclose(s: &mut Store, t: &Value) -> Value {
    let mut read = dispatch_v2::tool(t, &json!({"action":"matters"}));
    read["tool"] = json!("chat_follow");
    let result = s.secretary(&read).unwrap().value;
    assert_eq!(result["state"], "verified");
    let turn = receipt(&s.db, t["request_id"].as_str().unwrap()).unwrap();
    assert_eq!(turn["review_required"], true);
    assert_eq!(turn["review_sources"][0]["view"], "open_matters");
    turn["review_sources"].clone()
}

fn delegate(s: &Store, t: &Value) -> Value {
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let mut request = dispatch_v2::tool(
        t,
        &json!({"item":1,"goal":mint_random_hex(10).unwrap(),
        "project_ref":uid,"intent":"execute","constraints":{"work_kind":"change"}}),
    );
    request["tool"] = json!("assignment_create");
    request["finish_handoff"] = json!(true);
    request
}

#[test]
fn assignment_manager_intake_rejects_ambiguous_dispatch_fields_before_registration() {
    for private_read in [true, false] {
        let (mut s, t) = lab(true, true);
        if private_read {
            disclose(&mut s, &t);
        }
        let mut request = delegate(&s, &t);
        let valid = request["args"].clone();
        let mut errors = Vec::new();
        for constraints in [
            json!({"work_kind":"change","route":"leader"}),
            json!({"work_kind":"change","assignee_ref":mint_random_hex(16).unwrap()}),
            json!({}),
        ] {
            request["args"]["constraints"] = constraints;
            errors.push(s.secretary(&request).unwrap_err().code().to_owned());
        }
        assert_eq!(
            errors,
            [
                "assignment_route_requires_override",
                "invalid_assignment_assignee_ref",
                "assignment_work_kind_required",
            ]
        );
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_sources"), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 0);
        assert_eq!(orders(&s), 0);

        request["args"] = valid;
        request["args"]["constraints"]["route"] = json!("appointed");
        let rec = s.secretary(&request).unwrap().value;
        assert_eq!(rec["state"], "registered");
        if private_read {
            let card = review_card(&s);
            assert_eq!(card["id"], rec["review"]["request"]);
            assert_eq!(card["effect"]["dispatcher"], "8921");
            assert_eq!(card["effect"]["leader"], "8381");
            assert!(card["effect"]["assignee"].is_null());
            assert_eq!(card["effect"]["input"]["outcome"], request["args"]["goal"]);
            assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
            s.secretary(&approval(&card)).unwrap();
        } else {
            assert!(advance(&mut s));
        }
        let job = ticket(&mut s);
        assert_eq!(job["manager"], "8921");
        assert_eq!(orders(&s), 0);
        tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
        phase(&mut s, "finish", &job).unwrap();
        assert_eq!(orders(&s), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 1);
        assert_eq!(
            count(&s, "SELECT count(*) FROM chat_requests"),
            i64::from(private_read)
        );
        verify(&s);
    }
}

#[test]
fn assignment_manager_intake_preserves_a_verified_member_and_rejects_disclosed_override() {
    let (mut s, t) = lab(true, true);
    disclose(&mut s, &t);
    let bad = direct_call(&t, &direct_item(&s, &t, true, 1));
    assert_eq!(
        s.secretary(&bad).unwrap_err().code(),
        "manager_override_requires_human_source"
    );
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 0);
    let mut request = delegate(&s, &t);
    let member = &t["project_refs"][0]["candidates"][0];
    assert_eq!(member["agent"], "8382");
    request["args"]["constraints"]["assignee_ref"] = member["assignee_ref"].clone();
    let rec = s.secretary(&request).unwrap().value;
    let card = review_card(&s);
    assert_eq!(card["id"], rec["review"]["request"]);
    assert_eq!(card["effect"]["dispatcher"], "8921");
    assert_eq!(card["effect"]["leader"], "8381");
    assert_eq!(card["effect"]["assignee"], member["agent"]);
    s.secretary(&approval(&card)).unwrap();
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    let inspected = phase(&mut s, "inspect", &pending[0]).unwrap();
    assert_eq!(inspected["ticket"]["agent"], member["agent"]);
    assert_eq!(orders(&s), 0);
    let job = &inspected["ticket"];
    phase(&mut s, "send", job).unwrap();
    tool(&mut s, job, "manager_submit", &submit(job)).unwrap();
    phase(&mut s, "finish", job).unwrap();
    let issued = view(&mut s, &rec);
    assert_eq!(issued["assigned_to"], member["agent"]);
    assert_eq!(issued["assigned_role_at_issue"], "project_member");
    assert_eq!(issued["issued_via"], "manager");
    assert_eq!(issued["leader"], "8381");
    verify(&s);
}

#[test]
fn assignment_disclosed_existing_team_requires_one_effect_review_before_manager_access() {
    for access in [false, true] {
        let (mut s, t) = lab(true, access);
        let sources = disclose(&mut s, &t);
        let req = delegate(&s, &t);
        let registered = s.secretary(&req).unwrap().value;
        assert_eq!(registered["state"], "registered");
        assert_eq!(registered["review"]["state"], "needs_review");
        // A lookup and a delegation can be independent parts of the same turn.
        // The review must survive the original host's substantive answer.
        assert!(registered["handoff_finished"].is_null(), "{registered}");
        let answer = mint_random_hex(16).unwrap();
        let done = finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":t["request_id"],
            "attempt":t["starts"],"answer":answer}),
        )
        .unwrap();
        assert_eq!(done["answer"], answer);
        let card = review_card(&s);
        assert_eq!(registered["review"]["request"], card["id"]);
        assert_eq!(registered["review"]["revision"], card["revision"]);
        advance(&mut s);
        assert_eq!(card["assignment_ref"], registered["assignment_ref"]);
        assert_eq!(card["review_sources"], sources);
        assert_eq!(card["effect"]["dispatcher"], "8921");
        assert_eq!(card["effect"]["manager_state"], "reserved");
        assert_ne!(card["effect"]["secretary_direct"], true);
        assert_eq!(card["effect"]["input"]["outcome"], req["args"]["goal"]);
        assert_eq!(card["effect"]["input"]["work_kind"], "change");
        assert_eq!(
            card["effect"]["target"]["instance"],
            req["args"]["project_ref"]
        );
        assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
        assert_eq!(orders(&s), 0);
        let approve = approval(&card);
        let approved = s.secretary(&approve).unwrap().value;
        assert_eq!(approved["state"], "dispatched_to_manager");
        assert_eq!(s.secretary(&approve).unwrap().value["replay"], true);
        assert_eq!(orders(&s), 0);
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_actions WHERE action='root'"
            ),
            0
        );
        let ticket = ticket(&mut s);
        assert_eq!(ticket["manager"], card["effect"]["dispatcher"]);
        assert_eq!(ticket["attempt"], card["manager_attempt"]);
        let wrong_actor = json!({"action":"manager.queue","phase":"tool",
            "actor":t["to"]["id"],"ticket":ticket,"tool":"manager_submit","args":submit(&ticket)});
        assert!(s.secretary(&wrong_actor).is_err());
        assert_eq!(orders(&s), 0);
        tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
        phase(&mut s, "finish", &ticket).unwrap();
        assert_eq!(phase(&mut s, "finish", &ticket).unwrap()["replay"], true);
        assert_eq!(orders(&s), 1);
        assert_eq!(
            receipt(&s.db, field(&t, "request_id").unwrap()).unwrap()["answer"],
            answer
        );
        assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 1);
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM chat_calls WHERE tool='chat_message'"
            ),
            0
        );
        verify(&s);
    }
}

#[test]
fn assignment_reads_before_execution_leave_the_response_to_the_host() {
    for (name, args) in [
        ("chat_lookup", json!({"view":"projects"})),
        ("assignment_read", json!({})),
    ] {
        let (mut s, t) = lab(true, true);
        let mut read = dispatch_v2::tool(&t, &args);
        read["tool"] = json!(name);
        assert_eq!(s.secretary(&read).unwrap().value["state"], "verified");
        let created = handoff(&mut s, &t, "single");
        assert_eq!(created["state"], "registered");
        assert!(created["handoff_finished"].is_null(), "{name}");
        let key = field(&t, "request_id").unwrap();
        assert_eq!(receipt(&s.db, key).unwrap()["status"], "generating");
        assert!(advance(&mut s));
        let job = ticket(&mut s);
        assert_eq!(orders(&s), 0);
        tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
        phase(&mut s, "finish", &job).unwrap();
        assert_eq!(orders(&s), 1);
        let answer = mint_random_hex(16).unwrap();
        let done = finish(
            &s.db,
            &json!({"action":"personal.finish","request_id":key,
            "attempt":t["starts"],"answer":answer}),
        )
        .unwrap();
        assert_eq!(done["answer"], answer);
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 1);
        verify(&s);
    }
}

#[test]
fn assignment_disclosed_replay_denial_and_stale_authority_never_issue() {
    for mode in [
        "deny",
        "session",
        "term",
        "references",
        "lost_read",
        "after_approval",
    ] {
        let (mut s, t) = lab(true, false);
        let sources = disclose(&mut s, &t);
        let mut req = delegate(&s, &t);
        req["finish_handoff"] = json!(false);
        req["args"]["constraints"]["review"] = json!("before_dispatch");
        let first = s.secretary(&req).unwrap().value;
        disclose(&mut s, &t);
        let again = s.secretary(&req).unwrap().value;
        assert_eq!(again["review"], first["review"]);
        assert_eq!(again["assignment_ref"], first["assignment_ref"]);
        let q = review_card(&s);
        assert_eq!(q["review_sources"], sources);
        let approve = approval(&q);
        let revoke = |s: &Store| {
            s.db.execute("UPDATE director_manager SET epoch=epoch+1", [])
                .unwrap()
        };
        match mode {
            "deny" => {
                s.secretary(&json!({"action":"personal.decide","decision":"deny",
                    "id":q["id"],"revision":q["revision"]}))
                    .unwrap();
                assert!(s.secretary(&req).unwrap().value["review"].is_null());
            }
            "session" => {
                s.db.execute(
                    "UPDATE chat_sessions SET session=?",
                    [mint_random_hex(16).unwrap()],
                )
                .unwrap();
            }
            "term" => {
                revoke(&s);
            }
            "references" => {
                s.db.execute(
                    "UPDATE chat_requests SET body=json_set(body,'$.review_sources',json('[]'))",
                    [],
                )
                .unwrap();
            }
            "lost_read" => {
                s.db.execute(
                    "DELETE FROM chat_calls WHERE id=?",
                    [sources[0]["call_id"].as_str()],
                )
                .unwrap();
            }
            _ => {
                s.secretary(&approve).unwrap();
                let ticket = ticket(&mut s);
                revoke(&s);
                // Preserve the authenticated response for reconciliation.
                // The separate effect transaction must reject its old term.
                let late = tool(&mut s, &ticket, "manager_submit", &submit(&ticket)).unwrap();
                assert_eq!(late["recorded"], true);
                let done = phase(&mut s, "finish", &ticket).unwrap();
                assert_eq!(done["update"]["state"], "denied");
                assert_eq!(done["update"]["reason"], "appointment_changed");
                assert_eq!(
                    count(
                        &s,
                        "SELECT count(*) FROM dispatch_actions WHERE action='root'"
                    ),
                    0
                );
            }
        }
        if mode != "after_approval" {
            assert!(s.secretary(&approve).is_err(), "{mode}");
        }
        advance(&mut s);
        assert_eq!(count(&s, "SELECT count(*) FROM chat_requests"), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 1);
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
            ),
            1
        );
        assert_eq!(orders(&s), 0);
    }
}

#[test]
fn assignment_disclosed_unsupported_effect_rolls_back_batch_and_never_bypasses_manager() {
    for mode in [
        "staff", "override", "paused", "unbound", "offline", "vacant",
    ] {
        let (mut s, t) = lab(mode != "offline", true);
        let t = if mode == "vacant" {
            director::replace_appointment(&s.db, None, &json!({})).unwrap();
            next(&mut s, &t)
        } else {
            t
        };
        disclose(&mut s, &t);
        let mut req = delegate(&s, &t);
        let mut other = req["args"].clone();
        other["item"] = json!(2);
        match mode {
            "staff" => other["intent"] = json!("staff"),
            "override" => {
                other["constraints"] = json!({"work_kind":"change","route":"leader",
                "override_manager":true,"override_source":t["request_id"]})
            }
            "paused" => other["paused"] = json!(true),
            "unbound" => {
                other.as_object_mut().unwrap().remove("project_ref");
            }
            _ => {}
        }
        req["args"] = json!({"items":[req["args"],other]});
        assert!(s.secretary(&req).is_err(), "{mode}");
        for table in [
            "assignments",
            "assignment_revisions",
            "chat_requests",
            "dispatch_sources",
            "dispatch_items",
            "dispatch_actions",
            "assignment_outbox",
        ] {
            assert_eq!(
                count(&s, &format!("SELECT count(*) FROM {table}")),
                0,
                "{mode} {table}"
            );
        }
        assert_eq!(orders(&s), 0);
        verify(&s);
    }
}

#[test]
fn assignment_disclosed_history_keeps_the_reference_and_rechecks_detail_reads() {
    let (mut s, t) = lab(true, true);
    disclose(&mut s, &t);
    let req = delegate(&s, &t);
    let first = s.secretary(&req).unwrap().value;
    let q = review_card(&s);
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    let later = begin_turn(&mut s);
    let row = &later["assignments"]["items"][0];
    assert_eq!(row["assignment_ref"], first["assignment_ref"]);
    assert!(row.get("summary").is_none());
    assert_eq!(view(&mut s, &first)["goal"], req["args"]["goal"]);
    let mut read = dispatch_v2::tool(&later, &json!({"assignment_ref":first["assignment_ref"]}));
    read["tool"] = json!("assignment_read");
    let detail = s.secretary(&read).unwrap().value;
    assert_eq!(detail["assignment"]["goal"], req["args"]["goal"]);
    let turn = receipt(&s.db, later["request_id"].as_str().unwrap()).unwrap();
    assert_eq!(turn["review_sources"][0]["call_id"], detail["call_id"]);
    assert_eq!(turn["review_sources"][0]["view"], "private_assignments");
    for withdraw in [true, false] {
        assert_eq!(
            edit(&mut s, &later, &first, withdraw).unwrap_err().code(),
            "review_required"
        );
    }
    let second = delegate(&s, &later);
    let fresh = s.secretary(&second).unwrap().value;
    assert_eq!(fresh["review"]["state"], "needs_review");
    assert_ne!(fresh["review"]["request"], q["id"]);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM chat_requests WHERE state='item_pending'"
        ),
        2
    );
    assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
    assert_eq!(orders(&s), 0);
    verify(&s);
}
