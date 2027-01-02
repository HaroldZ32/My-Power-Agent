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

fn verified_root(db: &Connection, r: &facts::Record) -> Result<bool> {
    let Some(order) = &r.order else {
        return Ok(false);
    };
    let status = execution::Page::default().local(db, r, order)?;
    Ok(status["order_version"].is_u64()
        && !matches!(
            status["phase"].as_str(),
            None | Some("reconcile" | "unverified" | "cancelled")
        )
        && status["needs_reconciliation"] != true)
}

// The same human can group their own issued goal with a new goal without
// granting project reads. Check the original manager's completed operation
// locally. No order, project result or owner data enters the offered pin.
fn private_receipt(db: &Connection, r: &facts::Record, live: &Facts) -> Result<bool> {
    use crate::store::dispatch::Action;
    if !live.execution
        || live.paused
        || !matches!(live.route, Route::Manager | Route::Offline)
        || !verified_root(db, r)?
    {
        return Ok(false);
    }
    let binding = issuance::binding(db, r)?;
    let Some(issued) = binding.item().lookup(db, Action::Manager)? else {
        return Ok(false);
    };
    let Some(receipt) = issued.receipt else {
        return Ok(false);
    };
    let ticket = &receipt["ticket"];
    Ok(issued.state == "completed"
        && issued.operation == r.operation
        && ticket["assignment_ref"] == r.id
        && ticket["assignment_revision"] == r.revision
        && ticket["attempt"] == issued.attempt
        && ticket["manager"] == r.ceiling["office"]["agent"]
        && ticket["epoch"] == r.ceiling["office"]["epoch"]
        && ticket["operation_id"] == r.operation
        && ticket["assignee_ref"].is_string()
        && ticket["assignee_ref"] == receipt["submission"]["assignee_ref"]
        && receipt["submission"]["operation_id"] == r.operation)
}

fn eligible(db: &Connection, turn: &Value, r: &facts::Record) -> Result<bool> {
    if !r.visible(db, field(&turn["to"], "identity")?)?
        || r.withdrawn
        || r.intent != Intent::Execute
        || r.needs_appointment
        || r.uid.is_none()
        || !r.sources.is_empty()
        || !r.reviews.is_empty()
        || r.authority["session"] != field(turn, "session")?
    {
        return Ok(false);
    }
    let live = r.facts(db)?;
    Ok(live.authorized
        && !live.manager_changed
        && !live.leader_changed
        && !live.unknown
        && live.project == Binding::Bound
        && live.leader
        && (!r.directory_only() || private_receipt(db, r, &live)?))
}

// A non-anchor member already belongs to its original objective. Do not
// treat an issued member as a standalone order, even after a local edit.
fn standalone(db: &Connection, r: &facts::Record) -> Result<bool> {
    if r.order.is_none() {
        return Ok(false);
    }
    if !db.prepare_cached(
        "SELECT 1 FROM assignment_revisions v JOIN chat_calls c ON c.id=v.call_id AND c.turn=v.turn
         WHERE v.assignment_id=?1 AND v.revision=?2 AND v.kind='create'
           AND c.session=?3 AND c.tool='assignment_create' AND c.result->>'state'='registered'
           AND NOT EXISTS(SELECT 1 FROM arrangement_members WHERE assignment_id=?1)"
    )?.exists(params![r.id, r.revision, r.authority["session"].as_str()])? {
        return Ok(false);
    }
    // The private path already checked its root in eligible().
    Ok(r.directory_only() || verified_root(db, r)?)
}

struct Continuation {
    anchor: facts::Record,
    revision: i64,
    proposal: Option<Value>,
}

