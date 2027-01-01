//! Manager proposals carry no appointment or issuance authority. The same
//! immutable assignment, office and attempt must still own a reviewed draft.
use super::*;
use facts::Record;
use personal::manager_seats;

pub(super) fn catalog(db: &Connection, r: &Record, env: &Value) -> Result<Value> {
    if r.ceiling["capability"] != CAPABILITY || !env["installed"].is_array() {
        return Ok(Value::Null);
    }
    let mut catalog = manager_seats::catalog(
        db,
        field(&r.authority["project"], "project")?,
        field(&r.authority["project"], "project_ref")?,
        env,
    )?;
    catalog["previous_seats"] = shown(db, r, true)?;
    Ok(catalog)
}

// An offered choice is not a grant. Only a new local execution assignment
// whose original leader was vacant can acquire this additional authority.
fn offer(db: &Connection, r: &Record) -> Result<Option<Value>> {
    use crate::secretary::APPOINTMENT_CONSENT_FORMAT as FORMAT;
    if r.intent != Intent::Execute
        || !r.needs_appointment
        || r.ceiling["appointment_consent_format"] != FORMAT
        || r.authority["appointment_consent_format"] != FORMAT
        || r.ceiling["project"]["leader"].is_string()
        || r.authority["project"]["leader"].is_string()
        || !matches!(
            r.constraints["work_kind"].as_str(),
            Some("read_only" | "change")
        )
        || r.creation.is_some() && !r.bound_creation()
    {
        return Ok(None);
    }
    let turn: String = db
        .query_row(
            "SELECT a.origin_turn FROM assignments a
        JOIN personal_turns p ON p.request_id=a.origin_turn AND p.identity=a.audience
        JOIN assignment_revisions first ON first.assignment_id=a.id AND first.revision=1
        WHERE a.id=?1 AND a.issuer='0' AND a.device='local' AND a.operation_id=?2 AND a.bound_uid=?3
          AND a.revision=?4 AND a.withdrawn_ms IS NULL AND a.needs_appointment=1
          AND p.body->>'source'='local_human_composer' AND p.body->>'appointment_consent_format'=?5
          AND p.body->>'$.model.origin'='secretary' AND first.turn=a.origin_turn
          AND first.authority=a.authority AND first.intent='execute' AND first.origin_node=?6",
            params![r.id, r.operation, r.uid, r.revision, FORMAT, origin(db)?],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::Conflict("stale_assignment_source".into()))?;
    let original = &r.authority["project"];
    let name = field(original, "project")?;
    let uid = field(original, "project_ref")?;
    let inbound = json!(crate::store::work::planning::project_paths(db, name)?
        .unwrap_or_else(|| vec![".".to_string()]));
    // A newly created project has no intake ACL. Its reviewed board and
    // creation receipt cap this single operation. Never widen a prior grant.
    let one_off = secretary::dispatch_access(db, name, uid)?.is_none();
    if !r.bound_creation() && (one_off || original["inbound"] != inbound) {
        return Ok(None);
    }
    Ok(Some(
        json!({"format":FORMAT,"source":"local_human_composer","operation_id":r.operation,
        "origin_turn":turn,"inbound":inbound,"goal_only":one_off}),
    ))
}

fn link(db: &Connection, r: &Record, generation: i64) -> Result<Value> {
    let leader = facts::leader(db, field(&r.authority["project"], "project_ref")?)?;
    proposal_link(db, r, generation, leader)
}

