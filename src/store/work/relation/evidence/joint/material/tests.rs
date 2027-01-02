//! Structured, disposable ledger fixtures. These tests issue real digest
//! grants and adoptions. No material, dialogue or model access is implied.
use super::*;
use crate::snapshot::material::Projection;
use crate::store::test_clock;

fn record(db: &Connection, uid: &str, purpose: &str, source: Value) -> Result<String> {
    let id = mint_random_hex(16)?;
    let parents = source["evidence"]["member"]["snapshot_id"].as_str();
    let value = json!({"id":id,"uid":uid,"format":crate::snapshot::FORMAT,
        "root":mint_random_hex(32)?,"parents":parents.as_slice(),"purpose":purpose,"source":source,"created_ms":1});
    db.execute(
        "INSERT INTO snapshot_operations VALUES(?1,?2,?1,'',?3,'available',1)",
        params![id, uid, value.to_string()],
    )?;
    db.execute("INSERT INTO snapshots SELECT id,uid,intent->>'format',intent->>'root',
        intent->'parents',intent->>'purpose',intent->'source',1 FROM snapshot_operations WHERE id=?",
        [&id])?;
    Ok(id)
}

fn setup(s: &mut Store, name: &str, leader: &str, member: &str, prepared: bool) -> Result<String> {
    s.execute_control(ControlCommand::CreateProject {
        name: name.into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })?;
    for id in [leader, member] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })?;
    }
    let db = &s.db;
    let uid = knowledge::uid(db, name)?;
    let base = record(db, &uid, "baseline", json!({}))?;
    db.execute(
        "INSERT INTO snapshot_projects VALUES(?1,?2,?2,1,'{}')",
        params![uid, base],
    )?;
    let mut b = Board {
        enabled: true,
        leader: Some(leader.into()),
        ..Default::default()
    };
    for id in [leader, member] {
        b.seats.insert(id.into(), Seat::native("codex", None));
        b.appointments.insert(id.into(), mint_random_hex(16)?);
    }
    let root = b.create(
        "0",
        &json!({"scope":"s","outcome":"o","acceptance":"a",
        "dispatch_intent":"execute"}),
    )?;
    let child = b.create(
        leader,
        &json!({"parent":root,"owner":member,
        "scope":"s","outcome":"o","acceptance":"a","work_kind":"read_only"}),
    )?;
    b.record_assignments(db)?;
    if prepared {
        let run = mint_random_hex(16)?;
        let output = record(
            db,
            &uid,
            "candidate",
            json!({"run":run,"order_id":child,"order_version":1}),
        )?;
        db.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms,result)
            VALUES(?,?,?,?,1,2,?)",
            params![
                run,
                name,
                member,
                child,
                json!({"action":"submit"}).to_string()
            ],
        )?;
        db.execute(
            "INSERT INTO run_environments(run,claim) VALUES(?,?)",
            params![
                run,
                json!({"instance":uid,"owner_identity":b.owner_identity(&b.orders[1])}).to_string()
            ],
        )?;
        db.execute(
            "INSERT INTO snapshot_runs(run,uid,claim,phase,output) VALUES(?,?,?,'finished',?)",
            params![
                run,
                uid,
                json!({"base":base,"order_version":1}).to_string(),
                output
            ],
        )?;
        let o = &mut b.orders[1];
        o.state = "ACCEPTED".into();
        o.delivery_run = Some(run);
        o.snapshot_id = Some(output);
        o.snapshot_base = Some(base.clone());
        let proof = composition::member(db, &uid, o)?;
        let version = b.orders[0].version;
        let plan = json!({"kind":"goal","leader":leader,"owner":leader,"target":root,
            "version":version,"revision":1,"baseline":base,"members":[proof]});
        let id = mint_random_hex(16)?;
        let snapshot = record(
            db,
            &uid,
            "integration",
            json!({"order_id":root,"order_version":version,
            "evidence":{"composition":id,"step":0,"member":proof}}),
        )?;
        db.execute(
            "INSERT INTO snapshot_compositions VALUES(?,?,?,'ready',1,?,'{}',2)",
            params![id, uid, plan.to_string(), snapshot],
        )?;
        b.orders[0].version += 1;
        b.orders[0].integration = Some(json!({"kind":"goal","state":"ready","id":id,
            "revision":1,"snapshot_id":snapshot}));
        b.orders[0].snapshot_base = Some(snapshot);
    }
    b.save(db, name)?;
    Ok(uid)
}

