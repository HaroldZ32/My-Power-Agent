//! A slot owns the outstanding requests for exactly one draft. Dropping its
//! JoinSets aborts requests and discards already completed but unread replies.
use super::model_picker::{MenuEvent, ModelMenu, OptionRow};
use super::*;
use crate::memory::config::ApiOperation;
use crate::memory::llm::{ModelCandidate, ModelDiscovery};
use crate::memory::service::ConfigTestResponse;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::task::JoinSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Llm,
    Embedding,
    Rerank,
}
use Target::*;

impl Target {
    const ALL: [Target; 3] = [Llm, Embedding, Rerank];
    fn key(self) -> &'static str {
        match self {
            Llm => "llm",
            Embedding => "embedding",
            Rerank => "rerank",
        }
    }
    fn model(self) -> ConfigField {
        match self {
            Llm => ConfigField::LlmModel,
            Embedding => ConfigField::EmbModel,
            Rerank => ConfigField::RankModel,
        }
    }
    fn enabled(self, f: &ConfigForm) -> bool {
        match self {
            Llm => f.llm_enabled,
            Embedding => f.emb_enabled,
            Rerank => f.rank_enabled,
        }
    }
}

impl ConfigField {
    pub(super) fn is_model(self) -> bool {
        self.target().is_some_and(|t| t.model() == self)
    }
    pub(super) fn target(self) -> Option<Target> {
        use ConfigField::*;
        Some(match self {
            LlmProtocol | LlmOutputPolicy | LlmSendTemperature | LlmProvider | LlmEnabled
            | LlmApiKey | LlmBaseUrl | LlmTemperature | LlmMaxTokens | LlmTimeoutMs | LlmModel
            | LlmExtraBody => Llm,
            EmbProvider | EmbEnabled | EmbApiKey | EmbBaseUrl | EmbDimensions | EmbTimeoutMs
            | EmbRevision | EmbModel | WorkEmbedding => Embedding,
            RankEnabled | RankBaseUrl | RankApiKey | RankModel | RankTimeoutMs => Rerank,
            _ => return None,
        })
    }
    fn endpoint(self) -> bool {
        use ConfigField::*;
        matches!(
            self,
            LlmBaseUrl
                | LlmProtocol
                | LlmProvider
                | LlmApiKey
                | EmbBaseUrl
                | EmbProvider
                | EmbApiKey
                | RankBaseUrl
                | RankApiKey
        )
    }
}

impl ConfigForm {
    pub(super) fn draft(&self, target: Target, list: bool) -> Result<ConfigUpdateRequest, String> {
        let mut draft = ConfigUpdateRequest::default();
        let key = |s: &String| (!s.trim().is_empty()).then(|| s.clone());
        let timeout = |s: &str| {
            s.trim()
                .parse::<u64>()
                .map_err(|_| "Enter a timeout in milliseconds.")
        };
        match target {
            Llm => {
                let mut update = LlmConfigUpdate {
                    base_url: Some(self.llm_base_url.clone()),
                    api_key: key(&self.llm_api_key_input),
                    clear_api_key: self.llm_clear_key,
                    timeout_ms: Some(timeout(&self.llm_timeout_ms)?),
                    ..Default::default()
                };
                if self.capabilities.iter().any(|c| c == "llm_protocols_v1") {
                    update.protocol = Some(self.llm_protocol);
                    if !list {
                        update.output_policy = Some(self.llm_output_policy);
                        update.send_temperature = Some(self.llm_send_temperature);
                    }
                }
                if !list {
                    if self.capabilities.iter().any(|c| c == "llm_budget_v1") {
                        update.limits = Some(self.llm_limits.clone());
                        update.budget = Some(self.llm_budget.clone());
                    }
                    let temp = self
                        .llm_temperature
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or("Invalid LLM temperature.")?;
                    update.temperature = Some(temp);
                    update.max_tokens = Some(
                        self.llm_max_tokens
                            .trim()
                            .parse()
                            .map_err(|_| "Invalid LLM max tokens.")?,
                    );
                    if !self.llm_extra_input.trim().is_empty() {
                        update.extra_body = Some(
                            serde_json::from_str(&self.llm_extra_input)
                                .map_err(|_| "LLM Extra JSON must be a JSON object.")?,
                        );
                    }
                    update.enabled = Some(self.llm_enabled);
                    update.provider = Some(self.llm_provider.clone());
                    update.model = Some(self.llm_model.clone());
                }
                draft.llm = Some(update);
            }
            Embedding => {
                let mut update = EmbeddingConfigUpdate {
                    base_url: Some(self.emb_base_url.clone()),
                    api_key: key(&self.emb_api_key_input),
                    clear_api_key: self.emb_clear_key,
                    timeout_ms: Some(timeout(&self.emb_timeout_ms)?),
                    ..Default::default()
                };
                if !list {
                    update.enabled = Some(self.emb_enabled);
                    update.provider = Some(self.emb_provider.clone());
                    update.model = Some(self.emb_model.clone());
                    update.dimensions = Some(if self.emb_dimensions.trim().is_empty() {
                        None
                    } else {
                        Some(
                            self.emb_dimensions
                                .trim()
                                .parse()
                                .map_err(|_| "Invalid vector dimensions.")?,
                        )
                    });
                    update.space_revision = self
                        .emb_revision
                        .as_ref()
                        .map(|v| v.trim().parse().map_err(|_| "Invalid embedding revision."))
                        .transpose()?;
                }
                draft.embedding = Some(update);
            }
            Rerank => {
                draft.rerank = Some(RerankConfigUpdate {
                    enabled: (!list).then_some(self.rank_enabled),
                    model: (!list).then(|| self.rank_model.clone()),
                    base_url: Some(self.rank_url.clone()),
                    api_key: key(&self.rank_key_input),
                    clear_api_key: self.rank_clear,
                    timeout_ms: Some(timeout(&self.rank_timeout)?),
                })
            }
        }
        Ok(draft)
    }

