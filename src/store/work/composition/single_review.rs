//! Optional scheduling hint from the first Leader turn. The live board
//! never accepts a source during preparation. Losing this connection's
//! temporary table merely restores the ordinary Leader review.
use super::*;

pub(super) const KIND: &str = "single_review";

pub(in crate::store::work) fn pending(o: &Order) -> bool {
    o.integration.as_ref().is_some_and(|g| g["kind"] == KIND)
}

pub(in crate::store::work) fn provisional_check(o: &Order) -> bool {
    o.integration_check
        .as_ref()
        .is_some_and(|c| c[KIND] == true)
}

// The user still sees the two real orders. Shared board copies (including
// secretary replies and paired devices) carry no provisional attachment.
pub(in crate::store::work) fn redact(order: &mut Value) {
    if order["integration"]["kind"] == KIND || order["integration_check"][KIND] == true {
        if let Some(fields) = order.as_object_mut() {
            for key in [
                "integration",
                "integration_check",
                "snapshot_base",
                "snapshot_id",
                "artifact_id",
                "delivery_run",
                "handover",
                "result",
                "feedback",
            ] {
                fields.remove(key);
            }
        }
    }
}

fn enabled() -> bool {
    std::env::var("MPA_SINGLE_REVIEW").as_deref() == Ok("on")
}

fn ordinary(o: &Order) -> bool {
    o.owner_verified
        && !o.read_only
        && !o.require_independent
        && !o.approval
        && !o.hold
        && !o.meeting_first
        && !o.meeting_after
        && !o.meeting_decision
        && o.meeting_proposal.is_none()
        && o.meeting_review.is_none()
        && o.meeting_waits.is_empty()
        && o.staffing_waits.is_empty()
        && o.staffing_result.is_none()
        && o.issues.is_empty()
        && !o.issue_wait
        && o.verifying.is_none()
        && o.decisions.is_empty()
        && (o.questions.is_empty() || o.only_internal_wait())
        && o.depends_on.is_empty()
        && o.feedback.is_empty()
        && o.prior_authors.is_empty()
        && o.git_check.is_none()
        && o.handover.is_none()
        && o.merged_into.is_none()
        && o.reconciliation.is_none()
        && o.scope_request.is_null()
        && o.resolution.is_none()
}

fn eligible(db: &Connection, uid: &str, b: &Board, root: &Order) -> Result<bool> {
    if !enabled()
        || !b.enabled
        || root.integration_check.is_some()
        || root.input_baseline.is_some()
        || !root.implementation_assignment()
        || !b.leader(&root.owner)
        || !ordinary(root)
        || b.dispatch.reason(root).is_some()
        || b.blockers_for_status(root, "active")
            .iter()
            .any(|reason| reason != "integration:queued")
        || b.seats.len() != 2
        || !b.pending_runtimes.is_empty()
        || !b.runtime_errors.is_empty()
        || b.seats.keys().any(|id| !b.appointments.contains_key(id))
    {
        return Ok(false);
    }
    // Only a single dispatched item without other projects, dependencies
    // or live publication links. No inference from assignment prose.
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_dispatch d JOIN dispatch_items i USING(uid,source,slot)
         JOIN project_instances t USING(uid) JOIN projects p ON p.name=t.project
         WHERE d.uid=?1 AND d.order_id=?2 AND d.intent='execute' AND p.status='active'
         AND NOT EXISTS(SELECT 1 FROM dispatch_items x WHERE x.source=d.source AND x.slot<>d.slot)
         AND NOT EXISTS(SELECT 1 FROM project_links l WHERE ?1 IN(l.caller,l.provider))
         AND NOT EXISTS(SELECT 1 FROM project_issues x WHERE ?1 IN(x.caller,x.provider)))",
        params![uid, root.id],
        |r| r.get::<_, bool>(0),
    )? && delivery::drift::input(db, uid, &root.id)?.is_none())
}

