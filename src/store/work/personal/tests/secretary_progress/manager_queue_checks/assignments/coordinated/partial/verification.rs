//! Only opaque protocol data. The fourth operation is outside this
//! manager's office. Neither it nor its relationship is sent to the host.
use super::*;
use crate::store::work::personal::manager_queue::verification as proof;

fn ready(s: &mut Store, change: &str) -> (Value, Value) {
    let (_, receipt, batch) = with_turn(s, change);
    (receipt, batch)
}

fn inspect_group(s: &mut Store, turn: &Value, args: &Value) -> Result<(Value, Value)> {
    let receipt = register(s, turn, args, true)?;
    assert!(advance(s));
    let pending = phase(s, "pending", &Value::Null)?;
    let first = phase(s, "inspect", &pending[0])?;
    Ok((receipt, first))
}

fn with_turn(s: &mut Store, change: &str) -> (Value, Value, Value) {
    let (turn, mut args) = setup(s);
    args["items"][3]["constraints"] = json!({"work_kind":"read_only"});
    args["arrangement"]["joint_checks"] = json!([
        {"inputs":[31,7],"verifier_item":5},
        {"inputs":[19,7],"verifier_item":5}
    ]);
    match change {
        "local" => {
            args["items"][1]["constraints"] = json!({"work_kind":"change","delivery":"local_only"})
        }
        "writable" => args["items"][3]["constraints"] = json!({"work_kind":"change"}),
        "same" => args["arrangement"]["joint_checks"][0]["verifier_item"] = json!(31),
        "held" => args["items"][0]["constraints"]["review"] = json!("before_dispatch"),
        _ => (),
    }
    let (receipt, first) = inspect_group(s, &turn, &args).unwrap();
    let context = &first["context"];
    assert_eq!(
        context["items"].as_array().unwrap().len(),
        if change == "held" { 2 } else { 3 }
    );
    assert!(!context
        .to_string()
        .contains(field(&args["arrangement"], "purpose").unwrap()));
    assert!(!context
        .to_string()
        .contains(field(item(&receipt, 19), "operation_id").unwrap()));
    assert!(!context
        .to_string()
        .contains(field(&args["items"][2], "goal").unwrap()));
    assert!(!context
        .to_string()
        .contains(field(item(&receipt, 5), "assignment_ref").unwrap()));
    let batch = &first["ticket"];
    assert_eq!(context["joint_checks"], batch["joint_checks"]);
    if change.is_empty() {
        let offers = &context["joint_checks"];
        let pin = field(&offers[0], "check_ref").unwrap();
        assert_eq!(pin.len(), 64);
        assert_eq!(
            *offers,
            json!([{"check_ref":pin,
            "inputs":[item(&receipt,31)["operation_id"],item(&receipt,7)["operation_id"]],
            "verifier_operation":item(&receipt,5)["operation_id"]}])
        );
    } else {
        assert!(context.get("joint_checks").is_none(), "{change}");
    }
    (turn, receipt, batch.clone())
}

