use super::*;

fn count(f: &Fixture, sql: &str) -> i64 {
    f.db().query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn v13_member_proposes_and_leader_can_open_a_local_discussion_with_or_without_a_manager() {
    for has_manager in [false, true] {
        let (f, mut s, spec) = setup(2);
        if has_manager {
            appoint(&mut s, false);
        }
        let lead = internal(&mut s, W::Next);
        let assignment = json!({"action":"wait","note":"team input","actions":[{"action":"create","owner":"2","scope":"login","outcome":"Define atomic lock","acceptance":"cross-device tests pass"}]});
        assert_eq!(complete(&mut s, &lead, assignment)["state"], "WAITING");
        let job = internal(&mut s, W::Next);
        assert_eq!(job["owner"], "2");
        let proposal = json!({"action":"meeting.propose","topic":"Shared lock","question":"Which atomic primitive?",
            "impact":"Affects concurrency tests","options":["Row lock","Atomic increment"]});
        assert_eq!(complete(&mut s, &job, proposal)["state"], "WAITING");
        assert_eq!(count(&f, "SELECT count(*) FROM requirement_meetings"), 0);
        let lead = internal(&mut s, W::Next);
        assert_eq!(lead["order_id"], spec["goal"]);
        assert_eq!(
            lead["board"]["orders"][1]["meeting_proposal"]["proposal_id"],
            job["run"]
        );
        let opened = complete(
            &mut s,
            &lead,
            json!({"action":"meeting.open","proposal_id":job["run"],"kind":"technical"}),
        );
        assert_eq!(opened["state"], "READY", "{opened}");
        let m = user(
            &mut s,
            "a",
            json!({"action":"meeting.list","expected_instance":spec["expected_instance"]}),
        )["items"][0]
            .clone();
        assert_eq!(m["proposal"], job["run"]);
        assert_eq!(m["participants"], 2);
        assert!(m["manager"].is_null() && m["question"]["invitation"].is_null());
        collect_round(&mut s, 2);
        let review = step(&mut s, "review");
        assert_eq!(review["owner"], "1");
        assert_eq!(
            complete(&mut s, &review, conclusion(&review))["phase"],
            "CLOSED"
        );
        let minutes = op(&mut s, &m, json!({"action":"meeting.minutes"}));
        assert_eq!(minutes["excerpt"]["decided_by"], "1");
        assert_eq!(count(&f,"SELECT count(*) FROM meeting_events WHERE kind IN ('invitation','decision') OR actor='0'"),0);
        assert_eq!(
            count(
                &f,
                "SELECT count(*) FROM secretary_matters WHERE id LIKE 'RM-%'"
            ),
            0
        );
        for o in board(&mut s)["orders"].as_array().unwrap() {
            assert!(o["meeting_waits"].is_null());
            assert_eq!(o["decisions"][0]["meeting_id"], m["meeting_id"]);
        }
        let next = internal(&mut s, W::Next);
        assert!(next["meeting"].is_null() && next["run"].is_string());
    }
}

#[test]
fn v14_new_facts_continue_after_four_rounds_and_129_attempts_without_replacing_members() {
    let (f, mut s, mut spec) = setup(2);
    spec["kind"] = json!("technical");
    let m = open(&mut s, &spec);
    assert!(m["deadline_ms"].is_null());
    write(
        &mut s,
        "a",
        json!({"action":"join","agent":"3","harness":"codex"}),
    );
    for round in 1..=27 {
        if round == 4 {
            drop(s);
            s = f.open();
            internal(&mut s, W::Recover);
        }
        for n in 0..2 {
            let job = step(&mut s, "ready");
            assert_eq!(job["meeting"]["round"], round);
            assert_ne!(job["owner"], "3");
            let reply = complete(&mut s, &job, json!({"action":"ready"}));
            assert_eq!(
                reply["phase"],
                if n == 0 { "PREPARING" } else { "EXCHANGE" }
            );
            assert_eq!(
                internal(
                    &mut s,
                    W::Finish {
                        run: job["run"].as_str().unwrap().into()
                    }
                ),
                reply
            );
            if n == 0 {
                let current = get(&mut s, &m);
                assert_eq!(current["opinions"], 0);
                assert!(current["draft"].is_null());
            }
        }
        for _ in 0..2 {
            let job = step(&mut s, "opinion");
            let mut view = opinion(&job["owner"]);
            view["fact"] = json!(format!("Verified concurrent trace {round}"));
            complete(&mut s, &job, view);
        }
        let review = step(&mut s, "review");
        let decide = if round == 27 {
            conclusion(&review)
        } else {
            json!({"action":"round","agent":"2","question":"Next trace?",
            "impact":"Check each concurrency trace","sources":[review["meeting"]["opinions"][0]["seq"]]})
        };
        let result = complete(&mut s, &review, decide);
        assert_eq!(
            result["phase"],
            if round == 27 { "CLOSED" } else { "PREPARING" },
            "{result}"
        );
    }
    assert_eq!(count(&f, "SELECT count(*) FROM meeting_runs"), 135);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='opinion'"
        ),
        54
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='archived'"
        ),
        1
    );
    assert_eq!(count(&f, "SELECT count(*) FROM meeting_minutes"), 28);
    assert_eq!(get(&mut s, &m)["participants"], 2);
    assert_eq!(internal(&mut s, W::Next)["order_id"], spec["goal"]);
}

