//! Exercise the local structured request. No model prompts or project writes.
use super::*;
mod journal;

fn member(r: &Value, required: bool) -> Value {
    json!({"assignment_ref":r["assignment_ref"],"operation_id":r["operation_id"],
        "revision":r["revision"],"required":required})
}

fn pair(a: &Value, b: &Value) -> Value {
    json!({"members":[member(a,true),member(b,false)]})
}

fn read(s: &mut Store, anchor: &Value, spec: &Value) -> Result<Value> {
    let before = s.db.total_changes();
    let result = s.secretary(&json!({"action":"personal.matter",
        "assignment_ref":anchor["assignment_ref"],"operation_id":anchor["operation_id"],
        "revision":anchor["revision"],"arrangement_preview":spec}));
    assert_eq!(s.db.total_changes(), before);
    result.map(|out| out.value)
}

fn unavailable(s: &mut Store, anchor: &Value, spec: &Value) {
    let err = read(s, anchor, spec).unwrap_err();
    assert!(
        matches!(err,Error::Conflict(ref code) if code=="arrangement_unavailable"),
        "{err}"
    );
}

#[test]
fn assignment_arrangement_is_explicit_local_and_ephemeral() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let _independent = create(&mut s, &t, 2, false);
    let b = create(&mut s, &t, 4, false);
    advance(&mut s);
    let original = detail(&mut s, &a).unwrap();
    assert!(original.get("arrangement_preview").is_none());
    let mut spec = pair(&a, &b);
    assert_eq!(
        read(&mut s, &a, &spec).unwrap()["arrangement_preview"]["joint_checks"],
        json!([])
    );
    let checks = json!([{"inputs":[b["assignment_ref"],a["assignment_ref"]],
        "verifier_ref":a["assignment_ref"]}]);
    spec["joint_checks"] = checks.clone();
    spec["members"].as_array_mut().unwrap().reverse();
    let mut response = read(&mut s, &a, &spec).unwrap();
    let preview = response
        .as_object_mut()
        .unwrap()
        .remove("arrangement_preview")
        .unwrap();
    assert_eq!(response, original);
    let expected = |r: &Value, required: bool| {
        json!({
            "assignment_ref":r["assignment_ref"],"operation_id":r["operation_id"],
            "revision":r["revision"],"required":required,
            "project":"delta","handler":"human","state":original["state"],
            "reason":"manager_offline","needs_reconciliation":false
        })
    };
    assert_eq!(
        preview,
        json!({"state":"preview","members":[expected(&b,false),expected(&a,true)],"joint_checks":checks})
    );
    assert_eq!(detail(&mut s, &a).unwrap(), original);
    assert_eq!(page(&mut s)["items"].as_array().unwrap().len(), 3);
    assert!(view(&mut s, &b).get("arrangement_preview").is_none());
    assert!(s
        .secretary(&json!({"action":"personal.matters","arrangement_preview":spec}))
        .is_err());
    assert_eq!(orders(&s), 0);
    verify(&s);
}