fn recommend(batch: &Value) -> Value {
    let choices: Vec<_> = batch["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .map(submit)
        .collect();
    json!({"items":choices,"verification_refs":[batch["joint_checks"][0]["check_ref"]]})
}

fn selected(s: &mut Store, receipt: &Value) -> Option<String> {
    let check = json!({"inputs":[item(receipt,31)["assignment_ref"],item(receipt,7)["assignment_ref"]],
        "verifier_ref":item(receipt,5)["assignment_ref"]});
    // Some callers hold a savepoint while checking a transient invalidation.
    let tx = s.db.savepoint().unwrap();
    let anchor = field(item(receipt, 7), "assignment_ref").unwrap();
    assert!(proof::selected(&tx, anchor, 2, 0, &check)
        .unwrap()
        .is_none());
    assert!(proof::selected(&tx, anchor, 1, 1, &check)
        .unwrap()
        .is_none());
    proof::selected(&tx, anchor, 1, 0, &check).unwrap()
}

fn issue(s: &mut Store, batch: &Value, n: i64) {
    for part in batch["tickets"].as_array().unwrap() {
        phase(s, "finish", part).unwrap();
    }
    assert_eq!(orders(s), n);
    verify(s);
}

impl Store {
    // Share the original intake and all manager fences with the material
    // tests. Opt in at the test boundary without changing process settings.
    pub(in crate::store::work) fn test_issue_joint_batch(
        &mut self,
        mut turn: Value,
        args: &Value,
    ) -> Result<(Value, String)> {
        turn["arrangement_format"] = json!(1);
        let (receipt, first) = inspect_group(self, &turn, args)?;
        let batch = &first["ticket"];
        let pin = field(&batch["joint_checks"][0], "check_ref")?;
        let decision = recommend(batch);
        phase(self, "send", batch)?;
        let result = self
            .secretary(&json!({"action":"manager.queue","phase":"tool","ticket":batch,
                "actor":turn["assignment_office"]["agent"],"tool":"manager_submit","args":decision}))?
            .value;
        assert_eq!(result["verification_recorded"], json!([pin]));
        issue(self, batch, args["items"].as_array().unwrap().len() as i64);
        let anchor = args["arrangement"]["anchor_item"].as_i64().unwrap();
        Ok((item(&receipt, anchor).clone(), pin.to_owned()))
    }
}

#[test]
fn joint_manager_selection_rechecks_completed_roots_and_survives_reopen() {
    let _feature = proof::test_enabled(true);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mailbox.sqlite3");
    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    let (receipt, batch) = ready(&mut s, "");
    let request = recommend(&batch);
    assert!(tool(&mut s, &batch, "manager_submit", &request).is_err());
    phase(&mut s, "send", &batch).unwrap();
    let reply = tool(&mut s, &batch, "manager_submit", &request).unwrap();
    assert_eq!(reply["verification_recorded"], request["verification_refs"]);
    assert_eq!(orders(&s), 0);
    assert!(selected(&mut s, &receipt).is_none());
    assert_eq!(count(&s,"SELECT count(*) FROM dispatch_attempts WHERE json_type(receipt,'$.verification')='object'"),1);
    drop(s);

    let mut s = Store::open(&path, 32, Default::default()).unwrap();
    s.secretary(&json!({"action":"recover_turns"})).unwrap();
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM temp.sqlite_schema WHERE name='manager_verification_sends'"
        ),
        0
    );
    let replay = tool(&mut s, &batch, "manager_submit", &request).unwrap();
    assert!(replay["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["replay"] == true));
    issue(&mut s, &batch, 3);
    let pin = field(&batch["joint_checks"][0], "check_ref").unwrap();
    assert_eq!(selected(&mut s, &receipt).as_deref(), Some(pin));
    {
        let _off = proof::test_enabled(false);
        assert!(selected(&mut s, &receipt).is_none());
    }
    for query in [
        "UPDATE director_manager SET epoch=epoch+1",
        "UPDATE work_boards SET body=json_set(body,'$.appointments.8381','different') WHERE project='omega'",
        "UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.verification.selected',json('[]')) WHERE action='manager' AND json_type(receipt,'$.verification')='object'",
        "UPDATE arrangement_revisions SET joint_checks=json_remove(joint_checks,'$[0]')",
    ] {
        s.db.execute_batch("SAVEPOINT changed").unwrap();
        s.db.execute(query,[]).unwrap();
        assert!(selected(&mut s,&receipt).is_none(),"{query}");
        s.db.execute_batch("ROLLBACK TO changed; RELEASE changed").unwrap();
        assert_eq!(selected(&mut s,&receipt).as_deref(),Some(pin));
    }
    scope::access(&mut s, "omega", false);
    assert!(selected(&mut s, &receipt).is_none());
    scope::access(&mut s, "omega", true);
    assert!(selected(&mut s, &receipt).is_none());
    assert_eq!(orders(&s), 3);
}

fn memory() -> Store {
    Store::open(std::path::Path::new(":memory:"), 32, Default::default()).unwrap()
}

#[test]
fn joint_manager_selection_is_optional_and_does_not_disclose_ineligible_checks() {
    for change in ["off", "held", "same", "writable", "local", ""] {
        let _feature = proof::test_enabled(change != "off");
        let mut s = memory();
        let (receipt, batch) = ready(&mut s, change);
        phase(&mut s, "send", &batch).unwrap();
        let mut choices = recommend(&batch);
        choices.as_object_mut().unwrap().remove("verification_refs");
        assert_eq!(
            tool(&mut s, &batch, "manager_submit", &choices).unwrap()["recorded"],
            true
        );
        issue(&mut s, &batch, if change == "held" { 2 } else { 3 });
        assert!(selected(&mut s, &receipt).is_none());
        if change.is_empty() {
            assert!(tool(&mut s, &batch, "manager_submit", &recommend(&batch)).is_err());
        }
    }
}

#[test]
fn joint_manager_selection_cannot_be_invented_swapped_or_added_to_single_tickets() {
    let _feature = proof::test_enabled(true);
    let mut s = memory();
    let (_, batch) = ready(&mut s, "");
    let asked = recommend(&batch);
    let mut other = memory();
    let (_, second) = ready(&mut other, "");
    let mut forged = batch.clone();
    forged["joint_checks"] = second["joint_checks"].clone();
    assert!(phase(&mut s, "send", &forged).is_err());
    phase(&mut s, "send", &batch).unwrap();
    let mut repeated = asked.clone();
    repeated["verification_refs"] =
        json!([asked["verification_refs"][0], asked["verification_refs"][0]]);
    let mut stolen = asked.clone();
    stolen["verification_refs"] = recommend(&second)["verification_refs"].clone();
    let mut per_item = asked.clone();
    per_item["items"][0]["verification_refs"] = asked["verification_refs"].clone();
    let mut substituted = batch.clone();
    substituted["tickets"].as_array_mut().unwrap().reverse();
    for (batch, request) in [
        (&batch, &stolen),
        (&batch, &repeated),
        (&batch, &per_item),
        (&substituted, &asked),
        (&forged, &stolen),
    ] {
        assert!(tool(&mut s, batch, "manager_submit", request).is_err());
    }
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM dispatch_attempts WHERE receipt IS NOT NULL"
        ),
        0
    );
    tool(&mut s, &batch, "manager_submit", &asked).unwrap();
    issue(&mut s, &batch, 3);

    for part in second["tickets"].as_array().unwrap() {
        phase(&mut other, "send", part).unwrap();
    }
    assert!(tool(&mut other, &second, "manager_submit", &recommend(&second)).is_err());
    let t = &second["tickets"][0];
    let mut single = submit(t);
    single["verification_refs"] = recommend(&second)["verification_refs"].clone();
    assert!(tool(&mut other, t, "manager_submit", &single).is_err());
    assert_eq!(
        count(
            &other,
            "SELECT count(*) FROM dispatch_attempts WHERE receipt IS NOT NULL"
        ),
        0
    );
}

