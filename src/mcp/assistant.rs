//! Build the model-visible directory from a fresh mailbox decision on
//! every tools/list. The channel independently authorizes each invocation.
use super::*;
use agent_channel::store::action::{create_schema, Entry};

fn operation(kind: &str, mut fields: Value) -> Value {
    fields["kind"] = json!({"type":"string","enum":[kind]});
    let required: Vec<_> = fields.as_object().unwrap().keys().collect();
    json!({"type":"object","properties":fields,"required":required,"additionalProperties":false})
}

pub(super) fn directory(limits: &Value) -> Vec<Value> {
    if limits["ok"] != true {
        return vec![];
    }
    let mut list = vec![tool(
        "whoami",
        "Identify this isolated project assistant.",
        &[],
        json!({}),
        true,
    )];
    if limits["lookup"] == true {
        list.push(tool(
            "project_lookup",
            "Read authorized work progress or current appointments for this project only.",
            &["view"],
            json!({"view":{"type":"string","enum":["progress","roster"]}}),
            true,
        ));
    }
    if limits["propose"] == true {
        let allowed = |kind: &str| {
            limits["allowed"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == kind))
        };
        let mut choices = Vec::new();
        let reference = json!({"type":"string","minLength":1});
        let version = json!({"type":"integer","minimum":1});
        let revision = json!({"type":"integer","minimum":0});
        if allowed("create") {
            choices.push(create_schema(Entry::Api(""), true));
        }
        if allowed("answer") {
            choices.push(operation(
                "answer",
                json!({"order_id":reference,"order_version":version,"note":reference}),
            ));
            choices.push(operation(
                "answer",
                json!({"question_id":reference,"revision":version,"note":reference}),
            ));
        }
        if allowed("move") {
            choices.push(operation("move",json!({"order_id":reference,"order_version":version,"board_version":revision,"position":version})));
        }
        if allowed("rework") {
            choices.push(operation(
                "rework",
                json!({"order_id":reference,"submission_version":version,"note":reference}),
            ));
        }
        if allowed("automatic") {
            choices.push(operation(
                "automatic",
                json!({"expected_version":revision,"on":{"type":"boolean"}}),
            ));
        }
        if !choices.is_empty() {
            let mut proposal=tool("project_propose","Prepare a project action preview for the operator. No approval or execution. Supply an observed revision for an existing object.",&["operation"],json!({"operation":{"type":"object","oneOf":choices}}),false);
            proposal["annotations"]["idempotentHint"] = json!(false);
            list.push(proposal);
        }
    }
    list
}

// Never expose the unrestricted channel directory when the capability
// exchange is unavailable. This static maximum is for argument routing.
pub(super) fn maximum() -> Vec<Value> {
    directory(
        &json!({"ok":true,"lookup":true,"propose":true,"allowed":["create","answer","move","rework","automatic"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_assistant_discovery_is_closed_and_filters_each_operation() {
        assert!(directory(&Value::Null).is_empty());
        let limited = directory(&json!({"ok":true,"lookup":true}));
        assert_eq!(limited.len(), 2);
        let denied = directory(&json!({"ok":false,"propose":true,"allowed":["move"]}));
        assert!(denied.is_empty());
        let selected = directory(
            &json!({"ok":true,"lookup":true,"propose":true,"allowed":["move","unauthorized"]}),
        );
        assert_eq!(selected.len(), 3);
        let cases = selected[2]["inputSchema"]["properties"]["operation"]["oneOf"]
            .as_array()
            .unwrap();
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0]["properties"]["kind"]["enum"], json!(["move"]));
        assert_eq!(cases[0]["additionalProperties"], false);
        let available = tools_for_env(
            Some("project_assistant"),
            true,
            true,
            true,
            true,
            true,
            true,
        );
        let names: Vec<_> = available
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["whoami", "project_lookup", "project_propose"]);
        let create = &available[2]["inputSchema"]["properties"]["operation"]["oneOf"][0];
        assert_eq!(create["properties"]["kind"]["enum"], json!(["create"]));
        for k in [
            "project",
            "project_ref",
            "device",
            "token",
            "issuer",
            "review_id",
            "pending",
        ] {
            assert!(create["properties"].get(k).is_none());
        }
    }
}
