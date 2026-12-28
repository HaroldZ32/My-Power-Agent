//! User-0 cross-project and knowledge decisions. Preview runs the same
//! business validators in a savepoint. The only durable write path uses
//! work_tx inside the existing approval + receipt transaction.
use super::*;
use crate::store::work::personal::catalog::governance::ACTIONS;

fn project(db: &Connection, name: &str) -> Result<(ProjectRecord, Board, Value)> {
    let p = Store::query_project(db, name)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let b = Board::load(db, &p)?;
    if !b.enabled {
        return invalid("requires_work_project");
    }
    let scope = json!({"project":name,"instance":knowledge::uid(db,name)?,"version":b.version,
        "status":p.status,"automatic":b.automatic,"active_dispatch":b.dispatch.summary(&b)});
    Ok((p, b, scope))
}

fn validate_text(v: &Value) -> Result<()> {
    match v {
        Value::String(s) => {
            if s.trim().is_empty()
                || s.len() > 4096
                || prompt_text(s)? != *s
                || s.chars().any(|c| c != '\n' && people::unsafe_char(c))
            {
                return invalid("invalid_governance_text");
            }
        }
        Value::Array(a) => {
            if a.len() > 64 || a.iter().any(|s| !s.is_string()) {
                return invalid("invalid_governance_list");
            }
            for item in a {
                validate_text(item)?;
            }
        }
        Value::Object(o) => {
            for item in o.values() {
                validate_text(item)?;
            }
        }
        Value::Number(n) if n.as_i64().is_some_and(|v| v > 0) => (),
        _ => return invalid("invalid_governance_argument"),
    }
    Ok(())
}

fn command(a: &Value) -> Result<Value> {
    let action = field(a, "action")?;
    let Some((_, allowed)) = ACTIONS.iter().find(|(name, _)| *name == action) else {
        return invalid("unknown_governance_action");
    };
    field(a, "project")?;
    let mut cmd = json!({});
    for (k, v) in a.as_object().unwrap() {
        if matches!(k.as_str(), "project" | "action") {
            continue;
        }
        if !allowed.contains(&k.as_str()) {
            return invalid("invalid_governance_argument");
        }
        validate_text(v)?;
        match k.as_str() {
            "serial" | "round" | "revision" | "base" | "expires_ms" => {
                integer(Some(v), 1, i64::MAX, "invalid_revision")?;
            }
            "fields" | "permissions" | "write_paths" | "blocked" => {
                let list = v
                    .as_array()
                    .ok_or_else(|| Error::Request("invalid_governance_list".into()))?;
                if list.is_empty()
                    || list
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<BTreeSet<_>>()
                        .len()
                        != list.len()
                {
                    return invalid("invalid_governance_list");
                }
            }
            "reference" => models::check_fields(v, &["id", "revision"])?,
            "entry" if v.is_object() => (),
            _ => {
                field(a, k)?;
            }
        }
        cmd[k] = v.clone();
    }
    let (domain, op) = action.split_once('_').unwrap();
    let domain = if domain == "kb" { "knowledge" } else { domain };
    cmd["action"] = json!(format!("{domain}.{op}"));
    if action == "kb_seed" && a.get("id").is_some() != a.get("base").is_some() {
        return invalid("base_revision_required");
    }
    if let Some(key) = a.get("consume_wait") {
        if !entries(&a["blocked"]).contains(key) {
            return invalid("invalid_issue_order");
        }
    }
    Ok(cmd)
}

fn local_document(db: &Connection, uid: &str, id: &str, revision: i64) -> Result<Value> {
    db.query_row(
        "SELECT doc FROM project_knowledge WHERE uid=? AND id=? AND revision=?",
        params![uid, id, revision],
        |row| stored_json(row.get(0)?),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound("unknown_knowledge".into()))
}

// Local review text never enters the tool result, previous-turn context or a
// receipt. Avoid saving secrets in a plan or publishing local source paths.
fn local_text(v: &Value) -> Result<Value> {
    if let Some(s) = v.as_str() {
        return Ok(json!(prompt_text(s)?));
    }
    Ok(Value::Null)
}

fn checked_text(v: &Value) -> Result<Value> {
    let text = local_text(v)?;
    if &text != v
        || text
            .as_str()
            .is_none_or(|s| s.chars().any(|c| c != '\n' && people::unsafe_char(c)))
    {
        return invalid("private_field");
    }
    Ok(text)
}

