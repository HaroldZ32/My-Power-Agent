//! A project card decides only creation and, where necessary, board enablement.
//! No staffing path can turn a creation-only approval into board authority.
use super::*;
use crate::secretary::ASSIGNMENT_PROJECT_FORMAT as FORMAT;

pub(super) fn disclose(effect: &mut Value) {
    effect["project_format"] = json!(FORMAT);
    effect["board_mode"] = json!(if effect["workspace_mode"] == "managed_snapshot" {
        "included"
    } else {
        "optional"
    });
}

// Old clients have no way to disclose this choice. In particular, the
// absence of a choice on an optional board is never interpreted as assent.
pub(in crate::store::work) fn decision(effect: &Value, req: &Value) -> Result<bool> {
    if effect["project_format"] != FORMAT
        || req["presented_format"] != FORMAT
        || effect["kind"] != "project"
        || effect["action"] != "create"
        || !effect["assignment_ref"].is_string()
    {
        return conflict("upgrade_client_to_review_plan");
    }
    match (
        effect["workspace_mode"].as_str(),
        effect["board_mode"].as_str(),
        req.get("enable_board"),
    ) {
        (Some("managed_snapshot"), Some("included"), None) => Ok(true),
        (Some("managed_empty" | "local_git_hub"), Some("optional"), Some(Value::Bool(enable))) => {
            Ok(*enable)
        }
        _ => invalid("assignment_board_decision_required"),
    }
}

pub(super) fn commit(
    tx: &Transaction<'_>,
    request: &str,
    project: &str,
    effect: &Value,
    req: &Value,
) -> Result<(bool, i64)> {
    let enable = decision(effect, req)?;
    let p = Store::query_project(tx, project)?.ok_or_else(stale)?;
    let mut board = Board::load(tx, &p)?;
    let included = effect["board_mode"] == "included";
    if board.enabled != included || p.snapshot_id.is_some() != included || board.automatic {
        return Err(stale());
    }
    if enable && !board.enabled {
        Store::work_tx(
            tx,
            project,
            "0",
            &json!({"action":"enable","version":board.version,
            "request_id":format!("chat-{request}-enable")}),
            None,
        )?;
        board = Board::load(tx, &p)?;
    }
    if board.enabled != enable || board.automatic {
        return Err(stale());
    }
    Ok((
        board.enabled,
        i64::try_from(board.version).map_err(|_| stale())?,
    ))
}

// Cover the gap between the committed creation step and the consumer's
// binding, including late reconciliation. The name is never a capability.
pub(in crate::store::work) fn linked(db: &Connection, uid: &str) -> Result<bool> {
    Ok(db.prepare("SELECT 1 FROM assignments WHERE bound_uid=?1 AND creation_operation IS NOT NULL
        UNION ALL SELECT 1 FROM chat_plan_steps p JOIN chat_requests q ON q.id=p.request
        WHERE p.step='project' AND p.body->>'instance'=?1 AND p.body->>'assignment_ref' IS NOT NULL
          AND q.body->>'tool'='chat_project' AND q.body->>'assignment_ref'=p.body->>'assignment_ref'")?.exists([uid])?)
}

pub(in crate::store::work) fn require_enabled(
    db: &Connection,
    uid: &str,
    enabled: bool,
) -> Result<()> {
    if !enabled && linked(db, uid)? {
        return conflict("assignment_board_approval_required");
    }
    Ok(())
}

pub(in crate::store::work) fn check_team(db: &Connection, project: &str, uid: &str) -> Result<()> {
    if !db
        .prepare("SELECT 1 FROM project_instances WHERE project=? AND uid=?")?
        .exists(params![project, uid])?
    {
        return conflict("stale_project_instance");
    }
    require_enabled(db, uid, enabled(db, uid)?)
}

pub(in crate::store::work) fn enabled(db: &Connection, uid: &str) -> Result<bool> {
    Ok(db
        .prepare(
            "SELECT 1 FROM project_instances i JOIN work_boards b ON b.project=i.project
        WHERE i.uid=? AND b.body->>'enabled'=1",
        )?
        .exists([uid])?)
}
