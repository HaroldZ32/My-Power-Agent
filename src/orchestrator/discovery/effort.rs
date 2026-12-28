//! Evidence belongs to the exact native choice, login and host version in
//! this discovery response. No free-form response strings cross this API.
use super::*;

pub(crate) const CODEX: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];
pub(crate) const DSH: &[&str] = &["off", "low", "high", "max"];
pub(crate) const PI: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

fn parameter<'a>(
    evidence: &str,
    allowed: &[&str],
    offered: impl Iterator<Item = &'a str>,
    default: Option<&str>,
) -> Value {
    let mut levels = vec![];
    for level in offered {
        if allowed.contains(&level) && !levels.contains(&level) {
            levels.push(level);
        }
    }
    if levels.is_empty() {
        return Value::Null;
    }
    json!({"kind":"parameter","levels":levels,"evidence":evidence,
           "default":default.filter(|d| levels.contains(d))})
}

pub(super) fn codex(row: &Value) -> Value {
    let levels = row["supportedReasoningEfforts"].as_array();
    if levels.is_some_and(Vec::is_empty) {
        return unsupported("codex.model/list");
    }
    parameter(
        "codex.model/list",
        CODEX,
        levels
            .into_iter()
            .flatten()
            .filter_map(|v| v["reasoningEffort"].as_str()),
        row["defaultReasoningEffort"].as_str(),
    )
}

fn unsupported(evidence: &str) -> Value {
    json!({"kind":"unsupported","levels":[],"default":null,"evidence":evidence})
}

pub(super) fn pi(row: &Value) -> Value {
    if row["reasoning"] == false {
        return unsupported("pi.model.reasoning");
    }
    parameter(
        "pi.getSupportedThinkingLevels",
        PI,
        row["levels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
        None,
    )
}

fn option<'a>(session: &'a Value, id: &str, category: &str) -> Option<&'a Value> {
    session["configOptions"]
        .as_array()?
        .iter()
        .find(|o| o["id"] == id || o["category"] == category)
}

/// Resolve only an offered value, never a label, path or guessed provider.
pub(super) fn switch(session: &Value, selection: &str) -> Option<Value> {
    let model = option(session, "model", "model")?;
    let mut choices = vec![];
    DshHost::collect_option_choices(&model["options"], &mut choices);
    let (target, _) = choices
        .iter()
        .find(|(v, _)| DshHost::display_model(v) == selection)?;
    if model["currentValue"] == *target {
        return None;
    }
    Some(json!({"sessionId":session["sessionId"].as_str()?,
        "configId":model["id"].as_str()?, "value":target}))
}

pub(super) fn dsh(models: &mut Models, session: &Value, expected: Option<&str>) {
    let Some(current) = option(session, "model", "model")
        .and_then(|o| o["currentValue"].as_str())
        .map(DshHost::display_model)
    else {
        return;
    };
    if expected.is_some_and(|v| v != current) {
        return;
    }
    let Some(opt) = option(session, "reasoning_effort", "thought_level") else {
        return;
    };
    let mut choices = vec![];
    DshHost::collect_option_choices(&opt["options"], &mut choices);
    // ACP currentValue might be a per-login override. Do not label it default.
    let cap = parameter(
        "dsh.configOptions",
        DSH,
        choices.iter().map(|(v, _)| v.as_str()),
        opt["defaultValue"].as_str(),
    );
    models.record(&current, cap);
}

