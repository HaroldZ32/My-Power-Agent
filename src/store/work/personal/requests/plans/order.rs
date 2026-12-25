//! Reviewable single-order operations on a project work board (`chat_order`).
//! Reuses `Store::work_tx` validators, state transitions, notifications and
//! audit receipts. Never mutates work orders before local human approval.
use super::*;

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

fn parse_order_ordinal(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if let Some(ord) = crate::store::work::personal::parse_display_ordinal(trimmed) {
        return Some(ord);
    }
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed).trim();
    digits
        .parse::<usize>()
        .ok()
        .filter(|&n| (1..=64).contains(&n))
}

fn load_recent_observed_orders(
    db: &Connection,
    turn: &Value,
    project: &str,
    instance: &str,
) -> Result<Option<Value>> {
    // 1. Check current turn first.
    if let Some(cur) = db
        .query_row(
            "SELECT body->'observed_orders' FROM personal_turns WHERE request_id=?1",
            [field(turn, "request_id")?],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    {
        if let Some(entry) = cur
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|e| e["project"] == project && e["instance"] == instance)
        {
            return Ok(Some(entry.clone()));
        }
    }
    // 2. Fall back to the most recent completed turn in the same session for this identity.
    let identity = field(&turn["to"], "identity")?;
    let session = field(turn, "session")?;
    let current_seq = turn["seq"].as_i64().unwrap_or(i64::MAX);
    let mut stmt = db.prepare(
        "SELECT body FROM personal_turns
         WHERE identity=?1 AND seq<?2 AND status='done'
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

fn clarify_open_orders(board: &Board, indices: &[usize], question: &str) -> Result<Preview> {
    let choices: Vec<String> = indices
        .iter()
        .map(|&idx| format_order_choice(board, idx))
        .collect();
    clarify(question, choices)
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

    // 1. Exact order ID match.
    if let Some(exact) = board.orders.iter().position(|o| o.id == sel) {
        return Ok(Ok(exact));
    }

    // Also accept choice-label suffix ("... · <order_id>") returned by clarification cards.
    if let Some(tail_id) = sel.rsplit(" · ").next().map(str::trim) {
        if tail_id != sel {
            if let Some(exact) = board.orders.iter().position(|o| o.id == tail_id) {
                return Ok(Ok(exact));
            }
        }
    }

    // 2. Displayed 1-based ordinal ("2", "#2", "第二张", "second") against the last verified
    // single-page order projection for (project, uid). Never guess after paging or filter switch.
    if let Some(ord) = parse_order_ordinal(sel) {
        if let Some(obs) = load_recent_observed_orders(call.db, call.turn, project, uid)? {
            if obs["ordinal_ambiguous"] == true {
                return match open_indices.as_slice() {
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
        // No order list has been shown to the user yet in this session: do not guess an unseen ordinal.
        return match open_indices.as_slice() {
            [] => Ok(Err(Preview::Unavailable("no_open_orders"))),
            many => Ok(Err(clarify_open_orders(
                board,
                many,
                "Order list has not been shown yet; please confirm the exact work order · 尚未展示工单列表，请确认要取消的具体工单",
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
                    "Multiple open work orders match; which one to cancel? · 多张未结工单匹配，请选择要取消的工单",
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

pub(super) fn preview(call: &Call<'_>, _env: &Value) -> Result<Preview> {
    let a = call.args;
    let db = call.db;
    let op = field(a, "action")?;
    if op != "cancel" {
        return invalid("invalid_order_action");
    }
    models::check_fields(a, &["action", "project", "order", "note"])?;
    let note = match a.get("note").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v
                .as_str()
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty() && s.chars().count() <= 500 && !s.chars().any(people::unsafe_char)
                })
                .ok_or_else(|| Error::Request("invalid_order_note".into()))?;
            Some(s.to_owned())
        }
        None => None,
    };

    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        return clarify(
            "Which project? · 请选择项目",
            refs.iter()
                .map(|r| field(r, "project").map(str::to_owned))
                .collect::<Result<_>>()?,
        );
    }
    let Some(mut target) = refs.pop() else {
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
    let active_goal_grant = grants::Gate::load(db, &project, &b)?
        .summary()
        .filter(|g| g["goal"].as_str() == Some(o.id.as_str()));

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
            "active_goal_grant": active_goal_grant,
        },
        "input": input,
    });
    if let Some(n) = note {
        effect["note"] = json!(n);
    }
    Ok(Preview::Plan(effect))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    let e = &r["effect"];
    let target = &e["target"];
    let project = field(target, "project")?;
    let uid = field(target, "instance")?;
    lookup::project_ref(tx, project, uid)?;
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

    let step = json!({
        "kind": "order",
        "action": "cancel",
        "project": project,
        "instance": uid,
        "id": order_id,
        "order_kind": e["work_order"]["kind"],
        "before_state": e["work_order"]["state"],
        "before_order_version": e["work_order"]["version"],
        "state": o.state,
        "order_version": o.version,
        "board_version": b.version,
    });
    register(tx, id, "order", &step)?;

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
