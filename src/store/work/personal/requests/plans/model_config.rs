//! Narrow domain tool `chat_model_config` for independent maintenance of
//! visible model settings (M67 D6, O32–O34):
//! - Shared `model_profiles` create / save-as / edit / enable / disable / delete (`O33`)
//! - Organization & project `model_defaults` set / clear (`O34`)
//! - Seat runtime preference & pending switch cleanup (`O32`)
//! - Organization & person `chat_profiles` bind / unbind (`O34`)
//! - `secretary` / `manager` service role model & timezone updates (`O34`)
//!
//! Enforces the `O34` field boundary table: never exposes or accepts raw
//! `source_ref.source_id`, private paths, API keys, or OAuth tokens, and explains local-retained controls when a boundary is hit.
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

fn local_retained_summary() -> Value {
    json!({
        "local_only": [
            {"field": "model-sources (auth.json / API key / OAuth / base_url)", "entrypoint": "mpa models source import <harness> <alias> <dir>"},
            {"field": "immediate 15-minute read permission revoke (/revoke)", "entrypoint": "/revoke"},
            {"field": "paired device bearer tokens", "entrypoint": "local pairing panel"}
        ],
        "proposable_here": [
            "profile_create",
            "profile_edit",
            "profile_enable",
            "profile_disable",
            "profile_delete",
            "default_set",
            "default_clear",
            "runtime_clean",
            "chat_bind",
            "chat_unbind",
            "service_set"
        ]
    })
}

fn resolve_profile_by_name_or_id<'a>(
    profiles: &'a [Value],
    want: &str,
    include_disabled: bool,
) -> Result<std::result::Result<&'a Value, Preview>> {
    let trimmed = want.trim();
    if let Some(exact) = profiles.iter().find(|p| {
        (include_disabled || p["disabled"] != true) && p["profile_id"].as_str() == Some(trimmed)
    }) {
        return Ok(Ok(exact));
    }
    let matches: Vec<&Value> = profiles
        .iter()
        .filter(|p| {
            (include_disabled || p["disabled"] != true)
                && p["name"]
                    .as_str()
                    .is_some_and(|n| people::fold(n) == people::fold(trimmed))
        })
        .collect();
    match matches.as_slice() {
        [one] => Ok(Ok(*one)),
        [] => Ok(Err(Preview::Unavailable("profile_not_found"))),
        many => Ok(Err(choices::pick(
            "Multiple profiles share that name; choose exact profile · 存在同名模型实例，请选择具体实例",
            many.iter()
                .map(|p| {
                    format!(
                        "{} #{} · {} · v{}",
                        p["name"].as_str().unwrap_or_default(),
                        p["profile_id"].as_str().unwrap_or_default(),
                        p["harness"].as_str().unwrap_or_default(),
                        p["revision"]
                    )
                })
                .collect(),
                many.iter().map(|p|choices::profile(p)).collect(),
        )?)),
    }
}

fn resolve_source_by_alias(
    env: &Value,
    harness: &str,
    want_account: Option<&str>,
    fallback_source: Option<&Value>,
) -> Result<std::result::Result<(Value, String), Preview>> {
    let Some(acc) = want_account.map(str::trim).filter(|s| !s.is_empty()) else {
        if let Some(src) = fallback_source {
            if src.is_null() {
                return Ok(Ok((Value::Null, "host login".to_owned())));
            }
            if let Some(found) = platform_sources(env)
                .iter()
                .find(|s| &s["source_ref"] == src && s["available"] == true)
            {
                return Ok(Ok((
                    src.clone(),
                    found["alias"].as_str().unwrap_or("source").to_owned(),
                )));
            }
            return Ok(Err(Preview::Unavailable("model_source_unavailable")));
        }
        return Ok(Ok((Value::Null, "host login".to_owned())));
    };
    if people::fold(acc) == "host login" {
        return Ok(Ok((Value::Null, "host login".to_owned())));
    }
    let matched: Vec<&Value> = platform_sources(env)
        .iter()
        .filter(|s| {
            s["harness"].as_str() == Some(harness)
                && choices::account_matches(s, acc)
                && s["available"] == true
        })
        .collect();
    match matched.as_slice() {
        [s] => Ok(Ok((
            s["source_ref"].clone(),
            s["alias"].as_str().unwrap_or(acc).to_owned(),
        ))),
        [] => Ok(Err(Preview::Unavailable("model_source_unavailable"))),
        many => {
            if let Some(fb) = fallback_source.filter(|v| !v.is_null()) {
                if let Some(cur) = many.iter().copied().find(|s| &s["source_ref"] == fb) {
                    return Ok(Ok((
                        cur["source_ref"].clone(),
                        cur["alias"].as_str().unwrap_or(acc).to_owned(),
                    )));
                }
            }
            let distinct_ids: BTreeSet<&str> = many
                .iter()
                .filter_map(|s| s["source_ref"]["source_id"].as_str())
                .collect();
            if distinct_ids.len() == 1 {
                let latest = many
                    .iter()
                    .copied()
                    .max_by_key(|s| s["source_ref"]["revision"].as_i64().unwrap_or(0))
                    .unwrap_or(many[0]);
                return Ok(Ok((
                    latest["source_ref"].clone(),
                    latest["alias"].as_str().unwrap_or(acc).to_owned(),
                )));
            }
            Ok(Err(choices::pick(
                "Multiple matching accounts; choose exact account · 存在多个匹配账号，请选择具体账号",
                matched
                    .iter()
                    .map(|s| format!("{} · {} · {}",s["alias"].as_str().unwrap_or_default(),
                       s["harness"].as_str().unwrap_or_default(),&choices::account_ref(s)[8..16]))
                    .collect(),
                matched.iter().map(|s|choices::account(s)).collect(),
            )?))
        }
    }
}

