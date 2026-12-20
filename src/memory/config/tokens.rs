//! A catalog limit and a requested budget have different semantics. Keep an
//! independent input cap distinct from a shared context window.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MARGIN: u32 = 512;
pub const MIN_OUTPUT: u32 = 64;
pub const RECOMMENDED: u32 = 2048;

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TokenLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<LimitSource>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitSource {
    ModelList,
    Manual,
}

impl TokenLimits {
    pub fn unknown(&self) -> bool {
        self.max_input_tokens.is_none()
            && self.context_window.is_none()
            && self.max_output_tokens.is_none()
    }
    pub(crate) fn from_model(row: &Value) -> Self {
        // Accept only unambiguous positive integer fields. Names, prices,
        // token usage, and max_tokens are not evidence of context length.
        let read = |k: &str| {
            row[k]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
        };
        let mut limits = Self {
            max_input_tokens: read("max_input_tokens"),
            context_window: read("context_window"),
            max_output_tokens: read("max_output_tokens"),
            source: None,
        };
        if !limits.unknown() {
            limits.source = Some(LimitSource::ModelList);
        }
        limits
    }
    pub fn suggested(&self) -> u32 {
        self.max_output_tokens
            .unwrap_or(u32::MAX)
            .min(RECOMMENDED)
            .min(
                self.context_window
                    .unwrap_or(u32::MAX)
                    .saturating_sub(MARGIN),
            )
    }
    pub fn output(&self, input: u64, requested: u32, automatic: bool) -> Result<u32, &'static str> {
        let padded = input.saturating_add(MARGIN.into());
        if self.max_input_tokens.is_some_and(|n| padded > n as u64) {
            return Err("input_too_long");
        }
        let mut available = self.max_output_tokens.unwrap_or(u32::MAX);
        if let Some(total) = self.context_window {
            let left = (total as u64).saturating_sub(padded) as u32;
            if left < MIN_OUTPUT {
                return Err("input_too_long");
            }
            available = available.min(left);
        }
        if requested < MIN_OUTPUT || available < MIN_OUTPUT || !automatic && requested > available {
            return Err("output_limit");
        }
        Ok(if automatic {
            requested.min(available).min(RECOMMENDED)
        } else {
            requested
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TokenBudget {
    pub automatic: bool,
    pub max_batches: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_total_tokens: Option<u64>,
}
impl Default for TokenBudget {
    fn default() -> Self {
        Self {
            automatic: false,
            max_batches: 16,
            max_total_tokens: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn separate_input_and_joint_limits_are_not_interchangeable() {
        let shared =
            TokenLimits::from_model(&json!({"context_window":32768,"max_output_tokens":8192}));
        assert_eq!(shared.output(30_000, 4096, false), Err("output_limit"));
        assert_eq!(shared.output(30_000, 4096, true), Ok(2048));
        assert_eq!(shared.output(30_000, 2256, false), Ok(2256));
        assert_eq!(shared.output(32_700, 64, false), Err("input_too_long"));
        let separate =
            TokenLimits::from_model(&json!({"max_input_tokens":32768,"max_output_tokens":8192}));
        assert_eq!(separate.output(30_000, 8192, false), Ok(8192));
        assert_eq!(separate.output(32_760, 64, false), Err("input_too_long"));
        let unknown = TokenLimits::from_model(
            &json!({"id":"example-8k","max_tokens":8,"context_window":-1,"max_output_tokens":"4096"}),
        );
        assert!(unknown.unknown());
        assert_eq!(unknown.output(1_000_000, 999_999, false), Ok(999_999));
    }
}
