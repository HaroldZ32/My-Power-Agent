use super::*;

fn next(s: &mut Store, stage: &str) -> Value {
    let job = run(s, WorkCommand::Next);
    assert_eq!(job["meeting"]["stage"], stage, "{job}");
    job
}

fn stage_reply(s: &mut Store, job: &Value) {
    let m = &job["meeting"];
    let data = || mint_random_hex(8).unwrap();
    let result = match field(m, "stage").unwrap() {
        "ready" => json!({"action":"ready"}),
        "opinion" => json!({"action":"opinion","position":data(),"basis":data()}),
        "summary" => {
            json!({"action":"summary","summary":data(),"sources":[m["opinions"][0]["seq"]]})
        }
        "review" => {
            assert_eq!(m["draft"]["needs_verification"], false);
            json!({"action":"conclude","kind":"technical","conclusion":data(),"basis":data(),
                "conditions":data(),"sources":[m["opinions"][0]["seq"]]})
        }
        stage => panic!("unexpected meeting stage {stage}"),
    };
    run(
        s,
        WorkCommand::Stage {
            run: field(job, "run").unwrap().into(),
            result,
        },
    );
}

fn record(s: &mut Store, job: &Value) {
    stage_reply(s, job);
    let receipt = run(
        s,
        WorkCommand::Finish {
            run: field(job, "run").unwrap().into(),
        },
    );
    assert_eq!(receipt["state"], "recorded", "{receipt}");
}

fn reach_stage(s: &mut Store, stage: &str) -> Value {
    // Configure an actual summary task instead of the automatic local draft.
    let state = s.secretary(&json!({"action":"status"})).unwrap().value;
    s.secretary(
        &json!({"action":"profile","version":state["version"],"role":"secretary",
        "profile":{"harness":"dsh","model":mint_random_hex(8).unwrap()}}),
    )
    .unwrap();
    for step in ["ready", "ready", "opinion", "opinion", "summary"] {
        if step == stage {
            break;
        }
        let job = next(s, step);
        record(s, &job);
    }
    let job = next(s, stage);
    s.db.execute(
        "UPDATE run_environments SET host='{}' WHERE run=?",
        [field(&job, "run").unwrap()],
    )
    .unwrap();
    job
}

fn revoke_during(stage: &str, sent: bool) {
    test_clock::at(NOW, || {
        let (mut s, link, doc, req) = setup();
        let get = open(&mut s, &req);
        let job = reach_stage(&mut s, stage);
        let id = field(&job, "run").unwrap();
        if sent {
            run(&mut s, send(id));
            stage_reply(&mut s, &job);
        }
        write(
            &mut s,
            A,
            json!({"action":"relation.adoption.cancel","id":req["id"]}),
        );
        assert_eq!(run(&mut s, WorkCommand::Active { run: id.into() }), false);
        if !sent {
            assert_eq!(
                s.work_control(send(id)).unwrap_err().code(),
                "stale_meeting_attempt"
            );
            run(&mut s, WorkCommand::Recover);
        }
        let finish = || WorkCommand::Finish { run: id.into() };
        let receipt = run(&mut s, finish());
        assert_eq!(receipt["stage"], stage);
        let m = user(&mut s, A, get.clone());
        assert_eq!(m["phase"], "REVIEW");
        assert_eq!(m["draft_ready"], stage == "review");
        assert!(m["review"].is_null());
        assert_eq!(m["active"], json!([]));
        assert_eq!(
            board(&mut s)["orders"][0]["meeting_waits"],
            json!([m["meeting_id"]])
        );
        assert!(run(&mut s, WorkCommand::Next).is_null());
        if sent {
            assert_eq!(receipt["reason"], "meeting_receipt_check_required");
            assert_eq!(m["stopped"], receipt["reason"]);
            assert_eq!(m["reconciliation"], json!([id]));
            assert_eq!(denied(&mut s, release(&req)), "input_review_changed");
            let replacement = adopt(&mut s, &link, &doc, 0);
            assert_eq!(denied(&mut s, replacement), "input_review_changed");
            let mut retry = json!({"action":"meeting.retry","meeting_id":m["meeting_id"],
                "meeting_revision":m["revision"],"run":id,"note":mint_random_hex(8).unwrap()});
            assert_eq!(
                denied(&mut s, retry.clone()),
                "meeting_receipt_check_required"
            );
            retry["no_effect"] = json!(true);
            let checked = write(&mut s, A, retry);
            assert!(checked["stopped"].is_null());
            assert_eq!(checked["reconciliation"], json!([]));
            assert!(run(&mut s, WorkCommand::Next).is_null());
        } else {
            assert_eq!(receipt["reason"], BLOCKED);
            assert!(m["stopped"].is_null());
            assert_eq!(m["reconciliation"], json!([]));
        }

        write(&mut s, A, release(&req));
        let fresh = next(&mut s, stage);
        assert_ne!(fresh["run"], id);
        assert_eq!(fresh["meeting"]["cell"], job["meeting"]["cell"]);
        assert_eq!(run(&mut s, finish()), receipt);
        record(&mut s, &fresh);
        if stage == "summary" {
            let review = next(&mut s, "review");
            record(&mut s, &review);
        }
        assert_eq!(run(&mut s, finish()), receipt);
        assert_eq!(user(&mut s, A, get)["phase"], "CLOSED");
        assert_eq!(run(&mut s, WorkCommand::Next)["order_id"], req["order_id"]);
    });
}

#[test]
fn required_input_unsent_summary_and_review_resume_without_reconciliation() {
    for stage in ["summary", "review"] {
        revoke_during(stage, false);
    }
}

#[test]
fn required_input_sent_summary_and_review_resume_only_after_reconciliation() {
    for stage in ["summary", "review"] {
        revoke_during(stage, true);
    }
}
