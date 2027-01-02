use super::*;
mod private;

pub(super) fn details(s: &mut Store, t: &Value, a: &Value) -> Value {
    let mut req = dispatch_v2::tool(t, &json!({"assignment_ref":a["assignment_ref"]}));
    req["tool"] = json!("assignment_read");
    let tx = s.db.transaction().unwrap();
    let out = requests::v2::tool_inner(&tx, &req, s.capacity, t, true)
        .unwrap()
        .value;
    tx.commit().unwrap();
    out["assignment"].clone()
}

fn later(s: &mut Store, t: &Value) -> Value {
    let mut next = next(s, t);
    next["arrangement_format"] = json!(1);
    next
}

fn more(args: &Value, pin: &Value) -> Value {
    let mut addition = args.clone();
    let data = || mint_random_hex(10).unwrap();
    for i in addition["items"].as_array_mut().unwrap() {
        i["goal"] = json!(data());
    }
    addition["arrangement"] = json!({"continue_from":pin,
        "additions":[{"item":7,"required":false,"deliverable":data()},
            {"item":31,"required":true,"deliverable":data()}]});
    addition
}

fn complete(s: &mut Store, batch: &Value) {
    phase(s, "send", batch).unwrap();
    tool(s, batch, "manager_submit", &decision(batch)).unwrap();
    let pending = phase(s, "pending", &Value::Null).unwrap();
    for target in pending.as_array().unwrap() {
        assert_eq!(target["received"], true);
        phase(s, "finish", target).unwrap();
    }
}

#[test]
fn coordinated_continuation_preserves_original_checks_and_only_dispatches_new_slots() {
    let (mut s, t, args) = example();
    let (original, batch) = ready_pair(&mut s, &t, &args);
    complete(&mut s, &batch);
    assert_eq!(orders(&s), 2);
    let a = &original["items"][0];
    let t2 = later(&mut s, &t);
    let member = details(&mut s, &t2, &original["items"][1]);
    assert!(member.get("continue_from").is_none());
    let expected =
        json!({"assignment_ref":a["assignment_ref"],"revision":1,"arrangement_revision":1});
    let fresh = more(&args, &expected);
    assert!(register(&mut s, &t2, &fresh, true).is_err());
    let detail = details(&mut s, &t2, a);
    assert_eq!(detail["continue_from"], expected, "{detail}");
    let mut mixed = fresh.clone();
    for key in ["anchor_item", "purpose", "members"] {
        mixed["arrangement"][key] = args["arrangement"][key].clone();
    }
    assert!(register(&mut s, &t2, &mixed, true).is_err());
    for (key, v) in [
        ("extra", json!(1)),
        ("arrangement_revision", json!(0)),
        ("revision", json!(1.0)),
    ] {
        let mut bad = fresh.clone();
        bad["arrangement"]["continue_from"][key] = v;
        assert!(register(&mut s, &t2, &bad, true).is_err(), "{key}");
    }
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 2);
    let next = register(&mut s, &t2, &fresh, true).unwrap();
    assert_eq!(next["arrangement"]["arrangement_revision"], 2);
    assert_eq!(next["arrangement"]["assignment_ref"], a["assignment_ref"]);
    // This turn has consumed its slots. A new lookup cannot invite another
    // append, but the exact original call remains replayable below.
    let reread = details(&mut s, &t2, a);
    assert_eq!(reread["assignment_ref"], a["assignment_ref"]);
    assert!(reread.get("continue_from").is_none());
    assert_eq!(
        register(&mut s, &t2, &fresh, false).unwrap()["arrangement"],
        next["arrangement"]
    );
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 2);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM arrangement_members WHERE revision=2"
        ),
        4
    );
    assert_eq!(count(&s,"SELECT count(*) FROM arrangement_revisions a JOIN arrangement_revisions b ON b.anchor_id=a.anchor_id AND b.revision=2 WHERE a.revision=1 AND a.purpose=b.purpose AND a.joint_checks=b.joint_checks AND a.deadline_ms IS b.deadline_ms"),1);
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_call_items"), 4);
    assert!(advance(&mut s));
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    assert_eq!(pending.as_array().unwrap().len(), 2);
    let pair = phase(&mut s, "inspect", &pending[0]).unwrap()["ticket"].clone();
    assert_eq!(pair["tickets"].as_array().unwrap().len(), 2);
    for ticket in pair["tickets"].as_array().unwrap() {
        assert!(next["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["operation_id"] == ticket["operation_id"]));
    }
    assert_eq!(orders(&s), 2);
    complete(&mut s, &pair);
    assert_eq!(orders(&s), 4);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
        ),
        4
    );
    verify(&s);
}

