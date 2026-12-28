//! The user approves exact targets and a frozen roster. The host proposes
//! content and names, never grants itself authority or schedules execution.
//!
//! M68 E4 (`O36`–`O37`): Covers requirement meeting lifecycle (`open`, `amend`,
//! `decide`, `cancel`) plus recovery, resolution, contribution, and policy
//! maintenance (`retry`, `resume`, `reopen`, `takeover`, `speak`, `policy`),
//! explicitly recording eligible state and next responsible actor while pinning
//! `meeting_revision` and `question` revision so stale proposals never overwrite
//! amended questions.
use super::*;

fn sanitize_short(raw: &str, cap: usize) -> String {
    prompt_text(raw)
        .unwrap_or_else(|_| "[withheld]".into())
        .chars()
        .filter(|c| !c.is_control())
        .take(cap)
        .collect()
}

fn resolve_item(
    items: &[Value],
    selector: Option<&str>,
    title_key: &str,
    prompt_label: &str,
    empty_reason: &'static str,
) -> PlanCheck<Value> {
    let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
        return match items {
            [only] => Ok(Ok(only.clone())),
            [] => Ok(Err(Preview::Unavailable(empty_reason))),
            many => {
                let choices = many
                    .iter()
                    .map(|v| {
                        format!(
                            "{} · {}",
                            sanitize_short(v[title_key].as_str().unwrap_or_default(), 96),
                            v["id"].as_str().unwrap_or_default()
                        )
                    })
                    .collect();
                Ok(Err(clarify(prompt_label, choices)?))
            }
        };
    };

    let bare = raw.trim_start_matches('#');
    if let Some(found) = items
        .iter()
        .find(|v| v["id"].as_str() == Some(raw) || v["id"].as_str() == Some(bare))
    {
        return Ok(Ok(found.clone()));
    }

    let needle = people::fold(raw);
    let exact: Vec<&Value> = items
        .iter()
        .filter(|v| {
            v[title_key]
                .as_str()
                .is_some_and(|t| people::fold(t) == needle)
        })
        .collect();
    match exact.as_slice() {
        [only] => return Ok(Ok((*only).clone())),
        many if many.len() > 1 => {
            let choices = many
                .iter()
                .map(|v| {
                    format!(
                        "{} · {}",
                        sanitize_short(v[title_key].as_str().unwrap_or_default(), 96),
                        v["id"].as_str().unwrap_or_default()
                    )
                })
                .collect();
            return Ok(Err(clarify(prompt_label, choices)?));
        }
        _ => {}
    }

    for tok in raw.split(|c: char| {
        c.is_whitespace() || matches!(c, '·' | '(' | ')' | '[' | ']' | '（' | '）' | ',' | '，')
    }) {
        let t = tok.trim().trim_start_matches('#');
        if !t.is_empty() {
            if let Some(found) = items.iter().find(|v| v["id"].as_str() == Some(t)) {
                return Ok(Ok(found.clone()));
            }
        }
    }

    let matches: Vec<&Value> = items
        .iter()
        .filter(|v| {
            v[title_key]
                .as_str()
                .is_some_and(|t| people::fold(t).contains(&needle))
                || v["id"]
                    .as_str()
                    .is_some_and(|id| people::fold(id).contains(&needle))
        })
        .collect();
    match matches.as_slice() {
        [only] => Ok(Ok((*only).clone())),
        [] => Ok(Err(Preview::Unavailable(empty_reason))),
        many => {
            let choices = many
                .iter()
                .map(|v| {
                    format!(
                        "{} · {}",
                        sanitize_short(v[title_key].as_str().unwrap_or_default(), 96),
                        v["id"].as_str().unwrap_or_default()
                    )
                })
                .collect();
            Ok(Err(clarify(prompt_label, choices)?))
        }
    }
}

fn names(input: &Value, k: &str) -> Result<Vec<String>> {
    serde_json::from_value(input[k].clone())
        .map_err(|_| Error::Request("invalid_meeting_list".into()))
}

