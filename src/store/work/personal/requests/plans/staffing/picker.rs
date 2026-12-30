//! Group only within one discovery result. A model row with children is
//! navigation, never a selectable candidate or an inferred native model ID.
use super::*;

fn option(session: &str, o: &DiscoveredOption, effort: Option<&str>, mentioned: bool) -> Value {
    json!({
        "candidate_ref": candidate_ref(session,&o.harness,&o.source_ref,&o.selection,effort),
        "harness":o.harness,"account":o.account,"selection":o.selection,
        "display_name":o.display_name,"effort":effort,"mentioned":mentioned,
    })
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
            let mut group = options
                .iter()
                .filter(|other| {
                    other.harness == o.harness
                        && other.provider == o.provider
                        && other.source_ref == o.source_ref
                        && other.account == o.account
                        && family(other).0 == base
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
                for v in group {
                    let level = family(v).1;
                    let explicit = level.filter(|l| {
                        check_effort("agy", Some(l), &v.cap) == EffortCheck::Compatible
                            && models::effort("agy", Some(&v.selection), &json!(l)).is_ok()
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
    if let Some(eff) = requested {
        label.push_str(&format!(" · {eff}"));
    }
    let row = if levels.len() > 1 {
        label.push_str(" · Effort › 强度");
        json!({"selection":name,"account":o.account,"harness":o.harness,"effort_options":levels,"mentioned":mentioned})
    } else {
        option(session, o, requested, mentioned)
    };
    (label, row)
}
