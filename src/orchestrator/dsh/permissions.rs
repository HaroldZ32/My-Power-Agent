use super::{DshSessionState, HostRole};
use crate::orchestrator::host::evaluate_tool_approval;
use serde_json::{json, Value};
use std::collections::HashMap;

// One prompt can have several concurrent tools. Retain consumed IDs until
// that prompt ends so a second update cannot re-open a one-shot decision.
#[derive(Debug, Clone, Default)]
pub(super) struct Permissions {
    pub request: String,
    calls: HashMap<String, Option<String>>,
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
            calls: HashMap::new(),
        }
    }

    // A DSH 0.2.2-rc.5 request only contains toolCallId. Its title
    // arrives in an earlier tool_call notification on this same stream.
    pub fn observe(&mut self, update: &Value) {
        let Some(id) = field(&update["toolCallId"]) else {
            return;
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
            {
                *saved = None;
            }
        } else if self.calls.len() < 4096 {
            let tool = if !finished && update["sessionUpdate"] == "tool_call" {
                name(update).map(str::to_owned)
            } else {
                None
            };
            self.calls.insert(id.to_owned(), tool);
        }
    }

    fn consume(&mut self, call: &Value) -> Option<String> {
        let Some(id) = call.get("toolCallId") else {
            return name(call).map(str::to_owned);
        };
        let id = field(id)?;
        if let Some(saved) = self.calls.get_mut(id) {
            let tool = saved.take()?;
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
    let kind = if allow { "allow_once" } else { "reject_once" };
    let id = match params.get("options") {
        // Older named calls used the fixed DSH pair without sending options.
        None if name(&params["toolCall"]).is_some() => {
            Some(if allow { "allow-once" } else { "reject-once" })
        }
        Some(Value::Array(choices)) => choices
            .iter()
            .find(|c| c["kind"] == kind)
            .and_then(|c| field(&c["optionId"]))
            .filter(|id| choices.iter().filter(|c| c["optionId"] == *id).count() == 1)
            .filter(|id| allow || !matches!(*id, "allow-once" | "allow_once")),
        _ => None,
    };
    match id {
        Some(id) => json!({"outcome":"selected","optionId":id}),
        None => json!({"outcome":"cancelled"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