fn proposal_link(
    db: &Connection,
    r: &Record,
    generation: i64,
    leader: Option<(String, String)>,
) -> Result<Value> {
    let (turn, node): (String, String) = db.query_row(
        "SELECT turn,origin_node FROM assignment_revisions WHERE assignment_id=? AND revision=?",
        params![r.id, r.revision],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if node != origin(db)?
        || r.ceiling["capability"] != CAPABILITY
        || r.authority["capability"] != CAPABILITY
        || !(r.intent == Intent::Staff || r.intent == Intent::Execute && r.needs_appointment)
        || r.directory_only()
        || r.constraints["route"] == "leader"
        || !r.sources.is_empty() && !r.bound_creation()
    {
        return conflict("outside_appointment");
    }
    let mut link = json!({"assignment_ref":r.id,"assignment_revision":r.revision,"proposal_revision":generation,
        "turn":turn,"identity":r.audience,"session":r.authority["session"],"manager":r.ceiling["office"]["agent"],
        "manager_epoch":r.ceiling["office"]["epoch"],"project":r.project,"project_ref":r.uid,"goal":r.goal,
        "limits":r.constraints,"leader":leader.as_ref().map(|x|&x.0),"appointment":leader.as_ref().map(|x|&x.1)});
    if leader.is_none() {
        if let Some(execution) = offer(db, r)? {
            link["execution"] = execution;
        }
    }
    Ok(link)
}

pub(super) fn propose(db: &Connection, t: &Value, r: &Record, req: &Value) -> Result<Value> {
    let generation = t["generation"]
        .as_i64()
        .ok_or_else(|| Error::Conflict("stale_assignment_attempt".into()))?;
    let link = link(db, r, generation)?;
    if t["manager"] != link["manager"]
        || t["manager_epoch"] != link["manager_epoch"]
        || !req["platform"]["installed"].is_array()
    {
        return conflict("outside_appointment");
    }
    manager_seats::propose(
        db,
        &link,
        &req["args"]["seats"],
        &req["platform"],
        &roster(db, r, true)?,
    )
}

pub(in crate::store::work) fn verify(
    db: &Connection,
    proof: &Value,
    draft: &str,
    op: &str,
) -> Result<()> {
    let r = facts::load(db, field(proof, "assignment_ref")?)?;
    let f = r.facts(db)?;
    let generation = proof["proposal_revision"]
        .as_i64()
        .ok_or_else(|| Error::Conflict("stale_staffing_draft".into()))?;
    if link(db,&r,generation)?!=*proof || f.withdrawn || f.paused || !f.authorized || f.unknown
        || f.root || !matches!(f.route,Route::Manager|Route::Offline) || f.manager_changed || f.leader_changed
        || f.project!=Binding::Bound || f.question || f.question_closed || f.review || f.conflicting
        || !f.sources_ready || f.board_required || f.retired_host || f.flight!=InFlight::Approval
        || !db.prepare("SELECT 1 FROM assignment_plans p JOIN assignment_attempts a USING(attempt_id)
            WHERE p.assignment_id=? AND p.purpose='manager_plan' AND p.revision=? AND p.generation=?
              AND p.manager=? AND p.manager_epoch=? AND a.revoked_ms IS NULL AND a.sent_ms IS NOT NULL
              AND a.receipt->>'accepted'=1 AND a.receipt->>'$.proposal.draft_ref'=? AND a.receipt->>'$.proposal.operation_id'=?
              AND a.revision=p.revision AND a.manager=p.manager AND a.manager_epoch=p.manager_epoch
              AND a.assignment_id=p.assignment_id AND a.generation=p.generation")?
            .exists(params![r.id,r.revision,generation,proof["manager"].as_str(),proof["manager_epoch"].as_i64(),draft,op])? {
        return conflict("stale_manager_proposal");
    }
    Ok(())
}

pub(in crate::store::work) fn register(db: &Connection, q: &Value) -> Result<()> {
    if q["manager_proposal"] == true && !outbox::register(db, field(q, "assignment_ref")?)? {
        return conflict("stale_manager_proposal");
    }
    Ok(())
}

// Reconstruct the approved vacancy, never a new snapshot of today's roster.
// The caller separately compares the signed-in seat receipts with live facts.
pub(in crate::store::work) fn verify_execution(db: &Connection, card: &Value) -> Result<()> {
    let proof = &card["effect"]["proposal"];
    let r = facts::load(db, field(proof, "assignment_ref")?)?;
    let generation = proof["proposal_revision"]
        .as_i64()
        .ok_or_else(|| Error::Conflict("stale_manager_proposal".into()))?;
    if proposal_link(db, &r, generation, None)? != *proof {
        return conflict("assignment_grant_changed");
    }
    if !db.prepare(
        "SELECT 1 FROM assignment_attempts a JOIN assignment_plans p USING(attempt_id)
          WHERE a.assignment_id=?1 AND a.revision=?2 AND a.purpose='manager_plan'
            AND a.generation=?3 AND a.sent_ms IS NOT NULL AND a.revoked_ms IS NULL
            AND a.receipt->>'accepted'=1 AND a.receipt->>'$.proposal.operation_id'=?4
            AND a.receipt->>'$.proposal.draft_ref'=?5 AND a.manager=?6 AND a.manager_epoch=?7
            AND p.assignment_id=a.assignment_id AND p.revision=a.revision AND p.generation=a.generation
            AND p.purpose=a.purpose AND p.manager=a.manager AND p.manager_epoch=a.manager_epoch")?
       .exists(params![r.id,r.revision,generation,card["operation_id"].as_str(),card["draft_ref"].as_str(),proof["manager"].as_str(),proof["manager_epoch"].as_i64()])? {
        return conflict("stale_manager_proposal");
    }
    Ok(())
}

pub(super) struct ProposalCard {
    state: Option<String>,
    pub id: Option<String>,
}

pub(super) fn current_card(db: &Connection, r: &Record) -> Result<Option<ProposalCard>> {
    Ok(db.query_row("SELECT q.state,q.id FROM assignment_attempts a
        LEFT JOIN staffing_drafts d ON d.draft_ref=a.receipt->>'$.proposal.draft_ref'
          AND d.operation_id=a.receipt->>'$.proposal.operation_id' AND d.instance=?1
          AND d.selections->>'$.proposal.assignment_ref'=a.assignment_id AND d.selections->>'$.proposal.assignment_revision'=a.revision
          AND NOT EXISTS(SELECT 1 FROM staffing_drafts newer WHERE newer.draft_ref=d.draft_ref AND newer.draft_revision>d.draft_revision)
        LEFT JOIN chat_requests q ON q.id=d.selections->>'card' AND q.body->>'draft_ref'=d.draft_ref AND q.body->>'draft_revision'=d.draft_revision
          AND q.turn=d.parent_turn AND q.identity=d.identity AND q.session=d.session AND q.body->>'manager_proposal'=1
          AND q.body->>'operation_id'=d.operation_id AND q.body->>'assignment_ref'=a.assignment_id AND q.body->>'assignment_revision'=a.revision
          AND q.body->>'$.effect.proposal.manager'=a.manager AND q.body->>'$.effect.proposal.manager_epoch'=a.manager_epoch
          AND q.body->>'$.effect.proposal.proposal_revision'=a.generation
        WHERE a.assignment_id=?2 AND a.revision=?3 AND a.purpose='manager_plan' AND a.receipt->>'accepted'=1
          AND json_type(a.receipt,'$.proposal')='object' ORDER BY a.generation DESC,d.draft_revision DESC LIMIT 1",
        params![r.uid,r.id,r.revision],|row|Ok(ProposalCard{state:row.get(0)?,id:row.get(1)?})).optional()?)
}

pub(super) fn state(db: &Connection, r: &Record) -> Result<(Option<Block>, Value)> {
    let Some(ProposalCard { state, id: card }) = current_card(db, r)? else {
        return Ok((None, Value::Null));
    };
    let (Some(state), Some(card)) = (state, card) else {
        return Ok((Some(Block::Reconcile), Value::Null));
    };
    let mut details = Value::Null;
    let has_steps = db
        .prepare("SELECT 1 FROM chat_plan_steps WHERE request=?")?
        .exists([&card])?;
    if has_steps || matches!(state.as_str(), "executing" | "done") {
        details = match manager_seats::appointments::inspect(db, &card) {
            Ok(receipt) => receipt,
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(error) => {
                let change = match error.code() {
                    "assignment_grant_changed" => "scope",
                    "staffing_appointment_changed" => "appointment",
                    "stale_manager_proposal" => "manager_proposal",
                    _ => "receipt",
                };
                return Ok((Some(Block::Reconcile), json!({"change":change})));
            }
        };
    }
    let block = match state.as_str() {
        "item_pending" | "item_deferred" if !has_steps => Some(Block::PendingApproval),
        "executing" => Some(Block::StaffingActive),
        "denied" | "cancelled" | "expired" | "obsolete" | "revoked" => Some(if has_steps {
            Block::IncompleteStaffing
        } else {
            Block::StaffingStopped
        }),
        "done" if details["appointments"].is_object() => None,
        _ => Some(Block::Reconcile),
    };
    if block.is_none() {
        let extra = supplement::approved(db, r, &details["appointments"])?;
        if extra.is_object() {
            details["supplement"] = extra;
        }
    }
    Ok((block, details))
}

// A revision can name a person that existed only on a superseded draft.
// This lookup is read-only: no permissions, pins or approvals cross versions.
fn roster(db: &Connection, r: &Record, previous: bool) -> Result<Vec<Value>> {
    if r.ceiling["capability"] != CAPABILITY || r.revision <= i64::from(previous) {
        return Ok(vec![]);
    }
    let revision = r.revision - i64::from(previous);
    let id=db.query_row("SELECT q.id FROM assignment_attempts a
        JOIN staffing_drafts d ON d.operation_id=a.receipt->>'$.proposal.operation_id'
          AND d.draft_ref=a.receipt->>'$.proposal.draft_ref' AND d.instance=?3 AND d.identity=?4 AND d.session=?5
        JOIN chat_requests q ON q.id=d.selections->>'card' AND q.body->>'draft_ref'=d.draft_ref
          AND q.body->>'draft_revision'=d.draft_revision AND q.body->>'operation_id'=d.operation_id
          AND q.turn=d.parent_turn AND q.identity=d.identity AND q.session=d.session
        WHERE a.assignment_id=?1 AND a.revision=?2 AND a.purpose='manager_plan' AND a.sent_ms IS NOT NULL
          AND a.receipt->>'accepted'=1 AND a.manager=?6 AND a.manager_epoch=?7
          AND q.body->>'manager_proposal'=1 AND q.body->>'assignment_ref'=a.assignment_id
          AND q.body->>'assignment_revision'=a.revision AND q.body->>'$.effect.proposal.proposal_revision'=a.generation
          AND q.body->>'$.effect.proposal.manager'=a.manager AND q.body->>'$.effect.proposal.manager_epoch'=a.manager_epoch
          AND NOT EXISTS(SELECT 1 FROM staffing_drafts newer WHERE newer.draft_ref=d.draft_ref AND newer.draft_revision>d.draft_revision)
          AND q.decision IS NULL AND q.expires_ms>?8 AND d.phase='needs_review'
          AND ((?9 AND q.state='revoked' AND a.revoked_ms IS NOT NULL) OR
              (NOT ?9 AND q.state IN ('item_pending','item_deferred') AND a.revoked_ms IS NULL))
          AND NOT EXISTS(SELECT 1 FROM chat_plan_steps s JOIN chat_requests p ON p.id=s.request
              WHERE p.body->>'operation_id'=d.operation_id)
        ORDER BY a.generation DESC,d.draft_revision DESC LIMIT 1",
        params![r.id,revision,r.uid,r.audience,r.authority["session"].as_str(),r.ceiling["office"]["agent"].as_str(),
            r.ceiling["office"]["epoch"].as_i64(),now_ms(),previous],|row|row.get::<_,String>(0)).optional()?;
    match id {
        Some(id) => manager_seats::roster(db, &id),
        None => Ok(vec![]),
    }
}

pub(super) fn shown(db: &Connection, r: &Record, previous: bool) -> Result<Value> {
    let seats=roster(db,r,previous)?.into_iter().map(|p|json!({
        "seat_ref":p["seat_ref"],"source":if p["create"]==true{"hire"}else{"transfer"},
        "name":p["name"],"role":p["role"],"title":p["position"],"profile_id":p["runtime"]["binding"]["profile_id"],
        "revision":p["runtime"]["binding"]["revision"]})).collect::<Vec<_>>();
    Ok(json!(seats))
}
