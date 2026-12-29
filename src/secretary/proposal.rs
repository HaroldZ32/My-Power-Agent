//! Typed staffing constraints. Only a local review can approve a change.
//! Conversation bodies are retained for display and never select an object.
pub mod interpret;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Intent {
    pub count: Option<usize>,
    pub leader: bool,
    pub create: bool,
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub source: Option<String>,
    pub change: bool,
    pub all_members: bool,
    pub shortage: bool,
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

impl Intent {
    pub(crate) fn valid(&self) -> bool {
        let selectors = usize::from(self.agent_id.is_some())
            + usize::from(self.name.is_some())
            + usize::from(self.names.is_some())
            + usize::from(self.all_members);
        selectors <= 1
            && self
                .count
                .is_none_or(|n| (n > 0 || self.leader) && i64::try_from(n).is_ok())
            && (!self.create
                || !(self.change
                    || self.all_members
                    || self.agent_id.is_some()
                    || self.names.is_some()))
            && (!self.change || !self.shortage)
            && (!self.all_members || self.change)
            && self
                .harness
                .as_deref()
                .is_none_or(|h| matches!(h, "pi" | "codex" | "dsh" | "agy"))
            && self.name.as_deref().is_none_or(label)
            && self
                .names
                .as_ref()
                .is_none_or(|names| !names.is_empty() && names.iter().all(|name| label(name)))
            && self.agent_id.as_ref().is_none_or(|id| {
                !id.is_empty() && id.len() <= 32 && id.bytes().all(|x| x.is_ascii_digit())
            })
            && [&self.source, &self.effort, &self.model]
                .into_iter()
                .flatten()
                .all(|key| {
                    label(key)
                        && !key.starts_with(['-', '/', '.'])
                        && !key.contains("..")
                        && key
                            .chars()
                            .all(|c| c.is_alphanumeric() || "-._/:+ ".contains(c))
                })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Turn {
    Inspect,
    Progress {
        name: Option<String>,
        agent_id: Option<String>,
        attention: bool,
    },
    Edit(Intent),
    Pick(serde_json::Value),
    Undo,
    Cancel,
    Refresh,
}