pub(in crate::store::work) fn offer(
    db: &Connection,
    uid: &str,
    b: &Board,
    o: &Order,
) -> Result<bool> {
    Ok(enabled()
        && o.implementation_assignment()
        && o.integration.is_none()
        && b.orders.iter().all(|c| c.parent.as_ref() != Some(&o.id))
        && eligible(db, uid, b, o)?
        && !db
            .prepare("SELECT 1 FROM work_runs WHERE order_id=? AND ended_ms IS NOT NULL")?
            .exists([&o.id])?)
}

fn binding(b: &Board, root: &Order, child: &Order) -> String {
    sha256_hex(
        &json!([
            b.appointments,
            b.seats,
            b.dispatch.allowed,
            root.id,
            root.owner,
            root.outcome,
            root.scope,
            root.acceptance,
            root.write_paths,
            root.dispatch_scope,
            child.id,
            child.owner,
            child.outcome,
            child.scope,
            child.acceptance,
            child.write_paths
        ])
        .to_string(),
    )
}

pub(in crate::store::work) fn reserve(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    root: &Order,
    completion: Completion<'_>,
    reply: &Value,
) -> Result<()> {
    let Some(intent) = reply.get("single_review") else {
        return Ok(());
    };
    if !enabled() || !root.implementation_assignment() || p.snapshot_id.is_none() {
        return Ok(());
    }
    let Some([action]) = reply["actions"].as_array().map(Vec::as_slice) else {
        return Ok(());
    };
    let mut children = b
        .orders
        .iter()
        .filter(|o| o.parent.as_ref() == Some(&root.id));
    let Some(child) = children.next() else {
        return Ok(());
    };
    if action["action"] != "create"
        || children.next().is_some()
        || reply["action"] != "wait"
        || reply.get("options").is_some()
        || reply.get("integrate").is_some()
        || reply.get("continue").is_some()
        || reply.get("independent").is_some()
        || action.get("independent").is_some()
        || root.state != "WAITING"
        || root.integration.is_some()
        || root.planning
        || child.version != 1
        || child.state != "READY"
        || !ordinary(child)
        || child.write_paths.is_empty()
        || child.owner == root.owner
        || child.issuer != root.owner
        || child.input_baseline.is_some()
        || child.snapshot_base.is_some()
        || intent.as_object().is_none_or(|m| m.len() != 2)
        || intent["verifier"] != child.owner
        || field(intent, "checks").is_err()
    {
        return Ok(());
    }
    let uid = knowledge::uid(db, &p.name)?;
    if !eligible(db, &uid, b, root)? {
        return Ok(());
    }
    let Completion::Final(run) = completion else {
        return Ok(());
    };
    let first = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_runs w JOIN run_environments e ON e.run=w.id
          JOIN snapshot_projects s ON s.uid=e.claim->>'instance'
          WHERE s.uid=?1 AND w.id=?2 AND w.order_id=?3 AND w.owner=?4 AND w.ended_ms IS NULL
          AND e.claim->>'appointment'=?5 AND e.claim->>'owner_identity'=?6
          AND e.claim->>'baseline'=s.head AND e.claim->>'revision'=s.revision
          AND NOT EXISTS(SELECT 1 FROM work_runs r WHERE r.order_id=w.order_id AND r.id<>w.id))",
        params![
            uid,
            run,
            root.id,
            root.owner,
            b.appointments.get(&root.owner),
            b.owner_identity(root)
        ],
        |r| r.get::<_, bool>(0),
    )?;
    if !first {
        return Ok(());
    }
    let Ok(version) = i64::try_from(root.version) else {
        return Ok(());
    };
    db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS single_reviews(
        target TEXT PRIMARY KEY, plan_run TEXT NOT NULL, version INTEGER NOT NULL, child TEXT NOT NULL,
        binding TEXT NOT NULL, composition TEXT, submitted TEXT, policy INTEGER, admin_seq INTEGER)")?;
    db.execute(
        "INSERT INTO temp.single_reviews(target,plan_run,version,child,binding,policy,admin_seq)
         SELECT ?1,?2,?3,?4,?5,(SELECT version FROM secretary_service WHERE slot=1),
             (SELECT max(seq) FROM work_log WHERE project=?6 AND actor='0')",
        params![
            root.id,
            run,
            version,
            child.id,
            binding(b, root, child),
            p.name
        ],
    )?;
    Ok(())
}

