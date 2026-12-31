//! The runtime sets the office from an authenticated turn or a single
//! reservation. No tool argument may select the office or increase its scope.
use super::*;

pub(crate) const DIRECT: &str = "direct_manager";
pub(crate) const PLANNING: &str = "planning_manager";
pub(crate) const DELEGATED: &str = "delegated_manager";

pub(crate) fn manager_role(turn: &Value) -> Option<&'static str> {
    if turn["assignment_plan"].is_object() {
        Some(PLANNING)
    } else if turn["manager_queue"].is_object() {
        Some(DELEGATED)
    } else if turn["dispatch_protocol"] == 2 && turn["dispatch_role"] == "manager" {
        Some(DIRECT)
    } else {
        None
    }
}

pub(crate) fn allows(role: &str, tool: &str, action: Option<&str>) -> bool {
    match (role, tool) {
        (PLANNING, "manager_submit")
        | (DELEGATED, "chat_lookup" | "manager_submit")
        | (DIRECT, "chat_question" | "chat_lookup") => true,
        (DIRECT, "chat_goal") => action == Some("create"),
        (DIRECT, "chat_order") => {
            matches!(action, Some("create" | "reassign" | "move" | "priority"))
        }
        (DIRECT, "chat_coordination") => matches!(action, Some("wait" | "move")),
        (DIRECT, "chat_meeting") => action == Some("open"),
        (DIRECT, "chat_staffing") => action == Some("recommend"),
        _ => false,
    }
}

pub(in crate::store::work::personal) const VIEWS: &[&str] = &[
    "projects",
    "people",
    "candidates",
    "coordination",
    "meetings",
    "progress",
    "reports",
];

pub(super) fn tools(role: &str, enabled: bool, plans: bool) -> Vec<Value> {
    if !enabled {
        return Vec::new();
    }
    let reference = json!({"type":"string","minLength":1});
    if role == PLANNING {
        let profile = json!({"type":"object","additionalProperties":false,"required":["profile_id","revision"],
            "properties":{"profile_id":reference,"revision":{"type":"integer","minimum":1}}});
        let seats = json!({"type":"array","minItems":1,"items":{"type":"object","additionalProperties":false,
            "required":["role","title","profile_id","revision"],"properties":{
            "role":{"type":"string","enum":["leader","member"]},"title":reference,
            "person_ref":reference,"previous_seat_ref":reference,"profile_id":reference,"revision":{"type":"integer","minimum":1},
            "alternatives":{"type":"array","maxItems":8,"items":profile}}}});
        return if plans {
            vec![mcp_tool("manager_submit","Propose seats from staffing.profiles for human review. Use person_ref only to transfer an eligible candidate. Omit it for a new hire. Include previous_seat_ref to retain an unissued hire from staffing.previous_seats. Alternatives must meet the same constraints. Accept planning only for briefs without staffing. When can_clarify is true, clarify may request missing decisions from the original human. This cannot appoint staff, issue orders or approve work.",
             &["assignment_ref","revision","decision"],json!({"assignment_ref":reference,"revision":{"type":"integer","minimum":1},"decision":{"type":"string","enum":["accept","clarify","propose"]},"seats":seats,
             "questions":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"object","additionalProperties":false,
                "required":["question"],"properties":{"question":{"type":"string","minLength":1,"maxLength":2048},
                "choices":{"type":"array","maxItems":8,"items":{"type":"string","minLength":1,"maxLength":256}}}}}}),false)]
        } else {
            Vec::new()
        };
    }
    if role == DELEGATED {
        if !plans {
            return Vec::new();
        }
        return vec![
            mcp_tool("chat_lookup","Read only this delegated item or its assigned recipient.",&["operation_id","view"],
                json!({"operation_id":reference,"view":{"type":"string","enum":["item","assignee"]}}),true),
            mcp_tool("manager_submit","Record one recommendation for this exact item and recipient. This grants no approval.",&["operation_id","assignee_ref","recommendation"],
                json!({"operation_id":reference,"assignee_ref":reference,"recommendation":{"type":"string","enum":["as_requested","needs_review"]}}),false),
        ];
    }
    let mut tools = personal_chat_tools("personal_dispatch", true, plans);
    let lookup = tools
        .iter_mut()
        .find(|t| t["name"] == "chat_lookup")
        .unwrap();
    *lookup=mcp_tool("chat_lookup","Read scoped project facts. Select project_ref from projects. Project views return board_version for order moves and priority changes. People, approved staffing candidates, and report references are separate views. For coordination omit project_ref to see conflicts across authorized projects, or supply it to filter. Use the returned project_ref and conflict_ref together.",&["view"],
        json!({"view":{"type":"string","enum":VIEWS},"project_ref":reference,"offset":{"type":"integer","minimum":0}}),true);
    if plans {
        let item = json!({"type":"integer","minimum":1,"description":"Stable item number for an independent operation. Preserve on retry."});
        tools.extend([
            mcp_tool("chat_coordination","Use the scheduler's current conflict reference to wait or advance a ready alternative. Never selects a different owner.",&["action","project_ref","conflict_ref"],
                json!({"action":{"type":"string","enum":["wait","move"]},"project_ref":reference,"conflict_ref":reference,"item":item}),false),
            mcp_tool("chat_meeting","Propose a project meeting for local approval. Use a live root order ID. The user retains the decision.",&["action","project_ref","goal","topic","question","impact","options"],
                json!({"action":{"type":"string","enum":["open"]},"project_ref":reference,"goal":reference,"topic":reference,"question":reference,"impact":reference,
                    "options":{"type":"array","items":reference,"minItems":2,"maxItems":8},"item":item}),false),
            mcp_tool("chat_staffing","Recommend one currently eligible person from this project's delegated candidate pool. The recommendation never hires or appoints.",&["action","project_ref","candidate_ref"],
                json!({"action":{"type":"string","enum":["recommend"]},"project_ref":reference,"candidate_ref":reference,"item":item}),false)
        ]);
    }
    tools
}
