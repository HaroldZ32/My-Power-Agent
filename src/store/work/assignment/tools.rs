//! The intake contract belongs only to the local secretary v2 surface.
use super::*;

pub fn is_assignment_tool(name: &str) -> bool {
    matches!(
        name,
        "assignment_create" | "assignment_revise" | "assignment_withdraw" | "assignment_read"
    )
}

/// Refine the existing role's tools only for a server-selected scope.
/// Discovery never adds a tool or permits a registration by itself.
pub fn configure_coordinated_tools(role: &str, tools: &mut [Value]) {
    for tool in tools {
        match (role, tool["name"].as_str()) {
            ("personal_secretary", Some("assignment_create")) => {
                tool["description"] = json!(format!("If adding a deliverable to an earlier objective, first use assignment_read on its original assignment_ref and register only the additions with items and arrangement.continue_from. {}", tool["description"].as_str().unwrap_or_default()));
                let schema = &mut tool["inputSchema"];
                let item = json!({"type":"integer","minimum":1});
                let text = json!({"type":"string","minLength":1,"maxLength":1024});
                schema["properties"]["arrangement"] = json!({
                "type":"object","additionalProperties":false,
                "description":"For separately executable parts of one shared objective delegated to existing teams through the appointed manager. Extend an earlier objective with continue_from and additions, or start a new one with anchor_item, purpose and members. Use the first items batch and include all new outcomes there. Select only related item numbers. No attachments, reviewed external material, overrides or new projects. This records a proposal, never grants access, enforces dependencies or jointly accepts results.",
                "required":["anchor_item","purpose","members"],
                "properties":{
                    "anchor_item":item,"purpose":text,
                    "members":{"type":"array","minItems":2,"maxItems":16,"items":{
                        "type":"object","additionalProperties":false,"required":["item","required","deliverable"],
                        "properties":{"item":item,"required":{"type":"boolean","description":"True for the anchor and every necessary part."},"deliverable":text}}},
                    "joint_checks":{"type":"array","maxItems":16,"items":{
                        "type":"object","additionalProperties":false,"required":["inputs","verifier_item"],
                        "properties":{"inputs":{"type":"array","minItems":2,"maxItems":16,"uniqueItems":true,"items":item},
                        "verifier_item":item}}},
                    "deadline_ms":{"type":"integer","minimum":1,"description":"Only a known hard deadline, in Unix milliseconds."}
                }});
                let arrangement = &mut schema["properties"]["arrangement"];
                let mut additions = arrangement["properties"]["members"].clone();
                additions["minItems"] = json!(1);
                additions["maxItems"] = json!(15);
                arrangement["properties"]["additions"] = additions;
                arrangement["properties"]["continue_from"] = json!({
                    "type":"object","additionalProperties":false,
                    "description":"To add new outcomes to the same earlier objective, read the original anchor with assignment_read in this turn. Copy its continue_from verbatim, list only the new items in additions and never register earlier work again. Keep the original terms. Omit start unless arrangement_revision is zero.",
                    "required":["assignment_ref","revision","arrangement_revision"],
                    "properties":{"assignment_ref":{"type":"string","minLength":1},"revision":item,
                    "arrangement_revision":{"type":"integer","minimum":0}}});
                arrangement["properties"]["start"] = json!({
                    "type":"object","additionalProperties":false,
                    "description":"Only to link an earlier issued standalone order for the first time. Preserve its requested deliverable.",
                    "required":["purpose","original_deliverable"],
                    "properties":{"purpose":text,"original_deliverable":text}});
                let base = arrangement
                    .as_object_mut()
                    .unwrap()
                    .remove("required")
                    .unwrap();
                arrangement["oneOf"] = json!([
                    {"required":base,"not":{"anyOf":[{"required":["continue_from"]},{"required":["start"]},{"required":["additions"]}]}},
                    {"required":["continue_from","additions"],"additionalProperties":false,
                     "properties":{"continue_from":{},"additions":{},"start":{}}}
                ]);
                schema["oneOf"][0]["not"] =
                    json!({"anyOf":[{"required":["items"]},{"required":["arrangement"]}]});
                schema["oneOf"][1]["properties"]["arrangement"] = json!({});
            }
            ("personal_secretary", Some("assignment_read")) => {
                tool["description"] = json!(format!("{} To extend a previous objective, read the exact anchor. Only a returned continue_from can be used to append new independent deliverables. If the user requires the link and it is unavailable, explain the limitation without silently registering separate work or repeating existing work. Only a successful result with arrangement.assignment_ref and arrangement.arrangement_revision confirms that the link was saved.", tool["description"].as_str().unwrap_or_default()));
            }
            ("delegated_manager", Some("manager_submit")) => {
                let single = tool["inputSchema"].take();
                tool["description"]=json!("Submit one decision covering every listed operation exactly once. Use its supplied assignee_ref. Each recommendation is checked independently and grants no authority.");
                tool["inputSchema"] = json!({"type":"object","additionalProperties":false,
                    "required":["items"],"properties":{"items":{"type":"array","minItems":2,"maxItems":16,"items":single}}});
            }
            ("delegated_manager", Some("chat_lookup")) => {
                tool["description"] =
                    json!("Read one listed item or recipient by its exact operation_id.");
            }
            _ => (),
        }
    }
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
    limits["assignee_ref"]["description"] = json!("Binds the member producing the result. Copy their assignee_ref from this project's team_names only when specified. Omit for the project leader. Preserve review duties in goal. Never supply a name or Agent ID.");
    limits["override_manager"] = json!({"type":"boolean","const":true,"description":"Only when this human explicitly asks to bypass the current manager. Requires route leader, override_source and separate human approval. Omit both override fields for a vacant office."});
    limits["override_source"] = json!({"type":"string","description":"Copy this project's authenticated override_source_ref only for a bypass explicitly requested by the current human."});
    limits["after"]["description"]=json!("For one-time direct dispatch, wait for the specified receipts of other items in this same user request.");
    limits["restrictions"] = json!({"type":"string","minLength":1,"description":"One string for hard requirements, including deliverable limits, staffing limits, roles, models and exclusions. Shared with the team alongside goal. Keep the user's meaning."});
    limits["review"]["description"] = json!("Review of project work before dispatch. Approval of a staffing plan is a separate decision.");
    let mut delta = json!({"type":"object","additionalProperties":false,"minProperties":1,"properties":{
        "project_name":reference,"new_project":{"type":"string","minLength":1,"description":"Name requested for a project that does not yet exist."},
        "intent":{"type":"string","enum":["create","staff","record","execute"],"description":"Scope of this delegation. create: only create a project. staff: delegate a team proposal or formation to the general manager, leaving project work for a separate decision. record: only register privately. execute: delegate project work itself, with any prerequisites on this same item."},
        "goal":{"type":"string","minLength":1,"description":"The complete authorized brief for this item. Include the requested deliverable, audience, language, format, length and content limits. Preserve who contributes, who reviews, the required sequence and checks. Internal verification need not appear in the deliverable."},
        "constraints":{"type":"object","description":"For intent=execute include work_kind in this object. Preserve all user limits.","additionalProperties":false,"properties":limits},
        "paused":{"type":"boolean"},"source_indices":{"type":"array","description":"Ordered selection from this user turn. With local attachments explicitly select the indices per new goal, or [] for none. On revisions omission preserves the prior selection.","uniqueItems":true,"items":{"type":"integer","minimum":1,"maximum":32}}
    }});
    delta["properties"]["project_name"]["description"] = json!("For an existing project, use the exact name from the intended project_refs entry, including goal_only. The server binds its authenticated instance. Never use an ID or a name for a different item.");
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
        json!({"name":"assignment_create","description":"Register each new delegated outcome. Use intent=execute to request formal project work through the authorized route. A message cannot do this. Select existing projects by project_name, including goal_only. Preserve the purpose of a proposed team in goal. Use items for independent outcomes and a stable positive item number per user turn across retries. For attachments select ordered 1-based source_indices on each item. Registration alone never proves dispatch. An item with review.state=needs_review awaits local approval before handoff.","inputSchema":batch}),
        json!({"name":"assignment_revise","description":"Revise or pause a verified assignment before issuance. Use a stable positive item number within this turn, the assignment reference and its current revision.","inputSchema":edit}),
        json!({"name":"assignment_withdraw","description":"Withdraw a verified assignment before issuance. Keep the original operation and existing project or staff.","inputSchema":cancel}),
        json!({"name":"assignment_read","description":"Read private assignments. Fetch one by assignment_ref, start a list (optionally prioritize a selected_ref or project_ref), or continue with cursor alone. An excerpt never authorizes a change.","inputSchema":{"type":"object","additionalProperties":false,"properties":{
            "assignment_ref":reference,"selected_ref":reference,"project_ref":reference,"cursor":{"type":"string","minLength":1,"maxLength":2048}}}}),
    ]
}
