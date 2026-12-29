//! Only routine dispatch operations are discoverable from a direct office
//! conversation. The live appointment and every concrete target are checked
//! again by the store when the call arrives and when the plan is applied.
use super::*;

pub(super) fn queue_position() -> Value {
    json!({"type":"integer","minimum":1,
        "description":"One-based position in the project's current queue. The last position depends on the live board length."})
}

pub(super) fn goal_paths() -> Value {
    json!({"type":"array","items":{"type":"string"},
        "description":"A binding limit for the whole goal. Set only for an explicit user restriction on which files may change. A source file mentioned as context is not a limit. When related files such as tests are unspecified, omit this field and keep the full request in outcome. The Leader will inspect and plan within project permissions."})
}

pub(super) fn tools() -> [Value; 2] {
    let target =
        json!({"type":"string","description":"A project unambiguously identified by the human."});
    let item = json!({"type":"integer","minimum":1,
        "description":"One-based number of an explicitly independent deliverable in the original human message."});
    let outcome = json!({"type":"string","description":"The requested outcome in the user's language. The project leader plans the work."});
    let paths = json!({"type":"array","items":{"type":"string"},
        "description":"Preserve explicit human path restrictions. Omit unknown technical details."});
    [
        mcp_tool("chat_goal",
            "Dispatch one authenticated request to the current project leader. Provide the human goal and constraints. Use a draft or hold only when requested. An order receipt confirms dispatch, not completion.",
            &["project","action","outcome"],
            json!({"project":target,"action":{"type":"string","enum":["create"]},"item":item,
                "outcome":outcome,"work_kind":{"type":"string","enum":["change","read_only"]},
                "dispatch":{"type":"string","enum":["register","execute","hold"]},
                "require_independent":{"type":"boolean"},"write_paths":goal_paths()}),false),
        mcp_tool("chat_order",
            "Schedule work within this team's existing membership. Keep a named owner. Use an existing parent for a subtask. Never change appointments, scope or publication settings.",
            &["project","action"],
            json!({"project":target,"action":{"type":"string","enum":["create","reassign","move","priority"]},
                "order":{"type":"string"},"parent":{"type":"string"},"owner":{"type":"string"},
                "priority":{"type":"integer","minimum":0,"maximum":100},"position":queue_position(),
                "outcome":outcome,"write_paths":paths,"note":{"type":"string"}}),false)
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v05_goal_paths_have_the_same_optional_restriction_in_both_chats() {
        let schema = |role| {
            let tools = personal_chat_tools(role, true, true);
            let goal = tools.iter().find(|t| t["name"] == "chat_goal").unwrap();
            let input = &goal["inputSchema"];
            assert!(!input["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "write_paths"));
            input["properties"]["write_paths"].clone()
        };
        let sec = schema("personal_secretary");
        assert_eq!(sec, schema("personal_dispatch"));
        let help = sec["description"].as_str().unwrap();
        assert!(
            help.contains("explicit") && help.contains("tests"),
            "{help}"
        );
    }

    #[test]
    fn office_chat_has_no_general_administrative_capability() {
        let active = personal_chat_tools("personal_dispatch", true, true);
        let names: Vec<_> = active.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            names,
            ["chat_goal", "chat_order", "chat_lookup", "chat_question"]
        );
        assert_eq!(
            active[0]["inputSchema"]["properties"]["dispatch"]["enum"],
            json!(["register", "execute", "hold"])
        );
        for tool in active.iter().take(2) {
            let props = &tool["inputSchema"]["properties"];
            for banned in [
                "approval",
                "auth",
                "automatic",
                "secretary_selection",
                "scope",
                "acceptance",
                "verification",
                "people",
                "days",
                "max_calls",
                "minutes",
                "account",
                "profile",
            ] {
                assert!(props.get(banned).is_none(), "{banned}");
            }
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        }
        assert_eq!(
            personal_chat_tools("personal_dispatch", true, false),
            personal_chat_tools("personal", true, false)
        );
        assert!(personal_chat_tools("personal_dispatch", false, true).is_empty());
        assert_eq!(personal_chat_tools("personal", true, true).len(), 2);
    }
}
