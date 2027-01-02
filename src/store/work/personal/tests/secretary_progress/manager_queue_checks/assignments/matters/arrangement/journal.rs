//! Local structured requests against a disposable, isolated database.
use super::*;
mod changes;

#[test]
fn arrangement_joint_readiness_is_scoped_to_a_live_local_read_and_never_gates_work() {
    let (mut s, t) = lab(true, true);
    let a = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    let later = next(&mut s, &t);
    tool(&mut s, &job, "manager_submit", &submit(&job)).unwrap();
    phase(&mut s, "finish", &job).unwrap();
    advance(&mut s);
    let b = create(&mut s, &later, 1, false);
    let mut request = save(&a, &b, 0);
    request["joint_checks"][0]["verifier_ref"] = a["assignment_ref"].clone();
    let recorded = invoke(&mut s, &request, true).unwrap();
    assert!(recorded.get("joint_readiness").is_none());
    let before = s.db.total_changes();
    assert_eq!(invoke(&mut s, &get(&a), false).unwrap(), recorded);
    let current = invoke(&mut s, &get(&a), true).unwrap();
    let probe = &current["joint_readiness"][0];
    assert_eq!(probe["state"], "gaps");
    assert!(probe["eligible_members"].is_null());
    assert_eq!(probe["inputs"][0]["assignment_ref"], b["assignment_ref"]);
    assert_eq!(probe["inputs"][0]["status"], "unverified");
    assert_eq!(
        probe["inputs"][1]["order_version"],
        recorded["members"][0]["order_version"]
    );
    assert_eq!(probe["inputs"][1]["status"], "candidate_unverified");
    assert_eq!(s.db.total_changes(), before);
    let mut separate = save(&a, &b, 1);
    separate["joint_checks"] = json!([]);
    invoke(&mut s, &separate, true).unwrap();
    let mut history = get(&a);
    history["arrangement_revision"] = json!(1);
    for req in [get(&a), history] {
        assert!(invoke(&mut s, &req, true)
            .unwrap()
            .get("joint_readiness")
            .is_none());
    }
    assert_eq!(orders(&s), 1);
    assert!(s.next_work(None).unwrap().value["order_id"].is_string());
    verify(&s);
}

fn get(a: &Value) -> Value {
    json!({"action":"personal.arrangement.get","assignment_ref":a["assignment_ref"],
        "operation_id":a["operation_id"],"revision":a["revision"]})
}

fn restricted(s: &mut Store, a: &Value, latest: i64) {
    let before = s.db.total_changes();
    let expected =
        json!({"state":"restricted","arrangement_revision":latest,"latest_revision":latest});
    assert_eq!(invoke(s, &get(a), false).unwrap(), expected);
    let mut req = get(a);
    req["action"] = json!("personal.matter");
    req["include_arrangement"] = json!(true);
    let mut view = s.secretary(&req).unwrap().value;
    assert_eq!(
        view.as_object_mut().unwrap().remove("arrangement"),
        Some(expected)
    );
    assert_eq!(view, detail(s, a).unwrap());
    assert_eq!(s.db.total_changes(), before);
}

fn save(a: &Value, b: &Value, expected: i64) -> Value {
    let mut req = get(a);
    req["action"] = json!("personal.arrangement.save");
    req["request_id"] = json!(mint_random_hex(16).unwrap());
    req["expected_revision"] = json!(expected);
    req["purpose"] = json!(mint_random_hex(16).unwrap());
    req["members"] = pair(a, b)["members"].clone();
    for item in req["members"].as_array_mut().unwrap() {
        item["deliverable"] = json!(mint_random_hex(16).unwrap());
    }
    req["joint_checks"] = json!([{"inputs":[b["assignment_ref"],a["assignment_ref"]],
        "verifier_ref":b["assignment_ref"]}]);
    req
}

fn invoke(s: &mut Store, req: &Value, enabled: bool) -> Result<Value> {
    let tx = s.db.transaction()?;
    let who = crate::store::work::personal::peer(&tx, &Value::Null)?;
    let value =
        crate::store::work::assignment::arrangement(&tx, &who.address.identity, req, enabled)?;
    tx.commit()?;
    Ok(value)
}