fn question(a: &Value, input: &mut Value) -> Result<()> {
    for k in ["question", "impact"] {
        input[k] = json!(field(a, k)?);
    }
    input["options"] = a.get("options").cloned().unwrap_or(json!([]));
    Ok(())
}

fn orders(board: &Board, parent: Option<&str>) -> Vec<Value> {
    board
        .orders
        .iter()
        .filter(|o| {
            o.parent.as_deref() == parent
                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED" | "SUBMITTED")
        })
        .map(|o| json!({"id": o.id, "title": o.outcome}))
        .collect()
}

fn resolve_goal_for_open(
    call: &Call<'_>,
    project: &str,
    uid: &str,
    board: &Board,
    selector: Option<&str>,
) -> PlanCheck<Value> {
    let candidates = orders(board, None);
    if let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(ord) = order::parse_order_ordinal(raw) {
            if let Some(obs) = order::load_recent_observed_orders(call.db, call.turn, project, uid)?
            {
                if obs["ordinal_ambiguous"] == true {
                    if candidates.is_empty() {
                        return Ok(Err(Preview::Unavailable("no_matching_meeting_or_goal")));
                    }
                    let choices = candidates
                        .iter()
                        .map(|v| {
                            format!(
                                "{} · {}",
                                sanitize_short(v["title"].as_str().unwrap_or_default(), 96),
                                v["id"].as_str().unwrap_or_default()
                            )
                        })
                        .collect();
                    return Ok(Err(clarify(
                        "Order list was paged or multi-section; please confirm the goal · 工单列表曾翻页或含多个分段，请确认要发起会议的目标",
                        choices,
                    )?));
                }
                let items = entries(&obs["items"]);
                let Some(item) = items
                    .iter()
                    .find(|row| row["ordinal"].as_u64() == Some(ord as u64))
                else {
                    return Ok(Err(Preview::Unavailable("order_ordinal_out_of_range")));
                };
                if let Some(oid) = item["order_id"].as_str() {
                    if let Some(found) = candidates.iter().find(|v| v["id"].as_str() == Some(oid)) {
                        return Ok(Ok(found.clone()));
                    }
                    return Ok(Err(Preview::Unavailable("invalid_meeting_goal")));
                }
                return Ok(Err(Preview::Unavailable("no_matching_meeting_or_goal")));
            }
            if candidates.is_empty() {
                return Ok(Err(Preview::Unavailable("no_matching_meeting_or_goal")));
            }
            let choices = candidates
                .iter()
                .map(|v| {
                    format!(
                        "{} · {}",
                        sanitize_short(v["title"].as_str().unwrap_or_default(), 96),
                        v["id"].as_str().unwrap_or_default()
                    )
                })
                .collect();
            return Ok(Err(clarify(
                "Order list has not been shown yet; please confirm the goal · 尚未展示工单列表，请确认要发起会议的目标",
                choices,
            )?));
        }
    }
    resolve_item(
        &candidates,
        selector,
        "title",
        "Which item? · 请选择议题或目标",
        "no_matching_meeting_or_goal",
    )
}

fn map_meeting_conflict(code: &str) -> Option<&'static str> {
    Some(match code {
        "meeting_changed" => "meeting_changed",
        "meeting_receipt_check_required" => "meeting_receipt_check_required",
        "meeting_closed" => "meeting_closed",
        "stale_meeting_revision" => "stale_meeting_revision",
        "stale_meeting_question" => "stale_meeting_question",
        "meeting_retry_unavailable" => "meeting_retry_unavailable",
        "stale_meeting_attempt" => "stale_meeting_attempt",
        "failed_run_required" => "failed_run_required",
        "meeting_run_closing" => "meeting_run_closing",
        "meeting_resume_unavailable" => "meeting_resume_unavailable",
        "meeting_participant_unavailable" => "meeting_participant_unavailable",
        "no_open_question" => "no_open_question",
        "round_in_progress" => "round_in_progress",
        "meeting_decision_conflict" => "meeting_decision_conflict",
        "meeting_target_run_closing" => "meeting_target_run_closing",
        "meeting_requirement_changed" => "meeting_requirement_changed",
        "meeting_decision_required" => "meeting_decision_required",
        "new_meetings_disabled" => "new_meetings_disabled",
        "missing_leader" => "missing_leader",
        "circular_wait" => "circular_wait",
        "manager_requires_free_agent" => "manager_requires_free_agent",
        "requires_active_work_project" => "requires_active_work_project",
        _ => return None,
    })
}