fn present(db: &Connection) -> Result<bool> {
    Ok(enabled()
        && db
            .prepare(
                "SELECT 1 FROM sqlite_temp_master WHERE type='table' AND name='single_reviews'",
            )?
            .exists([])?)
}

// Recheck the original plan, the sole implementation Run and the current
// board together. No retries, restored checkpoints, new seats or new inputs.
// The projection is private to the two composition operations below. Its
// prospective member version is never a review, grant or board transition.
fn projection(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    i: usize,
) -> Result<Option<(Board, Value)>> {
    let root = &b.orders[i];
    if !present(db)? || !matches!(root.state.as_str(), "READY" | "RUNNING") {
        return Ok(None);
    }
    let uid = knowledge::uid(db, &p.name)?;
    let Ok(version) = i64::try_from(root.version) else {
        return Ok(None);
    };
    let reservation=db.query_row(
        "SELECT t.child,t.binding,t.submitted,w.result->'single_review'
         FROM temp.single_reviews t JOIN work_runs w ON w.id=t.plan_run
         JOIN run_environments e ON e.run=w.id JOIN snapshot_projects s ON s.uid=e.claim->>'instance'
         WHERE s.uid=?1 AND t.target=?2 AND t.version+?3=?4 AND t.composition IS ?5
         AND t.policy IS (SELECT version FROM secretary_service WHERE slot=1)
         AND t.admin_seq IS (SELECT max(seq) FROM work_log WHERE project=w.project AND actor='0')
         AND w.ended_ms IS NOT NULL AND w.owner=?6 AND e.claim->>'appointment'=?7
         AND e.claim->>'owner_identity'=?8 AND e.claim->>'baseline'=s.head AND e.claim->>'revision'=s.revision",
        params![uid,root.id,if root.state=="RUNNING"{2}else{1},version,
            root.integration.as_ref().and_then(|g|g["id"].as_str()),root.owner,
            b.appointments.get(&root.owner),b.owner_identity(root)],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?.map(stored_json).transpose()?,stored_json(r.get(3)?)?)))
        .optional()?;
    let Some((id, bound, frozen, intent)) = reservation else {
        return Ok(None);
    };
    let Some(source) = b.orders.iter().find(|o| o.id == id) else {
        return Ok(None);
    };
    let check = root
        .integration
        .as_ref()
        .and_then(|g| g["check_id"].as_str());
    if !eligible(db, &uid, b, root)?
        || !ordinary(source)
        || source.parent.as_ref() != Some(&root.id)
        || source.state != "SUBMITTED"
        || source.version != 3
        || source.owner != intent["verifier"]
        || source.commit.is_some()
        || source.run.is_some()
        || source.delivery_run.is_none()
        || !b.dispatch.order(b, source)
        || !b.blockers(source, p).is_empty()
        || !b.seats.contains_key(&source.owner)
        || b.leader(&source.owner)
        || b.orders.iter().any(|o| {
            o.parent.as_ref() == Some(&root.id) && o.id != id && Some(o.id.as_str()) != check
        })
        || binding(b, root, source) != bound
        || frozen.is_some_and(|s| s != reviewed(source))
    {
        return Ok(None);
    }
    let same=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM run_environments e JOIN snapshot_projects s ON s.uid=e.claim->>'instance'
         JOIN snapshot_runs r ON r.run=e.run
         WHERE s.uid=?1 AND e.run=?2 AND e.claim->>'owner_identity'=?3 AND e.claim->>'appointment'=?4
         AND e.claim->>'revision'=s.revision AND e.claim->>'input'=s.head AND r.claim->>'base'=s.head
         AND NOT EXISTS(SELECT 1 FROM work_runs w WHERE w.order_id=?5 AND w.id<>e.run))",
        params![uid,source.delivery_run,b.owner_identity(source),b.appointments.get(&source.owner),source.id],
        |r|r.get::<_,bool>(0))?;
    if !same {
        return Ok(None);
    }
    let mut copy = b.clone();
    if copy
        .apply(
            p,
            &root.owner,
            &json!({"action":"accept","id":id,"note":"projection"}),
        )
        .is_err()
    {
        return Ok(None);
    }
    if let Some(group) = &mut copy.orders[i].integration {
        group["kind"] = json!("goal");
    }
    Ok(Some((copy, intent)))
}

