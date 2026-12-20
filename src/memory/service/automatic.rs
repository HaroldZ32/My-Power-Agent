use super::*;
use crate::memory::store::embeddings::{EmbeddingMode, EmbeddingScope};
use crate::memory::store::episodes::{EpisodePage, TurnTrace};
use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

// The worker owns only the receiver. No service/worker reference cycle when idle.
#[derive(Default, Clone)]
pub(super) struct Queue(Arc<OnceLock<mpsc::Sender<Job>>>);

impl Queue {
    fn push(&self, job: impl Future<Output = ()> + Send + 'static) -> bool {
        let sender = self.0.get_or_init(|| {
            let (tx, mut rx) = mpsc::channel::<Job>(128);
            tokio::spawn(async move {
                while let Some(job) = rx.recv().await {
                    job.await;
                }
            });
            tx
        });
        sender.try_send(Box::pin(job)).is_ok()
    }

    async fn flush(&self, limit: Duration) -> MemoryResult<()> {
        let Some(sender) = self.0.get() else {
            return Ok(());
        };
        let (tx, rx) = oneshot::channel();
        let failed = || MemoryError::External("memory queue did not drain".into());
        timeout(limit, async {
            sender
                .send(Box::pin(async move {
                    let _ = tx.send(());
                }))
                .await
                .map_err(|_| failed())?;
            rx.await.map_err(|_| failed())
        })
        .await
        .map_err(|_| failed())?
    }
}

pub(crate) struct CaptureTicket {
    agent: String,
    generation: u64,
    directory: PathBuf,
    related_episodes: Vec<String>,
}

impl MemoryService {
    pub async fn flush_captures(&self) -> MemoryResult<()> {
        self.captures.flush(Duration::from_secs(3)).await
    }

    pub async fn flush_for_maintenance(&self) -> MemoryResult<()> {
        let limit = Duration::from_secs(300);
        self.captures.flush(limit).await?;
        self.vector_jobs.flush(limit).await?;
        self.with_storage(|_| Ok(())).await
    }

    pub(crate) async fn drain_automatic(&self) {
        let _ = self.flush_captures().await;
        let _ = self.vector_jobs.flush(Duration::from_secs(3)).await;
    }

    pub(crate) async fn prepare_turn(
        &self,
        agent: &str,
        query: &str,
        subagent: bool,
    ) -> (Option<CaptureTicket>, String, Vec<String>) {
        let Ok(generation) = self.agent_generation(agent) else {
            return Default::default();
        };
        let Ok(config) = timeout(Duration::from_millis(50), self.config.read()).await else {
            return Default::default();
        };
        let settings = config.consolidation.clone();
        let directory = config
            .resolve_data_dir(self.memory_dir_override.as_deref())
            .0;
        drop(config);
        let mut ticket = settings.auto_capture.then(|| CaptureTicket {
            agent: agent.to_owned(),
            generation,
            directory: directory.clone(),
            related_episodes: Vec::new(),
        });
        if !settings.auto_recall || query.trim().is_empty() {
            return (ticket, String::new(), Vec::new());
        }
        let budget = settings.recall_max_chars;
        let deadline = Duration::from_millis(settings.recall_timeout_ms);
        let recall = async {
            // Reserve time for local FTS even if the model endpoint stalls.
            let vector = timeout(deadline * 2 / 3, self.try_embed_one(query))
                .await
                .ok()
                .and_then(|r| r.0);
            // A queued prompt can immediately follow Completed. Give its predecessor
            // a chance to commit without waiting for the background vector worker.
            let _ = timeout(deadline / 5, self.flush_captures()).await;
            let aid = agent.to_owned();
            let query = query.to_owned();
            self.with_agent_storage(agent, Some(generation), move |m| {
                if m.data_dir() != directory {
                    return Ok(Vec::new());
                }
                let private = !subagent && m.has_agent_db(&aid)?;
                m.hybrid_search(
                    private.then_some(&aid),
                    &query,
                    vector.as_ref(),
                    if private {
                        &[MemoryTier::L1, MemoryTier::L2, MemoryTier::L3]
                    } else {
                        &[]
                    },
                    private,
                    true,
                    None,
                    8,
                    settings.rrf_k,
                    settings.recency_decay_days,
                    settings.mmr_lambda,
                )
            })
            .await
        };
        let mut context = String::new();
        let mut sources = Vec::new();
        if let Ok(Ok(hits)) = timeout(deadline, recall).await {
            if let Some(ticket) = ticket.as_mut() {
                ticket.related_episodes = hits
                    .iter()
                    .filter(|h| {
                        h.scope == "l1" && h.vector_score.is_some_and(|score| score >= 0.75)
                    })
                    .filter_map(|h| h.metadata["episode_id"].as_str().map(str::to_owned))
                    .collect();
            }
            for hit in hits {
                if hit.fts_rank.is_none()
                    && hit.vector_score.is_some_and(|v| v < 0.4)
                    && !hit.content.contains(query)
                    && !hit.title.contains(query)
                {
                    continue;
                }
                let id = format!("{}:{}", hit.scope, hit.id);
                let body = format!("{} {}", hit.title, hit.content);
                let snippet = clean(&body, 1000);
                let remaining = budget.saturating_sub(context.chars().count() + 1);
                let mut take = 600.min(budget / 2).min(snippet.chars().count());
                let line = loop {
                    let line =
                        json!({"source":id,"text":snippet.chars().take(take).collect::<String>()})
                            .to_string();
                    let len = line.chars().count();
                    if len <= remaining || take == 0 {
                        break line;
                    }
                    take = take.saturating_sub((len - remaining).min(take.div_ceil(2)));
                };
                if take == 0 {
                    continue;
                }
                context.push_str(&line);
                context.push('\n');
                sources.push(id);
                if sources.len() >= 5 {
                    break;
                }
            }
        }
        (ticket, context, sources)
    }

