use super::*;

fn wait(o: &mut Order) {
    o.version += 1;
    o.state = "WAITING".into();
    o.note = "What happens next?".into();
}

#[test]
fn v25_legacy_wait_distinguishes_child_work_from_user_questions() {
    use crate::store::work::secretary::overview;
    for (child, options, user) in [
        (true, None, false),
        (true, Some(json!([])), true),
        (true, Some(json!(["Yes", "No"])), true),
        (false, None, true),
    ] {
        let mut s = store();
        let ids = dispatch(&mut s, 1);
        let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
        if child {
            change(&mut s, |b| {
                create(b, Some(&ids[0]), "parallel");
            })
            .unwrap();
        }
        let mut b = board(&s.db);
        if child {
            b.orders[1].state = "RUNNING".into();
            b.orders[1].version += 1;
        }
        b.version += 1;
        wait(&mut b.orders[0]);
        if let Some(options) = options {
            b.orders[0]
                .attach_options(&json!({"options":options}))
                .unwrap();
        }
        // M71 saved an ID and an asked_ms for *every* wait note.
        b.orders[0].reconcile_question(false);
        let qid = b.orders[0].question_id.clone();
        let mut legacy = json!(b);
        legacy["orders"][0]["questions"][0]
            .as_object_mut()
            .unwrap()
            .remove("internal");
        let raw = legacy.to_string();
        s.db.execute(
            "UPDATE work_boards SET body=? WHERE project='delta'",
            [&raw],
        )
        .unwrap();
        for _ in 0..2 {
            recovery::recover_pending(&s.db).unwrap();
            let restored = board(&s.db);
            assert_eq!(restored.orders[0].question_id, qid);
            assert_eq!(restored.orders[0].reportable_question().is_some(), user);
            let cards = overview::current_cards(
                &s.db,
                &project,
                &restored,
                &std::collections::BTreeSet::from([ids[0].clone()]),
                &overview::people(&s.db).unwrap(),
            )
            .unwrap();
            assert_eq!(cards[&ids[0]]["actor"], if user { "user" } else { "team" });
            assert_eq!(
                cards[&ids[0]]["next"],
                if user { "answer" } else { "children" }
            );
        }
        assert_eq!(
            s.db.query_row(
                "SELECT body FROM work_boards WHERE project='delta'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            raw
        );
        assert_eq!(count(&s.db, "pending"), 0);
        if child {
            change(&mut s, |b| {
                let id = b.orders[1].id.clone();
                b.apply(
                    &project,
                    "8382",
                    &json!({"action":"submit","id":id,"evidence":"Implementation tested."}),
                )
                .unwrap();
            })
            .unwrap();
            let restored = board(&s.db);
            assert_eq!(
                restored.orders[0].state,
                if user { "WAITING" } else { "READY" }
            );
            assert_eq!(
                restored.orders[0].question_id,
                if user { qid } else { None }
            );
        }
        consume(&mut s, true).unwrap();
        assert!(reports(&s).is_empty());
    }
}

#[test]
fn v25_legacy_wait_keeps_the_original_unread_and_in_flight_receipt() {
    for ticks in 0..=2 {
        let mut s = store();
        let ids = dispatch(&mut s, 1);
        let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
        change(&mut s, |b| wait(&mut b.orders[0])).unwrap();
        let original = board(&s.db).orders[0].question_id.clone();
        for _ in 0..ticks {
            consume(&mut s, false).unwrap();
        }
        let before = reports(&s);
        change(&mut s, |b| {
            create(b, Some(&ids[0]), "parallel");
            b.orders[1].state = "RUNNING".into();
            b.orders[1].version += 1;
        })
        .unwrap();
        // Before the writer stored false, only the event distinguished a
        // plain question from a wait on a later, separately added child.
        s.db.execute("UPDATE work_boards SET body=json_remove(body,'$.orders[0].questions[0].internal') WHERE project='delta'", []).unwrap();
        for _ in 0..2 {
            recovery::recover_pending(&s.db).unwrap();
            assert!(board(&s.db).orders[0].reportable_question().is_some());
            assert_eq!(count(&s.db, ["pending", "visible", "acked"][ticks]), 1);
            assert_eq!(reports(&s), before);
        }
        change(&mut s, |b| {
            let id = b.orders[1].id.clone();
            b.apply(
                &project,
                "8382",
                &json!({"action":"submit","id":id,"evidence":"Verified"}),
            )
            .unwrap();
        })
        .unwrap();
        assert_eq!(board(&s.db).orders[0].question_id, original);
        for _ in 0..2 {
            consume(&mut s, false).unwrap();
        }
        let after = reports(&s);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0]["order_receipt"]["object"], json!(original));
        assert!(after[0]["seen_ms"].is_null());
        if !before.is_empty() {
            assert_eq!(before, after);
        }
    }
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

#[test]
fn v19_child_progress_cannot_take_a_user_decision_off_the_root() {
    for first in [true, false] {
        for action in ["submit", "wait"] {
            let mut s = store();
            let ids = dispatch(&mut s, 1);
            let project = Store::query_project(&s.db, "delta").unwrap().unwrap();
            change(&mut s, |b| {
                create(b, Some(&ids[0]), "parallel");
                for o in &mut b.orders {
                    o.state = "RUNNING".into();
                    o.version += 1;
                }
            })
            .unwrap();
            let child = |b: &mut Board| {
                let id = b.orders[1].id.clone();
                let request = if action == "wait" {
                    json!({"action":action,"id":id,"note":"Which format?"})
                } else {
                    json!({"action":action,"id":id,"evidence":"Implementation tested."})
                };
                b.apply(&project, "8382", &request).unwrap();
            };
            if first {
                change(&mut s, child).unwrap();
            }
            change(&mut s, |b| {
                b.apply(
                    &project,
                    "8381",
                    &json!({
                        "action":"wait","id":ids[0],"note":"Should we ship?",
                        "options":["Yes","No"],"recommended":2
                    }),
                )
                .unwrap();
            })
            .unwrap();
            consume(&mut s, false).unwrap();
            assert_eq!(reports(&s).len(), 1, "{first} {action}");
            let card = reports(&s).remove(0);
            let q = &card["order_receipt"];
            assert_eq!(q["options"]["recommended"], 2);
            if !first {
                change(&mut s, child).unwrap();
            }
            recovery::recover_pending(&s.db).unwrap();
            consume(&mut s, false).unwrap();
            let b = board(&s.db);
            let o = &b.orders[0];
            assert_eq!(o.state, "WAITING", "{first} {action}");
            assert!(!o.pending);
            assert_eq!(o.question_id.as_deref(), q["object"].as_str());
            use crate::store::work::secretary::overview;
            let cards = overview::current_cards(
                &s.db,
                &project,
                &b,
                &std::collections::BTreeSet::from([ids[0].clone()]),
                &overview::people(&s.db).unwrap(),
            )
            .unwrap();
            assert_eq!(cards[&ids[0]]["actor"], "user");
            assert_eq!(cards[&ids[0]]["next"], "answer");
            assert_eq!(reports(&s).len(), 1);
            let answer = json!({"action":"answer","request_id":"home-child-race",
                "version":b.version,"expected_instance":q["instance"],"id":ids[0],
                "question_id":q["object"],"choices":[2],"order_report":card["request_id"],
                "question_revision":q["revision"]});
            s.work_request("delta", "0", &answer).unwrap();
            let answered = board(&s.db);
            assert_eq!(answered.orders[0].state, "READY");
            assert_eq!(answered.orders[0].note, "No");
            assert!(answered.orders[0].question_id.is_none());
        }
    }
}
