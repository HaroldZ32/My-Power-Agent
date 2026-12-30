//! Only identify a source already in the user's current turn. Model arguments
//! cannot pick filesystem paths. The control plane owns all filesystem work.
use super::*;

pub(super) fn sources(call: &Call<'_>) -> Result<Vec<String>> {
    if call.turn["dispatch_protocol"] == 2 {
        // The resume/approval path already resolved this operation's edit.
        // Sibling cards can share the parent turn and tool.
        return selected_sources(call.turn);
    }
    // The newest decision can be a rename, a choice, or a fresh review
    // after source drift. Look back through this turn's own request IDs
    // (at most eight) for the last user edit that supplied local paths.
    for event in entries(&call.turn["calls"]).iter().rev() {
        if event["tool"] != call.tool || event["state"] != "waiting" {
            continue;
        }
        let prior = get(call.db, field(event, "request")?)?;
        if prior["turn"] != call.key()
            || prior["session"] != call.session()
            || prior["tool"] != call.tool
        {
            return conflict("stale_chat_decision");
        }
        if prior["state"] == "done" {
            break;
        }
        if prior["decision"].get("local_sources").is_some() {
            return selected_sources(&prior["decision"]);
        }
    }
    selected_sources(call.turn)
}

fn source(call: &Call<'_>, sources: &[String]) -> Result<Value> {
    let index = integer(
        call.args.get("source").or(Some(&json!(1))),
        1,
        32,
        "invalid_source_index",
    )?;
    let raw = sources
        .get(index as usize - 1)
        .ok_or_else(|| Error::Request("supply_local_source".into()))?;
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
    let project = match call.args.get("project") {
        Some(_) => field(call.args, "project")?.to_owned(),
        None => project_name(&path, &Store::query_all_projects(call.db)?),
    };
    validate_project_name(&project)?;
    Ok(json!({"operation":"intake","location":path,"project":project}))
}

pub(super) fn preview(call: &Call<'_>, env: &Value) -> Result<Preview> {
    models::check_fields(call.args, &["project", "source", "staffing"])?;
    if let Some(st) = call.args.get("staffing").filter(|v| !v.is_null()) {
        if st["mode"] == "seats" {
            return invalid("seats_requires_existing_project");
        }
        models::check_fields(
            st,
            &[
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
            ],
        )?;
    }
    let paths = sources(call)?;
    if paths.len() > 1 && call.args.get("source").is_none() {
        return clarify(
            "Which local source? · 请选择本机来源",
            paths
                .iter()
                .enumerate()
                .map(|(i, v)| format!("{} · {v}", i + 1))
                .collect(),
        );
    }
    let request = source(call, &paths)?;
    let inspected = &env["inspection"];
    if !inspected.is_object() {
        return Ok(Preview::Inspect(request));
    }
    if inspected["request"] != request {
        return conflict("intake_source_changed");
    }
    let s = &inspected["source"];
    if s["kind"] != "new" && !s["digest"].is_string() {
        return Ok(Preview::Unavailable("source_issues_require_local_review"));
    }
    project_imports::available(call.db, field(&request, "project")?, field(s, "location")?)?;
    let mut plan_obj = json!({
        "kind": "intake",
        "source": s,
        "location": s["location"],
        "project": request["project"],
        "write_paths": [],
        "status": "review",
    });
    if let Some(st) = call.args.get("staffing").filter(|v| v.is_object()) {
        let mut carried = st.clone();
        carried["project"] = request["project"].clone();
        plan_obj["pending_staffing"] = carried;
    }
    Ok(Preview::Plan(plan_obj))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let e = &r["effect"];
    let id = field(r, "id")?;
    // There is no independently approvable draft. Persist the advanced
    // form's approved reservation and the original decision in one tx.
    let start = json!({"step":"start","request_id":format!("chat-{id}-start"),"location":e["location"],"project":e["project"],"write_paths":[]});
    let created = Store::secretary_tx(
        tx,
        &json!({"action":"intake","phase":"save","input":start,"source":e["source"]}),
    )?;
    let draft = &created.value["reply"];
    if draft["status"] != "review" {
        return conflict("stale_intake_review");
    }
    let approval = json!({"step":"approve","request_id":format!("chat-{id}-import"),"draft_id":draft["draft_id"],
        "revision":draft["revision"],"review_id":draft["review_id"]});
    let mut out = Store::secretary_tx(
        tx,
        &json!({"action":"intake","phase":"reserve","input":approval,"source":e["source"]}),
    )?;
    if out.value["work"]["draft_id"] != draft["draft_id"] {
        return conflict("intake_receipt_mismatch");
    }
    tx.execute(
        "UPDATE chat_requests SET body=json_set(body,'$.import_approval',json(?)) WHERE id=?",
        params![approval.to_string(), id],
    )?;
    out.value = json!({"import_approval":approval});
    Ok(out)
}

pub(super) fn finish(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let approval = &r["import_approval"];
    if req["imported"] != approval["draft_id"] {
        return Ok(ControlOutcome::plain(json!({"import_approval":approval})));
    }
    // Re-read the original receipt and verify its project incarnation.
    let done = Store::secretary_tx(
        tx,
        &json!({"action":"intake","phase":"finish","input":approval}),
    )?;
    let d = &done.value["reply"];
    if d["status"] != "imported"
        || d["project"] != r["effect"]["project"]
        || d["draft_id"] != approval["draft_id"]
    {
        return conflict("intake_receipt_mismatch");
    }
    register(
        tx,
        field(r, "id")?,
        "import",
        &json!({"kind":"imported","project":d["project"],"instance":d["instance"],
        "snapshot_id":d["steps"][0]["snapshot_id"],"created_directory":d["created_directory"]==true}),
    )?;
    let mut out =
        json!({"kind":"imported","project":d["project"],"automatic":false,"source_writes":false});
    if r["effect"]["pending_staffing"].is_object() {
        let mut carried = r["effect"]["pending_staffing"].clone();
        carried["project"] = d["project"].clone();
        out["pending_staffing"] = carried;
    }
    Ok(ControlOutcome::plain(out))
}
