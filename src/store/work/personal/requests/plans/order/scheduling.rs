//! M66 C6: Board scheduling, temporary grant controls, scope decisions, and
//! integration retries (`O15`–`O17`, `O19`) on `chat_order`.
use super::*;

pub(super) fn allowed_fields_for(op: &str) -> Option<&'static [&'static str]> {
    Some(match op {
        "enable" => &["action", "project", "note"],
        "priority" => &["action", "project", "priority", "note"],
        "automatic" => &["action", "project", "automatic", "note"],
        "grant_pause" => &[
            "action",
            "project",
            "order",
            "max_calls",
            "minutes",
            "children",
            "meetings",
            "note",
        ],
        "grant_stop" => &["action", "project", "grant_id", "note"],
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
            if !b.enabled {
                return Ok(Preview::Unavailable("requires_enabled_work_queue"));
            }
            let want = a["automatic"]
                .as_bool()
                .ok_or_else(|| Error::Request("invalid_flag".into()))?;
            if b.automatic == want {
                return Ok(Preview::Unavailable(if want {
                    "automatic_already_enabled"
                } else {
                    "automatic_already_disabled"
                }));
            }
            let active_grant = grants::Gate::load(db, &project, &b)?.summary();
            if want && active_grant.is_some() {
                return Ok(Preview::Unavailable("active_goal_grant_stop_first"));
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
                "active_goal_grant": active_grant,
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "grant_pause" => {
            if !b.enabled {
                return Ok(Preview::Unavailable("requires_enabled_work_queue"));
            }
            if !b.automatic {
                return Ok(Preview::Unavailable("automatic_already_disabled"));
            }
            let raw_sel = a
                .get("order")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "order"))
                .transpose()?
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let eligible_roots: Vec<usize> = b
                .orders
                .iter()
                .enumerate()
                .filter_map(|(i, o)| {
                    (o.parent.is_none()
                        && matches!(o.state.as_str(), "DRAFT" | "READY" | "WAITING" | "RUNNING")
                        && o.verifying.is_none())
                    .then_some(i)
                })
                .collect();

            let goal_idx = if let Some(sel) = raw_sel {
                match resolve_selector(call, &project, &uid, &b, &eligible_roots, sel)? {
                    Ok(i) => {
                        if !eligible_roots.contains(&i) {
                            return Ok(Preview::Unavailable("grant_requires_active_root_goal"));
                        }
                        i
                    }
                    Err(pr) => return Ok(pr),
                }
            } else {
                match eligible_roots.as_slice() {
                    [] => return Ok(Preview::Unavailable("no_active_root_goal_for_grant_pause")),
                    [only] => *only,
                    first_many => first_many[0],
                }
            };
            let goal_id = b.orders[goal_idx].id.clone();
            let max_calls = integer(
                a.get("max_calls").or(Some(&json!(12))),
                1,
                1024,
                "invalid_grant_budget",
            )?;
            let minutes = integer(
                a.get("minutes").or(Some(&json!(60))),
                1,
                525600,
                "invalid_grant_deadline",
            )?;
            let deadline_ms = call.turn["created_ms"]
                .as_i64()
                .ok_or_else(|| Error::Request("missing_start_time".into()))?
                + minutes * 60_000;
            let children = a
                .get("children")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "children"))
                .transpose()?
                .unwrap_or("scope");
            let meetings_flag = flag(a, "meetings")?;

            let mut b_copy = b.clone();
            let prev_req = json!({
                "action": "grant.preview",
                "expected_instance": uid,
                "goal": goal_id,
                "max_calls": max_calls,
                "deadline_ms": deadline_ms,
                "children": children,
                "meetings": meetings_flag,
            });
            let view = grants::request(db, &p, &mut b_copy, &prev_req)?.value;
            if view["step"] != "pause" || !view["review_id"].is_string() {
                return Ok(Preview::Unavailable("automatic_already_disabled"));
            }

            let mut input = prev_req;
            input["action"] = json!("grant.pause");
            input["review_id"] = view["review_id"].clone();

            let in_flight_all: Vec<String> = view["in_flight"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let in_flight_count = in_flight_all.len();
            let in_flight_preview: Vec<String> = in_flight_all.into_iter().take(16).collect();

            let mut effect = json!({
                "kind": "order",
                "action": "grant_pause",
                "target": target,
                "goal": goal_id,
                "goal_outcome": clean_short_title(&b.orders[goal_idx].outcome, 72),
                "before_automatic": true,
                "after_automatic": false,
                "in_flight": in_flight_preview,
                "in_flight_count": in_flight_count,
                "in_flight_truncated": in_flight_count > 16,
                "grant_review_id": view["review_id"],
                "input": input,
            });
            if let Some(n) = note {
                effect["note"] = json!(n);
            }
            Ok(Preview::Plan(effect))
        }

        "grant_stop" => {
            if !b.enabled {
                return Ok(Preview::Unavailable("requires_enabled_work_queue"));
            }
            let mut b_copy = b.clone();
            let listed = grants::request(
                db,
                &p,
                &mut b_copy,
                &json!({"action": "grant.list", "expected_instance": uid}),
            )?
            .value;

            let raw_gid = a
                .get("grant_id")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "grant_id"))
                .transpose()?
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let open_gid: Option<String> = db
                .query_row(
                    "SELECT id FROM goal_grants WHERE uid=?1 AND state='active' LIMIT 1",
                    [&uid],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(active_gid) = open_gid else {
                if let Some(want_id) = raw_gid {
                    let exists: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM goal_grants WHERE uid=?1 AND id=?2)",
                        params![uid, want_id],
                        |r| r.get(0),
                    )?;
                    return Ok(Preview::Unavailable(if exists {
                        "inactive_goal_grant"
                    } else {
                        "grant_not_found"
                    }));
                }
                return Ok(Preview::Unavailable("no_active_goal_grant"));
            };

            if let Some(want_id) = raw_gid {
                if want_id != active_gid {
                    let exists: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM goal_grants WHERE uid=?1 AND id=?2)",
                        params![uid, want_id],
                        |r| r.get(0),
                    )?;
                    return Ok(Preview::Unavailable(if exists {
                        "inactive_goal_grant"
                    } else {
                        "grant_not_found"
                    }));
                }
            }

            let listed_one = grants::request(
                db,
                &p,
                &mut b_copy,
                &json!({
                    "action": "grant.list",
                    "expected_instance": uid,
                    "grant_id": active_gid,
                }),
            )?
            .value;
            let full_grant = listed_one["grants"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|g| g["grant_id"].as_str() == Some(active_gid.as_str()))
                .cloned()
                .unwrap_or_else(|| json!({"grant_id": active_gid}));
            let max_c = full_grant["max_calls"].as_u64().unwrap_or(0);
            let rem_c = full_grant["remaining"].as_u64().unwrap_or(0);
            let used_c = max_c.saturating_sub(rem_c);
            let goal_title = full_grant["goal"]
                .as_str()
                .and_then(|gid| b.index(gid).ok())
                .map(|idx| clean_short_title(&b.orders[idx].outcome, 72))
                .unwrap_or_default();

            let in_flight_all: Vec<String> = listed["in_flight"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let in_flight_count = in_flight_all.len();
            let in_flight_preview: Vec<String> = in_flight_all.into_iter().take(16).collect();

            let input = json!({
                "action": "grant.stop",
                "grant_id": active_gid,
                "expected_instance": uid,
            });
            dry_run(db, || {
                let mut b_check = b.clone();
                let mut check_req = input.clone();
                check_req["request_id"] = json!("preview-grant-stop");
                grants::request(db, &p, &mut b_check, &check_req)?;
                Ok(())
            })?;

            let mut effect = json!({
                "kind": "order",
                "action": "grant_stop",
                "target": target,
                "grant": {
                    "grant_id": active_gid,
                    "goal": full_grant["goal"],
                    "goal_title": goal_title,
                    "state": full_grant["state"],
                    "max_calls": max_c,
                    "remaining": rem_c,
                    "used_calls": used_c,
                    "deadline_ms": full_grant["deadline_ms"],
                    "children": full_grant["children"],
                    "meetings": full_grant["meetings"],
                },
                "in_flight": in_flight_preview,
                "in_flight_count": in_flight_count,
                "in_flight_truncated": in_flight_count > 16,
                "revocation_irreversible": true,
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
                        let sel_idx =
                            match resolve_selector(call, &project, &uid, &b, &open_indices, sel)? {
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
                match resolve_selector(call, &project, &uid, &b, &open_indices, sel)? {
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
            let active_goal_grant = grants::Gate::load(db, &project, &b)?
                .summary()
                .filter(|g| g["goal"].as_str() == Some(root_id));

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
                    "active_goal_grant": active_goal_grant,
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

            let int_id = if let Some(iid) = raw_int_id {
                iid.rsplit(" · ")
                    .next()
                    .map(str::trim)
                    .unwrap_or(iid)
                    .to_owned()
            } else if let Some(sel) = raw_order {
                let open_indices: Vec<usize> = b
                    .orders
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| {
                        (!matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")).then_some(i)
                    })
                    .collect();
                let oidx = match resolve_selector(call, &project, &uid, &b, &open_indices, sel)? {
                    Ok(i) => i,
                    Err(pr) => return Ok(pr),
                };
                match b.orders[oidx]
                    .integration
                    .as_ref()
                    .and_then(|g| g["id"].as_str())
                {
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
            let active_goal_grant = grants::Gate::load(db, &project, &b)?
                .summary()
                .filter(|g| g["goal"].as_str() == Some(root_id));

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
                    "active_goal_grant": active_goal_grant,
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
    if !matches!(action, "grant_pause" | "grant_stop") {
        input["version"] = e["target"]["version"].clone();
    }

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
    if e["grant"]["grant_id"].is_string() {
        step_body["grant_id"] = e["grant"]["grant_id"].clone();
        step_body["grant_state"] = out.value["state"].clone();
    } else if action == "grant_pause" {
        step_body["goal"] = out.value["goal"].clone();
        step_body["grant_state"] = out.value["state"].clone();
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
