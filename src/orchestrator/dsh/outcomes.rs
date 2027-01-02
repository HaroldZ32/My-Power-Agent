//! DSH ACP sends a native tool identity at start, then only an ID and
//! structured content at completion. Keep this bookkeeping separate from
//! one-shot permissions and from the abbreviated IDs in turn history.
use serde_json::Value;
use std::collections::{hash_map::Entry, HashMap};

const UNKNOWN: &str = "tool";

#[derive(Debug, Clone, Default)]
pub(super) struct Calls {
    // Scoped to this DSH session. Keep tombstones for duplicate starts,
    // out-of-order updates and IDs reused by a later prompt.
    calls: HashMap<String, Option<(String, &'static str)>>,
}

fn consistent(update: &Value, name: &str) -> bool {
    ["title", "name", "toolName", "tool"]
        .into_iter()
        .all(|key| update.get(key).is_none_or(|n| n == name))
}

fn valid(frame: &Value, update: &Value) -> bool {
    frame.get("id").is_none()
        && frame.get("result").is_none()
        && frame.get("error").is_none()
        && frame["params"].get("error").is_none()
        && update.get("error").is_none()
        && update.get("isError").is_none_or(|v| v == false)
        && ["exitCode", "exit_code"]
            .into_iter()
            .all(|k| update.get(k).is_none_or(|v| v == 0))
}

fn identity(update: &Value) -> Option<&'static str> {
    // DSH 0.3.0-rc.5 emits the exact registered name as title. Never
    // extract a tool from a descriptive label, arguments or result text.
    let name = update["title"]
        .as_str()
        .or_else(|| update["name"].as_str())?;
    [
        "bash",
        "read",
        "grep",
        "search",
        "test",
        "read_file",
        "shell",
        "exec_command",
        "commandExecution",
    ]
    .into_iter()
    .find(|n| *n == name && consistent(update, n))
}

impl Calls {
    pub(super) fn observe(&mut self, request: &str, frame: &Value) -> &'static str {
        self.result(request, frame).unwrap_or(UNKNOWN)
    }

    fn result(&mut self, request: &str, frame: &Value) -> Option<&'static str> {
        let update = &frame["params"]["update"];
        let id = update["toolCallId"]
            .as_str()
            .filter(|id| !id.trim().is_empty() && id.len() <= 512)?;
        let full = self.calls.len() >= 4096;
        let first = update["sessionUpdate"] == "tool_call";
        let status = update["status"].as_str();
        let slot = match self.calls.entry(id.to_owned()) {
            Entry::Vacant(e) if !full => e.insert(None),
            Entry::Occupied(e) if first => {
                *e.into_mut() = None;
                return None;
            }
            Entry::Occupied(e) => e.into_mut(),
            _ => return None,
        };
        if !valid(frame, update) {
            *slot = None;
            return None;
        }
        let name = if first {
            identity(update)?
        } else {
            let (original, name) = slot.take()?;
            if original != request || !consistent(update, name) {
                return None;
            }
            name
        };
        match status {
            Some("pending" | "in_progress" | "inProgress") => {
                *slot = Some((request.to_owned(), name));
                None
            }
            Some("completed")
                if update["content"][0]["type"] == "content"
                    && update["content"][0]["content"]["type"] == "text"
                    && update["content"][0]["content"]["text"].is_string() =>
            {
                Some(name)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::{host::HostEvent, liveness, turn_memory};
    use serde_json::json;

    fn frame(id: &str, start: Option<&str>) -> Value {
        let update = if let Some(name) = start {
            json!({"sessionUpdate":"tool_call","toolCallId":id,"kind":"other",
                   "title":name,"status":"in_progress","rawInput":{}})
        } else {
            json!({"sessionUpdate":"tool_call_update","toolCallId":id,
               "status":"completed","content":[{"type":"content","content":{"type":"text","text":"491"}}]})
        };
        json!({"method":"session/update","params":{"sessionId":"s","update":update}})
    }

    fn evidence(calls: &mut Calls, request: &str, value: &Value) -> Option<String> {
        let name = calls.observe(request, value);
        let event = turn_memory::tool_update("s", &value["params"]["update"], Some(name))?;
        let HostEvent::ToolUpdate {
            tool_name,
            status,
            observation,
            ..
        } = event
        else {
            unreachable!()
        };
        liveness::evidence(&tool_name, &status, &observation)
    }

    #[test]
    fn dsh_outcomes_preserve_full_ids_across_interleaved_calls_and_dedup_by_output() {
        let mut calls = Calls::default();
        let base = "a".repeat(120);
        let (a, b) = (format!("{base}1"), format!("{base}2"));
        for (id, name) in [(&a, "read"), (&b, "bash")] {
            assert!(evidence(&mut calls, "1", &frame(id, Some(name))).is_none());
        }
        assert_eq!(calls.observe("1", &frame(&b, None)), "bash");
        let result = frame(&a, None);
        let key = evidence(&mut calls, "1", &result).unwrap();
        assert_eq!(
            Some(key.clone()),
            liveness::evidence("read", "completed", "491")
        );
        assert!(evidence(&mut calls, "1", &result).is_none());
        calls.observe("1", &frame("z", Some("bash")));
        assert_eq!(evidence(&mut calls, "1", &frame("z", None)), Some(key));
    }

    #[test]
    fn dsh_outcomes_reject_incomplete_mismatched_and_unsuccessful_results() {
        for mutation in [
            json!({"status":"failed"}),
            json!({"status":"in_progress"}),
            json!({"status":"unknown"}),
            json!({"title":"read"}),
            json!({"toolName":"read"}),
            json!({"isError":true}),
            json!({"exitCode":2}),
            json!({"error":{}}),
            json!({"exitCode":0,"content":[]}),
            json!({"content":[{"type":"content","content":{"type":"text","text":"  "}}]}),
            json!({"content":[{"type":"content","content":{"type":"text","text":"exit code 0"}}]}),
            json!({"content":[{"type":"content","content":{"type":"image","text":"491"}}]}),
        ] {
            let mut calls = Calls::default();
            calls.observe("1", &frame("k", Some("bash")));
            let mut result = frame("k", None);
            result["params"]["update"]
                .as_object_mut()
                .unwrap()
                .extend(mutation.as_object().unwrap().clone());
            assert!(evidence(&mut calls, "1", &result).is_none(), "{mutation}");
        }
    }

    #[test]
    fn dsh_outcomes_reject_reuse_unknown_tools_and_other_sessions_or_requests() {
        let start = frame("k", Some("bash"));
        let mut calls = Calls::default();
        let mut result = frame("k", None);
        result["params"]["update"]["name"] = json!("bash");
        calls.observe("first", &start);
        assert!(evidence(&mut Calls::default(), "first", &result).is_none());
        assert!(evidence(&mut calls, "next", &result).is_none());
        calls.observe("next", &start);
        assert!(evidence(&mut calls, "next", &result).is_none());
        for name in [
            "bash -c",
            "apply_patch",
            "mcp__agent_channel__project_work",
            "",
        ] {
            let mut calls = Calls::default();
            calls.observe("1", &frame("k", Some(name)));
            assert!(evidence(&mut calls, "1", &frame("k", None)).is_none());
        }
        let mut calls = Calls::default();
        calls.observe("1", &start);
        calls.observe("1", &start);
        assert!(evidence(&mut calls, "1", &result).is_none());
    }
}
