//! Read-only host model discovery and colloquial name matching for the local
//! secretary. Discovery probes run strictly outside SQLite transactions and
//! lifecycle locks, then return here for identity, source, project and scene
//! re-verification. Never executes probes or auto-creates profiles.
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

/// Normalize a model name or provider segment conservatively by folding case/NFKC
/// and removing only whitespace and word-join separators (`-`, `_`), while
/// preserving numbers, decimal dots (`.`), variant punctuation (`+`, `:`, `@`),
/// version suffixes, and semantic variant tokens like `Flash` / `Pro`.
///
/// Examples:
/// - `GLM5.3 Flash`, `GLM-5.3-Flash`, `glm-5.3-flash` -> `glm5.3flash`
/// - `fixture/model-2+` -> provider `fixture`, id `model2+` (never matches `model2`!)
/// - `glm-5.3` -> `glm5.3` (never matches `glm5.3flash`)
/// - `glm-5.4` -> `glm5.4` (never matches `glm5.3flash`)
pub(in crate::store::work::personal) fn normalize_model_key(raw: &str) -> String {
    let key: String = people::fold(raw)
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(*c, '-' | '_'))
        .collect();
    if key.chars().any(char::is_alphanumeric) {
        key
    } else {
        String::new()
    }
}

pub(in crate::store::work::personal) fn tier_name(tier: u8) -> &'static str {
    match tier {
        1 => "exact_full_name",
        2 => "source_scoped_bare_id",
        3 => "explicit_alias",
        _ => "conservative_normalized",
    }
}

/// Shared 4-tier conservative model matcher (lower tier number is stronger):
/// - `Some(1)` (`exact_full_name`): exact case-folded match on full `selection`
/// - `Some(2)` (`source_scoped_bare_id`): exact case-folded match on bare `id` (or `provider/id` with matching provider)
/// - `Some(3)` (`explicit_alias`): exact case-folded match on `display_name` or explicit `aliases`
/// - `Some(4)` (`conservative_normalized`): exact conservative-normalized equality preserving digits, `.`, `+`, `:`, `@`, and variant tokens
/// - `None`: no match (never uses substring/prefix guessing or version/variant downgrade)
pub(in crate::store::work::personal) fn match_tier_with_aliases(
    query: &str,
    provider: Option<&str>,
    id: Option<&str>,
    display_name: Option<&str>,
    aliases: &[&str],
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
    let bare_from_sel = selection.split_once('/').map(|(_, rest)| rest);
    if let Some((q_prov, q_id)) = q.split_once('/') {
        let q_prov_norm = normalize_model_key(q_prov);
        let q_id_fold = people::fold(q_id);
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
        if [id, bare_from_sel]
            .into_iter()
            .flatten()
            .any(|cand| people::fold(cand) == q_id_fold)
        {
            return Some(2);
        }
        if display_name
            .into_iter()
            .chain(aliases.iter().copied())
            .any(|cand| people::fold(cand) == q_id_fold)
        {
            return Some(3);
        }
        if [id, display_name, bare_from_sel]
            .into_iter()
            .flatten()
            .chain(aliases.iter().copied())
            .any(|cand| normalize_model_key(cand) == q_id_norm)
        {
            return Some(4);
        }
        return None;
    }
    for cand in [id, bare_from_sel].into_iter().flatten() {
        if people::fold(cand) == q_fold {
            return Some(2);
        }
    }
    for cand in display_name.into_iter().chain(aliases.iter().copied()) {
        if people::fold(cand) == q_fold {
            return Some(3);
        }
    }
    let q_norm = normalize_model_key(q);
    if q_norm.is_empty() {
        return None;
    }
    for cand in [id, display_name, bare_from_sel, Some(selection)]
        .into_iter()
        .flatten()
        .chain(aliases.iter().copied())
    {
        if normalize_model_key(cand) == q_norm {
            return Some(4);
        }
    }
    None
}

