//! Opaque protocol data only. Exercise the real assignment, manager,
//! issuance, proposal and digest grant writers on an isolated mailbox.
use super::*;
use crate::store::test_clock;
use personal::manager_queue::verification::test_enabled;
use relation::evidence::joint::access::approve;

const TEAMS: [(&str, &str, &str); 3] = [
    ("first", "8521", "8522"),
    ("second", "8523", "8524"),
    ("review", "8525", "8526"),
];

fn key() -> String {
    mint_random_hex(16).unwrap()
}

fn intake(
    s: &mut Store,
    verifier_model: Option<&str>,
    leader_model: Option<&str>,
) -> Result<(Value, Vec<Value>)> {
    s.secretary(&json!({"action":"profile","role":"secretary","version":0,
        "profile":{"harness":"pi","model":"fixture/bench"}}))?;
    s.secretary(&json!({"action":"profile","role":"manager","version":1,
        "profile":{"harness":"pi","model":"fixture/lead"}}))?;
    for id in ["8520", "8521", "8522", "8523", "8524", "8525", "8526"] {
        s.execute_control(ControlCommand::SpawnAgent {
            id: id.into(),
            name: id.into(),
            token_hash: sha256_hex(id),
            credentials_path: "/unused".into(),
        })?;
    }
    for (name, leader, member) in TEAMS {
        s.execute_control(ControlCommand::CreateProject {
            name: name.into(),
            location: "/unused".into(),
            hub_git_path: "/unused".into(),
        })?;
        let mut board = Board {
            enabled: true,
            leader: Some(leader.into()),
            ..Default::default()
        };
        for (id, model) in [(leader, leader_model), (member, verifier_model)] {
            let model = model.filter(|_| name == "review").map(str::to_owned);
            board.seats.insert(id.into(), Seat::native("codex", model));
            board.appointments.insert(id.into(), key());
        }
        board.save(&s.db, name)?;
        let uid = knowledge::uid(&s.db, name)?;
        s.db.execute(
            "UPDATE secretary_service SET
            policy=json_set(policy,'$.allow',json_array('create'),'$.roots.'||?1,'/unused'),
            bindings=json_set(bindings,'$.instances.'||?1,?2) WHERE slot=1",
            params![name, uid],
        )?;
    }
    s.director(
        &json!({"action":"appoint","agent":"8520","scope":"organization","epoch":0,"level":2}),
        None,
        None,
    )?;
    let home = s.secretary(&json!({"action":"personal.list"}))?.value;
    let turn = key();
    s.secretary(
        &json!({"action":"personal.send","dispatch_protocol":2,"text":key(),
        "request_id":turn,"to":home["peer"]["address"],"fingerprint":home["model"]["fingerprint"]}),
    )?;
    let t = s
        .secretary(&json!({"action":"personal.acquire","request_id":turn}))?
        .value;
    let mut items = Vec::new();
    for (i, (name, _, _)) in TEAMS.iter().enumerate() {
        let uid = knowledge::uid(&s.db, name)?;
        items.push(
            json!({"item":i+1,"goal":key(),"project_ref":uid,"intent":"execute",
            "constraints":{"work_kind":"read_only"}}),
        );
    }
    Ok((t, items))
}

pub(in crate::store::work) fn issue(s: &mut Store) -> Result<Value> {
    let (t, items) = intake(s, None, None)?;
    let mut members = Vec::new();
    for item in items {
        let a = s
            .secretary(&json!({"action":"personal.tool","tool":"assignment_create",
            "request_id":t["request_id"],"attempt":t["starts"],"actor":t["to"]["id"],
            "args":item}))?
            .value;
        members.push(
            json!({"assignment_ref":a["assignment_ref"],"operation_id":a["operation_id"],
            "revision":a["revision"],"required":true,"deliverable":key()}),
        );
    }
    for _ in 0..24 {
        let next = s.execute_control(ControlCommand::AdvanceAssignment)?.value;
        if next["due_ms"].as_i64().is_none_or(|ms| ms > now_ms()) {
            break;
        }
    }
    let mut phase = |op: &str, ticket: &Value| -> Result<Value> {
        let mut cmd = json!({"action":"manager.queue","phase":op,"ticket":ticket});
        if op == "tool" {
            cmd["actor"] = json!("8520");
            cmd["tool"] = json!("manager_submit");
            cmd["args"] = json!({"operation_id":ticket["operation_id"],
                "assignee_ref":ticket["assignee_ref"],"recommendation":"as_requested"});
        }
        Ok(s.secretary(&cmd)?.value)
    };
    for _ in 0..TEAMS.len() {
        let pending = phase("pending", &Value::Null)?;
        let info = phase("inspect", &pending[0])?;
        let ticket = &info["ticket"];
        phase("send", ticket)?;
        phase("tool", ticket)?;
        assert!(phase("finish", ticket)?["update"]["goal"].is_string());
    }
    Ok(
        json!({"action":"personal.arrangement.save","assignment_ref":members[0]["assignment_ref"],
        "operation_id":members[0]["operation_id"],"revision":1,"expected_revision":0,
        "request_id":key(),"purpose":key(),"members":members,"joint_checks":[{
        "inputs":[members[1]["assignment_ref"],members[0]["assignment_ref"]],
        "verifier_ref":members[2]["assignment_ref"]}]}),
    )
}

