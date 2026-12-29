//! Run lifetime hooks shared by the scheduler and host recovery.
use super::*;

pub(super) fn due(db: &Connection, uid: &str, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM order_attempts WHERE uid=? AND order_id=? AND retry_ms>?)",
        params![uid, id, now_ms()],
        |r| r.get(0),
    )?)
}
pub(super) fn deadline(db: &Connection) -> Result<ControlOutcome> {
    let next: Option<i64> =
        db.query_row("SELECT min(retry_ms) FROM order_attempts", [], |r| r.get(0))?;
    Ok(ControlOutcome::plain(json!(
        next.map(|ms| ms.saturating_sub(now_ms()).max(0))
    )))
}
pub(super) fn recover(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE order_attempts SET state='unknown',ended_ms=? WHERE ended_ms IS NULL AND run NOT GLOB 'resident-*' AND NOT EXISTS
        (SELECT 1 FROM work_runs WHERE id=order_attempts.run AND ended_ms IS NULL)",
        [now_ms()],
    )?;
    Ok(())
}
pub(super) fn finish(db: &Connection, run: &str, _reply: &Value, order: &mut Order) -> Result<()> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_attempts WHERE run=? AND ended_ms IS NULL)",
        [run],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let state = match order.state.as_str() {
        "CANCELLED" => "cancelled",
        "FAILED" => "failed",
        "WAITING" => "waiting",
        _ => "completed",
    };
    dispatch::end(db, run, state)
}
