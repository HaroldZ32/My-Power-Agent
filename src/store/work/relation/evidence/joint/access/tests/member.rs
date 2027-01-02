//! Only mailbox protocol data. Claim the actual read-only child, then
//! supply the host observations and projected digests at their boundaries.
use super::super::member::{test_mode, testing};
use super::*;
use crate::orchestrator::environment::{AttemptUpdate, RunUpdate, MCP_VERSIONS};
use crate::snapshot::{Ledger, Op, RunOp, Snapshot, Source};
use assignment::joint::tests::managed_fixture_with_model;

mod review;

const MODEL: &str = "fixture/check";

fn setup() -> Result<(Store, Context, Value, impl Drop)> {
    setup_with_leader(None)
}

fn setup_with_leader(leader_model: Option<&str>) -> Result<(Store, Context, Value, impl Drop)> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let (anchor, c, manager) = managed_fixture_with_model(&mut s, Some(MODEL), leader_model)?;
    let mut request = require_verifier(&preview(&anchor, &c, c.expires_ms), &c);
    request["action"] = json!("relation.joint.member.preview");
    Ok((s, c, request, manager))
}

fn local(s: &mut Store, request: &Value) -> Result<Value> {
    Ok(s.work_control(WorkCommand::JointAuthorization {
        project: "review".into(),
        request: request.clone(),
    })?
    .value)
}

fn grant_request(request: &Value, receipt: &Value) -> Value {
    let mut grant = compare(request, receipt);
    grant["action"] = json!("relation.joint.member.grant");
    grant
}

fn revoke(c: &Context, grant: &Value) -> Value {
    json!({"action":"relation.joint.member.revoke","expected_instance":c.uid,
        "permit_id":grant["permit_id"]})
}

fn access(s: &mut Store, run: &str, actor: &str, observed: Option<Value>) -> Result<Value> {
    Ok(s.work_control(WorkCommand::JointMember {
        run: run.into(),
        actor: actor.into(),
        observed,
    })?
    .value)
}

fn ledger(s: &mut Store, c: &Context, op: Op) -> Result<Value> {
    Ok(s.work_control(WorkCommand::Snapshot(Box::new(Ledger {
        project: "review".into(),
        uid: c.uid.clone(),
        op,
    })))?
    .value)
}

fn claim(s: &mut Store, c: &Context, authorized: bool) -> Result<String> {
    let job = s.work_control(WorkCommand::Next)?.value;
    assert_eq!(job["project"], "review");
    assert_eq!(job["owner"], c.member.id);
    assert_eq!(job["order_id"], c.step_id);
    assert_eq!(job["order"]["version"], c.step_version + 1);
    assert_eq!(job["order"]["read_only"], true);
    assert_eq!(job["snapshot"]["uid"], c.uid);
    assert_eq!(job["snapshot"]["write_paths"], json!([]));
    if authorized {
        assert_eq!(job["joint_member"], true);
    } else {
        assert!(job.get("joint_member").is_none());
    }
    for key in ["permit_id", "plans", "inputs", "authorization_digest"] {
        assert!(job.get(key).is_none());
    }
    let run = field(&job, "run")?.to_owned();
    assert!(access(s, &run, &c.member.id, None).is_err());
    prepare_run(s, c, &run, MODEL)?;
    Ok(run)
}

fn prepare_run(s: &mut Store, c: &Context, run: &str, model: &str) -> Result<()> {
    ledger(
        s,
        c,
        Op::Run(
            run.into(),
            RunOp::Prepared {
                identity: mint_random_hex(16)?,
                candidate: Value::Null,
                restored: false,
            },
        ),
    )?;
    // HostReport and SessionReport are private to the orchestrator. Seed
    // only those two write-once observations on the authentic Run claim.
    let host = json!({"transport":"app-server","compatible":true,"version":"1.0.0",
        "managed_process":true,"mode":"multiplexed"});
    let session = json!({"model":model,"effort":null,"effort_status":"unverified"});
    assert_eq!(
        s.db.execute(
            "UPDATE run_environments SET host=?,session=?
        WHERE run=? AND claim->>'requested_model'=? AND host IS NULL AND session IS NULL",
            params![host.to_string(), session.to_string(), run, model]
        )?,
        1
    );
    for signal in [
        AttemptUpdate::Prepared(23456),
        AttemptUpdate::Sending(Some(23456)),
        AttemptUpdate::Connected(Some(23456)),
        AttemptUpdate::Discover(MCP_VERSIONS[0].into()),
        AttemptUpdate::Tool,
    ] {
        s.work_control(WorkCommand::ObserveRun {
            run: run.into(),
            update: RunUpdate::Attempt(signal),
        })?;
    }
    Ok(())
}

