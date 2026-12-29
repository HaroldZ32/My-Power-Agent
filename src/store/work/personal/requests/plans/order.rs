//! Reviewable single-order, bounded batch queue-clear, order lifecycle, and
//! scheduling/adjudication operations on a project work board (`chat_order`).
//! Reuses `Store::work_tx` validators, state transitions, notifications and
//! audit receipts. Never mutates work orders before local human approval.
use super::*;
mod controls;
mod scheduling;
pub(in crate::store::work::personal) use controls::promoted;

pub(super) const MAX_CLEAR_BATCH_SIZE: usize = 64;
const PREVIEW_IMPACT_CAP: usize = 16;
const DRIFT_DIFF_CAP: usize = 24;

pub(in crate::store::work::personal) fn order_cancel_blocker(
    p: &ProjectRecord,
    board: &Board,
    order: &Order,
    has_live_run_row: bool,
) -> Option<&'static str> {
    if p.status != "active" {
        return Some("project_not_active");
    }
    if order.state == "CANCELLED" {
        return Some("order_already_cancelled");
    }
    if order.state == "ACCEPTED" {
        return Some("order_already_accepted");
    }
    if order.run.is_some() || has_live_run_row {
        return Some("active_work_run");
    }
    let has_open_children = board.orders.iter().any(|c| {
        c.parent.as_deref() == Some(order.id.as_str())
            && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
    });
    if has_open_children {
        return Some("unfinished_children");
    }
    None
}

pub(super) fn parse_order_ordinal(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if let Some(ord) = crate::store::work::personal::parse_display_ordinal(trimmed) {
        return Some(ord);
    }
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed).trim();
    digits
        .parse::<usize>()
        .ok()
        .filter(|&n| (1..=MAX_CLEAR_BATCH_SIZE).contains(&n))
}

fn superseded_clear_queue_observed(
    db: &Connection,
    turn: &Value,
    project: &str,
    instance: &str,
) -> Result<Option<Value>> {
    if !turn["continuation"]["change"].is_string() {
        return Ok(None);
    }
    let Some(raw) = db
        .query_row(
            "SELECT body FROM chat_requests
             WHERE turn=?1 AND kind='plan' AND state='superseded'
             ORDER BY seq DESC LIMIT 1",
            [field(turn, "request_id")?],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let details = stored_json(raw)?;
    let eff = &details["effect"];
    if eff["kind"] != "order"
        || eff["action"] != "clear_queue"
        || eff["target"]["project"] != project
        || eff["target"]["instance"] != instance
    {
        return Ok(None);
    }
    let cands = entries(&eff["candidates"]);
    if cands.is_empty() {
        return Ok(None);
    }
    let items: Vec<Value> = cands
        .iter()
        .enumerate()
        .map(|(i, c)| {
            json!({
                "ordinal": i + 1,
                "order_id": c["id"],
            })
        })
        .collect();
    Ok(Some(json!({
        "project": project,
        "instance": instance,
        "ordinal_ambiguous": false,
        "items": items,
    })))
}

pub(super) fn load_recent_observed_orders(
    db: &Connection,
    turn: &Value,
    project: &str,
    instance: &str,
) -> Result<Option<Value>> {
    // 1. Check current turn's `observed_orders` first; honor `ordinal_ambiguous == true` unconditionally.
    let cur_entry = db
        .query_row(
            "SELECT body->'observed_orders' FROM personal_turns WHERE request_id=?1",
            [field(turn, "request_id")?],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|cur| {
            cur.as_array()
                .into_iter()
                .flatten()
                .rev()
                .find(|e| e["project"] == project && e["instance"] == instance)
                .cloned()
        });
    if cur_entry
        .as_ref()
        .is_some_and(|e| e["ordinal_ambiguous"] == true)
    {
        return Ok(cur_entry);
    }
    // 2. If the user is revising a superseded `clear_queue` plan card in this turn,
    // resolve ordinals against the candidate order just presented on that card.
    if let Some(from_plan) = superseded_clear_queue_observed(db, turn, project, instance)? {
        return Ok(Some(from_plan));
    }
    if cur_entry.is_some() {
        return Ok(cur_entry);
    }
    // 3. Fall back to the most recent completed turn in the same session for this identity.
    let identity = field(&turn["to"], "identity")?;
    let session = field(turn, "session")?;
    let current_seq = turn["seq"].as_i64().unwrap_or(i64::MAX);
    let mut stmt = db.prepare(
        "SELECT body FROM personal_turns
         WHERE identity=?1 AND seq<?2 AND status='done' AND body->>'result_event' IS NULL
         ORDER BY seq DESC LIMIT 6",
    )?;
    let mut rows = stmt.query(params![identity, current_seq])?;
    while let Some(r) = rows.next()? {
        let body = stored_json(r.get(0)?)?;
        if body["session"] != session
            || body["model"]["fingerprint"] != turn["model"]["fingerprint"]
        {
            break;
        }
        if let Some(entry) = body["observed_orders"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|e| e["project"] == project && e["instance"] == instance)
        {
            return Ok(Some(entry.clone()));
        }
    }
    Ok(None)
}

fn format_order_choice(board: &Board, idx: usize) -> String {
    let o = &board.orders[idx];
    let tag = if o.parent.is_some() {
        "[子单]"
    } else {
        "[目标]"
    };
    let title: String = o
        .outcome
        .chars()
        .filter(|c| !c.is_control())
        .take(72)
        .collect();
    format!("#{} {tag} {title} · {} · {}", idx + 1, o.state, o.id)
}

fn pause_candidates(turn: &Value, project: &str, b: &Board) -> Vec<usize> {
    let Some(subject) = intent::scoped::pause_target(turn, project) else {
        return vec![];
    };
    let title = people::fold(&subject);
    b.orders
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                && (intent::contains_target_token(&subject, &o.id)
                    || people::fold(&o.outcome).contains(&title))
        })
        .map(|(i, _)| i)
        .collect()
}

