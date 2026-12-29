//! Resident work is claimed by an authenticated captain, never by Next.
//! The project event bus is only a hint. Its durable counterpart and the
//! eventual receipt are bound to an instance and an exact person identity.
use super::*;

const KIND: &str = "resident_inbox";

fn identity(db: &Connection, agent: &str) -> Result<String> {
    Ok(db.query_row(
        "SELECT identity FROM person_profiles WHERE agent=?",
        [agent],
        |r| r.get(0),
    )?)
}

fn audience(agent: &str, identity: &str) -> String {
    sha256_hex(&json!([agent, identity]).to_string())
}

// Captains may check their inbox before the scheduler's asynchronous
// recovery. Restore old actionable notices before exposing the store, without
// saving a board, advancing its version, or changing an existing attempt.
pub(in crate::store) fn initialize_resident_inbox(db: &mut Connection) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    backfill(&tx).map_err(|error| match error {
        Error::Storage(sql) => sql,
        other => rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(other),
        ),
    })?;
    tx.commit()
}

fn backfill(db: &Connection) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT w.project FROM work_boards w JOIN projects p ON p.name=w.project
         WHERE p.status='active' AND NOT json_extract(w.body,'$.enabled')
         AND json_array_length(w.body,'$.orders')>0",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        if migration_pending(db, &name)? {
            continue;
        }
        let p = Store::query_project(db, &name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let board = Board::load(db, &p)?;
        enqueue(db, &knowledge::uid(db, &name)?, &p, &board)?;
        meetings::resident::sync(db, &name, &board)?;
    }
    Ok(())
}

fn enqueue(db: &Connection, uid: &str, p: &ProjectRecord, board: &Board) -> Result<()> {
    let targets = board.resident_targets(p);
    let mut identities = BTreeMap::new();
    for order in &board.orders {
        if let Some(owner) = targets.get(&order.id) {
            if !identities.contains_key(owner) {
                identities.insert(owner, identity(db, owner)?);
            }
            dispatch::OrderEvent {
                uid,
                order_id: &order.id,
                kind: KIND,
                object: &order.state,
                version: order.version,
                audience: &audience(owner, &identities[owner]),
            }
            .enqueue(db)?;
        }
    }
    Ok(())
}

pub(super) fn sync(db: &Connection, project: &str, board: &Board) -> Result<()> {
    if board.enabled || board.orders.is_empty() {
        return Ok(());
    }
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let uid = knowledge::uid(db, project)?;
    enqueue(db, &uid, &p, board)?;
    let live: BTreeSet<_> = board
        .orders
        .iter()
        .filter(|o| o.state == "RUNNING" && o.owner_verified)
        .map(|o| (&o.id, &o.owner))
        .collect();
    // A decision or reassignment made through another authenticated path
    // invalidates the old attempt too. It must never block a new owner.
    let mut stmt = db.prepare_cached(
        "SELECT run,order_id,owner FROM order_attempts
        WHERE uid=? AND ended_ms IS NULL AND run GLOB 'resident-*'",
    )?;
    let mut rows = stmt.query([&uid])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(1)?;
        let owner: String = row.get(2)?;
        if !live.contains(&(&id, &owner)) {
            let state = match board
                .orders
                .iter()
                .find(|o| o.id == id && o.owned_by(&owner))
                .map(|o| o.state.as_str())
            {
                Some("WAITING") => "waiting",
                Some("SUBMITTED" | "ACCEPTED" | "READY") => "completed",
                _ => "cancelled",
            };
            dispatch::end(db, &row.get::<_, String>(0)?, state)?;
        }
    }
    // A temporary stop leaves the same version pending. A changed assignment
    // or order version supersedes the old notice without sending it again.
    let mut pending = db.prepare_cached(
        "SELECT seq,order_id,version FROM order_events WHERE uid=? AND kind=? AND state='pending'",
    )?;
    let mut rows = pending.query(params![uid, KIND])?;
    let versions: BTreeMap<_, _> = board
        .orders
        .iter()
        .map(|o| (o.id.as_str(), o.version))
        .collect();
    while let Some(row) = rows.next()? {
        if versions.get(row.get::<_, String>(1)?.as_str()) != Some(&(row.get::<_, i64>(2)? as u64))
        {
            db.execute(
                "UPDATE order_events SET state='superseded',ack_ms=? WHERE seq=?",
                params![now_ms(), row.get::<_, i64>(0)?],
            )?;
        }
    }
    Ok(())
}

