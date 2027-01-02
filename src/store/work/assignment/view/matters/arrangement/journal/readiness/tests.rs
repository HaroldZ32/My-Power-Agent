//! Opaque ledger fixtures only. The probe uses real W15 grants and adoption
//! checks. No planner, conversation or worker is started.
use super::*;

fn snapshot(db: &Connection, uid: &str, purpose: &str, source: Value) -> Result<String> {
    let id = mint_random_hex(16)?;
    let record = json!({"id":id,"uid":uid,"format":crate::snapshot::FORMAT,
        "root":mint_random_hex(32)?,"parents":[],"purpose":purpose,"source":source,"created_ms":1});
    db.execute(
        "INSERT INTO snapshot_operations VALUES(?1,?2,?1,'',?3,'available',1)",
        params![id, uid, record.to_string()],
    )?;
    db.execute("INSERT INTO snapshots SELECT id,uid,intent->>'format',intent->>'root',
        intent->'parents',intent->>'purpose',intent->'source',1 FROM snapshot_operations WHERE id=?",
        [&id])?;
    Ok(id)
}

fn project(s: &mut Store, name: &str, seats: &[&str]) -> Result<(String, Board)> {
    s.execute_control(ControlCommand::CreateProject {
        name: name.into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })?;
    let db = &s.db;
    let uid = knowledge::uid(db, name)?;
    let base = snapshot(db, &uid, "baseline", json!({}))?;
    db.execute(
        "INSERT INTO snapshot_projects VALUES(?1,?2,?2,1,'{}')",
        params![uid, base],
    )?;
    let mut b = Board {
        enabled: true,
        leader: Some(seats[0].into()),
        ..Board::default()
    };
    for id in seats {
        b.seats.insert((*id).into(), Seat::native("codex", None));
        b.appointments.insert((*id).into(), mint_random_hex(16)?);
    }
    let root = b.create(
        "0",
        &json!({"scope":"s","outcome":"o","acceptance":"a","dispatch_intent":"execute"}),
    )?;
    let child = b.create(
        seats[0],
        &json!({"parent":root,"owner":seats[1],"work_kind":"read_only",
        "scope":"scope","outcome":"output","acceptance":"checks"}),
    )?;
    b.record_assignments(db)?;
    if name != "review" {
        let run = mint_random_hex(16)?;
        let candidate = snapshot(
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
                seats[1],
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
                candidate
            ],
        )?;
        let member = &mut b.orders[1];
        member.state = "ACCEPTED".into();
        member.delivery_run = Some(run);
        member.snapshot_id = Some(candidate);
        member.snapshot_base = Some(base.clone());
        let plan = json!({"kind":"goal","leader":seats[0],"owner":seats[0],"target":root,"revision":1,
            "baseline":base,"members":[composition::member(db,&uid,member)?]});
        let id = mint_random_hex(16)?;
        let output = snapshot(
            db,
            &uid,
            "integration",
            json!({"evidence":{"composition":id}}),
        )?;
        db.execute(
            "INSERT INTO snapshot_compositions VALUES(?,?,?,'ready',1,?,'{}',2)",
            params![id, uid, plan.to_string(), output],
        )?;
        b.orders[0].integration =
            Some(json!({"id":id,"kind":"goal","state":"ready","snapshot_id":output}));
        b.orders[0].snapshot_base = Some(output);
    }
    b.save(db, name)?;
    let p = Store::query_project(db, name)?.unwrap();
    Ok((uid, Board::load(db, &p)?))
}

fn source<'a>(uid: &'a str, board: &'a Board) -> Root<'a> {
    Root {
        uid,
        board,
        order: &board.orders[0],
    }
}

fn probe(db: &Connection, a: Root<'_>, b: Root<'_>, v: Root<'_>) -> Result<Value> {
    let before = db.total_changes();
    let check = json!({"inputs":["a","b"],"verifier_ref":"v"});
    let mut p = Page {
        roots: BTreeMap::from([("a", a), ("b", b), ("v", v)]),
        authors: BTreeMap::new(),
    };
    let view = p.check(db, &check)?;
    assert_eq!(db.total_changes(), before);
    for secret in [a.uid, b.uid, v.uid, &v.order.id, &v.board.orders[1].owner] {
        assert!(!view.to_string().contains(secret), "{view}");
    }
    Ok(view)
}

fn grant(db: &Connection, from: &str, to: &str, permissions: Value) -> Result<Value> {
    let caller = Store::query_project(db, from)?.unwrap();
    relation::edit(
        db,
        &caller,
        "0",
        &json!({"action":"relation.grant","provider":to,"module":"m",
        "applies_to":"v","permissions":permissions,"expires_ms":4102444800000_i64}),
    )
}

