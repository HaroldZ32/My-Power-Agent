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

fn repeated(old: &Value, input: &Value, next: &Value, args: &Value) -> bool {
    // One tool input can lead to distinct reviews, e.g. consulting a manager
    // and subsequently creating the goal. Compare the resolved effects first.
    if old["kind"] != next["kind"] || action(old) != action(next) {
        return false;
    }
    if old["target"]["instance"] != next["target"]["instance"] {
        return false;
    }
    if input == args {
        return true;
    }
    match (next["kind"].as_str(), action(next)) {
        (Some("assignment"), "leader" | "appoint") | (Some("person"), "leave") => {
            old["person"]["identity"].is_string()
                && old["person"]["identity"] == next["person"]["identity"]
        }
        (Some("goal"), "create" | "consult_manager") => {
            old["order"]["outcome"].is_string()
                && old["order"]["outcome"] == next["order"]["outcome"]
                && old["order"]["scope"] == next["order"]["scope"]
        }
        _ => false,
    }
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
    let mut personnel = false;
    while let Some(row) = rows.next()? {
        let old = stored_json(row.get(0)?)?;
        let input = stored_json(row.get(1)?)?;
        let duplicate = match resolved {
            Some(effect) => repeated(&old, &input, effect, call.args),
            None => {
                !matches!(action(&old), "consult_manager" | "confirm_secretary")
                    && row.get::<_, String>(3)? == call.tool
                    && input == *call.args
            }
        };
        let reason = if row.get::<_, Option<bool>>(2)? != Some(true) {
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
        personnel |= matches!(
            (old["kind"].as_str(), action(&old)),
            (Some("assignment"), "leader" | "appoint" | "dismiss")
                | (Some("person"), "leave")
                | (Some("staffing"), _)
        );
    }
    if personnel && intent::explicitly_single_step(call.turn) {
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
