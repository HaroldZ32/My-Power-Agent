use super::*;

#[test]
fn required_input_meeting_rejects_another_root_and_leaves_it_independent() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, goal) = setup();
        open(&mut s, &goal);
        let run_id = claim(&mut s);
        let other = write(&mut s, A, op());
        let mut spec = json!({"action":"meeting.preview","expected_instance":goal["expected_instance"],
            "goal":goal["order_id"],"kind":"technical","topic":mint_random_hex(8).unwrap(),
            "question":mint_random_hex(8).unwrap(),"impact":mint_random_hex(8).unwrap()});
        let preview = user(&mut s, A, spec.clone());
        spec["affected"] = json!([other["id"]]);
        assert_eq!(
            s.work_request(A, "0", &spec).unwrap_err().code(),
            "invalid_meeting_target"
        );
        spec["action"] = json!("meeting.open");
        spec["preview"] = preview["preview"].clone();
        assert_eq!(denied(&mut s, spec), "invalid_meeting_target");

        let req = adopt(&mut s, &link, &doc, 1);
        user(&mut s, A, req.clone());
        assert_eq!(status(&mut s, &req)["state"], "active");
        write(&mut s, A, release(&req));
        assert_eq!(status(&mut s, &req)["state"], "unbound");
        assert_eq!(run(&mut s, WorkCommand::Active { run: run_id }), true);
    });
}

// Only direct children can currently be added to a goal by meeting.open.
// Model a stored second root explicitly to exercise the reader's full scope.
fn add_stored_target(s: &mut Store, get: &Value, order: &str) {
    let uid = field(get, "expected_instance").unwrap();
    let meeting = field(get, "meeting_id").unwrap();
    let (_, mut b) = active(&s.db, uid).unwrap();
    let index = b.index(order).unwrap();
    let o = &mut b.orders[index];
    o.meeting_waits.insert(meeting.into());
    o.version += 1;
    let target = meetings::requirement(o);
    assert_eq!(
        s.db.execute(
            "UPDATE requirement_meetings SET body=json_set(body,'$.targets.'||?3,json(?4))
             WHERE uid=?1 AND id=?2",
            params![uid, meeting, order, target.to_string()],
        )
        .unwrap(),
        1
    );
    b.version += 1;
    b.save(&s.db, A).unwrap();
}

#[test]
fn required_input_stored_meeting_target_waits_for_calls_and_reconciliation() {
    test_clock::at(NOW, || {
        let (mut s, link, doc, goal) = setup();
        let get = open(&mut s, &goal);
        let other = write(&mut s, A, op());
        add_stored_target(&mut s, &get, field(&other, "id").unwrap());
        let req = adopt(&mut s, &link, &doc, 1);
        user(&mut s, A, req.clone());
        let id = claim(&mut s);
        let replace = adopt(&mut s, &link, &doc, 1);
        assert_eq!(denied(&mut s, replace), "input_review_changed");
        assert_eq!(denied(&mut s, release(&req)), "input_review_changed");

        run(&mut s, send(&id));
        stage(&mut s, &id);
        write(
            &mut s,
            A,
            json!({"action":"relation.adoption.cancel","id":req["id"]}),
        );
        assert_eq!(status(&mut s, &goal)["state"], "active");
        assert_eq!(status(&mut s, &req)["state"], "requires_review");
        let receipt = run(&mut s, WorkCommand::Finish { run: id.clone() });
        assert_eq!(receipt["reason"], "meeting_receipt_check_required");
        let meeting = user(&mut s, A, get);
        assert_eq!(meeting["reconciliation"], json!([id]));
        let replace = adopt(&mut s, &link, &doc, 1);
        assert_eq!(denied(&mut s, replace), "input_review_changed");
        assert_eq!(denied(&mut s, release(&req)), "input_review_changed");

        write(
            &mut s,
            A,
            json!({"action":"meeting.retry","meeting_id":meeting["meeting_id"],
            "meeting_revision":meeting["revision"],"run":id,"no_effect":true,
            "note":mint_random_hex(8).unwrap()}),
        );
        write(&mut s, A, release(&req));
        assert_eq!(run(&mut s, WorkCommand::Next)["meeting"]["stage"], "ready");
    });
}
