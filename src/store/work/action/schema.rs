//! The same field sets are used for a single creation and each batch entry.
//! Keep a top-level properties map for MCP clients that inspect the action
//! selector without traversing oneOf.
use super::*;

fn reference() -> Value {
    json!({"type":"string","minLength":1,"maxLength":256})
}

fn number() -> Value {
    json!({"type":"integer","minimum":1,"maximum":i64::MAX})
}

fn text() -> Value {
    json!({"type":"string","minLength":1,"maxLength":4096})
}

fn closed(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","additionalProperties":false,"properties":properties,"required":required})
}

impl WorkKind {
    pub(crate) const GUIDANCE: &str = concat!(
        "Use work_kind=change to create or modify project files. A new file for direct use requires change even in an empty project. ",
        "Preserve the file itself as the deliverable. Use work_kind=read_only for work without file writes, including results delivered entirely in a reply. ",
        "Honor explicit read-only limits and clarify conflicts. Neither choice grants extra access or export rights."
    );

    pub(crate) fn field_schema() -> Value {
        let mut field = Self::schema();
        field["description"] = json!(Self::GUIDANCE);
        field
    }
}

fn item_schema(entry: Entry<'_>, technical: bool) -> Value {
    let mut dep = closed(
        json!({"operation_id":reference(),"item":number(),"receipt":Receipt::schema()}),
        &["receipt"],
    );
    dep["oneOf"] = json!([{"required":["operation_id"]},{"required":["item"]}]);
    let paths = json!({"type":["array","null"],"items":{"type":"string","minLength":1}});
    let mut scope = closed(
        json!({
            "mode":{"type":"string","enum":[Mode::Unrestricted,Mode::Restricted]},
            "allow":paths,"exclude":paths
        }),
        &["mode"],
    );
    scope["type"] = json!(["object", "null"]);
    scope["description"] = json!("Limits on writes only. For read_only omit and preserve inspection limits in outcome. Restricted requires allow or exclude. Each path refers to one project-relative subtree. Placement belongs in outcome. Clarify ambiguous limits before dispatch. Never add guessed alternatives. Exclusions are inherited.");
    let mut properties = json!({
        "item":number(),"after":{"type":["array","null"],"items":dep},
        "outcome":text(),"work_kind":WorkKind::field_schema(),
        "review":Review::schema(),"dispatch":Dispatch::schema(),"route":Route::schema(),
        "assignee_ref":reference(),"meeting_when":MeetingWhen::schema(),
        "reserve_decision":{"type":"boolean"},"delivery":Delivery::schema(),
        "write_scope":scope,"require_independent":{"type":"boolean"},"no_reply":{"type":"boolean"}
    });
    properties["item"]["description"] = json!("Stable number within this action and source. Defaults to the array position or 1. Reuse on retry.");
    properties["after"]["description"] =
        json!("Prerequisite receipts from registered operations or items in this batch. Without a dependency, separate orders can run concurrently.");
    properties["outcome"]["description"] = json!("Only the requested result for this item.");
    properties["dispatch"]["default"] = json!(Dispatch::Execute);
    properties["route"]["default"] = json!(Route::Appointed);
    properties["route"]["description"] = json!("Use appointed by default. Select leader only when the human explicitly requests direct dispatch.");
    properties["review"]["default"] = json!(Review::Policy);
    properties["require_independent"]["default"] = json!(false);
    properties["require_independent"]["description"] = json!(concat!(
        "Set true on the order producing a deliverable that needs independent verification. ",
        "Verification of its integrated candidate is part of this order. ",
        "Include the checks and any required verifier in the same outcome."
    ));
    properties["delivery"]["default"] = json!(Delivery::Policy);
    properties["delivery"]["description"] = json!(concat!(
        "policy leaves future delivery subject to a separate authorization and grants none now. ",
        "local_only confines the result to the project, blocking all later exports, ",
        "including local directories and archives, even after acceptance."
    ));
    properties["meeting_when"]["default"] = json!(MeetingWhen::None);
    if !matches!(entry, Entry::Api(_)) {
        properties["project_ref"] = reference();
        properties["project_ref"]["description"] =
            json!("Current authorized project instance reference.");
    }
    if matches!(entry, Entry::Directory) {
        properties["pending"] = reference();
        properties["pending"]["description"] =
            json!("Registered unresolved project selection. Cannot dispatch until bound.");
    }
    if technical {
        for key in ["scope", "acceptance", "verification"] {
            properties[key] = text();
        }
    }
    let mut item = closed(properties, &["outcome", "work_kind"]);
    if matches!(entry, Entry::Directory) {
        item["oneOf"] = json!([{"required":["project_ref"]},{"required":["pending"]}]);
    }
    item
}

