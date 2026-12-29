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
    let same_login =
        old["harness"] == target["harness"] && old["source_ref"] == target["source_ref"];
    let requested = intent.effort.as_deref();
    if matches!(requested, Some("raise" | "lower"))
        && (!same_login || old["model"] != target["model"])
    {
        return conflict("effort_current_unknown");
    }
    let h = field(target, "harness")?;
    let selection = target["model"].as_str();
    let query = json!({"action":"discover","harness":h,"source_ref":target["source_ref"],
        "role":role,"scene":"work","selection":selection,"project":d["project"],"instance":d["instance"]});
    let Some(probe) = rows(&r["probes"]).iter().find(|v| v["query"] == query) else {
        if r["probes"].is_array() && r["discovery_exhausted"] != true {
            d["_discover"] = query;
        }
        return conflict("effort_unverified");
    };
    let row = &probe["row"];
    if row.is_null() || selection.is_none() {
        d["choices"] = json!(rows(&probe["alternatives"])
            .iter()
            .filter(|v| v.is_string())
            .map(|id| json!({"discovered":true,"name":id,
                "runtime":{"harness":h,"source_ref":target["source_ref"],"model":id}}))
            .collect::<Vec<_>>());
        return conflict("model_unavailable");
    }
    let selection = selection.unwrap();
    if (row["selection"] != selection && row["legacy_selection"] != selection)
        || row["source_ref"] != target["source_ref"]
        || row["harness"] != h
    {
        return conflict("model_unavailable");
    }
    // Only discovery can distinguish a Pi shorthand from a native ID
    // containing a colon. Its level takes priority over an inherited one.
    let legacy = row["legacy_level"].as_str();
    if intent.model.as_deref() == Some(selection)
        && requested
            .zip(legacy)
            .is_some_and(|(explicit, embedded)| explicit != embedded)
    {
        return conflict("pi_effort_conflict");
    }
    let desired = requested.or(legacy).or_else(|| {
        if same_login {
            old["effort"].as_str()
        } else {
            None
        }
    });
    let selection = field(row, "selection")?;
    let cap = &row["effort"];
    let mut prior = old.clone();
    if prior["effort"].is_null() && old["model"] == row["legacy_selection"] {
        prior["effort"] = row["legacy_level"].clone();
    }
    d["available_levels"] = cap["levels"].clone();
    let level = match desired {
        Some(want) => next_level(cap, &prior, want)?,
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
        let digest =
            sha256_hex(&json!([d["instance"], d["draft_id"], d["revision"], selected]).to_string());
        selected["profile_id"] = json!(format!("model-{}", &digest[..24]));
        selected["name"] = if model.len() <= 160 {
            json!(model)
        } else {
            selected["profile_id"].clone()
        };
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
            d["need"],
            d["version"]
        ])
        .to_string()
    ));
    Ok(())
}

/// Resolve the login independently of profile names. The caller supplies
/// a source alias or source ID. The selected candidate pins its revision.
pub(super) fn login(
    d: &mut Value,
    r: &Value,
    intent: &Intent,
    harness: Option<&str>,
    current: Option<&Value>,
) -> Result<Option<Value>> {
    if !r["sources"].is_array() {
        if r["probes"].is_array() && r["discovery_exhausted"] != true {
            d["_discover"] = json!({"action":"sources"});
        }
        return conflict("model_source_unavailable");
    }
    let mut logins = vec![];
    let mut unavailable = false;
    let explicit = intent.source.is_some() || d["pinned_source"].is_object();
    for entry in rows(&r["sources"]) {
        let binding = &entry["source_ref"];
        if harness.is_some_and(|h| entry["harness"] != h)
            || intent
                .source
                .as_ref()
                .is_some_and(|s| entry["alias"] != *s && binding["source_id"] != *s)
            || (d["pinned_source"].is_object() && d["pinned_source"] != *binding)
        {
            continue;
        }
        if entry["available"] != true {
            unavailable = true;
            continue;
        }
        let model = intent.model.as_deref().or_else(|| {
            current
                .filter(|v| v["harness"] == entry["harness"])
                .and_then(|v| v["model"].as_str())
        });
        logins.push(json!({"login":true,"name":entry["alias"],
            "runtime":{"harness":entry["harness"],"model":model,"source_ref":binding}}));
    }
    match logins.len() {
        0 if unavailable || explicit => conflict("model_source_unavailable"),
        0 => Ok(None),
        1 => Ok(Some(logins[0]["runtime"].clone())),
        _ => {
            d["choices"] = json!(logins);
            conflict("choose_source")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_legacy_selection_preserves_the_requested_level_on_the_same_login() {
        let selection = "fixture/bench:high";
        let target = json!({"harness":"pi","model":selection});
        let query = json!({"action":"discover","harness":"pi","source_ref":null,"role":"member",
            "scene":"work","selection":selection,"project":"a","instance":"uid"});
        let probe = json!({"query":query, "row":{"selection":"fixture/bench",
            "harness":"pi","legacy_selection":selection,"legacy_level":"high",
            "effort":{"kind":"parameter","levels":["low","medium","high"]}}});
        let request = json!({"probes":[probe]});
        let plan = |old: &Value, model: Option<&str>, effort: Option<&str>| {
            let mut draft = json!({"project":"a","instance":"uid"});
            let intent = Intent {
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
                ..Default::default()
            };
            resolve(
                &mut draft,
                &request,
                "member",
                &target,
                &intent,
                &[],
                Some(old),
            )
        };
        for prior in [Value::Null, json!("low")] {
            let old = json!({"harness":"pi","model":"fixture/bench","effort":prior});
            let runtime = plan(&old, Some(selection), None).unwrap();
            assert_eq!(runtime["model"], "fixture/bench");
            assert_eq!(runtime["effort"], "high");
            assert_eq!(plan(&old, Some(selection), Some("high")).unwrap(), runtime);
            assert_eq!(
                plan(&old, Some(selection), Some("low")).unwrap_err().code(),
                "pi_effort_conflict"
            );
        }
        // An effort-only revision of an existing shorthand remains possible.
        assert_eq!(
            plan(&target, None, Some("lower")).unwrap()["effort"],
            "medium"
        );
        assert!(plan(&target, None, Some("default")).unwrap()["effort"].is_null());
    }
}
