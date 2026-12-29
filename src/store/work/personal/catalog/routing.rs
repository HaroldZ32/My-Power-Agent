//! Only routine dispatch operations are discoverable from a direct office
//! conversation. The live appointment and every concrete target are checked
//! again by the store when the call arrives and when the plan is applied.
use super::*;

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
                "require_independent":{"type":"boolean"},"write_paths":paths}),false),
        mcp_tool("chat_order",
            "Schedule work within this team's existing membership. Keep a named owner. Use an existing parent for a subtask. Never change appointments, scope or publication settings.",
            &["project","action"],
            json!({"project":target,"action":{"type":"string","enum":["create","reassign","move","priority"]},
                "order":{"type":"string"},"parent":{"type":"string"},"owner":{"type":"string"},
                "priority":{"type":"integer","minimum":0,"maximum":100},"position":{"type":"integer","minimum":1},
                "outcome":outcome,"write_paths":paths,"note":{"type":"string"}}),false)
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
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
