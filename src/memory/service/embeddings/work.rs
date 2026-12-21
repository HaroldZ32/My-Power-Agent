//! Authenticated local user requests only. Resolve the seat on the mailbox
//! worker and the corresponding capture in MemOS. A leave and rejoin, even by
//! the same Agent, changes the board version and requires a new preview.
use super::*;
use crate::control_plane::{ControlError, ControlPlaneHandle};
use crate::memory::service::automatic::clean;
use crate::memory::store::embeddings::checked_limit;
use crate::memory::store::embeddings::work::{Row, Selection, Target};
use crate::store::WorkCommand;

#[derive(Deserialize)]
#[serde(tag = "action", deny_unknown_fields)]
enum Request {
    #[serde(rename = "embedding.preview")]
    Preview { selection: Selection },
    #[serde(rename = "embedding.rebuild")]
    Rebuild {
        preview: Box<EmbeddingPreview<Scope>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    project: String,
    board_version: u64,
    runs: Vec<String>,
    selection: Selection,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Binding {
    version: u64,
    memory_key: String,
}

#[derive(Deserialize)]
struct Checked {
    #[serde(flatten)]
    binding: Binding,
    verified: Vec<bool>,
}

impl ControlPlaneHandle {
    async fn work_memory_binding(
        &self,
        project: &str,
        selection: &Selection,
        rows: &[Row],
    ) -> Result<Checked, ControlError> {
        let binding = self
            .work(WorkCommand::WorkMemory {
                project: project.into(),
                instance: selection.expected_instance.clone(),
                agent: selection.agent_id.clone(),
                runs: rows
                    .iter()
                    .map(|r| (r.run.clone(), r.order.clone()))
                    .collect(),
            })
            .await?;
        serde_json::from_value::<Checked>(binding)
            .ok()
            .filter(|checked| checked.verified.len() == rows.len())
            .ok_or_else(|| ControlError::Internal("invalid work memory identity".into()))
    }

    pub(crate) async fn work_embedding_request(
        &self,
        project: &str,
        body: Value,
    ) -> Result<Value, ControlError> {
        let action = serde_json::from_value(body)
            .map_err(|_| ControlError::Invalid("invalid_work_embedding_request".into()))?;
        let (selection, approved, key) = match action {
            Request::Preview { selection } => (selection, None, confirmation_key()?),
            Request::Rebuild { preview } => {
                if preview.request.project != project {
                    return Err(stale().into());
                }
                let key = preview.confirmation.clone();
                (preview.request.selection.clone(), Some(preview), key)
            }
        };
        let limit = checked_limit(selection.after_id, selection.limit)?;
        let memory = self.memory();
        let guard = self.lifecycle_lock.lock().await;
        let cfg = memory.config.read().await;
        if !cfg.consolidation.work_embedding || !cfg.embedding.enabled {
            return Err(ControlError::Invalid("work_embedding_disabled".into()));
        }
        memory.check_embedding_service(&cfg)?;
        let binding = self
            .work_memory_binding(project, &selection, &[])
            .await?
            .binding;
        let target = Target {
            project: project.into(),
            key: binding.memory_key.clone(),
            agent: selection.agent_id.clone(),
            base: cfg
                .resolve_data_dir(memory.memory_dir_override.as_deref())
                .0,
        };
        let source = target.clone();
        let query = selection.clone();
        let config = cfg.embedding.clone();
        let mut rows = memory
            .with_storage(move |mgr| {
                mgr.check_embedding_directory(&source.base)?;
                source.load(&query, &config)
            })
            .await?;
        let done = rows.len() <= limit;
        rows.truncate(limit);
        // Advance across the scanned page even if it only contains the
        // previous holder's records. The preview includes no such records.
        let next = rows.last().map_or(selection.after_id, |r| r.id);
        let checked = self.work_memory_binding(project, &selection, &rows).await?;
        if checked.binding != binding {
            return Err(stale().into());
        }
        rows = rows
            .into_iter()
            .zip(checked.verified)
            .filter_map(|(row, verified)| verified.then_some(row))
            .collect();
        // Reject obsolete or unfiltered captures, even if their IDs line up.
        if rows
            .iter()
            .any(|r| r.text.is_empty() || clean(&r.text, 8192) != r.text)
        {
            return Err(ControlError::Conflict("work_memory_requires_review".into()));
        }
        let scope = Scope {
            project: project.to_owned(),
            board_version: binding.version,
            runs: rows.iter().map(|r| r.run.clone()).collect(),
            selection: selection.clone(),
        };
        let mut proposed = preview(
            &cfg,
            selection.after_id,
            scope,
            rows.iter().map(|r| (r.id, r.text.len())),
            done,
            key.clone(),
        );
        proposed.next_after_id = next;
        let fingerprint = crate::store::sha256_bytes(
            &serde_json::to_string(&(&proposed, &binding.memory_key, &rows))
                .map_err(|_| stale())?,
        );
        let Some(approved) = approved else {
            memory.confirmations()?.issue(key, fingerprint);
            return Ok(json!({"preview":proposed}));
        };
        if proposed != *approved {
            return Err(stale().into());
        }
        let generation = memory.confirmations()?.consume(&key, fingerprint)?;
        let embedding = cfg.embedding.clone();
        drop(cfg);
        drop(guard);
        let processed = rows.len();
        let updated = if rows.is_empty() {
            0
        } else {
            let inputs: Vec<_> = rows.iter().map(|r| r.text.clone()).collect();
            let vectors = memory.llm.embed_texts(&embedding, &inputs).await?;
            let _guard = self.lifecycle_lock.lock().await;
            let _cfg = memory.config.read().await;
            let checked = self.work_memory_binding(project, &selection, &rows).await?;
            if memory.confirmations()?.generation != generation
                || checked.binding != binding
                || checked.verified.contains(&false)
            {
                return Err(stale().into());
            }
            memory
                .with_storage(move |mgr| {
                    mgr.check_embedding_directory(&target.base)?;
                    target.save(&embedding, &rows, &vectors)
                })
                .await?
        };
        let report = EmbeddingReport {
            processed,
            updated,
            skipped: processed - updated,
            next_after_id: proposed.next_after_id,
            done,
        };
        Ok(json!({"report":report}))
    }
}
