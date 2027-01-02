//! Private assignment summaries. A cursor carries only position and scope,
//! is authenticated by this writer, and is never a read capability.
use super::*;
use aws_lc_rs::hmac;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use facts::Record;
mod matters;
pub(in crate::store::work) use matters::{
    arrangement_request as arrangement, joint, request as matters,
};
const SIZE: usize = 8;
const CHARS: usize = 160;

#[derive(Serialize, Deserialize)]
struct Cursor {
    audience: String,
    project: Option<String>,
    selected: Option<String>,
    upper: i64,
    rank: i64,
    after: i64,
    expires: i64,
}

fn stale() -> Error {
    Error::Conflict("assignment_cursor_expired".into())
}
impl Cursor {
    fn encode(&self, db: &Connection) -> Result<String> {
        let body = json!(self).to_string();
        let mac = hmac::sign(&node::cursor_key(db)?, body.as_bytes());
        Ok(format!("{}.{}", B64.encode(body), B64.encode(mac.as_ref())))
    }
    fn decode(db: &Connection, token: &str, audience: &str) -> Result<Self> {
        let (body, tag) = token
            .split_once('.')
            .filter(|_| token.len() <= 2048)
            .ok_or_else(stale)?;
        let body = B64.decode(body).map_err(|_| stale())?;
        let tag = B64.decode(tag).map_err(|_| stale())?;
        hmac::verify(&node::cursor_key(db)?, &body, &tag).map_err(|_| stale())?;
        let cursor: Self = serde_json::from_slice(&body).map_err(|_| stale())?;
        if cursor.audience != audience || cursor.expires <= now_ms() {
            return Err(stale());
        }
        Ok(cursor)
    }
}

fn project(db: &Connection, r: &Record, detail: bool) -> Result<Value> {
    let mode = if detail {
        Projection::Detail
    } else {
        Projection::Summary
    };
    Ok(project_with_step(db, r, mode)?.0)
}

enum Projection {
    Summary,
    Detail,
    Matter,
}

