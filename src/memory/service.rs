use crate::memory::config::{
    ensure_private_dir, validate_agent_id_segment, validate_ai_agent_id, ConfigUpdateRequest,
    MaskedMemoryConfig, MemoryConfig,
};
use crate::memory::llm::{
    ConnectivityTestResult, CrystallizedSkillDraft, DedupDecision, DistilledMemory, LlmClient,
    TaskSummaryDraft,
};
use crate::memory::store::embeddings::{EmbeddingReport, EmbeddingRequest};
use crate::memory::store::{
    chunk_text, now_ms, sanitize_slug, ChunkWithEmbedding, EmbeddedVector, FeedbackKind,
    KbDocument, KbDocumentDetail, MemoryDetail, MemoryError, MemoryItem, MemoryResult, MemoryStats,
    MemoryStatus, MemoryStorageManager, MemoryTier, NewMemory, SearchHit, SkillItem, TaskRecord,
    UpdateMemoryInput, UpsertKbDocument, UpsertSkillInput,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::Duration;
use tokio::sync::{watch, RwLock};

pub(crate) mod automatic;
mod secretary;
mod work;

pub const MEMORY_OPS: &[&str] = &[
    "memory_add",
    "memory_add_messages",
    "memory_search",
    "memory_list",
    "memory_get",
    "memory_feedback",
    "memory_delete",
    "memory_consolidate",
    "task_list",
    "task_summarize",
    "skill_crystallize",
    "skill_list",
    "skill_get",
    "skill_delete",
    "kb_upsert",
    "kb_search",
    "kb_list",
    "kb_get",
    "kb_delete",
];

pub fn is_memory_op(op: &str) -> bool {
    MEMORY_OPS.contains(&op)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigTestRequest {
    pub target: Option<String>,
    pub draft: Option<ConfigUpdateRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigTestResponse {
    pub ok: bool,
    pub results: Vec<ConnectivityTestResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddMemoryOutcome {
    pub memory: MemoryItem,
    pub dedup_action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddMessagesOutcome {
    pub agent_id: String,
    pub session_id: String,
    pub task_id: String,
    pub is_new_task: bool,
    pub ingested_count: usize,
    pub memory: MemoryItem,
    pub dedup_action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsolidationReport {
    pub agent_id: String,
    pub direction: String,
    pub mode: String,
    pub l1_consumed: usize,
    pub l2_created: Vec<MemoryItem>,
    pub l2_consumed: usize,
    pub l3_created: Vec<MemoryItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillCrystallizeReport {
    pub agent_id: String,
    pub mode: String,
    pub source_memories_used: usize,
    pub skills: Vec<SkillItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSummarizeOutcome {
    pub task: TaskRecord,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promoted_l2: Option<MemoryItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulerStatus {
    pub enabled: bool,
    pub interval_secs: u64,
    pub llm_enabled: bool,
    pub runs_completed: u64,
    pub last_run_ms: Option<i64>,
    pub last_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulerRunReport {
    pub agents_checked: usize,
    pub consolidations_triggered: usize,
    pub details: Vec<ConsolidationReport>,
    pub skipped_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    pub agent_id: Option<String>,
    pub query: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub scopes: Vec<String>,
    pub embedding_used: bool,
    pub mmr_lambda: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding_warning: Option<String>,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HireContextSummary {
    pub agent_id: String,
    pub has_existing_memory: bool,
    pub l2_total: i64,
    pub l3_total: i64,
    pub skills_total: i64,
    pub l2_memories: Vec<MemoryItem>,
    pub l3_memories: Vec<MemoryItem>,
    pub skills: Vec<SkillItem>,
    pub formatted_prompt_context: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FireSummary {
    pub agent_id: String,
    pub mode: String,
    pub tasks_summarized: usize,
    pub summarized_task_ids: Vec<String>,
    pub l1_consumed: usize,
    pub l2_created: usize,
    pub l2_consumed: usize,
    pub l3_created: usize,
    pub memory_preserved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Default)]
struct RosterState {
    active: BTreeSet<String>,
    generations: HashMap<String, u64>,
    purged: HashSet<String>,
}

#[derive(Clone)]
pub struct MemoryService {
    state_dir: PathBuf,
    drain: watch::Sender<bool>,
    memory_dir_override: Option<PathBuf>,
    storage: Arc<Mutex<MemoryStorageManager>>,
    config: Arc<RwLock<MemoryConfig>>,
    scheduler_state: Arc<RwLock<(u64, Option<i64>, String)>>,
    llm: LlmClient,
    roster: Arc<StdRwLock<RosterState>>,
    captures: automatic::Queue,
    vector_jobs: automatic::Queue,
    work_stats: Arc<Mutex<crate::memory::store::WorkMemoryStats>>,
}

impl MemoryService {
    pub fn open(
        state_dir: &Path,
        memory_dir_override: Option<PathBuf>,
        roster: BTreeSet<String>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::open_guarded(state_dir, memory_dir_override, roster, None)
    }

    pub fn open_guarded(
        state_dir: &Path,
        memory_dir_override: Option<PathBuf>,
        roster: BTreeSet<String>,
        guard: Option<&mut crate::storage::StorageGuard>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        for id in &roster {
            validate_ai_agent_id(id).map_err(MemoryError::Invalid)?;
        }
        ensure_private_dir(state_dir)?;
        let config = MemoryConfig::load_or_default(state_dir)?;
        let (data_dir, _) = config.resolve_data_dir(memory_dir_override.as_deref());
        let lease = guard.map(|g| g.take_memory_lock(&data_dir)).transpose()?;
        let storage = MemoryStorageManager::open_with_lease(data_dir, lease)?;
        let generations = roster.iter().map(|id| (id.clone(), 1u64)).collect();
        let roster_state = RosterState {
            active: roster,
            generations,
            purged: HashSet::new(),
        };
        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            drain: watch::channel(false).0,
            memory_dir_override,
            storage: Arc::new(Mutex::new(storage)),
            config: Arc::new(RwLock::new(config)),
            scheduler_state: Arc::new(RwLock::new((0, None, "idle".into()))),
            llm: LlmClient::new(),
            roster: Arc::new(StdRwLock::new(roster_state)),
            captures: Default::default(),
            vector_jobs: Default::default(),
            work_stats: Default::default(),
        })
    }

    pub fn register_agent(&self, agent_id: &str) -> MemoryResult<bool> {
        validate_ai_agent_id(agent_id).map_err(MemoryError::Invalid)?;
        let mut guard = self
            .roster
            .write()
            .map_err(|_| MemoryError::External("memory roster lock poisoned".into()))?;
        guard.purged.remove(agent_id);
        let inserted = guard.active.insert(agent_id.to_owned());
        if inserted {
            let entry = guard.generations.entry(agent_id.to_owned()).or_insert(0);
            *entry += 1;
        }
        Ok(inserted)
    }

    pub fn unregister_agent(&self, agent_id: &str) -> MemoryResult<bool> {
        validate_ai_agent_id(agent_id).map_err(MemoryError::Invalid)?;
        let mut guard = self
            .roster
            .write()
            .map_err(|_| MemoryError::External("memory roster lock poisoned".into()))?;
        Ok(guard.active.remove(agent_id))
    }

    pub fn is_registered_agent(&self, agent_id: &str) -> MemoryResult<bool> {
        validate_ai_agent_id(agent_id).map_err(MemoryError::Invalid)?;
        let guard = self
            .roster
            .read()
            .map_err(|_| MemoryError::External("memory roster lock poisoned".into()))?;
        Ok(guard.active.contains(agent_id) && !guard.purged.contains(agent_id))
    }

    pub fn roster_snapshot(&self) -> MemoryResult<BTreeSet<String>> {
        let guard = self
            .roster
            .read()
            .map_err(|_| MemoryError::External("memory roster lock poisoned".into()))?;
        Ok(guard.active.clone())
    }

    fn agent_generation(&self, agent_id: &str) -> MemoryResult<u64> {
        let guard = self
            .roster
            .read()
            .map_err(|_| MemoryError::External("memory roster lock poisoned".into()))?;
        if guard.purged.contains(agent_id) {
            return Err(MemoryError::NotFound(format!(
                "agent '{agent_id}' memory was purged"
            )));
        }
        Ok(guard.generations.get(agent_id).copied().unwrap_or(0))
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn maintenance(&self) -> watch::Receiver<bool> {
        self.drain.subscribe()
    }

    pub fn draining(&self) -> bool {
        *self.drain.borrow()
    }

    pub(crate) async fn pause_claims(
        &self,
        cp: &crate::control_plane::ControlPlaneHandle,
        roots: crate::storage::maintenance::Roots,
    ) -> Result<String, crate::control_plane::ControlError> {
        use crate::control_plane::ControlError;
        use crate::storage::{maintenance::Pause, resolve};
        // Hold the config lock until both the durable claim fence and the
        // live notification are visible. A concurrent storage switch must
        // either finish first or observe the fence.
        let config = self.config.write().await;
        if self.draining() {
            return Err(ControlError::Conflict("maintenance_active".into()));
        }
        let memory = self
            .with_storage(|m| Ok(m.data_dir().to_owned()))
            .await
            .map_err(|e| ControlError::Internal(e.to_string()))?;
        let configured = config
            .resolve_data_dir(self.memory_dir_override.as_deref())
            .0;
        if self.state_dir.canonicalize().ok() != Some(roots.state.clone())
            || roots.data != cp.orchestrator().paths.data_root
            || resolve(&memory).ok().as_ref() != Some(&roots.memory)
            || resolve(&configured).ok().as_ref() != Some(&roots.memory)
        {
            return Err(ControlError::Invalid("maintenance_root_mismatch".into()));
        }
        cp.orchestrator()
            .claim_workspaces()
            .map_err(ControlError::Conflict)?;
        let pause = Pause::new(roots, config.consolidation.scheduler_enabled)
            .map_err(|e| ControlError::Internal(e.to_string()))?;
        cp.work(crate::store::WorkCommand::Pause(Box::new(pause.clone())))
            .await?;
        let protected = pause
            .protect()
            .map_err(|e| ControlError::Internal(e.to_string()));
        // Start shutdown even on a partial marker write. A client losing
        // its socket during shutdown can now identify the existing pause.
        self.drain.send_replace(true);
        protected?;
        Ok(pause.id)
    }

    pub async fn resolved_memory_dir(&self) -> PathBuf {
        let cfg = self.config.read().await;
        cfg.resolve_data_dir(self.memory_dir_override.as_deref()).0
    }

    pub async fn get_config(&self) -> MemoryConfig {
        self.config.read().await.clone()
    }

    pub async fn get_masked_config(&self) -> MaskedMemoryConfig {
        self.config
            .read()
            .await
            .masked(self.memory_dir_override.as_deref())
    }

    pub async fn update_config(
        &self,
        update: ConfigUpdateRequest,
    ) -> MemoryResult<MaskedMemoryConfig> {
        let mut guard = self.config.write().await;
        if self.draining() {
            return Err(MemoryError::Conflict("maintenance_active".into()));
        }
        let next = guard.apply_update(&update).map_err(MemoryError::Invalid)?;
        let (next_data_dir, _) = next.resolve_data_dir(self.memory_dir_override.as_deref());
        // Switch storage manager first so an invalid/unwritable directory fails before saving config
        let target_dir = next_data_dir.clone();
        self.with_storage(move |mgr| mgr.switch_data_dir(target_dir))
            .await?;
        next.save_private(&self.state_dir)
            .map_err(|err| MemoryError::Config(format!("failed to save memory config: {err}")))?;
        *guard = next;
        Ok(guard.masked(self.memory_dir_override.as_deref()))
    }

    pub async fn test_config(&self, req: ConfigTestRequest) -> MemoryResult<ConfigTestResponse> {
        let base = self.config.read().await.clone();
        let effective = match req.draft {
            Some(draft) => base.apply_update(&draft).map_err(MemoryError::Invalid)?,
            None => base,
        };
        let target = req.target.as_deref().unwrap_or("both").to_ascii_lowercase();
        let mut results = Vec::new();
        match target.as_str() {
            "llm" => {
                results.push(self.llm.test_llm(&effective.llm).await);
            }
            "embedding" => {
                results.push(self.llm.test_embedding(&effective.embedding).await);
            }
            "rerank" => results.push(self.llm.test_rerank(&effective.rerank).await),
            "enabled" => {
                if effective.llm.enabled {
                    results.push(self.llm.test_llm(&effective.llm).await);
                }
                if effective.embedding.enabled {
                    results.push(self.llm.test_embedding(&effective.embedding).await);
                }
                if effective.rerank.enabled {
                    results.push(self.llm.test_rerank(&effective.rerank).await);
                }
            }
            "both" => {
                results.push(self.llm.test_llm(&effective.llm).await);
                if effective.embedding.enabled || !effective.embedding.model.trim().is_empty() {
                    results.push(self.llm.test_embedding(&effective.embedding).await);
                }
            }
            _ => {
                return Err(MemoryError::Invalid(
                    "target must be llm, embedding, rerank, enabled or both".into(),
                ));
            }
        }
        let ok = !results.is_empty() && results.iter().all(|r| r.ok);
        Ok(ConfigTestResponse { ok, results })
    }

    async fn with_storage<T, F>(&self, f: F) -> MemoryResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut MemoryStorageManager) -> MemoryResult<T> + Send + 'static,
    {
        let storage = self.storage.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = storage
                .lock()
                .map_err(|_| MemoryError::External("memory storage mutex poisoned".into()))?;
            f(&mut guard)
        })
        .await
        .map_err(|err| MemoryError::External(format!("memory worker task failed: {err}")))?
    }

    async fn with_agent_storage<T, F>(
        &self,
        agent_id: &str,
        expected_gen: Option<u64>,
        f: F,
    ) -> MemoryResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut MemoryStorageManager) -> MemoryResult<T> + Send + 'static,
    {
        validate_agent_id_segment(agent_id).map_err(MemoryError::Invalid)?;
        let storage = self.storage.clone();
        let roster = self.roster.clone();
        let aid = agent_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut guard = storage
                .lock()
                .map_err(|_| MemoryError::External("memory storage mutex poisoned".into()))?;
            {
                let rg = roster
                    .read()
                    .map_err(|_| MemoryError::External("memory roster lock poisoned".into()))?;
                if rg.purged.contains(&aid) {
                    return Err(MemoryError::NotFound(format!(
                        "agent '{aid}' memory was purged"
                    )));
                }
                if let Some(expected) = expected_gen {
                    let current = rg.generations.get(&aid).copied().unwrap_or(0);
                    if current != expected {
                        return Err(MemoryError::NotFound(format!(
                            "agent '{aid}' memory generation invalidated by purge"
                        )));
                    }
                }
            }
            f(&mut guard)
        })
        .await
        .map_err(|err| MemoryError::External(format!("memory worker task failed: {err}")))?
    }

    async fn try_embed_one(&self, text: &str) -> (Option<EmbeddedVector>, Option<String>) {
        let emb_cfg = self.config.read().await.embedding.clone();
        if !emb_cfg.enabled {
            return (None, None);
        }
        match self.llm.embed_texts(&emb_cfg, &[text.to_owned()]).await {
            Ok(mut vecs) => match vecs.pop() {
                Some(v) => (Some((v, emb_cfg.model)), None),
                None => (None, Some("embedding API returned empty result".into())),
            },
            Err(err) => (None, Some(err.to_string())),
        }
    }

    async fn try_embed_batch(
        &self,
        texts: &[String],
    ) -> (Vec<Option<EmbeddedVector>>, Option<String>) {
        let emb_cfg = self.config.read().await.embedding.clone();
        if !emb_cfg.enabled || texts.is_empty() {
            return (vec![None; texts.len()], None);
        }
        match self.llm.embed_texts(&emb_cfg, texts).await {
            Ok(vecs) => {
                let model = emb_cfg.model;
                (
                    vecs.into_iter().map(|v| Some((v, model.clone()))).collect(),
                    None,
                )
            }
            Err(err) => (vec![None; texts.len()], Some(err.to_string())),
        }
    }

    pub async fn rebuild_embeddings(
        &self,
        request: EmbeddingRequest,
    ) -> MemoryResult<EmbeddingReport> {
        let limit = request.batch_limit()?;
        let agent = request
            .agent_id
            .as_deref()
            .map(|id| {
                validate_ai_agent_id(id).map_err(MemoryError::Invalid)?;
                self.agent_generation(id)
                    .map(|generation| (id.to_owned(), generation))
            })
            .transpose()?;
        let cfg = self.config.read().await;
        if !cfg.embedding.enabled {
            return Err(MemoryError::Config("Embedding API is disabled".into()));
        }
        let embedding = cfg.embedding.clone();
        let storage = cfg.storage.clone();
        let read_request = request.clone();
        let read_config = embedding.clone();
        let read = move |m: &mut MemoryStorageManager| read_request.load_batch(m, &read_config);
        let mut rows = match &agent {
            Some((id, generation)) => self.with_agent_storage(id, Some(*generation), read).await?,
            None => self.with_storage(read).await?,
        };
        drop(cfg);
        let done = rows.len() <= limit;
        rows.truncate(limit);
        let processed = rows.len();
        let next_after_id = rows.last().map_or(request.after_id, |r| r.0);
        let updated = if rows.is_empty() {
            0
        } else {
            // No storage or configuration locks during model calls.
            let inputs: Vec<_> = rows.iter().map(|(_, text)| text.clone()).collect();
            let vectors = self.llm.embed_texts(&embedding, &inputs).await?;
            let current = self.config.read().await;
            if current.embedding != embedding || current.storage != storage {
                return Err(MemoryError::Conflict(
                    "embedding or storage config changed during rebuild".into(),
                ));
            }
            let write = move |m: &mut MemoryStorageManager| {
                request.save_batch(m, &embedding.model, &rows, &vectors)
            };
            match &agent {
                Some((id, generation)) => {
                    self.with_agent_storage(id, Some(*generation), write)
                        .await?
                }
                None => self.with_storage(write).await?,
            }
        };
        Ok(EmbeddingReport {
            processed,
            updated,
            skipped: processed - updated,
            next_after_id,
            done,
        })
    }

    pub async fn stats(&self) -> MemoryResult<MemoryStats> {
        let (roster, purged) = {
            let guard = self
                .roster
                .read()
                .map_err(|_| MemoryError::External("memory roster lock poisoned".into()))?;
            (guard.active.clone(), guard.purged.clone())
        };
        let mut stats = self
            .with_storage(move |m| m.stats(&roster, &purged))
            .await?;
        if let Ok(counters) = self.work_stats.lock() {
            stats.work = *counters;
        }
        Ok(stats)
    }

    pub async fn purge_agent_memory(&self, agent_id: &str) -> MemoryResult<bool> {
        validate_ai_agent_id(agent_id).map_err(MemoryError::Invalid)?;
        {
            let mut guard = self
                .roster
                .write()
                .map_err(|_| MemoryError::External("memory roster lock poisoned".into()))?;
            guard.active.remove(agent_id);
            guard.purged.insert(agent_id.to_owned());
            let entry = guard.generations.entry(agent_id.to_owned()).or_insert(0);
            *entry += 1;
        }
        let aid = agent_id.to_owned();
        self.with_storage(move |m| m.purge_agent_memory(&aid)).await
    }

    pub async fn on_agent_hire(&self, agent_id: &str) -> MemoryResult<HireContextSummary> {
        validate_ai_agent_id(agent_id).map_err(MemoryError::Invalid)?;
        let expected_gen = self.agent_generation(agent_id)?;
        let in_roster = self.is_registered_agent(agent_id)?;
        let aid = agent_id.to_owned();
        self.with_agent_storage(agent_id, Some(expected_gen), move |m| {
            if !m.has_agent_db(&aid)? {
                m.append_log(
                    "agent_hire",
                    json!({"agent_id": aid, "has_existing_memory": false}),
                );
                return Ok(HireContextSummary {
                    agent_id: aid,
                    has_existing_memory: false,
                    l2_total: 0,
                    l3_total: 0,
                    skills_total: 0,
                    l2_memories: Vec::new(),
                    l3_memories: Vec::new(),
                    skills: Vec::new(),
                    formatted_prompt_context: String::new(),
                });
            }
            let store = m.agent_mut(&aid)?;
            let l2_memories = store.top_tier_memories(MemoryTier::L2, 20)?;
            let l3_memories = store.top_tier_memories(MemoryTier::L3, 20)?;
            let (skills, skills_total) = store.list_skills(20, 0)?;
            let (stats, _) = store.agent_stats(in_roster)?;
            let l2_total = stats.l2_count;
            let l3_total = stats.l3_count;

            let mut ctx = String::new();
            if !l3_memories.is_empty() {
                ctx.push_str("## Long-Term World Model (L3)\n");
                for item in &l3_memories {
                    ctx.push_str(&format!("- **{}**: {}\n", item.title, item.content));
                }
                ctx.push('\n');
            }
            if !l2_memories.is_empty() {
                ctx.push_str("## Working Policies & Experience (L2)\n");
                for item in &l2_memories {
                    ctx.push_str(&format!("- **{}**: {}\n", item.title, item.content));
                }
                ctx.push('\n');
            }
            if !skills.is_empty() {
                ctx.push_str("## Crystallized Skills\n");
                for skill in &skills {
                    ctx.push_str(&format!(
                        "- **{}** (`{}`): {}\n",
                        skill.name, skill.slug, skill.description
                    ));
                    if !skill.invocation_guide.is_empty() {
                        ctx.push_str(&format!("  - Guide: {}\n", skill.invocation_guide));
                    }
                    if !skill.procedure.is_empty() {
                        ctx.push_str(&format!("  - Steps: {}\n", skill.procedure.join(" -> ")));
                    }
                }
            }
            m.append_log(
                "agent_hire",
                json!({
                    "agent_id": aid,
                    "has_existing_memory": true,
                    "l2_total": l2_total,
                    "l3_total": l3_total,
                    "skills_total": skills_total,
                }),
            );
            Ok(HireContextSummary {
                agent_id: aid,
                has_existing_memory: true,
                l2_total,
                l3_total,
                skills_total,
                l2_memories,
                l3_memories,
                skills,
                formatted_prompt_context: ctx.trim_end().to_owned(),
            })
        })
        .await
    }

    pub async fn on_agent_fire(&self, agent_id: &str) -> MemoryResult<FireSummary> {
        validate_ai_agent_id(agent_id).map_err(MemoryError::Invalid)?;
        if let Err(err) = self.flush_captures().await {
            eprintln!(
                "memory capture flush failed before fire for {agent_id}: {}",
                err.code()
            );
        }
        let expected_gen = self.agent_generation(agent_id)?;
        let aid = agent_id.to_owned();
        let has_db = self
            .with_agent_storage(agent_id, Some(expected_gen), move |m| m.has_agent_db(&aid))
            .await?;
        if !has_db {
            return Ok(FireSummary {
                agent_id: agent_id.to_owned(),
                mode: "none".into(),
                tasks_summarized: 0,
                summarized_task_ids: Vec::new(),
                l1_consumed: 0,
                l2_created: 0,
                l2_consumed: 0,
                l3_created: 0,
                memory_preserved: true,
                warning: None,
            });
        }

        let cfg = self.config.read().await.clone();
        let preferred_mode = if cfg.llm.enabled { "llm" } else { "local" };
        let mut effective_mode = preferred_mode.to_owned();
        let mut warnings: Vec<String> = Vec::new();

        let aid_tasks = agent_id.to_owned();
        let open_tasks = self
            .with_agent_storage(agent_id, Some(expected_gen), move |m| {
                m.agent_mut(&aid_tasks)?.list_open_tasks(50)
            })
            .await?;

        let mut summarized_task_ids = Vec::new();
        for task in open_tasks {
            let aid_tr = agent_id.to_owned();
            let tid_tr = task.task_id.clone();
            let traces = self
                .with_agent_storage(agent_id, Some(expected_gen), move |m| {
                    m.agent_mut(&aid_tr)?.task_traces(&tid_tr, 100)
                })
                .await?;
            if traces.is_empty() {
                let aid_done = agent_id.to_owned();
                let tid_done = task.task_id.clone();
                self.with_agent_storage(agent_id, Some(expected_gen), move |m| {
                    let _ = m
                        .agent_mut(&aid_done)?
                        .mark_task_completed_empty(&tid_done)?;
                    Ok(())
                })
                .await?;
                continue;
            }
            match self
                .summarize_task(
                    agent_id.to_owned(),
                    task.task_id.clone(),
                    preferred_mode,
                    true,
                    true,
                )
                .await
            {
                Ok(out) => {
                    effective_mode = out.mode;
                    summarized_task_ids.push(task.task_id);
                }
                Err(MemoryError::External(err)) if preferred_mode == "llm" => {
                    warnings.push(format!("LLM task summary fallback to local: {err}"));
                    let out = self
                        .summarize_task(
                            agent_id.to_owned(),
                            task.task_id.clone(),
                            "local",
                            true,
                            true,
                        )
                        .await?;
                    effective_mode = out.mode;
                    summarized_task_ids.push(task.task_id);
                }
                Err(err) => return Err(err),
            }
        }

        let cons = match self
            .consolidate(agent_id.to_owned(), "all", preferred_mode, None)
            .await
        {
            Ok(rep) => rep,
            Err(MemoryError::External(err)) if preferred_mode == "llm" => {
                warnings.push(format!("LLM consolidation fallback to local: {err}"));
                let rep = self
                    .consolidate(agent_id.to_owned(), "all", "local", None)
                    .await?;
                effective_mode = rep.mode.clone();
                rep
            }
            Err(err) => return Err(err),
        };
        if !cons.mode.is_empty() {
            effective_mode = cons.mode.clone();
        }

        let summary = FireSummary {
            agent_id: agent_id.to_owned(),
            mode: effective_mode,
            tasks_summarized: summarized_task_ids.len(),
            summarized_task_ids,
            l1_consumed: cons.l1_consumed,
            l2_created: cons.l2_created.len(),
            l2_consumed: cons.l2_consumed,
            l3_created: cons.l3_created.len(),
            memory_preserved: true,
            warning: if warnings.is_empty() {
                None
            } else {
                Some(warnings.join("; "))
            },
        };
        let log_detail = serde_json::to_value(&summary).unwrap_or_else(|_| json!({}));
        let _ = self
            .with_storage(move |m| {
                m.append_log("agent_fire", log_detail);
                Ok(())
            })
            .await;
        Ok(summary)
    }

    pub async fn scheduler_status(&self) -> SchedulerStatus {
        let cfg = self.config.read().await.clone();
        let (runs, last_ms, summary) = self.scheduler_state.read().await.clone();
        SchedulerStatus {
            enabled: cfg.consolidation.scheduler_enabled,
            interval_secs: cfg.consolidation.scheduler_interval_secs,
            llm_enabled: cfg.llm.enabled,
            runs_completed: runs,
            last_run_ms: last_ms,
            last_summary: summary,
        }
    }

    pub fn spawn_scheduler(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let svc = self.clone();
        tokio::spawn(async move {
            loop {
                let interval_secs = svc
                    .config
                    .read()
                    .await
                    .consolidation
                    .scheduler_interval_secs
                    .max(5);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {
                        let cfg = svc.config.read().await.clone();
                        if cfg.consolidation.scheduler_enabled && cfg.llm.enabled {
                            let _ = svc.run_scheduler_pass(false).await;
                        }
                    }
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        })
    }

    pub async fn run_scheduler_pass(&self, allow_local: bool) -> MemoryResult<SchedulerRunReport> {
        let cfg = self.config.read().await.clone();
        let mode = if cfg.llm.enabled {
            "llm"
        } else if allow_local {
            "local"
        } else {
            let mut st = self.scheduler_state.write().await;
            st.0 += 1;
            st.1 = Some(now_ms());
            st.2 = "skipped: LLM API is disabled".into();
            return Ok(SchedulerRunReport {
                agents_checked: 0,
                consolidations_triggered: 0,
                details: Vec::new(),
                skipped_reason: Some("LLM API is disabled".into()),
            });
        };

        let stats = self.stats().await?;
        let mut details = Vec::new();
        for agent in &stats.agents {
            let need_l1 =
                agent.unconsolidated_l1 as usize >= cfg.consolidation.auto_l1_to_l2_threshold;
            let need_l2 =
                agent.unconsolidated_l2 as usize >= cfg.consolidation.auto_l2_to_l3_threshold;
            let dir = match (need_l1, need_l2) {
                (true, true) => Some("all"),
                (true, false) => Some("l1_to_l2"),
                (false, true) => Some("l2_to_l3"),
                (false, false) => None,
            };
            if let Some(direction) = dir {
                if let Ok(rep) = self
                    .consolidate(agent.agent_id.clone(), direction, mode, None)
                    .await
                {
                    details.push(rep);
                }
            }
        }
        let report = SchedulerRunReport {
            agents_checked: stats.agents.len(),
            consolidations_triggered: details.len(),
            details,
            skipped_reason: None,
        };
        let summary = format!(
            "checked {} agents, triggered {} consolidations ({mode})",
            report.agents_checked, report.consolidations_triggered
        );
        {
            let mut st = self.scheduler_state.write().await;
            st.0 += 1;
            st.1 = Some(now_ms());
            st.2 = summary.clone();
        }
        let log_payload = json!({
            "agents_checked": report.agents_checked,
            "consolidations_triggered": report.consolidations_triggered,
            "mode": mode,
        });
        let _ = self
            .with_storage(move |m| {
                m.append_log("scheduler_pass", log_payload);
                Ok(())
            })
            .await;
        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn add_memory(
        &self,
        agent_id: String,
        tier: MemoryTier,
        title: String,
        content: String,
        tags: Vec<String>,
        metadata: Value,
        session_id: Option<String>,
        task_id: Option<String>,
        request_id: Option<String>,
        importance: f64,
        source_ids: Vec<i64>,
        dedup_override: Option<bool>,
    ) -> MemoryResult<AddMemoryOutcome> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let expected_gen = self.agent_generation(&agent_id)?;
        let cfg = self.config.read().await.clone();
        let dedup_enabled =
            dedup_override.unwrap_or(cfg.consolidation.dedup_enabled) && request_id.is_none();

        // Stage 1: Exact content-hash deduplication (MemOS fast-path)
        if dedup_enabled {
            let aid = agent_id.clone();
            let t_clone = title.clone();
            let c_clone = content.clone();
            let exact = self
                .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                    m.agent_mut(&aid)?
                        .find_exact_duplicate(tier, &t_clone, &c_clone)
                })
                .await?;
            if let Some(existing) = exact {
                return Ok(AddMemoryOutcome {
                    memory: existing,
                    dedup_action: "duplicate".into(),
                    embedding_warning: None,
                });
            }
        }

        let embed_text = if title.trim().is_empty() {
            content.trim().to_owned()
        } else {
            format!("{}\n{}", title.trim(), content.trim())
        };
        let (embedding, warning) = self.try_embed_one(&embed_text).await;

        // Stage 2: Semantic similarity + LLM-in-the-loop Dedup Judge (DUPLICATE / UPDATE / NEW)
        if dedup_enabled && cfg.llm.enabled {
            let aid = agent_id.clone();
            let t_clone = title.clone();
            let c_clone = content.clone();
            let q_vec = embedding.clone();
            let threshold = cfg.consolidation.dedup_similarity_threshold;
            let similar = self
                .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                    m.agent_mut(&aid)?.find_similar_memories(
                        tier,
                        &t_clone,
                        &c_clone,
                        q_vec.as_ref(),
                        threshold,
                        3,
                    )
                })
                .await?;
            if !similar.is_empty() {
                if let Ok(decision) = self
                    .llm
                    .judge_dedup(&cfg.llm, &title, &content, &tags, &similar)
                    .await
                {
                    match decision {
                        DedupDecision::Duplicate { existing_id } => {
                            let existing = self.get_memory(agent_id.clone(), existing_id).await?;
                            let log_detail = json!({"agent_id": agent_id, "existing_id": existing_id, "action": "duplicate"});
                            let _ = self
                                .with_storage(move |m| {
                                    m.append_log("dedup_judge", log_detail);
                                    Ok(())
                                })
                                .await;
                            return Ok(AddMemoryOutcome {
                                memory: existing.item,
                                dedup_action: "duplicate".into(),
                                embedding_warning: warning,
                            });
                        }
                        DedupDecision::Update {
                            existing_id,
                            merged_title,
                            merged_content,
                            merged_tags,
                        } => {
                            let merged_text = if merged_title.trim().is_empty() {
                                merged_content.trim().to_owned()
                            } else {
                                format!("{}\n{}", merged_title.trim(), merged_content.trim())
                            };
                            let (merged_emb, emb_warn) = self.try_embed_one(&merged_text).await;
                            let aid = agent_id.clone();
                            let updated = self
                                .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                                    let store = m.agent_mut(&aid)?;
                                    if let Some((original, _)) = similar.iter().find(|(item, _)| item.id == existing_id) {
                                        store.check_memory_text(original)?;
                                    }
                                    let res = store.update_memory(
                                        existing_id,
                                        UpdateMemoryInput {
                                            title: Some(merged_title),
                                            content: Some(merged_content),
                                            tags: Some(merged_tags),
                                            metadata: None,
                                            importance: None,
                                            status: None,
                                            embedding: merged_emb,
                                        },
                                    )?;
                                    m.append_log(
                                        "dedup_judge",
                                        json!({"agent_id": aid, "existing_id": existing_id, "action": "updated"}),
                                    );
                                    Ok(res)
                                })
                                .await?;
                            return Ok(AddMemoryOutcome {
                                memory: updated,
                                dedup_action: "updated".into(),
                                embedding_warning: emb_warn.or(warning),
                            });
                        }
                        DedupDecision::New => {}
                    }
                }
            }
        }

        let aid = agent_id.clone();
        let item = self
            .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                m.agent_mut(&aid)?.add_memory(NewMemory {
                    agent_id: aid.clone(),
                    tier,
                    title,
                    content,
                    tags,
                    metadata,
                    session_id,
                    task_id,
                    request_id,
                    importance,
                    source_ids,
                    embedding,
                })
            })
            .await?;
        Ok(AddMemoryOutcome {
            memory: item,
            dedup_action: "created".into(),
            embedding_warning: warning,
        })
    }

    pub async fn add_messages(
        &self,
        agent_id: String,
        session_id: String,
        explicit_task_id: Option<String>,
        messages: Vec<ConversationMessage>,
        tags: Vec<String>,
        new_task: bool,
    ) -> MemoryResult<AddMessagesOutcome> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let expected_gen = self.agent_generation(&agent_id)?;
        if messages.is_empty() {
            return Err(MemoryError::Invalid("messages must not be empty".into()));
        }
        let ingested_count = messages.len();
        let mut lines = Vec::with_capacity(ingested_count);
        for msg in &messages {
            let role = msg.role.trim();
            let text = msg.content.trim();
            if !text.is_empty() {
                lines.push(format!("[{role}] {text}"));
            }
        }
        if lines.is_empty() {
            return Err(MemoryError::Invalid(
                "messages contain no non-empty content".into(),
            ));
        }
        let content = lines.join("\n");
        let subject = messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| m.content.trim().to_owned())
            .unwrap_or_default();
        let mut trace = json!({
            "source":"messages", "turn_messages":ingested_count,
            "action":automatic::clean(&subject,1024),
            "observation":messages.iter().rev().find(|m|m.role=="assistant").map(|m|automatic::clean(&m.content,1536)),
            "reflection":messages.iter().rev().find(|m|m.role=="reflection").map(|m|automatic::clean(&m.content,512)),
            "steps":messages.iter().take(16).map(|m|json!({"role":automatic::clean(&m.role,32),"observation":automatic::clean(&m.content,100)})).collect::<Vec<_>>(),
            "omitted_steps":messages.len().saturating_sub(16),
        });
        let idle_gap_mins = self.config.read().await.consolidation.task_idle_gap_mins;
        let aid = agent_id.clone();
        let sess = session_id.clone();
        let explicit = explicit_task_id.clone();
        let (task_id, is_new_task) = self
            .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                m.agent_mut(&aid)?.resolve_message_task(
                    &sess,
                    explicit.as_deref(),
                    idle_gap_mins,
                    new_task,
                    &subject,
                )
            })
            .await?;

        trace["episode_id"] = json!(task_id);
        let title = format!("Conversation turn ({session_id} / {task_id})");
        let outcome = self
            .add_memory(
                agent_id.clone(),
                MemoryTier::L1,
                title,
                content,
                tags,
                trace,
                Some(session_id.clone()),
                Some(task_id.clone()),
                None,
                0.55,
                Vec::new(),
                // Repeated actions are distinct steps, including across episodes.
                Some(false),
            )
            .await?;

        let aid_inc = agent_id.clone();
        let tid_inc = task_id.clone();
        self.with_agent_storage(&agent_id, Some(expected_gen), move |m| {
            m.agent_mut(&aid_inc)?
                .increment_task_messages(&tid_inc, ingested_count as i64)
        })
        .await?;

        Ok(AddMessagesOutcome {
            agent_id,
            session_id,
            task_id,
            is_new_task,
            ingested_count,
            memory: outcome.memory,
            dedup_action: outcome.dedup_action,
        })
    }

    pub async fn list_tasks(
        &self,
        agent_id: String,
        limit: usize,
        offset: usize,
    ) -> MemoryResult<(Vec<TaskRecord>, i64)> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, None, move |m| {
            m.agent_mut(&aid)?.list_tasks(limit, offset)
        })
        .await
    }

    pub async fn summarize_task(
        &self,
        agent_id: String,
        task_id: String,
        mode: &str,
        promote_to_l2: bool,
        mark_completed: bool,
    ) -> MemoryResult<TaskSummarizeOutcome> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let expected_gen = self.agent_generation(&agent_id)?;
        let mode = mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "auto" | "llm" | "local") {
            return Err(MemoryError::Invalid(
                "mode must be 'auto', 'llm', or 'local'".into(),
            ));
        }
        let cfg = self.config.read().await.clone();
        let use_llm = match mode.as_str() {
            "local" => false,
            "llm" | "auto" => {
                if !cfg.llm.enabled {
                    return Err(MemoryError::Config(
                        "LLM API is not enabled. Enable it in agent-memory-tui or pass mode='local'".into(),
                    ));
                }
                true
            }
            _ => unreachable!(),
        };

        let aid = agent_id.clone();
        let tid = task_id.clone();
        let traces = self
            .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                m.agent_mut(&aid)?.task_traces(&tid, 100)
            })
            .await?;
        if traces.is_empty() {
            return Err(MemoryError::NotFound(format!(
                "no traces found for task '{task_id}'"
            )));
        }

        let draft = if use_llm {
            self.llm.summarize_task(&cfg.llm, &task_id, &traces).await?
        } else {
            local_task_summary(&task_id, &traces)
        };

        let aid_up = agent_id.clone();
        let tid_up = task_id.clone();
        let d_clone = draft.clone();
        let task = self
            .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                m.agent_mut(&aid_up)?.update_task_summary(
                    &tid_up,
                    &d_clone.title,
                    &d_clone.goal,
                    &d_clone.summary,
                    &d_clone.key_steps,
                    &d_clone.outcome,
                    &d_clone.artifacts,
                    mark_completed,
                )
            })
            .await?;

        let promoted_l2 = if promote_to_l2 {
            let src_ids: Vec<i64> = traces.iter().map(|t| t.id).collect();
            let l2_content = format!(
                "Goal: {}\nSummary: {}\nSteps: {}\nOutcome: {}",
                draft.goal,
                draft.summary,
                draft.key_steps.join(" -> "),
                draft.outcome
            );
            let out = self
                .add_memory(
                    agent_id,
                    MemoryTier::L2,
                    draft.title,
                    l2_content,
                    draft.tags,
                    json!({"task_id": task_id, "artifacts": draft.artifacts}),
                    Some(task.session_id.clone()),
                    Some(task_id),
                    None,
                    0.8,
                    src_ids,
                    Some(false),
                )
                .await?;
            Some(out.memory)
        } else {
            None
        };

        Ok(TaskSummarizeOutcome {
            task,
            mode: if use_llm {
                "llm".into()
            } else {
                "local".into()
            },
            promoted_l2,
        })
    }

    pub async fn list_memories(
        &self,
        agent_id: String,
        tier: Option<MemoryTier>,
        status: Option<MemoryStatus>,
        query: Option<String>,
        limit: usize,
        offset: usize,
    ) -> MemoryResult<(Vec<MemoryItem>, i64)> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, None, move |m| {
            m.agent_mut(&aid)?
                .list_memories(tier, status, query.as_deref(), limit, offset)
        })
        .await
    }

    pub async fn get_memory(&self, agent_id: String, id: i64) -> MemoryResult<MemoryDetail> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, None, move |m| m.agent_mut(&aid)?.get_memory(id))
            .await
    }

    pub async fn update_memory(
        &self,
        agent_id: String,
        id: i64,
        mut input: UpdateMemoryInput,
    ) -> MemoryResult<MemoryItem> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let expected_gen = self.agent_generation(&agent_id)?;
        let original = if input.content.is_some() || input.title.is_some() {
            let existing = self.get_memory(agent_id.clone(), id).await?;
            let next_title = input
                .title
                .as_deref()
                .unwrap_or(&existing.item.title)
                .trim();
            let next_content = input
                .content
                .as_deref()
                .unwrap_or(&existing.item.content)
                .trim();
            let embed_text = if next_title.is_empty() {
                next_content.to_owned()
            } else {
                format!("{next_title}\n{next_content}")
            };
            let (emb, _) = self.try_embed_one(&embed_text).await;
            input.embedding = emb;
            Some(existing.item)
        } else {
            None
        };
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, Some(expected_gen), move |m| {
            let store = m.agent_mut(&aid)?;
            if let Some(item) = original {
                store.check_memory_text(&item)?;
            }
            store.update_memory(id, input)
        })
        .await
    }

    pub async fn delete_memory(&self, agent_id: String, id: i64) -> MemoryResult<bool> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, None, move |m| {
            m.agent_mut(&aid)?.delete_memory(id)
        })
        .await
    }

    pub async fn feedback_memory(
        &self,
        agent_id: String,
        id: i64,
        kind: FeedbackKind,
        comment: String,
        mut updated_content: Option<String>,
        use_llm: bool,
    ) -> MemoryResult<MemoryDetail> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let expected_gen = self.agent_generation(&agent_id)?;
        let existing = self.get_memory(agent_id.clone(), id).await?;
        if kind == FeedbackKind::Correct
            && updated_content
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && !comment.trim().is_empty()
            && use_llm
        {
            let llm_cfg = self.config.read().await.llm.clone();
            if llm_cfg.enabled {
                let refined = self
                    .llm
                    .refine_memory_with_feedback(&llm_cfg, &existing.item, &comment)
                    .await?;
                updated_content = Some(refined);
            }
        }
        let updated_embedding = if let Some(content) = updated_content
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let text = if existing.item.title.is_empty() {
                content.to_owned()
            } else {
                format!("{}\n{}", existing.item.title, content)
            };
            self.try_embed_one(&text).await.0
        } else {
            None
        };
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, Some(expected_gen), move |m| {
            let store = m.agent_mut(&aid)?;
            if updated_content.is_some() {
                store.check_memory_text(&existing.item)?;
            }
            store.apply_feedback(id, kind, &comment, updated_content, updated_embedding)
        })
        .await
    }

    pub async fn consolidate(
        &self,
        agent_id: String,
        direction: &str,
        mode: &str,
        max_items: Option<usize>,
    ) -> MemoryResult<ConsolidationReport> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let expected_gen = self.agent_generation(&agent_id)?;
        let direction = direction.trim().to_ascii_lowercase();
        if !matches!(direction.as_str(), "l1_to_l2" | "l2_to_l3" | "all") {
            return Err(MemoryError::Invalid(
                "direction must be 'l1_to_l2', 'l2_to_l3', or 'all'".into(),
            ));
        }
        let mode = mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "auto" | "llm" | "local") {
            return Err(MemoryError::Invalid(
                "mode must be 'auto', 'llm', or 'local'".into(),
            ));
        }
        let cfg = self.config.read().await.clone();
        let use_llm = match mode.as_str() {
            "local" => false,
            "llm" | "auto" => {
                if !cfg.llm.enabled {
                    return Err(MemoryError::Config(
                        "LLM API is not enabled. Configure it in agent-memory-tui or PUT /api/v1/config (or pass mode='local' for heuristic consolidation)".into(),
                    ));
                }
                true
            }
            _ => unreachable!(),
        };
        let batch_limit = max_items
            .unwrap_or(cfg.consolidation.max_l1_per_batch)
            .clamp(1, 200);

        let mut report = ConsolidationReport {
            agent_id: agent_id.clone(),
            direction: direction.clone(),
            mode: if use_llm {
                "llm".into()
            } else {
                "local".into()
            },
            l1_consumed: 0,
            l2_created: Vec::new(),
            l2_consumed: 0,
            l3_created: Vec::new(),
        };

        if matches!(direction.as_str(), "l1_to_l2" | "all") {
            let aid = agent_id.clone();
            let traces = self
                .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                    m.agent_mut(&aid)?
                        .unconsolidated_memories(MemoryTier::L1, batch_limit)
                })
                .await?;
            if !traces.is_empty() {
                let distilled = if use_llm {
                    self.llm.consolidate_l1_to_l2(&cfg.llm, &traces).await?
                } else {
                    local_distill(&traces, MemoryTier::L2)
                };
                report.l1_consumed = traces.len();
                for d in distilled {
                    let src_ids = d.source_ids.clone();
                    let created = self
                        .add_memory(
                            agent_id.clone(),
                            MemoryTier::L2,
                            d.title,
                            d.content,
                            d.tags,
                            json!({"consolidated_by": report.mode, "source_tier": "l1"}),
                            None,
                            None,
                            None,
                            d.importance,
                            src_ids.clone(),
                            Some(false),
                        )
                        .await?
                        .memory;
                    let aid_mark = agent_id.clone();
                    let target_id = created.id;
                    self.with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                        m.agent_mut(&aid_mark)?
                            .mark_consolidated(&src_ids, target_id)
                    })
                    .await?;
                    report.l2_created.push(created);
                }
            }
        }

        if matches!(direction.as_str(), "l2_to_l3" | "all") {
            let aid = agent_id.clone();
            let policies = self
                .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                    m.agent_mut(&aid)?
                        .unconsolidated_memories(MemoryTier::L2, batch_limit)
                })
                .await?;
            if !policies.is_empty() {
                let distilled = if use_llm {
                    self.llm.consolidate_l2_to_l3(&cfg.llm, &policies).await?
                } else {
                    local_distill(&policies, MemoryTier::L3)
                };
                report.l2_consumed = policies.len();
                for d in distilled {
                    let src_ids = d.source_ids.clone();
                    let created = self
                        .add_memory(
                            agent_id.clone(),
                            MemoryTier::L3,
                            d.title,
                            d.content,
                            d.tags,
                            json!({"consolidated_by": report.mode, "source_tier": "l2"}),
                            None,
                            None,
                            None,
                            d.importance,
                            src_ids.clone(),
                            Some(false),
                        )
                        .await?
                        .memory;
                    let aid_mark = agent_id.clone();
                    let target_id = created.id;
                    self.with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                        m.agent_mut(&aid_mark)?
                            .mark_consolidated(&src_ids, target_id)
                    })
                    .await?;
                    report.l3_created.push(created);
                }
            }
        }

        let log_payload = json!({
            "agent_id": report.agent_id,
            "direction": report.direction,
            "mode": report.mode,
            "l1_consumed": report.l1_consumed,
            "l2_created": report.l2_created.len(),
            "l2_consumed": report.l2_consumed,
            "l3_created": report.l3_created.len(),
        });
        let _ = self
            .with_storage(move |m| {
                m.append_log("consolidate", log_payload);
                Ok(())
            })
            .await;

        Ok(report)
    }

    pub async fn crystallize_skills(
        &self,
        agent_id: String,
        mode: &str,
        max_sources: Option<usize>,
    ) -> MemoryResult<SkillCrystallizeReport> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let expected_gen = self.agent_generation(&agent_id)?;
        let mode = mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "auto" | "llm" | "local") {
            return Err(MemoryError::Invalid(
                "mode must be 'auto', 'llm', or 'local'".into(),
            ));
        }
        let cfg = self.config.read().await.clone();
        let use_llm = match mode.as_str() {
            "local" => false,
            "llm" | "auto" => {
                if !cfg.llm.enabled {
                    return Err(MemoryError::Config(
                        "LLM API is not enabled. Enable it in agent-memory-tui or pass mode='local'".into(),
                    ));
                }
                true
            }
            _ => unreachable!(),
        };

        let limit = max_sources.unwrap_or(20).clamp(1, 100);
        let aid = agent_id.clone();
        let sources = self
            .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                m.agent_mut(&aid)?.high_tier_memories_for_skills(limit)
            })
            .await?;
        if sources.is_empty() {
            return Ok(SkillCrystallizeReport {
                agent_id,
                mode: if use_llm {
                    "llm".into()
                } else {
                    "local".into()
                },
                source_memories_used: 0,
                skills: Vec::new(),
            });
        }

        let drafts = if use_llm {
            self.llm.crystallize_skills(&cfg.llm, &sources).await?
        } else {
            local_crystallize_skills(&sources)
        };

        let mut saved_skills = Vec::with_capacity(drafts.len());
        for draft in drafts {
            let embed_text = format!(
                "{}\n{}\n{}",
                draft.name.trim(),
                draft.description.trim(),
                draft.invocation_guide.trim()
            );
            let (emb, _) = self.try_embed_one(&embed_text).await;
            let aid_s = agent_id.clone();
            let skill = self
                .with_agent_storage(&agent_id, Some(expected_gen), move |m| {
                    m.agent_mut(&aid_s)?.upsert_skill(UpsertSkillInput {
                        slug: draft.slug,
                        name: draft.name,
                        description: draft.description,
                        invocation_guide: draft.invocation_guide,
                        procedure: draft.procedure,
                        tags: draft.tags,
                        source_memory_ids: draft.source_memory_ids,
                        quality_score: draft.quality_score,
                        embedding: emb,
                    })
                })
                .await?;
            saved_skills.push(skill);
        }

        let log_payload = json!({
            "agent_id": agent_id,
            "mode": if use_llm { "llm" } else { "local" },
            "skills_created": saved_skills.len(),
        });
        let _ = self
            .with_storage(move |m| {
                m.append_log("skill_crystallize", log_payload);
                Ok(())
            })
            .await;

        Ok(SkillCrystallizeReport {
            agent_id,
            mode: if use_llm {
                "llm".into()
            } else {
                "local".into()
            },
            source_memories_used: sources.len(),
            skills: saved_skills,
        })
    }

    pub async fn list_skills(
        &self,
        agent_id: String,
        limit: usize,
        offset: usize,
    ) -> MemoryResult<(Vec<SkillItem>, i64)> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, None, move |m| {
            m.agent_mut(&aid)?.list_skills(limit, offset)
        })
        .await
    }

    pub async fn get_skill(&self, agent_id: String, slug: String) -> MemoryResult<SkillItem> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, None, move |m| {
            m.agent_mut(&aid)?.get_skill(&slug)
        })
        .await
    }

    pub async fn record_skill_use(
        &self,
        agent_id: String,
        slug: String,
        request_id: String,
    ) -> MemoryResult<SkillItem> {
        validate_ai_agent_id(&agent_id).map_err(MemoryError::Invalid)?;
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, None, move |m| {
            m.agent_mut(&aid)?.record_skill_use(&slug, &request_id)
        })
        .await
    }

    pub async fn delete_skill(&self, agent_id: String, slug: String) -> MemoryResult<bool> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        let aid = agent_id.clone();
        self.with_agent_storage(&agent_id, None, move |m| {
            m.agent_mut(&aid)?.delete_skill(&slug)
        })
        .await
    }

    pub async fn upsert_kb_document(
        &self,
        input: UpsertKbDocument,
    ) -> MemoryResult<(KbDocumentDetail, Option<String>)> {
        let chunks = chunk_text(&input.content, 800, 120);
        if chunks.is_empty() {
            return Err(MemoryError::Invalid("content must not be empty".into()));
        }
        let embed_inputs: Vec<String> = chunks
            .iter()
            .map(|c| format!("{}\n{}", input.title.trim(), c))
            .collect();
        let (embeddings, warning) = self.try_embed_batch(&embed_inputs).await;
        let combined: Vec<ChunkWithEmbedding> = chunks.into_iter().zip(embeddings).collect();
        let detail = self
            .with_storage(move |m| m.kb_mut().upsert_document(input, combined))
            .await?;
        Ok((detail, warning))
    }

    pub async fn list_kb_documents(
        &self,
        tag: Option<String>,
        query: Option<String>,
        limit: usize,
        offset: usize,
    ) -> MemoryResult<(Vec<KbDocument>, i64)> {
        self.with_storage(move |m| {
            m.kb()
                .list_documents(tag.as_deref(), query.as_deref(), limit, offset)
        })
        .await
    }

    pub async fn get_kb_document(&self, doc_id: String) -> MemoryResult<KbDocumentDetail> {
        self.with_storage(move |m| m.kb().get_document(&doc_id))
            .await
    }

    pub async fn delete_kb_document(&self, doc_id: String) -> MemoryResult<bool> {
        self.with_storage(move |m| m.kb_mut().delete_document(&doc_id))
            .await
    }

    pub async fn search(&self, req: SearchRequest) -> MemoryResult<SearchResponse> {
        let query = req.query.trim().to_owned();
        if query.is_empty() {
            return Err(MemoryError::Invalid("query must not be empty".into()));
        }
        let scopes: Vec<String> = if req.scopes.is_empty() {
            if req.agent_id.is_some() {
                vec![
                    "skill".into(),
                    "l1".into(),
                    "l2".into(),
                    "l3".into(),
                    "kb".into(),
                ]
            } else {
                vec!["kb".into()]
            }
        } else {
            req.scopes
                .iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .collect()
        };

        let mut tiers = Vec::new();
        let mut include_skills = false;
        let mut include_kb = false;
        for scope in &scopes {
            match scope.as_str() {
                "skill" => include_skills = true,
                "l1" => tiers.push(MemoryTier::L1),
                "l2" => tiers.push(MemoryTier::L2),
                "l3" => tiers.push(MemoryTier::L3),
                "kb" => include_kb = true,
                other => {
                    return Err(MemoryError::Invalid(format!(
                        "invalid search scope '{other}'; expected skill, l1, l2, l3, or kb"
                    )));
                }
            }
        }
        if (!tiers.is_empty() || include_skills) && req.agent_id.is_none() {
            return Err(MemoryError::Invalid(
                "agent_id is required when searching skill, l1, l2, or l3".into(),
            ));
        }
        if let Some(ref aid) = req.agent_id {
            validate_agent_id_segment(aid).map_err(MemoryError::Invalid)?;
        }

        let expected_gen = match req.agent_id.as_deref() {
            Some(aid) => Some((aid.to_owned(), self.agent_generation(aid)?)),
            None => None,
        };
        let (q_vec, emb_warning) = self.try_embed_one(&query).await;
        let embedding_used = q_vec.is_some();
        let cfg = self.config.read().await.consolidation.clone();
        let limit = req.limit.unwrap_or(10).clamp(1, 50);
        let agent_id = req.agent_id.clone();
        let tags = if req.tags.is_empty() {
            None
        } else {
            Some(req.tags.clone())
        };
        let query_clone = query.clone();
        let mmr_lambda = cfg.mmr_lambda;
        let hits = match expected_gen {
            Some((aid, gen_val)) if !tiers.is_empty() || include_skills => {
                self.with_agent_storage(&aid, Some(gen_val), move |m| {
                    m.hybrid_search(
                        agent_id.as_deref(),
                        &query_clone,
                        q_vec.as_ref(),
                        &tiers,
                        include_skills,
                        include_kb,
                        tags.as_deref(),
                        limit,
                        cfg.rrf_k,
                        cfg.recency_decay_days,
                        mmr_lambda,
                    )
                })
                .await?
            }
            _ => {
                self.with_storage(move |m| {
                    m.hybrid_search(
                        agent_id.as_deref(),
                        &query_clone,
                        q_vec.as_ref(),
                        &tiers,
                        include_skills,
                        include_kb,
                        tags.as_deref(),
                        limit,
                        cfg.rrf_k,
                        cfg.recency_decay_days,
                        mmr_lambda,
                    )
                })
                .await?
            }
        };

        Ok(SearchResponse {
            query,
            scopes,
            embedding_used,
            mmr_lambda,
            embedding_warning: emb_warning,
            hits,
        })
    }

    pub async fn execute_agent_op(&self, agent_id: &str, req: &Value) -> MemoryResult<Value> {
        validate_ai_agent_id(agent_id).map_err(MemoryError::Invalid)?;
        if !self.is_registered_agent(agent_id)? {
            return Err(MemoryError::NotFound(format!(
                "agent '{agent_id}' is not registered in active roster"
            )));
        }
        match req["op"].as_str() {
            Some("memory_add") => {
                let tier = match req.get("tier").and_then(Value::as_str) {
                    Some(t) => MemoryTier::parse(t)?,
                    None => MemoryTier::L1,
                };
                let content = req["content"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("content string is required".into()))?
                    .to_owned();
                let title = req
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let tags = parse_string_array(req.get("tags"), "tags")?;
                let metadata = req.get("metadata").cloned().unwrap_or_else(|| json!({}));
                let session_id = req
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let task_id = req
                    .get("task_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let request_id = req
                    .get("request_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let importance = req
                    .get("importance")
                    .map(|v| {
                        v.as_f64().ok_or_else(|| {
                            MemoryError::Invalid("importance must be a number".into())
                        })
                    })
                    .transpose()?
                    .unwrap_or(0.5);
                let source_ids = parse_i64_array(req.get("source_ids"), "source_ids")?;
                let dedup = req.get("dedup").and_then(Value::as_bool);
                let outcome = self
                    .add_memory(
                        agent_id.to_owned(),
                        tier,
                        title,
                        content,
                        tags,
                        metadata,
                        session_id,
                        task_id,
                        request_id,
                        importance,
                        source_ids,
                        dedup,
                    )
                    .await?;
                Ok(serde_json::to_value(outcome).unwrap_or_else(|_| json!({})))
            }
            Some("memory_add_messages") => {
                let session_id = req
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_owned();
                let task_id = req
                    .get("task_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let new_task = req
                    .get("new_task")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tags = parse_string_array(req.get("tags"), "tags")?;
                let raw_msgs = req["messages"]
                    .as_array()
                    .ok_or_else(|| MemoryError::Invalid("messages array is required".into()))?;
                let mut messages = Vec::with_capacity(raw_msgs.len());
                for m in raw_msgs {
                    let role = m["role"].as_str().ok_or_else(|| {
                        MemoryError::Invalid("message.role must be a string".into())
                    })?;
                    let content = m["content"].as_str().ok_or_else(|| {
                        MemoryError::Invalid("message.content must be a string".into())
                    })?;
                    messages.push(ConversationMessage {
                        role: role.to_owned(),
                        content: content.to_owned(),
                    });
                }
                let outcome = self
                    .add_messages(
                        agent_id.to_owned(),
                        session_id,
                        task_id,
                        messages,
                        tags,
                        new_task,
                    )
                    .await?;
                Ok(serde_json::to_value(outcome).unwrap_or_else(|_| json!({})))
            }
            Some("memory_search") => {
                let query = req["query"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("query string is required".into()))?
                    .to_owned();
                let scopes = parse_string_array(req.get("scopes"), "scopes")?;
                let tags = parse_string_array(req.get("tags"), "tags")?;
                let limit = req
                    .get("limit")
                    .map(|v| {
                        v.as_u64()
                            .map(|n| n as usize)
                            .ok_or_else(|| MemoryError::Invalid("limit must be an integer".into()))
                    })
                    .transpose()?;
                let result = self
                    .search(SearchRequest {
                        agent_id: Some(agent_id.to_owned()),
                        query,
                        scopes,
                        tags,
                        limit,
                    })
                    .await?;
                Ok(serde_json::to_value(result).unwrap_or_else(|_| json!({})))
            }
            Some("memory_list") => {
                let tier = req
                    .get("tier")
                    .and_then(Value::as_str)
                    .map(MemoryTier::parse)
                    .transpose()?;
                let status = req
                    .get("status")
                    .and_then(Value::as_str)
                    .map(MemoryStatus::parse)
                    .transpose()?;
                let query = req.get("query").and_then(Value::as_str).map(str::to_owned);
                let limit = req
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(20);
                let offset = req
                    .get("offset")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(0);
                let (memories, total) = self
                    .list_memories(agent_id.to_owned(), tier, status, query, limit, offset)
                    .await?;
                Ok(json!({"agent_id": agent_id, "total": total, "memories": memories}))
            }
            Some("memory_get") => {
                let id = req["id"]
                    .as_i64()
                    .ok_or_else(|| MemoryError::Invalid("id integer is required".into()))?;
                let detail = self.get_memory(agent_id.to_owned(), id).await?;
                Ok(serde_json::to_value(detail).unwrap_or_else(|_| json!({})))
            }
            Some("memory_feedback") => {
                let id = req["id"]
                    .as_i64()
                    .ok_or_else(|| MemoryError::Invalid("id integer is required".into()))?;
                let kind = FeedbackKind::parse(
                    req["kind"]
                        .as_str()
                        .ok_or_else(|| MemoryError::Invalid("kind string is required".into()))?,
                )?;
                let comment = req
                    .get("comment")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let updated_content = req
                    .get("updated_content")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let use_llm = req.get("use_llm").and_then(Value::as_bool).unwrap_or(true);
                let detail = self
                    .feedback_memory(
                        agent_id.to_owned(),
                        id,
                        kind,
                        comment,
                        updated_content,
                        use_llm,
                    )
                    .await?;
                Ok(serde_json::to_value(detail).unwrap_or_else(|_| json!({})))
            }
            Some("memory_delete") => {
                let id = req["id"]
                    .as_i64()
                    .ok_or_else(|| MemoryError::Invalid("id integer is required".into()))?;
                self.delete_memory(agent_id.to_owned(), id).await?;
                Ok(json!({"deleted_id": id}))
            }
            Some("memory_consolidate") => {
                let direction = req
                    .get("direction")
                    .and_then(Value::as_str)
                    .unwrap_or("all");
                let mode = req.get("mode").and_then(Value::as_str).unwrap_or("auto");
                let max_items = req
                    .get("max_items")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                let report = self
                    .consolidate(agent_id.to_owned(), direction, mode, max_items)
                    .await?;
                Ok(serde_json::to_value(report).unwrap_or_else(|_| json!({})))
            }
            Some("task_list") => {
                if let Some(task) = req.get("task_id").and_then(Value::as_str) {
                    let page = self
                        .episode_page(
                            agent_id.to_owned(),
                            task.to_owned(),
                            req.get("after_id").and_then(Value::as_i64).unwrap_or(0),
                            req.get("limit")
                                .and_then(Value::as_u64)
                                .unwrap_or(10)
                                .min(20) as usize,
                        )
                        .await?;
                    return Ok(json!(page));
                }
                let limit = req
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(20);
                let offset = req
                    .get("offset")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(0);
                let (tasks, total) = self.list_tasks(agent_id.to_owned(), limit, offset).await?;
                Ok(json!({"agent_id": agent_id, "total": total, "tasks": tasks}))
            }
            Some("task_summarize") => {
                let task_id = req["task_id"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("task_id string is required".into()))?
                    .to_owned();
                let mode = req.get("mode").and_then(Value::as_str).unwrap_or("auto");
                let promote_to_l2 = req
                    .get("promote_to_l2")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let mark_completed = req
                    .get("mark_completed")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let out = self
                    .summarize_task(
                        agent_id.to_owned(),
                        task_id,
                        mode,
                        promote_to_l2,
                        mark_completed,
                    )
                    .await?;
                Ok(serde_json::to_value(out).unwrap_or_else(|_| json!({})))
            }
            Some("skill_crystallize") => {
                let mode = req.get("mode").and_then(Value::as_str).unwrap_or("auto");
                let max_sources = req
                    .get("max_sources")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                let report = self
                    .crystallize_skills(agent_id.to_owned(), mode, max_sources)
                    .await?;
                Ok(serde_json::to_value(report).unwrap_or_else(|_| json!({})))
            }
            Some("skill_list") => {
                let limit = req
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(20);
                let offset = req
                    .get("offset")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(0);
                let (skills, total) = self.list_skills(agent_id.to_owned(), limit, offset).await?;
                Ok(json!({"agent_id": agent_id, "total": total, "skills": skills}))
            }
            Some("skill_get") => {
                let slug = req["slug"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("slug string is required".into()))?
                    .to_owned();
                let skill = self.get_skill(agent_id.to_owned(), slug).await?;
                Ok(json!({"skill": skill}))
            }
            Some("skill_delete") => {
                let slug = req["slug"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("slug string is required".into()))?
                    .to_owned();
                self.delete_skill(agent_id.to_owned(), slug.clone()).await?;
                Ok(json!({"deleted_slug": slug}))
            }
            Some("kb_upsert") => {
                let title = req["title"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("title string is required".into()))?
                    .to_owned();
                let content = req["content"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("content string is required".into()))?
                    .to_owned();
                let doc_id = req.get("doc_id").and_then(Value::as_str).map(str::to_owned);
                let source = req
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let tags = parse_string_array(req.get("tags"), "tags")?;
                let metadata = req.get("metadata").cloned().unwrap_or_else(|| json!({}));
                let (detail, warning) = self
                    .upsert_kb_document(UpsertKbDocument {
                        doc_id,
                        title,
                        source,
                        content,
                        tags,
                        metadata,
                        created_by: agent_id.to_owned(),
                    })
                    .await?;
                let mut out =
                    json!({"document": detail.document, "chunk_count": detail.chunks.len()});
                if let Some(w) = warning {
                    out["embedding_warning"] = w.into();
                }
                Ok(out)
            }
            Some("kb_search") => {
                let query = req["query"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("query string is required".into()))?
                    .to_owned();
                let tags = parse_string_array(req.get("tags"), "tags")?;
                let limit = req.get("limit").and_then(Value::as_u64).map(|n| n as usize);
                let result = self
                    .search(SearchRequest {
                        agent_id: None,
                        query,
                        scopes: vec!["kb".into()],
                        tags,
                        limit,
                    })
                    .await?;
                Ok(serde_json::to_value(result).unwrap_or_else(|_| json!({})))
            }
            Some("kb_list") => {
                let tag = req.get("tag").and_then(Value::as_str).map(str::to_owned);
                let query = req.get("query").and_then(Value::as_str).map(str::to_owned);
                let limit = req
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(20);
                let offset = req
                    .get("offset")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(0);
                let (documents, total) = self.list_kb_documents(tag, query, limit, offset).await?;
                Ok(json!({"total": total, "documents": documents}))
            }
            Some("kb_get") => {
                let doc_id = req["doc_id"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("doc_id string is required".into()))?
                    .to_owned();
                let detail = self.get_kb_document(doc_id).await?;
                Ok(serde_json::to_value(detail).unwrap_or_else(|_| json!({})))
            }
            Some("kb_delete") => {
                let doc_id = req["doc_id"]
                    .as_str()
                    .ok_or_else(|| MemoryError::Invalid("doc_id string is required".into()))?
                    .to_owned();
                self.delete_kb_document(doc_id.clone()).await?;
                Ok(json!({"deleted_doc_id": doc_id}))
            }
            _ => Err(MemoryError::Invalid("unknown_operation".into())),
        }
    }
}

fn parse_string_array(value: Option<&Value>, field: &str) -> MemoryResult<Vec<String>> {
    let Some(val) = value else {
        return Ok(Vec::new());
    };
    let arr = val
        .as_array()
        .ok_or_else(|| MemoryError::Invalid(format!("{field} must be an array of strings")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| MemoryError::Invalid(format!("{field} items must be strings")))?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn parse_i64_array(value: Option<&Value>, field: &str) -> MemoryResult<Vec<i64>> {
    let Some(val) = value else {
        return Ok(Vec::new());
    };
    let arr = val
        .as_array()
        .ok_or_else(|| MemoryError::Invalid(format!("{field} must be an array of integers")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let n = item
            .as_i64()
            .ok_or_else(|| MemoryError::Invalid(format!("{field} items must be integers")))?;
        out.push(n);
    }
    Ok(out)
}

fn local_distill(items: &[MemoryItem], target_tier: MemoryTier) -> Vec<DistilledMemory> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut tags = BTreeSet::new();
    let mut lines = Vec::new();
    let mut source_ids = Vec::new();
    for item in items {
        source_ids.push(item.id);
        for t in &item.tags {
            tags.insert(t.clone());
        }
        let heading = if item.title.is_empty() {
            format!("#{}", item.id)
        } else {
            item.title.clone()
        };
        let snippet: String = item.content.chars().take(240).collect();
        lines.push(format!("- [{heading}] {snippet}"));
    }
    let title = match target_tier {
        MemoryTier::L2 => format!("Consolidated L2 Policy ({} traces)", items.len()),
        MemoryTier::L3 => format!("Consolidated L3 World Model ({} policies)", items.len()),
        MemoryTier::L1 => format!("Consolidated L1 Digest ({} items)", items.len()),
    };
    vec![DistilledMemory {
        title,
        content: lines.join("\n"),
        tags: tags.into_iter().take(16).collect(),
        importance: if target_tier == MemoryTier::L3 {
            0.85
        } else {
            0.7
        },
        source_ids,
    }]
}

fn local_crystallize_skills(items: &[MemoryItem]) -> Vec<CrystallizedSkillDraft> {
    if items.is_empty() {
        return Vec::new();
    }
    let primary = &items[0];
    let name = if primary.title.is_empty() {
        format!("Crystallized Skill ({} memories)", items.len())
    } else {
        format!("Skill: {}", primary.title)
    };
    let slug = sanitize_slug(&name);
    let mut procedure = Vec::new();
    let mut tags = BTreeSet::new();
    let mut src_ids = Vec::new();
    for m in items.iter().take(8) {
        src_ids.push(m.id);
        for t in &m.tags {
            tags.insert(t.clone());
        }
        procedure.push(m.content.chars().take(200).collect());
    }
    vec![CrystallizedSkillDraft {
        slug,
        name,
        description: format!(
            "Procedure distilled from {} validated L2/L3 memories.",
            items.len()
        ),
        invocation_guide: "Apply this skill when encountering matching tags or operational tasks."
            .into(),
        procedure,
        tags: tags.into_iter().take(16).collect(),
        quality_score: 0.8,
        source_memory_ids: src_ids,
    }]
}

fn local_task_summary(task_id: &str, traces: &[MemoryItem]) -> TaskSummaryDraft {
    let mut steps = Vec::new();
    let mut tags = BTreeSet::new();
    for t in traces.iter().take(12) {
        for tag in &t.tags {
            tags.insert(tag.clone());
        }
        steps.push(t.content.chars().take(160).collect());
    }
    let first = traces
        .first()
        .map(|t| t.content.chars().take(120).collect::<String>())
        .unwrap_or_default();
    let last = traces
        .last()
        .map(|t| t.content.chars().take(120).collect::<String>())
        .unwrap_or_default();
    TaskSummaryDraft {
        title: format!("Task Summary ({task_id})"),
        goal: first,
        summary: format!("Compiled {} chronological L1 traces.", traces.len()),
        key_steps: steps,
        outcome: last,
        artifacts: Vec::new(),
        tags: tags.into_iter().take(12).collect(),
    }
}
