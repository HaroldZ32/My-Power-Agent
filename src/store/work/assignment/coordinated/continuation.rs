//! Add new outcomes from this turn without re-registering old slots.
//! The model gets a versioned reference, never the local proposal contents.
use super::*;

fn unavailable() -> Error {
    Error::Conflict("arrangement_unavailable".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Extension {
    continue_from: Value,
    additions: Vec<Member>,
    start: Option<Start>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    purpose: String,
    original_deliverable: String,
}

fn eligible(db: &Connection, turn: &Value, r: &facts::Record) -> Result<bool> {
    if !r.visible(db, field(&turn["to"], "identity")?)?
        || r.withdrawn
        || r.intent != Intent::Execute
        || r.directory_only()
        || r.needs_appointment
        || r.uid.is_none()
        || !r.sources.is_empty()
        || !r.reviews.is_empty()
        || r.authority["session"] != turn["session"]
    {
        return Ok(false);
    }
    let live = r.facts(db)?;
    Ok(live.authorized
        && !live.manager_changed
        && !live.leader_changed
        && !live.unknown
        && live.project == Binding::Bound
        && live.leader)
}

// A non-anchor member already belongs to its original objective. Do not
// treat an issued member as a standalone order, even after a local edit.
fn standalone(db: &Connection, r: &facts::Record) -> Result<bool> {
    Ok(r.order.is_some()
        && !db
            .prepare_cached("SELECT 1 FROM arrangement_members WHERE assignment_id=?")?
            .exists([&r.id])?)
}

// Only secretary-created proposals can be extended here. Locally edited
// plans remain under the user's control and are never imported by a model.
pub(in crate::store::work) fn offer(
    tx: &Transaction<'_>,
    t: &Value,
    page: &mut Value,
) -> Result<()> {
    let Some(id) = page["assignment"]["assignment_ref"].as_str() else {
        return Ok(());
    };
    let r = facts::load(tx, id)?;
    if !eligible(tx, t, &r)? {
        return Ok(());
    }
    let latest = tx.query_row(
        "SELECT r.revision, EXISTS(
           SELECT 1 FROM chat_calls c JOIN assignment_revisions v ON v.call_id=c.id AND v.turn=c.turn
           JOIN arrangement_members m ON m.anchor_id=r.anchor_id AND m.revision=r.revision
             AND m.assignment_id=v.assignment_id AND m.assignment_revision=v.revision
           WHERE c.id=r.request_id AND c.tool='assignment_create' AND c.session=?3
             AND c.result->>'state'='registered'
             AND c.result->>'$.arrangement.assignment_ref'=r.anchor_id
             AND c.result->>'$.arrangement.arrangement_revision'=r.revision
             AND json_type(c.args,'$.arrangement')='object')
         FROM arrangement_revisions r WHERE r.anchor_id=?1 AND r.issuer='0'
           AND r.device='local' AND r.audience=?2 ORDER BY r.revision DESC LIMIT 1",
        params![id, r.audience, field(t,"session")?],
        |row| Ok((row.get::<_,i64>(0)?,row.get::<_,bool>(1)?))
    ).optional()?;
    let revision = match latest {
        Some((rev, true)) => rev,
        None if standalone(tx, &r)? => 0,
        _ => return Ok(()),
    };
    if !tx.prepare("SELECT 1 FROM assignments WHERE id=? AND origin_turn<>? AND issuer='0' AND device='local'")?
        .exists(params![id,field(t,"request_id")?])? {
        return Ok(());
    }
    page["assignment"]["continue_from"] = json!({
        "assignment_ref":r.id,"revision":r.revision,"arrangement_revision":revision
    });
    Ok(())
}

pub(super) fn append(
    tx: &Transaction<'_>,
    input: &Input<'_>,
    call: &str,
    raw: &Value,
    replies: &[Value],
) -> Result<Value> {
    let ext: Extension = serde_json::from_value(raw.clone()).map_err(|_| malformed())?;
    let base = &ext.continue_from;
    let t = input.turn;
    let id = field(base, "assignment_ref")?;
    models::check_fields(
        base,
        &["assignment_ref", "revision", "arrangement_revision"],
    )
    .map_err(|_| malformed())?;
    let revision = base["revision"]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or_else(malformed)?;
    let previous = base["arrangement_revision"]
        .as_i64()
        .filter(|v| *v >= 0)
        .ok_or_else(malformed)?;
    // A previous message, an inferred ID or a page summary is not a pin.
    // Require this exact reference in a completed lookup in this session.
    let shown = tx
        .prepare(
            "SELECT 1 FROM chat_calls
         WHERE session=? AND turn=? AND tool='assignment_read' AND result->>'state'='verified'
           AND result->>'$.assignment.assignment_ref'=?3
           AND result->>'$.assignment.continue_from.assignment_ref'=?3
           AND result->>'$.assignment.continue_from.revision'=?4
           AND result->>'$.assignment.continue_from.arrangement_revision'=?5",
        )?
        .exists(params![
            field(t, "session")?,
            field(t, "request_id")?,
            id,
            revision,
            previous
        ])?;
    if !shown {
        return Err(unavailable());
    }
    let r = facts::load(tx, id)?;
    if base["revision"] != r.revision || !eligible(tx, t, &r)? {
        return Err(unavailable());
    }
    let mut req = json!({"action":"personal.arrangement.save","assignment_ref":r.id,
         "revision":r.revision,"operation_id":r.operation,"expected_revision":previous,
         "request_id":call});
    let mut members = Vec::new();
    if previous == 0 {
        if !standalone(tx, &r)? {
            return Err(unavailable());
        }
        let start = ext.start.ok_or_else(malformed)?;
        req["purpose"] = json!(start.purpose);
        members.push(json!({"assignment_ref":r.id,"revision":r.revision,
            "operation_id":r.operation,"required":true,"deliverable":start.original_deliverable}));
    } else {
        if raw.get("start").is_some() {
            return Err(malformed());
        }
        let prior = arrangement(
            tx,
            &r.audience,
            &json!({"action":"personal.arrangement.get",
             "assignment_ref":r.id,"revision":r.revision,"operation_id":r.operation,
             "arrangement_revision":previous}),
            false,
        )?;
        if prior["state"] != "proposed" || prior["latest_revision"] != previous {
            return Err(unavailable());
        }
        for k in ["purpose", "deadline_ms", "joint_checks"] {
            req[k] = prior[k].clone();
        }
        for original in prior["members"].as_array().ok_or_else(unavailable)? {
            let old = facts::load(tx, field(original, "assignment_ref")?)?;
            if original["owner_status"] != "verified"
                || original["needs_reconciliation"] != false
                || !eligible(tx, t, &old)?
            {
                return Err(unavailable());
            }
            members.push(
                json!({"assignment_ref":old.id,"operation_id":old.operation,"revision":old.revision,
                "required":original["required"],"deliverable":original["deliverable"]}),
            );
        }
    }
    add_members(tx, ext.additions, replies, &mut members)?;
    req["members"] = json!(members);
    persist(tx, input, &req)
}