fn cross_turn_pair() -> (Store, Value, Value) {
    let (mut s, t) = lab(false, true);
    let a = create(&mut s, &t, 1, false);
    s.execute_control(ControlCommand::CreateProject {
        name: "epsilon".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    let uid = knowledge::uid(&s.db, "epsilon").unwrap();
    s.db.execute(
        "UPDATE secretary_service SET policy=json_set(policy,'$.roots.epsilon','/unused'),
        bindings=json_set(bindings,'$.instances.epsilon',?) WHERE slot=1",
        [&uid],
    )
    .unwrap();
    let later = next(&mut s, &t);
    let mut request = dispatch_v2::tool(
        &later,
        &json!({"item":1,"goal":mint_random_hex(10).unwrap(),
        "project_ref":uid,"intent":"record","constraints":{"work_kind":"read_only"}}),
    );
    request["tool"] = json!("assignment_create");
    let b = s.secretary(&request).unwrap().value;
    (s, a, b)
}

#[test]
fn assignment_arrangement_checks_project_access_across_turns() {
    let (mut s, a, b) = cross_turn_pair();
    let mut spec = pair(&a, &b);
    spec["joint_checks"] = json!([{"inputs":[a["assignment_ref"],b["assignment_ref"]],
        "verifier_ref":b["assignment_ref"]}]);
    let preview = &read(&mut s, &a, &spec).unwrap()["arrangement_preview"];
    assert_eq!(preview["members"][0]["project"], "delta");
    assert_eq!(preview["members"][1]["project"], "epsilon");
    assert_eq!(preview["members"][1]["state"], "registered");
    assert_eq!(preview["state"], "preview");
    s.db.execute(
        "UPDATE projects SET status='paused' WHERE name='epsilon'",
        [],
    )
    .unwrap();
    read(&mut s, &a, &spec).unwrap();
    s.db.execute(
        "UPDATE projects SET status='aborted' WHERE name='epsilon'",
        [],
    )
    .unwrap();
    unavailable(&mut s, &a, &spec);
    unavailable(&mut s, &b, &pair(&b, &a));
    s.db.execute(
        "UPDATE projects SET status='active' WHERE name='epsilon'",
        [],
    )
    .unwrap();
    s.db.execute(
        "UPDATE secretary_service SET policy=json_remove(policy,'$.roots.epsilon'),
        bindings=json_remove(bindings,'$.instances.epsilon') WHERE slot=1",
        [],
    )
    .unwrap();
    unavailable(&mut s, &a, &spec);
    assert!(detail(&mut s, &a).is_ok());
    assert!(detail(&mut s, &b).is_err());
    for revision in [1, 2] {
        let mut hidden = b.clone();
        hidden["revision"] = json!(revision);
        let err = read(&mut s, &hidden, &pair(&hidden, &a)).unwrap_err();
        assert!(
            matches!(err, Error::NotFound(ref code) if code == "matter_not_found"),
            "{err}"
        );
    }
}

#[test]
fn assignment_arrangement_rejects_ambiguous_and_untrusted_inputs() {
    let (mut s, t) = lab(true, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 2, false);
    let (x, y) = (&a["assignment_ref"], &b["assignment_ref"]);
    let valid = pair(&a, &b);
    let mut bad = vec![
        Value::Null,
        json!([]),
        json!({}),
        json!({"members":[member(&a,true)]}),
        pair(&a, &a),
        pair(&b, &a),
        json!({"members":vec![member(&a,true);17]}),
    ];
    for (key, value) in [
        ("required", json!("false")),
        ("revision", json!(0)),
        ("assignment_ref", json!("x".repeat(257))),
        ("operation_id", json!("\n")),
        ("project", json!("delta")),
        ("slot", json!(1)),
        ("actions", json!([])),
    ] {
        let mut spec = valid.clone();
        spec["members"][1][key] = value;
        bad.push(spec);
    }
    let mut mismatch = valid.clone();
    mismatch["members"][0]["revision"] = json!(2);
    bad.push(mismatch);
    let mut forged = valid.clone();
    forged["audience"] = json!(mint_random_hex(12).unwrap());
    bad.push(forged);
    for checks in [
        Value::Null,
        json!([{"inputs":[x]}]),
        json!([{"inputs":[x,x]}]),
        json!([{"inputs":[x,y]},{"inputs":[y,x]}]),
        json!([{"inputs":[x,mint_random_hex(16).unwrap()]}]),
        json!([{"inputs":[x,y],"verifier_ref":mint_random_hex(16).unwrap()}]),
        json!([{"inputs":[x,y],"verifier_ref":null}]),
        json!([{"inputs":[x,y],"approved":true}]),
    ] {
        let mut spec = valid.clone();
        spec["joint_checks"] = checks;
        bad.push(spec);
    }
    for spec in bad {
        assert_eq!(
            read(&mut s, &a, &spec).unwrap_err().code(),
            "invalid_arrangement_preview",
            "{spec}"
        );
    }
}

#[test]
fn assignment_arrangement_rechecks_original_slot_revision_and_withdrawal() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 3, false);
    let initial = pair(&a, &b);
    read(&mut s, &a, &initial).unwrap();
    let later = next(&mut s, &t);
    let updated = edit(&mut s, &later, &b, false).unwrap();
    unavailable(&mut s, &a, &initial);
    let current = pair(&a, &updated);
    let live = read(&mut s, &a, &current).unwrap();
    assert_eq!(live["arrangement_preview"]["members"][1]["revision"], 2);
    for key in ["assignment_ref", "operation_id"] {
        let mut forged = current.clone();
        forged["members"][1][key] = json!(mint_random_hex(16).unwrap());
        unavailable(&mut s, &a, &forged);
    }
    let last = next(&mut s, &later);
    edit(&mut s, &last, &updated, true).unwrap();
    unavailable(&mut s, &a, &current);
    assert!(detail(&mut s, &a).is_ok());
    verify(&s);
}