fn begin(s: &mut Store, c: &Context, request: &Value) -> Result<(String, Value, Value)> {
    let receipt = local(s, request)?;
    let approval = grant_request(request, &receipt);
    let grant = local(s, &approval)?;
    assert_eq!(grant["state"], "granted");
    assert!(tree::is_hex(field(&grant, "permit_id")?, 32));
    assert_eq!(local(s, &approval)?, grant);
    let run = claim(s, c, true)?;
    let plans = access(s, &run, &c.member.id, None)?;
    assert_eq!(plans.as_object().unwrap().len(), 4);
    assert_eq!(plans["permit_id"], grant["permit_id"]);
    assert_eq!(
        plans["authorization_digest"],
        receipt["authorization_digest"]
    );
    assert_eq!(plans["expires_ms"], c.expires_ms);
    assert_eq!(plans["plans"].as_array().unwrap().len(), 2);
    for (i, provider) in c.providers.iter().rev().enumerate() {
        let plan = &plans["plans"][i];
        assert_eq!(plan["assignment_ref"], provider.assignment_ref);
        assert_eq!(
            plan["expected_digest"],
            request["inputs"][i]["expected_digest"]
        );
        assert_eq!(
            plan["read"]["selections"],
            request["inputs"][i]["selections"]
        );
        assert_eq!(plan["read"]["snapshot_id"], provider.snapshot_id);
        assert_eq!(
            plan["read"]["authorization_digest"],
            plans["authorization_digest"]
        );
    }
    assert_eq!(access(s, &run, &c.member.id, None)?, plans);
    let packet = json!({"permit_id":grant["permit_id"],
        "authorization_digest":plans["authorization_digest"],
        "observed_digests":[plans["plans"][0]["expected_digest"],plans["plans"][1]["expected_digest"]]});
    Ok((run, grant, packet))
}

#[test]
fn joint_member_requires_a_pinned_model_and_separate_authority_before_claim() -> Result<()> {
    let _enabled = testing();
    let mut default = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let (anchor, context, _guard) = managed_fixture(&mut default)?;
    let mut unspecified =
        require_verifier(&preview(&anchor, &context, context.expires_ms), &context);
    unspecified["action"] = json!("relation.joint.member.preview");
    assert!(local(&mut default, &unspecified).is_err());

    let (mut s, c, request, _manager) = setup()?;
    let member = local(&mut s, &request)?;
    assert_eq!(member["purpose"], "member_digest_comparison");
    assert_eq!(member["runtime"]["model"], MODEL);
    assert_eq!(member["disclosure"], json!(["index", "matches"]));
    assert!(member.get("plans").is_none());
    let mut loose = request.clone();
    loose.as_object_mut().unwrap().remove("required_verifier");
    assert!(local(&mut s, &loose).is_err());
    let mut ordinary = request.clone();
    ordinary["action"] = json!("relation.joint.preview");
    let owner = {
        let tx = s.db.transaction()?;
        let owner = approve(&tx, "review", &ordinary)?;
        assert!(approve(&tx, "review", &compare(&ordinary, &owner)).is_ok());
        assert!(approve(&tx, "review", &compare(&ordinary, &member)).is_err());
        tx.commit()?;
        owner
    };
    let grant = grant_request(&request, &member);
    for key in APPROVALS {
        assert_ne!(member[key], owner[key]);
        let mut mixed = grant.clone();
        mixed[key] = owner[key].clone();
        assert!(local(&mut s, &mixed).is_err());
    }
    // Neither preview nor an owner's own comparison grants a member read.
    let run = claim(&mut s, &c, false)?;
    assert!(local(&mut s, &grant).is_err());
    assert!(access(&mut s, &run, &c.member.id, None).is_err());
    Ok(())
}