#[test]
fn v14_duplicate_material_is_held_for_the_chair_without_inviting_the_user() {
    let (f, mut s, mut spec) = setup(2);
    spec["kind"] = json!("technical");
    let m = open(&mut s, &spec);
    for _ in 0..2 {
        collect_round(&mut s, 2);
        let job = step(&mut s, "review");
        let action = json!({"action":"round","question":"Verify again","agent":"2","impact":"Concurrency",
            "sources":[job["meeting"]["opinions"][0]["seq"]]});
        complete(&mut s, &job, action);
    }
    assert_eq!(get(&mut s, &m)["stopped"], "no_new_material");
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='invitation'"
        ),
        0
    );
    assert!(internal(&mut s, W::Next).is_null());
    let latest = get(&mut s, &m);
    op(
        &mut s,
        &latest,
        json!({"action":"meeting.speak","kind":"clarify","text":"Trace 66 shows a second write"}),
    );
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "CLOSED"
    );
}

#[test]
fn v15_chairs_are_scoped_and_only_a_real_change_of_goal_invites_the_user() {
    let (f, mut s, mut spec) = setup(2);
    appoint(&mut s, true);
    let mut meetings = vec![];
    for (index, kind) in ["technical", "coordination", "requirement"]
        .iter()
        .enumerate()
    {
        if index > 0 {
            let mut work = goal();
            work["outcome"] = json!(format!("independent {kind}"));
            spec["goal"] = write(&mut s, "a", work)["id"].clone();
        }
        spec["kind"] = json!(kind);
        let m = open(&mut s, &spec);
        assert!(m["question"]["invitation"].is_null());
        meetings.push(m);
    }
    let mut ended = 0;
    let mut resumed = 0;
    for _ in 0..32 {
        let job = internal(&mut s, W::Next);
        if job.is_null() {
            break;
        }
        if job["meeting"].is_null() {
            assert_ne!(job["order_id"], meetings[2]["goal"]);
            complete(&mut s, &job, json!({"action":"submit","evidence":"done"}));
            resumed += 1;
            continue;
        }
        let index = meetings
            .iter()
            .position(|m| m["meeting_id"] == job["meeting"]["meeting_id"])
            .unwrap();
        let reply = match job["meeting"]["stage"].as_str().unwrap() {
            "ready" => json!({"action":"ready"}),
            "opinion" => {
                let mut reply = opinion(&job["owner"]);
                if index == 0 && job["owner"] == "2" {
                    reply["reserved"] = json!(true);
                    reply["question"] = json!("Will concurrent writes delay release?");
                    reply["impact"] = json!("Requires a different locking test");
                }
                reply
            }
            "review" => {
                assert_eq!(job["owner"], if index == 1 { "5" } else { "1" });
                ended += 1;
                if index == 2 {
                    json!({"action":"ask","question":"Change the lock duration?",
                    "impact":"The longer lock changes the agreed SLA","options":["Keep the SLA","Change the SLA"],
                    "sources":[job["meeting"]["opinions"][0]["seq"]]})
                } else {
                    conclusion(&job)
                }
            }
            _ => panic!("unexpected task"),
        };
        assert_eq!(complete(&mut s, &job, reply)["state"], "recorded");
    }
    assert_eq!(ended, 3);
    assert_eq!(resumed, 2);
    for (i, owner) in ["1", "5"].iter().enumerate() {
        let minutes = op(&mut s, &meetings[i], json!({"action":"meeting.minutes"}));
        assert_eq!(minutes["excerpt"]["decided_by"], *owner);
    }
    assert_eq!(get(&mut s, &meetings[2])["phase"], "WAITING_USER");
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM secretary_matters WHERE state='waiting_user'"
        ),
        1
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='invitation'"
        ),
        1
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='decision'"
        ),
        0
    );
}

