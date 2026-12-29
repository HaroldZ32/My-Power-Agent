//! Use the normal runtime preview and the same after-Run queue as Settings.
//! Never edit a shared profile to implement a change to a single appointment.
//! Modifies only explicitly named fields; distinguishes unspecified, explicit,
//! and reset-to-default; preserves valid direct configurations with zero
//! profiles; and never silently switches accounts or downgrades effort.
use super::super::lookup::models_view::{
    build_discovery_plan_for, check_effort, is_installed, match_tier_with_aliases,
    normalize_reason, platform_sources, source_incomplete, source_still_available, EffortCheck,
};
use super::*;

fn installed(env: &Value) -> Vec<&str> {
    entries(&env["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldSpec<'a> {
    Unspecified,
    ResetDefault,
    Explicit(&'a str),
}

fn parse_model_spec(a: &Value) -> Result<FieldSpec<'_>> {
    let reset = flag(a, "reset_model")?;
    match a.get("model") {
        Some(Value::Null) => Ok(FieldSpec::ResetDefault),
        Some(_) if reset => invalid("conflicting_model_reset"),
        Some(_) => {
            let s = field(a, "model")?.trim();
            if matches!(people::fold(s).as_str(), "default" | "host_default") {
                Ok(FieldSpec::ResetDefault)
            } else {
                Ok(FieldSpec::Explicit(s))
            }
        }
        None if reset => Ok(FieldSpec::ResetDefault),
        None => Ok(FieldSpec::Unspecified),
    }
}

fn parse_effort_spec(a: &Value) -> Result<FieldSpec<'_>> {
    let reset = flag(a, "reset_effort")?;
    match a.get("effort") {
        Some(Value::Null) => Ok(FieldSpec::ResetDefault),
        Some(_) if reset => invalid("conflicting_effort_reset"),
        Some(_) => {
            let s = field(a, "effort")?.trim();
            if matches!(people::fold(s).as_str(), "default") {
                Ok(FieldSpec::ResetDefault)
            } else {
                Ok(FieldSpec::Explicit(s))
            }
        }
        None if reset => Ok(FieldSpec::ResetDefault),
        None => Ok(FieldSpec::Unspecified),
    }
}

fn choose(
    call: &Call<'_>,
    a: &Value,
    people: &[Value],
    project_scope: (&str, &str),
) -> PlanCheck<(Vec<Value>, Vec<Value>)> {
    let mut selected = Vec::new();
    let mut diffs = Vec::new();
    if let Some(role) = a.get("role") {
        if a.get("people").is_some() || !matches!(role.as_str(), Some("all" | "leader" | "member"))
        {
            return invalid("ambiguous_runtime_selection");
        }
        selected.extend(
            people
                .iter()
                .filter(|p| role == "all" || p["role"] == *role)
                .cloned(),
        );
    } else {
        for name in entries(&a["people"]) {
            let (p, diff) = match select_for_turn(
                call.db,
                call.turn,
                people,
                name.as_str().unwrap_or_default(),
                Some(project_scope),
            )? {
                Ok(pair) => pair,
                Err(s) => return Ok(Err(s)),
            };
            if selected
                .iter()
                .any(|existing: &Value| existing["id"] == p["id"])
            {
                return invalid("duplicate_agent");
            }
            if let Some(d) = diff {
                diffs.push(d);
            }
            selected.push(p)
        }
    }
    if let Some(exclude) = a.get("exclude") {
        for name in exclude
            .as_array()
            .ok_or_else(|| Error::Request("invalid_exclusion".into()))?
        {
            let (p, _) = match select_for_turn(
                call.db,
                call.turn,
                people,
                name.as_str().unwrap_or_default(),
                Some(project_scope),
            )? {
                Ok(pair) => pair,
                Err(s) => return Ok(Err(s)),
            };
            selected.retain(|t| t["id"] != p["id"]);
            diffs.retain(|d| d["id"] != p["id"]);
        }
    }
    if selected.is_empty() || selected.len() > 32 {
        return invalid("narrow_runtime_selection");
    }
    Ok(Ok((selected, diffs)))
}

fn available_account_choices_for_harness(
    catalog: &Value,
    env: &Value,
    harness: &str,
    snapshot: bool,
) -> Vec<(String, Value)> {
    let mut choices = Vec::new();
    let mut seen = BTreeSet::new();
    for v in entries(&catalog["profiles"]) {
        if v["disabled"] == true || v["harness"].as_str() != Some(harness) {
            continue;
        }
        if snapshot && harness == "agy" && v["source_ref"]["kind"] == "agy-oauth" {
            continue;
        }
        let Some(acc) = staffing::alias(env, v) else {
            continue;
        };
        let label = format!(
            "{} #{} · {} · {}",
            v["name"].as_str().unwrap_or_default(),
            v["profile_id"].as_str().unwrap_or_default(),
            harness,
            acc
        );
        if seen.insert(people::fold(&label)) {
            choices.push((label, choices::profile(v)));
        }
    }
    for s in platform_sources(env) {
        if s["harness"].as_str() != Some(harness) || s["available"] != true {
            continue;
        }
        if snapshot && harness == "agy" && s["source_ref"]["kind"] == "agy-oauth" {
            continue;
        }
        let acc = s["alias"].as_str().unwrap_or("source");
        let label = format!("{acc} · {harness} · {}", &choices::account_ref(s)[8..16]);
        if seen.insert(people::fold(&label)) {
            choices.push((label, choices::account(s)));
        }
    }
    if is_installed(env, harness) && !(snapshot && harness == "agy") {
        let label = format!("host login · {harness}");
        if seen.insert(people::fold(&label)) {
            choices.push((label, json!({"field":"account","value":"host login"})));
        }
    }
    choices
}

fn choose_login(question: &str, choices: Vec<(String, Value)>) -> Result<Preview> {
    let (labels, options) = choices
        .into_iter()
        .map(|(label, mut opt)| {
            opt["replace_login"] = json!(true);
            (label, opt)
        })
        .unzip();
    choices::pick(question, labels, options)
}

struct DiscoveredRuntimeModel {
    selection: String,
    effort_cap: Value,
}

#[allow(clippy::too_many_arguments)]
fn resolve_model_on_source(
    env: &Value,
    harness: &str,
    account: &str,
    source_ref: &Value,
    raw_query: &str,
    role: &str,
    scene: &str,
    project: &str,
    proj_uid: &str,
) -> Result<std::result::Result<DiscoveredRuntimeModel, Preview>> {
    let Some(discovery_data) = env.get("discovery").filter(|v| !v.is_null()) else {
        let plan = build_discovery_plan_for(
            env,
            Some(harness),
            Some(account),
            role,
            scene,
            Some(project),
            Some(proj_uid),
            false,
        );
        return Ok(Err(Preview::Discover(plan)));
    };
    let (entries_slice, omitted_targets) = match discovery_data {
        Value::Array(arr) => (arr.as_slice(), 0u64),
        Value::Object(obj) => (
            obj.get("entries")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default(),
            obj.get("omitted_targets")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        ),
        _ => (&[][..], 0u64),
    };
    let mut matched: Vec<(u8, String, Value)> = Vec::new();
    let mut tier4_raw: BTreeSet<String> = BTreeSet::new();
    let mut any_incomplete = false;
    let mut first_reason: Option<&'static str> = None;
    let mut unsupported_manual_ok = false;
    let mut saw_target_entry = false;

    for entry in entries_slice {
        if entry["harness"].as_str() != Some(harness) {
            continue;
        }
        if &entry["source_ref"] != source_ref {
            continue;
        }
        saw_target_entry = true;
        if let Some(err) = entry["error"].as_str() {
            if err == "stale_project_instance" {
                return conflict("stale_project_instance");
            }
            let r = normalize_reason(Some(err)).unwrap_or("discovery_failed");
            if r == "discovery_unsupported" {
                unsupported_manual_ok = true;
            } else {
                any_incomplete = true;
                if first_reason.is_none() {
                    first_reason = Some(r);
                }
            }
            continue;
        }
        let resp = entry
            .get("response")
            .filter(|v| v.is_object())
            .unwrap_or(entry);
        let scope = resp["scope"].as_str().unwrap_or("unavailable");
        let truncated = resp["truncated"] == true;
        let reason = normalize_reason(resp["reason"].as_str());
        if reason == Some("discovery_unsupported")
            || scope == "unsupported" && reason != Some("scene_unsupported")
        {
            unsupported_manual_ok = true;
            continue;
        }
        if reason == Some("scene_unsupported") {
            return Ok(Err(Preview::Unavailable("scene_unsupported")));
        }
        if source_incomplete(scope, truncated, reason) {
            any_incomplete = true;
            if first_reason.is_none() {
                first_reason = Some(reason.unwrap_or("discovery_failed"));
            }
        }
        for m in resp["models"].as_array().into_iter().flatten() {
            let sel = m["selection"].as_str().unwrap_or_default();
            if sel.is_empty() {
                continue;
            }
            let aliases: Vec<&str> = m["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if let Some(tier) = match_tier_with_aliases(
                raw_query,
                m["provider"].as_str(),
                m["id"].as_str(),
                m["display_name"].as_str(),
                &aliases,
                sel,
            ) {
                if tier == 4 {
                    tier4_raw.insert(sel.to_owned());
                }
                matched.push((tier, sel.to_owned(), m["effort"].clone()));
            }
        }
    }

    if !saw_target_entry && omitted_targets > 0 {
        return Ok(Err(Preview::Unavailable("discovery_truncated")));
    }

    if matched.is_empty() {
        if unsupported_manual_ok && !any_incomplete {
            let validated = models::model(&json!({"model": raw_query}))?
                .ok_or_else(|| Error::Request("invalid_model".into()))?;
            return Ok(Ok(DiscoveredRuntimeModel {
                selection: validated,
                effort_cap: json!({"kind": "unknown"}),
            }));
        }
        if any_incomplete {
            return Ok(Err(Preview::Unavailable(
                first_reason.unwrap_or("discovery_failed"),
            )));
        }
        return Ok(Err(Preview::Unavailable("model_not_found")));
    }

    let best_tier = matched.iter().map(|(t, _, _)| *t).min();
    matched.retain(|(t, _, _)| Some(*t) == best_tier);
    let distinct_sels: BTreeSet<&str> = matched.iter().map(|(_, s, _)| s.as_str()).collect();
    if any_incomplete {
        return Ok(Err(Preview::Unavailable(
            first_reason.unwrap_or("discovery_failed"),
        )));
    }
    if distinct_sels.len() > 1 || (best_tier == Some(4) && tier4_raw.len() > 1) {
        let choices: Vec<String> = distinct_sels
            .iter()
            .map(|sel| format!("{sel} · {harness} · {account}"))
            .collect();
        return Ok(Err(choices::pick(
            "Multiple models matched; please choose the exact model · 匹配到多个型号，请选择具体型号",
            choices,
                distinct_sels.iter().map(|sel|json!({"field":"model","value":sel})).collect(),
        )?));
    }
    let (_, sel, cap) = matched.remove(0);
    Ok(Ok(DiscoveredRuntimeModel {
        selection: sel,
        effort_cap: cap,
    }))
}

fn plan_profile_spec(
    call: &Call<'_>,
    harness: &str,
    source_ref: &Value,
    model: Option<&str>,
    effort: Option<&str>,
    version: i64,
) -> Result<Value> {
    let key =
        sha256_hex(&json!([call.key(), call.args, harness, model, source_ref, effort]).to_string());
    let slug = format!("chat-{}", &key[..16]);
    let name = call
        .args
        .get("new_profile")
        .map(|_| field(call.args, "new_profile"))
        .transpose()?
        .unwrap_or(&slug);
    let mut spec = json!({
        "action": "create",
        "version": version,
        "name": name,
        "profile_id": slug,
        "request_id": format!("{slug}-save"),
        "harness": harness,
        "model": model,
    });
    if !source_ref.is_null() {
        spec["source_ref"] = source_ref.clone();
    }
    if let Some(eff) = effort {
        spec["effort"] = json!(eff);
    }
    Ok(spec)
}

fn build_seat_field_diff(
    old: &Value,
    old_account: &Value,
    new: &Value,
    new_account: &Value,
    source: &Value,
) -> (Vec<Value>, Vec<Value>) {
    let mut inherited = Vec::new();
    let mut changed = Vec::new();
    for (name, old_val, new_val) in [
        ("harness", &old["harness"], &new["harness"]),
        ("account", old_account, new_account),
        ("model", &old["model"], &new["model"]),
        ("effort", &old["effort"], &new["effort"]),
        ("profile_id", &old["profile_id"], &new["profile_id"]),
    ] {
        if old_val == new_val {
            inherited.push(json!({"field": name, "value": new_val}));
        } else {
            changed.push(json!({"field": name, "before": old_val, "after": new_val}));
        }
    }
    if source.is_string() {
        inherited.push(json!({"field": "resolution_source", "value": source}));
    }
    (inherited, changed)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn preview(
    call: &Call<'_>,
    env: &Value,
    prior: &Value,
    p: &ProjectRecord,
    b: &mut Board,
    people: &[Value],
    target: Value,
) -> Result<Preview> {
    let executing_without_disc =
        prior["state"] == "executing" && env.get("discovery").filter(|v| !v.is_null()).is_none();
    let a = call.args;
    models::check_fields(
        a,
        &[
            "action",
            "project",
            "people",
            "role",
            "exclude",
            "profile",
            "new_profile",
            "harness",
            "account",
            "model",
            "effort",
            "inherit",
            "reset_model",
            "reset_effort",
        ],
    )?;
    let inherit_reset = flag(a, "inherit")?;
    let model_spec = parse_model_spec(a)?;
    let effort_spec = parse_effort_spec(a)?;
    let req_harness = a.get("harness").map(|_| models::harness(a)).transpose()?;
    let req_profile = a.get("profile").map(|_| field(a, "profile")).transpose()?;
    let req_account = a
        .get("account")
        .filter(|v| !v.is_null())
        .map(|_| field(a, "account").map(str::trim))
        .transpose()?;
    let req_new_profile = a
        .get("new_profile")
        .map(|_| field(a, "new_profile"))
        .transpose()?;

    if inherit_reset
        && (req_profile.is_some()
            || req_new_profile.is_some()
            || req_account.is_some()
            || !matches!(model_spec, FieldSpec::Unspecified)
            || !matches!(effort_spec, FieldSpec::Unspecified))
    {
        return invalid("ambiguous_model_setting");
    }
    if !inherit_reset
        && req_profile.is_none()
        && req_new_profile.is_none()
        && req_account.is_none()
        && req_harness.is_none()
        && matches!(model_spec, FieldSpec::Unspecified)
        && matches!(effort_spec, FieldSpec::Unspecified)
    {
        return invalid("runtime_change_required");
    }

    let proj_uid = field(&target, "instance")?;
    let snapshot = p.snapshot_id.is_some();
    let scene = if snapshot { "snapshot" } else { "work" };
    let (selected, ref_diffs) = match choose(call, a, people, (&p.name, proj_uid))? {
        Ok(pair) => pair,
        Err(q) => return Ok(q),
    };
    let db = call.db;
    let catalog = models::list(db, models::version(db)?)?;
    let catalog_ver = catalog["version"].as_i64().unwrap_or_default();

    let mut create_list: Vec<Value> = Vec::new();
    let mut changes = Vec::new();
    let mut any_effective_directive = inherit_reset
        || req_profile.is_some()
        || req_new_profile.is_some()
        || req_account.is_some()
        || !matches!(model_spec, FieldSpec::Unspecified)
        || !matches!(effort_spec, FieldSpec::Unspecified);
    let mut pending_discovery_targets: Vec<Value> = Vec::new();
    let mut pending_discovery_omitted: usize = 0;

    for person in &selected {
        let id = field(person, "id")?;
        let seat_role = if b.leader(id) { "leader" } else { "member" };
        let current = json!(b.pending_runtimes.get(id).unwrap_or(&b.seats[id]));
        let cur_harness = field(&current, "harness")?;

        if inherit_reset {
            let target_harness = req_harness.as_deref().unwrap_or(cur_harness).to_owned();
            if target_harness != cur_harness {
                any_effective_directive = true;
            }
            if !is_installed(env, &target_harness) {
                return Ok(Preview::Unavailable("host_not_installed"));
            }
            changes.push(json!({
                "agent": id,
                "harness": target_harness,
                "inherit": true,
            }));
            continue;
        }

        // 1. Resolve target harness, account/source_ref, and base fields WITHOUT ever silently
        //    picking a foreign account or failing on 0 saved profiles when explicit harness == current harness.
        //    When an explicit `profile` is requested without `harness`, derive `target_harness` from that profile.
        let (
            target_harness,
            target_source_ref,
            target_account,
            base_model,
            base_effort,
            was_profile_bound,
        ): (
            String,
            Value,
            String,
            Option<String>,
            Option<String>,
            Option<Value>,
        ) = if let Some(want_prof) = req_profile {
            let matching_all: Vec<&Value> = entries(&catalog["profiles"])
                .iter()
                .filter(|v| {
                    v["disabled"] != true
                        && (v["profile_id"].as_str() == Some(want_prof)
                            || v["name"]
                                .as_str()
                                .is_some_and(|n| people::fold(n) == people::fold(want_prof)))
                })
                .collect();
            if matching_all.is_empty() {
                return Ok(Preview::Unavailable("profile_not_found"));
            }
            if req_harness.as_deref().is_some_and(|h| {
                matching_all
                    .iter()
                    .all(|v| v["harness"].as_str() != Some(h))
            }) {
                return Ok(Preview::Unavailable("profile_harness_mismatch"));
            }
            let matching_harness: Vec<&Value> = matching_all
                .into_iter()
                .filter(|v| {
                    req_harness
                        .as_deref()
                        .is_none_or(|h| v["harness"].as_str() == Some(h))
                })
                .collect();
            let matching_installed: Vec<&Value> = matching_harness
                .iter()
                .copied()
                .filter(|v| is_installed(env, v["harness"].as_str().unwrap_or_default()))
                .collect();
            if matching_installed.is_empty() {
                return Ok(Preview::Unavailable("host_not_installed"));
            }
            let matching_avail: Vec<&Value> = matching_installed
                .iter()
                .copied()
                .filter(|v| staffing::alias(env, v).is_some())
                .collect();
            if matching_avail.is_empty() {
                let fallback_h = req_harness
                    .as_deref()
                    .or_else(|| matching_installed[0]["harness"].as_str())
                    .unwrap_or(cur_harness);
                let choices =
                    available_account_choices_for_harness(&catalog, env, fallback_h, snapshot);
                if choices.is_empty() {
                    return Ok(Preview::Unavailable("account_unavailable"));
                }
                return choose_login(
                    "Requested profile login unavailable; choose an available account or profile · 指定实例的账号不可用，请选择可用账号或实例",
                    choices,
                );
            }
            if matching_avail.len() > 1 {
                return choices::pick(
                    "Which account and profile? · 请选择账号和模型实例",
                    matching_avail
                        .iter()
                        .map(|v| {
                            format!(
                                "{} #{} · {} · {}",
                                v["name"].as_str().unwrap_or_default(),
                                v["profile_id"].as_str().unwrap_or_default(),
                                v["harness"].as_str().unwrap_or_default(),
                                staffing::alias(env, v).unwrap_or_default()
                            )
                        })
                        .collect(),
                    matching_avail.iter().map(|p| choices::profile(p)).collect(),
                );
            }
            let prof = matching_avail[0];
            let prof_h = field(prof, "harness")?.to_owned();
            if prof_h != cur_harness {
                any_effective_directive = true;
            }
            let acc = staffing::alias(env, prof)
                .unwrap_or("host login")
                .to_owned();
            if let Some(want_acc) = req_account {
                if people::fold(&acc) != people::fold(want_acc) {
                    return Ok(Preview::Unavailable("profile_account_mismatch"));
                }
            }
            if snapshot && prof_h == "agy" && prof["source_ref"]["kind"] == "agy-oauth" {
                return Ok(Preview::Unavailable("scene_unsupported"));
            }
            (
                prof_h,
                prof["source_ref"].clone(),
                acc,
                prof["model"].as_str().map(str::to_owned),
                prof["effort"].as_str().map(str::to_owned),
                Some((*prof).clone()),
            )
        } else {
            let target_harness = req_harness.as_deref().unwrap_or(cur_harness).to_owned();
            if target_harness != cur_harness {
                any_effective_directive = true;
            }
            if !is_installed(env, &target_harness) {
                return Ok(Preview::Unavailable("host_not_installed"));
            }
            if let Some(want_acc) = req_account {
                let (src_ref, acc_name) = if people::fold(want_acc) == "host login" {
                    if snapshot && target_harness == "agy" {
                        return Ok(Preview::Unavailable("scene_unsupported"));
                    }
                    (Value::Null, "host login".to_owned())
                } else {
                    let matched_sources: Vec<&Value> = platform_sources(env)
                        .iter()
                        .filter(|s| {
                            s["harness"].as_str() == Some(target_harness.as_str())
                                && choices::account_matches(s, want_acc)
                                && s["available"] == true
                        })
                        .collect();
                    if matched_sources.is_empty() {
                        let choices = available_account_choices_for_harness(
                            &catalog,
                            env,
                            &target_harness,
                            snapshot,
                        );
                        if choices.is_empty() {
                            return Ok(Preview::Unavailable("account_unavailable"));
                        }
                        return choose_login(
                            "Requested account unavailable; choose an available account or profile · 指定账号不可用，请选择可用账号或实例",
                            choices,
                        );
                    }
                    let selected_src = if let Some(cur_match) = matched_sources
                        .iter()
                        .copied()
                        .find(|s| s["source_ref"] == current["source_ref"])
                    {
                        cur_match
                    } else {
                        let distinct_ids: BTreeSet<&str> = matched_sources
                            .iter()
                            .filter_map(|s| s["source_ref"]["source_id"].as_str())
                            .collect();
                        if distinct_ids.len() > 1 {
                            return choose_login(
                                "Multiple accounts share that alias; choose a specific profile · 存在同名账号来源，请选择具体模型实例",
                                available_account_choices_for_harness(
                                    &catalog,
                                    env,
                                    &target_harness,
                                    snapshot,
                                ),
                            );
                        }
                        matched_sources
                            .iter()
                            .copied()
                            .max_by_key(|s| s["source_ref"]["revision"].as_i64().unwrap_or(0))
                            .unwrap_or(matched_sources[0])
                    };
                    let s = selected_src;
                    if snapshot && target_harness == "agy" && s["source_ref"]["kind"] == "agy-oauth"
                    {
                        return Ok(Preview::Unavailable("scene_unsupported"));
                    }
                    (
                        s["source_ref"].clone(),
                        s["alias"].as_str().unwrap_or(want_acc).to_owned(),
                    )
                };
                let same_source = target_harness == cur_harness && src_ref == current["source_ref"];
                let bm = if target_harness == cur_harness {
                    current["model"].as_str().map(str::to_owned)
                } else {
                    None
                };
                let be = current["effort"].as_str().map(str::to_owned);
                let bp = if same_source && current["profile_id"].is_string() {
                    Some(current.clone())
                } else {
                    None
                };
                (target_harness, src_ref, acc_name, bm, be, bp)
            } else if target_harness != cur_harness {
                // Migrating host harness without explicit profile or account -> always ask explicitly!
                let choices =
                    available_account_choices_for_harness(&catalog, env, &target_harness, snapshot);
                if choices.is_empty() {
                    return Ok(Preview::Unavailable("account_unavailable"));
                }
                return choose_login(
                    "Migrating host harness; choose target account or profile · 迁移宿主需明确选择目标账号或实例",
                    choices,
                );
            } else {
                // Same harness (whether `harness` was omitted OR explicitly passed equal to `cur_harness`).
                if snapshot
                    && target_harness == "agy"
                    && (current["source_ref"].is_null()
                        || current["source_ref"]["kind"] == "agy-oauth")
                {
                    let choices = available_account_choices_for_harness(
                        &catalog,
                        env,
                        &target_harness,
                        snapshot,
                    );
                    if choices.is_empty() {
                        return Ok(Preview::Unavailable("scene_unsupported"));
                    }
                    return choose_login(
                        "Current account is incompatible with snapshot work; choose a compatible source · 当前账号不兼容快照工程，请选择兼容来源",
                        choices,
                    );
                }
                let Some(orig_acc) = staffing::alias(env, &current) else {
                    // Original account invalid/unavailable -> NEVER pick a unique foreign account!
                    let choices = available_account_choices_for_harness(
                        &catalog,
                        env,
                        &target_harness,
                        snapshot,
                    );
                    if choices.is_empty() {
                        return Ok(Preview::Unavailable("account_unavailable"));
                    }
                    return choose_login(
                        "Original account unavailable; choose a replacement account or profile · 原账号已失效，请选择替换账号或实例",
                        choices,
                    );
                };
                let bp = current["profile_id"].is_string().then(|| current.clone());
                (
                    target_harness,
                    current["source_ref"].clone(),
                    orig_acc.to_owned(),
                    current["model"].as_str().map(str::to_owned),
                    current["effort"].as_str().map(str::to_owned),
                    bp,
                )
            }
        };

        // 2. Resolve model (using shared D2 4-tier matching when an explicit model is requested).
        let wanted_eff_for_saved = match effort_spec {
            FieldSpec::ResetDefault => None,
            FieldSpec::Explicit(eff) => Some(eff),
            FieldSpec::Unspecified => base_effort.as_deref(),
        };
        let mut discovered_effort_cap: Option<Value> = None;
        let next_model: Option<String> = match model_spec {
            FieldSpec::Unspecified => {
                let source_changed =
                    req_profile.is_none() && target_source_ref != current["source_ref"];
                let effort_changed = matches!(
                    effort_spec,
                    FieldSpec::Explicit(eff) if base_effort.as_deref() != Some(eff)
                );
                if !executing_without_disc && (source_changed || effort_changed) {
                    if let Some(ref cur_m) = base_model {
                        let exact_saved_on_same_source =
                            entries(&catalog["profiles"]).iter().any(|v| {
                                v["disabled"] != true
                                    && v["harness"].as_str() == Some(target_harness.as_str())
                                    && v["source_ref"] == target_source_ref
                                    && v["model"].as_str() == Some(cur_m.as_str())
                                    && (wanted_eff_for_saved.is_none()
                                        || v["effort"].as_str() == wanted_eff_for_saved)
                            });
                        if exact_saved_on_same_source {
                            Some(cur_m.clone())
                        } else {
                            match resolve_model_on_source(
                                env,
                                &target_harness,
                                &target_account,
                                &target_source_ref,
                                cur_m,
                                seat_role,
                                scene,
                                &p.name,
                                proj_uid,
                            )? {
                                Ok(found) => {
                                    discovered_effort_cap = Some(found.effort_cap);
                                    Some(found.selection)
                                }
                                Err(Preview::Discover(plan)) => {
                                    pending_discovery_omitted +=
                                        plan["omitted_targets"].as_u64().unwrap_or(0) as usize;
                                    for t in entries(&plan["targets"]) {
                                        if !pending_discovery_targets.iter().any(|existing| {
                                            existing["harness"] == t["harness"]
                                                && existing["source_ref"] == t["source_ref"]
                                        }) {
                                            pending_discovery_targets.push(t.clone());
                                        }
                                    }
                                    continue;
                                }
                                Err(stop) => return Ok(stop),
                            }
                        }
                    } else {
                        None
                    }
                } else {
                    base_model.clone()
                }
            }
            FieldSpec::ResetDefault => None,
            FieldSpec::Explicit(raw_q) => {
                let exact_saved_on_same_source = entries(&catalog["profiles"]).iter().any(|v| {
                    v["disabled"] != true
                        && v["harness"].as_str() == Some(target_harness.as_str())
                        && v["source_ref"] == target_source_ref
                        && v["model"].as_str() == Some(raw_q)
                        && (wanted_eff_for_saved.is_none()
                            || v["effort"].as_str() == wanted_eff_for_saved)
                });
                let unchanged_base_with_effort = base_model.as_deref() == Some(raw_q)
                    && target_source_ref == current["source_ref"]
                    && (wanted_eff_for_saved.is_none()
                        || wanted_eff_for_saved == base_effort.as_deref());
                let approved_on_executing = if executing_without_disc
                    && is_installed(env, &target_harness)
                    && source_still_available(env, &target_harness, &target_source_ref)
                {
                    entries(&prior["effect"]["seats"])
                        .iter()
                        .find(|s| {
                            s["person"]["id"].as_str() == Some(id)
                                && s["new"]["harness"].as_str() == Some(target_harness.as_str())
                                && s["account"].as_str() == Some(target_account.as_str())
                        })
                        .and_then(|s| s["new"]["model"].as_str().map(str::to_owned))
                } else {
                    None
                };
                if unchanged_base_with_effort || exact_saved_on_same_source {
                    Some(raw_q.to_owned())
                } else if let Some(approved_sel) = approved_on_executing {
                    Some(approved_sel)
                } else {
                    match resolve_model_on_source(
                        env,
                        &target_harness,
                        &target_account,
                        &target_source_ref,
                        raw_q,
                        seat_role,
                        scene,
                        &p.name,
                        proj_uid,
                    )? {
                        Ok(found) => {
                            discovered_effort_cap = Some(found.effort_cap);
                            Some(found.selection)
                        }
                        Err(Preview::Discover(plan)) => {
                            pending_discovery_omitted +=
                                plan["omitted_targets"].as_u64().unwrap_or(0) as usize;
                            for t in entries(&plan["targets"]) {
                                if !pending_discovery_targets.iter().any(|existing| {
                                    existing["harness"] == t["harness"]
                                        && existing["source_ref"] == t["source_ref"]
                                }) {
                                    pending_discovery_targets.push(t.clone());
                                }
                            }
                            continue;
                        }
                        Err(stop) => return Ok(stop),
                    }
                }
            }
        };

        // 3. Resolve effort without ever silently downgrading an existing effort level!
        let next_effort: Option<String> = match effort_spec {
            FieldSpec::ResetDefault => None,
            FieldSpec::Explicit(eff) => {
                if models::effort(&target_harness, next_model.as_deref(), &json!(eff)).is_err() {
                    return Ok(Preview::Unavailable("effort_unsupported"));
                }
                if let Some(ref cap) = discovered_effort_cap {
                    if check_effort(&target_harness, Some(eff), cap) == EffortCheck::Unsupported {
                        return Ok(Preview::Unavailable("effort_unsupported"));
                    }
                }
                Some(eff.to_owned())
            }
            FieldSpec::Unspecified => {
                if let Some(ref old_eff) = base_effort {
                    let enc_ok = next_model.is_some()
                        && models::effort(&target_harness, next_model.as_deref(), &json!(old_eff))
                            .is_ok();
                    let disc_ok = discovered_effort_cap.as_ref().is_none_or(|cap| {
                        check_effort(&target_harness, Some(old_eff.as_str()), cap)
                            != EffortCheck::Unsupported
                    });
                    if enc_ok && disc_ok {
                        Some(old_eff.clone())
                    } else {
                        let mut choices = Vec::new();
                        let mut options = Vec::new();
                        if let Some(levels) = discovered_effort_cap
                            .as_ref()
                            .and_then(|c| c["levels"].as_array())
                        {
                            for l in levels.iter().filter_map(Value::as_str) {
                                choices.push(format!("{l} · 切换为该档位"));
                                options.push(json!({"field":"effort","value":l}));
                            }
                        }
                        choices.push("default · 恢复默认档位".into());
                        options.push(json!({"field":"effort","value":"default"}));
                        return choices::pick(
                            "Existing effort level is incompatible with the new model; choose effort · 原强度档位与新型号不兼容，请选择档位（不静默降级）",
                            choices,options,
                        );
                    }
                } else {
                    None
                }
            }
        };

        // 4. Emit direct seat configuration when updating a direct native seat on `host login`
        //    (unless `new_profile` or `profile` was requested), or reuse/create a profile when
        //    needed for private sources or profile-bound seats.
        let matching_saved = if req_new_profile.is_none() {
            entries(&catalog["profiles"])
                .iter()
                .filter(|v| {
                    v["disabled"] != true
                        && v["harness"].as_str() == Some(target_harness.as_str())
                        && v["source_ref"] == target_source_ref
                        && v["model"].as_str() == next_model.as_deref()
                        && v["effort"].as_str() == next_effort.as_deref()
                        && req_profile.is_none_or(|want| {
                            v["profile_id"].as_str() == Some(want)
                                || v["name"]
                                    .as_str()
                                    .is_some_and(|n| people::fold(n) == people::fold(want))
                        })
                })
                .min_by_key(|v| {
                    was_profile_bound
                        .as_ref()
                        .is_none_or(|bp| v["profile_id"] != bp["profile_id"])
                })
        } else {
            None
        };

        let is_direct_host_seat =
            target_source_ref.is_null() && was_profile_bound.is_none() && req_profile.is_none();

        let mut binding = if req_new_profile.is_none() && is_direct_host_seat {
            let mut direct = json!({
                "agent": id,
                "harness": target_harness,
                "model": next_model,
            });
            let had_source_pref = b
                .preferences
                .get(id)
                .and_then(|m| m.get(&target_harness))
                .is_some_and(|s| s.source_ref.is_some())
                || b.seats
                    .get(id)
                    .is_some_and(|s| s.harness == target_harness && s.source_ref.is_some());
            let had_prior_effort = current["effort"].is_string()
                || b.preferences
                    .get(id)
                    .and_then(|m| m.get(&target_harness))
                    .is_some_and(|s| s.effort.is_some());
            if let Some(ref eff) = next_effort {
                direct["effort"] = json!(eff);
            } else if matches!(effort_spec, FieldSpec::ResetDefault) || had_prior_effort {
                direct["effort"] = Value::Null;
            }
            if direct.get("effort").is_some() && had_source_pref {
                direct["host_login"] = json!(true);
            }
            direct
        } else if let Some(saved_prof) = matching_saved {
            let mut b_ref = staffing::binding(saved_prof);
            b_ref["agent"] = json!(id);
            b_ref
        } else {
            let mut entry = plan_profile_spec(
                call,
                &target_harness,
                &target_source_ref,
                next_model.as_deref(),
                next_effort.as_deref(),
                catalog_ver,
            )?;
            let already_planned = create_list
                .iter()
                .find(|v| v["profile_id"] == entry["profile_id"]);
            if already_planned.is_none() {
                if !create_list.is_empty() && req_new_profile.is_some() {
                    return Ok(Preview::Unavailable("multiple_profile_settings"));
                }
                entry["version"] = json!(catalog_ver + create_list.len() as i64);
                create_list.push(entry.clone());
            }
            let mut b_ref = json!({"profile_id": entry["profile_id"], "revision": 1});
            b_ref["agent"] = json!(id);
            b_ref
        };
        if binding.get("agent").is_none() {
            binding["agent"] = json!(id);
        }
        changes.push(binding);
    }

    if !pending_discovery_targets.is_empty() {
        const MAX_DISCOVERY_TARGETS: usize = 8;
        let extra = pending_discovery_targets
            .len()
            .saturating_sub(MAX_DISCOVERY_TARGETS);
        pending_discovery_targets.truncate(MAX_DISCOVERY_TARGETS);
        return Ok(Preview::Discover(json!({
            "targets": pending_discovery_targets,
            "omitted_targets": pending_discovery_omitted + extra,
        })));
    }

    if !any_effective_directive {
        return invalid("runtime_change_required");
    }

    let mut input = json!({
        "action": "runtime.preview",
        "expected_instance": target["instance"],
        "version": b.version,
        "changes": changes,
    });
    let result = dry_run(db, || {
        for entry in &create_list {
            models::write_model(db, entry)?;
        }
        b.runtime_batch(db, p, &input, false, Some(&installed(env)))
    })?;
    let mut seats = Vec::new();
    for (person, change) in selected.iter().zip(entries(&result["effects"])) {
        let mut item = change.clone();
        let pending_acc = json!(staffing::alias(env, &change["pending"]));
        let new_acc = json!(staffing::alias(env, &change["new"]));
        let old_acc = json!(staffing::alias(env, &change["old"]));
        let (inherited, changed_fields) = build_seat_field_diff(
            &change["old"],
            &old_acc,
            &change["new"],
            &new_acc,
            &change["source"],
        );
        item["pending_account"] = pending_acc;
        item["account"] = new_acc;
        item["old_account"] = old_acc;
        item["inherited"] = json!(inherited);
        item["changed_fields"] = json!(changed_fields);
        item["person"] = person.clone();
        seats.push(item);
    }
    input["action"] = json!("runtime.batch");
    input["preview"] = result["preview"].clone();
    let mut plan_obj = json!({
        "kind": "assignment",
        "action": "runtime",
        "target": target,
        "create": create_list,
        "seats": seats,
        "input": input,
    });
    if !ref_diffs.is_empty() {
        plan_obj["reference_diffs"] = json!(ref_diffs);
    }
    Ok(Preview::Plan(plan_obj))
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    id: &str,
    e: &Value,
    env: &Value,
) -> Result<ControlOutcome> {
    for spec in entries(&e["create"]) {
        models::write_model(tx, spec)?;
    }
    let mut input = e["input"].clone();
    input["request_id"] = json!(format!("chat-{id}-seats"));
    Store::work_tx(
        tx,
        field(&e["target"], "project")?,
        "0",
        &input,
        Some(&installed(env)),
    )
}