    fn ready_to_list(&self, target: Target) -> bool {
        let (base, input, stored, clear) = match target {
            Llm => (
                &self.llm_base_url,
                &self.llm_api_key_input,
                self.llm_api_key_set,
                self.llm_clear_key,
            ),
            Embedding => (
                &self.emb_base_url,
                &self.emb_api_key_input,
                self.emb_api_key_set,
                self.emb_clear_key,
            ),
            Rerank => (
                &self.rank_url,
                &self.rank_key_input,
                self.rank_key_set,
                self.rank_clear,
            ),
        };
        if base.is_empty() {
            return false;
        }
        let base = match target {
            Llm => self.llm_protocol.operation(),
            Embedding => ApiOperation::EMBED,
            Rerank => ApiOperation::RERANK,
        }
        .base(base);
        let needs_key = self
            .presets
            .iter()
            .any(|p| p.requires_api_key && p.base_url == base);
        !needs_key || !input.trim().is_empty() || (stored && !clear)
    }
}

#[derive(Default)]
struct Slot {
    test: JoinSet<Result<ConfigTestResponse, String>>,
    list: JoinSet<Result<ModelDiscovery, String>>,
    candidates: Vec<ModelCandidate>,
    listed: bool,
    list_error: bool,
    truncated: bool,
    recent: Vec<(String, String)>,
    note: String,
    feedback: String,
    passed: Option<bool>,
    tested: String,
}