// Recompute in each transaction. The local journal projection authorizes
// every original slot without calling assignment_read or exposing its data.
fn current(tx: &Transaction<'_>, t: &Value, id: &str) -> Result<Continuation> {
    let r = facts::load(tx, id)?;
    if !eligible(tx, t, &r)? || !tx.prepare("SELECT 1 FROM assignments WHERE id=? AND origin_turn<>? AND issuer='0' AND device='local'")?
        .exists(params![id,field(t,"request_id")?])? {
        return Err(unavailable());
    }
    // Private local edits can only be extended by the user.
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
        Some((rev, true)) if rev < i64::MAX => rev,
        None if standalone(tx, &r)? => 0,
        _ => return Err(unavailable()),
    };
    let proposal = if revision == 0 {
        None
    } else {
        let prior = arrangement(
            tx,
            &r.audience,
            &json!({"action":"personal.arrangement.get","assignment_ref":r.id,
                "revision":r.revision,"operation_id":r.operation,"arrangement_revision":revision}),
            false,
        )?;
        if prior["state"] != "proposed" || prior["latest_revision"] != revision {
            return Err(unavailable());
        }
        let members = prior["members"].as_array().ok_or_else(unavailable)?;
        if members.len() >= MEMBER_LIMIT {
            return Err(unavailable());
        }
        for original in members {
            if original["needs_reconciliation"] != false || original["state"] == "unverified" {
                return Err(unavailable());
            }
            let member = field(original, "assignment_ref")?;
            let other;
            let record = if member == id {
                &r
            } else {
                other = facts::load(tx, member)?;
                if !eligible(tx, t, &other)? {
                    return Err(unavailable());
                }
                &other
            };
            // A private receipt never upgrades to an owner lookup. A normal
            // grant that has since been revoked cannot use this exception.
            let expected = if record.directory_only() {
                "restricted"
            } else {
                "verified"
            };
            if original["owner_status"] != expected {
                return Err(unavailable());
            }
        }
        Some(prior)
    };
    Ok(Continuation {
        anchor: r,
        revision,
        proposal,
    })
}

pub(in crate::store::work) fn offer(
    tx: &Transaction<'_>,
    t: &Value,
    page: &mut Value,
) -> Result<()> {
    let Some(id) = page["assignment"]["assignment_ref"].as_str() else {
        return Ok(());
    };
    // Loss of a sibling's authority or an obsolete proposal should only
    // suppress the optional reference. Preserve the ordinary private read.
    match check_turn(tx, t, None).and_then(|()| current(tx, t, id)) {
        Ok(base) => {
            page["assignment"]["continue_from"] = json!({
                "assignment_ref":base.anchor.id,"revision":base.anchor.revision,"arrangement_revision":base.revision
            })
        }
        Err(e @ Error::Storage(_)) => return Err(e),
        Err(_) => {}
    }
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
    let prior = current(tx, t, id)?;
    let r = prior.anchor;
    if revision != r.revision || previous != prior.revision {
        return Err(unavailable());
    }
    let mut req = json!({"action":"personal.arrangement.save","assignment_ref":r.id,
         "revision":r.revision,"operation_id":r.operation,"expected_revision":previous,
         "request_id":call});
    let mut members = Vec::new();
    if let Some(proposal) = prior.proposal {
        if raw.get("start").is_some() {
            return Err(malformed());
        }
        for k in ["purpose", "deadline_ms", "joint_checks"] {
            req[k] = proposal[k].clone();
        }
        for original in proposal["members"].as_array().ok_or_else(unavailable)? {
            members.push(
                json!({"assignment_ref":original["assignment_ref"],"operation_id":original["operation_id"],"revision":original["revision"],
                "required":original["required"],"deliverable":original["deliverable"]}),
            );
        }
    } else {
        let start = ext.start.ok_or_else(malformed)?;
        req["purpose"] = json!(start.purpose);
        members.push(json!({"assignment_ref":r.id,"revision":r.revision,
            "operation_id":r.operation,"required":true,"deliverable":start.original_deliverable}));
    }
    add_members(tx, ext.additions, replies, &mut members)?;
    req["members"] = json!(members);
    persist(tx, input, &req)
}
