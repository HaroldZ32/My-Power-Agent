use crate::admin::{build_router, ADMIN_SOCK_FILE};
use crate::memory::config::{ConfigUpdateRequest, MaskedMemoryConfig};
use crate::memory::service::{
    ConfigTestRequest, ConfigTestResponse, ConsolidationReport, MemoryService, SchedulerRunReport,
    SchedulerStatus, SearchRequest, SearchResponse, SkillCrystallizeReport,
};
use crate::memory::store::{
    KbDocument, KbDocumentDetail, MemoryDetail, MemoryItem, MemoryStats, MemoryStatus, MemoryTier,
    SkillItem, TaskRecord,
};
use axum::body::Body;
use axum::Router;
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tokio::net::UnixStream;
use tower::ServiceExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthInfo {
    pub ok: bool,
    pub version: String,
    pub api_version: String,
    pub mode: String,
    pub state_dir: String,
    pub memory_data_dir: String,
    pub llm_enabled: bool,
    pub llm_provider: String,
    pub llm_model: String,
    pub embedding_enabled: bool,
    pub embedding_model: String,
}

#[derive(Clone)]
enum Transport {
    Http {
        base_url: String,
        token: Option<String>,
        client: reqwest::Client,
    },
    Unix {
        socket_path: PathBuf,
    },
    Standalone {
        router: Router,
        state_dir: PathBuf,
    },
}

#[derive(Clone)]
pub struct AdminClient {
    transport: Transport,
}