fn clarify_open_orders(board: &Board, indices: &[usize], question: &str) -> Result<Preview> {
    let choices: Vec<String> = indices
        .iter()
        .map(|&idx| format_order_choice(board, idx))
        .collect();
    clarify(question, choices)
}

// The server appends the canonical order ID after the title. A model
// cannot use a clarification for a different order in the same project.
pub(super) fn matches_hold_scope(request: &Value, args: &Value) -> bool {
    let Some(index) = super::scope_answer_index(request, "chat_order", "hold", args) else {
        return false;
    };
    let Some(label) = request["choices"][index].as_str() else {
        return false;
    };
    label.rsplit_once(" · ").is_some_and(|(_, id)| {
        id.starts_with("WO-") && (args["order"] == id || args["order"] == label)
    })
}

fn resolve_selector(
    call: &Call<'_>,
    project: &str,
    uid: &str,
    board: &Board,
    open_indices: &[usize],
    sel: &str,
) -> PlanCheck<usize> {
    // 1. Exact order ID match.
    if let Some(exact) = board.orders.iter().position(|o| o.id == sel) {
        return Ok(Ok(exact));
    }

    // A free-form title can end in another order's ID. Only accept the
    // complete current clarification label as an explicit selection.
    if let Some((_, id)) = sel.rsplit_once(" · ") {
        if let Some(index) = board.orders.iter().position(|o| o.id == id) {
            if format_order_choice(board, index) == sel {
                return Ok(Ok(index));
            }
        }
    }

    // 2. Displayed 1-based ordinal ("2", "#2", "第二张", "second") against the last verified
    // single-page order projection or superseded clear_queue card for (project, uid).
    // Never guess after paging or filter switch.
    if let Some(ord) = parse_order_ordinal(sel) {
        if let Some(obs) = load_recent_observed_orders(call.db, call.turn, project, uid)? {
            if obs["ordinal_ambiguous"] == true {
                return match open_indices {
                    [] => Ok(Err(Preview::Unavailable("no_open_orders"))),
                    many => Ok(Err(clarify_open_orders(
                        board,
                        many,
                        "Order list was paged or re-filtered; please confirm the exact work order · 列表曾翻页或切换筛选，请确认具体工单",
                    )?)),
                };
            }
            let items = entries(&obs["items"]);
            let Some(item) = items
                .iter()
                .find(|row| row["ordinal"].as_u64() == Some(ord as u64))
            else {
                return Ok(Err(Preview::Unavailable("order_ordinal_out_of_range")));
            };
            let Some(oid) = item["order_id"].as_str() else {
                return Ok(Err(Preview::Unavailable("no_matching_order")));
            };
            if let Ok(live_idx) = board.index(oid) {
                return Ok(Ok(live_idx));
            }
            return Ok(Err(Preview::Unavailable("no_matching_order")));
        }
        return match open_indices {
            [] => Ok(Err(Preview::Unavailable("no_open_orders"))),
            many => Ok(Err(clarify_open_orders(
                board,
                many,
                "Order list has not been shown yet; please confirm the exact work order · 尚未展示工单列表，请确认要办理的具体工单",
            )?)),
        };
    }

    // 3. Folded title / outcome substring match (prefer open orders before closed orders).
    let folded = people::fold(sel);
    if !folded.is_empty() {
        let matching_open: Vec<usize> = open_indices
            .iter()
            .copied()
            .filter(|&i| people::fold(&board.orders[i].outcome).contains(&folded))
            .collect();
        match matching_open.as_slice() {
            [only] => return Ok(Ok(*only)),
            many if many.len() > 1 => {
                return Ok(Err(clarify_open_orders(
                    board,
                    many,
                    "Multiple open work orders match; please choose one · 多张未结工单匹配，请选择要办理的工单",
                )?));
            }
            _ => {}
        }
        let matching_closed: Vec<usize> = board
            .orders
            .iter()
            .enumerate()
            .filter_map(|(i, o)| {
                (matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                    && people::fold(&o.outcome).contains(&folded))
                .then_some(i)
            })
            .collect();
        if let [closed_only] = matching_closed.as_slice() {
            return Ok(Ok(*closed_only));
        }
    }

    Ok(Err(Preview::Unavailable("no_matching_order")))
}

fn select_order(call: &Call<'_>, project: &str, uid: &str, board: &Board) -> PlanCheck<usize> {
    let raw_sel = call
        .args
        .get("order")
        .filter(|v| !v.is_null())
        .map(|_| field(call.args, "order"))
        .transpose()?
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let open_indices: Vec<usize> = board
        .orders
        .iter()
        .enumerate()
        .filter_map(|(i, o)| (!matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).then_some(i))
        .collect();

    let Some(sel) = raw_sel else {
        return match open_indices.as_slice() {
            [] => Ok(Err(Preview::Unavailable("no_open_orders"))),
            [only] => Ok(Ok(*only)),
            many => Ok(Err(clarify_open_orders(
                board,
                many,
                "Which work order to cancel? · 请选择要取消的工单",
            )?)),
        };
    };

    resolve_selector(call, project, uid, board, &open_indices, sel)
}

fn parse_optional_note(a: &Value) -> Result<Option<String>> {
    match a.get("note").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v
                .as_str()
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty() && s.chars().count() <= 500 && !s.chars().any(people::unsafe_char)
                })
                .ok_or_else(|| Error::Request("invalid_order_note".into()))?;
            Ok(Some(s.to_owned()))
        }
        None => Ok(None),
    }
}

