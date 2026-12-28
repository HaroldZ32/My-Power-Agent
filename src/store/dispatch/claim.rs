//! A claim belongs to one work round. The Run id fences late observations.
//! The scheduler checks dependencies and authorization inside this transaction.
use super::*;

pub struct Claim<'a> {
    pub run: &'a str,
    pub uid: &'a str,
    pub order_id: &'a str,
    pub round: u64,
    pub owner: &'a str,
    pub identity: &'a str,
    pub input_version: u64,
}

impl Claim<'_> {
    pub fn begin(&self, db: &Connection) -> Result<()> {
        writing(db)?;
        if [self.run, self.uid, self.order_id, self.owner, self.identity]
            .iter()
            .any(|v| v.is_empty())
        {
            return invalid("invalid_order_attempt");
        }
        if db.execute("INSERT INTO order_attempts(run,uid,order_id,round,owner,identity,input_version,state,started_ms)
           VALUES(?,?,?,?,?,?,?,'claimed',?) ON CONFLICT(uid,order_id,round) WHERE ended_ms IS NULL DO NOTHING",
           params![self.run,self.uid,self.order_id,sql_number(self.round)?,self.owner,self.identity,
                   sql_number(self.input_version)?,now_ms()])? != 1 {
            return conflict("order_already_claimed");
        }
        Ok(())
    }
}

/// The caller supplies a *verified* checkpoint reference, never stream text.
#[derive(Clone, Copy)]
pub enum Observation<'a> {
    Sending,
    Connected,
    Heartbeat,
    Progress(&'a str),
    Waiting(&'a str),
}

pub fn observe(db: &Connection, run: &str, signal: Observation<'_>) -> Result<()> {
    writing(db)?;
    let now = now_ms();
    let applied = match signal {
        Observation::Sending => db.execute(
            "UPDATE order_attempts SET state='sent' WHERE run=? AND state='claimed' AND ended_ms IS NULL",
            [run],
        )?,
        Observation::Connected => db.execute(
            "UPDATE order_attempts SET state='running',heartbeat_ms=?1
             WHERE run=?2 AND state IN ('claimed','sent','running') AND ended_ms IS NULL",
            params![now,run],
        )?,
        Observation::Heartbeat => db.execute(
            "UPDATE order_attempts SET heartbeat_ms=?1 WHERE run=?2 AND ended_ms IS NULL",
            params![now,run],
        )?,
        Observation::Progress(key) if !key.is_empty() => {
            // Remember the entire set per attempt. A replay after a different
            // checkpoint (or a restart) must also preserve a dependency wait.
            let inserted = db.execute(
                "INSERT INTO order_checkpoints(run,digest)
                 SELECT run,?2 FROM order_attempts WHERE run=?1 AND ended_ms IS NULL
                 ON CONFLICT(run,digest) DO NOTHING",
                params![run,sha256_bytes(key)],
            )?;
            if inserted == 0 {
                if db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM order_attempts WHERE run=? AND ended_ms IS NULL)",
                    [run], |row| row.get::<_,bool>(0),
                )? {
                    return Ok(());
                }
                return conflict("stale_order_attempt");
            }
            db.execute(
                "UPDATE order_attempts SET checkpoint=?1,progress_ms=?2,state='running',waiting_for=NULL
                 WHERE run=?3 AND ended_ms IS NULL",
                params![key,now,run],
            )?
        }
        Observation::Waiting(reason) if !reason.is_empty() => db.execute(
            "UPDATE order_attempts SET state='waiting',waiting_for=? WHERE run=? AND ended_ms IS NULL",
            params![reason,run],
        )?,
        _ => return invalid("invalid_order_observation"),
    };
    if applied != 1 {
        return conflict("stale_order_attempt");
    }
    Ok(())
}

/// A quarantined attempt cannot advance the order or receive new work.
pub fn end(db: &Connection, run: &str, state: &str) -> Result<()> {
    writing(db)?;
    if !matches!(
        state,
        "completed" | "failed" | "cancelled" | "unknown" | "interrupted" | "waiting"
    ) {
        return invalid("invalid_attempt_result");
    }
    if db.execute(
        "UPDATE order_attempts SET state=?,ended_ms=? WHERE run=? AND ended_ms IS NULL",
        params![state, now_ms(), run],
    )? != 1
    {
        return conflict("stale_order_attempt");
    }
    Ok(())
}
