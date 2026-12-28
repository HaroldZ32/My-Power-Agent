pub mod tokens;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
pub use tokens::{TokenBudget, TokenLimits};

pub const CONFIG_FILE_NAME: &str = "memory-config.json";
pub const ENV_MEMORY_DIR: &str = "AGENT_MEMORY_DIR";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderPreset {
    pub id: String,
    pub label: String,
    pub base_url: String,
    pub default_llm_model: String,
    pub default_embedding_model: String,
    pub requires_api_key: bool,
}

pub fn provider_presets() -> Vec<ProviderPreset> {
    vec![
        ProviderPreset {
            id: "openai".into(),
            label: "OpenAI".into(),
            base_url: "https://api.openai.com/v1".into(),
            default_llm_model: "gpt-4o-mini".into(),
            default_embedding_model: "text-embedding-3-small".into(),
            requires_api_key: true,
        },
        ProviderPreset {
            id: "deepseek".into(),
            label: "DeepSeek".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            default_llm_model: "deepseek-flash".into(),
            default_embedding_model: "".into(),
            requires_api_key: true,
        },
        ProviderPreset {
            id: "ollama".into(),
            label: "Ollama (Local)".into(),
            base_url: "http://127.0.0.1:11434/v1".into(),
            default_llm_model: "qwen3:8b".into(),
            default_embedding_model: "nomic-embed-text".into(),
            requires_api_key: false,
        },
        ProviderPreset {
            id: "openrouter".into(),
            label: "OpenRouter".into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            default_llm_model: "openai/gpt-4o-mini".into(),
            default_embedding_model: "openai/text-embedding-3-small".into(),
            requires_api_key: true,
        },
        ProviderPreset {
            id: "siliconflow".into(),
            label: "SiliconFlow".into(),
            base_url: "https://api.siliconflow.cn/v1".into(),
            default_llm_model: "Qwen/Qwen2.5-72B-Instruct".into(),
            default_embedding_model: "BAAI/bge-m3".into(),
            requires_api_key: true,
        },
        ProviderPreset {
            id: "anthropic".into(),
            label: "Anthropic Messages".into(),
            base_url: "https://api.anthropic.com/v1".into(),
            default_llm_model: String::new(),
            default_embedding_model: String::new(),
            requires_api_key: true,
        },
        ProviderPreset {
            id: "custom".into(),
            label: "Custom OpenAI-Compatible".into(),
            base_url: "http://127.0.0.1:8000/v1".into(),
            default_llm_model: "default".into(),
            default_embedding_model: "default".into(),
            requires_api_key: false,
        },
    ]
}

/// Default persistent memory data root outside the project workspace:
/// `$XDG_DATA_HOME/my-power-agent/memory` or `$HOME/.local/share/my-power-agent/memory`.
pub fn default_memory_data_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|p| !p.is_empty()) {
        return PathBuf::from(xdg).join("my-power-agent").join("memory");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|p| !p.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("my-power-agent")
            .join("memory");
    }
    std::env::temp_dir().join("my-power-agent-memory")
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").filter(|p| !p.is_empty()) {
            return PathBuf::from(home).join(rest);
        }
    } else if trimmed == "~" {
        if let Some(home) = std::env::var_os("HOME").filter(|p| !p.is_empty()) {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(trimmed)
}

pub fn validate_agent_id_segment(agent_id: &str) -> Result<(), String> {
    if agent_id.trim() != agent_id {
        return Err("agent_id must not contain leading or trailing whitespace".into());
    }
    if agent_id == "0" || (!agent_id.is_empty() && agent_id.bytes().all(|b| b == b'0')) {
        return Err("agent_id '0' is reserved for the human user and has no MemOS storage".into());
    }
    if !agent_id.is_empty()
        && agent_id.bytes().all(|b| b.is_ascii_digit())
        && agent_id.starts_with('0')
    {
        return Err("numeric agent_id must not have a leading zero".into());
    }
    if agent_id.is_empty()
        || agent_id.len() > 128
        || agent_id == "."
        || agent_id == ".."
        || !agent_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(
            "agent_id must be 1..=128 ASCII alphanumeric, '-', or '_' characters (no path separators)".into(),
        );
    }
    Ok(())
}

