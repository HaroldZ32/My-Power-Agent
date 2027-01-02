//! Exercise only structured review data. The mailbox contains immutable
//! candidate metadata and deliberately has no archive or running service.
use super::*;
use crate::store::test_clock;
use assignment::joint::{
    tests::{fixture, issue},
    Context,
};

fn preview(anchor: &Value, context: &Context, expires: i64) -> Value {
    let inputs: Vec<_> = context
        .providers
        .iter()
        .rev()
        .enumerate()
        .map(|(i, p)| {
            json!({
                "assignment_ref":p.assignment_ref,
                "selections":[{"path":format!("report-{i}.json"),
                    "projection":{"kind":"json","fields":["id","result"]}}],
                "expected_digest":sha256_hex(&i.to_string())
            })
        })
        .collect();
    json!({
        "action":"relation.joint.preview","assignment_ref":anchor["assignment_ref"],
        "revision":anchor["revision"],"operation_id":anchor["operation_id"],
        "arrangement_revision":1,"check_index":0,"expected_instance":context.uid,
        "expires_ms":expires,"inputs":inputs
    })
}

fn compare(request: &Value, receipt: &Value) -> Value {
    let mut result = request.clone();
    result["action"] = json!("relation.joint.compare");
    for field in APPROVALS {
        result[field] = receipt[field].clone();
    }
    result
}

#[test]
fn joint_approval_binds_the_complete_group_and_rechecks_before_each_read() -> Result<()> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let anchor = issue(&mut s)?;
    let tx = s.db.transaction()?;
    let now = now_ms();
    let context = fixture(&tx, &anchor, now + 25 * 60_000)?;
    let request = preview(&anchor, &context, now + 15 * 60_000);
    let before = tx.total_changes();
    let receipt = test_clock::at(now, || approve(&tx, "review", &request))?;
    assert_eq!(receipt["state"], "preview");
    assert_eq!(receipt["format"], projection::FORMAT);
    assert_eq!(receipt["inputs"], request["inputs"]);
    assert_eq!(receipt["recipient"]["uid"], context.uid);
    assert_eq!(receipt["recipient"]["step_id"], context.step_id);
    assert_eq!(receipt["recipient"]["member"], context.member.id);
    assert_eq!(receipt["recipient"]["leader"], context.leader.id);
    assert_eq!(receipt["expires_ms"], request["expires_ms"]);
    assert_eq!(receipt["environment"], context.environment);
    assert!(receipt.get("plans").is_none());
    assert!(!receipt.to_string().contains(&context.member.identity));
    assert!(!receipt.to_string().contains(&context.leader.appointment));
    let command = compare(&request, &receipt);
    let approved = approve(&tx, "review", &command)?;
    assert_eq!(approved.as_object().unwrap().len(), 3);
    assert_eq!(
        approved["authorization_digest"],
        receipt["authorization_digest"]
    );
    assert_eq!(approved["expires_ms"], request["expires_ms"]);
    assert_eq!(approved["plans"].as_array().unwrap().len(), 2);
    for (i, provider) in context.providers.iter().rev().enumerate() {
        let scope = &receipt["providers"][i];
        let approval = &receipt["provider_approvals"][i];
        let binding = &approved["plans"][i];
        assert_eq!(binding["assignment_ref"], provider.assignment_ref);
        assert_eq!(
            binding["expected_digest"],
            command["inputs"][i]["expected_digest"]
        );
        let plan = &binding["read"];
        assert_eq!(scope["assignment_ref"], provider.assignment_ref);
        assert_eq!(scope["snapshot_id"], provider.snapshot_id);
        assert_eq!(approval["assignment_ref"], provider.assignment_ref);
        assert!(tree::is_hex(field(approval, "approval_digest")?, 64));
        assert_eq!(plan["uid"], provider.uid);
        assert_eq!(plan["order_id"], provider.root_id);
        assert_eq!(plan["root"], provider.input_digest);
        assert_eq!(plan["selections"], command["inputs"][i]["selections"]);
        assert_eq!(
            plan["authorization_digest"],
            approved["authorization_digest"]
        );
        assert_eq!(plan["expires_ms"], approved["expires_ms"]);
        assert!(plan.get("content").is_none());
    }
    assert_eq!(approve(&tx, "review", &command)?, approved);
    assert!(approve(&tx, "first", &request).is_err());
    assert!(matches!(
        approve(&tx, "absent", &request),
        Err(Error::Conflict(_))
    ));
    let mut extra = command.clone();
    extra["provider_approvals"][1]["extra"] = Value::Null;
    assert!(approve(&tx, "review", &extra).is_err());
    let mut swapped = command.clone();
    swapped["provider_approvals"]
        .as_array_mut()
        .unwrap()
        .reverse();
    assert!(approve(&tx, "review", &swapped).is_err());
    test_clock::at(now + 15 * 60_000, || {
        assert!(approve(&tx, "review", &command).is_err());
    });
    for field in APPROVALS {
        let mut missing = command.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(approve(&tx, "review", &missing).is_err());
        let mut extra = request.clone();
        extra[field] = Value::Null;
        assert!(approve(&tx, "review", &extra).is_err());
    }
    for (pointer, replacement) in [
        ("/expires_ms", json!(now + 500_000)),
        ("/inputs/0/expected_digest", json!(sha256_hex("changed"))),
        ("/inputs/1/selections/0/path", json!("other.json")),
        ("/inputs/1/selections/0/projection/fields", json!(["id"])),
        ("/authorization_digest", json!(sha256_hex("other"))),
        (
            "/recipient_approval",
            command["authorization_digest"].clone(),
        ),
        (
            "/provider_approvals/0",
            command["provider_approvals"][1].clone(),
        ),
        (
            "/provider_approvals/0/approval_digest",
            command["recipient_approval"].clone(),
        ),
        (
            "/provider_approvals",
            json!([command["provider_approvals"][0]]),
        ),
    ] {
        let mut stale = command.clone();
        *stale.pointer_mut(pointer).unwrap() = replacement;
        assert!(approve(&tx, "review", &stale).is_err(), "{pointer}");
    }
    let mut changed = request.clone();
    changed["inputs"].as_array_mut().unwrap().reverse();
    let reordered = approve(&tx, "review", &changed)?;
    assert_ne!(
        receipt["authorization_digest"],
        reordered["authorization_digest"]
    );
    assert!(approve(&tx, "review", &compare(&changed, &receipt)).is_err());
    assert_eq!(tx.total_changes(), before);
    assert_eq!(
        tx.execute(
            "UPDATE publication_adoptions SET invalid='version_revoked' WHERE id=?",
            [&context.providers[0].adoption_id],
        )?,
        1
    );
    assert!(approve(&tx, "review", &command).is_err());
    assert!(approve(&tx, "review", &request).is_err());
    tx.commit()?;
    assert!(approve(&s.db, "review", &request).is_err());
    Ok(())
}

