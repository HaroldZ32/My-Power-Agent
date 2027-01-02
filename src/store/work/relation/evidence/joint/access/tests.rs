//! Exercise only structured review data. The mailbox contains immutable
//! candidate metadata and deliberately has no archive or running service.
use super::*;
use crate::store::test_clock;
use assignment::joint::{
    tests::{fixture, issue, managed_fixture},
    Context,
};
use personal::manager_queue::verification::test_enabled;

mod member;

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

fn require_verifier(request: &Value, c: &Context) -> Value {
    let mut strict = request.clone();
    strict["required_verifier"] = json!({
        "step_id":c.step_id,"step_version":c.step_version,"member":c.member.id,"leader":c.leader.id
    });
    strict
}

#[test]
fn joint_required_verifier_binds_only_the_requested_local_comparison() -> Result<()> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let (anchor, c, _manager) = managed_fixture(&mut s)?;
    let tx = s.db.transaction()?;
    let request = preview(&anchor, &c, c.expires_ms);
    let strict = require_verifier(&request, &c);
    let before = tx.total_changes();
    let ordinary = approve(&tx, "review", &request)?;
    let receipt = approve(&tx, "review", &strict)?;
    assert_eq!(receipt["required_verifier"], strict["required_verifier"]);
    assert_eq!(receipt["purpose"], "local_digest_comparison");
    assert_eq!(receipt["manager_recommended"], true);
    assert_eq!(receipt["recipient"], ordinary["recipient"]);
    assert!(ordinary.get("required_verifier").is_none());
    assert!(!receipt
        .to_string()
        .contains(c.manager_selection.as_ref().unwrap()));
    let command = compare(&strict, &receipt);
    let plans = approve(&tx, "review", &command)?;
    assert_eq!(plans["plans"].as_array().unwrap().len(), 2);
    assert_eq!(plans.as_object().unwrap().len(), 3);
    for field in APPROVALS {
        assert_ne!(receipt[field], ordinary[field]);
        let mut mixed = command.clone();
        mixed[field] = ordinary[field].clone();
        assert!(approve(&tx, "review", &mixed).is_err());
    }
    assert!(approve(&tx, "review", &compare(&strict, &ordinary)).is_err());
    assert!(approve(&tx, "review", &compare(&request, &receipt)).is_err());
    let required = &strict["required_verifier"];
    for replacement in [
        Value::Null,
        json!([c.step_id, c.step_version, c.member.id, c.leader.id]),
        json!({"step_id":c.step_id,"step_version":c.step_version,"member":c.member.id}),
    ] {
        let mut invalid = strict.clone();
        invalid["required_verifier"] = replacement;
        assert!(parse(&invalid).is_err());
    }
    for (field, replacement) in [
        ("step_id", json!(c.root_id)),
        ("step_version", json!(c.step_version + 1)),
        ("member", required["leader"].clone()),
        ("leader", required["member"].clone()),
        ("manager_selection", json!(c.manager_selection)),
    ] {
        let mut invalid = strict.clone();
        invalid["required_verifier"][field] = replacement;
        assert!(approve(&tx, "review", &invalid).is_err(), "{field}");
    }
    {
        let _off = test_enabled(false);
        assert!(approve(&tx, "review", &strict).is_err());
        assert!(approve(&tx, "review", &command).is_err());
        assert!(approve(&tx, "review", &compare(&request, &ordinary)).is_ok());
    }
    assert_eq!(tx.total_changes(), before);

    // Same people, assignments and candidate versions, different reviewer
    // runtime. The old confirmation no longer covers this configuration.
    let (project, mut board) = active(&tx, &c.uid)?;
    board.activate(
        &c.leader.id,
        Seat::native("codex", Some(mint_random_hex(12)?)),
    );
    board.save(&tx, &project.name)?;
    let fresh = approve(&tx, "review", &strict)?;
    assert_ne!(
        receipt["authorization_digest"],
        fresh["authorization_digest"]
    );
    assert!(approve(&tx, "review", &command).is_err());
    assert!(approve(&tx, "review", &compare(&strict, &fresh)).is_ok());
    Ok(())
}