#[test]
fn v14_interruption_between_sending_and_session_receipt_requires_reconciliation() {
    use agent_channel::orchestrator::environment::RunUpdate;
    let (f, mut s, mut spec) = setup(2);
    spec["kind"] = json!("technical");
    let m = open(&mut s, &spec);
    let missing = step(&mut s, "ready");
    let peer = step(&mut s, "ready");
    complete(&mut s, &peer, json!({"action":"ready"}));
    let run = missing["run"].as_str().unwrap().to_owned();
    f.db()
        .execute("UPDATE run_environments SET host='{}' WHERE run=?", [&run])
        .unwrap();
    let sending = || W::ObserveRun {
        run: run.clone(),
        update: RunUpdate::MeetingSending(23456),
    };
    internal(&mut s, sending());
    assert!(s.execute_control(ControlCommand::Work(sending())).is_err());
    let history = user(&mut s, "a", json!({"action":"run.history","run":run}));
    let row = &history["items"][0];
    assert!(row["host"]["sent_ms"].is_number());
    assert!(row["host"].get("_group").is_none());
    assert!(row["session"].is_null());
    drop(s);
    let mut s = f.open();
    internal(&mut s, W::Recover);
    // The scheduler can finish a staged reply after verifying group exit.
    // An already-finished attempt must return the original receipt.
    let receipt = internal(&mut s, W::Finish { run: run.clone() });
    assert_eq!(receipt["reason"], "meeting_receipt_check_required");
    let recovered = get(&mut s, &m);
    assert_eq!(recovered["ready"], 1);
    assert_eq!(recovered["reconciliation"], json!([run]));
    assert!(recovered["retry_ms"].is_null());
    assert!(internal(&mut s, W::Next).is_null());
}

#[test]
fn v14_recovery_distinguishes_an_unsent_claim_from_an_unknown_legacy_send() {
    for legacy in [false, true] {
        let (f, mut s, mut spec) = setup(2);
        spec["kind"] = json!("technical");
        let m = open(&mut s, &spec);
        let missing = step(&mut s, "ready");
        let second = step(&mut s, "ready");
        complete(&mut s, &second, json!({"action":"ready"}));
        if legacy {
            f.db().execute("UPDATE run_environments SET claim=json_remove(claim,'$.meeting.send_protocol') WHERE run=?",
                [missing["run"].as_str().unwrap()]).unwrap();
        }
        drop(s);
        let mut s = f.open();
        internal(&mut s, W::Recover);
        let recovery = get(&mut s, &m);
        assert_eq!(recovery["ready"], 1);
        assert_eq!(recovery["opinions"], 0);
        assert!(internal(&mut s, W::Next).is_null());
        if legacy {
            assert_eq!(recovery["reconciliation"][0], missing["run"]);
            rejected(
                &mut s,
                command(
                    &recovery,
                    json!({"action":"meeting.retry","run":missing["run"]}),
                ),
            );
            assert!(internal(&mut s, W::Next).is_null());
        } else {
            assert!(recovery["retry_ms"].is_number());
            let key = format!(
                "$.recovery_due.\"{}/ready\"",
                missing["order_id"].as_str().unwrap()
            );
            f.db()
                .execute(
                    "UPDATE requirement_meetings SET due_ms=1,body=json_set(body,?,1)",
                    [key],
                )
                .unwrap();
            assert_eq!(internal(&mut s, W::MeetingDeadline), 0);
            internal(&mut s, W::MeetingExpire);
            let retry = step(&mut s, "ready");
            assert_eq!(retry["order_id"], missing["order_id"]);
            assert_ne!(retry["run"], missing["run"]);
            internal(&mut s, W::Recover);
            let failed = get(&mut s, &m);
            assert_eq!(failed["failures"][0]["reason"], "participant_unavailable");
            assert!(failed["retry_ms"].is_null() && internal(&mut s, W::Next).is_null());
        }
    }
}

