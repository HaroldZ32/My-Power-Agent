//! Frozen selections and per-step checkpoints. Only the mailbox actor can
//! attach a private snapshot to a still-current order. No seat is occupied
//! while the snapshot worker is running.
use super::*;
use crate::snapshot::CompositionResult;

pub(super) mod single_review;

pub(in crate::store) fn initialize_compositions(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "snapshot_compositions")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE snapshot_compositions(
            id TEXT PRIMARY KEY, uid TEXT NOT NULL, plan TEXT NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('queued','building','conflict','ready','failed','stale')),
            step INTEGER NOT NULL, output TEXT NOT NULL, detail TEXT NOT NULL, created_ms INTEGER NOT NULL,
            FOREIGN KEY(uid,output) REFERENCES snapshots(uid,id));
         CREATE INDEX composition_state ON snapshot_compositions(state,uid);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::COMPOSITION_WRITER; 2],
    )?;
    tx.commit()
}

pub(in crate::store::work) fn inspect(db: &Connection, uid: &str, id: &str) -> Result<Value> {
    let mut row=db.query_row("SELECT plan,state,step,output,detail,created_ms FROM snapshot_compositions WHERE uid=? AND id=?",
        params![uid,id], |r|Ok(json!({"uid":uid,"id":id,"plan":stored_json(r.get(0)?)?,
            "state":r.get::<_,String>(1)?,"step":r.get::<_,u32>(2)?,"output":r.get::<_,String>(3)?,
            "detail":stored_json(r.get(4)?)?,"created_ms":r.get::<_,i64>(5)?})))
        .optional()?.ok_or_else(||Error::NotFound("integration_not_found".into()))?;
    let mut resolutions = row["plan"]["inherited"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    resolutions.extend(resolution::accepted(db, uid, id)?);
    row["resolutions"] = json!(resolutions);
    Ok(row)
}

// Do not trust a snapshot identifier from a Leader or a handoff. Either the
// exact delivered Run was sealed and accepted, or cutover proved a legacy SHA.
pub(super) fn member(db: &Connection, uid: &str, o: &Order) -> Result<Value> {
    let missing = || Error::Conflict("unproved_integration_source".into());
    if o.state != "ACCEPTED" || !o.issues.is_empty() || o.hold || o.approval {
        return conflict("integration_requires_acceptance");
    }
    let id = o.snapshot_id.as_deref().ok_or_else(missing)?;
    let snap = snapshots::record(db, uid, id)?;
    let base = if let Some(sha) = &o.commit {
        db.query_row(
            "SELECT baseline FROM snapshot_projects p JOIN snapshot_migrations m USING(uid)
            JOIN json_each(m.prepared,'$.mapping') j
            WHERE p.uid=? AND m.state='active' AND lower(j.key)=lower(?) AND j.value=?",
            params![uid, sha, id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(missing)?
    } else {
        let run = o.delivery_run.as_deref().ok_or_else(missing)?;
        let base = o.snapshot_base.as_ref().ok_or_else(missing)?;
        let proved: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshot_runs s JOIN work_runs w ON w.id=s.run
            WHERE s.uid=? AND s.run=? AND s.phase IN ('finished','cleaned') AND s.output=?
            AND w.order_id=? AND w.owner=? AND w.ended_ms IS NOT NULL
            AND json_extract(w.result,'$.action')='submit'
            AND json_extract(s.claim,'$.base')=? AND json_extract(s.claim,'$.order_version')=?)",
            params![
                uid,
                run,
                id,
                o.id,
                o.owner,
                base,
                snap.source
                    .order_version
                    .and_then(|n| i64::try_from(n).ok())
            ],
            |r| r.get(0),
        )?;
        if !proved
            || snap.purpose != "candidate"
            || snap.source.run.as_deref() != Some(run)
            || snap.source.order_id.as_deref() != Some(&o.id)
        {
            return Err(missing());
        }
        base.clone()
    };
    let mut proof = json!({"order_id":o.id,"owner":o.owner,"version":o.version,"run":o.delivery_run,
        "base":base,"snapshot_id":id,"commit":o.commit});
    if !o.prior_authors.is_empty() {
        proof["prior_authors"] = json!(o.prior_authors);
    }
    Ok(proof)
}

fn selection(b: &Board, target: &Order, kind: &str, selected: &[String]) -> Result<Vec<usize>> {
    if selected.is_empty()
        || selected.len() > b.orders.len()
        || selected.iter().collect::<BTreeSet<_>>().len() != selected.len()
    {
        return invalid("invalid_integration_selection");
    }
    let parent = if kind == "goal" {
        Some(target.id.as_str())
    } else {
        target.parent.as_deref()
    };
    // Explicit postorder traversal also handles a deeply nested diamond.
    // Work queue order may have changed since a dependency was created.
    let mut todo = selected
        .iter()
        .rev()
        .map(|id| (id, false))
        .collect::<Vec<_>>();
    let mut done = BTreeSet::new();
    let mut active = BTreeSet::new();
    let mut ordered = vec![];
    while let Some((id, expanded)) = todo.pop() {
        if done.contains(id) {
            continue;
        }
        let i = b.index(id)?;
        let o = &b.orders[i];
        if o.parent.as_deref() != parent
            || id == &target.id
            || o.resolution.is_some()
            || o.integration_check.is_some()
        {
            return invalid("wrong_parent");
        }
        if expanded {
            active.remove(id);
            done.insert(id);
            ordered.push(i);
        } else {
            if !active.insert(id) {
                return conflict("cyclic_integration");
            }
            todo.push((id, true));
            todo.extend(o.depends_on.iter().rev().map(|dep| (dep, false)));
        }
    }
    if kind == "goal"
        && target.implementation_assignment()
        && !ordered.iter().any(|&i| !b.orders[i].write_paths.is_empty())
    {
        return conflict("snapshot_delivery_required");
    }
    Ok(ordered)
}

pub(super) fn reviewed(o: &Order) -> Value {
    json!({"version":o.version,"owner":o.owner,"state":o.state,"run":o.delivery_run,
        "commit":o.commit,"snapshot_id":o.snapshot_id})
}

pub(super) fn reviews(b: &Board, root: &Order) -> Value {
    Value::Object(
        b.orders
            .iter()
            .filter(|child| {
                child.parent.as_ref() == Some(&root.id)
                    && matches!(child.state.as_str(), "SUBMITTED" | "ACCEPTED")
            })
            .map(|child| (child.id.clone(), reviewed(child)))
            .collect(),
    )
}

// A child may have been reworked and resubmitted while its parent was
// running or awaiting recovery. A pending wake is not authority to accept
// that unseen delivery. Check before any actions change the versions.
pub(super) fn validate_reviews(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    id: &str,
    run: &str,
    reply: &Value,
) -> Result<()> {
    let mut reviews = BTreeSet::new();
    for a in reply["actions"].as_array().into_iter().flatten() {
        if matches!(a["action"].as_str(), Some("accept" | "rework")) {
            reviews.insert(b.index(field(a, "id")?)?);
        }
    }
    // A root submission cites its accepted children even for a report
    // without a SHA. Other goals and unrelated board edits do not matter.
    if reply["action"] == "submit" {
        reviews.extend(b.orders.iter().enumerate().filter_map(|(i, c)| {
            (c.parent.as_deref() == Some(id) && c.state == "ACCEPTED").then_some(i)
        }));
    }
    if let Some(group) = reply.get("integrate").filter(|_| p.snapshot_id.is_some()) {
        let selected: Vec<String> = serde_json::from_value(group["orders"].clone())
            .map_err(|_| Error::Request("invalid_integration_selection".into()))?;
        reviews.extend(selection(b, &b.orders[b.index(id)?], "goal", &selected)?);
    }
    if !reviews.is_empty() {
        // This read and all effects share the completion transaction.
        // Never reconstruct a missing pre-upgrade claim from today's board.
        let seen = db
            .query_row(
                "SELECT coalesce(e.claim->'reviews','{}') FROM run_environments e
             JOIN project_instances i ON i.uid=e.claim->>'instance'
             WHERE e.run=? AND i.project=?",
                params![run, p.name],
                |row| stored_json(row.get(0)?),
            )
            .optional()?
            .unwrap_or_default();
        for i in reviews {
            let child = &b.orders[i];
            if child.parent.as_deref() != Some(id) {
                return invalid("wrong_parent");
            }
            let mut references = reply["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| {
                    a["id"] == child.id && matches!(a["action"].as_str(), Some("accept" | "rework"))
                })
                .filter_map(|a| a.get("review_ref"))
                .chain(reply.get("review_refs").and_then(|v| v.get(&child.id)))
                .peekable();
            if references.peek().is_some() {
                for reference in references {
                    inspection::validate(db, p, run, child, reference)?;
                }
            } else if seen[&child.id] != reviewed(child) {
                return conflict("stale_child_review");
            }
        }
    }
    Ok(())
}