// A tested allowlist, restricted to the enumerated IDs of this one login.
// An unknown version, provider, suffix or base remains a standalone model.
pub(crate) fn family(id: &str) -> Option<(&'static str, Option<&'static str>)> {
    const SERIES: &[(&str, &[&str])] = &[
        ("gemini-4-neon", &["low", "medium", "high", "xhigh"]),
        ("gemini-4-hydrogen", &["low", "medium", "high", "xhigh"]),
        ("gemini-4-argon", &["low", "medium", "high"]),
        ("gemini-4-carbon", &["low", "medium", "high"]),
        ("gemini-3.8-flash", &["low", "medium", "high"]),
        ("gemini-3.7-flash", &["low", "medium", "high"]),
        ("gemini-3.6-flash", &["low", "medium", "high"]),
        ("gemini-3.1-pro", &["low", "high"]),
    ];
    for &(base, levels) in SERIES {
        if id == base {
            return Some((base, None));
        }
        if let Some(tail) = id.strip_prefix(base).and_then(|s| s.strip_prefix('-')) {
            if let Some(&level) = levels.iter().find(|&&l| l == tail) {
                return Some((base, Some(level)));
            }
        }
    }
    None
}

// Discovery and session startup must agree on which ACP releases have been
// exercised with Gemini's native model IDs. Never assume patch compatibility.
pub(in crate::orchestrator) fn agy_variant_version(version: &str) -> bool {
    matches!(version, "1.6.1" | "1.6.3" | "1.6.4")
}

pub(super) fn agy(rows: &mut [Value], version: Option<&str>, offered: &HashSet<String>) {
    let Some(ver) = version.filter(|v| agy_variant_version(v)) else {
        return;
    };
    let eligible = |row: &Value| {
        row["provider"] == "gemini"
            && row["selection"]
                .as_str()
                .is_some_and(|id| offered.contains(id))
    };
    let mut groups = HashMap::<_, Vec<(Option<&str>, String)>>::new();
    for row in rows.iter().filter(|r| eligible(r)) {
        let Some(id) = row["selection"].as_str() else {
            continue;
        };
        if let Some((family, level)) = family(id) {
            groups
                .entry(family)
                .or_default()
                .push((level, id.to_owned()));
        }
    }
    for row in rows.iter_mut().filter(|r| eligible(r)) {
        let Some((base, level)) = row["selection"].as_str().and_then(family) else {
            continue;
        };
        let group = &groups[base];
        let mut variants = serde_json::Map::new();
        let mut default_selection = None;
        let mut levels = vec![];
        for (level, selection) in group {
            if let Some(l) = level {
                variants.insert(l.to_string(), json!(selection));
                levels.push(*l);
            } else {
                default_selection = Some(selection);
            }
        }
        if levels.is_empty() {
            continue;
        }
        levels.sort_by_key(|v| {
            ["low", "medium", "high", "xhigh"]
                .iter()
                .position(|l| l == v)
        });
        row["effort"] = json!({"kind":"variant","levels":levels,"default":null,
            "evidence":format!("agy.acp.gemini.{ver}"),"base":base,"level":level,
            "variants":variants,"default_selection":default_selection});
    }
}