#[test]
fn v25_migration_keeps_the_roster_and_user_decision_but_only_archives_old_counts_once() {
    let (f, mut s, spec) = setup(2);
    let m = open(&mut s, &spec);
    let answer = op(&mut s, &m, json!({"action":"meeting.decide","choice":"B"}));
    let previous = get(&mut s, &m);
    drop(s);
    f.db()
        .execute_batch(
            "UPDATE requirement_meetings SET due_ms=1,
        body=json_set(json_remove(body,'$.user_deadline_ms'),'$.deadline_ms',1,'$.calls',128,
            '$.policy.max_rounds',3,'$.policy.max_calls',128,'$.policy.round_seconds',1800,
            '$.policy.timeout_seconds',120);",
        )
        .unwrap();
    for _ in 0..2 {
        let mut next = f.open();
        let current = get(&mut next, &m);
        assert_eq!(current["question"]["decision"], answer);
        assert!(current["question"].get("legacy_review").is_none());
        assert_eq!(current["cells"], previous["cells"]);
        assert_eq!(current["policy"], json!({"enabled":true}));
        assert!(current["deadline_ms"].is_null());
        assert_eq!(count(&f,"SELECT count(*) FROM meeting_events WHERE kind='legacy_policy' AND body->>'calls'=128"),1);
        assert_eq!(
            count(
                &f,
                "SELECT count(*) FROM meeting_events WHERE kind='decision'"
            ),
            1
        );
        assert_eq!(count(&f, "SELECT count(*) FROM meeting_runs"), 0);
    }
}

#[test]
fn v13_leader_reuses_a_resolved_agenda_until_the_requirement_changes() {
    let (f, mut s, mut spec) = setup(2);
    spec["kind"] = json!("technical");
    let m = open(&mut s, &spec);
    collect_round(&mut s, 2);
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "CLOSED"
    );
    let lead = internal(&mut s, W::Next);
    spec.as_object_mut().unwrap().remove("expected_instance");
    spec["action"] = json!("meeting.open");
    assert_eq!(complete(&mut s, &lead, spec.clone())["state"], "READY");
    assert_eq!(count(&f, "SELECT count(*) FROM requirement_meetings"), 1);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='reused'"
        ),
        1
    );
    let resumed = internal(&mut s, W::Next);
    assert_eq!(
        resumed["order"]["decisions"][0]["meeting_id"],
        m["meeting_id"]
    );
    assert_eq!(resumed["order"]["decisions"].as_array().unwrap().len(), 1);
    let repeated = complete(&mut s, &resumed, spec);
    assert_eq!(repeated["state"], "WAITING");
    assert!(repeated["error"].is_null());
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(count(&f, "SELECT count(*) FROM requirement_meetings"), 1);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='owner_review'"
        ),
        1
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='invitation'"
        ),
        0
    );
    let owner = board(&mut s)["orders"][0].clone();
    assert_eq!(owner["owner"], "1");
    assert_eq!(owner["meeting_review"], m["meeting_id"]);
    assert!(owner["question_id"].is_null());
    write(
        &mut s,
        "a",
        json!({"action":"answer","id":owner["id"],"note":"Fresh test confirms the update"}),
    );
    let resumed = internal(&mut s, W::Next);
    assert_eq!(resumed["order_id"], owner["id"]);
    assert!(resumed["order"]["meeting_review"].is_null());
}

#[test]
fn v13_explicit_personal_decision_survives_a_leader_requesting_a_technical_meeting() {
    let (f, mut s, spec) = setup(2);
    write(
        &mut s,
        "a",
        json!({"action":"revise","id":spec["goal"],"outcome":"Review lock design",
        "acceptance":"Use the accepted duration","meeting_decision":true}),
    );
    let lead = internal(&mut s, W::Next);
    assert_ne!(lead["order"]["meeting_first"], true);
    assert_eq!(lead["order"]["meeting_decision"], true);
    let opened = complete(
        &mut s,
        &lead,
        json!({"action":"meeting.open","kind":"technical",
        "topic":spec["topic"],"question":spec["question"],"impact":spec["impact"],"options":spec["options"]}),
    );
    assert_eq!(opened["state"], "READY");
    let m = user(
        &mut s,
        "a",
        json!({"action":"meeting.list","expected_instance":spec["expected_instance"]}),
    )["items"][0]
        .clone();
    assert_eq!(m["question"]["required"], true);
    collect_round(&mut s, 2);
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "WAITING_USER"
    );
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='invitation'"
        ),
        1
    );
    op(&mut s, &m, json!({"action":"meeting.decide","choice":"A"}));
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "CLOSED"
    );
    let resumed = internal(&mut s, W::Next);
    assert_eq!(resumed["order_id"], spec["goal"]);
    assert_ne!(resumed["order"]["meeting_first"], true);
    assert_eq!(resumed["order"]["decisions"][0]["decided_by"], "0");
    let replay = json!({"action":"meeting.open","kind":"technical",
        "topic":spec["topic"],"question":spec["question"],"impact":spec["impact"],"options":spec["options"]});
    assert_eq!(complete(&mut s, &resumed, replay)["state"], "READY");
    assert_eq!(count(&f, "SELECT count(*) FROM requirement_meetings"), 1);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='invitation'"
        ),
        1
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='reused'"
        ),
        1
    );
}