fn archive(db: &Connection, uid: &str, purpose: &str, source: Value) -> Result<String> {
    let id = key();
    let parents = source["evidence"]["member"]["snapshot_id"].as_str();
    let record = json!({"id":id,"uid":uid,"format":crate::snapshot::FORMAT,
        "root":mint_random_hex(32)?,"parents":parents.as_slice(),"purpose":purpose,"source":source,"created_ms":1});
    db.execute(
        "INSERT INTO snapshot_operations VALUES(?1,?2,?1,'',?3,'available',1)",
        params![id, uid, record.to_string()],
    )?;
    db.execute("INSERT INTO snapshots SELECT id,uid,intent->>'format',intent->>'root',
        intent->'parents',intent->>'purpose',intent->'source',1 FROM snapshot_operations WHERE id=?",
        [&id])?;
    Ok(id)
}

// Install sealed candidate metadata only. No archive bytes or execution
// evidence is inferred by the resolver from the synthetic file tree.
fn prepare(db: &Connection, name: &str, leader: &str, member: &str) -> Result<()> {
    let uid = knowledge::uid(db, name)?;
    let base = archive(db, &uid, "baseline", json!({}))?;
    db.execute(
        "INSERT INTO snapshot_projects VALUES(?1,?2,?2,1,'{}')",
        params![uid, base],
    )?;
    let project = Store::query_project(db, name)?.unwrap();
    let mut b = Board::load(db, &project)?;
    let root = b.orders[0].id.clone();
    b.orders[0].planning = false;
    b.orders[0].scope = key();
    b.orders[0].acceptance = key();
    b.orders[0].state = "WAITING".into();
    let child = b.create(
        leader,
        &json!({"parent":root,"owner":member,"work_kind":"read_only",
        "scope":key(),"outcome":key(),"acceptance":key()}),
    )?;
    b.record_assignments(db)?;
    if name != "review" {
        let run = key();
        let output = archive(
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
        let order = &mut b.orders[1];
        order.state = "ACCEPTED".into();
        order.delivery_run = Some(run);
        order.snapshot_id = Some(output);
        order.snapshot_base = Some(base.clone());
        let proof = composition::member(db, &uid, order)?;
        let version = b.orders[0].version;
        let plan = json!({"kind":"goal","leader":leader,"owner":leader,"target":root,"version":version,
            "revision":1,"baseline":base,"members":[proof]});
        let id = key();
        let merged = archive(
            db,
            &uid,
            "integration",
            json!({"order_id":root,"order_version":version,
            "evidence":{"composition":id,"step":0,"member":proof}}),
        )?;
        db.execute(
            "INSERT INTO snapshot_compositions VALUES(?,?,?,'ready',1,?,'{}',2)",
            params![id, uid, plan.to_string(), merged],
        )?;
        b.orders[0].version += 1;
        b.orders[0].state = "SUBMITTED".into();
        b.orders[0].integration = Some(json!({"kind":"goal","state":"ready","id":id,
            "snapshot_id":merged,"revision":1}));
        b.orders[0].snapshot_base = Some(merged);
    }
    b.save(db, name)
}

fn adopt(db: &Connection, from: &str, environment: &str, expires: i64) -> Result<Value> {
    let provider = Store::query_project(db, from)?.unwrap();
    let consumer = Store::query_project(db, "review")?.unwrap();
    let uid = knowledge::uid(db, from)?;
    let to = knowledge::uid(db, "review")?;
    let b = Board::load(db, &consumer)?;
    let source = Board::load(db, &provider)?;
    let child = &b.orders[1];
    let order = &source.orders[0];
    let snapshot = order.snapshot_base.as_deref().unwrap();
    let digest = snapshots::record(db, &uid, snapshot)?.root;
    let link = relation::edit(
        db,
        &consumer,
        "0",
        &json!({"action":"relation.grant","provider":from,
        "module":"m","applies_to":"v","permissions":["development"],"expires_ms":expires+1000}),
    )?;
    let mut step = json!({"expected_instance":to,"version":b.version,"order_id":child.id,
        "order_version":child.version,"owner":child.owner});
    let grant = relation::evidence::request(
        db,
        &provider,
        &uid,
        &source,
        &json!({
        "action":"relation.version.publish","expected_instance":uid,"version":source.version,
        "request_id":key(),"relation":link["id"],"fields":["digest"],"expires_ms":expires,
        "source":{"kind":"candidate","order_id":order.id,"order_version":order.version,
        "snapshot_id":snapshot,"environment":environment,"input_digest":digest,"recipient":step}}),
    )?;
    step["action"] = json!("relation.adoption.bind");
    step["request_id"] = json!(key());
    step["source"] = json!({"kind":"candidate","fields":["digest"],"id":grant["id"],
        "environment":environment,"input_digest":digest});
    relation::evidence::request(db, &consumer, &to, &b, &step)?;
    Ok(step)
}

pub(in crate::store::work) fn fixture(
    tx: &Transaction<'_>,
    request: &Value,
    expires: i64,
) -> Result<Context> {
    let who = address::role(tx, "0", "secretary", None)?.address.identity;
    super::super::request(tx, &who, request, true)?;
    candidates(tx, request, expires)
}

fn candidates(tx: &Transaction<'_>, request: &Value, expires: i64) -> Result<Context> {
    for (name, leader, member) in TEAMS {
        prepare(tx, name, leader, member)?;
    }
    let env = mint_random_hex(32)?;
    adopt(tx, "first", &env, expires)?;
    adopt(tx, "second", &env, expires)?;
    resolve(
        tx,
        field(request, "assignment_ref")?,
        1,
        field(request, "operation_id")?,
        1,
        0,
    )
}

// Keep the returned guard alive while checking the same manager selection.
// Both grants bind the unclaimed member step. No member Run is fabricated.
pub(in crate::store::work) fn managed_fixture(
    s: &mut Store,
) -> Result<(Value, Context, impl Drop)> {
    managed_fixture_with_model(s, None, None)
}

// Configure both verifier seats before issuance and both adoptions.
// Editing a live seat afterwards would invalidate the approved step.
pub(in crate::store::work) fn managed_fixture_with_model(
    s: &mut Store,
    verifier_model: Option<&str>,
    leader_model: Option<&str>,
) -> Result<(Value, Context, impl Drop)> {
    let guard = test_enabled(true);
    let (turn, items) = intake(s, verifier_model, leader_model)?;
    let members: Vec<_> = items
        .iter()
        .map(|item| json!({"item":item["item"],"required":true,"deliverable":key()}))
        .collect();
    let args = json!({"items":items,"arrangement":{"anchor_item":1,"purpose":key(),
        "members":members,"joint_checks":[{"inputs":[2,1],"verifier_item":3}]}});
    let (anchor, pin) = s.test_issue_joint_batch(turn, &args)?;
    let tx = s.db.transaction()?;
    let context = candidates(&tx, &anchor, now_ms() + 10 * 60_000)?;
    assert_eq!(context.manager_selection.as_deref(), Some(pin.as_str()));
    tx.commit()?;
    Ok((anchor, context, guard))
}

fn preview_request(anchor: &Value, context: &Context, expires: i64) -> Value {
    let inputs: Vec<_> = context
        .providers
        .iter()
        .map(|provider| {
            json!({
                "assignment_ref":provider.assignment_ref,
                "selections":[{"path":"value","projection":{"kind":"text"}}],
                "expected_digest":sha256_hex(&provider.assignment_ref)
            })
        })
        .collect();
    json!({
        "action":"relation.joint.preview","assignment_ref":anchor["assignment_ref"],
        "revision":1,"operation_id":anchor["operation_id"],"arrangement_revision":1,
        "check_index":0,"expected_instance":context.uid,"inputs":inputs,"expires_ms":expires
    })
}

#[test]
fn joint_preview_recognizes_the_original_manager_selection_before_claim() -> Result<()> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let (anchor, context, _manager) = managed_fixture(&mut s)?;
    let tx = s.db.transaction()?;
    let project = Store::query_project(&tx, "review")?.unwrap();
    let board = Board::load(&tx, &project)?;
    let member = &board.orders[board.index(&context.step_id)?];
    assert!(member.read_only && member.write_paths.is_empty());
    assert_eq!(member.state, "READY");
    assert!(member.run.is_none() && member.delivery_run.is_none());
    let request = preview_request(&anchor, &context, context.expires_ms);
    let before = tx.total_changes();
    let preview = approve(&tx, "review", &request)?;
    assert_eq!(preview["state"], "preview");
    assert_eq!(preview["manager_recommended"], true);
    assert_eq!(preview["providers"].as_array().unwrap().len(), 2);
    assert_eq!(preview["recipient"]["step_id"], context.step_id);
    assert!(preview.get("plans").is_none());
    let _off = test_enabled(false);
    assert!(approve(&tx, "review", &request)?
        .get("manager_recommended")
        .is_none());
    assert_eq!(tx.total_changes(), before);
    Ok(())
}