// Called after validate_reviews and successful application of the whole
// batch. An accept can only transition SUBMITTED -> ACCEPTED, so a later
// wait on the same board cannot rearm the wake by citing an old check.
pub(super) fn finished_review(b: &Board, p: &ProjectRecord, root: &Order, reply: &Value) -> bool {
    let (Some(group), Some(actions)) = (&root.integration, reply["actions"].as_array()) else {
        return false;
    };
    if p.snapshot_id.is_none()
        || root.parent.is_some()
        || group["kind"] != "goal"
        || group["state"] != "ready"
        || root.reconciliation.is_some()
        || root.issue_wait
        || root.meeting_first
        || !b.blockers(root, p).is_empty()
        || ["options", "continue", "integrate", "hold"]
            .iter()
            .any(|k| reply.get(*k).is_some())
        || actions.iter().any(|a| a["action"] != "accept")
        || !actions.iter().any(|a| a["id"] == group["check_id"])
    {
        return false;
    }
    let children = b
        .orders
        .iter()
        .filter(|o| o.parent.as_ref() == Some(&root.id));
    let mut accepted = false;
    for child in children {
        if child.id == group["check_id"] {
            accepted = child.state == "ACCEPTED"
                && child.integration_check.as_ref().is_some_and(|c| {
                    c["passed"] == true
                        && c["target"] == root.id
                        && c["composition"] == group["id"]
                        && c["snapshot_id"] == group["snapshot_id"]
                        && c["revision"] == group["revision"]
                });
        } else if !matches!(child.state.as_str(), "ACCEPTED" | "CANCELLED" | "FAILED") {
            return false;
        }
    }
    accepted
}

