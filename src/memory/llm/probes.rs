//! Bounded provider I/O shared by normal requests and synthetic probes.
//! Only locally generated diagnostics may cross the admin boundary.
use super::*;
use crate::memory::config::LlmProtocol;
use serde::de::DeserializeOwned;
use std::{collections::HashSet, time::Instant};

pub const PROBE_TIMEOUT_MS: u64 = 30_000;
pub(super) const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const MODEL_LIST_LIMIT: usize = 1024 * 1024;
const MODEL_COUNT: usize = 512;
const MODEL_BYTES: usize = 256;

pub(super) type ProviderResult<T> = Result<T, ProviderFailure>;
pub(super) struct ProviderFailure {
    pub(super) code: &'static str,
    evidence: Value,
    detail: String,
}
impl ProviderFailure {
    pub(super) fn with_evidence(mut self, evidence: Value) -> Self {
        self.evidence = evidence;
        self
    }
    pub(super) fn new(code: &'static str, message: &str) -> Self {
        Self {
            code,
            evidence: Value::Null,
            detail: message.into(),
        }
    }
    pub(super) fn invalid(detail: String) -> Self {
        Self {
            evidence: Value::Null,
            code: "invalid_response",
            detail,
        }
    }
    fn network(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            Self::new(
                "timeout",
                "Timed out. Check the service or timeout before retrying.",
            )
        } else {
            Self::new("network", "Connection failed. Check the URL and network.")
        }
    }
    fn http(status: u16) -> Self {
        let (code, detail) = match status {
            300..=399 => (
                "redirect",
                "Redirect refused. Configure the final service URL.",
            ),
            401 => ("authentication", "Check the API key for this service."),
            403 => (
                "permission",
                "Check the key's access to this operation and model.",
            ),
            404 | 405 => ("unavailable", "Check the API base path and model ID."),
            400 | 422 => (
                "request",
                "Check the model ID, parameters and API compatibility.",
            ),
            429 => ("rate_limit", "Rate limited. Wait before retrying."),
            500..=599 => (
                "service",
                "Service error. Retry when the service is available.",
            ),
            _ => ("http", "Check the service configuration."),
        };
        Self {
            code,
            evidence: Value::Null,
            detail: format!("HTTP {status}. {detail}"),
        }
    }
}

impl From<ProviderFailure> for MemoryError {
    fn from(value: ProviderFailure) -> Self {
        Self::External(format!("[{}] {}", value.code, value.detail))
    }
}

pub(super) async fn read_json<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
    limit: usize,
) -> ProviderResult<T> {
    let mut response = request.send().await.map_err(ProviderFailure::network)?;
    let status = response.status();
    let oversized = || ProviderFailure::new("too_large", "Response exceeded the size limit.");
    let model_error = matches!(status.as_u16(), 400 | 404 | 422);
    if !status.is_success() && !model_error {
        return Err(ProviderFailure::http(status.as_u16()));
    }
    // Some providers report missing models with HTTP 404, others with 400.
    // Inspect only a short machine-readable code, never the provider's message.
    let limit = if model_error {
        limit.min(16 * 1024)
    } else {
        limit
    };
    let too_big = || {
        if model_error {
            ProviderFailure::http(status.as_u16())
        } else {
            oversized()
        }
    };
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(ProviderFailure::network)? {
        if chunk.len() > limit - bytes.len() {
            return Err(too_big());
        }
        bytes.extend_from_slice(&chunk);
    }
    if model_error {
        if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
            let error = &v["error"];
            let failure = match error["code"].as_str() {
                Some("model_not_found" | "invalid_model" | "unknown_model") => {
                    ProviderFailure::new(
                        "model",
                        "Model unavailable. Check the ID and model access.",
                    )
                }
                Some("context_length_exceeded" | "input_too_long" | "prompt_too_long") => {
                    ProviderFailure::new(
                        "input_limit",
                        "Context exceeded. Reduce the input or shared output reservation.",
                    )
                }
                Some("max_tokens_exceeded" | "max_output_tokens_exceeded" | "output_too_long") => {
                    ProviderFailure::new("output_limit", "Reduce the output budget.")
                }
                Some("unsupported_parameter" | "invalid_parameter") => ProviderFailure::new(
                    "parameter",
                    "Check the protocol, output field and extra parameters.",
                ),
                _ => ProviderFailure::http(status.as_u16()),
            };
            return Err(failure);
        }
        return Err(ProviderFailure::http(status.as_u16()));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        ProviderFailure::invalid(
            "Unexpected response format. Check the service type and API path.".into(),
        )
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCandidate {
    pub id: String,
    pub capabilities: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "crate::memory::config::TokenLimits::unknown"
    )]
    pub limits: crate::memory::config::TokenLimits,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDiscovery {
    pub target: String,
    pub ok: bool,
    pub models: Vec<ModelCandidate>,
    pub truncated: bool,
    pub code: Option<String>,
    pub error: Option<String>,
}

