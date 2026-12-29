//! Local personal-chat open matters for the secretary. Scoped strictly to the
//! secretary's immutable identity and local human audience (`human:0`), never
//! shared with paired devices or project timelines. Survives restarts, /clear,
//! contact switches, and model changes without inheriting session permissions
//! or auto-executing unconfirmed plans.
use super::*;

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "chat_open_matters")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE chat_open_matters(
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            id TEXT NOT NULL UNIQUE,
            identity TEXT NOT NULL,
            revision INTEGER NOT NULL,
            state TEXT NOT NULL,
            kind TEXT NOT NULL,
            project TEXT,
            instance TEXT,
            source_turn TEXT NOT NULL,
            request_id TEXT,
            secretary_matter_id TEXT,
            body TEXT NOT NULL,
            created_ms INTEGER NOT NULL,
            updated_ms INTEGER NOT NULL);
         CREATE INDEX chat_open_matter_owner
            ON chat_open_matters(identity,state,updated_ms DESC,seq DESC);",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::CHAT_MATTER_WRITER],
    )?;
    tx.commit()
}

pub(super) enum ProposalOutcome {
    Failed {
        reason: &'static str,
        project: Option<(String, String)>,
    },
    Clarifying {
        request_id: String,
        question: Value,
        project: Option<(String, String)>,
    },
    Planned {
        request_id: String,
        review_id: String,
        effect: Value,
        project: Option<(String, String)>,
        replaces: Option<String>,
    },
}

fn kind_from_tool(tool: &str) -> &'static str {
    match tool {
        "chat_staffing" => "staffing",
        "chat_assignment" => "assignment",
        "chat_person" => "person",
        "chat_governance" => "governance",
        "chat_group" => "group_plan",
        "chat_briefing" => "briefing",
        "chat_model_config" => "model_config",
        "chat_import" => "intake",
        "chat_project" => "project",
        "chat_goal" => "goal",
        "chat_order" => "order",
        "chat_inquiry" => "inquiry",
        "chat_message" => "message",
        "chat_meeting" => "meeting",
        "chat_coordination" => "coordination",
        "chat_delivery" => "delivery",
        _ => "plan",
    }
}

pub(super) enum LiveProjectMatch {
    Exact(String, String),
    Ambiguous(Vec<Value>),
    NotFound,
}

pub(super) fn match_live_project(db: &Connection, raw_input: &str) -> Result<LiveProjectMatch> {
    let raw = raw_input.trim();
    if raw.is_empty() {
        return Ok(LiveProjectMatch::NotFound);
    }
    if let Some((name, uid)) = db
        .query_row(
            "SELECT project,uid FROM project_instances WHERE project=?",
            [raw],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        return Ok(LiveProjectMatch::Exact(name, uid));
    }
    let needle = people::fold(raw);
    let mut stmt = db.prepare("SELECT project,uid FROM project_instances ORDER BY project")?;
    let mut rows = stmt.query([])?;
    let mut folded_exact = Vec::new();
    let mut partial = Vec::new();
    while let Some(r) = rows.next()? {
        let name: String = r.get(0)?;
        let uid: String = r.get(1)?;
        let f = people::fold(&name);
        if f == needle {
            folded_exact.push((name.clone(), uid.clone()));
        }
        if f.contains(&needle) {
            partial.push(json!({"project": name, "instance": uid}));
        }
    }
    if folded_exact.len() == 1 {
        let (n, u) = folded_exact.pop().unwrap();
        return Ok(LiveProjectMatch::Exact(n, u));
    }
    if partial.len() == 1 {
        let item = partial.pop().unwrap();
        return Ok(LiveProjectMatch::Exact(
            item["project"].as_str().unwrap_or_default().to_owned(),
            item["instance"].as_str().unwrap_or_default().to_owned(),
        ));
    }
    if partial.len() > 1 {
        return Ok(LiveProjectMatch::Ambiguous(partial));
    }
    Ok(LiveProjectMatch::NotFound)
}

pub(super) fn resolve_project_from_args(db: &Connection, args: &Value) -> Option<(String, String)> {
    let raw = args["project"].as_str()?.trim();
    match match_live_project(db, raw).ok()? {
        LiveProjectMatch::Exact(name, uid) => Some((name, uid)),
        _ => None,
    }
}

