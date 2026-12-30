//! Store the typed selector beside the human-readable label. Never recover an
//! identifier from the label or from the assistant's final answer.
use super::*;

pub(super) fn pick(question: &str, labels: Vec<String>, options: Vec<Value>) -> Result<Preview> {
    if labels.len() != options.len() {
        return invalid("invalid_question_choices");
    }
    let mut q = super::super::build_paged_question(question, labels, None, 0, false)?;
    q["office_options"] = Value::Array(options);
    Ok(Preview::Clarify(q))
}

pub(super) fn project(refs: &[Value]) -> Result<Preview> {
    let labels = refs
        .iter()
        .map(|r| field(r, "project").map(str::to_owned))
        .collect::<Result<_>>()?;
    let options = refs
        .iter()
        .map(|r| json!({"field":"project","value":r["project"],"instance":r["instance"]}))
        .collect();
    pick("Which project? · 请选择项目", labels, options)
}

pub(super) fn person(selector: &str, row: &Value) -> Value {
    json!({"field":"person","selector":selector,"value":row["id"],
        "identity":row["identity"],"appointment":row["appointment"]})
}

pub(super) fn profile(row: &Value) -> Value {
    json!({"field":"profile","value":row["profile_id"],"revision":row["revision"]})
}

pub(super) fn staffing_profile(row: &Value) -> Value {
    let mut option = profile(row);
    option["staffing_binding"] = json!(true);
    option
}

pub(super) fn staffing_pin(
    db: &Connection,
    turn: &Value,
    prior: &Value,
    id: &str,
) -> Result<Option<Value>> {
    let Some(operation) = turn["review_operation"]
        .as_str()
        .or_else(|| prior["operation_id"].as_str())
    else {
        return Ok(None);
    };
    let mut stmt = db.prepare(&format!("{REQUEST} WHERE turn=? AND body->>'operation_id'=? AND kind='question' AND state='answered' AND body->>'office_options' IS NOT NULL ORDER BY seq DESC"))?;
    for row in stmt.query_map(params![items::parent(turn)?, operation], read)? {
        let q = row?;
        if let Some(option) = selected(&q, &q["decision"])? {
            if option["staffing_binding"] == true && option["value"] == id {
                return Ok(Some(json!({"profile_id":id,"revision":option["revision"]})));
            }
        }
    }
    Ok(None)
}

pub(super) fn account(row: &Value) -> Value {
    json!({"field":"account","value":account_ref(row)})
}

// Do not expose private source IDs, login paths or credentials to a host.
pub(super) fn account_ref(row: &Value) -> String {
    format!(
        "account-{}",
        sha256_hex(&json!([row["harness"], row["source_ref"]]).to_string())
    )
}

pub(super) fn account_matches(row: &Value, value: &str) -> bool {
    if value.starts_with("account-") && value.len() == 72 {
        account_ref(row) == value
    } else {
        row["alias"]
            .as_str()
            .is_some_and(|a| people::fold(a) == people::fold(value))
    }
}

pub(super) fn group(selector: &str, row: &Value) -> Value {
    json!({"field":"group","selector":selector,"value":row["group_id"]})
}

// The option index is local to the exact leaf on which the user acted.
// Navigation rows never have an option. Earlier answers cannot be reused
// against a new page or a different operation.
pub(in crate::store::work::personal::requests) fn selected<'a>(
    question: &'a Value,
    decision: &Value,
) -> Result<Option<&'a Value>> {
    let Some(options) = question["office_options"].as_array() else {
        return Ok(None);
    };
    let index = decision["choices"]
        .as_array()
        .filter(|a| a.len() == 1)
        .and_then(|a| a[0].as_u64())
        .and_then(|n| n.checked_sub(1))
        .filter(|i| {
            (*i as usize) < entries(&question["choices"]).len()
                && question["paged_nav"][*i as usize].is_null()
        })
        .and_then(|n| n.checked_add(question["paged_offset"].as_u64().unwrap_or(0)))
        .ok_or_else(|| Error::Request("invalid_choice".into()))?;
    Ok(Some(
        options
            .get(index as usize)
            .ok_or_else(|| Error::Request("invalid_choice".into()))?,
    ))
}

// These are typed selector fields, never message, note, or other prose.
// Resolve just the first unresolved occurrence, in native validation order.
// Two identical selectors in an array require two independent decisions.
fn selector_path(input: &Value, key: &str, selector: &str) -> Result<String> {
    let keys: &[&str] = match key {
        "person" => &[
            "person",
            "people",
            "exclude",
            "transfers",
            "recipient",
            "to",
            "participants",
            "members",
            "remove_members",
            "add_members",
            "member",
            "contact",
        ],
        "group" => &["from_group", "group", "collaborators"],
        _ => return invalid("invalid_choice"),
    };
    for k in keys {
        if input[*k].as_str().is_some_and(|s| s.trim() == selector) {
            return Ok(format!("/{k}"));
        }
        for (idx, entry) in entries(&input[*k]).iter().enumerate() {
            let (item, tail) = if *k == "transfers" {
                (&entry["owner"], "/owner")
            } else {
                (entry, "")
            };
            if item.as_str().is_some_and(|s| s.trim() == selector) {
                return Ok(format!("/{k}/{idx}{tail}"));
            }
        }
    }
    conflict("dispatch_item_changed")
}

