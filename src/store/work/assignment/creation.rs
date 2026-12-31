//! A project name is a request, never a receipt. The reviewed creation
//! operation owns the original revision. Only the consumer binds a live UID.
use super::*;
use facts::Record;
pub(in crate::store::work) mod board;

// A plain clarification may have registered exactly one new brief. Only
// that same item may now open its project card on the answering turn.
pub(in crate::store::work) fn answering(
    db: &Connection,
    t: &Value,
    tool: &str,
    args: &Value,
) -> Result<bool> {
    if tool != "chat_project"
        || args["action"] != "create"
        || !args["assignment_ref"].is_string()
        || !args["expected_revision"].is_i64()
        || !t["resume_id"].is_string()
    {
        return Ok(false);
    }
    Ok(db.prepare("SELECT 1 FROM assignment_revisions r JOIN assignments a ON a.id=r.assignment_id AND a.revision=r.revision
        WHERE a.id=? AND r.revision=? AND r.turn=? AND r.authority->>'$.answer.root'=? AND r.authority->>'$.answer.resume'=?
        AND r.authority->>'$.answer.question'=? AND r.project=? AND r.project_uid IS NULL AND a.audience=? AND a.authority->>'capability'=?")?
        .exists(params![args["assignment_ref"].as_str(),args["expected_revision"].as_i64(),field(t,"parent_turn")?,
        field(t,"root_question_id")?,field(t,"resume_id")?,field(t,"resume_decision_id")?,args["project"].as_str(),field(&t["to"],"identity")?,CAPABILITY])?)
}

fn stale() -> Error {
    Error::Conflict("assignment_creation_changed".into())
}

pub(in crate::store::work) fn prepare(
    db: &Connection,
    turn: &str,
    identity: &str,
    session: &str,
    args: &Value,
    op: Option<&str>,
    effect: &mut Value,
) -> Result<()> {
    let Some(id) = args.get("assignment_ref") else {
        if args.get("expected_revision").is_some() ||
            db.prepare("SELECT 1 FROM assignment_revisions r JOIN assignments a ON a.id=r.assignment_id
              WHERE r.turn=? AND a.audience=? AND r.project_uid IS NULL AND r.project IS NOT NULL
                AND r.intent!='record' AND a.authority->>'capability'=?")?.exists(params![turn,identity,CAPABILITY])? {
            return invalid("assignment_reference_required");
        }
        return Ok(());
    };
    let id = id.as_str().ok_or_else(stale)?;
    let revision = args["expected_revision"].as_i64().ok_or_else(stale)?;
    let r = facts::load(db, id)?;
    if r.revision!=revision || r.audience!=identity || r.authority["session"]!=session ||
        r.ceiling["capability"]!=CAPABILITY || r.withdrawn || r.paused || r.intent==Intent::Record ||
        r.uid.is_some() || r.order.is_some() || !r.needs_appointment ||
        r.project.as_deref()!=effect["project"].as_str() || r.project.is_none() ||
        r.creation.as_deref().is_some_and(|prior| Some(prior)!=op) ||
        args.get("staffing").is_some() ||
        !db.prepare("SELECT 1 FROM assignment_revisions WHERE assignment_id=? AND revision=? AND turn=? AND origin_node=?")?
            .exists(params![id,revision,turn,origin(db)?])? || !r.facts(db)?.authorized {
        return Err(stale());
    }
    // A selected checkout cannot be replaced by a path from another brief.
    match (effect["workspace_mode"].as_str(), r.sources.as_slice()) {
        (Some("local_git_hub"), [s])
            if s.origin_node == origin(db)?
                && s.locator.turn == turn
                && effect["source_index"] == s.locator.index => {}
        (Some("managed_snapshot" | "managed_empty"), []) => {}
        _ => return conflict("assignment_source_unavailable"),
    }
    board::disclose(effect);
    effect["assignment_ref"] = json!(id);
    effect["assignment_revision"] = json!(revision);
    effect["assignment_operation"] = json!(r.operation);
    effect["assignment_intent"] = json!(r.intent);
    effect["assignment_goal"] = json!(r.goal);
    effect["assignment_limits"] = r.constraints;
    effect["manager"] =
        if r.intent != Intent::Create && r.ceiling["office"]["future_projects"] == true {
            r.ceiling["office"]["agent"].clone()
        } else {
            Value::Null
        };
    effect["manager_epoch"] = r.ceiling["office"]["epoch"].clone();
    Ok(())
}

// Both the proposal and reconciliation of a previously committed receipt
// enter here. The source is the authenticated instruction, not the label
// on a project or a later message in the same conversation.
pub(in crate::store::work) fn attach(db: &Connection, request: &str) -> Result<()> {
    if db.is_autocommit() {
        return Err(stale());
    }
    let row = db.query_row(
        "SELECT q.body->>'assignment_ref',q.body->>'assignment_revision',m.operation_id
         FROM chat_requests q
         JOIN dispatch_call_items m ON m.operation_id=q.body->>'operation_id'
            AND m.protocol=2 AND m.op_kind='chat_project:create'
         JOIN dispatch_sources s ON s.id=m.source_id AND s.request=q.turn AND s.audience=q.identity
            AND s.session=q.session AND s.issuer='0' AND s.device='local' AND s.sealed=1
         JOIN chat_calls first ON first.id=m.call_id AND first.tool='chat_project' AND first.session=q.session
         JOIN chat_calls c ON c.id=q.call_id AND c.turn=q.body->>'call_turn'
            AND c.session=q.session AND c.tool='chat_project'
         JOIN assignments a ON a.id=q.body->>'assignment_ref' AND a.audience=q.identity
            AND a.authority->>'capability'=?2 AND a.operation_id=q.body->>'$.effect.assignment_operation'
         JOIN assignment_revisions r ON r.assignment_id=a.id AND r.revision=q.body->>'assignment_revision'
            AND r.turn=q.turn AND r.authority->>'session'=q.session AND r.project_uid IS NULL
            AND r.project=q.body->>'$.effect.project' AND r.origin_node=?3
            AND (r.authority->>'$.answer.resume' IS NULL OR (r.authority->>'$.answer.resume'=q.body->>'call_turn'
                AND r.authority->>'$.answer.root'=q.body->>'root_question_id'))
         WHERE q.id=?1 AND q.kind='plan' AND q.state IN ('pending','item_pending','deferred','item_deferred','executing','done') AND q.body->>'reviewed_operation'=1
            AND q.body->>'tool'='chat_project' AND q.body->>'$.effect.action'='create'
            AND q.body->>'$.effect.assignment_ref'=a.id AND q.body->>'$.effect.assignment_revision'=r.revision
            AND q.body->>'$.input.assignment_ref'=a.id AND q.body->>'$.input.expected_revision'=r.revision
            AND (m.question_id IS NULL OR m.question_id=q.body->>'root_question_id')",
         params![request,CAPABILITY,origin(db)?],|row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?,row.get::<_,String>(2)?))
    ).optional()?.ok_or_else(stale)?;
    let (id, revision, op) = row;
    if db.execute(
        "UPDATE assignments SET creation_operation=?2,creation_revision=?3
        WHERE id=?1 AND bound_uid IS NULL AND creation_operation IS NULL
        AND NOT EXISTS(SELECT 1 FROM assignments WHERE creation_operation=?2)",
        params![id, op, revision],
    )? == 1
    {
        wake(db, &id)?;
    } else if !db
        .prepare(
            "SELECT 1 FROM assignments WHERE id=? AND creation_operation=? AND creation_revision=?",
        )?
        .exists(params![id, op, revision])?
    {
        return Err(stale());
    }
    Ok(())
}