/// Only link a personal-chat open matter to a shared `secretary_matters` row when
/// verifiable shared provenance is supplied (matching live project instance `uid` and
/// optional expected `revision`), or when continuing a matter whose link already holds
/// verified provenance. Never guess from `ORDER BY updated_ms DESC LIMIT 1`.
fn verified_secretary_matter_link(
    db: &Connection,
    instance: Option<&str>,
    args: &Value,
    turn: &Value,
    existing: Option<&Value>,
) -> Result<Option<(String, i64, Value)>> {
    let Some(uid) = instance else {
        return Ok(None);
    };
    let explicit_id = turn["shared_provenance"]["secretary_matter_id"]
        .as_str()
        .or_else(|| args["secretary_matter_id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let expected_rev = turn["shared_provenance"]["secretary_matter_revision"]
        .as_i64()
        .or_else(|| turn["shared_provenance"]["revision"].as_i64())
        .or_else(|| args["secretary_matter_revision"].as_i64());
    let source_kind = turn["shared_provenance"]["source"]
        .as_str()
        .unwrap_or("explicit_shared_matter");

    if let Some(mid) = explicit_id {
        let Some((row_uid, row_rev, row_state)) = db
            .query_row(
                "SELECT uid,revision,state FROM secretary_matters WHERE id=?1",
                [mid],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        else {
            return Err(Error::NotFound("unknown_shared_matter".into()));
        };
        if row_uid.as_deref() != Some(uid) {
            return conflict("shared_matter_project_mismatch");
        }
        if matches!(row_state.as_str(), "done" | "cancelled") {
            return conflict("shared_matter_closed");
        }
        if expected_rev.is_some_and(|exp| exp != row_rev) {
            return conflict("stale_shared_matter_revision");
        }
        let prov = json!({
            "verified": true,
            "source": source_kind,
            "instance": uid,
            "revision": row_rev,
        });
        return Ok(Some((mid.to_owned(), row_rev, prov)));
    }

    if let Some(prev) = existing {
        if prev["secretary_matter_provenance"]["verified"] == true {
            if let Some(mid) = prev["secretary_matter_id"].as_str() {
                if let Some((row_uid, row_rev, row_state)) = db
                    .query_row(
                        "SELECT uid,revision,state FROM secretary_matters WHERE id=?1",
                        [mid],
                        |r| {
                            Ok((
                                r.get::<_, Option<String>>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .optional()?
                {
                    if row_uid.as_deref() == Some(uid)
                        && !matches!(row_state.as_str(), "done" | "cancelled")
                    {
                        let mut prov = prev["secretary_matter_provenance"].clone();
                        prov["revision"] = json!(row_rev);
                        return Ok(Some((mid.to_owned(), row_rev, prov)));
                    }
                }
            }
        }
    }
    Ok(None)
}

fn merge_constraints(existing: &Value, fresh: Option<Value>) -> Value {
    let mut base = existing.as_object().cloned().unwrap_or_default();
    if let Some(new_obj) = fresh.and_then(|v| v.as_object().cloned()) {
        for (k, v) in new_obj {
            if !v.is_null() {
                base.insert(k, v);
            }
        }
    }
    Value::Object(base)
}

fn safe_effect_summary(effect: &Value) -> Value {
    let kind = effect["kind"].as_str().unwrap_or("plan");
    let mut out = json!({"kind": kind});
    if let Some(proj) = effect["target"]["project"]
        .as_str()
        .or_else(|| effect["project"].as_str())
    {
        out["project"] = json!(proj);
    }
    if let Some(act) = effect["action"].as_str() {
        out["action"] = json!(act);
    }
    if effect["work_order"].is_object() {
        out["work_order"] = json!({
            "id": effect["work_order"]["id"],
            "kind": effect["work_order"]["kind"],
            "state": effect["work_order"]["state"],
            "version": effect["work_order"]["version"],
        });
    }
    if effect["scope"].is_object() {
        out["planned_count"] = effect["scope"]["planned_count"].clone();
        out["eligible_total"] = effect["scope"]["eligible_total"].clone();
        out["batch_truncated"] = effect["scope"]["batch_truncated"].clone();
    }
    if effect["create"].is_number() {
        out["create"] = effect["create"].clone();
    }
    if effect["transfer"].is_number() {
        out["transfer"] = effect["transfer"].clone();
    }
    if let Some(people) = effect["people"].as_array() {
        let brief: Vec<Value> = people
            .iter()
            .take(8)
            .map(|p| {
                json!({
                    "id": p["id"],
                    "name": p["name"],
                    "create": p["create"],
                    "role": p["role"],
                    "position": p["position"],
                    "harness": p["runtime"]["harness"],
                    "model": p["runtime"]["model"],
                    "account": p["runtime"]["account"],
                })
            })
            .collect();
        out["people"] = json!(brief);
    }
    if let Some(profiles) = effect["create_profiles"].as_array() {
        let brief: Vec<Value> = profiles
            .iter()
            .take(4)
            .map(|p| {
                json!({
                    "profile_id": p["profile_id"],
                    "harness": p["harness"],
                    "model": p["model"],
                    "account": p["account"],
                })
            })
            .collect();
        if !brief.is_empty() {
            out["create_profiles"] = json!(brief);
        }
    }
    if !effect["batch_split"].is_null() {
        out["batch_split"] = json!({
            "requested_total": effect["batch_split"]["requested_total"],
            "current_batch": effect["batch_split"]["current_batch"],
            "remaining_count": effect["batch_split"]["remaining_count"],
        });
    }
    if effect["kind"] == "model_config" {
        out["profile_id"] = effect["profile_id"].clone();
        out["scope"] = effect["config_scope"].clone();
        out["references_count"] = effect["references_total"].clone();
    }
    out
}

fn row_to_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut body = stored_json(r.get(10)?)?;
    body["seq"] = json!(r.get::<_, i64>(0)?);
    body["matter_id"] = json!(r.get::<_, String>(1)?);
    body["revision"] = json!(r.get::<_, i64>(2)?);
    body["state"] = json!(r.get::<_, String>(3)?);
    body["kind"] = json!(r.get::<_, String>(4)?);
    body["project"] = json!(r.get::<_, Option<String>>(5)?);
    body["instance"] = json!(r.get::<_, Option<String>>(6)?);
    body["source_turn"] = json!(r.get::<_, String>(7)?);
    body["request_id"] = json!(r.get::<_, Option<String>>(8)?);
    body["secretary_matter_id"] = json!(r.get::<_, Option<String>>(9)?);
    body["created_ms"] = json!(r.get::<_, i64>(11)?);
    body["updated_ms"] = json!(r.get::<_, i64>(12)?);
    Ok(body)
}

const SELECT_MATTER: &str = "SELECT seq,id,revision,state,kind,project,instance,source_turn,request_id,secretary_matter_id,body,created_ms,updated_ms FROM chat_open_matters";

fn find_active_for_update(
    db: &Connection,
    identity: &str,
    turn: &Value,
    kind: &str,
    instance: Option<&str>,
    replaces: Option<&str>,
    list_version: Option<&str>,
) -> Result<Option<Value>> {
    // 1. Prefer matter explicitly tied to a replaced plan request.
    if let Some(old_req) = replaces {
        if let Some(found) = db
            .query_row(
                &format!(
                    "{SELECT_MATTER} WHERE identity=?1 AND request_id=?2 ORDER BY seq DESC LIMIT 1"
                ),
                params![identity, old_req],
                row_to_json,
            )
            .optional()?
        {
            return Ok(Some(found));
        }
    }
    // 2. Prefer matter explicitly tied to the decision being revised/answered.
    if let Some(req_id) = turn["decision_id"].as_str() {
        if let Some(found) = db
            .query_row(
                &format!(
                    "{SELECT_MATTER} WHERE identity=?1 AND request_id=?2 AND state IN ('open','waiting_decision') ORDER BY seq DESC LIMIT 1"
                ),
                params![identity, req_id],
                row_to_json,
            )
            .optional()?
        {
            return Ok(Some(found));
        }
    }
    // 3. Match a matter explicitly continued via its versioned option list token.
    if let Some(lv) = list_version {
        if let Some(found) = db
            .query_row(
                &format!(
                    "{SELECT_MATTER} WHERE identity=?1 AND kind=?2 AND instance IS ?3
                     AND state IN ('open','waiting_decision') AND body->>'list_version'=?4
                     ORDER BY updated_ms DESC, seq DESC LIMIT 1"
                ),
                params![identity, kind, instance, lv],
                row_to_json,
            )
            .optional()?
        {
            return Ok(Some(found));
        }
    }
    // 4. Only merge within the exact same turn + kind + project instance (never merge
    // unrelated requests from separate turns into an existing open matter).
    if let Some(turn_id) = turn["request_id"].as_str() {
        return db
            .query_row(
                &format!(
                    "{SELECT_MATTER} WHERE identity=?1 AND kind=?2 AND instance IS ?3
                     AND source_turn=?4 AND state IN ('open','waiting_decision')
                     AND NOT EXISTS(SELECT 1 FROM chat_requests r WHERE r.id=chat_open_matters.request_id AND r.state='executing')
                     ORDER BY updated_ms DESC, seq DESC LIMIT 1"
                ),
                params![identity, kind, instance, turn_id],
                row_to_json,
            )
            .optional()
            .map_err(Into::into);
    }
    Ok(None)
}

pub(super) fn record_proposal_outcome(
    db: &Connection,
    turn: &Value,
    tool: &str,
    args: &Value,
    outcome: ProposalOutcome,
) -> Result<Option<Value>> {
    if turn["model"]["origin"] != "secretary" || !database::has_table(db, "chat_open_matters")? {
        return Ok(None);
    }
    let identity = field(&turn["to"], "identity")?;
    let source_turn = field(turn, "request_id")?;
    let kind = kind_from_tool(tool);
    let safe_input = requests::safe_args(tool, args);
    let now = now_ms();

    let project_pair = match &outcome {
        ProposalOutcome::Failed { project, .. }
        | ProposalOutcome::Clarifying { project, .. }
        | ProposalOutcome::Planned { project, .. } => project
            .clone()
            .or_else(|| resolve_project_from_args(db, args)),
    };
    let proj_name = project_pair.as_ref().map(|(p, _)| p.as_str());
    let proj_uid = project_pair.as_ref().map(|(_, u)| u.as_str());

    let replaces = match &outcome {
        ProposalOutcome::Planned { replaces, .. } => replaces.as_deref(),
        _ => None,
    };
    let list_version = args["choice_list_version"].as_str();
    let existing =
        find_active_for_update(db, identity, turn, kind, proj_uid, replaces, list_version)?;
    let sec_link = verified_secretary_matter_link(db, proj_uid, args, turn, existing.as_ref())?;
    let sec_matter_id = sec_link.as_ref().map(|(id, _, _)| id.as_str());
    let sec_matter_rev = sec_link.as_ref().map(|(_, rev, _)| *rev);
    let sec_matter_prov = sec_link
        .as_ref()
        .map(|(_, _, p)| p.clone())
        .unwrap_or(Value::Null);

    let mut body = if let Some(prev) = &existing {
        let mut legacy_audit = prev["unverified_legacy_shared_link"].clone();
        if legacy_audit.is_null()
            && prev["secretary_matter_id"].is_string()
            && prev["secretary_matter_provenance"]["verified"] != true
        {
            // Quarantine unverified legacy shared links into an audit-only record;
            // never carry them forward as active shared links or write back to them.
            legacy_audit = json!({
                "id": prev["secretary_matter_id"],
                "revision": prev["secretary_matter_revision"],
                "reason": "missing_provenance"
            });
        }
        let mut b = json!({
            "goal": prev["goal"],
            "constraints": merge_constraints(&prev["constraints"], safe_input),
            "selected": prev["selected"],
            "option_order": prev["option_order"],
            "list_version": prev["list_version"],
            "last_reason": Value::Null,
            "missing": json!([]),
            "effect_summary": prev["effect_summary"],
            "review_id": prev["review_id"],
            "secretary_matter_revision": sec_matter_rev,
            "secretary_matter_provenance": sec_matter_prov,
            "receipt_ref": prev["receipt_ref"],
        });
        if !legacy_audit.is_null() {
            b["unverified_legacy_shared_link"] = legacy_audit;
        }
        if let Some(prompt) = turn["prompt"].as_str().filter(|s| !s.trim().is_empty()) {
            b["latest_prompt"] = json!(prompt.chars().take(256).collect::<String>());
        }
        b
    } else {
        let goal = turn["prompt"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(256)
            .collect::<String>();
        json!({
            "goal": goal,
            "constraints": safe_input.unwrap_or_else(|| json!({})),
            "selected": Value::Null,
            "option_order": json!([]),
            "list_version": Value::Null,
            "last_reason": Value::Null,
            "missing": json!([]),
            "effect_summary": Value::Null,
            "review_id": Value::Null,
            "secretary_matter_revision": sec_matter_rev,
            "secretary_matter_provenance": sec_matter_prov,
            "receipt_ref": Value::Null,
        })
    };

    let (next_state, next_req): (&str, Option<String>) = match outcome {
        ProposalOutcome::Failed { reason, .. } => {
            body["last_reason"] = json!(reason);
            let missing = match reason {
                "no_compatible_profile" => {
                    json!([
                        "discover_host_models_or_let_user_choose",
                        "confirm_new_profile"
                    ])
                }
                "model_source_unavailable" | "host_not_installed" => {
                    json!(["switch_source_or_harness"])
                }
                "discovery_timeout" | "discovery_truncated" => {
                    json!(["refresh_discovery", "let_user_choose"])
                }
                "staffing_wait_for_run" => json!(["wait_for_active_run"]),
                "leader_already_assigned" => json!(["confirm_keep_existing_leader"]),
                _ => json!(["clarify_or_adjust_constraints"]),
            };
            body["missing"] = missing;
            ("open", None)
        }
        ProposalOutcome::Clarifying {
            request_id,
            question,
            ..
        } => {
            body["last_reason"] = Value::Null;
            body["question"] = question["question"].clone();
            let local_only = tool == "chat_import" || question["local_choices"] == true;
            if let Some(opts) = question["choice_options"].as_array() {
                body["option_order"] = Value::Array(opts.clone());
            } else if let Some(choices) = question["choices"].as_array() {
                let ordered: Vec<Value> = choices
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        if local_only {
                            json!({"ordinal": i + 1, "local_choice": true})
                        } else {
                            json!({"ordinal": i + 1, "label": c})
                        }
                    })
                    .collect();
                body["option_order"] = json!(ordered);
            }
            if !question["list_version"].is_null() {
                body["list_version"] = question["list_version"].clone();
            }
            if !question["paged_offset"].is_null() {
                body["page_offset"] = question["paged_offset"].clone();
            }
            body["missing"] = json!(["awaiting_user_choice"]);
            ("open", Some(request_id))
        }
        ProposalOutcome::Planned {
            request_id,
            review_id,
            effect,
            ..
        } => {
            body["last_reason"] = Value::Null;
            body["review_id"] = json!(review_id);
            body["effect_summary"] = safe_effect_summary(&effect);
            body["missing"] = json!(["awaiting_human_approval"]);
            ("waiting_decision", Some(request_id))
        }
    };

    if let Some(prev) = existing {
        let id = field(&prev, "matter_id")?.to_owned();
        let rev = prev["revision"].as_i64().unwrap_or(1) + 1;
        let keep_proj = proj_name.or_else(|| prev["project"].as_str());
        let keep_uid = proj_uid.or_else(|| prev["instance"].as_str());
        // Never blindly carry forward an unverified `secretary_matter_id` column.
        let keep_sec = sec_matter_id;
        db.execute(
            "UPDATE chat_open_matters
             SET revision=?1, state=?2, project=?3, instance=?4, source_turn=?5,
                 request_id=?6, secretary_matter_id=?7, body=?8, updated_ms=?9
             WHERE id=?10",
            params![
                rev,
                next_state,
                keep_proj,
                keep_uid,
                source_turn,
                next_req,
                keep_sec,
                body.to_string(),
                now,
                id
            ],
        )?;
        Ok(db
            .query_row(&format!("{SELECT_MATTER} WHERE id=?"), [&id], row_to_json)
            .optional()?)
    } else {
        let id = format!("CM-{}", mint_random_hex(6)?);
        db.execute(
            "INSERT INTO chat_open_matters(id,identity,revision,state,kind,project,instance,source_turn,request_id,secretary_matter_id,body,created_ms,updated_ms)
             VALUES(?,?,1,?,?,?,?,?,?,?,?,?,?)",
            params![
                id,
                identity,
                next_state,
                kind,
                proj_name,
                proj_uid,
                source_turn,
                next_req,
                sec_matter_id,
                body.to_string(),
                now,
                now
            ],
        )?;
        Ok(db
            .query_row(&format!("{SELECT_MATTER} WHERE id=?"), [&id], row_to_json)
            .optional()?)
    }
}

pub(super) fn sync_decision(
    db: &Connection,
    request: &Value,
    decision: &str,
    reply: &Value,
) -> Result<()> {
    if !database::has_table(db, "chat_open_matters")? {
        return Ok(());
    }
    let Some(req_id) = request["id"].as_str() else {
        return Ok(());
    };
    let Some(matter) = db
        .query_row(
            &format!("{SELECT_MATTER} WHERE request_id=? ORDER BY seq DESC LIMIT 1"),
            [req_id],
            row_to_json,
        )
        .optional()?
    else {
        return Ok(());
    };
    let id = field(&matter, "matter_id")?.to_owned();
    let rev = matter["revision"].as_i64().unwrap_or(1) + 1;
    let now = now_ms();
    let mut body = stored_json(db.query_row(
        "SELECT body FROM chat_open_matters WHERE id=?",
        [&id],
        |r| r.get::<_, String>(0),
    )?)?;
    let next_state = match decision {
        "answer" => {
            body["selected"] = json!({
                "request_id": req_id,
                "choices": reply["choices"],
                "text": reply["text"],
                "project": reply["project"],
                "instance": reply["instance"],
                "option": reply["selected_option"],
                "list_version": matter["list_version"],
                "selected_ms": now,
            });
            body["missing"] = json!(["ready_to_propose"]);
            "open"
        }
        "defer" => {
            body["deferred"] = json!({
                "request_id": req_id,
                "revision": request["revision"],
                "list_version": matter["list_version"],
                "deferred_ms": now,
            });
            matter["state"].as_str().unwrap_or("open")
        }
        "edit" => {
            body["last_edit"] = reply["change"].clone();
            body["missing"] = json!(["revise_plan_with_changes"]);
            "open"
        }
        "deny" => {
            body["missing"] = json!([]);
            body["closed_reason"] = json!("user_denied");
            "declined"
        }
        "cancel" => {
            body["missing"] = json!([]);
            body["closed_reason"] = json!("user_cancelled");
            "cancelled"
        }
        "expired" => {
            body["last_reason"] = json!("request_expired");
            body["missing"] = json!(["repropose_if_user_still_wants"]);
            "open"
        }
        "done" => {
            let reconcile_req = reply["reconcile_required"] == true
                || reply["result"]["reconcile_required"] == true;
            let confirmed = reply
                .get("confirmed")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    !reconcile_req
                        && reply["result"].get("confirmed") != Some(&json!(false))
                        && !matches!(
                            reply["result"]["status"].as_str(),
                            Some("FAILED" | "NOT_ISSUED")
                        )
                });
            body["missing"] = if reconcile_req {
                json!(["reconcile_uncertain_external_outcome"])
            } else {
                json!([])
            };
            // Keep only the model-safe minimal result, receipt_summary, and step count;
            // never project local operator step records (which may include local paths).
            let mut rr = json!({
                "request_id": req_id,
                "revision": request["revision"],
                "state": "done",
                "unified_state": if reconcile_req { "reconcile_required" } else { "completed" },
                "confirmed": confirmed,
                "completed_steps": reply["completed"].as_array().map_or(0, Vec::len),
                "result": reply["result"],
            });
            if reconcile_req {
                rr["reconcile_required"] = json!(true);
            }
            if reply["receipt_summary"].is_object() {
                rr["receipt_summary"] = reply["receipt_summary"].clone();
            }
            body["receipt_ref"] = rr;
            "done"
        }
        "executing" => {
            body["receipt_ref"] = json!({
                "request_id": req_id,
                "revision": request["revision"],
                "state": "executing",
                "completed_steps": reply["completed"].as_array().map_or(0, Vec::len),
                "reason": reply["reason"],
            });
            body["missing"] = json!(["resume_or_reconcile_partial_plan"]);
            "waiting_decision"
        }
        "obsolete" => {
            body["last_reason"] = reply["reason"].clone();
            body["missing"] = json!(["reverify_live_board_and_repropose_if_needed"]);
            body["receipt_ref"] = json!({
                "request_id": req_id,
                "revision": request["revision"],
                "state": "obsolete",
                "unified_state": "invalidated",
                "confirmed": false,
                "completed_steps": reply["completed"].as_array().map_or(0, Vec::len),
                "reason": reply["reason"],
            });
            "open"
        }
        _ => return Ok(()),
    };
    let mut next_proj = matter["project"].as_str().map(str::to_owned);
    let mut next_uid = matter["instance"].as_str().map(str::to_owned);
    if let (Some(p), Some(u)) = (reply["project"].as_str(), reply["instance"].as_str()) {
        next_proj = Some(p.to_owned());
        next_uid = Some(u.to_owned());
    }
    db.execute(
        "UPDATE chat_open_matters
         SET revision=?1, state=?2, project=?3, instance=?4, body=?5, updated_ms=?6
         WHERE id=?7",
        params![
            rev,
            next_state,
            next_proj,
            next_uid,
            body.to_string(),
            now,
            id
        ],
    )?;
    Ok(())
}

pub(super) fn dismissible(
    db: &Connection,
    identity: &str,
    matter_id: &str,
    expected_project: Option<&(String, String)>,
    expected_revision: Option<i64>,
) -> Result<Value> {
    let Some(matter) = db
        .query_row(
            &format!("{SELECT_MATTER} WHERE id=?1 AND identity=?2"),
            params![matter_id, identity],
            row_to_json,
        )
        .optional()?
    else {
        return Err(Error::NotFound("unknown_open_matter".into()));
    };
    if let Some((want_proj, want_uid)) = expected_project {
        let Some(m_proj) = matter["project"].as_str() else {
            return conflict("conflicting_follow_scope");
        };
        if people::fold(m_proj) != people::fold(want_proj) {
            return conflict("conflicting_follow_scope");
        }
        if matter["instance"].as_str() != Some(want_uid.as_str()) {
            return conflict("stale_project_instance");
        }
    }
    if !matches!(matter["state"].as_str(), Some("open" | "waiting_decision")) {
        return conflict("open_matter_not_dismissible");
    }
    if let Some(req_id) = matter["request_id"].as_str() {
        let active_req: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_requests WHERE id=? AND state IN ('pending','deferred','item_pending','item_deferred','executing'))",
            [req_id],
            |r| r.get(0),
        )?;
        if active_req {
            return conflict("use_withdraw_for_active_request");
        }
    }
    let current_rev = matter["revision"].as_i64().unwrap_or(1);
    if expected_revision.is_some_and(|exp| exp != current_rev) {
        return conflict("stale_matter_revision");
    }
    Ok(matter)
}

pub(super) fn dismiss(
    db: &Connection,
    identity: &str,
    matter_id: &str,
    expected_project: Option<&(String, String)>,
    expected_revision: Option<i64>,
) -> Result<Value> {
    let matter = dismissible(db, identity, matter_id, expected_project, expected_revision)?;
    let current_rev = matter["revision"].as_i64().unwrap_or(1);
    let mut body = stored_json(db.query_row(
        "SELECT body FROM chat_open_matters WHERE id=?",
        [matter_id],
        |r| r.get::<_, String>(0),
    )?)?;
    body["closed_reason"] = json!("dismissed");
    body["missing"] = json!([]);
    let now = now_ms();
    if db.execute(
        "UPDATE chat_open_matters SET revision=?1, state='cancelled', body=?2, updated_ms=?3
         WHERE id=?4 AND identity=?5 AND revision=?6 AND state IN ('open','waiting_decision')",
        params![
            current_rev + 1,
            body.to_string(),
            now,
            matter_id,
            identity,
            current_rev
        ],
    )? != 1
    {
        return conflict("stale_matter_revision");
    }
    Ok(json!({
        "state": "verified",
        "matter_id": matter_id,
        "revision": current_rev + 1,
        "status": "cancelled",
    }))
}

pub(super) fn available_actions_for_matter(db: &Connection, m: &Value) -> Vec<&'static str> {
    let stale = match (m["project"].as_str(), m["instance"].as_str()) {
        (Some(p), Some(u)) => requests::project_ref(db, p, u).is_err(),
        _ => false,
    };
    let st = m["state"].as_str().unwrap_or_default();
    if !matches!(st, "open" | "waiting_decision") {
        return vec!["status"];
    }
    if let Some(req_id) = m["request_id"].as_str() {
        if let Ok(Some(req_st)) = db
            .query_row(
                "SELECT state FROM chat_requests WHERE id=?",
                [req_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
        {
            if matches!(
                req_st.as_str(),
                "pending" | "deferred" | "item_pending" | "item_deferred" | "executing"
            ) {
                return if stale {
                    vec!["status", "withdraw"]
                } else {
                    vec!["status", "continue", "withdraw"]
                };
            }
        }
    }
    if stale {
        vec!["status", "dismiss"]
    } else {
        vec!["status", "continue", "dismiss"]
    }
}

fn matter_category_and_unified_state(
    db: &Connection,
    m: &Value,
    stale_project: bool,
) -> (&'static str, &'static str) {
    let st = m["state"].as_str().unwrap_or_default();
    if m["receipt_ref"]["reconcile_required"] == true {
        return ("executed_operation", "reconcile_required");
    }
    if st == "done" {
        return ("executed_operation", "completed");
    }
    if st == "declined" {
        return ("unapproved_plan", "denied");
    }
    if st == "cancelled" {
        return ("unapproved_plan", "withdrawn");
    }
    if let Some(req_id) = m["request_id"].as_str() {
        if let Ok(Some((kind, req_st))) = db
            .query_row(
                "SELECT kind,state FROM chat_requests WHERE id=?",
                [req_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        {
            let cat = if kind == "question" {
                if m["option_order"].as_array().is_some_and(|a| !a.is_empty())
                    || m["list_version"].is_string()
                {
                    "user_choice"
                } else {
                    "clarification"
                }
            } else {
                "unapproved_plan"
            };
            let uni = match req_st.as_str() {
                "pending" | "deferred" | "item_pending" | "item_deferred" => {
                    if stale_project {
                        "invalidated"
                    } else {
                        "pending"
                    }
                }
                "executing" => {
                    if m["receipt_ref"]["completed_steps"].as_u64().unwrap_or(0) > 0 {
                        "partially_completed"
                    } else {
                        "pending"
                    }
                }
                "denied" => "denied",
                "cancelled" => "withdrawn",
                "expired" | "revoked" | "superseded" | "replaced" | "obsolete" => "invalidated",
                "done" => "completed",
                _ => "unsubmitted",
            };
            return (cat, uni);
        }
    }
    (
        "unapproved_plan",
        if stale_project {
            "invalidated"
        } else {
            "unsubmitted"
        },
    )
}

pub(super) fn format_for_model(db: &Connection, m: &Value) -> Value {
    let mut stale_project = false;
    if let (Some(proj), Some(uid)) = (m["project"].as_str(), m["instance"].as_str()) {
        if requests::project_ref(db, proj, uid).is_err() {
            stale_project = true;
        }
    }
    let (category, unified_state) = matter_category_and_unified_state(db, m, stale_project);
    let actions = available_actions_for_matter(db, m);
    let mut item = json!({
        "matter_id": m["matter_id"],
        "revision": m["revision"],
        "state": m["state"],
        "category": category,
        "unified_state": unified_state,
        "kind": m["kind"],
        "project": m["project"],
        "instance": m["instance"],
        "source_turn": m["source_turn"],
        "goal": m["goal"],
        "constraints": m["constraints"],
        "available_actions": actions,
        "updated_ms": m["updated_ms"],
    });
    if stale_project {
        item["stale_project_instance"] = json!(true);
    }
    if !m["last_reason"].is_null() {
        item["last_reason"] = m["last_reason"].clone();
    }
    if m["missing"].as_array().is_some_and(|a| !a.is_empty()) {
        item["missing"] = m["missing"].clone();
    }
    if let Some(req_id) = m["request_id"].as_str() {
        item["request_id"] = json!(req_id);
        if m["state"] == "waiting_decision" {
            if let Ok(Some(req_st)) = db
                .query_row(
                    "SELECT state FROM chat_requests WHERE id=?",
                    [req_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
            {
                if matches!(
                    req_st.as_str(),
                    "expired" | "revoked" | "superseded" | "replaced" | "obsolete"
                ) {
                    item["request_state"] = json!(req_st);
                    item["requires_fresh_review"] = json!(true);
                }
            }
        }
    }
    if !m["secretary_matter_id"].is_null() {
        if m["secretary_matter_provenance"]["verified"] == true {
            item["secretary_matter_id"] = m["secretary_matter_id"].clone();
            item["secretary_matter_revision"] = m["secretary_matter_revision"].clone();
            item["secretary_matter_provenance"] = m["secretary_matter_provenance"].clone();
        } else {
            item["unverified_shared_link"] = json!({
                "id": m["secretary_matter_id"],
                "verified": false
            });
        }
    } else if !m["unverified_legacy_shared_link"].is_null() {
        item["unverified_shared_link"] = json!({
            "id": m["unverified_legacy_shared_link"]["id"],
            "verified": false
        });
    }
    if !m["selected"].is_null() {
        item["selected"] = m["selected"].clone();
    }
    if m["option_order"].as_array().is_some_and(|a| !a.is_empty()) {
        item["option_order"] = m["option_order"].clone();
        item["list_version"] = m["list_version"].clone();
    }
    if !m["effect_summary"].is_null() {
        item["effect_summary"] = m["effect_summary"].clone();
    }
    if let Some(rr) = m["receipt_ref"].as_object() {
        let mut safe_rr = rr.clone();
        safe_rr.remove("completed");
        if let Some(rid) = safe_rr.get("request_id").and_then(Value::as_str) {
            if let Ok(drift) = requests::plans::live_receipt_drift_by_id(db, rid) {
                if !drift.is_null() {
                    item["current_state_changed"] = json!(drift["changed"] == true);
                    item["live_status"] = drift;
                }
            }
        }
        item["receipt_ref"] = Value::Object(safe_rr);
    }
    item
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TopicProject {
    Live {
        project: String,
        instance: String,
    },
    Stale {
        project: String,
        stale_instance: String,
        recreated: bool,
    },
    Unresolved,
    None,
}

pub(super) fn latest_verified_project(db: &Connection, session: &str) -> Result<Value> {
    if let Some(p) = db
        .query_row(
            "SELECT result->'source' FROM chat_calls
             WHERE session=? AND result->>'state' IN ('verified','done')
               AND json_type(result,'$.source.project')='text'
             ORDER BY coalesce(CAST(result->>'observed_ms' AS INTEGER), created_ms) DESC, seq DESC LIMIT 1",
            [session],
            |r| stored_json(r.get(0)?),
        )
        .optional()?
    {
        if let (Some(name), Some(uid)) = (p["project"].as_str(), p["instance"].as_str()) {
            if requests::project_ref(db, name, uid).is_ok() {
                return Ok(json!({"project": name, "instance": uid}));
            }
        }
    }
    Ok(Value::Null)
}

pub(super) fn session_topic_project(
    db: &Connection,
    session: &str,
    identity: Option<&str>,
) -> Result<TopicProject> {
    let mut stmt = db.prepare(
        "SELECT result FROM chat_calls
         WHERE session=?1
           AND (
             json_type(result,'$.source.unresolved_topic_project')='text'
             OR (result->>'state' IN ('verified','done')
                 AND json_type(result,'$.source.project')='text'
                 AND json_type(result,'$.source.instance')='text')
             OR (json_extract(result,'$.source.kind')='selected_project'
                 AND result->>'state'='answered'
                 AND json_type(result,'$.project')='text'
                 AND json_type(result,'$.instance')='text')
             OR (json_type(result,'$.source.topic_project')='text'
                 AND json_type(result,'$.source.topic_instance')='text')
           )
         ORDER BY coalesce(CAST(result->>'observed_ms' AS INTEGER), created_ms) DESC, seq DESC LIMIT 1",
    )?;
    let mut rows = stmt.query([session])?;
    while let Some(row) = rows.next()? {
        let res = stored_json(row.get(0)?)?;
        let state = res["state"].as_str().unwrap_or_default();
        let src = &res["source"];
        if src["unresolved_topic_project"].is_string() {
            return Ok(TopicProject::Unresolved);
        }
        let candidate = if matches!(state, "verified" | "done")
            && src["project"].is_string()
            && src["instance"].is_string()
        {
            Some((
                src["project"].as_str().unwrap_or_default().to_owned(),
                src["instance"].as_str().unwrap_or_default().to_owned(),
            ))
        } else if src["kind"] == "selected_project"
            && state == "answered"
            && res["project"].is_string()
            && res["instance"].is_string()
        {
            Some((
                res["project"].as_str().unwrap_or_default().to_owned(),
                res["instance"].as_str().unwrap_or_default().to_owned(),
            ))
        } else if src["topic_project"].is_string() && src["topic_instance"].is_string() {
            Some((
                src["topic_project"].as_str().unwrap_or_default().to_owned(),
                src["topic_instance"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            ))
        } else {
            None
        };
        if let Some((name, uid)) = candidate {
            if requests::project_ref(db, &name, &uid).is_ok() {
                return Ok(TopicProject::Live {
                    project: name,
                    instance: uid,
                });
            }
            let recreated: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_instances WHERE project=?1)",
                [&name],
                |r| r.get(0),
            )?;
            return Ok(TopicProject::Stale {
                project: name,
                stale_instance: uid,
                recreated,
            });
        }
    }
    if let Some(ident) = identity {
        if database::has_table(db, "chat_open_matters")? {
            if let Some(m) = db
                .query_row(
                    &format!(
                        "{SELECT_MATTER} WHERE identity=? AND state IN ('open','waiting_decision')
                         AND project IS NOT NULL AND instance IS NOT NULL
                         ORDER BY updated_ms DESC, seq DESC LIMIT 1"
                    ),
                    [ident],
                    row_to_json,
                )
                .optional()?
            {
                let name = m["project"].as_str().unwrap_or_default().to_owned();
                let uid = m["instance"].as_str().unwrap_or_default().to_owned();
                if requests::project_ref(db, &name, &uid).is_ok() {
                    return Ok(TopicProject::Live {
                        project: name,
                        instance: uid,
                    });
                }
                let recreated: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_instances WHERE project=?1)",
                    [&name],
                    |r| r.get(0),
                )?;
                return Ok(TopicProject::Stale {
                    project: name,
                    stale_instance: uid,
                    recreated,
                });
            }
        }
    }
    Ok(TopicProject::None)
}

pub(super) fn summary_for_turn(db: &Connection, turn: &Value) -> Result<Value> {
    if turn["model"]["origin"] != "secretary" || !database::has_table(db, "chat_open_matters")? {
        return Ok(json!({}));
    }
    let identity = field(&turn["to"], "identity")?;
    let open_total: i64 = db.query_row(
        "SELECT count(*) FROM chat_open_matters WHERE identity=?1 AND state IN ('open','waiting_decision')",
        [identity],
        |r| r.get(0),
    )?;
    let done_total: i64 = db.query_row(
        "SELECT count(*) FROM chat_open_matters WHERE identity=?1 AND state='done'",
        [identity],
        |r| r.get(0),
    )?;
    let mut open_stmt = db.prepare(&format!(
        "{SELECT_MATTER} WHERE identity=? AND state IN ('open','waiting_decision') ORDER BY updated_ms DESC, seq DESC LIMIT 8"
    ))?;
    let open_raw = open_stmt
        .query_map([identity], row_to_json)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut done_stmt = db.prepare(&format!(
        "{SELECT_MATTER} WHERE identity=? AND state='done' ORDER BY updated_ms DESC, seq DESC LIMIT 5"
    ))?;
    let done_raw = done_stmt
        .query_map([identity], row_to_json)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let session = turn["session"].as_str().unwrap_or_default();
    let verified_project = latest_verified_project(db, session)?;
    let mut stale_topic = Value::Null;
    let active_project = match session_topic_project(db, session, Some(identity))? {
        TopicProject::Live {
            project, instance, ..
        } => json!({"project": project, "instance": instance}),
        TopicProject::Stale {
            project,
            stale_instance,
            recreated,
        } => {
            stale_topic = json!({
                "project": project,
                "stale_instance": stale_instance,
                "recreated": recreated
            });
            Value::Null
        }
        TopicProject::Unresolved | TopicProject::None => Value::Null,
    };
    let topic_has_verified_facts = !active_project.is_null() && active_project == verified_project;

    // Serialize within a strict 4 KiB budget.
    let mut open = Vec::new();
    let mut used = 0usize;
    let mut kind_counts: BTreeMap<String, usize> = BTreeMap::new();
    for m in &open_raw {
        let formatted = format_for_model(db, m);
        let sz = formatted.to_string().len() + 2;
        if !open.is_empty() && used + sz > 2800 {
            break;
        }
        if let Some(k) = formatted["kind"].as_str() {
            *kind_counts.entry(k.to_owned()).or_default() += 1;
        }
        used += sz;
        open.push(formatted);
    }

    let mut recent_done = Vec::new();
    for m in &done_raw {
        let formatted = format_for_model(db, m);
        let sz = formatted.to_string().len() + 2;
        if used + sz > 4096 {
            break;
        }
        used += sz;
        recent_done.push(formatted);
    }

    let ambiguous_kinds: Vec<String> = kind_counts
        .into_iter()
        .filter(|(_, c)| *c > 1)
        .map(|(k, _)| k)
        .collect();

    let open_truncated = (open.len() as i64) < open_total;
    let mut summary = json!({
        "active_project": active_project,
        "verified_project": verified_project,
        "topic_has_verified_facts": topic_has_verified_facts,
        "open_total": open_total,
        "open_shown": open.len(),
        "open_truncated": open_truncated,
        "done_total": done_total,
        "open": open,
        "recent_done": recent_done,
        "multiple_open_same_kind": ambiguous_kinds,
    });
    if open_truncated {
        summary["truncation_hint"] = json!(
            "use chat_follow(action='matters', query=..., cursor=...) to search or paginate all open matters"
        );
    }
    if !stale_topic.is_null() {
        summary["stale_topic_project"] = stale_topic;
    }
    Ok(summary)
}

pub(super) fn read_matter_by_id(
    db: &Connection,
    identity: &str,
    matter_id: &str,
) -> Result<Option<Value>> {
    if !database::has_table(db, "chat_open_matters")? {
        return Ok(None);
    }
    Ok(db
        .query_row(
            &format!("{SELECT_MATTER} WHERE identity=?1 AND id=?2"),
            params![identity, matter_id],
            row_to_json,
        )
        .optional()?)
}

pub(super) fn read_matter_by_request(
    db: &Connection,
    identity: &str,
    request_id: &str,
) -> Result<Option<Value>> {
    if !database::has_table(db, "chat_open_matters")? {
        return Ok(None);
    }
    Ok(db
        .query_row(
            &format!(
                "{SELECT_MATTER} WHERE identity=?1 AND request_id=?2 ORDER BY seq DESC LIMIT 1"
            ),
            params![identity, request_id],
            row_to_json,
        )
        .optional()?)
}

pub(super) fn active_open_matters_in_scope(
    db: &Connection,
    identity: &str,
    project: Option<&(String, String)>,
) -> Result<Vec<Value>> {
    if !database::has_table(db, "chat_open_matters")? {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare(&format!(
        "{SELECT_MATTER} WHERE identity=?1 AND state IN ('open','waiting_decision') ORDER BY updated_ms DESC, seq DESC"
    ))?;
    let mut rows = stmt.query([identity])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let m = row_to_json(r)?;
        if let Some((want_proj, want_uid)) = project {
            if m["project"].as_str() != Some(want_proj.as_str())
                || m["instance"].as_str() != Some(want_uid.as_str())
            {
                continue;
            }
        }
        out.push(m);
    }
    Ok(out)
}

pub(super) fn list_for_follow(
    db: &Connection,
    identity: &str,
    matter_id: Option<&str>,
    project: Option<&str>,
    status_filter: Option<&str>,
    query: Option<&str>,
    cursor: &Value,
) -> Result<Value> {
    if !database::has_table(db, "chat_open_matters")? {
        if !cursor.is_null() {
            return invalid("invalid_cursor");
        }
        return Ok(json!({
            "state": "verified",
            "total": 0,
            "shown": 0,
            "open": [],
            "recent_done": [],
            "closed": []
        }));
    }
    let state_sql = match status_filter {
        Some("open") => "AND state IN ('open','waiting_decision')",
        Some("waiting_decision") => "AND state='waiting_decision'",
        Some("done") => "AND state='done'",
        Some("declined") => "AND state='declined'",
        Some("cancelled") => "AND state='cancelled'",
        _ => "",
    };
    let mut stmt = db.prepare(&format!(
        "{SELECT_MATTER} WHERE identity=?1 AND (?2 IS NULL OR id=?2) {state_sql} ORDER BY updated_ms DESC, seq DESC, id DESC"
    ))?;
    let mut rows = stmt.query(params![identity, matter_id])?;
    let proj_fold = project.map(people::fold);
    let query_fold = query.map(people::fold);
    let mut all_matched = Vec::new();
    let mut rev_items = Vec::new();
    while let Some(r) = rows.next()? {
        let m = row_to_json(r)?;
        if let Some(want) = &proj_fold {
            if m["project"]
                .as_str()
                .is_none_or(|p| people::fold(p) != *want)
            {
                continue;
            }
        }
        if let Some(q) = &query_fold {
            let hay = people::fold(&format!(
                "{} {} {} {} {} {} {} {}",
                m["matter_id"].as_str().unwrap_or_default(),
                m["kind"].as_str().unwrap_or_default(),
                m["project"].as_str().unwrap_or_default(),
                m["goal"].as_str().unwrap_or_default(),
                m["latest_prompt"].as_str().unwrap_or_default(),
                m["last_reason"].as_str().unwrap_or_default(),
                m["question"].as_str().unwrap_or_default(),
                m["constraints"],
            ));
            if !hay.contains(q) {
                continue;
            }
        }
        rev_items.push(json!([
            m["matter_id"],
            m["revision"],
            m["state"],
            m["instance"],
            m["updated_ms"]
        ]));
        all_matched.push(m);
    }
    let revision = sha256_hex(
        &json!([
            identity,
            matter_id,
            proj_fold,
            status_filter,
            query_fold,
            rev_items
        ])
        .to_string(),
    );
    let total = all_matched.len();
    let offset = if cursor.is_null() {
        0usize
    } else {
        models::check_fields(cursor, &["revision", "offset"])?;
        if cursor["revision"] != revision {
            return conflict("chat_page_changed");
        }
        if total == 0 {
            return invalid("invalid_cursor");
        }
        integer(cursor.get("offset"), 1, total as i64, "invalid_cursor")? as usize
    };
    let max_end = (offset + 20).min(total);
    let mut end = offset;
    let mut bytes = 0usize;
    let mut open = Vec::new();
    let mut recent_done = Vec::new();
    let mut closed = Vec::new();
    for m in &all_matched[offset..max_end] {
        let formatted = format_for_model(db, m);
        let sz = formatted.to_string().len() + 2;
        if end > offset && bytes + sz > 14_336 {
            break;
        }
        bytes += sz;
        end += 1;
        let st = m["state"].as_str().unwrap_or_default();
        if matches!(st, "open" | "waiting_decision") {
            open.push(formatted);
        } else if st == "done" {
            recent_done.push(formatted);
        } else {
            closed.push(formatted);
        }
    }
    let shown = end.saturating_sub(offset);
    let more = end < total;
    let mut out = json!({
        "state": "verified",
        "revision": revision,
        "total": total,
        "offset": offset,
        "shown": shown,
        "open": open,
        "recent_done": recent_done,
        "closed": closed,
    });
    if more {
        out["truncated"] = json!(true);
        out["cursor"] = json!({"revision": revision, "offset": end});
    }
    Ok(out)
}

pub(super) fn record_page_flip(
    db: &Connection,
    identity: &str,
    from_req_id: &str,
    to_req_id: &str,
    target_offset: usize,
    next_details: &Value,
) -> Result<()> {
    if !database::has_table(db, "chat_open_matters")? {
        return Ok(());
    }
    let Some(matter) = db
        .query_row(
            &format!(
                "{SELECT_MATTER} WHERE identity=?1 AND request_id=?2 ORDER BY seq DESC LIMIT 1"
            ),
            params![identity, from_req_id],
            row_to_json,
        )
        .optional()?
    else {
        return Ok(());
    };
    let mid = field(&matter, "matter_id")?.to_owned();
    let rev = matter["revision"].as_i64().unwrap_or(1) + 1;
    let now = now_ms();
    let mut body = stored_json(db.query_row(
        "SELECT body FROM chat_open_matters WHERE id=?1",
        [&mid],
        |r| r.get::<_, String>(0),
    )?)?;
    if let Some(opts) = next_details["choice_options"].as_array() {
        body["option_order"] = Value::Array(opts.clone());
    } else if let Some(choices) = next_details["choices"].as_array() {
        let local_only =
            next_details["tool"] == "chat_import" || next_details["local_choices"] == true;
        let ordered: Vec<Value> = choices
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if local_only {
                    json!({"ordinal": i + 1, "local_choice": true})
                } else {
                    json!({"ordinal": i + 1, "label": c})
                }
            })
            .collect();
        body["option_order"] = json!(ordered);
    }
    if !next_details["list_version"].is_null() {
        body["list_version"] = next_details["list_version"].clone();
    }
    body["page_offset"] = json!(target_offset);
    let mut hist = body["page_history"].as_array().cloned().unwrap_or_default();
    hist.push(json!({
        "from_request": from_req_id,
        "to_request": to_req_id,
        "offset": target_offset,
        "list_version": next_details["list_version"],
        "flipped_ms": now,
    }));
    if hist.len() > 16 {
        let drop_n = hist.len() - 16;
        hist.drain(0..drop_n);
    }
    body["page_history"] = Value::Array(hist);
    db.execute(
        "UPDATE chat_open_matters SET revision=?1, request_id=?2, body=?3, updated_ms=?4 WHERE id=?5",
        params![rev, to_req_id, body.to_string(), now, mid],
    )?;
    Ok(())
}

pub(super) fn is_list_version_stale(
    db: &Connection,
    session: &str,
    identity: &str,
    tool: &str,
    instance: Option<&str>,
    want_lv: &str,
) -> Result<bool> {
    Ok(active_choice_list_options(db, session, identity, tool, instance, want_lv)?.is_none())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn choice_list_contains_candidate(
    db: &Connection,
    session: &str,
    identity: &str,
    tool: &str,
    instance: Option<&str>,
    want_lv: &str,
    want_candidate_ref: &str,
    requested_effort: Option<&str>,
) -> Result<bool> {
    let Some(opts) = active_choice_list_options(db, session, identity, tool, instance, want_lv)?
    else {
        return Ok(false);
    };
    let now_matched = opts.iter().any(|opt| {
        let ref_matches = opt["candidate_ref"].as_str() == Some(want_candidate_ref);
        let eff_compatible = match (opt["effort"].as_str(), requested_effort) {
            (Some(card_eff), Some(req_eff)) => card_eff == req_eff,
            (Some(_), None) => false,
            (None, _) => true,
        };
        ref_matches && eff_compatible
    });
    Ok(now_matched)
}

fn active_choice_list_options(
    db: &Connection,
    session: &str,
    identity: &str,
    tool: &str,
    instance: Option<&str>,
    want_lv: &str,
) -> Result<Option<Vec<Value>>> {
    if !database::has_table(db, "chat_requests")? || want_lv.trim().is_empty() {
        return Ok(None);
    }
    let Some((q_id, q_state, q_expires, q_body_raw, q_decision_raw)) = db
        .query_row(
            "SELECT id, state, expires_ms, body, decision
             FROM chat_requests
             WHERE identity=?1 AND session=?2 AND kind='question'
               AND body->>'tool'=?3
               AND (body->'resource'->>'topic_instance') IS ?4
               AND body->>'list_version'=?5
             ORDER BY seq DESC LIMIT 1",
            params![identity, session, tool, instance, want_lv],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };
    if q_expires <= now_ms()
        || !matches!(
            q_state.as_str(),
            "pending" | "deferred" | "item_pending" | "item_deferred" | "answered"
        )
    {
        return Ok(None);
    }
    if database::has_table(db, "chat_open_matters")? {
        let dismissed: bool = db.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM chat_open_matters
               WHERE request_id=?1 AND state NOT IN ('open','waiting_decision')
             )",
            [&q_id],
            |r| r.get(0),
        )?;
        if dismissed {
            return Ok(None);
        }
    }
    let consumed_by_terminal_plan: bool = db.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM chat_requests
           WHERE identity=?1 AND session=?2 AND kind='plan'
             AND (body->'resource'->>'topic_instance') IS ?3
             AND body->'input'->>'choice_list_version'=?4
             AND state IN ('executing','done','cancelled','denied')
         )",
        params![identity, session, instance, want_lv],
        |r| r.get(0),
    )?;
    if consumed_by_terminal_plan {
        return Ok(None);
    }
    let q_body: Value = decode(q_body_raw)?;
    let full_opts = if let Some(opts) = q_body["choice_options"].as_array() {
        Some(opts.clone())
    } else if database::has_table(db, "chat_open_matters")? {
        db.query_row(
            &format!(
                "{SELECT_MATTER} WHERE request_id=?1 AND state IN ('open','waiting_decision') LIMIT 1"
            ),
            [&q_id],
            row_to_json,
        )
        .optional()?
        .and_then(|matter| matter["option_order"].as_array().cloned())
    } else {
        None
    };
    let Some(opts) = full_opts else {
        return Ok(None);
    };
    if q_state == "answered" {
        if let Some(raw_dec) = q_decision_raw {
            let dec: Value = decode(raw_dec)?;
            if let Some(picked_indices) = dec["choices"].as_array().filter(|a| !a.is_empty()) {
                let mut picked_opts = Vec::new();
                for idx_val in picked_indices {
                    if let Some(idx) = idx_val.as_u64() {
                        if let Some(opt) = opts.get(idx.saturating_sub(1) as usize) {
                            picked_opts.push(opt.clone());
                        }
                    }
                }
                return Ok(Some(picked_opts));
            }
        }
    }
    Ok(Some(opts))
}

pub(super) fn pending_draft_request_id(
    db: &Connection,
    identity: &str,
    tool: &str,
    instance: Option<&str>,
    list_version: &str,
) -> Result<Option<(String, String)>> {
    if !database::has_table(db, "chat_open_matters")? {
        return Ok(None);
    }
    let kind = kind_from_tool(tool);
    let found: Option<(String, String)> = db
        .query_row(
            "SELECT m.request_id, r.kind FROM chat_open_matters m
             JOIN chat_requests r ON r.id=m.request_id
             WHERE m.identity=?1 AND m.kind=?2 AND m.instance IS ?3
               AND m.body->>'list_version'=?4
               AND m.state IN ('open','waiting_decision')
               AND r.kind IN ('plan','question')
               AND r.state IN ('pending','deferred','item_pending','item_deferred')
             ORDER BY m.updated_ms DESC, m.seq DESC LIMIT 1",
            params![identity, kind, instance, list_version],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(found)
}
