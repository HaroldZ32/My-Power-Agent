//! Leader guidance and short instructions for ordinary snapshot changes. Only the
//! authenticated claim selects a phase. The store still decides every effect.
use serde_json::Value;

const PREFERRED_REVIEW: &str = "Your own review of a member's work requires no extra reviewer. Honor any separate independent verification required by the assignment even if order.require_independent is false or absent. When required, reserve an eligible non-leader who contributes to none of the inputs or conflict resolutions. Otherwise for a file candidate prefer an eligible non-author without making this a plan or staffing prerequisite. Only when independence is optional and all eligible members contributed, have them cross-check each other's changes where feasible and choose one to run all required tests on a clean read-only copy of the actual candidate. Omit independent for contributors and never report their checks as independent.";

const REQUIRED_REVIEW: &str = "order.require_independent is binding. Reserve an eligible non-leader who contributed to none of the inputs or conflict resolutions. Your own review, self-checks and cross-checks cannot replace independent verification. If no candidate snapshot or Git commit can be verified within the authorized scope, explain the missing capability and wait without expanding the scope or claiming completion.";

const RESERVE: &str = " For a single implementation with no independence or prior review requirement, reserve a separate read-only check by its author. In the first wait include one create in result.actions and a sibling result.single_review object with verifier (the same member ID) and checks (specific tests). This optional request leaves both deliveries for your review. Omit it for any required separation or other workflow.";
const BOTH: &str = " Neither delivery is accepted. Inspect the implementation and order.integration.check_id separately using project_candidate and each order_id. Check the actual changes and tests against your requirements. This author check is not independent. Only if both suffice and passed is true, send result.action submit with result.evidence, result.integration_id from order.integration.id and exactly two accept actions, each with its child id, note and own current review_ref. For defects wait with note and rework the implementation with its review_ref. For a new check accept a satisfactory implementation and request normal integration in one wait. Leave promotion to the user.";

const STAFFING: &str = concat!(
    "If a mandatory check lacks an eligible verifier, never substitute an unavailable seat or compromise independence. ",
    "Check staffing limits, order.approved_team and order.staffing_result first. ",
    "Only if an actual requirement cannot be met by existing seats and staffing is permitted, ",
    "return only action staffing.request with role (member, developer, tester, reviewer or documentation), ",
    "count (1–16), priority (low, normal or high) and reason describing the gap and schedule impact. ",
    "Omit affected or list directly affected active child IDs. This asks the user and cannot hire. ",
    "If forbidden or previously declined, replan within the constraints or ask for the unresolved decision and wait. ",
    "Never repeat a refused request."
);

const REVIEW_SCOPE: &str = concat!(
    " Base checks on the requested outcome and acceptance criteria. Inspect the actual delivery and its evidence. ",
    "Keep all required reviews, candidate tests and independent checks. ",
    "Request additional work only for a concrete defect, missing or failed check, or evidence invalidated by a change. ",
    "Once satisfied, proceed without duplicating proven work or adding requirements."
);

// Only the assigned Leader receives this hint. An inspection can also be
// read-only, so the model still determines what the user asked to receive.
// Never split or rewrite the submitted evidence after the fact.
pub(super) fn text_delivery(order: &Value) -> &'static str {
    if order["read_only"] != true
        || !order["parent"].is_null()
        || order["require_independent"] == true
        || [
            "delivery_plan",
            "integration",
            "integration_check",
            "git_check",
            "verifying",
            "resolution",
        ]
        .iter()
        .any(|key| !order[*key].is_null())
    {
        return "";
    }
    concat!(
        " Check order.outcome, scope and acceptance for required contributions. Honor order.dispatch_scope.assignee when present. ",
        "You may answer directly only if no member participation is required and you can meet all checks. ",
        "For required member work, assign concrete contributions to the specified members or, where unspecified, eligible non-leader seats. ",
        "Use result.action wait with result.note and create entries in result.actions with write_paths:[]. Include the necessary authorized facts in each child's scope. ",
        "Follow the requested sequence. Personally review each actual submission with project_candidate action evidence and its order_id. Perform the requested checks and use the returned review_ref to accept or request rework. If required participation or checks are unavailable, report the gap and wait for a decision. ",
        "The complete result.evidence string is delivered verbatim. ",
        "For finished text, preserve the requested audience, language, format, length and content limits from order.outcome in result.plan.acceptance when planning and in the final text. ",
        "Verify the entire answer. Put only the requested text in result.evidence, ready to copy. ",
        "Keep internal checks in result.plan.verification while planning or in result.handoff. ",
        "A requirement to check the work does not by itself request a report. Preserve requested sources, reasoning and qualifications. ",
        "When the deliverable is an inspection or verification report, include its supporting evidence and risks. ",
        "If the result is incomplete or unsafe to use, report the blocker instead of claiming completion."
    )
}

