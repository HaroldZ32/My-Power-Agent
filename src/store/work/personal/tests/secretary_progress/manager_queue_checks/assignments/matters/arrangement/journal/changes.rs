//! Compare public projections on a disposable store. Opaque structured
//! requests exercise no conversation or model.
use super::*;

fn revision(request: &Value, expected: i64) -> Value {
    let mut next = request.clone();
    next["request_id"] = json!(mint_random_hex(16).unwrap());
    next["expected_revision"] = json!(expected);
    next
}

#[test]
fn arrangement_changes_compare_the_requested_pair_by_reference_not_order() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 2, false);
    let first = save(&a, &b, 0);
    assert!(invoke(&mut s, &first, true)
        .unwrap()
        .get("changes")
        .is_none());
    let mut second = revision(&first, 1);
    second["members"].as_array_mut().unwrap().reverse();
    second["joint_checks"][0]["inputs"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let same = invoke(&mut s, &second, true).unwrap();
    assert_eq!(
        same["changes"],
        json!({
            "state":"compared","previous_revision":1,"before":{},
            "added":[],"edited":[],"removed":[],"added_checks":[],"removed_checks":[]
        })
    );
    let mut third = revision(&second, 2);
    third["deadline_ms"] = json!(now_ms() + 60_000);
    third["purpose"] = json!(mint_random_hex(16).unwrap());
    third["members"][0]["required"] = json!(true);
    third["members"][0]["deliverable"] = json!(mint_random_hex(16).unwrap());
    third["joint_checks"][0]["verifier_ref"] = a["assignment_ref"].clone();
    let changed = invoke(&mut s, &third, true).unwrap();
    assert_eq!(
        changed["changes"],
        json!({
            "state":"compared","previous_revision":2,
            "before":{"purpose":second["purpose"], "deadline_ms":null},
            "edited":[{"assignment_ref":b["assignment_ref"],"before":{
                "required":false,"deliverable":second["members"][0]["deliverable"]}}],
            "added":[],"removed":[],"added_checks":third["joint_checks"],
            "removed_checks":second["joint_checks"]
        })
    );
    let mut lookup = get(&a);
    lookup["arrangement_revision"] = json!(2);
    let before = s.db.total_changes();
    for request in [lookup, second] {
        let historical = invoke(&mut s, &request, false).unwrap();
        assert_eq!(historical["latest_revision"], 3);
        assert_eq!(historical["changes"], same["changes"]);
    }
    assert_eq!(s.db.total_changes(), before);
    assert_eq!(orders(&s), 0);
}

#[test]
fn arrangement_changes_hide_the_complete_comparison_when_an_old_project_loses_access() {
    let (mut s, a, b) = cross_turn_pair();
    let turn: String =
        s.db.query_row(
            "SELECT origin_turn FROM assignments WHERE id=?",
            [b["assignment_ref"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    let t = crate::store::work::personal::receipt(&s.db, &turn).unwrap();
    let c = create(&mut s, &t, 2, false);
    let mut first = save(&a, &b, 0);
    first["deadline_ms"] = json!(now_ms() + 60_000);
    first["members"][1]["required"] = json!(true);
    invoke(&mut s, &first, true).unwrap();
    let second = save(&a, &c, 1);
    let mut result = invoke(&mut s, &second, true).unwrap();
    let diff = &result["changes"];
    assert_eq!(diff["added"], json!([c["assignment_ref"]]));
    assert_eq!(diff["removed"][0]["assignment_ref"], b["assignment_ref"]);
    assert_eq!(diff["removed"][0]["position"], 2);
    assert_eq!(diff["removed"][0]["project"], "epsilon");
    assert_eq!(diff["removed"][0]["required"], true);
    assert_eq!(diff["removed"][0]["state"], "registered");
    assert_eq!(diff["before"]["deadline_ms"], first["deadline_ms"]);
    assert_eq!(diff["removed_checks"], first["joint_checks"]);
    s.db.execute(
        "UPDATE secretary_service SET policy=json_remove(policy,'$.roots.epsilon'),
        bindings=json_remove(bindings,'$.instances.epsilon') WHERE slot=1",
        [],
    )
    .unwrap();
    result["changes"] = json!({"state":"restricted","previous_revision":1});
    let before = s.db.total_changes();
    for request in [get(&a), second] {
        assert_eq!(invoke(&mut s, &request, false).unwrap(), result);
    }
    let mut req = get(&a);
    req["action"] = json!("personal.matter");
    req["include_arrangement"] = json!(true);
    assert_eq!(s.secretary(&req).unwrap().value["arrangement"], result);
    assert_eq!(s.db.total_changes(), before);
}

#[test]
fn arrangement_changes_withdrawal_never_downgrades_a_required_item() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 2, false);
    let c = create(&mut s, &t, 3, false);
    let mut first = save(&a, &b, 0);
    first["members"][1]["required"] = json!(true);
    invoke(&mut s, &first, true).unwrap();
    let later = next(&mut s, &t);
    edit(&mut s, &later, &b, true).unwrap();
    restricted(&mut s, &a, 1);
    for request in [save(&a, &b, 1), save(&a, &c, 1)] {
        rejected(&mut s, &request, true, "arrangement_unavailable");
    }
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 1);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM arrangement_members WHERE required=1"
        ),
        2
    );
    assert_eq!(orders(&s), 0);
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn arrangement_changes_keep_the_real_root_or_the_unresolved_effect_on_removal() {
    for issued in [true, false] {
        let (mut s, t) = lab(true, false);
        let b = create(&mut s, &t, 1, false);
        assert!(advance(&mut s));
        let job = ticket(&mut s);
        let later = next(&mut s, &t);
        if issued {
            tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
        }
        phase(&mut s, "finish", &job).unwrap();
        advance(&mut s);
        let a = create(&mut s, &later, 1, false);
        let c = create(&mut s, &later, 2, false);
        let original = detail(&mut s, &b).unwrap();
        let first = save(&a, &b, 0);
        let saved = invoke(&mut s, &first, true).unwrap();
        let kept = revision(&first, 1);
        let continued = invoke(&mut s, &kept, true).unwrap();
        assert_eq!(continued["members"][1], saved["members"][1]);
        let last = save(&a, &c, 2);
        let result = invoke(&mut s, &last, true).unwrap();
        let removed = &result["changes"]["removed"][0];
        assert_eq!(removed["assignment_ref"], b["assignment_ref"]);
        assert_eq!(removed["state"], original["state"]);
        assert_eq!(removed["needs_reconciliation"], !issued);
        assert_eq!(
            removed["order_version"],
            original["target"]["order_version"]
        );
        assert_eq!(removed["order_version"].is_u64(), issued);
        assert!(removed.get("target").is_none() && removed.get("operation_id").is_none());
        assert_eq!(detail(&mut s, &b).unwrap(), original);
        if issued {
            assert_eq!(s.db.execute("UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.operation_id',?) WHERE action='root'",
                [mint_random_hex(16).unwrap()]).unwrap(),1);
            for request in [last, get(&a)] {
                let fresh = invoke(&mut s, &request, false).unwrap();
                let item = &fresh["changes"]["removed"][0];
                assert_eq!(item["state"], "unverified");
                assert!(item.get("order_version").is_none());
            }
        }
        assert_eq!(orders(&s), i64::from(issued));
        assert_eq!(
            count(
                &s,
                "SELECT count(*) FROM dispatch_attempts WHERE action='manager'"
            ),
            1
        );
    }
}