#[test]
fn joint_member_rechecks_actor_run_host_and_adoption_even_after_a_read() -> Result<()> {
    let _enabled = testing();
    for change in [
        "identity", "adoption", "model", "version", "host", "mcp", "expiry", "revoke",
    ] {
        let (mut s, c, request, _manager) = setup()?;
        let (run, grant, packet) = begin(&mut s, &c, &request)?;
        assert!(access(&mut s, &run, &c.leader.id, None).is_err());
        assert!(access(&mut s, &mint_random_hex(16)?, &c.member.id, None).is_err());
        match change {
            "identity" => {
                assert_eq!(
                    s.db.execute(
                        "UPDATE person_profiles SET identity=? WHERE agent=?",
                        params![mint_random_hex(16)?, c.member.id]
                    )?,
                    1
                );
            }
            "adoption" => {
                assert_eq!(
                    s.db.execute(
                        "UPDATE publication_adoptions SET invalid='version_revoked' WHERE id=?",
                        [&c.providers[0].adoption_id]
                    )?,
                    1
                );
            }
            "expiry" => {
                test_clock::at(c.expires_ms, || {
                    assert!(access(&mut s, &run, &c.member.id, None).is_err());
                    assert!(access(&mut s, &run, &c.member.id, Some(packet)).is_err());
                });
                continue;
            }
            "revoke" => {
                let operation = revoke(&c, &grant);
                let mut stale = operation.clone();
                stale["expected_instance"] = json!(c.providers[0].uid);
                assert!(local(&mut s, &stale).is_err());
                assert!(access(&mut s, &run, &c.member.id, None).is_ok());
                assert_eq!(local(&mut s, &operation)?["state"], "revoked");
            }
            _ => {
                let sql = match change {
                    "model" => "UPDATE run_environments SET session=json_set(session,'$.model','other') WHERE run=?",
                    "version" => "UPDATE run_environments SET host=json_remove(host,'$.version') WHERE run=?",
                    "host" => "UPDATE run_environments SET host=json_set(host,'$.compatible',json('false')) WHERE run=?",
                    "mcp" => "UPDATE run_environments SET mcp_protocol=NULL WHERE run=?",
                    _ => unreachable!(),
                };
                assert_eq!(s.db.execute(sql, [&run])?, 1);
            }
        }
        assert!(
            access(&mut s, &run, &c.member.id, None).is_err(),
            "{change}"
        );
        assert!(
            access(&mut s, &run, &c.member.id, Some(packet)).is_err(),
            "{change}"
        );
    }
    Ok(())
}

#[test]
fn joint_member_rejects_malformed_observations_and_changes_on_replay() -> Result<()> {
    let _enabled = testing();
    let (mut s, c, request, _manager) = setup()?;
    let (run, _, packet) = begin(&mut s, &c, &request)?;
    for fault in 0..6 {
        let mut bad = packet.clone();
        match fault {
            0 => bad["permit_id"] = json!(mint_random_hex(16)?),
            1 => bad["authorization_digest"] = json!(mint_random_hex(32)?),
            2 => bad["observed_digests"] = json!([packet["observed_digests"][0]]),
            3 => bad["observed_digests"][0] = json!("F".repeat(64)),
            4 => bad["matches"] = json!(true),
            _ => bad["observed_digests"][1] = Value::Null,
        }
        assert!(
            access(&mut s, &run, &c.member.id, Some(bad)).is_err(),
            "{fault}"
        );
    }
    assert!(access(&mut s, &run, &c.leader.id, Some(packet.clone())).is_err());
    let receipt = access(&mut s, &run, &c.member.id, Some(packet.clone()))?;
    let reference = field(&receipt, "verification_ref")?;
    assert!(tree::is_hex(reference, 32));
    assert_eq!(
        receipt,
        json!({"state":"observed","verification_ref":reference,"matches":true,
        "checks":[{"index":0,"matches":true},{"index":1,"matches":true}],
        "reviewed":false,"accepted":false})
    );
    let mut changed = packet.clone();
    changed["observed_digests"]
        .as_array_mut()
        .unwrap()
        .reverse();
    assert!(access(&mut s, &run, &c.member.id, Some(changed)).is_err());
    assert_eq!(access(&mut s, &run, &c.member.id, Some(packet))?, receipt);
    Ok(())
}