fn rejected(s: &mut Store, req: &Value, enabled: bool, code: &str) {
    let before = s.db.total_changes();
    assert_eq!(invoke(s, req, enabled).unwrap_err().code(), code);
    assert_eq!(s.db.total_changes(), before);
}

#[test]
fn arrangement_journal_replays_the_named_revision_and_never_dispatches() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let unrelated = create(&mut s, &t, 2, false);
    let b = create(&mut s, &t, 3, false);
    let original = detail(&mut s, &a).unwrap();
    let mut request = save(&a, &b, 0);
    request["deadline_ms"] = json!(now_ms() + 60_000);
    request["members"].as_array_mut().unwrap().reverse();
    rejected(&mut s, &get(&a), false, "arrangement_not_found");
    rejected(&mut s, &request, false, "arrangements_disabled");
    let before = s.db.total_changes();
    let mut first = invoke(&mut s, &request, true).unwrap();
    assert_eq!(s.db.total_changes(), before + 3);
    assert_eq!(first["state"], "proposed");
    assert_eq!(first["arrangement_revision"], 1);
    assert_eq!(first["latest_revision"], 1);
    assert_eq!(first["members"].as_array().unwrap().len(), 2);
    assert_eq!(first["members"][0]["assignment_ref"], b["assignment_ref"]);
    assert_eq!(first["members"][0]["required"], false);
    assert_eq!(
        first["members"][0]["deliverable"],
        request["members"][0]["deliverable"]
    );
    assert_eq!(first["members"][0]["owner_status"], "restricted");
    assert!(first["members"][0]["owner"].is_null());
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM arrangement_members WHERE owner_vacant=1"
        ),
        0
    );
    assert_eq!(first["joint_checks"], request["joint_checks"]);
    assert_eq!(first["deadline_ms"], request["deadline_ms"]);
    assert_eq!(first["purpose"], request["purpose"]);
    rejected(&mut s, &get(&unrelated), true, "arrangement_not_found");
    rejected(&mut s, &get(&b), true, "arrangement_not_found");
    assert_eq!(invoke(&mut s, &get(&a), false).unwrap(), first);
    assert_eq!(invoke(&mut s, &request, false).unwrap(), first);
    assert_eq!(s.db.total_changes(), before + 3);

    let mut changed = request.clone();
    changed["purpose"] = json!(mint_random_hex(16).unwrap());
    rejected(&mut s, &changed, true, "request_id_conflict");
    rejected(&mut s, &save(&a, &b, 0), true, "stale_arrangement");
    let mut second = save(&a, &unrelated, 1);
    second.as_object_mut().unwrap().remove("joint_checks");
    rejected(&mut s, &second, false, "arrangements_disabled");
    let latest = invoke(&mut s, &second, true).unwrap();
    assert_eq!(latest["arrangement_revision"], 2);
    assert_eq!(latest["latest_revision"], 2);
    assert_eq!(latest["joint_checks"], json!([]));
    assert!(latest["deadline_ms"].is_null());
    let before = s.db.total_changes();
    assert_eq!(invoke(&mut s, &get(&a), false).unwrap(), latest);
    let mut history = get(&a);
    history["arrangement_revision"] = json!(1);
    first["latest_revision"] = json!(2);
    assert_eq!(invoke(&mut s, &history, false).unwrap(), first);
    assert_eq!(invoke(&mut s, &request, true).unwrap(), first);
    assert_eq!(s.db.total_changes(), before);
    assert_eq!(detail(&mut s, &a).unwrap(), original);
    let mut detail_request = get(&a);
    detail_request["action"] = json!("personal.matter");
    detail_request["include_arrangement"] = json!(true);
    let mut enriched = s.secretary(&detail_request).unwrap().value;
    assert_eq!(
        enriched.as_object_mut().unwrap().remove("arrangement"),
        Some(latest)
    );
    assert_eq!(enriched, original);
    detail_request["include_arrangement"] = json!(1);
    assert_eq!(
        s.secretary(&detail_request).err().unwrap().code(),
        "invalid_arrangement"
    );
    assert_eq!(orders(&s), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_attempts"), 0);
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    verify(&s);
}

