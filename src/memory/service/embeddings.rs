//! Re-indexing can disclose historical records to a new service. A preview
//! authorizes nothing on its own. Consume it once, on this server, after
//! reproducing the selected rows under the same configuration.
use super::*;
use crate::memory::store::embeddings::EmbeddingPreview;
use std::time::Instant;

mod work;

const LIFETIME: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct Confirmations {
    generation: u64,
    pending: HashMap<String, (Instant, [u8; 32])>,
}

impl Confirmations {
    pub(super) fn invalidate(&mut self) {
        self.generation += 1;
        self.pending.clear();
    }

    fn issue(&mut self, key: String, fingerprint: [u8; 32]) {
        let now = Instant::now();
        self.pending.retain(|_, (until, _)| *until > now);
        if self.pending.len() >= 64 {
            if let Some(oldest) = self
                .pending
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone())
            {
                self.pending.remove(&oldest);
            }
        }
        self.pending.insert(key, (now + LIFETIME, fingerprint));
    }

    fn consume(&mut self, key: &str, fingerprint: [u8; 32]) -> MemoryResult<u64> {
        let (until, expected) = self.pending.remove(key).ok_or_else(stale)?;
        if until <= Instant::now() || expected != fingerprint {
            return Err(stale());
        }
        Ok(self.generation)
    }
}

fn stale() -> MemoryError {
    MemoryError::Conflict(
        "embedding preview expired, already used or changed; preview again".into(),
    )
}

fn confirmation_key() -> MemoryResult<String> {
    crate::store::mint_random_hex(16)
        .map_err(|_| MemoryError::External("cannot prepare embedding confirmation".into()))
}

fn preview<S>(
    cfg: &MemoryConfig,
    after: i64,
    request: S,
    rows: impl Iterator<Item = (i64, usize)>,
    done: bool,
    confirmation: String,
) -> EmbeddingPreview<S> {
    let embedding = &cfg.embedding;
    let mut ids = Vec::new();
    let mut bytes = 0;
    for (id, size) in rows {
        ids.push(id);
        bytes += size;
    }
    EmbeddingPreview {
        next_after_id: ids.last().copied().unwrap_or(after),
        request,
        endpoint: embedding.endpoint(),
        provider: embedding.provider.clone(),
        model: embedding.model.clone(),
        dimensions: embedding.dimensions,
        space_revision: embedding.space_revision,
        ids,
        bytes,
        done,
        confirmation,
    }
}

struct Batch {
    owner: Option<(String, u64)>,
    rows: Vec<(i64, String)>,
    preview: EmbeddingPreview,
    fingerprint: [u8; 32],
}

