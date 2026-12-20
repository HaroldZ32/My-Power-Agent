use crate::memory::config::{EmbeddingConfig, LlmConfig, RerankConfig};
use crate::memory::store::{MemoryError, MemoryItem, MemoryResult};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

mod probes;
mod protocol;
use probes::{read_json, ProviderFailure, ProviderResult};
pub use probes::{ModelCandidate, ModelDiscovery, PROBE_TIMEOUT_MS};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectivityTestResult {
    pub target: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub model: String,
    pub endpoint: String,
    pub detail: String,
    pub error: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub evidence: Value,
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
            .retry(reqwest::retry::never())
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
        Ok(self
            .generate(cfg, system_prompt, user_prompt, max_tokens_override)
            .await?
            .text)
    }

    pub async fn embed_texts(
        &self,
        cfg: &EmbeddingConfig,
        texts: &[String],
    ) -> MemoryResult<Vec<Vec<f32>>> {
        if !cfg.enabled || texts.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self.vector_response(cfg, texts).await?)
    }

    async fn vector_response(
        &self,
        cfg: &EmbeddingConfig,
        texts: &[String],
    ) -> ProviderResult<Vec<Vec<f32>>> {
        let endpoint = cfg.endpoint();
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

        // Batch indexing can return many vectors. Probes always request one.
        let limit = probes::RESPONSE_LIMIT.saturating_mul(texts.len().min(16));
        let parsed: Value = read_json(req, limit).await?;
        let data = parsed["data"].as_array().ok_or_else(|| {
            ProviderFailure::invalid("Embedding response missing data array".into())
        })?;

        if data.len() != texts.len() {
            return Err(ProviderFailure::invalid(format!(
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
                    .ok_or_else(|| ProviderFailure::invalid("Invalid embedding index".into()))?,
            };
            let vector = vectors
                .get_mut(index)
                .filter(|v| v.is_empty())
                .ok_or_else(|| {
                    ProviderFailure::invalid("Duplicate or out-of-range embedding index".into())
                })?;
            let values = item["embedding"].as_array().ok_or_else(|| {
                ProviderFailure::invalid("Embedding entry missing numeric vector".into())
            })?;
            if values.is_empty() || values.len() > 16_384 {
                return Err(ProviderFailure::invalid(
                    "Expected 1 to 16384 vector dimensions.".into(),
                ));
            }
            let expected = *dimensions.get_or_insert(values.len());
            if values.len() != expected {
                return Err(ProviderFailure::invalid(format!("Expected {expected} vector dimensions, received {}. Check the model or dimensions.", values.len())));
            }
            for value in values {
                let number = value
                    .as_f64()
                    .map(|n| n as f32)
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| ProviderFailure::invalid("Invalid embedding element".into()))?;
                vector.push(number);
            }
            if vector.iter().all(|x| *x == 0.0) {
                return Err(ProviderFailure::invalid("Zero embedding vector".into()));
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
        Ok(self.rank_response(cfg, query, documents).await?)
    }

    async fn rank_response(
        &self,
        cfg: &RerankConfig,
        query: &str,
        documents: &[String],
    ) -> ProviderResult<Vec<usize>> {
        let mut request = self.http
            .post(cfg.endpoint())
            .timeout(Duration::from_millis(cfg.timeout_ms))
            .json(&json!({"model":cfg.model,"query":query,"documents":documents,"top_n":documents.len()}));
        if !cfg.api_key.trim().is_empty() {
            request = request.bearer_auth(cfg.api_key.trim());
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
        let mut rows = read_json::<Ranking>(request, probes::RESPONSE_LIMIT)
            .await?
            .results;
        let mut seen = vec![false; documents.len()];
        if rows.len() != documents.len() {
            return Err(ProviderFailure::invalid(
                "Rerank must return one score per document.".into(),
            ));
        }
        for row in &rows {
            let found = seen
                .get_mut(row.index)
                .ok_or_else(|| ProviderFailure::invalid("Rerank index out of range.".into()))?;
            if *found || !row.relevance_score.is_finite() {
                return Err(ProviderFailure::invalid(
                    "Duplicate rerank index or non-finite score.".into(),
                ));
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

    pub async fn consolidate_l1_to_l2(
        &self,
        cfg: &LlmConfig,
        traces: &[MemoryItem],
    ) -> MemoryResult<Vec<DistilledMemory>> {
        let system = "You are MemOS L1->L2 Policy Distiller. Analyze raw episodic L1 traces for a single agent and extract reusable L2 policies, behavioral rules, user/task preferences, and sub-task strategies. Return ONLY valid JSON matching: {\"memories\":[{\"title\":\"...\",\"content\":\"...\",\"tags\":[\"...\"],\"importance\":0.8,\"source_ids\":[1,2]}]}. Cite all supplied IDs across the results. Use only the supplied IDs.";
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
        let system = "You are MemOS L2->L3 World Model & Skill Crystallizer. Synthesize L2 policies into compressed L3 world models, environmental invariants, and crystallized reusable skills for this agent. Return ONLY valid JSON matching: {\"memories\":[{\"title\":\"...\",\"content\":\"...\",\"tags\":[\"...\"],\"importance\":0.9,\"source_ids\":[3,4]}]}. Cite all supplied IDs across the results. Use only the supplied IDs.";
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
        self.chat_completion(cfg, system, &user, None).await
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
        let raw = self.chat_completion(cfg, system, &user, None).await?;
        #[derive(Deserialize)]
        struct Judgment {
            action: String,
            existing_id: Option<i64>,
            merged_title: Option<String>,
            merged_content: Option<String>,
            merged_tags: Option<Vec<String>>,
        }
        let invalid = || business_error("dedup judge");
        let verdict: Judgment =
            serde_json::from_str(strip_code_fences(&raw)).map_err(|_| invalid())?;
        let id = verdict
            .existing_id
            .filter(|id| candidates.iter().any(|(m, _)| m.id == *id));
        match verdict.action.trim().to_ascii_uppercase().as_str() {
            "NEW" => Ok(DedupDecision::New),
            "DUPLICATE" => Ok(DedupDecision::Duplicate {
                existing_id: id.ok_or_else(invalid)?,
            }),
            "UPDATE" => Ok(DedupDecision::Update {
                existing_id: id.ok_or_else(invalid)?,
                merged_content: verdict
                    .merged_content
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(invalid)?,
                merged_title: verdict
                    .merged_title
                    .unwrap_or_else(|| incoming_title.to_owned()),
                merged_tags: verdict
                    .merged_tags
                    .unwrap_or_else(|| incoming_tags.to_owned()),
            }),
            _ => Err(invalid()),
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
        parse_summary(&raw)
    }
}

fn business_error(kind: &str) -> MemoryError {
    MemoryError::External(format!(
        "Invalid {kind} JSON or missing fields. Check the selected model."
    ))
}

fn parse_summary(raw: &str) -> MemoryResult<TaskSummaryDraft> {
    let draft: TaskSummaryDraft =
        serde_json::from_str(strip_code_fences(raw)).map_err(|_| business_error("task summary"))?;
    if draft.title.trim().is_empty() || draft.summary.trim().is_empty() {
        return Err(business_error("task summary"));
    }
    Ok(draft)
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

    let list = serde_json::from_str::<Wrapper>(cleaned)
        .map(|w| w.memories)
        .or_else(|_| serde_json::from_str::<Vec<DistilledMemory>>(cleaned))
        .map_err(|_| business_error("distilled memory"))?;
    if list.is_empty()
        || list.iter().any(|item| {
            item.title.trim().is_empty()
                || item.content.trim().is_empty()
                || !(0.0..=1.0).contains(&item.importance)
                || item.source_ids.is_empty()
                || item.source_ids.iter().any(|id| !valid_ids.contains(id))
        })
        || !valid_ids
            .iter()
            .all(|id| list.iter().any(|item| item.source_ids.contains(id)))
    {
        return Err(business_error("distilled memory or source coverage"));
    }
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

    let mut list = serde_json::from_str::<Wrapper>(cleaned)
        .map(|w| w.skills)
        .or_else(|_| serde_json::from_str::<Vec<CrystallizedSkillDraft>>(cleaned))
        .map_err(|_| business_error("crystallized skills"))?;
    for skill in &mut list {
        if skill.name.trim().is_empty()
            || skill.description.trim().is_empty()
            || !(0.0..=1.0).contains(&skill.quality_score)
            || skill.source_memory_ids.is_empty()
            || skill
                .source_memory_ids
                .iter()
                .any(|id| !valid_ids.contains(id))
        {
            return Err(business_error("skill or source reference"));
        }
        if skill.slug.trim().is_empty() {
            skill.slug = skill.name.clone();
        }
    }
    Ok(list)
}