fn interact(s: &mut Store, c: &Context, run: &str, request: Value, seal: &Value) -> Result<Value> {
    interact_as(s, &c.member.id, run, request, seal)
}

fn interact_as(
    s: &mut Store,
    actor: &str,
    run: &str,
    request: Value,
    seal: &Value,
) -> Result<Value> {
    Ok(s.work_control(WorkCommand::Interact {
        run: run.into(),
        actor: actor.into(),
        request,
        observed: seal.clone(),
    })?
    .value)
}

#[test]
fn joint_member_confirm_binds_the_exact_observation_and_rechecks_revocation() -> Result<()> {
    let _enabled = testing();
    for (passed, revoked) in [(true, false), (false, false), (true, true)] {
        let (mut s, c, request, _manager) = setup()?;
        let (run, grant, mut packet) = begin(&mut s, &c, &request)?;
        let seal = json!({"seal":mint_random_hex(32)?,"changed":0});
        let mut reply = json!({"action":"submit","passed":passed,
            "evidence":mint_random_hex(16)?,"verification_ref":mint_random_hex(16)?});
        let preflight = |result: &Value| json!({"action":"preview","result":result});
        assert!(interact(&mut s, &c, &run, preflight(&reply), &seal).is_err());
        if !passed {
            packet["observed_digests"][1] = json!(mint_random_hex(32)?);
        }
        let receipt = access(&mut s, &run, &c.member.id, Some(packet))?;
        assert_eq!(receipt["matches"], passed);
        assert_eq!(
            receipt["checks"],
            json!([{"index":0,"matches":true},{"index":1,"matches":passed}])
        );
        assert_eq!(receipt["reviewed"], false);
        assert_eq!(receipt["accepted"], false);
        reply["verification_ref"] = receipt["verification_ref"].clone();
        reply["evidence"] = json!("界".repeat(4096));
        let mut wrong = reply.clone();
        wrong["passed"] = json!(!passed);
        assert!(interact(&mut s, &c, &run, preflight(&wrong), &seal).is_err());
        wrong = reply.clone();
        wrong["verification_ref"] = json!(mint_random_hex(16)?);
        assert!(interact(&mut s, &c, &run, preflight(&wrong), &seal).is_err());
        wrong.as_object_mut().unwrap().remove("verification_ref");
        assert!(interact(&mut s, &c, &run, preflight(&wrong), &seal).is_err());
        for action in ["submit", "submit_once", "confirm"] {
            let direct = json!({"action":action,"request_id":mint_random_hex(16)?,"result":reply});
            assert!(
                interact(&mut s, &c, &run, direct, &seal).is_err(),
                "{action}"
            );
        }
        let review = interact(&mut s, &c, &run, preflight(&reply), &seal)?;
        assert_eq!(review["status"], "preflight");
        let confirm = json!({"action":"confirm","request_id":mint_random_hex(16)?,
            "review_id":review["review_id"],"result":reply});
        if revoked {
            assert_eq!(local(&mut s, &revoke(&c, &grant))?["state"], "revoked");
            assert!(interact(&mut s, &c, &run, confirm, &seal).is_err());
            assert!(s
                .work_control(WorkCommand::InteractionDecision { run })?
                .value
                .is_null());
            continue;
        }
        let accepted = interact(&mut s, &c, &run, confirm.clone(), &seal)?;
        assert_eq!(accepted["status"], "accepted");
        assert_eq!(interact(&mut s, &c, &run, confirm, &seal)?, accepted);
        assert!(access(&mut s, &run, &c.member.id, None).is_err());
        let decision = s
            .work_control(WorkCommand::InteractionDecision { run })?
            .value;
        assert_eq!(decision["confirmed"], true);
        assert_eq!(decision["result"], reply);
        // A recorded submission intent does not complete or approve this order.
        let (_, board) = active(&s.db, &c.uid)?;
        assert_eq!(board.orders[board.index(&c.step_id)?].state, "RUNNING");
    }
    Ok(())
}

