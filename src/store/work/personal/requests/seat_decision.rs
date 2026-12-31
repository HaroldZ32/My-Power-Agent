//! Bind each visible choice to its own page, seat and draft revision. Never
//! resolve a selection through its label or accept a client-supplied offset.
use super::*;
use crate::secretary::staffing_protocol::FORMAT;

pub(super) fn formatted(card: &Value) -> bool {
    card["format"] == FORMAT
}

fn has_list(card: &Value) -> bool {
    card["office_options"].is_array() || card["choice_options"].is_array()
}

fn version(card: &Value, session: &str, id: &str, revision: i64) -> String {
    // Every page gets a fresh, random card id, even on a backward flip.
    sha256_hex(
        &json!([
            FORMAT,
            session,
            id,
            revision,
            card["root_question_id"],
            card["operation_id"],
            card["draft_ref"],
            card["draft_revision"],
            card["seat_ref"],
            card["field"],
            card["paged_offset"],
            card["office_options"],
            card["choice_options"],
            card["paged_nav"],
            card["choices"]
        ])
        .to_string(),
    )
}

pub(super) fn stamp(card: &mut Value, session: &str, id: &str, revision: i64) -> Result<()> {
    if formatted(card) && has_list(card) {
        field(card, "seat_ref")?;
        field(card, "field")?;
        card["list_version"] = json!(version(card, session, id, revision));
    }
    Ok(())
}

fn mask_effect(effect: &mut Value) {
    if let Some(people) = effect.get_mut("people").and_then(Value::as_array_mut) {
        for person in people {
            for scope in ["runtime", "chat"] {
                if let Some(binding) = person.get_mut(scope).and_then(Value::as_object_mut) {
                    binding.remove("source");
                    binding.remove("source_ref");
                }
            }
        }
    }
    if let Some(specs) = effect
        .get_mut("create_profiles")
        .and_then(Value::as_array_mut)
    {
        for spec in specs {
            if let Some(raw) = spec.as_object_mut() {
                raw.remove("spec");
                raw.remove("source_ref");
            }
        }
    }
}

pub(super) fn visible(card: &mut Value) {
    if let Some(obj) = card.as_object_mut() {
        for key in [
            "paged_all_choices",
            "office_options",
            "paged_all_objects",
            "paged_all_choice_options",
        ] {
            obj.remove(key);
        }
        for person in obj
            .get_mut("staffing_people")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(row) = person.as_object_mut() {
                row.retain(|key, _| {
                    matches!(key.as_str(), "name" | "role" | "position" | "create")
                });
            }
        }
        if obj.get("format").is_some_and(|f| f == FORMAT) {
            obj.remove("paged_nav");
            obj.remove("choice_options");
            for key in ["effect", "previous_effect"] {
                if let Some(effect) = obj.get_mut(key) {
                    mask_effect(effect);
                }
            }
        }
    }
}

pub(super) fn check(card: &Value, req: &Value) -> Result<()> {
    if !matches!(
        req["decision"].as_str(),
        Some("approve" | "edit" | "answer")
    ) || (!formatted(card) && !card["draft_ref"].is_string())
    {
        return Ok(());
    }
    if !formatted(card) || req["presented_format"] != FORMAT {
        return conflict("upgrade_client_to_review_plan");
    }
    if card["tool"] != "chat_staffing"
        || card["dispatch_protocol"] != 2
        || card["reviewed_operation"] != true
        || !card["draft_ref"].is_string()
        || !card["draft_revision"].is_i64()
    {
        return conflict("staffing_seats_unavailable");
    }
    if req["decision"] != "answer" {
        if card["kind"] != "plan"
            || !req["review_id"].is_string()
            || req["review_id"] != card["review_id"]
        {
            return conflict("stale_review");
        }
        if card["manager_proposal"] == true {
            check_proposal(card, req)?;
        }
        return Ok(());
    }
    if card["kind"] != "question"
        || !card["seat_ref"].is_string()
        || !card["field"].is_string()
        || req["seat_ref"] != card["seat_ref"]
        || req["field"] != card["field"]
    {
        return conflict("choice_conflict");
    }
    if has_list(card) {
        if req.get("text").is_some() || !req["choices"].as_array().is_some_and(|c| c.len() == 1) {
            return invalid("invalid_choice");
        }
        let n = integer(
            Some(&req["choices"][0]),
            1,
            card["choices"].as_array().map_or(0, Vec::len) as i64,
            "invalid_choice",
        )? as usize;
        if req["list_version"] != card["list_version"]
            || card["list_version"]
                != version(
                    card,
                    field(card, "session")?,
                    field(card, "id")?,
                    card["revision"].as_i64().unwrap_or(0),
                )
        {
            return conflict("choice_conflict");
        }
        if !card["paged_nav"][n - 1].is_number() {
            selected(card, req)?;
        }
    } else if req.get("choices").is_some()
        || req.get("list_version").is_some()
        || !req["text"].is_string()
    {
        return invalid("invalid_choice");
    }
    Ok(())
}

