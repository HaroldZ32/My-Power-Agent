//! Reject retired creation controls before the board assigns an order ID.
use super::*;
pub(super) fn check_create(req: &Value) -> Result<()> {
    if req.get("dispatch").is_some() || req.get("queue_only").is_some() {
        return invalid("legacy_queue_request_upgrade_client_use_hold_or_draft");
    }
    if [
        "max_calls",
        "minutes",
        "budget",
        "goal_grant",
        "grant_id",
        "assistant_limit",
        "children",
        "meetings",
        "calls",
        "price",
        "currency",
    ]
    .iter()
    .any(|k| req.get(*k).is_some())
    {
        return invalid("goal_execution_grants_retired_upgrade_client");
    }
    Ok(())
}
