//! Read-only host model discovery and colloquial name matching for the local
//! secretary. Discovery probes run strictly outside SQLite transactions and
//! lifecycle locks, then return here for identity, source, project and scene
//! re-verification. Never executes paid probes or auto-creates profiles.
use super::*;
use crate::orchestrator::{environment, HarnessKind};

const ALL_EFFORTS: &[&str] = &[
    "none",
    "off",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];

pub(in crate::store::work::personal) const MAX_TARGETS: usize = 8;
const MAX_MODELS_PER_SOURCE: usize = 24;

/// Normalize a model name or provider segment by folding case/NFKC and removing
/// whitespace and common separators (`-`, `_`, `:`, `/`), while preserving
/// alphanumeric tokens and decimal version dots (`.`).
///
/// Examples:
/// - `GLM5.3 Flash`, `GLM-5.3-Flash`, `glm-5.3-flash` -> `glm5.3flash`
/// - `glm-5.3` -> `glm5.3` (never matches `glm5.3flash`)
/// - `glm-5.4` -> `glm5.4` (never matches `glm5.3flash`)
pub(in crate::store::work::personal) fn normalize_model_key(raw: &str) -> String {
    people::fold(raw)
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '.')
        .collect()
}

/// Match tier (lower is stronger) for matching a user's model query against a
/// single concrete model entry.
/// - `Some(1)`: exact case-insensitive match on full `selection` (`provider/model` or bare selection)
/// - `Some(2)`: exact case-insensitive match on bare `id`/`display_name`, or normalized `(provider, id)` when query contains `/`
/// - `Some(3)`: exact normalized equality on `id`, `display_name`, or `selection` (preserving numbers, dots, and variant tokens like `Flash`)
/// - `None`: no match (never uses substring/prefix guessing or version/variant downgrade)
pub(in crate::store::work::personal) fn match_tier(
    query: &str,
    provider: Option<&str>,
    id: Option<&str>,
    display_name: Option<&str>,
    selection: &str,
) -> Option<u8> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let q_fold = people::fold(q);
    let sel_fold = people::fold(selection);
    if sel_fold == q_fold {
        return Some(1);
    }
    if let Some((q_prov, q_id)) = q.split_once('/') {
        let q_prov_norm = normalize_model_key(q_prov);
        let q_id_norm = normalize_model_key(q_id);
        if q_prov_norm.is_empty() || q_id_norm.is_empty() {
            return None;
        }
        let m_prov_norm = provider
            .or_else(|| selection.split_once('/').map(|(p, _)| p))
            .map(normalize_model_key)
            .unwrap_or_default();
        if m_prov_norm != q_prov_norm {
            return None;
        }
        let id_candidates = [
            id,
            display_name,
            selection.split_once('/').map(|(_, rest)| rest),
        ];
        if id_candidates
            .into_iter()
            .flatten()
            .any(|cand| normalize_model_key(cand) == q_id_norm)
        {
            return Some(2);
        }
        return None;
    }
    for cand in [id, display_name].into_iter().flatten() {
        if people::fold(cand) == q_fold {
            return Some(2);
        }
    }
    let q_norm = normalize_model_key(q);
    if q_norm.is_empty() {
        return None;
    }
    let bare_from_sel = selection.split_once('/').map(|(_, rest)| rest);
    for cand in [id, display_name, bare_from_sel, Some(selection)]
        .into_iter()
        .flatten()
    {
        if normalize_model_key(cand) == q_norm {
            return Some(3);
        }
    }
    None
}

