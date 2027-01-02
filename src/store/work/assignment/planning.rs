//! Private, manager-only handoff. The outbox owns delivery, a plan owns
//! business authority, and a host owns a local process. None implies another.
use super::*;
use facts::Record;
use outbox::delivery::{self, Target};
mod attention;
pub(in crate::store::work) use attention::{
    recover as recover_attention, refresh as refresh_attention,
};
mod host;
mod notice;
pub(in crate::store::work) mod questions;
mod queue;
pub(in crate::store::work) use notice::alerts;
pub(super) use notice::{acknowledge, alerts_for};
pub(super) use notice::{project, restored};
pub(in crate::store::work) use queue::runtime;
pub(super) use queue::{next, signal};

const PURPOSE: &str = "manager_plan";
const LEASE_MS: i64 = 300_000;

fn stale() -> Error {
    Error::Conflict("stale_assignment_attempt".into())
}

// The only in-flight effect we can disregard is this planning slot itself.
// Check the frozen recipient as well as live authority. A new grant alone
// cannot authorize transferring a previously out-of-scope brief.
fn route(db: &Connection, r: &Record, f: &Facts) -> Result<Option<Route>> {
    if !matches!(
        r.ceiling["capability"].as_str(),
        Some("manager_plan" | DISPATCH_V1 | CAPABILITY)
    ) || r.authority["capability"] != r.ceiling["capability"]
        || r.directory_only()
        || r.constraints["route"] == "leader"
        || !r.sources.is_empty() && !r.bound_creation()
    {
        return Ok(None);
    }
    let mut candidate = f.clone();
    if candidate.flight == InFlight::Planning {
        candidate.flight = InFlight::None;
    }
    if !matches!(candidate.route, Route::Manager | Route::Offline) {
        return Ok(None);
    }
    candidate.route = Route::Manager;
    if decide::decide(&candidate) != Step::Plan {
        return Ok(None);
    }
    let original = &r.authority["project"];
    let office = &r.ceiling["office"];
    if original["manager"] != office["agent"]
        || original["manager_epoch"] != office["epoch"]
        || !office["agent"].is_string()
        || !office["epoch"].is_number()
        || original["project_ref"] != json!(r.uid)
        || original["project"] != json!(r.project)
        || !db
            .prepare(
                "SELECT 1 FROM assignment_revisions a JOIN personal_turns t ON t.request_id=a.turn
            WHERE a.assignment_id=? AND a.revision=1 AND a.origin_node=? AND t.identity=?
            AND t.body->>'source'='local_human_composer' AND t.body->>'assignment_capability'=?",
            )?
            .exists(params![
                r.id,
                origin(db)?,
                r.audience,
                r.ceiling["capability"].as_str()
            ])?
        || (!dispatch_capable(&r.ceiling["capability"])
            && secretary::dispatch_access(
                db,
                field(original, "project")?,
                field(original, "project_ref")?,
            )?
            .is_none())
    {
        return Ok(None);
    }
    Ok(Some(f.route))
}

