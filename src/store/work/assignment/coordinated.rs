//! Link only an explicit, first-party intake to a manager consultation.
//! Later journal writes do not create, expand or wake a dispatch.
use super::*;
mod continuation;
pub(in crate::store::work) use continuation::offer;

const MEMBER_LIMIT: usize = 16;

fn malformed() -> Error {
    Error::Request("invalid_arrangement".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    anchor_item: i64,
    purpose: String,
    members: Vec<Member>,
    #[serde(default)]
    joint_checks: Vec<Check>,
    deadline_ms: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    item: i64,
    required: bool,
    deliverable: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    inputs: Vec<i64>,
    verifier_item: i64,
}

pub(super) enum Registration {
    New,
    Replay(Value),
}

// A grouped call seals the intake's complete set of slots, including
// independent items outside the selection. A new transport ID can replay
// exactly that call, never add an item or rebind an existing operation.
pub(super) fn intake(
    db: &Connection,
    input: &Input<'_>,
    args: &Value,
) -> Result<Option<Registration>> {
    let Some(source) = input.source else {
        return if args.get("arrangement").is_none() {
            Ok(None)
        } else {
            Err(malformed())
        };
    };
    let prior = db
        .query_row(
            "SELECT c.result->'arrangement',c.args FROM assignments a
         JOIN assignment_revisions v ON v.assignment_id=a.id AND v.revision=1
         JOIN chat_calls c ON c.id=v.call_id AND c.turn=a.origin_turn AND c.tool='assignment_create'
         WHERE a.source_id=? AND c.session=? AND a.audience=? AND c.result->>'state'='registered'
           AND json_type(c.args,'$.arrangement')='object' LIMIT 1",
            params![
                source,
                field(input.turn, "session")?,
                field(&input.turn["to"], "identity")?
            ],
            |row| Ok((stored_json(row.get(0)?)?, stored_json(row.get(1)?)?)),
        )
        .optional()?;
    if let Some((receipt, original)) = prior {
        if original != *args {
            return conflict("assignment_source_sealed");
        }
        // Never re-create a proposal from today's facts. Each entry still
        // passes the ordinary replay visibility check in Input::command.
        if receipt["state"] != "proposed"
            || !receipt["assignment_ref"].is_string()
            || !receipt["arrangement_revision"].is_i64()
        {
            return conflict("arrangement_unavailable");
        }
        // A continuation's anchor is not in this turn's new items. Recheck
        // its visibility too before returning the historical reference.
        if original["arrangement"].get("continue_from").is_some() {
            view::check_evidence(db, field(&input.turn["to"], "identity")?, &receipt)?;
        }
        return Ok(Some(Registration::Replay(json!({"state":"proposed",
            "assignment_ref":receipt["assignment_ref"],"arrangement_revision":receipt["arrangement_revision"]}))));
    }
    if args.get("arrangement").is_none() {
        return Ok(None);
    }
    let t = input.turn;
    if !input.arrangements_enabled || t["arrangement_format"] != 1 {
        return conflict("arrangements_disabled");
    }
    if !args["items"].is_array() || !args["arrangement"].is_object() {
        return Err(malformed());
    }
    check_turn(db, t, Some(source))?;
    Ok(Some(Registration::New))
}

// Check before offering a pin and before inserting any of this batch's
// slots. A read can look up an existing source but must never create one.
fn check_turn(db: &Connection, t: &Value, source: Option<&str>) -> Result<()> {
    if t["review_required"] == true
        || t["review_sources"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    {
        return conflict("review_required");
    }
    let existing: Option<String>;
    let id = match source {
        Some(id) => Some(id),
        None => {
            existing = db.query_row(
                "SELECT id FROM dispatch_sources WHERE issuer='0' AND device='local' AND request=?",
                [field(t,"request_id")?], |row|row.get(0)).optional()?;
            existing.as_deref()
        }
    };
    if db
        .prepare(
            "SELECT 1 FROM dispatch_call_items WHERE source_id=?1
            UNION ALL SELECT 1 FROM assignments WHERE source_id=?1",
        )?
        .exists([id])?
    {
        return conflict("assignment_source_sealed");
    }
    let active = director::appointment(db)?;
    if t["assignment_capability"] != CAPABILITY
        || !t["parent_turn"].is_null()
        || !t["resume_id"].is_null()
        || active["policy"]["level"] != 2
        || !active["agent"].is_string()
        || active["agent"] != t["assignment_office"]["agent"]
        || active["epoch"] != t["assignment_office"]["epoch"]
        || !director::authority::in_term(&active["policy"], now_ms())
    {
        return conflict("appointment_changed");
    }
    Ok(())
}

// Resolve typed item numbers through the actual registration receipts.
// No display position, project name or free-form field can supply an ID.
pub(super) fn save(
    tx: &Transaction<'_>,
    input: &Input<'_>,
    call: &str,
    raw: &Value,
    replies: &[Value],
) -> Result<Value> {
    if raw.get("continue_from").is_some() {
        return continuation::append(tx, input, call, raw, replies);
    }
    let spec: Selection = serde_json::from_value(raw.clone()).map_err(|_| malformed())?;
    let mut members = Vec::new();
    let selected = add_members(tx, spec.members, replies, &mut members)?;
    let resolve = |number: &i64| selected.get(number).copied().ok_or_else(malformed);
    let anchor = resolve(&spec.anchor_item)?;
    let operation = members
        .iter()
        .find(|m| m["assignment_ref"] == anchor)
        .ok_or_else(malformed)?;
    let mut checks = Vec::new();
    for check in spec.joint_checks {
        let inputs = check
            .inputs
            .iter()
            .map(resolve)
            .collect::<Result<Vec<_>>>()?;
        let verifier = resolve(&check.verifier_item)?;
        checks.push(json!({"inputs":inputs,"verifier_ref":verifier}));
    }
    let req = json!({"action":"personal.arrangement.save","assignment_ref":anchor,
        "operation_id":operation["operation_id"],"revision":1,"expected_revision":0,"request_id":call,
        "purpose":spec.purpose,"members":members,"joint_checks":checks,"deadline_ms":spec.deadline_ms});
    persist(tx, input, &req)
}

fn add_members<'a>(
    tx: &Transaction<'_>,
    additions: Vec<Member>,
    replies: &'a [Value],
    members: &mut Vec<Value>,
) -> Result<BTreeMap<i64, &'a str>> {
    if additions.is_empty() || members.len() + additions.len() > MEMBER_LIMIT {
        return Err(malformed());
    }
    let mut selected = BTreeMap::new();
    for member in additions {
        let row = replies
            .iter()
            .find(|r| r["item"] == member.item)
            .ok_or_else(malformed)?;
        let id = field(row, "assignment_ref")?;
        if selected.insert(member.item, id).is_some() {
            return Err(malformed());
        }
        let r = facts::load(tx, id)?;
        if r.revision != 1
            || r.intent != Intent::Execute
            || r.needs_appointment
            || r.uid.is_none()
            || !r.sources.is_empty()
            || !r.reviews.is_empty()
            || r.constraints["route"] == "leader"
            || !r.constraints["work_kind"].is_string()
        {
            return conflict("arrangement_unavailable");
        }
        members.push(
            json!({"assignment_ref":id,"operation_id":row["operation_id"],
            "revision":1,"required":member.required,"deliverable":member.deliverable}),
        );
    }
    Ok(selected)
}