fn fixture(run: impl FnOnce(&Connection, ApprovedRead<'_>) -> Result<()>) -> Result<()> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 16, Default::default())?;
    let source = setup(&mut s, "source", "8231", "8232", true)?;
    let target = setup(&mut s, "review", "8233", "8234", false)?;
    let tx = s.db.transaction()?;
    let (provider, from) = active(&tx, &source)?;
    let (consumer, to) = active(&tx, &target)?;
    let link = relation::edit(
        &tx,
        &consumer,
        "0",
        &json!({"action":"relation.grant",
        "provider":"source","module":"m","applies_to":"v","permissions":["development"],
        "expires_ms":now_ms()+100_000}),
    )?;
    let order = &from.orders[0];
    let child = &to.orders[1];
    let snapshot = order.snapshot_base.as_deref().unwrap();
    let root = snapshots::record(&tx, &source, snapshot)?.root;
    let env = mint_random_hex(32)?;
    let mut step = json!({"expected_instance":target,"version":to.version,
        "order_id":child.id,"order_version":child.version,"owner":child.owner});
    let grant = relation::evidence::request(
        &tx,
        &provider,
        &source,
        &from,
        &json!({
        "action":"relation.version.publish","request_id":mint_random_hex(16)?,
        "expected_instance":source,"version":from.version,"relation":link["id"],
        "fields":["digest"],"expires_ms":now_ms()+50_000,"source":{"kind":"candidate",
        "order_id":order.id,"order_version":order.version,"snapshot_id":snapshot,
        "environment":env,"input_digest":root,"recipient":step}}),
    )?;
    step["action"] = json!("relation.adoption.bind");
    step["request_id"] = json!(mint_random_hex(16)?);
    step["source"] = json!({"kind":"candidate","id":grant["id"],"fields":["digest"],
        "environment":env,"input_digest":root});
    let adoption = relation::evidence::request(&tx, &consumer, &target, &to, &step)?;
    let selections = [Selection {
        path: "data.json".into(),
        projection: Projection::Json {
            fields: vec!["id".into()],
        },
    }];
    let authorization = mint_random_hex(32)?;
    run(
        &tx,
        ApprovedRead {
            provider_uid: &source,
            consumer_uid: &target,
            relation_id: field(&link, "id")?,
            grant_id: field(&grant, "id")?,
            adoption_id: field(&adoption, "id")?,
            order_id: &order.id,
            order_version: order.version,
            revision: 1,
            snapshot_id: snapshot,
            step_id: &child.id,
            step_version: child.version,
            environment: &env,
            input_digest: &root,
            selections: &selections,
            expires_ms: now_ms() + 10_000,
            authorization_digest: &authorization,
        },
    )
}

fn denied(db: &Connection, a: &ApprovedRead<'_>) {
    assert!(matches!(read_plan(db, a), Err(Error::Conflict(_))));
}

#[test]
fn joint_read_plan_pins_source_recipient_projection_and_expiry() -> Result<()> {
    test_clock::at(now_ms(), || {
        fixture(|db, a| {
            let before = db.total_changes();
            let plan = read_plan(db, &a)?;
            assert_eq!(plan.project, "source");
            assert_eq!(plan.uid, a.provider_uid);
            assert_eq!(plan.snapshot_id, a.snapshot_id);
            assert_eq!(plan.root, a.input_digest);
            assert_eq!(plan.revision, a.revision);
            assert_eq!(plan.integration_version + 1, a.order_version);
            assert_eq!(plan.selections, a.selections);
            assert_eq!(plan.expires_ms, a.expires_ms);
            assert_eq!(plan.authorization_digest, a.authorization_digest);
            let other = mint_random_hex(32)?;
            for bad in [
                ApprovedRead {
                    provider_uid: a.consumer_uid,
                    ..a
                },
                ApprovedRead {
                    consumer_uid: a.provider_uid,
                    ..a
                },
                ApprovedRead {
                    grant_id: &other,
                    ..a
                },
                ApprovedRead {
                    adoption_id: &other,
                    ..a
                },
                ApprovedRead {
                    relation_id: &other,
                    ..a
                },
                ApprovedRead {
                    order_id: a.step_id,
                    ..a
                },
                ApprovedRead {
                    snapshot_id: &other,
                    ..a
                },
                ApprovedRead {
                    step_id: a.order_id,
                    ..a
                },
                ApprovedRead {
                    order_version: a.order_version + 1,
                    ..a
                },
                ApprovedRead {
                    step_version: a.step_version + 1,
                    ..a
                },
                ApprovedRead { revision: 2, ..a },
                ApprovedRead {
                    environment: &other,
                    ..a
                },
                ApprovedRead {
                    input_digest: &other,
                    ..a
                },
                ApprovedRead {
                    selections: &[],
                    ..a
                },
                ApprovedRead {
                    expires_ms: now_ms() + 50_001,
                    ..a
                },
                ApprovedRead {
                    authorization_digest: "",
                    ..a
                },
            ] {
                denied(db, &bad);
            }
            test_clock::at(a.expires_ms, || denied(db, &a));
            assert_eq!(db.total_changes(), before);
            Ok(())
        })
    })
}

#[test]
fn joint_read_plan_rejects_multiple_adoptions_stale_claims_and_revocation() -> Result<()> {
    fixture(|db, a| {
        read_plan(db, &a)?;
        let (project, mut consumer) = active(db, a.consumer_uid)?;
        let child = &consumer.orders[1];
        let duplicate = relation::evidence::request(
            db,
            &project,
            a.consumer_uid,
            &consumer,
            &json!({
            "action":"relation.adoption.bind","request_id":mint_random_hex(16)?,
            "expected_instance":a.consumer_uid,"version":consumer.version,
            "order_id":child.id,"order_version":child.version,"owner":child.owner,
            "source":{"kind":"candidate","id":a.grant_id,"fields":["digest"],
            "environment":a.environment,"input_digest":a.input_digest}}),
        )?;
        denied(db, &a);
        relation::evidence::request(
            db,
            &project,
            a.consumer_uid,
            &consumer,
            &json!({
            "action":"relation.adoption.cancel","request_id":mint_random_hex(16)?,
            "expected_instance":a.consumer_uid,"version":consumer.version,"id":duplicate["id"]}),
        )?;
        read_plan(db, &a)?;
        db.execute_batch("SAVEPOINT claimed")?;
        consumer.orders[1].version += 1;
        consumer.orders[1].state = "RUNNING".into();
        consumer.save(db, &project.name)?;
        denied(db, &a);
        denied(
            db,
            &ApprovedRead {
                step_version: a.step_version + 1,
                ..a
            },
        );
        db.execute_batch("ROLLBACK TO claimed; RELEASE claimed")?;
        read_plan(db, &a)?;
        relation::edit(
            db,
            &project,
            "0",
            &json!({"action":"relation.revoke","id":a.relation_id}),
        )?;
        denied(db, &a);
        Ok(())
    })
}

#[test]
fn joint_read_plan_excludes_prior_contributors_and_changed_appointments() -> Result<()> {
    fixture(|db, a| {
        let (_, provider) = active(db, a.provider_uid)?;
        let (project, mut consumer) = active(db, a.consumer_uid)?;
        for who in ["8233", "8234"] {
            db.execute_batch("SAVEPOINT contribution")?;
            let run = mint_random_hex(16)?;
            db.execute(
                "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms)
                VALUES(?,'source',?,?,0,1)",
                params![run, who, provider.orders[1].id],
            )?;
            db.execute(
                "INSERT INTO run_environments(run,claim) SELECT ?1,json_object('instance',?2,
                'owner_identity',identity) FROM person_profiles WHERE agent=?3",
                params![run, a.provider_uid, who],
            )?;
            denied(db, &a);
            db.execute_batch("ROLLBACK TO contribution; RELEASE contribution")?;
        }
        read_plan(db, &a)?;
        consumer
            .appointments
            .insert("8234".into(), mint_random_hex(16)?);
        consumer.save(db, &project.name)?;
        denied(db, &a);
        Ok(())
    })
}