// As in the host scanner, a read-only run returns the same tree and
// seals the actual evidence or wait note. No archive bytes are needed.
fn workspace_seal(s: &mut Store, c: &Context, run: &str, reply: &Value) -> Result<Value> {
    let row = ledger(s, c, Op::Run(run.into(), RunOp::Inspect))?;
    let input = snapshots::record(&s.db, &c.uid, field(&row["claim"], "input")?)?;
    let evidence = sha256_hex(&json!([reply["evidence"], reply["note"]]).to_string());
    Ok(
        json!({"identity":row["identity"],"paths":[],"root":input.root,
        "artifact":null,"evidence_digest":evidence}),
    )
}

fn confirmation(
    s: &mut Store,
    actor: &str,
    run: &str,
    reply: &Value,
    observed: &Value,
) -> Result<Value> {
    let preview = interact_as(
        s,
        actor,
        run,
        json!({"action":"preview","result":reply}),
        observed,
    )?;
    assert_eq!(preview["status"], "preflight");
    Ok(json!({"action":"confirm","request_id":mint_random_hex(16)?,
        "review_id":preview["review_id"],"result":reply}))
}

fn capture(s: &mut Store, c: &Context, run: &str, reply: Value, seal: Value) -> Result<String> {
    let purpose = match field(&reply, "action")? {
        "wait" => "working",
        "submit" => "candidate",
        _ => unreachable!(),
    };
    s.work_control(WorkCommand::Stage {
        run: run.into(),
        result: reply,
    })?;
    let row = ledger(s, c, Op::Run(run.into(), RunOp::Seal(seal)))?;
    let claim = &row["claim"];
    let seal = &row["seal"];
    let snapshot = Snapshot {
        id: String::new(),
        uid: c.uid.clone(),
        root: field(seal, "root")?.into(),
        parents: vec![field(claim, "input")?.into()],
        purpose: purpose.into(),
        format: crate::snapshot::FORMAT.into(),
        created_ms: 0,
        source: Source {
            run: Some(run.into()),
            order_id: Some(field(claim, "order_id")?.into()),
            order_version: claim["order_version"].as_u64(),
            evidence: json!({"digest":seal["evidence_digest"]}),
            ..Default::default()
        },
    };
    let reserved = ledger(
        s,
        c,
        Op::Reserve {
            key: format!("run:{run}:{purpose}"),
            input: sha256_hex(&json!([claim, seal, purpose]).to_string()),
            snapshot: Box::new(snapshot),
        },
    )?;
    let output = field(&reserved, "id")?.to_owned();
    ledger(s, c, Op::Publish(output.clone()))?;
    ledger(
        s,
        c,
        Op::Run(
            run.into(),
            RunOp::Attach {
                output: output.clone(),
                artifact: None,
            },
        ),
    )?;
    Ok(output)
}

