use super::*;
use crate::memory::config::tokens::MARGIN;
use std::ops::Range;

#[derive(Clone, Copy)]
pub(in crate::memory) enum Kind<'a> {
    L1,
    L2,
    Skills,
    Summary(&'a str),
}

pub(in crate::memory) fn estimate(cfg: &LlmConfig, system: &str, user_bytes: usize) -> u64 {
    // No tokenizer is installed. Count UTF-8 bytes including serialized
    // records, field names, instructions and options, then reserve framing.
    (system.len() + user_bytes + cfg.model.len() + json!(cfg.extra_body).to_string().len()) as u64
        + 64
}

impl Kind<'_> {
    pub(in crate::memory) fn label(self) -> &'static str {
        match self {
            Self::L1 => "l1_to_l2",
            Self::L2 => "l2_to_l3",
            Self::Skills => "skills",
            Self::Summary(_) => "task_summary",
        }
    }
    fn header(self) -> (&'static str, String) {
        match self {
            Self::L1=>("You are MemOS L1->L2 Policy Distiller. Analyze raw episodic L1 traces for a single agent and extract reusable L2 policies, behavioral rules, user/task preferences, and sub-task strategies. Return ONLY valid JSON matching: {\"memories\":[{\"title\":\"...\",\"content\":\"...\",\"tags\":[\"...\"],\"importance\":0.8,\"source_ids\":[1,2]}]}. Cite all supplied IDs across the results. Use only the supplied IDs.", "Distill these L1 traces into concise L2 policies:\n".into()),
            Self::L2=>("You are MemOS L2->L3 World Model & Skill Crystallizer. Synthesize L2 policies into compressed L3 world models, environmental invariants, and crystallized reusable skills for this agent. Return ONLY valid JSON matching: {\"memories\":[{\"title\":\"...\",\"content\":\"...\",\"tags\":[\"...\"],\"importance\":0.9,\"source_ids\":[3,4]}]}. Cite all supplied IDs across the results. Use only the supplied IDs.", "Synthesize these L2 policies into L3 world models / crystallized skills:\n".into()),
            Self::Skills=>("You are MemOS Skill Crystallizer. Convert validated L2 policies and L3 world models into reusable callable procedural Skills. Return ONLY valid JSON: {\"skills\":[{\"slug\":\"kebab-case-id\",\"name\":\"...\",\"description\":\"...\",\"invocation_guide\":\"When and how to invoke\",\"procedure\":[\"Step 1\",\"Step 2\"],\"tags\":[\"...\"],\"quality_score\":0.9,\"source_memory_ids\":[1,2]}]}. Cite all supplied IDs across the results.", "Crystallize reusable skills from these L2/L3 memories:\n".into()),
            Self::Summary(task_id)=>("You are MemOS Task Summarizer. Compile a structured task summary from chronological L1 conversation/action traces. Return ONLY valid JSON: {\"title\":\"...\",\"goal\":\"...\",\"summary\":\"...\",\"key_steps\":[\"...\"],\"outcome\":\"...\",\"artifacts\":[\"file/or/url\"],\"tags\":[\"...\"]}.", format!("Summarize task '{task_id}' from these traces:\n")),
        }
    }
    fn record(self, m: &MemoryItem) -> String {
        let mut row = json!({"id":m.id,"title":m.title,"content":m.content,"tags":m.tags});
        match self {
            Self::Summary(_) => {}
            Self::L1 | Self::L2 => {
                row["importance"] = json!(m.importance);
                row["value_score"] = json!(m.value_score);
            }
            Self::Skills => {
                row["tier"] = json!(m.tier.as_str());
                row["value_score"] = json!(m.value_score);
            }
        }
        row.to_string()
    }
    pub(super) fn prompt(self, items: &[MemoryItem]) -> (&'static str, String) {
        let (system, prefix) = self.header();
        let rows = items
            .iter()
            .map(|m| self.record(m))
            .collect::<Vec<_>>()
            .join(",");
        (system, format!("{prefix}[{rows}]"))
    }

    // Plan the full job before sending anything. A bad record or a budget
    // violation later in the input must not trigger a paid prefix.
    pub(in crate::memory) fn plan(
        self,
        cfg: &LlmConfig,
        items: &[MemoryItem],
    ) -> MemoryResult<Vec<Range<usize>>> {
        let (system, prefix) = self.header();
        let empty = estimate(cfg, system, prefix.len() + 2);
        let cost = |tokens: u64| {
            cfg.limits
                .output(tokens, cfg.max_tokens, cfg.budget.automatic)
                .map(|output| tokens + u64::from(MARGIN) + u64::from(output))
        };
        let fail = |code: &str, i: usize| {
            MemoryError::External(format!(
                "{code}: source {}. No batches sent. Unprocessed sources {:?}",
                items[i].id,
                items.iter().map(|m| m.id).collect::<Vec<_>>()
            ))
        };
        let mut groups = vec![];
        let mut start = 0;
        let mut size = empty;
        let mut total = 0;
        for (i, item) in items.iter().enumerate() {
            let bytes = self.record(item).len() as u64;
            let expanded = size + bytes + u64::from(start != i);
            if cost(expanded).is_err() && start != i {
                total += cost(size).map_err(|code| fail(code, start))?;
                groups.push(start..i);
                if groups.len() >= cfg.budget.max_batches as usize {
                    return Err(fail("batch_limit", i));
                }
                start = i;
                size = empty + bytes;
            } else {
                size = expanded;
            }
            let next = cost(size).map_err(|code| fail(code, i))?;
            // An unknown window does not imply any per-request output cap.
            // Only a split job gets a default aggregate spending limit.
            let max = cfg
                .budget
                .max_total_tokens
                .or_else(|| (!groups.is_empty()).then_some(1_048_576));
            if max.is_some_and(|limit| total + next > limit) {
                return Err(fail("total_token_budget", i));
            }
        }
        if start < items.len() {
            groups.push(start..items.len());
        }
        Ok(groups)
    }

    pub(in crate::memory) fn digest(self, cfg: &LlmConfig, items: &[MemoryItem]) -> String {
        use sha2::{Digest, Sha256};
        let (system, header) = self.header();
        let mut h = Sha256::new();
        // The credential never enters the journal or its key. The caller's
        // private database already scopes these inputs to one identity.
        h.update(
            json!([
                self.label(),
                system,
                header,
                cfg.protocol,
                cfg.output_policy,
                cfg.model,
                cfg.provider,
                cfg.endpoint(),
                cfg.extra_body,
                cfg.temperature,
                cfg.send_temperature,
                cfg.max_tokens,
                cfg.limits,
                cfg.budget
            ])
            .to_string(),
        );
        for item in items {
            h.update([0]);
            h.update(self.record(item));
        }
        hex::encode(h.finalize())
    }
}