fn slot(input: &Value, option: &Value) -> Result<String> {
    let key = field(option, "field")?;
    if let Some(selector) = option["selector"].as_str() {
        return selector_path(input, key, selector);
    }
    Ok(match key {
        "profile" if input["action"] == "profile_create" && input["base_profile"].is_string() => {
            "/base_profile".into()
        }
        "profile" if input["profile"].is_null() && input["profile_id"].is_string() => {
            "/profile_id".into()
        }
        _ => format!("/{key}"),
    })
}

// The native tool receives the authoritative value even when the model
// repeats the original ambiguous selector. A different candidate is a
// conflict, and the original question remains usable.
pub(in crate::store::work::personal::requests) fn resolve(
    input: &Value,
    option: &Value,
    args: &mut Value,
) -> Result<()> {
    let path = slot(input, option)?;
    let value = &option["value"];
    let prior = input.pointer(&path);
    let sent = args.pointer(&path);
    let exact_person = option["identity"].is_string()
        && (sent == Some(&option["identity"])
            || sent
                .and_then(Value::as_str)
                .and_then(|s| s.strip_prefix('#'))
                == value.as_str());
    if sent != prior && sent != Some(value) && !exact_person {
        return conflict("dispatch_item_changed");
    }
    let mut expected = input.clone();
    if prior.is_some() {
        *expected.pointer_mut(&path).unwrap() = value.clone();
        *args
            .pointer_mut(&path)
            .ok_or_else(|| Error::Conflict("dispatch_item_changed".into()))? = value.clone();
    } else {
        let key = field(option, "field")?;
        expected[key] = value.clone();
        args[key] = value.clone();
    }
    // A harness row requests its live model list, even when that host also
    // has a saved profile. It never selects a model or grants approval.
    if option["field"] == "harness" && option["choose_model"] == true {
        if args["choose_model"] != input["choose_model"] && args["choose_model"] != true {
            return conflict("dispatch_item_changed");
        }
        expected["choose_model"] = json!(true);
        args["choose_model"] = json!(true);
    }
    if option["field"] == "mode" {
        if input["mode"] != "transfer"
            || (args["people"] != input["people"] && args["people"] != option["people"])
        {
            return conflict("dispatch_item_changed");
        }
        if !entries(&option["people"]).is_empty() {
            expected["people"] = option["people"].clone();
            args["people"] = option["people"].clone();
        }
    }
    if option["replace_login"] == true {
        for key in ["account", "profile"] {
            if option["field"] != key {
                if !args[key].is_null() && args[key] != input[key] {
                    return conflict("dispatch_item_changed");
                }
                args.as_object_mut().unwrap().remove(key);
                expected.as_object_mut().unwrap().remove(key);
            }
        }
    }
    if *args != expected {
        return conflict("dispatch_item_changed");
    }
    Ok(())
}

pub(in crate::store::work::personal::requests) fn check(
    db: &Connection,
    question: &Value,
    option: &Value,
) -> Result<()> {
    if let Some(uid) = question["resource"]["topic_instance"].as_str() {
        lookup::project_ref(db, field(&question["resource"], "topic_project")?, uid)?;
    }
    if option["field"] == "project" {
        lookup::project_ref(db, field(option, "value")?, field(option, "instance")?)?;
    }
    if option["identity"].is_string() {
        let id = field(option, "value")?;
        if address::person(db, id)?.address.identity != option["identity"] {
            return conflict("stale_person_identity");
        }
        if !option["appointment"].is_null() {
            let name = field(&question["resource"], "topic_project")?;
            let p = Store::query_project(db, name)?
                .ok_or_else(|| Error::Conflict("stale_project_instance".into()))?;
            if json!(Board::load(db, &p)?.appointments.get(id)) != option["appointment"] {
                return conflict("appointment_changed");
            }
        }
    }
    if option["staffing_binding"] == true {
        let b = json!({"profile_id":option["value"],"revision":option["revision"]});
        models::Binding::from_request(&b)?.resolve(db)?;
    } else if option["field"] == "profile" {
        let cat = models::list(db, models::version(db)?)?;
        if !entries(&cat["profiles"])
            .iter()
            .any(|p| p["profile_id"] == option["value"] && p["revision"] == option["revision"])
        {
            return conflict("stale_model_choice");
        }
    }
    Ok(())
}