pub fn validate_ai_agent_id(agent_id: &str) -> Result<(), String> {
    if agent_id == "0" || (!agent_id.is_empty() && agent_id.bytes().all(|b| b == b'0')) {
        return Err(
            "agent_id '0' is reserved for the human user and cannot be assigned to an AI agent"
                .into(),
        );
    }
    if !(1..=18).contains(&agent_id.len())
        || agent_id.starts_with('0')
        || !agent_id.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("agent_id must be a positive integer matching ^[1-9][0-9]{0,17}$".into());
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StorageConfig {
    /// Optional user-configured persistent memory root directory (outside the project directory).
    /// When empty, defaults to `$XDG_DATA_HOME/my-power-agent/memory` or `~/.local/share/my-power-agent/memory`.
    pub data_dir: String,
}

/// Interpret only the exact operation suffix of this slot. Keep the original
/// configured address for credential comparisons and all gateway path prefixes.
pub(crate) struct ApiOperation(&'static str);

impl ApiOperation {
    pub(crate) const CHAT: Self = Self("/chat/completions");
    pub(crate) const EMBED: Self = Self("/embeddings");
    pub(crate) const RERANK: Self = Self("/rerank");

    pub(crate) fn base<'a>(&self, configured: &'a str) -> &'a str {
        let address = configured.trim_end_matches('/');
        address
            .strip_suffix(self.0)
            .filter(|_| {
                reqwest::Url::parse(address).is_ok_and(|u| {
                    u.query().is_none() && u.fragment().is_none() && u.path().ends_with(self.0)
                })
            })
            .unwrap_or(address)
    }

    pub(crate) fn endpoint(&self, configured: &str) -> String {
        format!("{}{}", self.base(configured), self.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProtocol {
    #[default]
    ChatCompletions,
    Responses,
    AnthropicMessages,
}

impl LlmProtocol {
    pub(crate) fn operation(self) -> ApiOperation {
        match self {
            Self::ChatCompletions => ApiOperation::CHAT,
            Self::Responses => ApiOperation("/responses"),
            Self::AnthropicMessages => ApiOperation("/messages"),
        }
    }

    pub(crate) fn authenticate(
        self,
        mut request: reqwest::RequestBuilder,
        key: &str,
    ) -> reqwest::RequestBuilder {
        if self == Self::AnthropicMessages {
            request = request.header("anthropic-version", "2023-06-01");
            if !key.trim().is_empty() {
                request = request.header("x-api-key", key.trim());
            }
        } else if !key.trim().is_empty() {
            request = request.bearer_auth(key.trim());
        }
        request
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputPolicy {
    /// Includes legacy v0.2.2 Chat configurations.
    #[default]
    MaxTokens,
    MaxCompletionTokens,
    MaxOutputTokens,
}

impl OutputPolicy {
    pub fn field(self) -> &'static str {
        match self {
            Self::MaxTokens => "max_tokens",
            Self::MaxCompletionTokens => "max_completion_tokens",
            Self::MaxOutputTokens => "max_output_tokens",
        }
    }
    pub(crate) fn recommended(protocol: LlmProtocol) -> Self {
        match protocol {
            LlmProtocol::ChatCompletions => Self::MaxCompletionTokens,
            LlmProtocol::Responses => Self::MaxOutputTokens,
            LlmProtocol::AnthropicMessages => Self::MaxTokens,
        }
    }
}

fn legacy_temperature() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "LlmConfigUpdate")]
pub struct LlmConfig {
    pub protocol: LlmProtocol,
    pub output_policy: OutputPolicy,
    pub send_temperature: bool,
    pub enabled: bool,
    pub provider: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    #[serde(default)]
    pub limits: TokenLimits,
    #[serde(default)]
    pub budget: TokenBudget,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub extra_body: Map<String, Value>,
    pub timeout_ms: u64,
}

// A private file and a PUT use the same protocol-specific defaults. The
// wire format still accepts a complete v0.2.2 file without protocol fields.
impl From<LlmConfigUpdate> for LlmConfig {
    fn from(update: LlmConfigUpdate) -> Self {
        MemoryConfig::default()
            .overlay(&ConfigUpdateRequest {
                llm: Some(update),
                ..Default::default()
            })
            .llm
    }
}

impl LlmConfig {
    pub(super) fn requires_protocol_client(&self) -> bool {
        self.protocol != LlmProtocol::ChatCompletions
            || self.output_policy != OutputPolicy::MaxTokens
            || !self.send_temperature
    }
    pub(crate) fn endpoint(&self) -> String {
        self.protocol.operation().endpoint(&self.base_url)
    }

    pub(crate) fn validate_protocol(&self) -> Result<(), String> {
        let op = self.protocol.operation();
        if self.output_policy != OutputPolicy::recommended(self.protocol)
            && !(self.protocol == LlmProtocol::ChatCompletions
                && self.output_policy == OutputPolicy::MaxTokens)
        {
            return Err("Output parameter does not match the selected protocol.".into());
        }
        if let Ok(url) = reqwest::Url::parse(&self.base_url) {
            let path = url.path().trim_end_matches('/');
            if [
                "/chat/completions",
                "/responses",
                "/messages",
                "/embeddings",
                "/rerank",
                "/models",
            ]
            .iter()
            .any(|&suffix| path.ends_with(suffix) && suffix != op.0)
            {
                return Err(
                    "LLM operation path conflicts with the protocol. Use its base URL.".into(),
                );
            }
            if !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err("Use a base URL without credentials, query or fragment.".into());
            }
        }
        self.validate_extra_body()
    }

    fn validate_extra_body(&self) -> Result<(), String> {
        if self.extra_body.is_empty() {
            return Ok(());
        }
        if self.extra_body.keys().any(|key| {
            key.trim().is_empty()
                || key.chars().any(char::is_control)
                || matches!(
                    key.trim().to_ascii_lowercase().as_str(),
                    "model"
                        | "messages"
                        | "input"
                        | "instructions"
                        | "system"
                        | "max_output_tokens"
                        | "store"
                        | "previous_response_id"
                        | "conversation"
                        | "prompt"
                        | "background"
                        | "include"
                        | "parallel_tool_calls"
                        | "mcp_servers"
                        | "truncation"
                        | "container"
                        | "context_management"
                        | "x-api-key"
                        | "anthropic-version"
                        | "extra_headers"
                        | "api-key"
                        | "temperature"
                        | "max_tokens"
                        | "max_completion_tokens"
                        | "stream"
                        | "stream_options"
                        | "n"
                        | "tools"
                        | "tool_choice"
                        | "functions"
                        | "function_call"
                        | "api_key"
                        | "authorization"
                        | "base_url"
                        | "headers"
                )
        }) {
            return Err("llm.extra_body contains an invalid or reserved parameter".into());
        }
        let body = serde_json::to_string(&self.extra_body).map_err(|_| "Invalid llm.extra_body")?;
        if body.len() > 8192 {
            return Err("llm.extra_body exceeds 8192 bytes".into());
        }
        if !self.api_key.trim().is_empty() && body.contains(self.api_key.trim()) {
            return Err("Keep the API key in its own field.".into());
        }
        Ok(())
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            protocol: LlmProtocol::default(),
            output_policy: OutputPolicy::default(),
            send_temperature: true,
            enabled: false,
            provider: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            model: "gpt-4o-mini".into(),
            temperature: 0.2,
            max_tokens: tokens::RECOMMENDED,
            limits: TokenLimits::default(),
            budget: TokenBudget::default(),
            extra_body: Map::new(),
            timeout_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EmbeddingConfig {
    pub enabled: bool,
    pub provider: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub space_revision: u32,
    pub dimensions: Option<usize>,
    pub timeout_ms: u64,
}

impl EmbeddingConfig {
    pub(crate) fn endpoint(&self) -> String {
        ApiOperation::EMBED.endpoint(&self.base_url)
    }

    // Keys, timeouts and the enabled flag do not identify the vector space.
    pub(crate) fn space(&self) -> String {
        crate::memory::store::sha256_hex(
            &serde_json::json!([
                "mpa.embedding.v1",
                self.provider,
                self.endpoint(),
                self.model,
                self.dimensions,
                self.space_revision
            ])
            .to_string(),
        )
    }
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            model: "text-embedding-3-small".into(),
            space_revision: 0,
            dimensions: None,
            timeout_ms: 15_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RerankConfig {
    pub enabled: bool,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout_ms: u64,
}

impl RerankConfig {
    pub(crate) fn endpoint(&self) -> String {
        ApiOperation::RERANK.endpoint(&self.base_url)
    }
}

impl Default for RerankConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            timeout_ms: 3000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MaskedRerankConfig {
    pub enabled: bool,
    pub base_url: String,
    pub api_key_set: bool,
    pub model: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RerankConfigUpdate {
    pub enabled: Option<bool>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    pub model: Option<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ConsolidationConfig {
    pub auto_l1_to_l2_threshold: usize,
    pub auto_l2_to_l3_threshold: usize,
    pub max_l1_per_batch: usize,
    pub recency_decay_days: f64,
    pub rrf_k: f64,
    pub dedup_enabled: bool,
    pub dedup_similarity_threshold: f64,
    pub mmr_lambda: f64,
    pub task_idle_gap_mins: u64,
    pub auto_capture: bool,
    pub auto_recall: bool,
    pub work_embedding: bool,
    pub recall_timeout_ms: u64,
    pub recall_max_chars: usize,
    pub scheduler_enabled: bool,
    pub scheduler_interval_secs: u64,
}

impl Default for ConsolidationConfig {
    fn default() -> Self {
        Self {
            auto_l1_to_l2_threshold: 8,
            auto_l2_to_l3_threshold: 5,
            max_l1_per_batch: 24,
            recency_decay_days: 14.0,
            rrf_k: 60.0,
            dedup_enabled: true,
            dedup_similarity_threshold: 0.80,
            mmr_lambda: 0.70,
            task_idle_gap_mins: 120,
            auto_capture: true,
            auto_recall: true,
            work_embedding: false,
            recall_timeout_ms: 750,
            recall_max_chars: 3000,
            scheduler_enabled: true,
            scheduler_interval_secs: 300,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MemoryConfig {
    pub storage: StorageConfig,
    pub llm: LlmConfig,
    pub embedding: EmbeddingConfig,
    pub rerank: RerankConfig,
    pub consolidation: ConsolidationConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MaskedStorageConfig {
    pub data_dir: String,
    pub resolved_data_dir: String,
    pub overridden_by_cli_or_env: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MaskedLlmConfig {
    #[serde(default)]
    pub protocol: LlmProtocol,
    #[serde(default)]
    pub output_policy: OutputPolicy,
    #[serde(default = "legacy_temperature")]
    pub send_temperature: bool,
    #[serde(default)]
    pub extra_body_set: bool,
    pub enabled: bool,
    pub provider: String,
    pub base_url: String,
    pub api_key_set: bool,
    pub api_key_preview: String,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    #[serde(default)]
    pub limits: TokenLimits,
    #[serde(default)]
    pub budget: TokenBudget,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MaskedEmbeddingConfig {
    #[serde(default)]
    pub space_revision: Option<u32>,
    pub enabled: bool,
    pub provider: String,
    pub base_url: String,
    pub api_key_set: bool,
    pub api_key_preview: String,
    pub model: String,
    pub dimensions: Option<usize>,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MaskedMemoryConfig {
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub storage: MaskedStorageConfig,
    pub llm: MaskedLlmConfig,
    pub embedding: MaskedEmbeddingConfig,
    // Absent on older daemons.
    pub rerank: Option<MaskedRerankConfig>,
    pub consolidation: ConsolidationConfig,
    pub presets: Vec<ProviderPreset>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StorageConfigUpdate {
    pub data_dir: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LlmConfigUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<LlmProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_policy: Option<OutputPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_temperature: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<Map<String, Value>>,
    pub enabled: Option<bool>,
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<TokenLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<TokenBudget>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EmbeddingConfigUpdate {
    pub enabled: Option<bool>,
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    pub model: Option<String>,
    pub space_revision: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_dimensions"
    )]
    pub dimensions: Option<Option<usize>>,
    pub timeout_ms: Option<u64>,
}

// Absence leaves the current dimension alone. An explicit null requests automatic detection.
fn optional_dimensions<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<usize>>, D::Error> {
    Option::<usize>::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConsolidationConfigUpdate {
    pub auto_l1_to_l2_threshold: Option<usize>,
    pub auto_l2_to_l3_threshold: Option<usize>,
    pub max_l1_per_batch: Option<usize>,
    pub recency_decay_days: Option<f64>,
    pub rrf_k: Option<f64>,
    pub dedup_enabled: Option<bool>,
    pub dedup_similarity_threshold: Option<f64>,
    pub mmr_lambda: Option<f64>,
    pub task_idle_gap_mins: Option<u64>,
    pub auto_capture: Option<bool>,
    pub auto_recall: Option<bool>,
    pub work_embedding: Option<bool>,
    pub recall_timeout_ms: Option<u64>,
    pub recall_max_chars: Option<usize>,
    pub scheduler_enabled: Option<bool>,
    pub scheduler_interval_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigUpdateRequest {
    pub storage: Option<StorageConfigUpdate>,
    pub llm: Option<LlmConfigUpdate>,
    pub embedding: Option<EmbeddingConfigUpdate>,
    pub rerank: Option<RerankConfigUpdate>,
    pub consolidation: Option<ConsolidationConfigUpdate>,
}

pub fn mask_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "****".into();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}...{suffix}")
}

/// A provider key, including an unsaved one, belongs to a specific endpoint.
pub(crate) fn set_provider_url(url: &mut String, key: &mut String, value: &str) -> bool {
    let next = value.trim().trim_end_matches('/');
    let changed = url.trim().trim_end_matches('/') != next;
    if changed {
        key.clear();
    }
    *url = next.to_owned();
    changed
}

fn update_provider(
    url: &mut String,
    key: &mut String,
    next_url: Option<&str>,
    next_key: Option<&str>,
    clear: bool,
) {
    if let Some(value) = next_url {
        set_provider_url(url, key, value);
    }
    if clear {
        key.clear();
    } else if let Some(value) = next_key.map(str::trim).filter(|k| !k.is_empty()) {
        *key = value.to_owned();
    }
}

impl MemoryConfig {
    /// Resolve the active persistent memory storage directory.
    /// Precedence: CLI `--memory-dir` > `AGENT_MEMORY_DIR` env > `config.storage.data_dir` > `~/.local/share/my-power-agent/memory`.
    pub fn resolve_data_dir(&self, cli_override: Option<&Path>) -> (PathBuf, bool) {
        if let Some(path) = cli_override {
            return (path.to_path_buf(), true);
        }
        if let Some(env_dir) = std::env::var_os(ENV_MEMORY_DIR).filter(|p| !p.is_empty()) {
            return (expand_tilde(&env_dir.to_string_lossy()), true);
        }
        if !self.storage.data_dir.trim().is_empty() {
            return (expand_tilde(&self.storage.data_dir), false);
        }
        (default_memory_data_dir(), false)
    }

    pub fn masked(&self, cli_override: Option<&Path>) -> MaskedMemoryConfig {
        let (resolved, overridden) = self.resolve_data_dir(cli_override);
        MaskedMemoryConfig {
            capabilities: vec![
                "model_discovery".into(),
                "single_model_probe".into(),
                "llm_extra_body".into(),
                "llm_protocols_v1".into(),
                "llm_budget_v1".into(),
                "llm_batches_v1".into(),
                "llm_batch_reconciliation_v1".into(),
            ],
            storage: MaskedStorageConfig {
                data_dir: self.storage.data_dir.clone(),
                resolved_data_dir: resolved.display().to_string(),
                overridden_by_cli_or_env: overridden,
            },
            llm: MaskedLlmConfig {
                protocol: self.llm.protocol,
                output_policy: self.llm.output_policy,
                send_temperature: self.llm.send_temperature,
                enabled: self.llm.enabled,
                provider: self.llm.provider.clone(),
                base_url: self.llm.base_url.clone(),
                api_key_set: !self.llm.api_key.trim().is_empty(),
                api_key_preview: mask_secret(&self.llm.api_key),
                model: self.llm.model.clone(),
                temperature: self.llm.temperature,
                max_tokens: self.llm.max_tokens,
                limits: self.llm.limits.clone(),
                budget: self.llm.budget.clone(),
                extra_body_set: !self.llm.extra_body.is_empty(),
                timeout_ms: self.llm.timeout_ms,
            },
            embedding: MaskedEmbeddingConfig {
                enabled: self.embedding.enabled,
                provider: self.embedding.provider.clone(),
                base_url: self.embedding.base_url.clone(),
                api_key_set: !self.embedding.api_key.trim().is_empty(),
                api_key_preview: mask_secret(&self.embedding.api_key),
                model: self.embedding.model.clone(),
                space_revision: Some(self.embedding.space_revision),
                dimensions: self.embedding.dimensions,
                timeout_ms: self.embedding.timeout_ms,
            },
            rerank: Some(MaskedRerankConfig {
                enabled: self.rerank.enabled,
                base_url: self.rerank.base_url.clone(),
                model: self.rerank.model.clone(),
                api_key_set: !self.rerank.api_key.trim().is_empty(),
                timeout_ms: self.rerank.timeout_ms,
            }),
            consolidation: self.consolidation.clone(),
            presets: provider_presets(),
        }
    }

    pub fn apply_update(&self, update: &ConfigUpdateRequest) -> Result<Self, String> {
        if update.llm.as_ref().is_some_and(|v| v.protocol.is_none())
            && self.llm.requires_protocol_client()
        {
            return Err("Refresh the LLM settings with a protocol-aware client.".into());
        }
        if update
            .llm
            .as_ref()
            .is_some_and(|l| l.budget.is_none() || l.limits.is_none())
            && (!self.llm.limits.unknown() || self.llm.budget != TokenBudget::default())
        {
            return Err("Refresh the budget and model limits before saving LLM settings.".into());
        }
        let next = self.overlay(update);
        next.validate()?;
        Ok(next)
    }

    // Each probe validates its selected target after overlaying the unsaved draft.
    pub(super) fn overlay(&self, update: &ConfigUpdateRequest) -> Self {
        let mut next = self.clone();
        if let Some(storage) = &update.storage {
            if let Some(dir) = &storage.data_dir {
                next.storage.data_dir = dir.trim().to_owned();
            }
        }
        if let Some(llm) = &update.llm {
            if let Some(protocol) = llm.protocol {
                next.llm.protocol = protocol;
                next.llm.output_policy = OutputPolicy::recommended(protocol);
                next.llm.send_temperature = false;
            }
            if let Some(policy) = llm.output_policy {
                next.llm.output_policy = policy;
            }
            if let Some(send) = llm.send_temperature {
                next.llm.send_temperature = send;
            }
            if let Some(v) = llm.enabled {
                next.llm.enabled = v;
            }
            if let Some(v) = &llm.provider {
                next.llm.provider = v.trim().to_owned();
            }
            update_provider(
                &mut next.llm.base_url,
                &mut next.llm.api_key,
                llm.base_url.as_deref(),
                llm.api_key.as_deref(),
                llm.clear_api_key,
            );
            if let Some(v) = &llm.model {
                next.llm.model = v.trim().to_owned();
            }
            if let Some(budget) = &llm.budget {
                next.llm.budget.clone_from(budget);
            }
            if let Some(limits) = &llm.limits {
                next.llm.limits.clone_from(limits);
                if !limits.unknown() && limits.source.is_none() {
                    next.llm.limits.source = Some(tokens::LimitSource::Manual);
                }
            } else if next.llm.protocol != self.llm.protocol
                || next.llm.provider != self.llm.provider
                || next.llm.base_url != self.llm.base_url
                || next.llm.api_key != self.llm.api_key
                || next.llm.model != self.llm.model
            {
                next.llm.limits = TokenLimits::default();
            }
            if let Some(params) = &llm.extra_body {
                next.llm.extra_body.clone_from(params);
            } else if next.llm.protocol != self.llm.protocol
                || next.llm.base_url != self.llm.base_url
                || next.llm.model != self.llm.model
                || next.llm.provider != self.llm.provider
            {
                next.llm.extra_body.clear();
            }
            if let Some(v) = llm.temperature {
                next.llm.temperature = v;
            }
            if let Some(v) = llm.max_tokens {
                next.llm.max_tokens = v;
            }
            if let Some(v) = llm.timeout_ms {
                next.llm.timeout_ms = v;
            }
        }
        if let Some(emb) = &update.embedding {
            if let Some(v) = emb.enabled {
                next.embedding.enabled = v;
            }
            if let Some(v) = &emb.provider {
                next.embedding.provider = v.trim().to_owned();
            }
            update_provider(
                &mut next.embedding.base_url,
                &mut next.embedding.api_key,
                emb.base_url.as_deref(),
                emb.api_key.as_deref(),
                emb.clear_api_key,
            );
            if let Some(v) = &emb.model {
                next.embedding.model = v.trim().to_owned();
            }
            if let Some(v) = emb.space_revision {
                next.embedding.space_revision = v;
            }
            if let Some(v) = emb.dimensions {
                next.embedding.dimensions = v;
            }
            if let Some(v) = emb.timeout_ms {
                next.embedding.timeout_ms = v;
            }
        }
        if let Some(rank) = &update.rerank {
            if let Some(v) = rank.enabled {
                next.rerank.enabled = v;
            }
            update_provider(
                &mut next.rerank.base_url,
                &mut next.rerank.api_key,
                rank.base_url.as_deref(),
                rank.api_key.as_deref(),
                rank.clear_api_key,
            );
            if let Some(v) = &rank.model {
                next.rerank.model = v.trim().to_owned();
            }
            if let Some(v) = rank.timeout_ms {
                next.rerank.timeout_ms = v;
            }
        }
        if let Some(cons) = &update.consolidation {
            if let Some(v) = cons.work_embedding {
                next.consolidation.work_embedding = v;
            }
            if let Some(v) = cons.auto_l1_to_l2_threshold {
                next.consolidation.auto_l1_to_l2_threshold = v;
            }
            if let Some(v) = cons.auto_l2_to_l3_threshold {
                next.consolidation.auto_l2_to_l3_threshold = v;
            }
            if let Some(v) = cons.max_l1_per_batch {
                next.consolidation.max_l1_per_batch = v;
            }
            if let Some(v) = cons.recency_decay_days {
                next.consolidation.recency_decay_days = v;
            }
            if let Some(v) = cons.rrf_k {
                next.consolidation.rrf_k = v;
            }
            if let Some(v) = cons.dedup_enabled {
                next.consolidation.dedup_enabled = v;
            }
            if let Some(v) = cons.dedup_similarity_threshold {
                next.consolidation.dedup_similarity_threshold = v;
            }
            if let Some(v) = cons.mmr_lambda {
                next.consolidation.mmr_lambda = v;
            }
            if let Some(v) = cons.task_idle_gap_mins {
                next.consolidation.task_idle_gap_mins = v;
            }
            if let Some(v) = cons.auto_capture {
                next.consolidation.auto_capture = v;
            }
            if let Some(v) = cons.auto_recall {
                next.consolidation.auto_recall = v;
            }
            if let Some(v) = cons.recall_timeout_ms {
                next.consolidation.recall_timeout_ms = v;
            }
            if let Some(v) = cons.recall_max_chars {
                next.consolidation.recall_max_chars = v;
            }
            if let Some(v) = cons.scheduler_enabled {
                next.consolidation.scheduler_enabled = v;
            }
            if let Some(v) = cons.scheduler_interval_secs {
                next.consolidation.scheduler_interval_secs = v;
            }
        }
        next
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.storage.data_dir.trim().is_empty() {
            let expanded = expand_tilde(&self.storage.data_dir);
            if !expanded.is_absolute() {
                return Err(
                    "storage.data_dir must be an absolute path (or start with '~/') so memory is not tied to the working directory".into(),
                );
            }
        }
        self.validate_llm(self.llm.enabled)?;
        self.validate_embedding(self.embedding.enabled)?;
        self.validate_rerank(self.rerank.enabled)?;
        if !(25..=3000).contains(&self.consolidation.recall_timeout_ms) {
            return Err("recall_timeout_ms must be in 25..=3000".into());
        }
        if !(256..=16000).contains(&self.consolidation.recall_max_chars) {
            return Err("recall_max_chars must be in 256..=16000".into());
        }
        if !(1..=1000).contains(&self.consolidation.auto_l1_to_l2_threshold) {
            return Err("consolidation.auto_l1_to_l2_threshold must be between 1 and 1000".into());
        }
        if !(1..=1000).contains(&self.consolidation.auto_l2_to_l3_threshold) {
            return Err("consolidation.auto_l2_to_l3_threshold must be between 1 and 1000".into());
        }
        if !(1..=200).contains(&self.consolidation.max_l1_per_batch) {
            return Err("consolidation.max_l1_per_batch must be between 1 and 200".into());
        }
        if !self.consolidation.recency_decay_days.is_finite()
            || self.consolidation.recency_decay_days <= 0.0
            || self.consolidation.recency_decay_days > 3650.0
        {
            return Err("consolidation.recency_decay_days must be in (0, 3650]".into());
        }
        if !self.consolidation.rrf_k.is_finite()
            || self.consolidation.rrf_k <= 0.0
            || self.consolidation.rrf_k > 1000.0
        {
            return Err("consolidation.rrf_k must be in (0, 1000]".into());
        }
        if !self.consolidation.dedup_similarity_threshold.is_finite()
            || !(0.50..=0.99).contains(&self.consolidation.dedup_similarity_threshold)
        {
            return Err(
                "consolidation.dedup_similarity_threshold must be between 0.50 and 0.99".into(),
            );
        }
        if !self.consolidation.mmr_lambda.is_finite()
            || !(0.0..=1.0).contains(&self.consolidation.mmr_lambda)
        {
            return Err("consolidation.mmr_lambda must be between 0.0 and 1.0".into());
        }
        if !(1..=10_080).contains(&self.consolidation.task_idle_gap_mins) {
            return Err("consolidation.task_idle_gap_mins must be between 1 and 10080".into());
        }
        if !(5..=86_400).contains(&self.consolidation.scheduler_interval_secs) {
            return Err("consolidation.scheduler_interval_secs must be between 5 and 86400".into());
        }
        Ok(())
    }

    pub(super) fn validate_llm(&self, require_model: bool) -> Result<(), String> {
        validate_url("llm.base_url", &self.llm.base_url, require_model)?;
        self.llm.validate_protocol()?;
        if require_model && self.llm.model.trim().is_empty() {
            return Err("llm.model must not be empty when llm is enabled".into());
        }
        if !(0.0..=2.0).contains(&self.llm.temperature) || !self.llm.temperature.is_finite() {
            return Err("llm.temperature must be between 0.0 and 2.0".into());
        }
        if self.llm.max_tokens < 64 {
            return Err("llm.max_tokens must be at least 64".into());
        }
        if !(1..=64).contains(&self.llm.budget.max_batches)
            || self.llm.budget.max_total_tokens == Some(0)
        {
            return Err("Use 1..64 LLM batches and a positive total budget.".into());
        }
        if require_model || !self.llm.limits.unknown() {
            self.llm
                .limits
                .output(0, self.llm.max_tokens, self.llm.budget.automatic)
                .map_err(|reason| {
                    format!(
                        "{reason}: requested {}, recommended {}. Review the selected model limits.",
                        self.llm.max_tokens,
                        self.llm.limits.suggested()
                    )
                })?;
        }
        if !(1_000..=300_000).contains(&self.llm.timeout_ms) {
            return Err("llm.timeout_ms must be between 1000 and 300000".into());
        }
        Ok(())
    }

    pub(super) fn validate_embedding(&self, require_model: bool) -> Result<(), String> {
        validate_url(
            "embedding.base_url",
            &self.embedding.base_url,
            require_model,
        )?;
        if require_model && self.embedding.model.trim().is_empty() {
            return Err("embedding.model must not be empty when embedding is enabled".into());
        }
        if let Some(dim) = self.embedding.dimensions {
            if !(1..=16_384).contains(&dim) {
                return Err("embedding.dimensions must be between 1 and 16384".into());
            }
        }
        if !(1_000..=300_000).contains(&self.embedding.timeout_ms) {
            return Err("embedding.timeout_ms must be between 1000 and 300000".into());
        }
        Ok(())
    }

    pub(super) fn validate_rerank(&self, require_model: bool) -> Result<(), String> {
        validate_url("rerank.base_url", &self.rerank.base_url, require_model)?;
        if require_model && self.rerank.model.trim().is_empty() {
            return Err("rerank.model must not be empty when enabled".into());
        }
        if !(100..=30_000).contains(&self.rerank.timeout_ms) {
            return Err("rerank.timeout_ms must be between 100 and 30000".into());
        }
        Ok(())
    }

    pub fn config_path(state_dir: &Path) -> PathBuf {
        state_dir.join(CONFIG_FILE_NAME)
    }

    pub fn load_or_default(state_dir: &Path) -> io::Result<Self> {
        let path = Self::config_path(state_dir);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "memory-config.json must be a private regular file owned by current user (chmod 600)",
            ));
        }
        let content = fs::read_to_string(&path)?;
        let config: Self = serde_json::from_str(&content)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        config
            .validate()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        Ok(config)
    }

    pub fn save_private(&self, state_dir: &Path) -> io::Result<()> {
        self.validate()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        ensure_private_dir(state_dir)?;
        let path = Self::config_path(state_dir);
        let tmp = state_dir.join(format!(".{CONFIG_FILE_NAME}.tmp.{}", std::process::id()));
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)?;
        Ok(())
    }
}

pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory must be owned by current user and private (chmod 700)",
        ));
    }
    Ok(())
}

fn validate_url(field: &str, url: &str, required: bool) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        if required {
            return Err(format!("{field} must not be empty when enabled"));
        }
        return Ok(());
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(format!("{field} must start with http:// or https://"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{validate_agent_id_segment, validate_ai_agent_id, MemoryConfig};

    #[test]
    fn old_files_keep_the_chat_wire_contract_and_new_protocols_have_native_defaults() {
        let legacy:MemoryConfig=serde_json::from_value(serde_json::json!({"llm":{"enabled":true,"provider":"custom","max_tokens":9999,"extra_body":{"thinking":{"type":"disabled"}}}})).unwrap();
        assert!(legacy.llm.send_temperature && legacy.llm.enabled);
        assert_eq!(legacy.llm.output_policy, super::OutputPolicy::MaxTokens);
        assert_eq!(legacy.llm.max_tokens, 9999);
        assert_eq!(legacy.llm.extra_body["thinking"]["type"], "disabled");
        let cfg: MemoryConfig =
            serde_json::from_value(serde_json::json!({"llm":{"protocol":"responses"}})).unwrap();
        assert_eq!(cfg.llm.output_policy, super::OutputPolicy::MaxOutputTokens);
        assert!(!cfg.llm.send_temperature);
        for config in [legacy, cfg] {
            let round_trip: MemoryConfig =
                serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
            assert_eq!(config, round_trip);
        }
    }

    #[test]
    fn operation_suffixes_are_path_segments_not_hostnames_or_partial_matches() {
        use super::ApiOperation;
        for op in [
            ApiOperation::CHAT,
            ApiOperation::EMBED,
            ApiOperation::RERANK,
        ] {
            let prefix = "https://example.net/teams/demo/api/v2";
            let full = op.endpoint(prefix);
            assert_eq!(op.base(&format!("{full}/")), prefix);
            assert_eq!(op.endpoint(&full), full);
            assert_eq!(op.base(&format!("{full}-proxy")), format!("{full}-proxy"));
        }
        assert_eq!(
            ApiOperation::RERANK.base("https://rerank/"),
            "https://rerank"
        );
        assert_eq!(
            ApiOperation::CHAT.base("https://chat/completions"),
            "https://chat/completions"
        );
        assert_eq!(
            ApiOperation::EMBED.base("https://example.net/custom/rerank"),
            "https://example.net/custom/rerank"
        );
    }

    #[test]
    fn work_provider_keys_are_scoped_to_the_configured_endpoint() {
        let update = |params: serde_json::Value| {
            serde_json::from_value(serde_json::json!({
                "llm":params,"embedding":params,"rerank":params
            }))
            .unwrap()
        };
        let original = MemoryConfig::default()
            .apply_update(&update(serde_json::json!({
                "base_url":"http://127.0.0.1:1/v1", "api_key":"disposable"
            })))
            .unwrap();
        for (endpoint, supplied, expected) in [
            ("http://127.0.0.1:1/v1/", "", "disposable"),
            ("http://127.0.0.1:2/v1", "", ""),
            ("http://127.0.0.1:2/v1", "other-probe", "other-probe"),
        ] {
            let next = original
                .apply_update(&update(serde_json::json!({
                    "base_url":endpoint, "api_key":supplied
                })))
                .unwrap();
            assert_eq!(next.llm.api_key, expected);
            assert_eq!(next.embedding.api_key, expected);
            assert_eq!(next.rerank.api_key, expected);
        }
    }

    #[test]
    fn rejects_zero_and_leading_zero_numeric_agent_ids() {
        for bad in ["0", "00", "01", "007", " 1", "1 ", "../1", ""] {
            assert!(
                validate_agent_id_segment(bad).is_err(),
                "validate_agent_id_segment should reject {bad:?}"
            );
        }
        for good in ["1", "42", "alpha", "agent-1"] {
            assert!(
                validate_agent_id_segment(good).is_ok(),
                "validate_agent_id_segment should accept {good:?}"
            );
        }
        assert!(validate_ai_agent_id("01").is_err());
        assert!(validate_ai_agent_id("1").is_ok());
    }
}
