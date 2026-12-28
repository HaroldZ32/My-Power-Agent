//! On-demand runs have their own per-project-instance, per-owner database.
//! Never query the resident roster or the global KB here.
use super::automatic::clean;
use super::*;
use crate::control_plane::ControlPlaneHandle;
use crate::memory::store::embeddings::work::Row;
use crate::memory::store::{mmr_rerank, AgentMemoryStore, AGENT_DB_FILE};
use crate::store::WorkCommand;
use tokio::time::{timeout, timeout_at, Instant};

impl ControlPlaneHandle {
    pub(crate) async fn work_memory(
        &self,
        job: &Value,
        result: Option<&Value>,
    ) -> MemoryResult<Vec<String>> {
        self.memory()
            .collect_work_memory(job, result, async |candidates| {
                let checked = self
                    .work(WorkCommand::RecallWork {
                        run: job["run"].as_str().unwrap().to_owned(),
                        candidates,
                    })
                    .await
                    .map_err(|_| MemoryError::Conflict("work memory owner unavailable".into()))?;
                serde_json::from_value(checked)
                    .map_err(|_| MemoryError::Conflict("invalid work memory check".into()))
            })
            .await
    }
}

impl MemoryService {
    async fn work_vector(
        &self,
        cfg: &MemoryConfig,
        text: &str,
        budget: Duration,
    ) -> Option<EmbeddedVector> {
        if !cfg.consolidation.work_embedding || !cfg.embedding.enabled || text.is_empty() {
            return None;
        }
        let inputs = [text.to_owned()];
        let vector = timeout(budget, self.llm.embed_texts(&cfg.embedding, &inputs))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|mut v| v.pop());
        if let Ok(mut stats) = self.work_stats.lock() {
            if vector.is_some() {
                stats.embeddings += 1;
            } else {
                stats.embedding_failures += 1;
            }
        }
        vector.map(|v| EmbeddedVector::new(v, &cfg.embedding))
    }

    pub(crate) async fn capture_final_work(&self, job: &Value) -> MemoryResult<bool> {
        let mut saved = false;
        self.collect_inner(job, Some(&job["reply"]), &mut saved, async |_| {
            Ok(Vec::new())
        })
        .await?;
        Ok(saved)
    }

    async fn collect_work_memory(
        &self,
        job: &Value,
        result: Option<&Value>,
        verify: impl AsyncFnOnce(Vec<(String, String)>) -> MemoryResult<Vec<bool>>,
    ) -> MemoryResult<Vec<String>> {
        self.collect_inner(job, result, &mut false, verify).await
    }

    async fn collect_inner(
        &self,
        job: &Value,
        result: Option<&Value>,
        saved: &mut bool,
        verify: impl AsyncFnOnce(Vec<(String, String)>) -> MemoryResult<Vec<bool>>,
    ) -> MemoryResult<Vec<String>> {
        // Recover the original order even if the staged Run predates owner
        // claims. It cannot be sent for embedding or copied into this store.
        if job["memory_owner_verified"] == false {
            return Ok(vec![]);
        }
        // A Leader can ask for a meeting or more staff in an engineering
        // turn. Keep those private requests out of automatic memory capture.
        if job.get("meeting").is_some()
            || result.is_some_and(|v| {
                matches!(
                    v["action"].as_str(),
                    Some("meeting.open" | "meeting.propose" | "staffing.request")
                ) || v["actions"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|a| a["action"] == "meeting.open"))
            })
        {
            return Ok(vec![]);
        }
        let cfg = self.get_config().await;
        let settings = &cfg.consolidation;
        if (result.is_some() && !settings.auto_capture)
            || (result.is_none() && !settings.auto_recall)
        {
            return Ok(vec![]);
        }
        let project = job["project"].as_str().unwrap().to_owned();
        let owner = job["owner"].as_str().unwrap().to_owned();
        let run = job["run"].as_str().unwrap().to_owned();
        let root = cfg
            .resolve_data_dir(self.memory_dir_override.as_deref())
            .0
            .join("work")
            .join(&project)
            .join(job["memory_key"].as_str().unwrap())
            .join(&owner);
        let order = job["order_id"].as_str().unwrap().to_owned();
        let summary = result.map(|v| {
            let mut private = v.clone();
            if let Some(fields) = private.as_object_mut() {
                for key in ["knowledge", "project_handoff", "_changed_paths"] {
                    fields.remove(key);
                }
            }
            clean(&private.to_string(), 8192)
        });
        let budget = Duration::from_millis(settings.recall_timeout_ms);
        if let Some(content) = summary {
            // Recovery has the run and reply, but may not have the original order.
            // Keep the stable idempotency key and stored text independent of the model.
            let embedding = self.work_vector(&cfg, &content, budget).await;
            tokio::task::spawn_blocking(move || {
                let mut db = AgentMemoryStore::open(owner.clone(), root)?;
                db.add_memory(NewMemory {
                    agent_id: owner,
                    tier: MemoryTier::L1,
                    title: format!("{order} · Run {run}"),
                    content,
                    tags: vec!["work".into()],
                    metadata: json!({"project":project,"run":run,"order":order}),
                    session_id: Some(run.clone()),
                    task_id: Some(order),
                    request_id: Some(run),
                    importance: 0.6,
                    source_ids: vec![],
                    embedding,
                })?;
                Ok::<_, MemoryError>(())
            })
            .await
            .map_err(|e| MemoryError::External(e.to_string()))??;
            *saved = true;
            return Ok(Vec::new());
        }
        if !root.join(AGENT_DB_FILE).is_file() {
            return Ok(vec![]);
        }
        let query = clean(job["order"]["outcome"].as_str().unwrap_or_default(), 2048);
        let deadline = Instant::now() + budget;
        let vector = self.work_vector(&cfg, &query, budget / 2).await;
        let term = query.clone();
        let tune = settings.clone();
        let pool_size = if cfg.rerank.enabled { 12 } else { 4 };
        // Keep the mailbox check bounded while leaving room for unverified
        // records in both the ranked set and the most recent handoffs.
        let window = pool_size * 4;
        let local = tokio::task::spawn_blocking(move || {
            let db = AgentMemoryStore::open(owner, root)?;
            let pool = db.search_memories_with_embeddings(
                &term,
                vector.as_ref(),
                &BTreeSet::from(["l1"]),
                None,
                window,
                tune.rrf_k,
                tune.recency_decay_days,
                now_ms(),
            )?;
            let ids = pool
                .iter()
                .filter_map(|(hit, _)| hit.id.parse().ok())
                .collect::<Vec<_>>();
            let rows = db.work_candidates(&project, &ids, window)?;
            Ok::<_, MemoryError>((pool, rows))
        });
        let timed_out = || MemoryError::External("work recall timed out".into());
        let (mut pool, rows) = timeout_at(deadline, local)
            .await
            .map_err(|_| timed_out())?
            .map_err(|e| MemoryError::External(e.to_string()))??;
        if rows.is_empty() {
            return Ok(vec![]);
        }
        // Drop the memory database before handing just the identifiers to
        // the mailbox. No candidate text can reach a provider before this.
        let pairs = rows
            .iter()
            .map(|r| (r.run.clone(), r.order.clone()))
            .collect();
        let allowed = timeout_at(deadline, verify(pairs))
            .await
            .map_err(|_| timed_out())??;
        let lambda = settings.mmr_lambda;
        let rank = tokio::task::spawn_blocking(move || {
            let mut verified: Vec<Row> = rows
                .into_iter()
                .zip(allowed)
                .filter_map(|(row, ok)| ok.then_some(row))
                .collect();
            let ids: HashSet<_> = verified.iter().map(|r| r.id.to_string()).collect();
            pool.retain(|(hit, _)| ids.contains(&hit.id));
            pool.truncate(pool_size * 2);
            let ranked: HashMap<_, _> = mmr_rerank(pool, pool_size, lambda)
                .into_iter()
                .enumerate()
                .map(|(position, hit)| (hit.id, position))
                .collect();
            // Stable sort keeps the original recency order for any free slots.
            verified.sort_by_key(|r| ranked.get(&r.id.to_string()).copied().unwrap_or(usize::MAX));
            verified
                .into_iter()
                .take(pool_size)
                .map(|row| clean(&row.text, 1000))
                .collect::<Vec<_>>()
        });
        let docs = timeout_at(deadline, rank)
            .await
            .map_err(|_| timed_out())?
            .map_err(|e| MemoryError::External(e.to_string()))?;
        if cfg.rerank.enabled && docs.len() > 1 && !query.is_empty() && Instant::now() < deadline {
            let ranking = timeout_at(deadline, self.llm.rerank(&cfg.rerank, &query, &docs)).await;
            if let Ok(mut stats) = self.work_stats.lock() {
                if matches!(ranking, Ok(Ok(_))) {
                    stats.reranks += 1;
                } else {
                    stats.rerank_failures += 1;
                }
            }
            if let Ok(Ok(indices)) = ranking {
                return Ok(indices
                    .into_iter()
                    .take(4)
                    .map(|i| docs[i].clone())
                    .collect());
            }
        }
        Ok(docs.into_iter().take(4).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};

    impl MemoryService {
        // Isolated ranking fixtures have no mailbox or actual Run ledger.
        async fn work_memory(
            &self,
            job: &Value,
            result: Option<&Value>,
        ) -> MemoryResult<Vec<String>> {
            self.collect_work_memory(job, result, async |rows| Ok(vec![true; rows.len()]))
                .await
        }
    }

    #[tokio::test]
    async fn work_provider_redirect_cannot_resend_private_documents() {
        use axum::response::Redirect;
        use std::sync::atomic::{AtomicBool, Ordering};
        let recorded = Arc::new(AtomicBool::new(false));
        let observed = recorded.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/v1/rerank",
                post(|| async { Redirect::temporary("/unexpected") }),
            )
            .route(
                "/unexpected",
                post(move || async move {
                    observed.store(true, Ordering::SeqCst);
                    Json(json!({"results":[]}))
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = crate::memory::config::RerankConfig {
            enabled: true,
            base_url,
            model: "local".into(),
            ..Default::default()
        };
        let response = crate::memory::llm::LlmClient::new()
            .rerank(&config, "private query", &["private result".to_owned()])
            .await;
        server.abort();
        assert!(response.is_err());
        assert!(!recorded.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn work_recall_is_local_by_default_and_models_can_promote_older_results() {
        let dir = std::env::temp_dir().join(format!(
            "mpa-work-{}",
            crate::store::mint_random_hex(12).unwrap()
        ));
        let svc = MemoryService::open(&dir, Some(dir.join("mem")), BTreeSet::new()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        async fn embed(Json(body): Json<Value>) -> Json<Value> {
            let text = body["input"][0].as_str().unwrap();
            assert!(!text.contains("excluded"));
            if text == "slow" {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            let vector = if text.contains("planet") || text == "orbit" {
                [1, 0]
            } else {
                [0, 1]
            };
            Json(json!({"data":[{"index":0,"embedding":vector}]}))
        }
        async fn rerank(Json(body): Json<Value>) -> Json<Value> {
            let docs = body["documents"].as_array().unwrap();
            assert_eq!(body["top_n"], docs.len());
            assert!(!body.to_string().contains("excluded"));
            if body["query"] == "verified handoffs" {
                assert_eq!(docs.len(), 2);
                for marker in ["quasar", "planet"] {
                    assert!(docs.iter().any(|v| v.as_str().unwrap().contains(marker)));
                }
            }
            let rows: Vec<_> = docs
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let index = if body["query"] == "bad" { 0 } else { i };
                    let score = u8::from(v.as_str().unwrap().contains("volcano"));
                    json!({"index":index, "relevance_score":score})
                })
                .collect();
            Json(json!({"results":rows}))
        }
        let app = Router::new()
            .route("/v1/embeddings", post(embed))
            .route("/v1/rerank", post(rerank));
        let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut job = json!({"owner":"93456","project":"demo","memory_key":"instance","run":"old","order_id":"w1","order":{"outcome":"quasar"}});
        svc.update_config(
            serde_json::from_value(
                json!({"embedding":{"enabled":true,"base_url":url,"model":"vector"}}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        svc.work_memory(&job, Some(&json!({"note":"quasar"})))
            .await
            .unwrap();
        svc.work_memory(&job, None).await.unwrap();
        assert_eq!(svc.stats().await.unwrap().work.embeddings, 0);
        svc.update_config(
            serde_json::from_value(
                json!({"consolidation":{"work_embedding":true,"recall_timeout_ms":500}}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        for result in [
            "planet", "volcano", "alpha", "beta", "gamma", "delta", "epsilon",
        ] {
            job["run"] = json!(result);
            svc.work_memory(
                &job,
                Some(&json!({"note":result,"knowledge":["excluded"],"project_handoff":"excluded"})),
            )
            .await
            .unwrap();
        }
        job["order"]["outcome"] = json!("orbit");
        let hits = svc.work_memory(&job, None).await.unwrap();
        assert_eq!(hits.len(), 4);
        assert!(hits[0].contains("planet"));
        for (revision, matches) in [(1, false), (0, true)] {
            let patch = json!({"embedding":{"space_revision":revision}});
            svc.update_config(serde_json::from_value(patch).unwrap())
                .await
                .unwrap();
            let hits = svc.work_memory(&job, None).await.unwrap();
            assert_eq!(hits.iter().any(|h| h.contains("planet")), matches);
        }
        let update = json!({"rerank":{
            "enabled":true, "base_url":url, "model":"rank", "api_key":"disposable-probe"
        }});
        let masked = svc
            .update_config(serde_json::from_value(update).unwrap())
            .await
            .unwrap();
        let report = svc
            .test_config(ConfigTestRequest {
                target: Some("enabled".into()),
                draft: None,
            })
            .await
            .unwrap();
        assert!(report.ok);
        assert_eq!(report.results.len(), 2);
        assert!(!serde_json::to_string(&masked)
            .unwrap()
            .contains("disposable-probe"));
        let hits = svc.work_memory(&job, None).await.unwrap();
        assert!(hits[0].contains("volcano"));
        job["order"]["outcome"] = json!("bad");
        let fallback = svc.work_memory(&job, None).await.unwrap();
        assert_eq!(fallback.len(), 4);
        assert!(!fallback[0].contains("volcano"));
        job["order"]["outcome"] = json!("slow");
        assert_eq!(svc.work_memory(&job, None).await.unwrap().len(), 4);
        let stats = svc.stats().await.unwrap().work;
        assert_eq!(stats.rerank_failures, 1);
        assert_eq!(stats.embedding_failures, 1);
        assert_eq!(stats.reranks, 2);
        assert_eq!(stats.embeddings, 12);
        // The two verified rows are older than four unverified handoffs.
        // Only the verified text may reach the loopback rerank endpoint.
        job["order"]["outcome"] = json!("verified handoffs");
        let hits = svc
            .collect_work_memory(&job, None, async |pairs| {
                Ok(pairs
                    .iter()
                    .map(|(run, _)| matches!(run.as_str(), "old" | "planet"))
                    .collect())
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(svc.stats().await.unwrap().work.reranks, 3);
        svc.update_config(
            serde_json::from_value(
                json!({"embedding":{"enabled":false},"rerank":{"enabled":false}}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        job["order"]["outcome"] = json!("quasar");
        assert!(svc.work_memory(&job, None).await.unwrap()[0].contains("quasar"));
        for key in ["owner", "project", "memory_key"] {
            let mut isolated = job.clone();
            isolated[key] = json!("98765");
            assert!(svc.work_memory(&isolated, None).await.unwrap().is_empty());
        }
        svc.update_config(
            serde_json::from_value(json!({
                "consolidation":{"auto_capture":false, "auto_recall":false}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        assert!(svc.work_memory(&job, None).await.unwrap().is_empty());
        job["owner"] = json!("98765");
        svc.work_memory(&job, Some(&json!({"note":"off"})))
            .await
            .unwrap();
        assert!(!dir.join("mem/work/demo/instance/98765").exists());
        mock.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
