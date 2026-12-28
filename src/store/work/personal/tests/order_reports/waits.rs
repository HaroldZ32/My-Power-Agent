use super::*;

fn wait(o: &mut Order) {
    o.version += 1;
    o.state = "WAITING".into();
    o.note = "What happens next?".into();
}

#[test]
fn v16_implicit_wait_during_child_work_is_not_a_user_question_even_after_the_child_finishes() {
    let mut s = store();
    let ids = dispatch(&mut s, 1);
    change(&mut s, |b| {
        create(b, Some(&ids[0]), "implementation");
        wait(&mut b.orders[0]);
    })
    .unwrap();
    let b = board(&s.db);
    assert!(b.orders[0].open_question_summary().is_some());
    assert!(reports::result_ref(&b.orders[0]).is_none());
    change(&mut s, |b| {
        b.orders[1].state = "ACCEPTED".into();
        b.orders[1].version += 1;
    })
    .unwrap();
    recovery::recover_pending(&s.db).unwrap();
    assert_eq!(count(&s.db, "pending"), 0);
    consume(&mut s, true).unwrap();
    assert!(reports(&s).is_empty());
    change(&mut s, |b| {
        b.orders[0].state = "READY".into();
        b.orders[0].version += 1;
    })
    .unwrap();
    // A new wait with exactly the same wording and no internal prerequisite
    // must be delivered. The distinction is never a language heuristic.
    change(&mut s, |b| wait(&mut b.orders[0])).unwrap();
    consume(&mut s, true).unwrap();
    let first = reports(&s);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["order_receipt"]["question"], "What happens next?");
}

#[test]
fn v16_internal_work_locks_remain_internal_after_the_original_blocker_clears() {
    let mut s = store();
    dispatch(&mut s, 1);
    let b = board(&s.db);
    for reason in [
        "meeting",
        "staffing",
        "approval",
        "permission",
        "hold",
        "issue",
        "dependency",
        "verification",
        "snapshot",
        "integration",
        "stop",
    ] {
        let mut locked = b.clone();
        let root = &mut locked.orders[0];
        wait(root);
        match reason {
            "meeting" => {
                root.meeting_waits.insert("discussion".into());
            }
            "staffing" => {
                root.staffing_waits.insert("staff".into());
            }
            "approval" => root.approval = true,
            "permission" => {
                root.bound_to_policy = true;
                root.write_paths = vec!["private".into()];
                locked.dispatch.allowed = Some(vec!["public".into()]);
            }
            "hold" => root.hold = true,
            "issue" => root.issue_wait = true,
            "dependency" => root.depends_on.push("unfinished".into()),
            "verification" => root.verification_blocked = true,
            "snapshot" => root.snapshot_blockers.push("conflict".into()),
            "integration" => root.integration = Some(json!({"state":"queued"})),
            "stop" => locked.dispatch.project(false),
            _ => unreachable!(),
        }
        locked.reconcile_questions(&s.db, "delta").unwrap();
        let mut cleared = b.orders[0].clone();
        wait(&mut cleared);
        cleared.questions = locked.orders[0].questions.clone();
        cleared.question_id = locked.orders[0].question_id.clone();
        assert!(cleared.open_question_summary().is_some(), "{reason}");
        assert!(reports::result_ref(&cleared).is_none(), "{reason}");
    }
}

#[test]
fn v19_explicit_user_decision_is_distinct_from_the_parallel_child_wait() {
    let mut s = store();
    let ids = dispatch(&mut s, 1);
    change(&mut s, |b| {
        create(b, Some(&ids[0]), "parallel");
        wait(&mut b.orders[1]);
        wait(&mut b.orders[0]);
        b.orders[0]
            .attach_options(&json!({"options":["First","Second"],"recommended":2}))
            .unwrap();
    })
    .unwrap();
    for _ in 0..2 {
        consume(&mut s, true).unwrap();
    }
    let page = reports(&s);
    assert_eq!(page.len(), 1);
    let report = &page[0]["order_receipt"];
    assert_eq!(report["target"], ids[0]);
    assert_eq!(report["kind"], "root_question");
    assert_eq!(report["options"]["recommended"], 2);
}
