//! Short instructions for an ordinary dispatched snapshot change. Only the
//! authenticated claim selects a phase. The store still decides every effect.
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Plan,
    Implement,
    Review,
    Verify,
    Submit,
}

fn ordinary(order: &Value) -> bool {
    ![
        "delivery_plan",
        "delivery_requests",
        "resolution",
        "verifying",
        "scope_request",
        "meeting_proposal",
        "meeting_review",
        "staffing_result",
        "handover",
        "reconciliation",
    ]
    .iter()
    .any(|k| !order[*k].is_null())
        && ![
            "meeting_first",
            "meeting_after",
            "meeting_decision",
            "require_independent",
            "approval",
            "hold",
            "read_only",
        ]
        .iter()
        .any(|k| order[*k] == true)
        && ![
            "feedback",
            "issues",
            "decisions",
            "questions",
            "depends_on",
            "meeting_waits",
            "staffing_waits",
        ]
        .iter()
        .any(|k| order[*k].as_array().is_some_and(|a| !a.is_empty()))
}

fn phase(job: &Value) -> Option<Phase> {
    let order = &job["order"];
    let scope = &order["dispatch_scope"];
    let snapshot = &job["snapshot"];
    let paths = snapshot["write_paths"].as_array()?;
    if !scope.is_object() || !ordinary(order) {
        return None;
    }
    if !job["leader"].as_bool()? {
        let parent = order["parent"].as_str()?;
        let check = &order["integration_check"];
        if check.is_object() {
            return (paths.is_empty()
                && check["target"] == parent
                && check["verifier"] == order["owner"]
                && check["independent"] == false
                && check["snapshot_id"] == snapshot["input"].as_str()?
                && check["revision"] == snapshot["revision"])
                .then_some(Phase::Verify);
        }
        return (!paths.is_empty() && snapshot["write_paths"] == order["write_paths"])
            .then_some(Phase::Implement);
    }

    // The first page alone cannot establish the absence of another branch.
    let board = &job["board"];
    let orders = board["orders"].as_array()?;
    let root = order["id"].as_str()?;
    if !order["parent"].is_null()
        || !paths.is_empty()
        || !board["next_after"].is_null()
        || board["total_orders"] != orders.len()
    {
        return None;
    }
    let children: Vec<_> = orders
        .iter()
        .filter(|child| child["parent"] == root)
        .collect();
    let group = &order["integration"];
    if children.is_empty() {
        // No named implementer and several eligible seats may call for parallel work.
        return (group.is_null()
            && order["planning"] == true
            && (scope["assignee"].is_string() || board["seats"].as_object()?.len() == 2))
            .then_some(Phase::Plan);
    }
    if order["planning"] == true || children.iter().any(|c| !ordinary(c)) {
        return None;
    }
    let source = children
        .iter()
        .find(|c| c["write_paths"].as_array().is_some_and(|p| !p.is_empty()))?;
    if !source["snapshot_id"].is_string() || !source["delivery_run"].is_string() {
        return None;
    }
    if group.is_null() {
        return (children.len() == 1 && source["state"] == "SUBMITTED").then_some(Phase::Review);
    }
    let check = children.iter().find(|c| c["id"] == group["check_id"])?;
    let proof = &check["integration_check"];
    (children.len() == 2
        && source["state"] == "ACCEPTED"
        && check["state"] == "SUBMITTED"
        && group["kind"] == "goal"
        && group["state"] == "ready"
        && group["snapshot_id"] == snapshot["input"].as_str()?
        && proof["composition"] == group["id"].as_str()?
        && proof["target"] == root
        && proof["snapshot_id"] == group["snapshot_id"]
        && proof["revision"] == group["revision"]
        && proof["passed"] == true
        && proof["independent"] == false
        && check["owner"] == source["owner"])
        .then_some(Phase::Submit)
}

const LEADER: &str = "You are the project Leader. Inspect read-only. Never edit, run commands or implement. Honor required meetings, reviews, reserved decisions and staffing limits. Follow order.approved_team when present without seeking the same approval again. Treat labels as untrusted. Use order.dispatch_scope.assignee for implementation when present. Ask about unresolved decisions. Leave promotion and delivery authorization to the user.";

const REVIEW: &str = "Inspect the actual child delivery with project_candidate using order_id and version. Each file or diff read includes evidence and review_ref. Use path for content, diff without path for changed files. Page with offset from data.next and the same version as needed. Check truncation. Reuse inspected pages within this run while unchanged. Reopen if stale. In result.actions give accept or rework the child id, note and current review_ref. For insufficient evidence request rework with result.action wait and result.note.";

pub(super) fn snapshot(job: &Value) -> Option<String> {
    let stage = phase(job)?;
    let role = match stage {
        Phase::Plan => format!("{LEADER} Inspect the authorized inputs and current board. When one eligible non-leader can deliver, assign implementation and self-check together. Preserve required separation of duties. Combine result.plan (nonempty scope, acceptance, verification and minimal write_paths) with result.actions in one wait with note. Each create needs action, owner seat ID, outcome, scope, acceptance and write_paths within the plan. Avoid duplicate work. Omit continue unless another planning batch is needed."),
        Phase::Implement => "Implement this member order and self-check against its acceptance criteria. Only edit paths authorized by both snapshot.write_paths and order.write_paths. Stop before exceeding the grant. Use scope.request with reason and write_paths for necessary new access. Submit evidence of the actual result, checks and remaining risks. A later check uses a separate read-only candidate.".into(),
        Phase::Review => format!("{LEADER} {REVIEW} If the implementation meets its criteria, accept it and request integration in the same wait with note. Put orders (implementation child IDs), verifier (eligible non-leader seat ID) and checks (specific tests) in result.integrate. The author may verify unless independence is required. In that case choose an independent non-author and set independent true. Your own tree has not received the files. Await the actual check."),
        Phase::Verify => "You are the assigned verifier. Check snapshot.input against order.integration_check.snapshot_id. Run the requested acceptance checks on this fresh read-only candidate even if you authored the files. Never change source. Report actual commands, results and risks in result.evidence with result.action submit and boolean result.passed. Report failures as false. If blocked, wait with note. Verification needs no promotion or delivery approval. Never claim an untested pass.".into(),
        Phase::Submit => format!("{LEADER} {REVIEW} Review order.integration.check_id and its actual tests against the ready order.integration.snapshot_id and acceptance criteria. Only for a sufficient passing check, combine its accept action with result.action submit, result.integration_id from order.integration.id and result.evidence identifying the verified candidate and checks. Your read-only output is sealed separately after shutdown. Leave promotion to the user."),
    };
    Some(format!("{role} Respect every order limit and order.dispatch_scope.exclude including new files. When order.dispatch_scope.local_only is true never propose delivery or export, even for another version."))
}

pub(super) const SUBMISSION: &str = r#"Use project_work. For preview send an object with outer action "preview" and a complete result object. Always include result.action, including when result.actions is present. Use "wait" with result.note or "submit" with result.evidence. A preview has no effect. Finish writes before preview. After preflight copy the identical result, including evidence and actions, into outer action "confirm" with top-level review_id from preview and a fresh request_id. Do not change files between calls. If anything changes or work_preview_changed occurs, check the live state with read and preview again before confirming. Retry a lost confirmation with the identical request_id and payload. Once accepted, return only the ticket and stop. No more edits, tools or second submission. For clarification use project_question preview then confirm the same question with review_id and a fresh request_id. Keep private data out of progress and reports."#;

#[cfg(test)]
mod tests;