pub(super) fn assignment_target(
    call: &Call<'_>,
    project: &str,
    uid: &str,
    board: &Board,
    p: &ProjectRecord,
) -> PlanCheck<usize> {
    if let Some(fields) = controls::allowed_fields_for(field(call.args, "action")?) {
        models::check_fields(call.args, fields)?;
    }
    let live = load_live_run_orders(call.db, project)?;
    controls::select_assignment_target(call, project, uid, board, p, &live)
}

pub(super) fn child_paths(
    call: &Call<'_>,
    board: &Board,
    parent: &Order,
) -> PlanCheck<Vec<String>> {
    let proposed = runs::grants(call.args, Some(parent))?;
    // A child has no later planning stage. Missing paths mean no writes,
    // even if the parent or the current instruction names writable files.
    if proposed.is_empty() {
        return Ok(Ok(proposed));
    }
    Ok(match turn_paths(call.turn, board, &proposed) {
        Ok(paths) => Ok(paths.unwrap_or(proposed)),
        Err(reason) => Err(Preview::Unavailable(reason)),
    })
}

fn load_live_run_orders(db: &Connection, project: &str) -> Result<BTreeSet<String>> {
    let mut st = db
        .prepare("SELECT DISTINCT order_id FROM work_runs WHERE project=?1 AND ended_ms IS NULL")?;
    let rows = st.query_map([project], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<BTreeSet<_>>>()?)
}

