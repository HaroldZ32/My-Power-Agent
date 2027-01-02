use super::*;
use crate::orchestrator::environment::RunUpdate;
mod recovery;
mod targets;

fn open(s: &mut Store, req: &Value) -> Value {
    user(s, A, req.clone());
    let agent = "8712";
    s.execute_control(ControlCommand::SpawnAgent {
        id: agent.into(),
        name: agent.into(),
        token_hash: sha256_hex(agent),
        credentials_path: "/unused".into(),
    })
    .unwrap();
    write(
        s,
        A,
        json!({"action":"join","agent":agent,"harness":"codex"}),
    );
    let mut spec = json!({"action":"meeting.preview","expected_instance":req["expected_instance"],
        "goal":req["order_id"],"kind":"technical","topic":mint_random_hex(8).unwrap(),
        "question":mint_random_hex(8).unwrap(),"impact":mint_random_hex(8).unwrap()});
    let preview = user(s, A, spec.clone());
    spec["action"] = json!("meeting.open");
    spec["preview"] = preview["preview"].clone();
    let meeting = write(s, A, spec);
    json!({"action":"meeting.get","expected_instance":req["expected_instance"],
        "meeting_id":meeting["meeting_id"]})
}

fn claim(s: &mut Store) -> String {
    let job = run(s, WorkCommand::Next);
    assert_eq!(job["meeting"]["stage"], "ready");
    let id = field(&job, "run").unwrap().to_owned();
    s.db.execute("UPDATE run_environments SET host='{}' WHERE run=?", [&id])
        .unwrap();
    assert_eq!(run(s, WorkCommand::Active { run: id.clone() }), true);
    id
}

fn send(id: &str) -> WorkCommand {
    WorkCommand::ObserveRun {
        run: id.into(),
        update: RunUpdate::MeetingSending(23456),
    }
}

fn stage(s: &mut Store, id: &str) {
    run(
        s,
        WorkCommand::Stage {
            run: id.into(),
            result: json!({"action":"ready"}),
        },
    );
}

#[test]
fn required_input_cannot_change_during_meeting_calls_and_expiry_blocks_send() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, req) = setup();
        let get = open(&mut s, &req);
        let first = claim(&mut s);
        let second = claim(&mut s);
        let replace = adopt(&mut s, &link, &doc, 0);
        assert_eq!(denied(&mut s, replace), "input_review_changed");
        assert_eq!(denied(&mut s, release(&req)), "input_review_changed");
        stage(&mut s, &first);
        test_clock::advance(Duration::from_millis(10_000));
        assert_eq!(
            run(
                &mut s,
                WorkCommand::Active {
                    run: second.clone()
                }
            ),
            false
        );
        assert_eq!(
            s.work_control(send(&second)).unwrap_err().code(),
            "stale_meeting_attempt"
        );
        let stale = run(&mut s, WorkCommand::Finish { run: first });
        assert_eq!(stale["reason"], BLOCKED);
        assert_eq!(denied(&mut s, release(&req)), "input_review_changed");
        run(&mut s, WorkCommand::Recover);
        assert_eq!(
            run(&mut s, WorkCommand::Finish { run: second })["reason"],
            BLOCKED
        );
        let meeting = user(&mut s, A, get);
        assert_eq!(meeting["ready"], 0);
        assert_eq!(meeting["reconciliation"], json!([]));
        assert!(run(&mut s, WorkCommand::Next).is_null());
        write(&mut s, A, release(&req));
        let fresh = claim(&mut s);
        stage(&mut s, &fresh);
        assert_eq!(
            run(&mut s, WorkCommand::Finish { run: fresh })["state"],
            "recorded"
        );
    });
}

#[test]
fn required_input_revoked_after_meeting_send_keeps_the_receipt_fence() {
    test_clock::at(NOW, || {
        let (mut s, link, _, req) = setup();
        let get = open(&mut s, &req);
        let id = claim(&mut s);
        run(&mut s, send(&id));
        stage(&mut s, &id);
        write(&mut s, A, json!({"action":"relation.revoke","id":link}));
        let receipt = run(&mut s, WorkCommand::Finish { run: id.clone() });
        assert_eq!(receipt["reason"], "meeting_receipt_check_required");
        let meeting = user(&mut s, A, get);
        assert_eq!(meeting["ready"], 0);
        assert_eq!(meeting["reconciliation"], json!([id]));
        assert_eq!(denied(&mut s, release(&req)), "input_review_changed");
        write(
            &mut s,
            A,
            json!({"action":"meeting.retry","meeting_id":meeting["meeting_id"],
            "meeting_revision":meeting["revision"],"run":id,"no_effect":true,
            "note":mint_random_hex(8).unwrap()}),
        );
        assert!(run(&mut s, WorkCommand::Next).is_null());
        write(&mut s, A, release(&req));
        assert_eq!(run(&mut s, WorkCommand::Next)["meeting"]["stage"], "ready");
    });
}
