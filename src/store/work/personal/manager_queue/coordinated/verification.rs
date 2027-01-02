//! An optional recommendation within a single original L2 batch. This
//! selects responsibility only. It does not approve a read, a Run, or work.
use super::*;

#[cfg(test)]
thread_local! {
    static TEST_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(in crate::store::work) fn test_enabled(on: bool) -> impl Drop {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_ENABLED.set(self.0);
        }
    }
    Reset(TEST_ENABLED.replace(Some(on)))
}

pub(in crate::store::work) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ENABLED.get() {
        return on;
    }
    arrangements_enabled() && std::env::var("MPA_MANAGER_VERIFICATION").as_deref() == Ok("on")
}

struct Part<'a> {
    ticket: &'a Value,
    item: i64,
    uid: String,
    read_only: bool,
    local_only: bool,
}

struct Group {
    anchor: String,
    source: String,
    call: String,
    proposal: String,
    checks: Value,
    original: Value,
}

impl Group {
    // A later save or a continuation can never give an ordinary manager
    // ticket new meaning. Read only the typed check and its immutable pin.
    fn original(db: &Connection, ticket: &Value) -> Result<Option<Self>> {
        Ok(db.query_row(
            "SELECT r.anchor_id,a.source_id,c.id,r.digest,r.joint_checks,c.args->'$.arrangement.joint_checks'
             FROM assignments a JOIN assignment_revisions v ON v.assignment_id=a.id AND v.revision=1
             JOIN chat_calls c ON c.id=v.call_id AND c.turn=a.origin_turn AND c.tool='assignment_create'
             JOIN arrangement_revisions r ON r.request_id=c.id AND r.revision=1
                AND r.issuer='0' AND r.device='local' AND r.audience=a.audience
             JOIN assignments anchor ON anchor.id=r.anchor_id AND anchor.source_id=a.source_id
                AND anchor.item=c.args->>'$.arrangement.anchor_item'
             WHERE a.id=? AND json_type(c.args,'$.arrangement.joint_checks')='array'
               AND NOT EXISTS(SELECT 1 FROM arrangement_revisions newer
                 WHERE newer.anchor_id=r.anchor_id AND newer.revision>r.revision)",
            [field(ticket,"assignment_ref")?], |r| Ok(Self{
                anchor:r.get(0)?, source:r.get(1)?, call:r.get(2)?, proposal:r.get(3)?,
                checks:stored_json(r.get(4)?)?, original:stored_json(r.get(5)?)?
            })).optional()?)
    }

