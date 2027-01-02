//! Shape the common preview result at discovery. Execution authority and
//! validation remain with the authenticated run and the current board.
use super::{json, tool, Value};
use agent_channel::store::WORK_EVIDENCE_CHARS;

pub(super) fn offer_confirm_preview(tools: &mut [Value]) {
    let Some(work) = tools.iter_mut().find(|t| t["name"] == "project_work") else {
        return;
    };
    work["inputSchema"]["properties"]["result"]["description"] = json!(
        "Required for preview. When the latest preflight returns confirm_preview true, omit result for confirm. Use only action confirm, that review_id and a fresh request_id."
    );
    let description = work["description"].as_str().unwrap_or_default();
    work["description"] = json!(format!(
        "For preview send only action preview and result. An optional request_id has no effect on preview. If the latest preflight returns confirm_preview true, use only action confirm, that review_id and a fresh request_id to confirm the exact preview. Otherwise repeat the identical result too. {description}"
    ));
}

// Only a live daemon response to this Run can advertise the trial. The
// normal definition remains usable with older servers and on discovery loss.
pub(super) fn offer_submit_once(tools: &mut [Value]) {
    let Some(work) = tools.iter_mut().find(|t| t["name"] == "project_work") else {
        return;
    };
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
        fields["actions"] = json!({"type":"array","description":"Optional ordered batch. create requires owner, outcome, scope and acceptance. accept and rework refer to an inspected child by id, with note and its review_ref.",
            "items":{"type":"object","additionalProperties":true,"required":["action"],
                "properties":{
                    "action":{"type":"string","description":"Child or project action inside this result."},
                    "id":id,"owner":{"type":"string","description":"Eligible member seat ID from this project."},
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
    let mut description = "Read the live board (after=next_after for another page, restart on stale_order_cursor). For public progress give request_id and text. Preview with result as an object. Confirm the identical result with review_id from preview and a fresh request_id. Stop after acceptance. Query receipt with ticket later. Never submit again in the final message.".to_owned();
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
