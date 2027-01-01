use super::*;
use rusqlite::{params, OptionalExtension};

// Each query has a fixed projection. In particular do not include user text,
// file paths, login details, prompts, full payloads or host process handles.
fn rows(db: &Connection, table: &str, sql: &str) -> Result<Vec<Value>> {
    if !has_table(db, table)? {
        return Ok(vec![]);
    }
    let mut query = db.prepare(sql)?;
    let mut result = Vec::new();
    let mut cursor = query.query([])?;
    while let Some(row) = cursor.next()? {
        result.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
    }
    Ok(result)
}

// Before writer 59 there was no mapping. Do not manufacture one from a
// display title, a timestamp, or a match against free-form evidence.
fn mappings(db: &Connection) -> Result<Vec<Value>> {
    let assignment = if has_table(db, "assignments")? {
        "assignment_ref"
    } else {
        "NULL"
    };
    rows(
        db,
        "dispatch_call_items",
        &format!(
            "SELECT json_object(
        'source',source_id,'item',item,'protocol',protocol,'kind',op_kind,
        'operation',operation_id,'call',call_id,'api_ref',api_ref,
        'question',question_id,'assignment',{assignment})
        FROM dispatch_call_items ORDER BY source_id,op_kind,item"
        ),
    )
}

// Validate the sealed recipient and office without exposing the ticket,
// submission or scope in the report. Project API replies can also use the
// earlier board-version encoding, just like the interactive queue.
fn manager_ticket(a: &Value, reply: &Value, limits: &Value) -> bool {
    let t = &reply["ticket"];
    let selected = &limits["resolved_assignee"];
    let (agent, identity, term) = if selected.is_object() {
        (
            &selected["agent"],
            &selected["identity"],
            &selected["appointment"],
        )
    } else {
        (
            &limits["leader"],
            &limits["leader_identity"],
            &limits["appointment"],
        )
    };
    let mut bound = json!([a["operation"], a["uid"], agent, t["identity"], term]);
    if let Some(version) = t.get("board_version") {
        if !version.is_u64() {
            return false;
        }
        bound.as_array_mut().unwrap().push(version.clone());
    }
    t["operation_id"] == a["operation"]
        && t["attempt"] == a["attempt"]
        && t["manager"].is_string()
        && t["manager"] == limits["manager"]
        && t["epoch"].is_i64()
        && t["epoch"] == limits["manager_epoch"]
        && t["version"] == limits["manager_version"]
        && t["agent"] == *agent
        && agent.is_string()
        && !term.is_null()
        && t["appointment"] == *term
        && t["identity"].is_string()
        && (identity.is_null() || *identity == t["identity"])
        && t["assignee_ref"] == crate::store::sha256_hex(&bound.to_string())
        && matches!(
            reply["submission"]["recommendation"].as_str(),
            Some("as_requested" | "needs_review")
        )
}