/// Restrict the variant's keys without duplicating their definitions.
fn branch(keys: &Value, actions: &[&str], required: &[&str]) -> Value {
    let mut properties = json!({"action":{"enum":actions}});
    for key in keys.as_object().unwrap().keys() {
        properties[key] = json!({});
    }
    closed(properties, required)
}

pub fn create_schema(entry: Entry<'_>, technical: bool) -> Value {
    let mut item = item_schema(entry, technical);
    if matches!(entry, Entry::Api(_)) {
        item["properties"]["kind"] = json!({"type":"string","enum":["create"]});
        item["required"] = json!(["kind", "outcome", "work_kind"]);
        return item;
    }
    let mut single = branch(&item["properties"], &["create"], &["outcome", "work_kind"]);
    if let Some(targets) = item.get("oneOf") {
        single["oneOf"] = targets.clone();
    }
    let mut properties = item["properties"].clone();
    properties["action"] = json!({"type":"string","enum":["create"]});
    properties["items"] = json!({"type":"array","minItems":1,"items":item});
    let batch = branch(&json!({"items":{}}), &["create"], &["items"]);
    let mut schema = closed(properties, &["action"]);
    schema["oneOf"] = json!([single, batch]);
    schema
}

/// Only authorized callers should advertise actions on existing goals.
pub fn goal_schema(entry: Entry<'_>, technical: bool) -> Value {
    let mut schema = create_schema(entry, technical);
    if matches!(entry, Entry::Api(_)) {
        return schema;
    }
    let properties = &mut schema["properties"];
    let mut actions = ExistingAction::schema();
    actions["enum"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!("create"));
    properties["action"] = actions;
    properties["order_id"] = reference();
    properties["revision"] = number();
    properties["note"] = text();
    let mut keys = json!({"project_ref":{},"order_id":{},"revision":{}});
    let mut required = vec!["order_id", "revision"];
    if matches!(entry, Entry::Directory) {
        required.push("project_ref");
    }
    let variants = schema["oneOf"].as_array_mut().unwrap();
    variants.push(branch(&keys, &["publish"], &required));
    required.push("note");
    keys["note"] = json!({});
    variants.push(branch(&keys, &["accept", "rework"], &required));
    schema
}