impl MemoryService {
    pub(super) fn confirmations(&self) -> MemoryResult<std::sync::MutexGuard<'_, Confirmations>> {
        self.embedding_confirmations
            .lock()
            .map_err(|_| MemoryError::External("embedding confirmation lock poisoned".into()))
    }

    fn check_embedding_service(&self, cfg: &MemoryConfig) -> MemoryResult<()> {
        if self.draining() {
            return Err(MemoryError::Conflict("maintenance_active".into()));
        }
        let embedding = &cfg.embedding;
        if !embedding.enabled {
            return Err(MemoryError::Config("Embedding API is disabled".into()));
        }
        let endpoint = embedding.endpoint();
        let invalid = || {
            MemoryError::Config(
                "Use an embedding URL without credentials, query or fragment".into(),
            )
        };
        let url = reqwest::Url::parse(&endpoint).map_err(|_| invalid())?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid());
        }
        Ok(())
    }

    async fn embedding_batch(
        &self,
        cfg: &MemoryConfig,
        request: EmbeddingRequest,
        confirmation: String,
    ) -> MemoryResult<Batch> {
        let limit = request.batch_limit()?;
        self.check_embedding_service(cfg)?;
        let embedding = &cfg.embedding;
        let owner = request
            .agent_id
            .as_deref()
            .map(|id| {
                validate_ai_agent_id(id).map_err(MemoryError::Invalid)?;
                self.agent_generation(id)
                    .map(|generation| (id.to_owned(), generation))
            })
            .transpose()?;
        let root = cfg.resolve_data_dir(self.memory_dir_override.as_deref()).0;
        let selector = request.clone();
        let config = embedding.clone();
        let read = move |m: &mut MemoryStorageManager| {
            m.check_embedding_directory(&root)?;
            selector.load_batch(m, &config)
        };
        let mut rows = match &owner {
            Some((id, generation)) => self.with_agent_storage(id, Some(*generation), read).await?,
            None => self.with_storage(read).await?,
        };
        let done = rows.len() <= limit;
        rows.truncate(limit);
        let preview = preview(
            cfg,
            request.after_id,
            request,
            rows.iter().map(|r| (r.0, r.1.len())),
            done,
            confirmation,
        );
        // Only a digest, an opaque nonce and its expiry remain between calls.
        let fingerprint = crate::store::sha256_bytes(
            &serde_json::to_string(&(&preview, &owner, &rows)).map_err(|_| stale())?,
        );
        Ok(Batch {
            owner,
            rows,
            preview,
            fingerprint,
        })
    }

    pub async fn preview_embeddings(
        &self,
        request: EmbeddingRequest,
    ) -> MemoryResult<EmbeddingPreview> {
        let cfg = self.config.read().await;
        let key = confirmation_key()?;
        let batch = self.embedding_batch(&cfg, request, key.clone()).await?;
        self.confirmations()?.issue(key, batch.fingerprint);
        Ok(batch.preview)
    }

    pub async fn rebuild_embeddings(
        &self,
        approved: EmbeddingPreview,
    ) -> MemoryResult<EmbeddingReport> {
        let cfg = self.config.read().await;
        let batch = self
            .embedding_batch(
                &cfg,
                approved.request.clone(),
                approved.confirmation.clone(),
            )
            .await?;
        if batch.preview != approved {
            return Err(stale());
        }
        let generation = self
            .confirmations()?
            .consume(&approved.confirmation, batch.fingerprint)?;
        let embedding = cfg.embedding.clone();
        let directory = cfg.resolve_data_dir(self.memory_dir_override.as_deref()).0;
        drop(cfg);
        let processed = batch.rows.len();
        let updated = if processed == 0 {
            0
        } else {
            // No storage or configuration locks during model calls.
            let inputs: Vec<_> = batch.rows.iter().map(|r| r.1.clone()).collect();
            let vectors = self.llm.embed_texts(&embedding, &inputs).await?;
            let _cfg = self.config.read().await;
            if self.confirmations()?.generation != generation {
                return Err(stale());
            }
            let write = move |m: &mut MemoryStorageManager| {
                m.check_embedding_directory(&directory)?;
                approved
                    .request
                    .save_batch(m, &embedding, &batch.rows, &vectors)
            };
            match &batch.owner {
                Some((id, version)) => self.with_agent_storage(id, Some(*version), write).await?,
                None => self.with_storage(write).await?,
            }
        };
        Ok(EmbeddingReport {
            processed,
            updated,
            skipped: processed - updated,
            next_after_id: approved.next_after_id,
            done: approved.done,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_confirmation_expiry_eviction_and_replay_are_fail_closed() {
        let mut tokens = Confirmations::default();
        tokens.issue("expired".into(), [0; 32]);
        tokens.pending.get_mut("expired").unwrap().0 = Instant::now();
        assert!(tokens.consume("expired", [0; 32]).is_err());
        tokens.issue("first".into(), [42; 32]);
        tokens.pending.get_mut("first").unwrap().0 = Instant::now() + Duration::from_secs(60);
        for i in 0..64 {
            tokens.issue(i.to_string(), [i; 32]);
        }
        assert_eq!(tokens.pending.len(), 64);
        assert!(tokens.consume("first", [42; 32]).is_err());
        assert!(tokens.consume("1", [2; 32]).is_err());
        assert!(tokens.consume("1", [1; 32]).is_err());
        assert_eq!(tokens.consume("2", [2; 32]).unwrap(), 0);
        assert!(tokens.consume("2", [2; 32]).is_err());
        tokens.invalidate();
        assert!(tokens.consume("3", [3; 32]).is_err());
    }
}
