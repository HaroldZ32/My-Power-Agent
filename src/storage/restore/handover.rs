//! A source signs one recipient only after committing its retirement. The
//! recipient can either activate or sign a permanent abandonment. No transport,
//! credentials, or private signing material are part of either receipt.
use super::*;
use crate::storage::maintenance;
use rusqlite::{params, OptionalExtension};

mod activation;
pub use activation::activate;
mod keys;
mod source;
pub(in crate::storage) use keys::{forget_source_key, source_key};
pub use source::abandon;

pub(crate) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if has_table(db, "handover_receipts")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE handover_receipts(
        seq INTEGER PRIMARY KEY,id TEXT NOT NULL,kind TEXT NOT NULL,
        digest TEXT NOT NULL,recipient TEXT NOT NULL,proof TEXT NOT NULL,
        body TEXT NOT NULL,created_ms INTEGER NOT NULL,UNIQUE(id,kind));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::HANDOVER_WRITER],
    )?;
    tx.commit()
}

struct Receipt {
    digest: String,
    recipient: String,
    proof: String,
    body: Value,
}

impl Receipt {
    fn record(&self, db: &Connection, id: &str, kind: &str) -> Result<()> {
        db.execute(
            "INSERT INTO handover_receipts(id,kind,digest,recipient,proof,body,created_ms)
            VALUES(?,?,?,?,?,?,?)",
            params![
                id,
                kind,
                self.digest,
                self.recipient,
                self.proof,
                self.body.to_string(),
                now_ms()
            ],
        )?;
        Ok(())
    }

    fn load(db: &Connection, id: &str, kind: &str) -> Result<Self> {
        let (digest, recipient, proof, body) = db.query_row(
            "SELECT digest,recipient,proof,body FROM handover_receipts WHERE id=? AND kind=?",
            [id, kind],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?)),
        )?;
        Ok(Self {
            digest,
            recipient,
            proof,
            body: serde_json::from_str(&body)?,
        })
    }

    fn require(&self, digest: &str, recipient: &str, proof: &str) -> Result<()> {
        if self.digest != digest || self.recipient != recipient || self.proof != proof {
            return Err("handover_receipt_mismatch".into());
        }
        Ok(())
    }
}

fn transition(db: &Connection, id: &str, from: &str, to: &str) -> Result<()> {
    if db.execute(
        "UPDATE maintenance SET phase=?,released_ms=CASE WHEN ?='released' THEN ? ELSE NULL END
        WHERE id=? AND phase=?",
        params![to, to, now_ms(), id, from],
    )? != 1
    {
        return Err("handover_phase_changed".into());
    }
    Ok(())
}

fn locked_roots(roots: &Roots) -> Result<StorageGuard> {
    let guard = StorageGuard::acquire(
        &roots.state,
        Some(&roots.data),
        Some(&roots.memory),
        true,
        true,
    )?;
    let report = &guard.report;
    report.require_format()?;
    if &Roots::from(report) != roots {
        return Err("handover_root_mismatch".into());
    }
    Ok(guard)
}

fn leased(roots: &Roots) -> Result<StorageGuard> {
    let guard = locked_roots(roots)?;
    guard.report.require_workspaces()?;
    if !guard.report.missing.is_empty() {
        return Err("handover_root_mismatch".into());
    }
    Ok(guard)
}

// Never infer an external result from the presence or absence of a backup.
// A queued (unissued) delivery will lose its grant during activation. An
// initializing import may already have committed into the user's repository.
fn require_settled(db: &Connection) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM git_operations WHERE state IN ('reserved','issued'))
        OR EXISTS(SELECT 1 FROM project_imports WHERE state='initializing')
        OR EXISTS(SELECT 1 FROM delivery_orders WHERE state IN ('PREPARING','ISSUED','UNCERTAIN'))
        OR EXISTS(SELECT 1 FROM delivery_steps WHERE state IN ('PREPARING','ISSUED','UNCERTAIN'))
        OR EXISTS(SELECT 1 FROM work_runs WHERE ended_ms IS NULL)
        OR EXISTS(SELECT 1 FROM exec_jobs WHERE status='running')
        OR EXISTS(SELECT 1 FROM subagents WHERE status='running')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Err("handover_reconcile: verify pending actions on the original instance".into());
    }
    Ok(())
}

impl StorageGuard {
    /// Imported Agent credentials must not be overridden by a historical static
    /// roster. An originally disabled scheduler requires an explicit host mode.
    pub fn require_launch(&self, has_roster: bool) -> Result<()> {
        if let Some(off) = self.report.restored_host_mode_off {
            if has_roster {
                return Err("handover_static_roster: rebind agents locally".into());
            }
            if off
                && !crate::orchestrator::is_host_mode_off_env()
                && !std::env::var("MPA_HOST_MODE").is_ok_and(|m| m.eq_ignore_ascii_case("on"))
            {
                return Err(
                    "handover_host_mode: set MPA_HOST_MODE=off to preserve the paused host".into(),
                );
            }
        }
        Ok(())
    }
}

pub(in crate::storage) fn launch_policy(db: &Connection) -> Result<Option<bool>> {
    if !has_table(db, "handover_receipts")? {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT json_extract(body,'$.host_mode_off') FROM handover_receipts
        WHERE kind='activated' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get::<_, bool>(0),
        )
        .optional()?)
}