#[test]
fn joint_member_restricts_outbound_tools_for_the_whole_run() -> Result<()> {
    let _enabled = testing();
    let (mut s, c, _, _manager) = setup()?;
    let progress =
        json!({"action":"progress","request_id":mint_random_hex(16)?,"text":mint_random_hex(16)?});
    let run = claim(&mut s, &c, false)?;
    assert_eq!(
        interact(&mut s, &c, &run, progress.clone(), &Value::Null)?["status"],
        "recorded"
    );

    let (mut s, c, request, _manager) = setup()?;
    let (run, grant, packet) = begin(&mut s, &c, &request)?;
    let deny = |s: &mut Store| -> Result<()> {
        for req in [
            progress.clone(),
            json!({"action":"checkpoint","request_id":mint_random_hex(16)?}),
            json!({"action":"assistant.reserve","request_id":mint_random_hex(16)?}),
            json!({"action":"assistant.finish"}),
            json!({"action":"continuation"}),
            json!({"action":"skills"}),
            json!({"action":"submit_once","request_id":mint_random_hex(16)?,
                "result":{"action":"submit","evidence":mint_random_hex(16)?}}),
            json!({"action":"preview","result":{"action":"wait","note":mint_random_hex(16)?,
                "options":[]}}),
        ] {
            let error = interact(s, &c, &run, req, &json!({"retry_only":true})).unwrap_err();
            assert_eq!(error.code(), "invalid_work_tool_action");
        }
        for op in ["direct", "contacts", "notice"] {
            assert!(matches!(s.work_control(WorkCommand::DirectRun {
                run:run.clone(),actor:c.member.id.clone(),op:op.into(),
                request:json!({"action":"send"})
            }), Err(e) if e.code()=="run_operation_denied"));
        }
        assert!(!s
            .db
            .prepare("SELECT 1 FROM work_interactions WHERE run=?")?
            .exists([&run])?);
        Ok(())
    };
    deny(&mut s)?;
    access(&mut s, &run, &c.member.id, Some(packet))?;
    deny(&mut s)?;
    test_clock::at(c.expires_ms, || deny(&mut s))?;
    let _disabled = test_mode(false);
    deny(&mut s)?;
    assert_eq!(local(&mut s, &revoke(&c, &grant))?["state"], "revoked");
    deny(&mut s)?;
    Ok(())
}

#[test]
fn joint_member_cannot_publish_extra_fields_or_fallback_errors_when_disabled() -> Result<()> {
    let _enabled = testing();
    let (mut s, c, request, _manager) = setup()?;
    let approval = grant_request(&request, &local(&mut s, &request)?);
    let (run, grant, packet) = begin(&mut s, &c, &request)?;
    let observation = access(&mut s, &run, &c.member.id, Some(packet))?;
    let _disabled = test_mode(false);
    for operation in [&request, &approval] {
        assert_eq!(
            local(&mut s, operation).unwrap_err().code(),
            "joint_member_disabled"
        );
    }
    assert!(access(&mut s, &run, &c.member.id, None).is_err());
    let private = mint_random_hex(16)?;
    for bad in [
        json!({"action":"submit","evidence":private}),
        json!({"action":"submit","evidence":private,"passed":true,"verification_ref":observation["verification_ref"]}),
        json!({"action":"wait","note":private,"options":[private]}),
        json!({"action":"wait","note":private,"project_handoff":{"progress":private,"remaining":private,"verify":private}}),
        json!({"action":"wait","note":private,"actions":[]}),
        json!({"action":"wait","note":private,"knowledge":[]}),
    ] {
        let preview = json!({"action":"preview","result":bad});
        assert!(interact(
            &mut s,
            &c,
            &run,
            preview,
            &json!({"seal":mint_random_hex(32)?,"changed":0})
        )
        .is_err());
    }
    assert_eq!(local(&mut s, &revoke(&c, &grant))?["state"], "revoked");
    ledger(
        &mut s,
        &c,
        Op::Run(run.clone(), RunOp::Keep(private.clone())),
    )?;
    let finished = s.work_control(WorkCommand::Finish { run })?.value;
    assert_eq!(finished["state"], "FAILED");
    let (p, board) = active(&s.db, &c.uid)?;
    assert!(!board.view(&p, &c.leader.id).to_string().contains(&private));
    Ok(())
}