#[test]
fn joint_manager_selection_withdrawn_input_does_not_strand_a_sibling() {
    let _feature = proof::test_enabled(true);
    let mut s = memory();
    let (turn, receipt, _) = with_turn(&mut s, "");
    let original = item(&receipt, 31);
    let pending = phase(&mut s, "pending", &Value::Null).unwrap();
    let first = pending
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["operation_id"] == original["operation_id"])
        .unwrap();
    let inspected = phase(&mut s, "inspect", first).unwrap();
    let batch = &inspected["ticket"];
    phase(&mut s, "send", batch).unwrap();
    assert_eq!(
        count(&s, "SELECT count(*) FROM temp.manager_verification_sends"),
        3
    );
    let later = next(&mut s, &turn);
    edit(&mut s, &later, original, true).unwrap();
    advance(&mut s);
    let reply = tool(&mut s, batch, "manager_submit", &recommend(batch)).unwrap();
    assert_eq!(reply["verification_recorded"], json!([]));
    for part in batch["tickets"].as_array().unwrap() {
        if part["operation_id"] != original["operation_id"] {
            phase(&mut s, "finish", part).unwrap();
        }
    }
    assert_eq!(orders(&s), 2);
    assert!(selected(&mut s, &receipt).is_none());
    verify(&s);
}

#[test]
fn joint_manager_selection_lost_access_keeps_ordinary_dispatch_intact() {
    let _feature = proof::test_enabled(true);
    for when in ["before_send", "after_send", "disabled"] {
        let mut s = memory();
        let (receipt, batch) = ready(&mut s, "");
        if when == "before_send" {
            scope::access(&mut s, "omega", false);
            assert!(phase(&mut s, "send", &batch).is_err());
            assert_eq!(
                count(
                    &s,
                    "SELECT count(*) FROM dispatch_attempts WHERE state='sent'"
                ),
                0
            );
            continue;
        }
        phase(&mut s, "send", &batch).unwrap();
        if when == "after_send" {
            scope::access(&mut s, "omega", false);
        }
        let _switch = proof::test_enabled(when != "disabled");
        let choices = recommend(&batch);
        let result = tool(&mut s, &batch, "manager_submit", &choices).unwrap();
        assert_eq!(result["recorded"], true);
        assert_eq!(result["verification_recorded"], json!([]));
        issue(&mut s, &batch, if when == "disabled" { 3 } else { 2 });
        drop(_switch);
        assert!(selected(&mut s, &receipt).is_none());
    }
}