pub(super) fn pending(
    db: &Connection,
    p: &ProjectRecord,
    board: &Board,
    agent: &str,
) -> Result<bool> {
    if board.enabled || board.dispatch.paused() {
        return Ok(false);
    }
    let uid = knowledge::uid(db, &p.name)?;
    let who = identity(db, agent)?;
    let key = audience(agent, &who);
    let targets = board.resident_targets(p);
    let mut st=db.prepare_cached("SELECT EXISTS(SELECT 1 FROM order_events
        WHERE uid=? AND order_id=? AND kind=? AND object=? AND version=? AND audience=? AND state='pending')")?;
    for o in &board.orders {
        if targets.get(&o.id).is_some_and(|id| id == agent)
            && st.query_row(
                params![uid, o.id, KIND, o.state, o.version as i64, key],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(true);
        }
        if o.state=="RUNNING" && o.run.is_none() && o.owned_by(agent)
            && board.dispatch.reason(o).is_none() && board.blockers(o,p).is_empty()
            && db.query_row("SELECT EXISTS(SELECT 1 FROM order_attempts
                WHERE uid=? AND order_id=? AND owner=? AND identity=? AND ended_ms IS NULL AND run GLOB 'resident-*')",
                params![uid,o.id,agent,who],|r|r.get::<_,bool>(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn claim(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    actor: &str,
    o: &Order,
) -> Result<String> {
    if b.enabled || !o.owned_by(actor) || !p.members.iter().any(|m| m.agent_id == actor) {
        return invalid("requires_resident_owner");
    }
    let uid = knowledge::uid(db, &p.name)?;
    let who = identity(db, actor)?;
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_attempts WHERE owner=?1 AND ended_ms IS NULL)
        OR EXISTS(SELECT 1 FROM work_runs WHERE owner=?1 AND ended_ms IS NULL)",
        [actor],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("agent_already_running");
    }
    let run = format!("resident-{}", mint_random_hex(16)?);
    let round = db.query_row(
        "SELECT coalesce(max(round),0)+1 FROM order_attempts WHERE uid=? AND order_id=?",
        params![uid, o.id],
        |r| r.get::<_, i64>(0),
    )?;
    if db.execute("UPDATE order_events SET state='claimed',visible_ref=?,ack_ms=?
        WHERE uid=? AND order_id=? AND kind=? AND object='READY' AND version=? AND audience=? AND state='pending'",
        params![run,now_ms(),uid,o.id,KIND,o.version as i64,audience(actor,&who)])?!=1{
        return conflict("resident_notice_changed")
    }
    dispatch::Claim {
        run: &run,
        uid: &uid,
        order_id: &o.id,
        owner: actor,
        identity: &who,
        round: round as u64,
        input_version: o.version,
    }
    .begin(db)?;
    dispatch::observe(db, &run, dispatch::Observation::Connected)?;
    if o.dispatch_scope.is_some() {
        let member = current_member(p, actor)?;
        if member.workspace_path.is_empty() || member.branch_name.is_empty() {
            return conflict("missing_resident_workspace");
        }
        db.execute(
            "UPDATE order_attempts SET checkpoint=? WHERE run=?",
            params![
                json!({"appointment":member.hired_ms,"branch":member.branch_name}).to_string(),
                run
            ],
        )?;
    }
    Ok(run)
}

// Resident tools have a long-lived transport. Derive the effective write
// scope from the live receipt on every operation instead of trusting a
// project name, prompt, client-supplied order id or cached workspace.
pub(super) fn scope(db: &Connection, project: &str, agent: &str) -> Result<Value> {
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(db, &p)?;
    if b.enabled || !p.members.iter().any(|member| member.agent_id == agent) {
        return conflict("requires_resident_owner");
    }
    let uid = knowledge::uid(db, project)?;
    let who = identity(db, agent)?;
    let attempt: Option<(String, String)> = db
        .query_row(
            "SELECT run,order_id FROM order_attempts WHERE uid=? AND owner=? AND identity=?
         AND ended_ms IS NULL AND run GLOB 'resident-*'",
            params![uid, agent, who],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((run, id)) = attempt else {
        // The hub is shared by the whole instance. An unassigned peer must
        // not publish around another member's ceiling, even before the first
        // claim or after a reassignment. Keep independent Git for projects
        // without issued work. A dispatch-bound draft has a ceiling too.
        if b.orders
            .iter()
            .any(|o| o.state != "DRAFT" || o.dispatch_scope.is_some())
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM order_attempts
                WHERE uid=? AND owner=? AND identity=? AND run GLOB 'resident-*')",
                params![uid, agent, who],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(json!({"order":{"write_paths":[]}}));
        }
        return Ok(Value::Null);
    };
    let o = &b.orders[b.index(&id)?];
    if !o.owned_by(agent)
        || o.state != "RUNNING"
        || !b.dispatch.permits(o)
        || !matches!(p.status.as_str(), "active" | "paused")
    {
        return conflict("stale_order_attempt");
    }
    let writes: &[String] = if o.parent.is_some() && !o.read_only && !o.planning {
        &o.write_paths
    } else {
        &[]
    };
    let inputs = b
        .orders
        .iter()
        .filter(|d| o.depends_on.contains(&d.id) && d.state == "ACCEPTED")
        .map(|d| json!({"state":"ACCEPTED","commit":d.commit}))
        .collect::<Vec<_>>();
    let mut job = json!({"order_id":id,"instance":uid,"owner":agent,"run":run,"order":{"write_paths":writes},"dependencies":inputs});
    if let Some(bound) = &o.dispatch_scope {
        if b.dispatch.reason(o).is_some() || !b.blockers(o, &p).is_empty() {
            return conflict("work_order_locked");
        }
        let proof = checkpoint(db, &p, agent, &run)?;
        job["branch"] = proof["branch"].clone();
        job["appointment"] = proof["appointment"].clone();
        job["order"]["dispatch_scope"] = json!(bound);
        job["order"]["version"] = json!(o.version);
    }
    Ok(job)
}