fn proposal(call: &Call<'_>) -> Result<Value> {
    let db = call.db;
    let a = call.args;
    let cmd = command(a)?;
    let action = field(a, "action")?;
    let (p, mut b, target) = project(db, field(a, "project")?)?;
    let uid = field(&target, "instance")?;
    let manual = matches!(action, "issue_cancel" | "issue_risk");
    if !action.starts_with("kb_") && !manual && action != "relation_revoke" && p.status != "active"
    {
        return conflict("project_not_active");
    }
    if a.get("write_paths").is_some() && p.snapshot_id.is_none() {
        return invalid("requires_snapshot_project");
    }
    let mut counterpart = Value::Null;
    let mut link = Value::Null;
    let mut before = json!({});
    let mut review = json!({});
    let mut current = Value::Null;
    if action == "relation_grant" {
        counterpart = project(db, field(a, "provider")?)?.2;
    } else if action.starts_with("issue_") || action.starts_with("relation_") {
        let rel = match action {
            "relation_revoke" => field(a, "id")?,
            "relation_publish" | "issue_report" => field(a, "relation")?,
            _ => {
                let raw = issue::load(db, field(a, "id")?, uid)?;
                let view = issue::project_view(db, uid, raw.clone())?;
                if view["state"] == "MANUAL" && !manual {
                    return conflict("relation_not_authorized");
                }
                if view["reference_stale"] == true
                    && matches!(action, "issue_authorize" | "issue_bind")
                {
                    return conflict("contract_needs_review");
                }
                before = json!({"id":view["id"],"state":view["state"],"round":view["round"],"serial":view["serial"]});
                if view["state"] != "MANUAL" {
                    for key in ["category", "actual", "expected", "impact", "reproduce"] {
                        review[key] = local_text(&view[key])?;
                    }
                    for key in [
                        "repair",
                        "verification",
                        "blocked",
                        "reference",
                        "reference_stale",
                    ] {
                        review[key] = view[key].clone();
                    }
                }
                current = raw;
                field(&current, "relation")?
            }
        };
        link = match relation::live(db, rel, uid) {
            Ok(v) => v,
            // User 0 may close local locks even if the link no longer exists.
            Err(Error::Conflict(_)) if manual => Value::Null,
            Err(e) => return Err(e),
        };
        if link.is_object() {
            let (other, instance) = if link["from"] == uid {
                ("provider", "to")
            } else {
                ("caller", "from")
            };
            counterpart = project(db, field(&link, other)?)?.2;
            if counterpart["instance"] != link[instance]
                || (current.is_object()
                    && (link["from"] != current["from"] || link["to"] != current["to"]))
            {
                return conflict("stale_project_instance");
            }
            if !manual && action != "relation_revoke" && counterpart["status"] != "active" {
                return conflict("project_not_active");
            }
            if action == "relation_revoke" {
                before = json!({"id":link["id"],"state":"ACTIVE"});
            }
            for key in ["module", "applies_to", "group"] {
                link[key] = local_text(&link[key])?;
            }
        }
    }
    if (action.starts_with("kb_") || action == "relation_publish") && a.get("id").is_some() {
        let revision = if action == "kb_seed" {
            &a["base"]
        } else {
            &a["revision"]
        };
        let doc = local_document(
            db,
            uid,
            field(a, "id")?,
            integer(Some(revision), 1, i64::MAX, "invalid_revision")?,
        )?;
        before = json!({"id":doc["id"],"state":doc["state"],"revision":revision,"base":doc["base"],
            "digest":sha256_hex(&doc.to_string())});
        review = json!({"title":local_text(&doc["entry"]["title"])?,
            "kind":doc["entry"]["kind"],"author":doc["author"],"order":doc["origin"]["order"],
            "run":doc["origin"]["run"], "order_version":doc["origin"]["order_version"]});
        if action == "relation_publish" {
            for k in entries(&a["fields"]).iter().filter_map(Value::as_str) {
                if !matches!(k, "title" | "content" | "tests") {
                    return invalid("private_field");
                }
                review[k] = checked_text(&doc["entry"][k])?;
            }
        } else if action == "kb_approve" {
            // An approval publishes the entire entry, including its scope.
            // Never sign off on a field hidden by local path redaction.
            for (k, value) in doc["entry"]
                .as_object()
                .ok_or_else(|| Error::Request("invalid_knowledge_entry".into()))?
            {
                review[k] = if let Some(values) = value.as_array() {
                    Value::Array(values.iter().map(checked_text).collect::<Result<_>>()?)
                } else {
                    checked_text(value)?
                };
            }
        } else {
            for k in ["content", "basis", "tests", "applies_to"] {
                review[k] = local_text(&doc["entry"][k])?;
            }
        }
    }
    let may_run = action.starts_with("issue_")
        && [&target, &counterpart]
            .iter()
            .any(|p| p["automatic"] == true || p["active_dispatch"].is_object());
    // A seed, a grant, a report and an authorized repair mint new IDs on
    // execution. Never bind preview-generated identifiers or timestamps.
    let preview = dry_run(db, || {
        if action.starts_with("issue_") {
            issue::edit(db, &p, &mut b, "0", &cmd, None)
        } else if action.starts_with("relation_") {
            relation::edit(db, &p, "0", &cmd)
        } else if action == "kb_reindex" {
            let n: i64 = db.query_row(
                "SELECT COUNT(*) FROM project_knowledge WHERE uid=?",
                [uid],
                |r| r.get(0),
            )?;
            Ok(json!({"indexed":n}))
        } else {
            knowledge::edit(db, &p, &b, "0", &cmd)
        }
    })?;
    if preview["reason"] == "circular_wait"
        && preview["state"] == "DISPUTED"
        && matches!(action, "issue_authorize" | "issue_verify" | "issue_bind")
    {
        return conflict("circular_wait");
    }
    let next = match action {
        "relation_grant" => "ACTIVE",
        "relation_revoke" => "REVOKED",
        "relation_publish" => "PUBLISHED",
        "kb_reindex" => "REINDEXED",
        _ => field(&preview, "state")?,
    };
    let expected = json!({"state":next,"revision":preview["revision"],"round":preview["round"],
        "serial":preview["serial"],"indexed":preview["indexed"]});
    if action == "issue_deliver" {
        review["release"] = preview["release"].clone();
    }
    let mut effect = json!({"kind":"governance","action":action,"target":target,"counterpart":counterpart,
        "relation":link,"before":before,"review":review,"input":cmd,"expected":expected,
        "execution_impact":{"may_trigger_paid_runs":may_run,"new_execution_grant":false}});
    if matches!(action, "kb_seed" | "kb_approve") {
        // The savepoint has rolled back. Only existing document revisions
        // belong in the review, never the random ID of a new seed.
        let changes = knowledge::publication_changes(db, uid, a["id"].as_str(), &preview["entry"])?;
        if !changes.is_empty() {
            effect["publication_changes"] = json!(changes);
        }
    }
    Ok(effect)
}

