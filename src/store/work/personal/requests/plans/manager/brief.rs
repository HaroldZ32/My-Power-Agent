//! A goal handoff is a routing decision. The authenticated caller supplies
//! the project, current Leader and constraints. The Manager may summarize the
//! outcome and suggest scheduling. Neither field grants additional access.
use serde_json::{json, Value};

pub(crate) fn constraints(args: &Value, read_only: bool, held: bool) -> Value {
    let mut limits = json!({"read_only":read_only || args["work_kind"]=="read_only",
        "held":held || matches!(args["dispatch"].as_str(),Some("hold"|"register"))});
    for field in ["dispatch", "write_paths", "require_independent"] {
        if let Some(value) = args.get(field) {
            limits[field] = value.clone();
        }
    }
    limits
}

fn text(value: &Value) -> Result<&str, &'static str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty() && s.len() <= 4096 && !s.chars().any(|c| c.is_control() && c != '\n')
        })
        .ok_or("invalid_manager_text")
}

pub(crate) fn goal(context: &Value, advice: &Value) -> Result<Value, &'static str> {
    let answer = advice.as_object().ok_or("invalid_manager_advice")?;
    let recipient = context.get("leader").ok_or("missing_leader_context")?;
    if !recipient.is_null() {
        text(recipient)?;
    }
    for (name, value) in answer {
        match name.as_str() {
            "recipient" if value != recipient => return Err("invalid_manager_owner"),
            // Previous host versions supplied technical notes. Decode these
            // only for compatibility and never treat them as the Leader's plan.
            "outcome" | "schedule" | "recipient" | "scope" | "acceptance" | "verification" => {
                text(value)?;
            }
            _ => return Err("invalid_manager_advice"),
        }
    }
    let mut handoff = json!({
        "user":context["user"],"project":context["project"],
        "outcome":text(&advice["outcome"])?,
        "constraints":context["constraints"],"recipient":recipient
    });
    if let Some(schedule) = advice.get("schedule") {
        handoff["schedule"] = json!(text(schedule)?);
    }
    Ok(handoff)
}

/// A scheduler selects an existing seat and may explain timing. A child
/// task inherits its already reviewed parent plan when details are absent.
pub(crate) fn order(context: &Value, raw: &Value, advice: &Value) -> Result<Value, &'static str> {
    let reply = advice.as_object().ok_or("invalid_manager_advice")?;
    let mut input = raw.clone();
    let action = text(&raw["action"])?;
    let allocate = matches!(action, "create" | "reassign");
    for (key, value) in reply {
        match key.as_str() {
            "note" | "schedule" => {
                text(value)?;
            }
            "owner" if allocate => {
                text(value)?;
            }
            "outcome" | "scope" | "acceptance" if action == "create" => {
                text(value)?;
            }
            _ => return Err("invalid_manager_advice"),
        }
    }
    if allocate {
        let pinned = context["assigned_member"].as_str();
        let selected = advice
            .get("owner")
            .map(text)
            .transpose()?
            .or(pinned)
            .ok_or("invalid_manager_owner")?;
        if pinned.is_some_and(|v| v != selected)
            || !context["members"].as_array().is_some_and(|members| {
                members
                    .iter()
                    .any(|member| member["role"] == "member" && member["id"] == selected)
            })
        {
            return Err("invalid_manager_owner");
        }
        input["owner"] = json!(selected);
    }
    let parent = &context["selected_order"];
    if action == "create" {
        input["parent"] = json!(text(&parent["id"])?);
        if let Some(outcome) = advice.get("outcome") {
            input["outcome"] = json!(text(outcome)?);
        }
        for key in ["scope", "acceptance"] {
            if input.get(key).is_none() {
                input[key] = json!(text(&parent[key])?);
            }
        }
    } else if action != "priority" {
        input["order"] = json!(text(&parent["id"])?);
    }
    if action != "create" && !input["note"].is_string() {
        if let Some(note) = advice.get("note").or_else(|| advice.get("schedule")) {
            input["note"] = json!(text(note)?);
        }
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> Value {
        json!({"project":"delta","leader":"3021","user":"请查明导出失败的原因，别改文件",
            "constraints":constraints(&json!({"dispatch":"queue"}),true,false)})
    }

    #[test]
    fn outcome_alone_keeps_the_human_constraints_and_current_leader() {
        let ctx = context();
        let handoff = goal(&ctx, &json!({"outcome":"导出故障调查"})).unwrap();
        assert_eq!(handoff["recipient"], "3021");
        assert_eq!(handoff["constraints"]["read_only"], true);
        assert_eq!(handoff["user"], ctx["user"]);
        assert!(handoff.get("schedule").is_none());
        let scheduled = goal(
            &ctx,
            &json!({"outcome":"Analysis","recipient":"3021",
            "schedule":"After build verification","scope":"old scope","verification":"historical"}),
        )
        .unwrap();
        assert_eq!(scheduled["schedule"], "After build verification");
        assert!(scheduled.get("scope").is_none());
        assert!(scheduled.get("verification").is_none());
    }

    #[test]
    fn a_vacant_office_keeps_the_task_unassigned() {
        let mut ctx = context();
        ctx["leader"] = Value::Null;
        let handoff = goal(&ctx, &json!({"outcome":"Repair"})).unwrap();
        assert!(handoff["recipient"].is_null());
        assert!(goal(&ctx, &json!({"outcome":"Repair","recipient":"3021"})).is_err());
    }

    #[test]
    fn manager_cannot_replace_the_leader_or_extend_access() {
        for extra in [
            json!({"recipient":"3022"}),
            json!({"write_paths":["."]}),
            json!({"owner":"3022"}),
            json!({"constraints":{"read_only":false}}),
            json!({"project":"different"}),
            json!({"approve":true}),
            json!({"schedule":3}),
            json!({"outcome":" "}),
        ] {
            let mut proposal = json!({"outcome":"Result"});
            proposal
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(goal(&context(), &proposal).is_err(), "{proposal}");
        }
    }

    #[test]
    fn named_order_owner_is_not_a_suggestion() {
        let context = json!({"assigned_member":"101","members":[
            {"id":"100","role":"leader"},{"id":"101","role":"member"},{"id":"102","role":"member"}],
            "selected_order":{"id":"WO-1","scope":"export","acceptance":"no regression"}});
        let input = json!({"action":"create","project":"delta","outcome":"Verify"});
        let task = order(&context, &input, &json!({"owner":"101"})).unwrap();
        assert_eq!(task["parent"], "WO-1");
        assert_eq!(task["acceptance"], "no regression");
        assert_eq!(task["scope"], "export");
        for owner in ["100", "102", "outside"] {
            assert!(order(&context, &input, &json!({"owner":owner})).is_err());
        }
        assert!(order(&context, &input, &json!({"write_paths":["."]})).is_err());
        let moving = json!({"action":"move","order":"WO-1","position":2});
        assert!(order(&context, &moving, &json!({"position":1})).is_err());
        assert_eq!(
            order(&context, &moving, &json!({"note":"urgent"})).unwrap()["position"],
            2
        );
    }
}
