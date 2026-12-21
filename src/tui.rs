use crate::admin::ADMIN_TOKEN_FILE;
use crate::admin_client::{AdminClient, HealthInfo};
use crate::memory::config::{
    provider_presets, ConfigUpdateRequest, ConsolidationConfigUpdate, EmbeddingConfigUpdate,
    LlmConfigUpdate, LlmProtocol, MaskedMemoryConfig, OutputPolicy, ProviderPreset,
    RerankConfigUpdate, StorageConfigUpdate,
};
use crate::memory::llm::ConnectivityTestResult;
use crate::memory::service::{ConfigTestRequest, SchedulerStatus, SearchRequest};
use crate::memory::store::{
    AgentStats, KbDocument, MemoryItem, MemoryStats, MemoryTier, SearchHit, SkillItem, TaskRecord,
};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use ratatui::{Frame, Terminal};
use serde_json::json;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

pub mod model_picker;
mod probes;
use probes::{Picker, Probes, Target};

#[derive(Debug, Clone)]
pub struct TuiOptions {
    pub state_dir: PathBuf,
    pub memory_dir: Option<PathBuf>,
    pub endpoint: Option<String>,
    pub token: Option<String>,
    pub check_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Config = 0,
    Memories = 1,
    KnowledgeBase = 2,
    Search = 3,
    System = 4,
}

impl Tab {
    const ALL: [Tab; 5] = [
        Tab::Config,
        Tab::Memories,
        Tab::KnowledgeBase,
        Tab::Search,
        Tab::System,
    ];

