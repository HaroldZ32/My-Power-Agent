//! External delivery is deliberately separate from the single-transaction
//! advance. The sender owns only the version it leased. An expired lease
//! describes an unknown result, never permission for a second send.
use super::*;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::store::work::assignment) enum Target<'a> {
    Plan {
        revision: i64,
        generation: i64,
        purpose: &'a str,
    },
    Notify {
        object: &'a str,
        event: &'a str,
        version: i64,
        audience: &'a str,
    },
    Stop {
        attempt: &'a str,
        generation: i64,
        session: &'a str,
        host: &'a str,
    },
}

impl Target<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Self::Plan { .. } => "plan",
            Self::Notify { .. } => "notify",
            Self::Stop { .. } => "stop",
        }
    }
}

pub(in crate::store::work::assignment) fn register(
    db: &Connection,
    id: &str,
    target: &Target<'_>,
    due: i64,
) -> Result<String> {
    let key = sha256_hex(&json!([id, target]).to_string());
    db.execute(
        "INSERT INTO assignment_outbox(kind,dedup,assignment_id,target,version,state,due_ms)
        VALUES(?,?,?,?,1,'pending',?) ON CONFLICT(kind,dedup) DO NOTHING",
        params![target.kind(), key, id, json!(target).to_string(), due],
    )?;
    Ok(key)
}

#[derive(Debug)]
pub(in crate::store::work::assignment) struct Lease {
    pub kind: String,
    pub key: String,
    pub holder: String,
    pub epoch: i64,
    pub version: i64,
    pub attempt: String,
    pub id: String,
    pub target: Value,
    pub reconcile: bool,
}

#[cfg(test)]
pub(in crate::store::work::assignment) fn claim(
    tx: &Transaction<'_>,
    kind: &str,
    holder: &str,
    time: i64,
    until: i64,
) -> Result<Option<Lease>> {
    claim_for(tx, kind, holder, time, until, false)
}

pub(in crate::store::work::assignment) fn claim_known(
    tx: &Transaction<'_>,
    kind: &str,
    holder: &str,
    time: i64,
    until: i64,
) -> Result<Option<Lease>> {
    claim_for(tx, kind, holder, time, until, true)
}

fn claim_for(
    tx: &Transaction<'_>,
    kind: &str,
    holder: &str,
    time: i64,
    until: i64,
    known: bool,
) -> Result<Option<Lease>> {
    if !matches!(kind, "plan" | "notify" | "stop") || holder.is_empty() || until <= time {
        return invalid("invalid_assignment_lease");
    }
    let mut next = tx.prepare(
        "SELECT dedup,version,lease_epoch,attempt_id,assignment_id,target,lease_version
        FROM assignment_outbox o WHERE kind=? AND state IN ('pending','leased') AND due_ms<=?
        AND (NOT ? OR CASE kind
          WHEN 'notify' THEN target->>'$.notify.event' IN ('manager_offline','manager_attention','manager_expiry','origin_order')
          WHEN 'stop' THEN EXISTS(SELECT 1 FROM assignment_attempts a WHERE a.attempt_id=o.target->>'$.stop.attempt' AND a.purpose='manager_plan')
          WHEN 'plan' THEN o.target->>'$.plan.purpose'='manager_plan' AND EXISTS(
            SELECT 1 FROM assignment_plans p WHERE p.assignment_id=o.assignment_id AND p.purpose='manager_plan'
            AND NOT EXISTS(SELECT 1 FROM assignment_hosts h INDEXED BY assignment_active_host
                JOIN assignment_attempts a USING(attempt_id) WHERE h.released_ms IS NULL AND a.manager=p.manager))
          ELSE 0 END)
        ORDER BY due_ms,dedup LIMIT 1",
    )?;
    let Some((key, version, epoch, previous, id, target, leased)) = next
        .query_row(params![kind, time, known], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                stored_json(r.get(5)?)?,
                r.get::<_, Option<i64>>(6)?,
            ))
        })
        .optional()?
    else {
        return Ok(None);
    };
    let reconcile = previous.is_some();
    let attempt = match previous {
        Some(id) => id,
        None => mint_random_hex(16)?,
    };
    let owned = leased.unwrap_or(version);
    if tx.execute("UPDATE assignment_outbox SET state='leased',holder=?1,lease_epoch=lease_epoch+1,lease_version=?2,
        due_ms=?3,attempt_id=?4 WHERE kind=?5 AND dedup=?6 AND version=?7 AND lease_epoch=?8 AND due_ms<=?9 AND state IN ('pending','leased')",
        params![holder,owned,until,attempt,kind,key,version,epoch,time])?!=1{return Ok(None)}
    Ok(Some(Lease {
        kind: kind.into(),
        key,
        holder: holder.into(),
        epoch: epoch + 1,
        version: owned,
        attempt,
        id,
        target,
        reconcile,
    }))
}

pub(in crate::store::work::assignment) fn confirm(
    tx: &Transaction<'_>,
    lease: &Lease,
    receipt: &Value,
) -> Result<bool> {
    Ok(tx.execute("UPDATE assignment_outbox SET state=CASE WHEN version=lease_version THEN 'done' ELSE 'pending' END,
        receipt=CASE WHEN version=lease_version THEN ?1 ELSE NULL END,holder=NULL,lease_version=NULL,attempt_id=NULL,due_ms=0
        WHERE kind=?2 AND dedup=?3 AND holder=?4 AND lease_epoch=?5 AND lease_version=?6 AND attempt_id=?7 AND state='leased'
        AND assignment_id=?8 AND target=?9",
        params![receipt.to_string(),lease.kind,lease.key,lease.holder,lease.epoch,lease.version,lease.attempt,lease.id,lease.target.to_string()])?==1)
}
