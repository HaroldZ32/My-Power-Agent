//! Structured requests only. Use opaque goals and restrictions.
use super::*;

fn request(s: &Store, t: &Value) -> Value {
    let mut req = dispatch_v2::tool(
        t,
        &json!({"item":1,"goal":mint_random_hex(8).unwrap(),
        "project_ref":knowledge::uid(&s.db,"delta").unwrap(),"intent":"execute",
        "constraints":{"work_kind":"change","delivery":"local_only",
        "restrictions":mint_random_hex(10).unwrap()}}),
    );
    req["tool"] = json!("assignment_create");
    req
}

fn issue(s: &mut Store) {
    assert!(advance(s));
    let job = ticket(s);
    assert_eq!(job["manager"], "8921");
    assert_eq!(orders(s), 0);
    tool(s, &job, "manager_submit", &submit(&job)).unwrap();
    phase(s, "finish", &job).unwrap();
    assert_eq!(orders(s), 1);
    assert!(!advance(s));
    assert_eq!(count(s, "SELECT count(*) FROM assignments"), 1);
    verify(s);
}

#[test]
fn assignment_write_scope_errors_do_not_consume_a_slot_or_bypass_the_manager() {
    for access in [true, false] {
        let (mut s, t) = lab(true, access);
        let mut req = request(&s, &t);
        for (kind, scope, code) in [
            (
                "change",
                json!({"mode":"restricted","allow":[]}),
                "missing_write_scope",
            ),
            (
                "change",
                json!({"mode":"restricted","allow":["../a"]}),
                "invalid_write_paths",
            ),
            (
                "change",
                json!({"mode":"unrestricted","exclude":["a"]}),
                "conflicting_write_scope",
            ),
            (
                "read_only",
                json!({"mode":"restricted","allow":["a"]}),
                "read_only_goal_has_writes",
            ),
            (
                "change",
                json!({"mode":"restricted","allow":["a/b"],"exclude":["a"]}),
                "empty_write_scope",
            ),
        ] {
            req["args"]["constraints"]["work_kind"] = json!(kind);
            req["args"]["constraints"]["write_scope"] = scope;
            assert_eq!(s.secretary(&req).unwrap_err().code(), code);
        }
        for table in [
            "assignments",
            "dispatch_sources",
            "dispatch_call_items",
            "chat_calls",
            "chat_requests",
        ] {
            assert_eq!(
                count(&s, &format!("SELECT count(*) FROM {table}")),
                0,
                "{table}"
            );
        }
        assert_eq!(orders(&s), 0);
        assert!(!advance(&mut s));
        req["args"]["constraints"]["work_kind"] = json!("read_only");
        req["args"]["constraints"]
            .as_object_mut()
            .unwrap()
            .remove("write_scope");
        let rec = s.secretary(&req).unwrap().value;
        assert_eq!(rec["state"], "registered");
        issue(&mut s);
    }
}

#[test]
fn assignment_write_rechecks_the_project_ceiling_before_any_manager_ticket() {
    for paths in [json!([]), json!(["elsewhere"])] {
        let (mut s, t) = lab(true, true);
        let mut req = request(&s, &t);
        if paths != json!([]) {
            req["args"]["constraints"]["write_scope"] =
                json!({"mode":"restricted","allow":["src"]});
        }
        let rec = s.secretary(&req).unwrap().value;
        s.db.execute(
            "UPDATE secretary_service SET policy=json_set(policy,'$.snapshots.delta',
            json_object('digest','fixture','write_paths',json(?)))",
            [paths.to_string()],
        )
        .unwrap();
        assert!(!advance(&mut s));
        let blocked = view(&mut s, &rec);
        assert_eq!(blocked["state"], "blocked", "{blocked}");
        assert_eq!(blocked["blocked"], "invalid_write_scope");
        assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
        assert_eq!(orders(&s), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM assignment_attempts"), 0);
        verify(&s);
    }
}

#[test]
fn assignment_write_outcome_uses_the_combined_utf8_byte_limit() {
    let (mut s, t) = lab(true, true);
    let mut req = request(&s, &t);
    req["args"]["goal"] = json!(mint_random_hex(2040).unwrap());
    req["args"]["constraints"]["restrictions"] = json!(mint_random_hex(8).unwrap());
    assert_eq!(
        s.secretary(&req).unwrap_err().code(),
        "assignment_outcome_too_long"
    );
    assert_eq!(count(&s, "SELECT count(*) FROM assignments"), 0);
    req["args"]["constraints"]["restrictions"] = json!(&mint_random_hex(8).unwrap()[..15]);
    s.secretary(&req).unwrap();
    issue(&mut s);
}

#[test]
fn assignment_write_legacy_empty_restriction_stays_on_the_original_operation() {
    let (mut s, t) = lab(true, true);
    let rec = create(&mut s, &t, 1, false);
    // Restore a registration admitted by an older writer before its first wake.
    s.db.execute("UPDATE assignment_revisions SET constraints_json=json_set(constraints_json,
        '$.work_kind','change','$.write_scope',json_object('mode','restricted','allow',json_array()))",[]).unwrap();
    assert!(!advance(&mut s));
    assert_eq!(phase(&mut s, "pending", &Value::Null).unwrap(), json!([]));
    let blocked = view(&mut s, &rec);
    assert_eq!(blocked["state"], "blocked", "{blocked}");
    assert_eq!(blocked["blocked"], "invalid_write_scope");
    let page = s
        .secretary(&json!({"action":"personal.matters","lane":"decision"}))
        .unwrap()
        .value;
    let item = &page["items"][0];
    assert_eq!(item["assignment_ref"], rec["assignment_ref"], "{page}");
    assert_eq!(item["reason"], "invalid_write_scope");
    assert!(item["actions"]
        .as_array()
        .unwrap()
        .contains(&json!("revise")));
    let t = next(&mut s, &t);
    let mut req = dispatch_v2::tool(
        &t,
        &json!({"item":1,"assignment_ref":rec["assignment_ref"],
        "expected_revision":rec["revision"],"changes":{"constraints":{"work_kind":"read_only"}}}),
    );
    req["tool"] = json!("assignment_revise");
    assert_eq!(s.secretary(&req).unwrap_err().code(), "missing_write_scope");
    assert_eq!(count(&s, "SELECT count(*) FROM assignment_revisions"), 1);
    req["args"]["changes"]["constraints"]["write_scope"] = Value::Null;
    let updated = s.secretary(&req).unwrap().value;
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["assignment_ref"], rec["assignment_ref"]);
    assert_eq!(updated["operation_id"], rec["operation_id"]);
    assert_eq!(
        count(
            &s,
            "SELECT count(DISTINCT constraints_json->>'restrictions') FROM assignment_revisions"
        ),
        1
    );
    issue(&mut s);
}
