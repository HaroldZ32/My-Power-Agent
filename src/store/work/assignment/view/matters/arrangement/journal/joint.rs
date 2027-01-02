//! Resolve the exact local assignment group on a single mailbox cut.
//! This is not a material permit, a Run credential, or a review receipt.
use super::*;
use relation::evidence::joint::{Access, Contributors, Root};

#[cfg(test)]
pub(in crate::store::work) mod tests;

#[derive(PartialEq, Eq)]
pub(in crate::store::work) struct Person {
    pub id: String,
    pub identity: String,
    pub appointment: String,
}

#[derive(PartialEq, Eq)]
pub(in crate::store::work) struct Provider {
    pub assignment_ref: String,
    pub uid: String,
    pub root_id: String,
    pub root_version: u64,
    pub relation_id: String,
    pub grant_id: String,
    pub adoption_id: String,
    pub input_digest: String,
    pub snapshot_id: String,
    pub revision: i64,
}

#[derive(PartialEq, Eq)]
pub(in crate::store::work) struct Context {
    pub verifier_ref: String,
    pub uid: String,
    pub root_id: String,
    pub root_version: u64,
    pub step_id: String,
    pub step_version: u64,
    pub member: Person,
    pub leader: Person,
    pub providers: Vec<Provider>,
    /// Explicit responsibility only, never an authorization to read or execute.
    pub manager_selection: Option<String>,
    pub environment: String,
    pub expires_ms: i64,
    pub digest: String,
}

fn missing() -> Error {
    Error::Conflict("arrangement_unavailable".into())
}

fn person(db: &Connection, b: &Board, o: &Order) -> Result<Option<Person>> {
    let Some(identity) = b.owner_identity(o) else {
        return Ok(None);
    };
    let Some(term) = b.appointments.get(&o.owner) else {
        return Ok(None);
    };
    if !o.owner_verified
        || o.owner == "0"
        || identity.is_empty()
        || term.is_empty()
        || !b.seats.contains_key(&o.owner)
        || b.runtime_errors.contains_key(&o.owner)
        || b.pending_runtimes.contains_key(&o.owner)
        || o.merged_into.is_some()
        || o.reconciliation.is_some()
        || !db
            .prepare_cached("SELECT 1 FROM person_profiles WHERE agent=? AND identity=?")?
            .exists(params![o.owner, identity])?
    {
        return Ok(None);
    }
    Ok(Some(Person {
        id: o.owner.clone(),
        identity: identity.into(),
        appointment: term.clone(),
    }))
}

// Use only the typed root index. It is populated by execution::issued and
// phase verification after matching the completed protocol-3 Root action.
fn verify_root(
    db: &Connection,
    cache: &mut execution::Page,
    record: &Record,
    live: &Facts,
    original: &Snapshot,
) -> Result<()> {
    let id = record.order.as_deref().ok_or_else(missing)?;
    cache.local(db, record, id)?;
    let (uid, project, board, order) = cache.root(&record.id).ok_or_else(missing)?;
    if live.unknown
        || live.paused
        || live.project != Binding::Bound
        || record.intent != Intent::Execute
        || id != order.id
        || project.status != "active"
        || !board.enabled
        || board.dispatch.paused()
        || !board.leader(&order.owner)
        || board
            .orders
            .iter()
            .any(|child| child.parent.as_ref() == Some(&order.id) && child.reconciliation.is_some())
        || migration_pending(db, &project.name)?
    {
        return Err(missing());
    }
    let (current, status) = snapshot(db, record)?;
    let OwnerState::Current { by_appointment } = status else {
        return Err(missing());
    };
    let leader = person(db, board, order)?.ok_or_else(missing)?;
    let owner = current.owner.ok_or_else(missing)?;
    if current.uid != uid
        || owner["agent"] != leader.id
        || owner["appointment"] != leader.appointment
        || !(original.owner.as_ref() == Some(&owner) || original.owner_vacant && by_appointment)
    {
        return Err(missing());
    }
    Ok(())
}