// A prepared candidate is deliberately unusable by ordinary check_input.
// Keep the live root READY. On rollback even an older scheduler can detach
// the mismatched kind and immediately resume the ordinary Leader review.
pub(in crate::store::work) fn prepare(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    i: usize,
) -> Result<Option<Value>> {
    let root = &b.orders[i];
    if !enabled()
        || !root.implementation_assignment()
        || root.integration.is_some()
        || p.snapshot_id.is_none()
    {
        return Ok(None);
    }
    let Some((mut copy, intent)) = projection(db, p, b, i)? else {
        return Ok(None);
    };
    let Some(source) = b
        .orders
        .iter()
        .find(|o| o.parent.as_ref() == Some(&root.id))
    else {
        return Ok(None);
    };
    db.execute_batch("SAVEPOINT single_review")?;
    let result = enqueue(
        db,
        p,
        &mut copy,
        i,
        "goal",
        vec![source.id.clone()],
        &intent,
    )
    .and_then(|row| {
        if !b.dispatch.composition(b, &row["plan"]) || row["plan"]["inherited"] != json!([]) {
            return conflict("stale_integration");
        }
        claim(db, &p.name, row)
    });
    match result {
        Ok(job) => {
            let id = field(&job["composition"], "id")?;
            db.execute(
                "UPDATE temp.single_reviews SET composition=?,submitted=? WHERE target=?",
                params![id, reviewed(source).to_string(), root.id],
            )?;
            db.execute_batch("RELEASE single_review")?;
            b.orders[i].integration = Some(json!({"id":id,"kind":KIND,"state":"queued"}));
            Ok(Some(job))
        }
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => {
            db.execute_batch("ROLLBACK TO single_review; RELEASE single_review")?;
            Ok(None)
        }
    }
}

pub(super) fn valid(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    i: usize,
    row: &Value,
) -> Result<bool> {
    let Some((copy, intent)) = projection(db, p, b, i)? else {
        return Ok(false);
    };
    let plan = &row["plan"];
    if plan["verifier"] != intent["verifier"]
        || plan["checks"] != intent["checks"]
        || plan["require_independent"] != false
        || plan["members"][0]["base"] != plan["baseline"]
        || !current(db, &copy, &copy.orders[i], row)?
    {
        return Ok(false);
    }
    if row["state"] == "ready" {
        let root = &b.orders[i];
        let Some(group) = root.integration.as_ref() else {
            return Ok(false);
        };
        let check = &b.orders[b.index(field(group, "check_id")?)?];
        if group["state"] != "ready"
            || group["snapshot_id"] != row["output"]
            || json!(root.snapshot_base) != row["output"]
            || group["revision"] != plan["revision"]
            || check.parent.as_ref() != Some(&root.id)
            || !ordinary(check)
            || !provisional_check(check)
            || !check.write_paths.is_empty()
            || !b.dispatch.order(b, check)
            || !b.blockers(check, p).is_empty()
            || check
                .integration_check
                .as_ref()
                .is_none_or(|v| v["independent"] != false || v["target"] != root.id)
        {
            return Ok(false);
        }
        return Ok(matches!(
            (check.state.as_str(), check.version),
            ("READY", 1) | ("RUNNING", 2) | ("SUBMITTED", 3)
        ));
    }
    Ok(row["state"] == "building")
}