fn verify_managers(db: &Connection, audit: &mut Value) -> Result<()> {
    for t in audit["attempts"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter(|t| t["action"] == "manager" && t["current"] == 1 && t["state"] == "completed")
    {
        let proof = db
            .prepare_cached(
                "SELECT t.receipt,i.constraints_json FROM dispatch_attempts t
            JOIN dispatch_actions a USING(action,operation,attempt)
            JOIN dispatch_items i USING(uid,source,slot)
            WHERE t.action='manager' AND t.operation=? AND t.attempt=? AND t.receipt IS NOT NULL",
            )?
            .query_row(params![key(t, "operation")?, key(t, "attempt")?], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .optional()?;
        let valid = match proof {
            Some((receipt, limits)) => manager_ticket(
                t,
                &serde_json::from_str(&receipt)?,
                &serde_json::from_str(&limits)?,
            ),
            None => false,
        };
        t["ticket_matches"] = json!(valid);
    }
    Ok(())
}

// Old workbench decisions live in the original request ledger, including
// revision 2 manager decisions. Check the immutable input without exporting
// the device, the grant, the original request, or its outcome text.
fn verify_workbench(db: &Connection, audit: &mut Value) -> Result<()> {
    if !has_table(db, "dispatch_sources")? {
        // No sealed input can be proven on these older mailboxes.
        // The decision code treats a missing match as unresolved.
        return Ok(());
    }
    for row in audit["workbench"].as_array_mut().into_iter().flatten() {
        let matched = db.prepare_cached("SELECT 1 FROM secretary_requests a
            JOIN dispatch_sources s ON s.id=a.body->>'source_id' AND s.original=a.input
            WHERE a.op=?1 AND a.body->>'operation_id'=?1 AND s.sealed=1 AND s.issuer='0'
              AND s.device=coalesce(a.input->>'_device','local-admin')
              AND s.request=a.input->>'request_id' AND s.request=a.body->>'$.receipt.request_id'
              AND s.session=a.input->>'expected_instance' AND s.session=s.audience
              AND s.session=a.body->>'instance' AND s.session=a.body->>'$.receipt.instance'
              AND a.input->>'action'='work.submit'
              AND a.input->>'$.operation.kind'=a.body->>'$.receipt.kind'
              AND (coalesce(a.input->>'$.operation.review','')<>'before_dispatch'
                OR (a.input->>'operation_id'=?1 AND a.input->>'revision'=a.body->>'$.receipt.revision'
                AND a.input->>'review_id'=a.body->>'$.receipt.review_id'
                AND json_type(a.input,'$.approve') IN ('true','false')
                AND json_type(a.input,'$.approve')=json_type(a.body,'$.receipt.approved')))")?
            .exists([key(row,"operation")?])?;
        row["source_matches"] = json!(matched);
    }
    Ok(())
}

pub(super) fn facts(db: &Connection) -> Result<Value> {
    let mut audit = json!({});
    audit["operations"] = Value::Array(mappings(db)?);
    // Upgrading 56/57 creates the mapping table but does not fill in old
    // slots. Keep the original action link for those sources only. It can
    // identify the historical operation, never prove a missing mapping.
    let legacy = "(SELECT a.operation FROM dispatch_actions a WHERE a.uid=i.uid
          AND a.source=i.source AND a.slot=i.slot ORDER BY a.action='root' DESC LIMIT 1)";
    let operation = if has_table(db, "dispatch_call_items")? {
        format!(
            "CASE WHEN coalesce(i.constraints_json->>'dispatch_protocol',1)=1
          AND NOT EXISTS(SELECT 1 FROM dispatch_call_items x WHERE x.source_id=i.source)
          THEN {legacy}
          ELSE (SELECT m.operation_id FROM dispatch_call_items m WHERE m.op_kind='root'
          AND m.source_id=i.source AND m.item=i.slot+1 AND m.operation_id=i.evidence) END"
        )
    } else {
        legacy.to_owned()
    };
    let slots = format!(
        "SELECT json_object('operation',{operation},
        'uid',i.uid,'source',i.source,'item',i.slot+1,'order_id',o.order_id,
        'assignment',i.constraints_json->>'assignment_ref',
        'revision',i.constraints_json->>'assignment_revision',
        'direct',json_type(i.constraints_json,'$.assignment_direct_format') IS NOT NULL,
        'approval',i.constraints_json->>'$.appointment_consent.request',
        'staffing_operation',i.constraints_json->>'$.appointment_consent.operation_id',
        'appointment_digest',i.constraints_json->>'$.appointment_consent.receipt_digest',
        'appointment_review',i.constraints_json->>'$.appointment_consent.review_id',
        'draft',i.constraints_json->>'$.appointment_consent.draft_ref',
        'draft_revision',i.constraints_json->>'$.appointment_consent.draft_revision',
        'supplement',i.constraints_json->>'$.appointment_consent.supplement.request',
        'supplement_review',i.constraints_json->>'$.appointment_consent.supplement.review_id',
        'direct_request',i.constraints_json->>'$.direct_approval.id',
        'direct_revision',i.constraints_json->>'$.direct_approval.revision',
        'direct_review',i.constraints_json->>'$.direct_approval.review_id',
        'manager_required',json_type(i.constraints_json,'$.manager')='text',
        'reviewed',i.constraints_json->>'reviewed',
        'same_constraints',i.constraints_json=o.constraints_json)
        FROM dispatch_items i LEFT JOIN order_dispatch o USING(uid,source,slot)
        ORDER BY i.source,i.slot"
    );
    let projections=[
        ("sources","dispatch_sources","SELECT json_object(
          'source',id,'sealed',sealed) FROM dispatch_sources ORDER BY id"),
        ("assignments","assignments","SELECT json_object(
          'source',source_id,'item',a.item,'operation',operation_id,'assignment',id,
          'revision',a.revision,'uid',bound_uid,'intent',r.intent,'paused',r.paused,
          'needs_appointment',a.needs_appointment,'creation',creation_operation,'withdrawn',withdrawn_ms IS NOT NULL)
          FROM assignments a JOIN assignment_revisions r ON r.assignment_id=a.id
          AND r.revision=a.revision ORDER BY a.seq"),
        ("roots","order_dispatch","SELECT json_object(
          'uid',uid,'order_id',order_id,'source',source,'item',slot+1,'intent',intent)
          FROM order_dispatch ORDER BY uid,order_id"),
        ("slots","dispatch_items",slots.as_str()),
        ("attempts","dispatch_attempts","SELECT json_object(
          'uid',a.uid,'source',a.source,'item',a.slot+1,'operation',a.operation,
          'action',a.action,'attempt',t.attempt,'current',a.attempt=t.attempt,
          'state',t.state,'receipt',t.receipt IS NOT NULL,'order_id',t.receipt->>'goal',
          'receipt_operation',t.receipt->>'operation_id','receipt_uid',t.receipt->>'project_ref',
          'receipt_state',t.receipt->>'state','receipt_version',t.receipt->>'version',
          'prior_protocol',t.receipt->>'$.prior_constraints.dispatch_protocol',
          'prior_reviewed',t.receipt->>'$.prior_constraints.reviewed',
          'prior_assignment',t.receipt->>'$.prior_constraints.assignment_ref',
          'prior_revision',t.receipt->>'$.prior_constraints.assignment_revision',
          'prior_uid',t.receipt->>'$.prior_constraints.project_ref',
          'review_requested',t.receipt->>'$.submission.recommendation'='needs_review',
          'manager_operation',t.receipt->>'$.submission.operation_id',
          'manager_assignment',t.receipt->>'$.ticket.assignment_ref',
          'manager_revision',t.receipt->>'$.ticket.assignment_revision',
          'manager_attempt',t.receipt->>'$.ticket.attempt',
          'same_assignee',t.receipt->>'$.ticket.assignee_ref'=t.receipt->>'$.submission.assignee_ref')
          FROM dispatch_attempts t JOIN dispatch_actions a USING(action,operation)
          ORDER BY a.source,a.slot,a.action,t.created_ms,t.attempt"),
        ("reviews","chat_requests","SELECT json_object(
          'request',id,'revision',revision,'kind',kind,'state',state,'call',call_id,'tool',body->>'tool',
          'operation',body->>'operation_id','assignment',body->>'assignment_ref',
          'assignment_revision',body->>'assignment_revision',
          'question',body->>'root_question_id','review',body->>'review_id',
          'uid',coalesce(body->>'$.effect.target.instance',body->>'$.envelope.instance'),
          'order_id',body->>'$.effect.order.id','version',body->>'$.effect.order.version',
          'order_run',body->>'$.effect.order.delivery_run','decision',decision->>'decision',
          'draft',body->>'draft_ref','draft_revision',body->>'draft_revision',
          'decision_id',decision->>'id','decision_revision',decision->>'revision',
          'decision_review',decision->>'review_id','receipt_id',receipt->>'id',
          'completed_count',json_array_length(receipt,'$.completed'),
          'unconfirmed',CASE WHEN receipt->>'reconcile_required'=1
            OR receipt->>'unified_state' IN ('partially_completed','reconcile_required')
            OR state='done' AND receipt->>'confirmed'=0 THEN 1 ELSE 0 END,
          'receipt_state',receipt->>'state','receipt_revision',receipt->>'revision','receipt_order',receipt->>'order_id',
          'receipt_review',receipt->>'review_id','direct',body->>'$.effect.secretary_direct',
          'receipt',receipt IS NOT NULL,'receipt_operation',receipt->>'operation_id')
          FROM chat_requests ORDER BY seq"),
        ("workbench","secretary_requests","SELECT json_object(
          'operation',op,'source',body->>'source_id','uid',body->>'instance',
          'state',body->>'$.receipt.status','receipt',json_type(body,'$.receipt')='object',
          'receipt_operation',body->>'$.receipt.operation_id','order_id',body->>'$.receipt.order_id',
          'revision',body->>'$.receipt.revision','review',body->>'$.receipt.review_id',
          'approved',json_type(body,'$.receipt.approved'),
          'requires_confirm',json_type(body,'$.receipt.requires_confirm')='true',
          'creates_root',input->>'$.operation.kind'='create',
          'pre_review',input->>'$.operation.review'='before_dispatch')
          FROM secretary_requests WHERE body->>'dispatch_protocol'=2 ORDER BY op"),
        ("steps","chat_plan_steps","SELECT json_object(
          'request',request,'step',step,'operation',body->>'operation_id',
          'uid',body->>'instance','kind',body->>'kind','seat',body->>'seat_ref','draft_revision',body->>'draft_revision',
          'snapshot',CASE WHEN body->>'kind'='imported' THEN body->>'snapshot_id' END)
          FROM chat_plan_steps ORDER BY request,step"),
        ("staffing","staffing_drafts","SELECT json_object(
          'source',source_id,'item',item,'operation',operation_id,'draft',draft_ref,
          'revision',draft_revision,'phase',phase,'uid',instance,'question',root_question_id)
          FROM staffing_drafts ORDER BY draft_ref,draft_revision"),
        ("planning","assignment_attempts","SELECT json_object(
          'assignment',a.assignment_id,'attempt',a.attempt_id,'purpose',a.purpose,
          'revision',a.revision,'manager',a.manager,'epoch',a.manager_epoch,
          'sent',a.sent_ms IS NOT NULL,'receipt',a.receipt IS NOT NULL,'revoked',a.revoked_ms IS NOT NULL,
          'host',h.host_ref,'phase',h.phase,'exit_proof',h.exit_evidence IS NOT NULL)
          FROM assignment_attempts a LEFT JOIN assignment_hosts h USING(attempt_id)
          ORDER BY a.assignment_id,a.created_ms,a.attempt_id"),
        ("hosts","personal_host_slots","SELECT json_object(
          'request',request_id,'host',host_ref,'phase',phase,'round',round,'attempt',attempt)
          FROM personal_host_slots ORDER BY request_id,host_ref"),
        ("outbox","assignment_outbox","SELECT json_object(
          'kind',kind,'assignment',assignment_id,'version',version,'state',state,
          'epoch',lease_epoch,'attempt',attempt_id,'receipt',receipt IS NOT NULL)
          FROM assignment_outbox ORDER BY kind,dedup"),
        ("orders","work_boards","SELECT json_object('uid',i.uid,'order_id',o.value->>'id',
          'parent',o.value->>'parent','owner',o.value->>'owner','state',o.value->>'state',
          'version',o.value->>'version','report_version',o.value->>'report_version',
          'delivery_run',o.value->>'delivery_run','snapshot',o.value->>'snapshot_id',
          'artifact',o.value->>'artifact_id','commit',o.value->>'commit')
          FROM work_boards b JOIN project_instances i USING(project)
          JOIN json_each(b.body,'$.orders') o ORDER BY i.uid,o.key"),
        ("seats","work_boards","SELECT json_object('uid',i.uid,'agent',s.key,
          'leader',s.key=b.body->>'leader','appointment',a.value,'profile',s.value->>'profile_id',
          'profile_revision',s.value->>'revision','harness',s.value->>'harness')
          FROM work_boards b JOIN project_instances i USING(project)
          JOIN json_each(b.body,'$.seats') s LEFT JOIN json_each(b.body,'$.appointments') a ON a.key=s.key ORDER BY i.uid,s.key"),
        ("runs","order_attempts","SELECT json_object(
          'run',run,'uid',uid,'order_id',order_id,'round',round,'owner',owner,
          'state',state,'occupied',ended_ms IS NULL,'process_assigned',host_group IS NOT NULL,'heartbeat_ms',heartbeat_ms,'checkpoint',checkpoint IS NOT NULL)
          FROM order_attempts ORDER BY uid,order_id,round,started_ms,run"),
        ("notifications","order_events","SELECT json_object(
          'uid',uid,'order_id',order_id,'sequence',seq,'kind',kind,'object',object,
          'version',version,'audience',audience,'state',state,'receipt',visible_ref)
          FROM order_events ORDER BY seq"),
        ("snapshots","snapshot_imports","SELECT json_object(
          'operation',id,'uid',uid,'state',state,'receipt',response IS NOT NULL,
          'matched',CASE WHEN json_valid(response) THEN response->>'state'='created'
          AND response->>'operation_id'=id AND response->>'uid'=uid AND response->>'$.snapshot.id'=id END)
          FROM snapshot_imports ORDER BY id"),
        ("projects","project_imports","SELECT json_object(
          'operation',id,'uid',uid,'state',state,'receipt',response IS NOT NULL,
          'matched',CASE WHEN json_valid(response) THEN response->>'state'='created'
          AND response->>'operation_id'=id AND response->>'project_uid'=uid
          AND response->>'request_id'=request_id AND response->>'digest'=digest END)
          FROM project_imports ORDER BY id"),
    ];
    for (key, table, sql) in projections {
        if table == "work_boards" && !has_table(db, "project_instances")? {
            audit[key] = json!([]);
        } else {
            audit[key] = Value::Array(rows(db, table, sql)?);
        }
    }
    verify_managers(db, &mut audit)?;
    verify_workbench(db, &mut audit)?;
    Ok(audit)
}
