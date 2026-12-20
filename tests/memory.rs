use agent_channel::admin::{ADMIN_SOCK_FILE, ADMIN_TOKEN_FILE};
use agent_channel::admin_client::AdminClient;
use agent_channel::memory::config::{
    ConfigUpdateRequest, ConsolidationConfigUpdate, EmbeddingConfigUpdate, LlmConfigUpdate,
    StorageConfigUpdate, CONFIG_FILE_NAME,
};
use agent_channel::memory::service::{ConfigTestRequest, SearchRequest};
use agent_channel::memory::store::embeddings::{EmbeddingMode, EmbeddingRequest, EmbeddingScope};
use agent_channel::memory::store::{AGENT_DB_FILE, SHARED_KB_DB_FILE};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;

const BIN: &str = env!("CARGO_BIN_EXE_agent-channel");
const TUI_BIN: &str = env!("CARGO_BIN_EXE_agent-memory-tui");
static FIXTURE_ID: AtomicU32 = AtomicU32::new(0);

fn token(id: &str) -> String {
    id.repeat(32)
}

struct MemoryFixture {
    root: PathBuf,
    process: Option<Child>,
    admin_http_url: Option<String>,
    use_cli_memory_dir: bool,
}

impl MemoryFixture {
    fn new(with_admin_http: bool, use_cli_memory_dir: bool) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "amem-{:x}-{stamp:x}-{sequence:x}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        fs::write(
            root.join("roster"),
            json!({
                "1": token("1"),
                "2": token("2"),
                "3": token("3")
            })
            .to_string(),
        )
        .unwrap();
        let mut fixture = Self {
            root,
            process: None,
            admin_http_url: None,
            use_cli_memory_dir,
        };
        if !use_cli_memory_dir {
            // Pre-configure storage.data_dir in state_dir so the test never touches real $HOME
            fs::DirBuilder::new()
                .mode(0o700)
                .create(fixture.state_dir())
                .unwrap();
            let cfg = json!({
                "storage": { "data_dir": fixture.memory_dir().display().to_string() }
            });
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(fixture.state_dir().join(CONFIG_FILE_NAME))
                .unwrap();
            writeln!(f, "{cfg}").unwrap();
        }
        fixture.start(with_admin_http);
        fixture
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("s")
    }

    fn memory_dir(&self) -> PathBuf {
        self.root.join("mem-data")
    }

    fn start(&mut self, with_admin_http: bool) {
        let mut cmd = Command::new(BIN);
        cmd.arg("--state-dir")
            .arg(self.state_dir())
            .arg("serve")
            .arg("--roster")
            .arg(self.root.join("roster"))
            .env_remove("AGENT_MEMORY_DIR");
        if self.use_cli_memory_dir {
            cmd.arg("--memory-dir").arg(self.memory_dir());
        }
        if with_admin_http {
            cmd.args(["--admin-http", "127.0.0.1:0"]);
        }
        let mut child = cmd.stderr(Stdio::piped()).spawn().unwrap();
        let mut reader = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with("Listening"), "{line}");
        assert!(line.contains("admin_sock="), "{line}");
        assert!(line.contains("memory_dir="), "{line}");

        if with_admin_http {
            let marker = "admin_http=";
            let start = line
                .find(marker)
                .expect("missing admin_http in startup line")
                + marker.len();
            let rest = &line[start..];
            let end = rest.find([',', ')']).unwrap_or(rest.len());
            self.admin_http_url = Some(rest[..end].to_owned());
        }
        self.process = Some(child);
    }

    fn crash(&mut self) {
        if let Some(mut child) = self.process.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    fn socket(&self) -> PathBuf {
        self.state_dir().join("channel.sock")
    }

    fn admin_token(&self) -> String {
        fs::read_to_string(self.state_dir().join(ADMIN_TOKEN_FILE))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn call(&self, id: &str, request: Value) -> Value {
        call_sock(&self.socket(), id, request)
    }
}

impl Drop for MemoryFixture {
    fn drop(&mut self) {
        self.crash();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn call_sock(path: &Path, id: &str, mut request: Value) -> Value {
    let mut socket = UnixStream::connect(path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    request["agent_id"] = id.into();
    if request.get("token").is_none() {
        request["token"] = token(id).into();
    }
    writeln!(socket, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn per_agent_physical_isolation_shared_kb_dedup_mmr_and_recovery() {
    let mut fixture = MemoryFixture::new(false, true);

    // Agent 1 writes L1, L2, L3 memories (including Chinese CJK content + idempotent request_id)
    let a1_l1_req = json!({
        "op": "memory_add",
        "tier": "l1",
        "title": "PostgreSQL 调优记录",
        "content": "Agent 1 发现将 work_mem 调整为 64MB 后查询延迟下降 40%",
        "tags": ["postgres", "perf"],
        "request_id": "a1-trace-1",
        "importance": 0.8
    });
    let a1_l1 = fixture.call("1", a1_l1_req.clone());
    assert_eq!(a1_l1["ok"], true, "{a1_l1}");
    assert_eq!(a1_l1["dedup_action"], "created");
    let a1_l1_id = a1_l1["memory"]["id"].as_i64().unwrap();

    // Exact content-hash smart deduplication (without request_id)
    let exact_dup = fixture.call(
        "1",
        json!({
            "op": "memory_add",
            "tier": "l1",
            "title": "PostgreSQL 调优记录",
            "content": "Agent 1 发现将 work_mem 调整为 64MB 后查询延迟下降 40%"
        }),
    );
    assert_eq!(exact_dup["ok"], true, "{exact_dup}");
    assert_eq!(exact_dup["dedup_action"], "duplicate");
    assert_eq!(exact_dup["memory"]["id"], a1_l1_id);

    // Idempotent retry returns same memory ID
    let a1_l1_retry = fixture.call("1", a1_l1_req);
    assert_eq!(a1_l1_retry["ok"], true);
    assert_eq!(a1_l1_retry["memory"]["id"], a1_l1_id);

    // Conflicting request_id fails
    let conflict = fixture.call(
        "1",
        json!({
            "op": "memory_add",
            "tier": "l1",
            "content": "different content",
            "request_id": "a1-trace-1"
        }),
    );
    assert_eq!(conflict["ok"], false);
    assert_eq!(conflict["error"], "conflict");

    // Agent 1 writes L2 policy referencing L1 source, and L3 world model
    let a1_l2 = fixture.call(
        "1",
        json!({
            "op": "memory_add",
            "tier": "l2",
            "title": "DB Query Policy",
            "content": "Always run EXPLAIN ANALYZE before changing database indexes.",
            "tags": ["postgres", "policy"],
            "source_ids": [a1_l1_id],
            "importance": 0.85
        }),
    );
    assert_eq!(a1_l2["ok"], true, "{a1_l2}");
    let a1_l2_id = a1_l2["memory"]["id"].as_i64().unwrap();

    let a1_l3 = fixture.call(
        "1",
        json!({
            "op": "memory_add",
            "tier": "l3",
            "title": "Production Cluster Invariant",
            "content": "Primary database runs PostgreSQL 16 with strict WAL durability.",
            "tags": ["postgres", "invariant"],
            "source_ids": [a1_l2_id],
            "importance": 0.95
        }),
    );
    assert_eq!(a1_l3["ok"], true, "{a1_l3}");

    // Agent 2 writes its own isolated L1 memory
    let a2_l1 = fixture.call(
        "2",
        json!({
            "op": "memory_add",
            "tier": "l1",
            "title": "Frontend Secret Note",
            "content": "Agent 2 private observation about CSS grid layout.",
            "tags": ["frontend"]
        }),
    );
    assert_eq!(a2_l1["ok"], true, "{a2_l1}");
    let a2_l1_id = a2_l1["memory"]["id"].as_i64().unwrap();

    // PHYSICAL PER-AGENT + SHARED STORAGE LAYOUT VERIFICATION
    // Memory DBs must live under configurable memory_dir, NOT inside state_dir!
    assert!(!fixture.state_dir().join(AGENT_DB_FILE).exists());
    assert!(fixture
        .memory_dir()
        .join("shared")
        .join(SHARED_KB_DB_FILE)
        .exists());
    assert!(fixture
        .memory_dir()
        .join("agents")
        .join("1")
        .join(AGENT_DB_FILE)
        .exists());
    assert!(fixture
        .memory_dir()
        .join("agents")
        .join("2")
        .join(AGENT_DB_FILE)
        .exists());

    // STRICT PER-AGENT ISOLATION CHECKS
    let a1_list = fixture.call("1", json!({"op": "memory_list"}));
    assert_eq!(a1_list["total"], 3);
    let a2_list = fixture.call("2", json!({"op": "memory_list"}));
    assert_eq!(a2_list["total"], 1);
    assert_eq!(a2_list["memories"][0]["id"], a2_l1_id);

    // Agent 2 cannot read, feedback, delete, or search Agent 1's memories
    assert_eq!(
        fixture.call("2", json!({"op": "memory_get", "id": a1_l2_id}))["error"],
        "not_found"
    );
    assert_eq!(
        fixture.call(
            "2",
            json!({"op": "memory_feedback", "id": a1_l2_id, "kind": "deprecate"})
        )["error"],
        "not_found"
    );
    assert_eq!(
        fixture.call("2", json!({"op": "memory_delete", "id": a1_l2_id}))["error"],
        "not_found"
    );
    let a2_search_pg = fixture.call(
        "2",
        json!({"op": "memory_search", "query": "PostgreSQL", "scopes": ["l1", "l2", "l3"]}),
    );
    assert_eq!(a2_search_pg["ok"], true);
    assert_eq!(a2_search_pg["hits"].as_array().unwrap().len(), 0);

    // Agent 1 searches its own CJK memory
    let a1_cjk_search = fixture.call(
        "1",
        json!({"op": "memory_search", "query": "查询延迟", "scopes": ["l1"]}),
    );
    assert_eq!(a1_cjk_search["ok"], true);
    assert_eq!(a1_cjk_search["hits"][0]["id"], a1_l1_id.to_string());

    // SHARED KNOWLEDGE BASE CHECKS
    let long_doc = format!(
        "Architecture Guide: All agents share the MemOS Knowledge Base.\n\n{}\n\nRelease checklist requires cargo clippy and cargo test.",
        "Detailed operational runbook paragraph about distributed consensus and SQLite WAL safety. ".repeat(15)
    );
    let kb_up = fixture.call(
        "1",
        json!({
            "op": "kb_upsert",
            "doc_id": "arch-guide",
            "title": "Shared Architecture Guide",
            "source": "docs/arch.md",
            "content": long_doc,
            "tags": ["architecture", "shared"]
        }),
    );
    assert_eq!(kb_up["ok"], true, "{kb_up}");
    assert!(kb_up["chunk_count"].as_u64().unwrap() >= 2);

    // Agent 2 & Agent 3 both see the shared KB document via kb_search & memory_search
    let a2_kb = fixture.call(
        "2",
        json!({"op": "kb_search", "query": "SQLite WAL safety"}),
    );
    assert_eq!(a2_kb["ok"], true);
    assert!(!a2_kb["hits"].as_array().unwrap().is_empty());
    assert_eq!(a2_kb["hits"][0]["doc_id"], "arch-guide");

    let a3_combined = fixture.call(
        "3",
        json!({"op": "memory_search", "query": "Release checklist", "scopes": ["skill", "l1", "l2", "l3", "kb"]}),
    );
    assert_eq!(a3_combined["ok"], true);
    assert_eq!(a3_combined["hits"][0]["scope"], "kb");
    assert_eq!(a3_combined["hits"][0]["doc_id"], "arch-guide");

    // Conversation turns + Task Summary + Local Skill Crystallization
    let turn = fixture.call(
        "1",
        json!({
            "op": "memory_add_messages",
            "session_id": "sess-db",
            "messages": [
                {"role": "user", "content": "Analyze slow SQL queries in billing table"},
                {"role": "assistant", "content": "Added composite index on (tenant_id, created_at)"}
            ],
            "tags": ["billing"]
        }),
    );
    assert_eq!(turn["ok"], true, "{turn}");
    let task_id = turn["task_id"].as_str().unwrap().to_owned();
    assert_eq!(turn["is_new_task"], true);

    let sum = fixture.call(
        "1",
        json!({"op": "task_summarize", "task_id": task_id, "mode": "local", "promote_to_l2": true}),
    );
    assert_eq!(sum["ok"], true, "{sum}");
    assert_eq!(sum["task"]["status"], "completed");
    assert!(sum["promoted_l2"]["id"].is_i64());

    // Feedback loop on Agent 1's memory
    let fb = fixture.call(
        "1",
        json!({
            "op": "memory_feedback",
            "id": a1_l2_id,
            "kind": "reinforce",
            "comment": "Saved us from a slow migration"
        }),
    );
    assert_eq!(fb["ok"], true, "{fb}");
    assert!(fb["item"]["value_score"].as_f64().unwrap() > 1.0);
    assert_eq!(fb["feedback"].as_array().unwrap().len(), 1);

    // Crash and restart daemon — verify full persistence
    fixture.crash();
    fixture.start(false);

    let after_a1 = fixture.call("1", json!({"op": "memory_get", "id": a1_l2_id}));
    assert_eq!(after_a1["ok"], true, "{after_a1}");
    assert_eq!(after_a1["sources"][0]["source_id"], a1_l1_id);
    assert_eq!(after_a1["feedback"].as_array().unwrap().len(), 1);

    let after_kb = fixture.call("2", json!({"op": "kb_get", "doc_id": "arch-guide"}));
    assert_eq!(after_kb["ok"], true, "{after_kb}");
    assert_eq!(after_kb["document"]["created_by"], "1");
}

async fn start_mock_openai_server() -> (String, tokio::task::JoinHandle<()>) {
    async fn chat(Json(body): Json<Value>) -> Json<Value> {
        let sys = body["messages"][0]["content"].as_str().unwrap_or("");
        let reply = if sys.contains("connectivity probe") {
            "OK".to_owned()
        } else if sys.contains("Deduplication Judge") {
            json!({
                "action": "UPDATE",
                "existing_id": 1,
                "merged_title": "RPC timeout & retry incident (merged)",
                "merged_content": "Encountered transient timeout; retry with exponential backoff and jitter resolved it.",
                "merged_tags": ["rpc", "backoff"]
            })
            .to_string()
        } else if sys.contains("L1->L2") {
            json!({
                "memories": [{
                    "title": "Distilled Retry Policy",
                    "content": "Use exponential backoff with idempotent request_id when transient RPC errors happen.",
                    "tags": ["policy", "reliability"],
                    "importance": 0.88,
                    "source_ids": [1, 2]
                }]
            })
            .to_string()
        } else if sys.contains("L2->L3") {
            json!({
                "memories": [{
                    "title": "Crystallized Distributed Reliability World Model",
                    "content": "Every inter-agent workflow enforces idempotency keys, bounded waits, and retry backoff.",
                    "tags": ["world_model", "reliability"],
                    "importance": 0.95,
                    "source_ids": [3]
                }]
            })
            .to_string()
        } else if sys.contains("Skill Crystallizer") {
            json!({
                "skills": [{
                    "slug": "resilient-rpc-retry",
                    "name": "Resilient RPC Retry",
                    "description": "Handle transient RPC failures safely with idempotent keys and exponential backoff.",
                    "invocation_guide": "Invoke whenever an inter-agent or external RPC call times out.",
                    "procedure": [
                        "Attach a deterministic request_id before sending.",
                        "Retry with exponential backoff and jitter.",
                        "Verify idempotent response reconciliation."
                    ],
                    "tags": ["rpc", "reliability"],
                    "quality_score": 0.94,
                    "source_memory_ids": [3, 4]
                }]
            })
            .to_string()
        } else if sys.contains("Task Summarizer") {
            json!({
                "title": "RPC Hardening Sprint",
                "goal": "Eliminate flaky RPC failures",
                "summary": "Configured exponential backoff and verified idempotent retries.",
                "key_steps": ["Inspected timeout logs", "Added backoff wrapper"],
                "outcome": "Zero duplicate deliveries observed",
                "artifacts": ["src/main.rs"],
                "tags": ["rpc"]
            })
            .to_string()
        } else {
            "Corrected memory content from mock LLM.".to_owned()
        };
        Json(json!({
            "id": "mock-chat-1",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": reply},
                "finish_reason": "stop"
            }]
        }))
    }

    async fn embeddings(Json(body): Json<Value>) -> Json<Value> {
        let inputs: Vec<String> = if let Some(arr) = body["input"].as_array() {
            arr.iter()
                .map(|v| v.as_str().unwrap_or("").to_owned())
                .collect()
        } else {
            vec![body["input"].as_str().unwrap_or("").to_owned()]
        };
        let mut data: Vec<Value> = inputs
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let lower = text.to_lowercase();
                let vec = if lower.contains("quantum")
                    || lower.contains("qubit")
                    || lower.contains("superposition")
                {
                    vec![1.0_f32, 0.0, 0.0, 0.0]
                } else if lower.contains("backoff")
                    || lower.contains("retry")
                    || lower.contains("idempotent")
                    || lower.contains("timeout")
                {
                    vec![0.0_f32, 1.0, 0.0, 0.0]
                } else {
                    vec![0.0_f32, 0.0, 1.0, 0.0]
                };
                json!({"object": "embedding", "index": i, "embedding": vec})
            })
            .collect();
        if body["model"] == "duplicate-index" && data.len() > 1 {
            data[1]["index"] = 0.into();
        }
        data.reverse();
        Json(json!({
            "object": "list",
            "data": data,
            "model": body["model"]
        }))
    }

    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .route("/v1/embeddings", post(embeddings));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_api_full_memos_llm_dedup_skills_scheduler_and_storage_switch() {
    let (mock_base_url, mock_handle) = start_mock_openai_server().await;
    let fixture = MemoryFixture::new(true, false);
    let admin_url = fixture.admin_http_url.clone().unwrap();
    let admin_token = fixture.admin_token();

    // 1. Verify HTTP Admin API rejects missing/invalid bearer token
    let unauth = AdminClient::connect_http(&admin_url, None).unwrap();
    assert!(unauth.health().await.is_err());

    let http_client = AdminClient::connect_http(&admin_url, Some(admin_token)).unwrap();
    let unix_client = AdminClient::connect_unix(fixture.state_dir().join(ADMIN_SOCK_FILE));

    let health = http_client.health().await.unwrap();
    assert!(health.ok);
    assert_eq!(health.api_version, "v1");
    assert_eq!(
        health.memory_data_dir,
        fixture.memory_dir().display().to_string()
    );

    // 2. Hot-switch configurable storage.data_dir + configure LLM & Embedding via PUT /api/v1/config
    let custom_mem_dir = fixture.root.join("custom-user-memory-root");
    let saved_cfg = http_client
        .update_config(&ConfigUpdateRequest {
            storage: Some(StorageConfigUpdate {
                data_dir: Some(custom_mem_dir.display().to_string()),
            }),
            llm: Some(LlmConfigUpdate {
                enabled: Some(true),
                provider: Some("custom".into()),
                base_url: Some(mock_base_url.clone()),
                api_key: Some("sk-test-secret-key-987654".into()),
                clear_api_key: false,
                model: Some("mock-llm-1".into()),
                temperature: Some(0.1),
                max_tokens: Some(1024),
                timeout_ms: Some(10_000),
                ..Default::default()
            }),
            embedding: Some(EmbeddingConfigUpdate {
                enabled: Some(true),
                provider: Some("custom".into()),
                base_url: Some(mock_base_url.clone()),
                api_key: Some("sk-emb-secret-key-555555".into()),
                clear_api_key: false,
                model: Some("mock-embed-4d".into()),
                space_revision: None,
                dimensions: Some(Some(4)),
                timeout_ms: Some(10_000),
            }),
            rerank: None,
            consolidation: Some(ConsolidationConfigUpdate {
                auto_l1_to_l2_threshold: Some(2),
                auto_l2_to_l3_threshold: Some(1),
                dedup_enabled: Some(true),
                dedup_similarity_threshold: Some(0.80),
                mmr_lambda: Some(0.70),
                ..Default::default()
            }),
        })
        .await
        .unwrap();

    assert_eq!(
        saved_cfg.storage.resolved_data_dir,
        custom_mem_dir.display().to_string()
    );
    assert!(saved_cfg.llm.api_key_set);
    assert_eq!(saved_cfg.llm.api_key_preview, "sk-t...7654");
    let cfg_meta = fs::metadata(fixture.state_dir().join(CONFIG_FILE_NAME)).unwrap();
    assert_eq!(cfg_meta.mode() & 0o077, 0);

    // 3. Connectivity test via POST /api/v1/config/test
    let test_resp = unix_client
        .test_config(&ConfigTestRequest {
            target: Some("both".into()),
            draft: None,
        })
        .await
        .unwrap();
    assert!(test_resp.ok, "{test_resp:?}");
    assert_eq!(test_resp.results.len(), 2);

    // 4. Add L1 trace + test Stage 2 LLM Smart Dedup (UPDATE merge)
    let t1 = fixture.call(
        "1",
        json!({
            "op": "memory_add",
            "tier": "l1",
            "title": "RPC timeout incident",
            "content": "Encountered transient timeout; retry with backoff resolved it.",
            "tags": ["rpc"]
        }),
    );
    assert_eq!(t1["ok"], true, "{t1}");
    assert_eq!(t1["dedup_action"], "created");
    assert_eq!(t1["memory"]["has_embedding"], true);

    let t1_near = fixture.call(
        "1",
        json!({
            "op": "memory_add",
            "tier": "l1",
            "title": "RPC timeout jitter note",
            "content": "Also adding jitter during retry backoff prevents thundering herd on timeout.",
            "tags": ["rpc", "backoff"]
        }),
    );
    assert_eq!(t1_near["ok"], true, "{t1_near}");
    assert_eq!(t1_near["dedup_action"], "updated");
    assert_eq!(t1_near["memory"]["id"], t1["memory"]["id"]);

    // Add second distinct L1 trace (disabling dedup so we have 2 unconsolidated L1s for scheduler)
    let t2 = fixture.call(
        "1",
        json!({
            "op": "memory_add",
            "tier": "l1",
            "title": "Duplicate send safety",
            "content": "Reusing idempotent request_id avoided duplicate fan-out.",
            "tags": ["rpc"],
            "dedup": false
        }),
    );
    assert_eq!(t2["ok"], true, "{t2}");

    // Verify Agent 1 DB lives inside the hot-switched custom_mem_dir/agents/1/memory.sqlite3
    assert!(custom_mem_dir
        .join("agents")
        .join("1")
        .join(AGENT_DB_FILE)
        .exists());

    // 5. Trigger MemScheduler pass -> auto-consolidates Agent 1 L1 -> L2 -> L3!
    let sched_report = http_client.run_scheduler(false).await.unwrap();
    assert_eq!(sched_report.consolidations_triggered, 1);
    assert_eq!(sched_report.details[0].l2_created.len(), 1);

    let sched_report2 = http_client.run_scheduler(false).await.unwrap();
    assert_eq!(sched_report2.consolidations_triggered, 1);
    assert_eq!(sched_report2.details[0].l3_created.len(), 1);

    // 6. Crystallize reusable Skills for Agent 1 -> writes DB + agents/1/skills/resilient-rpc-retry.md!
    let cryst = http_client.crystallize_skills("1", "llm").await.unwrap();
    assert_eq!(cryst.skills.len(), 1);
    let skill = &cryst.skills[0];
    assert_eq!(skill.slug, "resilient-rpc-retry");
    let skill_md = custom_mem_dir
        .join("agents")
        .join("1")
        .join("skills")
        .join("resilient-rpc-retry.md");
    assert!(skill_md.exists(), "expected {}", skill_md.display());

    // Verify Agent 2 cannot see Agent 1's crystallized skills
    let a2_skills = fixture.call("2", json!({"op": "skill_list"}));
    assert_eq!(a2_skills["total"], 0);

    // Verify Agent 1 retrieves its crystallized skill via three-tier search
    let skill_hit = fixture.call(
        "1",
        json!({"op": "memory_search", "query": "exponential backoff", "scopes": ["skill", "l1", "l2", "l3"]}),
    );
    assert_eq!(skill_hit["ok"], true);
    assert!(skill_hit["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["scope"] == "skill" && h["id"] == "resilient-rpc-retry"));

    let fetched = fixture.call("1", json!({"op":"skill_get", "slug":skill.slug}));
    assert_eq!(fetched["skill"]["retrieval_count"], 1);
    assert_eq!(fetched["skill"]["usage_count"], 0);
    assert_eq!(fetched["skill"]["updated_ms"], skill.updated_ms);
    for _ in 0..2 {
        let request_id = "attempt-1";
        let used = http_client
            .record_skill_use("1", &skill.slug, request_id)
            .await
            .unwrap();
        assert_eq!((used.retrieval_count, used.usage_count), (1, 1));
    }
    assert!(http_client
        .record_skill_use("2", &skill.slug, "attempt-1")
        .await
        .is_err());

    // 7. Upsert shared KB doc & test semantic vector search
    let kb = fixture.call(
        "2",
        json!({
            "op": "kb_upsert",
            "doc_id": "physics-note",
            "title": "Qubit Coherence Reference",
            "content": "Qubit coherence time determines circuit depth.",
            "tags": ["physics"]
        }),
    );
    assert_eq!(kb["ok"], true, "{kb}");
    assert_eq!(kb["document"]["has_embeddings"], true);

    let semantic = http_client
        .search(&SearchRequest {
            agent_id: Some("1".into()),
            query: "superposition".into(),
            scopes: vec![
                "skill".into(),
                "l1".into(),
                "l2".into(),
                "l3".into(),
                "kb".into(),
            ],
            tags: Vec::new(),
            limit: Some(5),
        })
        .await
        .unwrap();
    assert!(semantic.embedding_used);
    assert_eq!(semantic.hits[0].scope, "kb");
    assert_eq!(semantic.hits[0].doc_id.as_deref(), Some("physics-note"));

    // The mock would merge this into memory 1 if dedup compared cross-model vectors.
    set_embedding(&http_client, &mock_base_url, "other-model", true, 4).await;
    let distinct = fixture.call(
        "1",
        json!({"op":"memory_add", "content":"idempotent queues"}),
    );
    assert_eq!(distinct["dedup_action"], "created", "{distinct}");
    http_client
        .delete_memory("1", distinct["memory"]["id"].as_i64().unwrap())
        .await
        .unwrap();

    // Verify audit log written to custom_mem_dir/logs/memos.jsonl
    let log_content = fs::read_to_string(custom_mem_dir.join("logs").join("memos.jsonl")).unwrap();
    assert!(log_content.contains("scheduler_pass"));
    assert!(log_content.contains("skill_crystallize"));

    // Verify stats include per-agent L1/L2/L3/skills and shared KB path
    let stats = http_client.stats().await.unwrap();
    assert_eq!(stats.memory_data_dir, custom_mem_dir.display().to_string());
    let a1 = stats.agents.iter().find(|a| a.agent_id == "1").unwrap();
    assert_eq!(a1.l1_count, 2);
    assert_eq!(a1.l2_count, 1);
    assert_eq!(a1.l3_count, 1);
    assert_eq!(a1.skill_count, 1);

    mock_handle.abort();
}

async fn set_embedding(client: &AdminClient, url: &str, model: &str, enabled: bool, dim: usize) {
    client
        .update_config(&ConfigUpdateRequest {
            embedding: Some(EmbeddingConfigUpdate {
                enabled: Some(enabled),
                provider: Some("custom".into()),
                base_url: Some(url.into()),
                model: Some(model.into()),
                dimensions: Some(Some(dim)),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_edits_invalidate_vectors_but_metadata_and_feedback_preserve_them() {
    let (url, mock) = start_mock_openai_server().await;
    let fixture = MemoryFixture::new(true, true);
    let client = AdminClient::connect_unix(fixture.state_dir().join(ADMIN_SOCK_FILE));
    set_embedding(&client, &url, "a", true, 4).await;
    let add = fixture.call("1", json!({"op":"memory_add", "content":"qubit"}));
    assert_eq!(add["memory"]["has_embedding"], true);
    let id = add["memory"]["id"].as_i64().unwrap();
    let patch = |body: Value| {
        let request = reqwest::Client::new()
            .patch(format!(
                "{}/api/v1/agents/1/memories/{id}",
                fixture.admin_http_url.as_ref().unwrap()
            ))
            .bearer_auth(fixture.admin_token())
            .json(&body);
        async move {
            request
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    set_embedding(&client, &url, "a", false, 4).await;
    assert_eq!(
        patch(json!({"tags":["fruit"]})).await["memory"]["has_embedding"],
        true
    );
    fixture.call(
        "1",
        json!({"op":"memory_feedback","id":id,"kind":"reinforce"}),
    );
    assert!(client.get_memory("1", id).await.unwrap().item.has_embedding);
    let edited = patch(json!({"content":"oranges"})).await;
    assert_eq!(edited["memory"]["has_embedding"], false);
    assert!(edited["memory"]["embedding_model"].is_null());
    set_embedding(&client, &url, "a", true, 4).await;
    let hits = fixture.call("1", json!({"op":"memory_search","query":"qubit"}));
    assert_eq!(hits["hits"], json!([]));
    let hits = fixture.call("1", json!({"op":"memory_search","query":"oranges"}));
    assert_eq!(hits["hits"][0]["content"], "oranges");
    assert!(hits["hits"][0]["vector_score"].is_null());

    let edited = patch(json!({"title":"retry"})).await;
    assert_eq!(edited["memory"]["has_embedding"], true);
    // The mock always returns four dimensions. A bad response must clear an outdated vector.
    set_embedding(&client, &url, "a", true, 5).await;
    let feedback = fixture.call(
        "1",
        json!({"op":"memory_feedback","id":id,
        "kind":"correct","updated_content":"mangoes"}),
    );
    assert_eq!(feedback["ok"], true, "{feedback}");
    let corrected = client.get_memory("1", id).await.unwrap().item;
    assert_eq!(corrected.content, "mangoes");
    assert!(!corrected.has_embedding);
    assert!(corrected.embedding_model.is_none());
    mock.abort();
}

async fn confirm_rebuild(
    client: &AdminClient,
    request: &EmbeddingRequest,
) -> Result<agent_channel::memory::store::embeddings::EmbeddingReport, String> {
    let preview = client.preview_embeddings(request).await?;
    assert_eq!(preview.request, *request);
    client.rebuild_embeddings(&preview).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embedding_maintenance_respects_model_scope_pagination_and_batch_integrity() {
    let (url, mock) = start_mock_openai_server().await;
    let fixture = MemoryFixture::new(false, true);
    let client = AdminClient::connect_unix(fixture.state_dir().join(ADMIN_SOCK_FILE));
    set_embedding(&client, &url, "a", true, 4).await;
    for (agent, content) in [("1", "qubit"), ("1", "retry"), ("2", "qubit")] {
        let added = fixture.call(
            agent,
            json!({"op":"memory_add","tier":"l2","content":content}),
        );
        assert_eq!(added["memory"]["has_embedding"], true, "{added}");
    }
    let skill = client.crystallize_skills("1", "local").await.unwrap();
    assert!(skill.skills[0].has_embedding);
    let kb = fixture.call(
        "1",
        json!({"op":"kb_upsert","title":"physics","content":"qubit"}),
    );
    assert_eq!(kb["document"]["has_embeddings"], true);
    let search = |query: &str| fixture.call("1", json!({"op":"memory_search","query":query}));
    assert!(search("superposition")["hits"].as_array().unwrap().len() >= 2);
    set_embedding(&client, &url, "b", true, 4).await;
    assert_eq!(search("superposition")["hits"], json!([]));
    let lexical = search("qubit");
    let hits = lexical["hits"].as_array().unwrap();
    assert!(hits.len() >= 2 && hits.iter().all(|hit| hit["vector_score"].is_null()));

    let mut req = EmbeddingRequest {
        scope: EmbeddingScope::Memory,
        mode: EmbeddingMode::Repair,
        agent_id: Some("1".into()),
        after_id: 0,
        limit: Some(1),
    };
    let first = confirm_rebuild(&client, &req).await.unwrap();
    assert_eq!((first.updated, first.done), (1, false));
    req.after_id = first.next_after_id;
    let second = confirm_rebuild(&client, &req).await.unwrap();
    assert_eq!((second.updated, second.done), (1, true));
    req.after_id = 0;
    assert_eq!(confirm_rebuild(&client, &req).await.unwrap().processed, 0);
    assert_eq!(
        client
            .get_memory("2", 1)
            .await
            .unwrap()
            .item
            .embedding_model
            .as_deref(),
        Some("a")
    );
    req.mode = EmbeddingMode::Rebuild;
    req.limit = Some(5);
    set_embedding(&client, &url, "duplicate-index", true, 4).await;
    assert!(confirm_rebuild(&client, &req).await.is_err());
    assert_eq!(
        client
            .get_memory("1", 1)
            .await
            .unwrap()
            .item
            .embedding_model
            .as_deref(),
        Some("b")
    );
    set_embedding(&client, &url, "b", true, 4).await;
    assert_eq!(confirm_rebuild(&client, &req).await.unwrap().updated, 2);
    let semantic = search("superposition");
    assert_eq!(semantic["hits"].as_array().unwrap().len(), 1);
    assert_eq!(semantic["hits"][0]["content"], "qubit");

    req.mode = EmbeddingMode::Repair;
    req.scope = EmbeddingScope::Skill;
    assert_eq!(confirm_rebuild(&client, &req).await.unwrap().updated, 1);
    req.scope = EmbeddingScope::Kb;
    assert!(confirm_rebuild(&client, &req).await.is_err());
    req.agent_id = None;
    assert_eq!(confirm_rebuild(&client, &req).await.unwrap().updated, 1);
    assert!(search("superposition")["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["scope"] == "kb"));
    req.scope = EmbeddingScope::Memory;
    assert!(confirm_rebuild(&client, &req).await.is_err());
    mock.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_repair_never_overwrites_a_newer_edit() {
    let fixture = MemoryFixture::new(false, true);
    let client = AdminClient::connect_unix(fixture.state_dir().join(ADMIN_SOCK_FILE));
    let old = fixture.call("1", json!({"op":"memory_add","content":"before"}));
    assert_eq!(old["memory"]["has_embedding"], false);
    let started = std::sync::Arc::new(tokio::sync::Notify::new());
    let resume = std::sync::Arc::new(tokio::sync::Notify::new());
    let signals = (started.clone(), resume.clone());
    let app = Router::new().route(
        "/v1/embeddings",
        post(move |Json(body): Json<Value>| {
            let (started, resume) = signals.clone();
            async move {
                if body["input"][0] == "before" {
                    started.notify_one();
                    resume.notified().await;
                }
                Json(json!({"data":[{"index":0, "embedding":[1,0,0,0]}]}))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    set_embedding(&client, &url, "a", true, 4).await;
    let req = EmbeddingRequest {
        scope: EmbeddingScope::Memory,
        mode: EmbeddingMode::Repair,
        agent_id: Some("1".into()),
        after_id: 0,
        limit: None,
    };
    let (repair, ()) = tokio::join!(confirm_rebuild(&client, &req), async {
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        set_embedding(&client, &url, "b", true, 4).await;
        set_embedding(&client, &url, "a", true, 4).await;
        resume.notify_one();
    });
    assert!(repair.is_err());
    assert!(!client.get_memory("1", 1).await.unwrap().item.has_embedding);
    let (repair, ()) = tokio::join!(confirm_rebuild(&client, &req), async {
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        let edit = fixture.call(
            "1",
            json!({"op":"memory_feedback", "id":1, "kind":"correct","updated_content":"after"}),
        );
        assert_eq!(edit["ok"], true, "{edit}");
        resume.notify_one();
    });
    let report = repair.unwrap();
    assert_eq!(
        (report.processed, report.updated, report.skipped),
        (1, 0, 1)
    );
    assert_eq!(
        client.get_memory("1", 1).await.unwrap().item.content,
        "after"
    );
    mock.abort();
}

struct McpClient {
    child: Child,
    input: std::process::ChildStdin,
    output: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl McpClient {
    fn new(fixture: &MemoryFixture, agent: &str) -> Self {
        let cred_path = fixture.root.join(format!("cred-{agent}.json"));
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&cred_path)
            .unwrap();
        write!(f, "{}", json!({"agent_id": agent, "token": token(agent)})).unwrap();
        let mut child = Command::new(BIN)
            .arg("mcp")
            .env_remove("AGENT_CHANNEL_ID")
            .env_remove("AGENT_CHANNEL_TOKEN")
            .env("AGENT_CHANNEL_STATE_DIR", fixture.state_dir())
            .env("AGENT_CHANNEL_CREDENTIALS_FILE", cred_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut mcp = Self {
            child,
            input,
            output,
            id: 0,
        };
        let init = mcp.request(
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        writeln!(
            mcp.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        mcp
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))["result"].clone()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_memory_skills_tasks_and_tui_check() {
    let mut fixture = MemoryFixture::new(false, true);
    let mut a1 = McpClient::new(&fixture, "1");
    let mut a2 = McpClient::new(&fixture, "2");

    // Attempting to spoof agent_id in MCP tool arguments is rejected by JSON schema check (-32602)
    let spoof = a1.request(
        "tools/call",
        json!({"name": "memory_list", "arguments": {"agent_id": "2"}}),
    );
    assert_eq!(spoof["error"]["code"], -32602);

    // Agent 1 ingests conversation messages, consolidates, and crystallizes a skill locally via MCP
    let msgs = a1.call(
        "memory_add_messages",
        json!({
            "session_id": "mcp-s1",
            "messages": [
                {"role": "user", "content": "Always run cargo clippy --release before push"},
                {"role": "assistant", "content": "Noted in L1 trace."}
            ],
            "tags": ["ci"]
        }),
    );
    assert_eq!(msgs["isError"], false, "{msgs}");
    let task = &msgs["structuredContent"]["task_id"];
    assert!(task.is_string(), "{msgs}");
    let timeline = a1.call("task_list", json!({"task_id":task,"limit":1}));
    let row = &timeline["structuredContent"]["traces"][0];
    assert_eq!(
        row["metadata"]["steps"][1]["role"], "assistant",
        "{timeline}"
    );
    assert_eq!(row["task_id"], *task);
    assert_eq!(
        a2.call("task_list", json!({"task_id":task}))["isError"],
        true
    );

    let cons = a1.call(
        "memory_consolidate",
        json!({"direction": "l1_to_l2", "mode": "local"}),
    );
    assert_eq!(cons["isError"], false, "{cons}");

    let skill_res = a1.call("skill_crystallize", json!({"mode": "local"}));
    assert_eq!(skill_res["isError"], false, "{skill_res}");
    assert_eq!(
        skill_res["structuredContent"]["skills"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let slug = skill_res["structuredContent"]["skills"][0]["slug"]
        .as_str()
        .unwrap()
        .to_owned();

    // Agent 2 cannot access Agent 1's skill via MCP
    let a2_skill_get = a2.call("skill_get", json!({"slug": slug}));
    assert_eq!(a2_skill_get["isError"], true);

    // Agent 1 publishes to shared KB via MCP; Agent 2 reads it via MCP
    let kb_up = a1.call(
        "kb_upsert",
        json!({"doc_id": "ci-policy", "title": "CI Policy", "content": "Run fmt, clippy, and test --locked --release."}),
    );
    assert_eq!(kb_up["isError"], false, "{kb_up}");

    let a2_kb = a2.call("kb_search", json!({"query": "clippy"}));
    assert_eq!(a2_kb["isError"], false, "{a2_kb}");
    assert_eq!(a2_kb["structuredContent"]["hits"][0]["doc_id"], "ci-policy");

    // Verify independent agent-memory-tui --check connects to LIVE daemon over admin.sock
    let live_check = Command::new(TUI_BIN)
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--memory-dir")
        .arg(fixture.memory_dir())
        .arg("--check")
        .output()
        .unwrap();
    assert!(
        live_check.status.success(),
        "{}",
        String::from_utf8_lossy(&live_check.stderr)
    );
    let live_json: Value = serde_json::from_slice(&live_check.stdout).unwrap();
    assert_eq!(live_json["ok"], true);
    assert_eq!(live_json["health"]["mode"], "live-unix");
    assert_eq!(live_json["stats"]["kb_documents"], 1);
    assert_eq!(live_json["stats"]["total_skills"], 1);

    // Stop daemon and verify agent-memory-tui --check works in standalone mode
    drop(a1);
    drop(a2);
    fixture.crash();

    let standalone_check = Command::new(TUI_BIN)
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--memory-dir")
        .arg(fixture.memory_dir())
        .arg("--check")
        .output()
        .unwrap();
    assert!(
        standalone_check.status.success(),
        "{}",
        String::from_utf8_lossy(&standalone_check.stderr)
    );
    let standalone_json: Value = serde_json::from_slice(&standalone_check.stdout).unwrap();
    assert_eq!(standalone_json["ok"], true);
    assert_eq!(standalone_json["health"]["mode"], "standalone");
    assert_eq!(standalone_json["stats"]["kb_documents"], 1);
    assert_eq!(standalone_json["stats"]["total_skills"], 1);
}

#[tokio::test]
async fn secretary_keeps_offline_notes_and_due_work_across_a_crash() {
    let mut f = MemoryFixture::new(false, true);
    let client = AdminClient::connect_unix(f.state_dir().join(ADMIN_SOCK_FILE));
    set_embedding(&client, "http://127.0.0.1:1/v1", "offline", true, 8).await;
    let note = json!({"action":"remember","request_id":"note","kind":"preference","text":"按项目分组汇报"});
    let saved = client.secretary(note.clone()).await.unwrap();
    assert!(saved["memory_id"].is_number());
    let due = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 650;
    let pending=client.secretary(json!({"action":"track","request_id":"later","text":"检查测试","due_ms":due,"timezone":"UTC+08:00"})).await.unwrap();
    assert!(client
        .secretary(json!({"action":"tick","now_ms":due+10_000}))
        .await
        .is_err());
    f.crash();
    f.start(false);
    assert_eq!(client.secretary(note).await.unwrap(), saved);
    let context = client
        .secretary(json!({"action":"context","budget":4096}))
        .await
        .unwrap();
    assert_eq!(context["notes"][0]["text"], "按项目分组汇报");
    assert_eq!(
        context["notes"][0]["source_message_id"],
        saved["message_id"]
    );
    assert_eq!(context["open"][0]["matter_id"], pending["matter_id"]);
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let messages = client
                .secretary(json!({"action":"messages","matter_id":pending["matter_id"]}))
                .await
                .unwrap();
            let count = messages["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["kind"] == "reminder")
                .count();
            if count > 0 {
                assert_eq!(count, 1);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    f.crash();
    f.start(false);
    let log = client
        .secretary(json!({"action":"messages"}))
        .await
        .unwrap();
    assert_eq!(
        log["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["kind"] == "reminder")
            .count(),
        1
    );
}

#[path = "memory/embedding_space.rs"]
mod embedding_space;

#[path = "memory/model_probes.rs"]
mod model_probes;
#[path = "memory/protocols.rs"]
mod protocols;

#[path = "memory/budgets.rs"]
mod budgets;