fn verify_or_match_model(
    env: &Value,
    harness: &str,
    account: &str,
    source_ref: &Value,
    raw_query: &str,
    role: &str,
    scene: &str,
) -> Result<std::result::Result<(String, Value), Preview>> {
    let Some(discovery_data) = env.get("discovery").filter(|v| !v.is_null()) else {
        let plan = build_discovery_plan_for(
            env,
            Some(harness),
            Some(account),
            role,
            scene,
            None,
            None,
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
            || (scope == "unsupported" && reason != Some("scene_unsupported"))
        {
            unsupported_manual_ok = true;
            continue;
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
            return Ok(Ok((validated, json!({"kind": "unknown"}))));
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
    Ok(Ok((sel, cap)))
}

fn summarize_references(db: &Connection, refs: &[Value]) -> Result<Value> {
    let mut projects: BTreeSet<String> = BTreeSet::new();
    let mut active_runs = 0usize;
    for r in refs {
        if let Some(p) = r["project"].as_str() {
            if projects.insert(p.to_owned()) {
                let cnt: i64 = db.query_row(
                    "SELECT count(*) FROM work_runs WHERE project=?1 AND ended_ms IS NULL",
                    [p],
                    |row| row.get(0),
                )?;
                active_runs += cnt.max(0) as usize;
            }
        }
    }
    let preview: Vec<Value> = refs.iter().take(16).cloned().collect();
    Ok(json!({
        "total": refs.len(),
        "truncated": refs.len() > 16,
        "affected_projects": projects.into_iter().collect::<Vec<_>>(),
        "active_runs_in_affected_projects": active_runs,
        "items": preview,
    }))
}

fn resolve_single_project(call: &Call<'_>) -> Result<std::result::Result<Value, Preview>> {
    let mut refs = call.targets()?;
    if lookup::needs_project_clarification(&refs) {
        return Ok(Err(choices::project(&refs)?));
    }
    let Some(target) = refs.pop() else {
        return Ok(Err(Preview::Unavailable("project_not_found")));
    };
    Ok(Ok(target))
}

pub(super) fn preview(call: &Call<'_>, env: &Value, prior: &Value) -> Result<Preview> {
    let executing_without_disc =
        prior["state"] == "executing" && env.get("discovery").filter(|v| !v.is_null()).is_none();
    let a = call.args;
    models::check_fields(
        a,
        &[
            "action",
            "profile",
            "profile_id",
            "base_profile",
            "name",
            "harness",
            "account",
            "model",
            "effort",
            "reset_model",
            "reset_effort",
            "project",
            "role",
            "person",
            "clean_mode",
            "chat_scope",
            "service_role",
            "clear",
            "timezone",
        ],
    )?;
    let action = field(a, "action")?;
    let db = call.db;
    let ver = models::version(db)?;
    let catalog = models::list(db, ver)?;
    let profiles = entries(&catalog["profiles"]);

    match action {
        "profile_create" => {
            let base = if let Some(bp) = a
                .get("base_profile")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "base_profile"))
                .transpose()?
            {
                match resolve_profile_by_name_or_id(profiles, bp, true)? {
                    Ok(p) => Some(p),
                    Err(stop) => return Ok(stop),
                }
            } else {
                None
            };
            let h = if a.get("harness").is_some() {
                models::harness(a)?
            } else if let Some(b) = base {
                field(b, "harness")?.to_owned()
            } else {
                return invalid("missing_harness");
            };
            if !is_installed(env, &h) {
                return Ok(Preview::Unavailable("host_not_installed"));
            }
            let (source_ref, account) = match resolve_source_by_alias(
                env,
                &h,
                a.get("account")
                    .filter(|v| !v.is_null())
                    .map(|_| field(a, "account"))
                    .transpose()?,
                base.map(|b| &b["source_ref"]),
            )? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let reset_m = flag(a, "reset_model")?;
            let reset_e = flag(a, "reset_effort")?;
            if reset_e && a.get("effort").is_some() {
                return invalid("conflicting_effort_reset");
            }
            let explicit_eff = if reset_e {
                None
            } else if let Some(raw_e) = a
                .get("effort")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "effort"))
                .transpose()?
            {
                let trimmed = raw_e.trim();
                (people::fold(trimmed) != "default").then_some(trimmed)
            } else {
                None
            };
            let wanted_eff = if reset_e {
                None
            } else {
                explicit_eff.or_else(|| base.and_then(|b| b["effort"].as_str()))
            };
            let mut disc_cap: Option<Value> = None;
            let mut next_model: Option<String> = if reset_m {
                if a.get("model").is_some() {
                    return invalid("conflicting_model_reset");
                }
                None
            } else if let Some(raw_m) = a
                .get("model")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "model"))
                .transpose()?
            {
                if matches!(
                    people::fold(raw_m.trim()).as_str(),
                    "default" | "host_default"
                ) {
                    None
                } else {
                    let already_exact = profiles.iter().any(|p| {
                        p["disabled"] != true
                            && p["harness"].as_str() == Some(h.as_str())
                            && p["source_ref"] == source_ref
                            && p["model"].as_str() == Some(raw_m.trim())
                            && (wanted_eff.is_none() || p["effort"].as_str() == wanted_eff)
                    });
                    let approved_on_executing = if executing_without_disc
                        && prior["effect"]["action"] == "profile_create"
                        && prior["effect"]["harness"].as_str() == Some(h.as_str())
                        && prior["effect"]["account"].as_str() == Some(account.as_str())
                        && source_still_available(env, &h, &source_ref)
                        && is_installed(env, &h)
                    {
                        prior["effect"]["model"].as_str().map(str::to_owned)
                    } else {
                        None
                    };
                    if already_exact {
                        Some(raw_m.trim().to_owned())
                    } else if let Some(approved_sel) = approved_on_executing {
                        Some(approved_sel)
                    } else {
                        match verify_or_match_model(
                            env,
                            &h,
                            &account,
                            &source_ref,
                            raw_m.trim(),
                            "member",
                            "default",
                        )? {
                            Ok((sel, cap)) => {
                                disc_cap = Some(cap);
                                Some(sel)
                            }
                            Err(stop) => return Ok(stop),
                        }
                    }
                }
            } else if let Some(b) = base {
                b["model"].as_str().map(str::to_owned)
            } else {
                None
            };

            if disc_cap.is_none() && !executing_without_disc {
                if let Some(cur_m) = next_model.clone() {
                    let already_verified = profiles.iter().any(|p| {
                        p["disabled"] != true
                            && p["harness"].as_str() == Some(h.as_str())
                            && p["source_ref"] == source_ref
                            && p["model"].as_str() == Some(cur_m.as_str())
                            && (wanted_eff.is_none() || p["effort"].as_str() == wanted_eff)
                    });
                    if !already_verified {
                        match verify_or_match_model(
                            env,
                            &h,
                            &account,
                            &source_ref,
                            &cur_m,
                            "member",
                            "default",
                        )? {
                            Ok((sel, cap)) => {
                                disc_cap = Some(cap);
                                next_model = Some(sel);
                            }
                            Err(stop) => return Ok(stop),
                        }
                    }
                }
            }

            let next_effort: Option<String> = if reset_e {
                None
            } else if let Some(raw_e) = a
                .get("effort")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "effort"))
                .transpose()?
            {
                if people::fold(raw_e.trim()) == "default" {
                    None
                } else {
                    let e = raw_e.trim();
                    if models::effort(&h, next_model.as_deref(), &json!(e)).is_err() {
                        return Ok(Preview::Unavailable("effort_unsupported"));
                    }
                    if let Some(ref cap) = disc_cap {
                        if check_effort(&h, Some(e), cap) == EffortCheck::Unsupported {
                            return Ok(Preview::Unavailable("effort_unsupported"));
                        }
                    }
                    Some(e.to_owned())
                }
            } else if let Some(b) = base {
                if let Some(old_e) = b["effort"].as_str() {
                    if next_model.is_some()
                        && models::effort(&h, next_model.as_deref(), &json!(old_e)).is_ok()
                        && disc_cap.as_ref().is_none_or(|c| {
                            check_effort(&h, Some(old_e), c) != EffortCheck::Unsupported
                        })
                    {
                        Some(old_e.to_owned())
                    } else {
                        return Ok(Preview::Unavailable("reselect_effort"));
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let slug = if let Some(pid) = a
                .get("profile_id")
                .or_else(|| a.get("profile"))
                .filter(|v| !v.is_null())
                .map(|v| v.as_str().unwrap_or_default().trim())
                .filter(|s| !s.is_empty())
            {
                pid.to_owned()
            } else {
                let key = sha256_hex(
                    &json!([call.key(), a, h, next_model, source_ref, next_effort]).to_string(),
                );
                format!("chat-{}", &key[..16])
            };
            let disp_name = a
                .get("name")
                .filter(|v| !v.is_null())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    next_model
                        .clone()
                        .unwrap_or_else(|| format!("{h}-default"))
                        .chars()
                        .take(120)
                        .collect()
                });
            let mut spec = json!({
                "action": "create",
                "version": ver,
                "request_id": format!("chat-{}-pcreate", &sha256_hex(&slug)[..12]),
                "profile_id": slug,
                "name": disp_name,
                "harness": h,
                "model": next_model,
            });
            if !source_ref.is_null() {
                spec["source_ref"] = source_ref;
            }
            if let Some(ref eff) = next_effort {
                spec["effort"] = json!(eff);
            }
            let dry = dry_run(db, || models::write_model(db, &spec))?;
            Ok(Preview::Plan(json!({
                "kind": "model_config",
                "action": "profile_create",
                "config_scope": "shared_profile",
                "catalog_version": ver,
                "profile_id": dry["profile_id"],
                "revision": dry["revision"],
                "name": disp_name,
                "harness": h,
                "account": account,
                "model": next_model,
                "effort": next_effort,
                "base_profile": base.map(|b| b["profile_id"].clone()).unwrap_or(Value::Null),
                "effective_when": "on_approval_for_future_bindings",
                "references_total": 0,
                "local_retained": local_retained_summary(),
                "spec": spec,
            })))
        }

        "profile_edit" => {
            let want = a
                .get("profile")
                .or_else(|| a.get("profile_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Request("missing_profile".into()))?;
            let existing = match resolve_profile_by_name_or_id(profiles, want, true)? {
                Ok(p) => p,
                Err(stop) => return Ok(stop),
            };
            let pid = field(existing, "profile_id")?.to_owned();
            let prev_rev = existing["revision"].as_i64().unwrap_or(1);
            let h = field(existing, "harness")?.to_owned();
            if a.get("harness")
                .filter(|v| !v.is_null())
                .is_some_and(|v| v.as_str() != Some(h.as_str()))
            {
                return Ok(Preview::Unavailable("profile_harness_mismatch"));
            }
            if !is_installed(env, &h) {
                return Ok(Preview::Unavailable("host_not_installed"));
            }
            let (source_ref, account) = match resolve_source_by_alias(
                env,
                &h,
                a.get("account")
                    .filter(|v| !v.is_null())
                    .map(|_| field(a, "account"))
                    .transpose()?,
                Some(&existing["source_ref"]),
            )? {
                Ok(pair) => pair,
                Err(stop) => return Ok(stop),
            };
            let old_acc = staffing::alias(env, existing)
                .unwrap_or("unavailable")
                .to_owned();
            let reset_m = flag(a, "reset_model")?;
            let reset_e = flag(a, "reset_effort")?;
            if reset_e && a.get("effort").is_some() {
                return invalid("conflicting_effort_reset");
            }
            let explicit_eff = if reset_e {
                None
            } else if let Some(raw_e) = a
                .get("effort")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "effort"))
                .transpose()?
            {
                let trimmed = raw_e.trim();
                (people::fold(trimmed) != "default").then_some(trimmed)
            } else {
                None
            };
            let wanted_eff = if reset_e {
                None
            } else {
                explicit_eff.or_else(|| existing["effort"].as_str())
            };
            let mut disc_cap: Option<Value> = None;
            let mut next_model: Option<String> = if reset_m {
                if a.get("model").is_some() {
                    return invalid("conflicting_model_reset");
                }
                None
            } else if let Some(raw_m) = a
                .get("model")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "model"))
                .transpose()?
            {
                if matches!(
                    people::fold(raw_m.trim()).as_str(),
                    "default" | "host_default"
                ) {
                    None
                } else if existing["model"].as_str() == Some(raw_m.trim())
                    && source_ref == existing["source_ref"]
                    && (wanted_eff.is_none() || existing["effort"].as_str() == wanted_eff)
                {
                    Some(raw_m.trim().to_owned())
                } else if executing_without_disc
                    && prior["effect"]["action"] == "profile_edit"
                    && prior["effect"]["profile_id"] == existing["profile_id"]
                    && prior["effect"]["harness"].as_str() == Some(h.as_str())
                    && prior["effect"]["account"].as_str() == Some(account.as_str())
                    && source_still_available(env, &h, &source_ref)
                    && is_installed(env, &h)
                    && prior["effect"]["model"].is_string()
                {
                    prior["effect"]["model"].as_str().map(str::to_owned)
                } else {
                    match verify_or_match_model(
                        env,
                        &h,
                        &account,
                        &source_ref,
                        raw_m.trim(),
                        "member",
                        "default",
                    )? {
                        Ok((sel, cap)) => {
                            disc_cap = Some(cap);
                            Some(sel)
                        }
                        Err(stop) => return Ok(stop),
                    }
                }
            } else {
                existing["model"].as_str().map(str::to_owned)
            };

            if disc_cap.is_none() && !executing_without_disc {
                if let Some(cur_m) = next_model.clone() {
                    let source_changed = source_ref != existing["source_ref"];
                    let effort_changed = wanted_eff
                        .is_some_and(|want_e| existing["effort"].as_str() != Some(want_e));
                    if source_changed || effort_changed {
                        match verify_or_match_model(
                            env,
                            &h,
                            &account,
                            &source_ref,
                            &cur_m,
                            "member",
                            "default",
                        )? {
                            Ok((sel, cap)) => {
                                disc_cap = Some(cap);
                                next_model = Some(sel);
                            }
                            Err(stop) => return Ok(stop),
                        }
                    }
                }
            }

            let next_effort: Option<String> = if reset_e {
                None
            } else if let Some(raw_e) = a
                .get("effort")
                .filter(|v| !v.is_null())
                .map(|_| field(a, "effort"))
                .transpose()?
            {
                if people::fold(raw_e.trim()) == "default" {
                    None
                } else {
                    let e = raw_e.trim();
                    if models::effort(&h, next_model.as_deref(), &json!(e)).is_err() {
                        return Ok(Preview::Unavailable("effort_unsupported"));
                    }
                    if let Some(ref cap) = disc_cap {
                        if check_effort(&h, Some(e), cap) == EffortCheck::Unsupported {
                            return Ok(Preview::Unavailable("effort_unsupported"));
                        }
                    }
                    Some(e.to_owned())
                }
            } else if let Some(old_e) = existing["effort"].as_str() {
                if next_model.is_some()
                    && models::effort(&h, next_model.as_deref(), &json!(old_e)).is_ok()
                    && disc_cap.as_ref().is_none_or(|c| {
                        check_effort(&h, Some(old_e), c) != EffortCheck::Unsupported
                    })
                {
                    Some(old_e.to_owned())
                } else {
                    return Ok(Preview::Unavailable("reselect_effort"));
                }
            } else {
                None
            };

            let next_name = a
                .get("name")
                .filter(|v| !v.is_null())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| existing["name"].as_str().unwrap_or(&pid))
                .to_owned();

            let spec = json!({
                "action": "edit",
                "version": ver,
                "request_id": format!("chat-{}-pedit", &sha256_hex(&format!("{pid}:{prev_rev}"))[..12]),
                "profile_id": pid,
                "revision": prev_rev,
                "name": next_name,
                "harness": h,
                "model": next_model,
                "effort": next_effort,
                "source_ref": source_ref,
            });
            let dry = dry_run(db, || models::write_model(db, &spec))?;
            let refs = models::profile_references(db, &pid)?;
            let ref_summary = summarize_references(db, &refs)?;
            Ok(Preview::Plan(json!({
                "kind": "model_config",
                "action": "profile_edit",
                "config_scope": "shared_profile",
                "catalog_version": ver,
                "profile_id": pid,
                "before_revision": prev_rev,
                "revision": dry["revision"],
                "before": {
                    "name": existing["name"],
                    "account": old_acc,
                    "model": existing["model"],
                    "effort": existing["effort"],
                },
                "name": next_name,
                "harness": h,
                "account": account,
                "model": next_model,
                "effort": next_effort,
                "references": ref_summary,
                "references_total": refs.len(),
                "effective_when": "new_revision_pinned_seats_keep_old_revision",
                "local_retained": local_retained_summary(),
                "spec": spec,
            })))
        }

        "profile_enable" | "profile_disable" | "profile_delete" => {
            let want = a
                .get("profile")
                .or_else(|| a.get("profile_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Request("missing_profile".into()))?;
            let existing = match resolve_profile_by_name_or_id(profiles, want, true)? {
                Ok(p) => p,
                Err(stop) => return Ok(stop),
            };
            let pid = field(existing, "profile_id")?.to_owned();
            let prev_rev = existing["revision"].as_i64().unwrap_or(1);
            let h = field(existing, "harness")?.to_owned();
            let acc = staffing::alias(env, existing)
                .unwrap_or("unavailable")
                .to_owned();
            let refs = models::profile_references(db, &pid)?;
            if action == "profile_delete" && !refs.is_empty() {
                return Ok(Preview::Unavailable("profile_in_use"));
            }
            if action == "profile_enable"
                && (!is_installed(env, &h)
                    || !source_still_available(env, &h, &existing["source_ref"]))
            {
                return Ok(Preview::Unavailable("model_source_unavailable"));
            }
            let model_op = match action {
                "profile_enable" => "enable",
                "profile_disable" => "disable",
                _ => "delete",
            };
            let ref_summary = summarize_references(db, &refs)?;
            let mut execution_impact = Value::Null;
            if action == "profile_enable" {
                let mut wakes_automatic = false;
                let mut active_dispatches = Vec::new();
                for proj in ref_summary["affected_projects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if let Some(pr) = Store::query_project(db, proj)? {
                        let b = Board::load(db, &pr)?;
                        if b.automatic {
                            wakes_automatic = true;
                        }
                        if let Some(g) = b.dispatch.summary(&b) {
                            active_dispatches.push(json!({"project": proj, "active_dispatch": g}));
                        }
                    }
                }
                let may_start_work = wakes_automatic || !active_dispatches.is_empty();
                execution_impact = json!({
                    "automatic_projects": wakes_automatic,
                    "active_dispatches": active_dispatches,
                    "may_start_work": may_start_work,
                });
            }
            let spec = json!({
                "action": model_op,
                "version": ver,
                "request_id": format!("chat-{}-{model_op}", &sha256_hex(&format!("{pid}:{prev_rev}"))[..12]),
                "profile_id": pid,
                "revision": prev_rev,
            });
            let dry = dry_run(db, || models::write_model(db, &spec))?;
            let effective_when = match action {
                "profile_disable" => "blocks_next_run_across_all_revisions_active_runs_finish",
                "profile_enable" => "restores_referenced_seats_for_next_run",
                _ => "deletes_unreferenced_profile_on_approval",
            };
            let mut plan_obj = json!({
                "kind": "model_config",
                "action": action,
                "config_scope": "shared_profile",
                "catalog_version": ver,
                "profile_id": pid,
                "before_revision": prev_rev,
                "revision": dry["revision"],
                "name": existing["name"],
                "harness": h,
                "account": acc,
                "model": existing["model"],
                "effort": existing["effort"],
                "references": ref_summary,
                "references_total": refs.len(),
                "effective_when": effective_when,
                "local_retained": local_retained_summary(),
                "spec": spec,
            });
            if execution_impact.is_object() {
                plan_obj["execution_impact"] = execution_impact;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "default_set" | "default_clear" => {
            let h = models::harness(a)?;
            let has_proj = a
                .get("project")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let (target_proj, role) = if has_proj {
                let mut t = match resolve_single_project(call)? {
                    Ok(v) => v,
                    Err(stop) => return Ok(stop),
                };
                if let Some(pname) = t["project"].as_str().map(str::to_owned) {
                    if let Some(pr) = Store::query_project(db, &pname)? {
                        let b = Board::load(db, &pr)?;
                        t["version"] = json!(b.version);
                        t["automatic"] = json!(b.automatic);
                        t["active_dispatch"] = b.dispatch.summary(&b).unwrap_or(Value::Null);
                    }
                }
                let r = a
                    .get("role")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Request("invalid_default_role".into()))?;
                if !matches!(r, "leader" | "member") {
                    return invalid("invalid_default_role");
                }
                (Some(t), r)
            } else {
                if a.get("role").filter(|v| !v.is_null()).is_some() {
                    return invalid("invalid_default_scope");
                }
                (None, "")
            };
            let scope_uid = target_proj
                .as_ref()
                .and_then(|t| t["instance"].as_str())
                .unwrap_or("");
            let before_default = entries(&catalog["defaults"])
                .iter()
                .find(|d| {
                    d["instance"].as_str() == Some(scope_uid)
                        && d["role"].as_str() == Some(role)
                        && d["harness"].as_str() == Some(h.as_str())
                })
                .cloned()
                .unwrap_or(Value::Null);

            let mut spec = json!({
                "action": "default.set",
                "version": ver,
                "request_id": format!("chat-def-{}", &sha256_hex(&json!([call.key(), scope_uid, role, h, action]).to_string())[..12]),
                "harness": h,
            });
            if let Some(ref tp) = target_proj {
                spec["project"] = tp["project"].clone();
                spec["expected_instance"] = tp["instance"].clone();
                spec["role"] = json!(role);
            }
            let (chosen_prof_id, chosen_rev, chosen_summary) = if action == "default_clear" {
                if a.get("profile").is_some() || a.get("profile_id").is_some() {
                    return invalid("unexpected_profile_on_clear");
                }
                spec["profile_id"] = Value::Null;
                (Value::Null, Value::Null, Value::Null)
            } else {
                let want = a
                    .get("profile")
                    .or_else(|| a.get("profile_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Request("missing_profile".into()))?;
                let prof = match resolve_profile_by_name_or_id(profiles, want, false)? {
                    Ok(p) => p,
                    Err(stop) => return Ok(stop),
                };
                if prof["harness"].as_str() != Some(h.as_str()) {
                    return Ok(Preview::Unavailable("profile_harness_mismatch"));
                }
                let Some(acc) = staffing::alias(env, prof) else {
                    return Ok(Preview::Unavailable("model_source_unavailable"));
                };
                spec["profile_id"] = prof["profile_id"].clone();
                spec["revision"] = prof["revision"].clone();
                (
                    prof["profile_id"].clone(),
                    prof["revision"].clone(),
                    json!({
                        "profile_id": prof["profile_id"],
                        "revision": prof["revision"],
                        "name": prof["name"],
                        "account": acc,
                        "model": prof["model"],
                        "effort": prof["effort"],
                    }),
                )
            };
            dry_run(db, || models::write_model(db, &spec))?;
            Ok(Preview::Plan(json!({
                "kind": "model_config",
                "action": action,
                "config_scope": if target_proj.is_some() { "project_default" } else { "global_default" },
                "target": target_proj.unwrap_or(Value::Null),
                "role": if role.is_empty() { Value::Null } else { json!(role) },
                "harness": h,
                "catalog_version": ver,
                "before": before_default,
                "profile_id": chosen_prof_id,
                "revision": chosen_rev,
                "profile_summary": chosen_summary,
                "inheritance_chain": "explicit_seat -> seat_preference -> project_role_default -> global_harness_default -> host_default",
                "effective_when": "next_join_or_inheriting_seat_next_run",
                "local_retained": local_retained_summary(),
                "spec": spec,
            })))
        }

        "runtime_clean" => {
            let target = match resolve_single_project(call)? {
                Ok(t) => t,
                Err(stop) => return Ok(stop),
            };
            let proj_name = field(&target, "project")?.to_owned();
            let proj_uid = field(&target, "instance")?.to_owned();
            let p = Store::query_project(db, &proj_name)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if !matches!(p.status.as_str(), "active" | "paused")
                || migration_pending(db, &proj_name)?
            {
                return Ok(Preview::Unavailable("inactive_project"));
            }
            let clean_mode = a
                .get("clean_mode")
                .and_then(Value::as_str)
                .unwrap_or("forget_preference");
            if !matches!(
                clean_mode,
                "forget_preference" | "cancel_pending" | "reset_inherit"
            ) {
                return invalid("invalid_clean_mode");
            }
            let want_person = field(a, "person")?;
            let mut b = Board::load(db, &p)?;
            let active_dispatch = b.dispatch.summary(&b).unwrap_or(Value::Null);
            if b.enabled {
                let roster = assignment::roster(db, Some(&b))?;
                let (who, ref_diff) = match assignment::select_for_turn(
                    db,
                    call.turn,
                    &roster,
                    want_person,
                    Some((&proj_name, &proj_uid)),
                )? {
                    Ok(pair) => pair,
                    Err(stop) => return Ok(stop),
                };
                let aid = field(&who, "id")?.to_owned();
                let current_seat = json!(b.seats.get(&aid));
                let pending_seat = json!(b.pending_runtimes.get(&aid));
                match clean_mode {
                    "forget_preference" => {
                        let h = models::harness(a)?;
                        if b.seats.get(&aid).is_some_and(|s| s.harness == h)
                            || b.pending_runtimes.get(&aid).is_some_and(|s| s.harness == h)
                        {
                            return Ok(Preview::Unavailable("replace_active_binding_first"));
                        }
                        let Some(prior_pref) = b
                            .preferences
                            .get(&aid)
                            .and_then(|slots| slots.get(&h))
                            .cloned()
                        else {
                            return Ok(Preview::Unavailable("preference_not_found"));
                        };
                        let mut input = json!({
                            "action": "runtime.forget",
                            "agent": aid,
                            "harness": h,
                            "expected_instance": proj_uid,
                            "version": b.version,
                        });
                        if let Some(appt) = b.appointments.get(&aid) {
                            input["expected_appointment"] = json!(appt);
                        }
                        let mut check_input = input.clone();
                        check_input["request_id"] = json!("chat-preview-forget");
                        dry_run(db, || b.forget_runtime(&check_input))?;
                        let mut plan_obj = json!({
                            "kind": "model_config",
                            "action": "runtime_clean",
                            "clean_mode": "forget_preference",
                            "mode": "on_demand",
                            "config_scope": "seat_runtime_preference",
                            "target": {
                                "project": proj_name,
                                "instance": proj_uid,
                                "version": b.version,
                                "automatic": b.automatic,
                                "active_dispatch": active_dispatch,
                            },
                            "person": who,
                            "harness": h,
                            "forgotten": prior_pref,
                            "active_seat": current_seat,
                            "effective_when": "clears_inactive_harness_preference_keeps_shared_profiles_and_current_seat",
                            "input": input,
                        });
                        if let Some(d) = ref_diff {
                            plan_obj["reference_diff"] = d;
                        }
                        Ok(Preview::Plan(plan_obj))
                    }
                    "cancel_pending" => {
                        if !b.pending_runtimes.contains_key(&aid) {
                            return Ok(Preview::Unavailable("no_pending_runtime_change"));
                        }
                        let mut input = json!({
                            "action": "runtime.preview",
                            "expected_instance": proj_uid,
                            "version": b.version,
                            "changes": [{"agent": aid, "cancel_pending": true}],
                        });
                        let res = match dry_run(db, || {
                            b.runtime_batch(db, &p, &input, false, Some(&installed(env)))
                        }) {
                            Ok(v) => v,
                            Err(e) if e.code() == "pending_runtime_changed" => {
                                return Ok(Preview::Unavailable("no_pending_runtime_change"));
                            }
                            Err(e) => return Err(e),
                        };
                        input["action"] = json!("runtime.batch");
                        input["preview"] = res["preview"].clone();
                        let mut plan_obj = json!({
                            "kind": "model_config",
                            "action": "runtime_clean",
                            "clean_mode": "cancel_pending",
                            "mode": "on_demand",
                            "config_scope": "seat_pending_runtime",
                            "target": {
                                "project": proj_name,
                                "instance": proj_uid,
                                "version": b.version,
                                "automatic": b.automatic,
                                "active_dispatch": active_dispatch,
                            },
                            "person": who,
                            "cancelled_pending": pending_seat,
                            "active_seat": current_seat,
                            "effective_when": "cancels_queued_after_run_switch_keeps_current_seat",
                            "input": input,
                        });
                        if let Some(d) = ref_diff {
                            plan_obj["reference_diff"] = d;
                        }
                        Ok(Preview::Plan(plan_obj))
                    }
                    _ => {
                        let cur_h = b
                            .seats
                            .get(&aid)
                            .map(|s| s.harness.clone())
                            .unwrap_or_else(|| "pi".into());
                        let h = if a.get("harness").is_some() {
                            models::harness(a)?
                        } else {
                            cur_h
                        };
                        let mut input = json!({
                            "action": "runtime.preview",
                            "expected_instance": proj_uid,
                            "version": b.version,
                            "changes": [{"agent": aid, "harness": h, "inherit": true}],
                        });
                        let res = dry_run(db, || {
                            b.runtime_batch(db, &p, &input, false, Some(&installed(env)))
                        })?;
                        let eff = &res["effects"][0];
                        input["action"] = json!("runtime.batch");
                        input["preview"] = res["preview"].clone();
                        let mut plan_obj = json!({
                            "kind": "model_config",
                            "action": "runtime_clean",
                            "clean_mode": "reset_inherit",
                            "mode": "on_demand",
                            "config_scope": "seat_runtime_inherit",
                            "target": {
                                "project": proj_name,
                                "instance": proj_uid,
                                "version": b.version,
                                "automatic": b.automatic,
                                "active_dispatch": active_dispatch,
                            },
                            "person": who,
                            "harness": h,
                            "active_seat": current_seat,
                            "inherited_runtime": eff["new"],
                            "inherited_source": eff["source"],
                            "after_run": eff["after_run"],
                            "effective_when": if eff["after_run"].is_string() { "after_current_run" } else { "on_approval_next_run" },
                            "input": input,
                        });
                        if let Some(d) = ref_diff {
                            plan_obj["reference_diff"] = d;
                        }
                        Ok(Preview::Plan(plan_obj))
                    }
                }
            } else if !p.members.is_empty() && clean_mode == "forget_preference" {
                let h = models::harness(a)?;
                let directory = assignment::roster(db, None)?;
                let resident_rows: Vec<Value> = directory
                    .into_iter()
                    .filter(|row| {
                        p.members
                            .iter()
                            .any(|m| Some(m.agent_id.as_str()) == row["id"].as_str())
                    })
                    .collect();
                let (who, ref_diff) = match assignment::select_for_turn(
                    db,
                    call.turn,
                    &resident_rows,
                    want_person,
                    Some((&proj_name, &proj_uid)),
                )? {
                    Ok(pair) => pair,
                    Err(stop) => return Ok(stop),
                };
                let aid = field(&who, "id")?.to_owned();
                let res_state = roles::preview_request(
                    db,
                    &json!({"action": "resident.list", "project": proj_name}),
                    &installed(env),
                )?;
                if res_state["seats"][&aid]["harness"] == h {
                    return Ok(Preview::Unavailable("replace_active_binding_first"));
                }
                let prior_pref = &res_state["preferences"][&aid][&h];
                if !prior_pref.is_object() {
                    return Ok(Preview::Unavailable("preference_not_found"));
                }
                let input = json!({
                    "action": "resident.forget",
                    "project": proj_name,
                    "expected_instance": proj_uid,
                    "version": res_state["version"],
                    "agent": aid,
                    "harness": h,
                    "expected": prior_pref,
                });
                let mut plan_obj = json!({
                    "kind": "model_config",
                    "action": "runtime_clean",
                    "clean_mode": "forget_preference",
                    "mode": "resident",
                    "config_scope": "resident_runtime_preference",
                    "target": {
                        "project": proj_name,
                        "instance": proj_uid,
                        "version": res_state["version"],
                    },
                    "person": who,
                    "harness": h,
                    "forgotten": prior_pref,
                    "active_seat": res_state["seats"][&aid],
                    "effective_when": "clears_inactive_resident_preference_keeps_shared_profiles",
                    "input": input,
                });
                if let Some(d) = ref_diff {
                    plan_obj["reference_diff"] = d;
                }
                Ok(Preview::Plan(plan_obj))
            } else {
                Ok(Preview::Unavailable("requires_work_project"))
            }
        }

        "chat_bind" | "chat_unbind" => {
            let scope_arg = a
                .get("chat_scope")
                .and_then(Value::as_str)
                .unwrap_or_else(|| {
                    if a.get("person").filter(|v| !v.is_null()).is_some() {
                        "person"
                    } else {
                        "organization"
                    }
                });
            if !matches!(scope_arg, "organization" | "person") {
                return invalid("invalid_chat_profile_scope");
            }
            let (bind_scope, person_val, to_addr, current_rec, ref_diff) = if scope_arg == "person"
            {
                let want_p = field(a, "person")?;
                let sec_id = secretary_id(db)?;
                if want_p.trim().trim_start_matches('#') == sec_id
                    || matches!(people::fold(want_p).as_str(), "secretary" | "秘书")
                {
                    return Ok(Preview::Unavailable("secretary_uses_service_role"));
                }
                let directory = assignment::roster(db, None)?;
                let (who, diff) =
                    match assignment::select_for_turn(db, call.turn, &directory, want_p, None)? {
                        Ok(pair) => pair,
                        Err(stop) => return Ok(stop),
                    };
                let contact = address::person(db, field(&who, "id")?)?;
                let rec = profile::record(db, &contact.address.identity)?;
                ("person", who, json!(contact.address), rec, diff)
            } else {
                if a.get("person").filter(|v| !v.is_null()).is_some() {
                    return invalid("unexpected_person_for_organization_chat_default");
                }
                let rec = profile::record(db, "organization")?;
                ("default", Value::Null, Value::Null, rec, None)
            };

            let (binding_val, prof_summary) = if action == "chat_unbind" {
                if a.get("profile").is_some() || a.get("profile_id").is_some() {
                    return invalid("unexpected_profile_on_unbind");
                }
                (Value::Null, Value::Null)
            } else {
                let want = a
                    .get("profile")
                    .or_else(|| a.get("profile_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Request("missing_profile".into()))?;
                let prof = match resolve_profile_by_name_or_id(profiles, want, false)? {
                    Ok(p) => p,
                    Err(stop) => return Ok(stop),
                };
                let latest_rev = prof["revision"].as_i64().unwrap_or(1);
                let Some(acc) = staffing::alias(env, prof) else {
                    return Ok(Preview::Unavailable("model_source_unavailable"));
                };
                (
                    json!({"profile_id": prof["profile_id"], "revision": latest_rev}),
                    json!({
                        "profile_id": prof["profile_id"],
                        "revision": latest_rev,
                        "name": prof["name"],
                        "harness": prof["harness"],
                        "account": acc,
                        "model": prof["model"],
                        "effort": prof["effort"],
                    }),
                )
            };

            let mut bind_req = json!({
                "action": "personal.bind",
                "scope": bind_scope,
                "version": current_rec["version"],
                "binding": binding_val,
                "request_id": format!("chat-bind-{}", &sha256_hex(&json!([call.key(), bind_scope, to_addr, binding_val]).to_string())[..12]),
            });
            if !to_addr.is_null() {
                bind_req["to"] = to_addr;
            }
            dry_run(db, || profile::bind(db, &bind_req))?;
            let org_default = profile::record(db, "organization")?;
            let mut plan_obj = json!({
                "kind": "model_config",
                "action": action,
                "config_scope": if scope_arg == "person" { "person_chat_profile" } else { "organization_chat_default" },
                "chat_scope": scope_arg,
                "person": person_val,
                "before_version": current_rec["version"],
                "before_binding": current_rec["binding"],
                "binding": binding_val,
                "profile_summary": prof_summary,
                "fallback_after_unbind": if scope_arg == "person" {
                    if org_default["binding"].is_object() { "organization_chat_default" } else { "unconfigured" }
                } else {
                    "unconfigured_for_unbound_contacts"
                },
                "secretary_excluded": true,
                "effective_when": "next_personal_chat_turn_rotates_chat_session",
                "local_retained": local_retained_summary(),
                "input": bind_req,
            });
            if let Some(d) = ref_diff {
                plan_obj["reference_diff"] = d;
            }
            Ok(Preview::Plan(plan_obj))
        }

        "service_set" => {
            let has_tz = a.get("timezone").is_some();
            let role_opt = a
                .get("service_role")
                .or_else(|| a.get("role"))
                .filter(|v| !v.is_null())
                .map(|v| v.as_str().unwrap_or_default());
            if !has_tz && role_opt.is_none() {
                return invalid("service_role_or_timezone_required");
            }
            if let Some(r) = role_opt {
                if !matches!(r, "secretary" | "manager") {
                    return invalid("invalid_service_role");
                }
            }
            let (svc_ver, svc_policy): (i64, Value) = db.query_row(
                "SELECT version, policy FROM secretary_service WHERE slot=1",
                [],
                |row| Ok((row.get(0)?, stored_json(row.get(1)?)?)),
            )?;
            let next_tz: Option<Value> = if has_tz {
                match a.get("timezone") {
                    None | Some(Value::Null) => Some(Value::Null),
                    Some(v) => {
                        let s = v
                            .as_str()
                            .ok_or_else(|| Error::Request("invalid_timezone".into()))?
                            .trim();
                        if s.is_empty() || people::fold(s) == "default" {
                            Some(Value::Null)
                        } else {
                            secretary::check_timezone(s)?;
                            Some(json!(s))
                        }
                    }
                }
            } else {
                None
            };

            let mut role_apply_req = Value::Null;
            let mut role_effect = Value::Null;
            let mut role_before_account = Value::Null;
            let mut role_after_account = Value::Null;
            let mut create_profile_spec = Value::Null;
            if let Some(role) = role_opt {
                let clear = flag(a, "clear")?;
                if clear && role == "secretary" {
                    return Ok(Preview::Unavailable("cannot_clear_active_secretary_host"));
                }
                let old_seat = &svc_policy[role];
                let old_prof = old_seat["profile_id"].as_str().and_then(|pid| {
                    models::lookup_profile(db, pid, old_seat["revision"].as_i64())
                        .ok()
                        .flatten()
                });
                let old_source_ref = old_prof
                    .as_ref()
                    .and_then(|p| p.source_ref.as_ref())
                    .map(|s| json!(s))
                    .unwrap_or(Value::Null);
                role_before_account = if !old_seat.is_object() {
                    Value::Null
                } else if old_source_ref.is_null() {
                    json!("host login")
                } else {
                    platform_sources(env)
                        .iter()
                        .find(|s| s["source_ref"] == old_source_ref)
                        .and_then(|s| s["alias"].as_str())
                        .map(Value::from)
                        .unwrap_or_else(|| json!("unavailable"))
                };
                let change_item = if clear {
                    role_after_account = Value::Null;
                    json!({"agent": role, "clear": true})
                } else if let Some(want_prof) = a
                    .get("profile")
                    .or_else(|| a.get("profile_id"))
                    .filter(|v| !v.is_null())
                    .and_then(Value::as_str)
                {
                    let prof = match resolve_profile_by_name_or_id(profiles, want_prof, false)? {
                        Ok(p) => p,
                        Err(stop) => return Ok(stop),
                    };
                    let h = field(prof, "harness")?;
                    let Some(prof_acc) = staffing::alias(env, prof) else {
                        return Ok(Preview::Unavailable("model_source_unavailable"));
                    };
                    if !is_installed(env, h) {
                        return Ok(Preview::Unavailable("model_source_unavailable"));
                    }
                    if a.get("harness")
                        .filter(|v| !v.is_null())
                        .is_some_and(|v| v.as_str() != Some(h))
                    {
                        return Ok(Preview::Unavailable("profile_harness_mismatch"));
                    }
                    if let Some(want_acc) = a
                        .get("account")
                        .filter(|v| !v.is_null())
                        .map(|_| field(a, "account"))
                        .transpose()?
                    {
                        if people::fold(prof_acc) != people::fold(want_acc) {
                            return Ok(Preview::Unavailable("profile_account_mismatch"));
                        }
                    }
                    if flag(a, "reset_model")? && prof["model"].is_string() {
                        return invalid("conflicting_profile_constraints");
                    }
                    if let Some(want_m) = a
                        .get("model")
                        .filter(|v| !v.is_null())
                        .map(|_| field(a, "model"))
                        .transpose()?
                    {
                        let wm = want_m.trim();
                        if matches!(people::fold(wm).as_str(), "default" | "host_default") {
                            if prof["model"].is_string() {
                                return invalid("conflicting_profile_constraints");
                            }
                        } else {
                            let ok = prof["model"].as_str().is_some_and(|pm| {
                                let prov = pm.split_once('/').map(|(pr, _)| pr);
                                let bare = pm.split_once('/').map(|(_, id)| id);
                                match_tier_with_aliases(wm, prov, bare, None, &[], pm).is_some()
                            });
                            if !ok {
                                return invalid("conflicting_profile_constraints");
                            }
                        }
                    }
                    if flag(a, "reset_effort")? && prof["effort"].is_string() {
                        return invalid("conflicting_profile_constraints");
                    }
                    if let Some(want_e) = a
                        .get("effort")
                        .filter(|v| !v.is_null())
                        .map(|_| field(a, "effort"))
                        .transpose()?
                    {
                        let want_eff_opt =
                            (people::fold(want_e.trim()) != "default").then_some(want_e.trim());
                        if prof["effort"].as_str() != want_eff_opt {
                            return invalid("conflicting_profile_constraints");
                        }
                    }
                    role_after_account = json!(prof_acc);
                    json!({
                        "agent": role,
                        "profile_id": prof["profile_id"],
                        "revision": prof["revision"],
                    })
                } else {
                    let svc_state = roles::preview_request(
                        db,
                        &json!({"action": "service.list"}),
                        &installed(env),
                    )?;
                    let h = if a.get("harness").is_some() {
                        models::harness(a)?
                    } else if let Some(oh) = old_seat["harness"].as_str() {
                        oh.to_owned()
                    } else {
                        return invalid("missing_harness");
                    };
                    if !is_installed(env, &h) {
                        return Ok(Preview::Unavailable("host_not_installed"));
                    }
                    let had_source_pref =
                        !svc_state["preferences"][role][&h]["source_ref"].is_null();
                    let had_prior_effort = old_seat["effort"].is_string()
                        || svc_state["preferences"][role][&h]["effort"].is_string();

                    let req_acc = a
                        .get("account")
                        .filter(|v| !v.is_null())
                        .map(|_| field(a, "account"))
                        .transpose()?;
                    let (target_source_ref, target_account, was_profile_bound) = if let Some(
                        want_acc,
                    ) = req_acc
                    {
                        match resolve_source_by_alias(env, &h, Some(want_acc), None)? {
                            Ok((src, acc)) => {
                                let same_src = old_seat["harness"].as_str() == Some(h.as_str())
                                    && src == old_source_ref;
                                (src, acc, same_src && old_seat["profile_id"].is_string())
                            }
                            Err(stop) => return Ok(stop),
                        }
                    } else if old_seat.is_object()
                        && old_seat["harness"].as_str() == Some(h.as_str())
                    {
                        if !old_source_ref.is_null() {
                            if !source_still_available(env, &h, &old_source_ref) {
                                return Ok(Preview::Unavailable("model_source_unavailable"));
                            }
                            let acc = platform_sources(env)
                                .iter()
                                .find(|s| s["source_ref"] == old_source_ref)
                                .and_then(|s| s["alias"].as_str())
                                .unwrap_or("source")
                                .to_owned();
                            (old_source_ref.clone(), acc, true)
                        } else {
                            (
                                Value::Null,
                                "host login".to_owned(),
                                old_seat["profile_id"].is_string(),
                            )
                        }
                    } else if old_seat.is_object() {
                        let avail_sources: Vec<_> = platform_sources(env)
                            .iter()
                            .filter(|s| {
                                s["harness"].as_str() == Some(h.as_str()) && s["available"] == true
                            })
                            .collect();
                        if !avail_sources.is_empty() {
                            let mut choices: Vec<_> = avail_sources
                                .iter()
                                .map(|s| {
                                    format!(
                                        "{} · {h} · {}",
                                        s["alias"].as_str().unwrap_or("source"),
                                        &choices::account_ref(s)[8..16]
                                    )
                                })
                                .collect();
                            let mut options: Vec<_> =
                                avail_sources.iter().map(|s| choices::account(s)).collect();
                            options.push(json!({"field":"account","value":"host login"}));
                            choices.push(format!("host login · {h}"));
                            return choices::pick(
                                    "Migrating service role harness; choose target account or profile · 迁移服务角色宿主需明确选择账号或实例",
                                    choices,options,
                                );
                        }
                        (Value::Null, "host login".to_owned(), false)
                    } else {
                        (Value::Null, "host login".to_owned(), false)
                    };

                    role_after_account = json!(target_account.clone());
                    let mut disc_cap: Option<Value> = None;
                    let mut next_m: Option<String> = if flag(a, "reset_model")? {
                        None
                    } else if let Some(raw_m) = a
                        .get("model")
                        .filter(|v| !v.is_null())
                        .map(|_| field(a, "model"))
                        .transpose()?
                    {
                        if matches!(
                            people::fold(raw_m.trim()).as_str(),
                            "default" | "host_default"
                        ) {
                            None
                        } else if executing_without_disc
                            && prior["effect"]["action"] == "service_set"
                            && prior["effect"]["service_role"].as_str() == Some(role)
                            && prior["effect"]["role_effect"]["new"]["harness"].as_str()
                                == Some(h.as_str())
                            && is_installed(env, &h)
                            && source_still_available(env, &h, &target_source_ref)
                            && prior["effect"]["role_effect"]["new"]["model"].is_string()
                        {
                            prior["effect"]["role_effect"]["new"]["model"]
                                .as_str()
                                .map(str::to_owned)
                        } else {
                            match verify_or_match_model(
                                env,
                                &h,
                                &target_account,
                                &target_source_ref,
                                raw_m.trim(),
                                role,
                                "service",
                            )? {
                                Ok((sel, cap)) => {
                                    disc_cap = Some(cap);
                                    Some(sel)
                                }
                                Err(stop) => return Ok(stop),
                            }
                        }
                    } else if old_seat["harness"].as_str() == Some(h.as_str()) {
                        old_seat["model"].as_str().map(str::to_owned)
                    } else {
                        None
                    };

                    if disc_cap.is_none() && !executing_without_disc {
                        let source_changed = target_source_ref != old_source_ref;
                        let effort_changed = !flag(a, "reset_effort")?
                            && a.get("effort")
                                .filter(|v| !v.is_null())
                                .and_then(Value::as_str)
                                .is_some_and(|s| {
                                    let t = s.trim();
                                    people::fold(t) != "default"
                                        && old_seat["effort"].as_str() != Some(t)
                                });
                        if source_changed || effort_changed {
                            if let Some(cur_m) = next_m.clone() {
                                match verify_or_match_model(
                                    env,
                                    &h,
                                    &target_account,
                                    &target_source_ref,
                                    &cur_m,
                                    role,
                                    "service",
                                )? {
                                    Ok((sel, cap)) => {
                                        disc_cap = Some(cap);
                                        next_m = Some(sel);
                                    }
                                    Err(stop) => return Ok(stop),
                                }
                            }
                        }
                    }

                    let next_eff: Option<String> = if flag(a, "reset_effort")? {
                        None
                    } else if let Some(raw_e) = a
                        .get("effort")
                        .filter(|v| !v.is_null())
                        .map(|_| field(a, "effort"))
                        .transpose()?
                    {
                        if people::fold(raw_e.trim()) == "default" {
                            None
                        } else {
                            let e_str = raw_e.trim();
                            if models::effort(&h, next_m.as_deref(), &json!(e_str)).is_err() {
                                return Ok(Preview::Unavailable("effort_unsupported"));
                            }
                            if let Some(ref cap) = disc_cap {
                                if check_effort(&h, Some(e_str), cap) == EffortCheck::Unsupported {
                                    return Ok(Preview::Unavailable("effort_unsupported"));
                                }
                            }
                            Some(e_str.to_owned())
                        }
                    } else if let Some(old_e) = old_seat["effort"].as_str() {
                        let enc_ok = next_m.is_some()
                            && models::effort(&h, next_m.as_deref(), &json!(old_e)).is_ok();
                        let disc_ok = disc_cap.as_ref().is_none_or(|cap| {
                            check_effort(&h, Some(old_e), cap) != EffortCheck::Unsupported
                        });
                        if enc_ok && disc_ok {
                            Some(old_e.to_owned())
                        } else {
                            return Ok(Preview::Unavailable("reselect_effort"));
                        }
                    } else {
                        None
                    };

                    if target_source_ref.is_null() && !was_profile_bound {
                        let mut item = json!({
                            "agent": role,
                            "harness": h,
                            "model": next_m,
                        });
                        if let Some(ref e_str) = next_eff {
                            item["effort"] = json!(e_str);
                        } else if flag(a, "reset_effort")? || had_prior_effort {
                            item["effort"] = Value::Null;
                        }
                        if item.get("effort").is_some() && had_source_pref {
                            item["host_login"] = json!(true);
                        }
                        item
                    } else {
                        let saved_match = profiles.iter().find(|p| {
                            p["disabled"] != true
                                && p["harness"].as_str() == Some(h.as_str())
                                && p["source_ref"] == target_source_ref
                                && p["model"].as_str() == next_m.as_deref()
                                && p["effort"].as_str() == next_eff.as_deref()
                        });
                        if let Some(sp) = saved_match {
                            json!({
                                "agent": role,
                                "profile_id": sp["profile_id"],
                                "revision": sp["revision"],
                            })
                        } else {
                            let key = sha256_hex(
                                &json!([
                                    call.key(),
                                    call.args,
                                    role,
                                    h,
                                    next_m,
                                    target_source_ref,
                                    next_eff
                                ])
                                .to_string(),
                            );
                            let slug = format!("svc-{}", &key[..16]);
                            let mut spec = json!({
                                "action": "create",
                                "version": ver,
                                "profile_id": slug,
                                "name": slug,
                                "request_id": format!("{slug}-save"),
                                "harness": h,
                                "model": next_m,
                            });
                            if !target_source_ref.is_null() {
                                spec["source_ref"] = target_source_ref;
                            }
                            if let Some(ref e_str) = next_eff {
                                spec["effort"] = json!(e_str);
                            }
                            create_profile_spec = spec.clone();
                            json!({
                                "agent": role,
                                "profile_id": slug,
                                "revision": 1,
                            })
                        }
                    }
                };
                let preview_req = json!({
                    "action": "service.preview",
                    "version": svc_ver,
                    "changes": [change_item],
                });
                let preview_res = dry_run(db, || {
                    if create_profile_spec.is_object() {
                        models::write_model(db, &create_profile_spec)?;
                    }
                    roles::preview_request(db, &preview_req, &installed(env))
                })?;
                role_effect = preview_res["effects"][0].clone();
                role_apply_req = json!({
                    "action": "service.apply",
                    "version": svc_ver,
                    "preview": preview_res["preview"],
                    "changes": preview_req["changes"],
                });
            }

            let mut plan_obj = json!({
                "kind": "model_config",
                "action": "service_set",
                "config_scope": "service_role",
                "service_version": svc_ver,
                "service_role": role_opt,
                "before_account": role_before_account,
                "account": role_after_account,
                "role_effect": role_effect,
                "role_apply": role_apply_req,
                "before_timezone": svc_policy["timezone"],
                "timezone": next_tz,
                "has_timezone_update": has_tz,
                "after_session": true,
                "effective_when": "next_service_session_does_not_interrupt_current_turn",
                "local_retained": local_retained_summary(),
            });
            if create_profile_spec.is_object() {
                plan_obj["catalog_version"] = json!(ver);
                plan_obj["create_profile"] = create_profile_spec;
            }
            Ok(Preview::Plan(plan_obj))
        }

        _ => invalid("invalid_model_config_action"),
    }
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let id = field(r, "id")?;
    let e = &r["effect"];
    let action = field(e, "action")?;
    let hosts = installed(&req["platform"]);
    let mut outcome = ControlOutcome::plain(Value::Null);

    let receipt_val = match action {
        "profile_create" | "profile_edit" | "profile_enable" | "profile_disable"
        | "profile_delete" => {
            let mut spec = e["spec"].clone();
            spec["request_id"] = json!(format!("chat-{id}-model"));
            let reply = models::write_model(tx, &spec)?;
            if action == "profile_enable" {
                let projects: BTreeSet<_> = reply["references"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|rf| rf["project"].as_str())
                    .collect();
                for proj in projects {
                    outcome.events.extend(changed(proj, Value::Null).events);
                }
            }
            json!({
                "kind": "model_config",
                "action": action,
                "profile_id": reply["profile_id"],
                "revision": reply["revision"],
                "catalog_version": reply["version"],
                "references_total": reply["references"].as_array().map_or(0, Vec::len),
            })
        }
        "default_set" | "default_clear" => {
            let mut spec = e["spec"].clone();
            spec["request_id"] = json!(format!("chat-{id}-default"));
            let reply = models::write_model(tx, &spec)?;
            json!({
                "kind": "model_config",
                "action": action,
                "project": e["target"]["project"],
                "instance": reply["instance"],
                "role": reply["role"],
                "harness": reply["harness"],
                "profile_id": reply["profile_id"],
                "revision": reply["revision"],
                "catalog_version": reply["version"],
            })
        }
        "runtime_clean" => {
            let clean_mode = field(e, "clean_mode")?;
            let mode = field(e, "mode")?;
            let mut input = e["input"].clone();
            // The signed preview stores the seat token in input and the rest
            // of the appointment in person and target. Preserve that receipt
            // format, including for reviews already awaiting execution.
            if mode == "on_demand" && clean_mode == "forget_preference" {
                let target = &e["target"];
                let person = &e["person"];
                input["expected_appointment"] = workspace::on_demand_appointment(
                    field(target, "project")?,
                    field(target, "instance")?,
                    target["version"]
                        .as_u64()
                        .ok_or_else(|| Error::Conflict("plan_conditions_changed".into()))?,
                    field(person, "id")?,
                    field(person, "identity")?,
                    field(person, "role")?,
                    person["appointment"].as_str(),
                );
            }
            input["request_id"] = json!(format!("chat-{id}-clean"));
            let step_out = if mode == "resident" {
                roles::apply_service_or_forget_tx(tx, &input, &hosts)?
            } else {
                Store::work_tx(
                    tx,
                    field(&e["target"], "project")?,
                    "0",
                    &input,
                    Some(&hosts),
                )?
            };
            let post_ver = step_out.value["version"].clone();
            outcome.events.extend(step_out.events);
            json!({
                "kind": "model_config",
                "action": "runtime_clean",
                "clean_mode": clean_mode,
                "mode": mode,
                "project": e["target"]["project"],
                "person_id": e["person"]["id"],
                "harness": e["harness"],
                "version": post_ver,
            })
        }
        "chat_bind" | "chat_unbind" => {
            let mut bind_req = e["input"].clone();
            bind_req["request_id"] = json!(format!("chat-{id}-chatbind"));
            let reply = profile::bind(tx, &bind_req)?;
            json!({
                "kind": "model_config",
                "action": action,
                "chat_scope": e["chat_scope"],
                "person_id": e["person"]["id"],
                "binding": reply["binding"],
                "version": reply["version"],
            })
        }
        "service_set" => {
            let mut cur_ver = e["service_version"]
                .as_i64()
                .ok_or_else(|| Error::Request("invalid_service_version".into()))?;
            if e["create_profile"].is_object() {
                models::write_model(tx, &e["create_profile"])?;
            }
            if e["role_apply"].is_object() {
                let mut apply_req = e["role_apply"].clone();
                apply_req["version"] = json!(cur_ver);
                apply_req["request_id"] = json!(format!("chat-{id}-svcrole"));
                let role_out = roles::apply_service_or_forget_tx(tx, &apply_req, &hosts)?;
                cur_ver += 1;
                outcome.events.extend(role_out.events);
            }
            if e["has_timezone_update"] == true {
                let tz_out = Store::secretary_tx(
                    tx,
                    &json!({
                        "action": "timezone",
                        "version": cur_ver,
                        "timezone": e["timezone"],
                    }),
                )?;
                cur_ver = tz_out.value["version"].as_i64().unwrap_or(cur_ver + 1);
                outcome.events.extend(tz_out.events);
            }
            json!({
                "kind": "model_config",
                "action": "service_set",
                "service_role": e["service_role"],
                "timezone": if e["has_timezone_update"] == true { e["timezone"].clone() } else { e["before_timezone"].clone() },
                "service_version": cur_ver,
                "after_session": true,
            })
        }
        _ => return invalid("invalid_model_config_action"),
    };

    register(tx, id, "model_config", &receipt_val)?;
    outcome.value = receipt_val;
    Ok(outcome)
}