pub(in crate::store::work::personal) fn match_tier(
    query: &str,
    provider: Option<&str>,
    id: Option<&str>,
    display_name: Option<&str>,
    selection: &str,
) -> Option<u8> {
    match_tier_with_aliases(query, provider, id, display_name, &[], selection)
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
    if harness == "agy" && (capability["kind"] != "variant" || capability["level"] != req) {
        return EffortCheck::Unsupported;
    }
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
            Some("member" | "leader" | "secretary" | "manager" | "person")
        ) {
            return invalid("invalid_role_filter");
        }
    }
    if let Some(prof) = args.get("profile").filter(|v| !v.is_null()) {
        if prof.as_str().is_none_or(|s| {
            s.trim().is_empty() || s.len() > 128 || s.chars().any(people::unsafe_char)
        }) {
            return invalid("invalid_profile_filter");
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

fn canonical_source_key(source_ref: &Value) -> String {
    if source_ref.is_null() {
        "host_login".to_owned()
    } else {
        format!(
            "{}:{}:{}",
            source_ref["kind"].as_str().unwrap_or_default(),
            source_ref["source_id"].as_str().unwrap_or_default(),
            source_ref["revision"].as_i64().unwrap_or_default()
        )
    }
}

#[derive(Default)]
struct VerifiedRuntimeIndex {
    by_profile_rev: BTreeMap<(String, i64), (i64, String)>,
    by_source_model: BTreeMap<(String, String, String), (i64, String)>,
    profile_sources: BTreeMap<(String, i64), Value>,
}

impl VerifiedRuntimeIndex {
    #[allow(clippy::too_many_arguments)]
    fn note(
        &mut self,
        profile_id: Option<&str>,
        profile_rev: Option<i64>,
        harness: &str,
        source_ref: &Value,
        model: &str,
        ts: i64,
        run_id: &str,
    ) {
        if ts <= 0 || harness.is_empty() || model.is_empty() {
            return;
        }
        if let (Some(pid), Some(rev)) = (profile_id.filter(|s| !s.is_empty()), profile_rev) {
            let entry = self
                .by_profile_rev
                .entry((pid.to_owned(), rev))
                .or_insert_with(|| (ts, run_id.to_owned()));
            if ts > entry.0 {
                *entry = (ts, run_id.to_owned());
            }
        }
        let key = (
            harness.to_owned(),
            canonical_source_key(source_ref),
            people::fold(model),
        );
        let entry = self
            .by_source_model
            .entry(key)
            .or_insert_with(|| (ts, run_id.to_owned()));
        if ts > entry.0 {
            *entry = (ts, run_id.to_owned());
        }
    }

    fn for_profile(
        &self,
        profile_id: &str,
        rev: i64,
        harness: &str,
        source_ref: &Value,
        model: Option<&str>,
    ) -> Option<(i64, String)> {
        if let Some(found) = self.by_profile_rev.get(&(profile_id.to_owned(), rev)) {
            return Some(found.clone());
        }
        if let Some(m) = model {
            let key = (
                harness.to_owned(),
                canonical_source_key(source_ref),
                people::fold(m),
            );
            if let Some(found) = self.by_source_model.get(&key) {
                return Some(found.clone());
            }
        }
        None
    }

    fn for_discovered(
        &self,
        harness: &str,
        source_ref: &Value,
        selection: &str,
    ) -> Option<(i64, String)> {
        let key = (
            harness.to_owned(),
            canonical_source_key(source_ref),
            people::fold(selection),
        );
        self.by_source_model.get(&key).cloned()
    }

    fn profile_account_alias(
        &self,
        platform: &Value,
        pid: Option<&str>,
        rev: Option<i64>,
    ) -> String {
        if let (Some(id), Some(r)) = (pid, rev) {
            if let Some(src) = self.profile_sources.get(&(id.to_owned(), r)) {
                return account_alias(platform, src)
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
            }
        }
        "host login".to_owned()
    }
}

fn load_verified_runtime_records(db: &Connection) -> Result<VerifiedRuntimeIndex> {
    let mut idx = VerifiedRuntimeIndex::default();
    if database::has_table(db, "model_profiles")? {
        let mut st = db.prepare("SELECT id, revision, body FROM model_profiles")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let pid: String = r.get(0)?;
            let rev: i64 = r.get(1)?;
            let body = stored_json(r.get(2)?)?;
            idx.profile_sources
                .insert((pid, rev), body["source_ref"].clone());
        }
    }
    let mut live_uids = BTreeSet::new();
    if database::has_table(db, "project_instances")? {
        let mut st = db.prepare("SELECT uid FROM project_instances")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            live_uids.insert(r.get::<_, String>(0)?);
        }
    }
    let lookup_src = |map: &BTreeMap<(String, i64), Value>,
                      pid: Option<&str>,
                      rev: Option<i64>,
                      direct_src: &Value|
     -> Option<Value> {
        if !direct_src.is_null() {
            return Some(direct_src.clone());
        }
        if let (Some(id), Some(r)) = (pid.filter(|s| !s.is_empty()), rev) {
            return map.get(&(id.to_owned(), r)).cloned();
        }
        Some(Value::Null)
    };
    if database::has_table(db, "role_observations")? {
        let mut st = db.prepare("SELECT scope,owner,body FROM role_observations")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let scope: String = r.get(0)?;
            let _owner: String = r.get(1)?;
            let body = stored_json(r.get(2)?)?;
            let Some(actual) = body["actual"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            if matches!(
                body["effort_status"].as_str(),
                Some("mismatch" | "rejected")
            ) {
                continue;
            }
            let h = body["harness"].as_str().unwrap_or_default();
            let req_model = body["requested"].as_str();
            let matched_model = match req_model {
                None => true,
                Some(expected) if expected == actual => true,
                Some(expected) if h == "pi" => {
                    expected.rsplit_once(':').is_some_and(|(base, lvl)| {
                        base == actual
                            && body["sent_effort"].as_str() == Some(lvl)
                            && body["effort"].as_str() == Some(lvl)
                            && body["effort_status"].as_str() == Some("verified")
                    })
                }
                _ => false,
            };
            if !matched_model {
                continue;
            }
            let Some(ts) = body["observed_ms"].as_i64().filter(|t| *t > 0) else {
                continue;
            };
            if !scope.is_empty() && scope != "chat" && !live_uids.contains(&scope) {
                continue;
            }
            let pid = body["profile_id"].as_str();
            let prev = body["profile_revision"].as_i64();
            let Some(src) = lookup_src(&idx.profile_sources, pid, prev, &body["source_ref"]) else {
                continue;
            };
            let run_id = body["run"].as_str().unwrap_or("role_session");
            let effective_model = req_model.unwrap_or(actual);
            idx.note(pid, prev, h, &src, effective_model, ts, run_id);
            if effective_model != actual {
                idx.note(pid, prev, h, &src, actual, ts, run_id);
            }
        }
    }
    if database::has_table(db, "work_runs")? && database::has_table(db, "run_environments")? {
        let mut st = db.prepare(
            "SELECT max(w.id),
                    max(coalesce(w.ended_ms, w.started_ms)),
                    e.claim->>'harness',
                    e.claim->>'requested_model',
                    e.session->>'model',
                    e.session->>'effort_status',
                    e.session->>'sent_effort',
                    e.session->>'effort',
                    e.claim->>'profile_id',
                    e.claim->>'profile_revision',
                    json_extract(e.claim, '$.source_ref')
             FROM work_runs w
             JOIN run_environments e ON e.run=w.id
             JOIN project_instances i ON i.project=w.project AND i.uid=e.claim->>'instance'
             JOIN person_profiles p ON p.agent=w.owner AND p.identity=e.claim->>'owner_identity'
             WHERE e.session IS NOT NULL
             GROUP BY 3, 4, 5, 6, 7, 8, 9, 10, 11",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let run_id: String = r.get(0)?;
            let ts: i64 = r.get(1)?;
            let h: String = r.get::<_, Option<String>>(2)?.unwrap_or_default();
            let req_model: Option<String> = r.get(3)?;
            let Some(actual) = r.get::<_, Option<String>>(4)?.filter(|s| !s.is_empty()) else {
                continue;
            };
            let eff_status: Option<String> = r.get(5)?;
            if matches!(eff_status.as_deref(), Some("mismatch" | "rejected")) {
                continue;
            }
            let sent_eff: Option<String> = r.get(6)?;
            let rep_eff: Option<String> = r.get(7)?;
            let matched_model = match req_model.as_deref() {
                None => true,
                Some(expected) if expected == actual => true,
                Some(expected) if h == "pi" => {
                    expected.rsplit_once(':').is_some_and(|(base, lvl)| {
                        base == actual
                            && sent_eff.as_deref() == Some(lvl)
                            && rep_eff.as_deref() == Some(lvl)
                            && eff_status.as_deref() == Some("verified")
                    })
                }
                _ => false,
            };
            if !matched_model {
                continue;
            }
            let pid: Option<String> = r.get(8)?;
            let prev: Option<i64> = r.get(9)?;
            let raw_src: Value = r
                .get::<_, Option<String>>(10)?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(Value::Null);
            let Some(src) = lookup_src(&idx.profile_sources, pid.as_deref(), prev, &raw_src) else {
                continue;
            };
            let effective_model = req_model.as_deref().unwrap_or(&actual);
            idx.note(pid.as_deref(), prev, &h, &src, effective_model, ts, &run_id);
            if effective_model != actual {
                idx.note(pid.as_deref(), prev, &h, &src, &actual, ts, &run_id);
            }
        }
    }
    Ok(idx)
}