    fn part<'a>(&self, db: &Connection, ticket: &'a Value) -> Result<Option<Part<'a>>> {
        Ok(db
            .prepare_cached(
                "SELECT a.item,m.uid,v.constraints_json->>'work_kind' IS 'read_only',
                    v.constraints_json->>'delivery' IS 'local_only'
             FROM arrangement_members m JOIN assignments a ON a.id=m.assignment_id
               AND a.source_id=?1 AND a.bound_uid=m.uid AND a.operation_id=m.operation_id
             JOIN assignment_revisions v ON v.assignment_id=a.id AND v.revision=1 AND v.call_id=?2
             WHERE m.anchor_id=?3 AND m.revision=1 AND m.assignment_revision=1
               AND a.id=?4 AND a.operation_id=?5 AND a.revision=1 AND a.withdrawn_ms IS NULL",
            )?
            .query_row(
                params![
                    self.source,
                    self.call,
                    self.anchor,
                    field(ticket, "assignment_ref")?,
                    field(ticket, "operation_id")?
                ],
                |r| {
                    Ok(Part {
                        ticket,
                        item: r.get(0)?,
                        uid: r.get(1)?,
                        read_only: r.get(2)?,
                        local_only: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    // No unlisted operation, project name, assignment ID, private brief,
    // journal index, omitted count or hidden check reaches the manager.
    fn offer(&self, index: usize, parts: &BTreeMap<&str, Part<'_>>) -> Option<Value> {
        let check = &self.checks[index];
        let requested = &self.original[index];
        let verifier = parts.get(check["verifier_ref"].as_str()?)?;
        let inputs = check["inputs"].as_array()?;
        if !verifier.read_only
            || requested["verifier_item"] != verifier.item
            || !(2..=15).contains(&inputs.len())
            || requested["inputs"].as_array()?.len() != inputs.len()
        {
            return None;
        }
        let mut providers = Vec::new();
        let mut operations = Vec::new();
        for (position, id) in inputs.iter().enumerate() {
            let part = parts.get(id.as_str()?)?;
            if part.uid == verifier.uid
                || part.local_only
                || requested["inputs"][position] != part.item
            {
                return None;
            }
            providers.push(part.ticket);
            operations.push(&part.ticket["operation_id"]);
        }
        let pin = sha256_hex(
            &json!([
                "manager-verification-v1",
                self.source,
                self.call,
                self.anchor,
                1,
                self.proposal,
                index,
                check,
                providers,
                verifier.ticket
            ])
            .to_string(),
        );
        Some(
            json!({"check_ref":pin,"inputs":operations,"verifier_operation":verifier.ticket["operation_id"]}),
        )
    }

    fn choices(&self, db: &Connection, tickets: &[Value]) -> Result<Vec<Value>> {
        let mut parts = BTreeMap::new();
        for t in tickets {
            if let Some(part) = self.part(db, t)? {
                parts.insert(field(t, "assignment_ref")?, part);
            }
        }
        let count = self.checks.as_array().map_or(0, Vec::len);
        Ok((0..count)
            .filter_map(|index| self.offer(index, &parts))
            .collect())
    }
}

pub(super) fn offers(db: &Connection, tickets: &[Value]) -> Result<Vec<Value>> {
    let Some(group) = Group::original(db, &tickets[0])? else {
        return Ok(Vec::new());
    };
    group.choices(db, tickets)
}

// Independent, individually sent tickets must never be joined after the
// fact. This connection-local send fence is used only before the first
// receipt. The receipt itself survives a restart without this table.
pub(super) fn send(db: &Connection, batch: &Value) -> Result<()> {
    let Some(checks) = batch.get("joint_checks") else {
        return Ok(());
    };
    if !enabled()
        || !checks[0].is_object()
        || *checks != json!(offers(db, batch["tickets"].as_array().ok_or_else(stale)?)?)
    {
        return Err(stale());
    }
    db.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS manager_verification_sends(
        batch TEXT NOT NULL, operation TEXT NOT NULL, attempt TEXT NOT NULL,
        PRIMARY KEY(batch, attempt)) WITHOUT ROWID;
        DELETE FROM temp.manager_verification_sends AS s WHERE NOT EXISTS(
          SELECT 1 FROM dispatch_attempts t WHERE t.operation=s.operation AND t.attempt=s.attempt
          AND t.action='manager' AND t.state='sent' AND t.receipt IS NULL);",
    )?;
    // A withdrawal can retire the first item while its siblings are
    // still answering. Keep the batch until its last active send ends.
    let pin = sha256_hex(&batch.to_string());
    db.execute(
        "INSERT INTO temp.manager_verification_sends
        SELECT ?1, value->>'operation_id', value->>'attempt' FROM json_each(?2)",
        params![pin, batch["tickets"].to_string()],
    )?;
    Ok(())
}

fn sent(db: &Connection, pin: &str) -> Result<bool> {
    Ok(db.prepare("SELECT 1 FROM temp.sqlite_schema WHERE type='table' AND name='manager_verification_sends'")?.exists([])?
        && db.prepare("SELECT 1 FROM temp.manager_verification_sends WHERE batch=?")?.exists([pin])?)
}

fn active<'a>(db: &Connection, tickets: &Members<'a>) -> Result<BTreeSet<&'a str>> {
    let mut live = BTreeSet::new();
    for (&op, (ticket, retired)) in tickets {
        if *retired {
            continue;
        }
        let job = Job::load(db, ticket)?;
        if job.state != "sent" || job.receipt.is_some() {
            continue;
        }
        match job.validate_ticket(db, ticket) {
            Ok(_) => {
                live.insert(op);
            }
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => (),
        }
    }
    Ok(live)
}

// Validate the whole selection before recording the first recommendation.
// A valid choice that has since lost a grant is marked ineffective, without
// suppressing a sibling or making it effective if a grant returns later.
pub(super) fn choices(
    db: &Connection,
    batch: &Value,
    tickets: &Members<'_>,
    args: &Value,
) -> Result<BTreeMap<String, Value>> {
    let mut results = BTreeMap::new();
    let Some(request) = args.get("verification_refs") else {
        return Ok(results);
    };
    let requested = request
        .as_array()
        .filter(|a| (1..=16).contains(&a.len()))
        .ok_or_else(stale)?;
    let offered = batch["joint_checks"].as_array().ok_or_else(stale)?;
    let mut seen = BTreeSet::new();
    let mut groups: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for pin in requested {
        let reference = pin.as_str().ok_or_else(stale)?;
        if !seen.insert(reference) {
            return Err(stale());
        }
        let check = offered
            .iter()
            .find(|c| c["check_ref"] == reference)
            .ok_or_else(stale)?;
        groups
            .entry(field(check, "verifier_operation")?)
            .or_default()
            .push(check);
    }
    let fingerprint = sha256_hex(&batch.to_string());
    let sending = sent(db, &fingerprint)?;
    let current = if sending && enabled() {
        // Several checks can share one input. Recheck each ticket once
        // in this transaction, without caching eligibility across calls.
        let live = active(db, tickets)?;
        let choices = offers(db, batch["tickets"].as_array().ok_or_else(stale)?)?;
        choices
            .into_iter()
            .filter(|c| {
                c["inputs"].as_array().is_some_and(|inputs| {
                    inputs
                        .iter()
                        .chain([&c["verifier_operation"]])
                        .all(|op| op.as_str().is_some_and(|key| live.contains(key)))
                })
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    for (op, checks) in groups {
        let (ticket, retired) = tickets.get(op).ok_or_else(stale)?;
        if *retired {
            continue;
        }
        let job = Job::load(db, ticket)?;
        let refs: Vec<_> = checks.iter().map(|check| &check["check_ref"]).collect();
        if let Some(prior) = job.receipt {
            let saved = &prior["verification"];
            if saved["batch"] != fingerprint || saved["requested"] != json!(refs) {
                return Err(stale());
            }
            results.insert(op.to_owned(), saved.clone());
            continue;
        }
        if !sending {
            return Err(stale());
        }
        let mut selected = Vec::new();
        for check in &checks {
            if current.contains(check) {
                selected.push(&check["check_ref"]);
            }
        }
        results.insert(
            op.to_owned(),
            json!({"format":1,"batch":fingerprint,"requested":refs,"selected":selected}),
        );
    }
    Ok(results)
}

// Called only after the local resolver checked the actual issued roots,
// current participants and independent verifier for this exact group.
// Rebuild the recommendation from completed receipts, never from the
// short-lived send fence, a caller's pin or the UI's previous projection.
pub(in crate::store::work) fn selected(
    db: &Connection,
    anchor: &str,
    revision: i64,
    index: usize,
    check: &Value,
) -> Result<Option<String>> {
    if db.is_autocommit() || !enabled() || revision != 1 {
        return Ok(None);
    }
    match recorded(db, anchor, index, check) {
        Ok(pin) => Ok(Some(pin)),
        Err(e @ Error::Storage(_)) => Err(e),
        Err(_) => Ok(None),
    }
}

fn recorded(db: &Connection, anchor: &str, index: usize, check: &Value) -> Result<String> {
    let office = director::appointment(db)?;
    let manager = address::role(db, "0", "manager", None)?.address;
    let service = secretary::Service::load(db)?;
    let verifier = field(check, "verifier_ref")?;
    let mut tickets = Vec::new();
    let mut advice = Value::Null;
    let mut query = db.prepare_cached(
        "SELECT d.operation,d.attempt FROM assignments a JOIN dispatch_actions d
          ON d.uid=a.bound_uid AND d.source=a.source_id AND d.slot=a.item-1
          AND d.action='manager' AND d.operation=a.operation_id
          JOIN order_dispatch o ON o.uid=d.uid AND o.source=d.source AND o.slot=d.slot
          WHERE a.id=? AND a.revision=1 AND a.withdrawn_ms IS NULL",
    )?;
    for assignment in
        std::iter::once(&check["verifier_ref"]).chain(check["inputs"].as_array().ok_or_else(stale)?)
    {
        let id = assignment.as_str().ok_or_else(stale)?;
        let target = query
            .query_row([id], |r| {
                Ok(json!({
                    "operation_id": r.get::<_,String>(0)?, "attempt":r.get::<_,String>(1)?
                }))
            })
            .optional()?
            .ok_or_else(stale)?;
        let job = Job::load(db, &target)?;
        let ticket = job.assignment_ticket(id)?;
        let project = field(&job.constraints, "project")?;
        let uid = &job.binding.uid;
        let version = ticket["version"].as_i64().ok_or_else(stale)?;
        let reply = job.receipt.as_ref().ok_or_else(stale)?;
        let owner = field(&ticket, "agent")?;
        let p = Store::query_project(db, project)?.ok_or_else(stale)?;
        let board = Board::load(db, &p)?;
        if job.state != "completed"
            || job.assignment.as_deref() != Some(id)
            || reply["ticket"] != ticket
            || ticket["assignment_revision"] != 1
            || ticket["manager"] != manager.id
            || ticket["epoch"] != office["epoch"]
            || job.constraints["manager_identity"] != manager.identity
            || !director::authority::permits_dispatch(&office["policy"], project, uid, now_ms())
            || !service.can_create(project, uid)
            || version != service.version() && !service.preserves_assignment(project, uid, version)
            || knowledge::uid(db, project)? != *uid
            || !board.seats.contains_key(owner)
            || board.appointments.get(owner).map(String::as_str)
                != Some(field(&ticket, "appointment")?)
            || ticket["identity"] != address::person(db, owner)?.address.identity
            || reply["submission"]["operation_id"] != job.operation
        {
            return Err(stale());
        }
        Job::check_advice(&ticket, &reply["submission"])?;
        if id == verifier {
            advice = reply["verification"].clone();
        }
        tickets.push(ticket);
    }
    let group = Group::original(db, &tickets[0])?.ok_or_else(stale)?;
    if group.anchor != anchor || group.checks[index] != *check || advice["format"] != 1 {
        return Err(stale());
    }
    let mut parts = BTreeMap::new();
    for t in &tickets {
        if !same_office(&tickets[0], t) {
            return Err(stale());
        }
        parts.insert(
            field(t, "assignment_ref")?,
            group.part(db, t)?.ok_or_else(stale)?,
        );
    }
    let offer = group.offer(index, &parts).ok_or_else(stale)?;
    let pin = &offer["check_ref"];
    for key in ["requested", "selected"] {
        if !advice[key]
            .as_array()
            .is_some_and(|refs| refs.contains(pin))
        {
            return Err(stale());
        }
    }
    Ok(field(&offer, "check_ref")?.to_owned())
}
