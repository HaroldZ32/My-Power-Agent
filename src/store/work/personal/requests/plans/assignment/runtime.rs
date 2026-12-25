//! Use the normal runtime preview and the same after-Run queue as Settings.
//! Never edit a shared profile to implement a change to a single appointment.
use super::*;

fn installed(env: &Value) -> Vec<&str> {
    entries(&env["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect()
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

fn profile(
    a: &Value,
    catalog: &Value,
    env: &Value,
) -> Result<std::result::Result<Option<Value>, Preview>> {
    let harness = a.get("harness").map(|_| models::harness(a)).transpose()?;
    let requested = a.get("profile").map(|_| field(a, "profile")).transpose()?;
    if requested.is_none() && harness.is_none() {
        if ["effort", "model", "new_profile"]
            .iter()
            .all(|k| a.get(k).is_none())
        {
            return invalid("runtime_change_required");
        }
        return Ok(Ok(None));
    }
    let candidates = entries(&catalog["profiles"])
        .iter()
        .filter(|v| {
            v["disabled"] != true
                && harness.as_ref().is_none_or(|h| v["harness"] == *h)
                && requested.is_none_or(|value| v["name"] == value || v["profile_id"] == value)
                && staffing::alias(env, v).is_some()
        })
        .collect::<Vec<_>>();
    let list = if requested.is_none() && candidates.len() > 1 && a.get("model").is_some() {
        candidates
            .iter()
            .copied()
            .filter(|v| v["model"] == a["model"])
            .collect()
    } else {
        candidates.clone()
    };
    match list.as_slice() {
        [v] => Ok(Ok(Some((*v).clone()))),
        _ if candidates.is_empty() => Ok(Err(Preview::Unavailable("profile_not_found"))),
        _ => Ok(Err(clarify(
            "Which account and profile? · 请选择账号和模型实例",
            candidates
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
        )?)),
    }
}

fn create(call: &Call<'_>, base: &Value, version: &Value) -> Result<Value> {
    let a = call.args;
    let mut profile = base.clone();
    if let Some(value) = a.get("model") {
        profile["model"] = value.clone()
    }
    if let Some(level) = a.get("effort") {
        profile["effort"] = level.clone()
    }
    if profile["profile_id"].is_string() && a.get("new_profile").is_none() && base == &profile {
        return Ok(Value::Null);
    }
    let key = sha256_hex(
        &json!([
            call.key(),
            call.args,
            profile["harness"],
            profile["model"],
            profile["source_ref"],
            profile["effort"]
        ])
        .to_string(),
    );
    let slug = format!("chat-{}", &key[..16]);
    let name = a
        .get("new_profile")
        .map(|_| field(a, "new_profile"))
        .transpose()?
        .unwrap_or(&slug);
    Ok(
        json!({"action":"create","version":version,"name":name,"profile_id":slug,
        "request_id":format!("{slug}-save"),"harness":profile["harness"],"model":profile["model"],
        "source_ref":profile["source_ref"],"effort":profile["effort"]}),
    )
}

pub(super) fn preview(
    call: &Call<'_>,
    env: &Value,
    p: &ProjectRecord,
    b: &mut Board,
    people: &[Value],
    target: Value,
) -> Result<Preview> {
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
            "model",
            "effort",
        ],
    )?;
    let proj_uid = field(&target, "instance")?;
    let (selected, ref_diffs) = match choose(call, a, people, (&p.name, proj_uid))? {
        Ok(pair) => pair,
        Err(q) => return Ok(q),
    };
    let db = call.db;
    let catalog = models::list(db, models::version(db)?)?;
    let template = match profile(a, &catalog, env)? {
        Ok(v) => v,
        Err(q) => return Ok(q),
    };
    let mut create_list: Vec<Value> = Vec::new();
    let mut changes = Vec::new();
    for person in &selected {
        let id = field(person, "id")?;
        let current = json!(b.pending_runtimes.get(id).unwrap_or(&b.seats[id]));
        let base = template.as_ref().unwrap_or(&current);
        if staffing::alias(env, base).is_none() {
            return Ok(Preview::Unavailable("account_unavailable"));
        }
        let mut entry = create(call, base, &catalog["version"])?;
        let mut binding = if entry.is_null() {
            staffing::binding(base)
        } else {
            let saved = create_list
                .iter()
                .find(|v| v["profile_id"] == entry["profile_id"]);
            if saved.is_none() {
                if !create_list.is_empty() && a.get("new_profile").is_some() {
                    return Ok(Preview::Unavailable("multiple_profile_settings"));
                }
                entry["version"] = json!(
                    catalog["version"].as_i64().unwrap_or_default() + create_list.len() as i64
                );
                create_list.push(entry.clone());
            }
            json!({"profile_id":entry["profile_id"],"revision":1})
        };
        binding["agent"] = json!(id);
        changes.push(binding)
    }
    let mut input = json!({"action":"runtime.preview","expected_instance":target["instance"],"version":b.version,"changes":changes});
    let result = dry_run(db, || {
        for entry in &create_list {
            models::write_model(db, entry)?;
        }
        b.runtime_batch(db, p, &input, false, Some(&installed(env)))
    })?;
    let mut seats = Vec::new();
    for (person, change) in selected.iter().zip(entries(&result["effects"])) {
        let mut item = change.clone();
        item["pending_account"] = json!(staffing::alias(env, &change["pending"]));
        item["account"] = json!(staffing::alias(env, &change["new"]));
        item["old_account"] = json!(staffing::alias(env, &change["old"]));
        item["person"] = person.clone();
        seats.push(item)
    }
    input["action"] = json!("runtime.batch");
    input["preview"] = result["preview"].clone();
    let mut plan_obj = json!({"kind":"assignment","action":"runtime","target":target,"create":create_list,
        "seats":seats,"input":input});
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