pub(in crate::store::work) fn defer(b: &Board, root: &Order, p: &ProjectRecord) -> bool {
    pending(root)
        && root.integration.as_ref().is_some_and(|g| {
            b.orders.iter().any(|o| {
                o.id == g["check_id"]
                    && (o.run.is_some()
                        || o.reconciliation.is_some()
                        || (enabled()
                            && matches!(o.state.as_str(), "READY" | "RUNNING")
                            && b.dispatch.order(b, o)
                            && b.blockers(o, p).is_empty()))
            })
        })
}

pub(in crate::store::work) fn admit(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    i: usize,
) -> Result<bool> {
    let order = &b.orders[i];
    let target = if order.integration_check.is_some() {
        b.index(order.parent.as_deref().unwrap_or_default())?
    } else {
        i
    };
    if !pending(&b.orders[target]) {
        // A superseded check may still have had a live Run or an unknown
        // receipt at detach. After recovery it need never be READY again.
        // Revisit it when its root comes up, before exposing a new review.
        let root = &b.orders[target];
        if p.snapshot_id.is_some() && root.parent.is_none() {
            for check in &b.orders {
                if check.parent.as_ref() == Some(&root.id)
                    && provisional_check(check)
                    && check.run.is_none()
                    && check.reconciliation.is_none()
                    && !matches!(check.state.as_str(), "ACCEPTED" | "CANCELLED")
                    && resolution::superseded(b, check)?
                {
                    resolution::retire(b)?;
                    return Ok(false);
                }
            }
        }
        return Ok(true);
    }
    let uid = knowledge::uid(db, &p.name)?;
    let root = &b.orders[target];
    let group = root.integration.as_ref().unwrap();
    if present(db)? {
        let row = inspect(db, &uid, field(group, "id")?)?;
        if valid(db, p, b, target, &row)?
            && (target != i
                || b.orders
                    .iter()
                    .any(|o| o.id == group["check_id"] && o.state == "SUBMITTED"))
        {
            return Ok(true);
        }
    }
    detach(db, &uid, &mut b.orders[target])?;
    resolution::retire(b)?;
    Ok(false)
}