#[test]
fn joint_context_caps_material_approval_at_the_manager_deadline() -> Result<()> {
    let _manager = test_enabled(true);
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let anchor = issue(&mut s)?;
    let tx = s.db.transaction()?;
    let now = now_ms();
    let term = now + 10_000;
    let grants = now + 60_000;
    let context = fixture(&tx, &anchor, grants)?;
    assert_eq!(context.expires_ms, grants);
    assert!(context.manager_selection.is_none());
    let preview =
        |expires: i64| approve(&tx, "review", &preview_request(&anchor, &context, expires));
    let appoint = |expires: Option<i64>| {
        tx.execute(
            "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',?) WHERE slot=1",
            [expires],
        )
    };
    test_clock::at(now, || -> Result<()> {
        assert_eq!(preview(grants)?["manager_recommended"], false);
        appoint(Some(grants + 1000))?;
        assert!(preview(grants).is_ok());
        assert!(preview(grants + 1).is_err());
        appoint(Some(term))?;
        assert!(preview(now + 20_000).is_err());
        assert!(preview(term + 1).is_err());
        assert!(preview(term - 1).is_ok());
        test_clock::at(term - 1, || assert!(preview(term).is_ok()));
        test_clock::at(term, || assert!(preview(term + 1).is_err()));
        appoint(None)?;
        assert!(preview(term).is_err());
        Ok(())
    })
}

