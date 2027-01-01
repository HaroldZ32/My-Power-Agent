use crate::memory::config::{ensure_private_dir, validate_agent_id_segment, validate_ai_agent_id};
use crate::storage::database::{self, Kind};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) mod batches;
pub mod embeddings;
pub mod episodes;

pub const AGENT_DB_FILE: &str = "memory.sqlite3";
pub const SHARED_KB_DB_FILE: &str = "kb.sqlite3";
pub const MAX_MEMORY_CONTENT_BYTES: usize = 32 * 1024;
pub const MAX_KB_CONTENT_BYTES: usize = 512 * 1024;
pub const MAX_TITLE_BYTES: usize = 256;
pub const MAX_TAGS: usize = 32;
pub const MAX_TAG_BYTES: usize = 64;

#[derive(Clone, Debug)]
pub struct EmbeddedVector {
    values: Vec<f32>,
    model: String,
    space: String,
}

impl EmbeddedVector {
    pub fn new(values: Vec<f32>, config: &crate::memory::config::EmbeddingConfig) -> Self {
        Self {
            values,
            model: config.model.clone(),
            space: config.space(),
        }
    }
}
pub type ChunkWithEmbedding = (String, Option<EmbeddedVector>);

#[derive(Debug)]
pub enum MemoryError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    Config(String),
    External(String),
    Storage(rusqlite::Error),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg)
            | Self::NotFound(msg)
            | Self::Conflict(msg)
            | Self::Config(msg)
            | Self::External(msg) => write!(f, "{msg}"),
            Self::Storage(err) => write!(f, "memory storage error: {err}"),
        }
    }
}

impl std::error::Error for MemoryError {}

impl From<rusqlite::Error> for MemoryError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Storage(value)
    }
}

impl MemoryError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid_request",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::Config(_) => "memory_config_error",
            Self::External(_) => "llm_api_error",
            Self::Storage(_) => "memory_storage_error",
        }
    }
}

pub type MemoryResult<T> = Result<T, MemoryError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryTier {
    L1,
    L2,
    L3,
}