pub(super) fn leader_guidance(order: &Value) -> String {
    let meeting = match order["decisions"].as_array() {
        Some(items) if !items.is_empty() => MEETING_HANDOFF,
        _ => "",
    };
    let review = if order["require_independent"] == true {
        REQUIRED_REVIEW
    } else {
        PREFERRED_REVIEW
    };
    let single = if order["require_independent"] == true {
        ""
    } else if order["integration"]["kind"] == "single_review" {
        BOTH
    } else if order["single_review_available"] == true {
        RESERVE
    } else {
        ""
    };
    let coverage = if order["read_only"] == true || !order["delivery_plan"].is_null() {
        ""
    } else {
        REVIEW_SCOPE
    };
    format!(
        "{}{meeting} {review}{coverage} {STAFFING}{single}",
        planning(order)
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Plan,
    Implement,
    Review,
    Verify,
    Submit,
    Joint,
}

fn ordinary(order: &Value) -> bool {
    ![
        "delivery_plan",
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
        && [
            "delivery_requests",
            "feedback",
            "issues",
            "decisions",
            "questions",
            "depends_on",
            "meeting_waits",
            "staffing_waits",
        ]
        .iter()
        .all(|k| order[*k].is_null() || order[*k].as_array().is_some_and(Vec::is_empty)
            || (*k=="questions" && order["integration"]["kind"]=="single_review"
                && matches!(order[*k].as_array().map(Vec::as_slice),Some([q]) if q["internal"]==true && q["answer"].is_null())))
}

fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| !id.is_empty())
}

fn simple_child(order: &Value, orders: &[Value]) -> bool {
    let Some(id) = identifier(&order["id"]) else {
        return false;
    };
    ordinary(order)
        && order["planning"] != true
        && order["integration"].is_null()
        && !orders.iter().any(|other| other["parent"] == id)
}

