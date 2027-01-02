//! Shape the common preview result at discovery. Execution authority and
//! validation remain with the authenticated run and the current board.
use super::{json, tool, Value};
use agent_channel::orchestrator::environment::MAX_CALCULATION_STEPS;
use agent_channel::store::WORK_EVIDENCE_CHARS;

// Only a live daemon response to this Run can advertise an optional action.
// Older servers, discovery loss and conflicting grants keep the base schema.
pub(super) fn offer_run_protocol(tools: &mut Vec<Value>, response: &Value) {
    if response["ok"] != true {
        return;
    }
    if response["calculate"] == true
        && response.get("joint_member").is_none()
        && response.get("member_submit_once").is_none()
        && tools.iter().any(|t| {
            t["name"] == "project_work"
                && t["inputSchema"]["properties"]["result"]["properties"]
                    .get("passed")
                    .is_none()
        })
    {
        if let Some(context) = tools.iter_mut().find(|t| t["name"] == "project_context") {
            offer_calculation(context);
        }
    }
    let Some(work) = tools.iter_mut().find(|t| t["name"] == "project_work") else {
        return;
    };
    let result = &work["inputSchema"]["properties"]["result"]["properties"];
    if result.get("actions").is_some() {
        return;
    }
    match (
        response.get("joint_member"),
        response.get("member_submit_once"),
    ) {
        (Some(Value::Bool(true)), None) if result.get("passed").is_none() => {
            offer_joint_compare(work);
            // A comparison grant names one recipient. It does not grant a
            // second recipient access via mail, questions or helper calls.
            tools.retain(|t| {
                !matches!(
                    t["name"].as_str(),
                    Some("direct" | "contacts" | "project_question" | "project_context")
                )
            });
        }
        (None, Some(Value::Bool(true))) => offer_submit_once(work),
        _ => {}
    }
}

fn offer_joint_compare(work: &mut Value) {
    let args = &mut work["inputSchema"]["properties"];
    args["action"]["enum"] = json!(["read", "joint_compare", "preview", "confirm", "receipt"]);
    args.as_object_mut().unwrap().remove("text");
    args["result"]["additionalProperties"] = json!(false);
    let result = &mut args["result"]["properties"];
    if let Some(fields) = result.as_object_mut() {
        fields.remove("commit");
        fields.remove("handoff");
    }
    result["verification_ref"] = json!({"type":"string","pattern":"^[a-f0-9]{32}$",
        "description":"Copy the exact reference from this Run's observed comparison."});
    result["passed"] = json!({"type":"boolean","description":"Copy matches even when false."});
    result["action"]["enum"] = json!(["submit", "wait"]);
    result["action"]["description"] =
        json!("submit with the observed comparison and evidence, or wait with a private note.");
    work["description"] = json!(concat!(
        "Read-only comparison. Call joint_compare with action alone, no other arguments. ",
        "For an observation, preview a result with action submit, verification_ref, boolean passed ",
        "equal to matches and evidence of the actual checks. Confirm the identical result with ",
        "review_id and a fresh request_id. Stop after submission. No approval or acceptance is granted."
    ));
}

pub(super) fn allowed_call(work: &Value, args: &serde_json::Map<String, Value>) -> bool {
    let schema = &work["inputSchema"]["properties"];
    let Some(action) = args.get("action") else {
        return false;
    };
    let fields = &schema["result"]["properties"];
    if fields.get("verification_ref").is_none() {
        // The daemon returns the business denial for ungranted ordinary
        // actions (including submit_once). Keep that receipt available.
        return action != "joint_compare"
            && args
                .get("result")
                .and_then(|v| v.get("verification_ref"))
                .is_none();
    }
    if !schema["action"]["enum"]
        .as_array()
        .is_some_and(|a| a.contains(action))
    {
        return false;
    }
    if action == "joint_compare" {
        return args.len() == 1;
    }
    let Some(result) = args.get("result") else {
        return true;
    };
    matches!(action.as_str(), Some("preview" | "confirm"))
        && matches!(result["action"].as_str(), Some("submit" | "wait"))
        && result
            .as_object()
            .is_some_and(|r| r.keys().all(|k| fields.get(k).is_some()))
}