fn clean_short_title(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

fn populate_target_metadata(
    target: &mut Value,
    b: &Board,
    profiles: &BTreeMap<String, (String, String)>,
) {
    target["version"] = json!(b.version);
    target["automatic"] = json!(b.automatic);
    target["managed"] = json!(b.enabled);
    target["leader"] = json!(b.leader);
    if let Some(ref lid) = b.leader {
        target["name"] = profiles
            .get(lid)
            .map(|(n, _)| Value::String(n.clone()))
            .unwrap_or(Value::Null);
    }
}

fn extract_planned_orders(effect: &Value) -> Vec<(String, u64, String)> {
    if effect["kind"] != "order" {
        return Vec::new();
    }
    match effect["action"].as_str() {
        Some("clear_queue") => entries(&effect["candidates"])
            .iter()
            .filter_map(|c| {
                Some((
                    c["id"].as_str()?.to_owned(),
                    c["version"].as_u64()?,
                    c["outcome"].as_str().unwrap_or_default().to_owned(),
                ))
            })
            .collect(),
        _ if effect["work_order"]["id"].is_string() => {
            let wo = &effect["work_order"];
            match (wo["id"].as_str(), wo["version"].as_u64()) {
                (Some(id), Some(ver)) => vec![(
                    id.to_owned(),
                    ver,
                    wo["outcome"]
                        .as_str()
                        .map(|s| clean_short_title(s, 64))
                        .unwrap_or_default(),
                )],
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

pub(super) fn compute_drift_diff(prev_effect: &Value, next_effect: &Value) -> Value {
    let prev_list = extract_planned_orders(prev_effect);
    let next_list = extract_planned_orders(next_effect);
    let prev_map: BTreeMap<&str, (u64, &str)> = prev_list
        .iter()
        .map(|(id, v, t)| (id.as_str(), (*v, t.as_str())))
        .collect();
    let next_map: BTreeMap<&str, (u64, &str)> = next_list
        .iter()
        .map(|(id, v, t)| (id.as_str(), (*v, t.as_str())))
        .collect();

    let mut added = Vec::new();
    let mut version_changed = Vec::new();
    for (id, ver, title) in &next_list {
        match prev_map.get(id.as_str()) {
            None => added.push(json!({
                "id": id,
                "version": ver,
                "outcome": title,
            })),
            Some((old_ver, _)) if *old_ver != *ver => version_changed.push(json!({
                "id": id,
                "before_version": old_ver,
                "version": ver,
                "outcome": title,
            })),
            _ => {}
        }
    }
    let mut removed = Vec::new();
    for (id, old_ver, title) in &prev_list {
        if !next_map.contains_key(id.as_str()) {
            removed.push(json!({
                "id": id,
                "before_version": old_ver,
                "outcome": title,
            }));
        }
    }

    let added_total = added.len();
    let removed_total = removed.len();
    let version_changed_total = version_changed.len();
    let has_drift = added_total > 0 || removed_total > 0 || version_changed_total > 0;
    added.truncate(DRIFT_DIFF_CAP);
    removed.truncate(DRIFT_DIFF_CAP);
    version_changed.truncate(DRIFT_DIFF_CAP);

    json!({
        "has_drift": has_drift,
        "added": added,
        "added_total": added_total,
        "added_truncated": added_total > DRIFT_DIFF_CAP,
        "removed": removed,
        "removed_total": removed_total,
        "removed_truncated": removed_total > DRIFT_DIFF_CAP,
        "version_changed": version_changed,
        "version_changed_total": version_changed_total,
        "version_changed_truncated": version_changed_total > DRIFT_DIFF_CAP,
    })
}

fn preview_single_cancel(
    call: &Call<'_>,
    note: Option<String>,
    mut target: Value,
    project: String,
    uid: String,
    p: ProjectRecord,
    b: Board,
) -> Result<Preview> {
    let db = call.db;
    let idx = match select_order(call, &project, &uid, &b)? {
        Ok(i) => i,
        Err(preview_or_reason) => return Ok(preview_or_reason),
    };
    let o = &b.orders[idx];
    let has_live_run_row: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_runs WHERE project=?1 AND order_id=?2 AND ended_ms IS NULL)",
        params![project, o.id],
        |r| r.get(0),
    )?;
    if let Some(blocker) = order_cancel_blocker(&p, &b, o, has_live_run_row) {
        return Ok(Preview::Unavailable(blocker));
    }

    let profiles = secretary::overview_people(db)?;
    let activity = secretary::Activity::load(db, &project, &b)?;
    let mut blockers = b.blockers_for_status(o, &p.status);
    let (phase, next) = activity.phase(&b, o, &mut blockers);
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

    populate_target_metadata(&mut target, &b, &profiles);

    let parent_order = o.parent.as_deref().and_then(|pid| {
        b.index(pid).ok().map(|pidx| {
            let po = &b.orders[pidx];
            json!({
                "id": po.id,
                "version": po.version,
                "state": po.state,
                "outcome": po.outcome,
            })
        })
    });
    const IMPACT_CAP: usize = 24;
    let all_dependents: Vec<&Order> = b
        .orders
        .iter()
        .filter(|dep| {
            !matches!(dep.state.as_str(), "ACCEPTED" | "CANCELLED")
                && dep.depends_on.iter().any(|d| d == &o.id)
        })
        .collect();
    let dependent_orders_total = all_dependents.len();
    let dependent_orders: Vec<Value> = all_dependents
        .into_iter()
        .take(IMPACT_CAP)
        .map(|dep| {
            json!({
                "id": dep.id,
                "version": dep.version,
                "state": dep.state,
                "owner": dep.owner,
                "outcome": dep.outcome.chars().take(96).collect::<String>(),
            })
        })
        .collect();
    let closed_children_count = b
        .orders
        .iter()
        .filter(|c| c.parent.as_deref() == Some(o.id.as_str()))
        .count();
    let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
    let active_dispatch = b.dispatch.impact(|id| id == root_id);

    let input = json!({"action": "cancel", "id": o.id});
    dry_run(db, || {
        let mut b_check = b.clone();
        b_check.apply(&p, "0", &input)?;
        b_check.after_action(db, &p, "0", &input)?;
        Ok(())
    })?;

    const BLOCKER_CAP: usize = 16;
    let blockers_count = blockers.len();
    let blockers_preview: Vec<String> = blockers.into_iter().take(BLOCKER_CAP).collect();

    let mut effect = json!({
        "kind": "order",
        "action": "cancel",
        "target": target,
        "work_order": {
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
            "blockers_truncated": blockers_count > BLOCKER_CAP,
            "owner": if owner_verified { Value::String(o.owner.clone()) } else { Value::Null },
            "owner_name": owner_name,
            "outcome": o.outcome,
            "scope": o.scope,
            "acceptance": o.acceptance,
        },
        "impact": {
            "parent_order": parent_order,
            "wakes_parent": o.parent.is_some(),
            "dependent_orders": dependent_orders,
            "dependent_orders_total": dependent_orders_total,
            "dependent_orders_truncated": dependent_orders_total > IMPACT_CAP,
            "closed_children_count": closed_children_count,
            "active_dispatch": active_dispatch,
        },
        "input": input,
    });
    if let Some(n) = note {
        effect["note"] = json!(n);
    }
    Ok(Preview::Plan(effect))
}

fn build_batch_with_parent_closure(b: &Board, eligible_indices: &[usize]) -> (Vec<usize>, usize) {
    if eligible_indices.len() <= MAX_CLEAR_BATCH_SIZE {
        return (eligible_indices.to_vec(), 0);
    }
    let eligible_set: BTreeSet<usize> = eligible_indices.iter().copied().collect();
    // Map each root index in `eligible_indices` to all of its open child indices in `eligible_indices`.
    let mut root_open_children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &idx in eligible_indices {
        let o = &b.orders[idx];
        if o.parent.is_none() {
            let children: Vec<usize> = b
                .orders
                .iter()
                .enumerate()
                .filter_map(|(cidx, c)| {
                    (c.parent.as_deref() == Some(o.id.as_str())
                        && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
                        && eligible_set.contains(&cidx))
                    .then_some(cidx)
                })
                .collect();
            if !children.is_empty() {
                root_open_children.insert(idx, children);
            }
        }
    }

    let mut chosen = BTreeSet::new();
    for &idx in eligible_indices {
        if chosen.len() >= MAX_CLEAR_BATCH_SIZE {
            break;
        }
        if chosen.contains(&idx) {
            continue;
        }
        if let Some(children) = root_open_children.get(&idx) {
            let missing: Vec<usize> = children
                .iter()
                .copied()
                .filter(|c| !chosen.contains(c))
                .collect();
            if chosen.len() + missing.len() < MAX_CLEAR_BATCH_SIZE {
                for c in missing {
                    chosen.insert(c);
                }
                chosen.insert(idx);
            }
            // Otherwise leave this root for the next batch after its children are cleared.
        } else {
            chosen.insert(idx);
        }
    }

    let batch: Vec<usize> = eligible_indices
        .iter()
        .copied()
        .filter(|i| chosen.contains(i))
        .collect();
    let remaining = eligible_indices.len().saturating_sub(batch.len());
    (batch, remaining)
}

pub(super) fn matches_clear_scope(request: &Value, args: &Value) -> bool {
    let Some(index) = super::scope_answer_index(request, "chat_order", "clear_queue", args) else {
        return false;
    };
    if request["input"]["orders"] != args["orders"] {
        return false;
    }
    let Some(flags) = entries(&request["clear_scopes"]).get(index) else {
        return false;
    };
    ["include_held", "include_awaiting_approval"]
        .iter()
        .all(|&key| {
            let actual = &args[key];
            (actual.is_null() && flags[key] == false)
                || (actual.is_boolean() && actual == &flags[key])
        })
}

#[allow(clippy::too_many_arguments)]
fn preview_clear_queue(
    call: &Call<'_>,
    previous: &Value,
    note: Option<String>,
    mut target: Value,
    project: String,
    uid: String,
    p: ProjectRecord,
    b: Board,
) -> Result<Preview> {
    let a = call.args;
    let db = call.db;
    let live_runs = load_live_run_orders(db, &project)?;

    let explicit_orders: Option<Vec<String>> = match a.get("orders").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            let arr = v
                .as_array()
                .ok_or_else(|| Error::Request("invalid_orders_list".into()))?;
            if arr.is_empty() || arr.len() > MAX_CLEAR_BATCH_SIZE {
                return invalid("invalid_orders_list");
            }
            let mut parsed = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty() && s.len() <= 256 && !s.chars().any(people::unsafe_char)
                    })
                    .ok_or_else(|| Error::Request("invalid_orders_list".into()))?;
                parsed.push(s.to_owned());
            }
            Some(parsed)
        }
    };

    let prior_same_project_clear = previous["effect"]["kind"] == "order"
        && previous["effect"]["action"] == "clear_queue"
        && previous["effect"]["target"]["instance"] == uid;

    let mut by_reason: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut skipped_open_preview: Vec<Value> = Vec::new();
    let mut skipped_open_count: usize = 0;
    let mut push_skipped = |idx: usize, o: &Order, reason: &'static str| {
        *by_reason.entry(reason).or_insert(0) += 1;
        if !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
            skipped_open_count += 1;
            if skipped_open_preview.len() < PREVIEW_IMPACT_CAP {
                skipped_open_preview.push(json!({
                    "id": o.id,
                    "queue_position": idx + 1,
                    "kind": if o.parent.is_some() { "subtask" } else { "goal" },
                    "version": o.version,
                    "state": o.state,
                    "reason": reason,
                    "outcome": clean_short_title(&o.outcome, 64),
                }));
            }
        }
    };

    let (scope_mode, include_held, include_awaiting_approval, initial_eligible): (
        &'static str,
        bool,
        bool,
        Vec<usize>,
    ) = if let Some(selectors) = explicit_orders {
        let open_indices: Vec<usize> = b
            .orders
            .iter()
            .enumerate()
            .filter_map(|(i, o)| {
                (!matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).then_some(i)
            })
            .collect();
        let allow_held = a
            .get("include_held")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let allow_approval = a
            .get("include_awaiting_approval")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut chosen_set = BTreeSet::new();
        for sel in &selectors {
            let idx = match resolve_selector(call, &project, &uid, &b, &open_indices, sel)? {
                Ok(i) => i,
                Err(preview_or_reason) => return Ok(preview_or_reason),
            };
            let o = &b.orders[idx];
            if o.state == "CANCELLED" {
                return Ok(Preview::Unavailable("order_already_cancelled"));
            }
            if o.state == "ACCEPTED" {
                return Ok(Preview::Unavailable("order_already_accepted"));
            }
            if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if o.state != "READY" {
                return Ok(Preview::Unavailable("order_not_queued"));
            }
            if o.hold && !allow_held {
                return Ok(Preview::Unavailable("order_on_hold"));
            }
            if o.approval && !allow_approval {
                return Ok(Preview::Unavailable("order_awaiting_approval"));
            }
            chosen_set.insert(idx);
        }
        // Check parent-child closure for explicit selections immediately.
        for &idx in &chosen_set {
            let o = &b.orders[idx];
            if o.parent.is_none() {
                let has_external_open_child = b.orders.iter().enumerate().any(|(cidx, c)| {
                    c.parent.as_deref() == Some(o.id.as_str())
                        && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
                        && !chosen_set.contains(&cidx)
                });
                if has_external_open_child {
                    return Ok(Preview::Unavailable("unfinished_children"));
                }
            }
        }
        for (idx, o) in b.orders.iter().enumerate() {
            if !chosen_set.contains(&idx) {
                let reason = if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
                    "already_closed"
                } else if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                    "active_work_run"
                } else {
                    "not_in_explicit_selection"
                };
                push_skipped(idx, o, reason);
            }
        }
        (
            "explicit_selection",
            allow_held,
            allow_approval,
            chosen_set.into_iter().collect(),
        )
    } else {
        // Full server-computed project queue (`state == "READY"` without active run,
        // regardless of `automatic_off`).
        let mut ready_non_running = 0usize;
        let mut held_ready = 0usize;
        let mut approval_ready = 0usize;
        for o in &b.orders {
            if o.state == "READY" && o.run.is_none() && !live_runs.contains(&o.id) {
                ready_non_running += 1;
                if o.hold {
                    held_ready += 1;
                }
                if o.approval {
                    approval_ready += 1;
                }
            }
        }
        if ready_non_running == 0 {
            return Ok(Preview::Unavailable("queue_empty"));
        }

        let explicit_inc_held = a
            .get("include_held")
            .filter(|v| !v.is_null())
            .map(|_| flag(a, "include_held"))
            .transpose()?;
        let explicit_inc_approval = a
            .get("include_awaiting_approval")
            .filter(|v| !v.is_null())
            .map(|_| flag(a, "include_awaiting_approval"))
            .transpose()?;

        if !prior_same_project_clear {
            let need_held_choice = held_ready > 0 && explicit_inc_held.is_none();
            let need_approval_choice = approval_ready > 0 && explicit_inc_approval.is_none();
            if need_held_choice || need_approval_choice {
                let choices = match (held_ready > 0, approval_ready > 0) {
                    (true, false) => vec![
                        format!(
                            "Standard queued orders only (skip {held_ready} held) · 仅清空普通排队工单（跳过 {held_ready} 张暂挂） · include_held=false"
                        ),
                        format!(
                            "Include held queued orders ({held_ready}) · 一并取消暂挂的排队工单（{held_ready} 张） · include_held=true"
                        ),
                    ],
                    (false, true) => vec![
                        format!(
                            "Standard queued orders only (skip {approval_ready} awaiting release) · 仅清空普通排队工单（跳过 {approval_ready} 张待放行） · include_awaiting_approval=false"
                        ),
                        format!(
                            "Include orders awaiting release ({approval_ready}) · 一并取消待放行的排队工单（{approval_ready} 张） · include_awaiting_approval=true"
                        ),
                    ],
                    _ => vec![
                        format!(
                            "Standard queued orders only (skip {held_ready} held, {approval_ready} awaiting release) · 仅清空普通排队工单（跳过暂挂与待放行） · include_held=false,include_awaiting_approval=false"
                        ),
                        format!(
                            "Include held ({held_ready}), skip awaiting release · 包含暂挂工单，跳过待放行 · include_held=true,include_awaiting_approval=false"
                        ),
                        format!(
                            "Include awaiting release ({approval_ready}), skip held · 包含待放行工单，跳过暂挂 · include_held=false,include_awaiting_approval=true"
                        ),
                        format!(
                            "Include all queued orders ({held_ready} held + {approval_ready} awaiting release) · 包含全部排队工单（含暂挂与待放行） · include_held=true,include_awaiting_approval=true"
                        ),
                    ],
                };
                let mut question = super::super::build_paged_question(
                    "Queued orders include held or awaiting-release items; choose clearing scope · 排队工单含暂挂或待放行项，请选择清理范围",
                    choices,
                    None, 0, true,
                )?;
                // Same order as the single-choice labels above. Persist the
                // scope independently from the translated presentation.
                question["clear_scopes"] = Value::Array(
                    [(false, false), (true, false), (false, true), (true, true)]
                        .into_iter()
                        .filter(|(h, a)| (!h || held_ready > 0) && (!a || approval_ready > 0))
                        .map(|(h, a)| json!({"include_held":h, "include_awaiting_approval":a}))
                        .collect(),
                );
                return Ok(Preview::Clarify(question));
            }
        }

        let inc_held = explicit_inc_held.unwrap_or_else(|| {
            if prior_same_project_clear {
                previous["effect"]["scope"]["include_held"]
                    .as_bool()
                    .unwrap_or(false)
            } else {
                false
            }
        });
        let inc_approval = explicit_inc_approval.unwrap_or_else(|| {
            if prior_same_project_clear {
                previous["effect"]["scope"]["include_awaiting_approval"]
                    .as_bool()
                    .unwrap_or(false)
            } else {
                false
            }
        });

        let mut elig = Vec::new();
        for (idx, o) in b.orders.iter().enumerate() {
            if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
                push_skipped(idx, o, "already_closed");
            } else if o.run.is_some() || live_runs.contains(&o.id) || o.state == "RUNNING" {
                push_skipped(idx, o, "active_work_run");
            } else if o.state == "WAITING" {
                push_skipped(idx, o, "waiting_reply");
            } else if o.state == "SUBMITTED" {
                push_skipped(idx, o, "awaiting_review");
            } else if o.state == "FAILED" {
                push_skipped(idx, o, "failed_not_queued");
            } else if o.state == "DRAFT" {
                push_skipped(idx, o, "draft_not_queued");
            } else if o.state == "READY" {
                if o.hold && !inc_held {
                    push_skipped(idx, o, "held_excluded_from_scope");
                } else if o.approval && !inc_approval {
                    push_skipped(idx, o, "awaiting_approval_excluded_from_scope");
                } else {
                    elig.push(idx);
                }
            } else {
                push_skipped(idx, o, "not_queued");
            }
        }

        // Enforce parent-child closure across the full eligible set: any root order
        // that has an open child NOT in `elig` cannot be cancelled while that child remains open.
        let elig_ids: BTreeSet<&str> = elig.iter().map(|&i| b.orders[i].id.as_str()).collect();
        let mut closed_elig = Vec::with_capacity(elig.len());
        for idx in elig {
            let o = &b.orders[idx];
            if o.parent.is_none() {
                let has_non_target_open_child = b.orders.iter().any(|c| {
                    c.parent.as_deref() == Some(o.id.as_str())
                        && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
                        && !elig_ids.contains(c.id.as_str())
                });
                if has_non_target_open_child {
                    push_skipped(idx, o, "unfinished_non_target_children");
                    continue;
                }
            }
            closed_elig.push(idx);
        }

        ("project_queue", inc_held, inc_approval, closed_elig)
    };

    if initial_eligible.is_empty() {
        return Ok(Preview::Unavailable("no_eligible_queued_orders"));
    }

    let eligible_total = initial_eligible.len();
    let (batch_indices, unexecuted_next_batch_count) =
        build_batch_with_parent_closure(&b, &initial_eligible);
    if batch_indices.is_empty() {
        return Ok(Preview::Unavailable("no_eligible_queued_orders"));
    }

    let profiles = secretary::overview_people(db)?;
    populate_target_metadata(&mut target, &b, &profiles);

    let batch_id_set: BTreeSet<&str> = batch_indices
        .iter()
        .map(|&i| b.orders[i].id.as_str())
        .collect();

    let mut candidates = Vec::with_capacity(batch_indices.len());
    let mut input_orders = Vec::with_capacity(batch_indices.len());
    let mut candidates_with_deps_count = 0usize;
    let mut woken_parent_ids = BTreeSet::new();
    for &idx in &batch_indices {
        let o = &b.orders[idx];
        let owner_verified = profiles
            .get(&o.owner)
            .is_some_and(|(_, ident)| b.owner_verified(o, ident));
        let owner_name = if owner_verified {
            profiles
                .get(&o.owner)
                .map(|(n, _)| Value::String(clean_short_title(n, 32)))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        if !o.depends_on.is_empty() {
            candidates_with_deps_count += 1;
        }
        if let Some(ref pid) = o.parent {
            if !batch_id_set.contains(pid.as_str()) {
                woken_parent_ids.insert(pid.clone());
            }
        }
        candidates.push(json!({
            "id": o.id,
            "version": o.version,
            "queue_position": idx + 1,
            "kind": if o.parent.is_some() { "subtask" } else { "goal" },
            "parent": o.parent,
            "state": o.state,
            "owner": if owner_verified { Value::String(o.owner.clone()) } else { Value::Null },
            "owner_name": owner_name,
            "outcome": clean_short_title(&o.outcome, 64),
            "hold": o.hold,
            "approval": o.approval,
            "depends_on_count": o.depends_on.len(),
        }));
        input_orders.push(json!({
            "id": o.id,
            "version": o.version,
        }));
    }

    let woken_parents_all: Vec<Value> = woken_parent_ids
        .iter()
        .filter_map(|pid| {
            b.index(pid).ok().map(|pidx| {
                let po = &b.orders[pidx];
                json!({
                    "id": po.id,
                    "version": po.version,
                    "state": po.state,
                    "outcome": clean_short_title(&po.outcome, 64),
                })
            })
        })
        .collect();
    let woken_parents_total = woken_parents_all.len();
    let woken_parents_preview: Vec<Value> = woken_parents_all
        .into_iter()
        .take(PREVIEW_IMPACT_CAP)
        .collect();

    let external_dependents_all: Vec<&Order> = b
        .orders
        .iter()
        .filter(|dep| {
            !matches!(dep.state.as_str(), "ACCEPTED" | "CANCELLED")
                && !batch_id_set.contains(dep.id.as_str())
                && dep
                    .depends_on
                    .iter()
                    .any(|d| batch_id_set.contains(d.as_str()))
        })
        .collect();
    let dependent_orders_total = external_dependents_all.len();
    let dependent_orders_preview: Vec<Value> = external_dependents_all
        .into_iter()
        .take(PREVIEW_IMPACT_CAP)
        .map(|dep| {
            json!({
                "id": dep.id,
                "version": dep.version,
                "state": dep.state,
                "owner": dep.owner,
                "outcome": clean_short_title(&dep.outcome, 64),
            })
        })
        .collect();

    let active_dispatch = b
        .dispatch
        .impact(|id| batch_id_set.contains(id) || woken_parent_ids.contains(id));
    let wakes_dispatched_parent = b
        .dispatch
        .impact(|id| woken_parent_ids.contains(id))
        .is_some();

    let skipped_total: usize = by_reason.values().sum();
    let input = json!({
        "action": "cancel.batch",
        "orders": input_orders,
    });

    dry_run(db, || {
        let mut b_check = b.clone();
        let mut check_req = input.clone();
        check_req["version"] = json!(b.version);
        check_req["expected_instance"] = json!(uid);
        check_req["request_id"] = json!("preview-clear-queue");
        b_check.cancel_batch(db, &p, "0", &check_req)?;
        Ok(())
    })?;

    let mut effect = json!({
        "kind": "order",
        "action": "clear_queue",
        "target": target,
        "scope": {
            "mode": scope_mode,
            "include_held": include_held,
            "include_awaiting_approval": include_awaiting_approval,
            "board_total": b.orders.len(),
            "eligible_total": eligible_total,
            "planned_count": candidates.len(),
            "max_batch_size": MAX_CLEAR_BATCH_SIZE,
            "batch_truncated": unexecuted_next_batch_count > 0,
            "unexecuted_next_batch_count": unexecuted_next_batch_count,
            "skipped_total": skipped_total,
        },
        "candidates": candidates,
        "skipped": {
            "total": skipped_total,
            "open_count": skipped_open_count,
            "by_reason": by_reason,
            "preview": skipped_open_preview,
            "preview_truncated": skipped_open_count > PREVIEW_IMPACT_CAP,
        },
        "impact": {
            "wakes_parent": woken_parents_total > 0,
            "wakes_dispatched_parent": wakes_dispatched_parent,
            "woken_parents": woken_parents_preview,
            "woken_parents_total": woken_parents_total,
            "woken_parents_truncated": woken_parents_total > PREVIEW_IMPACT_CAP,
            "dependent_orders": dependent_orders_preview,
            "dependent_orders_total": dependent_orders_total,
            "dependent_orders_truncated": dependent_orders_total > PREVIEW_IMPACT_CAP,
            "candidates_with_dependencies_count": candidates_with_deps_count,
            "active_dispatch": active_dispatch,
            "preserves_history": true,
            "preserves_dispatch": true,
        },
        "input": input,
    });
    if let Some(n) = note {
        effect["note"] = json!(n);
    }
    Ok(Preview::Plan(effect))
}

