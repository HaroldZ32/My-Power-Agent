//! M66 C5: Work-order lifecycle controls (`O01`–`O11`, `O18`) on `chat_order`.
//! Covers child subtask `create`, `publish`, `accept` (including snapshot
//! version promotion), `rework`, `move`, `hold`, `release`, `answer` (waiting
//! order `question_id`), `answer_question` (project `human_questions`),
//! `approve` (work-order release flag), `retry`, `revise`, and `reassign`.
use super::*;

pub(super) fn allowed_fields_for(op: &str) -> Option<&'static [&'static str]> {
    Some(match op {
        "create" => &[
            "action",
            "project",
            "parent",
            "owner",
            "outcome",
            "scope",
            "acceptance",
            "write_paths",
            "depends_on",
            "draft",
            "hold",
            "approval",
            "note",
        ],
        "publish" | "hold" | "release" | "approve" | "retry" => {
            &["action", "project", "order", "note"]
        }
        "accept" | "rework" => &["action", "project", "order", "note"],
        "move" => &["action", "project", "order", "position", "note"],
        "answer" => &[
            "action",
            "project",
            "order",
            "question_id",
            "answer",
            "choices",
            "note",
        ],
        "answer_question" => &[
            "action",
            "project",
            "question_id",
            "answer",
            "choices",
            "grant_git_once",
            "grant_git_branch",
            "note",
        ],
        "revise" => &[
            "action",
            "project",
            "order",
            "outcome",
            "acceptance",
            "input_baseline",
            "note",
        ],
        "reassign" => &["action", "project", "order", "owner", "note"],
        _ => return None,
    })
}

fn select_filtered_order(
    call: &Call<'_>,
    project: &str,
    uid: &str,
    b: &Board,
    eligible_predicate: impl Fn(usize, &Order) -> bool,
    empty_reason: &'static str,
    question: &str,
) -> PlanCheck<usize> {
    let raw_sel = call
        .args
        .get("order")
        .filter(|v| !v.is_null())
        .map(|_| field(call.args, "order"))
        .transpose()?
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let open_indices: Vec<usize> = b
        .orders
        .iter()
        .enumerate()
        .filter_map(|(i, o)| (!matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).then_some(i))
        .collect();

    if let Some(sel) = raw_sel {
        return resolve_selector(call, project, uid, b, &open_indices, sel);
    }

    let eligible: Vec<usize> = b
        .orders
        .iter()
        .enumerate()
        .filter_map(|(i, o)| eligible_predicate(i, o).then_some(i))
        .collect();

    match eligible.as_slice() {
        [] => Ok(Err(Preview::Unavailable(empty_reason))),
        [only] => Ok(Ok(*only)),
        many => Ok(Err(clarify_open_orders(b, many, question)?)),
    }
}

fn resolve_non_leader_member(
    call: &Call<'_>,
    b: &Board,
    profiles: &BTreeMap<String, (String, String)>,
    raw_owner: Option<&str>,
    exclude_current: Option<&str>,
) -> PlanCheck<String> {
    if !b.enabled {
        return Ok(Err(Preview::Unavailable("requires_enabled_work_queue")));
    }
    let Some(leader) = b.leader.as_deref() else {
        return Ok(Err(Preview::Unavailable("appoint_project_leader_first")));
    };
    let all_non_leader: Vec<String> = b
        .seats
        .keys()
        .filter(|id| id.as_str() != leader)
        .cloned()
        .collect();
    if all_non_leader.is_empty() {
        return Ok(Err(Preview::Unavailable("no_non_leader_team_members")));
    }

    let Some(sel) = raw_owner.map(str::trim).filter(|s| !s.is_empty()) else {
        let candidates: Vec<String> = all_non_leader
            .into_iter()
            .filter(|id| exclude_current.is_none_or(|cur| id.as_str() != cur))
            .collect();
        return match candidates.as_slice() {
            [] => Ok(Err(Preview::Unavailable("no_alternative_team_members"))),
            [only] => Ok(Ok(only.clone())),
            many => {
                let choices: Vec<String> = many
                    .iter()
                    .map(|id| match profiles.get(id) {
                        Some((name, _)) if !name.is_empty() => format!("{name} #{id}"),
                        _ => format!("#{id}"),
                    })
                    .collect();
                Ok(Err(clarify(
                    "Which team member? · 请选择负责该子单的成员",
                    choices,
                )?))
            }
        };
    };

    // Strip `#<id>` suffix from choice labels (`"Alice #8603"` or `"#8603"`).
    let tail_id = sel
        .rsplit('#')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
    if let Some(tid) = tail_id {
        if tid == leader {
            return Ok(Err(Preview::Unavailable("subtask_owner_cannot_be_leader")));
        }
        if b.seats.contains_key(tid) {
            if exclude_current == Some(tid) {
                return Ok(Err(Preview::Unavailable("already_assigned_to_owner")));
            }
            return Ok(Ok(tid.to_owned()));
        }
    }

    if sel == leader {
        return Ok(Err(Preview::Unavailable("subtask_owner_cannot_be_leader")));
    }
    if b.seats.contains_key(sel) {
        if exclude_current == Some(sel) {
            return Ok(Err(Preview::Unavailable("already_assigned_to_owner")));
        }
        return Ok(Ok(sel.to_owned()));
    }

    // Check displayed person ordinal ("第一个", "第二个人") against recent_references.people.
    if let Some(ord) = crate::store::work::personal::parse_display_ordinal(sel) {
        if let Some(ref_person) = call.turn["recent_references"]["people"]
            .as_array()
            .and_then(|arr| arr.get(ord.saturating_sub(1)))
        {
            if let Some(pid) = ref_person["id"].as_str() {
                if pid == leader {
                    return Ok(Err(Preview::Unavailable("subtask_owner_cannot_be_leader")));
                }
                if b.seats.contains_key(pid) {
                    if exclude_current == Some(pid) {
                        return Ok(Err(Preview::Unavailable("already_assigned_to_owner")));
                    }
                    return Ok(Ok(pid.to_owned()));
                }
                return Ok(Err(Preview::Unavailable("member_not_in_project")));
            }
        }
    }

    let folded = people::fold(sel);
    if !folded.is_empty() {
        let matched: Vec<String> = all_non_leader
            .iter()
            .filter(|id| {
                profiles
                    .get(*id)
                    .is_some_and(|(name, _)| people::fold(name).contains(&folded))
            })
            .cloned()
            .collect();
        match matched.as_slice() {
            [only] => {
                if exclude_current == Some(only.as_str()) {
                    return Ok(Err(Preview::Unavailable("already_assigned_to_owner")));
                }
                return Ok(Ok(only.clone()));
            }
            many if many.len() > 1 => {
                let choices: Vec<String> = many
                    .iter()
                    .map(|id| match profiles.get(id) {
                        Some((name, _)) if !name.is_empty() => format!("{name} #{id}"),
                        _ => format!("#{id}"),
                    })
                    .collect();
                return Ok(Err(clarify(
                    "Multiple team members match; choose one · 多名成员匹配，请选择",
                    choices,
                )?));
            }
            _ => {
                if profiles
                    .get(leader)
                    .is_some_and(|(name, _)| people::fold(name).contains(&folded))
                {
                    return Ok(Err(Preview::Unavailable("subtask_owner_cannot_be_leader")));
                }
            }
        }
    }

    Ok(Err(Preview::Unavailable("member_not_in_project")))
}