fn offer_submit_once(work: &mut Value) {
    let fields = &mut work["inputSchema"]["properties"];
    let verification = fields["result"]["properties"]["passed"].is_object();
    if let Some(actions) = fields["action"]["enum"].as_array_mut() {
        actions.push(json!("submit_once"));
    }
    let allowed = if verification {
        "action submit, evidence and boolean passed"
    } else {
        "action submit and evidence"
    };
    let description = work["description"].as_str().unwrap_or_default();
    work["description"] = json!(format!("For your own completed work you may choose submit_once with a fresh request_id and result containing only {allowed}. This previews and confirms the exact result. Retry a lost reply with the same arguments. Otherwise use the regular protocol. {description}"));
}

fn offer_calculation(context: &mut Value) {
    let args = &mut context["inputSchema"]["properties"];
    if args.get("steps").is_some() {
        return;
    }
    let Some(actions) = args["action"]["enum"].as_array_mut() else {
        return;
    };
    actions.push(json!("calculate"));
    let operand = json!({"anyOf":[
        {"type":"string","maxLength":40,"pattern":"^(0|-?[1-9][0-9]{0,38})$"},
        {"type":"object","additionalProperties":false,"required":["step"],"properties":{
            "step":{"type":"integer","minimum":1,"maximum":MAX_CALCULATION_STEPS-1},
            "part":{"type":"string","enum":["quotient","remainder"]}
        }}
    ]});
    args["steps"] = json!({"type":"array","minItems":1,"maxItems":MAX_CALCULATION_STEPS,
        "items":{"type":"object","additionalProperties":false,"required":["op","left","right"],
            "properties":{"op":{"type":"string","enum":["add","subtract","multiply","divmod"]},
                "left":operand,"right":operand}}
    });
    let description = context["description"].as_str().unwrap_or_default();
    context["description"] = json!(format!(
        "Check signed 128-bit integer arithmetic with action calculate and steps only. Each operand is a decimal string or an earlier 1-based step reference. Each result has value, except divmod returns quotient and nonnegative remainder. A reference to divmod must select part quotient or remainder. Omit part otherwise. {description}"
    ));
}