#[test]
fn joint_preview_rejects_unknown_fields_invalid_scope_and_expiry() -> Result<()> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let anchor = issue(&mut s)?;
    let tx = s.db.transaction()?;
    let now = now_ms();
    let context = fixture(&tx, &anchor, now + 60_000)?;
    let request = preview(&anchor, &context, context.expires_ms);
    assert!(approve(&tx, "review", &request).is_ok());
    let mut too_long = request.clone();
    too_long["expires_ms"] = json!(now + 15 * 60_000 + 1);
    test_clock::at(now, || assert!(parse(&too_long).is_err()));
    for (pointer, replacement) in [
        ("/action", json!("relation.joint.allow")),
        ("/revision", json!(2)),
        ("/arrangement_revision", json!(2)),
        ("/operation_id", json!(mint_random_hex(16)?)),
        ("/check_index", json!(1)),
        ("/expected_instance", json!(context.providers[0].uid)),
        ("/expires_ms", json!(context.expires_ms + 1)),
        ("/expires_ms", json!(now)),
        ("/inputs", json!([request["inputs"][0]])),
        ("/inputs/1", request["inputs"][0].clone()),
        ("/inputs/1/assignment_ref", json!(context.verifier_ref)),
        ("/inputs/0/expected_digest", json!("A".repeat(64))),
        ("/inputs/0/expected_digest", json!("f".repeat(63))),
        ("/inputs/0/selections", json!([])),
        ("/inputs/0/selections/0/path", json!("../report")),
        (
            "/inputs/0/selections/0/projection/fields",
            json!(["id", "ID"]),
        ),
    ] {
        let mut invalid = request.clone();
        *invalid.pointer_mut(pointer).unwrap() = replacement;
        assert!(approve(&tx, "review", &invalid).is_err(), "{pointer}");
    }
    for pointer in [
        "",
        "/inputs/0",
        "/inputs/0/selections/0",
        "/inputs/0/selections/0/projection",
    ] {
        let mut invalid = request.clone();
        invalid.pointer_mut(pointer).unwrap()["extra"] = Value::Null;
        assert!(approve(&tx, "review", &invalid).is_err(), "{pointer}");
    }
    tx.commit()?;
    assert!(approve(&s.db, "review", &request).is_err());
    Ok(())
}