fn enqueue(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    i: usize,
    kind: &str,
    selected: Vec<String>,
    options: &Value,
) -> Result<Value> {
    let uid = knowledge::uid(db, &p.name)?;
    let target = &b.orders[i];
    if !target.issues.is_empty() || target.hold || target.approval {
        return conflict("work_order_locked");
    }
    let (head, revision): (String, i64) = db.query_row(
        "SELECT head,revision FROM snapshot_projects WHERE uid=?",
        [&uid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut members = Vec::new();
    if kind == "goal" {
        if let Some(proof) = delivery::drift::input(db, &uid, &target.id)? {
            if proof["head"] != head || proof["revision"] != revision {
                return conflict("stale_external_input");
            }
            if !delivery::drift::requirements(&proof, options) {
                return conflict("external_verification_changed");
            }
            members.push(
                json!({"external":proof,"base":proof["base"],"snapshot_id":proof["snapshot_id"]}),
            );
        }
    }
    if !selected.is_empty() || members.is_empty() {
        for idx in selection(b, target, kind, &selected)? {
            members.push(member(db, &uid, &b.orders[idx])?);
        }
    }
    let id = mint_random_hex(16)?;
    let mut plan = json!({"target":target.id,"version":target.version,"owner":target.owner,
        "leader":b.leader,"kind":kind,"baseline":head,"revision":revision,"selected":selected,"members":members,
        "resolver":options["resolver"],"verifier":options["verifier"],"checks":options["checks"],
        "require_independent":kind=="goal" && (target.require_independent || flag(options,"independent")?)});
    if plan["members"][0]["external"]["resolver"].is_string() {
        plan["resolver"] = plan["members"][0]["external"]["resolver"].clone();
    }
    snapshots::pin(db, &uid, &head, "composition", &id)?;
    let inherited = resolution::inherit(db, b, &uid, &plan)?;
    for item in members.iter().chain(&inherited) {
        for key in ["base", "snapshot_id"] {
            snapshots::pin(db, &uid, field(item, key)?, "composition", &id)?;
        }
    }
    plan["inherited"] = json!(inherited);
    if plan["require_independent"] == true {
        let verifier = field(&plan, "verifier")?;
        if !inspection::independent(&plan, &inspection::authors(&plan, &Value::Null), verifier) {
            return conflict("independent_verification_required");
        }
    }
    db.execute(
        "INSERT INTO snapshot_compositions VALUES(?,?,?,'queued',0,?,'{}',?)",
        params![id, uid, plan.to_string(), head, now_ms()],
    )?;
    b.orders[i].integration = Some(json!({"id":id,"kind":kind,"state":"queued"}));
    inspect(db, &uid, &id)
}

pub(super) fn external(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    i: usize,
    options: &Value,
) -> Result<Value> {
    enqueue(db, p, b, i, "goal", Vec::new(), options)
}

pub(super) fn dependencies(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    i: usize,
) -> Result<Value> {
    let selected = b.orders[i].depends_on.clone();
    db.execute_batch("SAVEPOINT compose_dependencies")?;
    match enqueue(db, p, b, i, "dependency", selected, &Value::Null) {
        Ok(row) => {
            db.execute_batch("RELEASE compose_dependencies")?;
            let gate = admission::Gate::load(db, &p.name, b)?;
            if !gate.composition(b, &row["plan"]) {
                return conflict("composition_not_dispatched");
            }
            claim(db, &p.name, row)
        }
        Err(err @ Error::Storage(_)) => Err(err),
        Err(err) => {
            db.execute_batch("ROLLBACK TO compose_dependencies; RELEASE compose_dependencies")?;
            let target = &mut b.orders[i];
            target.state = "FAILED".into();
            target.note = err.code().into();
            target.version += 1;
            if let Some(pid) = target.parent.clone() {
                b.wake_parent(&pid);
            }
            Ok(json!({"blocked":err.code()}))
        }
    }
}

fn claim(db: &Connection, project: &str, mut row: Value) -> Result<Value> {
    if db.execute(
        "UPDATE snapshot_compositions SET state='building' WHERE id=? AND state='queued'",
        [field(&row, "id")?],
    )? != 1
    {
        return conflict("stale_integration");
    }
    row["state"] = json!("building");
    let job = json!({"project":project,"composition":row});
    Ok(job)
}

pub(super) fn next(db: &Connection) -> Result<Option<Value>> {
    // An unrelated queued composition must neither be claimed nor hide a
    // later eligible item. A multi-step build reacquires permission per step.
    let mut stmt=db.prepare(
        "SELECT i.project,c.uid,c.id FROM snapshot_compositions c JOIN project_instances i USING(uid)
         JOIN projects p ON p.name=i.project JOIN work_boards b ON b.project=p.name
         WHERE c.state='queued' AND p.status='active'
         AND NOT EXISTS(SELECT 1 FROM project_pauses s WHERE s.uid=c.uid)
         AND NOT EXISTS(SELECT 1 FROM snapshot_migrations m WHERE m.uid=c.uid AND m.state IN ('paused','prepared'))
         ORDER BY c.created_ms,c.id")?;
    let mut rows = stmt.query([])?;
    while let Some(record) = rows.next()? {
        let project: String = record.get(0)?;
        let uid: String = record.get(1)?;
        let id: String = record.get(2)?;
        let p = Store::query_project(db, &project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let mut b = Board::load(db, &p)?;
        // The single input was claimed atomically at preparation. A queued
        // job here was interrupted before completion. Do not reconstruct the
        // transient reservation or reread the candidate during recovery.
        if let Some(root) = b.orders.iter_mut().find(|o| {
            single_review::pending(o) && o.integration.as_ref().is_some_and(|g| g["id"] == id)
        }) {
            detach(db, &uid, root)?;
            resolution::retire(&mut b)?;
            b.version += 1;
            b.save(db, &project)?;
            return Ok(Some(json!({"stale":true})));
        }
        let gate = admission::Gate::load(db, &project, &b)?;
        let row = inspect(db, &uid, &id)?;
        if gate.composition(&b, &row["plan"]) {
            return claim(db, &project, row).map(Some);
        }
    }
    Ok(None)
}

pub(super) fn current(db: &Connection, b: &Board, o: &Order, row: &Value) -> Result<bool> {
    let plan = &row["plan"];
    let same: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshot_projects WHERE uid=? AND head=? AND revision=?)",
        params![
            field(row, "uid")?,
            field(plan, "baseline")?,
            plan["revision"].as_i64()
        ],
        |r| r.get(0),
    )?;
    // A prepared dependency input belongs to the order. Reassigning that
    // order must preserve its later working checkpoint. Normal seat, hold
    // and issue gates still apply on every claim. Goal selections, on the
    // other hand, always require the original selecting Leader.
    let input = plan["kind"] == "dependency" && row["state"] == "ready";
    if (!same && !input)
        || (!input
            && (plan["leader"] != json!(b.leader)
                || o.owner != plan["owner"]
                || !o.issues.is_empty()
                || o.hold
                || o.approval
                || o.integration.as_ref().is_some_and(|g| {
                    g.get("submission_version").is_some() && g["submission_version"] != o.version
                })
                || !b.seats.contains_key(&o.owner)))
        || matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED")
        || o.integration
            .as_ref()
            .is_none_or(|v| v["id"] != row["id"] || v["kind"] != plan["kind"])
        || o.id != plan["target"]
    {
        return Ok(false);
    }
    if let Some(verifier) = plan["verifier"].as_str() {
        if !b.seats.contains_key(verifier) || b.leader(verifier) {
            return Ok(false);
        }
        if row["state"] == "ready" {
            let Some(check_id) = o.integration.as_ref().and_then(|g| g["check_id"].as_str()) else {
                return Ok(false);
            };
            let check = &b.orders[b.index(check_id)?];
            if check.owner != verifier
                || check.state == "CANCELLED"
                || !check.issues.is_empty()
                || check.snapshot_base.as_deref() != row["output"].as_str()
                || check.integration_check.as_ref().is_none_or(|c| {
                    c["composition"] != row["id"] || c["snapshot_id"] != row["output"]
                })
            {
                return Ok(false);
            }
        }
    }
    let mut sources = plan["members"]
        .as_array()
        .ok_or_else(|| Error::Conflict("invalid_integration".into()))?
        .iter();
    if plan["kind"] == "goal" {
        let expected = delivery::drift::input(db, field(row, "uid")?, &o.id)?;
        if let Some(proof) = expected {
            let first = &plan["members"][0];
            if first["external"] != proof
                || first["base"] != proof["base"]
                || first["snapshot_id"] != proof["snapshot_id"]
                || proof["revision"] != plan["revision"]
                || !delivery::drift::requirements(&proof, plan)
                || proof["head"] != plan["baseline"]
            {
                return Ok(false);
            }
            sources.next();
        } else if plan["members"][0].get("external").is_some() {
            return Ok(false);
        }
    }
    let mut includes_implementation = false;
    for src in sources.chain(row["resolutions"].as_array().into_iter().flatten()) {
        let member = &b.orders[b.index(field(src, "order_id")?)?];
        includes_implementation |= member.resolution.is_none() && !member.write_paths.is_empty();
        if member.state != "ACCEPTED"
            || !member.issues.is_empty()
            || member.hold
            || member.approval
            || member.version != src["version"]
            || member.owner != src["owner"]
            || json!(member.delivery_run) != src["run"]
            || json!(member.snapshot_id) != src["snapshot_id"]
            || json!(member.commit) != src["commit"]
            || (member.commit.is_none() && json!(member.snapshot_base) != src["base"])
        {
            return Ok(false);
        }
    }
    Ok(plan["kind"] != "goal" || !o.implementation_assignment() || includes_implementation)
}

pub(super) fn check_input(db: &Connection, uid: &str, b: &Board, o: &Order) -> Result<()> {
    let group = o
        .integration
        .as_ref()
        .ok_or_else(|| Error::Conflict("requires_integration".into()))?;
    let row = inspect(db, uid, field(group, "id")?)?;
    if row["state"] == "conflict"
        && o.parent.is_none()
        && group["state"] == "conflict"
        && current(db, b, o, &row)?
    {
        return Ok(());
    }
    if row["state"] != "ready"
        || group["state"] != "ready"
        || group["snapshot_id"] != row["output"]
        || json!(o.snapshot_base) != row["output"]
        || !current(db, b, o, &row)?
    {
        return conflict("stale_integration");
    }
    Ok(())
}

// Never let a changed selection or assignment wedge the shared scheduler.
// Keep snapshots pinned for inspection, but detach superseded live inputs.
pub(super) fn detach(db: &Connection, uid: &str, o: &mut Order) -> Result<()> {
    if let Some(g) = o.integration.take() {
        if g["kind"] == single_review::KIND {
            single_review::forget(db, uid, o)?;
        }
        db.execute(
            "UPDATE snapshot_compositions SET state='stale' WHERE uid=? AND id=?",
            params![uid, field(&g, "id")?],
        )?;
        if o.run.is_some() {
            // Let Finish release the execution and retain its old evidence.
            o.integration = Some(json!({"id":g["id"],"kind":g["kind"],"state":"stale"}));
            return Ok(());
        }
        if !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED") {
            if o.state == "SUBMITTED" || o.state == "WAITING" && g["kind"] == "goal" {
                o.state = "READY".into();
            }
            o.snapshot_base = None;
            o.snapshot_id = None;
            o.artifact_id = None;
            o.handover = None;
            o.result = None;
            o.delivery_run = None;
            o.version += 1;
        }
    }
    Ok(())
}

pub(super) fn invalidate(db: &Connection, p: &ProjectRecord, b: &mut Board) -> Result<()> {
    if p.snapshot_id.is_none() {
        return Ok(());
    }
    let uid = knowledge::uid(db, &p.name)?;
    for i in 0..b.orders.len() {
        let o = &b.orders[i];
        let Some(group) = &o.integration else {
            continue;
        };
        if o.state == "ACCEPTED" {
            continue;
        }
        let row = inspect(db, &uid, field(group, "id")?)?;
        let revised = if row["state"] == "ready" {
            json!(o.snapshot_base) != row["output"]
        } else {
            (row["state"] != "conflict" || o.parent.is_some())
                && o.version != resolution::version(&row)
        };
        if group["state"] == "stale" || revised || !current(db, b, o, &row)? {
            detach(db, &uid, &mut b.orders[i])?;
        }
    }
    resolution::retire(b)
}

pub(super) fn complete(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    id: &str,
    completion: Completion<'_>,
    reply: &Value,
) -> Result<()> {
    let i = b.index(id)?;
    let o = &b.orders[i];
    let allowed = p.snapshot_id.is_some() && b.leader(actor) && o.parent.is_none();
    let citation = reply.get("integration_id");
    // An assignment to produce files cannot finish on the Leader's
    // read-only tree. Accepting a child does not put its files there.
    // This is checked in both the preview savepoint and the final commit.
    let implementation = allowed && o.implementation_assignment();
    if implementation
        && reply["action"] == "submit"
        && o.integration.as_ref().is_none_or(|g| {
            g["kind"] != "goal" || g["state"] != "ready" || !g["check_id"].is_string()
        })
    {
        return conflict("snapshot_delivery_required");
    }
    if let Some(req) = reply.get("integrate") {
        if !allowed
            || reply["action"] != "wait"
            || citation.is_some()
            || o.integration
                .as_ref()
                .is_some_and(|g| g["state"] != "ready")
            || req.as_object().is_none_or(|fields| {
                fields.keys().any(|k| {
                    !matches!(
                        k.as_str(),
                        "orders" | "resolver" | "verifier" | "checks" | "independent"
                    )
                })
            })
        {
            return invalid("invalid_integration_request");
        }
        let selected = serde_json::from_value(req["orders"].clone())
            .map_err(|_| Error::Request("invalid_integration_selection".into()))?;
        for key in ["resolver", "verifier"] {
            if req.get(key).is_some() {
                let member = field(req, key)?;
                if b.leader(member) || !b.seats.contains_key(member) {
                    return invalid("invalid_member");
                }
            }
        }
        if req.get("verifier").is_some() || req.get("checks").is_some() {
            field(req, "verifier")?;
            field(req, "checks")?;
        }
        if o.integration.is_some() {
            detach(db, &knowledge::uid(db, &p.name)?, &mut b.orders[i])?;
            b.orders[i].state = "WAITING".into();
            resolution::retire(b)?;
        }
        if implementation && !req["verifier"].is_string() {
            return conflict("snapshot_delivery_required");
        }
        enqueue(db, p, b, i, "goal", selected, req)?;
    } else if citation.is_some()
        || (reply["action"] == "submit"
            && o.integration.as_ref().is_some_and(|g| g["kind"] == "goal"))
    {
        if !allowed
            || reply["action"] != "submit"
            || o.integration.as_ref().is_none_or(|g| {
                g["kind"] != "goal" || g["state"] != "ready" || citation != Some(&g["id"])
            })
        {
            return conflict("integration_not_selected");
        }
        let uid = knowledge::uid(db, &p.name)?;
        check_input(db, &uid, b, o)?;
        let input = o.snapshot_base.as_deref().unwrap_or_default();
        let review = runs::inspect(db, &uid, completion.run())?;
        if review["claim"]["order_id"] != id
            || review["claim"]["input"] != input
            || review["claim"]["base"] != input
            || review["claim"]["write_paths"] != json!([])
        {
            return conflict("integration_delivery_mismatch");
        }
        match completion {
            // The service has scanned the read-only input. The Leader's
            // delivery will only exist after stopping the writer.
            Completion::Preflight(_) => {
                if review["phase"] != "prepared" {
                    return conflict("missing_workspace_preview");
                }
            }
            Completion::Final(run) => {
                let output =
                    snapshots::record(db, &uid, o.snapshot_id.as_deref().unwrap_or_default())?;
                if output.source.run.as_deref() != Some(run)
                    || output.parents != [input]
                    || output.root != snapshots::record(db, &uid, input)?.root
                {
                    return conflict("integration_delivery_mismatch");
                }
            }
        }
        if o.integration
            .as_ref()
            .is_some_and(|g| g["check_id"].is_string())
        {
            let preflight = matches!(completion, Completion::Preflight(_)).then_some(reply);
            let proof = promotion::verify(db, &uid, b, o, &review, preflight)?;
            let version = o.version;
            if let Some(g) = &mut b.orders[i].integration {
                g["verification"] = proof;
                g["submission_version"] = json!(version);
            }
        }
    }
    single_review::reserve(db, p, b, &b.orders[i], completion, reply)
}

pub(in crate::store::work) fn retry(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    id: &str,
) -> Result<Value> {
    let uid = knowledge::uid(db, &p.name)?;
    let row = inspect(db, &uid, id)?;
    let i = b.index(field(&row["plan"], "target")?)?;
    let o = &b.orders[i];
    if p.status != "active"
        || row["state"] != "failed"
        || o.version != resolution::version(&row)
        || !current(db, b, o, &row)?
    {
        return conflict("stale_integration");
    }
    db.execute(
        "UPDATE snapshot_compositions SET state='queued',detail=json_remove(detail,'$.reason') WHERE id=?",
        [id],
    )?;
    b.orders[i].integration = Some(json!({"id":id,"kind":row["plan"]["kind"],"state":"queued"}));
    Ok(json!({"id":id,"state":"queued"}))
}

pub(super) fn finish(
    db: &Connection,
    p: &ProjectRecord,
    uid: &str,
    id: &str,
    step: usize,
    result: CompositionResult,
) -> Result<ControlOutcome> {
    let row = inspect(db, uid, id)?;
    if row["state"] == "stale" {
        return Ok(ControlOutcome::plain(json!({"state":"stale"})));
    }
    if row["state"] != "building" || row["step"] != step {
        return conflict("stale_integration");
    }
    let plan = &row["plan"];
    let target = field(plan, "target")?;
    let mut b = Board::load(db, p)?;
    let i = b.index(target)?;
    let o = &b.orders[i];
    let mut output = field(&row, "output")?.to_owned();
    let mut progress = step;
    let mut detail = json!({"target_version":resolution::version(&row)});
    let pending = single_review::pending(o);
    let applicable = if pending {
        matches!(&result, CompositionResult::Saved(_)) && single_review::valid(db, p, &b, i, &row)?
    } else {
        current(db, &b, o, &row)?
    };
    let mut state = if o.version != resolution::version(&row) || !applicable {
        "stale"
    } else {
        match result {
            CompositionResult::Failed(reason) => {
                detail["reason"] = json!(reason);
                "failed"
            }
            CompositionResult::Conflict { input, paths } => {
                match resolution::open(db, &mut b, &row, &input, paths) {
                    Ok(receipt) => {
                        detail["conflict"] = receipt;
                        "conflict"
                    }
                    Err(err @ Error::Storage(_)) => return Err(err),
                    Err(err) => {
                        detail["reason"] = json!(err.code());
                        "failed"
                    }
                }
            }
            CompositionResult::Saved(snapshot) => {
                let s = snapshots::record(db, uid, &snapshot)?;
                if !resolution::matches(&row, &s, "integration")? {
                    return conflict("integration_output_mismatch");
                }
                output = snapshot;
                progress += 1;
                if plan["members"][progress].is_null() {
                    "ready"
                } else {
                    "queued"
                }
            }
        }
    };
    if state == "ready" && plan["verifier"].is_string() {
        match promotion::delegate(&mut b, &row, &output) {
            Ok(check) => {
                if pending {
                    let index = b.index(&check)?;
                    if let Some(context) = &mut b.orders[index].integration_check {
                        context[single_review::KIND] = json!(true);
                    }
                }
                detail["check_id"] = json!(check);
            }
            Err(err @ Error::Storage(_)) => return Err(err),
            Err(err) => {
                detail["reason"] = json!(err.code());
                output = field(&row, "output")?.to_owned();
                progress = step;
                state = "failed";
            }
        }
    }
    if pending && state != "ready" {
        state = "stale";
    }
    db.execute(
        "UPDATE snapshot_compositions SET state=?,step=?,output=?,detail=? WHERE id=?",
        params![state, progress as i64, output, detail.to_string(), id],
    )?;
    if state == "queued"
        || b.orders[i]
            .integration
            .as_ref()
            .is_none_or(|g| g["id"] != id)
    {
        return Ok(ControlOutcome::plain(json!({"state":state})));
    }
    let o = &mut b.orders[i];
    let mut group = json!({"id":id,"kind":plan["kind"],"state":state});
    if state == "conflict" {
        group["order_id"] = detail["conflict"]["order_id"].clone();
    }
    if state == "ready" {
        group["snapshot_id"] = json!(output);
        group["revision"] = plan["revision"].clone();
        if detail["check_id"].is_string() {
            group["check_id"] = detail["check_id"].clone();
            if pending {
                group["kind"] = json!(single_review::KIND);
            } else {
                o.state = "WAITING".into();
            }
        }
        o.snapshot_base = Some(output);
        o.snapshot_id = None;
        o.artifact_id = None;
    }
    if state == "stale" {
        if pending {
            single_review::forget(db, uid, o)?;
        }
        o.integration = None;
    } else {
        o.integration = Some(group.clone());
    }
    if matches!(state, "ready" | "stale") && plan["kind"] == "goal" && group["check_id"].is_null() {
        b.wake_parent(target);
    }
    b.version += 1;
    b.save(db, &p.name)?;
    Ok(changed(&p.name, group))
}

#[test]
fn finished_review_yields_once_without_accepting_an_older_failure() -> Result<()> {
    let mut store = Store::open(std::path::Path::new(":memory:"), 16, Default::default()).unwrap();
    store.execute_control(ControlCommand::CreateProject {
        name: "delta".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })?;
    let db = &store.db;
    let mut p = Store::query_project(db, "delta")?.unwrap();
    let uid = knowledge::uid(db, &p.name)?;
    let snapshot = mint_random_hex(16)?;
    p.snapshot_id = Some(snapshot.clone());
    let mut board = Board {
        enabled: true,
        leader: Some("8381".into()),
        ..Board::default()
    };
    for agent in ["8381", "8382"] {
        board
            .seats
            .insert(agent.into(), Seat::native("codex", None));
    }
    let root = board.create(
        "0",
        &json!({"outcome":"o","scope":"s","acceptance":"a","dispatch_intent":"execute"}),
    )?;
    board.create(
        "8381",
        &json!({"parent":root,"owner":"8382","outcome":"x","scope":"s","acceptance":"a"}),
    )?;
    board.orders[1].state = "FAILED".into();
    let composition = mint_random_hex(16)?;
    let check = promotion::delegate(
        &mut board,
        &json!({"id":composition,
        "plan":{"target":root,"leader":"8381","verifier":"8382","checks":"v","revision":1}}),
        &snapshot,
    )?;
    board.orders[0].integration = Some(json!({"id":composition,"state":"ready","kind":"goal",
        "revision":1,"snapshot_id":snapshot,"check_id":check}));
    board.orders[0].snapshot_base = Some(snapshot);
    board.orders[2].state = "RUNNING".into();
    board.apply(
        &p,
        "8382",
        &json!({"action":"submit","id":check,"passed":true,"evidence":"e"}),
    )?;
    board.orders[0].state = "RUNNING".into();
    let run = mint_random_hex(16)?;
    let claim = json!({"instance":uid,"reviews":reviews(&board,&board.orders[0])});
    db.execute(
        "INSERT INTO work_runs(id,project,owner,order_id,started_ms) VALUES(?,'delta','8381',?,1)",
        params![run, root],
    )?;
    db.execute(
        "INSERT INTO run_environments(run,claim) VALUES(?,?)",
        params![run, claim.to_string()],
    )?;
    let wait = json!({"action":"wait","note":"n"});
    let mut review = wait.clone();
    review["actions"] = json!([{"action":"accept","id":check,"note":"r"}]);
    let complete = |b: &mut Board, reply: &Value| {
        b.complete(db, &p, "8381", &root, Completion::Final(&run), reply)
    };
    for extra in [json!({"options":[]}), json!({"continue":false})] {
        let mut b = board.clone();
        let mut reply = review.clone();
        reply
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        complete(&mut b, &reply)?;
        assert_eq!(b.orders[0].state, "WAITING");
    }
    for state in ["RUNNING", "READY", "WAITING", "SUBMITTED", "DRAFT"] {
        let mut b = board.clone();
        b.orders[1].state = state.into();
        complete(&mut b, &review)?;
        assert_eq!(b.orders[0].state, "WAITING");
    }
    let mut rejected = board.clone();
    rejected.orders[2].integration_check.as_mut().unwrap()["passed"] = json!(false);
    assert_eq!(
        complete(&mut rejected, &review).unwrap_err().code(),
        "integration_checks_failed"
    );
    complete(&mut board, &review)?;
    assert_eq!(board.orders[0].state, "READY");
    assert!(!board.orders[0].pending);
    assert_eq!(board.orders[1].state, "FAILED");
    assert_eq!(board.orders[2].state, "ACCEPTED");
    board.apply(&p, "8381", &json!({"action":"start","id":root}))?;
    assert_eq!(
        board
            .apply(
                &p,
                "8381",
                &json!({"action":"submit","id":root,"evidence":"e"})
            )
            .unwrap_err()
            .code(),
        "unfinished_children"
    );
    complete(&mut board, &wait)?;
    assert_eq!(board.orders[0].state, "WAITING");
    Ok(())
}
