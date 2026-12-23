use super::{DshSessionState, HostRole};
use crate::orchestrator::host::acp;
use crate::orchestrator::host::evaluate_tool_approval;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

// One prompt can have several concurrent tools. Retain consumed IDs until
// that prompt ends so a second update cannot re-open a one-shot decision.
#[derive(Debug, Clone, Default)]
pub(super) struct Permissions {
    pub request: String,
    calls: HashMap<String, Option<String>>,
    directories: HashMap<String, String>,
    seen: HashSet<String>,
}

fn field(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 512)
}

fn name(call: &Value) -> Option<&str> {
    match (call.get("name"), call.get("title")) {
        (Some(n), Some(t)) if n != t => None,
        (Some(n), _) | (_, Some(n)) => field(n),
        _ => None,
    }
}

impl Permissions {
    pub fn start(request: String) -> Self {
        Self {
            request,
            ..Default::default()
        }
    }

    pub fn duplicate(&mut self, wire: &Value) -> bool {
        self.seen.len() >= 4096 || !self.seen.insert(wire.to_string())
    }

    // Never infer access from a plain ID or a caller's display title.
    pub fn directory(&self, call: &Value) -> Option<String> {
        let id = field(&call["toolCallId"])?;
        self.calls.get(id)?.as_deref()?;
        self.directories.get(id).cloned()
    }

    // A DSH 0.2.2-rc.5 request only contains toolCallId. Its title
    // arrives in an earlier tool_call notification on this same stream.
    // A terminal or conflicting update invalidates outstanding requests.
    pub fn observe(&mut self, update: &Value) -> bool {
        let Some(id) = field(&update["toolCallId"]) else {
            return false;
        };
        let finished = matches!(
            update["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        );
        if let Some(saved) = self.calls.get_mut(id) {
            if finished
                || update["sessionUpdate"] == "tool_call"
                || ((update.get("name").is_some() || update.get("title").is_some())
                    && saved.as_deref() != name(update))
                || (update.get("rawInput").is_some()
                    && self.directories.get(id).is_some_and(|view| {
                        acp::directory(&update["rawInput"]) != Some(view.as_str())
                    }))
            {
                *saved = None;
                self.directories.remove(id);
                return true;
            }
        } else if self.calls.len() < 4096 {
            let tool = if !finished && update["sessionUpdate"] == "tool_call" {
                name(update).map(str::to_owned)
            } else {
                None
            };
            if tool.as_deref() == Some("mcp__agent_channel__chat_lookup") {
                if let Some(view) = acp::directory(&update["rawInput"]) {
                    self.directories.insert(id.to_owned(), view.into());
                }
            }
            self.calls.insert(id.to_owned(), tool);
        }
        false
    }

    fn consume(&mut self, call: &Value) -> Option<String> {
        let Some(id) = call.get("toolCallId") else {
            return name(call).map(str::to_owned);
        };
        let id = field(id)?;
        if let Some(saved) = self.calls.get_mut(id) {
            let tool = saved.take()?;
            if let Some(view) = self.directories.get(id) {
                if call.get("rawInput").is_some()
                    && acp::directory(&call["rawInput"]) != Some(view.as_str())
                {
                    return None;
                }
            }
            if (call.get("name").is_some() || call.get("title").is_some())
                && name(call) != Some(&tool)
            {
                return None;
            }
            return Some(tool);
        }
        if self.calls.len() >= 4096 {
            return None;
        }
        self.calls.insert(id.to_owned(), None);
        // Some ACP implementations send the full call inline.
        name(call).map(str::to_owned)
    }
}

impl DshSessionState {
    pub(super) fn active_for(&self, external: &str, role: HostRole) -> bool {
        self.turn_active
            && !self.cancelled_by_host
            && self.meta.role == role
            && self.meta.external_session_id.as_deref() == Some(external)
    }

    pub(super) fn approve(&mut self, call: &Value, native_member: bool) -> bool {
        self.permissions.consume(call).is_some_and(|tool| {
            native_member
                || evaluate_tool_approval(self.meta.role, self.meta.subagent_role, &tool)
                    .is_allowed()
        })
    }
}

pub(super) fn outcome(params: &Value, allow: bool) -> Value {
    if params.get("options").is_none() && name(&params["toolCall"]).is_some() {
        // Older named DSH calls documented these two fixed IDs.
        return json!({"outcome":"selected","optionId":if allow {"allow-once"} else {"reject-once"}});
    }
    acp::outcome(params, allow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_dsh_id_only_needs_one_live_notification_and_exact_arguments() {
        let mut pending = Permissions::start("old".into());
        let call = json!({"toolCallId":"shared"});
        let update = json!({"sessionUpdate":"tool_call","toolCallId":"shared","title":"mcp__agent_channel__chat_lookup","rawInput":{"view":"people"}});
        assert!(pending.directory(&call).is_none());
        assert!(!pending.observe(&update));
        assert_eq!(pending.directory(&call).as_deref(), Some("people"));
        assert!(!pending.duplicate(&json!(37)));
        assert!(pending.duplicate(&json!(37)));
        assert_eq!(
            pending.consume(&call).as_deref(),
            Some("mcp__agent_channel__chat_lookup")
        );
        assert!(pending.consume(&call).is_none() && pending.directory(&call).is_none());
        assert!(pending.observe(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"shared","status":"failed"})
        ));
        let mut next = Permissions::start("next".into());
        assert!(!next.duplicate(&json!(37)));
        assert!(next.directory(&call).is_none() && next.consume(&call).is_none());
        assert!(next.observe(&update));
        assert!(next.directory(&call).is_none());
        let mut changed = Permissions::start("changed".into());
        changed.observe(&update);
        assert!(changed
            .consume(&json!({"toolCallId":"shared","rawInput":{"view":"models"}}))
            .is_none());
    }

    #[test]
    fn one_shot_calls_expire_on_finish_conflicts_and_turn_changes() {
        let mut permissions = Permissions::start("u:1".into());
        let call = json!({"toolCallId":"id"});
        let open = json!({"sessionUpdate":"tool_call","toolCallId":"id","title":"read_file"});
        permissions.observe(&open);
        permissions.observe(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"id","status":"completed"}),
        );
        assert_eq!(permissions.consume(&call), None);
        permissions.observe(&open);
        assert_eq!(permissions.consume(&call), None);
        let mut next = Permissions::start("u:2".into());
        next.observe(&open);
        assert_eq!(
            next.consume(&json!({"toolCallId":"id","title":"write_file"})),
            None
        );
        assert_eq!(next.consume(&call), None);
        next.observe(&json!({"sessionUpdate":"tool_call","toolCallId":"late","title":"read_file"}));
        let mut resumed = Permissions::start("u:3".into());
        assert_eq!(resumed.consume(&json!({"toolCallId":"late"})), None);
        assert_eq!(
            resumed.consume(&json!({"title":"read_file", "name":"write_file"})),
            None
        );
    }

    #[test]
    fn unoffered_or_ambiguous_options_never_grant_access() {
        for params in [
            json!({"options":[]}),
            json!({"options":[{"kind":"allow_always","optionId":"always"}]}),
            json!({"options":[{"kind":"allow_once","optionId":"same"},{"kind":"reject_once","optionId":"same"}]}),
            json!({"options":[{"kind":"reject_once","optionId":"allow-once"}]}),
        ] {
            for allow in [false, true] {
                assert_eq!(outcome(&params, allow), json!({"outcome":"cancelled"}));
            }
        }
    }
}