impl ModelDiscovery {
    pub(crate) fn failed(target: &str, code: &str, detail: String) -> Self {
        Self {
            target: target.into(),
            ok: false,
            models: vec![],
            truncated: false,
            code: Some(code.into()),
            error: Some(detail),
        }
    }
}

fn candidates(body: Value, key: &str) -> ProviderResult<(Vec<ModelCandidate>, bool)> {
    let rows = body["data"]
        .as_array()
        .ok_or_else(|| ProviderFailure::invalid("Expected a data array of model IDs.".into()))?;
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for row in rows.iter().take(MODEL_COUNT) {
        let Some(raw) = row["id"].as_str() else {
            continue;
        };
        let id = raw.trim();
        if id.is_empty()
            || id.len() > MODEL_BYTES
            || raw.chars().any(char::is_control)
            || (!key.is_empty() && id.contains(key))
            || !seen.insert(id)
        {
            continue;
        }
        let capabilities = ["llm", "embedding", "rerank"]
            .into_iter()
            .filter(|&cap| {
                row["capabilities"]
                    .as_array()
                    .is_some_and(|v| v.iter().any(|name| name == cap))
                    || row["capabilities"][cap] == true
            })
            .map(String::from)
            .collect();
        models.push(ModelCandidate {
            id: id.into(),
            capabilities,
            limits: crate::memory::config::TokenLimits::from_model(row),
        });
    }
    Ok((models, rows.len() > MODEL_COUNT))
}

impl ConnectivityTestResult {
    /// Only call for peers that advertise redacted single-model diagnostics.
    pub fn diagnostic(&self) -> String {
        let mut text = self.error.as_ref().unwrap_or(&self.detail).clone();
        if let Some(limit) = self.evidence["max_tokens"].as_u64() {
            text.push_str(&format!(" max_tokens={limit}"));
            for field in ["completion_tokens", "reasoning_tokens"] {
                if let Some(n) = self.evidence["usage"][field].as_u64() {
                    text.push_str(&format!(" {field}={n}"));
                }
            }
        }
        text
    }

    pub(crate) fn invalid(target: &str, detail: String) -> Self {
        Self::finish(
            target,
            "",
            "",
            Instant::now(),
            Err(ProviderFailure {
                code: if detail.starts_with("output_limit:") {
                    "output_limit"
                } else if detail.starts_with("input_too_long:") {
                    "input_too_long"
                } else {
                    "configuration"
                },
                evidence: Value::Null,
                detail,
            }),
        )
    }
    fn finish(
        target: &str,
        model: &str,
        endpoint: &str,
        started: Instant,
        result: ProviderResult<(String, Value)>,
    ) -> Self {
        let (detail, evidence, error, code) = match result {
            Ok((detail, evidence)) => (detail, evidence, None, None),
            Err(e) => (
                String::new(),
                e.evidence,
                Some(e.detail),
                Some(e.code.into()),
            ),
        };
        Self {
            target: target.into(),
            ok: error.is_none(),
            latency_ms: started.elapsed().as_millis() as u64,
            model: model.into(),
            endpoint: endpoint.into(),
            detail,
            error,
            code,
            evidence,
        }
    }
}

