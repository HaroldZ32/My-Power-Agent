use super::{encode_embedding, MemoryError, MemoryResult, MemoryStorageManager};
use crate::memory::config::EmbeddingConfig;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

pub(crate) mod work;

impl MemoryStorageManager {
    pub(crate) fn check_embedding_directory(&self, expected: &std::path::Path) -> MemoryResult<()> {
        use std::os::unix::fs::MetadataExt;
        let changed = || MemoryError::Conflict("embedding storage changed".into());
        if self.data_dir() != expected {
            return Err(changed());
        }
        if let Some(lease) = &self.lease {
            let held = lease.metadata().map_err(|_| changed())?;
            let actual = expected.symlink_metadata().map_err(|_| changed())?;
            if !actual.is_dir() || (actual.dev(), actual.ino()) != (held.dev(), held.ino()) {
                return Err(changed());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EmbeddingScope {
    Memory,
    Skill,
    Kb,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EmbeddingMode {
    Repair,
    Rebuild,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingRequest {
    pub scope: EmbeddingScope,
    pub agent_id: Option<String>,
    pub mode: EmbeddingMode,
    #[serde(default)]
    pub after_id: i64,
    pub limit: Option<usize>,
}

/// A local preview of a single bounded batch. Return this object unchanged
/// only after reviewing the destination, owner and identifiers.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingPreview<S = EmbeddingRequest> {
    pub request: S,
    pub endpoint: String,
    pub provider: String,
    pub model: String,
    pub dimensions: Option<usize>,
    pub space_revision: u32,
    pub ids: Vec<i64>,
    pub bytes: usize,
    pub done: bool,
    pub next_after_id: i64,
    pub confirmation: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EmbeddingReport {
    pub processed: usize,
    pub updated: usize,
    pub skipped: usize,
    pub next_after_id: i64,
    pub done: bool,
}

pub(crate) fn checked_limit(after_id: i64, limit: Option<usize>) -> MemoryResult<usize> {
    let limit = limit.unwrap_or(16);
    if !(1..=64).contains(&limit) || after_id < 0 {
        return Err(MemoryError::Invalid(
            "expected limit 1..=64 and nonnegative after_id".into(),
        ));
    }
    Ok(limit)
}

const SELECTED: &str = "id > ?1 AND (
                ?2 OR embedding IS NULL OR embedding_model IS NOT ?3 OR embedding_space IS NOT ?6
                OR embedding_dim IS NULL OR embedding_dim <= 0
                OR length(embedding) != embedding_dim * 4
                OR (?4 IS NOT NULL AND embedding_dim != ?4)
             )";

impl EmbeddingRequest {
    pub(crate) fn batch_limit(&self) -> MemoryResult<usize> {
        let limit = checked_limit(self.after_id, self.limit)?;
        if (self.scope == EmbeddingScope::Kb) == self.agent_id.is_some() {
            return Err(MemoryError::Invalid(
                "agent_id is required for memory and skill and forbidden for kb".into(),
            ));
        }
        Ok(limit)
    }

    fn connection<'a>(
        &self,
        manager: &'a mut MemoryStorageManager,
    ) -> MemoryResult<&'a mut Connection> {
        match self.agent_id.as_deref() {
            Some(id) if manager.has_agent_db(id)? => Ok(&mut manager.agent_mut(id)?.db),
            Some(_) => Err(MemoryError::NotFound(
                "agent memory database not found".into(),
            )),
            None => Ok(&mut manager.kb_mut().db),
        }
    }

    // The input expression is also the optimistic write guard. A row edited while
    // the provider was running must never receive its previous text's embedding.
    fn source(&self) -> (&'static str, &'static str, &'static str) {
        match self.scope {
            EmbeddingScope::Memory => (
                "memories", "status='active' AND json_extract(metadata,'$.source') IS NOT 'secretary'",
                "CASE WHEN title='' THEN content ELSE title || char(10) || content END",
            ),
            EmbeddingScope::Skill => (
                "skills", "status='active'",
                "name || char(10) || description || char(10) || invocation_guide",
            ),
            EmbeddingScope::Kb => (
                "kb_chunks", "1",
                "(SELECT title FROM kb_documents WHERE doc_id=kb_chunks.doc_id) || char(10) || content",
            ),
        }
    }

    pub(crate) fn load_batch(
        &self,
        manager: &mut MemoryStorageManager,
        config: &EmbeddingConfig,
    ) -> MemoryResult<Vec<(i64, String)>> {
        let (table, active, text) = self.source();
        let sql = format!(
            "SELECT id, {text} FROM {table}
             WHERE {active} AND {SELECTED} ORDER BY id LIMIT ?5"
        );
        let limit = self.batch_limit()?;
        let mut stmt = self.connection(manager)?.prepare(&sql)?;
        let rows = stmt.query_map(
            params![
                self.after_id,
                self.mode == EmbeddingMode::Rebuild,
                config.model,
                config.dimensions.map(|n| n as i64),
                limit as i64 + 1,
                config.space()
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn save_batch(
        &self,
        manager: &mut MemoryStorageManager,
        config: &EmbeddingConfig,
        rows: &[(i64, String)],
        vectors: &[Vec<f32>],
    ) -> MemoryResult<usize> {
        let (table, active, text) = self.source();
        let sql = format!(
            "UPDATE {table} SET embedding=?1, embedding_model=?2, embedding_dim=?3, embedding_space=?6
             WHERE id=?4 AND {active} AND ({text})=?5"
        );
        let tx = self.connection(manager)?.transaction()?;
        let space = config.space();
        let mut updated = 0;
        {
            let mut stmt = tx.prepare(&sql)?;
            for ((id, input), vector) in rows.iter().zip(vectors) {
                updated += stmt.execute(params![
                    encode_embedding(vector),
                    config.model,
                    vector.len() as i64,
                    id,
                    input,
                    space
                ])?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }
}