impl Call<'_> {
    pub(super) fn models_view(&self, resource: &Value, platform: &Value) -> Result<Value> {
        let harness_filter = self.args["harness"].as_str();
        let account_filter = self.args["account"].as_str().map(str::trim);
        let effort_filter = self.args["effort"].as_str();
        let profile_filter = self.args["profile"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let query = query_text(self.args);
        let explicit_role_filter = self.args["role"].as_str();
        let discovery_role = explicit_role_filter
            .filter(|&r| r != "person")
            .unwrap_or("member");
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
                discovery_role,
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
        let catalog = models::list(self.db, ver)?;
        let all_profiles = catalog["profiles"].as_array().cloned().unwrap_or_default();
        let matched_profile_ids: Option<BTreeSet<String>> = profile_filter.map(|want_prof| {
            all_profiles
                .iter()
                .filter(|p| {
                    p["profile_id"].as_str() == Some(want_prof)
                        || p["name"]
                            .as_str()
                            .is_some_and(|n| people::fold(n) == people::fold(want_prof))
                })
                .filter_map(|p| p["profile_id"].as_str().map(str::to_owned))
                .collect()
        });
        let verified_idx = load_verified_runtime_records(self.db)?;
        let mut max_verified_ms: Option<i64> = None;
        let mut bump_verified = |t: Option<i64>| {
            if let Some(ts) = t {
                max_verified_ms = Some(max_verified_ms.map_or(ts, |prev| prev.max(ts)));
            }
        };

        let mut saved_profiles = Vec::new();
        let mut saved_profile_source_keys: BTreeMap<String, String> = BTreeMap::new();
        let mut disabled_profiles = Vec::new();
        for p in &all_profiles {
            let pid = p["profile_id"].as_str().unwrap_or_default();
            let pname = p["name"].as_str().unwrap_or_default();
            if let Some(ref ids) = matched_profile_ids {
                if !ids.contains(pid) {
                    continue;
                }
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
            let available = p["disabled"] != true
                && installed
                && source_still_available(platform, h, &p["source_ref"]);
            let rev = p["revision"].as_i64().unwrap_or(1);
            let ver_rec =
                verified_idx.for_profile(pid, rev, h, &p["source_ref"], p["model"].as_str());
            let v_ms = ver_rec.as_ref().map(|(ts, _)| *ts);
            bump_verified(v_ms);
            let row = json!({
                "profile": pid,
                "revision": rev,
                "name": pname,
                "harness": h,
                "model": p["model"],
                "effort": p["effort"],
                "account": alias,
                "disabled": p["disabled"] == true,
                "installed": installed,
                "available": available,
                "source_kind": "saved_profile",
                "verified_ms": v_ms,
                "verification_state": if v_ms.is_some() { "verified" } else { "unknown" },
            });
            if p["disabled"] == true {
                disabled_profiles.push(row);
            } else {
                saved_profile_source_keys
                    .insert(pid.to_owned(), canonical_source_key(&p["source_ref"]));
                saved_profiles.push(row);
            }
        }

        // Collect appointments currently in use (clearly separated from saved profiles and discovery).
        let snap = availability::snapshot(self.db, &json!({}), None)?;
        let mut all_appointments = Vec::new();
        for person in snap["people"].as_array().into_iter().flatten() {
            let pid = person["id"].as_str().unwrap_or_default();
            let p_ident = person["identity"].as_str().unwrap_or_default();
            let pname = person["display_name"].as_str().unwrap_or_default();
            let appts = person["appointments"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            if explicit_role_filter == Some("person") {
                continue;
            }
            for appt in appts {
                if let Some(uid) = instance {
                    if appt["instance"].as_str() != Some(uid) {
                        continue;
                    }
                }
                if let Some(rf) = explicit_role_filter {
                    if appt["role"].as_str() != Some(rf) {
                        continue;
                    }
                }
                let rt = &appt["runtime"];
                let h = rt["harness"].as_str().unwrap_or_default();
                if h.is_empty() || harness_filter.is_some_and(|want| want != h) {
                    continue;
                }
                let prof_id = rt["profile_id"].as_str();
                let prof_rev = rt["profile_revision"].as_i64();
                if let Some(ref ids) = matched_profile_ids {
                    if prof_id.is_none_or(|id| !ids.contains(id)) {
                        continue;
                    }
                }
                let seat_acc = verified_idx.profile_account_alias(platform, prof_id, prof_rev);
                if let Some(want_acc) = account_filter {
                    if seat_acc.is_empty() || people::fold(&seat_acc) != people::fold(want_acc) {
                        continue;
                    }
                }
                let obs = describe_observation(rt);
                if obs["status"] == "observed" {
                    bump_verified(obs["observed_ms"].as_i64());
                }
                let mut appt_row = json!({
                    "person_id": pid,
                    "identity": p_ident,
                    "name": pname,
                    "mode": appt["mode"],
                    "role": appt["role"],
                    "project": appt["project"],
                    "instance": appt["instance"],
                    "harness": h,
                    "account": if seat_acc.is_empty() { Value::Null } else { json!(seat_acc) },
                    "configured_model": rt["model"],
                    "effort": rt["effort"],
                    "model_state": rt["model_state"],
                    "observed": obs,
                });
                if !rt["profile_id"].is_null() {
                    appt_row["profile_id"] = rt["profile_id"].clone();
                    appt_row["profile_revision"] = rt["profile_revision"].clone();
                }
                if appt["pending_change"] == true {
                    appt_row["pending_change"] = json!(true);
                }
                all_appointments.push(appt_row);
            }
        }
        let appointments_total = all_appointments.len();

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
        let mut full_discovered_by_source: Vec<Vec<Value>> = Vec::new();
        let mut discovery_reasons: BTreeSet<String> = BTreeSet::new();
        let mut any_incomplete = false;
        let mut scene_rejected = false;
        let mut raw_discovered_matches: Vec<(u8, String, Value)> = Vec::new();
        let mut all_tier4_raw_selections: BTreeSet<String> = BTreeSet::new();
        let mut effort_rejected_count = 0usize;
        let mut omitted_targets: u64 = 0;
        let mut discoverable_models_total = 0usize;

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
                    full_discovered_by_source.push(Vec::new());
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
                    full_discovered_by_source.push(Vec::new());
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
                    full_discovered_by_source.push(Vec::new());
                    continue;
                }

                let resp = entry
                    .get("response")
                    .filter(|v| v.is_object())
                    .unwrap_or(entry);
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
                let mut source_verified_ms: Option<i64> = None;
                for m in all_models {
                    let selection = m["selection"].as_str().unwrap_or_default();
                    let provider = m["provider"].as_str();
                    let id = m["id"].as_str();
                    let display_name = m["display_name"].as_str();
                    let aliases: Vec<&str> = m["aliases"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    let effort_cap = &m["effort"];
                    let cref =
                        candidate_ref(self.session(), h, source_ref, selection, effort_filter);
                    let m_ver = verified_idx.for_discovered(h, source_ref, selection);
                    let m_v_ms = m_ver.as_ref().map(|(ts, _)| *ts);
                    bump_verified(m_v_ms);
                    if let Some(ts) = m_v_ms {
                        source_verified_ms =
                            Some(source_verified_ms.map_or(ts, |prev| prev.max(ts)));
                    }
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
                        "verified_ms": m_v_ms,
                        "verification_state": if m_v_ms.is_some() { "verified" } else { "unknown" },
                    });
                    if let Some(q) = query {
                        if let Some(tier) = match_tier_with_aliases(
                            q,
                            provider,
                            id,
                            display_name,
                            &aliases,
                            selection,
                        ) {
                            if tier == 4 {
                                all_tier4_raw_selections.insert(selection.to_owned());
                            }
                            let encoding_conflict = effort_filter.is_some_and(|eff| {
                                models::effort(h, Some(selection), &json!(eff)).is_err()
                            });
                            if encoding_conflict {
                                effort_rejected_count += 1;
                            } else {
                                match check_effort(h, effort_filter, effort_cap) {
                                    EffortCheck::Unsupported => {
                                        effort_rejected_count += 1;
                                    }
                                    EffortCheck::Compatible | EffortCheck::Unverified => {
                                        let mut matched = item.clone();
                                        matched["match_tier"] = json!(tier);
                                        matched["match_tier_name"] = json!(tier_name(tier));
                                        matched["source_kind"] = json!("discoverable");
                                        if check_effort(h, effort_filter, effort_cap)
                                            == EffortCheck::Unverified
                                        {
                                            matched["effort_unverified"] = json!(true);
                                        }
                                        raw_discovered_matches.push((
                                            tier,
                                            canonical_source_key(source_ref),
                                            matched,
                                        ));
                                        prioritized.push(item);
                                        continue;
                                    }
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
                discoverable_models_total += total_discovered;
                let mut ordered = prioritized;
                ordered.extend(others);
                let displayed: Vec<Value> = ordered
                    .iter()
                    .take(MAX_MODELS_PER_SOURCE)
                    .cloned()
                    .collect();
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
                    "verified_ms": source_verified_ms,
                    "verification_state": if source_verified_ms.is_some() { "verified" } else { "unknown" },
                    "models": displayed,
                    "total_discovered": total_discovered,
                });
                if omitted > 0 {
                    src_row["omitted_models"] = json!(omitted);
                }
                discoverable_models.push(src_row);
                full_discovered_by_source.push(ordered);
            }
        }

        // Compute structured match_result whenever a model query was supplied.
        let match_result = query.map(|q| {
            let mut saved_matches: Vec<(u8, String, Value)> = Vec::new();
            for p in &saved_profiles {
                let sel = p["model"].as_str().unwrap_or_default();
                let bare = sel.split_once('/').map(|(_, id)| id);
                let prov = sel.split_once('/').map(|(pr, _)| pr);
                if let Some(tier) = match_tier(q, prov, bare, None, sel) {
                    if tier == 4 {
                        all_tier4_raw_selections.insert(sel.to_owned());
                    }
                    if p["available"] != true {
                        continue;
                    }
                    if let Some(want_eff) = effort_filter {
                        let h = p["harness"].as_str().unwrap_or_default();
                        if p["effort"].as_str() != Some(want_eff)
                            || models::effort(h, Some(sel), &json!(want_eff)).is_err()
                        {
                            effort_rejected_count += 1;
                            continue;
                        }
                    }
                    let mut row = p.clone();
                    row["match_tier"] = json!(tier);
                    row["match_tier_name"] = json!(tier_name(tier));
                    let pid = p["profile"].as_str().unwrap_or_default();
                    let src_key = saved_profile_source_keys
                        .get(pid)
                        .cloned()
                        .unwrap_or_else(|| "host_login".into());
                    saved_matches.push((tier, src_key, row));
                }
            }
            // Apply best-tier preference within saved and discovered matches respectively,
            // never downgrading an exact match to a looser variant when an exact match exists.
            let best_tier = saved_matches
                .iter()
                .map(|(t, _, _)| *t)
                .chain(raw_discovered_matches.iter().map(|(t, _, _)| *t))
                .min();
            let saved_best_pairs: Vec<(String, Value)> = saved_matches
                .into_iter()
                .filter(|(t, _, _)| Some(*t) == best_tier)
                .map(|(_, sk, v)| (sk, v))
                .collect();
            let discovered_best_pairs: Vec<(String, Value)> = raw_discovered_matches
                .into_iter()
                .filter(|(t, _, _)| Some(*t) == best_tier)
                .map(|(_, sk, v)| (sk, v))
                .collect();

            // Deduplicate identical (harness, canonical_source_key, selection) across saved + discovered
            // so having 1 saved profile for a discoverable model still yields a unique match
            // (preferring the saved profile while showing both), while separate sources or sealed
            // source revisions sharing a display alias never collapse into a false unique match!
            let mut distinct_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
            let mut distinct_sources: BTreeSet<(String, String)> = BTreeSet::new();
            let mut distinct_saved_efforts: BTreeSet<Option<String>> = BTreeSet::new();
            for (src_key, item) in saved_best_pairs.iter().chain(discovered_best_pairs.iter()) {
                let h = item["harness"].as_str().unwrap_or_default().to_owned();
                let sel = item["selection"]
                    .as_str()
                    .or_else(|| item["model"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                distinct_sources.insert((h.clone(), src_key.clone()));
                distinct_keys.insert((h, src_key.clone(), sel));
            }
            let saved_best: Vec<Value> = saved_best_pairs.into_iter().map(|(_, v)| v).collect();
            let discovered_best: Vec<Value> =
                discovered_best_pairs.into_iter().map(|(_, v)| v).collect();
            for s in &saved_best {
                distinct_saved_efforts.insert(s["effort"].as_str().map(str::to_owned));
            }
            let folded_collision = best_tier == Some(4) && all_tier4_raw_selections.len() > 1;
            let saved_effort_conflict =
                effort_filter.is_none() && saved_best.len() > 1 && distinct_saved_efforts.len() > 1;

            let reasons: Vec<String> = discovery_reasons.iter().cloned().collect();
            let (match_state, unique, next_steps): (&str, Value, Vec<&str>) = if any_incomplete {
                // Never claim unique match or "no models" when discovery is incomplete/truncated/timed out!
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
            } else if folded_collision {
                (
                    "ambiguous_folded_collision",
                    Value::Null,
                    vec!["ask_user_to_choose_model"],
                )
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
            } else if saved_effort_conflict {
                (
                    "ambiguous_effort_conflict",
                    Value::Null,
                    vec!["ask_user_to_choose_effort_or_profile"],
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
                "best_tier": best_tier,
                "best_tier_name": best_tier.map(tier_name),
                "incomplete": any_incomplete,
                "reasons": reasons,
                "saved_matches": saved_best,
                "discoverable_matches": discovered_best,
                "unique": unique,
                "next_steps": next_steps,
            })
        });

        let empty_catalog = saved_profiles.is_empty() && disabled_profiles.is_empty();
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
        if discovery_data.is_none() && saved_profiles.is_empty() {
            next_steps.push("call_models_with_discover_true");
        } else if any_incomplete {
            next_steps.push("refresh_discovery");
            next_steps.push("switch_source");
            next_steps.push("let_user_choose");
        }

        // Summarize configured defaults (bounded inline so unscoped lookups with many project
        // defaults never exceed `Call::record`'s 24 KiB budget), org chat binding, service roles,
        // and optional profile references.
        const MAX_INLINE_DEFAULTS: usize = 32;
        let mut all_defaults: Vec<Value> = catalog["defaults"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| {
                let inst = d["instance"].as_str().unwrap_or_default();
                instance.is_none_or(|uid| inst.is_empty() || inst == uid)
                    && harness_filter.is_none_or(|h| d["harness"].as_str() == Some(h))
            })
            .cloned()
            .collect();
        all_defaults.sort_by_key(|d| !d["instance"].as_str().unwrap_or_default().is_empty());
        let defaults_total = all_defaults.len();
        let defaults: Vec<Value> = all_defaults.into_iter().take(MAX_INLINE_DEFAULTS).collect();
        let org_chat = profile::record(self.db, "organization")?;
        let profile_references = if let Some(ref ids) = matched_profile_ids {
            let mut refs = Vec::new();
            for pid in ids {
                refs.extend(models::profile_references(self.db, pid)?);
            }
            Some(refs)
        } else {
            None
        };

        // Compute deterministic, timestamp-free revision hashes for the 3 independent collections.
        let strip_ts_list = |rows: &[Value]| -> Vec<Value> {
            rows.iter()
                .map(|r| {
                    let mut c = r.clone();
                    if let Some(obj) = c.as_object_mut() {
                        obj.remove("verified_ms");
                        obj.remove("observed_ms");
                        if let Some(obs) = obj.get_mut("observed").and_then(Value::as_object_mut) {
                            obs.remove("observed_ms");
                            obs.remove("prior_observed_ms");
                            obs.remove("observed_run");
                        }
                        if let Some(ms) = obj.get_mut("models").and_then(Value::as_array_mut) {
                            for m in ms {
                                if let Some(mo) = m.as_object_mut() {
                                    mo.remove("verified_ms");
                                }
                            }
                        }
                    }
                    c
                })
                .collect()
        };
        let saved_rev = sha256_hex(
            &json!([
                ver,
                harness_filter,
                account_filter,
                profile_filter,
                strip_ts_list(&saved_profiles)
            ])
            .to_string(),
        );
        let appts_rev = sha256_hex(
            &json!([
                instance,
                explicit_role_filter,
                harness_filter,
                account_filter,
                profile_filter,
                strip_ts_list(&all_appointments)
            ])
            .to_string(),
        );
        let flat_discovered_clean: Vec<Value> = full_discovered_by_source
            .iter()
            .map(|v| Value::Array(strip_ts_list(v)))
            .collect();
        let disc_rev = sha256_hex(
            &json!([
                harness_filter,
                account_filter,
                effort_filter,
                query,
                flat_discovered_clean
            ])
            .to_string(),
        );

        let saved_profiles_total = saved_profiles.len();
        let discoverable_sources_total = discoverable_models.len();

        let mut saved_offset = 0usize;
        let mut appts_offset = 0usize;
        let mut disc_offset = 0usize;
        let mut active_cursor_section = "saved";
        if !self.args["cursor"].is_null() {
            models::check_fields(&self.args["cursor"], &["revision", "offset"])?;
            let rev_token = field(&self.args["cursor"], "revision")?;
            if let Some(rest) = rev_token.strip_prefix("appts:") {
                if rest != appts_rev {
                    return conflict("chat_page_changed");
                }
                if appointments_total == 0 {
                    return invalid("invalid_cursor");
                }
                appts_offset = integer(
                    self.args["cursor"].get("offset"),
                    1,
                    appointments_total as i64,
                    "invalid_cursor",
                )? as usize;
                active_cursor_section = "appts";
            } else if let Some(rest) = rev_token.strip_prefix("disc:") {
                if rest != disc_rev {
                    return conflict("chat_page_changed");
                }
                if discoverable_models_total == 0 {
                    return invalid("invalid_cursor");
                }
                disc_offset = integer(
                    self.args["cursor"].get("offset"),
                    1,
                    discoverable_models_total as i64,
                    "invalid_cursor",
                )? as usize;
                active_cursor_section = "disc";
            } else {
                let raw_rev = rev_token.strip_prefix("saved:").unwrap_or(rev_token);
                if raw_rev != saved_rev {
                    return conflict("chat_page_changed");
                }
                if saved_profiles_total == 0 {
                    return invalid("invalid_cursor");
                }
                saved_offset = integer(
                    self.args["cursor"].get("offset"),
                    1,
                    saved_profiles_total as i64,
                    "invalid_cursor",
                )? as usize;
                active_cursor_section = "saved";
            }
        }

        // Paginate saved_profiles (limit 12, <= 6 KiB).
        let saved_end = {
            let max_e = (saved_offset + 12).min(saved_profiles_total);
            let mut e = saved_offset;
            let mut used = 0usize;
            for item in &saved_profiles[saved_offset..max_e] {
                let sz = item.to_string().len() + 2;
                if e > saved_offset && used + sz > 6_144 {
                    break;
                }
                used += sz;
                e += 1;
            }
            e
        };
        let paged_saved = saved_profiles[saved_offset..saved_end].to_vec();

        // Paginate appointments_in_use (limit 32, <= 14 KiB).
        let appts_end = {
            let max_e = (appts_offset + 32).min(appointments_total);
            let mut e = appts_offset;
            let mut used = 0usize;
            for item in &all_appointments[appts_offset..max_e] {
                let sz = item.to_string().len() + 2;
                if e > appts_offset && used + sz > 14_336 {
                    break;
                }
                used += sz;
                e += 1;
            }
            e
        };
        let appointments_in_use = all_appointments[appts_offset..appts_end].to_vec();

        // Paginate discoverable_models across sources when disc_offset > 0 or > MAX_MODELS_PER_SOURCE.
        let mut disc_global_pos = 0usize;
        let mut disc_budget_left = MAX_MODELS_PER_SOURCE;
        let mut disc_shown_end = disc_offset;
        for (src_idx, src_row) in discoverable_models.iter_mut().enumerate() {
            let ordered = &full_discovered_by_source[src_idx];
            if ordered.is_empty() {
                continue;
            }
            let src_start = disc_global_pos;
            let src_end = src_start + ordered.len();
            disc_global_pos = src_end;
            if disc_offset > 0 || discoverable_models_total > MAX_MODELS_PER_SOURCE {
                if src_end <= disc_offset || disc_budget_left == 0 {
                    src_row["models"] = json!([]);
                    src_row["omitted_models"] = json!(ordered.len());
                } else {
                    let local_s = disc_offset.saturating_sub(src_start);
                    let take_n = (ordered.len() - local_s).min(disc_budget_left);
                    let slice = &ordered[local_s..local_s + take_n];
                    src_row["models"] = json!(slice);
                    let omitted = ordered.len().saturating_sub(slice.len());
                    if omitted > 0 {
                        src_row["omitted_models"] = json!(omitted);
                    } else if let Some(obj) = src_row.as_object_mut() {
                        obj.remove("omitted_models");
                    }
                    disc_budget_left -= take_n;
                    disc_shown_end = src_start + local_s + take_n;
                }
            } else {
                let shown_n = src_row["models"].as_array().map_or(0, Vec::len);
                disc_shown_end += shown_n;
            }
        }
        let discoverable_models_shown: usize = discoverable_models
            .iter()
            .map(|s| s["models"].as_array().map_or(0, Vec::len))
            .sum();

        let mut result = json!({
            "version": ver,
            "installed_harnesses": platform["installed"],
            "sources": sources,
            "empty_catalog": empty_catalog,
            "discovery_status": discovery_status,
            "incomplete": any_incomplete,
            "reasons": discovery_reasons.into_iter().collect::<Vec<_>>(),
            "saved_profiles": paged_saved.clone(),
            "saved_profiles_total": saved_profiles_total,
            "saved_profiles_offset": saved_offset,
            "saved_profiles_shown": paged_saved.len(),
            "disabled_profiles": disabled_profiles.iter().take(12).cloned().collect::<Vec<_>>(),
            "disabled_profiles_total": disabled_profiles.len(),
            "defaults": defaults,
            "defaults_total": defaults_total,
            "org_chat_default": {
                "version": org_chat["version"],
                "binding": org_chat["binding"],
            },
            "appointments_in_use": appointments_in_use,
            "appointments_total": appointments_total,
            "appointments_offset": appts_offset,
            "appointments_shown": appts_end.saturating_sub(appts_offset),
            "discoverable_models": discoverable_models,
            "discoverable_sources_total": discoverable_sources_total,
            "discoverable_models_total": discoverable_models_total,
            "discoverable_models_offset": disc_offset,
            "discoverable_models_shown": discoverable_models_shown,
            "items": paged_saved,
            "total": saved_profiles_total,
            "verified_ms": max_verified_ms,
            "field_boundaries": {
                "proposable": [
                    "model_profiles",
                    "model_defaults",
                    "seat_runtime_and_cleanup",
                    "chat_profiles",
                    "service_roles_and_timezone"
                ],
                "masked_alias_only": ["source_ref"],
                "local_only": [
                    "mpa models source import",
                    "/revoke"
                ],
                "hidden_secrets": [
                    "api_keys",
                    "oauth_tokens",
                    "private_credential_paths",
                    "other_contacts_sessions"
                ]
            },
        });
        if defaults_total > MAX_INLINE_DEFAULTS {
            result["defaults_truncated"] = json!(true);
        }
        if let Some(refs) = profile_references {
            const MAX_INLINE_REFS: usize = 32;
            let total_refs = refs.len();
            let bounded_refs: Vec<Value> = refs.into_iter().take(MAX_INLINE_REFS).collect();
            result["profile_references"] = json!(bounded_refs);
            result["profile_references_total"] = json!(total_refs);
            if total_refs > MAX_INLINE_REFS {
                result["profile_references_truncated"] = json!(true);
            }
        }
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

        // Enforce 20 KiB payload ceiling while keeping all 3 independent cursors exact!
        budget_models_response(
            &mut result,
            (saved_offset, &saved_rev, saved_profiles_total),
            (appts_offset, &appts_rev, appointments_total),
            (
                disc_offset,
                disc_shown_end,
                &disc_rev,
                discoverable_models_total,
            ),
            active_cursor_section,
        );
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
pub(in crate::store::work::personal) fn discovery_targets_for(
    platform: &Value,
    harness_filter: Option<&str>,
    account_filter: Option<&str>,
    role: &str,
    scene: &str,
    project: Option<&str>,
    instance: Option<&str>,
    refresh: bool,
) -> Vec<Value> {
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

    all_targets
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
    let mut all_targets = discovery_targets_for(
        platform,
        harness_filter,
        account_filter,
        role,
        scene,
        project,
        instance,
        refresh,
    );
    let omitted_targets = all_targets.len().saturating_sub(MAX_TARGETS);
    all_targets.truncate(MAX_TARGETS);

    json!({
        "targets": all_targets,
        "omitted_targets": omitted_targets,
    })
}

/// Keep the complete `chat_lookup(view="models")` payload strictly beneath
/// `Call::record`'s 24 KiB limit even with many saved profiles, seats, or multi-source
/// discovery catalogs, updating all 3 independent collection cursors accurately.
fn budget_models_response(
    result: &mut Value,
    (saved_offset, saved_rev, saved_total): (usize, &str, usize),
    (appts_offset, appts_rev, appts_total): (usize, &str, usize),
    (disc_offset, mut disc_end, disc_rev, disc_total): (usize, usize, &str, usize),
    active_section: &str,
) {
    const MAX_PAYLOAD_BYTES: usize = 20_480;
    if result.to_string().len() > MAX_PAYLOAD_BYTES {
        // 1. Trim discoverable_models strictly from the global tail (last non-empty source)
        //    so the returned models always form a contiguous prefix `[disc_offset .. disc_end)`.
        loop {
            if result.to_string().len() <= MAX_PAYLOAD_BYTES {
                break;
            }
            let total_shown: usize = result["discoverable_models"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| s["models"].as_array().map_or(0, Vec::len))
                .sum();
            if total_shown <= 1 {
                break;
            }
            let tail_src_idx = result["discoverable_models"]
                .as_array()
                .and_then(|sources| {
                    sources
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, s)| s["models"].as_array().is_some_and(|m| !m.is_empty()))
                        .map(|(i, _)| i)
                });
            let Some(idx) = tail_src_idx else {
                break;
            };
            if let Some(src) = result["discoverable_models"]
                .as_array_mut()
                .and_then(|arr| arr.get_mut(idx))
            {
                if let Some(models) = src["models"].as_array_mut() {
                    let max_can_drop = total_shown.saturating_sub(1);
                    let drop_n = (models.len() / 2)
                        .max(1)
                        .min(models.len())
                        .min(max_can_drop);
                    let keep = models.len().saturating_sub(drop_n);
                    models.truncate(keep);
                    let prev_omitted = src["omitted_models"].as_u64().unwrap_or(0);
                    src["omitted_models"] = json!(prev_omitted + drop_n as u64);
                }
            }
        }
        // 1b. Trim inline profile_references if still over budget (preserving profile_references_total).
        if result.to_string().len() > MAX_PAYLOAD_BYTES && result["profile_references"].is_array() {
            while result.to_string().len() > MAX_PAYLOAD_BYTES {
                let can_pop = result["profile_references"]
                    .as_array()
                    .is_some_and(|a| a.len() > 1);
                if !can_pop {
                    break;
                }
                result["profile_references"].as_array_mut().unwrap().pop();
                result["profile_references_truncated"] = json!(true);
            }
        }
        // 1c. Trim inline defaults if still over budget (preserving defaults_total and keeping org defaults at head).
        if result.to_string().len() > MAX_PAYLOAD_BYTES && result["defaults"].is_array() {
            while result.to_string().len() > MAX_PAYLOAD_BYTES {
                let can_pop = result["defaults"].as_array().is_some_and(|a| a.len() > 1);
                if !can_pop {
                    break;
                }
                result["defaults"].as_array_mut().unwrap().pop();
                result["defaults_truncated"] = json!(true);
            }
        }
        // 2. Next trim appointments_in_use if still over budget.
        if result.to_string().len() > MAX_PAYLOAD_BYTES {
            let mut popped_count = 0usize;
            while result.to_string().len() > MAX_PAYLOAD_BYTES {
                let can_pop = result["appointments_in_use"]
                    .as_array()
                    .is_some_and(|a| a.len() > 1);
                if !can_pop {
                    break;
                }
                result["appointments_in_use"].as_array_mut().unwrap().pop();
                popped_count += 1;
            }
            if popped_count > 0 {
                result["appointments_omitted"] = json!(popped_count);
            }
        }
        // 3. Finally trim saved_profiles / items together if still over budget.
        while result.to_string().len() > MAX_PAYLOAD_BYTES {
            let can_pop = result["saved_profiles"]
                .as_array()
                .is_some_and(|a| a.len() > 1);
            if !can_pop {
                break;
            }
            result["saved_profiles"].as_array_mut().unwrap().pop();
            if let Some(items) = result["items"].as_array_mut() {
                if items.len() > 1 {
                    items.pop();
                }
            }
        }
    }

    let saved_shown = result["saved_profiles"].as_array().map_or(0, Vec::len);
    result["saved_profiles_shown"] = json!(saved_shown);
    let saved_next = saved_offset + saved_shown;
    if saved_next < saved_total {
        let cur = json!({"revision": format!("saved:{saved_rev}"), "offset": saved_next});
        result["saved_profiles_cursor"] = cur.clone();
        result["saved_profiles_omitted"] = json!(saved_total.saturating_sub(saved_next));
        if active_section == "saved" {
            result["cursor"] = cur;
        }
    }

    let appts_shown = result["appointments_in_use"].as_array().map_or(0, Vec::len);
    result["appointments_shown"] = json!(appts_shown);
    let appts_next = appts_offset + appts_shown;
    if appts_next < appts_total {
        let cur = json!({"revision": format!("appts:{appts_rev}"), "offset": appts_next});
        result["appointments_cursor"] = cur.clone();
        if active_section == "appts" {
            result["cursor"] = cur;
        }
    }

    let disc_shown: usize = result["discoverable_models"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| s["models"].as_array().map_or(0, Vec::len))
        .sum();
    result["discoverable_models_shown"] = json!(disc_shown);
    if disc_offset + disc_shown < disc_end {
        disc_end = disc_offset + disc_shown;
    }
    if disc_end < disc_total {
        let cur = json!({"revision": format!("disc:{disc_rev}"), "offset": disc_end});
        result["discoverable_cursor"] = cur.clone();
        if active_section == "disc" {
            result["cursor"] = cur;
        }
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
        // Explicit display_name / alias wins tier 3.
        assert_eq!(
            match_tier_with_aliases(
                "GLM 5.3 Flash Official",
                p,
                id,
                Some("GLM 5.3 Flash Official"),
                &["glm53f-alias"],
                sel,
            ),
            Some(3)
        );
        assert_eq!(
            match_tier_with_aliases("glm53f-alias", p, id, disp, &["glm53f-alias"], sel),
            Some(3)
        );
        // Conservative normalized spacing/separator variants win tier 4.
        assert_eq!(match_tier("GLM5.3 Flash", p, id, disp, sel), Some(4));
        assert_eq!(match_tier("glm 5.3 flash", p, id, disp, sel), Some(4));
        assert_eq!(match_tier("GLM_5.3_Flash", p, id, disp, sel), Some(4));
        // Counter-examples (including R07 `+` variant): MUST NOT match!
        assert_eq!(
            match_tier(
                "fixture/model-2+",
                Some("fixture"),
                Some("model-2"),
                Some("model-2"),
                "fixture/model-2"
            ),
            None
        );
        assert_eq!(
            match_tier(
                "model-2+",
                Some("fixture"),
                Some("model-2"),
                Some("model-2"),
                "fixture/model-2"
            ),
            None
        );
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
        let variant = json!({"kind":"variant","level":"high","levels":["low","high"]});
        assert_eq!(check_effort("agy", None, &unknown), EffortCheck::Compatible);
        assert_eq!(
            check_effort("agy", Some("high"), &unknown),
            EffortCheck::Unsupported
        );
        assert_eq!(
            check_effort("agy", Some("low"), &variant),
            EffortCheck::Unsupported
        );
        assert_eq!(
            check_effort("agy", Some("high"), &variant),
            EffortCheck::Compatible
        );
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