fn phase(job: &Value) -> Option<Phase> {
    let order = &job["order"];
    let scope = &order["dispatch_scope"];
    let snapshot = &job["snapshot"];
    let paths = snapshot["write_paths"].as_array()?;
    let input = identifier(&snapshot["input"])?;
    let revision = snapshot["revision"].as_u64().filter(|r| *r > 0)?;
    let board = &job["board"];
    let orders = board["orders"].as_array()?;
    let seats = board["seats"].as_object()?;
    let leader = identifier(&board["leader"])?;
    let owner = identifier(&order["owner"])?;
    let member = |id: &str| id != leader && seats.get(id).is_some_and(Value::is_object);
    let assignee = match &scope["assignee"] {
        Value::Null => None,
        Value::String(id) if !id.is_empty() && member(id) => Some(id.as_str()),
        _ => return None,
    };
    if !scope["local_only"].is_boolean() || !seats.get(leader)?.is_object() {
        return None;
    }
    if !job["leader"].as_bool()? {
        let parent = identifier(&order["parent"])?;
        // The store only delegates from roots. Member pages may omit the
        // parent, so reject visible contradictions without reading other seats.
        if !member(owner)
            || !simple_child(order, orders)
            || orders
                .iter()
                .any(|o| o["id"] == parent && !o["parent"].is_null())
        {
            return None;
        }
        let check = &order["integration_check"];
        if !check.is_null() {
            return (paths.is_empty()
                && identifier(&check["composition"]).is_some()
                && check["target"] == parent
                && check["verifier"] == owner
                && check["independent"] == false
                && check["snapshot_id"] == input
                && check["revision"] == revision)
                .then_some(Phase::Verify);
        }
        return (!paths.is_empty()
            && assignee.is_none_or(|id| id == owner)
            && snapshot["write_paths"] == order["write_paths"])
            .then_some(Phase::Implement);
    }

    // The first page alone cannot establish the absence of another branch.
    let root = identifier(&order["id"])?;
    if !ordinary(order)
        || owner != leader
        || !order["parent"].is_null()
        || !order["integration_check"].is_null()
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
            && (order["planning"] == true || order["single_review_available"] == true)
            && (assignee.is_some() || (seats.len() == 2 && seats.keys().any(|id| member(id)))))
        .then_some(Phase::Plan);
    }
    if order["planning"] == true || children.iter().any(|c| !simple_child(c, orders)) {
        return None;
    }
    let source = children
        .iter()
        .find(|c| c["write_paths"].as_array().is_some_and(|p| !p.is_empty()))?;
    let author = identifier(&source["owner"])?;
    if !member(author)
        || assignee.is_some_and(|id| id != author)
        || !source["integration_check"].is_null()
        || identifier(&source["snapshot_id"]).is_none()
        || identifier(&source["delivery_run"]).is_none()
    {
        return None;
    }
    if group.is_null() {
        return (children.len() == 1 && source["state"] == "SUBMITTED").then_some(Phase::Review);
    }
    let check_id = identifier(&group["check_id"])?;
    let check = children.iter().find(|c| c["id"] == check_id)?;
    let proof = &check["integration_check"];
    let joint = group["kind"] == "single_review"
        && seats.len() == 2
        && source["state"] == "SUBMITTED"
        && proof["passed"].is_boolean();
    (children.len() == 2
        && (joint
            || (source["state"] == "ACCEPTED"
                && group["kind"] == "goal"
                && proof["passed"] == true))
        && check["state"] == "SUBMITTED"
        && group["state"] == "ready"
        && group["snapshot_id"] == input
        && group["revision"] == revision
        && proof["composition"] == identifier(&group["id"])?
        && proof["target"] == root
        && proof["snapshot_id"] == group["snapshot_id"]
        && proof["revision"] == revision
        && proof["verifier"] == author
        && proof["independent"] == false
        && check["owner"] == author)
        .then_some(if joint { Phase::Joint } else { Phase::Submit })
}

// Keep this trial on the measured DSH path. Independent checks, recovered
// drafts, and jobs without a complete ordinary claim keep their usual tools.
pub(super) fn member_submit_once(job: &Value, enabled: bool, resumed: bool) -> bool {
    enabled
        && !resumed
        && job["joint_member"] != true
        && job["seat"]["harness"] == "dsh"
        && job["leader"] == false
        && job["order"]["git_check"].is_null()
        && matches!(phase(job), Some(Phase::Implement | Phase::Verify))
}

pub(super) const SUBMIT_ONCE: &str = "If project_work offers submit_once, you can explicitly choose it for your own final submission after finishing all writes and tests. Send action submit_once, a fresh request_id and result with only action submit and evidence, plus boolean passed only for a verification. This requests preview and confirmation of that exact result together. On acceptance return only the ticket and stop. Retry a lost reply only with the identical request. For anything else use the regular protocol below. ";

// The store omits false on the wire. Never infer a planning grant from
// missing fields, previous replies or the existence of child orders.
pub(super) fn planning(order: &Value) -> &'static str {
    if order["planning"] == true {
        concat!(
            "Inspect authorized inputs read-only. Specify exact project-relative destinations in child acceptance. Only while order.planning is true, include result.plan on first delegation or submission. ",
            "Give nonempty scope, acceptance and verification strings plus a write_paths array. Use [] for read_only, otherwise only necessary authorized paths. ",
            "State common criteria once in result.plan.acceptance. Children receive both acceptance and verification in continuation.goal.acceptance. ",
            "Share only facts authorized for every assignee there. Give each child enough detail to work from its own scope and acceptance. ",
            "When delegating, batch ready child actions with the plan."
        )
    } else {
        "Planning is inactive. Omit result.plan entirely, including on wait, integration and submission. Check delivered paths against order.outcome and actual input locations before acceptance. Include requested placement in integration checks."
    }
}