impl AdminClient {
    pub fn connect_http(
        base_url: impl Into<String>,
        token: Option<String>,
    ) -> Result<Self, String> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_owned();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err("endpoint must start with http:// or https://".into());
        }
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|err| err.to_string())?;
        Ok(Self {
            transport: Transport::Http {
                base_url,
                token: token.filter(|t| !t.trim().is_empty()),
                client,
            },
        })
    }

    pub fn connect_unix(socket_path: PathBuf) -> Self {
        Self {
            transport: Transport::Unix { socket_path },
        }
    }

    /// Connect to a running daemon's `<state-dir>/admin.sock` if alive; otherwise open
    /// a standalone in-process router against `<state-dir>` speaking the exact same `/api/v1/...` API.
    pub async fn connect_auto(
        state_dir: &Path,
        memory_dir_override: Option<PathBuf>,
    ) -> Result<Self, String> {
        let sock = state_dir.join(ADMIN_SOCK_FILE);
        if sock.exists() && UnixStream::connect(&sock).await.is_ok() {
            return Ok(Self::connect_unix(sock));
        }
        let memory = MemoryService::open(state_dir, memory_dir_override, BTreeSet::new())
            .map_err(|e| e.to_string())?;
        let router = build_router(memory, "standalone", None);
        Ok(Self {
            transport: Transport::Standalone {
                router,
                state_dir: state_dir.to_path_buf(),
            },
        })
    }

    pub fn transport_label(&self) -> String {
        match &self.transport {
            Transport::Http { base_url, .. } => format!("HTTP ({base_url})"),
            Transport::Unix { socket_path } => format!("Live UDS ({})", socket_path.display()),
            Transport::Standalone { state_dir, .. } => {
                format!("Standalone ({})", state_dir.display())
            }
        }
    }

    async fn request_json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        match &self.transport {
            Transport::Http {
                base_url,
                token,
                client,
            } => {
                let url = format!("{base_url}{path}");
                let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
                    .map_err(|e| e.to_string())?;
                let mut builder = client.request(req_method, &url);
                if let Some(tok) = token {
                    builder = builder.bearer_auth(tok);
                }
                if let Some(json_body) = body {
                    builder = builder.json(&json_body);
                }
                let resp = builder
                    .send()
                    .await
                    .map_err(|e| format!("HTTP error: {e}"))?;
                let status = resp.status();
                let text = resp
                    .text()
                    .await
                    .map_err(|e| format!("Failed to read HTTP response: {e}"))?;
                let parsed: Value = serde_json::from_str(&text).unwrap_or_else(
                    |_| json!({"ok": false, "error": "invalid_json", "message": text}),
                );
                if !status.is_success() {
                    let msg = parsed["message"]
                        .as_str()
                        .or_else(|| parsed["error"].as_str())
                        .unwrap_or("request failed");
                    return Err(format!("HTTP {}: {msg}", status.as_u16()));
                }
                Ok(parsed)
            }
            Transport::Unix { socket_path } => {
                let stream = UnixStream::connect(socket_path)
                    .await
                    .map_err(|e| format!("failed to connect to {}: {e}", socket_path.display()))?;
                let io = TokioIo::new(stream);
                let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
                    .await
                    .map_err(|e| format!("UDS HTTP handshake failed: {e}"))?;
                tokio::spawn(async move {
                    let _ = conn.await;
                });

                let bytes = match body {
                    Some(v) => Bytes::from(v.to_string()),
                    None => Bytes::new(),
                };
                let mut builder = Request::builder()
                    .method(method)
                    .uri(path)
                    .header("host", "localhost")
                    .header("accept", "application/json");
                if !bytes.is_empty() {
                    builder = builder.header("content-type", "application/json");
                }
                let req = builder
                    .body(Full::new(bytes))
                    .map_err(|e| format!("failed to build request: {e}"))?;
                let resp = sender
                    .send_request(req)
                    .await
                    .map_err(|e| format!("UDS request failed: {e}"))?;
                let status = resp.status();
                let raw = resp
                    .into_body()
                    .collect()
                    .await
                    .map_err(|e| format!("failed to read UDS response: {e}"))?
                    .to_bytes();
                let parsed: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| {
                    json!({
                        "ok": false,
                        "error": "invalid_json",
                        "message": String::from_utf8_lossy(&raw).to_string()
                    })
                });
                if !status.is_success() {
                    let msg = parsed["message"]
                        .as_str()
                        .or_else(|| parsed["error"].as_str())
                        .unwrap_or("request failed");
                    return Err(format!("HTTP {}: {msg}", status.as_u16()));
                }
                Ok(parsed)
            }
            Transport::Standalone { router, .. } => {
                let mut builder = Request::builder()
                    .method(method)
                    .uri(path)
                    .header("accept", "application/json");
                let req_body = match body {
                    Some(v) => {
                        builder = builder.header("content-type", "application/json");
                        Body::from(v.to_string())
                    }
                    None => Body::empty(),
                };
                let req = builder
                    .body(req_body)
                    .map_err(|e| format!("failed to build standalone request: {e}"))?;
                let resp = router
                    .clone()
                    .oneshot(req)
                    .await
                    .map_err(|e| format!("standalone router error: {e}"))?;
                let status = resp.status();
                let raw = resp
                    .into_body()
                    .collect()
                    .await
                    .map_err(|e| format!("failed to read standalone response: {e}"))?
                    .to_bytes();
                let parsed: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| {
                    json!({
                        "ok": false,
                        "error": "invalid_json",
                        "message": String::from_utf8_lossy(&raw).to_string()
                    })
                });
                if !status.is_success() {
                    let msg = parsed["message"]
                        .as_str()
                        .or_else(|| parsed["error"].as_str())
                        .unwrap_or("request failed");
                    return Err(format!("HTTP {}: {msg}", status.as_u16()));
                }
                Ok(parsed)
            }
        }
    }

    pub async fn health(&self) -> Result<HealthInfo, String> {
        let val = self
            .request_json(Method::GET, "/api/v1/health", None)
            .await?;
        parse_value(val)
    }

    pub async fn get_config(&self) -> Result<MaskedMemoryConfig, String> {
        let val = self
            .request_json(Method::GET, "/api/v1/config", None)
            .await?;
        parse_value(val["config"].clone())
    }

    pub async fn update_config(
        &self,
        update: &ConfigUpdateRequest,
    ) -> Result<MaskedMemoryConfig, String> {
        let body = serde_json::to_value(update).map_err(|e| e.to_string())?;
        let val = self
            .request_json(Method::PUT, "/api/v1/config", Some(body))
            .await?;
        parse_value(val["config"].clone())
    }

    pub async fn test_config(&self, req: &ConfigTestRequest) -> Result<ConfigTestResponse, String> {
        let body = serde_json::to_value(req).map_err(|e| e.to_string())?;
        let val = self
            .request_json(Method::POST, "/api/v1/config/test", Some(body))
            .await?;
        parse_value(val)
    }

    pub async fn stats(&self) -> Result<MemoryStats, String> {
        let val = self
            .request_json(Method::GET, "/api/v1/stats", None)
            .await?;
        parse_value(val["stats"].clone())
    }

    pub async fn scheduler_status(&self) -> Result<SchedulerStatus, String> {
        let val = self
            .request_json(Method::GET, "/api/v1/scheduler", None)
            .await?;
        parse_value(val["scheduler"].clone())
    }

    pub async fn run_scheduler(&self, allow_local: bool) -> Result<SchedulerRunReport, String> {
        let val = self
            .request_json(
                Method::POST,
                "/api/v1/scheduler/run",
                Some(json!({"allow_local": allow_local})),
            )
            .await?;
        parse_value(val["report"].clone())
    }

    pub async fn list_skills(
        &self,
        agent_id: &str,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<SkillItem>, i64), String> {
        let path = format!(
            "/api/v1/agents/{}/skills?limit={limit}&offset={offset}",
            url_encode(agent_id)
        );
        let val = self.request_json(Method::GET, &path, None).await?;
        let total = val["total"].as_i64().unwrap_or(0);
        let skills: Vec<SkillItem> = parse_value(val["skills"].clone())?;
        Ok((skills, total))
    }

    pub async fn crystallize_skills(
        &self,
        agent_id: &str,
        mode: &str,
    ) -> Result<SkillCrystallizeReport, String> {
        let path = format!("/api/v1/agents/{}/skills/crystallize", url_encode(agent_id));
        let val = self
            .request_json(Method::POST, &path, Some(json!({"mode": mode})))
            .await?;
        parse_value(val["report"].clone())
    }

    pub async fn delete_skill(&self, agent_id: &str, slug: &str) -> Result<(), String> {
        let path = format!(
            "/api/v1/agents/{}/skills/{}",
            url_encode(agent_id),
            url_encode(slug)
        );
        let _ = self.request_json(Method::DELETE, &path, None).await?;
        Ok(())
    }

    pub async fn list_tasks(
        &self,
        agent_id: &str,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<TaskRecord>, i64), String> {
        let path = format!(
            "/api/v1/agents/{}/tasks?limit={limit}&offset={offset}",
            url_encode(agent_id)
        );
        let val = self.request_json(Method::GET, &path, None).await?;
        let total = val["total"].as_i64().unwrap_or(0);
        let tasks: Vec<TaskRecord> = parse_value(val["tasks"].clone())?;
        Ok((tasks, total))
    }

    pub async fn list_memories(
        &self,
        agent_id: &str,
        tier: Option<MemoryTier>,
        status: Option<MemoryStatus>,
        query: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<MemoryItem>, i64), String> {
        let mut qs = vec![format!("limit={limit}"), format!("offset={offset}")];
        if let Some(t) = tier {
            qs.push(format!("tier={}", t.as_str()));
        }
        if let Some(s) = status {
            qs.push(format!("status={}", s.as_str()));
        }
        if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
            qs.push(format!("q={}", url_encode(q)));
        }
        let path = format!(
            "/api/v1/agents/{}/memories?{}",
            url_encode(agent_id),
            qs.join("&")
        );
        let val = self.request_json(Method::GET, &path, None).await?;
        let total = val["total"].as_i64().unwrap_or(0);
        let memories: Vec<MemoryItem> = parse_value(val["memories"].clone())?;
        Ok((memories, total))
    }

    pub async fn get_memory(&self, agent_id: &str, id: i64) -> Result<MemoryDetail, String> {
        let path = format!("/api/v1/agents/{}/memories/{id}", url_encode(agent_id));
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val["detail"].clone())
    }

    pub async fn add_memory(
        &self,
        agent_id: &str,
        tier: MemoryTier,
        title: &str,
        content: &str,
        tags: Vec<String>,
        importance: f64,
    ) -> Result<MemoryItem, String> {
        let path = format!("/api/v1/agents/{}/memories", url_encode(agent_id));
        let body = json!({
            "tier": tier.as_str(),
            "title": title,
            "content": content,
            "tags": tags,
            "importance": importance,
        });
        let val = self.request_json(Method::POST, &path, Some(body)).await?;
        parse_value(val["memory"].clone())
    }

    pub async fn delete_memory(&self, agent_id: &str, id: i64) -> Result<(), String> {
        let path = format!("/api/v1/agents/{}/memories/{id}", url_encode(agent_id));
        let _ = self.request_json(Method::DELETE, &path, None).await?;
        Ok(())
    }

    pub async fn consolidate(
        &self,
        agent_id: &str,
        direction: &str,
        mode: &str,
    ) -> Result<ConsolidationReport, String> {
        let path = format!("/api/v1/agents/{}/consolidate", url_encode(agent_id));
        let body = json!({
            "direction": direction,
            "mode": mode,
        });
        let val = self.request_json(Method::POST, &path, Some(body)).await?;
        parse_value(val["report"].clone())
    }

    pub async fn list_kb_documents(
        &self,
        query: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<KbDocument>, i64), String> {
        let mut qs = vec![format!("limit={limit}"), format!("offset={offset}")];
        if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
            qs.push(format!("q={}", url_encode(q)));
        }
        let path = format!("/api/v1/kb/documents?{}", qs.join("&"));
        let val = self.request_json(Method::GET, &path, None).await?;
        let total = val["total"].as_i64().unwrap_or(0);
        let docs: Vec<KbDocument> = parse_value(val["documents"].clone())?;
        Ok((docs, total))
    }

    pub async fn get_kb_document(&self, doc_id: &str) -> Result<KbDocumentDetail, String> {
        let path = format!("/api/v1/kb/documents/{}", url_encode(doc_id));
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val["detail"].clone())
    }

    pub async fn upsert_kb_document(
        &self,
        doc_id: Option<&str>,
        title: &str,
        source: &str,
        content: &str,
        tags: Vec<String>,
    ) -> Result<KbDocument, String> {
        let body = json!({
            "doc_id": doc_id,
            "title": title,
            "source": source,
            "content": content,
            "tags": tags,
            "created_by": "admin-tui",
        });
        let val = self
            .request_json(Method::POST, "/api/v1/kb/documents", Some(body))
            .await?;
        parse_value(val["document"].clone())
    }

    pub async fn delete_kb_document(&self, doc_id: &str) -> Result<(), String> {
        let path = format!("/api/v1/kb/documents/{}", url_encode(doc_id));
        let _ = self.request_json(Method::DELETE, &path, None).await?;
        Ok(())
    }

    pub async fn search(&self, req: &SearchRequest) -> Result<SearchResponse, String> {
        let body = serde_json::to_value(req).map_err(|e| e.to_string())?;
        let val = self
            .request_json(Method::POST, "/api/v1/search", Some(body))
            .await?;
        parse_value(val["result"].clone())
    }
}

fn parse_value<T: DeserializeOwned>(val: Value) -> Result<T, String> {
    serde_json::from_value(val).map_err(|e| format!("response parse error: {e}"))
}

fn url_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
