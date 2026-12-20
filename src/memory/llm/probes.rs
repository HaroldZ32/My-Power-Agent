//! Bounded provider I/O shared by normal requests and synthetic probes.
//! Only locally generated diagnostics may cross the admin boundary.
use super::*;
use serde::de::DeserializeOwned;
use std::{collections::HashSet, time::Instant};

pub const PROBE_TIMEOUT_MS: u64 = 30_000;
pub(super) const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const MODEL_LIST_LIMIT: usize = 1024 * 1024;
const MODEL_COUNT: usize = 512;
const MODEL_BYTES: usize = 256;

pub(super) type ProviderResult<T> = Result<T, ProviderFailure>;
pub(super) struct ProviderFailure {
    code: &'static str,
    detail: String,
}
impl ProviderFailure {
    pub(super) fn new(code: &'static str, message: &str) -> Self {
        Self {
            code,
            detail: message.into(),
        }
    }
    pub(super) fn invalid(detail: String) -> Self {
        Self {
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
            detail: format!("HTTP {status}. {detail}"),
        }
    }
}

impl From<ProviderFailure> for MemoryError {
    fn from(value: ProviderFailure) -> Self {
        Self::External(value.detail)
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
        if serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| {
            matches!(
                v["error"]["code"].as_str(),
                Some("model_not_found" | "invalid_model" | "unknown_model")
            )
        }) {
            return Err(ProviderFailure::new(
                "model",
                "Model unavailable. Check the ID and model access.",
            ));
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
                code: "configuration",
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
                Value::Null,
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
    ) -> ModelDiscovery {
        let mut request = self
            .http
            .get(format!("{}/models", base.trim_end_matches('/')))
            .timeout(Duration::from_millis(timeout_ms.min(PROBE_TIMEOUT_MS)));
        if !key.trim().is_empty() {
            request = request.bearer_auth(key.trim())
        }
        match read_json(request, MODEL_LIST_LIMIT)
            .await
            .and_then(|value| candidates(value, key.trim()))
        {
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
    fn probe_body(cfg: &LlmConfig) -> Value {
        let mut body = Self::chat_body(
            cfg,
            "You are a connectivity probe. Reply with exactly: OK",
            "Ping",
            None,
        );
        // This option is specific to DeepSeek's official chat endpoint.
        if matches!(
            cfg.base_url.trim_end_matches('/'),
            "https://api.deepseek.com" | "https://api.deepseek.com/v1"
        ) {
            body["thinking"] = json!({"type":"disabled"});
        }
        body
    }

    pub async fn test_llm(&self, cfg: &LlmConfig) -> ConnectivityTestResult {
        let started = Instant::now();
        let mut probe = cfg.clone();
        probe.timeout_ms = probe.timeout_ms.min(PROBE_TIMEOUT_MS);
        let mut evidence = json!({"max_tokens":cfg.max_tokens});
        let result = self
            .chat_response(&probe, Self::probe_body(&probe))
            .await
            .and_then(|response| {
                // Never return untrusted strings, provider bodies or generated text.
                if let Some(
                    reason @ ("stop"
                    | "length"
                    | "content_filter"
                    | "tool_calls"
                    | "aborted"
                    | "insufficient_system_resource"),
                ) = response["choices"][0]["finish_reason"].as_str()
                {
                    evidence["finish_reason"] = reason.into();
                }
                for name in ["prompt_tokens", "completion_tokens", "total_tokens"] {
                    if let Some(n) = response["usage"][name].as_u64() {
                        evidence["usage"][name] = n.into();
                    }
                }
                if let Some(n) =
                    response["usage"]["completion_tokens_details"]["reasoning_tokens"].as_u64()
                {
                    evidence["usage"]["reasoning_tokens"] = n.into();
                }
                Self::chat_text(&response)?;
                evidence["nonempty_text"] = true.into();
                Ok(("Received non-empty chat text.".into(), Value::Null))
            });
        let mut row = ConnectivityTestResult::finish(
            "llm",
            &cfg.model,
            &format!("{}/chat/completions", cfg.base_url.trim_end_matches('/')),
            started,
            result,
        );
        row.evidence = evidence;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_switch_is_limited_to_official_deepseek_probes() {
        let mut cfg = LlmConfig {
            base_url: "https://api.deepseek.com/v1/".into(),
            max_tokens: 393216,
            ..Default::default()
        };
        let body = LlmClient::probe_body(&cfg);
        assert_eq!(body["thinking"]["type"], "disabled");
        assert_eq!(body["max_tokens"], 393216);
        assert!(LlmClient::chat_body(&cfg, "system", "user", None)
            .get("thinking")
            .is_none());
        cfg.base_url = "https://api.deepseek.com.example/v1".into();
        assert!(LlmClient::probe_body(&cfg).get("thinking").is_none());
    }

    #[test]
    fn siliconflow_rerank_uses_one_operation_suffix() {
        let base = "https://api.siliconflow.cn/v1";
        for suffix in ["", "/", "/rerank", "/rerank/"] {
            let cfg = RerankConfig {
                base_url: format!("{base}{suffix}"),
                ..Default::default()
            };
            assert_eq!(cfg.base(), base);
            assert_eq!(cfg.endpoint(), format!("{base}/rerank"));
        }
        let private = RerankConfig {
            base_url: "https://gateway.example/v1/rerank".into(),
            ..Default::default()
        };
        assert_eq!(private.base(), private.base_url);
    }
}