pub(super) fn unknown() -> Value {
    json!({"kind":"unknown","levels":[],"default":null,"evidence":null})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsh_capabilities_follow_the_exact_model_ack_and_never_the_old_selection() {
        let a = json!(["one", "m"]).to_string();
        let b = json!(["two", "m"]).to_string();
        let mut session = json!({"sessionId":"only-here","configOptions":[
           {"category":"model","id":"choose","currentValue":a,"options":[{"value":a},{"value":b}]},
           {"category":"thought_level","id":"thinking","currentValue":"high","options":[{"value":"high"},{"value":"max"},{"value":"medium"},{"value":"sk-secret"}]}
        ]});
        let mut models = Models::default();
        models.acp(&session, None);
        dsh(&mut models, &session, None);
        assert_eq!(models.rows[0]["effort"]["levels"], json!(["high", "max"]));
        assert_eq!(models.rows[0]["effort"]["default"], Value::Null);
        assert_eq!(switch(&session, "two/m").unwrap()["value"], b);
        assert!(switch(&session, "m").is_none());
        dsh(&mut models, &session, Some("two/m"));
        assert!(models.rows[1]["effort"].is_null());
        session["configOptions"][0]["currentValue"] = json!(b);
        session["configOptions"][1]["options"] = json!([{"value":"off"},{"value":"low"}]);
        dsh(&mut models, &session, Some("two/m"));
        assert_eq!(models.rows[1]["effort"]["levels"], json!(["off", "low"]));
        assert!(!json!(models.rows).to_string().contains("secret"));
    }

    #[test]
    fn native_families_are_reversible_and_limited_to_observed_variants() {
        let mut models = Models::default();
        for id in [
            "gemini-3.1-pro-high",
            "gemini-3.1-pro",
            "gemini-3.1-pro-low",
            "gemini-3.1-pro-medium",
            "unrelated-low",
        ] {
            models.push(Some("gemini"), id, id, false);
        }
        let offered = models
            .rows
            .iter()
            .map(|row| row["selection"].as_str().unwrap().to_owned())
            .collect();
        let mut unknown = models.rows.clone();
        agy(&mut unknown, Some("1.6.2"), &offered);
        assert_eq!(unknown, models.rows);
        let mut other = vec![models.rows[0].clone()];
        agy(&mut other, Some("1.6.1"), &offered);
        assert_eq!(other[0]["effort"]["levels"], json!(["high"]));
        assert!(other[0]["effort"]["default_selection"].is_null());
        agy(&mut models.rows, Some("1.6.1"), &offered);
        for row in &models.rows[..3] {
            let cap = &row["effort"];
            assert_eq!(cap["levels"], json!(["low", "high"]));
            assert_eq!(cap["base"], "gemini-3.1-pro");
            if let Some(level) = cap["level"].as_str() {
                assert_eq!(cap["variants"][level], row["selection"]);
            } else {
                assert_eq!(cap["default_selection"], row["selection"]);
            }
        }
        assert!(models.rows[3..].iter().all(|r| r["effort"].is_null()));
    }

    #[test]
    fn agy_164_requires_this_gemini_login_to_offer_each_variant() {
        let low = "gemini-3.1-pro-low";
        let high = "gemini-3.1-pro-high";
        let offered = HashSet::from([low.to_owned()]);
        let mut rows = vec![
            json!({"provider":"gemini","selection":low}),
            json!({"provider":"gemini","selection":high}),
            json!({"provider":"agy-oauth","selection":low}),
        ];
        for version in [None, Some("1.6.4-rc.1"), Some("1.6.5")] {
            agy(&mut rows, version, &offered);
            assert!(rows.iter().all(|r| r["effort"].is_null()));
        }
        agy(&mut rows, Some("1.6.4"), &offered);
        assert_eq!(rows[0]["effort"]["evidence"], "agy.acp.gemini.1.6.4");
        assert_eq!(rows[0]["effort"]["variants"], json!({"low":low}));
        assert!(rows[1..].iter().all(|r| r["effort"].is_null()));
    }

    #[test]
    fn no_invented_levels_or_defaults_when_metadata_is_missing() {
        assert_eq!(
            pi(&json!({"reasoning":false,"levels":["off"]}))["kind"],
            "unsupported"
        );
        assert!(pi(&json!({"reasoning":true})).is_null());
        assert_eq!(
            pi(&json!({"levels":["off","low","low","private"]}))["levels"],
            json!(["off", "low"])
        );
        assert!(codex(&json!({"model":"unknown"})).is_null());
        assert_eq!(
            codex(&json!({"supportedReasoningEfforts":[]}))["kind"],
            "unsupported"
        );
        let c = codex(
            &json!({"supportedReasoningEfforts":[{"reasoningEffort":"high"}],"defaultReasoningEffort":"low"}),
        );
        assert!(c["default"].is_null());
        let extra = codex(&json!({"supportedReasoningEfforts":[
            {"reasoningEffort":"high"},{"reasoningEffort":"ultra"},{"reasoningEffort":"persistent"}
        ]}));
        assert_eq!(extra["levels"], json!(["high", "ultra", "persistent"]));
        assert_eq!(c["levels"], json!(["high"]));
    }
}