    fn title(self) -> &'static str {
        match self {
            Tab::Config => "1: LLM & API Config",
            Tab::Memories => "2: Agent L1/L2/L3",
            Tab::KnowledgeBase => "3: Shared KB",
            Tab::Search => "4: Hybrid Search",
            Tab::System => "5: API & System",
        }
    }

    fn next(self) -> Self {
        let idx = (self as usize + 1) % Self::ALL.len();
        Self::ALL[idx]
    }

    fn prev(self) -> Self {
        let idx = (self as usize + Self::ALL.len() - 1) % Self::ALL.len();
        Self::ALL[idx]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TierFilter {
    All,
    L1,
    L2,
    L3,
    Skills,
    Tasks,
}

impl TierFilter {
    fn next(self) -> Self {
        match self {
            Self::All => Self::L1,
            Self::L1 => Self::L2,
            Self::L2 => Self::L3,
            Self::L3 => Self::Skills,
            Self::Skills => Self::Tasks,
            Self::Tasks => Self::All,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "ALL (L1+L2+L3)",
            Self::L1 => "L1 Trace",
            Self::L2 => "L2 Policy",
            Self::L3 => "L3 World Model",
            Self::Skills => "Crystallized Skills",
            Self::Tasks => "Tasks",
        }
    }

    fn as_tier(self) -> Option<MemoryTier> {
        match self {
            Self::L1 => Some(MemoryTier::L1),
            Self::L2 => Some(MemoryTier::L2),
            Self::L3 => Some(MemoryTier::L3),
            Self::All | Self::Skills | Self::Tasks => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchScopeMode {
    AllWithAgent,
    KbOnly,
    AgentOnly,
}

impl SearchScopeMode {
    fn next(self) -> Self {
        match self {
            Self::AllWithAgent => Self::KbOnly,
            Self::KbOnly => Self::AgentOnly,
            Self::AgentOnly => Self::AllWithAgent,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::AllWithAgent => "Agent L1/L2/L3 + Shared KB",
            Self::KbOnly => "Shared KB Only",
            Self::AgentOnly => "Selected Agent L1/L2/L3 Only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigField {
    StorageDataDir,
    LlmEnabled,
    LlmProvider,
    LlmProtocol,
    LlmOutputPolicy,
    LlmSendTemperature,
    LlmBaseUrl,
    LlmApiKey,
    LlmModel,
    LlmTemperature,
    LlmMaxTokens,
    LlmTimeoutMs,
    LlmExtraBody,
    EmbEnabled,
    EmbProvider,
    EmbBaseUrl,
    EmbApiKey,
    EmbModel,
    EmbRevision,
    EmbDimensions,
    EmbTimeoutMs,
    WorkEmbedding,
    RankEnabled,
    RankBaseUrl,
    RankApiKey,
    RankModel,
    RankTimeoutMs,
    RecallTimeoutMs,
    DedupEnabled,
    DedupThreshold,
    MmrLambda,
    TaskIdleGapMins,
    AutoCapture,
    AutoRecall,
    SchedulerEnabled,
    SchedulerIntervalSecs,
    AutoL1ToL2,
    AutoL2ToL3,
    MaxL1Batch,
    RecencyDecayDays,
    RrfK,
}

impl ConfigField {
    const ALL: [ConfigField; 41] = [
        ConfigField::StorageDataDir,
        ConfigField::LlmEnabled,
        ConfigField::LlmProvider,
        ConfigField::LlmProtocol,
        ConfigField::LlmOutputPolicy,
        ConfigField::LlmSendTemperature,
        ConfigField::LlmBaseUrl,
        ConfigField::LlmApiKey,
        ConfigField::LlmModel,
        ConfigField::LlmTemperature,
        ConfigField::LlmMaxTokens,
        ConfigField::LlmTimeoutMs,
        ConfigField::LlmExtraBody,
        ConfigField::EmbEnabled,
        ConfigField::EmbProvider,
        ConfigField::EmbBaseUrl,
        ConfigField::EmbApiKey,
        ConfigField::EmbModel,
        ConfigField::EmbRevision,
        ConfigField::EmbDimensions,
        ConfigField::EmbTimeoutMs,
        ConfigField::WorkEmbedding,
        ConfigField::RankEnabled,
        ConfigField::RankBaseUrl,
        ConfigField::RankApiKey,
        ConfigField::RankModel,
        ConfigField::RankTimeoutMs,
        ConfigField::RecallTimeoutMs,
        ConfigField::DedupEnabled,
        ConfigField::DedupThreshold,
        ConfigField::MmrLambda,
        ConfigField::TaskIdleGapMins,
        ConfigField::AutoCapture,
        ConfigField::AutoRecall,
        ConfigField::SchedulerEnabled,
        ConfigField::SchedulerIntervalSecs,
        ConfigField::AutoL1ToL2,
        ConfigField::AutoL2ToL3,
        ConfigField::MaxL1Batch,
        ConfigField::RecencyDecayDays,
        ConfigField::RrfK,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::StorageDataDir => "Memory Data Dir",
            Self::LlmEnabled => "LLM Enabled",
            Self::LlmProvider => "LLM Provider Preset",
            Self::LlmProtocol => "LLM Protocol",
            Self::LlmOutputPolicy => "LLM Output Field",
            Self::LlmSendTemperature => "Send Temperature",
            Self::LlmBaseUrl => "LLM Base URL",
            Self::LlmApiKey => "LLM API Key",
            Self::LlmModel => "LLM Model",
            Self::LlmTemperature => "LLM Temperature",
            Self::LlmMaxTokens => "LLM Max Output Tokens",
            Self::LlmTimeoutMs => "LLM Timeout (ms)",
            Self::LlmExtraBody => "LLM Extra JSON",
            Self::EmbEnabled => "Embedding Enabled",
            Self::EmbProvider => "Embedding Provider",
            Self::EmbBaseUrl => "Embedding Base URL",
            Self::EmbApiKey => "Embedding API Key",
            Self::EmbModel => "Embedding Model",
            Self::EmbRevision => "Embedding Revision",
            Self::EmbDimensions => "Embedding Dimensions",
            Self::EmbTimeoutMs => "Embedding Timeout (ms)",
            Self::WorkEmbedding => "Embed work orders",
            Self::RankEnabled => "Work rerank enabled",
            Self::RankBaseUrl => "Rerank base URL",
            Self::RankApiKey => "Rerank API key",
            Self::RankModel => "Rerank model",
            Self::RankTimeoutMs => "Rerank timeout (ms)",
            Self::RecallTimeoutMs => "Recall budget (ms)",
            Self::DedupEnabled => "Smart Dedup Enabled",
            Self::DedupThreshold => "Dedup Sim Threshold",
            Self::MmrLambda => "MMR Lambda (0..1)",
            Self::TaskIdleGapMins => "Task Idle Gap (min)",
            Self::AutoCapture => "Managed turn capture",
            Self::AutoRecall => "Managed turn recall",
            Self::SchedulerEnabled => "MemScheduler Enabled",
            Self::SchedulerIntervalSecs => "Scheduler Interval (s)",
            Self::AutoL1ToL2 => "Auto L1->L2 Threshold",
            Self::AutoL2ToL3 => "Auto L2->L3 Threshold",
            Self::MaxL1Batch => "Max L1 Batch Size",
            Self::RecencyDecayDays => "Recency Decay (days)",
            Self::RrfK => "Hybrid RRF k",
        }
    }

    fn is_secret(self) -> bool {
        matches!(self, Self::LlmApiKey | Self::EmbApiKey | Self::RankApiKey)
    }
}

#[derive(Debug, Clone)]
struct ConfigForm {
    storage_data_dir: String,
    storage_resolved_dir: String,

    llm_protocol: LlmProtocol,
    llm_output_policy: OutputPolicy,
    llm_send_temperature: bool,
    llm_enabled: bool,
    llm_provider: String,
    llm_base_url: String,
    llm_api_key_input: String,
    llm_api_key_set: bool,
    llm_api_key_preview: String,
    llm_clear_key: bool,
    llm_model: String,
    llm_temperature: String,
    llm_max_tokens: String,
    llm_limits: crate::memory::config::TokenLimits,
    llm_budget: crate::memory::config::TokenBudget,
    llm_timeout_ms: String,
    llm_extra_input: String,
    llm_extra_set: bool,

    emb_enabled: bool,
    emb_provider: String,
    emb_base_url: String,
    emb_api_key_input: String,
    emb_api_key_set: bool,
    emb_api_key_preview: String,
    emb_clear_key: bool,
    emb_model: String,
    emb_revision: Option<String>,
    emb_dimensions: String,
    emb_timeout_ms: String,
    work_embedding: bool,
    rank_enabled: bool,
    rank_url: String,
    rank_key_input: String,
    rank_key_set: bool,
    rank_clear: bool,
    rank_model: String,
    rank_timeout: String,
    recall_timeout: String,

    dedup_enabled: bool,
    dedup_threshold: String,
    mmr_lambda: String,
    task_idle_gap_mins: String,
    auto_capture: bool,
    auto_recall: bool,
    scheduler_enabled: bool,
    scheduler_interval_secs: String,
    auto_l1_to_l2: String,
    auto_l2_to_l3: String,
    max_l1_batch: String,
    recency_decay_days: String,
    rrf_k: String,

    capabilities: Vec<String>,
    presets: Vec<ProviderPreset>,
    dirty: bool,
}

impl ConfigForm {
    fn from_masked(cfg: &MaskedMemoryConfig) -> Self {
        Self {
            storage_data_dir: cfg.storage.data_dir.clone(),
            storage_resolved_dir: cfg.storage.resolved_data_dir.clone(),

            llm_protocol: cfg.llm.protocol,
            llm_output_policy: cfg.llm.output_policy,
            llm_send_temperature: cfg.llm.send_temperature,
            llm_enabled: cfg.llm.enabled,
            llm_provider: cfg.llm.provider.clone(),
            llm_base_url: cfg.llm.base_url.clone(),
            llm_api_key_input: String::new(),
            llm_api_key_set: cfg.llm.api_key_set,
            llm_api_key_preview: cfg.llm.api_key_preview.clone(),
            llm_clear_key: false,
            llm_model: cfg.llm.model.clone(),
            llm_temperature: cfg.llm.temperature.to_string(),
            llm_max_tokens: cfg.llm.max_tokens.to_string(),
            llm_limits: cfg.llm.limits.clone(),
            llm_budget: cfg.llm.budget.clone(),
            llm_timeout_ms: cfg.llm.timeout_ms.to_string(),
            llm_extra_input: String::new(),
            llm_extra_set: cfg.llm.extra_body_set,

            emb_enabled: cfg.embedding.enabled,
            emb_provider: cfg.embedding.provider.clone(),
            emb_base_url: cfg.embedding.base_url.clone(),
            emb_api_key_input: String::new(),
            emb_api_key_set: cfg.embedding.api_key_set,
            emb_api_key_preview: cfg.embedding.api_key_preview.clone(),
            emb_clear_key: false,
            emb_model: cfg.embedding.model.clone(),
            emb_revision: cfg.embedding.space_revision.map(|n| n.to_string()),
            emb_dimensions: cfg
                .embedding
                .dimensions
                .map(|d| d.to_string())
                .unwrap_or_default(),
            emb_timeout_ms: cfg.embedding.timeout_ms.to_string(),
            work_embedding: cfg.consolidation.work_embedding,
            rank_enabled: cfg.rerank.as_ref().is_some_and(|r| r.enabled),
            rank_url: cfg
                .rerank
                .as_ref()
                .map(|r| r.base_url.clone())
                .unwrap_or_default(),
            rank_key_input: String::new(),
            rank_key_set: cfg.rerank.as_ref().is_some_and(|r| r.api_key_set),
            rank_clear: false,
            rank_model: cfg
                .rerank
                .as_ref()
                .map(|r| r.model.clone())
                .unwrap_or_default(),
            rank_timeout: cfg
                .rerank
                .as_ref()
                .map_or(3000, |r| r.timeout_ms)
                .to_string(),
            recall_timeout: cfg.consolidation.recall_timeout_ms.to_string(),

            dedup_enabled: cfg.consolidation.dedup_enabled,
            dedup_threshold: format!("{:.2}", cfg.consolidation.dedup_similarity_threshold),
            mmr_lambda: format!("{:.2}", cfg.consolidation.mmr_lambda),
            task_idle_gap_mins: cfg.consolidation.task_idle_gap_mins.to_string(),
            auto_capture: cfg.consolidation.auto_capture,
            auto_recall: cfg.consolidation.auto_recall,
            scheduler_enabled: cfg.consolidation.scheduler_enabled,
            scheduler_interval_secs: cfg.consolidation.scheduler_interval_secs.to_string(),
            auto_l1_to_l2: cfg.consolidation.auto_l1_to_l2_threshold.to_string(),
            auto_l2_to_l3: cfg.consolidation.auto_l2_to_l3_threshold.to_string(),
            max_l1_batch: cfg.consolidation.max_l1_per_batch.to_string(),
            recency_decay_days: format!("{:.1}", cfg.consolidation.recency_decay_days),
            rrf_k: format!("{:.1}", cfg.consolidation.rrf_k),

            capabilities: cfg.capabilities.clone(),
            presets: if cfg.presets.is_empty() {
                provider_presets()
            } else {
                cfg.presets.clone()
            },
            dirty: false,
        }
    }

    fn display_value(&self, field: ConfigField) -> String {
        match field {
            ConfigField::StorageDataDir => {
                if self.storage_data_dir.trim().is_empty() {
                    format!("(default: {})", self.storage_resolved_dir)
                } else {
                    self.storage_data_dir.clone()
                }
            }
            ConfigField::LlmEnabled => {
                if self.llm_enabled {
                    "[x] Enabled".into()
                } else {
                    "[ ] Disabled".into()
                }
            }
            ConfigField::LlmProtocol => format!(
                "{:?} · {}",
                self.llm_protocol,
                self.llm_protocol.operation().endpoint(&self.llm_base_url)
            ),
            ConfigField::LlmOutputPolicy => self.llm_output_policy.field().into(),
            ConfigField::LlmSendTemperature => self.llm_send_temperature.to_string(),
            ConfigField::LlmProvider => self.llm_provider.clone(),
            ConfigField::LlmBaseUrl => self.llm_base_url.clone(),
            ConfigField::LlmApiKey => {
                if self.llm_clear_key {
                    "(will be cleared on save)".into()
                } else if !self.llm_api_key_input.is_empty() {
                    format!(
                        "(new key: {} chars)",
                        self.llm_api_key_input.chars().count()
                    )
                } else if self.llm_api_key_set {
                    format!("{} (stored)", self.llm_api_key_preview)
                } else {
                    "(not set)".into()
                }
            }
            ConfigField::LlmModel => self.llm_model.clone(),
            ConfigField::LlmTemperature => self.llm_temperature.clone(),
            ConfigField::LlmMaxTokens if self.capabilities.iter().any(|c| c == "llm_budget_v1") => {
                self.budget_label()
            }
            ConfigField::LlmMaxTokens => self.llm_max_tokens.clone(),
            ConfigField::LlmExtraBody => match self.llm_extra_input.trim() {
                "{}" => "(clear on save)".into(),
                "" if self.llm_extra_set => "(stored · x clears)".into(),
                "" => "(model defaults)".into(),
                _ => "(new parameters)".into(),
            },
            ConfigField::LlmTimeoutMs => self.llm_timeout_ms.clone(),
            ConfigField::EmbEnabled => {
                if self.emb_enabled {
                    "[x] Enabled".into()
                } else {
                    "[ ] Disabled".into()
                }
            }
            ConfigField::EmbProvider => self.emb_provider.clone(),
            ConfigField::EmbBaseUrl => self.emb_base_url.clone(),
            ConfigField::EmbApiKey => {
                if self.emb_clear_key {
                    "(will be cleared on save)".into()
                } else if !self.emb_api_key_input.is_empty() {
                    format!(
                        "(new key: {} chars)",
                        self.emb_api_key_input.chars().count()
                    )
                } else if self.emb_api_key_set {
                    format!("{} (stored)", self.emb_api_key_preview)
                } else {
                    "(not set)".into()
                }
            }
            ConfigField::EmbModel => self.emb_model.clone(),
            ConfigField::EmbRevision => self
                .emb_revision
                .clone()
                .unwrap_or_else(|| "Unavailable".into()),
            ConfigField::EmbDimensions => {
                if self.emb_dimensions.is_empty() {
                    "(auto)".into()
                } else {
                    self.emb_dimensions.clone()
                }
            }
            ConfigField::EmbTimeoutMs => self.emb_timeout_ms.clone(),
            ConfigField::RankBaseUrl => self.rank_url.clone(),
            ConfigField::RankModel => self.rank_model.clone(),
            ConfigField::RankTimeoutMs => self.rank_timeout.clone(),
            ConfigField::RecallTimeoutMs => self.recall_timeout.clone(),
            ConfigField::RankApiKey => if self.rank_clear {
                "(will clear)"
            } else if !self.rank_key_input.is_empty() {
                "(new key)"
            } else if self.rank_key_set {
                "(stored)"
            } else {
                "(not set)"
            }
            .into(),
            ConfigField::WorkEmbedding => if self.work_embedding {
                "[x] Enabled"
            } else {
                "[ ] Disabled"
            }
            .into(),
            ConfigField::RankEnabled => if self.rank_enabled {
                "[x] Enabled"
            } else {
                "[ ] Disabled"
            }
            .into(),
            ConfigField::DedupEnabled => {
                if self.dedup_enabled {
                    "[x] Enabled".into()
                } else {
                    "[ ] Disabled".into()
                }
            }
            ConfigField::DedupThreshold => self.dedup_threshold.clone(),
            ConfigField::MmrLambda => self.mmr_lambda.clone(),
            ConfigField::TaskIdleGapMins => self.task_idle_gap_mins.clone(),
            ConfigField::AutoCapture => {
                if self.auto_capture {
                    "[x] Enabled".into()
                } else {
                    "[ ] Disabled".into()
                }
            }
            ConfigField::AutoRecall => {
                if self.auto_recall {
                    "[x] Enabled".into()
                } else {
                    "[ ] Disabled".into()
                }
            }
            ConfigField::SchedulerEnabled => {
                if self.scheduler_enabled {
                    "[x] Enabled".into()
                } else {
                    "[ ] Disabled".into()
                }
            }
            ConfigField::SchedulerIntervalSecs => self.scheduler_interval_secs.clone(),
            ConfigField::AutoL1ToL2 => self.auto_l1_to_l2.clone(),
            ConfigField::AutoL2ToL3 => self.auto_l2_to_l3.clone(),
            ConfigField::MaxL1Batch => self.max_l1_batch.clone(),
            ConfigField::RecencyDecayDays => self.recency_decay_days.clone(),
            ConfigField::RrfK => self.rrf_k.clone(),
        }
    }

    fn editable_value(&self, field: ConfigField) -> String {
        match field {
            ConfigField::StorageDataDir => self.storage_data_dir.clone(),
            ConfigField::LlmBaseUrl => self.llm_base_url.clone(),
            ConfigField::LlmApiKey => self.llm_api_key_input.clone(),
            ConfigField::LlmModel => self.llm_model.clone(),
            ConfigField::LlmTemperature => self.llm_temperature.clone(),
            ConfigField::LlmMaxTokens => self.llm_max_tokens.clone(),
            ConfigField::LlmExtraBody => self.llm_extra_input.clone(),
            ConfigField::LlmTimeoutMs => self.llm_timeout_ms.clone(),
            ConfigField::EmbBaseUrl => self.emb_base_url.clone(),
            ConfigField::EmbApiKey => self.emb_api_key_input.clone(),
            ConfigField::RankApiKey => self.rank_key_input.clone(),
            ConfigField::EmbModel => self.emb_model.clone(),
            ConfigField::EmbRevision => self.emb_revision.clone().unwrap_or_default(),
            ConfigField::EmbDimensions => self.emb_dimensions.clone(),
            ConfigField::EmbTimeoutMs => self.emb_timeout_ms.clone(),
            ConfigField::RankBaseUrl => self.rank_url.clone(),
            ConfigField::RankModel => self.rank_model.clone(),
            ConfigField::RankTimeoutMs => self.rank_timeout.clone(),
            ConfigField::RecallTimeoutMs => self.recall_timeout.clone(),
            ConfigField::DedupThreshold => self.dedup_threshold.clone(),
            ConfigField::MmrLambda => self.mmr_lambda.clone(),
            ConfigField::TaskIdleGapMins => self.task_idle_gap_mins.clone(),
            ConfigField::SchedulerIntervalSecs => self.scheduler_interval_secs.clone(),
            ConfigField::AutoL1ToL2 => self.auto_l1_to_l2.clone(),
            ConfigField::AutoL2ToL3 => self.auto_l2_to_l3.clone(),
            ConfigField::MaxL1Batch => self.max_l1_batch.clone(),
            ConfigField::RecencyDecayDays => self.recency_decay_days.clone(),
            ConfigField::RrfK => self.rrf_k.clone(),
            ConfigField::LlmProvider => self.llm_provider.clone(),
            ConfigField::EmbProvider => self.emb_provider.clone(),
            ConfigField::LlmProtocol
            | ConfigField::LlmOutputPolicy
            | ConfigField::LlmSendTemperature
            | ConfigField::LlmEnabled
            | ConfigField::EmbEnabled
            | ConfigField::WorkEmbedding
            | ConfigField::RankEnabled
            | ConfigField::DedupEnabled
            | ConfigField::AutoCapture
            | ConfigField::AutoRecall
            | ConfigField::SchedulerEnabled => String::new(),
        }
    }

    fn budget_label(&self) -> String {
        let limits = &self.llm_limits;
        let mode = if self.llm_budget.automatic {
            "auto"
        } else {
            "fixed"
        };
        let value = |v: Option<u32>| v.map_or_else(|| "?".to_string(), |n| n.to_string());
        let source = match limits.source {
            Some(crate::memory::config::tokens::LimitSource::ModelList) => "catalog",
            Some(crate::memory::config::tokens::LimitSource::Manual) => "manual",
            None => "unknown",
        };
        format!(
            "{} {mode} · B auto {} · {source} · in {} / window {} / out {}",
            self.llm_max_tokens,
            limits.suggested(),
            value(limits.max_input_tokens),
            value(limits.context_window),
            value(limits.max_output_tokens)
        )
    }

    fn reset_llm_options(&mut self) {
        self.llm_limits = Default::default();
        self.llm_extra_input = if self.llm_extra_set {
            "{}".into()
        } else {
            String::new()
        };
    }

    fn set_value(&mut self, field: ConfigField, val: String) {
        if matches!(field, ConfigField::LlmProvider | ConfigField::LlmModel)
            && self.editable_value(field).trim() != val.trim()
        {
            self.reset_llm_options();
        }
        match field {
            ConfigField::StorageDataDir => self.storage_data_dir = val,
            ConfigField::LlmProvider => self.llm_provider = val,
            ConfigField::LlmBaseUrl => {
                if crate::memory::config::set_provider_url(
                    &mut self.llm_base_url,
                    &mut self.llm_api_key_input,
                    &val,
                ) {
                    self.llm_clear_key = self.llm_api_key_set;
                    self.reset_llm_options();
                }
            }
            ConfigField::LlmApiKey => {
                self.llm_limits = Default::default();
                self.llm_api_key_input = val;
                self.llm_clear_key = false;
            }
            ConfigField::LlmModel => self.llm_model = val,
            ConfigField::LlmTemperature => self.llm_temperature = val,
            ConfigField::LlmMaxTokens => {
                self.llm_budget.automatic = false;
                self.llm_max_tokens = val;
            }
            ConfigField::LlmTimeoutMs => self.llm_timeout_ms = val,
            ConfigField::LlmExtraBody => self.llm_extra_input = val,
            ConfigField::EmbProvider => self.emb_provider = val,
            ConfigField::EmbBaseUrl => {
                if crate::memory::config::set_provider_url(
                    &mut self.emb_base_url,
                    &mut self.emb_api_key_input,
                    &val,
                ) {
                    self.emb_clear_key = self.emb_api_key_set;
                }
            }
            ConfigField::EmbApiKey => {
                self.emb_api_key_input = val;
                self.emb_clear_key = false;
            }
            ConfigField::EmbModel => self.emb_model = val,
            ConfigField::EmbRevision => self.emb_revision = self.emb_revision.as_ref().map(|_| val),
            ConfigField::EmbDimensions => self.emb_dimensions = val,
            ConfigField::EmbTimeoutMs => self.emb_timeout_ms = val,
            ConfigField::RankBaseUrl => {
                if crate::memory::config::set_provider_url(
                    &mut self.rank_url,
                    &mut self.rank_key_input,
                    &val,
                ) {
                    self.rank_clear = self.rank_key_set;
                }
            }
            ConfigField::RankModel => self.rank_model = val,
            ConfigField::RankTimeoutMs => self.rank_timeout = val,
            ConfigField::RecallTimeoutMs => self.recall_timeout = val,
            ConfigField::RankApiKey => {
                self.rank_key_input = val;
                self.rank_clear = false;
            }
            ConfigField::DedupThreshold => self.dedup_threshold = val,
            ConfigField::MmrLambda => self.mmr_lambda = val,
            ConfigField::TaskIdleGapMins => self.task_idle_gap_mins = val,
            ConfigField::SchedulerIntervalSecs => self.scheduler_interval_secs = val,
            ConfigField::AutoL1ToL2 => self.auto_l1_to_l2 = val,
            ConfigField::AutoL2ToL3 => self.auto_l2_to_l3 = val,
            ConfigField::MaxL1Batch => self.max_l1_batch = val,
            ConfigField::RecencyDecayDays => self.recency_decay_days = val,
            ConfigField::RrfK => self.rrf_k = val,
            ConfigField::LlmProtocol
            | ConfigField::LlmOutputPolicy
            | ConfigField::LlmSendTemperature
            | ConfigField::LlmEnabled
            | ConfigField::EmbEnabled
            | ConfigField::WorkEmbedding
            | ConfigField::RankEnabled
            | ConfigField::DedupEnabled
            | ConfigField::AutoCapture
            | ConfigField::AutoRecall
            | ConfigField::SchedulerEnabled => {}
        }
        self.dirty = true;
    }

    fn select_protocol(&mut self, protocol: LlmProtocol) {
        self.llm_protocol = protocol;
        self.llm_output_policy = OutputPolicy::recommended(protocol);
        self.llm_send_temperature = false;
        self.reset_llm_options();
        self.dirty = true;
    }

    fn cycle_llm_preset(&mut self) {
        if self.presets.is_empty() {
            return;
        }
        let next_idx = self
            .presets
            .iter()
            .position(|p| p.id == self.llm_provider)
            .map_or(0, |i| (i + 1) % self.presets.len());
        self.reset_llm_options();
        if self.capabilities.iter().any(|c| c == "llm_protocols_v1") {
            let protocol = match self.presets[next_idx].id.as_str() {
                "openai" => LlmProtocol::Responses,
                "anthropic" => LlmProtocol::AnthropicMessages,
                _ => LlmProtocol::ChatCompletions,
            };
            self.select_protocol(protocol);
            if protocol == LlmProtocol::ChatCompletions {
                self.llm_output_policy = OutputPolicy::MaxTokens;
            }
        }
        let preset = &self.presets[next_idx];
        self.llm_provider = preset.id.clone();
        self.llm_model = preset.default_llm_model.clone();
        self.set_value(ConfigField::LlmBaseUrl, preset.base_url.clone());
    }

    fn cycle_emb_preset(&mut self) {
        if self.presets.is_empty() {
            return;
        }
        let next_idx = self
            .presets
            .iter()
            .position(|p| p.id == self.emb_provider)
            .map_or(0, |i| (i + 1) % self.presets.len());
        let preset = &self.presets[if self.presets[next_idx].id == "anthropic" {
            (next_idx + 1) % self.presets.len()
        } else {
            next_idx
        }];
        self.emb_provider = preset.id.clone();
        if !preset.default_embedding_model.is_empty() {
            self.emb_model = preset.default_embedding_model.clone();
        }
        self.set_value(ConfigField::EmbBaseUrl, preset.base_url.clone());
    }

    fn to_update_request(&self) -> Result<ConfigUpdateRequest, String> {
        let auto_l1 = self
            .auto_l1_to_l2
            .trim()
            .parse::<usize>()
            .map_err(|_| "invalid auto_l1_to_l2 threshold".to_owned())?;
        let auto_l2 = self
            .auto_l2_to_l3
            .trim()
            .parse::<usize>()
            .map_err(|_| "invalid auto_l2_to_l3 threshold".to_owned())?;
        let max_batch = self
            .max_l1_batch
            .trim()
            .parse::<usize>()
            .map_err(|_| "invalid max_l1_per_batch".to_owned())?;
        let decay_days = self
            .recency_decay_days
            .trim()
            .parse::<f64>()
            .map_err(|_| "invalid recency_decay_days".to_owned())?;
        let rrf_k = self
            .rrf_k
            .trim()
            .parse::<f64>()
            .map_err(|_| "invalid rrf_k".to_owned())?;
        let dedup_threshold = self
            .dedup_threshold
            .trim()
            .parse::<f64>()
            .map_err(|_| "invalid dedup_similarity_threshold".to_owned())?;
        let mmr_lambda = self
            .mmr_lambda
            .trim()
            .parse::<f64>()
            .map_err(|_| "invalid mmr_lambda".to_owned())?;
        let task_idle_gap_mins = self
            .task_idle_gap_mins
            .trim()
            .parse::<u64>()
            .map_err(|_| "invalid task_idle_gap_mins".to_owned())?;
        let scheduler_interval_secs = self
            .scheduler_interval_secs
            .trim()
            .parse::<u64>()
            .map_err(|_| "invalid scheduler_interval_secs".to_owned())?;

        Ok(ConfigUpdateRequest {
            storage: Some(StorageConfigUpdate {
                data_dir: Some(self.storage_data_dir.clone()),
            }),
            llm: self.draft(Target::Llm, false)?.llm,
            embedding: self.draft(Target::Embedding, false)?.embedding,
            rerank: self.draft(Target::Rerank, false)?.rerank,
            consolidation: Some(ConsolidationConfigUpdate {
                work_embedding: Some(self.work_embedding),
                recall_timeout_ms: Some(
                    self.recall_timeout
                        .trim()
                        .parse()
                        .map_err(|_| "invalid recall budget")?,
                ),
                auto_l1_to_l2_threshold: Some(auto_l1),
                auto_l2_to_l3_threshold: Some(auto_l2),
                max_l1_per_batch: Some(max_batch),
                recency_decay_days: Some(decay_days),
                rrf_k: Some(rrf_k),
                dedup_enabled: Some(self.dedup_enabled),
                dedup_similarity_threshold: Some(dedup_threshold),
                mmr_lambda: Some(mmr_lambda),
                task_idle_gap_mins: Some(task_idle_gap_mins),
                auto_capture: Some(self.auto_capture),
                auto_recall: Some(self.auto_recall),
                scheduler_enabled: Some(self.scheduler_enabled),
                scheduler_interval_secs: Some(scheduler_interval_secs),
                ..Default::default()
            }),
        })
    }
}

enum InputModal {
    EditConfigField {
        field: ConfigField,
        buffer: String,
        reveal_secret: bool,
    },
    AddMemory {
        agent_id: String,
        tier: MemoryTier,
        step: usize, // 0: title, 1: content, 2: tags
        title: String,
        content: String,
        tags: String,
    },
    AddKb {
        step: usize, // 0: title, 1: content, 2: tags
        title: String,
        content: String,
        tags: String,
    },
    SearchQuery {
        buffer: String,
    },
}

struct Timeline {
    page: crate::memory::store::episodes::EpisodePage,
    cursors: Vec<i64>,
    scroll: u16,
}

struct App {
    client: AdminClient,
    tab: Tab,
    health: Option<HealthInfo>,
    stats: Option<MemoryStats>,
    scheduler: Option<SchedulerStatus>,
    config_form: ConfigForm,
    config_idx: usize,
    probes: Probes,
    picker: Option<Picker>,
    zh: bool,

    agents: Vec<AgentStats>,
    agent_idx: usize,
    mem_focus_right: bool,
    tier_filter: TierFilter,
    memories: Vec<MemoryItem>,
    skills: Vec<SkillItem>,
    tasks: Vec<TaskRecord>,
    timeline: Option<Timeline>,
    mem_idx: usize,

    kb_docs: Vec<KbDocument>,
    kb_idx: usize,

    search_query: String,
    search_scope: SearchScopeMode,
    search_hits: Vec<SearchHit>,
    search_idx: usize,

    modal: Option<InputModal>,
    status_line: String,
    status_is_error: bool,
    should_quit: bool,
}

impl App {
    async fn init(client: AdminClient) -> Result<Self, String> {
        let health = client.health().await?;
        let masked = client.get_config().await?;
        let stats = client.stats().await?;
        let scheduler = client.scheduler_status().await.ok();
        let agents = stats.agents.clone();
        let mut app = Self {
            client,
            tab: Tab::Config,
            health: Some(health),
            stats: Some(stats),
            scheduler,
            config_form: ConfigForm::from_masked(&masked),
            config_idx: 0,
            probes:Default::default(),
            picker:None,
            zh:false,
            agents,
            agent_idx: 0,
            mem_focus_right: false,
            tier_filter: TierFilter::All,
            memories: Vec::new(),
            skills: Vec::new(),
            tasks: Vec::new(),
            timeline: None,
            mem_idx: 0,
            kb_docs: Vec::new(),
            kb_idx: 0,
            search_query: String::new(),
            search_scope: SearchScopeMode::AllWithAgent,
            search_hits: Vec::new(),
            search_idx: 0,
            modal: None,
            status_line: "Connected. Use Tab/1-5 to navigate, Enter to edit, s to save, t to test API, q to quit.".into(),
            status_is_error: false,
            should_quit: false,
        };
        app.refresh_memories().await;
        app.refresh_kb().await;
        Ok(app)
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_line = msg.into();
        self.status_is_error = is_error;
    }

    fn selected_agent_id(&self) -> Option<String> {
        self.agents.get(self.agent_idx).map(|a| a.agent_id.clone())
    }

    async fn refresh_all(&mut self) {
        self.probes.reset();
        match self.client.health().await {
            Ok(h) => self.health = Some(h),
            Err(e) => {
                self.set_status(format!("Health refresh failed: {e}"), true);
                return;
            }
        }
        match self.client.get_config().await {
            Ok(cfg) => self.config_form = ConfigForm::from_masked(&cfg),
            Err(e) => {
                self.set_status(format!("Config refresh failed: {e}"), true);
                return;
            }
        }
        match self.client.stats().await {
            Ok(s) => {
                self.agents = s.agents.clone();
                if self.agent_idx >= self.agents.len() && !self.agents.is_empty() {
                    self.agent_idx = self.agents.len() - 1;
                }
                self.stats = Some(s);
            }
            Err(e) => {
                self.set_status(format!("Stats refresh failed: {e}"), true);
                return;
            }
        }
        self.scheduler = self.client.scheduler_status().await.ok();
        self.refresh_memories().await;
        self.refresh_kb().await;
        self.set_status("Reloaded from Admin API.", false);
    }

    async fn refresh_memories(&mut self) {
        self.timeline = None;
        let Some(agent_id) = self.selected_agent_id() else {
            self.memories.clear();
            self.skills.clear();
            self.tasks.clear();
            self.mem_idx = 0;
            return;
        };
        match self.tier_filter {
            TierFilter::Skills => match self.client.list_skills(&agent_id, 100, 0).await {
                Ok((items, _)) => {
                    self.skills = items;
                    if self.mem_idx >= self.skills.len() && !self.skills.is_empty() {
                        self.mem_idx = self.skills.len() - 1;
                    } else if self.skills.is_empty() {
                        self.mem_idx = 0;
                    }
                }
                Err(e) => self.set_status(format!("Failed to load skills: {e}"), true),
            },
            TierFilter::Tasks => match self.client.list_tasks(&agent_id, 100, 0).await {
                Ok((items, _)) => {
                    self.tasks = items;
                    if self.mem_idx >= self.tasks.len() && !self.tasks.is_empty() {
                        self.mem_idx = self.tasks.len() - 1;
                    } else if self.tasks.is_empty() {
                        self.mem_idx = 0;
                    }
                }
                Err(e) => self.set_status(format!("Failed to load tasks: {e}"), true),
            },
            _ => match self
                .client
                .list_memories(&agent_id, self.tier_filter.as_tier(), None, None, 100, 0)
                .await
            {
                Ok((items, _)) => {
                    self.memories = items;
                    if self.mem_idx >= self.memories.len() && !self.memories.is_empty() {
                        self.mem_idx = self.memories.len() - 1;
                    } else if self.memories.is_empty() {
                        self.mem_idx = 0;
                    }
                }
                Err(e) => self.set_status(format!("Failed to load memories: {e}"), true),
            },
        }
    }

    async fn refresh_kb(&mut self) {
        match self.client.list_kb_documents(None, 100, 0).await {
            Ok((docs, _)) => {
                self.kb_docs = docs;
                if self.kb_idx >= self.kb_docs.len() && !self.kb_docs.is_empty() {
                    self.kb_idx = self.kb_docs.len() - 1;
                } else if self.kb_docs.is_empty() {
                    self.kb_idx = 0;
                }
            }
            Err(e) => self.set_status(format!("Failed to load KB documents: {e}"), true),
        }
    }

    async fn save_config(&mut self) {
        match self.config_form.to_update_request() {
            Ok(update) => match self.client.update_config(&update).await {
                Ok(saved) => {
                    self.probes.reset();
                    self.config_form = ConfigForm::from_masked(&saved);
                    if let Ok(h) = self.client.health().await {
                        self.health = Some(h);
                    }
                    self.set_status(
                        "Configuration saved securely (0600) and hot-reloaded!",
                        false,
                    );
                }
                Err(e) => self.set_status(format!("Save failed: {e}"), true),
            },
            Err(e) => self.set_status(format!("Validation error: {e}"), true),
        }
    }

    async fn run_search(&mut self) {
        let q = self.search_query.trim().to_owned();
        if q.is_empty() {
            self.set_status("Enter a non-empty search query first.", true);
            return;
        }
        let (agent_id, scopes) = match self.search_scope {
            SearchScopeMode::KbOnly => (None, vec!["kb".into()]),
            SearchScopeMode::AgentOnly => {
                let Some(aid) = self.selected_agent_id() else {
                    self.set_status("No Agent ID available; switch to Shared KB Only.", true);
                    return;
                };
                (
                    Some(aid),
                    vec!["skill".into(), "l1".into(), "l2".into(), "l3".into()],
                )
            }
            SearchScopeMode::AllWithAgent => match self.selected_agent_id() {
                Some(aid) => (
                    Some(aid),
                    vec![
                        "skill".into(),
                        "l1".into(),
                        "l2".into(),
                        "l3".into(),
                        "kb".into(),
                    ],
                ),
                None => (None, vec!["kb".into()]),
            },
        };
        match self
            .client
            .search(&SearchRequest {
                agent_id,
                query: q,
                scopes,
                tags: Vec::new(),
                limit: Some(25),
            })
            .await
        {
            Ok(resp) => {
                let count = resp.hits.len();
                let mode = if resp.embedding_used {
                    "FTS5 + Vector RRF"
                } else {
                    "FTS5 / Keyword"
                };
                self.search_hits = resp.hits;
                self.search_idx = 0;
                self.set_status(format!("Found {count} hits ({mode})."), false);
            }
            Err(e) => self.set_status(format!("Search failed: {e}"), true),
        }
    }

    async fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        if self.picker.is_some() {
            self.picker_key(key);
            return;
        }
        if self.modal.is_some() {
            self.handle_modal_key(key).await;
            return;
        }

        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                return;
            }
            KeyCode::Tab => {
                self.tab = self.tab.next();
                return;
            }
            KeyCode::BackTab => {
                self.tab = self.tab.prev();
                return;
            }
            KeyCode::Char('1') => {
                self.tab = Tab::Config;
                return;
            }
            KeyCode::Char('2') => {
                self.tab = Tab::Memories;
                return;
            }
            KeyCode::Char('3') => {
                self.tab = Tab::KnowledgeBase;
                return;
            }
            KeyCode::Char('4') => {
                self.tab = Tab::Search;
                return;
            }
            KeyCode::Char('5') => {
                self.tab = Tab::System;
                return;
            }
            KeyCode::Char('r') => {
                self.refresh_all().await;
                return;
            }
            _ => {}
        }

        match self.tab {
            Tab::Config => self.handle_config_key(key).await,
            Tab::Memories => self.handle_memories_key(key).await,
            Tab::KnowledgeBase => self.handle_kb_key(key).await,
            Tab::Search => self.handle_search_key(key).await,
            Tab::System => {}
        }
    }

    async fn handle_config_key(&mut self, key: KeyEvent) {
        let field = ConfigField::ALL[self.config_idx];
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.config_idx = self.config_idx.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.config_idx + 1 < ConfigField::ALL.len() {
                    self.config_idx += 1;
                }
            }
            KeyCode::Char('p') => {
                if matches!(
                    field,
                    ConfigField::RankEnabled
                        | ConfigField::RankBaseUrl
                        | ConfigField::RankModel
                        | ConfigField::RankApiKey
                        | ConfigField::RankTimeoutMs
                        | ConfigField::WorkEmbedding
                        | ConfigField::RecallTimeoutMs
                ) {
                    self.set_status(
                        "Set a custom base URL for /rerank. Work models receive work order data.",
                        false,
                    );
                    return;
                }
                if matches!(
                    field,
                    ConfigField::EmbEnabled
                        | ConfigField::EmbProvider
                        | ConfigField::EmbBaseUrl
                        | ConfigField::EmbApiKey
                        | ConfigField::EmbModel
                        | ConfigField::EmbRevision
                        | ConfigField::EmbDimensions
                        | ConfigField::EmbTimeoutMs
                ) {
                    self.config_form.cycle_emb_preset();
                    self.set_status(
                        format!(
                            "Applied Embedding preset: {}",
                            self.config_form.emb_provider
                        ),
                        false,
                    );
                } else {
                    self.config_form.cycle_llm_preset();
                    self.set_status(
                        format!("Applied LLM preset: {}", self.config_form.llm_provider),
                        false,
                    );
                }
            }
            KeyCode::Char('x' | 'e' | ' ') | KeyCode::Enter
                if field == ConfigField::LlmExtraBody && !self.supports("llm_extra_body") =>
            {
                self.set_status(
                    "Upgrade the service before setting extra LLM parameters.",
                    true,
                );
            }
            KeyCode::Char('x') => match field {
                ConfigField::LlmExtraBody => {
                    self.config_form.set_value(field, "{}".into());
                    self.draft_changed(field);
                }
                ConfigField::RankApiKey => {
                    self.config_form.rank_key_input.clear();
                    self.config_form.rank_clear = true;
                    self.config_form.dirty = true;
                }
                ConfigField::LlmApiKey => {
                    self.config_form.llm_api_key_input.clear();
                    self.config_form.llm_limits = Default::default();
                    self.config_form.llm_clear_key = true;
                    self.config_form.dirty = true;
                    self.set_status("Marked LLM API key to be cleared on save.", false);
                }
                ConfigField::EmbApiKey => {
                    self.config_form.emb_api_key_input.clear();
                    self.config_form.emb_clear_key = true;
                    self.config_form.dirty = true;
                    self.set_status("Marked Embedding API key to be cleared on save.", false);
                }
                _ => {}
            },
            KeyCode::Enter if field.is_model() && self.supports("model_discovery") => {
                self.open_picker(field.target().unwrap());
            }
            KeyCode::Enter | KeyCode::Char('e' | ' ') => match field {
                ConfigField::EmbRevision if self.config_form.emb_revision.is_none() => {
                    self.set_status(
                        "Upgrade the daemon before changing the embedding revision.",
                        true,
                    );
                }
                ConfigField::LlmEnabled => {
                    self.config_form.llm_enabled = !self.config_form.llm_enabled;
                    self.config_form.dirty = true;
                }
                ConfigField::WorkEmbedding => {
                    self.config_form.work_embedding = !self.config_form.work_embedding;
                    self.config_form.dirty = true;
                }
                ConfigField::RankEnabled => {
                    self.config_form.rank_enabled = !self.config_form.rank_enabled;
                    self.config_form.dirty = true;
                }
                ConfigField::EmbEnabled => {
                    self.config_form.emb_enabled = !self.config_form.emb_enabled;
                    self.config_form.dirty = true;
                }
                ConfigField::DedupEnabled => {
                    self.config_form.dedup_enabled = !self.config_form.dedup_enabled;
                    self.config_form.dirty = true;
                }
                ConfigField::AutoCapture => {
                    self.config_form.auto_capture = !self.config_form.auto_capture;
                    self.config_form.dirty = true;
                }
                ConfigField::AutoRecall => {
                    self.config_form.auto_recall = !self.config_form.auto_recall;
                    self.config_form.dirty = true;
                }
                ConfigField::SchedulerEnabled => {
                    self.config_form.scheduler_enabled = !self.config_form.scheduler_enabled;
                    self.config_form.dirty = true;
                }
                ConfigField::LlmProtocol
                | ConfigField::LlmOutputPolicy
                | ConfigField::LlmSendTemperature
                    if !self.supports("llm_protocols_v1") =>
                {
                    self.set_status("Upgrade the daemon before changing the LLM protocol.", true);
                }
                ConfigField::LlmProtocol => {
                    self.config_form
                        .select_protocol(match self.config_form.llm_protocol {
                            LlmProtocol::ChatCompletions => LlmProtocol::Responses,
                            LlmProtocol::Responses => LlmProtocol::AnthropicMessages,
                            LlmProtocol::AnthropicMessages => LlmProtocol::ChatCompletions,
                        });
                    self.draft_changed(field);
                    self.set_status(
                        "Extra parameters reset. Check the endpoint, model and output budget.",
                        false,
                    );
                }
                ConfigField::LlmOutputPolicy => {
                    if self.config_form.llm_protocol == LlmProtocol::ChatCompletions {
                        self.config_form.llm_output_policy =
                            if self.config_form.llm_output_policy == OutputPolicy::MaxTokens {
                                OutputPolicy::MaxCompletionTokens
                            } else {
                                OutputPolicy::MaxTokens
                            };
                        self.config_form.dirty = true;
                        self.draft_changed(field);
                    } else {
                        self.set_status("This protocol has one output field.", false);
                    }
                }
                ConfigField::LlmSendTemperature => {
                    self.config_form.llm_send_temperature = !self.config_form.llm_send_temperature;
                    self.config_form.dirty = true;
                    self.draft_changed(field);
                }
                ConfigField::LlmProvider => self.config_form.cycle_llm_preset(),
                ConfigField::EmbProvider => self.config_form.cycle_emb_preset(),
                _ if key.code == KeyCode::Char(' ') => {}
                other => {
                    self.modal = Some(InputModal::EditConfigField {
                        field: other,
                        buffer: self.config_form.editable_value(other),
                        reveal_secret: false,
                    });
                }
            },
            KeyCode::Char('s') => self.save_config().await,
            KeyCode::Char('B')
                if self.supports("llm_budget_v1") && field.target() == Some(Target::Llm) =>
            {
                let suggested = self.config_form.llm_limits.suggested();
                if suggested < 64 {
                    self.set_status("This model cannot provide 64 output tokens.", true);
                } else {
                    self.config_form.llm_max_tokens = suggested.to_string();
                    self.config_form.llm_budget.automatic = true;
                    self.config_form.dirty = true;
                    self.draft_changed(ConfigField::LlmMaxTokens);
                    self.set_status(self.config_form.budget_label(), false);
                }
            }
            KeyCode::Char('t' | 'T' | 'a' | '/' | 'd' | 'Q') | KeyCode::Esc => {
                self.probe_key(key.code, field)
            }
            _ => {}
        }
        match key.code {
            KeyCode::Char('x') if field.is_secret() => self.draft_changed(field),
            KeyCode::Char('p') => {
                self.draft_changed(if field.target() == Some(Target::Embedding) {
                    ConfigField::EmbProvider
                } else {
                    ConfigField::LlmProvider
                })
            }
            KeyCode::Enter | KeyCode::Char('e' | ' ')
                if matches!(
                    field,
                    ConfigField::LlmEnabled
                        | ConfigField::EmbEnabled
                        | ConfigField::RankEnabled
                        | ConfigField::LlmProvider
                        | ConfigField::EmbProvider
                ) =>
            {
                self.draft_changed(field)
            }
            _ => {}
        }
    }

    async fn show_timeline(&mut self, cursors: Vec<i64>) {
        let (Some(aid), Some(task)) = (self.selected_agent_id(), self.tasks.get(self.mem_idx))
        else {
            return;
        };
        if task.agent_id != aid {
            return;
        }
        let after = cursors.last().copied().unwrap_or_default();
        match self
            .client
            .episode_page(&aid, &task.task_id, after, 5)
            .await
        {
            Ok(page) => {
                self.timeline = Some(Timeline {
                    page,
                    cursors,
                    scroll: 0,
                });
                self.set_status(
                    "↑/↓ scroll   [/] previous/next page   Esc close timeline",
                    false,
                );
            }
            Err(e) => self.set_status(format!("Failed to read episode: {e}"), true),
        }
    }

    async fn handle_memories_key(&mut self, key: KeyEvent) {
        if let Some(view) = &mut self.timeline {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.timeline = None,
                KeyCode::Up | KeyCode::Char('k') => view.scroll = view.scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => view.scroll = view.scroll.saturating_add(1),
                KeyCode::PageDown => view.scroll = view.scroll.saturating_add(10),
                KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(10),
                KeyCode::Char(']') => {
                    if let Some(after) = view.page.next_after_id {
                        let mut cursors = view.cursors.clone();
                        cursors.push(after);
                        self.show_timeline(cursors).await;
                    }
                }
                KeyCode::Char('[') if !view.cursors.is_empty() => {
                    let mut cursors = view.cursors.clone();
                    cursors.pop();
                    self.show_timeline(cursors).await;
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Enter if self.tier_filter == TierFilter::Tasks => {
                self.show_timeline(vec![]).await
            }
            KeyCode::Left | KeyCode::Char('h') => self.mem_focus_right = false,
            KeyCode::Right | KeyCode::Char('l') => self.mem_focus_right = true,
            KeyCode::Up | KeyCode::Char('k') => {
                if !self.mem_focus_right {
                    if self.agent_idx > 0 {
                        self.agent_idx -= 1;
                        self.refresh_memories().await;
                    }
                } else {
                    self.mem_idx = self.mem_idx.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let right_len = match self.tier_filter {
                    TierFilter::Skills => self.skills.len(),
                    TierFilter::Tasks => self.tasks.len(),
                    _ => self.memories.len(),
                };
                if !self.mem_focus_right {
                    if self.agent_idx + 1 < self.agents.len() {
                        self.agent_idx += 1;
                        self.refresh_memories().await;
                    }
                } else if self.mem_idx + 1 < right_len {
                    self.mem_idx += 1;
                }
            }
            KeyCode::Char('f') => {
                self.tier_filter = self.tier_filter.next();
                self.mem_idx = 0;
                self.refresh_memories().await;
                self.set_status(format!("View filter: {}", self.tier_filter.label()), false);
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                let mode = if key.code == KeyCode::Char('Y') {
                    "local"
                } else {
                    "auto"
                };
                if let Some(aid) = self.selected_agent_id() {
                    self.set_status(
                        format!("Crystallizing skills for agent {aid} ({mode})..."),
                        false,
                    );
                    match self.client.crystallize_skills(&aid, mode).await {
                        Ok(rep) => {
                            self.set_status(
                                format!(
                                    "Crystallized {} skills for agent {aid} ({}) from {} memories.",
                                    rep.skills.len(),
                                    rep.mode,
                                    rep.source_memories_used
                                ),
                                false,
                            );
                            self.refresh_all().await;
                        }
                        Err(e) => {
                            self.set_status(format!("Skill crystallization failed: {e}"), true)
                        }
                    }
                }
            }
            KeyCode::Char('a') => {
                let agent_id = self.selected_agent_id().unwrap_or_else(|| "1".into());
                let tier = self.tier_filter.as_tier().unwrap_or(MemoryTier::L1);
                self.modal = Some(InputModal::AddMemory {
                    agent_id,
                    tier,
                    step: 0,
                    title: String::new(),
                    content: String::new(),
                    tags: String::new(),
                });
            }
            KeyCode::Char('d') => {
                if self.tier_filter == TierFilter::Skills {
                    if let (Some(aid), Some(skill)) = (
                        self.selected_agent_id(),
                        self.skills.get(self.mem_idx).cloned(),
                    ) {
                        match self.client.delete_skill(&aid, &skill.slug).await {
                            Ok(()) => {
                                self.set_status(
                                    format!("Deleted skill '{}' for agent {aid}.", skill.slug),
                                    false,
                                );
                                self.refresh_all().await;
                            }
                            Err(e) => self.set_status(format!("Delete skill failed: {e}"), true),
                        }
                    }
                } else if self.tier_filter != TierFilter::Tasks {
                    if let (Some(aid), Some(item)) = (
                        self.selected_agent_id(),
                        self.memories.get(self.mem_idx).cloned(),
                    ) {
                        match self.client.delete_memory(&aid, item.id).await {
                            Ok(()) => {
                                self.set_status(
                                    format!("Deleted memory #{} for agent {aid}.", item.id),
                                    false,
                                );
                                self.refresh_all().await;
                            }
                            Err(e) => self.set_status(format!("Delete failed: {e}"), true),
                        }
                    }
                }
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                let mode = if key.code == KeyCode::Char('C') {
                    "local"
                } else {
                    "auto"
                };
                if let Some(aid) = self.selected_agent_id() {
                    self.set_status(
                        format!("Consolidating memories for agent {aid} ({mode})..."),
                        false,
                    );
                    match self.client.consolidate(&aid, "all", mode).await {
                        Ok(rep) => {
                            self.set_status(
                                format!(
                                    "Consolidated agent {aid} ({}): L1 {}->{} L2, L2 {}->{} L3.",
                                    rep.mode,
                                    rep.l1_consumed,
                                    rep.l2_created.len(),
                                    rep.l2_consumed,
                                    rep.l3_created.len()
                                ),
                                false,
                            );
                            self.refresh_all().await;
                        }
                        Err(e) => self.set_status(format!("Consolidation failed: {e}"), true),
                    }
                }
            }
            _ => {}
        }
    }

    async fn handle_kb_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.kb_idx = self.kb_idx.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.kb_idx + 1 < self.kb_docs.len() {
                    self.kb_idx += 1;
                }
            }
            KeyCode::Char('a') => {
                self.modal = Some(InputModal::AddKb {
                    step: 0,
                    title: String::new(),
                    content: String::new(),
                    tags: String::new(),
                });
            }
            KeyCode::Char('d') => {
                if let Some(doc) = self.kb_docs.get(self.kb_idx).cloned() {
                    match self.client.delete_kb_document(&doc.doc_id).await {
                        Ok(()) => {
                            self.set_status(
                                format!("Deleted KB document '{}'.", doc.doc_id),
                                false,
                            );
                            self.refresh_all().await;
                        }
                        Err(e) => self.set_status(format!("Delete KB failed: {e}"), true),
                    }
                }
            }
            _ => {}
        }
    }

    async fn handle_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('/') | KeyCode::Enter | KeyCode::Char('e') => {
                self.modal = Some(InputModal::SearchQuery {
                    buffer: self.search_query.clone(),
                });
            }
            KeyCode::Char('s') => {
                self.search_scope = self.search_scope.next();
                self.set_status(
                    format!("Search scope: {}", self.search_scope.label()),
                    false,
                );
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.search_idx = self.search_idx.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') if self.search_idx + 1 < self.search_hits.len() => {
                self.search_idx += 1;
            }
            _ => {}
        }
    }

    async fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        match &mut modal {
            InputModal::EditConfigField {
                field,
                buffer,
                reveal_secret,
            } => match key.code {
                KeyCode::Esc => {
                    return;
                }
                KeyCode::Enter => {
                    let f = *field;
                    let val = buffer.clone();
                    if self.config_form.editable_value(f) != val {
                        self.config_form.set_value(f, val);
                        self.draft_changed(f);
                    }
                    self.set_status(format!("Updated {} (press 's' to save).", f.label()), false);
                    return;
                }
                KeyCode::Backspace => {
                    buffer.pop();
                }
                KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *reveal_secret = !*reveal_secret;
                }
                KeyCode::Char(c) => {
                    buffer.push(c);
                }
                _ => {}
            },
            InputModal::AddMemory {
                agent_id,
                tier,
                step,
                title,
                content,
                tags,
            } => match key.code {
                KeyCode::Esc => return,
                KeyCode::Tab => {
                    *tier = match *tier {
                        MemoryTier::L1 => MemoryTier::L2,
                        MemoryTier::L2 => MemoryTier::L3,
                        MemoryTier::L3 => MemoryTier::L1,
                    };
                }
                KeyCode::Enter => {
                    if *step < 2 {
                        *step += 1;
                    } else {
                        let tag_list: Vec<String> = tags
                            .split(',')
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .collect();
                        match self
                            .client
                            .add_memory(agent_id, *tier, title, content, tag_list, 0.7)
                            .await
                        {
                            Ok(created) => {
                                self.set_status(
                                    format!(
                                        "Added {} memory #{} for agent {}.",
                                        created.tier.as_str().to_uppercase(),
                                        created.id,
                                        created.agent_id
                                    ),
                                    false,
                                );
                                self.refresh_all().await;
                            }
                            Err(e) => self.set_status(format!("Add memory failed: {e}"), true),
                        }
                        return;
                    }
                }
                KeyCode::Backspace => {
                    let target = match *step {
                        0 => title,
                        1 => content,
                        _ => tags,
                    };
                    target.pop();
                }
                KeyCode::Char(c) => {
                    let target = match *step {
                        0 => title,
                        1 => content,
                        _ => tags,
                    };
                    target.push(c);
                }
                _ => {}
            },
            InputModal::AddKb {
                step,
                title,
                content,
                tags,
            } => match key.code {
                KeyCode::Esc => return,
                KeyCode::Enter => {
                    if *step < 2 {
                        *step += 1;
                    } else {
                        let tag_list: Vec<String> = tags
                            .split(',')
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .collect();
                        match self
                            .client
                            .upsert_kb_document(None, title, "tui", content, tag_list)
                            .await
                        {
                            Ok(doc) => {
                                self.set_status(
                                    format!("Saved shared KB document '{}'.", doc.doc_id),
                                    false,
                                );
                                self.refresh_all().await;
                            }
                            Err(e) => self.set_status(format!("Save KB failed: {e}"), true),
                        }
                        return;
                    }
                }
                KeyCode::Backspace => {
                    let target = match *step {
                        0 => title,
                        1 => content,
                        _ => tags,
                    };
                    target.pop();
                }
                KeyCode::Char(c) => {
                    let target = match *step {
                        0 => title,
                        1 => content,
                        _ => tags,
                    };
                    target.push(c);
                }
                _ => {}
            },
            InputModal::SearchQuery { buffer } => match key.code {
                KeyCode::Esc => return,
                KeyCode::Enter => {
                    self.search_query = buffer.clone();
                    self.run_search().await;
                    return;
                }
                KeyCode::Backspace => {
                    buffer.pop();
                }
                KeyCode::Char(c) => {
                    buffer.push(c);
                }
                _ => {}
            },
        }
        self.modal = Some(modal);
    }

    fn draw(&self, frame: &mut Frame<'_>) {
        let layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(10),
                Constraint::Length(3),
            ])
            .split(frame.area());

        let titles: Vec<Line<'_>> = Tab::ALL
            .iter()
            .map(|t| Line::from(Span::raw(t.title())))
            .collect();
        let header_title = format!(
            " MemOS Persistent Memory Manager — {} ",
            self.client.transport_label()
        );
        let tabs = Tabs::new(titles)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(header_title)
                    .border_style(Style::default().fg(Color::Cyan)),
            )
            .select(self.tab as usize)
            .highlight_style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );
        frame.render_widget(tabs, layout[0]);

        match self.tab {
            Tab::Config => self.draw_config_tab(frame, layout[1]),
            Tab::Memories => self.draw_memories_tab(frame, layout[1]),
            Tab::KnowledgeBase => self.draw_kb_tab(frame, layout[1]),
            Tab::Search => self.draw_search_tab(frame, layout[1]),
            Tab::System => self.draw_system_tab(frame, layout[1]),
        }

        let status_style = if self.status_is_error {
            Style::default().fg(Color::LightRed)
        } else {
            Style::default().fg(Color::LightGreen)
        };
        let footer = Paragraph::new(Line::from(Span::styled(&self.status_line, status_style)))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Status | Tab/1-5 Switch | r Reload | q Quit "),
            );
        frame.render_widget(footer, layout[2]);

        if let Some(modal) = &self.modal {
            self.draw_modal(frame, modal);
        } else if let Some(picker) = &self.picker {
            picker.draw(self, frame);
        }
    }

    fn draw_config_tab(&self, frame: &mut Frame<'_>, area: Rect) {
        let chunks = if area.width < 98 {
            Layout::vertical([Constraint::Min(4), Constraint::Length(11)]).split(area)
        } else {
            Layout::horizontal([Constraint::Percentage(52), Constraint::Percentage(48)]).split(area)
        };

        let items: Vec<ListItem<'_>> = ConfigField::ALL
            .iter()
            .map(|&field| {
                let value = self.config_form.display_value(field);
                if field.is_model() {
                    return self.model_line(field, value, chunks[0].width);
                }
                let line = Line::from(vec![
                    Span::styled(
                        format!("{:<24}", field.label()),
                        Style::default().fg(Color::Cyan),
                    ),
                    Span::raw(value),
                ]);
                ListItem::new(line)
            })
            .collect();
        let mut state = ListState::default();
        state.select(Some(self.config_idx));
        let dirty_tag = if self.config_form.dirty {
            " [UNSAVED]"
        } else {
            ""
        };
        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(format!(
                        " {}{dirty_tag} · Enter · p · s · x ",
                        if self.zh {
                            "模型设置"
                        } else {
                            "Model Config"
                        }
                    ))
                    .title_bottom(if self.zh {
                        " Enter 选模型  e 手填  s 保存 "
                    } else {
                        " Enter Pick   e Edit   s Save "
                    }),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(list, chunks[0], &mut state);

        self.draw_probes(frame, chunks[1]);
    }

    fn draw_memories_tab(&self, frame: &mut Frame<'_>, area: Rect) {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(24),
                Constraint::Percentage(38),
                Constraint::Percentage(38),
            ])
            .split(area);

        let agent_items: Vec<ListItem<'_>> = if self.agents.is_empty() {
            vec![ListItem::new("(No agents yet — press 'a' to add)")]
        } else {
            self.agents
                .iter()
                .map(|a| {
                    ListItem::new(format!(
                        "Agent {}  L1:{} L2:{} L3:{} S:{}",
                        a.agent_id, a.l1_count, a.l2_count, a.l3_count, a.skill_count
                    ))
                })
                .collect()
        };
        let mut a_state = ListState::default();
        if !self.agents.is_empty() {
            a_state.select(Some(self.agent_idx));
        }
        let a_border = if !self.mem_focus_right {
            Color::Yellow
        } else {
            Color::Gray
        };
        let agent_list = List::new(agent_items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(a_border))
                    .title(" Agents (h/l focus) "),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(agent_list, cols[0], &mut a_state);

        let (mem_items, list_len): (Vec<ListItem<'_>>, usize) = match self.tier_filter {
            TierFilter::Skills => {
                if self.skills.is_empty() {
                    (
                        vec![ListItem::new("(No crystallized skills — press 'y' or 'Y')")],
                        0,
                    )
                } else {
                    (
                        self.skills
                            .iter()
                            .map(|s| ListItem::new(format!("[SKILL v{}] {}", s.version, s.name)))
                            .collect(),
                        self.skills.len(),
                    )
                }
            }
            TierFilter::Tasks => {
                if self.tasks.is_empty() {
                    (vec![ListItem::new("(No tasks recorded yet)")], 0)
                } else {
                    (
                        self.tasks
                            .iter()
                            .map(|t| {
                                ListItem::new(format!(
                                    "[{}] {} ({} msgs)",
                                    t.status.to_uppercase(),
                                    t.title,
                                    t.message_count
                                ))
                            })
                            .collect(),
                        self.tasks.len(),
                    )
                }
            }
            _ => {
                if self.memories.is_empty() {
                    (vec![ListItem::new("(No memories in this filter)")], 0)
                } else {
                    (
                        self.memories
                            .iter()
                            .map(|m| {
                                let badge = m.tier.as_str().to_uppercase();
                                let label = if m.title.is_empty() {
                                    m.content.chars().take(40).collect::<String>()
                                } else {
                                    m.title.clone()
                                };
                                ListItem::new(format!("[{badge}] #{} {label}", m.id))
                            })
                            .collect(),
                        self.memories.len(),
                    )
                }
            }
        };
        let mut m_state = ListState::default();
        if list_len > 0 {
            m_state.select(Some(self.mem_idx.min(list_len - 1)));
        }
        let m_border = if self.mem_focus_right {
            Color::Yellow
        } else {
            Color::Gray
        };
        let mem_list = List::new(mem_items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(m_border))
                    .title(format!(
                        " {} | f Filter | a Add | c/C Consolidate | y/Y Skill | d Del ",
                        self.tier_filter.label()
                    )),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(mem_list, cols[1], &mut m_state);

        let detail_lines = match self.tier_filter {
            TierFilter::Skills => {
                if let Some(s) = self.skills.get(self.mem_idx) {
                    let mut out = vec![
                        Line::from(Span::styled(
                            format!("Skill '{}' (v{}) — Agent {}", s.name, s.version, s.agent_id),
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        )),
                        Line::from(format!(
                            "Slug: {} | Quality: {:.2} | Search hits: {} | Reported uses: {}",
                            s.slug, s.quality_score, s.retrieval_count, s.usage_count
                        )),
                        Line::from(format!("File: {}", s.skill_file)),
                        Line::from(format!("Tags: {}", s.tags.join(", "))),
                        Line::from(""),
                        Line::from(s.description.clone()),
                    ];
                    if !s.invocation_guide.is_empty() {
                        out.push(Line::from(""));
                        out.push(Line::from(format!("Guide: {}", s.invocation_guide)));
                    }
                    if !s.procedure.is_empty() {
                        out.push(Line::from(""));
                        out.push(Line::from("Procedure:"));
                        for (i, step) in s.procedure.iter().enumerate() {
                            out.push(Line::from(format!("  {}. {step}", i + 1)));
                        }
                    }
                    out
                } else {
                    vec![Line::from(
                        "Select a crystallized skill to inspect details.",
                    )]
                }
            }
            TierFilter::Tasks => {
                if let Some(view) = &self.timeline {
                    let mut out = vec![Line::from(format!(
                        "Episode {} • page {}{}",
                        view.page.episode.task_id,
                        view.cursors.len() + 1,
                        if view.page.next_after_id.is_some() {
                            "  ] next"
                        } else {
                            "  (end)"
                        }
                    ))];
                    for item in &view.page.traces {
                        let trace = &item.metadata["trace"];
                        let harness = trace["harness"].as_str().unwrap_or("messages");
                        let status = trace["status"].as_str().unwrap_or_default();
                        out.push(Line::from(Span::styled(
                            format!(
                                "#{}  {}  {}  {}",
                                item.id,
                                harness,
                                status,
                                item.session_id.as_deref().unwrap_or_default()
                            ),
                            Style::default().fg(Color::Yellow),
                        )));
                        out.extend(item.content.lines().map(Line::from));
                        out.push(Line::from(""));
                    }
                    out
                } else if let Some(t) = self.tasks.get(self.mem_idx) {
                    let mut out = vec![
                        Line::from("Enter to replay L1 traces"),
                        Line::from(Span::styled(
                            format!("Task '{}' [{}] — Agent {}", t.task_id, t.status, t.agent_id),
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        )),
                        Line::from(format!(
                            "Session: {} | Messages: {}",
                            t.session_id, t.message_count
                        )),
                        Line::from(format!("Title: {}", t.title)),
                        Line::from(format!("Goal: {}", t.goal)),
                        Line::from(format!("Outcome: {}", t.outcome)),
                        Line::from(""),
                        Line::from(t.summary.clone()),
                    ];
                    if !t.key_steps.is_empty() {
                        out.push(Line::from(""));
                        out.push(Line::from("Key Steps:"));
                        for step in &t.key_steps {
                            out.push(Line::from(format!("  • {step}")));
                        }
                    }
                    out
                } else {
                    vec![Line::from("Select a task to inspect its summary.")]
                }
            }
            _ => {
                if let Some(m) = self.memories.get(self.mem_idx) {
                    vec![
                        Line::from(Span::styled(
                            format!(
                                "Memory #{} [{}] — Agent {}",
                                m.id,
                                m.tier.as_str().to_uppercase(),
                                m.agent_id
                            ),
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        )),
                        Line::from(format!("Title: {}", m.title)),
                        Line::from(format!(
                            "Status: {} | Importance: {:.2} | Value: {:.2} | Access: {}",
                            m.status.as_str(),
                            m.importance,
                            m.value_score,
                            m.access_count
                        )),
                        Line::from(format!("Tags: {}", m.tags.join(", "))),
                        Line::from(format!(
                            "Embedding: {}",
                            if m.has_embedding {
                                m.embedding_model.as_deref().unwrap_or("yes")
                            } else {
                                "none (FTS5 only)"
                            }
                        )),
                        Line::from(""),
                        Line::from(m.content.clone()),
                    ]
                } else {
                    vec![Line::from("Select a memory item to inspect details.")]
                }
            }
        };
        let detail = Paragraph::new(detail_lines)
            .scroll((self.timeline.as_ref().map_or(0, |v| v.scroll), 0))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Memory Detail "),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(detail, cols[2]);
    }

    fn draw_kb_tab(&self, frame: &mut Frame<'_>, area: Rect) {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
            .split(area);

        let items: Vec<ListItem<'_>> = if self.kb_docs.is_empty() {
            vec![ListItem::new("(Shared KB is empty — press 'a' to add)")]
        } else {
            self.kb_docs
                .iter()
                .map(|d| {
                    ListItem::new(format!(
                        "{} ({} chunks) [{}]",
                        d.title, d.chunk_count, d.doc_id
                    ))
                })
                .collect()
        };
        let mut state = ListState::default();
        if !self.kb_docs.is_empty() {
            state.select(Some(self.kb_idx));
        }
        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Shared Knowledge Base (a Add | d Delete) "),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(list, cols[0], &mut state);

        let detail_lines = if let Some(d) = self.kb_docs.get(self.kb_idx) {
            vec![
                Line::from(Span::styled(
                    format!("{} [{}]", d.title, d.doc_id),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(format!(
                    "Created by: {} | Source: {} | Chunks: {} | Embedded: {}",
                    d.created_by,
                    d.source,
                    d.chunk_count,
                    if d.has_embeddings { "yes" } else { "no" }
                )),
                Line::from(format!("Tags: {}", d.tags.join(", "))),
                Line::from(""),
                Line::from(d.content.clone()),
            ]
        } else {
            vec![Line::from("Select a shared KB document to inspect.")]
        };
        let detail = Paragraph::new(detail_lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" KB Document Preview "),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(detail, cols[1]);
    }

    fn draw_search_tab(&self, frame: &mut Frame<'_>, area: Rect) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(8)])
            .split(area);

        let bar = Paragraph::new(format!(
            "Query: \"{}\"   |   Scope: {}   (Enter / '/' Edit Query | s Switch Scope)",
            self.search_query,
            self.search_scope.label()
        ))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Hybrid Search Playground (POST /api/v1/search) "),
        );
        frame.render_widget(bar, rows[0]);

        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
            .split(rows[1]);

        let items: Vec<ListItem<'_>> = if self.search_hits.is_empty() {
            vec![ListItem::new("(No search hits yet — press Enter to query)")]
        } else {
            self.search_hits
                .iter()
                .map(|h| {
                    let title = if h.title.is_empty() {
                        h.content.chars().take(36).collect::<String>()
                    } else {
                        h.title.clone()
                    };
                    ListItem::new(format!(
                        "[{}] {:.4}  {}",
                        h.scope.to_uppercase(),
                        h.score,
                        title
                    ))
                })
                .collect()
        };
        let mut state = ListState::default();
        if !self.search_hits.is_empty() {
            state.select(Some(self.search_idx));
        }
        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Ranked Hits "),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(list, cols[0], &mut state);

        let preview_lines = if let Some(h) = self.search_hits.get(self.search_idx) {
            vec![
                Line::from(Span::styled(
                    format!("[{}] {} (id: {})", h.scope.to_uppercase(), h.title, h.id),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(format!(
                    "Fused Score: {:.5} | FTS Rank: {:?} | Vector Sim: {:?}",
                    h.score,
                    h.fts_rank,
                    h.vector_score.map(|v| format!("{v:.4}"))
                )),
                Line::from(format!("Tags: {}", h.tags.join(", "))),
                Line::from(""),
                Line::from(h.content.clone()),
            ]
        } else {
            vec![Line::from("Select a hit to inspect full content.")]
        };
        let preview = Paragraph::new(preview_lines)
            .block(Block::default().borders(Borders::ALL).title(" Hit Detail "))
            .wrap(Wrap { trim: false });
        frame.render_widget(preview, cols[1]);
    }

    fn draw_system_tab(&self, frame: &mut Frame<'_>, area: Rect) {
        let mut lines = vec![
            Line::from(Span::styled(
                "Universal Memory Management API (/api/v1)",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(format!("Transport: {}", self.client.transport_label())),
        ];
        if let Some(h) = &self.health {
            lines.push(Line::from(format!(
                "Version: {} | API: {} | Mode: {}",
                h.version, h.api_version, h.mode
            )));
            lines.push(Line::from(format!("State Dir:       {}", h.state_dir)));
            lines.push(Line::from(format!(
                "Memory Data Dir: {}",
                h.memory_data_dir
            )));
            lines.push(Line::from(format!(
                "LLM: {} ({} / {}) | Embedding: {} ({})",
                if h.llm_enabled { "ENABLED" } else { "DISABLED" },
                h.llm_provider,
                h.llm_model,
                if h.embedding_enabled {
                    "ENABLED"
                } else {
                    "DISABLED"
                },
                h.embedding_model
            )));
        }
        if let Some(sch) = &self.scheduler {
            lines.push(Line::from(format!(
                "MemScheduler: {} (interval={}s, runs={}, last={})",
                if sch.enabled { "ENABLED" } else { "DISABLED" },
                sch.interval_secs,
                sch.runs_completed,
                sch.last_summary
            )));
        }
        lines.push(Line::from(""));
        if let Some(s) = &self.stats {
            lines.push(Line::from(Span::styled(
                "Storage Summary (Per-Agent Isolated Files + Shared KB):",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(format!("  Shared KB DB: {}", s.shared_kb_path)));
            lines.push(Line::from(format!(
                "  Agents: {} | L1: {} | L2: {} | L3: {} | Skills: {} | Tasks: {}",
                s.agents.len(),
                s.total_l1,
                s.total_l2,
                s.total_l3,
                s.total_skills,
                s.total_tasks
            )));
            lines.push(Line::from(format!(
                "  Shared KB Docs: {} | Chunks: {} | Embedded Memories: {} | Embedded KB Chunks: {}",
                s.kb_documents, s.kb_chunks, s.embedded_memories, s.embedded_kb_chunks
            )));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "REST Endpoints (Shared by TUI & Future GUI):",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from("  GET    /api/v1/health"));
        lines.push(Line::from(
            "  GET    /api/v1/config           | PUT  /api/v1/config",
        ));
        lines.push(Line::from("  POST   /api/v1/config/test"));
        lines.push(Line::from("  POST   /api/v1/config/models"));
        lines.push(Line::from(
            "  GET    /api/v1/stats            | GET  /api/v1/agents",
        ));
        lines.push(Line::from(
            "  GET    /api/v1/agents/{id}/memories  | POST /api/v1/agents/{id}/memories",
        ));
        lines.push(Line::from(
            "  GET/PATCH/DELETE /api/v1/agents/{id}/memories/{mem_id}",
        ));
        lines.push(Line::from("  POST   /api/v1/agents/{id}/consolidate"));
        lines.push(Line::from(
            "  GET/POST /api/v1/kb/documents   | GET/DELETE /api/v1/kb/documents/{doc_id}",
        ));
        lines.push(Line::from("  POST   /api/v1/search"));
        lines.push(Line::from(""));
        lines.push(Line::from(
            "Launch daemon with HTTP API for GUI: agent-channel serve --roster roster.json --admin-http 127.0.0.1:7788",
        ));
        lines.push(Line::from(
            "Or standalone Admin API:             agent-channel admin-serve --listen 127.0.0.1:7788",
        ));

        let panel = Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" System & Universal External API "),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(panel, area);
    }

    fn draw_modal(&self, frame: &mut Frame<'_>, modal: &InputModal) {
        let popup = if frame.area().width < 60 || frame.area().height < 18 {
            frame.area()
        } else {
            centered_rect(70, 40, frame.area())
        };
        frame.render_widget(Clear, popup);
        let (title, lines) = match modal {
            InputModal::EditConfigField {
                field,
                buffer,
                reveal_secret,
            } => {
                let shown = if field.is_secret() && !*reveal_secret {
                    "*".repeat(buffer.chars().count())
                } else {
                    buffer.clone()
                };
                let hint = if *field == ConfigField::LlmExtraBody {
                    "JSON object · {} clears · no credentials · Enter Confirm | Esc Cancel"
                } else if field.is_secret() {
                    "Enter Confirm | Esc Cancel | Ctrl+V Show/Hide Secret"
                } else if self.zh {
                    "回车确认 | Esc 取消"
                } else {
                    "Enter Confirm | Esc Cancel"
                };
                (
                    format!(" Edit {} ", field.label()),
                    vec![
                        Line::from(format!("> {shown}_")),
                        Line::from(""),
                        Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))),
                    ],
                )
            }
            InputModal::AddMemory {
                agent_id,
                tier,
                step,
                title,
                content,
                tags,
            } => {
                let prompt = match *step {
                    0 => "Step 1/3 — Title (optional, press Enter):",
                    1 => "Step 2/3 — Content (required, press Enter):",
                    _ => "Step 3/3 — Tags comma-separated (press Enter to save):",
                };
                (
                    format!(
                        " Add Memory for Agent {agent_id} [Tier: {}] (Tab to switch tier) ",
                        tier.as_str().to_uppercase()
                    ),
                    vec![
                        Line::from(Span::styled(prompt, Style::default().fg(Color::Yellow))),
                        Line::from(format!("Title:   {title}")),
                        Line::from(format!("Content: {content}")),
                        Line::from(format!("Tags:    {tags}")),
                        Line::from(""),
                        Line::from(Span::styled(
                            "Tab Cycle L1/L2/L3 | Enter Next/Save | Esc Cancel",
                            Style::default().fg(Color::DarkGray),
                        )),
                    ],
                )
            }
            InputModal::AddKb {
                step,
                title,
                content,
                tags,
            } => {
                let prompt = match *step {
                    0 => "Step 1/3 — Document Title (required, press Enter):",
                    1 => "Step 2/3 — Document Content (required, press Enter):",
                    _ => "Step 3/3 — Tags comma-separated (press Enter to save):",
                };
                (
                    " Add Shared Knowledge Base Document ".into(),
                    vec![
                        Line::from(Span::styled(prompt, Style::default().fg(Color::Yellow))),
                        Line::from(format!("Title:   {title}")),
                        Line::from(format!("Content: {content}")),
                        Line::from(format!("Tags:    {tags}")),
                        Line::from(""),
                        Line::from(Span::styled(
                            "Enter Next/Save | Esc Cancel",
                            Style::default().fg(Color::DarkGray),
                        )),
                    ],
                )
            }
            InputModal::SearchQuery { buffer } => (
                " Enter Hybrid Search Query ".into(),
                vec![
                    Line::from(format!("> {buffer}_")),
                    Line::from(""),
                    Line::from(Span::styled(
                        "Enter Run Search | Esc Cancel",
                        Style::default().fg(Color::DarkGray),
                    )),
                ],
            ),
        };
        let block = Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow))
                    .title(title),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(block, popup);
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