impl Slot {
    fn changed(&mut self, endpoint: bool) {
        self.test = JoinSet::new();
        self.passed = None;
        self.tested.clear();
        self.feedback = "Changed. Retest.".into();
        if endpoint {
            self.list = JoinSet::new();
            self.candidates.clear();
            self.recent.clear();
            self.listed = false;
            self.list_error = false;
            self.truncated = false;
            self.note.clear();
        }
    }
    fn record(&mut self, row: ConnectivityTestResult, legacy: bool) {
        self.passed = Some(row.ok);
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.tested = format!(
            "{} ms {:02}:{:02}:{:02} UTC",
            row.latency_ms,
            t / 3600 % 24,
            t / 60 % 60,
            t % 60
        );
        if row.ok && !legacy && !row.model.is_empty() {
            self.recent.retain(|(id, _)| id != &row.model);
            self.recent
                .insert(0, (row.model.clone(), self.tested.clone()));
            self.recent.truncate(8);
        }
        // Older daemons include generated text or provider response bodies.
        self.feedback = if legacy {
            "Legacy service. Upgrade for safe diagnostics.".into()
        } else {
            row.diagnostic()
        };
    }
    fn poll(&mut self, target: Target) {
        if let Some(done) = self.list.try_join_next() {
            self.listed = true;
            self.list_error = true;
            self.truncated = false;
            self.candidates.clear();
            self.note = match done {
                Ok(Ok(out)) if out.target == target.key() && out.ok => {
                    self.list_error = false;
                    self.truncated = out.truncated;
                    self.candidates = out.models;
                    out.error.unwrap_or_else(|| {
                        format!(
                            "{} candidates{}. / Search",
                            self.candidates.len(),
                            if out.truncated { " (truncated)" } else { "" }
                        )
                    })
                }
                Ok(Ok(out)) if out.target == target.key() => out
                    .error
                    .unwrap_or_else(|| "List unavailable. Use e for a manual ID.".into()),
                _ => "List unavailable. Use e for a manual ID.".into(),
            };
        }
        if let Some(done) = self.test.try_join_next() {
            if let Some(row) = done
                .ok()
                .and_then(Result::ok)
                .and_then(|r| r.results.into_iter().find(|v| v.target == target.key()))
            {
                self.record(row, false);
            } else {
                self.feedback = "Request interrupted. Check the connection.".into();
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Probes {
    slots: [Slot; 3],
    quick: JoinSet<Result<ConfigTestResponse, String>>,
    quick_note: String,
    confirm_quick: bool,
    legacy: JoinSet<Result<ConfigTestResponse, String>>,
    pub(super) auto_off: bool,
}

impl Probes {
    pub(super) fn reset(&mut self) {
        *self = Self {
            auto_off: self.auto_off,
            ..Default::default()
        };
    }
    pub(super) fn poll(&mut self) {
        if let Some(done) = self.quick.try_join_next() {
            self.quick_note = done
                .ok()
                .and_then(Result::ok)
                .and_then(|v| v.results.into_iter().find(|r| r.target == "quick_llm"))
                .map(|r| {
                    format!(
                        "Quick {} · {}",
                        if r.ok { "PASS" } else { "FAIL" },
                        r.diagnostic()
                    )
                })
                .unwrap_or_else(|| "Quick test interrupted".into());
        }
        for target in Target::ALL {
            self.slots[target as usize].poll(target)
        }
        if let Some(Ok(Ok(report))) = self.legacy.try_join_next() {
            for row in report.results {
                if let Some(t) = Target::ALL.into_iter().find(|t| t.key() == row.target) {
                    self.slots[t as usize].record(row, true);
                }
            }
        }
    }
    fn cancel_target(&mut self, target: Target) {
        if target == Llm {
            self.cancel_quick();
        }
        let slot = &mut self.slots[target as usize];
        if !slot.list.is_empty() {
            slot.list = JoinSet::new();
            slot.note = "List cancelled.".into();
        }
        if !slot.test.is_empty() {
            slot.test = JoinSet::new();
            slot.feedback = "Test cancelled.".into();
        }
        self.legacy = JoinSet::new();
    }

    fn cancel_quick(&mut self) {
        self.confirm_quick = false;
        if !self.quick.is_empty() {
            self.quick = JoinSet::new();
            self.quick_note = "Quick test cancelled".into();
        }
    }
    fn cancel(&mut self) {
        for target in Target::ALL {
            self.cancel_target(target);
        }
    }
}

pub(super) struct Picker {
    target: Target,
    menu: ModelMenu,
}

impl Picker {
    pub(super) fn paste(&mut self, value: &str) {
        self.menu.paste(value);
    }
    fn rows(&self, app: &App) -> Vec<OptionRow> {
        let slot = &app.probes.slots[self.target as usize];
        let current = app.config_form.editable_value(self.target.model());
        slot.candidates
            .iter()
            .map(|item| {
                let compatible = (!item.capabilities.is_empty())
                    .then(|| item.capabilities.iter().any(|cap| cap == self.target.key()));
                OptionRow {
                    key: item.id.clone(),
                    label: item.id.clone(),
                    provider: item
                        .id
                        .split_once('/')
                        .map_or("", |(provider, _)| provider)
                        .into(),
                    current: item.id == current,
                    compatible,
                    detail: item.capabilities.join(", "),
                    recent: slot
                        .recent
                        .iter()
                        .find(|(model, _)| model == &item.id)
                        .map(|(_, time)| time.clone()),
                }
            })
            .collect()
    }

    pub(super) fn draw(&self, app: &App, frame: &mut Frame<'_>) {
        let slot = &app.probes.slots[self.target as usize];
        let status = if !slot.list.is_empty() {
            if app.zh {
                "正在加载候选…"
            } else {
                "Loading…"
            }
        } else if slot.list_error {
            &slot.note
        } else if !slot.listed && app.probes.auto_off {
            if app.zh {
                "自动发现已关闭"
            } else {
                "Auto discovery off"
            }
        } else if slot.truncated {
            if app.zh {
                "仅显示部分候选"
            } else {
                "Partial list"
            }
        } else if slot.candidates.is_empty() {
            if app.zh {
                "空列表，按 d 刷新或 e 手填"
            } else {
                "Empty list · d Refresh or e Edit"
            }
        } else if app.zh {
            "只更新草稿，按 s 保存"
        } else {
            "Draft only · s saves settings"
        };
        let f = &app.config_form;
        let source = match self.target {
            Llm => format!("LLM {} · {:?}", f.llm_provider, f.llm_protocol),
            Embedding => format!("Embedding {}", f.emb_provider),
            Rerank => "Rerank".into(),
        };
        self.menu
            .draw(frame, &self.rows(app), &source, status, app.zh);
    }
}

impl App {
    pub(super) fn supports(&self, cap: &str) -> bool {
        self.config_form.capabilities.iter().any(|c| c == cap)
    }

    pub(super) fn draft_changed(&mut self, field: ConfigField) {
        let Some(target) = field.target() else { return };
        let endpoint = field.endpoint();
        if target == Llm {
            self.probes.quick = JoinSet::new();
            self.probes.quick_note.clear();
            self.probes.confirm_quick = false;
        }
        self.probes.legacy = JoinSet::new();
        self.probes.slots[target as usize].changed(endpoint);
        if endpoint
            && !self.probes.auto_off
            && self.supports("model_discovery")
            && self.config_form.ready_to_list(target)
        {
            self.refresh_models(target, true);
        }
    }

    pub(super) fn open_picker(&mut self, target: Target) {
        if !self.supports("model_discovery") {
            self.manual_model(target);
            return;
        }
        self.picker = Some(Picker {
            target,
            menu: ModelMenu::default(),
        });
        let slot = &mut self.probes.slots[target as usize];
        if !slot.listed && !self.probes.auto_off {
            if self.config_form.ready_to_list(target) {
                self.refresh_models(target, true);
            } else {
                slot.list_error = true;
                slot.note = if self.zh {
                    "请先核对地址和密钥"
                } else {
                    "Check endpoint and API key"
                }
                .into();
            }
        }
    }

    fn manual_model(&mut self, target: Target) {
        let field = target.model();
        self.modal = Some(InputModal::EditConfigField {
            field,
            buffer: self.config_form.editable_value(field),
            reveal_secret: false,
        });
    }

    pub(super) fn model_line(
        &self,
        field: ConfigField,
        value: String,
        width: u16,
    ) -> ListItem<'static> {
        let target = field.target().unwrap();
        let slot = &self.probes.slots[target as usize];
        let badge = if !self.supports("model_discovery") {
            "e".into()
        } else if !slot.list.is_empty() {
            "…".into()
        } else if slot.list_error {
            if self.zh { "错误" } else { "error" }.into()
        } else if slot.listed {
            format!(
                "{}{}",
                slot.candidates.len(),
                if slot.truncated { "+" } else { "" }
            )
        } else if self.probes.auto_off {
            "d".into()
        } else {
            "↵".into()
        };
        let label = if width < 46 && self.zh {
            format!("{} 模型", target.key())
        } else {
            field.label().to_owned()
        };
        let label = if width >= 46 {
            format!("{label:<24}")
        } else {
            format!("{label} ")
        };
        ListItem::new(Line::from(vec![
            Span::styled(label, Style::default().fg(Color::Cyan)),
            Span::styled(
                format!("[{badge}] "),
                Style::default().fg(if slot.list_error {
                    Color::LightRed
                } else {
                    Color::Yellow
                }),
            ),
            Span::raw(value),
        ]))
    }

    fn refresh_models(&mut self, target: Target, auto: bool) {
        if !self.supports("model_discovery") {
            self.set_status(
                "Upgrade the service for discovery. You can still type a model ID.",
                true,
            );
            return;
        }
        let slot = &mut self.probes.slots[target as usize];
        if !slot.list.is_empty() {
            return;
        }
        let draft = match self.config_form.draft(target, true) {
            Ok(v) => v,
            Err(e) => {
                slot.note = e;
                slot.list_error = true;
                return;
            }
        };
        let client = self.client.clone();
        slot.list_error = false;
        slot.note = "Loading model list…".into();
        slot.list.spawn(async move {
            if auto {
                tokio::time::sleep(Duration::from_millis(450)).await;
            }
            client
                .discover_models(&ConfigTestRequest {
                    target: Some(target.key().into()),
                    draft: Some(draft),
                })
                .await
        });
    }

    fn probe_models(&mut self, only: Option<Target>) {
        if !self.supports("single_model_probe") {
            if only.is_some() {
                self.set_status("Upgrade for single tests. Use t for enabled models.", true);
                return;
            }
            if !self.probes.legacy.is_empty() {
                return;
            }
            let draft = match self.config_form.to_update_request() {
                Ok(v) => v,
                Err(msg) => {
                    self.set_status(msg, true);
                    return;
                }
            };
            self.probes.reset();
            let client = self.client.clone();
            self.probes.legacy.spawn(async move {
                client
                    .test_config(&ConfigTestRequest {
                        target: Some("enabled".into()),
                        draft: Some(draft),
                    })
                    .await
            });
            self.set_status(
                "Testing enabled models on an older service. Charges may apply.",
                false,
            );
            return;
        }
        let mut selected = false;
        for target in Target::ALL {
            if !only.map_or_else(|| target.enabled(&self.config_form), |t| t == target) {
                continue;
            }
            selected = true;
            let slot = &mut self.probes.slots[target as usize];
            if !slot.test.is_empty() {
                continue;
            }
            slot.changed(false);
            let draft = match self.config_form.draft(target, false) {
                Ok(v) => v,
                Err(msg) => {
                    slot.feedback = msg;
                    continue;
                }
            };
            let client = self.client.clone();
            slot.feedback = "Testing…".into();
            slot.test.spawn(async move {
                client
                    .test_config(&ConfigTestRequest {
                        target: Some(target.key().into()),
                        draft: Some(draft),
                    })
                    .await
            });
        }
        if selected {
            self.set_status(
                "Synthetic test only. Charges may apply. Esc cancels pending requests.",
                false,
            )
        } else {
            self.set_status(
                "No models enabled. Use T on one model to test its draft.",
                true,
            )
        }
    }

    fn quick_llm(&mut self) {
        if !self.probes.quick.is_empty() {
            return;
        }
        if !self.probes.confirm_quick {
            self.probes.confirm_quick = true;
            self.set_status(
                "Q again sends a fixed sample (64 output tokens). Charges may apply. Esc cancels.",
                false,
            );
            return;
        }
        self.probes.confirm_quick = false;
        let draft = match self.config_form.draft(Llm, false) {
            Ok(draft) => draft,
            Err(msg) => {
                self.set_status(msg, true);
                return;
            }
        };
        let client = self.client.clone();
        self.probes.quick_note = "Quick test running…".into();
        self.probes.quick.spawn(async move {
            client
                .test_config(&ConfigTestRequest {
                    target: Some("quick_llm".into()),
                    draft: Some(draft),
                })
                .await
        });
        self.set_status("Quick sample only. T tests the configured budget.", false);
    }
    pub(super) fn probe_key(&mut self, key: KeyCode, field: ConfigField) {
        match key {
            KeyCode::Esc => {
                self.probes.cancel();
                self.set_status(
                    "Cancelled pending requests. Sent tests may still incur charges.",
                    false,
                )
            }
            KeyCode::Char('a') => {
                self.probes.auto_off = !self.probes.auto_off;
                if self.probes.auto_off {
                    for slot in &mut self.probes.slots {
                        if !slot.list.is_empty() {
                            slot.list = JoinSet::new();
                            slot.note.clear()
                        }
                    }
                }
            }
            KeyCode::Char('Q') if field.target() == Some(Llm) && self.supports("llm_budget_v1") => {
                self.quick_llm()
            }
            KeyCode::Char('t') => self.probe_models(None),
            _ => {
                let Some(target) = field.target() else {
                    self.set_status("Select an LLM, Embedding or Rerank field.", true);
                    return;
                };
                match key {
                    KeyCode::Char('T') => self.probe_models(Some(target)),
                    KeyCode::Char('d') => self.refresh_models(target, false),
                    KeyCode::Char('/') => self.open_picker(target),
                    _ => {}
                }
            }
        }
    }

    pub(super) fn picker_key(&mut self, key: KeyEvent) {
        let Some(mut picker) = self.picker.take() else {
            return;
        };
        let target = picker.target;
        let rows = picker.rows(self);
        let loading = !self.probes.slots[target as usize].list.is_empty();
        if loading && key.modifiers.is_empty() && matches!(key.code, KeyCode::Char('d' | 'e')) {
            if let KeyCode::Char(c) = key.code {
                picker.menu.paste(&c.to_string());
            }
            self.picker = Some(picker);
            return;
        }
        match picker.menu.key(key, &rows) {
            MenuEvent::Cancel => {
                self.probes.cancel_target(target);
                return;
            }
            MenuEvent::Manual => {
                self.probes.cancel_target(target);
                self.manual_model(target);
                return;
            }
            MenuEvent::Refresh => self.refresh_models(target, false),
            MenuEvent::Pick(index) if !loading => {
                let field = target.model();
                let row = &self.probes.slots[target as usize].candidates[index];
                let limits = row.limits.clone();
                self.config_form.set_value(field, row.id.clone());
                self.draft_changed(field);
                if target == Llm && self.supports("llm_budget_v1") {
                    self.config_form.llm_limits = limits;
                    self.set_status(self.config_form.budget_label(), false);
                } else {
                    self.set_status(
                        if self.zh {
                            "已写入草稿，T 测试当前模型，s 保存。"
                        } else {
                            "Draft changed. T tests this model. Press s to save."
                        },
                        false,
                    );
                }
                return;
            }
            _ => {}
        }
        self.picker = Some(picker);
    }

    pub(super) fn draw_probes(&self, frame: &mut Frame<'_>, area: Rect) {
        let active = ConfigField::ALL[self.config_idx].target();
        let mut lines = vec![];
        for target in Target::ALL {
            let slot = &self.probes.slots[target as usize];
            let (badge, color) = match slot.passed {
                Some(true) => ("PASS", Color::Green),
                Some(false) => ("FAIL", Color::LightRed),
                None if !slot.test.is_empty() || !self.probes.legacy.is_empty() => {
                    ("Testing…", Color::Yellow)
                }
                None => ("Untested", Color::DarkGray),
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!(
                        "{}{:10} ",
                        if active == Some(target) { "›" } else { " " },
                        target.key()
                    ),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(badge, Style::default().fg(color)),
                Span::raw(format!("  {}", slot.tested)),
            ]));
        }
        if self.supports("llm_budget_v1") && active == Some(Llm) {
            lines.push(Line::from(
                "Q Quick · T Configured · t Enabled · charges may apply",
            ));
            if !self.probes.quick_note.is_empty() {
                lines.push(Line::from(self.probes.quick_note.clone()));
            }
        } else {
            lines.push(Line::from("T Test current · t Enabled · may incur charges"));
        }
        lines.push(Line::from(format!(
            "d Refresh · / Search · a Auto {} · Esc Cancel",
            if self.probes.auto_off || !self.supports("model_discovery") {
                "off"
            } else {
                "on"
            }
        )));
        if let Some(t) = active {
            let slot = &self.probes.slots[t as usize];
            if !slot.feedback.is_empty() {
                lines.push(Line::from(slot.feedback.clone()))
            }
            if !slot.note.is_empty() {
                lines.push(Line::from(slot.note.clone()))
            }
            lines.push(Line::from(format!(
                "{} · {}",
                self.config_form.display_value(t.model()),
                if t.enabled(&self.config_form) {
                    "Enabled"
                } else {
                    "Disabled"
                }
            )));
        }
        if !self.supports("model_discovery") {
            if let Some(health) = &self.health {
                lines.insert(
                    0,
                    Line::styled(
                        format!(
                            "Daemon {} lacks discovery. Upgrade and restart the service.",
                            health.version
                        ),
                        Style::default().fg(Color::Yellow),
                    ),
                );
            }
        }
        lines.extend([Line::from(""),Line::from("Enter picks models. e edits. p cycles presets. x clears a key. s saves all settings."),
            Line::from("Discovery lists candidates. Tests send samples only. Work models can receive order text and private results.")]);
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered().title(" Draft checks "))
                .wrap(Wrap { trim: true }),
            area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::config::MemoryConfig;
    use axum::{
        routing::{get, post},
        Json, Router,
    };
    use ratatui::backend::TestBackend;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[test]
    fn extra_options_belong_only_to_the_selected_chat_model() {
        let mut cfg = MemoryConfig::default();
        cfg.llm.extra_body.insert("variant".into(), json!("hidden"));
        let mut f = ConfigForm::from_masked(&cfg.masked(None));
        let field = ConfigField::LlmExtraBody;
        assert!(f.display_value(field).contains("stored"));
        assert!(f
            .draft(Llm, false)
            .unwrap()
            .llm
            .unwrap()
            .extra_body
            .is_none());
        f.set_value(field, "not-json".into());
        assert!(f.draft(Llm, false).is_err());
        assert!(f
            .draft(Llm, true)
            .unwrap()
            .llm
            .unwrap()
            .extra_body
            .is_none());
        f.set_value(field, r#"{"reasoning_effort":"low"}"#.into());
        assert_eq!(
            f.draft(Llm, false)
                .unwrap()
                .llm
                .unwrap()
                .extra_body
                .unwrap()["reasoning_effort"],
            "low"
        );
        f.set_value(ConfigField::LlmModel, "another".into());
        assert!(f
            .draft(Llm, false)
            .unwrap()
            .llm
            .unwrap()
            .extra_body
            .unwrap()
            .is_empty());
        f.set_value(field, r#"{"flag":true}"#.into());
        f.set_value(ConfigField::LlmBaseUrl, "https://other.example/v1".into());
        assert!(f
            .draft(Llm, false)
            .unwrap()
            .llm
            .unwrap()
            .extra_body
            .unwrap()
            .is_empty());
    }

    #[test]
    fn only_the_selected_draft_is_parsed_and_sent() {
        let mut f = ConfigForm::from_masked(&MemoryConfig::default().masked(None));
        f.llm_max_tokens.clear();
        f.emb_dimensions = "not finished".into();
        f.recall_timeout.clear();
        f.llm_api_key_input = "unrelated".into();
        f.rank_key_input = "temporary".into();
        assert!(f.to_update_request().is_err());
        let rank = f.draft(Rerank, false).unwrap();
        assert!(rank.llm.is_none() && rank.embedding.is_none() && rank.consolidation.is_none());
        assert_eq!(rank.rerank.unwrap().api_key.as_deref(), Some("temporary"));
        assert!(f
            .draft(Embedding, true)
            .unwrap()
            .embedding
            .unwrap()
            .dimensions
            .is_none());
        assert!(f.draft(Embedding, false).is_err());
        assert!(f.draft(Llm, false).is_err());
        f.emb_dimensions.clear();
        assert_eq!(
            f.draft(Embedding, false)
                .unwrap()
                .embedding
                .unwrap()
                .dimensions,
            Some(None)
        );
        f.rank_key_input.clear();
        f.rank_clear = true;
        let rank = f.draft(Rerank, false).unwrap().rerank.unwrap();
        assert!(rank.clear_api_key && rank.api_key.is_none());
    }

    async fn wait(app: &mut App, until: impl Fn(&Probes) -> bool) {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                app.probes.poll();
                if until(&app.probes) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
            .await;
    }

    #[tokio::test]
    async fn enter_on_each_blank_model_opens_an_isolated_picker_then_saves_only_explicit_choices() {
        let temp = tempfile::tempdir().unwrap();
        let client =
            AdminClient::connect_auto(&temp.path().join("state"), Some(temp.path().join("memory")))
                .await
                .unwrap();
        let mut app = App::init(client.clone()).await.unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let lists = calls.clone();
        let api=Router::new().route("/models",get(move||async move{
            lists.fetch_add(1,Ordering::SeqCst);
            Json(json!({"data":[{"id":"first","capabilities":["llm"]},{"id":"second","max_output_tokens":8192},{"id":"second"}]}))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        let before = client.get_config().await.unwrap();
        for (i, (target, base)) in [
            (Llm, ConfigField::LlmBaseUrl),
            (Embedding, ConfigField::EmbBaseUrl),
            (Rerank, ConfigField::RankBaseUrl),
        ]
        .into_iter()
        .enumerate()
        {
            let field = target.model();
            app.config_idx = ConfigField::ALL.iter().position(|f| *f == field).unwrap();
            app.config_form.set_value(base, url.clone());
            app.config_form.set_value(field, String::new());
            let enabled = target.enabled(&app.config_form);
            press(&mut app, KeyCode::Enter).await;
            assert!(
                app.picker.is_some() && app.modal.is_none(),
                "{}",
                target.key()
            );
            wait(&mut app, |p| p.slots[target as usize].list.is_empty()).await;
            assert_eq!(calls.load(Ordering::SeqCst), i + 1);
            assert_eq!(app.probes.slots[target as usize].candidates.len(), 2);
            assert_eq!(app.config_form.editable_value(field), "");
            press(&mut app, KeyCode::Esc).await;
            assert!(app.picker.is_none());
            assert_eq!(app.config_form.editable_value(field), "");
            press(&mut app, KeyCode::Enter).await;
            for c in "SeC".chars() {
                press(&mut app, KeyCode::Char(c)).await;
            }
            press(&mut app, KeyCode::Enter).await;
            assert_eq!(app.config_form.editable_value(field), "second");
            assert_eq!(app.config_form.llm_limits.max_output_tokens, Some(8192));
            assert_eq!(target.enabled(&app.config_form), enabled);
            press(&mut app, KeyCode::Char('e')).await;
            assert!(app.modal.is_some() && app.picker.is_none());
            press(&mut app, KeyCode::Esc).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            client.get_config().await.unwrap().llm.model,
            before.llm.model
        );
        press(&mut app, KeyCode::Char('s')).await;
        assert!(!app.status_is_error, "{}", app.status_line);
        app.refresh_all().await;
        for t in Target::ALL {
            assert_eq!(app.config_form.editable_value(t.model()), "second");
        }
        server.abort();
    }

    #[tokio::test]
    async fn disabled_auto_discovery_and_cancel_leave_no_stale_result() {
        let temp = tempfile::tempdir().unwrap();
        let client =
            AdminClient::connect_auto(&temp.path().join("state"), Some(temp.path().join("memory")))
                .await
                .unwrap();
        let mut app = App::init(client).await.unwrap();
        app.config_idx = ConfigField::ALL
            .iter()
            .position(|f| *f == Llm.model())
            .unwrap();
        app.probes.auto_off = true;
        let before = app.config_form.llm_model.clone();
        for zh in [true, false] {
            app.zh = zh;
            let mut t = Terminal::new(TestBackend::new(32, 12)).unwrap();
            let mut screen = |app: &App| {
                t.draw(|f| app.draw(f))
                    .unwrap()
                    .buffer
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
                    .replace(' ', "")
            };
            let original = screen(&app);
            assert!(
                original.contains(if zh { "手填" } else { "eEdit" }),
                "{original}"
            );
            press(&mut app, KeyCode::Enter).await;
            assert!(app.probes.slots[0].list.is_empty());
            let opened = screen(&app);
            assert!(
                opened.contains(if zh {
                    "自动发现已关闭"
                } else {
                    "Autodiscoveryoff"
                }),
                "{opened}"
            );
            assert!(opened.contains("Esc"));
            // A completed worker that hasn't been polled must also be discarded.
            let slot = &mut app.probes.slots[0];
            slot.list.spawn(async { Err("stale".into()) });
            slot.test.spawn(async { Err("stale".into()) });
            app.probes.quick.spawn(async { Err("stale".into()) });
            tokio::task::yield_now().await;
            press(&mut app, KeyCode::Esc).await;
            app.probes.poll();
            let slot = &app.probes.slots[0];
            assert!(!slot.listed && slot.list.is_empty() && slot.test.is_empty());
            assert_eq!(app.config_form.llm_model, before);
            assert!(app.probes.quick.is_empty());
        }
        app.config_form.capabilities.clear();
        press(&mut app, KeyCode::Enter).await;
        assert!(app.modal.is_some() && app.picker.is_none());
    }

    #[tokio::test]
    async fn standalone_picker_cancels_stale_requests_and_retains_other_results() {
        let temp = tempfile::tempdir().unwrap();
        let client =
            AdminClient::connect_auto(&temp.path().join("state"), Some(temp.path().join("memory")))
                .await
                .unwrap();
        let mut app = App::init(client).await.unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let n = count.clone();
        let api=Router::new()
            .route("/models",get(move||async move{
                n.fetch_add(1,Ordering::SeqCst);
                Json(json!({"data":[{"id":"one"},{"id":"two"}]}))
            }))
            .route("/chat/completions",post(||async{Json(json!({"choices":[{"message":{"content":"private-text"}}]}))}))
            .route("/rerank",post(||async{
                tokio::time::sleep(Duration::from_millis(450)).await;
                Json(json!({"results":[{"index":0,"relevance_score":1},{"index":1,"relevance_score":0}]}))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        app.config_form
            .set_value(ConfigField::RankBaseUrl, url.clone());
        app.draft_changed(ConfigField::RankBaseUrl);
        app.config_form
            .set_value(ConfigField::RankApiKey, "draft-key".into());
        app.draft_changed(ConfigField::RankApiKey);
        app.refresh_models(Rerank, false);
        wait(&mut app, |s| !s.slots[2].candidates.is_empty()).await;
        assert_eq!(count.load(Ordering::SeqCst), 1);
        app.probe_key(KeyCode::Char('/'), ConfigField::RankModel);
        press(&mut app, KeyCode::Char('W')).await;
        press(&mut app, KeyCode::Enter).await;
        assert_eq!(app.config_form.rank_model, "two");
        assert_eq!(app.probes.slots[2].passed, None);
        app.probe_key(KeyCode::Char('a'), ConfigField::RankModel);
        app.config_form
            .set_value(ConfigField::LlmBaseUrl, url.clone());
        app.draft_changed(ConfigField::LlmBaseUrl);
        app.config_form.llm_enabled = true;
        app.config_form.rank_enabled = true;
        app.probe_models(None);
        wait(&mut app, |s| s.slots[0].passed == Some(true)).await;
        assert_eq!(app.probes.slots[2].passed, None);
        app.config_form
            .set_value(ConfigField::RankApiKey, "new-key".into());
        app.draft_changed(ConfigField::RankApiKey);
        assert!(app.probes.slots[2].candidates.is_empty());
        tokio::time::sleep(Duration::from_millis(500)).await;
        app.probes.poll();
        assert_eq!(app.probes.slots[2].passed, None);
        assert_eq!(app.probes.slots[0].passed, Some(true));
        assert_eq!(count.load(Ordering::SeqCst), 1);
        app.probe_models(Some(Rerank));
        app.probes.cancel();
        assert!(app.probes.slots[2].test.is_empty());
        assert!(app.probes.slots[2].feedback.contains("cancelled"));
        for width in [60, 120] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let output = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(
                output.contains("PASS")
                    && output.contains("rerank")
                    && output.contains("embedding")
            );
            assert!(!output.contains("new-key") && !output.contains("private-text"));
        }
        app.refresh_all().await;
        assert!(app.probes.slots.iter().all(|s| s.passed.is_none()));
        assert!(app.probes.auto_off);
        app.config_form.capabilities.clear();
        app.probe_models(Some(Llm));
        assert!(app.probes.slots[0].test.is_empty() && app.status_is_error);
        app.refresh_models(Rerank, false);
        assert!(app.probes.slots[2].list.is_empty());
        task.abort();
    }
}