// Exercise the actual staging, snapshot ledger and final board transaction.
// The sealed read-only output has the same tree as the member's input. No
// real archive is created by this mailbox-only test.
#[test]
fn joint_member_final_delivery_requires_a_live_confirmed_observation() -> Result<()> {
    let _enabled = testing();
    for case in [
        "confirmed",
        "unconfirmed",
        "revoked",
        "different_seal",
        "exposed_key",
        "invalid_key",
        "wait",
        "direct_wait",
        "revoked_wait",
        "disabled_wait",
    ] {
        let (mut s, c, request, _manager) = setup()?;
        let (run, grant, packet) = begin(&mut s, &c, &request)?;
        let receipt = access(&mut s, &run, &c.member.id, Some(packet))?;
        let pause = matches!(
            case,
            "wait" | "direct_wait" | "revoked_wait" | "disabled_wait"
        );
        let _disabled = (case == "disabled_wait").then(|| test_mode(false));
        if case == "revoked_wait" {
            assert_eq!(local(&mut s, &revoke(&c, &grant))?["state"], "revoked");
        }
        let private = mint_random_hex(16)?;
        let reply = if pause {
            json!({"action":"wait","note":private})
        } else {
            json!({"action":"submit","evidence":private,
                "passed":true,"verification_ref":receipt["verification_ref"]})
        };
        let seal = workspace_seal(&mut s, &c, &run, &reply)?;
        if !matches!(case, "unconfirmed" | "direct_wait") {
            let hash = if case == "different_seal" {
                mint_random_hex(32)?
            } else {
                sha256_hex(&seal.to_string())
            };
            let observed = json!({"seal":hash,"changed":0});
            let confirm = confirmation(&mut s, &c.member.id, &run, &reply, &observed)?;
            let accepted = interact(&mut s, &c, &run, confirm.clone(), &observed)?;
            assert_eq!(accepted["status"], "accepted");
            assert!(accepted.get("request_id").is_none());
            assert!(accepted["ticket"].is_string());
            assert_eq!(interact(&mut s, &c, &run, confirm, &observed)?, accepted);
        }
        let output = capture(&mut s, &c, &run, reply.clone(), seal)?;
        if case == "revoked" {
            assert_eq!(local(&mut s, &revoke(&c, &grant))?["state"], "revoked");
        }
        if matches!(case, "exposed_key" | "invalid_key") {
            // Even the matching idempotency key must stay off a member
            // receipt. The private ledger still needs a valid key.
            let sql = if case == "exposed_key" {
                "UPDATE work_interactions SET receipt=json_set(receipt,'$.request_id',request_id)
                 WHERE run=? AND kind='confirm'"
            } else {
                "UPDATE work_interactions SET request_id='' WHERE run=? AND kind='confirm'"
            };
            assert_eq!(s.db.execute(sql, [&run])?, 1);
        }
        let finished = s
            .work_control(WorkCommand::Finish { run: run.clone() })?
            .value;
        let stored: Option<String> = s.db.query_row(
            "SELECT delivery FROM joint_member_grants WHERE run=?",
            [&run],
            |r| r.get(0),
        )?;
        if case == "confirmed" {
            assert_eq!(finished["state"], "SUBMITTED", "{finished}");
            let delivery: Value = decode(stored.unwrap())?;
            assert_eq!(delivery["verification_ref"], receipt["verification_ref"]);
            assert_eq!(delivery["output"], output);
            assert_eq!(delivery["matches"], true);
        } else if pause {
            assert_eq!(finished["state"], "WAITING", "{case} {finished}");
            assert!(stored.is_none());
        } else {
            assert_eq!(finished["error"], unavailable().code(), "{case}");
            assert!(stored.is_none());
        }
        if pause || case == "confirmed" {
            let (p, board) = active(&s.db, &c.uid)?;
            let step = &board.orders[board.index(&c.step_id)?];
            assert!(step.result.is_none());
            assert!(!step.note.contains(&private));
            assert!(!json!(step.handover).to_string().contains(&private));
            for actor in ["0", &c.leader.id, &c.member.id] {
                assert!(!board.view(&p, actor).to_string().contains(&private));
            }
            let sealed: String = s.db.query_row(
                "SELECT coalesce(result->>'evidence',result->>'note') FROM work_runs WHERE id=?",
                [&run],
                |r| r.get(0),
            )?;
            assert_eq!(sealed, private);
            let audit: String = s.db.query_row(
                "SELECT request FROM work_log WHERE request_id=?",
                [format!("internal:finish-{run}")],
                |r| r.get(0),
            )?;
            assert!(!audit.contains(&private));
            assert!(s.db.prepare("SELECT 1 FROM work_captures WHERE run=? AND state='skipped' AND reason='private_request'")?.exists([&run])?);
        }
        assert!(access(&mut s, &run, &c.member.id, None).is_err());
    }
    Ok(())
}
