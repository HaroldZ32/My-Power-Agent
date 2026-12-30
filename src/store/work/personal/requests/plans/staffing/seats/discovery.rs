//! Group by the complete probe request before applying the transport limit.
//! Results may only satisfy the seats that requested that exact target.
use super::*;
use lookup::models_view::{discovery_targets_for, MAX_TARGETS};

fn targets(d: &Draft, env: &Value, scene: &str) -> Result<Vec<Value>> {
    let mut all: Vec<Value> = vec![];
    for s in &d.seats {
        let id = field(s, "seat_ref")?;
        let r = &s["runtime"];
        if d.data["pins"][id].is_object()
            || r["profile_id"].is_string()
            || !(r["policy"] == "set" || r["policy"] == "choose" && r["harness"].is_string())
        {
            continue;
        }
        let role = field(s, "role")?;
        for mut target in discovery_targets_for(
            env,
            r["harness"].as_str(),
            r["account"].as_str(),
            role,
            scene,
            d.data["project"].as_str(),
            Some(&d.uid),
            false,
        ) {
            let key = sha256_hex(&json!([d.id, d.rev, d.uid, scene, role, target]).to_string());
            if let Some(prev) = all.iter_mut().find(|v| v["target_ref"] == key) {
                prev["seat_refs"].as_array_mut().unwrap().push(json!(id));
            } else {
                target["target_ref"] = json!(key);
                target["seat_refs"] = json!([id]);
                all.push(target);
            }
        }
    }
    Ok(all)
}

pub(super) fn collect(
    db: &Connection,
    d: &mut Draft,
    env: &Value,
    snapshot: bool,
) -> Result<Option<Preview>> {
    let list = targets(d, env, if snapshot { "snapshot" } else { "work" })?;
    let version = models::version(db)?;
    if d.discovery["targets"].is_null() {
        d.discovery = json!({"targets":list,"version":version,"entries":{}});
    } else if d.discovery["targets"] != json!(list) || d.discovery["version"] != version {
        // A changed source invalidates its own probes. A response in flight
        // against the old catalog must never authorize the new one.
        if d.discovery["version"] != version {
            d.discovery["entries"] = json!({});
        } else if let Some(entries) = d.discovery["entries"].as_object_mut() {
            entries.retain(|key, _| list.iter().any(|t| t["target_ref"] == key.as_str()));
        }
        d.discovery["targets"] = json!(list);
        d.discovery["version"] = json!(version);
        if env["discovery"].is_object() {
            d.discovery["cursor"] = json!(mint_random_hex(16)?);
            return Ok(Some(Preview::Unavailable("discovery_pending")));
        }
    }
    let batch = list
        .iter()
        .filter(|t| d.discovery["entries"][t["target_ref"].as_str().unwrap()].is_null())
        .take(MAX_TARGETS)
        .collect::<Vec<_>>();
    if batch.is_empty() {
        return Ok(None);
    }
    let Some(response) = env.get("discovery").filter(|v| v.is_object()) else {
        return Ok(Some(Preview::Discover(
            json!({"targets":batch,"omitted_targets":0}),
        )));
    };
    for t in batch {
        let key = field(t, "target_ref")?;
        let mut matches = entries(&response["entries"])
            .iter()
            .filter(|r| r["target_ref"] == key);
        let result = matches.next().filter(|r| {
            matches.next().is_none()
                && r["harness"] == t["harness"]
                && r["alias"] == t["alias"]
                && r["source_ref"] == t["source_ref"]
                && (r["response"].is_object() || r["error"].is_string())
        });
        d.discovery["entries"][key] = result
            .cloned()
            .unwrap_or_else(|| json!({"error":"discovery_failed"}));
    }
    if list
        .iter()
        .any(|t| d.discovery["entries"][t["target_ref"].as_str().unwrap()].is_null())
    {
        d.discovery["cursor"] = json!(mint_random_hex(16)?);
        return Ok(Some(Preview::Unavailable("discovery_pending")));
    }
    d.discovery["cursor"] = Value::Null;
    Ok(None)
}

pub(super) fn resolve(
    call: &Call<'_>,
    d: &Draft,
    seat: &Value,
    profiles: &Profiles<'_>,
    new: &mut Vec<Value>,
) -> PlanCheck<Value> {
    let input = profiles.input;
    let id = &seat["seat_ref"];
    let data = entries(&d.discovery["targets"])
        .iter()
        .filter(|t| entries(&t["seat_refs"]).contains(id))
        .map(|t| &d.discovery["entries"][t["target_ref"].as_str().unwrap()])
        .collect::<Vec<_>>();
    let mut env = profiles.env.clone();
    env["discovery"] = json!({"entries":data});
    let scan = scan_discovery(call.session(), &env, input)?;
    let effort = input.effort.as_deref();
    let mut selected = false;
    let mut options = scan.options;
    if let Some(want) = &input.candidate_ref {
        let runtime = &seat["runtime"];
        let q = get(call.db, field(runtime, "selected_card")?)?;
        if q["draft_ref"] != d.id
            || q["operation_id"] != d.op
            || q["seat_ref"] != *id
            || q["field"] != "model"
            || q["list_version"] != runtime["choice_list_version"]
            || q["state"] != "answered"
            || q["root_question_id"].as_str() != d.root.as_deref()
        {
            return conflict("choice_conflict");
        }
        let choice = seat_decision::selected(&q, &q["decision"])?;
        if choice["candidate_ref"] != *want
            || choice["selection"] != runtime["model"]
            || choice["account"] != runtime["account"]
            || choice["harness"] != runtime["harness"]
            || choice["effort"] != runtime["effort"]
        {
            return conflict("choice_conflict");
        }
        options.retain(|o| &o.candidate_ref == want && picker::matches_login(o, choice));
        // Repeated discoveries of the same choice must not reopen the picker.
        options.truncate(1);
        if options.is_empty() {
            return Ok(Err(Preview::Unavailable("stale_model_choice")));
        }
        selected = true;
    }
    if let Some(model) = &input.model {
        let tier = |o: &DiscoveredOption| {
            match_tier(
                model,
                o.provider.as_deref(),
                o.id.as_deref(),
                o.display_name.as_deref(),
                &o.selection,
            )
        };
        let best = options.iter().filter_map(tier).min();
        options.retain(|o| best.is_some() && tier(o) == best);
    }
    if options.is_empty() {
        return Ok(Err(Preview::Unavailable(if scan.effort_rejected > 0 {
            "effort_unsupported"
        } else {
            scan.first_reason.unwrap_or("no_compatible_profile")
        })));
    }
    if options.len() != 1
        || !selected
            && (input.candidate_ref.is_some()
                || input.choose_model
                || scan.any_incomplete
                || input.model.is_none())
    {
        return Ok(Err(clarify_model_choices(
            call,
            &options,
            input.model.as_deref(),
            effort,
            input.candidate_ref.is_some(),
        )?));
    }
    let opt = &options[0];
    if let Some(rt) = find_matching_saved_profile(&profiles.directory, &env, opt, effort) {
        return resolve::verify(profiles, &rt, new);
    }
    plan_new_profile(
        call,
        call.db,
        &profiles.installed,
        profiles.snapshot,
        opt,
        effort,
        new,
    )
}