impl LlmClient {
    pub(crate) async fn discover(
        &self,
        target: &str,
        base: &str,
        key: &str,
        timeout_ms: u64,
        protocol: LlmProtocol,
    ) -> ModelDiscovery {
        let budget = Duration::from_millis(timeout_ms.min(PROBE_TIMEOUT_MS));
        let result = tokio::time::timeout(budget, async {
            let mut all = Vec::new();
            let mut seen = HashSet::new();
            let mut cursors = HashSet::new();
            let mut after = None;
            for _ in 0..4 {
                let mut request = self
                    .http
                    .get(format!("{}/models", base.trim_end_matches('/')));
                if let Some(cursor) = after.take() {
                    let field = if protocol == LlmProtocol::AnthropicMessages {
                        "after_id"
                    } else {
                        "after"
                    };
                    request = request.query(&[(field, cursor)]);
                }
                let body: Value =
                    read_json(protocol.authenticate(request, key), MODEL_LIST_LIMIT).await?;
                let more = body["has_more"] == true;
                let cursor = body["last_id"]
                    .as_str()
                    .filter(|id| {
                        !id.is_empty()
                            && id.len() <= MODEL_BYTES
                            && !id.chars().any(char::is_control)
                            && (key.is_empty() || !id.contains(key))
                    })
                    .map(str::to_string);
                let (models, truncated) = candidates(body, key.trim())?;
                for model in models {
                    if seen.insert(model.id.clone()) {
                        if all.len() >= MODEL_COUNT {
                            return Ok((all, true));
                        }
                        all.push(model);
                    }
                }
                if truncated || !more {
                    return Ok((all, truncated));
                }
                after = cursor.filter(|c| cursors.insert(c.clone()));
                if after.is_none() || all.len() == MODEL_COUNT {
                    break;
                }
            }
            Ok((all, true))
        })
        .await
        .unwrap_or_else(|_| {
            Err(ProviderFailure::new(
                "timeout",
                "Model list timed out. Refresh or enter a model manually.",
            ))
        });
        match result {
            Ok((models, truncated)) => {
                let empty = models.is_empty();
                ModelDiscovery {
                    target: target.into(),
                    ok: !empty,
                    models,
                    truncated,
                    code: empty.then(|| "empty".into()),
                    error: empty.then(|| "No candidates. Enter a model ID manually.".into()),
                }
            }
            Err(e) if e.code == "unavailable" => ModelDiscovery::failed(
                target,
                e.code,
                "No model list. Enter a model ID manually.".into(),
            ),
            Err(e) => ModelDiscovery::failed(target, e.code, e.detail),
        }
    }

    pub async fn test_llm(&self, cfg: &LlmConfig) -> ConnectivityTestResult {
        self.llm_sample(cfg, false).await
    }
    pub(crate) async fn llm_sample(&self, cfg: &LlmConfig, quick: bool) -> ConnectivityTestResult {
        let started = Instant::now();
        let mut probe = cfg.clone();
        probe.timeout_ms = probe.timeout_ms.min(PROBE_TIMEOUT_MS);
        if quick {
            probe.max_tokens = 64;
            probe.budget.automatic = false;
        }
        let result = self
            .generate(
                &probe,
                "You are a connectivity probe. Reply with exactly: OK",
                "Ping",
                None,
            )
            .await
            .map(|response| ("Received non-empty chat text.".into(), response.evidence));
        let mut row = ConnectivityTestResult::finish(
            if quick { "quick_llm" } else { "llm" },
            &cfg.model,
            &cfg.endpoint(),
            started,
            result,
        );
        if row.evidence.is_null() {
            row.evidence = json!({"max_tokens":probe.max_tokens,"protocol":cfg.protocol});
        }
        row.evidence["sample"] = json!(if quick { "quick" } else { "configured" });
        row
    }
    pub async fn test_embedding(&self, cfg: &EmbeddingConfig) -> ConnectivityTestResult {
        let started = Instant::now();
        let mut probe = cfg.clone();
        probe.timeout_ms = probe.timeout_ms.min(PROBE_TIMEOUT_MS);
        let result = self
            .vector_response(&probe, &["MemOS connectivity test".into()])
            .await
            .map(|vectors| {
                let dim = vectors[0].len();
                (
                    format!("Vector dimensions: {dim}"),
                    json!({"dimensions":dim,"vectors":1}),
                )
            });
        ConnectivityTestResult::finish("embedding", &cfg.model, &cfg.endpoint(), started, result)
    }
    pub async fn test_rerank(&self, cfg: &RerankConfig) -> ConnectivityTestResult {
        let started = Instant::now();
        let mut probe = cfg.clone();
        probe.timeout_ms = probe.timeout_ms.min(PROBE_TIMEOUT_MS);
        let result = self
            .rank_response(&probe, "fruit", &["apple".into(), "train".into()])
            .await
            .map(|indices| {
                (
                    "Two distinct indices and finite scores.".into(),
                    json!({"documents":2,"indices":indices}),
                )
            });
        ConnectivityTestResult::finish("rerank", &cfg.model, &cfg.endpoint(), started, result)
    }
}