#[test]
fn joint_required_verifier_rechecks_live_authority_and_actual_participation() -> Result<()> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let (anchor, c, _manager) = managed_fixture(&mut s)?;
    let tx = s.db.transaction()?;
    let request = preview(&anchor, &c, c.expires_ms);
    let strict = require_verifier(&request, &c);
    let receipt = approve(&tx, "review", &strict)?;
    let command = compare(&strict, &receipt);
    for change in [
        "unselected",
        "waiting",
        "claimed",
        "delivered",
        "writes",
        "reappointed",
        "member_contributed",
        "leader_contributed",
        "revoked",
    ] {
        tx.execute_batch("SAVEPOINT changed")?;
        let (project, mut board) = active(&tx, &c.uid)?;
        let index = board.index(&c.step_id)?;
        match change {
            "unselected" => {
                assert_eq!(tx.execute(
                    "UPDATE dispatch_attempts SET receipt=json_set(receipt,'$.verification.selected',json('[]'))
                     WHERE action='manager' AND json_type(receipt,'$.verification')='object'", [],
                )?, 1);
                assert_eq!(
                    approve(&tx, "review", &request)?["manager_recommended"],
                    false
                );
            }
            "member_contributed" | "leader_contributed" => {
                // A previous participant need not be the final delivery owner.
                let person = if change == "member_contributed" {
                    &c.member
                } else {
                    &c.leader
                };
                let run = mint_random_hex(16)?;
                assert_eq!(
                    tx.execute(
                        "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms)
                     SELECT ?,project,?,order_id,1,2 FROM work_runs WHERE project='first'",
                        params![run, person.id],
                    )?,
                    1
                );
                tx.execute(
                    "INSERT INTO run_environments(run,claim) VALUES(?,?)",
                    params![
                        run,
                        json!({"instance":knowledge::uid(&tx,"first")?,
                        "owner_identity":person.identity})
                        .to_string()
                    ],
                )?;
            }
            "revoked" => {
                assert_eq!(
                    tx.execute(
                        "UPDATE publication_adoptions SET invalid='version_revoked' WHERE id=?",
                        [&c.providers[0].adoption_id],
                    )?,
                    1
                );
            }
            "claimed" => {
                tx.execute(
                    "INSERT INTO work_runs(id,project,owner,order_id,started_ms) VALUES(?,?,?,?,1)",
                    params![mint_random_hex(16)?, project.name, c.member.id, c.step_id],
                )?;
            }
            _ => {
                match change {
                    "waiting" => board.orders[index].state = "WAITING".into(),
                    "delivered" => board.orders[index].delivery_run = Some(mint_random_hex(16)?),
                    "writes" => board.orders[index].write_paths.push(mint_random_hex(8)?),
                    "reappointed" => {
                        board
                            .appointments
                            .insert(c.member.id.clone(), mint_random_hex(16)?);
                    }
                    _ => unreachable!(),
                }
                board.save(&tx, &project.name)?;
            }
        }
        let before = tx.total_changes();
        for r in [&strict, &command] {
            assert_eq!(
                approve(&tx, "review", r).unwrap_err().code(),
                unavailable().code(),
                "{change}"
            );
        }
        assert_eq!(tx.total_changes(), before);
        tx.execute_batch("ROLLBACK TO changed; RELEASE changed")?;
        assert!(approve(&tx, "review", &command).is_ok());
    }
    Ok(())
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
    let _manager = test_enabled(true);
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let anchor = issue(&mut s)?;
    let tx = s.db.transaction()?;
    let now = now_ms();
    let context = fixture(&tx, &anchor, now + 60_000)?;
    let request = preview(&anchor, &context, context.expires_ms);
    assert!(approve(&tx, "review", &request).is_ok());
    // A later arrangement cannot turn separate dispatches into a selection.
    assert!(approve(&tx, "review", &require_verifier(&request, &context)).is_err());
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
