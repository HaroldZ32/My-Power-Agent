//! A request checkpoints the same assignment. It never changes the grant.
//! Decisions bind the exact applicant, requirement, inputs and saved delivery.
use super::*;
use crate::snapshot::includes;

fn inputs(board: &Board, o: &Order) -> Result<Value> {
    let mut rows = Vec::new();
    for key in &o.depends_on {
        let d = &board.orders[board.index(key)?];
        rows.push(json!([d.id, d.version, d.state, d.commit, d.snapshot_id]));
    }
    Ok(json!(rows))
}

pub(super) fn request(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    id: &str,
    run: &str,
    reply: &Value,
) -> Result<()> {
    let i = b.index(id)?;
    let o = &b.orders[i];
    if !b.enabled
        || b.leader(actor)
        || !o.owned_by(actor)
        || o.state != "RUNNING"
        || o.verifying.is_some()
        || o.git_check.is_some()
        || o.integration_check.is_some()
        || o.resolution.is_some()
        || reply.get("actions").is_some()
        || reply.get("commit").is_some()
    {
        return invalid("scope_request_requires_member");
    }
    let parent = o
        .parent
        .clone()
        .ok_or_else(|| Error::Request("scope_request_requires_member".into()))?;
    let root = &b.orders[b.index(&parent)?];
    if o.read_only || root.read_only || root.planning {
        return conflict("read_only_assignment");
    }
    let paths = runs::grants(reply, None)?;
    if paths.is_empty() || paths.iter().all(|path| includes(&o.write_paths, path)) {
        return invalid("scope_already_available");
    }
    execution_scope::check_plan(root, &paths)?;
    let needs_user = runs::validate_grants(&paths, Some(root)).is_err();
    let reason = field(reply, "reason")?;
    let uid = knowledge::uid(db, &p.name)?;
    let baseline = if p.snapshot_id.is_some() {
        let claim = &runs::inspect(db, &uid, run)?["claim"];
        json!({"snapshot":claim["baseline"],"revision":claim["revision"]})
    } else {
        let sha: Option<String> = db.query_row(
            "SELECT host->>'workspace_commit' FROM run_environments WHERE run=?",
            [run],
            |r| r.get(0),
        )?;
        json!({"commit":reply["_scope_head"].as_str().or(sha.as_deref()),"base":sha})
    };
    let mut requested = o.write_paths.clone();
    for path in paths {
        if !includes(&requested, &path) {
            requested.retain(|old| !includes(std::slice::from_ref(&path), old));
            requested.push(path);
        }
    }
    if requested.len() > 128 {
        return invalid("invalid_write_paths");
    }
    let request = json!({"scope_id":mint_random_hex(16)?,"status":"pending","run":run,"instance":uid,
        "owner":actor,"appointment":b.appointments.get(actor),"version":o.version+1,
        "root_revision":meetings::requirement(root)["revision"],"baseline":baseline,
        "inputs":inputs(b,o)?,"checkpoint":o.snapshot_id,"reason":reason,
        "previous":o.write_paths,"write_paths":requested,"requires_user":needs_user,
        "extend_goal":runs::validate_grants(&requested,Some(root)).is_err(),"created_ms":now_ms()});
    let o = &mut b.orders[i];
    o.scope_request = request;
    o.version += 1;
    o.pending = false;
    o.state = "WAITING".into();
    o.note = reason.into();
    if !needs_user {
        b.wake_parent(&parent);
    }
    Ok(())
}

pub(in crate::store::work) fn current(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    o: &Order,
) -> Result<bool> {
    let req = &o.scope_request;
    if o.read_only
        || req["instance"] != knowledge::uid(db, &p.name)?
        || req["owner"] != o.owner
        || !o.owner_verified
        || req["appointment"] != json!(b.appointments.get(&o.owner))
        || req["checkpoint"] != json!(o.snapshot_id)
        || req["inputs"] != inputs(b, o)?
    {
        return Ok(false);
    }
    if let Some(head) = &p.snapshot_id {
        let revision: i64 = db.query_row(
            "SELECT revision FROM snapshot_projects WHERE uid=?",
            [field(req, "instance")?],
            |r| r.get(0),
        )?;
        if req["baseline"]["snapshot"] != *head || req["baseline"]["revision"] != revision {
            return Ok(false);
        }
    } else if req["baseline"]["snapshot"].is_string() {
        return Ok(false);
    }
    Ok(true)
}

pub(in crate::store::work) fn decide(
    db: &Connection,
    p: &ProjectRecord,
    b: &mut Board,
    actor: &str,
    req: &Value,
) -> Result<Value> {
    let id = field(req, "id")?;
    let i = b.index(id)?;
    let o = &b.orders[i];
    let prompt = &o.scope_request;
    let user = actor == "0";
    if !b.enabled
        || p.status != "active"
        || (!user && !b.leader(actor))
        || o.state != "WAITING"
        || o.run.is_some()
        || prompt["status"] != "pending"
        || prompt["scope_id"] != field(req, "scope_id")?
        || prompt["version"] != o.version
    {
        return conflict("stale_scope_request");
    }
    let parent = o
        .parent
        .clone()
        .ok_or_else(|| Error::Request("missing_parent".into()))?;
    let root_idx = b.index(&parent)?;
    let root = &b.orders[root_idx];
    let approve = req["approve"]
        .as_bool()
        .ok_or_else(|| Error::Request("missing_scope_decision".into()))?;
    let note = field(req, "note")?.to_owned();
    if !user && prompt["requires_user"] == true {
        return conflict("scope_requires_user");
    }
    if approve {
        // Existing pending requests must also respect the current ceilings.
        if o.read_only || root.read_only || root.planning {
            return conflict("read_only_assignment");
        }
        if !current(db, p, b, o)?
            || prompt["root_revision"] != meetings::requirement(root)["revision"]
            || !o.meeting_waits.is_empty()
            || !o.staffing_waits.is_empty()
            || !o.issues.is_empty()
            || !matches!(root.state.as_str(), "WAITING" | "READY" | "RUNNING")
        {
            return conflict("scope_baseline_changed");
        }
        let paths = runs::grants(prompt, None)?;
        execution_scope::check_plan(root, &paths)?;
        if runs::validate_grants(&paths, Some(root)).is_err() {
            if !user || req["extend_goal"] != true {
                return conflict("scope_requires_goal_approval");
            }
            if root.run.is_some() {
                return conflict("active_work_run");
            }
            let mut ceiling = root.write_paths.clone();
            for path in &paths {
                if !includes(&ceiling, path) {
                    ceiling.retain(|prior| !includes(std::slice::from_ref(path), prior));
                    ceiling.push(path.clone());
                }
            }
            if ceiling.len() > 128 {
                return invalid("invalid_write_paths");
            }
            let root = &mut b.orders[root_idx];
            root.write_paths = ceiling;
            root.version += 1;
            root.decisions.clear();
        }
        b.orders[i].write_paths = paths;
        b.orders[i].decisions.clear();
    }
    let o = &mut b.orders[i];
    o.scope_request["status"] = json!(if approve { "approved" } else { "declined" });
    o.scope_request["decided_by"] = json!(actor);
    o.scope_request["decided_ms"] = json!(now_ms());
    o.scope_request["decision"] = json!(note);
    o.note = note;
    o.state = "READY".into();
    o.version += 1;
    Ok(json!({"id":id,"scope_id":req["scope_id"],"approved":approve,"write_paths":o.write_paths}))
}
