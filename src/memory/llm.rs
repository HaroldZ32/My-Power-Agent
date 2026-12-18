use crate::memory::config::{EmbeddingConfig, LlmConfig, RerankConfig};
use crate::memory::store::{MemoryError, MemoryItem, MemoryResult};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectivityTestResult {
    pub target: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub model: String,
    pub endpoint: String,
    pub detail: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistilledMemory {
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_importance")]
    pub importance: f64,
    #[serde(default)]
    pub source_ids: Vec<i64>,
}

fn default_importance() -> f64 {
    0.75
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DedupDecision {
    New,
    Duplicate {
        existing_id: i64,
    },
    Update {
        existing_id: i64,
        merged_title: String,
        merged_content: String,
        merged_tags: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrystallizedSkillDraft {
    #[serde(default)]
    pub slug: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub invocation_guide: String,
    #[serde(default)]
    pub procedure: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_skill_quality")]
    pub quality_score: f64,
    #[serde(default)]
    pub source_memory_ids: Vec<i64>,
}

fn default_skill_quality() -> f64 {
    0.85
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSummaryDraft {
    pub title: String,
    #[serde(default)]
    pub goal: String,
    pub summary: String,
    #[serde(default)]
    pub key_steps: Vec<String>,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone)]
pub struct LlmClient {
    http: Client,
}

impl Default for LlmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl LlmClient {
    pub fn new() -> Self {
        let http = Client::builder()
            // A 307/308 may replay a private prompt or work history to another URL.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("agent-channel-memos/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("failed to build HTTP client");
        Self { http }
    }

    pub async fn chat_completion(
        &self,
        cfg: &LlmConfig,
        system_prompt: &str,
        user_prompt: &str,
        max_tokens_override: Option<u32>,
    ) -> MemoryResult<String> {
        if !cfg.enabled {
            return Err(MemoryError::Config(
                "LLM API is disabled; configure and enable it via agent-memory-tui or PUT /api/v1/config".into(),
            ));
        }
        let endpoint = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
        let body = json!({
            "model": cfg.model,
            "temperature": cfg.temperature,
            "max_tokens": max_tokens_override.unwrap_or(cfg.max_tokens),
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt}
            ]
        });

        let mut req = self
            .http
            .post(&endpoint)
            .timeout(Duration::from_millis(cfg.timeout_ms))
            .json(&body);
        if !cfg.api_key.trim().is_empty() {
            req = req.bearer_auth(cfg.api_key.trim());
        }

        let resp = req
            .send()
            .await
            .map_err(|err| MemoryError::External(format!("LLM request failed: {err}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|err| MemoryError::External(format!("LLM response read failed: {err}")))?;

        if !status.is_success() {
            let preview: String = text.chars().take(300).collect();
            return Err(MemoryError::External(format!(
                "LLM HTTP {}: {}",
                status.as_u16(),
                preview
            )));
        }

        let parsed: Value = serde_json::from_str(&text)
            .map_err(|err| MemoryError::External(format!("Invalid LLM JSON response: {err}")))?;
        let content = parsed["choices"][0]["message"]["content"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                MemoryError::External("LLM response missing choices[0].message.content".into())
            })?;
        Ok(content.to_owned())
    }

    pub async fn embed_texts(
        &self,
        cfg: &EmbeddingConfig,
        texts: &[String],
    ) -> MemoryResult<Vec<Vec<f32>>> {
        if !cfg.enabled || texts.is_empty() {
            return Ok(Vec::new());
        }
        let endpoint = format!("{}/embeddings", cfg.base_url.trim_end_matches('/'));
        let mut body = json!({
            "model": cfg.model,
            "input": texts,
        });
        if let Some(dim) = cfg.dimensions {
            body["dimensions"] = dim.into();
        }

        let mut req = self
            .http
            .post(&endpoint)
            .timeout(Duration::from_millis(cfg.timeout_ms))
            .json(&body);
        if !cfg.api_key.trim().is_empty() {
            req = req.bearer_auth(cfg.api_key.trim());
        }

        let resp = req
            .send()
            .await
            .map_err(|err| MemoryError::External(format!("Embedding request failed: {err}")))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|err| {
            MemoryError::External(format!("Embedding response read failed: {err}"))
        })?;

        if !status.is_success() {
            let preview: String = text.chars().take(300).collect();
            return Err(MemoryError::External(format!(
                "Embedding HTTP {}: {}",
                status.as_u16(),
                preview
            )));
        }

        let parsed: Value = serde_json::from_str(&text).map_err(|err| {
            MemoryError::External(format!("Invalid embedding JSON response: {err}"))
        })?;
        let data = parsed["data"]
            .as_array()
            .ok_or_else(|| MemoryError::External("Embedding response missing data array".into()))?;

        if data.len() != texts.len() {
            return Err(MemoryError::External(format!(
                "Embedding count mismatch: expected {}, got {}",
                texts.len(),
                data.len()
            )));
        }
        let mut vectors = vec![Vec::new(); texts.len()];
        let mut dimensions = cfg.dimensions;
        for (fallback, item) in data.iter().enumerate() {
            let index = match item.get("index") {
                None => fallback,
                Some(value) => value
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(|| MemoryError::External("Invalid embedding index".into()))?,
            };
            let vector = vectors
                .get_mut(index)
                .filter(|v| v.is_empty())
                .ok_or_else(|| {
                    MemoryError::External("Duplicate or out-of-range embedding index".into())
                })?;
            let values = item["embedding"].as_array().ok_or_else(|| {
                MemoryError::External("Embedding entry missing numeric vector".into())
            })?;
            if values.is_empty() || values.len() != *dimensions.get_or_insert(values.len()) {
                return Err(MemoryError::External(
                    "Empty or mismatched embedding dimensions".into(),
                ));
            }
            for value in values {
                let number = value
                    .as_f64()
                    .map(|n| n as f32)
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| MemoryError::External("Invalid embedding element".into()))?;
                vector.push(number);
            }
            if vector.iter().all(|x| *x == 0.0) {
                return Err(MemoryError::External("Zero embedding vector".into()));
            }
        }
        Ok(vectors)
    }

    // Request a complete permutation. Never accept provider-supplied text or
    // partially change the local ordering on a malformed response.
    pub(crate) async fn rerank(
        &self,
        cfg: &RerankConfig,
        query: &str,
        documents: &[String],
    ) -> MemoryResult<Vec<usize>> {
        let mut request = self.http
            .post(format!("{}/rerank", cfg.base_url.trim_end_matches('/')))
            .timeout(Duration::from_millis(cfg.timeout_ms))
            .json(&json!({"model":cfg.model,"query":query,"documents":documents,"top_n":documents.len()}));
        if !cfg.api_key.trim().is_empty() {
            request = request.bearer_auth(cfg.api_key.trim());
        }
        let response = request
            .send()
            .await
            .map_err(|_| MemoryError::External("Rerank request failed or timed out".into()))?;
        if !response.status().is_success() {
            return Err(MemoryError::External(format!(
                "Rerank HTTP {}",
                response.status().as_u16()
            )));
        }
        #[derive(Deserialize)]
        struct ResultItem {
            index: usize,
            relevance_score: f64,
        }
        #[derive(Deserialize)]
        struct Ranking {
            results: Vec<ResultItem>,
        }
        let invalid = || MemoryError::External("Invalid rerank results".into());
        let mut rows = response
            .json::<Ranking>()
            .await
            .map_err(|_| invalid())?
            .results;
        let mut seen = vec![false; documents.len()];
        if rows.len() != documents.len() {
            return Err(invalid());
        }
        for row in &rows {
            let found = seen.get_mut(row.index).ok_or_else(invalid)?;
            if *found || !row.relevance_score.is_finite() {
                return Err(invalid());
            }
            *found = true;
        }
        rows.sort_by(|a, b| {
            b.relevance_score
                .total_cmp(&a.relevance_score)
                .then(a.index.cmp(&b.index))
        });
        Ok(rows.into_iter().map(|r| r.index).collect())
    }

    pub async fn test_rerank(&self, cfg: &RerankConfig) -> ConnectivityTestResult {
        let started = Instant::now();
        let result = self
            .rerank(cfg, "fruit", &["apple".into(), "train".into()])
            .await;
        ConnectivityTestResult {
            target: "rerank".into(),
            ok: result.is_ok(),
            latency_ms: started.elapsed().as_millis() as u64,
            model: cfg.model.clone(),
            endpoint: format!("{}/rerank", cfg.base_url.trim_end_matches('/')),
            detail: String::new(),
            error: result.err().map(|e| e.to_string()),
        }
    }

    pub async fn test_llm(&self, cfg: &LlmConfig) -> ConnectivityTestResult {
        let endpoint = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
        let started = Instant::now();
        let mut probe = cfg.clone();
        probe.enabled = true;
        match self
            .chat_completion(
                &probe,
                "You are a connectivity probe. Reply with exactly: OK",
                "Ping",
                Some(32),
            )
            .await
        {
            Ok(reply) => {
                let preview: String = reply.chars().take(120).collect();
                ConnectivityTestResult {
                    target: "llm".into(),
                    ok: true,
                    latency_ms: started.elapsed().as_millis() as u64,
                    model: cfg.model.clone(),
                    endpoint,
                    detail: format!("Reply: {preview}"),
                    error: None,
                }
            }
            Err(err) => ConnectivityTestResult {
                target: "llm".into(),
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                model: cfg.model.clone(),
                endpoint,
                detail: String::new(),
                error: Some(err.to_string()),
            },
        }
    }

    pub async fn test_embedding(&self, cfg: &EmbeddingConfig) -> ConnectivityTestResult {
        let endpoint = format!("{}/embeddings", cfg.base_url.trim_end_matches('/'));
        let started = Instant::now();
        let mut probe = cfg.clone();
        probe.enabled = true;
        match self
            .embed_texts(&probe, &["MemOS connectivity test".to_owned()])
            .await
        {
            Ok(vectors) => {
                let dim = vectors.first().map_or(0, Vec::len);
                ConnectivityTestResult {
                    target: "embedding".into(),
                    ok: dim > 0,
                    latency_ms: started.elapsed().as_millis() as u64,
                    model: cfg.model.clone(),
                    endpoint,
                    detail: format!("Vector dimensions: {dim}"),
                    error: if dim > 0 {
                        None
                    } else {
                        Some("Empty embedding vector returned".into())
                    },
                }
            }
            Err(err) => ConnectivityTestResult {
                target: "embedding".into(),
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                model: cfg.model.clone(),
                endpoint,
                detail: String::new(),
                error: Some(err.to_string()),
            },
        }
    }

    pub async fn consolidate_l1_to_l2(
        &self,
        cfg: &LlmConfig,
        traces: &[MemoryItem],
    ) -> MemoryResult<Vec<DistilledMemory>> {
        let system = "You are MemOS L1->L2 Policy Distiller. Analyze raw episodic L1 traces for a single agent and extract reusable L2 policies, behavioral rules, user/task preferences, and sub-task strategies. Return ONLY valid JSON matching: {\"memories\":[{\"title\":\"...\",\"content\":\"...\",\"tags\":[\"...\"],\"importance\":0.8,\"source_ids\":[1,2]}]}. Preserve provenance via source_ids.";
        let payload = traces
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "title": m.title,
                    "content": m.content,
                    "tags": m.tags,
                    "importance": m.importance,
                    "value_score": m.value_score,
                })
            })
            .collect::<Vec<_>>();
        let user = format!(
            "Distill these L1 traces into concise L2 policies:\n{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        let raw = self.chat_completion(cfg, system, &user, None).await?;
        parse_distilled_memories(&raw, traces)
    }

    pub async fn consolidate_l2_to_l3(
        &self,
        cfg: &LlmConfig,
        policies: &[MemoryItem],
    ) -> MemoryResult<Vec<DistilledMemory>> {
        let system = "You are MemOS L2->L3 World Model & Skill Crystallizer. Synthesize L2 policies into compressed L3 world models, environmental invariants, and crystallized reusable skills for this agent. Return ONLY valid JSON matching: {\"memories\":[{\"title\":\"...\",\"content\":\"...\",\"tags\":[\"...\"],\"importance\":0.9,\"source_ids\":[3,4]}]}. Preserve provenance via source_ids.";
        let payload = policies
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "title": m.title,
                    "content": m.content,
                    "tags": m.tags,
                    "importance": m.importance,
                    "value_score": m.value_score,
                })
            })
            .collect::<Vec<_>>();
        let user = format!(
            "Synthesize these L2 policies into L3 world models / crystallized skills:\n{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        let raw = self.chat_completion(cfg, system, &user, None).await?;
        parse_distilled_memories(&raw, policies)
    }

    pub async fn refine_memory_with_feedback(
        &self,
        cfg: &LlmConfig,
        item: &MemoryItem,
        feedback: &str,
    ) -> MemoryResult<String> {
        let system = "You are MemOS Memory Corrector. Rewrite the memory content accurately incorporating the user/agent correction feedback. Keep it concise, factual, and self-contained. Output ONLY the corrected memory content text.";
        let user = format!(
            "Original Tier: {}\nTitle: {}\nOriginal Content:\n{}\n\nCorrection Feedback:\n{}",
            item.tier.as_str(),
            item.title,
            item.content,
            feedback
        );
        self.chat_completion(cfg, system, &user, Some(1024)).await
    }

    pub async fn judge_dedup(
        &self,
        cfg: &LlmConfig,
        incoming_title: &str,
        incoming_content: &str,
        incoming_tags: &[String],
        candidates: &[(MemoryItem, f64)],
    ) -> MemoryResult<DedupDecision> {
        let system = "You are MemOS Smart Deduplication Judge. Compare the incoming memory against existing similar memories and return ONLY valid JSON: {\"action\":\"NEW\"|\"DUPLICATE\"|\"UPDATE\",\"existing_id\":123,\"merged_title\":\"...\",\"merged_content\":\"...\",\"merged_tags\":[\"...\"]}. Use DUPLICATE if already fully covered, UPDATE if the incoming memory refines/extends an existing one, or NEW if genuinely distinct.";
        let cand_json: Vec<Value> = candidates
            .iter()
            .map(|(m, sim)| {
                json!({
                    "id": m.id,
                    "similarity": sim,
                    "title": m.title,
                    "content": m.content,
                    "tags": m.tags,
                })
            })
            .collect();
        let user = serde_json::to_string_pretty(&json!({
            "incoming": {
                "title": incoming_title,
                "content": incoming_content,
                "tags": incoming_tags,
            },
            "existing_candidates": cand_json,
        }))
        .unwrap_or_default();
        let raw = self.chat_completion(cfg, system, &user, Some(1024)).await?;
        let cleaned = strip_code_fences(&raw);
        let parsed: Value = serde_json::from_str(cleaned)
            .or_else(|_| {
                let start = cleaned.find('{').unwrap_or(0);
                let end = cleaned.rfind('}').map_or(cleaned.len(), |i| i + 1);
                serde_json::from_str(&cleaned[start..end])
            })
            .map_err(|e| MemoryError::External(format!("Failed to parse dedup judge JSON: {e}")))?;

        let valid_ids: Vec<i64> = candidates.iter().map(|(m, _)| m.id).collect();
        let action = parsed["action"]
            .as_str()
            .unwrap_or("NEW")
            .trim()
            .to_ascii_uppercase();
        let existing_id = parsed["existing_id"]
            .as_i64()
            .filter(|id| valid_ids.contains(id));

        match (action.as_str(), existing_id) {
            ("DUPLICATE", Some(id)) => Ok(DedupDecision::Duplicate { existing_id: id }),
            ("UPDATE", Some(id)) => {
                let merged_content = parsed["merged_content"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(incoming_content)
                    .to_owned();
                let merged_title = parsed["merged_title"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or(incoming_title)
                    .to_owned();
                let merged_tags = parsed["merged_tags"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_else(|| incoming_tags.to_vec());
                Ok(DedupDecision::Update {
                    existing_id: id,
                    merged_title,
                    merged_content,
                    merged_tags,
                })
            }
            _ => Ok(DedupDecision::New),
        }
    }

    pub async fn crystallize_skills(
        &self,
        cfg: &LlmConfig,
        memories: &[MemoryItem],
    ) -> MemoryResult<Vec<CrystallizedSkillDraft>> {
        let system = "You are MemOS Skill Crystallizer. Convert validated L2 policies and L3 world models into reusable callable procedural Skills. Return ONLY valid JSON: {\"skills\":[{\"slug\":\"kebab-case-id\",\"name\":\"...\",\"description\":\"...\",\"invocation_guide\":\"When and how to invoke\",\"procedure\":[\"Step 1\",\"Step 2\"],\"tags\":[\"...\"],\"quality_score\":0.9,\"source_memory_ids\":[1,2]}]}.";
        let payload: Vec<Value> = memories
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "tier": m.tier.as_str(),
                    "title": m.title,
                    "content": m.content,
                    "tags": m.tags,
                    "value_score": m.value_score,
                })
            })
            .collect();
        let user = format!(
            "Crystallize reusable skills from these L2/L3 memories:\n{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        let raw = self.chat_completion(cfg, system, &user, None).await?;
        parse_crystallized_skills(&raw, memories)
    }

    pub async fn summarize_task(
        &self,
        cfg: &LlmConfig,
        task_id: &str,
        traces: &[MemoryItem],
    ) -> MemoryResult<TaskSummaryDraft> {
        let system = "You are MemOS Task Summarizer. Compile a structured task summary from chronological L1 conversation/action traces. Return ONLY valid JSON: {\"title\":\"...\",\"goal\":\"...\",\"summary\":\"...\",\"key_steps\":[\"...\"],\"outcome\":\"...\",\"artifacts\":[\"file/or/url\"],\"tags\":[\"...\"]}.";
        let payload: Vec<Value> = traces
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "title": m.title,
                    "content": m.content,
                    "tags": m.tags,
                })
            })
            .collect();
        let user = format!(
            "Summarize task '{task_id}' from these traces:\n{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        let raw = self.chat_completion(cfg, system, &user, None).await?;
        let cleaned = strip_code_fences(&raw);
        let parsed: TaskSummaryDraft = serde_json::from_str(cleaned)
            .or_else(|_| {
                let start = cleaned.find('{').unwrap_or(0);
                let end = cleaned.rfind('}').map_or(cleaned.len(), |i| i + 1);
                serde_json::from_str(&cleaned[start..end])
            })
            .map_err(|e| {
                MemoryError::External(format!("Failed to parse task summary JSON: {e}"))
            })?;
        Ok(parsed)
    }
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|idx| &rest[idx + 1..]).unwrap_or(rest);
        if let Some(end) = after_lang.rfind("```") {
            return after_lang[..end].trim();
        }
        return after_lang.trim();
    }
    trimmed
}

