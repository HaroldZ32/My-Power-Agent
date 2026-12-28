//! A receipt establishes progress in this turn. It never grants permission
//! for a later step, even if the same model proposes both steps.
use super::*;
use crate::store::work::personal::intent;

pub(super) fn action(effect: &Value) -> &str {
    effect["action"]
        .as_str()
        .or_else(|| effect["mode"].as_str())
        .or_else(|| effect["kind"].as_str())
        .unwrap_or_default()
}

// Transfer candidates have durable identities. Fresh hire references are
// random per preview and cannot distinguish a retry from a second hire.
fn transferred(effect: &Value) -> Option<BTreeSet<&str>> {
    let people = entries(&effect["people"]);
    if people.is_empty() || people.iter().any(|p| p["create"] == true) {
        return None;
    }
    people.iter().map(|p| p["identity"].as_str()).collect()
}

fn repeated(old: &Value, input: &Value, next: &Value, args: &Value) -> bool {
    // One tool input can lead to distinct reviews, e.g. consulting a manager
    // and subsequently creating the goal. Compare the resolved effects first.
    if old["kind"] != next["kind"] || action(old) != action(next) {
        return false;
    }
    if old["target"]["instance"] != next["target"]["instance"] {
        return false;
    }
    // References and inherited appointment fields can resolve differently
    // later in a turn, even if the model submits identical arguments.
    let same_person = old["person"]["identity"].is_string()
        && old["person"]["identity"] == next["person"]["identity"];
    match (next["kind"].as_str(), action(next)) {
        (Some("assignment"), "appoint") => {
            same_person && old["policy"].is_object() && old["policy"] == next["policy"]
        }
        (Some("assignment"), "leader") | (Some("person"), "leave") => same_person,
        (Some("assignment"), "dismiss") => {
            old["current"]["identity"].is_string()
                && old["current"]["identity"] == next["current"]["identity"]
        }
        (Some("goal"), "create" | "consult_manager") => {
            // A pre-upgrade record with no authenticated source cannot
            // authorize a second creation under the same turn.
            old["dispatch_item"].is_null()
                || (old["dispatch_item"]["source"] == next["dispatch_item"]["source"]
                    && old["dispatch_item"]["slot"] == next["dispatch_item"]["slot"])
        }
        (Some("staffing"), "transfer" | "fill") => match (transferred(old), transferred(next)) {
            (Some(before), Some(after)) => before == after,
            _ => input == args,
        },
        _ => input == args,
    }
}

// A limit on the requested outcome does not imply a limit of one review.
// Use the last approved scope and resolved objects, never a proposed count
// or a freshly generated hire identity as proof that more work remains.
fn within_scope(turn: &Value, old: &Value, next: &Value, args: &Value) -> bool {
    let target = &next["target"];
    let same_project = old["target"]["instance"] == target["instance"];
    if old["kind"] == "staffing" && next["kind"] == "staffing" {
        let remainder = &old["batch_split"]["remaining_plan"];
        let total = next["batch_split"]["requested_total"]
            .as_u64()
            .unwrap_or_else(|| entries(&next["people"]).len() as u64);
        return same_project
            && remainder.is_object()
            && remainder["mode"] == args["mode"]
            && remainder["count"].as_u64() == Some(total)
            && remainder.as_object().is_some_and(|plan| {
                plan.iter().all(|(k, v)| {
                    matches!(k.as_str(), "count" | "project")
                        || args[k] == *v
                        || (args.get(k).is_none()
                            && (v.is_null() || v.as_array().is_some_and(Vec::is_empty)))
                })
            });
    }
    if !target["instance"].is_string() {
        return false;
    }
    let person = &next["person"]["identity"];
    if !person.is_string() {
        return false;
    }
    if old["kind"] == "staffing" && next["kind"] == "assignment" && action(next) == "leader" {
        return same_project
            && intent::requests_leadership(turn)
            && entries(&old["people"]).iter().any(|p| {
                if p["create"] == true {
                    p["reference"] == *person
                } else {
                    p["identity"] == *person
                }
            });
    }
    // One requested role change can span multiple named project instances.
    !same_project
        && old["kind"] == next["kind"]
        && action(old) == action(next)
        && matches!(action(next), "leader" | "leave")
        && old["person"]["identity"] == *person
        && [&old["target"], target].iter().all(|t| {
            t["project"]
                .as_str()
                .is_some_and(|name| intent::names_project(turn, name))
        })
}