#[test]
fn v13_user_reserving_a_decision_during_review_fences_the_pending_conclusion() {
    let (f, mut s, mut spec) = setup(2);
    spec["kind"] = json!("technical");
    let m = open(&mut s, &spec);
    collect_round(&mut s, 2);
    let review = step(&mut s, "review");
    let before = get(&mut s, &m);
    assert!(before["question"]["invitation"].is_null());
    let order = board(&mut s)["orders"][0].clone();
    write(
        &mut s,
        "a",
        json!({"action":"revise","id":spec["goal"],"outcome":order["outcome"],
        "acceptance":order["acceptance"],"meeting_decision":true}),
    );
    let held = get(&mut s, &m);
    assert_eq!(held["cells"], before["cells"]);
    assert_eq!(held["question"]["required"], true);
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "WAITING_USER"
    );
    assert!(internal(&mut s, W::Next).is_null());
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='invitation'"
        ),
        1
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM meeting_events WHERE kind='archived'"
        ),
        0
    );
    op(
        &mut s,
        &held,
        json!({"action":"meeting.decide","choice":"B"}),
    );
    let resumed = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &resumed, conclusion(&resumed))["phase"],
        "CLOSED"
    );
    assert_eq!(
        board(&mut s)["orders"][0]["decisions"][0]["decided_by"],
        "0"
    );
}

#[test]
fn v13_new_user_reservation_cannot_be_satisfied_by_a_prior_internal_conclusion() {
    let (f, mut s, mut spec) = setup(2);
    spec["kind"] = json!("technical");
    open(&mut s, &spec);
    collect_round(&mut s, 2);
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "CLOSED"
    );
    let prior = board(&mut s)["orders"][0].clone();
    assert_eq!(prior["decisions"][0]["decided_by"], "1");
    write(
        &mut s,
        "a",
        json!({"action":"revise","id":spec["goal"],"outcome":prior["outcome"],
        "acceptance":prior["acceptance"],"meeting_decision":true}),
    );
    let lead = internal(&mut s, W::Next);
    assert_ne!(lead["order"]["meeting_first"], true);
    assert_eq!(lead["order"]["meeting_decision"], true);
    spec.as_object_mut().unwrap().remove("expected_instance");
    spec["action"] = json!("meeting.open");
    assert_eq!(complete(&mut s, &lead, spec)["state"], "READY");
    assert_eq!(count(&f, "SELECT count(*) FROM requirement_meetings"), 2);
    collect_round(&mut s, 2);
    let review = step(&mut s, "review");
    assert_eq!(
        complete(&mut s, &review, conclusion(&review))["phase"],
        "WAITING_USER"
    );
}

#[test]
fn v25_old_meeting_settings_allow_exact_receipts_only() {
    let (f, mut s, spec) = setup(2);
    let before = board(&mut s);
    let uid = spec["expected_instance"].as_str().unwrap();
    let old = json!({"action":"meeting.policy","request_id":"done-25","version":before["version"],
        "expected_instance":uid,"policy":{"enabled":true,"max_rounds":3,"round_seconds":1800,
            "max_calls":128,"timeout_seconds":120}});
    let receipt = json!({"policy":old["policy"]});
    f.db().execute("INSERT INTO meeting_receipts(uid,actor,request_id,digest,reply) VALUES(?,'0','done-25',?,?)",
        [uid,&sha256_hex(&old.to_string()),&receipt.to_string()]).unwrap();
    assert_eq!(user(&mut s, "a", old.clone()), receipt);
    let mut changed = old.clone();
    changed["policy"]["max_calls"] = json!(129);
    rejected(&mut s, changed);
    for key in [
        "max_rounds",
        "round_seconds",
        "max_calls",
        "timeout_seconds",
        "technical_meeting",
        "meeting_technical",
    ] {
        for nested in [false, true] {
            let mut request = json!({"action":"meeting.policy","request_id":"unsent-25","version":before["version"],
                "expected_instance":uid,"policy":{"enabled":false}});
            if nested {
                request["policy"][key] = json!(1);
            } else {
                request[key] = json!(1);
            }
            let error = s
                .execute_control(ControlCommand::Work(W::User {
                    project: "a".into(),
                    request,
                }))
                .unwrap_err();
            assert_eq!(error.code(), "retired_meeting_settings_upgrade_client");
        }
    }
    assert_eq!(count(&f, "SELECT count(*) FROM meeting_receipts"), 1);
    assert_eq!(count(&f, "SELECT count(*) FROM meeting_policy"), 0);
    assert_eq!(board(&mut s)["version"], before["version"]);
}