fn parse_distilled_memories(
    raw: &str,
    sources: &[MemoryItem],
) -> MemoryResult<Vec<DistilledMemory>> {
    let cleaned = strip_code_fences(raw);
    let valid_ids: Vec<i64> = sources.iter().map(|m| m.id).collect();

    #[derive(Deserialize)]
    struct Wrapper {
        memories: Vec<DistilledMemory>,
    }

    let mut list = if let Ok(wrapper) = serde_json::from_str::<Wrapper>(cleaned) {
        wrapper.memories
    } else if let Ok(items) = serde_json::from_str::<Vec<DistilledMemory>>(cleaned) {
        items
    } else if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) {
        let slice = &cleaned[start..=end];
        serde_json::from_str::<Wrapper>(slice)
            .map(|w| w.memories)
            .map_err(|err| {
                MemoryError::External(format!("Failed to parse distilled memory JSON: {err}"))
            })?
    } else {
        return Err(MemoryError::External(
            "LLM did not return valid distilled memory JSON".into(),
        ));
    };

    for item in &mut list {
        item.importance = item.importance.clamp(0.0, 1.0);
        item.source_ids.retain(|id| valid_ids.contains(id));
        if item.source_ids.is_empty() {
            item.source_ids = valid_ids.clone();
        }
    }
    list.retain(|m| !m.content.trim().is_empty());
    Ok(list)
}

