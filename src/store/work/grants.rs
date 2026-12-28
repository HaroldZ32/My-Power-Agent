//! The previous writer's ledger is kept solely to read existing history.
//! No API may add to or renew a historical record.
use super::*;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "goal_grants")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE goal_grants(
        uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
        id TEXT PRIMARY KEY,goal TEXT NOT NULL,state TEXT NOT NULL,expires_ms INTEGER NOT NULL,
        body TEXT NOT NULL,created_ms INTEGER NOT NULL);
        CREATE UNIQUE INDEX one_active_goal ON goal_grants(uid) WHERE state='active';
        CREATE INDEX goal_grants_history ON goal_grants(uid,created_ms);
        CREATE INDEX goal_grants_expiry ON goal_grants(expires_ms) WHERE state='active';",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::GRANTS_WRITER],
    )?;
    tx.commit()
}

pub(super) fn request(
    db: &Connection,
    p: &ProjectRecord,
    _b: &mut Board,
    r: &Value,
) -> Result<ControlOutcome> {
    if r["expected_instance"] != knowledge::uid(db, &p.name)? {
        return conflict("stale_project_instance");
    }
    if let Some(key) = r["request_id"]
        .as_str()
        .filter(|k| !k.starts_with("internal:"))
    {
        if let Some(prior) = replay(db, &p.name, "0", key, r)? {
            return Ok(ControlOutcome::plain(prior));
        }
    }
    invalid("goal_execution_grants_retired_upgrade_client")
}