fn persist(tx: &Transaction<'_>, input: &Input<'_>, req: &Value) -> Result<Value> {
    let saved = arrangement(
        tx,
        field(&input.turn["to"], "identity")?,
        req,
        input.arrangements_enabled,
    )?;
    // This model may see its own registration receipt, never the private
    // journal projection, owner details or another project's work status.
    Ok(
        json!({"state":saved["state"],"assignment_ref":req["assignment_ref"],"arrangement_revision":saved["arrangement_revision"]}),
    )
}

// Only original slots created together by the very same typed call can
// share one decision. The earlier anchor never joins a later consultation.
// Ordinary journal edits do not register assignments or authorize dispatch.
pub(in crate::store::work) fn linked(db: &Connection, id: &str) -> Result<Vec<String>> {
    let mut query = db.prepare(
        "SELECT other.assignment_id FROM arrangement_members m
         JOIN arrangement_revisions r USING(anchor_id,revision)
         JOIN assignment_revisions v ON v.assignment_id=m.assignment_id AND v.revision=m.assignment_revision
         JOIN assignments a ON a.id=v.assignment_id AND a.operation_id=m.operation_id AND a.audience=r.audience
         JOIN chat_calls c ON c.id=v.call_id AND c.id=r.request_id AND c.tool='assignment_create'
           AND c.turn=a.origin_turn AND json_type(c.args,'$.arrangement')='object'
         JOIN arrangement_members other ON other.anchor_id=m.anchor_id AND other.revision=m.revision
         JOIN assignment_revisions orig ON orig.assignment_id=other.assignment_id
           AND orig.revision=other.assignment_revision AND orig.call_id=c.id AND orig.turn=c.turn
         JOIN assignments b ON b.id=orig.assignment_id AND b.operation_id=other.operation_id
           AND b.source_id=a.source_id AND b.audience=a.audience
         JOIN assignments anchor ON anchor.id=r.anchor_id AND anchor.audience=a.audience
           AND anchor.issuer=a.issuer AND anchor.device=a.device
         WHERE m.assignment_id=? AND m.assignment_revision=1
           AND ((m.revision=1 AND anchor.source_id=a.source_id
                 AND anchor.item=c.args->>'$.arrangement.anchor_item')
             OR (anchor.source_id<>a.source_id
                 AND anchor.id=c.args->>'$.arrangement.continue_from.assignment_ref'
                 AND r.revision=(c.args->>'$.arrangement.continue_from.arrangement_revision')+1))
           AND EXISTS(SELECT 1 FROM json_each(c.args,CASE WHEN anchor.source_id=a.source_id
                        THEN '$.arrangement.members' ELSE '$.arrangement.additions' END) sel
                       WHERE sel.value->>'item'=a.item)
           AND EXISTS(SELECT 1 FROM json_each(c.args,CASE WHEN anchor.source_id=a.source_id
                        THEN '$.arrangement.members' ELSE '$.arrangement.additions' END) sel
                       WHERE sel.value->>'item'=b.item)
           AND other.assignment_revision=1 AND a.issuer='0' AND a.device='local'
           AND b.issuer=a.issuer AND b.device=a.device AND r.issuer=a.issuer AND r.device=a.device
         ORDER BY other.position LIMIT 16")?;
    let rows = query.query_map([id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

// Reserve already eligible siblings before the first queue wake. Their own
// outbox entries still run normally and see those exact reservations.
pub(super) fn reserve_siblings(db: &Connection, id: &str) -> Result<()> {
    for other in linked(db, id)? {
        if other == id {
            continue;
        }
        let r = facts::load(db, &other)?;
        if r.revision != 1 || r.withdrawn || r.order.is_some() || r.dispatch.is_some() {
            continue;
        }
        let facts = r.facts(db)?;
        if issuance::advance(db, &r, &facts)? {
            planning::refresh_attention(db, &other, now_ms())?;
        }
    }
    Ok(())
}
