//! M68 E1 (`O20`–`O23`, `O47`): Narrow typed domain tool `chat_project` for
//! ordinary project creation (empty managed workspace or user-supplied
//! 1-based locally selected source index), status transitions (`pause`, `resume`, `abort`),
//! safe deletion with `uid` cascade invalidation, digest-pinned `GitAction`
//! operations (`git_apply`, `git_revoke`, `git_reconcile` — never arbitrary
//! shell commands), and formal snapshot `version_restore`.
use super::*;
use crate::orchestrator::git::delivery::{Intent as GitIntent, Operation as GitOp};

const STAFFING_FIELDS: &[&str] = &[
    "mode",
    "count",
    "names",
    "people",
    "exclude",
    "position",
    "positions",
    "harness",
    "profile",
    "model",
    "effort",
    "account",
    "leader",
    "group",
];

fn flag(a: &Value, key: &str) -> Result<bool> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        _ => invalid("invalid_project_flag"),
    }
}

fn opt_trimmed<'a>(a: &'a Value, key: &str, err: &'static str) -> Result<Option<&'a str>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() || t.chars().any(char::is_control) {
                invalid(err)
            } else {
                Ok(Some(t))
            }
        }
        _ => invalid(err),
    }
}

fn resolve_target_project(call: &Call<'_>) -> Result<std::result::Result<Value, Preview>> {
    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        return Ok(Err(choices::project(&refs)?));
    }
    let Some(target) = refs.pop() else {
        return Ok(Err(Preview::Unavailable("project_not_found")));
    };
    Ok(Ok(target))
}

fn resolve_user_source_path(raw: &str) -> Result<std::path::PathBuf> {
    let path = if let Some(rest) = raw.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| Error::Request("absolute_source_required".into()))?;
        Path::new(&home).join(rest.trim_start_matches('/'))
    } else {
        Path::new(raw).to_owned()
    };
    if !path.is_absolute() || raw.chars().any(char::is_control) || raw.len() > 4096 {
        return invalid("absolute_source_required");
    }
    Ok(path)
}

fn normalize_target_ref(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return invalid("git_invalid_target_ref");
    }
    let full = if trimmed.starts_with("refs/") {
        trimmed.to_owned()
    } else {
        format!("refs/heads/{trimmed}")
    };
    let check = GitIntent {
        operation: GitOp::Merge,
        branch: "main".into(),
        target_ref: full.clone(),
    };
    check
        .validate()
        .map_err(|code| Error::Request(code.into()))?;
    Ok(full)
}

fn read_git_op_safe(db: &Connection, uid: &str, op_id: &str) -> Result<Option<Value>> {
    if !database::has_table(db, "git_operations")? {
        return Ok(None);
    }
    db.query_row(
        "SELECT state,request_id,binding,digest,created_ms,approved_ms,reserved_ms,issued_ms,
                used_ms,revoked_ms,candidate,receipt
         FROM git_operations WHERE uid=?1 AND actor='0' AND id=?2",
        params![uid, op_id],
        |r| {
            let state: String = r.get(0)?;
            let binding = stored_json(r.get(2)?)?;
            let receipt = r
                .get::<_, Option<String>>(11)?
                .map(stored_json)
                .transpose()?;
            Ok(json!({
                "operation_id": op_id,
                "project_uid": uid,
                "state": state,
                "request_id": r.get::<_, String>(1)?,
                "git_mode": binding["operation"],
                "branch": binding["branch"],
                "target_ref": binding["target_ref"],
                "repository_id": binding["repository_id"],
                "hub_id": binding["hub_id"],
                "source_commit": binding["source_commit"],
                "expected_old": binding["expected_old"],
                "checkout": binding["checkout"],
                "checkout_commit": binding["checkout_commit"],
                "digest": r.get::<_, String>(3)?,
                "created_ms": r.get::<_, i64>(4)?,
                "approved_ms": r.get::<_, Option<i64>>(5)?,
                "reserved_ms": r.get::<_, Option<i64>>(6)?,
                "issued_ms": r.get::<_, Option<i64>>(7)?,
                "used_ms": r.get::<_, Option<i64>>(8)?,
                "revoked_ms": r.get::<_, Option<i64>>(9)?,
                "candidate": r.get::<_, Option<String>>(10)?,
                "receipt": receipt,
                "needs_reconciliation": state == "issued",
            }))
        },
    )
    .optional()
    .map_err(Into::into)
}

fn count_active_runs(db: &Connection, project: &str) -> Result<usize> {
    let n: i64 = db.query_row(
        "SELECT count(*) FROM work_runs WHERE project=?1 AND ended_ms IS NULL",
        [project],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as usize)
}

fn count_in_flight_git_ops(db: &Connection, uid: &str) -> Result<usize> {
    if !database::has_table(db, "git_operations")? {
        return Ok(0);
    }
    let n: i64 = db.query_row(
        "SELECT count(*) FROM git_operations WHERE uid=?1 AND state IN ('reserved','issued')",
        [uid],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as usize)
}