pub(super) fn preview(call: &Call<'_>, _env: &Value, previous: &Value) -> Result<Preview> {
    let a = call.args;
    let db = call.db;
    let op = field(a, "action")?;
    if let Some(allowed) =
        controls::allowed_fields_for(op).or_else(|| scheduling::allowed_fields_for(op))
    {
        models::check_fields(a, allowed)?;
    } else {
        match op {
            "cancel" => models::check_fields(a, &["action", "project", "order", "note"])?,
            "clear_queue" => models::check_fields(
                a,
                &[
                    "action",
                    "project",
                    "orders",
                    "include_held",
                    "include_awaiting_approval",
                    "note",
                ],
            )?,
            _ => return invalid("invalid_order_action"),
        }
    }
    let note = parse_optional_note(a)?;

    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        return clarify(
            "Which project? · 请选择项目",
            refs.iter()
                .map(|r| field(r, "project").map(str::to_owned))
                .collect::<Result<_>>()?,
        );
    }
    let Some(target) = refs.pop() else {
        return Ok(Preview::Unavailable("project_not_found"));
    };
    let project = field(&target, "project")?.to_owned();
    let uid = field(&target, "instance")?.to_owned();
    let p = Store::query_project(db, &project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    if p.status != "active" || migration_pending(db, &project)? {
        return Ok(Preview::Unavailable("inactive_project"));
    }
    let b = Board::load(db, &p)?;

    match op {
        "hold" if intent::scoped::declines_pause(call.turn) => {
            Ok(Preview::Unavailable("hold_declined"))
        }
        "automatic" | "release" if !pause_candidates(call.turn, &project, &b).is_empty() => {
            Ok(Preview::Unavailable("order_hold_requested"))
        }
        "cancel" => preview_single_cancel(call, note, target, project, uid, p, b),
        "clear_queue" => preview_clear_queue(call, previous, note, target, project, uid, p, b),
        _ if controls::allowed_fields_for(op).is_some() => {
            controls::preview(call, op, note, target, project, uid, p, b)
        }
        _ if scheduling::allowed_fields_for(op).is_some() => {
            scheduling::preview(call, op, note, target, project, uid, p, b)
        }
        _ => invalid("invalid_order_action"),
    }
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    if let Some(done_step) = step(tx, id, "order")? {
        return Ok(ControlOutcome::plain(done_step));
    }
    let e = &r["effect"];
    let target = &e["target"];
    let project = field(target, "project")?;
    let uid = field(target, "instance")?;
    lookup::project_ref(tx, project, uid)?;
    let action = field(e, "action")?;

    if controls::allowed_fields_for(action).is_some() {
        return controls::apply(tx, id, e, project, uid, action);
    }
    if scheduling::allowed_fields_for(action).is_some() {
        return scheduling::apply(tx, id, e, project, uid, action);
    }

    if action == "clear_queue" {
        let mut input = e["input"].clone();
        input["version"] = target["version"].clone();
        input["expected_instance"] = json!(uid);
        input["request_id"] = json!(format!("chat-{id}-order-clear-queue"));

        let mut out = Store::work_tx(tx, project, "0", &input, None)?;
        let cancelled = out.value["cancelled"].clone();
        let cancelled_count = entries(&cancelled).len();
        let skipped_count = e["skipped"]["total"].as_u64().unwrap_or(0);
        let unexecuted_count = e["scope"]["unexecuted_next_batch_count"]
            .as_u64()
            .unwrap_or(0);
        let board_version = out.value["version"].as_u64().unwrap_or(0);
        let next_batch_required = e["scope"]["batch_truncated"] == true;

        let step_body = json!({
            "kind": "order",
            "action": "clear_queue",
            "project": project,
            "instance": uid,
            "cancelled": cancelled,
            "cancelled_count": cancelled_count,
            "skipped_count": skipped_count,
            "skipped_by_reason": e["skipped"]["by_reason"],
            "failed_count": 0,
            "unexecuted_count": unexecuted_count,
            "next_batch_required": next_batch_required,
            "before_board_version": target["version"],
            "board_version": board_version,
        });
        register(tx, id, "order", &step_body)?;

        out.value = json!({
            "kind": "order",
            "action": "clear_queue",
            "project": project,
            "status": if next_batch_required { "BATCH_COMPLETED_MORE_REMAIN" } else { "CANCELLED" },
            "cancelled": cancelled,
            "cancelled_count": cancelled_count,
            "skipped_count": skipped_count,
            "skipped_by_reason": e["skipped"]["by_reason"],
            "failed_count": 0,
            "unexecuted_count": unexecuted_count,
            "next_batch_required": next_batch_required,
            "board_version": board_version,
            "version": board_version,
        });
        return Ok(out);
    }

    let order_id = field(&e["work_order"], "id")?;
    let mut input = e["input"].clone();
    input["version"] = target["version"].clone();
    input["expected_instance"] = json!(uid);
    input["request_id"] = json!(format!("chat-{id}-order-cancel"));

    let mut out = Store::work_tx(tx, project, "0", &input, None)?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(tx, &p)?;
    let o = &b.orders[b.index(order_id)?];

    let step_body = json!({
        "kind": "order",
        "action": "cancel",
        "project": project,
        "instance": uid,
        "id": order_id,
        "order_id": order_id,
        "order_kind": e["work_order"]["kind"],
        "before_state": e["work_order"]["state"],
        "before_order_version": e["work_order"]["version"],
        "state": o.state,
        "order_version": o.version,
        "board_version": b.version,
    });
    register(tx, id, "order", &step_body)?;

    out.value = json!({
        "kind": "order",
        "action": "cancel",
        "project": project,
        "order_id": order_id,
        "order_kind": e["work_order"]["kind"],
        "before_state": e["work_order"]["state"],
        "state": o.state,
        "order_version": o.version,
        "board_version": b.version,
        "version": b.version,
    });
    Ok(out)
}