fn project_with_step(db: &Connection, r: &Record, mode: Projection) -> Result<(Value, Step, bool)> {
    let detail = matches!(mode, Projection::Detail);
    let f = r.facts(db)?;
    let next = decide::decide(&f);
    let state = match next {
        Step::ReadOrder => "issued",
        Step::Complete => "complete",
        Step::Registered => "registered",
        Step::Wait(Block::Withdrawn) => "withdrawn",
        Step::Wait(_) => "blocked",
        _ => "intake_only",
    };
    let blocked = match next {
        Step::Wait(block) => json!(block),
        _ => Value::Null,
    };
    let limits = r.constraints["restrictions"].as_str().unwrap_or_default();
    let mut summary = r.goal.clone();
    if !limits.is_empty() {
        summary.push_str(" · ");
        summary.push_str(limits)
    }
    let mut text = summary.chars().filter(|c| !people::unsafe_char(*c));
    let excerpt: String = text.by_ref().take(CHARS).collect();
    let leader = match &r.uid {
        Some(uid)
            if r.creation.is_none()
                || (r.bound_creation()
                    && secretary::report_access(
                        db,
                        r.project.as_deref().unwrap_or_default(),
                        uid,
                    )?) =>
        {
            facts::leader(db, uid)?.map(|(id, _)| id)
        }
        _ => None,
    };
    let mut entry = json!({"assignment_ref":r.id,"revision":r.revision,"operation_id":r.operation,
        "project":r.project,"project_ref":r.uid,"intent":r.intent,"summary":excerpt,"truncated":text.next().is_some(),
        "state":state,"blocked":blocked,"paused":f.paused,"authorized":f.authorized,"needs_appointment":r.needs_appointment,
        "review_required":f.review,"work_kind":r.constraints["work_kind"],"delivery":r.constraints["delivery"],
        "order_id":r.order,"leader":leader,"assigned_to":Value::Null,
        "effect":if r.order.is_some(){"issued"}else if r.withdrawn{"withdrawn"}else if r.revision==1{"registered"}else{"revised"}});
    if f.authorized
        && !f.root
        && r.needs_appointment
        && r.ceiling["appointment_consent_format"].is_string()
    {
        entry["execution_change"] = if f.project == Binding::Changed {
            json!("project")
        } else if f.manager_changed {
            json!("manager")
        } else {
            f.personnel["change"].clone()
        };
    }
    if f.authorized && f.staffing_done {
        let choice = &f.personnel["appointments"]["execution"]["choice"];
        if f.execution && f.personnel["supplement"].is_object() {
            entry["execution_choice"] = json!("execute");
            entry["prior_execution_choice"] = choice.clone();
        } else if choice.is_string() {
            entry["execution_choice"] = choice.clone();
            entry["paused"] = json!(f.paused || choice == "defer");
        }
    }
    if let Some(receipt) = &r.created {
        entry["creation"] = json!({"operation_id":r.creation,"revision":receipt.revision,
            "project":receipt.project,"project_ref":receipt.uid,"state":receipt.state,"verified":receipt.verified,
            "target_changed":receipt.changed,"board_enabled_at_creation":receipt.enabled});
        if receipt.changed {
            entry["project_ref"] = Value::Null;
        }
    }
    planning::project(db, r, &f, &mut entry)?;
    if r.directory_only() {
        entry["leader"] = Value::Null;
    }
    if dispatch_capable(&r.ceiling["capability"]) {
        issuance::project(db, r, &f, &mut entry, !matches!(mode, Projection::Matter))?;
    }
    if detail {
        if f.authorized
            && !f.withdrawn
            && !f.manager_changed
            && !r.directory_only()
            && f.project == Binding::Bound
            && f.proposal == Some(Block::PendingApproval)
        {
            entry["proposal_seats"] = staffing::shown(db, r, false)?;
        }
        if f.authorized && f.personnel.is_object() {
            let mut staffing = f.personnel;
            if let Some(proof) = staffing.get_mut("appointments") {
                let roles = proof["seats"].as_array().into_iter().flatten()
                    .map(|s|json!({"id":s["id"],"seat_ref":s["seat_ref"],"role":s["role"],"profile":s["profile"]}))
                    .collect::<Vec<_>>();
                *proof = json!({"leader":proof["leader"]["id"],"seats":roles});
            }
            entry["staffing"] = staffing;
        }
        entry["goal"] = json!(r.goal);
        entry["constraints"] = r.constraints.clone();
        entry["sources"] = json!(r.sources);
        entry["sources_ready"] = json!(f.sources_ready);
    }
    Ok((entry, next, f.unknown))
}

fn opt(args: &Value, key: &str) -> Result<Option<String>> {
    let value = args.get(key).map(|_| field(args, key)).transpose()?;
    if key != "cursor" && value.is_some_and(|v| v.len() > 256 || v.chars().any(char::is_control)) {
        return invalid("invalid_assignment_reference");
    }
    Ok(value.map(str::to_owned))
}