pub(super) const INPUT_LOCATIONS: &str = concat!(
    "Inspect authorized project inputs with project_candidate action tree then file with path. Omit order_id for your fixed input. Follow data.next as offset with the returned version. For a child's tree use its order_id and version. Check existing locations before choosing placement. If placement remains ambiguous or conflicts with a write limit, ask before writing. Never widen the grant. ",
    "meeting.open is for discussion without file tools. Gather evidence in work sessions first. Share only facts authorized for all participants. Honor order.meeting_first before delegating. Assign required separate inspections to eligible members when allowed. Check order.decisions and fulfill its conditions within the original grant. Never ask the user to repost available material."
);

const MEETING_HANDOFF: &str = concat!(
    " Treat meeting suggestions as provisional. Use your existing inspection of current authorized inputs to correct conflicting assumptions. ",
    "Honor user decisions and required checks. Verify missing facts and clarify unresolved conflicts. ",
    "New children do not inherit order.decisions. Give each the settled interface details it needs and may receive. ",
    "Skip tasks solely to reread or relay those facts."
);

const SELF_CHECK: &str = concat!(
    " Check the actual deliverable against order.acceptance and affected existing behavior. ",
    "Use continuation.goal.acceptance as context only when complete and current for order.parent. Ask if a required input is missing or conflicts with your assignment. ",
    "Run all required checks directly. In this run, add or repeat checks only for gaps, failures or results affected by later edits. ",
    "Once requirements are met, complete submission promptly without optional refinements or redundant test scripts. ",
    "Report the outcome, what you checked, observed results and remaining risks in result.evidence."
);

const CANDIDATE_CHECKS: &str = concat!(
    " Check full project-relative paths against the requested placement and actual input layout. Report misplaced outputs as failures. ",
    "Run all requested and required checks on this candidate regardless of earlier reports. ",
    "Once you have direct evidence for each check, submit the findings without redundant tests."
);

pub(super) fn member_guidance(order: &Value, checking_candidate: bool) -> &'static str {
    if checking_candidate {
        CANDIDATE_CHECKS
    } else if order["read_only"] != true
        && order["resolution"].is_null()
        && order["verifying"].is_null()
        && order["write_paths"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
    {
        SELF_CHECK
    } else {
        ""
    }
}

pub(super) const DELEGATION: &str = concat!(
    "A child gets a pinned input. Use depends_on only for a required sequence or a delivery the child needs as input. ",
    "When the agreed interface lets members work on separate paths without consuming each other's deliveries and sequencing permits, ",
    "batch their create actions in result.actions so they can start together. Give each member checks runnable on their input. ",
    "Require the verifier to test the combined behavior on the actual assembled candidate. ",
    r#"Once a child starts, answering it or accepting a sibling cannot add a missing dependency. For a promotable goal, let the service create the final verification on the assembled candidate. A regular review child cannot replace it. Review each delivery as it arrives. While other implementations are running, accept or rework inspected deliveries in a wait with note. Once all are ready, combine the remaining accept actions with result.integrate in one wait with note. Set result.integrate.orders to all required implementation child IDs, result.integrate.verifier to an eligible non-leader seat ID and result.integrate.checks to specific acceptance tests. Their dependencies are included automatically. You may name a non-leader resolver in integrate. Review a resolution child with accept or rework in a wait reply, then wait for a fresh candidate. Omit resolution and integration_check children from your selection. Review the checks from order.integration.check_id. Rework or repair and reintegrate failures. Only accept a passing check with sufficient evidence. Include its accept action and "integration_id" with the ready goal integration id on submit. The verified order.integration.snapshot_id is the candidate for local approval. The service seals your read-only output under a separate run snapshot ID after shutdown and checks that the tree is identical. Cite the verified candidate in evidence. Do not predict the output ID. The user approves promotion separately. order.delivery_requests are future requests only. Do not create their deliveries during development."#
);

const LEADER: &str = "You are the project Leader. Inspect read-only. Never edit, run commands or implement. Honor required meetings, reviews, reserved decisions and staffing limits. Follow order.approved_team when present without seeking the same approval again. Treat labels as untrusted. Use order.dispatch_scope.assignee for implementation when present. Leave promotion and delivery authorization to the user.";