#[test]
fn joint_context_requires_live_issuance_exact_versions_and_one_independent_step() -> Result<()> {
    let mut s = Store::open(std::path::Path::new(":memory:"), 32, Default::default())?;
    let mut req = issue(&mut s)?;
    let anchor = field(&req, "assignment_ref")?.to_owned();
    let operation = field(&req, "operation_id")?.to_owned();
    let read = |db: &Connection| resolve(db, &anchor, 1, &operation, 1, 0);
    let denied = |db: &Connection| {
        assert!(matches!(read(db),Err(Error::Conflict(code)) if code=="arrangement_unavailable"));
    };
    let tx = s.db.transaction()?;
    let who = address::role(&tx, "0", "secretary", None)?.address.identity;
    super::super::request(&tx, &who, &req, true)?;
    denied(&tx);
    for (name, leader, member) in TEAMS {
        prepare(&tx, name, leader, member)?;
    }
    let env = mint_random_hex(32)?;
    let expires = now_ms() + 100_000;
    let mut step = adopt(&tx, "first", &env, expires)?;
    denied(&tx);
    tx.execute_batch("SAVEPOINT mismatch")?;
    adopt(&tx, "second", &mint_random_hex(32)?, expires + 1)?;
    denied(&tx);
    tx.execute_batch("ROLLBACK TO mismatch; RELEASE mismatch")?;
    adopt(&tx, "second", &env, expires + 1)?;
    let before = tx.total_changes();
    let context = read(&tx)?;
    assert_eq!(context.uid, knowledge::uid(&tx, "review")?);
    assert_eq!(context.verifier_ref, req["members"][2]["assignment_ref"]);
    assert_eq!(context.member.id, "8526");
    assert_eq!(context.leader.id, "8525");
    assert_ne!(context.member.identity, context.leader.identity);
    assert_eq!(context.step_id, step["order_id"]);
    assert_eq!(context.step_version, step["order_version"]);
    assert_eq!(context.environment, env);
    assert_eq!(context.expires_ms, expires);
    assert_eq!(context.providers.len(), 2);
    assert_eq!(context.providers[0].uid, knowledge::uid(&tx, "second")?);
    assert_eq!(context.providers[1].assignment_ref, anchor);
    assert_eq!(context.providers[1].grant_id, step["source"]["id"]);
    assert_eq!(context.digest.len(), 64);
    assert!(resolve(&tx, &anchor, 2, &operation, 1, 0).is_err());
    assert!(resolve(&tx, &anchor, 1, &key(), 1, 0).is_err());
    assert!(resolve(&tx, &anchor, 1, &operation, 1, 1).is_err());
    assert!(resolve(&tx, &anchor, 1, &operation, 2, 0).is_err());
    test_clock::at(expires, || denied(&tx));
    assert_eq!(tx.total_changes(), before);
    let review = Store::query_project(&tx, "review")?.unwrap();
    for reason in [
        "member",
        "leader",
        "duplicate",
        "another_step",
        "revoke",
        "reappoint",
        "accepted",
        "manager_term",
        "manager_expired",
        "manager_identity",
        "manager_operation",
        "manager_assignee",
        "session",
    ] {
        tx.execute_batch("SAVEPOINT changed")?;
        let mut board = Board::load(&tx, &review)?;
        match reason {
            "member" | "leader" | "accepted" => {
                let p = Store::query_project(&tx, "second")?.unwrap();
                let mut source = Board::load(&tx, &p)?;
                if reason == "accepted" {
                    source.orders[0].state = "ACCEPTED".into();
                } else {
                    let id = if reason == "member" { "8526" } else { "8525" };
                    source.orders[1].prior_authors.insert(id.into());
                }
                source.save(&tx, &p.name)?;
            }
            "duplicate" => {
                step["request_id"] = json!(key());
                relation::evidence::request(&tx, &review, &context.uid, &board, &step)?;
            }
            "another_step" => {
                board.create(
                    "8525",
                    &json!({"parent":context.root_id,"owner":"8526",
                    "work_kind":"read_only","scope":key(),"outcome":key(),"acceptance":key()}),
                )?;
                board.save(&tx, "review")?;
            }
            "revoke" => {
                relation::edit(
                    &tx,
                    &review,
                    "0",
                    &json!({"action":"relation.revoke",
                    "id":context.providers[0].relation_id}),
                )?;
            }
            "reappoint" => {
                board.appointments.insert("8525".into(), key());
                board.save(&tx, "review")?;
            }
            "manager_term" => {
                tx.execute("UPDATE director_manager SET epoch=epoch+1 WHERE slot=1", [])?;
            }
            "manager_expired" => {
                tx.execute(
                    "UPDATE director_manager SET policy=json_set(policy,'$.expires_ms',?) WHERE slot=1",
                    [now_ms()],
                )?;
            }
            "manager_identity" => {
                tx.execute(
                    "UPDATE person_profiles SET identity=? WHERE agent='8520'",
                    [key()],
                )?;
            }
            "manager_operation" | "manager_assignee" => {
                let (ticket, submission) = if reason == "manager_operation" {
                    ("$.ticket.operation_id", "$.submission.operation_id")
                } else {
                    ("$.ticket.assignee_ref", "$.submission.assignee_ref")
                };
                assert_eq!(
                    tx.execute(
                        "UPDATE dispatch_attempts SET receipt=json_set(receipt,?1,?3,?2,?3)
                     WHERE action='manager' AND operation=?4 AND state='completed'",
                        params![
                            ticket,
                            submission,
                            mint_random_hex(32)?,
                            field(&req["members"][2], "operation_id")?
                        ],
                    )?,
                    1
                );
            }
            _ => {
                tx.execute("UPDATE chat_sessions SET session=?", [key()])?;
            }
        }
        denied(&tx);
        tx.execute_batch("ROLLBACK TO changed; RELEASE changed")?;
        assert!(read(&tx)? == context);
    }
    req["expected_revision"] = json!(1);
    req["request_id"] = json!(key());
    req["joint_checks"][0]["verifier_ref"] = json!(anchor);
    super::super::request(&tx, &who, &req, true)?;
    denied(&tx);
    assert!(resolve(&tx, &anchor, 1, &operation, 2, 0).is_err());
    tx.commit()?;
    assert!(resolve(&s.db, &anchor, 1, &operation, 2, 0).is_err());
    Ok(())
}
