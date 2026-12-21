use super::*;
use crate::memory::config::ApiOperation;
use crate::memory::llm::ModelDiscovery;

const TARGETS: [&str; 3] = ["llm", "embedding", "rerank"];

impl ConfigTestRequest {
    // Prune unrelated input before deserialization. Editing another field (e.g.
    // an unfinished number) must not prevent a single probe or discovery.
    pub(crate) fn from_wire(mut input: Value, list: bool) -> MemoryResult<Self> {
        let invalid = || MemoryError::Invalid("Invalid model target or draft fields.".into());
        let target = match input.get("target") {
            None | Some(Value::Null) if !list => "both".to_owned(),
            Some(Value::String(s)) => s.to_ascii_lowercase(),
            _ => return Err(invalid()),
        };
        if !TARGETS.contains(&target.as_str())
            && (list || !matches!(target.as_str(), "both" | "enabled" | "quick_llm"))
        {
            return Err(invalid());
        }
        if let Some(draft) = input.get_mut("draft").filter(|d| !d.is_null()) {
            let sections = draft.as_object_mut().ok_or_else(invalid)?;
            sections.retain(|k, _| match target.as_str() {
                "quick_llm" => k == "llm",
                "both" => matches!(k.as_str(), "llm" | "embedding"),
                "enabled" => TARGETS.contains(&k.as_str()),
                _ => k == &target,
            });
            if list {
                if let Some(section) = sections.get_mut(&target).and_then(Value::as_object_mut) {
                    section.retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "protocol" | "base_url" | "api_key" | "clear_api_key" | "timeout_ms"
                        )
                    });
                }
            }
        }
        serde_json::from_value(input).map_err(|_| invalid())
    }
}

struct Endpoint<'a> {
    base: &'a str,
    key: &'a str,
    timeout: u64,
}

impl MemoryConfig {
    fn probe_endpoint(&self, target: &str, list: bool) -> Result<Endpoint<'_>, String> {
        let (address, operation, key, model, timeout) = match target {
            "llm" => {
                self.validate_llm(!list)?;
                let c = &self.llm;
                (
                    &c.base_url,
                    c.protocol.operation(),
                    &c.api_key,
                    &c.model,
                    c.timeout_ms,
                )
            }
            "embedding" => {
                self.validate_embedding(!list)?;
                let c = &self.embedding;
                (
                    &c.base_url,
                    ApiOperation::EMBED,
                    &c.api_key,
                    &c.model,
                    c.timeout_ms,
                )
            }
            "rerank" => {
                self.validate_rerank(!list)?;
                let c = &self.rerank;
                (
                    &c.base_url,
                    ApiOperation::RERANK,
                    &c.api_key,
                    &c.model,
                    c.timeout_ms,
                )
            }
            _ => return Err("Select llm, embedding or rerank.".into()),
        };
        let invalid = "Use an HTTP(S) base URL without credentials, query or fragment.";
        let url = reqwest::Url::parse(address).map_err(|_| invalid)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || address.chars().any(char::is_control)
        {
            return Err(invalid.into());
        }
        let key = key.trim();
        if !key.is_empty() && (address.contains(key) || (!list && model.contains(key))) {
            return Err("Keep the API key in its own field.".into());
        }
        if !list && (model.chars().any(char::is_control) || model.len() > 256) {
            return Err("Enter a valid model ID of up to 256 bytes.".into());
        }
        let base = operation.base(address);
        if key.is_empty()
            && crate::memory::config::provider_presets()
                .iter()
                .any(|p| p.requires_api_key && p.base_url == base)
        {
            return Err("Enter an API key for this endpoint.".into());
        }
        Ok(Endpoint { base, key, timeout })
    }
}

impl MemoryService {
    async fn probe_draft(&self, draft: Option<ConfigUpdateRequest>) -> MemoryResult<MemoryConfig> {
        let base = self.get_config().await;
        if draft
            .as_ref()
            .and_then(|d| d.llm.as_ref())
            .is_some_and(|llm| llm.protocol.is_none())
            && base.llm.requires_protocol_client()
        {
            return Err(MemoryError::Invalid(
                "Refresh LLM settings with a protocol-aware client.".into(),
            ));
        }
        Ok(match draft {
            Some(d) => base.overlay(&d),
            None => base,
        })
    }

    pub async fn discover_models(&self, req: ConfigTestRequest) -> MemoryResult<ModelDiscovery> {
        let target = req
            .target
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !TARGETS.contains(&target.as_str()) {
            return Err(MemoryError::Invalid(
                "Select llm, embedding or rerank.".into(),
            ));
        }
        let config = self.probe_draft(req.draft).await?;
        Ok(match config.probe_endpoint(&target, true) {
            Ok(ep) => {
                self.llm
                    .discover(
                        &target,
                        ep.base,
                        ep.key,
                        ep.timeout,
                        if target == "llm" {
                            config.llm.protocol
                        } else {
                            Default::default()
                        },
                    )
                    .await
            }
            Err(msg) => ModelDiscovery::failed(&target, "configuration", msg),
        })
    }

    pub async fn test_config(&self, req: ConfigTestRequest) -> MemoryResult<ConfigTestResponse> {
        let mut cfg = self.probe_draft(req.draft).await?;
        let target = req.target.as_deref().unwrap_or("both").to_ascii_lowercase();
        if target == "quick_llm" {
            cfg.llm.max_tokens = 64;
            cfg.llm.budget.automatic = false;
            let result = match cfg.probe_endpoint("llm", false) {
                Ok(_) => self.llm.llm_sample(&cfg.llm, true).await,
                Err(msg) => ConnectivityTestResult::invalid("quick_llm", msg),
            };
            return Ok(ConfigTestResponse {
                ok: result.ok,
                results: vec![result],
            });
        }
        let selected = match target.as_str() {
            "enabled" => [cfg.llm.enabled, cfg.embedding.enabled, cfg.rerank.enabled],
            "both" => [
                true,
                cfg.embedding.enabled || !cfg.embedding.model.trim().is_empty(),
                false,
            ],
            key if TARGETS.contains(&key) => TARGETS.map(|t| t == key),
            _ => {
                return Err(MemoryError::Invalid(
                    "target must be llm, embedding, rerank, enabled or both".into(),
                ))
            }
        };
        let cfg = &cfg;
        let run = |i: usize| async move {
            if !selected[i] {
                return None;
            }
            let t = TARGETS[i];
            Some(match cfg.probe_endpoint(t, false) {
                Err(msg) => ConnectivityTestResult::invalid(t, msg),
                Ok(_) => match t {
                    "llm" => self.llm.test_llm(&cfg.llm).await,
                    "embedding" => self.llm.test_embedding(&cfg.embedding).await,
                    _ => self.llm.test_rerank(&cfg.rerank).await,
                },
            })
        };
        let (llm, embedding, rank) = tokio::join!(run(0), run(1), run(2));
        let results: Vec<_> = [llm, embedding, rank].into_iter().flatten().collect();
        Ok(ConfigTestResponse {
            ok: !results.is_empty() && results.iter().all(|r| r.ok),
            results,
        })
    }
}