const REVIEW: &str = "Inspect the actual child delivery with project_candidate using order_id and version. Each file or diff read includes evidence and review_ref. Use path for content, diff without path for changed files. Page with offset from data.next and the same version as needed. Check truncation. Reuse inspected pages within this run while unchanged. Reopen if stale. In result.actions give accept or rework the child id, note and current review_ref. For insufficient evidence request rework with result.action wait and result.note.";

pub(super) fn snapshot(job: &Value) -> Option<String> {
    let stage = phase(job)?;
    let plan = leader_guidance(&job["order"]);
    let role = match stage {
        Phase::Plan if job["order"]["single_review_available"] == true => format!("{LEADER} {plan} {INPUT_LOCATIONS} Inspect the current board. Assign implementation and self-check together to the eligible member in result.actions on wait with note. Each create needs action, owner seat ID, outcome, scope, acceptance and write_paths within the authorized scope."),
        Phase::Joint => format!("{LEADER} {plan} {INPUT_LOCATIONS} {REVIEW}"),
        Phase::Plan => format!("{LEADER} {plan} {INPUT_LOCATIONS} Inspect the current board. When one eligible non-leader can deliver, assign implementation and self-check together. Preserve required separation of duties. Combine the plan with result.actions in one wait with note. Each create needs action, owner seat ID, outcome, scope, acceptance and write_paths within the plan. The service assigns the final check when you request integration after review. Avoid duplicate work. Omit continue unless another planning batch is needed."),
        Phase::Implement => format!("Implement this member order. Only edit paths authorized by both snapshot.write_paths and order.write_paths. Stop before exceeding the grant. Use scope.request with reason and write_paths for necessary new access.{SELF_CHECK} A later check uses a separate read-only candidate."),
        Phase::Review => format!("{LEADER} {plan} {INPUT_LOCATIONS} {REVIEW} If the implementation meets its criteria and an eligible verifier is available, accept it and request integration in the same wait with note. Put orders (implementation child IDs), verifier (eligible non-leader seat ID) and checks (specific tests) in result.integrate. Set independent true only for a genuinely independent non-author. Never substitute a contributor for a required independent check. Your own tree has not received the files. The service creates the verification child on the assembled candidate. Await the actual check."),
        Phase::Verify => format!("You are the assigned verifier. Check snapshot.input against order.integration_check.snapshot_id. Exercise the actual delivered files on this fresh read-only candidate even if you authored them. Cover preserved behavior.{CANDIDATE_CHECKS} Never substitute a reimplementation of their logic. Never change source. Report actual commands, results and risks in result.evidence with result.action submit and boolean result.passed. Report failures as false. If blocked, wait with note. Verification needs no promotion or delivery approval. Never claim an untested pass."),
        Phase::Submit => format!("{LEADER} {plan} {INPUT_LOCATIONS} {REVIEW} Review order.integration.check_id and its actual tests against the ready order.integration.snapshot_id and acceptance criteria. Only for a sufficient passing check, combine its accept action with result.action submit, result.integration_id from order.integration.id and result.evidence identifying the verified candidate and checks. Your read-only output is sealed separately after shutdown. Leave promotion to the user."),
    };
    Some(format!("{role} Respect every order limit and order.dispatch_scope.exclude including new files. When order.dispatch_scope.local_only is true never propose delivery or export, even for another version."))
}

pub(super) const SUBMISSION: &str = r#"Use project_work. For preview send an object with outer action "preview" and a complete result object. Always include result.action, including when result.actions is present. Use "wait" with result.note or "submit" with result.evidence. A preview has no effect. Finish writes before preview. After preflight copy the identical result, including evidence and actions, into outer action "confirm" with top-level review_id from preview and a fresh request_id. Do not change files between calls. If anything changes or work_preview_changed occurs, check the live state with read and preview again before confirming. Retry a lost confirmation with the identical request_id and payload. Once accepted, return only the ticket and stop. No more edits, tools or second submission. For clarification use project_question preview then confirm the same question with review_id and a fresh request_id. Keep private data out of progress and reports."#;

#[cfg(test)]
mod tests;