pub(in crate::store::work) fn page(db: &Connection, identity: &str, args: &Value) -> Result<Value> {
    if let Some(id) = opt(args, "assignment_ref")? {
        models::check_fields(args, &["assignment_ref"])?;
        let r = facts::load(db, &id)?;
        if !r.visible(db, identity)? {
            return not_found("assignment_not_found");
        }
        return Ok(json!({"state":"verified","assignment":project(db,&r,true)?}));
    }
    let session: Option<String> = db
        .query_row(
            "SELECT session FROM chat_sessions WHERE identity=?",
            [identity],
            |r| r.get(0),
        )
        .optional()?;
    let audience = sha256_hex(
        &json!([
            "0",
            "local",
            identity,
            session,
            secretary::Service::load(db)?.version()
        ])
        .to_string(),
    );
    let mut cursor = if let Some(token) = opt(args, "cursor")? {
        models::check_fields(args, &["cursor"])?;
        Cursor::decode(db, &token, &audience)?
    } else {
        models::check_fields(args, &["project_ref", "selected_ref"])?;
        let upper=db.query_row("SELECT coalesce(max(seq),0) FROM assignments WHERE issuer='0' AND device='local' AND audience=? AND withdrawn_ms IS NULL",
            [identity],|r|r.get::<_,i64>(0))?;
        Cursor {
            audience,
            project: opt(args, "project_ref")?,
            selected: opt(args, "selected_ref")?,
            upper,
            rank: -1,
            after: 0,
            expires: now_ms() + 300_000,
        }
    };
    // Recheck live project binding and permission before counting even the
    // look-ahead row. New submissions are beyond this enumeration's bound.
    let mut query=db.prepare("WITH active AS (
        SELECT a.seq,a.id,CASE WHEN a.id=?1 THEN 0
          WHEN EXISTS(SELECT 1 FROM chat_requests q WHERE q.session=?2 AND q.identity=?3
            AND q.kind='question' AND q.state IN ('pending','item_pending','deferred','item_deferred')
            AND q.body->>'assignment_ref'=a.id AND q.body->>'assignment_revision'=a.revision) THEN 1
          WHEN a.bound_uid=?4 THEN 2 ELSE 3 END AS priority
        FROM assignments a WHERE a.issuer='0' AND a.device='local' AND a.audience=?3
             AND a.withdrawn_ms IS NULL AND a.seq<=?5)
        SELECT seq,id,priority FROM active WHERE priority>?6 OR (priority=?6 AND seq<?7)
        ORDER BY priority,seq DESC")?;
    let mut rows = query.query(params![
        cursor.selected,
        session,
        identity,
        cursor.project,
        cursor.upper,
        cursor.rank,
        cursor.after
    ])?;
    let mut items = vec![];
    let mut next = None;
    while let Some(row) = rows.next()? {
        let r = facts::load(db, &row.get::<_, String>(1)?)?;
        if !r.visible(db, identity)? {
            continue;
        }
        let entry = project(db, &r, false)?;
        if entry["state"] == "complete" {
            continue;
        }
        if items.len() == SIZE {
            next = Some(cursor.encode(db)?);
            break;
        }
        items.push(entry);
        cursor.after = row.get(0)?;
        cursor.rank = row.get(2)?;
    }
    Ok(json!({"state":"verified","items":items,"more":next.is_some(),"cursor":next}))
}

// Planning and issuance can supersede the initial decision. Describe only
// the final, visible blocker without disclosing an appointment or identity.
fn describe_blocker(entry: &mut Value) {
    let role = match entry["blocked"].as_str() {
        Some("manager_offline" | "manager_required" | "manager_scope" | "manager_changed") => {
            "general_manager"
        }
        Some("missing_leader" | "leader_changed") => "project_leader",
        _ => return,
    };
    entry["blocker_role"] = json!(role);
}

// The local owner still sees the full brief. Do not inject text derived
// from disclosures into another host turn through its default directory.
// An explicit detail read records fresh provenance before returning text.
pub(in crate::store::work) fn host_page(
    db: &Connection,
    identity: &str,
    args: &Value,
) -> Result<Value> {
    let mut page = page(db, identity, args)?;
    if let Some(item) = page.get_mut("assignment") {
        describe_blocker(item);
    } else if let Some(items) = page.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            describe_blocker(item);
            if item["review_required"] == true {
                item.as_object_mut()
                    .unwrap()
                    .retain(|k, _| !matches!(k.as_str(), "summary" | "progress"));
            }
        }
    }
    Ok(page)
}