fn current_member<'a>(p: &'a ProjectRecord, actor: &str) -> Result<&'a ProjectMemberRecord> {
    p.members
        .iter()
        .find(|m| m.agent_id == actor)
        .ok_or_else(|| Error::Conflict("stale_order_attempt".into()))
}

fn checkpoint(db: &Connection, p: &ProjectRecord, actor: &str, run: &str) -> Result<Value> {
    let member = current_member(p, actor)?;
    let record = db
        .query_row(
            "SELECT checkpoint FROM order_attempts WHERE run=? AND owner=? AND ended_ms IS NULL",
            params![run, actor],
            |r| r.get::<_, Option<String>>(0),
        )?
        .ok_or_else(|| Error::Conflict("stale_order_attempt".into()))?;
    let proof: Value = decode(record)?;
    if proof["appointment"] != member.hired_ms || proof["branch"] != member.branch_name {
        return conflict("stale_order_attempt");
    }
    Ok(proof)
}

// The Git gateway checkpoints its verified candidate before updating the
// hub. A crash after the update can therefore retry the same object. Only
// the second, confirmed checkpoint authorizes submitting the order.
pub(super) fn publication(
    db: &Connection,
    project: &str,
    job: &Value,
    base: &str,
    commit: &str,
    published: bool,
) -> Result<()> {
    let owner = field(job, "owner")?;
    let run = field(job, "run")?;
    if job["order"]["dispatch_scope"].is_null() || scope(db, project, owner)? != *job {
        return conflict("stale_order_attempt");
    }
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut proof = checkpoint(db, &p, owner, run)?;
    let digest = sha256_hex(&job.to_string());
    if published {
        if proof["candidate"] != commit || proof["grant"] != digest {
            return conflict("stale_order_attempt");
        }
        proof["commit"] = json!(commit);
    } else {
        if base == commit && (proof["candidate"] != commit || proof["grant"] != digest) {
            return conflict("no_resident_changes");
        }
        proof["candidate"] = json!(commit);
        proof["grant"] = json!(digest);
        proof["commit"] = Value::Null;
        if proof.get("baseline").is_none() {
            proof["baseline"] = json!(base);
        }
    }
    if db.execute(
        "UPDATE order_attempts SET checkpoint=? WHERE run=? AND ended_ms IS NULL",
        params![proof.to_string(), run],
    )? != 1
    {
        return conflict("stale_order_attempt");
    }
    Ok(())
}

pub(super) fn verify(
    db: &Connection,
    p: &ProjectRecord,
    actor: &str,
    o: &Order,
    req: &Value,
) -> Result<()> {
    let attempt:Option<String>=db.query_row("SELECT run FROM order_attempts
        WHERE uid=? AND order_id=? AND owner=? AND identity=? AND ended_ms IS NULL AND run GLOB 'resident-*'",
        params![knowledge::uid(db,&p.name)?,o.id,actor,identity(db,actor)?],|r|r.get(0)).optional()?;
    if attempt.is_none()
        || o.dispatch_scope.is_some() && req.get("attempt").is_none()
        || req
            .get("attempt")
            .is_some_and(|value| value.as_str() != attempt.as_deref())
    {
        return conflict("stale_order_attempt");
    }
    if o.dispatch_scope.is_some() {
        let proof = checkpoint(db, p, actor, field(req, "attempt")?)?;
        if req["action"] == "submit" && o.parent.is_some() && !o.write_paths.is_empty() {
            let current = scope(db, &p.name, actor)?;
            if !req["commit"].is_string()
                || proof["commit"] != req["commit"]
                || proof["grant"] != sha256_hex(&current.to_string())
            {
                return conflict("unverified_resident_commit");
            }
        }
    }
    Ok(())
}