fn resolve_participants(
    call: &Call<'_>,
    board: &Board,
    project: &str,
    uid: &str,
    raw_names: &[String],
    prior_pairs: Option<&[(&str, &str)]>,
) -> PlanCheck<(Vec<Value>, Vec<String>, Vec<Value>)> {
    let available = assignment::roster(call.db, Some(board))?;
    let mut selected_ids = Vec::with_capacity(raw_names.len());
    let mut pinned_idents = Vec::with_capacity(raw_names.len());
    let mut ref_diffs: Vec<Value> = Vec::new();
    for raw_name in raw_names {
        let trimmed = raw_name.trim();
        let eff_sel = prior_pairs
            .and_then(|pairs| {
                pairs
                    .iter()
                    .find_map(|(oi, op)| (*oi == trimmed).then_some(*op))
            })
            .unwrap_or(trimmed);
        match assignment::select_for_turn(
            call.db,
            call.turn,
            &available,
            eff_sel,
            Some((project, uid)),
        )? {
            Ok((v, diff)) => {
                if let Some(d) = diff {
                    if !ref_diffs.iter().any(|x: &Value| x["id"] == d["id"]) {
                        ref_diffs.push(d);
                    }
                }
                pinned_idents.push(
                    v["identity"]
                        .as_str()
                        .unwrap_or_else(|| v["id"].as_str().unwrap_or_default())
                        .to_owned(),
                );
                selected_ids.push(v["id"].clone());
            }
            Err(q) => return Ok(Err(q)),
        }
    }
    Ok(Ok((selected_ids, pinned_idents, ref_diffs)))
}