// A known id can be fetched directly even when omitted from the first page.
// Mutations require a versioned reference actually shown in this turn.
pub(super) fn shown(db: &Connection, turn: &Value, id: &str, revision: i64) -> Result<bool> {
    if turn["assignment_refs"]
        .as_array()
        .is_some_and(|refs| refs.contains(&json!([id, revision])))
    {
        return Ok(true);
    }
    Ok(db.prepare("SELECT 1 FROM chat_calls c WHERE c.turn=?1 AND c.session=?2
        AND c.tool IN ('assignment_read','assignment_create','assignment_revise')
        AND ((c.result->>'assignment_ref'=?3 AND c.result->>'revision'=?4)
        OR (c.result->>'$.assignment.assignment_ref'=?3 AND c.result->>'$.assignment.revision'=?4)
        OR EXISTS(SELECT 1 FROM json_each(c.result,'$.items') j WHERE j.value->>'assignment_ref'=?3 AND j.value->>'revision'=?4))")?
        .exists(params![field(turn,"request_id")?,field(turn,"session")?,id,revision])?)
}

// Historical local receipts keep their original text, but an old call id
// cannot reveal a project that is no longer in the authorized directory.
pub(in crate::store::work) fn check_evidence(
    db: &Connection,
    identity: &str,
    result: &Value,
) -> Result<()> {
    let entries = result["items"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(result.get("assignment"))
        .chain(
            result
                .get("arrangement")
                .filter(|v| v["assignment_ref"].is_string()),
        )
        .chain(result.get("assignment_ref").map(|_| result));
    for entry in entries {
        let record = facts::load(db, field(entry, "assignment_ref")?)?;
        if !record.visible(db, identity)? {
            return not_found("assignment_not_found");
        }
    }
    Ok(())
}

// A manager can accept after the secretary has already replied. Keep the
// answer intact and render later receipts separately on the original turn.
pub(in crate::store::work) fn handoffs(
    db: &Connection,
    audience: &str,
    turns: &mut [Value],
) -> Result<()> {
    let mut q=db.prepare("SELECT a.id,a.item
        FROM assignments a
        LEFT JOIN assignment_plans p ON p.assignment_id=a.id AND p.revision=a.revision AND p.purpose='manager_plan'
        LEFT JOIN assignment_attempts t ON t.attempt_id=p.attempt_id AND t.receipt->>'accepted'=1
        LEFT JOIN order_dispatch o ON o.source=a.source_id AND o.slot=a.item-1 AND o.uid=a.bound_uid
          AND o.constraints_json->>'assignment_ref'=a.id AND o.constraints_json->>'assignment_revision'=a.revision
        WHERE a.issuer='0' AND a.device='local' AND a.audience=? AND a.origin_turn=? AND a.withdrawn_ms IS NULL
          AND (a.creation_operation IS NOT NULL OR t.attempt_id IS NOT NULL OR o.order_id IS NOT NULL)
        ORDER BY a.item LIMIT 16")?;
    let mut execution = execution::Page::default();
    for turn in turns {
        let mut rows = q.query(params![audience, field(turn, "request_id")?])?;
        let mut receipts = Vec::new();
        let mut creations = Vec::new();
        while let Some(row) = rows.next()? {
            let current = facts::load(db, &row.get::<_, String>(0)?)?;
            if current.visible(db, audience)? {
                let summary = project(db, &current, false)?;
                if let Some(proof) = &current.created {
                    if proof.changed || proof.verified || proof.binding() == Binding::Stopped {
                        creations.push(json!({"item":row.get::<_,i64>(1)?,"assignment_ref":current.id,
                        "project":proof.project,"project_ref":proof.uid,"requested":current.project,
                        "verified":proof.verified,"changed":proof.changed,"gap":summary["blocked"]}));
                    }
                }
                // The local status is not part of a model-visible assignment page.
                if let Some(order) = current.order.as_deref().filter(|_| {
                    summary["claimed"].is_boolean()
                        && (summary["progress"].is_object()
                            || current.directory_only()
                            || current.needs_appointment
                                && current.ceiling["appointment_consent_format"].is_string())
                }) {
                    receipts.push(json!({"item":row.get::<_,i64>(1)?,"assignment_ref":current.id,"project":current.project,
                        "operation_id":current.operation,"route":summary["issued_via"],
                        "revision":current.revision,"order_id":current.order,"claimed":summary["claimed"],
                        "progress":summary["progress"],"local_status":execution.local(db,&current,order)?}));
                } else if summary["handoff"]["accepted"] == true {
                    receipts.push(json!({"item":row.get::<_,i64>(1)?,"assignment_ref":current.id,"project":current.project,
                        "revision":current.revision,"manager":summary["assigned_to"],"execution_choice":summary["execution_choice"],
                        "state":summary["state"],"execution_change":summary["execution_change"],"gap":if summary["intent"]=="staff" && summary["state"]=="complete" {json!("staffing_complete")}else{summary["blocked"].clone()}}));
                }
            }
        }
        if !creations.is_empty() {
            turn["assignment_projects"] = json!(creations);
        }
        if !receipts.is_empty() {
            turn["assignment_handoffs"] = json!(receipts);
        }
    }
    Ok(())
}