fn count_unsettled_deliveries(db: &Connection, uid: &str) -> Result<usize> {
    if !database::has_table(db, "delivery_orders")? {
        return Ok(0);
    }
    let n: i64 = db.query_row(
        "SELECT count(*) FROM delivery_orders WHERE uid=?1 AND state IN ('PREPARING','ISSUED','UNCERTAIN')",
        [uid],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as usize)
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let a = call.args;
    models::check_fields(
        a,
        &[
            "action",
            "project",
            "source",
            "snapshot",
            "versioned",
            "force",
            "branch",
            "target_ref",
            "git_mode",
            "operation_id",
            "target_revision",
            "note",
            "staffing",
            "assignment_ref",
            "expected_revision",
        ],
    )?;
    let action = field(a, "action")?;
    let db = call.db;
    if action != "create"
        && (a.get("assignment_ref").is_some() || a.get("expected_revision").is_some())
    {
        return invalid("unexpected_project_create_field");
    }
    if action != "create" && !a["versioned"].is_null() {
        return invalid("unexpected_project_create_field");
    }

    match action {
        "create" => {
            for disallowed in [
                "force",
                "branch",
                "target_ref",
                "git_mode",
                "operation_id",
                "target_revision",
                "note",
            ] {
                if a.get(disallowed).is_some_and(|v| !v.is_null()) {
                    return invalid("unexpected_project_create_field");
                }
            }
            if let Some(st) = a.get("staffing").filter(|v| !v.is_null()) {
                if st["mode"] == "seats" {
                    return invalid("seats_requires_existing_project");
                }
                models::check_fields(st, STAFFING_FIELDS)?;
            }
            let snapshot = flag(a, "snapshot")?;
            let versioned = flag(a, "versioned")?;
            let has_source_arg = a.get("source").is_some_and(|v| !v.is_null());
            let user_paths = super::intake::sources(call)?;
            let use_local_source =
                has_source_arg || (!user_paths.is_empty() && a.get("project").is_none());

            if versioned && (use_local_source || snapshot) {
                return invalid("versioned_empty_requires_no_source");
            }
            if use_local_source {
                if user_paths.len() > 1 && !has_source_arg {
                    let choices: Vec<String> = user_paths
                        .iter()
                        .enumerate()
                        .map(|(i, v)| format!("{} · {v}", i + 1))
                        .collect();
                    let mut q = super::super::build_paged_question(
                        "Which local source? · 请选择本机来源",
                        choices,
                        None,
                        0,
                        false,
                    )?;
                    q["local_choices"] = json!(true);
                    return Ok(Preview::Clarify(q));
                }
                let index = integer(
                    a.get("source").or(Some(&json!(1))),
                    1,
                    32,
                    "invalid_source_index",
                )?;
                let raw = user_paths
                    .get(index as usize - 1)
                    .ok_or_else(|| Error::Request("supply_local_source".into()))?;
                let path = resolve_user_source_path(raw)?;
                let proj_name = match opt_trimmed(a, "project", "invalid_project_name")? {
                    Some(explicit) => explicit.to_owned(),
                    None => project_name(&path, &Store::query_all_projects(db)?),
                };
                validate_project_name(&proj_name)?;
                let inspect_req = json!({
                    "operation": "project_source",
                    "project": proj_name,
                    "location": path,
                    "snapshot": snapshot,
                    "source_index": index,
                });
                let inspected = &env["inspection"];
                if !inspected.is_object() {
                    return Ok(Preview::Inspect(inspect_req));
                }
                if inspected["request"] != inspect_req {
                    return conflict("project_source_changed");
                }
                if let Some(reason) = inspected["unavailable"].as_str() {
                    return Ok(Preview::Unavailable(match reason {
                        "project_already_exists" => "project_already_exists",
                        "unclaimed_project_workspace" => "unclaimed_project_workspace",
                        "snapshot_protected_source" => "snapshot_protected_source",
                        "source_not_directory" => "source_not_directory",
                        "source_requires_git_commit" => "source_requires_git_commit",
                        _ => "invalid_project_source",
                    }));
                }
                let canonical_loc = field(inspected, "canonical_location")?;
                project_imports::available(db, &proj_name, canonical_loc)?;
                let is_git_repo = inspected["is_git_repo"] == true;
                let has_head = inspected["has_head"] == true;
                let dirty_count = inspected["dirty_count"].as_u64().unwrap_or(0);
                let writes_source = snapshot && (!is_git_repo || !has_head || dirty_count > 0);
                let mut plan_obj = json!({
                    "kind": "project",
                    "action": "create",
                    "workspace_mode": "local_git_hub",
                    "project": proj_name,
                    "source_index": index,
                    "location": canonical_loc,
                    "snapshot": snapshot,
                    "source_summary": {
                        "is_git_repo": is_git_repo,
                        "has_head": has_head,
                        "dirty_count": dirty_count,
                        "writes_source": writes_source,
                    },
                    "auto_run": false,
                });
                if let Some(st) = a.get("staffing").filter(|v| v.is_object()) {
                    let mut carried = st.clone();
                    carried["project"] = json!(proj_name);
                    plan_obj["pending_staffing"] = carried;
                }
                Ok(Preview::Plan(plan_obj))
            } else {
                if snapshot {
                    return invalid("snapshot_flag_requires_local_source");
                }
                let proj_name = opt_trimmed(a, "project", "missing_project_name")?
                    .ok_or_else(|| Error::Request("missing_project_name".into()))?
                    .to_owned();
                validate_project_name(&proj_name)?;
                // Only an approved retry can reclaim its exact private reservation.
                let retry = (versioned
                    && prior["state"] == "executing"
                    && prior["effect"]["project"] == proj_name
                    && prior["effect"]["workspace_mode"] == "managed_snapshot")
                    .then(|| field(prior, "id").map(crate::snapshot::empty_import_key))
                    .transpose()?;
                project_imports::available_except_snapshot(db, &proj_name, "", retry.as_deref())?;
                let inspect_req = json!({
                    "operation": "project_create_check",
                    "project": proj_name,
                });
                let inspected = &env["inspection"];
                if !inspected.is_object() {
                    return Ok(Preview::Inspect(inspect_req));
                }
                if inspected["request"] != inspect_req {
                    return conflict("project_create_check_changed");
                }
                if inspected["workspace_clear"] != true {
                    return Ok(Preview::Unavailable("unclaimed_project_workspace"));
                }
                let mut plan_obj = json!({
                    "kind": "project",
                    "action": "create",
                    "workspace_mode": if versioned { "managed_snapshot" } else { "managed_empty" },
                    "project": proj_name,
                    "snapshot": false,
                    "source_summary": {
                        "managed_origin": !versioned,
                        "writes_source": false,
                    },
                    "auto_run": false,
                });
                if let Some(st) = a.get("staffing").filter(|v| v.is_object()) {
                    let mut carried = st.clone();
                    carried["project"] = json!(proj_name);
                    plan_obj["pending_staffing"] = carried;
                }
                Ok(Preview::Plan(plan_obj))
            }
        }

        "pause" | "resume" | "abort" => {
            for disallowed in [
                "source",
                "snapshot",
                "force",
                "branch",
                "target_ref",
                "git_mode",
                "operation_id",
                "target_revision",
                "staffing",
            ] {
                if a.get(disallowed).is_some_and(|v| !v.is_null()) {
                    return invalid("unexpected_project_status_field");
                }
            }
            let target = match resolve_target_project(call)? {
                Ok(t) => t,
                Err(stop) => return Ok(stop),
            };
            let proj_name = field(&target, "project")?.to_owned();
            let uid = field(&target, "instance")?.to_owned();
            if prior["state"] == "executing"
                && prior["effect"]["target"]["instance"].as_str() != Some(uid.as_str())
            {
                return conflict("stale_project_instance");
            }
            let p = Store::query_project(db, &proj_name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if migration_pending(db, &proj_name)? {
                return Ok(Preview::Unavailable("migration_paused"));
            }
            let next_status = match action {
                "pause" => {
                    if p.status == "paused" {
                        return Ok(Preview::Unavailable("project_already_paused"));
                    }
                    if p.status != "active" {
                        return Ok(Preview::Unavailable("project_aborted"));
                    }
                    "paused"
                }
                "resume" => {
                    if p.status == "active" {
                        return Ok(Preview::Unavailable("project_already_active"));
                    }
                    if p.status != "paused" {
                        return Ok(Preview::Unavailable("project_aborted"));
                    }
                    "active"
                }
                _ => {
                    if p.status == "aborted" {
                        return Ok(Preview::Unavailable("project_already_aborted"));
                    }
                    if !matches!(p.status.as_str(), "active" | "paused") {
                        return Ok(Preview::Unavailable("inactive_project"));
                    }
                    "aborted"
                }
            };
            let b = Board::load(db, &p)?;
            let active_runs = count_active_runs(db, &proj_name)?;
            let active_dispatch = b.dispatch.summary(&b).unwrap_or(Value::Null);
            let open_orders = b
                .orders
                .iter()
                .filter(|o| !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED"))
                .count();
            let ready_orders = b.orders.iter().filter(|o| o.state == "READY").count();
            let unstarted_open_orders = b
                .orders
                .iter()
                .filter(|o| {
                    o.run.is_none() && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                })
                .count();
            let unsettled_deliveries = count_unsettled_deliveries(db, &uid)?;
            let in_flight_git_ops = count_in_flight_git_ops(db, &uid)?;
            let note = opt_trimmed(a, "note", "invalid_project_note")?.map(str::to_owned);

            let may_start_work = action == "resume"
                && (b.automatic || active_dispatch.is_object() || !p.members.is_empty());
            let mut plan_obj = json!({
                "kind": "project",
                "action": action,
                "target": {
                    "project": proj_name,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                    "project_kind": if p.snapshot_id.is_some() { "snapshot" } else { "git_hub" },
                    "automatic": if action == "resume" { b.automatic } else { false },
                    "active_dispatch": if action == "resume" { active_dispatch.clone() } else { Value::Null },
                },
                "before_status": p.status,
                "after_status": next_status,
                "impact": {
                    "resident_members_count": p.members.len(),
                    "seated_members_count": b.seats.len(),
                    "active_runs_count": active_runs,
                    "open_orders_count": open_orders,
                    "ready_orders_count": ready_orders,
                    "cancels_unstarted_orders_count": if action == "abort" { unstarted_open_orders } else { 0 },
                    "unsettled_deliveries_count": unsettled_deliveries,
                    "in_flight_git_ops_count": in_flight_git_ops,
                    "automatic_scheduling": b.automatic,
                    "affected_dispatch": active_dispatch,
                    "irreversible": action == "abort",
                    "scope_distinction": match action {
                        "pause" => "pauses_project_and_residents",
                        "resume" => "resumes_paused_project_to_active",
                        _ => "irreversibly_aborts_project_cancels_open_orders_stops_residents",
                    },
                },
                "execution_impact": {
                    "may_start_work": may_start_work,
                },
            });
            if let Some(n) = note {
                plan_obj["note"] = json!(n);
            }
            Ok(Preview::Plan(plan_obj))
        }

        "delete" => {
            for disallowed in [
                "source",
                "snapshot",
                "branch",
                "target_ref",
                "git_mode",
                "operation_id",
                "target_revision",
                "staffing",
            ] {
                if a.get(disallowed).is_some_and(|v| !v.is_null()) {
                    return invalid("unexpected_project_delete_field");
                }
            }
            let force = flag(a, "force")?;
            let target = match resolve_target_project(call)? {
                Ok(t) => t,
                Err(stop) => return Ok(stop),
            };
            let proj_name = field(&target, "project")?.to_owned();
            let uid = field(&target, "instance")?.to_owned();
            if prior["state"] == "executing"
                && prior["effect"]["target"]["instance"].as_str() != Some(uid.as_str())
            {
                return conflict("stale_project_instance");
            }
            let p = Store::query_project(db, &proj_name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let b = Board::load(db, &p)?;

            if let Err(e) = crate::store::git_operations::check_deletion(db, &proj_name) {
                return Ok(Preview::Unavailable(match e.code() {
                    "migration_paused" => "migration_paused",
                    _ => "git_target_in_flight",
                }));
            }
            if count_active_runs(db, &proj_name)? > 0 {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            if let Err(e) = dry_run(db, || {
                crate::store::work::prepare_delivery_deletion(db, &p)?;
                crate::store::work::prepare_meeting_deletion(db, &p)
            }) {
                return Ok(Preview::Unavailable(match e.code() {
                    "unsettled_delivery" => "unsettled_delivery",
                    _ => "project_deletion_blocked",
                }));
            }
            if !force && !p.members.is_empty() {
                return Ok(Preview::Unavailable(
                    "project_has_active_members_requires_force",
                ));
            }
            if !force && b.enabled {
                return Ok(Preview::Unavailable(
                    "project_has_work_board_requires_force",
                ));
            }

            let open_orders = b
                .orders
                .iter()
                .filter(|o| !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED"))
                .count();
            let note = opt_trimmed(a, "note", "invalid_project_note")?.map(str::to_owned);
            let mut plan_obj = json!({
                "kind": "project",
                "action": "delete",
                "force": force,
                "target": {
                    "project": proj_name,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                    "project_kind": if p.snapshot_id.is_some() { "snapshot" } else { "git_hub" },
                    "automatic": false,
                },
                "impact": {
                    "board_enabled": b.enabled,
                    "resident_members_count": p.members.len(),
                    "seated_members_count": b.seats.len(),
                    "total_orders_count": b.orders.len(),
                    "open_orders_count": open_orders,
                    "removes_managed_workspace": !p.hub_git_path.is_empty(),
                    "preserves_agent_identities": true,
                    "invalidates_old_instance_references": true,
                    "irreversible": true,
                },
            });
            if let Some(n) = note {
                plan_obj["note"] = json!(n);
            }
            Ok(Preview::Plan(plan_obj))
        }

        "git_apply" => {
            for disallowed in [
                "source",
                "snapshot",
                "force",
                "operation_id",
                "target_revision",
                "staffing",
            ] {
                if a.get(disallowed).is_some_and(|v| !v.is_null()) {
                    return invalid("unexpected_git_apply_field");
                }
            }
            let target = match resolve_target_project(call)? {
                Ok(t) => t,
                Err(stop) => return Ok(stop),
            };
            let proj_name = field(&target, "project")?.to_owned();
            let uid = field(&target, "instance")?.to_owned();
            if prior["state"] == "executing"
                && prior["effect"]["target"]["instance"].as_str() != Some(uid.as_str())
            {
                return conflict("stale_project_instance");
            }
            let p = Store::query_project(db, &proj_name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if p.snapshot_id.is_some() || p.hub_git_path.is_empty() {
                return Ok(Preview::Unavailable("snapshot_requires_version_delivery"));
            }
            if p.status == "aborted" {
                return Ok(Preview::Unavailable("project_aborted"));
            }
            if migration_pending(db, &proj_name)? {
                return Ok(Preview::Unavailable("migration_paused"));
            }
            let branch = opt_trimmed(a, "branch", "git_invalid_source_branch")?
                .ok_or_else(|| Error::Request("git_invalid_source_branch".into()))?
                .to_owned();
            let raw_target = opt_trimmed(a, "target_ref", "git_invalid_target_ref")?
                .ok_or_else(|| Error::Request("git_invalid_target_ref".into()))?;
            let target_ref = normalize_target_ref(raw_target)?;
            let requested_mode = match opt_trimmed(a, "git_mode", "invalid_git_mode")? {
                None => None,
                Some("create_branch") => Some("create_branch"),
                Some("merge") => Some("merge"),
                Some(_) => return invalid("invalid_git_mode"),
            };
            // Validate source branch syntax via typed GitIntent (never shell args).
            GitIntent {
                operation: GitOp::Merge,
                branch: branch.clone(),
                target_ref: target_ref.clone(),
            }
            .validate()
            .map_err(|code| Error::Request(code.into()))?;

            let inspect_req = json!({
                "operation": "project_git_review",
                "project": proj_name,
                "instance": uid,
                "branch": branch,
                "target_ref": target_ref,
                "git_mode": requested_mode,
            });
            let inspected = &env["inspection"];
            if !inspected.is_object() {
                return Ok(Preview::Inspect(inspect_req));
            }
            if inspected["request"] != inspect_req {
                return conflict("git_inspection_changed");
            }
            if let Some(reason) = inspected["unavailable"].as_str() {
                return Ok(Preview::Unavailable(match reason {
                    "snapshot_requires_version_delivery" => "snapshot_requires_version_delivery",
                    "git_target_exists" => "git_target_exists",
                    "git_target_missing" => "git_target_missing",
                    "git_already_integrated" => "git_already_integrated",
                    "git_target_checked_out" => "git_target_checked_out",
                    "git_checkout_detached" => "git_checkout_detached",
                    "git_linked_worktrees_unsupported" => "git_linked_worktrees_unsupported",
                    "git_source_changed" => "git_source_changed",
                    "git_repository_changed" => "git_repository_changed",
                    _ => "git_review_unavailable",
                }));
            }
            let b = Board::load(db, &p)?;
            let git_review = &inspected["review"];
            Ok(Preview::Plan(json!({
                "kind": "project",
                "action": "git_apply",
                "target": {
                    "project": proj_name,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                    "project_kind": "git_hub",
                    "automatic": false,
                },
                "git": {
                    "git_mode": git_review["git_mode"],
                    "branch": git_review["branch"],
                    "target_ref": git_review["target_ref"],
                    "source_commit": git_review["source_commit"],
                    "expected_old": git_review["expected_old"],
                    "checkout": git_review["checkout"],
                    "checkout_commit": git_review["checkout_commit"],
                    "repository_id": git_review["repository_id"],
                    "hub_id": git_review["hub_id"],
                    "digest": git_review["digest"],
                },
            })))
        }

        "git_revoke" | "git_reconcile" => {
            for disallowed in [
                "source",
                "snapshot",
                "force",
                "branch",
                "target_ref",
                "git_mode",
                "target_revision",
                "staffing",
            ] {
                if a.get(disallowed).is_some_and(|v| !v.is_null()) {
                    return invalid("unexpected_git_operation_field");
                }
            }
            let target = match resolve_target_project(call)? {
                Ok(t) => t,
                Err(stop) => return Ok(stop),
            };
            let proj_name = field(&target, "project")?.to_owned();
            let uid = field(&target, "instance")?.to_owned();
            if prior["state"] == "executing"
                && prior["effect"]["target"]["instance"].as_str() != Some(uid.as_str())
            {
                return conflict("stale_project_instance");
            }
            let p = Store::query_project(db, &proj_name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let op_id = opt_trimmed(a, "operation_id", "missing_git_operation_id")?
                .ok_or_else(|| Error::Request("missing_git_operation_id".into()))?
                .to_owned();
            let Some(op) = read_git_op_safe(db, &uid, &op_id)? else {
                return Ok(Preview::Unavailable("git_operation_not_found"));
            };
            if action == "git_revoke" {
                if op["issued_ms"].is_number()
                    || matches!(op["state"].as_str(), Some("issued" | "applied"))
                {
                    return Ok(Preview::Unavailable("git_write_already_issued"));
                }
                if op["state"] == "revoked" {
                    return Ok(Preview::Unavailable("git_operation_already_revoked"));
                }
            }
            let b = Board::load(db, &p)?;
            Ok(Preview::Plan(json!({
                "kind": "project",
                "action": action,
                "target": {
                    "project": proj_name,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                    "project_kind": if p.snapshot_id.is_some() { "snapshot" } else { "git_hub" },
                    "automatic": false,
                },
                "git": op,
            })))
        }

        "version_restore" => {
            for disallowed in [
                "source",
                "snapshot",
                "force",
                "branch",
                "target_ref",
                "git_mode",
                "operation_id",
                "staffing",
            ] {
                if a.get(disallowed).is_some_and(|v| !v.is_null()) {
                    return invalid("unexpected_version_restore_field");
                }
            }
            let target = match resolve_target_project(call)? {
                Ok(t) => t,
                Err(stop) => return Ok(stop),
            };
            let proj_name = field(&target, "project")?.to_owned();
            let uid = field(&target, "instance")?.to_owned();
            if prior["state"] == "executing"
                && prior["effect"]["target"]["instance"].as_str() != Some(uid.as_str())
            {
                return conflict("stale_project_instance");
            }
            let p = Store::query_project(db, &proj_name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            let b = Board::load(db, &p)?;
            if p.snapshot_id.is_none()
                || p.status != "active"
                || !b.enabled
                || migration_pending(db, &proj_name)?
            {
                return Ok(Preview::Unavailable("requires_active_snapshot_project"));
            }
            if count_active_runs(db, &proj_name)? > 0 || b.orders.iter().any(|o| o.run.is_some()) {
                return Ok(Preview::Unavailable("active_work_run"));
            }
            let current = promotion::head(db, &uid)?;
            let cur_rev = current["revision"]
                .as_i64()
                .ok_or_else(|| Error::Conflict("invalid_project_version".into()))?;
            let target_rev = integer(
                a.get("target_revision"),
                1,
                i64::MAX,
                "invalid_target_revision",
            )?;
            if target_rev >= cur_rev {
                return Ok(Preview::Unavailable("invalid_restore_target"));
            }
            let old = match promotion::get(db, &uid, target_rev) {
                Ok(v) => v,
                Err(e) if e.code() == "version_not_found" => {
                    return Ok(Preview::Unavailable("version_not_found"));
                }
                Err(e) => return Err(e),
            };
            let to_snap = field(&old, "snapshot_id")?.to_owned();
            let snap_rec = snapshots::record(db, &uid, &to_snap)?;
            if old["root"] != json!(snap_rec.root) {
                return Ok(Preview::Unavailable("invalid_restore_target"));
            }
            let note = opt_trimmed(a, "note", "invalid_project_note")?
                .unwrap_or("Restore formal snapshot revision")
                .to_owned();
            let req_template = json!({
                "action": "version.restore",
                "expected_instance": uid,
                "version": b.version,
                "revision": cur_rev,
                "target_revision": target_rev,
                "snapshot_id": to_snap,
                "note": note,
            });
            let mut check_req = req_template.clone();
            check_req["request_id"] = json!("chat-preview-vrestore");
            dry_run(db, || {
                promotion::execute(db, &proj_name, &uid, &check_req, None)
            })?;
            let active_dispatch = b.dispatch.summary(&b).unwrap_or(Value::Null);

            Ok(Preview::Plan(json!({
                "kind": "project",
                "action": "version_restore",
                "target": {
                    "project": proj_name,
                    "instance": uid,
                    "status": p.status,
                    "version": b.version,
                    "project_kind": "snapshot",
                    "automatic": b.automatic,
                    "active_dispatch": active_dispatch,
                },
                "restore": {
                    "current_revision": cur_rev,
                    "new_revision": cur_rev + 1,
                    "target_revision": target_rev,
                    "from_snapshot_id": current["snapshot_id"],
                    "from_root": current["root"],
                    "to_snapshot_id": to_snap,
                    "to_root": snap_rec.root,
                    "approved_revision": old["approved_revision"],
                    "target_action": old["action"],
                    "note": note,
                },
                "input": req_template,
            })))
        }

        _ => invalid("invalid_project_action"),
    }
}

pub(in crate::store) fn verify_executing_chat_plan(
    tx: &Transaction<'_>,
    req_id: &str,
) -> Result<()> {
    if !database::has_table(tx, "chat_requests")? {
        return conflict("inactive_plan");
    }
    let ok: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM chat_requests
            WHERE id=?1 AND kind='plan' AND state='executing'
              AND json_extract(decision,'$.decision')='approve'
        )",
        [req_id],
        |r| r.get(0),
    )?;
    if !ok {
        return conflict("inactive_plan");
    }
    Ok(())
}

pub(in crate::store) fn record_chat_plan_step(
    tx: &Transaction<'_>,
    req_id: &str,
    step_name: &str,
    body: &Value,
) -> Result<()> {
    if database::has_table(tx, "chat_plan_steps")? {
        tx.execute(
            "INSERT OR REPLACE INTO chat_plan_steps VALUES(?1,?2,?3,?4)",
            params![req_id, step_name, body.to_string(), now_ms()],
        )?;
    }
    Ok(())
}

pub(in crate::store) fn read_chat_plan_step(
    conn: &Connection,
    req_id: &str,
    step_name: &str,
) -> Result<Option<Value>> {
    if !database::has_table(conn, "chat_plan_steps")? {
        return Ok(None);
    }
    conn.query_row(
        "SELECT body FROM chat_plan_steps WHERE request=?1 AND step=?2",
        params![req_id, step_name],
        |r| stored_json(r.get(0)?),
    )
    .optional()
    .map_err(Into::into)
}

pub(in crate::store) fn delete_chat_plan_step(
    tx: &Transaction<'_>,
    req_id: &str,
    step_name: &str,
) -> Result<()> {
    if database::has_table(tx, "chat_plan_steps")? {
        tx.execute(
            "DELETE FROM chat_plan_steps WHERE request=?1 AND step=?2",
            params![req_id, step_name],
        )?;
    }
    Ok(())
}

pub(in crate::store) fn record_project_plan_step(
    tx: &Transaction<'_>,
    req_id: &str,
    body: &Value,
) -> Result<()> {
    if body["action"] == "create"
        && database::has_table(tx, "chat_requests")?
        && tx
            .prepare(
                "SELECT 1 FROM chat_requests WHERE id=? AND body->>'assignment_ref' IS NOT NULL",
            )?
            .exists([req_id])?
    {
        // The native transaction is the only writer of linked creation proof.
        register(tx, req_id, "project", body)?;
        return crate::store::work::assignment::creation::recorded(tx, req_id, body);
    }
    record_chat_plan_step(tx, req_id, "project", body)
}

pub(in crate::store) fn invalidate_deleted_project_records(
    tx: &Transaction<'_>,
    project: &str,
    uid: &str,
    keep_request_id: &str,
) -> Result<()> {
    let now = now_ms();
    let mut stmt = tx.prepare(
        "SELECT id, turn FROM chat_requests
         WHERE id != ?1 AND state IN ('pending','deferred','item_pending','item_deferred')
           AND (body->>'$.effect.target.instance' = ?2
                OR body->>'$.resource.instance' = ?2
                OR body->>'$.resource.topic_instance' = ?2)",
    )?;
    let stale_reqs: Vec<(String, Option<String>)> = stmt
        .query_map(params![keep_request_id, uid], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (rid, turn_opt) in stale_reqs {
        tx.execute(
            "UPDATE chat_requests SET state='obsolete' WHERE id=?1 AND state IN ('pending','deferred','item_pending','item_deferred')",
            [&rid],
        )?;
        if let Some(tid) = turn_opt {
            tx.execute(
                "UPDATE personal_turns
                 SET status='interrupted', updated_ms=?1,
                     body=json_set(json_remove(body,'$.waiting'),'$.reason','stale_project_instance')
                 WHERE request_id=?2 AND status='waiting' AND body->>'waiting'=?3",
                params![now, tid, rid],
            )?;
        }
    }
    tx.execute(
        "UPDATE chat_requests
         SET state='revoked'
         WHERE id != ?1 AND state='allowed_session'
           AND (body->>'$.resource.instance' = ?2
                OR body->>'$.resource.topic_instance' = ?2)",
        params![keep_request_id, uid],
    )?;
    if database::has_table(tx, "chat_open_matters")? {
        tx.execute(
            "UPDATE chat_open_matters
             SET state='cancelled',
                 body=json_set(body,'$.last_reason','project_deleted'),
                 updated_ms=?1
             WHERE instance=?2
               AND coalesce(request_id,'') != ?3
               AND state IN ('open','waiting_decision')",
            params![now, uid, keep_request_id],
        )?;
    }
    let _ = project;
    Ok(())
}

/// Reconcile an already-executed `version_restore` (via `update_version`) or
/// an async `project_done` completion from `ControlPlaneHandle::execute_chat_project_job`.
pub(super) fn finish(
    tx: &Transaction<'_>,
    r: &Value,
    req: &Value,
) -> Result<Option<ControlOutcome>> {
    if r["tool"] != "chat_project" {
        return Ok(None);
    }
    let id = field(r, "id")?;
    let e = &r["effect"];
    let action = field(e, "action")?;

    if let Some(saved) = step(tx, id, "project")? {
        if action == "create" && r["assignment_ref"].is_string() {
            crate::store::work::assignment::creation::attach(tx, id)?;
        }
        if action == "delete" {
            let project = field(&e["target"], "project")?;
            let uid = field(&e["target"], "instance")?;
            invalidate_deleted_project_records(tx, project, uid, id)?;
        }
        return Ok(Some(ControlOutcome::plain(saved)));
    }

    if action == "version_restore" {
        let project = field(&e["target"], "project")?;
        let uid = field(&e["target"], "instance")?;
        let mut vreq = e["input"].clone();
        let req_key = format!("chat-{id}-vrestore");
        vreq["request_id"] = json!(req_key);
        let Some(reply) = replay(tx, project, "0", &req_key, &vreq)? else {
            return Ok(None);
        };
        lookup::project_ref(tx, project, uid)?;
        let step_val = json!({
            "kind": "project",
            "action": "version_restore",
            "project": project,
            "instance": uid,
            "revision": reply["revision"],
            "target_revision": reply["target_revision"],
            "approved_revision": reply["approved_revision"],
            "snapshot_id": reply["snapshot_id"],
            "changed_count": reply["changed_count"],
            "board_version": reply["version"],
        });
        register(tx, id, "project", &step_val)?;
        return Ok(Some(ControlOutcome::plain(step_val)));
    }

    if !req["project_done"].is_object() {
        // Reconcile interrupted git_apply if `git_operations` already recorded `chat-{id}-git`.
        if action == "git_apply" {
            let uid = field(&e["target"], "instance")?;
            let project = field(&e["target"], "project")?;
            let req_key = format!("chat-{id}-git");
            if database::has_table(tx, "git_operations")? {
                let op_id: Option<String> = tx
                    .query_row(
                        "SELECT id FROM git_operations WHERE uid=?1 AND actor='0' AND request_id=?2",
                        params![uid, req_key],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(oid) = op_id {
                    if let Some(op) = read_git_op_safe(tx, uid, &oid)? {
                        if matches!(op["state"].as_str(), Some("applied" | "issued")) {
                            let uncertain = op["state"] == "issued";
                            let mut step_val = json!({
                                "kind": "project",
                                "action": "git_apply",
                                "project": project,
                                "instance": uid,
                                "operation_id": oid,
                                "status": if uncertain { "ISSUED" } else { "APPLIED" },
                                "git_state": op["state"],
                                "git_mode": op["git_mode"],
                                "branch": op["branch"],
                                "target_ref": op["target_ref"],
                                "candidate": op["candidate"],
                                "digest": op["digest"],
                                "confirmed": !uncertain,
                            });
                            if uncertain {
                                step_val["reconcile_required"] = json!(true);
                            }
                            register(tx, id, "project", &step_val)?;
                            return Ok(Some(ControlOutcome::plain(step_val)));
                        }
                    }
                }
            }
        } else if action == "git_revoke" {
            let uid = field(&e["target"], "instance")?;
            let project = field(&e["target"], "project")?;
            let oid = field(&e["git"], "operation_id")?;
            if let Some(op) = read_git_op_safe(tx, uid, oid)? {
                if op["state"] == "revoked" {
                    let step_val = json!({
                        "kind": "project",
                        "action": "git_revoke",
                        "project": project,
                        "instance": uid,
                        "operation_id": oid,
                        "status": "REVOKED",
                        "git_state": "revoked",
                    });
                    register(tx, id, "project", &step_val)?;
                    return Ok(Some(ControlOutcome::plain(step_val)));
                }
            }
        }
        return Ok(None);
    }

    let done = &req["project_done"];
    if done["request_id"].as_str() != Some(id) || done["action"].as_str() != Some(action) {
        return conflict("project_receipt_mismatch");
    }

    if action == "create" && r["assignment_ref"].is_string() {
        return conflict("creation_receipt_required");
    }
    let mut result_val = done["result"].clone();
    if action == "delete" {
        let project = field(&e["target"], "project")?;
        let uid = field(&e["target"], "instance")?;
        invalidate_deleted_project_records(tx, project, uid, id)?;
    } else if action == "create" && e["pending_staffing"].is_object() {
        let mut carried = e["pending_staffing"].clone();
        carried["project"] = result_val["project"].clone();
        result_val["pending_staffing"] = carried;
    }

    register(tx, id, "project", &result_val)?;
    Ok(Some(ControlOutcome::plain(result_val)))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    let e = &r["effect"];
    let action = field(e, "action")?;

    if let Some(saved) = step(tx, id, "project")? {
        return Ok(ControlOutcome::plain(saved));
    }

    if action == "version_restore" {
        let project = field(&e["target"], "project")?;
        let mut vreq = e["input"].clone();
        vreq["request_id"] = json!(format!("chat-{id}-vrestore"));
        return Ok(ControlOutcome::plain(json!({
            "promote": {
                "project": project,
                "request": vreq,
            }
        })));
    }

    let job = match action {
        "create" => json!({
            "request_id": id,
            "action": "create",
            "workspace_mode": e["workspace_mode"],
            "project": e["project"],
            "location": e["location"],
            "snapshot": e["snapshot"] == true,
            "pending_staffing": e["pending_staffing"],
        }),
        "pause" | "resume" | "abort" => json!({
            "request_id": id,
            "action": action,
            "project": e["target"]["project"],
            "expected_instance": e["target"]["instance"],
            "expected_board_version": e["target"]["version"],
            "expected_residents": e["impact"]["resident_members_count"],
            "expected_active_runs": e["impact"]["active_runs_count"],
            "before_status": e["before_status"],
            "after_status": e["after_status"],
        }),
        "delete" => json!({
            "request_id": id,
            "action": "delete",
            "project": e["target"]["project"],
            "expected_instance": e["target"]["instance"],
            "expected_status": e["target"]["status"],
            "expected_board_version": e["target"]["version"],
            "expected_residents": e["impact"]["resident_members_count"],
            "force": e["force"] == true,
        }),
        "git_apply" => json!({
            "request_id": id,
            "action": "git_apply",
            "project": e["target"]["project"],
            "expected_instance": e["target"]["instance"],
            "git_request_id": format!("chat-{id}-git"),
            "git_mode": e["git"]["git_mode"],
            "branch": e["git"]["branch"],
            "target_ref": e["git"]["target_ref"],
            "digest": e["git"]["digest"],
        }),
        "git_revoke" | "git_reconcile" => json!({
            "request_id": id,
            "action": action,
            "project": e["target"]["project"],
            "expected_instance": e["target"]["instance"],
            "operation_id": e["git"]["operation_id"],
        }),
        _ => return invalid("invalid_project_action"),
    };
    let _ = tx;
    Ok(ControlOutcome::plain(json!({"project_job": job})))
}