#[test]
fn arrangement_journal_checks_audience_every_source_and_each_owner_term() {
    let (mut s, a, b) = cross_turn_pair();
    let request = save(&a, &b, 0);
    let saved = invoke(&mut s, &request, true).unwrap();
    let first = &saved["members"][0];
    assert_eq!(first["owner_status"], "verified");
    assert_eq!(first["owner"], json!({"role":"leader","agent":"8381"}));
    assert_eq!(saved["members"][1]["owner_status"], "unassigned");
    assert!(saved["members"][1]["owner"].is_null());
    for req in [get(&a), request.clone()] {
        let tx = s.db.transaction().unwrap();
        let err = crate::store::work::assignment::arrangement(
            &tx,
            &mint_random_hex(12).unwrap(),
            &req,
            true,
        )
        .unwrap_err();
        assert_eq!(err.code(), "arrangement_unavailable");
    }
    assert_eq!(s.db.execute("UPDATE work_boards SET body=json_set(body,'$.appointments.8381',?) WHERE project='delta'",
        [mint_random_hex(12).unwrap()]).unwrap(),1);
    for req in [get(&a), request.clone()] {
        let member = &invoke(&mut s, &req, false).unwrap()["members"][0];
        assert_eq!(member["owner_status"], "stale");
        assert!(member["owner"].is_null());
    }
    s.db.execute(
        "UPDATE secretary_service SET policy=json_remove(policy,'$.roots.epsilon'),
        bindings=json_remove(bindings,'$.instances.epsilon') WHERE slot=1",
        [],
    )
    .unwrap();
    restricted(&mut s, &a, 1);
    for req in [get(&b), request, save(&a, &b, 1)] {
        rejected(&mut s, &req, true, "arrangement_unavailable");
    }
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 1);
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn arrangement_journal_never_binds_a_new_term_on_first_save_revision_or_replay() {
    let (mut s, a, b) = cross_turn_pair();
    let first = save(&a, &b, 0);
    // The same person starts a new term before the very first proposal.
    assert_eq!(
        s.db.execute(
            "UPDATE work_boards SET body=json_set(body,'$.appointments.8381',?) WHERE project='delta'",
            [mint_random_hex(12).unwrap()]
        ).unwrap(), 1
    );
    let check = |view: &Value| {
        let members = &view["members"];
        assert_eq!(members[0]["owner_status"], "stale");
        assert!(members[0]["owner"].is_null());
        assert_eq!(members[1]["owner_status"], "unassigned");
        assert!(members[1]["owner"].is_null());
    };
    check(&invoke(&mut s, &first, true).unwrap());
    // A different board member becomes leader before the next revision.
    assert_eq!(
        s.db.execute(
            "UPDATE work_boards SET body=json_set(body,'$.leader','8382') WHERE project='delta'",
            []
        )
        .unwrap(),
        1
    );
    let second = save(&a, &b, 1);
    check(&invoke(&mut s, &second, true).unwrap());
    let before = s.db.total_changes();
    for req in [get(&a), first, second] {
        check(&invoke(&mut s, &req, false).unwrap());
    }
    assert_eq!(s.db.total_changes(), before);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM arrangement_members WHERE owner IS NOT NULL"
        ),
        0
    );
    // Only the second member was genuinely vacant in each revision.
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM arrangement_members WHERE position=1 AND owner_vacant=1"
        ),
        0
    );
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM arrangement_members WHERE position=2 AND owner_vacant=1"
        ),
        2
    );
    assert_eq!(orders(&s), 0);
}