/// Scoped opaque candidate reference bound to the active chat session, harness,
/// source identity/revision, model selection, and optional effort.
pub(in crate::store::work::personal) fn candidate_ref(
    session: &str,
    harness: &str,
    source_ref: &Value,
    selection: &str,
    effort: Option<&str>,
) -> String {
    format!(
        "cand-{}",
        &sha256_hex(&json!([session, harness, source_ref, selection, effort]).to_string())[..12]
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::store::work::personal) enum EffortCheck {
    Compatible,
    Unverified,
    Unsupported,
}

pub(in crate::store::work::personal) fn check_effort(
    harness: &str,
    requested: Option<&str>,
    capability: &Value,
) -> EffortCheck {
    let Some(req) = requested else {
        return EffortCheck::Compatible;
    };
    if let Ok(kind) = HarnessKind::parse(harness) {
        if !environment::valid_effort(kind, req) {
            return EffortCheck::Unsupported;
        }
    }
    match capability["kind"].as_str() {
        Some("none") => EffortCheck::Unsupported,
        Some("unknown") | None => EffortCheck::Unverified,
        _ => {
            if capability["levels"]
                .as_array()
                .is_some_and(|lvls| lvls.iter().any(|l| l.as_str() == Some(req)))
            {
                EffortCheck::Compatible
            } else {
                EffortCheck::Unsupported
            }
        }
    }
}

pub(super) fn validate_args(args: &Value) -> Result<()> {
    if let Some(h) = args.get("harness").filter(|v| !v.is_null()) {
        if !matches!(h.as_str(), Some("pi" | "codex" | "dsh" | "agy")) {
            return invalid("invalid_harness_filter");
        }
    }
    for flag in ["discover", "refresh"] {
        if let Some(v) = args.get(flag).filter(|v| !v.is_null()) {
            if !v.is_boolean() {
                return invalid("invalid_model_discovery_flag");
            }
        }
    }
    let query = args.get("query").filter(|v| !v.is_null());
    let model = args.get("model").filter(|v| !v.is_null());
    for v in [query, model].into_iter().flatten() {
        if v.as_str().is_none_or(|s| {
            s.trim().is_empty() || s.len() > 128 || s.chars().any(people::unsafe_char)
        }) {
            return invalid("invalid_model_query");
        }
    }
    if let (Some(q), Some(m)) = (query.and_then(Value::as_str), model.and_then(Value::as_str)) {
        if people::fold(q) != people::fold(m) {
            return invalid("conflicting_model_query");
        }
    }
    if let Some(acc) = args.get("account").filter(|v| !v.is_null()) {
        if acc.as_str().is_none_or(|s| {
            s.trim().is_empty() || s.len() > 128 || s.chars().any(people::unsafe_char)
        }) {
            return invalid("invalid_account_filter");
        }
    }
    if let Some(eff) = args.get("effort").filter(|v| !v.is_null()) {
        let Some(level) = eff.as_str() else {
            return invalid("invalid_effort_filter");
        };
        if !ALL_EFFORTS.contains(&level) {
            return invalid("invalid_effort_filter");
        }
    }
    if let Some(role) = args.get("role").filter(|v| !v.is_null()) {
        if !matches!(
            role.as_str(),
            Some("member" | "leader" | "secretary" | "manager")
        ) {
            return invalid("invalid_role_filter");
        }
    }
    if let Some(scene) = args.get("scene").filter(|v| !v.is_null()) {
        if !matches!(
            scene.as_str(),
            Some("work" | "snapshot" | "resident" | "service" | "meeting" | "default")
        ) {
            return invalid("invalid_scene_filter");
        }
    }
    Ok(())
}

fn query_text(args: &Value) -> Option<&str> {
    args["query"]
        .as_str()
        .or_else(|| args["model"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn wants_discovery(args: &Value) -> bool {
    args["discover"] == true
        || args["refresh"] == true
        || query_text(args).is_some()
        || args["harness"].is_string()
        || args["account"].is_string()
}

pub(in crate::store::work::personal) fn is_installed(platform: &Value, harness: &str) -> bool {
    platform["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|v| v.as_str() == Some(harness))
}

pub(in crate::store::work::personal) fn platform_sources(platform: &Value) -> &[Value] {
    platform["sources"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub(in crate::store::work::personal) fn source_still_available(
    platform: &Value,
    harness: &str,
    source_ref: &Value,
) -> bool {
    if source_ref.is_null() {
        return is_installed(platform, harness);
    }
    platform_sources(platform).iter().any(|s| {
        s["harness"].as_str() == Some(harness)
            && s["source_ref"] == *source_ref
            && s["available"] == true
    })
}

pub(in crate::store::work::personal) fn normalize_reason(
    reason: Option<&str>,
) -> Option<&'static str> {
    match reason? {
        "agy_snapshot_requires_gemini" | "scene_unsupported" => Some("scene_unsupported"),
        "host_not_installed" => Some("host_not_installed"),
        "model_source_unavailable" => Some("model_source_unavailable"),
        "discovery_timeout" => Some("discovery_timeout"),
        "discovery_truncated" => Some("discovery_truncated"),
        "discovery_unsupported" => Some("discovery_unsupported"),
        "discovery_busy" => Some("discovery_busy"),
        "discovery_failed" => Some("discovery_failed"),
        "discovery_filtered" => Some("discovery_filtered"),
        "host_catalog_only" => Some("host_catalog_only"),
        "no_available_models" => Some("no_available_models"),
        _ => Some("discovery_failed"),
    }
}

pub(in crate::store::work::personal) fn source_incomplete(
    scope: &str,
    truncated: bool,
    reason: Option<&str>,
) -> bool {
    if truncated {
        return true;
    }
    if matches!(scope, "unavailable" | "unsupported" | "current_only") {
        return true;
    }
    matches!(
        reason,
        Some(
            "discovery_timeout"
                | "discovery_busy"
                | "discovery_failed"
                | "discovery_filtered"
                | "discovery_truncated"
                | "model_source_unavailable"
                | "host_not_installed"
                | "discovery_unsupported"
        )
    )
}

impl Call<'_> {
    pub(super) fn models_view(&self, resource: &Value, platform: &Value) -> Result<Value> {
        let harness_filter = self.args["harness"].as_str();
        let account_filter = self.args["account"].as_str().map(str::trim);
        let effort_filter = self.args["effort"].as_str();
        let query = query_text(self.args);
        let role = self.args["role"].as_str().unwrap_or("member");
        let requested_scene = self.args["scene"].as_str();
        let project = resource["project"].as_str();
        let instance = resource["instance"].as_str();

        // Derive concrete scene from project snapshot status if not explicitly resident.
        let mut effective_scene = requested_scene.unwrap_or("work");
        if let Some(proj) = project {
            let p = Store::query_project(self.db, proj)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            if effective_scene != "resident" && p.snapshot_id.is_some() {
                effective_scene = "snapshot";
            }
        }

        let discover_requested = wants_discovery(self.args) && self.args["discover"] != false;
        let discovery_data = platform.get("discovery").filter(|v| !v.is_null());

        if discover_requested && discovery_data.is_none() {
            return Ok(self.build_discovery_plan(
                platform,
                harness_filter,
                account_filter,
                role,
                effective_scene,
                project,
                instance,
            ));
        }

        // Pass 2 (or non-discovery catalog read): re-verify project and build response.
        if let (Some(proj), Some(uid)) = (project, instance) {
            project_ref(self.db, proj, uid)?;
        }

        let ver = models::version(self.db)?;
        let all_profiles = models::list(self.db, ver)?["profiles"]
            .as_array()
            .cloned()
            .unwrap_or_default();

        let mut saved_profiles = Vec::new();
        for p in &all_profiles {
            if p["disabled"] == true {
                continue;
            }
            let h = p["harness"].as_str().unwrap_or_default();
            if harness_filter.is_some_and(|want| want != h) {
                continue;
            }
            let alias = account_alias(platform, &p["source_ref"]);
            if let Some(want_acc) = account_filter {
                if alias
                    .as_str()
                    .is_none_or(|a| people::fold(a) != people::fold(want_acc))
                {
                    continue;
                }
            }
            let installed = is_installed(platform, h);
            let available = installed && source_still_available(platform, h, &p["source_ref"]);
            saved_profiles.push(json!({
                "profile": p["profile_id"],
                "revision": p["revision"],
                "name": p["name"],
                "harness": h,
                "model": p["model"],
                "effort": p["effort"],
                "account": alias,
                "installed": installed,
                "available": available,
                "source_kind": "saved_profile",
                "verified_ms": Value::Null,
            }));
        }

        // Collect appointments currently in use (clearly separated from saved profiles and discovery).
        let snap = availability::snapshot(self.db, &json!({}), None)?;
        let mut appointments_in_use = Vec::new();
        for person in snap["people"].as_array().into_iter().flatten() {
            let pid = person["id"].as_str().unwrap_or_default();
            let pname = person["display_name"].as_str().unwrap_or_default();
            for appt in person["appointments"].as_array().into_iter().flatten() {
                if let Some(uid) = instance {
                    if appt["instance"].as_str() != Some(uid) {
                        continue;
                    }
                }
                let rt = &appt["runtime"];
                let h = rt["harness"].as_str().unwrap_or_default();
                if h.is_empty() || harness_filter.is_some_and(|want| want != h) {
                    continue;
                }
                appointments_in_use.push(json!({
                    "person_id": pid,
                    "name": pname,
                    "mode": appt["mode"],
                    "role": appt["role"],
                    "project": appt["project"],
                    "harness": h,
                    "configured_model": rt["model"],
                    "effort": rt["effort"],
                    "model_state": rt["model_state"],
                    "observed": describe_observation(rt),
                }));
            }
        }
        appointments_in_use.truncate(24);

        let sources: Vec<Value> = platform_sources(platform)
            .iter()
            .filter(|s| harness_filter.is_none_or(|want| s["harness"].as_str() == Some(want)))
            .map(|s| {
                json!({
                    "alias": s["alias"],
                    "harness": s["harness"],
                    "available": s["available"],
                    "kind": s["source_ref"]["kind"],
                })
            })
            .collect();

        // Process live host discovery results if available.
        let mut discoverable_models = Vec::new();
        let mut discovery_reasons: BTreeSet<String> = BTreeSet::new();
        let mut any_incomplete = false;
        let mut scene_rejected = false;
        let mut raw_discovered_matches: Vec<(u8, Value)> = Vec::new();
        let mut effort_rejected_count = 0usize;
        let mut omitted_targets: u64 = 0;

        let discovery_entries: Option<&[Value]> = match discovery_data {
            Some(Value::Array(arr)) => Some(arr.as_slice()),
            Some(Value::Object(obj)) => {
                omitted_targets = obj
                    .get("omitted_targets")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                obj.get("entries")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
            }
            _ => None,
        };
        if omitted_targets > 0 {
            any_incomplete = true;
            discovery_reasons.insert("discovery_truncated".into());
        }

        if let Some(entries) = discovery_entries {
            for entry in entries {
                if let Some(err) = entry["error"].as_str() {
                    if err == "stale_project_instance" {
                        return conflict("stale_project_instance");
                    }
                    let reason = normalize_reason(Some(err)).unwrap_or("discovery_failed");
                    if reason == "scene_unsupported" {
                        scene_rejected = true;
                    } else {
                        any_incomplete = true;
                    }
                    discovery_reasons.insert(reason.to_owned());
                    discoverable_models.push(json!({
                        "alias": entry["alias"],
                        "harness": entry["harness"],
                        "installed": is_installed(platform, entry["harness"].as_str().unwrap_or_default()),
                        "available": false,
                        "scope": if reason == "scene_unsupported" { "unsupported" } else { "unavailable" },
                        "truncated": false,
                        "reason": reason,
                        "observed_ms": now_ms(),
                        "verified_ms": Value::Null,
                        "models": [],
                        "total_discovered": 0,
                    }));
                    continue;
                }
                let h = entry["harness"].as_str().unwrap_or_default();
                let alias = entry["alias"].as_str().unwrap_or("host login");
                let source_ref = &entry["source_ref"];
                let installed = is_installed(platform, h);

                // Re-verify source availability & revision after returning from async discovery.
                if !installed {
                    any_incomplete = true;
                    discovery_reasons.insert("host_not_installed".into());
                    discoverable_models.push(json!({
                        "alias": alias,
                        "harness": h,
                        "installed": false,
                        "available": false,
                        "scope": "unavailable",
                        "truncated": false,
                        "reason": "host_not_installed",
                        "observed_ms": now_ms(),
                        "verified_ms": Value::Null,
                        "models": [],
                        "total_discovered": 0,
                    }));
                    continue;
                }
                if !source_still_available(platform, h, source_ref) {
                    any_incomplete = true;
                    discovery_reasons.insert("model_source_unavailable".into());
                    discoverable_models.push(json!({
                        "alias": alias,
                        "harness": h,
                        "installed": true,
                        "available": false,
                        "scope": "unavailable",
                        "truncated": false,
                        "reason": "model_source_unavailable",
                        "observed_ms": now_ms(),
                        "verified_ms": Value::Null,
                        "models": [],
                        "total_discovered": 0,
                    }));
                    continue;
                }

                let resp = &entry["response"];
                let scope = resp["scope"].as_str().unwrap_or("unavailable");
                let truncated = resp["truncated"] == true;
                let reason = normalize_reason(resp["reason"].as_str());
                if let Some(r) = reason {
                    discovery_reasons.insert(r.to_owned());
                    if r == "scene_unsupported" {
                        scene_rejected = true;
                    }
                }
                if source_incomplete(scope, truncated, reason)
                    && reason != Some("scene_unsupported")
                {
                    any_incomplete = true;
                }
                let observed_ms = resp["observed_ms"].as_i64().unwrap_or_else(now_ms);
                let host_version = resp["host_version"].clone();
                let all_models = resp["models"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();

                // Match across ALL discovered models before capping the displayed list.
                let mut prioritized = Vec::new();
                let mut others = Vec::new();
                for m in all_models {
                    let selection = m["selection"].as_str().unwrap_or_default();
                    let provider = m["provider"].as_str();
                    let id = m["id"].as_str();
                    let display_name = m["display_name"].as_str();
                    let effort_cap = &m["effort"];
                    let cref =
                        candidate_ref(self.session(), h, source_ref, selection, effort_filter);
                    let item = json!({
                        "candidate_ref": cref,
                        "harness": h,
                        "account": alias,
                        "provider": provider,
                        "id": id,
                        "display_name": display_name,
                        "selection": selection,
                        "current": m["current"] == true,
                        "effort": effort_cap,
                        "verified_ms": Value::Null,
                    });
                    if let Some(q) = query {
                        if let Some(tier) = match_tier(q, provider, id, display_name, selection) {
                            match check_effort(h, effort_filter, effort_cap) {
                                EffortCheck::Unsupported => {
                                    effort_rejected_count += 1;
                                }
                                EffortCheck::Compatible | EffortCheck::Unverified => {
                                    let mut matched = item.clone();
                                    matched["match_tier"] = json!(tier);
                                    matched["source_kind"] = json!("discoverable");
                                    if check_effort(h, effort_filter, effort_cap)
                                        == EffortCheck::Unverified
                                    {
                                        matched["effort_unverified"] = json!(true);
                                    }
                                    raw_discovered_matches.push((tier, matched));
                                    prioritized.push(item);
                                    continue;
                                }
                            }
                        }
                    }
                    if m["current"] == true {
                        prioritized.push(item);
                    } else {
                        others.push(item);
                    }
                }
                let total_discovered = all_models.len();
                let mut displayed = prioritized;
                let remaining = MAX_MODELS_PER_SOURCE.saturating_sub(displayed.len());
                displayed.extend(others.into_iter().take(remaining));
                let omitted = total_discovered.saturating_sub(displayed.len());
                let mut src_row = json!({
                    "alias": alias,
                    "harness": h,
                    "host_version": host_version,
                    "installed": true,
                    "available": true,
                    "scope": if reason == Some("scene_unsupported") { "unsupported" } else { scope },
                    "truncated": truncated,
                    "reason": reason,
                    "observed_ms": observed_ms,
                    "verified_ms": Value::Null,
                    "models": displayed,
                    "total_discovered": total_discovered,
                });
                if omitted > 0 {
                    src_row["omitted_models"] = json!(omitted);
                }
                discoverable_models.push(src_row);
            }
        }

        // Compute structured match_result whenever a model query was supplied.
        let match_result = query.map(|q| {
            let mut saved_matches: Vec<(u8, Value)> = Vec::new();
            for p in &saved_profiles {
                if p["available"] != true {
                    continue;
                }
                if let Some(want_eff) = effort_filter {
                    if p["effort"].as_str() != Some(want_eff) {
                        effort_rejected_count += 1;
                        continue;
                    }
                }
                let sel = p["model"].as_str().unwrap_or_default();
                let bare = sel.split_once('/').map(|(_, id)| id);
                let prov = sel.split_once('/').map(|(pr, _)| pr);
                if let Some(tier) = match_tier(q, prov, bare, None, sel) {
                    let mut row = p.clone();
                    row["match_tier"] = json!(tier);
                    saved_matches.push((tier, row));
                }
            }
            // Apply best-tier preference within saved and discovered matches respectively,
            // never downgrading an exact match to a looser variant when an exact match exists.
            let best_tier = saved_matches
                .iter()
                .chain(raw_discovered_matches.iter())
                .map(|(t, _)| *t)
                .min();
            let saved_best: Vec<Value> = saved_matches
                .into_iter()
                .filter(|(t, _)| Some(*t) == best_tier)
                .map(|(_, v)| v)
                .collect();
            let discovered_best: Vec<Value> = raw_discovered_matches
                .into_iter()
                .filter(|(t, _)| Some(*t) == best_tier)
                .map(|(_, v)| v)
                .collect();

            // Deduplicate identical (harness, account, selection) across saved + discovered
            // so having 1 saved profile for a discoverable model still yields a unique match
            // (preferring the saved profile while showing both).
            let mut distinct_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
            let mut distinct_sources: BTreeSet<(String, String)> = BTreeSet::new();
            for item in saved_best.iter().chain(discovered_best.iter()) {
                let h = item["harness"].as_str().unwrap_or_default().to_owned();
                let acc = item["account"].as_str().unwrap_or_default().to_owned();
                let sel = item["selection"]
                    .as_str()
                    .or_else(|| item["model"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                distinct_sources.insert((h.clone(), acc.clone()));
                distinct_keys.insert((h, acc, sel));
            }

            let reasons: Vec<String> = discovery_reasons.iter().cloned().collect();
            let (match_state, unique, next_steps): (&str, Value, Vec<&str>) = if any_incomplete {
                // C3: Never claim unique match or "no models" when discovery is incomplete/truncated/timed out!
                (
                    "uncertain_incomplete_discovery",
                    Value::Null,
                    vec!["refresh_discovery", "switch_source", "let_user_choose"],
                )
            } else if distinct_keys.is_empty() {
                if effort_rejected_count > 0 {
                    (
                        "effort_unsupported",
                        Value::Null,
                        vec!["change_effort", "let_user_choose"],
                    )
                } else if scene_rejected {
                    (
                        "scene_unsupported",
                        Value::Null,
                        vec!["switch_harness_or_source", "let_user_choose"],
                    )
                } else {
                    (
                        "no_match",
                        Value::Null,
                        vec!["refresh_discovery", "switch_source", "let_user_choose"],
                    )
                }
            } else if distinct_sources.len() > 1 {
                (
                    "ambiguous_multiple_sources",
                    Value::Null,
                    vec!["ask_user_to_choose_source"],
                )
            } else if distinct_keys.len() > 1 {
                (
                    "ambiguous_multiple_models",
                    Value::Null,
                    vec!["ask_user_to_choose_model"],
                )
            } else {
                let winner = saved_best
                    .first()
                    .or_else(|| discovered_best.first())
                    .cloned()
                    .unwrap_or(Value::Null);
                ("unique_match", winner, vec!["propose_staffing_or_confirm"])
            };

            json!({
                "query": q,
                "harness": harness_filter,
                "account": account_filter,
                "effort": effort_filter,
                "match_state": match_state,
                "incomplete": any_incomplete,
                "reasons": reasons,
                "saved_matches": saved_best,
                "discoverable_matches": discovered_best,
                "unique": unique,
                "next_steps": next_steps,
            })
        });

        let empty_catalog = saved_profiles.is_empty();
        let discovery_status = if discovery_data.is_none() {
            "not_requested"
        } else if discoverable_models.is_empty() {
            "unavailable"
        } else if any_incomplete {
            if discoverable_models
                .iter()
                .any(|d| d["total_discovered"].as_u64().unwrap_or(0) > 0)
            {
                "partial"
            } else {
                "unavailable"
            }
        } else if scene_rejected
            && discoverable_models
                .iter()
                .all(|d| d["scope"] == "unsupported")
        {
            "unsupported"
        } else if discoverable_models.iter().any(|d| d["scope"] == "partial") {
            "partial"
        } else {
            "complete"
        };

        let mut next_steps: Vec<&str> = Vec::new();
        if discovery_data.is_none() && empty_catalog {
            next_steps.push("call_models_with_discover_true");
        } else if any_incomplete {
            next_steps.push("refresh_discovery");
            next_steps.push("switch_source");
            next_steps.push("let_user_choose");
        }

        let mut result = json!({
            "version": ver,
            "installed_harnesses": platform["installed"],
            "sources": sources,
            "empty_catalog": empty_catalog,
            "discovery_status": discovery_status,
            "incomplete": any_incomplete,
            "reasons": discovery_reasons.into_iter().collect::<Vec<_>>(),
            "saved_profiles": saved_profiles,
            "appointments_in_use": appointments_in_use,
            "discoverable_models": discoverable_models,
            "items": saved_profiles,
            "total": saved_profiles.len(),
            "verified_ms": Value::Null,
        });
        if omitted_targets > 0 {
            result["omitted_targets"] = json!(omitted_targets);
        }
        if let Some(m) = match_result {
            result["match_result"] = m;
        }
        if !next_steps.is_empty() {
            result["next_steps"] = json!(next_steps);
        }
        if let Some(proj) = project {
            result["project"] = json!(proj);
            result["scene"] = json!(effective_scene);
        }
        let stable_discovery: Vec<Value> = discoverable_models
            .iter()
            .map(|entry| {
                let mut e = entry.clone();
                if let Some(obj) = e.as_object_mut() {
                    obj.remove("observed_ms");
                    obj.remove("verified_ms");
                }
                e
            })
            .collect();
        let mut stable_for_rev = result.clone();
        stable_for_rev["discoverable_models"] = Value::Array(stable_discovery);
        let page_revision = sha256_hex(&stable_for_rev.to_string());
        page_size_with_revision(
            &mut result,
            "items",
            &self.args["cursor"],
            12,
            page_revision,
        )?;
        budget_models_response(&mut result);
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_discovery_plan(
        &self,
        platform: &Value,
        harness_filter: Option<&str>,
        account_filter: Option<&str>,
        role: &str,
        scene: &str,
        project: Option<&str>,
        instance: Option<&str>,
    ) -> Value {
        json!({
            "model_discovery": build_discovery_plan_for(
                platform,
                harness_filter,
                account_filter,
                role,
                scene,
                project,
                instance,
                self.args["refresh"] == true,
            )
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::store::work::personal) fn build_discovery_plan_for(
    platform: &Value,
    harness_filter: Option<&str>,
    account_filter: Option<&str>,
    role: &str,
    scene: &str,
    project: Option<&str>,
    instance: Option<&str>,
    refresh: bool,
) -> Value {
    let harnesses: Vec<String> = if let Some(h) = harness_filter {
        vec![h.to_owned()]
    } else if let Some(acc) = account_filter {
        let mut matched: Vec<String> = platform_sources(platform)
            .iter()
            .filter(|s| {
                s["alias"]
                    .as_str()
                    .is_some_and(|a| people::fold(a) == people::fold(acc))
            })
            .filter_map(|s| s["harness"].as_str().map(str::to_owned))
            .collect();
        matched.sort();
        matched.dedup();
        if matched.is_empty() && people::fold(acc) == "host login" {
            platform["installed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        } else {
            matched
        }
    } else {
        platform["installed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };

    let mut all_targets = Vec::new();
    for h in harnesses {
        if !is_installed(platform, &h) {
            all_targets.push(json!({
                "alias": account_filter.unwrap_or("host login"),
                "harness": h,
                "source_ref": Value::Null,
                "unavailable": "host_not_installed",
            }));
            continue;
        }
        let matching_sources: Vec<&Value> = platform_sources(platform)
            .iter()
            .filter(|s| s["harness"].as_str() == Some(h.as_str()))
            .filter(|s| {
                account_filter.is_none_or(|want| {
                    s["alias"]
                        .as_str()
                        .is_some_and(|a| people::fold(a) == people::fold(want))
                })
            })
            .collect();

        if let Some(acc) = account_filter {
            if people::fold(acc) == "host login" {
                all_targets.push(make_target(
                    "host login",
                    &h,
                    Value::Null,
                    role,
                    scene,
                    project,
                    instance,
                    refresh,
                ));
            } else if matching_sources.is_empty() {
                // Explicit account requested, not found -> never silently fall back!
                all_targets.push(json!({
                    "alias": acc,
                    "harness": h,
                    "source_ref": Value::Null,
                    "unavailable": "model_source_unavailable",
                }));
            } else {
                for s in matching_sources {
                    if s["available"] != true {
                        all_targets.push(json!({
                            "alias": s["alias"],
                            "harness": h,
                            "source_ref": s["source_ref"],
                            "unavailable": "model_source_unavailable",
                        }));
                    } else {
                        all_targets.push(make_target(
                            s["alias"].as_str().unwrap_or(acc),
                            &h,
                            s["source_ref"].clone(),
                            role,
                            scene,
                            project,
                            instance,
                            refresh,
                        ));
                    }
                }
            }
        } else if matching_sources.is_empty() {
            // No imported private source for this harness -> probe ambient host login.
            all_targets.push(make_target(
                "host login",
                &h,
                Value::Null,
                role,
                scene,
                project,
                instance,
                refresh,
            ));
        } else {
            for s in matching_sources {
                if s["available"] != true {
                    all_targets.push(json!({
                        "alias": s["alias"],
                        "harness": h,
                        "source_ref": s["source_ref"],
                        "unavailable": "model_source_unavailable",
                    }));
                } else {
                    all_targets.push(make_target(
                        s["alias"].as_str().unwrap_or("source"),
                        &h,
                        s["source_ref"].clone(),
                        role,
                        scene,
                        project,
                        instance,
                        refresh,
                    ));
                }
            }
        }
    }

    // If user asked for a specific account alias that matched no harness/source at all:
    if all_targets.is_empty() {
        if let Some(acc) = account_filter {
            all_targets.push(json!({
                "alias": acc,
                "harness": harness_filter.unwrap_or(""),
                "source_ref": Value::Null,
                "unavailable": "model_source_unavailable",
            }));
        }
    }

    let omitted_targets = all_targets.len().saturating_sub(MAX_TARGETS);
    all_targets.truncate(MAX_TARGETS);

    json!({
        "targets": all_targets,
        "omitted_targets": omitted_targets,
    })
}

/// Keep the complete `chat_lookup(view="models")` payload strictly beneath
/// `Call::record`'s 24 KiB limit even with many saved profiles or multi-source
/// discovery catalogs, preserving exact totals and omission counts.
fn budget_models_response(result: &mut Value) {
    const MAX_PAYLOAD_BYTES: usize = 20_480;
    // Align saved_profiles with the paginated items page first to avoid duplicating
    // a large saved catalog verbatim alongside `items`.
    if let (Some(total), Some(items_len)) = (
        result["total"].as_u64(),
        result["items"].as_array().map(Vec::len),
    ) {
        if (items_len as u64) < total {
            let page_items = result["items"].clone();
            result["saved_profiles"] = page_items;
            result["saved_profiles_omitted"] = json!(total.saturating_sub(items_len as u64));
        }
    }
    if result.to_string().len() <= MAX_PAYLOAD_BYTES {
        return;
    }
    // Trim non-matched tail entries from the largest discoverable_models sources first.
    loop {
        if result.to_string().len() <= MAX_PAYLOAD_BYTES {
            return;
        }
        let largest = result["discoverable_models"]
            .as_array()
            .and_then(|sources| {
                sources
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| {
                        let len = s["models"].as_array().map_or(0, Vec::len);
                        (len > 1).then_some((len, i))
                    })
                    .max()
                    .map(|(_, i)| i)
            });
        let Some(idx) = largest else {
            break;
        };
        if let Some(src) = result["discoverable_models"]
            .as_array_mut()
            .and_then(|arr| arr.get_mut(idx))
        {
            if let Some(models) = src["models"].as_array_mut() {
                let drop_n = (models.len() / 2).max(1);
                let keep = models.len().saturating_sub(drop_n).max(1);
                let dropped = models.len().saturating_sub(keep);
                models.truncate(keep);
                let prev_omitted = src["omitted_models"].as_u64().unwrap_or(0);
                src["omitted_models"] = json!(prev_omitted + dropped as u64);
            }
        }
    }
    // Next trim appointments_in_use if still over budget.
    if result.to_string().len() > MAX_PAYLOAD_BYTES {
        let orig = result["appointments_in_use"].as_array().map_or(0, Vec::len);
        let mut popped_count = 0usize;
        while result.to_string().len() > MAX_PAYLOAD_BYTES {
            let popped = result["appointments_in_use"]
                .as_array_mut()
                .and_then(Vec::pop)
                .is_some();
            if !popped {
                break;
            }
            popped_count += 1;
        }
        if popped_count > 0 && orig > 0 {
            result["appointments_omitted"] = json!(popped_count);
        }
    }
    // Finally trim saved_profiles tail if still over budget (items remains paginated).
    while result.to_string().len() > MAX_PAYLOAD_BYTES {
        let popped = result["saved_profiles"]
            .as_array_mut()
            .and_then(|arr| (arr.len() > 1).then(|| arr.pop()).flatten())
            .is_some();
        if !popped {
            break;
        }
        let prev = result["saved_profiles_omitted"].as_u64().unwrap_or(0);
        result["saved_profiles_omitted"] = json!(prev + 1);
    }
}

#[allow(clippy::too_many_arguments)]
fn make_target(
    alias: &str,
    harness: &str,
    source_ref: Value,
    role: &str,
    scene: &str,
    project: Option<&str>,
    instance: Option<&str>,
    refresh: bool,
) -> Value {
    let mut req = json!({
        "action": "discover",
        "harness": harness,
        "role": role,
        "scene": scene,
        "refresh": refresh,
    });
    if !source_ref.is_null() {
        req["source_ref"] = source_ref.clone();
    }
    if let (Some(p), Some(uid)) = (project, instance) {
        req["project"] = json!(p);
        req["instance"] = json!(uid);
    }
    json!({
        "alias": alias,
        "harness": harness,
        "source_ref": source_ref,
        "request": req,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colloquial_model_matching_preserves_versions_and_variants() {
        let p = Some("fixture");
        let id = Some("glm-5.3-flash");
        let disp = Some("glm-5.3-flash");
        let sel = "fixture/glm-5.3-flash";

        // Exact full provider/model wins tier 1.
        assert_eq!(
            match_tier("fixture/glm-5.3-flash", p, id, disp, sel),
            Some(1)
        );
        assert_eq!(
            match_tier("Fixture/GLM-5.3-Flash", p, id, disp, sel),
            Some(1)
        );
        // Bare ID wins tier 2.
        assert_eq!(match_tier("glm-5.3-flash", p, id, disp, sel), Some(2));
        assert_eq!(match_tier("GLM-5.3-Flash", p, id, disp, sel), Some(2));
        // Colloquial spacing/separator variants win tier 3.
        assert_eq!(match_tier("GLM5.3 Flash", p, id, disp, sel), Some(3));
        assert_eq!(match_tier("glm 5.3 flash", p, id, disp, sel), Some(3));
        assert_eq!(match_tier("GLM_5.3_Flash", p, id, disp, sel), Some(3));
        // Counter-examples: different version or missing variant MUST NOT match!
        assert_eq!(match_tier("glm-5.3", p, id, disp, sel), None);
        assert_eq!(match_tier("glm-5.4", p, id, disp, sel), None);
        assert_eq!(match_tier("glm-5.3-pro", p, id, disp, sel), None);
        assert_eq!(match_tier("glm53flash", p, id, disp, sel), None);
        assert_eq!(match_tier("flash", p, id, disp, sel), None);
        // Wrong provider prefix MUST NOT match!
        assert_eq!(match_tier("other/glm-5.3-flash", p, id, disp, sel), None);
        // Exact match on non-flash model does not match flash query.
        assert_eq!(
            match_tier(
                "GLM5.3 Flash",
                Some("fixture"),
                Some("glm-5.3"),
                Some("glm-5.3"),
                "fixture/glm-5.3"
            ),
            None
        );
        assert_eq!(
            match_tier(
                "glm-5.3",
                Some("fixture"),
                Some("glm-5.3"),
                Some("glm-5.3"),
                "fixture/glm-5.3"
            ),
            Some(2)
        );
    }

    #[test]
    fn effort_check_never_silently_downgrades_unsupported_levels() {
        let param = json!({"kind":"parameter","levels":["low","high"]});
        assert_eq!(
            check_effort("pi", Some("high"), &param),
            EffortCheck::Compatible
        );
        assert_eq!(
            check_effort("pi", Some("medium"), &param),
            EffortCheck::Unsupported
        );
        let none = json!({"kind":"none","levels":[]});
        assert_eq!(
            check_effort("pi", Some("high"), &none),
            EffortCheck::Unsupported
        );
        assert_eq!(check_effort("pi", None, &none), EffortCheck::Compatible);
        let unknown = json!({"kind":"unknown","levels":[]});
        assert_eq!(
            check_effort("pi", Some("high"), &unknown),
            EffortCheck::Unverified
        );
        // Invalid effort for DSH even if capability is unknown.
        assert_eq!(
            check_effort("dsh", Some("medium"), &unknown),
            EffortCheck::Unsupported
        );
    }
}