#[test]
fn coordinated_continuation_will_not_enroll_a_private_revision_or_a_revoked_anchor() {
    for revoke in [false, true] {
        let (mut s, t, args) = example();
        let (original, batch) = ready_pair(&mut s, &t, &args);
        complete(&mut s, &batch);
        let a = &original["items"][0];
        let t2 = later(&mut s, &t);
        let pin = details(&mut s, &t2, a)["continue_from"].clone();
        assert_eq!(pin["arrangement_revision"], 1);
        let fresh = more(&args, &pin);
        if revoke {
            scope::access(&mut s, "delta", false);
        } else {
            let members=original["items"].as_array().unwrap().iter().map(|o|
                json!({"assignment_ref":o["assignment_ref"],"operation_id":o["operation_id"],
                    "revision":o["revision"],"required":true,"deliverable":mint_random_hex(8).unwrap()})).collect::<Vec<_>>();
            let local = json!({"action":"personal.arrangement.save","assignment_ref":a["assignment_ref"],
                "operation_id":a["operation_id"],"revision":1,"expected_revision":1,
                "request_id":mint_random_hex(8).unwrap(),"purpose":mint_random_hex(8).unwrap(),"members":members});
            let tx = s.db.transaction().unwrap();
            crate::store::work::assignment::arrangement(
                &tx,
                t["to"]["identity"].as_str().unwrap(),
                &local,
                true,
            )
            .unwrap();
            tx.commit().unwrap();
            assert!(details(&mut s, &t2, a)["continue_from"].is_null());
        }
        assert!(register(&mut s, &t2, &fresh, true).is_err());
        assert_eq!(orders(&s), 2);
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 2);
        assert_eq!(
            count(&s, "SELECT count(*) FROM arrangement_revisions"),
            if revoke { 1 } else { 2 }
        );
        verify(&s);
    }
}

#[test]
fn coordinated_continuation_replay_rechecks_only_the_old_anchor_lost_access() {
    let (mut s, t, args) = example();
    let (original, batch) = ready_pair(&mut s, &t, &args);
    complete(&mut s, &batch);
    let t2 = later(&mut s, &t);
    let a = &original["items"][0];
    let pin = details(&mut s, &t2, a)["continue_from"].clone();
    let mut fresh = more(&args, &pin);
    // The new request contains only omega. Its own receipt stays visible.
    fresh["items"].as_array_mut().unwrap().remove(0);
    fresh["arrangement"]["additions"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let saved = register(&mut s, &t2, &fresh, true).unwrap();
    assert_eq!(saved["arrangement"]["assignment_ref"], a["assignment_ref"]);
    let who = field(&t2["to"], "identity").unwrap();
    crate::store::work::assignment::check_evidence(&s.db, who, &saved).unwrap();
    assert_eq!(
        register(&mut s, &t2, &fresh, false).unwrap()["arrangement"],
        saved["arrangement"]
    );
    scope::access(&mut s, "delta", false);
    let only_new = json!({"items":saved["items"]});
    crate::store::work::assignment::check_evidence(&s.db, who, &only_new).unwrap();
    assert_eq!(
        crate::store::work::assignment::check_evidence(&s.db, who, &saved)
            .unwrap_err()
            .code(),
        "assignment_not_found"
    );
    let before = s.db.total_changes();
    assert_eq!(
        register(&mut s, &t2, &fresh, true).unwrap_err().code(),
        "assignment_not_found"
    );
    assert_eq!(s.db.total_changes(), before);
    assert_eq!(orders(&s), 2);
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 3);
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 2);
    verify(&s);
}