#[test]
fn arrangement_journal_blocks_blind_replacement_until_the_original_is_visible() {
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
    let mut original = save(&a, &b, 0);
    original["members"][1]["required"] = json!(true);
    let first = invoke(&mut s, &original, true).unwrap();
    let mut replacement = save(&a, &c, 1);
    replacement["joint_checks"] = json!([]);
    let uid = knowledge::uid(&s.db, "epsilon").unwrap();
    s.db.execute(
        "UPDATE secretary_service SET policy=json_remove(policy,'$.roots.epsilon'),
        bindings=json_remove(bindings,'$.instances.epsilon') WHERE slot=1",
        [],
    )
    .unwrap();
    restricted(&mut s, &a, 1);
    rejected(&mut s, &replacement, true, "arrangement_unavailable");

    // A new grant for the same project name cannot restore that instance.
    let other = mint_random_hex(16).unwrap();
    s.db.execute(
        "UPDATE project_instances SET uid=? WHERE project='epsilon'",
        [&other],
    )
    .unwrap();
    s.db.execute(
        "UPDATE secretary_service SET policy=json_set(policy,'$.roots.epsilon','/unused'),
        bindings=json_set(bindings,'$.instances.epsilon',?) WHERE slot=1",
        [&other],
    )
    .unwrap();
    restricted(&mut s, &a, 1);
    for req in [get(&b), original.clone(), replacement.clone()] {
        rejected(&mut s, &req, true, "arrangement_unavailable");
    }
    s.db.execute(
        "UPDATE project_instances SET uid=? WHERE project='epsilon'",
        [&uid],
    )
    .unwrap();
    s.db.execute("UPDATE secretary_service SET bindings=json_set(bindings,'$.instances.epsilon',?) WHERE slot=1",[&uid]).unwrap();
    assert_eq!(invoke(&mut s, &original, false).unwrap(), first);
    let second = invoke(&mut s, &replacement, true).unwrap();
    assert_eq!(second["arrangement_revision"], 2);
    assert_eq!(second["members"][1]["assignment_ref"], c["assignment_ref"]);
    assert_eq!(second["joint_checks"], json!([]));
    assert_eq!(invoke(&mut s, &replacement, false).unwrap(), second);
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn arrangement_journal_keeps_a_withdrawn_member_restricted() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 2, false);
    let c = create(&mut s, &t, 3, false);
    let original = save(&a, &b, 0);
    invoke(&mut s, &original, true).unwrap();
    let later = next(&mut s, &t);
    edit(&mut s, &later, &b, true).unwrap();
    restricted(&mut s, &a, 1);
    for req in [get(&b), original, save(&a, &c, 1)] {
        rejected(&mut s, &req, true, "arrangement_unavailable");
    }
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
}

#[test]
fn arrangement_journal_rejects_unbound_roles_verifiers_and_impersonation() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 2, false);
    let valid = save(&a, &b, 0);
    for (key, value) in [
        ("purpose", json!(" ")),
        ("purpose", json!("x".repeat(1025))),
        ("deadline_ms", json!(0)),
        ("expected_revision", json!(-1)),
        (
            "joint_checks",
            json!([{"inputs":[a["assignment_ref"],b["assignment_ref"]]}]),
        ),
        ("issuer", json!("0")),
        ("device", json!("local")),
        ("audience", json!(mint_random_hex(12).unwrap())),
        ("approved", json!(true)),
        ("to", Value::Null),
    ] {
        let mut req = valid.clone();
        req[key] = value;
        rejected(&mut s, &req, true, "invalid_arrangement");
    }
    for (key, value) in [
        ("deliverable", Value::Null),
        ("deliverable", json!("\n")),
        ("owner", json!({"agent":"8381"})),
        ("project", json!("delta")),
        ("required", json!(1)),
    ] {
        let mut req = valid.clone();
        req["members"][1][key] = value;
        rejected(&mut s, &req, true, "invalid_arrangement");
    }
    for key in ["operation_id", "assignment_ref"] {
        let mut req = valid.clone();
        req["members"][1][key] = json!(mint_random_hex(16).unwrap());
        req["joint_checks"] = json!([]);
        rejected(&mut s, &req, true, "arrangement_unavailable");
    }
    let mut req = valid;
    req["members"][0]["required"] = json!(false);
    rejected(&mut s, &req, true, "invalid_arrangement");
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 0);
}