    pub(crate) fn enqueue_turn(&self, ticket: CaptureTicket, turn: TurnTrace) -> bool {
        let svc = self.clone();
        self.captures.push(async move {
            let aid = ticket.agent.clone();
            if let Err(err) = svc.persist_turn(ticket, turn).await {
                eprintln!("memory capture failed for agent {aid}: {}", err.code());
            }
        })
    }

    async fn persist_turn(&self, ticket: CaptureTicket, turn: TurnTrace) -> MemoryResult<()> {
        let CaptureTicket {
            agent,
            generation,
            directory,
            related_episodes,
        } = ticket;
        let cfg = self.config.read().await;
        if !cfg.consolidation.auto_capture {
            return Ok(());
        }
        let idle = cfg.consolidation.task_idle_gap_mins;
        let embedding = cfg.embedding.clone();
        let aid = agent.clone();
        let root = directory.clone();
        let row = self
            .with_agent_storage(&agent, Some(generation), move |m| {
                if m.data_dir() != root {
                    return Err(MemoryError::Conflict("memory directory changed".into()));
                }
                m.agent_mut(&aid)?
                    .capture_turn(turn, idle, &related_episodes)
            })
            .await?;
        drop(cfg);
        let Some((id, text)) = row else { return Ok(()) };
        if !embedding.enabled {
            return Ok(());
        }
        let svc = self.clone();
        // Slow or unavailable models must not hold up durable text capture.
        let queued = self.vector_jobs.push(async move {
            if svc.agent_generation(&agent).ok() != Some(generation)
                || svc.resolved_memory_dir().await != directory
                || svc.config.read().await.embedding != embedding
            {
                return;
            }
            let Ok(vectors) = svc
                .llm
                .embed_texts(&embedding, std::slice::from_ref(&text))
                .await
            else {
                return;
            };
            let current = svc.config.read().await;
            if current.embedding != embedding {
                return;
            }
            let request = EmbeddingRequest {
                scope: EmbeddingScope::Memory,
                mode: EmbeddingMode::Repair,
                agent_id: Some(agent.clone()),
                after_id: 0,
                limit: Some(1),
            };
            let _ = svc
                .with_agent_storage(&agent, Some(generation), move |m| {
                    if m.data_dir() != directory {
                        return Ok(0);
                    }
                    request.save_batch(m, &embedding, &[(id, text)], &vectors)
                })
                .await;
        });
        if !queued {
            eprintln!("memory vector queue full; captured text remains available for repair");
        }
        Ok(())
    }

    pub async fn episode_page(
        &self,
        agent: String,
        id: String,
        after: i64,
        limit: usize,
    ) -> MemoryResult<EpisodePage> {
        if after < 0 || !(1..=50).contains(&limit) {
            return Err(MemoryError::Invalid(
                "expected after_id >= 0 and limit 1..=50".into(),
            ));
        }
        let aid = agent.clone();
        self.with_agent_storage(&agent, None, move |m| {
            m.agent_mut(&aid)?.episode_page(&id, after, limit)
        })
        .await
    }
}