fn populate_accounts(review_block: &mut Value, env: &Value) {
    let accounts = entries(&review_block["participants"])
        .iter()
        .chain(std::iter::once(&review_block["summarizer"]))
        .filter(|v| v.is_object())
        .map(|v| {
            (
                v["agent"].as_str().unwrap_or_default().to_owned(),
                json!(staffing::alias(env, &v["runtime"])),
            )
        })
        .collect::<BTreeMap<_, _>>();
    review_block["accounts"] = json!(accounts);
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let db = call.db;
    let a = call.args;
    let op = field(a, "action")?;
    let mut fields = vec!["action", "project"];
    match op {
        "open" => fields.extend([
            "topic",
            "goal",
            "question",
            "impact",
            "options",
            "affected",
            "participants",
            "technical",
            "reserve_decision",
            "include_manager",
            "deadline_ms",
        ]),
        "amend" => fields.extend(["meeting", "question", "impact", "options"]),
        "decide" => fields.extend(["meeting", "choice", "answer"]),
        "cancel" | "resume" => fields.push("meeting"),
        "retry" => fields.extend(["meeting", "run", "no_effect", "note", "deadline_ms"]),
        "reopen" => fields.extend([
            "meeting",
            "topic",
            "question",
            "impact",
            "options",
            "participants",
            "technical",
            "reserve_decision",
            "include_manager",
            "deadline_ms",
        ]),
        "takeover" => fields.extend(["meeting", "conclusion", "basis", "conditions"]),
        "speak" => fields.extend(["meeting", "text", "speak_kind"]),
        "policy" => fields.push("enabled"),
        _ => return invalid("invalid_meeting_action"),
    }
    models::check_fields(a, &fields)?;

    let is_executing = prior["state"] == "executing" && prior["decision"]["decision"] == "approve";
    let prior_effect = prior["id"]
        .as_str()
        .map(|_| &prior["effect"])
        .filter(|e| e["kind"] == "meeting");
    let prior_input = &prior["input"];
    let same_arg = |key: &str| -> bool { is_executing || a.get(key) == prior_input.get(key) };

    let target = if let Some(pe) = prior_effect.filter(|_| same_arg("project")) {
        let p_proj = field(&pe["target"], "project")?;
        let p_uid = field(&pe["target"], "instance")?;
        if lookup::project_ref(db, p_proj, p_uid).is_err() {
            return Ok(Preview::Unavailable("stale_project_instance"));
        }
        json!({"project": p_proj, "instance": p_uid})
    } else {
        let mut targets = call.targets()?;
        if lookup::needs_project_clarification(&targets) {
            return clarify(
                "Which project? · 请选择项目",
                targets
                    .iter()
                    .map(|t| field(t, "project").map(str::to_owned))
                    .collect::<Result<_>>()?,
            );
        }
        let Some(t) = targets.pop() else {
            return Ok(Preview::Unavailable("project_not_found"));
        };
        t
    };

    let project = field(&target, "project")?;
    let uid = field(&target, "instance")?;
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut board = Board::load(db, &p)?;
    let requires_strictly_active = matches!(op, "open" | "reopen");
    let status_ok = if requires_strictly_active {
        p.status == "active"
    } else {
        matches!(p.status.as_str(), "active" | "paused")
    };
    if !board.enabled || !status_ok || migration_pending(db, project)? {
        return Ok(Preview::Unavailable("requires_active_work_project"));
    }

    let mut input = json!({
        "action": format!("meeting.{op}"),
        "version": board.version,
        "expected_instance": uid,
    });
    if matches!(op, "open" | "reopen") {
        if a.get("reserve_decision").is_some_and(|v| !v.is_null()) && flag(a, "reserve_decision")? {
            input["kind"] = json!("reserved");
        }
        if a.get("include_manager").is_some_and(|v| !v.is_null()) {
            input["include_manager"] = json!(flag(a, "include_manager")?);
        }
        if let Some(end) = a.get("deadline_ms").filter(|v| !v.is_null()) {
            input["deadline_ms"] = end.clone();
        }
    }
    let mut pinned = json!({});
    let mut ref_diffs: Vec<Value> = Vec::new();
    let mut meeting_meta = Value::Null;

    if op == "policy" {
        let current = meetings::chat::current_policy(db, uid)?;
        let mut merged = current.clone();
        let mut any_specified = false;
        if a.get("enabled").is_some_and(|v| !v.is_null()) {
            merged["enabled"] = json!(flag(a, "enabled")?);
            any_specified = true;
        }
        if !any_specified {
            return invalid("missing_meeting_policy_change");
        }
        if merged == current {
            return Ok(Preview::Unavailable("meeting_policy_unchanged"));
        }
        input["policy"] = merged;
    } else if op == "open" {
        let raw_goal = a
            .get("goal")
            .filter(|v| !v.is_null())
            .map(|_| field(a, "goal"))
            .transpose()?;
        let eff_goal = prior_effect
            .filter(|_| same_arg("goal") && same_arg("project"))
            .and_then(|pe| pe["input"]["goal"].as_str())
            .or(raw_goal);
        let goal = match resolve_goal_for_open(call, project, uid, &board, eff_goal)? {
            Ok(g) => g,
            Err(q) => return Ok(q),
        };
        input["goal"] = goal["id"].clone();
        input["topic"] = json!(field(a, "topic")?);
        if input["kind"].is_null() {
            input["kind"] = json!(if flag(a, "technical")? {
                "technical"
            } else {
                "requirement"
            });
        }
        question(a, &mut input)?;
        if a.get("participants").is_some_and(|v| !v.is_null()) {
            let raw_p = names(a, "participants")?;
            let prior_pairs: Option<Vec<(&str, &str)>> = prior_effect.and_then(|pe| {
                let old_in = prior_input["participants"].as_array()?;
                let old_pins = pe["pinned"]["participants"].as_array()?;
                Some(
                    old_in
                        .iter()
                        .zip(old_pins.iter())
                        .filter_map(|(oi, op)| Some((oi.as_str()?.trim(), op.as_str()?)))
                        .collect(),
                )
            });
            let (selected, pins, diffs) = match resolve_participants(
                call,
                &board,
                project,
                uid,
                &raw_p,
                prior_pairs.as_deref(),
            )? {
                Ok(v) => v,
                Err(q) => return Ok(q),
            };
            input["participants"] = json!(selected);
            pinned["participants"] = json!(pins);
            ref_diffs.extend(diffs);
        }
        if a.get("affected").is_some_and(|v| !v.is_null()) {
            let children = orders(&board, goal["id"].as_str());
            let raw_aff = names(a, "affected")?;
            let prior_aff: Option<Vec<(&str, &str)>> = prior_effect.and_then(|pe| {
                let old_in = prior_input["affected"].as_array()?;
                let old_pins = pe["input"]["affected"].as_array()?;
                Some(
                    old_in
                        .iter()
                        .zip(old_pins.iter())
                        .filter_map(|(oi, op)| Some((oi.as_str()?.trim(), op.as_str()?)))
                        .collect(),
                )
            });
            let mut selected = Vec::with_capacity(raw_aff.len());
            for s in &raw_aff {
                let trimmed = s.trim();
                let eff_s = prior_aff
                    .as_ref()
                    .and_then(|pairs| {
                        pairs
                            .iter()
                            .find_map(|(oi, op)| (*oi == trimmed).then_some(*op))
                    })
                    .unwrap_or(trimmed);
                match resolve_item(
                    &children,
                    Some(eff_s),
                    "title",
                    "Which item? · 请选择议题或目标",
                    "no_matching_meeting_or_goal",
                )? {
                    Ok(v) => selected.push(v["id"].clone()),
                    Err(q) => return Ok(q),
                }
            }
            input["affected"] = json!(selected);
        }
    } else {
        let raw_meeting = a
            .get("meeting")
            .filter(|v| !v.is_null())
            .map(|_| field(a, "meeting"))
            .transpose()?;
        let eff_meeting = prior_effect
            .filter(|_| same_arg("meeting") && same_arg("project"))
            .and_then(|pe| pe["input"]["meeting_id"].as_str())
            .or(raw_meeting);
        let all_inspectable = meetings::chat::inspectable_meetings(db, uid)?;
        let allows_cancelled = matches!(op, "reopen" | "takeover");
        let pool: Vec<Value> = if allows_cancelled {
            all_inspectable.clone()
        } else {
            all_inspectable
                .iter()
                .filter(|m| m["terminal"] != true)
                .cloned()
                .collect()
        };
        let m = match resolve_item(
            &pool,
            eff_meeting,
            "topic",
            "Which item? · 请选择议题或目标",
            "no_matching_meeting_or_goal",
        )? {
            Ok(m) => m,
            Err(Preview::Unavailable(_)) if !allows_cancelled => {
                // Distinguish an explicit reference to a cancelled/closed meeting from not-found.
                if let Some(sel) = eff_meeting {
                    if resolve_item(
                        &all_inspectable,
                        Some(sel),
                        "topic",
                        "Which item? · 请选择议题或目标",
                        "no_matching_meeting_or_goal",
                    )?
                    .is_ok()
                    {
                        return Ok(Preview::Unavailable("meeting_closed"));
                    }
                }
                return Ok(Preview::Unavailable("no_matching_meeting_or_goal"));
            }
            Err(q) => return Ok(q),
        };
        input["meeting_id"] = m["id"].clone();
        let q = &m["question"];
        meeting_meta = json!({
            "id": m["id"],
            "revision": m["meeting_revision"],
            "question_id": q["question_id"],
            "question_revision": q["revision"],
        });

        match op {
            "cancel" | "resume" => {
                input["meeting_revision"] = m["meeting_revision"].clone();
            }
            "retry" => {
                input["meeting_revision"] = m["meeting_revision"].clone();
                if let Some(v) = a.get("deadline_ms").filter(|v| !v.is_null()) {
                    input["deadline_ms"] = v.clone();
                }
                if flag(a, "no_effect")? {
                    input["no_effect"] = json!(true);
                    input["note"] = json!(field(a, "note")?);
                }
                let failed_runs = entries(&m["failed_runs"]);
                let raw_run = a
                    .get("run")
                    .filter(|v| !v.is_null())
                    .map(|_| field(a, "run"))
                    .transpose()?
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(sel_run) = raw_run {
                    if let Some(exact) = failed_runs
                        .iter()
                        .find(|f| f["run"].as_str() == Some(sel_run))
                    {
                        input["run"] = exact["run"].clone();
                    } else {
                        let profiles = secretary::overview_people(db)?;
                        let needle = people::fold(sel_run);
                        let bare = sel_run.trim_start_matches('#');
                        let mut by_agent_or_tok: Vec<&Value> = failed_runs
                            .iter()
                            .filter(|f| {
                                let aid = f["agent"].as_str().unwrap_or_default();
                                let rid = f["run"].as_str().unwrap_or_default();
                                aid == bare
                                    || profiles
                                        .get(aid)
                                        .is_some_and(|(nm, _)| people::fold(nm) == needle)
                                    || sel_run
                                        .split(|c: char| {
                                            c.is_whitespace() || matches!(c, '·' | '(' | ')')
                                        })
                                        .any(|tok| tok.trim() == rid)
                            })
                            .collect();
                        by_agent_or_tok.dedup_by_key(|f| f["run"].as_str().unwrap_or_default());
                        if by_agent_or_tok.len() == 1 {
                            input["run"] = by_agent_or_tok[0]["run"].clone();
                        } else {
                            input["run"] = json!(sel_run);
                        }
                    }
                } else if failed_runs.len() == 1 {
                    input["run"] = failed_runs[0]["run"].clone();
                } else if failed_runs.len() > 1 {
                    let profiles = secretary::overview_people(db)?;
                    let choices: Vec<String> = failed_runs
                        .iter()
                        .map(|f| {
                            let aid = f["agent"].as_str().unwrap_or_default();
                            let nm = profiles
                                .get(aid)
                                .map(|(n, _)| sanitize_short(n, 48))
                                .unwrap_or_else(|| aid.to_owned());
                            format!("{nm} #{aid} · {}", f["run"].as_str().unwrap_or_default())
                        })
                        .collect();
                    return clarify(
                        "Which failed participant run to retry? · 请选择要重试的参会运行",
                        choices,
                    );
                }
            }
            "reopen" => {
                input["meeting_revision"] = m["meeting_revision"].clone();
                for k in ["topic", "question", "impact"] {
                    if a.get(k).is_some_and(|v| !v.is_null()) {
                        input[k] = json!(field(a, k)?);
                    }
                }
                if let Some(opts) = a.get("options").filter(|v| !v.is_null()) {
                    input["options"] = opts.clone();
                }
                if a.get("technical").is_some_and(|v| !v.is_null()) && input["kind"].is_null() {
                    input["kind"] = json!(if flag(a, "technical")? {
                        "technical"
                    } else {
                        "requirement"
                    });
                }
                if a.get("participants").is_some_and(|v| !v.is_null()) {
                    let raw_p = names(a, "participants")?;
                    let prior_pairs: Option<Vec<(&str, &str)>> = prior_effect.and_then(|pe| {
                        let old_in = prior_input["participants"].as_array()?;
                        let old_pins = pe["pinned"]["participants"].as_array()?;
                        Some(
                            old_in
                                .iter()
                                .zip(old_pins.iter())
                                .filter_map(|(oi, op)| Some((oi.as_str()?.trim(), op.as_str()?)))
                                .collect(),
                        )
                    });
                    let (selected, pins, diffs) = match resolve_participants(
                        call,
                        &board,
                        project,
                        uid,
                        &raw_p,
                        prior_pairs.as_deref(),
                    )? {
                        Ok(v) => v,
                        Err(q) => return Ok(q),
                    };
                    input["participants"] = json!(selected);
                    pinned["participants"] = json!(pins);
                    ref_diffs.extend(diffs);
                }
            }
            "takeover" => {
                input["meeting_revision"] = m["meeting_revision"].clone();
                for k in ["conclusion", "basis", "conditions"] {
                    let s = field(a, k)?.trim();
                    if s.is_empty()
                        || s.len() > 2048
                        || s.chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                    {
                        return invalid("invalid_meeting_text");
                    }
                    input[k] = json!(s);
                }
            }
            "speak" => {
                input["question_id"] = q["question_id"].clone();
                input["revision"] = q["revision"].clone();
                let s = field(a, "text")?.trim();
                if s.is_empty()
                    || s.len() > 2048
                    || s.chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                {
                    return invalid("invalid_meeting_text");
                }
                input["text"] = json!(s);
                if let Some(sk) = a.get("speak_kind").filter(|v| !v.is_null()) {
                    let kind = sk
                        .as_str()
                        .filter(|k| matches!(*k, "comment" | "clarify" | "defer" | "round"))
                        .ok_or_else(|| Error::Request("invalid_meeting_message".into()))?;
                    input["kind"] = json!(kind);
                }
            }
            "amend" => {
                input["question_id"] = q["question_id"].clone();
                input["revision"] = q["revision"].clone();
                question(a, &mut input)?;
            }
            "decide" => {
                input["question_id"] = q["question_id"].clone();
                input["revision"] = q["revision"].clone();
                if q["decision"].is_object() {
                    return Ok(Preview::Unavailable("already_answered"));
                }
                if a.get("choice").is_some_and(|v| !v.is_null()) {
                    if a.get("answer").is_some_and(|v| !v.is_null()) {
                        return invalid("ambiguous_meeting_decision");
                    }
                    let n = integer(a.get("choice"), 1, 12, "invalid_meeting_option")?;
                    input["choice"] = json!(((b'A' + n as u8 - 1) as char).to_string());
                } else {
                    input["choice"] = json!("custom");
                    input["text"] = json!(field(a, "answer")?);
                }
            }
            _ => return invalid("invalid_meeting_action"),
        }
    }

    let installed = entries(&env["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let mut review = match dry_run(db, || {
        meetings::chat::review(db, &p, &mut board, &mut input, &installed)
    }) {
        Ok(r) => r,
        Err(Error::Conflict(code)) => {
            if let Some(reason) = map_meeting_conflict(&code) {
                return Ok(Preview::Unavailable(reason));
            }
            return Err(Error::Conflict(code));
        }
        Err(e) => return Err(e),
    };
    if matches!(op, "open" | "resume") && review["can_open"] != true {
        return Ok(Preview::Unavailable("meeting_participant_unavailable"));
    }
    if op != "policy" {
        populate_accounts(&mut review, env);
        if review["replacement"].is_object() {
            populate_accounts(&mut review["replacement"], env);
        }
    }
    let mut effect = json!({
        "kind": "meeting",
        "action": op,
        "target": {
            "project": project,
            "instance": uid,
            "version": board.version,
        },
        "meeting": meeting_meta,
        "pinned": pinned,
        "input": input,
        "review": review,
    });
    if !ref_diffs.is_empty() {
        effect["reference_diffs"] = json!(ref_diffs);
    }
    Ok(Preview::Plan(effect))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    if let Some(saved) = step(tx, id, "meeting")? {
        return Ok(ControlOutcome::plain(saved));
    }
    let e = &r["effect"];
    let op = field(e, "action")?;
    let project = field(&e["target"], "project")?;
    let uid = field(&e["target"], "instance")?;
    let mut input = e["input"].clone();
    input["request_id"] = json!(format!("chat-{id}"));
    let installed = entries(&req["platform"]["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let mut out = Store::work_tx(tx, project, "0", &input, Some(&installed))?;
    let card = out.value.clone();
    let p_rec = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let post_bv = Board::load(tx, &p_rec)?.version;

    if op == "policy" {
        let step_val = json!({
            "kind": "meeting",
            "action": "policy",
            "project": project,
            "instance": uid,
            "policy": card["policy"],
            "prior_policy": e["review"]["prior_policy"],
            "board_version": post_bv,
            "eligible_state": e["review"]["eligible_state"],
            "next_responsible": e["review"]["next_responsible"],
        });
        register(tx, id, "meeting", &step_val)?;
        out.value = json!({
            "kind": "meeting",
            "action": "policy",
            "project": project,
            "policy": card["policy"],
            "board_version": post_bv,
            "eligible_state": e["review"]["eligible_state"],
            "next_responsible": e["review"]["next_responsible"],
            "new_execution_authority": false,
        });
        return Ok(out);
    }

    let meeting_id = card["meeting_id"]
        .as_str()
        .or_else(|| e["input"]["meeting_id"].as_str())
        .unwrap_or_default()
        .to_owned();
    let live_summary = meetings::chat::meeting_summary(tx, uid, &meeting_id)?;
    let question_rev = live_summary
        .as_ref()
        .map(|s| s["question_revision"].clone())
        .unwrap_or_else(|| {
            if card["question"].is_object() {
                card["question"]["revision"].clone()
            } else {
                card["revision"].clone()
            }
        });
    let meeting_rev = live_summary
        .as_ref()
        .map(|s| s["meeting_revision"].clone())
        .unwrap_or_else(|| card["revision"].clone());
    let live_phase = live_summary
        .as_ref()
        .map(|s| s["phase"].clone())
        .unwrap_or_else(|| card["phase"].clone());
    let next_resp = live_summary
        .as_ref()
        .map(|s| s["next_responsible"].clone())
        .unwrap_or_else(|| e["review"]["next_responsible"].clone());
    let topic_val = if op == "reopen" && e["review"]["replacement"]["topic"].is_string() {
        e["review"]["replacement"]["topic"].clone()
    } else {
        e["review"]["topic"].clone()
    };
    let names_val = if op == "reopen" && e["review"]["replacement"]["names"].is_object() {
        e["review"]["replacement"]["names"].clone()
    } else {
        e["review"]["names"].clone()
    };
    let previous_meeting = if op == "reopen" {
        e["input"]["meeting_id"].clone()
    } else {
        Value::Null
    };

    let step_val = json!({
        "kind": "meeting",
        "action": e["action"],
        "project": project,
        "instance": uid,
        "id": meeting_id,
        "previous_meeting": previous_meeting,
        "phase": live_phase,
        "topic": topic_val,
        "revision": question_rev,
        "meeting_revision": meeting_rev,
        "board_version": post_bv,
        "participants": names_val,
        "selection": card["selection"],
        "minutes": card["minutes"],
        "message_id": card["message_id"],
        "eligible_state": e["review"]["eligible_state"],
        "next_responsible": next_resp,
    });
    register(tx, id, "meeting", &step_val)?;
    out.value = json!({
        "kind": "meeting",
        "action": e["action"],
        "project": project,
        "meeting": step_val["id"],
        "previous_meeting": step_val["previous_meeting"],
        "board_version": post_bv,
        "meeting_revision": meeting_rev,
        "question_revision": question_rev,
        "phase": step_val["phase"],
        "minutes": card["minutes"],
        "eligible_state": e["review"]["eligible_state"],
        "next_responsible": next_resp,
        "new_execution_authority": false,
    });
    Ok(out)
}