fn retire(db: &Connection, id: &str, time: i64) -> Result<()> {
    if let Some(attempt) = db
        .query_row(
            "SELECT attempt_id FROM assignment_plans
        WHERE assignment_id=? AND purpose=? AND attempt_id IS NOT NULL",
            params![id, PURPOSE],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        db.execute(
            "UPDATE assignment_attempts SET revoked_ms=coalesce(revoked_ms,?) WHERE attempt_id=?",
            params![time, attempt],
        )?;
        host::stop(db, &attempt, time)?;
    }
    db.execute("UPDATE assignment_plans SET attempt_id=NULL,node_id=NULL,valid_until_ms=NULL,lease_epoch=lease_epoch+1,
        generation=generation+1 WHERE assignment_id=? AND purpose=?",params![id,PURPOSE])?;
    db.execute(
        "UPDATE assignment_outbox SET state='done',receipt=json_object('superseded',1)
        WHERE kind='plan' AND assignment_id=? AND target->>'$.plan.purpose'=? AND state='pending'",
        params![id, PURPOSE],
    )?;
    Ok(())
}

pub(super) fn revised(db: &Connection, r: &Record) -> Result<()> {
    retire(db, &r.id, now_ms())?;
    db.execute(
        "UPDATE assignment_plans SET revision=?,failures=0,failure_key=NULL,retry_ms=NULL,paused=0
        WHERE assignment_id=? AND purpose=?",
        params![r.revision, r.id, PURPOSE],
    )?;
    db.execute("UPDATE chat_requests SET state='revoked' WHERE identity=? AND body->>'assignment_ref'=?
        AND body->>'assignment_revision'<? AND state IN ('pending','item_pending','deferred','item_deferred')",
        params![r.audience,r.id,r.revision])?;
    Ok(())
}

pub(super) fn advance(db: &Connection, r: &Record, f: &Facts) -> Result<()> {
    let route = route(db, r, f)?;
    let dispatch = issuance::route(r, f);
    if route.is_some() || dispatch == Some(Route::Offline) {
        db.execute("INSERT INTO assignment_plans(assignment_id,purpose,revision,generation,manager,manager_epoch,lease_epoch)
            VALUES(?,?,?,1,?,?,0) ON CONFLICT(assignment_id,purpose) DO NOTHING",
            params![r.id,PURPOSE,r.revision,r.ceiling["office"]["agent"].as_str(),r.ceiling["office"]["epoch"].as_i64()])?;
    }
    let time = now_ms();
    let Some((generation,active,paused,due,accepted))=db.query_row("SELECT p.generation,p.attempt_id IS NOT NULL,p.paused,p.retry_ms,
        coalesce(a.receipt->>'accepted',0) FROM assignment_plans p LEFT JOIN assignment_attempts a USING(attempt_id)
        WHERE p.assignment_id=? AND p.purpose=? AND p.revision=?",params![r.id,PURPOSE,r.revision],
        |row| Ok((row.get::<_,i64>(0)?,row.get::<_,bool>(1)?,row.get::<_,bool>(2)?,row.get::<_,Option<i64>>(3)?,row.get::<_,bool>(4)?))).optional()? else{return Ok(())};
    if f.proposal.is_some() || f.staffing_done {
        if dispatch == Some(Route::Offline) {
            notice::offline(db, r, time)?;
        } else if dispatch == Some(Route::Manager) {
            notice::restored(db, &r.id)?;
        }
        // The approved source is retained until a human revises it.
        if active
            && (!f.authorized
                || f.withdrawn
                || f.manager_changed
                || f.project != Binding::Bound
                || !matches!(f.route, Route::Manager | Route::Offline))
        {
            db.execute("UPDATE chat_requests SET state='revoked' WHERE identity=? AND body->>'assignment_ref'=?
                AND body->>'manager_proposal'=1 AND body->>'assignment_revision'=? AND state IN ('item_pending','item_deferred')",
                params![r.audience,r.id,r.revision])?;
            retire(db, &r.id, time)?;
        }
        return Ok(());
    }
    // A batch of questions owns this generation until its last valid
    // answer. Releasing the host, pausing or a model outage cannot lose it.
    if accepted && questions::waiting(db, r, f, route, time)? {
        return Ok(());
    }
    // Once accepted, a later profile outage does not retract the receipt.
    if accepted && route.is_some() {
        return Ok(());
    }
    if route != Some(Route::Manager) {
        if active || db.prepare("SELECT 1 FROM assignment_outbox WHERE kind='plan' AND assignment_id=? AND state='pending'")?.exists([&r.id])? {
            retire(db,&r.id,time)?;
        }
        if route == Some(Route::Offline) || dispatch == Some(Route::Offline) {
            notice::offline(db, r, time)?;
        } else if dispatch == Some(Route::Manager) {
            notice::restored(db, &r.id)?;
        }
        return Ok(());
    }
    notice::restored(db, &r.id)?;
    if !active && !paused && !db.prepare("SELECT 1 FROM assignment_hosts WHERE assignment_id=? AND purpose=? AND released_ms IS NULL")?.exists(params![r.id,PURPOSE])? {
        delivery::register(db,&r.id,&Target::Plan{revision:r.revision,generation,purpose:PURPOSE},due.unwrap_or(time))?;
    }
    Ok(())
}

// Retries are local to one immutable revision and one structured failure.
// Count malformed or missing decisions, not elapsed work or waiting for a lock.
fn failed(db: &Connection, id: &str, code: &str, field: &str, time: i64) -> Result<()> {
    let key = json!([code, field]).to_string();
    db.execute("UPDATE assignment_plans SET failures=CASE WHEN failure_key=?1 THEN failures+1 ELSE 1 END,
        failure_key=?1,paused=coalesce(failure_key=?1 AND failures>=2,0),
        retry_ms=?2+CASE WHEN failure_key=?1 THEN min(300000,5000*(1<<min(failures,6))) ELSE 5000 END
        WHERE assignment_id=?3 AND purpose=?4",params![key,time,id,PURPOSE])?;
    Ok(())
}

pub(super) fn recheck(db: &Connection, r: &Record) -> Result<()> {
    let version = secretary::Service::load(db)?.version();
    if db.prepare("SELECT 1 FROM assignment_plans p JOIN assignment_attempts a USING(attempt_id)
        JOIN assignment_outbox o ON o.assignment_id=p.assignment_id AND o.kind='plan' AND o.receipt->>'$.ticket.attempt'=p.attempt_id
        WHERE p.assignment_id=? AND p.purpose=? AND a.receipt IS NULL AND o.receipt->>'service_version' IS NOT ?")?
        .exists(params![r.id,PURPOSE,version])?{
        retire(db,&r.id,now_ms())?;
    }
    advance(db, r, &r.facts(db)?)
}
