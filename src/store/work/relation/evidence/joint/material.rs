//! Derive one candidate read plan inside a live mailbox transaction.
//! A version grant and adoption authorize only the digest. Callers must
//! separately resolve a bilateral material approval for this exact operation.
use super::*;
use crate::snapshot::material::{self as projection, ReadPlan, Selection};

/// Only the mailbox's bilateral approval record can supply these values.
/// Never populate this from tool arguments or from the readiness projection.
/// The caller checks the authenticated verifier, assignment and all other
/// inputs of the joint check in the same transaction, on both reads.
pub(in crate::store::work) struct ApprovedRead<'a> {
    pub provider_uid: &'a str,
    pub consumer_uid: &'a str,
    pub relation_id: &'a str,
    pub grant_id: &'a str,
    pub adoption_id: &'a str,
    pub order_id: &'a str,
    pub order_version: u64,
    pub revision: i64,
    pub snapshot_id: &'a str,
    pub step_id: &'a str,
    pub step_version: u64,
    pub environment: &'a str,
    pub input_digest: &'a str,
    // Frozen by the separate approval, never inferred from a digest grant.
    pub selections: &'a [Selection],
    pub expires_ms: i64,
    pub authorization_digest: &'a str,
}

// Do not pick the first of several active adoptions, even for one grant.
// Bound this query to the exact source, recipient step and provider version.
fn unique_binding(db: &Connection, a: &ApprovedRead<'_>, step: &str) -> Result<()> {
    let mut stmt = db.prepare_cached(
        "SELECT g.id=?1 AND a.id=?2 AND g.link=?3
         FROM version_evidence g
         JOIN publication_adoptions a ON a.grant_id=g.id AND a.step_digest=g.step_digest
            AND a.provider=g.provider AND a.consumer=g.consumer AND a.link=g.link
            AND a.kind=g.kind AND a.purpose='development'
         JOIN project_links l ON l.id=g.link AND l.caller=g.consumer AND l.provider=g.provider
         WHERE g.provider=?4 AND g.consumer=?5 AND g.kind='candidate' AND g.source=?6
            AND g.revision=?7 AND g.step_digest=?8 AND g.invalid IS NULL AND a.invalid IS NULL
            AND g.expires_ms>?9 AND a.expires_ms>?9 AND l.expires>?9 LIMIT 2",
    )?;
    let pairs = stmt
        .query_map(
            params![
                a.grant_id,
                a.adoption_id,
                a.relation_id,
                a.provider_uid,
                a.consumer_uid,
                a.order_id,
                i64::try_from(a.order_version).map_err(|_| unavailable())?,
                step,
                now_ms()
            ],
            |row| row.get::<_, bool>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if pairs != [true] {
        return Err(unavailable());
    }
    Ok(())
}

fn independent(b: &Board, leader: &Order, verifier: &Order, authors: &Contributors) -> Result<()> {
    for o in [leader, verifier] {
        let identity = b.owner_identity(o).ok_or_else(unavailable)?;
        if !o.owner_verified
            || o.owner == "0"
            || identity.is_empty()
            || !b.seats.contains_key(&o.owner)
            || b.appointments.get(&o.owner).is_none_or(String::is_empty)
            || b.runtime_errors.contains_key(&o.owner)
            || b.pending_runtimes.contains_key(&o.owner)
            || o.reconciliation.is_some()
            || o.merged_into.is_some()
            || authors.excludes(&o.owner, identity)
        {
            return Err(unavailable());
        }
    }
    if leader.owner == verifier.owner || b.owner_identity(leader) == b.owner_identity(verifier) {
        return Err(unavailable());
    }
    Ok(())
}

pub(in crate::store::work) fn read_plan(
    db: &Connection,
    approved: &ApprovedRead<'_>,
) -> Result<ReadPlan> {
    checked(db, approved, None).map_err(hidden)
}

pub(super) fn for_claim(
    db: &Connection,
    approved: &ApprovedRead<'_>,
    pin: &access::member::Pin,
) -> Result<ReadPlan> {
    checked(db, approved, Some(pin)).map_err(hidden)
}

fn checked(
    db: &Connection,
    a: &ApprovedRead<'_>,
    pin: Option<&access::member::Pin>,
) -> Result<ReadPlan> {
    if db.is_autocommit()
        || a.provider_uid == a.consumer_uid
        || a.expires_ms <= now_ms()
        || a.revision <= 0
        || ![a.authorization_digest, a.environment, a.input_digest]
            .into_iter()
            .all(|s| crate::snapshot::tree::is_hex(s, 64))
    {
        return Err(unavailable());
    }
    projection::validate(a.selections).map_err(|_| unavailable())?;
    let link = adoption::authorized(db, a.consumer_uid, a.relation_id, "development")?;
    if link["to"] != a.provider_uid || a.expires_ms > positive(&link, "expires_ms")? {
        return Err(unavailable());
    }
    let (_, mut consumer) = active(db, a.consumer_uid)?;
    if let Some(pin) = pin {
        pin.bind(a.consumer_uid, &mut consumer)?;
    }
    let child = &consumer.orders[consumer.index(a.step_id)?];
    let leader =
        &consumer.orders[consumer.index(child.parent.as_deref().ok_or_else(unavailable)?)?];
    let target = Root {
        uid: a.consumer_uid,
        board: &consumer,
        order: leader,
    };
    if consumer.dispatch.paused() || child.version != a.step_version {
        return Err(unavailable());
    }
    let step = target.recipient(db, child)?.ok_or_else(unavailable)?;
    unique_binding(db, a, &step)?;
    let binding = binding::check(
        db,
        a.consumer_uid,
        &consumer,
        &json!({
            "id":a.adoption_id, "environment":a.environment, "input_digest":a.input_digest
        }),
    )?;
    if binding["kind"] != "candidate"
        || binding["state"] != "available"
        || binding["order_id"] != a.step_id
        || binding["order_version"] != a.step_version
        || binding["entry"]["digest"] != a.input_digest
        || a.expires_ms > positive(&binding, "expires_ms")?
    {
        return Err(unavailable());
    }

    let (project, provider) = active(db, a.provider_uid)?;
    let root = &provider.orders[provider.index(a.order_id)?];
    if provider.dispatch.paused()
        || root.version != a.order_version
        || root.merged_into.is_some()
        || root.reconciliation.is_some()
    {
        return Err(unavailable());
    }
    let (snapshot_id, root_digest, row) = version::candidate(db, a.provider_uid, &provider, root)?;
    let plan = &row["plan"];
    let integration_version = positive(plan, "version")? as u64;
    if snapshot_id != a.snapshot_id
        || root_digest != a.input_digest
        || integration_version > root.version
        || plan["target"] != root.id
        || plan["kind"] != "goal"
        || plan["revision"] != a.revision
        || root
            .integration
            .as_ref()
            .is_none_or(|g| g["revision"] != a.revision)
        || plan["members"]
            .as_array()
            .is_none_or(|m| m.is_empty() || row["step"] != m.len())
    {
        return Err(unavailable());
    }
    let source = Root {
        uid: a.provider_uid,
        board: &provider,
        order: root,
    };
    let mut authors = source.contributors(db)?.ok_or_else(unavailable)?;
    if let Some(check) = &child.integration_check {
        if check["independent"] != true
            || check["verifier"] != child.owner
            || check["target"] != leader.id
            || leader
                .integration
                .as_ref()
                .is_none_or(|g| g["check_id"] != child.id)
        {
            return Err(unavailable());
        }
        authors.include(&target.contributors(db)?.ok_or_else(unavailable)?);
    }
    independent(&consumer, leader, child, &authors)?;
    if a.expires_ms <= now_ms() {
        return Err(unavailable());
    }
    Ok(ReadPlan {
        project: project.name,
        uid: a.provider_uid.into(),
        order_id: root.id.clone(),
        order_version: root.version,
        revision: a.revision,
        integration_id: field(&row, "id")?.into(),
        integration_version,
        snapshot_id,
        root: root_digest,
        authorization_digest: a.authorization_digest.into(),
        expires_ms: a.expires_ms,
        selections: a.selections.to_vec(),
    })
}

#[cfg(test)]
mod tests;