fn recipient<'a>(
    db: &Connection,
    target: Root<'a>,
    authors: &Contributors,
) -> Result<(&'a Order, Person, Person, String)> {
    let b = target.board;
    let leader = person(db, b, target.order)?.ok_or_else(missing)?;
    if !target.order.read_only
        || !target.order.write_paths.is_empty()
        || authors.excludes(&leader.id, &leader.identity)
    {
        return Err(missing());
    }
    let mut selected = None;
    for child in b.orders.iter().filter(|o| {
        o.parent.as_ref() == Some(&target.order.id) && o.read_only && o.integration_check.is_none()
    }) {
        let Some(member) = person(db, b, child)? else {
            continue;
        };
        if member.id == leader.id
            || member.identity == leader.identity
            || authors.excludes(&member.id, &member.identity)
        {
            continue;
        }
        if let Some(step) = target.recipient(db, child)? {
            if selected.is_some() {
                return Err(missing());
            }
            selected = Some((child, member, step));
        }
    }
    let (child, member, step) = selected.ok_or_else(missing)?;
    Ok((child, member, leader, step))
}

// The ordinary issuance gate cannot be replayed after a Root exists.
// Recheck the private Manager decision against that Root's immutable
// constraints and today's office, project scope and assignee appointment.
fn manager(
    db: &Connection,
    r: &Record,
    live: &Facts,
    leader: &Person,
    member: &Person,
) -> Result<String> {
    use crate::store::dispatch::Action;

    if !live.execution
        || live.manager_changed
        || live.leader_changed
        || !matches!(live.route, Route::Manager | Route::Offline)
    {
        return Err(missing());
    }
    let office = address::role(db, "0", "manager", None)?.address;
    let binding = issuance::binding(db, r)?;
    let issued = binding
        .item()
        .lookup(db, Action::Manager)?
        .ok_or_else(missing)?;
    let reply = issued.receipt.ok_or_else(missing)?;
    let limits: Value = db
        .query_row(
            "SELECT constraints_json FROM order_dispatch WHERE uid=? AND order_id=?",
            params![binding.uid, r.order],
            |row| stored_json(row.get(0)?),
        )
        .optional()?
        .ok_or_else(missing)?;
    let ticket = &reply["ticket"];
    let advice = &reply["submission"];
    let selected = &limits["resolved_assignee"];
    let (id, identity, appointment) = if selected.is_object() {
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
    let assignee = [leader, member]
        .into_iter()
        .find(|p| id == &p.id && identity == &p.identity && appointment == &p.appointment)
        .ok_or_else(missing)?;
    let reference =
        sha256_hex(&json!([r.operation, binding.uid, id, identity, appointment]).to_string());
    if issued.state != "completed"
        || issued.operation != r.operation
        || ticket["assignment_ref"] != r.id
        || ticket["assignment_revision"] != r.revision
        || ticket["attempt"] != issued.attempt
        || ticket["operation_id"] != r.operation
        || ticket["manager"] != office.id
        || ticket["manager"] != r.ceiling["office"]["agent"]
        || ticket["manager"] != limits["manager"]
        || ticket["epoch"] != r.ceiling["office"]["epoch"]
        || ticket["epoch"] != limits["manager_epoch"]
        || office.term != Some(ticket["epoch"].to_string())
        || limits["manager_identity"] != office.identity
        || ticket["version"] != limits["manager_version"]
        || ticket["agent"] != assignee.id
        || ticket["identity"] != assignee.identity
        || ticket["appointment"] != assignee.appointment
        || ticket["assignee_ref"] != reference
        || advice["assignee_ref"] != reference
        || advice["operation_id"] != r.operation
        || !(advice["recommendation"] == "as_requested"
            || advice["recommendation"] == "needs_review" && limits["reviewed"] == true)
    {
        return Err(missing());
    }
    Ok(sha256_hex(&json!([office.identity, reply]).to_string()))
}

// Access validates the actual grant, link, step and adoption proofs. A
// readiness probe may coalesce two adoptions of one grant. An operation
// must instead resolve exactly one pair, including the adoption ID.
fn binding(
    db: &Connection,
    target: Root<'_>,
    input: Root<'_>,
    assignment: &str,
    step: &str,
) -> Result<(Provider, String, i64)> {
    let mut query = db.prepare_cached(
        "SELECT g.link,g.id,a.id,g.input_digest FROM version_evidence g
         JOIN publication_adoptions a ON a.grant_id=g.id AND a.step_digest=g.step_digest
           AND a.provider=g.provider AND a.consumer=g.consumer AND a.link=g.link
           AND a.kind=g.kind AND a.purpose='development'
         JOIN project_links l ON l.id=g.link AND l.caller=g.consumer AND l.provider=g.provider
         WHERE g.consumer=?1 AND g.provider=?2 AND g.kind='candidate' AND g.source=?3
           AND g.revision=?4 AND g.step_digest=?5 AND g.invalid IS NULL AND a.invalid IS NULL
           AND g.expires_ms>?6 AND a.expires_ms>?6 AND l.expires>?6 LIMIT 2",
    )?;
    let mut rows = query.query(params![
        target.uid,
        input.uid,
        input.order.id,
        i64::try_from(input.order.version).map_err(|_| missing())?,
        step,
        now_ms()
    ])?;
    let row = rows.next()?.ok_or_else(missing)?;
    let group = input.order.integration.as_ref().ok_or_else(missing)?;
    let provider = Provider {
        assignment_ref: assignment.into(),
        uid: input.uid.into(),
        root_id: input.order.id.clone(),
        root_version: input.order.version,
        relation_id: row.get(0)?,
        grant_id: row.get(1)?,
        adoption_id: row.get(2)?,
        input_digest: row.get(3)?,
        snapshot_id: field(group, "snapshot_id")?.into(),
        revision: integer(group.get("revision"), 1, i64::MAX, INVALID)?,
    };
    if rows.next()?.is_some() {
        return Err(missing());
    }
    let Access::Bound {
        environment,
        expires,
    } = target.access(db, input, Some(step))?
    else {
        return Err(missing());
    };
    Ok((provider, environment, expires))
}

pub(in crate::store::work) fn resolve(
    db: &Connection,
    anchor: &str,
    revision: i64,
    operation: &str,
    arrangement_revision: i64,
    check_index: usize,
) -> Result<Context> {
    if db.is_autocommit() || revision <= 0 || arrangement_revision <= 0 {
        return Err(missing());
    }
    let reference = json!({"assignment_ref":anchor, "revision":revision, "operation_id":operation});
    checked(db, &reference, arrangement_revision, check_index, None).map_err(unavailable)
}

pub(in crate::store::work) fn for_claim(
    db: &Connection,
    anchor: &Value,
    arrangement_revision: i64,
    check_index: usize,
    pin: &relation::evidence::joint::access::member::Pin,
) -> Result<Context> {
    if db.is_autocommit() || arrangement_revision <= 0 {
        return Err(missing());
    }
    checked(db, anchor, arrangement_revision, check_index, Some(pin)).map_err(unavailable)
}

fn checked(
    db: &Connection,
    anchor: &Value,
    arrangement_revision: i64,
    check_index: usize,
    pin: Option<&relation::evidence::joint::access::member::Pin>,
) -> Result<Context> {
    let audience = address::role(db, "0", "secretary", None)?.address.identity;
    let id = field(anchor, "assignment_ref")?;
    let (latest, proposal_digest): (i64, String) = db
        .query_row(
            "SELECT revision,digest FROM arrangement_revisions
             WHERE anchor_id=? AND issuer='0' AND device='local' AND audience=?
             ORDER BY revision DESC LIMIT 1",
            params![id, audience],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(missing)?;
    if latest != arrangement_revision {
        return Err(missing());
    }
    let (proposal, saved) = Proposal::read(db, &audience, id, latest)?;
    let preview = proposal.preview(anchor)?;
    let check = preview.checks.get(check_index).ok_or_else(missing)?;
    let verifier = field(check, "verifier_ref")?;
    let inputs = check["inputs"].as_array().ok_or_else(missing)?;
    if inputs.iter().any(|v| v == verifier) {
        return Err(missing());
    }
    // Reauthorize every original reference, but require live execution and
    // appointments only for the participants of this particular check.
    let mut cache = execution::Page::default();
    let mut verifier_record = None;
    let mut original_source = db.prepare_cached(&format!("{SELECT} AND a.id=?2"))?;
    for (member, original) in preview.members.iter().zip(&saved) {
        if !original_source.exists(params![audience, member.id])? {
            return Err(missing());
        }
        let record = facts::load(db, member.id)?;
        if !record.visible(db, &audience)?
            || !live_project(db, &record)?
            || record.revision != member.revision
            || record.operation != member.operation
            || record.uid.as_ref() != Some(&original.uid)
        {
            return Err(missing());
        }
        check_binding(db, &record)?;
        let live = record.facts(db)?;
        if !live.authorized {
            return Err(missing());
        }
        if member.id == verifier || inputs.iter().any(|v| v == member.id) {
            verify_root(db, &mut cache, &record, &live, original)?;
        }
        if member.id == verifier {
            verifier_record = Some((record, live));
        }
    }
    let root = |key: &str| {
        let (uid, _, board, order) = cache.root(key).ok_or_else(missing)?;
        Ok::<_, Error>(Root { uid, board, order })
    };
    let mut target = root(verifier)?;
    let mut reviewed;
    if let Some(pin) = pin {
        reviewed = target.board.clone();
        pin.bind(target.uid, &mut reviewed)?;
        target.board = &reviewed;
        target.order = &reviewed.orders[reviewed.index(&target.order.id)?];
    }
    let mut authors = Contributors::default();
    let mut sources = Vec::with_capacity(inputs.len());
    for value in inputs {
        let key = value.as_str().ok_or_else(missing)?;
        let input = root(key)?;
        if input.uid == target.uid || !matches!(target.access(db, input, None)?, Access::Recipient)
        {
            return Err(missing());
        }
        authors.include(&input.contributors(db)?.ok_or_else(missing)?);
        sources.push((key, input));
    }
    let (child, member, leader, step) = recipient(db, target, &authors)?;
    let (record, live) = verifier_record.ok_or_else(missing)?;
    let decision = manager(db, &record, &live, &leader, &member)?;
    let manager_selection =
        personal::manager_queue::verification::selected(db, id, latest, check_index, check)?;
    let mut providers = Vec::with_capacity(sources.len());
    let mut environments = BTreeSet::new();
    // The role check covers the present. Bound the whole comparison by
    // that same term, including time spent resolving the other projects.
    // Only an omitted deadline denotes an ongoing appointment.
    let mut expires_ms = match director::appointment_terms(db)?["policy"].get("expires_ms") {
        Some(deadline) => deadline.as_i64().ok_or_else(missing)?,
        None => i64::MAX,
    };
    for (key, input) in sources {
        let (provider, environment, expires) = binding(db, target, input, key, &step)?;
        environments.insert(environment);
        expires_ms = expires_ms.min(expires);
        providers.push(provider);
    }
    if environments.len() != 1 || expires_ms <= now_ms() {
        return Err(missing());
    }
    let environment = environments.pop_first().ok_or_else(missing)?;
    let versions: Vec<_> = providers
        .iter()
        .map(|p| {
            json!([
                p.assignment_ref,
                p.uid,
                p.root_id,
                p.root_version,
                p.revision,
                p.snapshot_id,
                p.relation_id,
                p.grant_id,
                p.adoption_id,
                p.input_digest
            ])
        })
        .collect();
    let digest = sha256_hex(
        &json!([
            "joint-check-v1",
            audience,
            anchor,
            latest,
            proposal_digest,
            check_index,
            check,
            decision,
            target.uid,
            target.order.id,
            target.order.version,
            step,
            member.id,
            member.identity,
            member.appointment,
            leader.id,
            leader.identity,
            leader.appointment,
            versions,
            environment,
            expires_ms
        ])
        .to_string(),
    );
    Ok(Context {
        verifier_ref: verifier.into(),
        uid: target.uid.into(),
        root_id: target.order.id.clone(),
        root_version: target.order.version,
        step_id: child.id.clone(),
        step_version: child.version,
        member,
        leader,
        providers,
        manager_selection,
        environment,
        expires_ms,
        digest,
    })
}