// validate_reviews has authenticated every supplied reference on this Run.
// The shortcut additionally requires both explicit inspections, both accept
// transitions and the exact, still-current candidate in the same transaction.
pub(in crate::store::work) fn review(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    i: usize,
    reply: &Value,
) -> Result<()> {
    let root = &b.orders[i];
    if !pending(root) || reply["action"] != "submit" {
        return Ok(());
    }
    let group = root.integration.as_ref().unwrap();
    let row = inspect(db, &knowledge::uid(db, &p.name)?, field(group, "id")?)?;
    let actions = reply["actions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if actions.len() != 2
        || reply["integration_id"] != group["id"]
        || [&row["plan"]["members"][0]["order_id"], &group["check_id"]]
            .iter()
            .any(|id| {
                !actions.iter().any(|a| {
                    a["action"] == "accept" && &a["id"] == *id && a["review_ref"].is_string()
                })
            })
        || !valid(db, p, b, i, &row)?
    {
        return conflict("stale_child_review");
    }
    Ok(())
}

fn forget(db: &Connection, root: &Order) -> Result<()> {
    if present(db)? {
        db.execute("DELETE FROM temp.single_reviews WHERE target=?", [&root.id])?;
    }
    Ok(())
}

// Both preflight and Finish run in a rollback scope. Drop the speculative
// base before *any* non-submitting action can create or rebase a child. A
// check may be accepted only together with the actual source on submit.
pub(in crate::store::work) fn discard_before_actions(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    i: usize,
    reply: &Value,
) -> Result<bool> {
    let root = &b.orders[i];
    if !pending(root) || reply["action"] == "submit" {
        return Ok(false);
    }
    let check = &root.integration.as_ref().unwrap()["check_id"];
    if check.is_string()
        && reply["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|a| &a["id"] == check)
    {
        return conflict("stale_child_review");
    }
    let uid = knowledge::uid(db, &p.name)?;
    detach(db, &uid, &mut b.orders[i])?;
    resolution::retire(b)?;
    forget(db, &b.orders[i])?;
    Ok(true)
}

pub(in crate::store::work) fn settle(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    i: usize,
    reply: &Value,
    discarded: bool,
) -> Result<()> {
    let root = &b.orders[i];
    if pending(root) && reply["action"] == "submit" {
        let uid = knowledge::uid(db, &p.name)?;
        let group = root.integration.as_ref().unwrap();
        let row = inspect(db, &uid, field(group, "id")?)?;
        let expected = &row["plan"]["members"][0];
        let source = &b.orders[b.index(field(expected, "order_id")?)?];
        let check = b.index(field(group, "check_id")?)?;
        if member(db, &uid, source)? != *expected || b.orders[check].state != "ACCEPTED" {
            return conflict("stale_child_review");
        }
        if let Some(v) = b.orders[check]
            .integration_check
            .as_mut()
            .and_then(Value::as_object_mut)
        {
            v.remove(KIND);
        }
        b.orders[i].integration.as_mut().unwrap()["kind"] = json!("goal");
        forget(db, &b.orders[i])?;
    } else if discarded {
        // This hint is consumed once. A bare yield or a returned check
        // cannot leave the root waiting on a retired child forever.
        let root = &b.orders[i];
        if ["options", "integrate", "hold"]
            .iter()
            .all(|key| reply.get(*key).is_none())
            && b.blockers(root, p).is_empty()
            && !root.issue_wait
            && !b.orders.iter().any(|o| {
                o.parent.as_ref() == Some(&root.id)
                    && matches!(o.state.as_str(), "READY" | "RUNNING" | "WAITING" | "DRAFT")
            })
        {
            b.orders[i].pending = true;
        }
    }
    Ok(())
}

#[test]
fn single_review_discard_preserves_the_real_delivery_and_any_unknown_receipt() -> Result<()> {
    let mut store = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    store.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })?;
    let db = &store.db;
    let mut p = Store::query_project(db, "delta")?.unwrap();
    let snapshot = mint_random_hex(16)?;
    p.snapshot_id = Some(snapshot.clone());
    let mut board = Board {
        enabled: true,
        leader: Some("8381".into()),
        ..Board::default()
    };
    for id in ["8381", "8382"] {
        board.seats.insert(id.into(), Seat::native("codex", None));
    }
    let root = board.create(
        "0",
        &json!({"outcome":"o","scope":"s","acceptance":"a","dispatch_intent":"execute"}),
    )?;
    board.create(
        "8381",
        &json!({"parent":root,"owner":"8382","outcome":"x","scope":"s","acceptance":"a"}),
    )?;
    board.orders[1].state = "SUBMITTED".into();
    let id = mint_random_hex(16)?;
    let check = promotion::delegate(
        &mut board,
        &json!({"id":id,"plan":{"target":root,
        "leader":"8381","verifier":"8382","checks":"v","revision":1,"members":[{"owner":"8382"}]}}),
        &snapshot,
    )?;
    board.orders[0].integration =
        Some(json!({"id":id,"kind":KIND,"state":"ready","snapshot_id":snapshot,"check_id":check}));
    board.orders[0].snapshot_base = Some(snapshot);
    board.orders[2].integration_check.as_mut().unwrap()[KIND] = json!(true);
    for i in [0, 2] {
        let mut view = json!(board.orders[i]);
        redact(&mut view);
        assert!(
            view["integration"].is_null()
                && view["integration_check"].is_null()
                && view["snapshot_base"].is_null()
        );
        // Either order can occur first on a reordered board after restart.
        let mut resumed = board.clone();
        assert!(!admit(db, &p, &mut resumed, i)?);
        assert_eq!(resumed.orders[0].state, "READY");
        assert!(
            resumed.orders[0].integration.is_none() && resumed.orders[0].snapshot_base.is_none()
        );
        assert_eq!(resumed.orders[1].state, "SUBMITTED");
        assert_eq!(resumed.orders[2].state, "CANCELLED");
    }
    for waiting in [false, true] {
        let mut b = board.clone();
        b.orders[0].state = "RUNNING".into();
        b.orders[2].state = "SUBMITTED".into();
        let mut reply = json!({"action":"wait","id":root,"note":"n"});
        if waiting {
            reply["options"] = json!([]);
        }
        let discarded = discard_before_actions(db, &p, &mut b, 0, &reply)?;
        assert!(discarded);
        settle(db, &p, &mut b, 0, &reply, discarded)?;
        b.apply(&p, "8381", &reply)?;
        assert_eq!(b.orders[0].state, if waiting { "WAITING" } else { "READY" });
        assert_eq!(b.orders[0].reportable_question().is_some(), waiting);
        assert_eq!(b.orders[1].state, "SUBMITTED");
        assert_eq!(b.orders[2].state, "CANCELLED");
    }
    let mut pending_run = board.clone();
    pending_run.orders[2].run = Some(mint_random_hex(16)?);
    pending_run.orders[2].state = "RUNNING".into();
    assert!(defer(&pending_run, &pending_run.orders[0], &p));

    let mut reviewing = board.clone();
    reviewing.orders[0].state = "RUNNING".into();
    reviewing.orders[2].state = "SUBMITTED".into();
    let accept = json!({"action":"accept","id":check,"note":"n","review_ref":mint_random_hex(16)?});
    for actions in [
        json!([accept]),
        json!([{"action":"accept","id":reviewing.orders[1].id},accept]),
    ] {
        let r = json!({"action":"wait","id":root,"note":"n","actions":actions});
        assert!(discard_before_actions(db, &p, &mut reviewing, 0, &r).is_err());
        assert!(pending(&reviewing.orders[0]));
        assert_eq!(reviewing.orders[2].state, "SUBMITTED");
    }
    let create = json!({"action":"create","parent":root,"owner":"8382",
        "outcome":"x","scope":"s2","acceptance":"a"});
    let replacement = json!({"action":"wait","id":root,"note":"n","actions":[create]});
    assert!(discard_before_actions(
        db,
        &p,
        &mut reviewing,
        0,
        &replacement
    )?);
    assert!(reviewing.orders[0].snapshot_base.is_none());
    assert_eq!(reviewing.orders[2].state, "CANCELLED");
    let repair = reviewing.create("8381", &create)?;
    assert!(reviewing.orders[reviewing.index(&repair)?]
        .snapshot_base
        .is_none());
    board.orders[2].state = "WAITING".into();
    board.orders[2].reconciliation = Some(mint_random_hex(16)?);
    assert!(defer(&board, &board.orders[0], &p));
    board.orders[0].integration = None;
    resolution::retire(&mut board)?;
    assert_eq!(board.orders[2].state, "WAITING");
    assert!(board.orders[2].reconciliation.is_some());
    for state in ["SUBMITTED", "FAILED"] {
        let mut recovered = board.clone();
        recovered.orders[2].state = state.into();
        recovered.orders[2].reconciliation = None;
        assert!(!admit(db, &p, &mut recovered, 0)?);
        assert_eq!(recovered.orders[2].state, "CANCELLED");
        assert_eq!(recovered.orders[1].state, "SUBMITTED");
        assert!(admit(db, &p, &mut recovered, 0)?);
    }
    Ok(())
}
