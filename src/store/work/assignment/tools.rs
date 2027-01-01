//! The intake contract belongs only to the local secretary v2 surface.
use super::*;

pub fn is_assignment_tool(name: &str) -> bool {
    matches!(
        name,
        "assignment_create" | "assignment_revise" | "assignment_withdraw" | "assignment_read"
    )
}

pub fn assignment_tools() -> Vec<Value> {
    let reference = json!({"type":"string","minLength":1,"maxLength":256});
    let number = json!({"type":"integer","minimum":1});
    let mut limits = action::create_schema(action::Entry::Directory, false)["properties"].clone();
    let fields = limits.as_object_mut().unwrap();
    for key in [
        "items",
        "action",
        "outcome",
        "item",
        "project_ref",
        "pending",
        "dispatch",
    ] {
        fields.remove(key);
    }
    limits["route"]["description"] = json!("Dispatch authority. Omit for the appointed manager to decide dispatch to the project leader. leader requests a direct dispatch bypassing management and never selects a recipient.");
    limits["assignee_ref"]["description"] = json!("Omit for the current project leader. Only for a specifically requested other member, copy that member's assignee_ref from this project's team_names. Never supply a name or Agent ID.");
    limits["override_manager"] = json!({"type":"boolean","const":true,"description":"Only when this human explicitly asks to bypass the current manager. Requires route leader, override_source and separate human approval. Omit both override fields for a vacant office."});
    limits["override_source"] = json!({"type":"string","description":"Copy this project's authenticated override_source_ref only for a bypass explicitly requested by the current human."});
    limits["after"]["description"]=json!("For one-time direct dispatch, wait for the specified receipts of other items in this same user request.");
    limits["restrictions"] = json!({"type":"string","minLength":1,"description":"One string for hard requirements, including any staffing limits, roles, models and exclusions. Keep the user's meaning."});
    limits["review"]["description"] = json!("Review of project work before dispatch. Approval of a staffing plan is a separate decision.");
    let mut delta = json!({"type":"object","additionalProperties":false,"minProperties":1,"properties":{
        "project_ref":reference,"new_project":{"type":"string","minLength":1,"description":"Name requested for a project that does not yet exist."},
        "intent":{"type":"string","enum":["create","staff","record","execute"],"description":"Scope of this delegation. create: only create a project. staff: delegate a team proposal or formation to the general manager, leaving project work for a separate decision. record: only register privately. execute: delegate project work itself, with any prerequisites on this same item."},
        "goal":{"type":"string","minLength":1},"constraints":{"type":"object","description":"For intent=execute include work_kind in this object. Preserve all user limits.","additionalProperties":false,"properties":limits},
        "paused":{"type":"boolean"},"source_indices":{"type":"array","description":"Ordered selection from this user turn. With local attachments explicitly select the indices per new goal, or [] for none. On revisions omission preserves the prior selection.","uniqueItems":true,"items":{"type":"integer","minimum":1,"maximum":32}}
    }});
    delta["properties"]["project_ref"]["description"] = json!("Authenticated reference of the existing project for this item. Staffing and work need a project before handoff.");
    let mut item = delta.clone();
    item["properties"]["item"] = number.clone();
    item["required"] = json!(["item", "goal", "intent"]);
    let mut batch = item.clone();
    batch.as_object_mut().unwrap().remove("required");
    batch["properties"]["items"] = json!({"type":"array","description":"One item per independent outcome. Keep dependent steps of one goal together with their constraints.","minItems":1,"maxItems":16,"items":item});
    batch["properties"]["finish_handoff"] = json!({"type":"boolean","description":"Set only for a sole execution call to an existing team, with no other answer due. After other calls, provide a full reply including any requested facts and the receipt. Work results arrive separately."});
    batch["oneOf"] = json!([
        {"required":["item","goal","intent"],"not":{"required":["items"]}},
        {"required":["items"],"additionalProperties":false,"properties":{"items":{},"finish_handoff":{}}}
    ]);
    delta["properties"]["request_execution"] = json!({"type":"boolean","const":true,"description":"After staffing an existing execution assignment with a narrower choice (team_only, record or defer), use this field alone when the user later wants the same work to proceed. Read the assignment first. Opens a separate review of the unchanged scope. Never create another assignment for it."});
    delta["properties"]["replace_sources"] = json!({"type":"boolean","description":"With explicit source_indices, replace the previous selection instead of appending. An empty selection detaches it."});
    delta["description"]=json!("Only fields that changed. Use the complete updated goal if changing it. Constraints merge by field.");
    let cancel = json!({"type":"object","additionalProperties":false,"properties":{
        "item":number,"assignment_ref":reference,"expected_revision":number},
        "required":["item","assignment_ref","expected_revision"]});
    let mut edit = cancel.clone();
    edit["properties"]["changes"] = delta;
    edit["required"]
        .as_array_mut()
        .unwrap()
        .push(json!("changes"));
    vec![
        json!({"name":"assignment_create","description":"Register each new delegated outcome. Use intent=execute to request formal project work through the authorized route. A message cannot do this. Use the supplied project_ref even for goal_only. Preserve the purpose of a proposed team in goal. Use items for independent outcomes and a stable positive item number per user turn across retries. For attachments select ordered 1-based source_indices on each item. Registration alone never proves dispatch. An item with review.state=needs_review awaits local approval before handoff.","inputSchema":batch}),
        json!({"name":"assignment_revise","description":"Revise or pause a verified assignment before issuance. Use a stable positive item number within this turn, the assignment reference and its current revision.","inputSchema":edit}),
        json!({"name":"assignment_withdraw","description":"Withdraw a verified assignment before issuance. Keep the original operation and existing project or staff.","inputSchema":cancel}),
        json!({"name":"assignment_read","description":"Read private assignments. Fetch one by assignment_ref, start a list (optionally prioritize a selected_ref or project_ref), or continue with cursor alone. An excerpt never authorizes a change.","inputSchema":{"type":"object","additionalProperties":false,"properties":{
            "assignment_ref":reference,"selected_ref":reference,"project_ref":reference,"cursor":{"type":"string","minLength":1,"maxLength":2048}}}}),
    ]
}