pub(super) fn check(call: &Call<'_>, proposal: &Preview) -> Result<Option<Value>> {
    // Guard questions and unavailable proposals too: both can create matters
    // before a final effect exists. A raw input is never a completed effect.
    let resolved = match proposal {
        Preview::BlockedByIntent(_) => return Ok(None),
        Preview::Plan(effect) => Some(effect),
        _ => None,
    };
    // The latest continuation can be a scoped read or clarification. Consult
    // the indexed, bounded turn ledger, not conversation history or model text.
    let mut stmt = call.db.prepare(
        "SELECT r.body->'effect',r.body->'input',r.receipt->>'confirmed',c.tool
         FROM chat_calls c JOIN chat_requests r ON r.id=c.result->>'request'
         WHERE c.turn=? AND c.session=? AND r.identity=? AND r.turn=c.turn AND r.session=c.session
         AND r.call_id=c.id AND r.kind='plan' AND r.state='done' ORDER BY c.seq",
    )?;
    let mut rows = stmt.query(params![
        call.key(),
        call.session(),
        field(&call.turn["to"], "identity")?
    ])?;
    let mut personnel = None;
    while let Some(row) = rows.next()? {
        let old = stored_json(row.get(0)?)?;
        let input = stored_json(row.get(1)?)?;
        let duplicate = match resolved {
            Some(effect) => repeated(&old, &input, effect, call.args),
            // A now-ambiguous name needs resolution before comparing identities.
            None if matches!(proposal, Preview::Clarify(_)) && old["kind"] == "assignment" => false,
            None => {
                !matches!(action(&old), "consult_manager" | "confirm_secretary")
                    && row.get::<_, String>(3)? == call.tool
                    && input == *call.args
            }
        };
        let independent = resolved.is_some_and(|next| {
            old["dispatch_item"]["source"].is_string()
                && old["dispatch_item"]["source"] == next["dispatch_item"]["source"]
                && old["dispatch_item"]["slot"] != next["dispatch_item"]["slot"]
        });
        let reason = if !independent && row.get::<_, Option<bool>>(2)? != Some(true) {
            Some("previous_outcome_unconfirmed")
        } else if duplicate {
            Some("already_completed")
        } else {
            None
        };
        if let Some(reason) = reason {
            return call
                .record(
                    &json!({"kind":"plan_guard"}),
                    json!({
                        "state":"unavailable","reason":reason,"completed_action":action(&old)
                    }),
                )
                .map(Some);
        }
        if matches!(
            (old["kind"].as_str(), action(&old)),
            (Some("assignment"), "leader" | "appoint" | "dismiss")
                | (Some("person"), "leave")
                | (Some("staffing"), "hire" | "fill" | "transfer" | "mixed")
        ) {
            personnel = Some(old);
        }
    }
    if personnel.is_some_and(|old| {
        intent::explicitly_limited_scope(call.turn)
            && !resolved.is_some_and(|next| within_scope(call.turn, &old, next, call.args))
    }) {
        return record_intent_block(
            call,
            effective_plan_topic(call),
            intent::TurnDisposition::AmbiguousConsultation,
        )
        .map(Some);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_hire_and_project_staffing_are_distinct_steps() {
        let hire = json!({"kind":"staffing","mode":"hire","create":1});
        let mut project = hire.clone();
        project["target"] = json!({"instance":"project-a"});
        let input = json!({"mode":"hire","count":1});
        assert!(!repeated(&hire, &input, &project, &input));
        assert!(repeated(&project, &input, &project, &input));
    }

    #[test]
    fn appointment_compares_resolved_identity_and_full_policy_before_raw_input() {
        let input = json!({"action":"appoint","person":"Sam"});
        let old = json!({"kind":"assignment","action":"appoint","person":{"identity":"sam-1"},
            "policy":{"projects":{"a":"a-1"},"expires_ms":4102444800000_i64,"level":1,"watch":false}});
        let mut alias = old.clone();
        alias["before"] = json!({"epoch":3});
        assert!(repeated(
            &old,
            &input,
            &alias,
            &json!({"action":"appoint","person":"sam-1","level":1})
        ));
        for (field, value) in [
            ("projects", json!({"a":"a-1","b":"b-1"})),
            ("projects", json!({"a":"a-2"})),
            ("expires_ms", json!(4102531200000_i64)),
            ("level", json!(2)),
            ("watch", json!(true)),
            ("contact", json!(true)),
            ("meeting_technical", json!(true)),
        ] {
            let mut amended = old.clone();
            amended["policy"][field] = value;
            assert!(!repeated(&old, &input, &amended, &input), "{field}");
        }
        for action in ["appoint", "leader", "leave"] {
            let mut first = old.clone();
            first["kind"] = json!(if action == "leave" {
                "person"
            } else {
                "assignment"
            });
            first["action"] = json!(action);
            let mut second = first.clone();
            second["person"]["identity"] = json!("sam-2");
            assert!(!repeated(&first, &input, &second, &input), "{action}");
        }
    }

    #[test]
    fn transfer_uses_resolved_recipients_while_hire_retries_ignore_fresh_references() {
        let input = json!({"mode":"transfer","project":"a","count":1});
        let mut old = json!({"kind":"staffing","mode":"transfer","people":[{"identity":"sam-1"}]});
        let mut next = old.clone();
        assert!(repeated(
            &old,
            &input,
            &next,
            &json!({"mode":"transfer","people":["Sam"]})
        ));
        next["people"][0]["identity"] = json!("sam-2");
        assert!(!repeated(&old, &input, &next, &input));
        old["mode"] = json!("hire");
        next["mode"] = json!("hire");
        old["people"] = json!([{"create":true,"reference":"new-1"}]);
        next["people"] = json!([{"create":true,"reference":"new-2"}]);
        let hire = json!({"mode":"hire","count":1});
        assert!(repeated(&old, &hire, &next, &hire));
    }

    #[test]
    fn limited_scope_requires_a_matching_receipt_and_target() {
        let turn = json!({"prompt":"只把 a 和 b 的负责人换成新来的同事。"});
        let hire = json!({"kind":"staffing","mode":"hire","target":{"instance":"p1","project":"a"},
            "people":[{"create":true,"reference":"alice"}]});
        let lead = json!({"kind":"assignment","action":"leader","target":{"instance":"p1","project":"a"},
            "person":{"identity":"alice"}});
        let mut other = lead.clone();
        other["target"] = json!({"instance":"p2","project":"b"});
        assert!(within_scope(&turn, &hire, &lead, &Value::Null));
        assert!(!within_scope(
            &json!({"prompt":"只招一位新员工"}),
            &hire,
            &lead,
            &Value::Null
        ));
        assert!(within_scope(&turn, &lead, &other, &Value::Null));
        other["target"]["project"] = json!("c");
        assert!(!within_scope(&turn, &lead, &other, &Value::Null));
        other["target"] = lead["target"].clone();
        other["person"]["identity"] = json!("bob");
        assert!(!within_scope(&turn, &hire, &other, &Value::Null));
    }

    #[test]
    fn distinguish_consultation_from_goal_and_handover_from_appointment() {
        let input = json!({"action":"create","project":"a","outcome":"diagnose login"});
        let consult = json!({"kind":"goal","action":"consult_manager"});
        let create = json!({"kind":"goal","action":"create"});
        assert!(!repeated(&consult, &input, &create, &input));
        let direct = json!({"kind":"goal","action":"confirm_secretary"});
        assert!(!repeated(&direct, &input, &create, &input));
        assert!(repeated(&create, &input, &create, &input));
        let leader = json!({"kind":"assignment","action":"leader","target":{"instance":"a"},"person":{"identity":"alice"}});
        let mut next = leader.clone();
        next["action"] = json!("appoint");
        assert!(!repeated(&leader, &input, &next, &input));
        next["action"] = json!("leader");
        let alias = json!({"person":"another name"});
        assert!(repeated(&leader, &input, &next, &alias));
        next["target"]["instance"] = json!("b");
        assert!(!repeated(&leader, &input, &next, &alias));
        assert_eq!(
            action(&json!({"kind":"staffing","mode":"transfer"})),
            "transfer"
        );
    }
}