// Exclude obvious credential lines and private key blocks from automatic memory.
// This is best-effort filtering; callers can also disable capture entirely.
pub(crate) fn clean(raw: &str, bytes: usize) -> String {
    let mut out = String::new();
    let mut private = false;
    for line in raw.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("-----begin") && lower.contains("private key") {
            private = true;
        }
        let hidden = private
            || lower
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .any(|word| word.starts_with("sk-"))
            || [
                "authorization:",
                "bearer ",
                "api_key",
                "api-key",
                "apikey",
                "password",
                "secret",
                "token=",
                "token:",
                "\"token\"",
                "ghp_",
                "github_pat_",
                "agent_channel_token",
                "session_nonce",
            ]
            .iter()
            .any(|s| lower.contains(s));
        if lower.contains("-----end") && lower.contains("private key") {
            private = false;
        }
        let text = if hidden { "[redacted]" } else { line };
        if !out.is_empty() {
            out.push('\n');
        }
        let left = bytes.saturating_sub(out.len());
        out.push_str(&text[..text.floor_char_boundary(left.min(text.len()))]);
        if out.len() >= bytes {
            break;
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};

    fn sample(id: &str) -> TurnTrace {
        TurnTrace {
            turn_id: id.into(),
            project: "sample".into(),
            harness: "codex".into(),
            role: "captain".into(),
            session_id: "session".into(),
            action: "quasar investigation".into(),
            observation: "evidence".into(),
            status: "completed".into(),
            started_ms: 1000,
            finished_ms: 1100,
            steps: vec![],
            omitted_steps: 0,
            recalled: vec![],
        }
    }

    #[tokio::test]
    async fn slow_provider_allows_fts_and_text_capture_and_cannot_revive_purged_turns() {
        let dir = std::env::temp_dir().join(format!(
            "mpa-automatic-{}",
            crate::store::mint_random_hex(12).unwrap()
        ));
        let svc = MemoryService::open(&dir, Some(dir.join("mem")), BTreeSet::from(["9899".into()]))
            .unwrap();
        svc.execute_agent_op(
            "9899",
            &json!({"op":"memory_add","content":"quasar offline evidence"}),
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let started = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let query_started = Arc::new(tokio::sync::Notify::new());
        let signals = (query_started.clone(), started.clone(), resume.clone());
        let app = Router::new().route(
            "/v1/embeddings",
            post(move |Json(body): Json<Value>| {
                let (query_started, started, resume) = signals.clone();
                async move {
                    if body["input"][0] == "quasar" {
                        query_started.notify_one();
                        std::future::pending::<()>().await;
                    } else {
                        started.notify_one();
                        resume.notified().await;
                    }
                    Json(json!({"data":[{"index":0,"embedding":[1,0,0,0]}]}))
                }
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        svc.update_config(
            serde_json::from_value(json!({
                "embedding":{"provider":"custom","model":"local","enabled":true,"base_url":url},
                "consolidation":{"recall_timeout_ms":300,"recall_max_chars":256}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        // Use real time for loopback I/O. Once the request is blocked, let
        // Tokio advance to the embedding deadline. The local SQLite worker
        // uses spawn_blocking, so CI scheduling cannot consume its FTS budget.
        let ((ticket, context, _), ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(svc.prepare_turn("9899", "quasar", false), async {
                query_started.notified().await;
                tokio::time::pause();
            })
        })
        .await
        .expect("the query must reach the provider and fall back to local search");
        tokio::time::resume();
        assert!(context.contains("offline evidence") && context.chars().count() <= 256);
        assert!(svc.enqueue_turn(ticket.unwrap(), sample("one")));
        timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let next = svc.prepare_turn("9899", "", false).await.0.unwrap();
        assert!(svc.enqueue_turn(next, sample("two")));
        svc.flush_captures().await.unwrap();
        let page = svc
            .episode_page("9899".into(), "episode-one".into(), 0, 10)
            .await
            .unwrap();
        assert_eq!(page.traces.len(), 2);
        assert!(!page.traces[0].has_embedding);
        let stale = svc.prepare_turn("9899", "", false).await.0.unwrap();
        svc.purge_agent_memory("9899").await.unwrap();
        svc.register_agent("9899").unwrap();
        assert!(svc.enqueue_turn(stale, sample("stale")));
        resume.notify_one();
        svc.drain_automatic().await;
        assert!(!dir.join("mem/agents/9899/memory.sqlite3").exists());
        mock.abort();
        drop(svc);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