pub(super) fn definition(leader: bool, snapshot: bool, verification: bool) -> Value {
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    let text = json!({"type":"string","minLength":1});
    let paths = json!({"type":"array","items":text,
        "description":"Authorized relative files or subtrees. Empty means read-only."});
    let mut fields = json!({
        "action":{"type":"string"},
        "note":{"type":"string","description":"For wait, include result.note even when a child action has its own note. Explain the dependency or remaining work in at most 4096 UTF-8 bytes."},
        "evidence":{"type":"string","minLength":1,"maxLength":WORK_EVIDENCE_CHARS,
            "description":format!("For submit, include the actual result, artifacts and checks in at most {WORK_EVIDENCE_CHARS} Unicode characters. Report findings concisely without duplicating logs or correspondence.")},
        "handoff":{"type":"string","description":"Decisions, verified versions, evidence locations and remaining work."}
    });
    if leader {
        fields["action"]["description"]=json!("submit with evidence, or wait with note. meeting.open and staffing.request are separate decisions.");
        fields["review_refs"] = json!({"type":"object","additionalProperties":id,
            "description":"Map each inspected child order ID to its current project_candidate review_ref when citing that review on submit or integration."});
        fields["plan"] = json!({
            "type":"object","additionalProperties":false,
            "description":"Only when order.planning is true. On first delegation or submission include the plan here, alongside actions.",
            "required":["scope","acceptance","verification","write_paths"],
            "properties":{"scope":text,"acceptance":text,"verification":text,"write_paths":paths}
        });
        fields["actions"] = json!({"type":"array","description":"For member contributions, use wait with create entries specifying owner, outcome, scope and acceptance. Use write_paths:[] for read-only work. accept and rework refer to an inspected child by id, with note and its review_ref.",
            "items":{"type":"object","additionalProperties":true,"required":["action"],
                "properties":{
                    "action":{"type":"string","description":"Child or project action inside this result."},
                    "id":id,"owner":{"type":"string","description":"Eligible project member seat ID. Honor the requested participants and order.dispatch_scope.assignee for the contributor."},
                    "outcome":text,"scope":text,"acceptance":text,"note":text,
                    "review_ref":id,
                    "ref":{"type":"string","description":"Optional new child reference in this batch."},
                    "depends_on":{"type":"array","items":text,"description":"Only required predecessors, by order ID or earlier batch ref."},
                    "write_paths":paths
                }
            }
        });
        fields["continue"] = json!({"type":"boolean","description":"Only for another planning batch after wait creates work or supplies a plan."});
        if snapshot {
            fields["integrate"] = json!({
                "type":"object","additionalProperties":false,"required":["orders"],
                "description":"With wait, assemble accepted children into a goal candidate. For a writable dispatched goal include the implementation orders, verifier and checks even with one member. Accepting a child alone does not transfer files.",
                "properties":{
                    "orders":{"type":"array","items":id},
                    "resolver":id,"verifier":id,"checks":text,"independent":{"type":"boolean"}
                }
            });
            fields["integration_id"] = json!({"type":"string","description":"On submit cite the ready goal integration ID after verifying the candidate."});
        }
    } else {
        fields["action"]["description"] =
            json!("submit with evidence, wait with note, scope.request or meeting.propose for this assignment.");
    }
    if !snapshot && !verification {
        fields["commit"] = json!({"type":"string","description":"For a code delivery, exact pushed commit. Omit for non-code work."});
    }
    if verification {
        fields["passed"] = json!({"type":"boolean","description":"Verification outcome for the assigned candidate."});
    }
    let mut actions = vec!["read", "progress", "preview", "confirm", "receipt"];
    let mut description = "Read the live board (after=next_after for another page, restart on stale_order_cursor). For public progress give request_id and text. Preview with result as an object. Confirm with that identical result, review_id from preview and a fresh request_id. Stop after acceptance. Query receipt with ticket later. Never submit again in the final message.".to_owned();
    if snapshot && !leader && !verification {
        actions.push("checkpoint");
        description.push_str(" With granted write paths, checkpoint plus a fresh request_id saves changed workspace files as a private draft. Finish writers first. Artifacts are excluded. Continue with preview and confirm for submission.");
    }
    tool(
        "project_work",
        &description,
        &["action"],
        json!({
            "action":{"type":"string","enum":actions},
            "after":id,"ticket":id,"request_id":id,"review_id":id,
            "text":{"type":"string","minLength":1,"maxLength":2048},
            "result":{"type":"object","additionalProperties":true,"required":["action"],"properties":fields,
                "description":"Required for preview and confirm. The work result and any child actions belong here."}
        }),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculation_discovery_extends_only_the_granted_run_context() {
        let grant = json!({"ok":true,"calculate":true});
        for role in [
            "leader",
            "member",
            "personal",
            "manager",
            "secretary",
            "meeting",
        ] {
            for (work, snapshot, verification) in [
                (false, false, false),
                (true, false, false),
                (true, true, false),
                (true, true, true),
            ] {
                let mut tools = super::super::tools_for_env(
                    Some(role),
                    true,
                    true,
                    false,
                    work,
                    snapshot,
                    verification,
                );
                let base = tools.clone();
                for denied in [
                    json!({"ok":true}),
                    json!({"ok":false,"calculate":true}),
                    json!({"ok":true,"calculate":1}),
                    json!({"ok":true,"calculate":true,"joint_member":false}),
                ] {
                    offer_run_protocol(&mut tools, &denied);
                    assert_eq!(tools, base);
                }
                offer_run_protocol(&mut tools, &grant);
                if !work || verification || !matches!(role, "leader" | "member") {
                    assert_eq!(tools, base);
                    continue;
                }
                let index = tools
                    .iter()
                    .position(|t| t["name"] == "project_context")
                    .unwrap();
                let props = &tools[index]["inputSchema"]["properties"];
                assert_eq!(
                    props["action"]["enum"].as_array().unwrap().last(),
                    Some(&json!("calculate"))
                );
                assert_eq!(props["steps"]["maxItems"], MAX_CALCULATION_STEPS);
                assert_eq!(props["steps"]["items"]["additionalProperties"], false);
                assert!(tools[index].to_string().len() < base[index].to_string().len() + 1500);
                tools[index] = base[index].clone();
                assert_eq!(tools, base);
            }
        }
    }

    #[test]
    fn joint_compare_discovery_is_scoped_and_arguments_are_exact() {
        let grant = json!({"ok":true,"joint_member":true});
        let call = json!({"action":"joint_compare"});
        let submit = json!({"action":"preview","result":{"action":"submit","passed":false,
            "evidence":"opaque","verification_ref":"a".repeat(32)}});
        for snapshot in [true, false] {
            let base = definition(false, snapshot, false);
            let once = json!({"action":"submit_once","request_id":"opaque",
                "result":{"action":"submit","evidence":"opaque"}});
            for role in [&base, &definition(true, snapshot, false)] {
                assert!(allowed_call(role, once.as_object().unwrap()));
            }
            assert!(!allowed_call(&base, call.as_object().unwrap()));
            assert!(!allowed_call(&base, submit.as_object().unwrap()));
            for response in [
                json!({"ok":true}),
                json!({"ok":false,"joint_member":true}),
                json!({"ok":true,"joint_member":1}),
                json!({"ok":true,"joint_member":true,"member_submit_once":true}),
            ] {
                let mut tools = vec![base.clone()];
                offer_run_protocol(&mut tools, &response);
                assert_eq!(tools[0], base);
            }
            for unavailable in [
                definition(true, snapshot, false),
                definition(false, snapshot, true),
            ] {
                let mut tools = vec![unavailable.clone()];
                offer_run_protocol(&mut tools, &grant);
                assert_eq!(tools[0], unavailable);
            }
            let mut tools = vec![
                base,
                json!({"name":"direct"}),
                json!({"name":"contacts"}),
                json!({"name":"project_question"}),
                json!({"name":"project_context"}),
                json!({"name":"project_snapshot"}),
            ];
            offer_run_protocol(&mut tools, &grant);
            assert_eq!(tools.len(), 2);
            assert_eq!(tools[1]["name"], "project_snapshot");
            let work = &tools[0];
            let args = &work["inputSchema"]["properties"];
            assert_eq!(
                args["action"]["enum"],
                json!(["read", "joint_compare", "preview", "confirm", "receipt"])
            );
            assert!(args.get("text").is_none());
            assert_eq!(args["result"]["additionalProperties"], false);
            let result = &args["result"]["properties"];
            assert_eq!(result["verification_ref"]["pattern"], "^[a-f0-9]{32}$");
            assert_eq!(result["passed"]["type"], "boolean");
            assert!(result.get("commit").is_none());
            assert!(allowed_call(work, call.as_object().unwrap()));
            assert!(allowed_call(work, submit.as_object().unwrap()));
            for action in ["progress", "checkpoint", "submit_once", "unknown"] {
                let request = json!({"action":action});
                assert!(!allowed_call(work, request.as_object().unwrap()));
            }
            for field in ["commit", "handoff", "actions", "project_handoff", "options"] {
                let mut bad = submit.clone();
                bad["result"][field] = Value::Null;
                assert!(!allowed_call(work, bad.as_object().unwrap()));
            }
            let wait = json!({"action":"preview","result":{"action":"wait","note":"opaque"}});
            assert!(allowed_call(work, wait.as_object().unwrap()));
            for key in [
                "token",
                "plans",
                "after",
                "review_id",
                "request_id",
                "result",
            ] {
                let mut extra = call.clone();
                extra[key] = Value::Null;
                assert!(!allowed_call(work, extra.as_object().unwrap()));
            }
        }
        for verification in [true, false] {
            let mut tools = vec![definition(false, true, verification)];
            offer_run_protocol(&mut tools, &json!({"ok":true,"member_submit_once":true}));
            let args = &tools[0]["inputSchema"]["properties"];
            assert_eq!(
                args["action"]["enum"].as_array().unwrap().last(),
                Some(&json!("submit_once"))
            );
            assert!(args["result"]["properties"]
                .get("verification_ref")
                .is_none());
            assert!(!allowed_call(&tools[0], call.as_object().unwrap()));
        }
    }

    #[test]
    fn project_work_discovery_separates_the_call_from_the_business_result() {
        for (role, snapshot, verification) in [
            ("leader", true, false),
            ("leader", false, false),
            ("member", true, false),
            ("member", false, false),
            ("member", false, true),
            ("member", true, true),
        ] {
            let tools = super::super::tools_for_env(
                Some(role),
                true,
                true,
                false,
                true,
                snapshot,
                verification,
            );
            let schema =
                &tools.iter().find(|t| t["name"] == "project_work").unwrap()["inputSchema"];
            assert_eq!(schema["required"], json!(["action"]));
            let args = &schema["properties"];
            assert_eq!(
                args["action"]["enum"],
                if snapshot && role == "member" && !verification {
                    json!([
                        "read",
                        "progress",
                        "preview",
                        "confirm",
                        "receipt",
                        "checkpoint"
                    ])
                } else {
                    json!(["read", "progress", "preview", "confirm", "receipt"])
                }
            );
            assert_eq!(args["result"]["required"], json!(["action"]));
            assert_eq!(args["result"]["additionalProperties"], true);
            let ordinary = tools.iter().find(|t| t["name"] == "project_work").unwrap();
            for action in args["action"]["enum"].as_array().unwrap() {
                let request = json!({"action":action});
                assert!(allowed_call(ordinary, request.as_object().unwrap()));
            }
            let additional = json!({"action":"preview","result":{"action":"wait","options":[]}});
            assert!(allowed_call(ordinary, additional.as_object().unwrap()));
            let result = &args["result"]["properties"];
            assert_eq!(result["evidence"]["type"], "string");
            assert_eq!(result["evidence"]["maxLength"], WORK_EVIDENCE_CHARS);
            assert_eq!(result["note"]["type"], "string");
            assert_eq!(result["commit"].is_object(), !snapshot && !verification);
            assert_eq!(result["passed"].is_object(), verification);
            if role == "leader" {
                let child = &result["actions"]["items"]["properties"];
                for field in ["owner", "outcome", "scope", "acceptance"] {
                    assert_eq!(child[field]["type"], "string");
                }
                assert!(child["owner"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("order.dispatch_scope.assignee"));
                assert_eq!(child["write_paths"]["type"], "array");
                assert!(child["write_paths"].get("minItems").is_none());
                assert!(result["actions"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("write_paths:[]"));
                assert_eq!(child["depends_on"]["type"], "array");
                assert_eq!(child["review_ref"]["type"], "string");
                assert_eq!(
                    result["review_refs"]["additionalProperties"]["type"],
                    "string"
                );
                assert_eq!(result["integrate"].is_object(), snapshot);
                assert_eq!(result["integration_id"].is_object(), snapshot);
                assert_eq!(
                    result["plan"]["required"],
                    json!(["scope", "acceptance", "verification", "write_paths"])
                );
            } else {
                assert!(result.get("plan").is_none() && result.get("actions").is_none());
                assert!(result.get("review_refs").is_none() && result.get("integrate").is_none());
            }
        }
    }
}