#[test]
fn coordinated_continuation_rechecks_standalone_membership_at_registration() {
    let (mut s, t, mut args) = example();
    args.as_object_mut().unwrap().remove("arrangement");
    let first = register(&mut s, &t, &args, true).unwrap();
    assert!(advance(&mut s));
    for entry in phase(&mut s, "pending", &Value::Null)
        .unwrap()
        .as_array()
        .unwrap()
    {
        let single = phase(&mut s, "inspect", entry).unwrap()["ticket"].clone();
        phase(&mut s, "send", &single).unwrap();
        tool(&mut s, &single, "manager_submit", &submit(&single)).unwrap();
        phase(&mut s, "finish", &single).unwrap();
    }
    let t2 = later(&mut s, &t);
    let (a, b) = (&first["items"][0], &first["items"][1]);
    let pin = details(&mut s, &t2, b)["continue_from"].clone();
    assert_eq!(pin["arrangement_revision"], 0);
    let members = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            json!({"assignment_ref":o["assignment_ref"],"operation_id":o["operation_id"],
            "revision":o["revision"],"required":true,"deliverable":mint_random_hex(8).unwrap()})
        })
        .collect::<Vec<_>>();
    let local = json!({"action":"personal.arrangement.save","assignment_ref":a["assignment_ref"],
        "operation_id":a["operation_id"],"revision":1,"expected_revision":0,
        "request_id":mint_random_hex(8).unwrap(),"purpose":mint_random_hex(8).unwrap(),"members":members});
    let tx = s.db.transaction().unwrap();
    crate::store::work::assignment::arrangement(
        &tx,
        t["to"]["identity"].as_str().unwrap(),
        &local,
        true,
    )
    .unwrap();
    tx.commit().unwrap();
    let mut fresh = more(&args, &pin);
    fresh["arrangement"]["start"] = json!({"purpose":mint_random_hex(9).unwrap(),
        "original_deliverable":mint_random_hex(10).unwrap()});
    assert!(register(&mut s, &t2, &fresh, true).is_err());
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 1);
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 2);
    assert_eq!(orders(&s), 2);
}

#[test]
fn coordinated_continuation_requires_issued_standalone_and_its_original_terms() {
    let (mut s, t, args) = example();
    let solo = json!({"items":[args["items"][0]]});
    let first = register(&mut s, &t, &solo, true).unwrap();
    let original = &first["items"][0];
    let t2 = later(&mut s, &t);
    assert!(details(&mut s, &t2, original)["continue_from"].is_null());
    assert!(advance(&mut s));
    let single = ticket(&mut s);
    tool(&mut s, &single, "manager_submit", &submit(&single)).unwrap();
    phase(&mut s, "finish", &single).unwrap();
    let t3 = later(&mut s, &t2);
    let info = details(&mut s, &t3, original);
    assert_eq!(info["continue_from"]["arrangement_revision"], 0, "{info}");
    let mut fresh = more(&args, &info["continue_from"]);
    assert!(register(&mut s, &t3, &fresh, true).is_err());
    fresh["arrangement"]["start"] = json!({"purpose":mint_random_hex(9).unwrap(),
        "original_deliverable":mint_random_hex(10).unwrap()});
    let updated = register(&mut s, &t3, &fresh, true).unwrap();
    assert_eq!(updated["arrangement"]["arrangement_revision"], 1);
    assert_eq!(
        updated["arrangement"]["assignment_ref"],
        original["assignment_ref"]
    );
    assert_eq!(orders(&s), 1);
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_members"), 3);
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 3);
    for revision in [1, 2] {
        assert!(advance(&mut s));
        let pending = phase(&mut s, "pending", &Value::Null).unwrap();
        assert_eq!(pending.as_array().unwrap().len(), 2);
        let batch = phase(&mut s, "inspect", &pending[0]).unwrap()["ticket"].clone();
        complete(&mut s, &batch);
        assert_eq!(orders(&s), 1 + 2 * revision);
        if revision == 1 {
            let t4 = later(&mut s, &t3);
            let pin = details(&mut s, &t4, original)["continue_from"].clone();
            assert_eq!(pin["arrangement_revision"], 1);
            let added = register(&mut s, &t4, &more(&args, &pin), true).unwrap();
            assert_eq!(added["arrangement"]["arrangement_revision"], 2);
        }
    }
    verify(&s);
}