#[cfg(test)]
mod scope_answer_tests {
    use super::*;

    #[test]
    fn only_a_matching_queue_choice_can_resume_a_scoped_review() {
        let question = json!({
            "kind":"question", "tool":"chat_order", "state":"answered",
            "input":{"action":"clear_queue","project":"north"},
            "decision":{"decision":"answer","choices":[2]},
            "clear_scopes":[
                {"include_held":false,"include_awaiting_approval":false},
                {"include_held":true,"include_awaiting_approval":false}
            ]
        });
        let args = json!({"action":"clear_queue","project":"north","include_held":true});
        assert!(matches_clear_scope(&question, &args));
        for (key, value) in [
            ("project", json!("south")),
            ("orders", json!(["other"])),
            ("include_held", json!(false)),
            ("include_awaiting_approval", json!(true)),
        ] {
            let mut other = args.clone();
            other[key] = value;
            assert!(!matches_clear_scope(&question, &other));
        }
        for decision in [
            json!({"decision":"answer","text":"撤回"}),
            json!({"decision":"answer","choices":[2],"text":"算了"}),
            json!({"decision":"answer","choices":[0]}),
            json!({"decision":"answer","choices":[1,2]}),
            json!({"decision":"edit","choices":[2]}),
        ] {
            let mut other = question.clone();
            other["decision"] = decision;
            assert!(!matches_clear_scope(&other, &args));
        }
        let mut unrelated = question;
        unrelated.as_object_mut().unwrap().remove("clear_scopes");
        assert!(!matches_clear_scope(&unrelated, &args));
    }
}
