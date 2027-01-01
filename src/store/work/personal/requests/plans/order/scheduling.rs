//! M66 C6: Board scheduling, scope decisions, and
//! integration retries (`O15`–`O17`, `O19`) on `chat_order`.
use super::*;

pub(super) fn allowed_fields_for(op: &str) -> Option<&'static [&'static str]> {
    Some(match op {
        "enable" => &["action", "project", "note"],
        "priority" => &["action", "project", "priority", "note"],
        "automatic" => &["action", "project", "automatic", "note"],
        "scope_decide" => &[
            "action",
            "project",
            "order",
            "scope_id",
            "approve",
            "extend_goal",
            "note",
        ],
        "integration_retry" => &["action", "project", "integration_id", "order", "note"],
        _ => return None,
    })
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

    match op {
        "enable" => {
            if b.enabled {
                return Ok(Preview::Unavailable("work_queue_already_enabled"));
            }
            if !p.members.is_empty() {
                return Ok(Preview::Unavailable(
                    "requires_idle_project_without_residents",
                ));
            }
            if b.orders
                .iter()
                .any(|o| o.state == "RUNNING" || o.run.is_some())
                || !live_runs.is_empty()
            {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            let input = json!({"action": "enable"});
            dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(())
            })?;
            let mut effect = json!({
                "kind": "order",
                "action": "enable",
                "target": target,
                "before_enabled": false,
                "after_enabled": true,
                "after_automatic": b.automatic,
                "resident_members_count": p.members.len(),
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "priority" => {
            if !b.enabled {
                return Ok(Preview::Unavailable("requires_enabled_work_queue"));
            }
            let next_prio = integer(a.get("priority"), 0, 100, "invalid_priority")?;
            if next_prio == b.priority {
                return Ok(Preview::Unavailable("priority_unchanged"));
            }
            let input = json!({"action": "priority", "priority": next_prio});
            dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(())
            })?;
            let mut effect = json!({
                "kind": "order",
                "action": "priority",
                "target": target,
                "before_priority": b.priority,
                "after_priority": next_prio,
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "automatic" => {
            let want = a["automatic"]
                .as_bool()
                .ok_or_else(|| Error::Request("invalid_flag".into()))?;
            if b.automatic == want && b.dispatch.paused() != want {
                return Ok(Preview::Unavailable(if want {
                    "automatic_already_enabled"
                } else {
                    "automatic_already_disabled"
                }));
            }

            let input = json!({"action": "automatic", "on": want});
            dry_run(db, || {
                let mut b_check = b.clone();
                b_check.apply(&p, "0", &input)?;
                b_check.after_action(db, &p, "0", &input)?;
                Ok(())
            })?;

            let claimable_all: Vec<&Order> = b
                .orders
                .iter()
                .filter(|o| o.state == "READY" && b.blockers(o, &p).is_empty())
                .collect();
            let claimable_total = claimable_all.len();
            let claimable_preview: Vec<Value> = claimable_all
                .into_iter()
                .take(16)
                .map(|o| {
                    json!({
                        "id": o.id,
                        "kind": if o.parent.is_some() { "subtask" } else { "goal" },
                        "owner": o.owner,
                        "outcome": clean_short_title(&o.outcome, 56),
                    })
                })
                .collect();
            let in_flight_count = live_runs.len();

            let mut effect = json!({
                "kind": "order",
                "action": "automatic",
                "target": target,
                "before_automatic": b.automatic,
                "after_automatic": want,
                "claimable_orders": claimable_preview,
                "claimable_orders_total": claimable_total,
                "claimable_orders_truncated": claimable_total > 16,
                "in_flight_runs_count": in_flight_count,
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "scope_decide" => {
            if !b.enabled {
                return Ok(Preview::Unavailable("requires_enabled_work_queue"));
            }
            let approve = a["approve"]
                .as_bool()
                .ok_or_else(|| Error::Request("missing_scope_decision".into()))?;
            let note_str = note.unwrap_or_else(|| {
                if approve {
                    "Approved write scope request".into()
                } else {
                    "Declined write scope request".into()
                }
            });

            let raw_order = a
                .get("order")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "order"))
                .transpose()?
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_sid = a
                .get("scope_id")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "scope_id"))
                .transpose()?
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let pending_scope_indices: Vec<usize> = b
                .orders
                .iter()
                .enumerate()
                .filter_map(|(i, o)| {
                    (o.state == "WAITING"
                        && o.run.is_none()
                        && !live_runs.contains(&o.id)
                        && o.scope_request["status"] == "pending")
                        .then_some(i)
                })
                .collect();

            let idx = if let Some(sid) = raw_sid {
                if let Some(found) = b
                    .orders
                    .iter()
                    .position(|o| o.scope_request["scope_id"].as_str() == Some(sid))
                {
                    if let Some(sel) = raw_order {
                        let open_indices: Vec<usize> = b
                            .orders
                            .iter()
                            .enumerate()
                            .filter_map(|(i, o)| {
                                (!matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).then_some(i)
                            })
                            .collect();
                        let sel_idx = match resolve_selector(&b, &open_indices, sel)? {
                            Ok(i) => i,
                            Err(pr) => return Ok(pr),
                        };
                        if sel_idx != found {
                            return Ok(Preview::Unavailable("stale_scope_request"));
                        }
                    }
                    found
                } else {
                    return Ok(Preview::Unavailable("stale_scope_request"));
                }
            } else if let Some(sel) = raw_order {
                let open_indices: Vec<usize> = b
                    .orders
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| {
                        (!matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).then_some(i)
                    })
                    .collect();
                match resolve_selector(&b, &open_indices, sel)? {
                    Ok(i) => i,
                    Err(pr) => return Ok(pr),
                }
            } else {
                match pending_scope_indices.as_slice() {
                    [] => return Ok(Preview::Unavailable("no_pending_scope_requests")),
                    [only] => *only,
                    many => return clarify_open_orders(
                        &b,
                        many,
                        "Which pending write-scope request to decide? · 请选择要裁决的写入范围申请",
                    ),
                }
            };

            let o = &b.orders[idx];
            if o.state != "WAITING"
                || o.run.is_some()
                || live_runs.contains(&o.id)
                || o.scope_request["status"] != "pending"
                || o.scope_request["version"] != o.version
            {
                return Ok(Preview::Unavailable("stale_scope_request"));
            }
            let live_sid = field(&o.scope_request, "scope_id")?.to_owned();
            if let Some(sid) = raw_sid {
                if sid != live_sid {
                    return Ok(Preview::Unavailable("stale_scope_request"));
                }
            }
            if approve && !scope::current(db, &p, &b, o)? {
                return Ok(Preview::Unavailable("scope_baseline_changed"));
            }

            let needs_goal_ext = o.scope_request["extend_goal"] == true;
            let extend_goal = a
                .get("extend_goal")
                .filter(|v| !v.is_null())
                .map(|_| flag(a, "extend_goal"))
                .transpose()?
                .unwrap_or(approve && needs_goal_ext);

            if approve && needs_goal_ext && !extend_goal {
                return Ok(Preview::Unavailable("scope_requires_goal_approval"));
            }

            let input = json!({
                "action": "scope.decide",
                "id": o.id,
                "scope_id": live_sid,
                "approve": approve,
                "extend_goal": extend_goal,
                "note": note_str,
            });

            dry_run(db, || {
                let mut b_check = b.clone();
                let mut check_req = input.clone();
                check_req["expected_instance"] = json!(uid);
                scope::decide(db, &p, &mut b_check, "0", &check_req)?;
                Ok(())
            })?;

            let root_id = o.parent.as_deref().unwrap_or(o.id.as_str());
            let active_dispatch = b.dispatch.impact(|id| id == root_id);

            Ok(Preview::Plan(json!({
                "kind": "order",
                "action": "scope_decide",
                "target": target,
                "work_order": {
                    "id": o.id,
                    "kind": "subtask",
                    "parent": o.parent,
                    "version": o.version,
                    "state": o.state,
                    "owner": o.owner,
                    "outcome": clean_short_title(&o.outcome, 72),
                },
                "scope_request": {
                    "scope_id": live_sid,
                    "reason": clean_short_title(o.scope_request["reason"].as_str().unwrap_or_default(), 200),
                    "previous_write_paths": o.scope_request["previous"],
                    "requested_write_paths": o.scope_request["write_paths"],
                    "requires_user": o.scope_request["requires_user"],
                    "extend_goal": needs_goal_ext,
                },
                "decision": {
                    "approve": approve,
                    "extend_goal": extend_goal,
                    "note": note_str,
                    "next_state": "READY",
                },
                "impact": {
                    "active_dispatch": active_dispatch,
                },
                "input": input,
            })))
        }

        "integration_retry" => {
            if !b.enabled || p.snapshot_id.is_none() {
                return Ok(Preview::Unavailable("requires_snapshot_work_project"));
            }
            let raw_int_id = a
                .get("integration_id")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "integration_id"))
                .transpose()?
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_order = a
                .get("order")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "order"))
                .transpose()?
                .map(str::trim)
                .filter(|s| !s.is_empty());

            // Resolve the order once, even when a composition was also supplied.
            // A selector can request clarification but only an exact ID binds.
            let selected = if let Some(sel) = raw_order {
                let open_indices: Vec<usize> = b
                    .orders
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| {
                        (!matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).then_some(i)
                    })
                    .collect();
                let oidx = match resolve_selector(&b, &open_indices, sel)? {
                    Ok(i) => i,
                    Err(pr) => return Ok(pr),
                };
                Some(&b.orders[oidx])
            } else {
                None
            };

            let int_id = if let Some(iid) = raw_int_id {
                iid.to_owned()
            } else if let Some(order) = selected {
                match order.integration.as_ref().and_then(|g| g["id"].as_str()) {
                    Some(id_str) => id_str.to_owned(),
                    None => return Ok(Preview::Unavailable("order_has_no_integration")),
                }
            } else {
                let mut st = db.prepare(
                    "SELECT id,plan FROM snapshot_compositions WHERE uid=?1 AND state='failed' ORDER BY created_ms DESC",
                )?;
                let rows: Vec<(String, Value)> = st
                    .query_map([&uid], |r| Ok((r.get(0)?, stored_json(r.get(1)?)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                match rows.as_slice() {
                    [] => return Ok(Preview::Unavailable("no_failed_integrations")),
                    [(only_id, _)] => only_id.clone(),
                    many => {
                        let choices: Vec<String> = many
                            .iter()
                            .map(|(cid, plan)| {
                                let tgt = plan["target"].as_str().unwrap_or_default();
                                let title = b
                                    .index(tgt)
                                    .ok()
                                    .map(|i| clean_short_title(&b.orders[i].outcome, 56))
                                    .unwrap_or_default();
                                format!("{title} ({tgt}) · {cid}")
                            })
                            .collect();
                        return clarify(
                            "Which failed integration composition to retry? · 请选择要重试的失败集成任务",
                            choices,
                        );
                    }
                }
            };

            let Ok(comp_row) = composition::inspect(db, &uid, &int_id) else {
                return Ok(Preview::Unavailable("integration_not_found"));
            };
            if comp_row["state"] != "failed" {
                return Ok(Preview::Unavailable("integration_not_failed"));
            }
            let target_oid = field(&comp_row["plan"], "target")?.to_owned();
            if selected.is_some_and(|o| o.id != target_oid) {
                return Ok(Preview::Unavailable("stale_integration"));
            }
            let Ok(t_idx) = b.index(&target_oid) else {
                return Ok(Preview::Unavailable("stale_integration"));
            };
            let target_o = &b.orders[t_idx];

            let input = json!({
                "action": "integration.retry",
                "id": int_id,
            });
            if dry_run(db, || {
                let mut b_check = b.clone();
                composition::retry(db, &p, &mut b_check, &int_id)?;
                Ok(())
            })
            .is_err()
            {
                return Ok(Preview::Unavailable("stale_integration"));
            }

            let root_id = target_o.parent.as_deref().unwrap_or(target_o.id.as_str());
            let active_dispatch = b.dispatch.impact(|id| id == root_id);

            let mut effect = json!({
                "kind": "order",
                "action": "integration_retry",
                "target": target,
                "work_order": {
                    "id": target_o.id,
                    "kind": if target_o.parent.is_some() { "subtask" } else { "goal" },
                    "version": target_o.version,
                    "state": target_o.state,
                    "outcome": clean_short_title(&target_o.outcome, 72),
                },
                "integration": {
                    "integration_id": int_id,
                    "kind": comp_row["plan"]["kind"],
                    "revision": comp_row["plan"]["revision"],
                    "state": comp_row["state"],
                    "step": comp_row["step"],
                    "output": comp_row["output"],
                    "reason": comp_row["detail"]["reason"],
                    "next_state": "queued",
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

pub(super) fn apply(
    tx: &Transaction<'_>,
    id: &str,
    e: &Value,
    project: &str,
    uid: &str,
    action: &str,
) -> Result<ControlOutcome> {
    let mut input = e["input"].clone();
    input["expected_instance"] = json!(uid);
    input["request_id"] = json!(format!("chat-{id}-order-{action}"));
    input["version"] = e["target"]["version"].clone();

    let mut out = Store::work_tx(tx, project, "0", &input, None)?;
    let p = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(tx, &p)?;

    let mut step_body = json!({
        "kind": "order",
        "action": action,
        "project": project,
        "instance": uid,
        "board_version": b.version,
        "enabled": b.enabled,
        "priority": b.priority,
        "automatic": b.automatic,
    });
    if e["work_order"]["id"].is_string() {
        let oid = field(&e["work_order"], "id")?;
        if let Ok(oidx) = b.index(oid) {
            step_body["order_id"] = json!(oid);
            step_body["state"] = json!(b.orders[oidx].state);
            step_body["order_version"] = json!(b.orders[oidx].version);
        }
    }
    if e["scope_request"]["scope_id"].is_string() {
        step_body["scope_id"] = e["scope_request"]["scope_id"].clone();
        step_body["approved"] = out.value["approved"].clone();
    }
    if e["integration"]["integration_id"].is_string() {
        step_body["integration_id"] = e["integration"]["integration_id"].clone();
        step_body["integration_state"] = out.value["state"].clone();
    }
    register(tx, id, "order", &step_body)?;

    let mut res = step_body;
    res["version"] = json!(b.version);
    out.value = res;
    Ok(out)
}