pub(super) fn selected<'a>(card: &'a Value, req: &Value) -> Result<&'a Value> {
    let index = req["choices"][0]
        .as_u64()
        .and_then(|v| v.checked_sub(1))
        .ok_or_else(|| Error::Request("invalid_choice".into()))?;
    let value = if card["office_options"].is_array() {
        let offset = card["paged_offset"].as_u64().unwrap_or_default();
        card["office_options"].get(offset.saturating_add(index) as usize)
    } else {
        card["choice_options"].get(index as usize)
    };
    value
        .filter(|v| v.is_object())
        .ok_or_else(|| Error::Conflict("choice_conflict".into()))
}

// Only the formatted card accepts the extra rendering and page evidence.
pub(super) fn fields(card: &Value, req: &Value, allowed: &[&str]) -> Result<()> {
    if !formatted(card) {
        return models::check_fields(req, allowed);
    }
    let mut fields = allowed.to_vec();
    if card["manager_proposal"] == true
        && matches!(req["decision"].as_str(), Some("approve" | "edit"))
    {
        fields.retain(|k| matches!(*k, "action" | "id" | "revision" | "decision"));
        if req["decision"] == "approve" && card["effect"]["proposal"].get("execution").is_some() {
            fields.push("execution");
        }
        fields.extend([
            "assignment_ref",
            "assignment_revision",
            "draft_ref",
            "draft_revision",
            "proposal_revision",
            if req["decision"] == "approve" {
                "approved_seats"
            } else {
                "seat_choice"
            },
        ]);
    }
    match req["decision"].as_str() {
        Some("approve" | "edit") => fields.push("presented_format"),
        Some("answer") => fields.extend(["presented_format", "seat_ref", "field", "list_version"]),
        _ => {}
    }
    models::check_fields(req, &fields)
}

// The rendered roster is a single staffing decision. Every seat must be
// explicitly included, in the exact version shown. A changed headcount,
// role or scope is a revised assignment for the manager.
pub(in crate::store::work::personal) fn check_proposal(card: &Value, req: &Value) -> Result<()> {
    let e = &card["effect"];
    for k in [
        "draft_ref",
        "draft_revision",
        "assignment_ref",
        "assignment_revision",
    ] {
        if !card[k].is_null() && req[k] == card[k] {
            continue;
        }
        return conflict("stale_manager_proposal");
    }
    if req["proposal_revision"] != e["proposal"]["proposal_revision"]
        || !req["proposal_revision"].is_i64()
    {
        return conflict("stale_manager_proposal");
    }
    match req["decision"].as_str() {
        Some("approve") => {
            let seats = e["people"]
                .as_array()
                .ok_or_else(|| Error::Conflict("review_each_seat".into()))?
                .iter()
                .map(|p| field(p, "seat_ref"))
                .collect::<Result<Vec<_>>>()?;
            if seats.is_empty() || req["approved_seats"] != json!(seats) {
                return conflict("review_each_seat");
            }
            if e["proposal"].get("execution").is_some() {
                let expected = serde_json::from_value(req["execution"]["choice"].clone())
                    .ok()
                    .and_then(|choice| {
                        crate::secretary::staffing_protocol::appointment_decision(card, choice)
                    });
                if expected.is_none() || expected.as_ref() != req.get("execution") {
                    return conflict("review_appointment_execution");
                }
            } else if req.get("execution").is_some() {
                return conflict("stale_manager_proposal");
            }
        }
        Some("edit") if req["seat_choice"].is_object() => (),
        _ => return conflict("revise_assignment_required"),
    }
    Ok(())
}
