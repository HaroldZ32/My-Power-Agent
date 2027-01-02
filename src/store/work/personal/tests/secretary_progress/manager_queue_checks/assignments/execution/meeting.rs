//! Real assignment, meeting and local receipt protocols with opaque payloads.
use super::*;

fn opened(kind: &str) -> (Store, Value, Value) {
    let (mut s, rec, root) = issued();
    // Free the secretary seat for the summary.
    let turn = &list(&s.db, &json!({})).unwrap()["items"][0];
    finish(
        &s.db,
        &json!({"action":"personal.finish","request_id":turn["request_id"],
        "answer":opaque()}),
    )
    .unwrap();
    let receipt = complete(
        &mut s,
        &root,
        json!({"action":"meeting.open","kind":kind,
        "topic":opaque(),"question":opaque(),"impact":opaque()}),
    );
    assert_eq!(receipt["state"], "READY");
    assert!(view(&mut s, &rec).get("local_status").is_none());
    (s, rec, root)
}

fn check(s: &mut Store, rec: &Value, phase: &str) -> Value {
    let status = current(s);
    assert_eq!(status["phase"], phase, "{status}");
    let detail = matters::detail(s, rec).unwrap();
    assert_eq!(detail["execution"], status);
    assert_eq!(detail["state"], phase);
    if phase == "meeting" {
        assert_eq!(status.as_object().unwrap().len(), 3);
        assert_eq!(detail["lane"], "active");
        assert_eq!(detail["handler"], "team");
    }
    status
}

fn claim(s: &mut Store, stage: &str) -> Value {
    let job = s.next_work(None).unwrap().value;
    assert_eq!(job["meeting"]["stage"], stage, "{job}");
    job
}

fn review(s: &mut Store, rec: &Value, participants: usize) -> Value {
    for stage in ["ready", "opinion"] {
        check(s, rec, "meeting");
        let jobs = (0..participants)
            .map(|_| claim(s, stage))
            .collect::<Vec<_>>();
        assert!(s.next_work(None).unwrap().value.is_null());
        for job in jobs {
            check(s, rec, "meeting");
            let result = if stage == "ready" {
                json!({"action":"ready"})
            } else {
                json!({"action":"opinion","position":opaque(),"basis":opaque()})
            };
            assert_eq!(complete(s, &job, result)["state"], "recorded");
        }
    }
    let summary = claim(s, "summary");
    assert_eq!(summary["meeting"]["role"], "secretary");
    check(s, rec, "meeting");
    let reply = json!({"action":"summary","summary":opaque(),
        "sources":[summary["meeting"]["opinions"][0]["seq"]]});
    assert_eq!(complete(s, &summary, reply)["state"], "recorded");
    let reviewer = claim(s, "review");
    check(s, rec, "meeting");
    reviewer
}

fn conclusion(job: &Value) -> Value {
    json!({"action":"conclude","kind":"technical","conclusion":opaque(),
        "conditions":opaque(),"basis":opaque(),"sources":[job["meeting"]["opinions"][0]["seq"]]})
}

#[test]
fn assignment_meeting_tracks_cells_stop_retry_and_return_to_the_same_goal() {
    let (mut s, rec, root) = opened("coordination");
    let job = review(&mut s, &rec, 3);
    assert_eq!(job["meeting"]["role"], "manager");
    let mut reply = conclusion(&job);
    reply["unresolved"] = json!(opaque());
    complete(&mut s, &job, reply);
    let blocked = check(&mut s, &rec, "blocked");
    assert_eq!(
        blocked["meeting"],
        json!({"stage":"review","reason":"owner_review_needed"})
    );
    assert!(s.next_work(None).unwrap().value.is_null());

    // Reopen a persisted failure without depending on a particular parser
    // continuing to reject a review in future releases.
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    let id = field(&job["meeting"], "meeting_id").unwrap();
    assert_eq!(
        s.db.execute(
            "UPDATE requirement_meetings SET body=json_set(body,'$.stopped','invalid_meeting_text')
        WHERE uid=? AND id=? AND body->>'stopped'='owner_review_needed'",
            params![uid, id]
        )
        .unwrap(),
        1
    );
    assert_eq!(
        check(&mut s, &rec, "blocked")["meeting"],
        json!({"stage":"review","reason":"invalid_meeting_text"})
    );
    let card = s
        .work_request(
            "delta",
            "0",
            &json!({"action":"meeting.get",
        "expected_instance":uid,"meeting_id":id}),
        )
        .unwrap()
        .value;
    s.work_request(
        "delta",
        "0",
        &json!({"action":"meeting.retry","expected_instance":uid,
        "meeting_id":id,"meeting_revision":card["revision"],"request_id":opaque()}),
    )
    .unwrap();
    check(&mut s, &rec, "meeting");
    let retry = claim(&mut s, "review");
    assert_eq!(retry["meeting"]["meeting_id"], id);
    assert_eq!(
        complete(&mut s, &retry, conclusion(&retry))["phase"],
        "CLOSED"
    );
    check(&mut s, &rec, "queued");
    assert_eq!(
        s.next_work(None).unwrap().value["order_id"],
        root["order_id"]
    );
    verify(&s);
}

#[test]
fn assignment_meeting_requires_the_current_roster_and_runtime() {
    let (mut s, rec, _) = opened("coordination");
    let status = check(&mut s, &rec, "meeting");
    let policy: String =
        s.db.query_row(
            "SELECT policy FROM secretary_service WHERE slot=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    s.db.execute(
        "UPDATE secretary_service SET policy=json_remove(policy,'$.manager') WHERE slot=1",
        [],
    )
    .unwrap();
    assert_eq!(current(&s)["phase"], "blocked");
    s.db.execute(
        "UPDATE secretary_service SET policy=? WHERE slot=1",
        [policy],
    )
    .unwrap();
    assert_eq!(check(&mut s, &rec, "meeting"), status);

    // The meeting still exists, but its first participant no longer has
    // the appointment frozen at opening.
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    assert_eq!(s.db.execute(
        "UPDATE requirement_meetings SET body=json_set(body,'$.cells[0].appointment',?) WHERE uid=?",
        params![opaque(), uid]
    ).unwrap(), 1);
    assert!(check(&mut s, &rec, "blocked").get("meeting").is_none());
}

#[test]
fn assignment_meeting_preserves_independent_fences_and_actual_user_decisions() {
    let (mut s, rec, _) = opened("technical");
    let uid = knowledge::uid(&s.db, "delta").unwrap();
    s.db.execute(
        "INSERT INTO project_pauses VALUES(?,'0',?,?)",
        params![uid, opaque(), now_ms()],
    )
    .unwrap();
    assert!(check(&mut s, &rec, "blocked").get("meeting").is_none());
    s.db.execute("DELETE FROM project_pauses WHERE uid=?", [&uid])
        .unwrap();
    let job = review(&mut s, &rec, 2);
    assert_eq!(job["meeting"]["role"], "leader");
    let reply = json!({"action":"ask","question":opaque(),"impact":opaque(),"options":[opaque(),opaque()],
        "sources":[job["meeting"]["opinions"][0]["seq"]]});
    assert_eq!(complete(&mut s, &job, reply)["phase"], "WAITING_USER");
    check(&mut s, &rec, "decision");
    assert_eq!(matters::detail(&mut s, &rec).unwrap()["lane"], "decision");
}