#[test]
fn arrangement_journal_rolls_back_a_partial_proposal_and_preserves_an_unknown_send() {
    let (mut s, t) = lab(true, false);
    let sent = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    let later = next(&mut s, &t);
    phase(&mut s, "finish", &job).unwrap();
    let other = create(&mut s, &later, 1, false);
    s.db.execute("UPDATE projects SET status='paused' WHERE name='delta'", [])
        .unwrap();
    let req = save(&other, &sent, 0);
    s.db.execute_batch(
        "CREATE TEMP TRIGGER fail_member BEFORE INSERT ON arrangement_members
         WHEN NEW.position=2 BEGIN SELECT RAISE(ABORT,'fixture'); END;",
    )
    .unwrap();
    assert!(matches!(invoke(&mut s, &req, true), Err(Error::Storage(_))));
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_revisions"), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM arrangement_members"), 0);
    s.db.execute_batch("DROP TRIGGER fail_member").unwrap();
    let saved = invoke(&mut s, &req, true).unwrap();
    assert_eq!(saved["arrangement_revision"], 1);
    assert_eq!(saved["members"][0]["needs_reconciliation"], false);
    assert_eq!(saved["members"][1]["needs_reconciliation"], true);
    assert_eq!(saved["members"][1]["reason"], "paused");
    assert_eq!(invoke(&mut s, &req, false).unwrap(), saved);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager' AND state='unknown'"
        ),
        1
    );
    assert_eq!(orders(&s), 0);
    verify(&s);
}

#[test]
fn arrangement_journal_refreshes_an_explicitly_revised_anchor_without_rebinding_history() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 2, false);
    let first = save(&a, &b, 0);
    invoke(&mut s, &first, true).unwrap();
    let later = next(&mut s, &t);
    let updated = edit(&mut s, &later, &a, false).unwrap();
    restricted(&mut s, &updated, 1);
    let next = save(&updated, &b, 1);
    let result = invoke(&mut s, &next, true).unwrap();
    assert_eq!(result["arrangement_revision"], 2);
    assert_eq!(result["members"][0]["revision"], updated["revision"]);
    assert_eq!(
        result["changes"],
        json!({"state":"restricted","previous_revision":1})
    );
    assert_eq!(invoke(&mut s, &get(&updated), false).unwrap(), result);
    let mut history = get(&updated);
    history["arrangement_revision"] = json!(1);
    assert_eq!(
        invoke(&mut s, &history, false).unwrap(),
        json!({"state":"restricted","arrangement_revision":1,"latest_revision":2})
    );
    assert_eq!(orders(&s), 0);
    verify(&s);
}

#[test]
fn arrangement_journal_never_silently_rebinds_a_member_or_a_sealed_slot() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 2, false);
    let c = create(&mut s, &t, 3, false);
    let mut first = save(&a, &b, 0);
    first["members"][1]["required"] = json!(true);
    invoke(&mut s, &first, true).unwrap();
    let later = next(&mut s, &t);
    let revised = edit(&mut s, &later, &b, false).unwrap();
    restricted(&mut s, &a, 1);
    rejected(&mut s, &first, false, "arrangement_unavailable");
    let mut dropped = save(&a, &c, 1);
    dropped["joint_checks"] = json!([]);
    rejected(&mut s, &dropped, true, "arrangement_unavailable");
    let mut second = save(&a, &revised, 1);
    rejected(&mut s, &second, true, "arrangement_unavailable");
    second["members"][1]["required"] = json!(true);
    let mut no_checks = second.clone();
    no_checks["joint_checks"] = json!([]);
    rejected(&mut s, &no_checks, true, "arrangement_unavailable");
    second["joint_checks"][0]["inputs"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let saved = invoke(&mut s, &second, true).unwrap();
    assert_eq!(saved["members"][1]["revision"], 2);
    assert_eq!(
        saved["changes"],
        json!({"state":"restricted","previous_revision":1})
    );
    let mut history = get(&a);
    history["arrangement_revision"] = json!(1);
    assert_eq!(
        invoke(&mut s, &history, false).unwrap(),
        json!({"state":"restricted","arrangement_revision":1,"latest_revision":2})
    );
    database::arrangements::verify(&s.db, database::MAILBOX_WRITER).unwrap();
    assert_eq!(
        s.db.execute(
            "DELETE FROM dispatch_call_items WHERE assignment_ref=?",
            [b["assignment_ref"].as_str().unwrap()]
        )
        .unwrap(),
        1
    );
    restricted(&mut s, &a, 2);
    rejected(&mut s, &second, false, "arrangement_unavailable");
    rejected(&mut s, &save(&a, &c, 2), true, "arrangement_unavailable");
}
