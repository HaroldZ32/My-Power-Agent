//! A continuation points at an already imported instance. The original
//! scope is a ceiling. Its directory and intake transcript never leave here.
use super::*;

pub(super) fn read(
    tx: &Connection,
    input: &Value,
    p: &ProjectRecord,
    uid: &str,
    service: &Service,
) -> Result<Option<Value>> {
    if input.get("draft_id").is_none() && input.get("revision").is_none() {
        return Ok(None);
    }
    let d = drafts::load(tx, field(input, "draft_id")?)?;
    if d["revision"] != input["revision"] {
        return conflict("stale_draft_revision");
    }
    if d["status"] != "imported"
        || d["project"] != p.name
        || d["instance"] != uid
        || d["steps"][0]["snapshot_id"] != json!(p.snapshot_id)
    {
        return conflict("stale_intake_project");
    }
    if d["policy_version"] != service.version {
        return conflict("stale_secretary_policy");
    }
    Ok(Some(d))
}

pub(super) fn bind(d: &Value, plan: &Value, effect: &mut Value) -> Result<()> {
    effect["draft_id"] = d["draft_id"].clone();
    effect["draft_revision"] = json!(d["revision"].as_i64().unwrap_or_default() + 1);
    effect["expected_version"] = d["expected_version"].clone();
    if plan["kind"] == "goal" {
        let allowed: Vec<String> = decode(d["write_paths"].to_string())?;
        for path in rows(&effect["create"]["write_paths"]) {
            if !path
                .as_str()
                .is_some_and(|name| crate::snapshot::includes(&allowed, name))
            {
                return conflict("intake_scope_exceeded");
            }
        }
        effect["original_goal"] = d["goal"].clone();
        effect["original_acceptance"] = d["acceptance"].clone();
    }
    Ok(())
}

pub(super) fn current(tx: &Connection, v: &Value) -> Result<bool> {
    let Some(id) = v["draft_id"].as_str() else {
        return Ok(true);
    };
    let d = drafts::load(tx, id)?;
    Ok(d["status"] == "imported"
        && d["revision"] == v["draft_revision"]
        && d["instance"] == v["instance"])
}

pub(super) fn advance(tx: &Transaction<'_>, input: &Value, v: &Value) -> Result<()> {
    let Some(id) = v["draft_id"].as_str() else {
        return Ok(());
    };
    let mut d = drafts::load(tx, id)?;
    drafts::bump(&mut d, input)?;
    if d["revision"] != v["draft_revision"]
        || d["status"] != "imported"
        || d["instance"] != v["instance"]
    {
        return conflict("stale_draft_revision");
    }
    d["expected_version"] = v["version"].clone();
    let mut step = json!({"action":v["kind"],"request_id":v["request_id"],"revision":d["revision"],"instance":v["instance"]});
    match field(v, "kind")? {
        "team" | "goal" => {
            d["members"]=Value::Array(rows(&v["team"]).iter().map(|p|json!({
                "id":p["id"],"name":p["name"],"identity":p["identity"],"role":p["role"],"runtime":p["runtime"]
            })).collect());
            if v["kind"] == "goal" {
                step["order"] = v["id"].clone();
                step["state"] = v["state"].clone();
                d["order"] = v["id"].clone();
                d["goal"] = v["create"]["outcome"].clone();
                d["acceptance"] = v["create"]["acceptance"].clone();
                d["status"] = json!("ordered");
                d["next"] = json!("done");
            } else {
                step["added"] = v["added"].clone();
                step["leader"] = v["leader"].clone();
                d["next"] = if v["ready"] == true {
                    json!("goal")
                } else {
                    json!("team")
                };
            }
        }
        "manager_scope" | "advice" => {
            step["agent"] = v["agent"].clone();
            step["epoch"] = v["epoch"].clone();
        }
        "people" => {
            step["people"] = v["people"].clone();
            d["next"] = json!("team");
        }
        "person" => {
            for key in ["agent", "identity", "name"] {
                step[key] = v[key].clone();
            }
            d["next"] = json!("team");
        }
        _ => return invalid("unknown_staffing_plan"),
    }
    d["steps"]
        .as_array_mut()
        .ok_or_else(|| Error::Request("invalid_draft_steps".into()))?
        .push(step);
    drafts::save(tx, &d)
}