async fn resolve_client(opts: &TuiOptions) -> Result<AdminClient, String> {
    if let Some(endpoint) = &opts.endpoint {
        let token = opts.token.clone().or_else(|| {
            fs::read_to_string(opts.state_dir.join(ADMIN_TOKEN_FILE))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
        return AdminClient::connect_http(endpoint, token);
    }
    AdminClient::connect_auto(&opts.state_dir, opts.memory_dir.clone()).await
}

pub async fn run_tui(opts: TuiOptions) -> Result<(), Box<dyn std::error::Error>> {
    let client = resolve_client(&opts).await.map_err(io::Error::other)?;

    if opts.check_only {
        let health = client.health().await.map_err(io::Error::other)?;
        let config = client.get_config().await.map_err(io::Error::other)?;
        let stats = client.stats().await.map_err(io::Error::other)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "transport": client.transport_label(),
                "health": health,
                "config": config,
                "stats": stats,
            }))?
        );
        return Ok(());
    }

    run_connected_tui(client).await
}

pub async fn run_connected_tui(client: AdminClient) -> Result<(), Box<dyn std::error::Error>> {
    let zh = ["MPA_LANG", "LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.trim().is_empty())
        .is_some_and(|locale| {
            locale
                .trim()
                .split(['_', '-', '.', '@'])
                .next()
                .is_some_and(|language| language.eq_ignore_ascii_case("zh"))
        });
    run_connected_tui_in(client, zh).await
}

pub async fn run_connected_tui_in(
    client: AdminClient,
    zh: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::init(client).await.map_err(io::Error::other)?;
    let theme = crate::theme::Theme::load();
    app.zh = zh;

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, event::EnableBracketedPaste)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let run_result: Result<(), io::Error> = async {
        loop {
            app.probes.poll();
            terminal.draw(|frame| {
                app.draw(frame);
                theme.paint(frame.buffer_mut());
            })?;
            if app.should_quit {
                break;
            }
            // mpa uses a current-thread runtime. Never block its provider tasks.
            let input = tokio::task::spawn_blocking(|| {
                event::poll(Duration::from_millis(80))?
                    .then(event::read)
                    .transpose()
            })
            .await
            .map_err(io::Error::other)??;
            match input {
                Some(Event::Key(key)) => app.handle_key(key).await,
                Some(Event::Paste(contents)) => {
                    if let Some(picker) = &mut app.picker {
                        picker.paste(&contents);
                    } else if let Some(modal) = &mut app.modal {
                        let buffer = match modal {
                            InputModal::EditConfigField { buffer, .. }
                            | InputModal::SearchQuery { buffer } => buffer,
                            InputModal::AddMemory {
                                step,
                                title,
                                content,
                                tags,
                                ..
                            }
                            | InputModal::AddKb {
                                step,
                                title,
                                content,
                                tags,
                            } => match *step {
                                0 => title,
                                1 => content,
                                _ => tags,
                            },
                        };
                        buffer.extend(contents.chars().filter(|c| !c.is_control()));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    .await;

    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        event::DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = terminal.show_cursor();

    run_result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_revision_round_trips_only_with_a_supporting_daemon() {
        let mut config =
            serde_json::to_value(crate::memory::config::MemoryConfig::default().masked(None))
                .unwrap();
        config["embedding"]
            .as_object_mut()
            .unwrap()
            .remove("space_revision");
        let mut form = ConfigForm::from_masked(&serde_json::from_value(config).unwrap());
        form.set_value(ConfigField::EmbRevision, "1".into());
        assert!(form
            .to_update_request()
            .unwrap()
            .embedding
            .unwrap()
            .space_revision
            .is_none());
        let mut form =
            ConfigForm::from_masked(&crate::memory::config::MemoryConfig::default().masked(None));
        assert_eq!(
            form.to_update_request()
                .unwrap()
                .embedding
                .unwrap()
                .space_revision,
            Some(0)
        );
        form.set_value(ConfigField::EmbRevision, "-1".into());
        assert!(form.to_update_request().is_err());
        form.set_value(ConfigField::EmbRevision, "18".into());
        assert_eq!(
            form.to_update_request()
                .unwrap()
                .embedding
                .unwrap()
                .space_revision,
            Some(18)
        );
    }

    #[test]
    fn work_provider_form_does_not_move_unsaved_keys_to_a_new_url() {
        let config = crate::memory::config::MemoryConfig::default().masked(None);
        let mut form = ConfigForm::from_masked(&config);
        for (url, key) in [
            (ConfigField::LlmBaseUrl, ConfigField::LlmApiKey),
            (ConfigField::EmbBaseUrl, ConfigField::EmbApiKey),
            (ConfigField::RankBaseUrl, ConfigField::RankApiKey),
        ] {
            form.set_value(url, "http://127.0.0.1:1".into());
            form.set_value(key, "temporary".into());
            form.set_value(url, "http://127.0.0.1:2".into());
        }
        let update = form.to_update_request().unwrap();
        assert!(update.llm.unwrap().api_key.is_none());
        assert!(update.embedding.unwrap().api_key.is_none());
        assert!(update.rerank.unwrap().api_key.is_none());
    }
}