pub fn order_schema(entry: Entry<'_>) -> Value {
    let mut properties = json!({"action":{"type":"string","enum":["create","reassign","move","priority"]},
        "item":number(),"review":Review::schema(),"project_ref":reference(),"parent":reference(),"parent_version":number(),
        "assignee_ref":reference(),"order_id":reference(),"revision":number(),"board_version":number(),
        "position":number(),"priority":{"type":"integer","minimum":0,"maximum":100},
        "outcome":text(),"scope":text(),"acceptance":text(),"work_kind":WorkKind::field_schema(),
        "write_scope":closed(json!({"mode":{"enum":["restricted","unrestricted"]},"allow":{"type":"array","items":reference()}}),&["mode"])});
    if let Entry::Bound(uid) = entry {
        if !uid.is_empty() {
            properties["project_ref"]["const"] = json!(uid);
        }
    }
    let mut schema = closed(properties, &["action"]);
    let mut variants = Vec::new();
    for (action, mut required) in [
        (
            "create",
            vec![
                "parent",
                "parent_version",
                "assignee_ref",
                "outcome",
                "scope",
                "acceptance",
                "work_kind",
            ],
        ),
        ("reassign", vec!["order_id", "revision", "assignee_ref"]),
        (
            "move",
            vec!["order_id", "revision", "board_version", "position"],
        ),
        ("priority", vec!["board_version", "priority"]),
    ] {
        if matches!(entry, Entry::Directory) {
            required.push("project_ref");
        }
        let mut keys = json!({"item":{},"project_ref":{},"review":{}});
        for k in &required {
            keys[*k] = json!({});
        }
        if action == "create" {
            keys["write_scope"] = json!({});
        }
        variants.push(branch(&keys, &[action], &required));
    }
    schema["oneOf"] = json!(variants);
    schema
}

// The secretary can prepare additional, human-reviewed board controls.
// Direct offices keep the narrower assignment schema.
pub const ORDER_CONTROLS: &[(&str, &[&str])] = &[
    ("hold", &["order"]),
    ("release", &["order"]),
    ("approve", &["order"]),
    ("retry", &["order"]),
    ("cancel", &["order"]),
    (
        "clear_queue",
        &["orders", "include_held", "include_awaiting_approval"],
    ),
    ("answer", &["order", "question_id", "answer", "choices"]),
    (
        "answer_question",
        &[
            "question_id",
            "answer",
            "choices",
            "grant_git_once",
            "grant_git_branch",
        ],
    ),
    (
        "revise",
        &["order", "outcome", "acceptance", "input_baseline"],
    ),
    ("enable", &[]),
    ("automatic", &["automatic"]),
    (
        "scope_decide",
        &["order", "scope_id", "approve", "extend_goal"],
    ),
    ("integration_retry", &["order", "integration_id"]),
];

pub fn reviewed_order_schema(native: &Value) -> Value {
    let mut schema = order_schema(Entry::Directory);
    schema["properties"]["order_id"]["description"] = json!("Exact order_id from progress for a single existing order. Never use its display title or position.");
    schema["properties"]["revision"]["description"] = json!("Order revision for move and reassign only. Reviewed board controls such as revise use board_version instead.");
    schema["properties"]["board_version"]["description"] = json!("Top-level version from this project's current progress page, distinct from an order revision.");
    for (action, fields) in ORDER_CONTROLS {
        let mut keys = json!({"project_ref":{},"board_version":{},"item":{},"note":{}});
        let mut required = vec!["project_ref", "board_version"];
        for &field in fields.iter().chain(std::iter::once(&"note")) {
            // Use the same external field as progress, move and reassign.
            let field = if field == "order" { "order_id" } else { field };
            keys[field] = json!({});
            if schema["properties"][field].is_null() {
                schema["properties"][field] = native["properties"][field].clone();
            }
            if matches!(
                field,
                "order_id"
                    | "question_id"
                    | "integration_id"
                    | "scope_id"
                    | "automatic"
                    | "approve"
            ) {
                required.push(field);
            }
        }
        schema["properties"]["action"]["enum"]
            .as_array_mut()
            .unwrap()
            .push(json!(action));
        schema["oneOf"]
            .as_array_mut()
            .unwrap()
            .push(branch(&keys, &[action], &required));
    }
    schema["properties"]["question_id"]["description"] = json!("For answer, use order.order_question.question_id from progress or attention with the exact order_id. For answer_question use the project question_id from decisions. Never substitute an order_id.");
    schema["properties"]["choices"]["description"] =
        json!("One-based positions in the current question options. Use answer for a text reply.");
    schema["properties"]["orders"]["description"] = json!("For clear_queue use one array of exact order_ids for all selected queued orders in this project. Omit only for a request covering the entire eligible queue.");
    schema
}