#[test]
fn coordinated_continuation_rechecks_every_member_without_breaking_the_anchor_read() {
    for change in [
        "revoke",
        "leader",
        "withdraw",
        "member_revision",
        "anchor_revision",
        "unknown",
    ] {
        let (mut s, t, args) = example();
        let (first, batch) = ready_pair(&mut s, &t, &args);
        let anchor = &first["items"][0];
        let other = &first["items"][1];
        if change == "revoke" {
            complete(&mut s, &batch);
        }
        let t2 = later(&mut s, &t);
        let pin = details(&mut s, &t2, anchor)["continue_from"].clone();
        assert_eq!(pin["arrangement_revision"], 1, "{change}");
        assert_eq!(count(&s, "SELECT count(*) FROM dispatch_sources"), 1);
        match change {
            "revoke" => scope::access(&mut s, "omega", false),
            "leader" => {
                s.db.execute("UPDATE work_boards SET body=json_set(body,'$.appointments.8381',?) WHERE project='omega'",
                    [mint_random_hex(12).unwrap()]).unwrap();
            }
            "unknown" => {
                phase(&mut s, "send", &batch).unwrap();
                let sent = batch["tickets"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|ticket| ticket["assignment_ref"] == other["assignment_ref"])
                    .unwrap();
                phase(&mut s, "finish", sent).unwrap();
                assert_eq!(
                    count(
                        &s,
                        "SELECT count(*) FROM dispatch_attempts WHERE state='unknown'"
                    ),
                    1
                );
            }
            _ => {
                let changed = if change == "anchor_revision" {
                    anchor
                } else {
                    other
                };
                let updated = edit(&mut s, &t2, changed, change == "withdraw").unwrap();
                assert_eq!(updated["revision"], 2);
            }
        }
        // The pin was genuine at lookup. Mutating with it must now fail
        // even when the new request would only add a delta item.
        let mut fresh = more(&args, &pin);
        fresh["items"].as_array_mut().unwrap().truncate(1);
        fresh["arrangement"]["additions"]
            .as_array_mut()
            .unwrap()
            .truncate(1);
        assert!(register(&mut s, &t2, &fresh, true).is_err(), "{change}");
        let t3 = later(&mut s, &t2);
        let read = details(&mut s, &t3, anchor);
        assert_eq!(read["assignment_ref"], anchor["assignment_ref"], "{change}");
        assert!(read.get("continue_from").is_none(), "{change}: {read}");
        assert!(!read
            .to_string()
            .contains(other["assignment_ref"].as_str().unwrap()));
        assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 1);
        assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 2);
        assert_eq!(orders(&s), if change == "revoke" { 2 } else { 0 });
        verify(&s);
    }
}

#[test]
fn coordinated_continuation_only_offers_when_another_member_will_fit() {
    let (mut s, t, mut args) = example();
    for n in 100..113 {
        let mut row = args["items"][0].clone();
        row["item"] = json!(n);
        row["goal"] = json!(mint_random_hex(9).unwrap());
        args["items"].as_array_mut().unwrap().push(row);
        args["arrangement"]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({"item":n,"required":true,"deliverable":mint_random_hex(8).unwrap()}));
    }
    let first = register(&mut s, &t, &args, true).unwrap();
    let anchor = &first["items"][0];
    let t2 = later(&mut s, &t);
    let pin = details(&mut s, &t2, anchor)["continue_from"].clone();
    assert_eq!(pin["arrangement_revision"], 1);
    args["items"].as_array_mut().unwrap().truncate(2);
    let mut fresh = more(&args, &pin);
    assert_eq!(
        register(&mut s, &t2, &fresh, true).unwrap_err().code(),
        "invalid_arrangement"
    );
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 15);
    fresh["items"].as_array_mut().unwrap().truncate(1);
    fresh["arrangement"]["additions"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    let last = register(&mut s, &t2, &fresh, true).unwrap();
    assert_eq!(last["arrangement"]["arrangement_revision"], 2);
    let t3 = later(&mut s, &t2);
    let read = details(&mut s, &t3, anchor);
    assert_eq!(read["assignment_ref"], anchor["assignment_ref"]);
    assert!(read.get("continue_from").is_none());
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM arrangement_members WHERE revision=2"
        ),
        16
    );
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 16);
    assert_eq!(orders(&s), 0);
    verify(&s);
}

#[test]
fn coordinated_continuation_keeps_two_outstanding_consultations_separate() {
    let (mut s, t, args) = example();
    let (original, first) = ready_pair(&mut s, &t, &args);
    phase(&mut s, "send", &first).unwrap();
    let t2 = later(&mut s, &t);
    let pin = details(&mut s, &t2, &original["items"][0])["continue_from"].clone();
    let next = register(&mut s, &t2, &more(&args, &pin), true).unwrap();
    assert!(advance(&mut s));
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    let start = pending
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["operation_id"] == next["items"][0]["operation_id"])
        .unwrap();
    let second = phase(&mut s, "inspect", start).unwrap()["ticket"].clone();
    assert_eq!(second["tickets"].as_array().unwrap().len(), 2);
    for ticket in second["tickets"].as_array().unwrap() {
        assert!(next["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["operation_id"] == ticket["operation_id"]));
    }
    complete(&mut s, &second);
    assert_eq!(orders(&s), 2);
    tool(&mut s, &first, "manager_submit", &decision(&first)).unwrap();
    for member in first["tickets"].as_array().unwrap() {
        phase(&mut s, "finish", member).unwrap();
    }
    assert_eq!(orders(&s), 4);
    verify(&s);
}