#[test]
fn assignment_arrangement_requires_a_bound_project_and_the_original_mapping() {
    let (mut s, t) = lab(false, false);
    let a = create(&mut s, &t, 1, false);
    let b = create(&mut s, &t, 2, false);
    let mut req = dispatch_v2::tool(
        &t,
        &json!({"item":3,"goal":mint_random_hex(12).unwrap(),
        "intent":"execute","constraints":{"work_kind":"read_only"}}),
    );
    req["tool"] = json!("assignment_create");
    let unbound = s.secretary(&req).unwrap().value;
    assert!(detail(&mut s, &unbound).is_ok());
    unavailable(&mut s, &a, &pair(&a, &unbound));
    unavailable(&mut s, &unbound, &pair(&unbound, &a));
    let spec = pair(&a, &b);
    read(&mut s, &a, &spec).unwrap();
    assert_eq!(
        s.db.execute(
            "DELETE FROM dispatch_call_items WHERE assignment_ref=?",
            [b["assignment_ref"].as_str().unwrap()]
        )
        .unwrap(),
        1
    );
    assert!(detail(&mut s, &b).is_ok());
    unavailable(&mut s, &a, &spec);
    unavailable(&mut s, &b, &pair(&b, &a));
    let mut stale = b.clone();
    stale["revision"] = json!(2);
    let err = read(&mut s, &stale, &pair(&stale, &a)).unwrap_err();
    assert!(
        matches!(err, Error::Conflict(ref code) if code == "stale_matter"),
        "{err}"
    );
}

#[test]
fn assignment_arrangement_keeps_unknown_manager_send_when_paused_before_notice() {
    let (mut s, t) = lab(true, false);
    let sent = create(&mut s, &t, 1, false);
    assert!(advance(&mut s));
    let job = ticket(&mut s);
    let later = next(&mut s, &t);
    phase(&mut s, "finish", &job).unwrap();
    let untouched = create(&mut s, &later, 1, false);
    // Leave the manager attention notification in the outbox.
    s.db.execute("UPDATE projects SET status='paused' WHERE name='delta'", [])
        .unwrap();
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE action='manager' AND state='unknown'"
        ),
        1
    );
    assert_eq!(count(&s, "SELECT count(*) FROM assignment_outbox WHERE target->>'$.notify.event'='manager_attention' AND state='pending'"), 1);
    let plain = detail(&mut s, &sent).unwrap();
    assert!(plain["alert"].is_null() && plain["execution"].is_null());
    for (anchor, other) in [(&sent, &untouched), (&untouched, &sent)] {
        let response = read(&mut s, anchor, &pair(anchor, other)).unwrap();
        let members = response["arrangement_preview"]["members"]
            .as_array()
            .unwrap();
        assert_eq!(members.len(), 2);
        for row in members {
            assert_eq!(row["state"], "blocked", "{row}");
            assert_eq!(row["reason"], "paused", "{row}");
            assert_eq!(
                row["needs_reconciliation"],
                row["assignment_ref"] == sent["assignment_ref"],
                "{row}"
            );
        }
    }
    assert_eq!(detail(&mut s, &sent).unwrap(), plain);
    assert_eq!(orders(&s), 0);
    verify(&s);
}

#[test]
fn assignment_arrangement_preserves_unknown_and_unverified_effects() {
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
        let spec = pair(&a, &b);
        let response = read(&mut s, &a, &spec).unwrap();
        let row = &response["arrangement_preview"]["members"][1];
        if issued {
            assert_eq!(row["state"], "queued", "{row}");
            assert!(row.get("target").is_none() && row.get("assigned_to").is_none());
            assert_eq!(s.db.execute("UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.operation_id',?) WHERE action='root'",
                [mint_random_hex(16).unwrap()]).unwrap(),1);
            let changed = read(&mut s, &a, &spec).unwrap();
            assert_eq!(
                changed["arrangement_preview"]["members"][1]["state"],
                "unverified"
            );
        } else {
            assert_eq!(row["needs_reconciliation"], true, "{row}");
            assert_eq!(orders(&s), 0);
        }
    }
}