fn wake(db: &Connection, id: &str) -> Result<()> {
    if !outbox::register(db, id)? {
        return conflict("assignment_registration_failed");
    }
    Ok(())
}

// Only the native Git insertion or snapshot publication may create this
// evidence. A project_done callback is deliberately unable to synthesize it.
pub(in crate::store::work) fn recorded(
    tx: &Transaction<'_>,
    request: &str,
    step: &Value,
) -> Result<()> {
    let Some((id, revision, op, effect, decision))=tx.query_row(
        "SELECT body->>'assignment_ref',body->>'assignment_revision',body->>'operation_id',body->'effect',decision
         FROM chat_requests WHERE id=? AND state='executing' AND body->>'assignment_ref' IS NOT NULL",
        [request],|row|Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?,row.get::<_,String>(2)?,
            stored_json(row.get(3)?)?,stored_json(row.get(4)?)?))).optional()? else{return Err(stale())};
    let uid = field(step, "instance")?;
    let project = field(step, "project")?;
    let r = facts::load(tx, &id)?;
    if decision["decision"] != "approve"
        || r.revision != revision
        || r.withdrawn
        || r.paused
        || r.intent == Intent::Record
        || r.uid.is_some()
        || r.order.is_some()
        || r.creation.as_deref().is_some_and(|prior| prior != op)
        || !r.facts(tx)?.authorized
        || r.project.as_deref() != Some(project)
        || step["kind"] != "project"
        || step["action"] != "create"
        || step["status"] != "active"
        || step["workspace_mode"] != effect["workspace_mode"]
        || effect["project"] != project
        || effect["assignment_ref"] != id
        || effect["assignment_revision"] != revision
        || effect["assignment_operation"] != r.operation
        || !tx
            .prepare("SELECT 1 FROM project_instances WHERE project=? AND uid=?")?
            .exists(params![project, uid])?
    {
        return Err(stale());
    }
    let (enabled, version) = board::commit(tx, request, project, &effect, &decision)?;
    if tx.execute(
        "UPDATE chat_plan_steps SET body=json_set(body,
            '$.creation_operation',?2,'$.creation_revision',?3,'$.assignment_ref',?4,
            '$.board_enabled',json(?6),'$.board_version',?7,'$.board_mode',?8)
            WHERE request=?1 AND step='project' AND body->>'instance'=?5",
        params![
            request,
            op,
            revision,
            id,
            uid,
            enabled.to_string(),
            version,
            effect["board_mode"].as_str()
        ],
    )? != 1
    {
        return Err(stale());
    }
    wake(tx, &id)
}

