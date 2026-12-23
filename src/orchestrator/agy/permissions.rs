//! AGY sends full ACP calls. Bind each approval to an active prompt and
//! discard finished calls, conflicting payloads and duplicate RPC IDs.
use super::*;
use crate::orchestrator::host::acp;
use crate::store::sha256_hex;

#[derive(Default, Debug, Clone)]
pub(super) struct Permissions {
    pub(super) prompt: String,
    seen: HashSet<String>,
    calls: HashMap<String, Option<String>>,
}

impl Permissions {
    pub(super) fn start(prompt: String) -> Self {
        Self {
            prompt,
            ..Default::default()
        }
    }

    pub(super) fn duplicate(&mut self, wire: &Value) -> bool {
        self.seen.len() >= 4096 || !self.seen.insert(wire.to_string())
    }

    // Store only a digest. AGY's pending update can repeat the original
    // arguments while the user is deciding.
    pub(super) fn observe(&mut self, update: &Value) -> bool {
        let Some(id) = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 512)
        else {
            return false;
        };
        let terminal = matches!(
            update["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        );
        let first = update["sessionUpdate"] == "tool_call";
        let digest = update
            .get("rawInput")
            .filter(|v| !v.is_null())
            .map(|v| sha256_hex(&v.to_string()));
        if let Some(saved) = self.calls.get_mut(id) {
            if terminal || first || (saved.is_some() && digest.is_some() && *saved != digest) {
                *saved = None;
                return true;
            }
        } else if self.calls.len() < 4096 {
            self.calls.insert(
                id.into(),
                if first && !terminal {
                    Some(digest.unwrap_or_default())
                } else {
                    None
                },
            );
        }
        terminal
    }

    pub(super) fn consume(&mut self, call: &Value) -> bool {
        if matches!(
            call["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            return false;
        }
        let mut inputs = ["args", "rawInput", "input"]
            .into_iter()
            .filter_map(|k| call.get(k))
            .filter(|v| !v.is_null());
        let input = inputs.next();
        if inputs.any(|v| Some(v) != input) {
            return false;
        }
        let Some(value) = call.get("toolCallId") else {
            return true;
        };
        let Some(id) = value
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 512)
        else {
            return false;
        };
        if let Some(saved) = self.calls.get_mut(id) {
            let Some(digest) = saved.take() else {
                return false;
            };
            return digest.is_empty()
                || input.is_some_and(|v| sha256_hex(&v.to_string()) == digest);
        }
        if self.calls.len() >= 4096 {
            return false;
        }
        self.calls.insert(id.into(), None);
        true
    }
}

pub(super) fn directory(call: &Value) -> Option<&str> {
    if call["name"] != "call_mcp_tool" {
        return None;
    }
    let args = ["args", "rawInput", "input"]
        .into_iter()
        .map(|k| &call[k])
        .find(|v| v.is_object())?;
    if args.as_object()?.len() != 3
        || args["ServerName"] != "agent_channel"
        || args["ToolName"] != "chat_lookup"
    {
        return None;
    }
    acp::directory(&args["Arguments"])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_agy_rejects_stale_or_conflicting_permission_details() {
        let mut state = Permissions::start("r".into());
        let args = json!({"ServerName":"agent_channel","ToolName":"chat_lookup","Arguments":{"view":"projects"}});
        let call = json!({"toolCallId":"a","name":"call_mcp_tool","args":args,"rawInput":args});
        assert_eq!(directory(&call), Some("projects"));
        let notification = json!({"toolCallId":"a","sessionUpdate":"tool_call","rawInput":args});
        assert!(!state.observe(&notification));
        assert!(!state.duplicate(&json!("r")));
        assert!(state.duplicate(&json!("r")));
        assert!(state.consume(&call));
        assert!(!state.consume(&call));
        let mut next = Permissions::start("new".into());
        next.observe(&notification);
        let mut edited = call.clone();
        edited["args"]["Arguments"]["view"] = json!("models");
        assert!(!next.consume(&edited));
        edited["rawInput"] = edited["args"].clone();
        assert!(!next.consume(&edited));
        edited["args"]["ServerName"] = json!("external");
        assert!(directory(&edited).is_none());
        assert!(next.observe(
            &json!({"toolCallId":"a","sessionUpdate":"tool_call_update","status":"completed"})
        ));
        assert!(!next.consume(&call));
    }

    #[test]
    fn native_agy_meeting_allows_only_identity_and_respects_absent_choices() {
        let mut p = json!({"toolCall":{"name":"call_mcp_tool","args":{"ServerName":"agent_channel","ToolName":"whoami"}},
             "options":[{"kind":"allow_once","optionId":"offer-1"},{"kind":"reject_once","optionId":"offer-2"}]});
        assert!(AgyHost::permission_allowed(
            HostRole::Captain,
            None,
            &p,
            false,
            true
        ));
        p["toolCall"]["args"]["ToolName"] = json!("chat_lookup");
        assert!(!AgyHost::permission_allowed(
            HostRole::Captain,
            None,
            &p,
            false,
            true
        ));
        p["toolCall"] = json!({"name":"write_file","kind":"edit"});
        assert!(!AgyHost::permission_allowed(
            HostRole::Captain,
            None,
            &p,
            false,
            false
        ));
        assert_eq!(acp::outcome(&p, false)["optionId"], "offer-2");
        p["options"] = json!([{"kind":"allow_always","optionId":"forever"}]);
        assert_eq!(acp::outcome(&p, true)["outcome"], "cancelled");
    }
}