impl MemoryTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::L1 => "l1",
            Self::L2 => "l2",
            Self::L3 => "l3",
        }
    }

    pub fn parse(value: &str) -> MemoryResult<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "l1" | "trace" => Ok(Self::L1),
            "l2" | "policy" => Ok(Self::L2),
            "l3" | "world_model" | "skill" => Ok(Self::L3),
            _ => Err(MemoryError::Invalid(
                "tier must be one of 'l1', 'l2', or 'l3'".into(),
            )),
        }
    }

    pub fn tier_weight(self) -> f64 {
        match self {
            Self::L1 => 1.0,
            Self::L2 => 1.12,
            Self::L3 => 1.2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryStatus {
    Active,
    Superseded,
    Archived,
}

impl MemoryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Archived => "archived",
        }
    }

    pub fn parse(value: &str) -> MemoryResult<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "superseded" => Ok(Self::Superseded),
            "archived" => Ok(Self::Archived),
            _ => Err(MemoryError::Invalid(
                "status must be one of 'active', 'superseded', or 'archived'".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedbackKind {
    Reinforce,
    Correct,
    Deprecate,
}

impl FeedbackKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reinforce => "reinforce",
            Self::Correct => "correct",
            Self::Deprecate => "deprecate",
        }
    }

    pub fn parse(value: &str) -> MemoryResult<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "reinforce" => Ok(Self::Reinforce),
            "correct" => Ok(Self::Correct),
            "deprecate" => Ok(Self::Deprecate),
            _ => Err(MemoryError::Invalid(
                "kind must be one of 'reinforce', 'correct', or 'deprecate'".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryItem {
    pub id: i64,
    pub agent_id: String,
    pub tier: MemoryTier,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub metadata: Value,
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub request_id: Option<String>,
    pub importance: f64,
    pub value_score: f64,
    pub access_count: i64,
    pub status: MemoryStatus,
    pub consolidated_into: Option<i64>,
    pub has_embedding: bool,
    pub embedding_model: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub last_accessed_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryLink {
    pub source_id: i64,
    pub target_id: i64,
    pub relation: String,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackEntry {
    pub id: i64,
    pub memory_id: i64,
    pub agent_id: String,
    pub kind: FeedbackKind,
    pub comment: String,
    pub delta: f64,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryDetail {
    pub item: MemoryItem,
    pub sources: Vec<MemoryLink>,
    pub derived: Vec<MemoryLink>,
    pub feedback: Vec<FeedbackEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewMemory {
    pub agent_id: String,
    pub tier: MemoryTier,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub metadata: Value,
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub request_id: Option<String>,
    pub importance: f64,
    pub source_ids: Vec<i64>,
    #[serde(skip)]
    pub embedding: Option<EmbeddedVector>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateMemoryInput {
    pub title: Option<String>,
    pub content: Option<String>,
    pub tags: Option<Vec<String>>,
    pub metadata: Option<Value>,
    pub importance: Option<f64>,
    pub status: Option<MemoryStatus>,
    #[serde(skip)]
    pub embedding: Option<EmbeddedVector>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillItem {
    pub id: i64,
    pub agent_id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub invocation_guide: String,
    pub procedure: Vec<String>,
    pub tags: Vec<String>,
    pub source_memory_ids: Vec<i64>,
    pub version: i64,
    pub quality_score: f64,
    #[serde(default)]
    pub retrieval_count: i64,
    pub usage_count: i64,
    pub status: String,
    pub has_embedding: bool,
    pub embedding_model: Option<String>,
    pub skill_file: String,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertSkillInput {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub invocation_guide: String,
    pub procedure: Vec<String>,
    pub tags: Vec<String>,
    pub source_memory_ids: Vec<i64>,
    pub quality_score: f64,
    #[serde(skip)]
    pub embedding: Option<EmbeddedVector>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub task_id: String,
    pub agent_id: String,
    pub session_id: String,
    pub title: String,
    pub goal: String,
    pub summary: String,
    pub key_steps: Vec<String>,
    pub outcome: String,
    pub artifacts: Vec<String>,
    pub message_count: i64,
    pub status: String,
    pub started_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbDocument {
    pub doc_id: String,
    pub title: String,
    pub source: String,
    pub content: String,
    pub tags: Vec<String>,
    pub metadata: Value,
    pub created_by: String,
    pub chunk_count: usize,
    pub has_embeddings: bool,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbChunk {
    pub id: i64,
    pub doc_id: String,
    pub chunk_index: usize,
    pub content: String,
    pub has_embedding: bool,
    pub embedding_model: Option<String>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbDocumentDetail {
    pub document: KbDocument,
    pub chunks: Vec<KbChunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertKbDocument {
    pub doc_id: Option<String>,
    pub title: String,
    pub source: String,
    pub content: String,
    pub tags: Vec<String>,
    pub metadata: Value,
    pub created_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub scope: String,
    pub score: f64,
    pub fts_rank: Option<usize>,
    pub vector_score: Option<f64>,
    pub id: String,
    pub agent_id: Option<String>,
    pub doc_id: Option<String>,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub metadata: Value,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStats {
    pub agent_id: String,
    pub in_roster: bool,
    pub storage_dir: String,
    pub l1_count: i64,
    pub l2_count: i64,
    pub l3_count: i64,
    pub skill_count: i64,
    pub task_count: i64,
    pub unconsolidated_l1: i64,
    pub unconsolidated_l2: i64,
    pub latest_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct WorkMemoryStats {
    pub embeddings: u64,
    pub embedding_failures: u64,
    pub reranks: u64,
    pub rerank_failures: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryStats {
    #[serde(default)]
    pub work: WorkMemoryStats,
    pub memory_data_dir: String,
    pub shared_kb_path: String,
    pub agents: Vec<AgentStats>,
    pub total_l1: i64,
    pub total_l2: i64,
    pub total_l3: i64,
    pub total_skills: i64,
    pub total_tasks: i64,
    pub kb_documents: i64,
    pub kb_chunks: i64,
    pub embedded_memories: i64,
    pub embedded_kb_chunks: i64,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        format!("skill-{}", &sha256_hex(raw)[..8])
    } else {
        trimmed.chars().take(64).collect()
    }
}

type EmbeddingColumns = (Option<Vec<u8>>, Option<String>, Option<i64>, Option<String>);

fn embedding_columns(embedding: Option<EmbeddedVector>) -> EmbeddingColumns {
    match embedding {
        Some(EmbeddedVector {
            values,
            model,
            space,
        }) if !values.is_empty() => (
            Some(encode_embedding(&values)),
            Some(model),
            Some(values.len() as i64),
            Some(space),
        ),
        _ => (None, None, None, None),
    }
}

pub fn encode_embedding(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

pub fn decode_embedding(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let mut out = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        out.push(f32::from_le_bytes(*chunk));
    }
    Some(out)
}

// Never mix embedding spaces, including in MMR when a lexical hit has a stored vector.
fn compatible_embedding(
    query: Option<&EmbeddedVector>,
    row: &rusqlite::Row<'_>,
) -> Option<Vec<f32>> {
    let query = query?;
    let raw = row.get_ref("embedding").ok()?.as_blob().ok()?;
    if raw.len() != query.values.len() * 4
        || row.get_ref("embedding_dim").ok()?.as_i64().ok()? != query.values.len() as i64
        || row.get_ref("embedding_model").ok()?.as_str().ok()? != query.model
        || row.get_ref("embedding_space").ok()?.as_str().ok()? != query.space
    {
        return None;
    }
    decode_embedding(raw).filter(|v| v.iter().all(|x| x.is_finite()))
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 {
        return None;
    }
    Some((dot / denom).clamp(-1.0, 1.0))
}

pub fn lexical_jaccard(a: &str, b: &str) -> f64 {
    let set_a = tokenize_for_similarity(a);
    let set_b = tokenize_for_similarity(b);
    if set_a.is_empty() || set_b.is_empty() {
        return 0.0;
    }
    let inter = set_a.intersection(&set_b).count() as f64;
    let union = set_a.union(&set_b).count() as f64;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn tokenize_for_similarity(text: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let lower = text.to_lowercase();
    let mut ascii_word = String::new();
    let mut non_ascii = Vec::new();
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            ascii_word.push(ch);
        } else {
            if ascii_word.len() >= 2 {
                tokens.insert(std::mem::take(&mut ascii_word));
            } else {
                ascii_word.clear();
            }
            if !ch.is_ascii() && !ch.is_whitespace() {
                non_ascii.push(ch);
            }
        }
    }
    if ascii_word.len() >= 2 {
        tokens.insert(ascii_word);
    }
    for pair in non_ascii.windows(2) {
        tokens.insert(pair.iter().collect());
    }
    tokens
}

/// Validate the whole provider response before journaling it or consuming any source.
pub(super) fn validate_memory_fields(
    title: &str,
    content: &str,
    importance: f64,
    tags: &[String],
) -> MemoryResult<Vec<String>> {
    let title = title.trim();
    let content = content.trim();
    if content.is_empty() || content.len() > MAX_MEMORY_CONTENT_BYTES {
        return Err(MemoryError::Invalid(format!(
            "content must be 1..={MAX_MEMORY_CONTENT_BYTES} bytes"
        )));
    }
    if title.len() > MAX_TITLE_BYTES {
        return Err(MemoryError::Invalid(format!(
            "title must be <= {MAX_TITLE_BYTES} bytes"
        )));
    }
    if !importance.is_finite() || !(0.0..=1.0).contains(&importance) {
        return Err(MemoryError::Invalid(
            "importance must be between 0.0 and 1.0".into(),
        ));
    }
    sanitize_tags(tags)
}

pub fn sanitize_tags(tags: &[String]) -> MemoryResult<Vec<String>> {
    if tags.len() > MAX_TAGS {
        return Err(MemoryError::Invalid(format!(
            "at most {MAX_TAGS} tags are allowed"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut clean = Vec::new();
    for raw in tags {
        let tag = raw.trim();
        if tag.is_empty() {
            continue;
        }
        if tag.len() > MAX_TAG_BYTES {
            return Err(MemoryError::Invalid(format!(
                "tag exceeds {MAX_TAG_BYTES} bytes"
            )));
        }
        if seen.insert(tag.to_owned()) {
            clean.push(tag.to_owned());
        }
    }
    Ok(clean)
}

pub fn chunk_text(content: &str, max_chars: usize, overlap_chars: usize) -> Vec<String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= max_chars {
        return vec![trimmed.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    let step_overlap = overlap_chars.min(max_chars / 2);
    while start < chars.len() {
        let mut end = (start + max_chars).min(chars.len());
        if end < chars.len() {
            let min_break = start + max_chars / 2;
            let mut candidate = None;
            for idx in (min_break..end).rev() {
                if matches!(chars[idx], '\n' | '。' | '!' | '?' | '！' | '？' | '.') {
                    candidate = Some(idx + 1);
                    break;
                }
            }
            if candidate.is_none() {
                for idx in (min_break..end).rev() {
                    if chars[idx].is_whitespace() {
                        candidate = Some(idx + 1);
                        break;
                    }
                }
            }
            if let Some(pos) = candidate {
                end = pos;
            }
        }
        let slice: String = chars[start..end].iter().collect();
        let piece = slice.trim();
        if !piece.is_empty() {
            chunks.push(piece.to_owned());
        }
        if end >= chars.len() {
            break;
        }
        start = end.saturating_sub(step_overlap);
    }
    chunks
}

fn build_fts_query(raw: &str) -> Option<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            terms.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    if terms.is_empty() {
        return None;
    }
    let quoted: Vec<String> = terms
        .into_iter()
        .take(16)
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();
    Some(quoted.join(" OR "))
}

fn substring_relevance(query: &str, title: &str, content: &str, tags: &[String]) -> f64 {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return 0.0;
    }
    let title_l = title.to_lowercase();
    let content_l = content.to_lowercase();
    let tags_l = tags.join(" ").to_lowercase();

    let mut score = 0.0;
    if title_l.contains(&q) {
        score += 3.0;
    }
    if tags_l.contains(&q) {
        score += 2.0;
    }
    if content_l.contains(&q) {
        score += 1.5;
    }
    let tokens: Vec<&str> = q
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.len() > 1 {
        let mut matched = 0usize;
        for tok in &tokens {
            if title_l.contains(tok) || content_l.contains(tok) || tags_l.contains(tok) {
                matched += 1;
            }
        }
        if matched > 0 {
            score += matched as f64 / tokens.len() as f64;
        }
    }
    if score == 0.0 {
        let cjk_chars: Vec<char> = q
            .chars()
            .filter(|c| !c.is_ascii() && !c.is_whitespace())
            .collect();
        if cjk_chars.len() >= 2 {
            let mut bigram_hits = 0usize;
            let total = cjk_chars.len() - 1;
            let combined = format!("{title_l}\n{tags_l}\n{content_l}");
            for pair in cjk_chars.windows(2) {
                let bg: String = pair.iter().collect();
                if combined.contains(&bg) {
                    bigram_hits += 1;
                }
            }
            if bigram_hits > 0 {
                score += 0.8 * (bigram_hits as f64 / total as f64);
            }
        }
    }
    score
}

/// Maximal Marginal Relevance (MMR) reranker: balances relevance against diversity across
/// retrieved memory/skill/KB hits so near-duplicate snippets do not crowd out distinct evidence.
pub fn mmr_rerank(
    mut candidates: Vec<(SearchHit, Option<Vec<f32>>)>,
    limit: usize,
    lambda: f64,
) -> Vec<SearchHit> {
    if candidates.is_empty() || limit == 0 {
        return Vec::new();
    }
    candidates.sort_by(|a, b| {
        b.0.score
            .total_cmp(&a.0.score)
            .then_with(|| b.0.updated_ms.cmp(&a.0.updated_ms))
            .then_with(|| a.0.id.cmp(&b.0.id))
    });
    if lambda >= 0.999 || candidates.len() <= 1 {
        return candidates
            .into_iter()
            .take(limit)
            .map(|(hit, _)| hit)
            .collect();
    }

    let max_score = candidates
        .iter()
        .map(|(h, _)| h.score)
        .fold(0.0_f64, f64::max)
        .max(1e-9);

    let mut selected: Vec<(SearchHit, Option<Vec<f32>>)> =
        Vec::with_capacity(limit.min(candidates.len()));
    let mut remaining = candidates;

    while selected.len() < limit && !remaining.is_empty() {
        let mut best_idx = 0usize;
        let mut best_mmr = f64::NEG_INFINITY;
        for (idx, (cand_hit, cand_emb)) in remaining.iter().enumerate() {
            let rel = (cand_hit.score / max_score).clamp(0.0, 1.0);
            let max_sim = selected
                .iter()
                .map(|(sel_hit, sel_emb)| {
                    if let (Some(a), Some(b)) = (cand_emb.as_deref(), sel_emb.as_deref()) {
                        cosine_similarity(a, b).unwrap_or(0.0).max(0.0)
                    } else {
                        let text_a = format!("{} {}", cand_hit.title, cand_hit.content);
                        let text_b = format!("{} {}", sel_hit.title, sel_hit.content);
                        lexical_jaccard(&text_a, &text_b)
                    }
                })
                .fold(0.0_f64, f64::max);
            let mmr = lambda * rel - (1.0 - lambda) * max_sim;
            if mmr > best_mmr {
                best_mmr = mmr;
                best_idx = idx;
            }
        }
        selected.push(remaining.remove(best_idx));
    }

    selected.into_iter().map(|(hit, _)| hit).collect()
}

/// Manages physically separated persistent storage:
/// - `<data_dir>/shared/kb.sqlite3` (shared Knowledge Base)
/// - `<data_dir>/agents/<agent_id>/memory.sqlite3` (per-Agent L1/L2/L3, tasks, skills, feedback, links)
/// - `<data_dir>/agents/<agent_id>/skills/<slug>.md` (crystallized skill packages)
/// - `<data_dir>/logs/memos.jsonl` (audit & MemScheduler log)
pub struct MemoryStorageManager {
    data_dir: PathBuf,
    kb: SharedKbStore,
    agents: HashMap<String, AgentMemoryStore>,
    lease: Option<crate::storage::StorageLease>,
}

impl MemoryStorageManager {
    pub fn open(data_dir: PathBuf) -> MemoryResult<Self> {
        Self::open_with_lease(data_dir, None)
    }

    pub(super) fn open_with_lease(
        data_dir: PathBuf,
        lease: Option<crate::storage::StorageLease>,
    ) -> MemoryResult<Self> {
        ensure_private_dir(&data_dir).map_err(|e| MemoryError::Config(e.to_string()))?;
        ensure_private_dir(&data_dir.join("shared"))
            .map_err(|e| MemoryError::Config(e.to_string()))?;
        ensure_private_dir(&data_dir.join("agents"))
            .map_err(|e| MemoryError::Config(e.to_string()))?;
        ensure_private_dir(&data_dir.join("logs"))
            .map_err(|e| MemoryError::Config(e.to_string()))?;
        let kb = SharedKbStore::open(&data_dir.join("shared").join(SHARED_KB_DB_FILE))?;
        Ok(Self {
            data_dir,
            kb,
            agents: HashMap::new(),
            lease,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn shared_kb_path(&self) -> PathBuf {
        self.data_dir.join("shared").join(SHARED_KB_DB_FILE)
    }

    pub fn agent_dir(&self, agent_id: &str) -> MemoryResult<PathBuf> {
        validate_agent_id_segment(agent_id).map_err(MemoryError::Invalid)?;
        Ok(self.data_dir.join("agents").join(agent_id))
    }

    pub fn switch_data_dir(&mut self, next_dir: PathBuf) -> MemoryResult<()> {
        if next_dir == self.data_dir {
            return Ok(());
        }
        let next_lease = if self.lease.is_some() {
            Some(
                crate::storage::lock_memory(&next_dir)
                    .map_err(|e| MemoryError::Config(e.to_string()))?,
            )
        } else {
            None
        };
        let fresh = Self::open_with_lease(next_dir, next_lease)?;
        *self = fresh;
        Ok(())
    }

    pub fn kb(&self) -> &SharedKbStore {
        &self.kb
    }

    pub fn kb_mut(&mut self) -> &mut SharedKbStore {
        &mut self.kb
    }

    pub fn agent_mut(&mut self, agent_id: &str) -> MemoryResult<&mut AgentMemoryStore> {
        validate_agent_id_segment(agent_id).map_err(MemoryError::Invalid)?;
        if !self.agents.contains_key(agent_id) {
            let dir = self.data_dir.join("agents").join(agent_id);
            let store = AgentMemoryStore::open(agent_id.to_owned(), dir)?;
            self.agents.insert(agent_id.to_owned(), store);
        }
        Ok(self.agents.get_mut(agent_id).unwrap())
    }

    pub fn has_agent_db(&self, agent_id: &str) -> MemoryResult<bool> {
        validate_agent_id_segment(agent_id).map_err(MemoryError::Invalid)?;
        let dir = self.data_dir.join("agents").join(agent_id);
        Ok(self.agents.contains_key(agent_id) || dir.join(AGENT_DB_FILE).exists())
    }

    pub fn purge_agent_memory(&mut self, agent_id: &str) -> MemoryResult<bool> {
        validate_ai_agent_id(agent_id).map_err(MemoryError::Invalid)?;
        validate_agent_id_segment(agent_id).map_err(MemoryError::Invalid)?;
        if let Some(store) = self.agents.remove(agent_id) {
            store.close()?;
        }
        let dir = self.data_dir.join("agents").join(agent_id);
        let existed = dir.exists();
        if existed {
            fs::remove_dir_all(&dir).map_err(|e| {
                MemoryError::Config(format!(
                    "failed to purge agent memory directory '{}': {e}",
                    dir.display()
                ))
            })?;
        }
        self.append_log(
            "agent_purged",
            json!({"agent_id": agent_id, "existed": existed}),
        );
        Ok(existed)
    }

    pub fn discover_agent_ids(&self) -> Vec<String> {
        let mut ids = BTreeSet::new();
        for id in self.agents.keys() {
            ids.insert(id.clone());
        }
        if let Ok(entries) = fs::read_dir(self.data_dir.join("agents")) {
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type() {
                    if ft.is_dir() {
                        if let Some(name) = entry.file_name().to_str() {
                            if validate_agent_id_segment(name).is_ok()
                                && entry.path().join(AGENT_DB_FILE).exists()
                            {
                                ids.insert(name.to_owned());
                            }
                        }
                    }
                }
            }
        }
        ids.into_iter().collect()
    }

    pub fn append_log(&self, event: &str, detail: Value) {
        let path = self.data_dir.join("logs").join("memos.jsonl");
        let line = json!({
            "ts_ms": now_ms(),
            "event": event,
            "detail": detail,
        })
        .to_string();
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn hybrid_search(
        &mut self,
        agent_id: Option<&str>,
        query: &str,
        query_embedding: Option<&EmbeddedVector>,
        tiers: &[MemoryTier],
        include_skills: bool,
        include_kb: bool,
        tag_filter: Option<&[String]>,
        limit: usize,
        rrf_k: f64,
        recency_decay_days: f64,
        mmr_lambda: f64,
    ) -> MemoryResult<Vec<SearchHit>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(MemoryError::Invalid("query must not be empty".into()));
        }
        let limit = limit.clamp(1, 50);
        let now = now_ms();
        let mut pool: Vec<(SearchHit, Option<Vec<f32>>)> = Vec::new();

        if let Some(aid) = agent_id {
            if !tiers.is_empty() || include_skills {
                let store = self.agent_mut(aid)?;
                if include_skills {
                    let skill_hits = store.search_skills_with_embeddings(
                        query,
                        query_embedding,
                        tag_filter,
                        limit * 2,
                        rrf_k,
                    )?;
                    pool.extend(skill_hits);
                }
                if !tiers.is_empty() {
                    let tier_set: BTreeSet<&str> = tiers.iter().map(|t| t.as_str()).collect();
                    let mem_hits = store.search_memories_with_embeddings(
                        query,
                        query_embedding,
                        &tier_set,
                        tag_filter,
                        limit * 2,
                        rrf_k,
                        recency_decay_days,
                        now,
                    )?;
                    pool.extend(mem_hits);
                }
            }
        }

        if include_kb {
            let kb_hits = self.kb.search_chunks_with_embeddings(
                query,
                query_embedding,
                tag_filter,
                limit * 2,
                rrf_k,
            )?;
            pool.extend(kb_hits);
        }

        let hits = mmr_rerank(pool, limit, mmr_lambda);

        // Record access telemetry on returned agent memories & skills
        if let Some(aid) = agent_id {
            let returned_mem_ids: Vec<i64> = hits
                .iter()
                .filter(|h| matches!(h.scope.as_str(), "l1" | "l2" | "l3"))
                .filter_map(|h| h.id.parse::<i64>().ok())
                .collect();
            let returned_skill_slugs: Vec<String> = hits
                .iter()
                .filter(|h| h.scope == "skill")
                .map(|h| h.id.clone())
                .collect();
            if !returned_mem_ids.is_empty() || !returned_skill_slugs.is_empty() {
                if let Ok(store) = self.agent_mut(aid) {
                    let _ = store.record_accesses(&returned_mem_ids, &returned_skill_slugs, now);
                }
            }
        }

        Ok(hits)
    }

    pub fn stats(
        &mut self,
        roster: &BTreeSet<String>,
        purged: &HashSet<String>,
    ) -> MemoryResult<MemoryStats> {
        let mut all_ids = BTreeSet::new();
        for id in roster {
            if validate_agent_id_segment(id).is_ok() && !purged.contains(id) {
                all_ids.insert(id.clone());
            }
        }
        for id in self.discover_agent_ids() {
            if !purged.contains(&id) {
                all_ids.insert(id);
            }
        }

        let mut agents = Vec::with_capacity(all_ids.len());
        let mut total_l1 = 0;
        let mut total_l2 = 0;
        let mut total_l3 = 0;
        let mut total_skills = 0;
        let mut total_tasks = 0;
        let mut embedded_memories = 0;

        for id in all_ids {
            let dir = self.data_dir.join("agents").join(&id);
            let db_exists = self.agents.contains_key(&id) || dir.join(AGENT_DB_FILE).exists();
            if db_exists {
                let store = self.agent_mut(&id)?;
                let (stat, emb_count) = store.agent_stats(roster.contains(&id))?;
                total_l1 += stat.l1_count;
                total_l2 += stat.l2_count;
                total_l3 += stat.l3_count;
                total_skills += stat.skill_count;
                total_tasks += stat.task_count;
                embedded_memories += emb_count;
                agents.push(stat);
            } else {
                agents.push(AgentStats {
                    agent_id: id.clone(),
                    in_roster: roster.contains(&id),
                    storage_dir: dir.display().to_string(),
                    l1_count: 0,
                    l2_count: 0,
                    l3_count: 0,
                    skill_count: 0,
                    task_count: 0,
                    unconsolidated_l1: 0,
                    unconsolidated_l2: 0,
                    latest_ms: None,
                });
            }
        }

        let (kb_documents, kb_chunks, embedded_kb_chunks) = self.kb.stats()?;

        Ok(MemoryStats {
            work: WorkMemoryStats::default(),
            memory_data_dir: self.data_dir.display().to_string(),
            shared_kb_path: self.shared_kb_path().display().to_string(),
            agents,
            total_l1,
            total_l2,
            total_l3,
            total_skills,
            total_tasks,
            kb_documents,
            kb_chunks,
            embedded_memories,
            embedded_kb_chunks,
        })
    }
}

/// Strictly isolated per-Agent SQLite store (`<memory_dir>/agents/<agent_id>/memory.sqlite3`)
/// plus crystallized skill files (`<memory_dir>/agents/<agent_id>/skills/<slug>.md`).
pub struct AgentMemoryStore {
    agent_id: String,
    agent_dir: PathBuf,
    db: Connection,
}

impl AgentMemoryStore {
    pub fn open(agent_id: String, agent_dir: PathBuf) -> MemoryResult<Self> {
        validate_agent_id_segment(&agent_id).map_err(MemoryError::Invalid)?;
        ensure_private_dir(&agent_dir).map_err(|e| MemoryError::Config(e.to_string()))?;
        ensure_private_dir(&agent_dir.join("skills"))
            .map_err(|e| MemoryError::Config(e.to_string()))?;
        let db = Connection::open(agent_dir.join(AGENT_DB_FILE))?;
        database::before_write(&db, Kind::Memory)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS memories (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 agent_id TEXT NOT NULL,
                 tier TEXT NOT NULL CHECK(tier IN ('l1', 'l2', 'l3')),
                 title TEXT NOT NULL DEFAULT '',
                 content TEXT NOT NULL,
                 content_hash TEXT NOT NULL,
                 tags TEXT NOT NULL DEFAULT '[]',
                 metadata TEXT NOT NULL DEFAULT '{}',
                 session_id TEXT,
                 task_id TEXT,
                 request_id TEXT,
                 importance REAL NOT NULL DEFAULT 0.5,
                 value_score REAL NOT NULL DEFAULT 1.0,
                 access_count INTEGER NOT NULL DEFAULT 0,
                 status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active', 'superseded', 'archived')),
                 consolidated_into INTEGER REFERENCES memories(id) ON DELETE SET NULL,
                 embedding BLOB,
                 embedding_model TEXT,
                 embedding_dim INTEGER,
                 created_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL,
                 last_accessed_ms INTEGER NOT NULL,
                 UNIQUE(agent_id, request_id)
             );

             CREATE INDEX IF NOT EXISTS idx_memories_tier_status
                 ON memories(tier, status, updated_ms DESC);
             CREATE INDEX IF NOT EXISTS idx_memories_hash
                 ON memories(tier, content_hash);
             CREATE INDEX IF NOT EXISTS idx_memories_unconsolidated
                 ON memories(tier, status, consolidated_into);
             CREATE INDEX IF NOT EXISTS idx_memories_task
                 ON memories(task_id, created_ms ASC);

             CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                 title, content, tags,
                 content='memories', content_rowid='id',
                 tokenize='unicode61'
             );

             CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                 INSERT INTO memories_fts(rowid, title, content, tags)
                 VALUES (new.id, new.title, new.content, new.tags);
             END;
             CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                 INSERT INTO memories_fts(memories_fts, rowid, title, content, tags)
                 VALUES('delete', old.id, old.title, old.content, old.tags);
             END;
             CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                 INSERT INTO memories_fts(memories_fts, rowid, title, content, tags)
                 VALUES('delete', old.id, old.title, old.content, old.tags);
                 INSERT INTO memories_fts(rowid, title, content, tags)
                 VALUES (new.id, new.title, new.content, new.tags);
             END;

             CREATE TABLE IF NOT EXISTS memory_links (
                 source_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
                 target_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
                 relation TEXT NOT NULL,
                 created_ms INTEGER NOT NULL,
                 PRIMARY KEY(source_id, target_id, relation)
             );

             CREATE TABLE IF NOT EXISTS memory_feedback (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 memory_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
                 agent_id TEXT NOT NULL,
                 kind TEXT NOT NULL CHECK(kind IN ('reinforce', 'correct', 'deprecate')),
                 comment TEXT NOT NULL DEFAULT '',
                 delta REAL NOT NULL DEFAULT 0.0,
                 created_ms INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS tasks (
                 task_id TEXT PRIMARY KEY,
                 agent_id TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 title TEXT NOT NULL DEFAULT '',
                 goal TEXT NOT NULL DEFAULT '',
                 summary TEXT NOT NULL DEFAULT '',
                 key_steps TEXT NOT NULL DEFAULT '[]',
                 outcome TEXT NOT NULL DEFAULT '',
                 artifacts TEXT NOT NULL DEFAULT '[]',
                 message_count INTEGER NOT NULL DEFAULT 0,
                 status TEXT NOT NULL DEFAULT 'open' CHECK(status IN ('open', 'completed')),
                 started_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_tasks_session
                 ON tasks(session_id, status, updated_ms DESC);

             CREATE TABLE IF NOT EXISTS skills (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 agent_id TEXT NOT NULL,
                 slug TEXT NOT NULL UNIQUE,
                 name TEXT NOT NULL,
                 description TEXT NOT NULL,
                 invocation_guide TEXT NOT NULL DEFAULT '',
                 procedure_json TEXT NOT NULL DEFAULT '[]',
                 tags TEXT NOT NULL DEFAULT '[]',
                 source_memory_ids TEXT NOT NULL DEFAULT '[]',
                 version INTEGER NOT NULL DEFAULT 1,
                 quality_score REAL NOT NULL DEFAULT 0.8,
                 usage_count INTEGER NOT NULL DEFAULT 0,
                 status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active', 'archived')),
                 embedding BLOB,
                 embedding_model TEXT,
                 embedding_dim INTEGER,
                 created_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS skill_uses (
                 skill_id INTEGER NOT NULL REFERENCES skills(id) ON DELETE CASCADE,
                 request_id TEXT NOT NULL,
                 version INTEGER NOT NULL,
                 created_ms INTEGER NOT NULL,
                 PRIMARY KEY(skill_id, request_id)
             );

             CREATE VIRTUAL TABLE IF NOT EXISTS skills_fts USING fts5(
                 name, description, invocation_guide, tags,
                 content='skills', content_rowid='id',
                 tokenize='unicode61'
             );

             CREATE TRIGGER IF NOT EXISTS skills_ai AFTER INSERT ON skills BEGIN
                 INSERT INTO skills_fts(rowid, name, description, invocation_guide, tags)
                 VALUES (new.id, new.name, new.description, new.invocation_guide, new.tags);
             END;
             CREATE TRIGGER IF NOT EXISTS skills_ad AFTER DELETE ON skills BEGIN
                 INSERT INTO skills_fts(skills_fts, rowid, name, description, invocation_guide, tags)
                 VALUES('delete', old.id, old.name, old.description, old.invocation_guide, old.tags);
             END;
             CREATE TRIGGER IF NOT EXISTS skills_au AFTER UPDATE ON skills BEGIN
                 INSERT INTO skills_fts(skills_fts, rowid, name, description, invocation_guide, tags)
                 VALUES('delete', old.id, old.name, old.description, old.invocation_guide, old.tags);
                 INSERT INTO skills_fts(rowid, name, description, invocation_guide, tags)
                 VALUES (new.id, new.name, new.description, new.invocation_guide, new.tags);
             END;",
        )?;
        database::finish(&db, Kind::Memory)?;
        Ok(Self {
            agent_id,
            agent_dir,
            db,
        })
    }

    pub fn find_exact_duplicate(
        &self,
        tier: MemoryTier,
        title: &str,
        content: &str,
    ) -> MemoryResult<Option<MemoryItem>> {
        let hash = sha256_hex(&format!("{}\0{}", title.trim(), content.trim()));
        let item = self
            .db
            .query_row(
                "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                        request_id, importance, value_score, access_count, status,
                        consolidated_into, embedding IS NOT NULL, embedding_model,
                        created_ms, updated_ms, last_accessed_ms
                 FROM memories
                 WHERE tier=? AND content_hash=? AND status='active'
                 ORDER BY updated_ms DESC LIMIT 1",
                params![tier.as_str(), hash],
                row_to_memory,
            )
            .optional()?;
        Ok(item)
    }

    pub fn find_similar_memories(
        &self,
        tier: MemoryTier,
        title: &str,
        content: &str,
        embedding: Option<&EmbeddedVector>,
        threshold: f64,
        top_k: usize,
    ) -> MemoryResult<Vec<(MemoryItem, f64)>> {
        let incoming_text = format!("{} {}", title.trim(), content.trim());
        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding, embedding_model,
                    created_ms, updated_ms, last_accessed_ms, embedding_dim, embedding_space
             FROM memories
             WHERE tier=? AND status='active'
             ORDER BY updated_ms DESC
             LIMIT 300",
        )?;
        let rows = stmt.query_map([tier.as_str()], |r| {
            let present = !matches!(r.get_ref(15)?, rusqlite::types::ValueRef::Null);
            Ok((
                row_to_memory_with_blob(r, present)?,
                compatible_embedding(embedding, r),
            ))
        })?;
        let mut scored = Vec::new();
        for row in rows {
            let (item, decoded) = row?;
            let sim = decoded
                .and_then(|v| cosine_similarity(&embedding?.values, &v))
                .unwrap_or_else(|| {
                    lexical_jaccard(&incoming_text, &format!("{} {}", item.title, item.content))
                });
            if sim >= threshold {
                scored.push((item, sim));
            }
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(top_k);
        Ok(scored)
    }

    pub fn add_memory(&mut self, input: NewMemory) -> MemoryResult<MemoryItem> {
        let title = input.title.trim();
        let content = input.content.trim();
        let tags = validate_memory_fields(title, content, input.importance, &input.tags)?;
        let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
        let meta = if input.metadata.is_object() {
            input.metadata
        } else if input.metadata.is_null() {
            json!({})
        } else {
            return Err(MemoryError::Invalid(
                "metadata must be a JSON object".into(),
            ));
        };
        let meta_json = meta.to_string();
        if meta_json.len() > 16 * 1024 {
            return Err(MemoryError::Invalid("metadata exceeds 16 KiB limit".into()));
        }
        let content_hash = sha256_hex(&format!("{title}\0{content}"));
        let now = now_ms();

        let tx = self.db.transaction()?;

        if let Some(req_id) = input.request_id.as_deref() {
            if req_id.is_empty() || req_id.len() > 128 {
                return Err(MemoryError::Invalid(
                    "request_id must be 1..=128 bytes".into(),
                ));
            }
            if let Some(existing) = tx
                .query_row(
                    "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                            request_id, importance, value_score, access_count, status,
                            consolidated_into, embedding IS NOT NULL, embedding_model,
                            created_ms, updated_ms, last_accessed_ms
                     FROM memories WHERE agent_id=? AND request_id=?",
                    params![self.agent_id, req_id],
                    row_to_memory,
                )
                .optional()?
            {
                if existing.tier == input.tier
                    && existing.title == title
                    && existing.content == content
                {
                    return Ok(existing);
                }
                return Err(MemoryError::Conflict("request_id_conflict".into()));
            }
        }

        for &src_id in &input.source_ids {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM memories WHERE id=?)",
                [src_id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(MemoryError::Invalid(format!(
                    "source memory {src_id} does not exist for agent {}",
                    self.agent_id
                )));
            }
        }

        let (emb_blob, emb_model, emb_dim, space) = embedding_columns(input.embedding);

        tx.execute(
            "INSERT INTO memories(
                 agent_id, tier, title, content, content_hash, tags, metadata,
                 session_id, task_id, request_id, importance, value_score, access_count, status,
                 embedding, embedding_model, embedding_dim, embedding_space, created_ms, updated_ms, last_accessed_ms
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1.0, 0, 'active', ?, ?, ?, ?, ?, ?, ?)",
            params![
                self.agent_id,
                input.tier.as_str(),
                title,
                content,
                content_hash,
                tags_json,
                meta_json,
                input.session_id,
                input.task_id,
                input.request_id,
                input.importance,
                emb_blob,
                emb_model,
                emb_dim,
                space,
                now,
                now,
                now,
            ],
        )?;
        let id = tx.last_insert_rowid();

        for &src_id in &input.source_ids {
            tx.execute(
                "INSERT OR IGNORE INTO memory_links(source_id, target_id, relation, created_ms)
                 VALUES (?, ?, 'distilled_from', ?)",
                params![src_id, id, now],
            )?;
        }

        let item = tx.query_row(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding IS NOT NULL, embedding_model,
                    created_ms, updated_ms, last_accessed_ms
             FROM memories WHERE id=?",
            [id],
            row_to_memory,
        )?;
        tx.commit()?;
        Ok(item)
    }

    pub fn get_memory(&self, id: i64) -> MemoryResult<MemoryDetail> {
        let item = self
            .db
            .query_row(
                "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                        request_id, importance, value_score, access_count, status,
                        consolidated_into, embedding IS NOT NULL, embedding_model,
                        created_ms, updated_ms, last_accessed_ms
                 FROM memories WHERE id=?",
                [id],
                row_to_memory,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound(format!("memory {id} not found")))?;

        let mut src_stmt = self.db.prepare_cached(
            "SELECT source_id, target_id, relation, created_ms
             FROM memory_links WHERE target_id=? ORDER BY source_id",
        )?;
        let sources = src_stmt
            .query_map([id], row_to_link)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut dst_stmt = self.db.prepare_cached(
            "SELECT source_id, target_id, relation, created_ms
             FROM memory_links WHERE source_id=? ORDER BY target_id",
        )?;
        let derived = dst_stmt
            .query_map([id], row_to_link)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut fb_stmt = self.db.prepare_cached(
            "SELECT id, memory_id, agent_id, kind, comment, delta, created_ms
             FROM memory_feedback WHERE memory_id=? ORDER BY id DESC LIMIT 50",
        )?;
        let feedback = fb_stmt
            .query_map([id], row_to_feedback)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(MemoryDetail {
            item,
            sources,
            derived,
            feedback,
        })
    }

    pub fn list_memories(
        &self,
        tier: Option<MemoryTier>,
        status: Option<MemoryStatus>,
        query_filter: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> MemoryResult<(Vec<MemoryItem>, i64)> {
        let limit = limit.clamp(1, 200) as i64;
        let offset = offset as i64;
        let tier_str = tier.map(MemoryTier::as_str);
        let status_str = status.map(MemoryStatus::as_str);
        let like_pattern = query_filter
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", q.to_lowercase()));

        let total: i64 = self.db.query_row(
            "SELECT count(*) FROM memories
             WHERE (?1 IS NULL OR tier=?1)
               AND (?2 IS NULL OR status=?2)
               AND (?3 IS NULL OR lower(title) LIKE ?3 OR lower(content) LIKE ?3 OR lower(tags) LIKE ?3)",
            params![tier_str, status_str, like_pattern],
            |r| r.get(0),
        )?;

        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding IS NOT NULL, embedding_model,
                    created_ms, updated_ms, last_accessed_ms
             FROM memories
             WHERE (?1 IS NULL OR tier=?1)
               AND (?2 IS NULL OR status=?2)
               AND (?3 IS NULL OR lower(title) LIKE ?3 OR lower(content) LIKE ?3 OR lower(tags) LIKE ?3)
             ORDER BY updated_ms DESC, id DESC
             LIMIT ?4 OFFSET ?5",
        )?;
        let items = stmt
            .query_map(
                params![tier_str, status_str, like_pattern, limit, offset],
                row_to_memory,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok((items, total))
    }

    pub(crate) fn secretary_background(&self, uid: Option<&str>) -> MemoryResult<Vec<Value>> {
        // Filter before applying the limit. A prolific project must not evict
        // another project's preferences from a cold-start context.
        let mut stmt = self.db.prepare_cached(
            "SELECT id, title, content, json_extract(metadata,'$.message_id') FROM memories
             WHERE status='active' AND json_extract(metadata,'$.source')='secretary'
             AND json_extract(metadata,'$.instance') IS ?
             ORDER BY updated_ms DESC,id DESC LIMIT 8",
        )?;
        let rows=stmt.query_map([uid],|r|Ok(json!({"memory_id":r.get::<_,i64>(0)?,
            "kind":r.get::<_,String>(1)?,"text":r.get::<_,String>(2)?.chars().take(360).collect::<String>(),
            "source_message_id":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub(crate) fn check_memory_text(&self, original: &MemoryItem) -> MemoryResult<()> {
        let hash = sha256_hex(&format!("{}\0{}", original.title, original.content));
        let current: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM memories WHERE id=? AND content_hash=?)",
            params![original.id, hash],
            |row| row.get(0),
        )?;
        if !current {
            return Err(MemoryError::Conflict(
                "memory changed during model request".into(),
            ));
        }
        Ok(())
    }

    pub fn update_memory(&mut self, id: i64, input: UpdateMemoryInput) -> MemoryResult<MemoryItem> {
        let tx = self.db.transaction()?;
        let existing = tx
            .query_row(
                "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                        request_id, importance, value_score, access_count, status,
                        consolidated_into, embedding IS NOT NULL, embedding_model,
                        created_ms, updated_ms, last_accessed_ms
                 FROM memories WHERE id=?",
                [id],
                row_to_memory,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound(format!("memory {id} not found")))?;

        let next_title = input
            .title
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.title)
            .to_owned();
        if next_title.len() > MAX_TITLE_BYTES {
            return Err(MemoryError::Invalid(format!(
                "title must be <= {MAX_TITLE_BYTES} bytes"
            )));
        }
        let next_content = input
            .content
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.content)
            .to_owned();
        if next_content.is_empty() || next_content.len() > MAX_MEMORY_CONTENT_BYTES {
            return Err(MemoryError::Invalid(format!(
                "content must be 1..={MAX_MEMORY_CONTENT_BYTES} bytes"
            )));
        }
        let next_tags = match input.tags {
            Some(t) => sanitize_tags(&t)?,
            None => existing.tags,
        };
        let next_meta = match input.metadata {
            Some(v) if v.is_object() => v,
            Some(_) => {
                return Err(MemoryError::Invalid(
                    "metadata must be a JSON object".into(),
                ))
            }
            None => existing.metadata,
        };
        let next_importance = input.importance.unwrap_or(existing.importance);
        if !next_importance.is_finite() || !(0.0..=1.0).contains(&next_importance) {
            return Err(MemoryError::Invalid(
                "importance must be between 0.0 and 1.0".into(),
            ));
        }
        let next_status = input.status.unwrap_or(existing.status);
        let content_hash = sha256_hex(&format!("{next_title}\0{next_content}"));
        let now = now_ms();

        let (blob, model, dim, space) = embedding_columns(input.embedding);
        let replace =
            blob.is_some() || next_title != existing.title || next_content != existing.content;
        tx.execute(
            "UPDATE memories SET title=?1, content=?2, content_hash=?3, tags=?4, metadata=?5,
                    importance=?6, status=?7, updated_ms=?8,
                    embedding=CASE WHEN ?9 THEN ?10 ELSE embedding END,
                    embedding_model=CASE WHEN ?9 THEN ?11 ELSE embedding_model END,
                    embedding_dim=CASE WHEN ?9 THEN ?12 ELSE embedding_dim END,
                    embedding_space=CASE WHEN ?9 THEN ?13 ELSE embedding_space END
             WHERE id=?14",
            params![
                next_title,
                next_content,
                content_hash,
                serde_json::to_string(&next_tags).unwrap_or_else(|_| "[]".into()),
                next_meta.to_string(),
                next_importance,
                next_status.as_str(),
                now,
                replace,
                blob,
                model,
                dim,
                space,
                id,
            ],
        )?;

        let updated = tx.query_row(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding IS NOT NULL, embedding_model,
                    created_ms, updated_ms, last_accessed_ms
             FROM memories WHERE id=?",
            [id],
            row_to_memory,
        )?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn apply_feedback(
        &mut self,
        memory_id: i64,
        kind: FeedbackKind,
        comment: &str,
        updated_content: Option<String>,
        updated_embedding: Option<EmbeddedVector>,
    ) -> MemoryResult<MemoryDetail> {
        let tx = self.db.transaction()?;
        let existing = tx
            .query_row(
                "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                        request_id, importance, value_score, access_count, status,
                        consolidated_into, embedding IS NOT NULL, embedding_model,
                        created_ms, updated_ms, last_accessed_ms
                 FROM memories WHERE id=?",
                [memory_id],
                row_to_memory,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound(format!("memory {memory_id} not found")))?;

        let now = now_ms();
        let (delta, next_status) = match kind {
            FeedbackKind::Reinforce => (0.25_f64, MemoryStatus::Active),
            FeedbackKind::Correct => (0.10_f64, MemoryStatus::Active),
            FeedbackKind::Deprecate => (-0.50_f64, MemoryStatus::Archived),
        };
        let next_value = (existing.value_score + delta).clamp(0.05, 5.0);
        let next_content = updated_content
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&existing.content)
            .to_owned();
        if next_content.len() > MAX_MEMORY_CONTENT_BYTES {
            return Err(MemoryError::Invalid(format!(
                "content exceeds {MAX_MEMORY_CONTENT_BYTES} bytes"
            )));
        }
        let next_hash = sha256_hex(&format!("{}\0{}", existing.title, next_content));

        let (blob, model, dim, space) = embedding_columns(updated_embedding);
        let replace = blob.is_some() || next_content != existing.content;
        tx.execute(
            "UPDATE memories SET content=?1, content_hash=?2, value_score=?3, status=?4, updated_ms=?5,
                    embedding=CASE WHEN ?6 THEN ?7 ELSE embedding END,
                    embedding_model=CASE WHEN ?6 THEN ?8 ELSE embedding_model END,
                    embedding_dim=CASE WHEN ?6 THEN ?9 ELSE embedding_dim END,
                    embedding_space=CASE WHEN ?6 THEN ?10 ELSE embedding_space END
             WHERE id=?11",
            params![
                next_content, next_hash, next_value, next_status.as_str(), now,
                replace, blob, model, dim, space, memory_id,
            ],
        )?;

        tx.execute(
            "INSERT INTO memory_feedback(memory_id, agent_id, kind, comment, delta, created_ms)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![
                memory_id,
                self.agent_id,
                kind.as_str(),
                comment.trim(),
                delta,
                now
            ],
        )?;
        tx.commit()?;
        self.get_memory(memory_id)
    }

    pub fn delete_memory(&mut self, id: i64) -> MemoryResult<bool> {
        let deleted = self.db.execute("DELETE FROM memories WHERE id=?", [id])?;
        if deleted == 0 {
            return Err(MemoryError::NotFound(format!("memory {id} not found")));
        }
        Ok(true)
    }

    pub fn unconsolidated_memories(
        &self,
        tier: MemoryTier,
        limit: usize,
    ) -> MemoryResult<Vec<MemoryItem>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding IS NOT NULL, embedding_model,
                    created_ms, updated_ms, last_accessed_ms
             FROM memories
             WHERE tier=? AND status='active' AND consolidated_into IS NULL
             ORDER BY created_ms ASC, id ASC
             LIMIT ?",
        )?;
        let rows = stmt
            .query_map(params![tier.as_str(), limit as i64], row_to_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn high_tier_memories_for_skills(&self, limit: usize) -> MemoryResult<Vec<MemoryItem>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding IS NOT NULL, embedding_model,
                    created_ms, updated_ms, last_accessed_ms
             FROM memories
             WHERE tier IN ('l2', 'l3') AND status='active'
             ORDER BY value_score DESC, importance DESC, updated_ms DESC
             LIMIT ?",
        )?;
        let rows = stmt
            .query_map([limit as i64], row_to_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn mark_consolidated(&mut self, source_ids: &[i64], target_id: i64) -> MemoryResult<()> {
        let tx = self.db.transaction()?;
        let now = now_ms();
        let mut stmt =
            tx.prepare_cached("UPDATE memories SET consolidated_into=?, updated_ms=? WHERE id=?")?;
        let mut link = tx.prepare_cached(
            "INSERT OR IGNORE INTO memory_links(source_id, target_id, relation, created_ms)
             VALUES (?, ?, 'distilled_from', ?)",
        )?;
        for &src in source_ids {
            if src != target_id {
                stmt.execute(params![target_id, now, src])?;
                link.execute(params![src, target_id, now])?;
            }
        }
        drop(stmt);
        drop(link);
        tx.commit()?;
        Ok(())
    }

    pub fn resolve_or_create_task(
        &mut self,
        session_id: &str,
        explicit_task_id: Option<&str>,
        idle_gap_mins: u64,
        force_new_boundary: bool,
    ) -> MemoryResult<(String, bool)> {
        self.resolve_message_task(
            session_id,
            explicit_task_id,
            idle_gap_mins,
            force_new_boundary,
            "",
        )
    }

    pub(crate) fn resolve_message_task(
        &mut self,
        session_id: &str,
        explicit_task_id: Option<&str>,
        idle_gap_mins: u64,
        force_new_boundary: bool,
        subject: &str,
    ) -> MemoryResult<(String, bool)> {
        let now = now_ms();
        let session = session_id.trim();
        let session = if session.is_empty() {
            "default"
        } else {
            session
        };
        let tx = self.db.transaction()?;

        if let Some(tid) = explicit_task_id.map(str::trim).filter(|s| !s.is_empty()) {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?)",
                [tid],
                |r| r.get(0),
            )?;
            if !exists {
                tx.execute(
                    "INSERT INTO tasks(task_id, agent_id, session_id, title, status, started_ms, updated_ms)
                     VALUES (?, ?, ?, ?, 'open', ?, ?)",
                    params![tid, self.agent_id, session, format!("Task {tid}"), now, now],
                )?;
            }
            tx.commit()?;
            return Ok((tid.to_owned(), !exists));
        }

        let open_task: Option<(String, i64, String)> = tx
            .query_row(
                "SELECT task_id, updated_ms, goal FROM tasks
                 WHERE session_id=? AND status='open'
                 ORDER BY updated_ms DESC LIMIT 1",
                [session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        let gap_ms = (idle_gap_mins as i64) * 60_000;
        if let Some((tid, last_updated, goal)) = open_task {
            if !force_new_boundary
                && (now - last_updated) <= gap_ms
                && episodes::boundary(&goal, subject).is_none()
            {
                tx.execute(
                    "UPDATE tasks SET updated_ms=? WHERE task_id=?",
                    params![now, tid],
                )?;
                tx.commit()?;
                return Ok((tid, false));
            }
            tx.execute(
                "UPDATE tasks SET status='completed', updated_ms=? WHERE task_id=?",
                params![now, tid],
            )?;
        }

        let new_tid = format!(
            "task-{}",
            crate::store::mint_random_hex(16).map_err(|e| MemoryError::External(e.to_string()))?
        );
        tx.execute(
            "INSERT INTO tasks(task_id, agent_id, session_id, title, goal,status, started_ms, updated_ms)
             VALUES (?, ?, ?, ?, ?, 'open', ?, ?)",
            params![new_tid, self.agent_id, session, format!("Session {session}"), subject.chars().take(512).collect::<String>(),now, now],
        )?;
        tx.commit()?;
        Ok((new_tid, true))
    }

    pub fn increment_task_messages(&mut self, task_id: &str, count: i64) -> MemoryResult<()> {
        let now = now_ms();
        self.db.execute(
            "UPDATE tasks SET message_count = message_count + ?, updated_ms = ? WHERE task_id = ?",
            params![count, now, task_id],
        )?;
        Ok(())
    }

    pub fn task_traces(&self, task_id: &str, limit: usize) -> MemoryResult<Vec<MemoryItem>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding IS NOT NULL, embedding_model,
                    created_ms, updated_ms, last_accessed_ms
             FROM memories
             WHERE task_id=? AND tier='l1'
             ORDER BY created_ms ASC, id ASC
             LIMIT ?",
        )?;
        let rows = stmt
            .query_map(params![task_id, limit as i64], row_to_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_task_summary(
        &mut self,
        task_id: &str,
        title: &str,
        goal: &str,
        summary: &str,
        key_steps: &[String],
        outcome: &str,
        artifacts: &[String],
        mark_completed: bool,
    ) -> MemoryResult<TaskRecord> {
        let now = now_ms();
        let status = if mark_completed { "completed" } else { "open" };
        let updated = self.db.execute(
            "UPDATE tasks SET title=?, goal=?, summary=?, key_steps=?, outcome=?, artifacts=?,
                              status=?, updated_ms=?
             WHERE task_id=?",
            params![
                title.trim(),
                goal.trim(),
                summary.trim(),
                serde_json::to_string(key_steps).unwrap_or_else(|_| "[]".into()),
                outcome.trim(),
                serde_json::to_string(artifacts).unwrap_or_else(|_| "[]".into()),
                status,
                now,
                task_id,
            ],
        )?;
        if updated == 0 {
            return Err(MemoryError::NotFound(format!("task '{task_id}' not found")));
        }
        self.get_task(task_id)
    }

    pub fn get_task(&self, task_id: &str) -> MemoryResult<TaskRecord> {
        self.db
            .query_row(
                "SELECT task_id, agent_id, session_id, title, goal, summary, key_steps,
                        outcome, artifacts, message_count, status, started_ms, updated_ms
                 FROM tasks WHERE task_id=?",
                [task_id],
                row_to_task,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound(format!("task '{task_id}' not found")))
    }

    pub fn list_tasks(&self, limit: usize, offset: usize) -> MemoryResult<(Vec<TaskRecord>, i64)> {
        let total: i64 = self
            .db
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))?;
        let mut stmt = self.db.prepare_cached(
            "SELECT task_id, agent_id, session_id, title, goal, summary, key_steps,
                    outcome, artifacts, message_count, status, started_ms, updated_ms
             FROM tasks
             ORDER BY updated_ms DESC
             LIMIT ? OFFSET ?",
        )?;
        let rows = stmt
            .query_map(
                params![limit.clamp(1, 200) as i64, offset as i64],
                row_to_task,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((rows, total))
    }

    pub fn list_open_tasks(&self, limit: usize) -> MemoryResult<Vec<TaskRecord>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT task_id, agent_id, session_id, title, goal, summary, key_steps,
                    outcome, artifacts, message_count, status, started_ms, updated_ms
             FROM tasks
             WHERE status='open'
             ORDER BY updated_ms DESC
             LIMIT ?",
        )?;
        let rows = stmt
            .query_map([limit.clamp(1, 200) as i64], row_to_task)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn mark_task_completed_empty(&mut self, task_id: &str) -> MemoryResult<TaskRecord> {
        let now = now_ms();
        let updated = self.db.execute(
            "UPDATE tasks SET status='completed', updated_ms=? WHERE task_id=?",
            params![now, task_id],
        )?;
        if updated == 0 {
            return Err(MemoryError::NotFound(format!("task '{task_id}' not found")));
        }
        self.get_task(task_id)
    }

    pub fn top_tier_memories(
        &self,
        tier: MemoryTier,
        limit: usize,
    ) -> MemoryResult<Vec<MemoryItem>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding IS NOT NULL, embedding_model,
                    created_ms, updated_ms, last_accessed_ms
             FROM memories
             WHERE tier=? AND status='active'
             ORDER BY value_score DESC, importance DESC, updated_ms DESC
             LIMIT ?",
        )?;
        let rows = stmt
            .query_map(
                params![tier.as_str(), limit.clamp(1, 200) as i64],
                row_to_memory,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn upsert_skill(&mut self, input: UpsertSkillInput) -> MemoryResult<SkillItem> {
        let slug = sanitize_slug(&input.slug);
        let name = input.name.trim();
        let desc = input.description.trim();
        if name.is_empty() || desc.is_empty() {
            return Err(MemoryError::Invalid(
                "skill name and description must not be empty".into(),
            ));
        }
        let tags = sanitize_tags(&input.tags)?;
        let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
        let proc_json = serde_json::to_string(&input.procedure).unwrap_or_else(|_| "[]".into());
        let src_json =
            serde_json::to_string(&input.source_memory_ids).unwrap_or_else(|_| "[]".into());
        let now = now_ms();
        let (emb_blob, emb_model, emb_dim, space) = embedding_columns(input.embedding);

        let tx = self.db.transaction()?;
        let existing: Option<(i64, i64, bool)> = tx
            .query_row(
                "SELECT id, version, name=? AND description=? AND invocation_guide=?
                 FROM skills WHERE slug=?",
                params![name, desc, input.invocation_guide.trim(), slug],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        if let Some((id, prev_ver, same_text)) = existing {
            tx.execute(
                "UPDATE skills SET name=?, description=?, invocation_guide=?, procedure_json=?,
                                   tags=?, source_memory_ids=?, version=?, quality_score=?,
                                   status='active',
                                   embedding=CASE WHEN ?9 THEN ?10 ELSE embedding END,
                                   embedding_model=CASE WHEN ?9 THEN ?11 ELSE embedding_model END,
                                   embedding_dim=CASE WHEN ?9 THEN ?12 ELSE embedding_dim END,
                                   embedding_space=CASE WHEN ?9 THEN ?13 ELSE embedding_space END,
                                   updated_ms=?14 WHERE id=?15",
                params![
                    name,
                    desc,
                    input.invocation_guide.trim(),
                    proc_json,
                    tags_json,
                    src_json,
                    prev_ver + 1,
                    input.quality_score.clamp(0.0, 1.0),
                    emb_blob.is_some() || !same_text,
                    emb_blob,
                    emb_model,
                    emb_dim,
                    space,
                    now,
                    id,
                ],
            )?;
        } else {
            tx.execute(
                "INSERT INTO skills(
                     agent_id, slug, name, description, invocation_guide, procedure_json,
                     tags, source_memory_ids, version, quality_score, usage_count, status,
                     embedding, embedding_model, embedding_dim, embedding_space, created_ms, updated_ms
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, ?, 0, 'active', ?, ?, ?, ?, ?, ?)",
                params![
                    self.agent_id,
                    slug,
                    name,
                    desc,
                    input.invocation_guide.trim(),
                    proc_json,
                    tags_json,
                    src_json,
                    input.quality_score.clamp(0.0, 1.0),
                    emb_blob,
                    emb_model,
                    emb_dim,
                    space,
                    now,
                    now,
                ],
            )?;
        }
        tx.commit()?;

        let skill = self.get_skill(&slug)?;
        self.write_skill_markdown(&skill)?;
        Ok(skill)
    }

    fn write_skill_markdown(&self, skill: &SkillItem) -> MemoryResult<()> {
        let dir = self.agent_dir.join("skills");
        ensure_private_dir(&dir).map_err(|e| MemoryError::Config(e.to_string()))?;
        let path = dir.join(format!("{}.md", skill.slug));
        let mut md = format!(
            "---\nslug: {}\nname: {}\nagent_id: {}\nversion: {}\ntags: [{}]\n---\n\n# {}\n\n{}\n",
            skill.slug,
            skill.name,
            skill.agent_id,
            skill.version,
            skill.tags.join(", "),
            skill.name,
            skill.description
        );
        if !skill.invocation_guide.is_empty() {
            md.push_str(&format!(
                "\n## Invocation Guide\n\n{}\n",
                skill.invocation_guide
            ));
        }
        if !skill.procedure.is_empty() {
            md.push_str("\n## Procedure\n\n");
            for (idx, step) in skill.procedure.iter().enumerate() {
                md.push_str(&format!("{}. {}\n", idx + 1, step));
            }
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| MemoryError::Config(format!("failed to write skill file: {e}")))?;
        file.write_all(md.as_bytes())
            .map_err(|e| MemoryError::Config(format!("failed to write skill file: {e}")))?;
        Ok(())
    }

    pub fn record_skill_use(&mut self, slug: &str, request_id: &str) -> MemoryResult<SkillItem> {
        let request_id = request_id.trim();
        if request_id.is_empty() || request_id.len() > 128 {
            return Err(MemoryError::Invalid(
                "request_id must be 1..=128 bytes".into(),
            ));
        }
        let skill = self.get_skill(slug)?;
        self.db.execute(
            "INSERT INTO skill_uses(skill_id, request_id, version, created_ms)
             VALUES (?, ?, ?, ?) ON CONFLICT(skill_id, request_id) DO NOTHING",
            params![skill.id, request_id, skill.version, now_ms()],
        )?;
        self.get_skill(slug)
    }

    // The legacy skills.usage_count column has only ever counted search hits.
    // Preserve those counts separately from explicit, idempotent use reports.
    pub fn get_skill(&self, slug: &str) -> MemoryResult<SkillItem> {
        let skill_dir = self.agent_dir.join("skills");
        self.db
            .query_row(
                "SELECT id, agent_id, slug, name, description, invocation_guide, procedure_json,
                        tags, source_memory_ids, version, quality_score, usage_count, status,
                        embedding IS NOT NULL, embedding_model, created_ms, updated_ms,
                        (SELECT count(*) FROM skill_uses WHERE skill_id=skills.id)
                 FROM skills WHERE slug=?",
                [slug],
                |r| row_to_skill(r, &skill_dir),
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound(format!("skill '{slug}' not found")))
    }

    pub fn list_skills(&self, limit: usize, offset: usize) -> MemoryResult<(Vec<SkillItem>, i64)> {
        let total: i64 = self.db.query_row(
            "SELECT count(*) FROM skills WHERE status='active'",
            [],
            |r| r.get(0),
        )?;
        let skill_dir = self.agent_dir.join("skills");
        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, slug, name, description, invocation_guide, procedure_json,
                    tags, source_memory_ids, version, quality_score, usage_count, status,
                    embedding IS NOT NULL, embedding_model, created_ms, updated_ms,
                    (SELECT count(*) FROM skill_uses WHERE skill_id=skills.id)
             FROM skills
             WHERE status='active'
             ORDER BY quality_score DESC, updated_ms DESC
             LIMIT ? OFFSET ?",
        )?;
        let items = stmt
            .query_map(params![limit.clamp(1, 200) as i64, offset as i64], |r| {
                row_to_skill(r, &skill_dir)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((items, total))
    }

    pub fn delete_skill(&mut self, slug: &str) -> MemoryResult<bool> {
        let deleted = self.db.execute("DELETE FROM skills WHERE slug=?", [slug])?;
        if deleted == 0 {
            return Err(MemoryError::NotFound(format!("skill '{slug}' not found")));
        }
        let path = self.agent_dir.join("skills").join(format!("{slug}.md"));
        let _ = fs::remove_file(path);
        Ok(true)
    }

    fn record_accesses(
        &mut self,
        mem_ids: &[i64],
        skill_slugs: &[String],
        now: i64,
    ) -> MemoryResult<()> {
        let tx = self.db.transaction()?;
        if !mem_ids.is_empty() {
            let mut stmt = tx.prepare_cached(
                "UPDATE memories SET access_count=access_count+1, last_accessed_ms=? WHERE id=?",
            )?;
            for &id in mem_ids {
                let _ = stmt.execute(params![now, id]);
            }
        }
        if !skill_slugs.is_empty() {
            let mut stmt =
                tx.prepare_cached("UPDATE skills SET usage_count=usage_count+1 WHERE slug=?")?;
            for slug in skill_slugs {
                let _ = stmt.execute([slug]);
            }
        }
        tx.commit()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn search_memories_with_embeddings(
        &self,
        query: &str,
        query_embedding: Option<&EmbeddedVector>,
        tier_set: &BTreeSet<&str>,
        tag_filter: Option<&[String]>,
        candidate_limit: usize,
        rrf_k: f64,
        recency_decay_days: f64,
        now: i64,
    ) -> MemoryResult<Vec<(SearchHit, Option<Vec<f32>>)>> {
        let mut fts_ranks: HashMap<i64, usize> = HashMap::new();
        if let Some(fts_query) = build_fts_query(query) {
            let mut stmt = self.db.prepare_cached(
                "SELECT m.id, bm25(memories_fts, 2.0, 1.0, 1.5) AS rank
                 FROM memories_fts
                 JOIN memories m ON m.id = memories_fts.rowid
                 WHERE memories_fts MATCH ?1 AND m.status = 'active'
                 ORDER BY rank ASC
                 LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![fts_query, (candidate_limit * 3) as i64], |r| {
                    r.get::<_, i64>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (idx, id) in rows.into_iter().enumerate() {
                fts_ranks.insert(id, idx + 1);
            }
        }

        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, tier, title, content, tags, metadata, session_id, task_id,
                    request_id, importance, value_score, access_count, status,
                    consolidated_into, embedding, embedding_model,
                    created_ms, updated_ms, last_accessed_ms, embedding_dim, embedding_space
             FROM memories
             WHERE status='active'
             ORDER BY updated_ms DESC
             LIMIT 2000",
        )?;

        struct Candidate {
            item: MemoryItem,
            emb: Option<Vec<f32>>,
            fts_rank: Option<usize>,
            substr_score: f64,
            vec_score: Option<f64>,
        }

        let mut candidates = Vec::new();
        let rows = stmt.query_map([], |r| {
            let present = !matches!(r.get_ref(15)?, rusqlite::types::ValueRef::Null);
            let item = row_to_memory_with_blob(r, present)?;
            Ok((item, compatible_embedding(query_embedding, r)))
        })?;

        for row in rows {
            let (item, decoded) = row?;
            if !tier_set.contains(item.tier.as_str()) {
                continue;
            }
            if let Some(required_tags) = tag_filter {
                if !required_tags.is_empty() && !required_tags.iter().all(|t| item.tags.contains(t))
                {
                    continue;
                }
            }
            let fts_rank = fts_ranks.get(&item.id).copied();
            let substr_score = substring_relevance(query, &item.title, &item.content, &item.tags);
            let vec_score = query_embedding
                .and_then(|q_vec| {
                    decoded
                        .as_deref()
                        .and_then(|v| cosine_similarity(&q_vec.values, v))
                })
                .filter(|&sim| sim > 0.15);

            if fts_rank.is_some() || substr_score > 0.0 || vec_score.is_some() {
                candidates.push(Candidate {
                    item,
                    emb: decoded,
                    fts_rank,
                    substr_score,
                    vec_score,
                });
            }
        }

        let mut vec_order: Vec<(i64, f64)> = candidates
            .iter()
            .filter_map(|c| c.vec_score.map(|s| (c.item.id, s)))
            .collect();
        vec_order.sort_by(|a, b| b.1.total_cmp(&a.1));
        let vec_ranks: HashMap<i64, usize> = vec_order
            .into_iter()
            .enumerate()
            .map(|(i, (id, _))| (id, i + 1))
            .collect();

        let mut sub_order: Vec<(i64, f64)> = candidates
            .iter()
            .filter(|c| c.substr_score > 0.0)
            .map(|c| (c.item.id, c.substr_score))
            .collect();
        sub_order.sort_by(|a, b| b.1.total_cmp(&a.1));
        let sub_ranks: HashMap<i64, usize> = sub_order
            .into_iter()
            .enumerate()
            .map(|(i, (id, _))| (id, i + 1))
            .collect();

        let mut hits = Vec::with_capacity(candidates.len());
        for c in candidates {
            let mut rrf = 0.0;
            if let Some(rank) = c.fts_rank {
                rrf += 1.0 / (rrf_k + rank as f64);
            } else if let Some(rank) = sub_ranks.get(&c.item.id) {
                rrf += 0.85 / (rrf_k + *rank as f64);
            }
            if let Some(rank) = vec_ranks.get(&c.item.id) {
                rrf += 1.15 / (rrf_k + *rank as f64);
            }
            let age_days = ((now - c.item.updated_ms).max(0) as f64) / 86_400_000.0;
            let recency = 0.85 + 0.15 * (-age_days / recency_decay_days).exp();
            let quality = (0.8 + 0.2 * c.item.importance)
                * (0.75 + 0.25 * c.item.value_score.clamp(0.1, 3.0))
                * c.item.tier.tier_weight();
            hits.push((
                SearchHit {
                    scope: c.item.tier.as_str().to_owned(),
                    score: rrf * recency * quality,
                    fts_rank: c.fts_rank,
                    vector_score: c.vec_score,
                    id: c.item.id.to_string(),
                    agent_id: Some(c.item.agent_id),
                    doc_id: None,
                    title: c.item.title,
                    content: c.item.content,
                    tags: c.item.tags,
                    metadata: c.item.metadata,
                    created_ms: c.item.created_ms,
                    updated_ms: c.item.updated_ms,
                },
                c.emb,
            ));
        }

        hits.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
        hits.truncate(candidate_limit);
        Ok(hits)
    }

    fn search_skills_with_embeddings(
        &self,
        query: &str,
        query_embedding: Option<&EmbeddedVector>,
        tag_filter: Option<&[String]>,
        candidate_limit: usize,
        rrf_k: f64,
    ) -> MemoryResult<Vec<(SearchHit, Option<Vec<f32>>)>> {
        let mut fts_ranks: HashMap<i64, usize> = HashMap::new();
        if let Some(fts_query) = build_fts_query(query) {
            let mut stmt = self.db.prepare_cached(
                "SELECT s.id, bm25(skills_fts, 2.5, 1.5, 1.0, 1.5) AS rank
                 FROM skills_fts
                 JOIN skills s ON s.id = skills_fts.rowid
                 WHERE skills_fts MATCH ?1 AND s.status = 'active'
                 ORDER BY rank ASC
                 LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![fts_query, (candidate_limit * 2) as i64], |r| {
                    r.get::<_, i64>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (idx, id) in rows.into_iter().enumerate() {
                fts_ranks.insert(id, idx + 1);
            }
        }

        let skill_dir = self.agent_dir.join("skills");
        let mut stmt = self.db.prepare_cached(
            "SELECT id, agent_id, slug, name, description, invocation_guide, procedure_json,
                    tags, source_memory_ids, version, quality_score, usage_count, status,
                    embedding, embedding_model, created_ms, updated_ms, 0 AS reported_uses,
                    embedding_dim, embedding_space
             FROM skills WHERE status='active' ORDER BY quality_score DESC LIMIT 500",
        )?;

        struct Cand {
            skill: SkillItem,
            emb: Option<Vec<f32>>,
            fts_rank: Option<usize>,
            substr_score: f64,
            vec_score: Option<f64>,
        }

        let mut cands = Vec::new();
        let rows = stmt.query_map([], |r| {
            let present = !matches!(r.get_ref(13)?, rusqlite::types::ValueRef::Null);
            let skill = row_to_skill_with_blob(r, &skill_dir, present)?;
            Ok((skill, compatible_embedding(query_embedding, r)))
        })?;

        for row in rows {
            let (skill, decoded) = row?;
            if let Some(required_tags) = tag_filter {
                if !required_tags.is_empty()
                    && !required_tags.iter().all(|t| skill.tags.contains(t))
                {
                    continue;
                }
            }
            let fts_rank = fts_ranks.get(&skill.id).copied();
            let body = format!("{}\n{}", skill.description, skill.invocation_guide);
            let substr_score = substring_relevance(query, &skill.name, &body, &skill.tags);
            let vec_score = query_embedding
                .and_then(|q_vec| {
                    decoded
                        .as_deref()
                        .and_then(|v| cosine_similarity(&q_vec.values, v))
                })
                .filter(|&sim| sim > 0.15);
            if fts_rank.is_some() || substr_score > 0.0 || vec_score.is_some() {
                cands.push(Cand {
                    skill,
                    emb: decoded,
                    fts_rank,
                    substr_score,
                    vec_score,
                });
            }
        }

        let mut vec_order: Vec<(i64, f64)> = cands
            .iter()
            .filter_map(|c| c.vec_score.map(|s| (c.skill.id, s)))
            .collect();
        vec_order.sort_by(|a, b| b.1.total_cmp(&a.1));
        let vec_ranks: HashMap<i64, usize> = vec_order
            .into_iter()
            .enumerate()
            .map(|(i, (id, _))| (id, i + 1))
            .collect();

        let mut hits = Vec::with_capacity(cands.len());
        for c in cands {
            let mut rrf = 0.0;
            if let Some(rank) = c.fts_rank {
                rrf += 1.0 / (rrf_k + rank as f64);
            } else if c.substr_score > 0.0 {
                rrf += 0.85 / (rrf_k + 1.0);
            }
            if let Some(rank) = vec_ranks.get(&c.skill.id) {
                rrf += 1.15 / (rrf_k + *rank as f64);
            }
            // MemOS three-tier retrieval prioritizes crystallized skills slightly higher when matched
            let score = rrf * (1.28 * (0.75 + 0.25 * c.skill.quality_score));
            let content = if c.skill.invocation_guide.is_empty() {
                c.skill.description.clone()
            } else {
                format!(
                    "{}\n\nGuide: {}",
                    c.skill.description, c.skill.invocation_guide
                )
            };
            hits.push((
                SearchHit {
                    scope: "skill".into(),
                    score,
                    fts_rank: c.fts_rank,
                    vector_score: c.vec_score,
                    id: c.skill.slug.clone(),
                    agent_id: Some(c.skill.agent_id),
                    doc_id: None,
                    title: c.skill.name,
                    content,
                    tags: c.skill.tags,
                    metadata: json!({
                        "version": c.skill.version,
                        "procedure": c.skill.procedure,
                        "skill_file": c.skill.skill_file,
                    }),
                    created_ms: c.skill.created_ms,
                    updated_ms: c.skill.updated_ms,
                },
                c.emb,
            ));
        }
        hits.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
        hits.truncate(candidate_limit);
        Ok(hits)
    }

    pub fn agent_stats(&self, in_roster: bool) -> MemoryResult<(AgentStats, i64)> {
        let mut l1_count = 0;
        let mut l2_count = 0;
        let mut l3_count = 0;
        let mut unconsolidated_l1 = 0;
        let mut unconsolidated_l2 = 0;
        let mut latest_ms: Option<i64> = None;

        let mut stmt = self.db.prepare_cached(
            "SELECT tier, count(*),
                    sum(CASE WHEN status='active' AND consolidated_into IS NULL THEN 1 ELSE 0 END),
                    max(updated_ms)
             FROM memories GROUP BY tier",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?;
        for row in rows {
            let (tier, count, uncons, latest) = row?;
            match tier.as_str() {
                "l1" => {
                    l1_count += count;
                    unconsolidated_l1 += uncons;
                }
                "l2" => {
                    l2_count += count;
                    unconsolidated_l2 += uncons;
                }
                "l3" => l3_count += count,
                _ => {}
            }
            if let Some(ts) = latest {
                latest_ms = Some(latest_ms.map_or(ts, |prev| prev.max(ts)));
            }
        }
        let skill_count: i64 = self.db.query_row(
            "SELECT count(*) FROM skills WHERE status='active'",
            [],
            |r| r.get(0),
        )?;
        let task_count: i64 = self
            .db
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))?;
        let embedded_memories: i64 = self.db.query_row(
            "SELECT count(*) FROM memories WHERE embedding IS NOT NULL",
            [],
            |r| r.get(0),
        )?;

        Ok((
            AgentStats {
                agent_id: self.agent_id.clone(),
                in_roster,
                storage_dir: self.agent_dir.display().to_string(),
                l1_count,
                l2_count,
                l3_count,
                skill_count,
                task_count,
                unconsolidated_l1,
                unconsolidated_l2,
                latest_ms,
            },
            embedded_memories,
        ))
    }

    pub fn close(self) -> MemoryResult<()> {
        let _ = self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        if let Err((conn, err)) = self.db.close() {
            drop(conn);
            return Err(MemoryError::Storage(err));
        }
        Ok(())
    }
}

/// Shared Knowledge Base store (`<memory_dir>/shared/kb.sqlite3`) accessible by all Agent IDs.
pub struct SharedKbStore {
    db: Connection,
}

impl SharedKbStore {
    pub fn open(path: &Path) -> MemoryResult<Self> {
        let db = Connection::open(path)?;
        database::before_write(&db, Kind::Knowledge)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;

             CREATE TABLE IF NOT EXISTS kb_documents (
                 doc_id TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 source TEXT NOT NULL DEFAULT '',
                 content TEXT NOT NULL,
                 content_hash TEXT NOT NULL,
                 tags TEXT NOT NULL DEFAULT '[]',
                 metadata TEXT NOT NULL DEFAULT '{}',
                 created_by TEXT NOT NULL,
                 created_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS kb_chunks (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 doc_id TEXT NOT NULL REFERENCES kb_documents(doc_id) ON DELETE CASCADE,
                 chunk_index INTEGER NOT NULL,
                 content TEXT NOT NULL,
                 content_hash TEXT NOT NULL,
                 embedding BLOB,
                 embedding_model TEXT,
                 embedding_dim INTEGER,
                 created_ms INTEGER NOT NULL,
                 UNIQUE(doc_id, chunk_index)
             );

             CREATE INDEX IF NOT EXISTS idx_kb_chunks_doc ON kb_chunks(doc_id, chunk_index);

             CREATE VIRTUAL TABLE IF NOT EXISTS kb_chunks_fts USING fts5(
                 chunk_id UNINDEXED,
                 doc_id UNINDEXED,
                 title,
                 content,
                 tags,
                 tokenize='unicode61'
             );",
        )?;
        database::finish(&db, Kind::Knowledge)?;
        Ok(Self { db })
    }

    pub fn upsert_document(
        &mut self,
        input: UpsertKbDocument,
        chunks_with_embeddings: Vec<ChunkWithEmbedding>,
    ) -> MemoryResult<KbDocumentDetail> {
        let title = input.title.trim();
        let content = input.content.trim();
        if title.is_empty() || title.len() > MAX_TITLE_BYTES {
            return Err(MemoryError::Invalid(format!(
                "title must be 1..={MAX_TITLE_BYTES} bytes"
            )));
        }
        if content.is_empty() || content.len() > MAX_KB_CONTENT_BYTES {
            return Err(MemoryError::Invalid(format!(
                "content must be 1..={MAX_KB_CONTENT_BYTES} bytes"
            )));
        }
        let tags = sanitize_tags(&input.tags)?;
        let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
        let meta = if input.metadata.is_object() {
            input.metadata
        } else if input.metadata.is_null() {
            json!({})
        } else {
            return Err(MemoryError::Invalid(
                "metadata must be a JSON object".into(),
            ));
        };
        let meta_json = meta.to_string();
        let content_hash = sha256_hex(&format!("{title}\0{content}"));
        let doc_id = match input
            .doc_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(id) if id.len() <= 128 => id.to_owned(),
            Some(_) => return Err(MemoryError::Invalid("doc_id must be <= 128 bytes".into())),
            None => format!("kb-{}", &content_hash[..16]),
        };
        let now = now_ms();

        let tx = self.db.transaction()?;
        let existing_created: Option<i64> = tx
            .query_row(
                "SELECT created_ms FROM kb_documents WHERE doc_id=?",
                [&doc_id],
                |r| r.get(0),
            )
            .optional()?;
        let created_ms = existing_created.unwrap_or(now);

        tx.execute(
            "INSERT INTO kb_documents(
                 doc_id, title, source, content, content_hash, tags, metadata,
                 created_by, created_ms, updated_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(doc_id) DO UPDATE SET
                 title=excluded.title,
                 source=excluded.source,
                 content=excluded.content,
                 content_hash=excluded.content_hash,
                 tags=excluded.tags,
                 metadata=excluded.metadata,
                 updated_ms=excluded.updated_ms",
            params![
                doc_id,
                title,
                input.source.trim(),
                content,
                content_hash,
                tags_json,
                meta_json,
                input.created_by,
                created_ms,
                now,
            ],
        )?;

        tx.execute("DELETE FROM kb_chunks_fts WHERE doc_id=?", [&doc_id])?;
        tx.execute("DELETE FROM kb_chunks WHERE doc_id=?", [&doc_id])?;

        {
            let mut insert_chunk = tx.prepare_cached(
                "INSERT INTO kb_chunks(
                     doc_id, chunk_index, content, content_hash,
                     embedding, embedding_model, embedding_dim, embedding_space, created_ms
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?;
            let mut insert_fts = tx.prepare_cached(
                "INSERT INTO kb_chunks_fts(chunk_id, doc_id, title, content, tags)
                 VALUES (?, ?, ?, ?, ?)",
            )?;
            for (idx, (chunk_content, emb)) in chunks_with_embeddings.into_iter().enumerate() {
                let c_hash = sha256_hex(&chunk_content);
                let (blob, model, dim, space) = embedding_columns(emb);
                insert_chunk.execute(params![
                    doc_id,
                    idx as i64,
                    chunk_content,
                    c_hash,
                    blob,
                    model,
                    dim,
                    space,
                    now,
                ])?;
                let chunk_id = tx.last_insert_rowid();
                insert_fts.execute(params![chunk_id, doc_id, title, chunk_content, tags_json])?;
            }
        }

        tx.commit()?;
        self.get_document(&doc_id)
    }

    pub fn get_document(&self, doc_id: &str) -> MemoryResult<KbDocumentDetail> {
        let mut doc = self
            .db
            .query_row(
                "SELECT d.doc_id, d.title, d.source, d.content, d.tags, d.metadata,
                        d.created_by, d.created_ms, d.updated_ms,
                        (SELECT count(*) FROM kb_chunks c WHERE c.doc_id=d.doc_id),
                        (SELECT EXISTS(SELECT 1 FROM kb_chunks c WHERE c.doc_id=d.doc_id AND c.embedding IS NOT NULL))
                 FROM kb_documents d WHERE d.doc_id=?",
                [doc_id],
                row_to_kb_doc,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound(format!("kb document '{doc_id}' not found")))?;

        let mut stmt = self.db.prepare_cached(
            "SELECT id, doc_id, chunk_index, content, embedding IS NOT NULL, embedding_model, created_ms
             FROM kb_chunks WHERE doc_id=? ORDER BY chunk_index ASC",
        )?;
        let chunks = stmt
            .query_map([doc_id], |r| {
                Ok(KbChunk {
                    id: r.get(0)?,
                    doc_id: r.get(1)?,
                    chunk_index: r.get::<_, i64>(2)? as usize,
                    content: r.get(3)?,
                    has_embedding: r.get(4)?,
                    embedding_model: r.get(5)?,
                    created_ms: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        doc.chunk_count = chunks.len();
        Ok(KbDocumentDetail {
            document: doc,
            chunks,
        })
    }

    pub fn list_documents(
        &self,
        tag_filter: Option<&str>,
        query_filter: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> MemoryResult<(Vec<KbDocument>, i64)> {
        let limit = limit.clamp(1, 200) as i64;
        let offset = offset as i64;
        let tag_pat = tag_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|t| format!("%\"{t}\"%"));
        let q_pat = query_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|q| format!("%{}%", q.to_lowercase()));

        let total: i64 = self.db.query_row(
            "SELECT count(*) FROM kb_documents
             WHERE (?1 IS NULL OR tags LIKE ?1)
               AND (?2 IS NULL OR lower(title) LIKE ?2 OR lower(content) LIKE ?2 OR lower(source) LIKE ?2 OR lower(tags) LIKE ?2)",
            params![tag_pat, q_pat],
            |r| r.get(0),
        )?;

        let mut stmt = self.db.prepare_cached(
            "SELECT d.doc_id, d.title, d.source, d.content, d.tags, d.metadata,
                    d.created_by, d.created_ms, d.updated_ms,
                    (SELECT count(*) FROM kb_chunks c WHERE c.doc_id=d.doc_id),
                    (SELECT EXISTS(SELECT 1 FROM kb_chunks c WHERE c.doc_id=d.doc_id AND c.embedding IS NOT NULL))
             FROM kb_documents d
             WHERE (?1 IS NULL OR d.tags LIKE ?1)
               AND (?2 IS NULL OR lower(d.title) LIKE ?2 OR lower(d.content) LIKE ?2 OR lower(d.source) LIKE ?2 OR lower(d.tags) LIKE ?2)
             ORDER BY d.updated_ms DESC, d.doc_id ASC
             LIMIT ?3 OFFSET ?4",
        )?;
        let docs = stmt
            .query_map(params![tag_pat, q_pat, limit, offset], row_to_kb_doc)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok((docs, total))
    }

    pub fn delete_document(&mut self, doc_id: &str) -> MemoryResult<bool> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM kb_chunks_fts WHERE doc_id=?", [doc_id])?;
        let deleted = tx.execute("DELETE FROM kb_documents WHERE doc_id=?", [doc_id])?;
        tx.commit()?;
        if deleted == 0 {
            return Err(MemoryError::NotFound(format!(
                "kb document '{doc_id}' not found"
            )));
        }
        Ok(true)
    }

    fn search_chunks_with_embeddings(
        &self,
        query: &str,
        query_embedding: Option<&EmbeddedVector>,
        tag_filter: Option<&[String]>,
        candidate_limit: usize,
        rrf_k: f64,
    ) -> MemoryResult<Vec<(SearchHit, Option<Vec<f32>>)>> {
        let mut fts_ranks: HashMap<i64, usize> = HashMap::new();
        if let Some(fts_query) = build_fts_query(query) {
            let mut stmt = self.db.prepare_cached(
                "SELECT chunk_id, bm25(kb_chunks_fts, 0.0, 0.0, 2.0, 1.0, 1.5) AS rank
                 FROM kb_chunks_fts
                 WHERE kb_chunks_fts MATCH ?1
                 ORDER BY rank ASC
                 LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![fts_query, (candidate_limit * 3) as i64], |r| {
                    r.get::<_, i64>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (idx, chunk_id) in rows.into_iter().enumerate() {
                fts_ranks.insert(chunk_id, idx + 1);
            }
        }

        let mut stmt = self.db.prepare_cached(
            "SELECT c.id, c.doc_id, c.chunk_index, c.content, c.embedding,
                    d.title, d.source, d.tags, d.metadata, d.created_ms, d.updated_ms, c.embedding_model,
                    c.embedding_dim, c.embedding_space
             FROM kb_chunks c
             JOIN kb_documents d ON d.doc_id = c.doc_id
             ORDER BY d.updated_ms DESC, c.chunk_index ASC
             LIMIT 4000",
        )?;

        struct KbCandidate {
            chunk_id: i64,
            doc_id: String,
            chunk_index: i64,
            title: String,
            content: String,
            tags: Vec<String>,
            metadata: Value,
            created_ms: i64,
            updated_ms: i64,
            emb: Option<Vec<f32>>,
            fts_rank: Option<usize>,
            substr_score: f64,
            vec_score: Option<f64>,
        }

        let mut candidates = Vec::new();
        let rows = stmt.query_map([], |r| {
            let decoded = compatible_embedding(query_embedding, r);
            let tags: Vec<String> =
                serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default();
            let mut meta: Value =
                serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_else(|_| json!({}));
            let source: String = r.get(6)?;
            if !source.is_empty() && meta.is_object() {
                meta["source"] = source.into();
            }
            let chunk_index: i64 = r.get(2)?;
            if meta.is_object() {
                meta["chunk_index"] = chunk_index.into();
            }
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                chunk_index,
                r.get::<_, String>(3)?,
                decoded,
                r.get::<_, String>(5)?,
                tags,
                meta,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
            ))
        })?;

        for row in rows {
            let (
                chunk_id,
                doc_id,
                chunk_index,
                content,
                decoded,
                title,
                tags,
                metadata,
                created_ms,
                updated_ms,
            ) = row?;
            if let Some(required_tags) = tag_filter {
                if !required_tags.is_empty() && !required_tags.iter().all(|t| tags.contains(t)) {
                    continue;
                }
            }
            let fts_rank = fts_ranks.get(&chunk_id).copied();
            let substr_score = substring_relevance(query, &title, &content, &tags);
            let vec_score = query_embedding
                .and_then(|q_vec| {
                    decoded
                        .as_deref()
                        .and_then(|v| cosine_similarity(&q_vec.values, v))
                })
                .filter(|&sim| sim > 0.15);

            if fts_rank.is_some() || substr_score > 0.0 || vec_score.is_some() {
                candidates.push(KbCandidate {
                    chunk_id,
                    doc_id,
                    chunk_index,
                    title,
                    content,
                    tags,
                    metadata,
                    created_ms,
                    updated_ms,
                    emb: decoded,
                    fts_rank,
                    substr_score,
                    vec_score,
                });
            }
        }

        let mut vec_order: Vec<(i64, f64)> = candidates
            .iter()
            .filter_map(|c| c.vec_score.map(|s| (c.chunk_id, s)))
            .collect();
        vec_order.sort_by(|a, b| b.1.total_cmp(&a.1));
        let vec_ranks: HashMap<i64, usize> = vec_order
            .into_iter()
            .enumerate()
            .map(|(i, (id, _))| (id, i + 1))
            .collect();

        let mut sub_order: Vec<(i64, f64)> = candidates
            .iter()
            .filter(|c| c.substr_score > 0.0)
            .map(|c| (c.chunk_id, c.substr_score))
            .collect();
        sub_order.sort_by(|a, b| b.1.total_cmp(&a.1));
        let sub_ranks: HashMap<i64, usize> = sub_order
            .into_iter()
            .enumerate()
            .map(|(i, (id, _))| (id, i + 1))
            .collect();

        let mut hits = Vec::with_capacity(candidates.len());
        for c in candidates {
            let mut rrf = 0.0;
            if let Some(rank) = c.fts_rank {
                rrf += 1.0 / (rrf_k + rank as f64);
            } else if let Some(rank) = sub_ranks.get(&c.chunk_id) {
                rrf += 0.85 / (rrf_k + *rank as f64);
            }
            if let Some(rank) = vec_ranks.get(&c.chunk_id) {
                rrf += 1.15 / (rrf_k + *rank as f64);
            }
            hits.push((
                SearchHit {
                    scope: "kb".into(),
                    score: rrf * 1.05,
                    fts_rank: c.fts_rank,
                    vector_score: c.vec_score,
                    id: format!("{}#{}", c.doc_id, c.chunk_index),
                    agent_id: None,
                    doc_id: Some(c.doc_id),
                    title: c.title,
                    content: c.content,
                    tags: c.tags,
                    metadata: c.metadata,
                    created_ms: c.created_ms,
                    updated_ms: c.updated_ms,
                },
                c.emb,
            ));
        }

        hits.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
        hits.truncate(candidate_limit);
        Ok(hits)
    }

    pub fn stats(&self) -> MemoryResult<(i64, i64, i64)> {
        let docs: i64 = self
            .db
            .query_row("SELECT count(*) FROM kb_documents", [], |r| r.get(0))?;
        let chunks: i64 = self
            .db
            .query_row("SELECT count(*) FROM kb_chunks", [], |r| r.get(0))?;
        let embedded: i64 = self.db.query_row(
            "SELECT count(*) FROM kb_chunks WHERE embedding IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        Ok((docs, chunks, embedded))
    }
}

fn row_to_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryItem> {
    let has_emb: bool = r.get(15)?;
    row_to_memory_with_blob(r, has_emb)
}

fn row_to_memory_with_blob(
    r: &rusqlite::Row<'_>,
    has_embedding: bool,
) -> rusqlite::Result<MemoryItem> {
    let tier_str: String = r.get(2)?;
    let status_str: String = r.get(13)?;
    let tags_str: String = r.get(5)?;
    let meta_str: String = r.get(6)?;
    Ok(MemoryItem {
        id: r.get(0)?,
        agent_id: r.get(1)?,
        tier: MemoryTier::parse(&tier_str).unwrap_or(MemoryTier::L1),
        title: r.get(3)?,
        content: r.get(4)?,
        tags: serde_json::from_str(&tags_str).unwrap_or_default(),
        metadata: serde_json::from_str(&meta_str).unwrap_or_else(|_| json!({})),
        session_id: r.get(7)?,
        task_id: r.get(8)?,
        request_id: r.get(9)?,
        importance: r.get(10)?,
        value_score: r.get(11)?,
        access_count: r.get(12)?,
        status: MemoryStatus::parse(&status_str).unwrap_or(MemoryStatus::Active),
        consolidated_into: r.get(14)?,
        has_embedding,
        embedding_model: r.get(16)?,
        created_ms: r.get(17)?,
        updated_ms: r.get(18)?,
        last_accessed_ms: r.get(19)?,
    })
}

fn row_to_link(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryLink> {
    Ok(MemoryLink {
        source_id: r.get(0)?,
        target_id: r.get(1)?,
        relation: r.get(2)?,
        created_ms: r.get(3)?,
    })
}

fn row_to_feedback(r: &rusqlite::Row<'_>) -> rusqlite::Result<FeedbackEntry> {
    let kind_str: String = r.get(3)?;
    Ok(FeedbackEntry {
        id: r.get(0)?,
        memory_id: r.get(1)?,
        agent_id: r.get(2)?,
        kind: FeedbackKind::parse(&kind_str).unwrap_or(FeedbackKind::Reinforce),
        comment: r.get(4)?,
        delta: r.get(5)?,
        created_ms: r.get(6)?,
    })
}

fn row_to_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRecord> {
    Ok(TaskRecord {
        task_id: r.get(0)?,
        agent_id: r.get(1)?,
        session_id: r.get(2)?,
        title: r.get(3)?,
        goal: r.get(4)?,
        summary: r.get(5)?,
        key_steps: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
        outcome: r.get(7)?,
        artifacts: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
        message_count: r.get(9)?,
        status: r.get(10)?,
        started_ms: r.get(11)?,
        updated_ms: r.get(12)?,
    })
}

fn row_to_skill(r: &rusqlite::Row<'_>, skill_dir: &Path) -> rusqlite::Result<SkillItem> {
    row_to_skill_with_blob(r, skill_dir, r.get(13)?)
}

fn row_to_skill_with_blob(
    r: &rusqlite::Row<'_>,
    skill_dir: &Path,
    has_embedding: bool,
) -> rusqlite::Result<SkillItem> {
    let slug: String = r.get(2)?;
    Ok(SkillItem {
        id: r.get(0)?,
        agent_id: r.get(1)?,
        skill_file: skill_dir.join(format!("{slug}.md")).display().to_string(),
        slug,
        name: r.get(3)?,
        description: r.get(4)?,
        invocation_guide: r.get(5)?,
        procedure: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
        tags: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
        source_memory_ids: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
        version: r.get(9)?,
        quality_score: r.get(10)?,
        retrieval_count: r.get(11)?,
        usage_count: r.get(17)?,
        status: r.get(12)?,
        has_embedding,
        embedding_model: r.get(14)?,
        created_ms: r.get(15)?,
        updated_ms: r.get(16)?,
    })
}

fn row_to_kb_doc(r: &rusqlite::Row<'_>) -> rusqlite::Result<KbDocument> {
    let tags_str: String = r.get(4)?;
    let meta_str: String = r.get(5)?;
    Ok(KbDocument {
        doc_id: r.get(0)?,
        title: r.get(1)?,
        source: r.get(2)?,
        content: r.get(3)?,
        tags: serde_json::from_str(&tags_str).unwrap_or_default(),
        metadata: serde_json::from_str(&meta_str).unwrap_or_else(|_| json!({})),
        created_by: r.get(6)?,
        created_ms: r.get(7)?,
        updated_ms: r.get(8)?,
        chunk_count: r.get::<_, i64>(9)? as usize,
        has_embeddings: r.get(10)?,
    })
}