fn publish(
    db: &Connection,
    link: &Value,
    provider: Root<'_>,
    target: Root<'_>,
    environment: &str,
) -> Result<Value> {
    let p = Store::query_project(db, field(link, "provider")?)?.unwrap();
    let child = &target.board.orders[1];
    let snapshot = provider.order.snapshot_base.as_ref().unwrap();
    let digest = snapshots::record(db, provider.uid, snapshot)?.root;
    let step = json!({"expected_instance":target.uid,"version":target.board.version,"order_id":child.id,
        "order_version":child.version,"owner":child.owner});
    let issued = relation::evidence::request(
        db,
        &p,
        provider.uid,
        provider.board,
        &json!({
        "action":"relation.version.publish","expected_instance":provider.uid,"version":provider.board.version,
        "request_id":mint_random_hex(16)?,"relation":link["id"],"fields":["digest"],"expires_ms":4102444700000_i64,
        "source":{"kind":"candidate","order_id":provider.order.id,"order_version":provider.order.version,
            "snapshot_id":snapshot,"environment":environment,"input_digest":digest,"recipient":step}}),
    )?;
    let mut binding = step;
    binding["action"] = json!("relation.adoption.bind");
    binding["request_id"] = json!(mint_random_hex(16)?);
    binding["source"] = json!({"kind":"candidate","fields":["digest"],"id":issued["id"],
        "environment":environment,"input_digest":digest});
    Ok(binding)
}

#[test]
fn joint_readiness_rechecks_real_candidates_members_and_grants_without_executing() -> Result<()> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    for id in ["8211", "8212", "8213", "8214", "8215"] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })?;
    }
    let (u1, b1) = project(&mut s, "first", &["8211", "8212"])?;
    let (u2, b2) = project(&mut s, "second", &["8211", "8213"])?;
    let (uv, bv) = project(&mut s, "review", &["8214", "8215", "8212", "8213"])?;
    let (a, b, v) = (source(&u1, &b1), source(&u2, &b2), source(&uv, &bv));
    let db = &s.db;
    let review = Store::query_project(db, "review")?.unwrap();
    let bind = |request: &Value| relation::evidence::request(db, &review, &uv, &bv, request);
    grant(db, "first", "review", json!(["development"]))?;
    grant(db, "review", "second", json!(["receipt"]))?;
    let gaps = probe(db, a, b, v)?;
    for input in gaps["inputs"].as_array().unwrap() {
        assert_eq!(input["status"], "development_required");
        assert_eq!(input["fields"], json!(["digest"]));
    }
    assert!(gaps["eligible_members"].is_null());
    let link1 = grant(db, "review", "first", json!(["development"]))?;
    let link2 = grant(db, "review", "second", json!(["development"]))?;
    let missing = probe(db, a, b, v)?;
    assert_eq!(missing["eligible_members"], 1, "{missing}");
    assert_eq!(missing["inputs"][1]["status"], "candidate_grant_required");
    let env = mint_random_hex(32)?;
    let one = publish(db, &link1, a, v, &env)?;
    let adopt = probe(db, a, b, v)?;
    assert_eq!(adopt["inputs"][0]["status"], "adoption_required");
    assert_eq!(adopt["inputs"][0]["expires_ms"], 4102444700000_i64);
    bind(&one)?;
    let other = publish(db, &link2, b, v, &mint_random_hex(32)?)?;
    let old = bind(&other)?;
    assert_eq!(probe(db, a, b, v)?["state"], "environment_mismatch");
    bind(&publish(db, &link2, b, v, &env)?)?;
    assert_eq!(
        probe(db, a, b, v)?["inputs"][1]["status"],
        "scope_unverified"
    );
    bind(
        &json!({"action":"relation.adoption.cancel","id":old["id"],"expected_instance":uv,
        "version":bv.version,"request_id":mint_random_hex(16)?}),
    )?;
    let ready = probe(db, a, b, v)?;
    assert_eq!(ready["state"], "preflight_only", "{ready}");
    assert!(ready.get("passed").is_none() && !ready.to_string().contains(&env));

    let mut modified = bv.clone();
    modified
        .appointments
        .insert("8215".into(), mint_random_hex(16)?);
    assert_eq!(
        probe(db, a, b, source(&uv, &modified))?["inputs"][0]["status"],
        "candidate_grant_required"
    );
    let mut changed = b1.clone();
    changed.orders[1].prior_authors.insert("8215".into());
    let excluded = probe(db, source(&u1, &changed), b, v)?;
    assert_eq!(excluded["eligible_members"], 0);
    assert_eq!(excluded["recipient"], "no_independent_member");
    changed.orders[1].prior_authors = BTreeSet::from(["8214".into()]);
    assert_eq!(
        probe(db, source(&u1, &changed), b, v)?["reviewer"],
        "unavailable"
    );
    changed.orders[1].version += 1;
    assert!(probe(db, source(&u1, &changed), b, v)?["eligible_members"].is_null());

    // A replaced worker can have an earlier Run even when the accepted
    // delivery and the current child owner both name somebody else.
    let previous = mint_random_hex(16)?;
    db.execute(
        "INSERT INTO work_runs(id,project,owner,order_id,started_ms,ended_ms)
        VALUES(?,'first','8215',?,0,1)",
        params![previous, b1.orders[1].id],
    )?;
    db.execute(
        "INSERT INTO run_environments(run,claim) SELECT ?1,json_object('instance',?2,
        'owner_identity',identity) FROM person_profiles WHERE agent='8215'",
        params![previous, u1],
    )?;
    assert_eq!(probe(db, a, b, v)?["eligible_members"], 0);
    db.execute(
        "UPDATE run_environments SET claim=json_remove(claim,'$.owner_identity') WHERE run=?",
        [&previous],
    )?;
    assert!(probe(db, a, b, v)?["eligible_members"].is_null());
    relation::edit(
        db,
        &review,
        "0",
        &json!({"action":"relation.revoke","id":link1["id"]}),
    )?;
    assert_eq!(
        probe(db, a, b, v)?["inputs"][0]["status"],
        "development_required"
    );
    Ok(())
}