pub(super) fn preview(call: &Call<'_>, prior: &Value) -> Result<Preview> {
    let executing = prior["state"] == "executing";
    let p = match proposal(call) {
        Err(e @ Error::Storage(_)) => return Err(e),
        Err(_) if executing => {
            return Ok(Preview::Unavailable(
                "governance_target_or_permission_changed",
            ))
        }
        other => other?,
    };
    if executing
        && ["target", "counterpart"]
            .iter()
            .any(|k| p[*k]["instance"] != prior["effect"][*k]["instance"])
    {
        return Ok(Preview::Unavailable("stale_project_instance"));
    }
    Ok(Preview::Plan(p))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let e = &r["effect"];
    let id = field(r, "id")?;
    let t = &e["target"];
    let name = field(t, "project")?;
    let mut cmd = e["input"].clone();
    cmd["request_id"] = json!(format!("chat-{id}"));
    cmd["version"] = t["version"].clone();
    cmd["expected_instance"] = t["instance"].clone();
    let mut out = Store::work_tx(tx, name, "0", &cmd, None)?;
    let value = &out.value;
    if value["state"].is_string() && value["state"] != e["expected"]["state"] {
        return conflict("governance_transition_changed");
    }
    // The raw work reply may contain private fields from the other side
    // (notably issue.cancel and issue.risk). Persist only an audit pointer.
    let mut result = json!({"kind":"governance","action":e["action"],"project":name,
        "instance":t["instance"],"version":value["version"],"object_id":value["id"],
        "status":e["expected"]["state"],"before_state":e["before"]["state"],
        "round":value["round"],"serial":value["serial"],"revision":value["revision"],
        "indexed":value["indexed"],"request_id":cmd["request_id"]});
    if e["action"] == "issue_authorize" {
        result["repair_goal"] = value["repair"].clone();
    }
    if e["counterpart"].is_object() {
        let other = project(tx, field(&e["counterpart"], "project")?)?.2;
        result["counterpart_version"] = other["version"].clone();
    }
    register(tx, id, "governance", &result)?;
    out.value = result;
    Ok(out)
}

pub(super) fn drift(
    db: &Connection,
    e: &Value,
    result: &Value,
    reasons: &mut Vec<&'static str>,
    details: &mut serde_json::Map<String, Value>,
) -> Result<()> {
    let peer = &e["counterpart"];
    if let Some(name) = peer["project"].as_str() {
        if lookup::project_ref(db, name, field(peer, "instance")?).is_err() {
            reasons.push("counterpart_instance_changed");
        } else {
            let current = project(db, name)?.2;
            if current["version"] != result["counterpart_version"]
                || current["status"] != peer["status"]
            {
                reasons.push("counterpart_changed");
            }
        }
    }
    if e["action"] != "relation_revoke" {
        let id = if e["action"] == "relation_grant" {
            &result["object_id"]
        } else {
            &e["relation"]["id"]
        };
        if let Some(id) = id.as_str() {
            let active = relation::live(db, id, field(&e["target"], "instance")?).is_ok();
            details.insert("relation_active".into(), json!(active));
            if !active {
                reasons.push("relation_revoked_or_expired");
            }
        }
    }
    Ok(())
}