fn order_brief(
    b: &Board,
    p: &ProjectRecord,
    activity: &secretary::Activity,
    profiles: &BTreeMap<String, (String, String)>,
    idx: usize,
) -> Value {
    let o = &b.orders[idx];
    let mut blockers = b.blockers_for_status(o, &p.status);
    let (phase, next) = activity.phase(b, o, &mut blockers);
    let owner_verified = profiles
        .get(&o.owner)
        .is_some_and(|(_, ident)| b.owner_verified(o, ident));
    let owner_name = if owner_verified {
        profiles
            .get(&o.owner)
            .map(|(n, _)| Value::String(n.clone()))
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let blockers_count = blockers.len();
    let blockers_preview: Vec<String> = blockers.into_iter().take(16).collect();
    let mut review = json!({
        "id": o.id,
        "kind": if o.parent.is_some() { "subtask" } else { "goal" },
        "parent": o.parent,
        "queue_position": idx + 1,
        "version": o.version,
        "state": o.state,
        "phase": phase,
        "next": next,
        "hold": o.hold,
        "approval": o.approval,
        "blockers": blockers_preview,
        "blockers_count": blockers_count,
        "blockers_truncated": blockers_count > 16,
        "owner": if owner_verified { Value::String(o.owner.clone()) } else { Value::Null },
        "owner_name": owner_name,
        "outcome": o.outcome,
        "scope": o.scope,
        "acceptance": o.acceptance,
        "write_paths": o.write_paths,
        "delivery_run": o.delivery_run,
        "snapshot_id": o.snapshot_id,
        "artifact_id": o.artifact_id,
        "commit": o.commit,
        "result": o.result.as_deref().map(|s| clean_short_title(s, 240)),
    });
    if let Some(reference) = reports::result_ref(o) {
        review["result_ref"] = reference;
    }
    review
}

// Revise and reassign cannot change the existing grants. Do not claim to
// honor a narrower instruction while retaining the previous access.
fn unchanged_paths(call: &Call<'_>, board: &Board, order: &Order) -> Option<Preview> {
    if order.write_paths.is_empty() && !order.planning {
        return None;
    }
    match turn_paths(call.turn, board, &order.write_paths) {
        Ok(Some(paths))
            if order.write_paths.is_empty()
                || order
                    .write_paths
                    .iter()
                    .any(|path| !crate::snapshot::includes(&paths, path)) =>
        {
            Some(Preview::Unavailable("outside_user_write_scope"))
        }
        Err(reason) => Some(Preview::Unavailable(reason)),
        _ => None,
    }
}

// Resolve the same order for the consultation and the final approval.
pub(in crate::store::work::personal::requests::plans) fn select_assignment_target(
    call: &Call<'_>,
    project: &str,
    uid: &str,
    b: &Board,
    p: &ProjectRecord,
    live_runs: &BTreeSet<String>,
) -> PlanCheck<usize> {
    let a = call.args;
    if a["action"] == "create" {
        let raw_parent = a
            .get("parent")
            .filter(|v| !v.is_null())
            .map(|_| field(a, "parent"))
            .transpose()?
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let parent_idx = if let Some(sel) = raw_parent {
            let open_indices: Vec<usize> = b
                .orders
                .iter()
                .enumerate()
                .filter_map(|(i, o)| {
                    (!matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).then_some(i)
                })
                .collect();
            match resolve_selector(call, project, uid, b, &open_indices, sel)? {
                Ok(i) => i,
                Err(pr) => return Ok(Err(pr)),
            }
        } else {
            let unlocked_roots: Vec<usize> = b
                .orders
                .iter()
                .enumerate()
                .filter_map(|(i, o)| {
                    (o.parent.is_none()
                        && matches!(o.state.as_str(), "READY" | "WAITING" | "RUNNING")
                        && !o.meeting_first
                        && o.meeting_waits.is_empty()
                        && b.blockers(o, p).is_empty())
                    .then_some(i)
                })
                .collect();
            match unlocked_roots.as_slice() {
                [] => return Ok(Err(Preview::Unavailable("no_eligible_parent_goal"))),
                [only] => *only,
                many => {
                    return Ok(Err(clarify_open_orders(
                        b,
                        many,
                        "Which root goal is the parent for this subtask? · 请选择所属根目标",
                    )?))
                }
            }
        };

        let parent_order = &b.orders[parent_idx];
        if parent_order.parent.is_some() {
            return Ok(Err(Preview::Unavailable("parent_must_be_root_goal")));
        }
        if parent_order.meeting_first || !parent_order.meeting_waits.is_empty() {
            return Ok(Err(Preview::Unavailable("meeting_required")));
        }
        if !matches!(parent_order.state.as_str(), "READY" | "WAITING" | "RUNNING") {
            return Ok(Err(Preview::Unavailable("inactive_parent")));
        }
        if !b.blockers(parent_order, p).is_empty() {
            return Ok(Err(Preview::Unavailable("parent_order_locked")));
        }

        Ok(Ok(parent_idx))
    } else {
        let idx = match select_filtered_order(
            call,
            project,
            uid,
            b,
            |_, o| {
                o.parent.is_some()
                    && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                    && !o.has_bound_verifier()
                    && !(o.state == "RUNNING" && o.owner_verified)
                    && o.run.is_none()
                    && !live_runs.contains(&o.id)
            },
            "no_reassignable_subtasks",
            "Which child subtask to reassign? · 请选择要改派的子单",
        )? {
            Ok(i) => i,
            Err(pr) => return Ok(Err(pr)),
        };
        let o = &b.orders[idx];
        if o.parent.is_none() {
            return Ok(Err(Preview::Unavailable(
                "cannot_reassign_root_goal_use_leader",
            )));
        }
        if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
            return Ok(Err(Preview::Unavailable("closed_work_order")));
        }
        // Explicitly surface `reissue_verification_required` on bound verification subtasks (O18).
        if o.has_bound_verifier() {
            return Ok(Err(Preview::Unavailable("reissue_verification_required")));
        }
        if (o.state == "RUNNING" && o.owner_verified)
            || o.run.is_some()
            || live_runs.contains(&o.id)
        {
            return Ok(Err(Preview::Unavailable("active_work_run")));
        }

        if let Some(need) = unchanged_paths(call, b, o) {
            return Ok(Err(need));
        }
        Ok(Ok(idx))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn preview(
    call: &Call<'_>,
    op: &str,
    note: Option<String>,
    mut target: Value,
    project: String,
    uid: String,
    p: ProjectRecord,
    b: Board,
) -> Result<Preview> {
    let a = call.args;
    let db = call.db;
    let profiles = secretary::overview_people(db)?;
    populate_target_metadata(&mut target, &b, &profiles);
    let live_runs = load_live_run_orders(db, &project)?;
    let activity = secretary::Activity::load(db, &project, &b)?;

    match op {
        "create" => {
            if !b.enabled {
                return Ok(Preview::Unavailable("requires_enabled_work_queue"));
            }
            if b.leader.is_none() {
                return Ok(Preview::Unavailable("appoint_project_leader_first"));
            }
            let outcome = field(a, "outcome")?;
            let scope = field(a, "scope")?;
            let acceptance = field(a, "acceptance")?;

            let parent_idx =
                match select_assignment_target(call, &project, &uid, &b, &p, &live_runs)? {
                    Ok(idx) => idx,
                    Err(need) => return Ok(need),
                };
            let parent_order = &b.orders[parent_idx];
            let raw_owner = a
                .get("owner")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "owner"))
                .transpose()?;
            let owner_id = match resolve_non_leader_member(call, &b, &profiles, raw_owner, None)? {
                Ok(id) => id,
                Err(pr) => return Ok(pr),
            };

            let write_paths = match child_paths(call, &b, parent_order)? {
                Ok(paths) => paths,
                Err(need) => return Ok(need),
            };

            let mut dep_ids = Vec::new();
            if let Some(raw_deps) = a.get("depends_on").filter(|v| !v.is_null()) {
                let arr = raw_deps
                    .as_array()
                    .ok_or_else(|| Error::Request("invalid_dependencies".into()))?;
                let sibling_indices: Vec<usize> = b
                    .orders
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| {
                        (o.parent.as_deref() == Some(parent_order.id.as_str())
                            && o.state != "CANCELLED")
                            .then_some(i)
                    })
                    .collect();
                for item in arr {
                    let s = item
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| Error::Request("invalid_dependencies".into()))?;
                    let didx =
                        match resolve_selector(call, &project, &uid, &b, &sibling_indices, s)? {
                            Ok(i) => i,
                            Err(pr) => return Ok(pr),
                        };
                    let dep_o = &b.orders[didx];
                    if dep_o.parent.as_deref() != Some(parent_order.id.as_str()) {
                        return invalid("invalid_dependencies");
                    }
                    dep_ids.push(dep_o.id.clone());
                }
            }

            let draft = flag(a, "draft")?;
            let hold = flag(a, "hold")?;
            let approval = flag(a, "approval")?;
            let input = json!({
                "action": "create",
                "parent": parent_order.id,
                "owner": owner_id,
                "outcome": outcome,
                "scope": scope,
                "acceptance": acceptance,
                "write_paths": write_paths,
                "depends_on": dep_ids,
                "draft": draft,
                "hold": hold,
                "approval": approval,
            });

            dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(())
            })?;

            let owner_name = profiles
                .get(&owner_id)
                .map(|(n, _)| Value::String(n.clone()))
                .unwrap_or(Value::Null);
            let active_dispatch = b.dispatch.impact(|id| id == parent_order.id.as_str());

            let mut effect = json!({
                "kind": "order",
                "action": "create",
                "target": target,
                "parent_order": {
                    "id": parent_order.id,
                    "version": parent_order.version,
                    "state": parent_order.state,
                    "outcome": clean_short_title(&parent_order.outcome, 96),
                    "write_paths": parent_order.write_paths,
                },
                "subtask": {
                    "owner": owner_id,
                    "owner_name": owner_name,
                    "outcome": outcome,
                    "scope": scope,
                    "acceptance": acceptance,
                    "write_paths": write_paths,
                    "depends_on": dep_ids,
                    "draft": draft,
                    "hold": hold,
                    "approval": approval,
                    "next_state": if draft { "DRAFT" } else { "READY" },
                },
                "impact": {
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "publish" => {
            let idx = match select_filtered_order(
                call,
                &project,
                &uid,
                &b,
                |_, o| o.state == "DRAFT" && o.run.is_none() && !live_runs.contains(&o.id),
                "no_draft_orders",
                "Which draft work order to publish to the queue? · 请选择要发布进队列的草稿工单",
            )? {
                Ok(i) => i,
                Err(pr) => return Ok(pr),
            };
            let o = &b.orders[idx];
            if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if o.state != "DRAFT" {
                return Ok(Preview::Unavailable("order_not_draft"));
            }
            let input = json!({"action": "publish", "id": o.id});
            dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(())
            })?;
            let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
            let active_dispatch = b.dispatch.impact(|id| id == root_id);
            let mut effect = json!({
                "kind": "order",
                "action": "publish",
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "next_state": "READY",
                "external_delivery": false,
                "impact": {
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "accept" | "rework" => {
            let note_str = note
                .clone()
                .ok_or_else(|| Error::Request("missing_review_note".into()))?;
            let holds_exec = op == "accept"
                && crate::store::work::personal::intent::turn_holds_execution(call.turn);
            if holds_exec
                && call
                    .args
                    .get("order")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
            {
                let submitted: Vec<&Order> = b
                    .orders
                    .iter()
                    .filter(|o| {
                        o.state == "SUBMITTED" && o.run.is_none() && !live_runs.contains(&o.id)
                    })
                    .collect();
                if !submitted.is_empty()
                    && submitted.iter().all(|o| {
                        o.parent.is_some()
                            || b.orders.iter().any(|dep| {
                                !matches!(dep.state.as_str(), "ACCEPTED" | "CANCELLED")
                                    && dep.depends_on.iter().any(|d| d == &o.id)
                            })
                    })
                {
                    return Ok(Preview::BlockedByIntent(
                        crate::store::work::personal::intent::TurnDisposition::ExplicitHold,
                    ));
                }
            }
            let idx = match select_filtered_order(
                call,
                &project,
                &uid,
                &b,
                |_, o| {
                    o.state == "SUBMITTED"
                        && o.run.is_none()
                        && !live_runs.contains(&o.id)
                        && (!holds_exec
                            || (o.parent.is_none()
                                && !b.orders.iter().any(|dep| {
                                    !matches!(dep.state.as_str(), "ACCEPTED" | "CANCELLED")
                                        && dep.depends_on.iter().any(|d| d == &o.id)
                                })))
                },
                "no_submitted_orders",
                if op == "accept" {
                    "Which submitted work order to accept? · 请选择要验收的已提交工单"
                } else {
                    "Which submitted work order to return for rework? · 请选择要退回返工的已提交工单"
                },
            )? {
                Ok(i) => i,
                Err(pr) => return Ok(pr),
            };
            let o = &b.orders[idx];
            if o.parent.is_none() {
                if b.leader.as_deref() != Some(o.owner.as_str()) || !o.owner_verified {
                    return Ok(Preview::Unavailable("stale_goal_owner"));
                }
            } else if !o.owner_verified {
                return Ok(Preview::Unavailable("unverified_order_owner"));
            }
            if o.run.is_some() || live_runs.contains(&o.id) {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if !o.meeting_waits.is_empty() || o.meeting_first {
                return Ok(Preview::Unavailable("meeting_required"));
            }
            if !o.staffing_waits.is_empty() {
                return Ok(Preview::Unavailable("staffing_required"));
            }
            if !o.issues.is_empty() {
                return Ok(Preview::Unavailable("issue_locked"));
            }
            if o.scope_request["status"] == "pending" {
                return Ok(Preview::Unavailable("scope_decision_required"));
            }
            if o.state != "SUBMITTED" {
                return Ok(Preview::Unavailable("order_not_submitted"));
            }
            if op == "accept"
                && o.integration_check
                    .as_ref()
                    .or(o.git_check.as_ref())
                    .is_some_and(|c| c["passed"] != true)
            {
                return Ok(Preview::Unavailable("integration_checks_failed"));
            }

            let is_goal_promotion =
                op == "accept" && o.integration.as_ref().is_some_and(|g| g["kind"] == "goal");
            let input = if is_goal_promotion {
                let g = o.integration.as_ref().unwrap();
                if g["state"] != "ready" {
                    return Ok(Preview::Unavailable("integration_verification_required"));
                }
                json!({
                    "action": "version.promote",
                    "id": o.id,
                    "order_version": o.version,
                    "integration_id": g["id"],
                    "revision": g["revision"],
                    "snapshot_id": g["snapshot_id"],
                    "verification_run": g["verification"]["run"],
                    "expected_instance": uid,
                    "version": b.version,
                    "note": note_str,
                    "request_id": format!("chat-{}-order-version", sha256_hex(call.key())),
                })
            } else {
                json!({
                    "action": op,
                    "id": o.id,
                    "note": note_str,
                })
            };

            dry_run(db, || {
                if is_goal_promotion {
                    promotion::execute(db, &project, &uid, &input, None)?;
                } else {
                    let mut b_check = b.clone();
                    b_check.apply(&p, "0", &input)?;
                    b_check.after_action(db, &p, "0", &input)?;
                }
                Ok(())
            })?;

            let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
            let wakes_parent = o.parent.is_some();
            let unblocks_dependents = b.orders.iter().any(|dep| {
                !matches!(dep.state.as_str(), "ACCEPTED" | "CANCELLED")
                    && dep.depends_on.iter().any(|d| d == &o.id)
            });
            let active_dispatch = b.dispatch.impact(|id| {
                let affected_root = Some(id);
                if op == "rework" {
                    affected_root == Some(root_id)
                } else {
                    (wakes_parent && affected_root == Some(root_id))
                        || b.orders.iter().any(|dep| {
                            !matches!(dep.state.as_str(), "ACCEPTED" | "CANCELLED")
                                && dep.depends_on.iter().any(|d| d == &o.id)
                                && affected_root
                                    == Some(dep.parent.as_deref().unwrap_or(dep.id.as_str()))
                        })
                }
            });

            let effect = json!({
                "kind": "order",
                "action": op,
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "next_state": if op == "accept" { "ACCEPTED" } else { "READY" },
                "promotes_snapshot_version": is_goal_promotion,
                "note": note_str,
                "impact": {
                    "wakes_parent": wakes_parent,
                    "unblocks_dependents": unblocks_dependents,
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            });
            Ok(Preview::Plan(effect))
        }

        "move" => {
            let max_pos = b.orders.len().max(1) as i64;
            let pos = integer(a.get("position"), 1, max_pos, "invalid_position")? as usize;
            let idx = match select_filtered_order(
                call,
                &project,
                &uid,
                &b,
                |_, o| {
                    !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED" | "RUNNING")
                        && o.run.is_none()
                        && !live_runs.contains(&o.id)
                        && o.scope_request["status"] != "pending"
                },
                "no_movable_orders",
                "Which open work order to move? · 请选择要调序的未结工单",
            )? {
                Ok(i) => i,
                Err(pr) => return Ok(pr),
            };
            let o = &b.orders[idx];
            if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
                return Ok(Preview::Unavailable("closed_work_order"));
            }
            if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if o.scope_request["status"] == "pending" {
                return Ok(Preview::Unavailable("scope_decision_required"));
            }
            let before_pos = idx + 1;
            if before_pos == pos {
                return Ok(Preview::Unavailable("order_already_at_position"));
            }
            let input = json!({"action": "move", "id": o.id, "position": pos});
            let after_board = dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(b_check)
            })?;

            let neighbor_slice = |board_ref: &Board, center_one_based: usize| -> Vec<Value> {
                let start = center_one_based.saturating_sub(3);
                let end = (center_one_based + 2).min(board_ref.orders.len());
                (start..end)
                    .map(|i| {
                        let item = &board_ref.orders[i];
                        json!({
                            "position": i + 1,
                            "id": item.id,
                            "state": item.state,
                            "outcome": clean_short_title(&item.outcome, 56),
                        })
                    })
                    .collect()
            };
            let queue_order_digest = sha256_hex(
                &json!(b
                    .orders
                    .iter()
                    .map(|x| (&x.id, x.version))
                    .collect::<Vec<_>>())
                .to_string(),
            );

            let mut effect = json!({
                "kind": "order",
                "action": "move",
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "before_position": before_pos,
                "after_position": pos,
                "queue_order_digest": queue_order_digest,
                "before_neighbors": neighbor_slice(&b, before_pos),
                "after_neighbors": neighbor_slice(&after_board, pos),
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "hold" | "release" => {
            let want_hold = op == "hold";
            let idx = match select_filtered_order(
                call,
                &project,
                &uid,
                &b,
                |_, o| {
                    o.hold != want_hold
                        && (o.live_root()
                            || (o.state == "READY"
                                && o.run.is_none()
                                && !live_runs.contains(&o.id)))
                },
                if want_hold {
                    "no_unheld_orders"
                } else {
                    "no_held_orders"
                },
                if want_hold {
                    "Which order should stop taking new work? · 请选择要暂停新领取的工单"
                } else {
                    "Which held work order to release? · 请选择要解除暂挂的工单"
                },
            )? {
                Ok(i) => i,
                Err(pr) => return Ok(pr),
            };
            let o = &b.orders[idx];
            if want_hold {
                let candidates = pause_candidates(call.turn, &project, &b);
                if !candidates.is_empty() && !candidates.contains(&idx) {
                    return Ok(Preview::Unavailable("hold_target_changed"));
                }
                if candidates.len() > 1
                    && !call.turn["decision_id"]
                        .as_str()
                        .is_some_and(|id| answered_scope(call, id, &uid))
                {
                    return clarify_open_orders(
                        &b,
                        &candidates,
                        "Which matching work order should pause? · 请选择要暂停的工单",
                    );
                }
            }
            if !o.live_root()
                && (o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING")
            {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if !o.live_root() && o.scope_request["status"] == "pending" {
                return Ok(Preview::Unavailable("scope_decision_required"));
            }
            if !o.live_root() && o.state != "READY" {
                return Ok(Preview::Unavailable(if want_hold {
                    "order_not_ready_for_hold"
                } else {
                    "order_not_on_hold"
                }));
            }
            if o.hold == want_hold {
                return Ok(Preview::Unavailable(if want_hold {
                    "order_already_on_hold"
                } else {
                    "order_not_on_hold"
                }));
            }

            let input = json!({"action": op, "id": o.id});
            let (transition, active_dispatch) = dry_run(db, || {
                let mut b_check = b.clone();
                let transition = b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
                let active = (!want_hold)
                    .then(|| b_check.dispatch.impact(|id| id == root_id))
                    .flatten();
                Ok((transition, active))
            })?;

            let child_subtasks_all: Vec<&Order> = b
                .orders
                .iter()
                .filter(|c| {
                    c.parent.as_deref() == Some(o.id.as_str())
                        && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
                })
                .collect();
            let child_total = child_subtasks_all.len();
            let child_preview: Vec<Value> = child_subtasks_all
                .into_iter()
                .take(16)
                .map(|c| {
                    json!({
                        "id": c.id,
                        "state": c.state,
                        "owner": c.owner,
                        "outcome": clean_short_title(&c.outcome, 56),
                    })
                })
                .collect();
            let mut effect = json!({
                "kind": "order",
                "action": op,
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "before_hold": o.hold,
                "after_hold": want_hold,
                "keeps_approval_flag": o.approval,
                "keeps_board_automatic": b.automatic,
                "impact": {
                    "in_flight": transition["in_flight"].as_u64().unwrap_or_default(),
                    "keeps_running_attempts": true,
                    "project_stopped": b.dispatch.paused(),
                    "child_subtasks": child_preview,
                    "child_subtasks_total": child_total,
                    "child_subtasks_truncated": child_total > 16,
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "approve" => {
            let idx = match select_filtered_order(
                call,
                &project,
                &uid,
                &b,
                |_, o| {
                    o.state == "READY"
                        && o.approval
                        && o.run.is_none()
                        && !live_runs.contains(&o.id)
                },
                "no_orders_awaiting_release",
                "Which work order awaiting release to approve? · 请选择要放行的待放行工单",
            )? {
                Ok(i) => i,
                Err(pr) => return Ok(pr),
            };
            let o = &b.orders[idx];
            if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if o.scope_request["status"] == "pending" {
                return Ok(Preview::Unavailable("scope_decision_required"));
            }
            if o.state != "READY" || !o.approval {
                return Ok(Preview::Unavailable("order_not_awaiting_release"));
            }
            let input = json!({"action": "approve", "id": o.id});
            dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(())
            })?;
            let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
            let active_dispatch = b.dispatch.impact(|id| id == root_id);
            let mut effect = json!({
                "kind": "order",
                "action": "approve",
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "before_approval": true,
                "after_approval": false,
                "keeps_hold_flag": o.hold,
                "keeps_board_automatic": b.automatic,
                "impact": {
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "retry" => {
            let idx = match select_filtered_order(
                call,
                &project,
                &uid,
                &b,
                |_, o| o.state == "FAILED" && o.run.is_none() && !live_runs.contains(&o.id),
                "no_failed_orders",
                "Which failed work order to retry? · 请选择要重试的失败工单",
            )? {
                Ok(i) => i,
                Err(pr) => return Ok(pr),
            };
            let o = &b.orders[idx];
            if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if o.scope_request["status"] == "pending" {
                return Ok(Preview::Unavailable("scope_decision_required"));
            }
            if o.state != "FAILED" {
                return Ok(Preview::Unavailable("order_not_failed"));
            }
            let input = json!({"action": "retry", "id": o.id});
            dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(())
            })?;
            let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
            let active_dispatch = b.dispatch.impact(|id| id == root_id);
            let may_start_immediately = b.automatic || active_dispatch.is_some();
            let mut effect = json!({
                "kind": "order",
                "action": "retry",
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "prior_failure_note": clean_short_title(&o.note, 240),
                "preserves_failure_history": true,
                "next_state": "READY",
                "may_start_immediately": may_start_immediately,
                "impact": {
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "answer" => {
            let idx = match select_filtered_order(
                call,
                &project,
                &uid,
                &b,
                |_, o| {
                    o.state == "WAITING"
                        && o.meeting_waits.is_empty()
                        && o.staffing_waits.is_empty()
                        && o.issues.is_empty()
                        && o.scope_request["status"] != "pending"
                        && o.open_question_summary().is_some()
                },
                "no_waiting_order_questions",
                "Which waiting work order to answer? · 请选择要答复的等待工单",
            )? {
                Ok(i) => i,
                Err(pr) => return Ok(pr),
            };
            let o = &b.orders[idx];
            if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if !o.meeting_waits.is_empty() {
                return Ok(Preview::Unavailable("meeting_required"));
            }
            if !o.staffing_waits.is_empty() {
                return Ok(Preview::Unavailable("staffing_required"));
            }
            if !o.issues.is_empty() {
                return Ok(Preview::Unavailable("issue_locked"));
            }
            if o.scope_request["status"] == "pending" {
                return Ok(Preview::Unavailable("scope_decision_required"));
            }
            if o.state != "WAITING" {
                return Ok(Preview::Unavailable("order_not_waiting"));
            }
            let Some(q_sum) = o.open_question_summary() else {
                return Ok(Preview::Unavailable("no_open_order_question"));
            };
            let live_qid = field(&q_sum, "question_id")?.to_owned();
            if let Some(want_qid) = a
                .get("question_id")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "question_id"))
                .transpose()?
            {
                if want_qid != live_qid {
                    return Ok(Preview::Unavailable("stale_child_question"));
                }
            }

            let answer_text = a
                .get("answer")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "answer").map(str::to_owned))
                .transpose()?
                .or_else(|| note.clone());
            let has_choices = a.get("choices").is_some_and(|v| !v.is_null());
            if !has_choices && answer_text.is_none() {
                return invalid("missing_answer");
            }

            let mut input = json!({
                "action": "answer",
                "id": o.id,
                "question_id": live_qid,
            });
            if has_choices {
                input["choices"] = a["choices"].clone();
                if let Some(ref txt) = answer_text {
                    input["text"] = json!(txt);
                }
            } else if let Some(ref txt) = answer_text {
                input["note"] = json!(txt);
            }

            let resolved_answer = dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(b_check.orders[idx].note.clone())
            })?;

            let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
            let active_dispatch = b.dispatch.impact(|id| id == root_id);

            Ok(Preview::Plan(json!({
                "kind": "order",
                "action": "answer",
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "order_question": {
                    "question_id": live_qid,
                    "version": q_sum["version"],
                    "asked_by": q_sum["asked_by"],
                    "question": clean_short_title(q_sum["question"].as_str().unwrap_or_default(), 240),
                    "options": q_sum["options"],
                },
                "answer_preview": clean_short_title(&resolved_answer, 240),
                "next_state": "READY",
                "impact": {
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            })))
        }

        "answer_question" => {
            let pending_qs: Vec<_> = Store::query_questions(db, &project, Some("pending"))?
                .into_iter()
                .filter(|q| q.kind != "alert")
                .collect();
            let raw_qid = a
                .get("question_id")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "question_id"))
                .transpose()?
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let q = if let Some(sel) = raw_qid {
                let tail_id = sel.rsplit(" · ").next().map(str::trim).unwrap_or(sel);
                if let Some(exact) = Store::query_question(db, &project, sel)?
                    .or(Store::query_question(db, &project, tail_id)?)
                {
                    if exact.kind == "alert" {
                        return Ok(Preview::Unavailable("question_is_alert_only"));
                    }
                    if exact.status != "pending" {
                        return Ok(Preview::Unavailable("question_already_answered"));
                    }
                    exact
                } else {
                    return Ok(Preview::Unavailable("question_not_found"));
                }
            } else {
                match pending_qs.as_slice() {
                    [] => return Ok(Preview::Unavailable("no_pending_project_questions")),
                    [only] => only.clone(),
                    many => {
                        let choices: Vec<String> = many
                            .iter()
                            .map(|item| {
                                format!(
                                    "{} · asked_by=#{} · {}",
                                    clean_short_title(&item.prompt, 72),
                                    item.asked_by,
                                    item.id
                                )
                            })
                            .collect();
                        return clarify(
                            "Which pending project question to answer? · 请选择要正式答复的项目问题",
                            choices,
                        );
                    }
                }
            };

            let raw_text = a
                .get("answer")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "answer").map(str::to_owned))
                .transpose()?
                .or_else(|| note.clone());
            let answer_text = if a.get("choices").is_some_and(|v| !v.is_null()) {
                let validated_opts = questions::options(
                    &q.options.clone().unwrap_or_default(),
                    &q.metadata.clone().unwrap_or_default(),
                )?;
                let indices = a["choices"]
                    .as_array()
                    .ok_or_else(|| Error::Request("invalid_choice".into()))?;
                let opts_arr = validated_opts["choices"]
                    .as_array()
                    .ok_or_else(|| Error::Request("invalid_question_choices".into()))?;
                let mut picked = Vec::new();
                for idx_v in indices {
                    let n =
                        integer(Some(idx_v), 1, opts_arr.len() as i64, "invalid_choice")? as usize;
                    let s = opts_arr[n - 1]
                        .as_str()
                        .ok_or_else(|| Error::Request("invalid_choice".into()))?;
                    if picked.contains(&s) {
                        return invalid("duplicate_choice");
                    }
                    picked.push(s);
                }
                if let Some(ref extra) = raw_text {
                    picked.push(extra.as_str());
                }
                if picked.is_empty() || (picked.len() > 1 && validated_opts["multiple"] != true) {
                    return invalid("invalid_number_of_choices");
                }
                picked.join("\n")
            } else {
                raw_text
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Request("empty_answer".into()))?
            };

            if answer_text.len() > 16384
                || answer_text
                    .chars()
                    .any(|c| c != '\n' && people::unsafe_char(c))
            {
                return invalid("invalid_answer");
            }

            let grant_git_once = match a.get("grant_git_once").filter(|v| !v.is_null()) {
                None => None,
                Some(obj) => {
                    models::check_fields(obj, &["operation", "branch"])?;
                    let op_name = obj
                        .get("operation")
                        .filter(|v| !v.is_null())
                        .map(|_| field(obj, "operation"))
                        .transpose()?
                        .unwrap_or("merge_to_origin")
                        .to_owned();
                    let br = obj
                        .get("branch")
                        .filter(|v| !v.is_null())
                        .map(|_| field(obj, "branch").map(str::to_owned))
                        .transpose()?;
                    Some((op_name, br))
                }
            };
            let grant_git_branch = match a.get("grant_git_branch").filter(|v| !v.is_null()) {
                None => None,
                Some(obj) => {
                    models::check_fields(obj, &["operation", "branch"])?;
                    let op_name = obj
                        .get("operation")
                        .filter(|v| !v.is_null())
                        .map(|_| field(obj, "operation"))
                        .transpose()?
                        .unwrap_or("merge_to_origin")
                        .to_owned();
                    let br = field(obj, "branch")?.to_owned();
                    Some((op_name, br))
                }
            };
            if grant_git_once.is_some() && grant_git_branch.is_some() {
                return invalid("conflicting_git_grants");
            }

            let dry_out = dry_run(db, || {
                Store::answer_question_tx(
                    db,
                    project.clone(),
                    q.id.clone(),
                    answer_text.clone(),
                    grant_git_once.clone(),
                    grant_git_branch.clone(),
                )
            })?;

            let target_recipient = dry_out.value["delivered_to"]
                .as_str()
                .unwrap_or(q.asked_by.as_str())
                .to_owned();
            let recipient_name = profiles
                .get(&target_recipient)
                .map(|(n, _)| Value::String(n.clone()))
                .unwrap_or(Value::Null);

            Ok(Preview::Plan(json!({
                "kind": "order",
                "action": "answer_question",
                "target": target,
                "project_question": {
                    "question_id": q.id,
                    "asked_by": q.asked_by,
                    "kind": q.kind,
                    "status": q.status,
                    "submission_id": q.submission_id,
                    "created_ms": q.created_ms,
                    "prompt_digest": sha256_hex(&q.prompt),
                    "prompt": clean_short_title(&q.prompt, 240),
                    "options": q.options,
                },
                "delivered_to": target_recipient,
                "delivered_to_name": recipient_name,
                "answer_preview": clean_short_title(&answer_text, 240),
                "git_grant": match (&grant_git_once, &grant_git_branch) {
                    (Some((op_n, br)), _) => json!({"scope": "once", "operation": op_n, "branch": br}),
                    (_, Some((op_n, br))) => json!({"scope": "branch", "operation": op_n, "branch": br}),
                    _ => Value::Null,
                },
                "input": {
                    "action": "answer_question",
                    "question_id": q.id,
                    "answer_text": answer_text,
                    "grant_git_once": grant_git_once,
                    "grant_git_branch": grant_git_branch,
                },
            })))
        }

        "revise" => {
            let idx = match select_filtered_order(
                call,
                &project,
                &uid,
                &b,
                |_, o| {
                    o.state != "CANCELLED"
                        && o.run.is_none()
                        && !live_runs.contains(&o.id)
                        && o.resolution.is_none()
                        && !o.has_bound_verifier()
                },
                "no_revisable_orders",
                "Which work order to revise? · 请选择要修改内容的工单",
            )? {
                Ok(i) => i,
                Err(pr) => return Ok(pr),
            };
            let o = &b.orders[idx];
            if o.state == "CANCELLED" {
                return Ok(Preview::Unavailable("closed_work_order"));
            }
            if o.resolution.is_some() || o.has_bound_verifier() {
                return Ok(Preview::Unavailable("revise_integration_source"));
            }
            if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if let Some(ref pid) = o.parent {
                let root = &b.orders[b.index(pid)?];
                if matches!(root.state.as_str(), "SUBMITTED" | "ACCEPTED" | "CANCELLED") {
                    return Ok(Preview::Unavailable("inactive_parent"));
                }
            }

            if let Some(need) = unchanged_paths(call, &b, o) {
                return Ok(need);
            }
            let new_outcome = match a.get("outcome").filter(|v| !v.is_null()) {
                Some(_) => field(a, "outcome")?.to_owned(),
                None => o.outcome.clone(),
            };
            let new_acceptance = match a.get("acceptance").filter(|v| !v.is_null()) {
                Some(_) => field(a, "acceptance")?.to_owned(),
                None => o.acceptance.clone(),
            };
            let new_baseline = match a.get("input_baseline").filter(|v| !v.is_null()) {
                Some(_) => Some(field(a, "input_baseline")?.to_owned()),
                None => None,
            };
            if new_outcome == o.outcome && new_acceptance == o.acceptance && new_baseline.is_none()
            {
                return invalid("no_order_fields_changed");
            }

            let mut input = json!({
                "action": "revise",
                "id": o.id,
                "outcome": new_outcome,
                "acceptance": new_acceptance,
            });
            if let Some(ref base) = new_baseline {
                input["input_baseline"] = json!(base);
            }
            let rev_out = dry_run(db, || {
                let mut b_check = b.clone();
                let res = b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(res)
            })?;

            let affected_ids: Vec<String> = rev_out["affected"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .filter(|&aid| aid != o.id)
                .map(str::to_owned)
                .collect();
            let reopened_total = affected_ids.len();
            let reopened_preview: Vec<Value> = affected_ids
                .into_iter()
                .take(16)
                .filter_map(|aid| {
                    b.index(&aid).ok().map(|aidx| {
                        let ao = &b.orders[aidx];
                        json!({
                            "id": ao.id,
                            "before_state": ao.state,
                            "outcome": clean_short_title(&ao.outcome, 56),
                        })
                    })
                })
                .collect();

            let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
            let active_dispatch = b.dispatch.impact(|id| {
                let affected_root = Some(id);
                affected_root == Some(root_id)
                    || rev_out["affected"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .any(|aid| {
                            b.index(aid).ok().is_some_and(|aidx| {
                                let ao = &b.orders[aidx];
                                affected_root
                                    == Some(ao.parent.as_deref().unwrap_or(ao.id.as_str()))
                            })
                        })
            });

            let mut effect = json!({
                "kind": "order",
                "action": "revise",
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "after_fields": {
                    "outcome": new_outcome,
                    "acceptance": new_acceptance,
                    "input_baseline": new_baseline.or_else(|| o.input_baseline.clone()),
                    "next_state": if o.state == "DRAFT" { "DRAFT" } else { "READY" },
                },
                "impact": {
                    "reopened_dependents": reopened_preview,
                    "reopened_dependents_total": reopened_total,
                    "reopened_dependents_truncated": reopened_total > 16,
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "reassign" => {
            let idx = match select_assignment_target(call, &project, &uid, &b, &p, &live_runs)? {
                Ok(idx) => idx,
                Err(need) => return Ok(need),
            };
            let o = &b.orders[idx];
            let raw_owner = a
                .get("owner")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "owner"))
                .transpose()?;
            let cur_verified_owner = o.owner_verified.then_some(o.owner.as_str());
            let new_owner = match resolve_non_leader_member(
                call,
                &b,
                &profiles,
                raw_owner,
                cur_verified_owner,
            )? {
                Ok(id) => id,
                Err(pr) => return Ok(pr),
            };

            let input = json!({
                "action": "reassign",
                "id": o.id,
                "owner": new_owner,
            });
            dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(())
            })?;

            let records_prior_author =
                o.delivery_run.is_some() || o.snapshot_id.is_some() || o.commit.is_some();
            let clears_questions_and_feedback =
                !o.questions.is_empty() || !o.feedback.is_empty() || !o.decisions.is_empty();
            let new_owner_name = profiles
                .get(&new_owner)
                .map(|(n, _)| Value::String(n.clone()))
                .unwrap_or(Value::Null);
            let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
            let active_dispatch = b.dispatch.impact(|id| id == root_id);

            let mut effect = json!({
                "kind": "order",
                "action": "reassign",
                "target": target,
                "work_order": order_brief(&b, &p, &activity, &profiles, idx),
                "new_owner": new_owner,
                "new_owner_name": new_owner_name,
                "handover": {
                    "records_prior_author": records_prior_author,
                    "clears_questions_and_feedback": clears_questions_and_feedback,
                    "clears_pending_scope_request": o.scope_request["status"] == "pending",
                    "next_state": "READY",
                },
                "impact": {
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        _ => invalid("invalid_order_action"),
    }
}

pub(in crate::store::work::personal) fn promoted(
    tx: &Transaction<'_>,
    r: &Value,
) -> Result<Option<ControlOutcome>> {
    let e = &r["effect"];
    let req = &e["input"];
    if r["tool"] != "chat_order" || req["action"] != "version.promote" {
        return Ok(None);
    }
    let project = field(&e["target"], "project")?;
    let uid = field(req, "expected_instance")?;
    let Some(reply) = replay(tx, project, "0", field(req, "request_id")?, req)? else {
        return Ok(None);
    };
    lookup::project_ref(tx, project, uid)?;
    let order_id = field(req, "id")?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(tx, &p)?;
    let o = &b.orders[b.index(order_id)?];
    let id = field(r, "id")?;
    let step_body = json!({
        "kind": "order",
        "action": "accept",
        "project": project,
        "instance": uid,
        "id": order_id,
        "order_id": order_id,
        "before_state": e["work_order"]["state"],
        "state": o.state,
        "order_version": o.version,
        "approved_revision": reply["revision"],
        "board_version": b.version,
    });
    register(tx, id, "order", &step_body)?;
    Ok(Some(ControlOutcome::plain(json!({
        "kind": "order",
        "action": "accept",
        "project": project,
        "order_id": order_id,
        "before_state": e["work_order"]["state"],
        "state": o.state,
        "order_version": o.version,
        "approved_revision": reply["revision"],
        "board_version": b.version,
        "version": b.version,
    }))))
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    id: &str,
    e: &Value,
    project: &str,
    uid: &str,
    action: &str,
) -> Result<ControlOutcome> {
    if e["input"]["action"] == "version.promote" {
        return Ok(ControlOutcome::plain(json!({
            "promote": {
                "project": project,
                "request": e["input"],
            }
        })));
    }

    if action == "answer_question" {
        let inp = &e["input"];
        let qid = field(inp, "question_id")?.to_owned();
        let answer_text = field(inp, "answer_text")?.to_owned();
        let grant_git_once: Option<(String, Option<String>)> =
            serde_json::from_value(inp["grant_git_once"].clone())
                .map_err(|_| Error::Request("invalid_git_grant".into()))?;
        let grant_git_branch: Option<(String, String)> =
            serde_json::from_value(inp["grant_git_branch"].clone())
                .map_err(|_| Error::Request("invalid_git_grant".into()))?;

        let log_key = format!("chat-{id}-answer-question");
        let log_req = json!({
            "action": "answer_question",
            "expected_instance": uid,
            "question_id": qid,
            "answer_digest": sha256_hex(&answer_text),
        });
        if let Some(prior) = replay(tx, project, "0", &log_key, &log_req)? {
            return Ok(ControlOutcome::plain(prior));
        }

        let mut out = Store::answer_question_tx(
            tx,
            project.to_owned(),
            qid.clone(),
            answer_text,
            grant_git_once,
            grant_git_branch,
        )?;
        let p = Store::query_project(tx, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let b = Board::load(tx, &p)?;
        let step_body = json!({
            "kind": "order",
            "action": "answer_question",
            "project": project,
            "instance": uid,
            "question_id": qid,
            "delivered_to": out.value["delivered_to"],
            "submission_id": out.value["submission_id"],
            "git_grant": out.value["git_grant"],
            "board_version": b.version,
        });
        register(tx, id, "order", &step_body)?;
        let res_val = json!({
            "kind": "order",
            "action": "answer_question",
            "project": project,
            "question_id": qid,
            "status": "answered",
            "delivered_to": out.value["delivered_to"],
            "submission_id": out.value["submission_id"],
            "git_grant": out.value["git_grant"],
            "board_version": b.version,
            "version": b.version,
        });
        log(tx, project, "0", &log_key, &log_req, &res_val)?;
        out.value = res_val;
        return Ok(out);
    }

    let mut input = e["input"].clone();
    input["version"] = e["target"]["version"].clone();
    input["expected_instance"] = json!(uid);
    input["request_id"] = json!(format!("chat-{id}-order-{action}"));

    let mut out = Store::work_tx(tx, project, "0", &input, None)?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(tx, &p)?;

    let order_id = if action == "create" {
        field(&out.value, "id")?.to_owned()
    } else {
        field(&e["work_order"], "id")?.to_owned()
    };
    let oidx = b.index(&order_id)?;
    let o = &b.orders[oidx];

    let mut step_body = json!({
        "kind": "order",
        "action": action,
        "project": project,
        "instance": uid,
        "id": order_id,
        "order_id": order_id,
        "order_kind": if o.parent.is_some() { "subtask" } else { "goal" },
        "before_state": e["work_order"]["state"],
        "state": o.state,
        "hold": o.hold,
        "approval": o.approval,
        "owner": o.owner,
        "queue_position": oidx + 1,
        "order_version": o.version,
        "board_version": b.version,
    });
    if action == "create" {
        step_body["write_paths"] = json!(o.write_paths);
    }
    if matches!(action, "hold" | "release") {
        step_body["in_flight"] = e["impact"]["in_flight"].clone();
        step_body["keeps_running_attempts"] = json!(true);
        step_body["project_stopped"] = json!(b.dispatch.paused());
    }
    register(tx, id, "order", &step_body)?;

    out.value = json!({
        "kind": "order",
        "action": action,
        "project": project,
        "order_id": order_id,
        "order_kind": if o.parent.is_some() { "subtask" } else { "goal" },
        "before_state": e["work_order"]["state"],
        "state": o.state,
        "hold": o.hold,
        "approval": o.approval,
        "owner": o.owner,
        "queue_position": oidx + 1,
        "order_version": o.version,
        "board_version": b.version,
        "version": b.version,
    });
    if action == "create" {
        out.value["write_paths"] = step_body["write_paths"].clone();
    }
    if matches!(action, "hold" | "release") {
        for key in ["in_flight", "keeps_running_attempts", "project_stopped"] {
            out.value[key] = step_body[key].clone();
        }
    }
    Ok(out)
}