fn parse_crystallized_skills(
    raw: &str,
    sources: &[MemoryItem],
) -> MemoryResult<Vec<CrystallizedSkillDraft>> {
    let cleaned = strip_code_fences(raw);
    let valid_ids: Vec<i64> = sources.iter().map(|m| m.id).collect();

    #[derive(Deserialize)]
    struct Wrapper {
        skills: Vec<CrystallizedSkillDraft>,
    }

    let mut list = if let Ok(wrapper) = serde_json::from_str::<Wrapper>(cleaned) {
        wrapper.skills
    } else if let Ok(items) = serde_json::from_str::<Vec<CrystallizedSkillDraft>>(cleaned) {
        items
    } else if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) {
        serde_json::from_str::<Wrapper>(&cleaned[start..=end])
            .map(|w| w.skills)
            .map_err(|err| {
                MemoryError::External(format!("Failed to parse crystallized skills JSON: {err}"))
            })?
    } else {
        return Err(MemoryError::External(
            "LLM did not return valid crystallized skills JSON".into(),
        ));
    };

    for s in &mut list {
        s.quality_score = s.quality_score.clamp(0.0, 1.0);
        if s.slug.trim().is_empty() {
            s.slug = s.name.clone();
        }
        s.source_memory_ids.retain(|id| valid_ids.contains(id));
        if s.source_memory_ids.is_empty() {
            s.source_memory_ids = valid_ids.clone();
        }
    }
    list.retain(|s| !s.name.trim().is_empty() && !s.description.trim().is_empty());
    Ok(list)
}