pub(super) struct Receipt {
    pub revision: i64,
    pub project: String,
    pub uid: Option<String>,
    pub state: String,
    pub changed: bool,
    pub verified: bool,
    pub enabled: Option<bool>,
}

impl Receipt {
    pub fn binding(&self) -> Binding {
        if self.changed {
            Binding::Changed
        } else if self.verified {
            Binding::Created
        } else if matches!(
            self.state.as_str(),
            "denied" | "expired" | "cancelled" | "revoked" | "obsolete" | "failed"
        ) {
            Binding::Stopped
        } else {
            Binding::Requested
        }
    }
}

// Use the original revision to locate its reviewed operation even after a
// correction. A different target, duplicate evidence, or a name reused for
// another instance never becomes the live authority for the current brief.
pub(super) fn inspect(db: &Connection, r: &Record) -> Result<Option<Receipt>> {
    let Some(op) = r.creation.as_deref() else {
        return Ok(None);
    };
    let mut stmt=db.prepare(
        "SELECT a.creation_revision,original.project,q.id,q.state,q.body->'effect',q.decision,
                p.body,original.sources=current.sources
         FROM assignments a
         JOIN assignment_revisions original ON original.assignment_id=a.id AND original.revision=a.creation_revision
         JOIN assignment_revisions current ON current.assignment_id=a.id AND current.revision=a.revision
         JOIN dispatch_call_items m ON m.operation_id=a.creation_operation AND m.protocol=2 AND m.op_kind='chat_project:create'
         JOIN dispatch_sources s ON s.id=m.source_id AND s.request=original.turn AND s.audience=a.audience
              AND s.session=original.authority->>'session' AND s.issuer='0' AND s.device='local' AND s.sealed=1
         JOIN chat_requests q ON q.identity=s.audience AND q.session=s.session AND q.turn=s.request
              AND q.kind='plan' AND q.body->>'operation_id'=m.operation_id
         LEFT JOIN chat_plan_steps p ON p.request=q.id AND p.step='project'
         WHERE a.id=?1 AND a.creation_operation=?2 AND original.origin_node=?3
            AND q.body->>'tool'='chat_project' AND q.body->>'reviewed_operation'=1
            AND q.body->>'assignment_ref'=a.id AND q.body->>'assignment_revision'=a.creation_revision
            AND q.body->>'$.effect.assignment_operation'=a.operation_id
            AND q.body->>'$.effect.action'='create' AND q.body->>'$.effect.project'=original.project
            AND (q.state!='superseded' OR p.request IS NOT NULL)
         ORDER BY q.seq DESC LIMIT 2")?;
    let mut rows = stmt.query(params![r.id, op, origin(db)?])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let revision: i64 = row.get(0)?;
    let project: String = row.get(1)?;
    let request: String = row.get(2)?;
    let state: String = row.get(3)?;
    let effect: Value = stored_json(row.get(4)?)?;
    let decision: Value = decode(
        row.get::<_, Option<String>>(5)?
            .unwrap_or_else(|| "null".into()),
    )?;
    let step: Value = decode(
        row.get::<_, Option<String>>(6)?
            .unwrap_or_else(|| "null".into()),
    )?;
    let mut changed = !row.get::<_, bool>(7)? || r.project.as_deref() != Some(&project);
    if rows.next()?.is_some() {
        return Ok(None);
    }
    let uid = step["instance"].as_str().map(str::to_owned);
    let mut verified = false;
    if let Some(uid) = &uid {
        let live = db
            .prepare("SELECT 1 FROM project_instances WHERE uid=? AND project=?")?
            .exists(params![uid, project])?;
        changed |= !live || r.uid.as_ref().is_some_and(|bound| bound != uid);
        let snapshot_ok=effect["workspace_mode"]!="managed_snapshot" || db.prepare(
            "SELECT 1 FROM snapshot_imports i JOIN snapshot_import_requests k ON k.id=i.id AND k.name=i.name
               JOIN snapshot_projects p ON p.uid=i.uid AND p.baseline=i.id
             WHERE i.uid=? AND i.name=? AND k.request_id=? AND i.state='created' AND i.response->>'uid'=i.uid")?
            .exists(params![uid,project,crate::snapshot::empty_import_key(&request)])?;
        verified = live
            && snapshot_ok
            && matches!(state.as_str(), "executing" | "done")
            && decision["decision"] == "approve"
            && board::decision(&effect, &decision)
                .is_ok_and(|enabled| step["board_enabled"] == enabled)
            && step["board_mode"] == effect["board_mode"]
            && step["board_version"].is_i64()
            && step["status"] == "active"
            && step["automatic"] == false
            && effect["assignment_ref"] == r.id
            && effect["assignment_revision"] == revision
            && step["kind"] == "project"
            && step["action"] == "create"
            && step["project"] == project
            && step["workspace_mode"] == effect["workspace_mode"]
            && step["creation_operation"] == op
            && step["creation_revision"] == revision
            && step["assignment_ref"] == r.id;
    }
    Ok(Some(Receipt {
        revision,
        project,
        uid,
        state,
        changed,
        verified,
        enabled: step["board_enabled"].as_bool(),
    }))
}

pub(super) fn bind(db: &Connection, r: &Record) -> Result<()> {
    let proof = r
        .created
        .as_ref()
        .filter(|p| p.binding() == Binding::Created)
        .ok_or_else(stale)?;
    let uid = proof.uid.as_deref().ok_or_else(stale)?;
    if db.execute("UPDATE assignments SET bound_uid=?1 WHERE id=?2 AND revision=?3
         AND creation_operation=?4 AND creation_revision=?5 AND bound_uid IS NULL
         AND withdrawn_ms IS NULL AND needs_appointment=1
         AND EXISTS(SELECT 1 FROM project_instances i WHERE i.uid=?1 AND i.project=?6)
         AND NOT EXISTS(SELECT 1 FROM order_dispatch o WHERE o.source=assignments.source_id AND o.slot=assignments.item-1)",
         params![uid,r.id,r.revision,r.creation,proof.revision,proof.project])?!=1 {return Err(stale())}
    Ok(())
}
