//! Resolve exact choices in the control plane's scoped discovery response.
//! We never derive an AGY model ID from a suffix, or reuse a different
//! account, even when the display name and native ID are identical.
use super::*;

fn next_level(cap: &Value, old: &Value, requested: &str) -> Result<Value> {
    if requested == "default" {
        return Ok(Value::Null);
    }
    let levels = rows(&cap["levels"]);
    if !matches!(cap["kind"].as_str(), Some("parameter" | "variant")) || levels.is_empty() {
        return conflict("effort_unverified");
    }
    if matches!(requested, "raise" | "lower") {
        let previous = old["effort"].as_str().or_else(|| cap["level"].as_str());
        let Some(index) = levels
            .iter()
            .position(|v| v.as_str().is_some() && v.as_str() == previous)
        else {
            return conflict("effort_current_unknown");
        };
        // Discovery order is provider-specific. Do not assume that the
        // order of a list (or a non-ordinal mode) represents intensity.
        let order = [
            "off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
        ];
        let mut known: Vec<_> = levels
            .iter()
            .filter_map(|v| order.iter().position(|x| v == *x))
            .collect();
        known.sort_unstable();
        known.dedup();
        let Some(i) = known.iter().position(|n| levels[index] == order[*n]) else {
            return conflict("effort_current_unknown");
        };
        let to = if requested == "raise" {
            i.checked_add(1)
        } else {
            i.checked_sub(1)
        };
        return to
            .and_then(|j| known.get(j))
            .map(|n| json!(order[*n]))
            .ok_or_else(|| Error::Conflict("effort_limit".into()));
    }
    levels
        .iter()
        .find(|v| *v == requested)
        .cloned()
        .ok_or_else(|| Error::Conflict("effort_unavailable".into()))
}

pub(super) fn resolve(
    d: &mut Value,
    r: &Value,
    role: &str,
    target: &Value,
    intent: &Intent,
    options: &[Value],
    current: Option<&Value>,
) -> Result<Value> {
    let old = current.unwrap_or(target);
    let desired = intent.effort.as_deref().or_else(|| old["effort"].as_str());
    let h = field(target, "harness")?;
    let Some(selection) = target["model"].as_str() else {
        return conflict("effort_unverified");
    };
    let query = json!({"action":"discover","harness":h,"source_ref":target["source_ref"],
        "role":role,"scene":"work","selection":selection,"project":d["project"],"instance":d["instance"]});
    let Some(probe) = rows(&r["probes"]).iter().find(|v| v["query"] == query) else {
        if r["probes"].is_array() && r["discovery_exhausted"] != true {
            d["_discover"] = query;
        }
        return conflict("effort_unverified");
    };
    let row = &probe["row"];
    if row["selection"] != selection
        || row["source_ref"] != target["source_ref"]
        || row["harness"] != h
    {
        return conflict("model_unavailable");
    }
    let cap = &row["effort"];
    let level = match desired {
        Some(want) => next_level(cap, old, want)?,
        None => Value::Null,
    };
    let model = if cap["kind"] == "variant" && desired.is_some() {
        let id = match level.as_str() {
            Some(k) => &cap["variants"][k],
            None => &cap["default_selection"],
        };
        id.as_str()
            .ok_or_else(|| Error::Conflict("effort_unavailable".into()))?
    } else {
        selection
    };
    models::effort(h, Some(model), &level)?;
    let mut evidence = rows(&d["evidence"]).to_vec();
    let record = json!({"role":role,"harness":h,"model":model,"source_ref":target["source_ref"],
        "effort":level,"host_version":cap["host_version"],"method":cap["evidence"],"levels":cap["levels"]});
    if !evidence.contains(&record) {
        evidence.push(record);
    }
    d["evidence"] = json!(evidence);
    let exact = |rt: &Value| {
        rt["harness"] == h
            && rt["source_ref"] == target["source_ref"]
            && rt["model"] == model
            && rt["effort"] == level
    };
    if exact(target) && target["profile_id"].is_string() {
        return Ok(target.clone());
    }
    if let Some(found) = options
        .iter()
        .find(|v| v["issue"].is_null() && exact(&v["runtime"]))
    {
        return Ok(found["runtime"].clone());
    }
    let mut selected = json!({"harness":h,"model":model,"effort":level});
    if target["source_ref"].is_object() {
        selected["source_ref"] = target["source_ref"].clone();
        let digest = sha256_hex(&json!([d["instance"], d["draft_id"], selected]).to_string());
        selected["profile_id"] = json!(format!("model-{}", &digest[..24]));
        selected["name"] = json!(model);
        selected["action"] = json!("create");
        d["_profile"] = selected;
        return conflict("profile_review_required");
    }
    Ok(selected)
}

pub(super) fn profile_review(db: &Connection, d: &mut Value) -> Result<()> {
    let mut request = d["_profile"].take();
    d.as_object_mut().unwrap().remove("_profile");
    request["version"] = json!(models::version(db)?);
    let mut runtime = request.clone();
    for k in ["name", "action", "version"] {
        runtime.as_object_mut().unwrap().remove(k);
    }
    runtime["revision"] = json!(1);
    d["runtime"] = runtime.clone();
    d["operation"] = json!({"action":"profile","request":request});
    d["preview"] = json!({"kind":"profile","runtime":runtime,"name":request["name"],"version":request["version"]});
    d["status"] = json!("review");
    d["review_id"] = json!(sha256_hex(
        &json!([
            d["draft_id"],
            d["revision"],
            d["operation"],
            d["binding"],
            d["evidence"],
            d["policy_version"],
            d["version"]
        ])
        .to_string()
    ));
    Ok(())
}
