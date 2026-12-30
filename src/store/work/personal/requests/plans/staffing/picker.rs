//! Group only within one discovery result. A model row with children is
//! navigation, never a selectable candidate or an inferred native model ID.
use super::*;

fn option(session: &str, o: &DiscoveredOption, effort: Option<&str>, mentioned: bool) -> Value {
    json!({
        "candidate_ref": candidate_ref(session,&o.harness,&o.source_ref,&o.selection,effort),
        "harness":o.harness,"account":o.account,"provider":o.provider,"selection":o.selection,
        "display_name":o.display_name,"effort":effort,"mentioned":mentioned,
    })
}

// A candidate reference identifies the native source and model. Keep the
// exact displayed login when discovery lists it under several aliases.
pub(super) fn matches_login(o: &DiscoveredOption, selected: &Value) -> bool {
    selected["account"] == o.account
        && selected
            .get("provider")
            .is_none_or(|v| v.as_str() == o.provider.as_deref())
}

const LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];

// AGY also lists native IDs on logins without an independent effort
// parameter. Group these for display only when the base is itself listed.
// The final choice always carries the exact ID returned on that login.
fn family(o: &DiscoveredOption) -> (&str, Option<&str>) {
    if o.cap["kind"] == "variant" {
        if let Some(base) = o.cap["base"].as_str() {
            return (base, o.cap["level"].as_str());
        }
    }
    if let Some((base, level)) = o.selection.rsplit_once('-') {
        if LEVELS.contains(&level) {
            return (base, Some(level));
        }
    }
    (&o.selection, None)
}

pub(super) fn row(
    call: &Call<'_>,
    options: &[DiscoveredOption],
    o: &DiscoveredOption,
    requested: Option<&str>,
    mentioned: bool,
) -> (String, Value) {
    let session = call.session();
    let mut name = o.selection.clone();
    let mut levels = vec![];
    if requested.is_none() && call.turn["dispatch_protocol"] == 2 {
        if o.harness == "agy" {
            let (base, _) = family(o);
            let mut seen = BTreeSet::new();
            let mut group = options
                .iter()
                .filter(|other| {
                    other.harness == o.harness
                        && other.provider == o.provider
                        && other.source_ref == o.source_ref
                        && other.account == o.account
                        && family(other).0 == base
                        && seen.insert(other.selection.as_str())
                })
                .collect::<Vec<_>>();
            if group.len() > 1
                && (group.iter().any(|v| v.selection == base)
                    || group.iter().all(|v| v.cap["kind"] == "variant"))
            {
                group.sort_by_key(|v| {
                    family(v)
                        .1
                        .and_then(|l| LEVELS.iter().position(|e| *e == l))
                });
                name = base.to_owned();
                let login = serde_json::from_value::<Option<crate::orchestrator::sources::SourceRef>>(
                    o.source_ref.clone(),
                );
                for v in group {
                    let level = family(v).1;
                    let explicit = level.filter(|l| {
                        check_effort("agy", Some(l), &v.cap) == EffortCheck::Compatible
                            && models::effort("agy", Some(&v.selection), &json!(l)).is_ok()
                            && login.as_ref().is_ok_and(|source| {
                                models::check_effort_login("agy", Some(l), source.as_ref()).is_ok()
                            })
                    });
                    let mut child = option(session, v, explicit, mentioned);
                    child["native_level"] = json!(level);
                    levels.push(child);
                }
            }
        } else if o.cap["kind"] == "parameter" {
            levels.push(option(session, o, None, mentioned));
            for level in entries(&o.cap["levels"]).iter().filter_map(Value::as_str) {
                if check_effort(&o.harness, Some(level), &o.cap) == EffortCheck::Compatible
                    && models::effort(&o.harness, Some(&o.selection), &json!(level)).is_ok()
                    && !levels.iter().any(|v| v["effort"] == level)
                {
                    levels.push(option(session, o, Some(level), mentioned));
                }
            }
        }
    }
    let mut label = format!("{name} · {} · {}", o.harness, o.account);
    if let Some(provider) = &o.provider {
        if options.iter().any(|v| {
            v.harness == o.harness
                && v.account == o.account
                && v.provider != o.provider
                && v.selection == o.selection
        }) {
            label.push_str(&format!(" · {provider}"));
        }
    }
    if let Some(eff) = requested {
        label.push_str(&format!(" · {eff}"));
    }
    let row = if levels.len() > 1 {
        label.push_str(" · Effort › 强度");
        json!({"selection":name,"account":o.account,"provider":o.provider,"harness":o.harness,"effort_options":levels,"mentioned":mentioned})
    } else {
        option(session, o, requested, mentioned)
    };
    (label, row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(options: &[DiscoveredOption]) -> Value {
        let call = Call {
            db: &Connection::open_in_memory().unwrap(),
            turn: &json!({"session":"fixture","request_id":"pick","dispatch_protocol":2}),
            tool: "chat_staffing",
            args: &Value::Null,
            id: "pick".into(),
        };
        let Preview::Clarify(q) = clarify_model_choices(&call, options, None, None, false).unwrap()
        else {
            panic!("missing model list");
        };
        q
    }

    fn model(selection: &str) -> DiscoveredOption {
        DiscoveredOption {
            candidate_ref: String::new(),
            harness: "agy".into(),
            account: "one".into(),
            source_ref: json!({"source_id":"fixture","revision":1,"kind":"agy-gemini"}),
            provider: Some("gemini".into()),
            id: None,
            display_name: None,
            selection: selection.into(),
            current: false,
            cap: Value::Null,
        }
    }

    #[test]
    fn staffing_picker_deduplicates_only_within_provider_and_account() {
        let a = model("gemini-4-neon");
        let b = DiscoveredOption {
            account: "two".into(),
            ..a.clone()
        };
        let c = DiscoveredOption {
            provider: Some("other".into()),
            ..a.clone()
        };
        let options = [a.clone(), a, b, c];
        let q = choices(&options);
        let rows = q["choice_options"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_ne!(q["choices"][0], q["choices"][2]);
        assert!(matches_login(&options[3], &rows[2]));
        assert!(!matches_login(&options[0], &rows[2]));
        assert!(!matches_login(&options[0], &rows[1]));
        assert!(rows
            .iter()
            .all(|o| o["candidate_ref"].is_string() && o.get("effort_options").is_none()));
    }

    #[test]
    fn staffing_picker_gemini_variants_require_effort_login() {
        for kind in ["agy-gemini", "agy-oauth"] {
            let variants=["high","low","low"].map(|level|{
                let mut o=model(&format!("gemini-4-neon-{level}"));
                o.source_ref["kind"]=json!(kind);
                o.cap=json!({"kind":"variant","base":"gemini-4-neon","level":level,"levels":["low","high"]});
                o
            });
            let q = choices(&variants);
            assert_eq!(q["choices"].as_array().unwrap().len(), 1);
            let levels = q["choice_options"][0]["effort_options"].as_array().unwrap();
            assert_eq!(levels.len(), 2);
            let source = serde_json::from_value(variants[0].source_ref.clone()).unwrap();
            let enabled = crate::orchestrator::agy::snapshot_enabled(Some(&source));
            for (child, level) in levels.iter().zip(["low", "high"]) {
                assert_eq!(child["selection"], format!("gemini-4-neon-{level}"));
                assert_eq!(child["native_level"], level);
                assert_eq!(child["effort"], json!(enabled.then_some(level)));
            }
        }
    }
}
