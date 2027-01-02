pub mod assistant;
#[cfg(target_os = "linux")]
mod upgrade;
use crate::admin::{activity, build_router, ADMIN_SOCK_FILE};
use crate::control_plane::{
    FireAgentResult, HireAgentRequest, HireAgentResult, ProjectEvent, SpawnAgentResult,
};
use crate::memory::config::{ensure_private_dir, ConfigUpdateRequest, MaskedMemoryConfig};
use crate::memory::llm::{ModelDiscovery, PROBE_TIMEOUT_MS};
use crate::memory::service::{
    ConfigTestRequest, ConfigTestResponse, ConsolidationReport, MemoryService, SchedulerRunReport,
    SchedulerStatus, SearchRequest, SearchResponse, SkillCrystallizeReport,
};
use crate::memory::store::embeddings::{EmbeddingPreview, EmbeddingReport, EmbeddingRequest};
use crate::memory::store::{
    KbDocument, KbDocumentDetail, MemoryDetail, MemoryItem, MemoryStats, MemoryStatus, MemoryTier,
    SkillItem, TaskRecord,
};
use crate::orchestrator::HarnessKind;
use crate::store::{
    AgentRecord, ExecJobRecord, GitGrantRecord, HumanQuestionRecord, ProjectRecord, SubagentRecord,
};
use axum::body::Body;
use axum::Router;
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Read as _;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::net::UnixStream;
use tokio::sync::watch;
use tower::ServiceExt;

/// One immutable form selection. Keep the same value (including its client
/// key) for preview, submission and any retry of a lost acknowledgment.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectAction {
    pub project: String,
    pub expected_instance: String,
    pub expected_policy_version: u64,
    pub request_id: String,
    pub operation: crate::store::action::api::Operation,
}

impl ProjectAction {
    pub fn from_capabilities(
        caps: &Value,
        request_id: String,
        operation: crate::store::action::api::Operation,
    ) -> Result<Self, String> {
        let unsupported = || "conversation.actions.v2 unavailable".to_owned();
        if !caps["capabilities"]
            .as_array()
            .is_some_and(|a| a.iter().any(|c| c == crate::store::action::api::CAPABILITY))
        {
            return Err(unsupported());
        }
        Ok(Self {
            project: caps["project"].as_str().ok_or_else(unsupported)?.into(),
            expected_instance: caps["instance"].as_str().ok_or_else(unsupported)?.into(),
            expected_policy_version: caps["policy_version"].as_u64().ok_or_else(unsupported)?,
            request_id,
            operation,
        })
    }

    fn submission(&self, review: Option<&Value>, approve: Option<bool>) -> Result<Value, String> {
        let mut req = self.envelope("work.submit");
        if let Some(review) = review {
            if review["project"] != self.project
                || review["instance"] != self.expected_instance
                || review["request_id"] != self.request_id
                || review["policy_version"] != self.expected_policy_version
            {
                return Err("action_review_changed".into());
            }
            // Assistant reviews bind the exact wire operation. A typed
            // round-trip alone adds omitted defaults to create requests.
            if let Some(original) = review.get("operation") {
                let checked =
                    crate::store::action::api::Operation::decode(original, &self.expected_instance)
                        .map_err(|_| "action_review_changed")?;
                if json!(checked) != req["operation"] {
                    return Err("action_review_changed".into());
                }
                req["operation"] = original.clone();
            }
            for key in ["operation_id", "revision", "review_id"] {
                req[key] = review[key].clone();
            }
        }
        if let Some(value) = approve {
            req["approve"] = json!(value);
        }
        Ok(req)
    }

    fn envelope(&self, action: &str) -> Value {
        let mut req = json!(self);
        req["action"] = json!(action);
        req["requires"] = json!(crate::store::action::api::CAPABILITY);
        req
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthInfo {
    pub ok: bool,
    pub version: String,
    pub api_version: String,
    pub mode: String,
    #[serde(default)]
    pub control_plane: bool,
    #[serde(default)]
    pub head_only_import: bool,
    #[serde(default)]
    pub upgrade_pause: bool,
    pub state_dir: String,
    pub memory_data_dir: String,
    pub llm_enabled: bool,
    pub llm_provider: String,
    pub llm_model: String,
    pub embedding_enabled: bool,
    pub embedding_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectDetail {
    pub project: ProjectRecord,
    #[serde(default)]
    pub subagents: Vec<SubagentRecord>,
    #[serde(default)]
    pub exec_jobs: Vec<ExecJobRecord>,
    #[serde(default)]
    pub git_grants: Vec<GitGrantRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStatusDetail {
    pub agent: AgentRecord,
    #[serde(default)]
    pub host_running: bool,
    #[serde(default)]
    pub subagents: Vec<SubagentRecord>,
    #[serde(default)]
    pub exec_jobs: Vec<ExecJobRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct DaemonLaunchOptions {
    pub state_dir: PathBuf,
    pub admin_socket: Option<PathBuf>,
    pub memory_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub auto_launch: bool,
}

#[derive(Clone)]
enum Transport {
    Http {
        base_url: String,
        token: Option<String>,
        client: reqwest::Client,
        stream_client: reqwest::Client,
    },
    Unix {
        socket_path: PathBuf,
    },
    Standalone {
        router: Router,
        _storage: std::sync::Arc<crate::storage::StorageGuard>,
        state_dir: PathBuf,
    },
}

#[derive(Clone)]
pub struct AdminClient {
    transport: Transport,
    concurrent_probes: Arc<AtomicBool>,
    service_wait: Option<watch::Sender<bool>>,
    ordered_views: bool,
}

// An interrupted request can be dropped mid-await. Resume the client's
// local action timer on every exit, including cancellation.
struct ServiceWait(watch::Sender<bool>);

impl Drop for ServiceWait {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

type CallHeader<'a> = Option<(&'static str, &'a str)>;

fn still_active(header: CallHeader<'_>, response: &http::HeaderMap) -> bool {
    header.is_some_and(|(name, id)| {
        name == activity::PROBE
            && response
                .get(activity::ACTIVE)
                .is_some_and(|value| value == id)
    })
}

// A successful health response, another turn's receipt or a pending
// reservation cannot stand in for the original model response.
fn completed(request: &Value, read: &Value, reply: Value) -> Option<Value> {
    let key = request["request_id"].as_str()?;
    if read["action"] == "inbox" {
        if request["expected_instance"].is_string()
            && reply["board"]["instance"] != request["expected_instance"]
        {
            return None;
        }
        // Select by the durable request key. A replay with a different
        // payload must not borrow the first submission's receipt.
        let digest = crate::store::sha256_bytes(&request.to_string());
        let row = reply["entries"].as_array()?.iter().find(|row| {
            row["input"]["request_id"] == key
                && row["input"]["action"] == request["action"]
                && row["input"]["project"] == request["project"]
                && crate::store::sha256_bytes(&row["input"].to_string()) == digest
                && row["seq"].is_u64()
                && row["reply"].is_object()
                && matches!(
                    row["status"].as_str(),
                    Some("pending" | "report" | "observation" | "delegated" | "stale")
                )
        })?;
        if matches!(row["status"].as_str(), Some("delegated" | "stale")) {
            let mut decision = row["decision"].clone();
            if !matches!(request["action"].as_str(), Some("advise" | "refresh"))
                || decision["status"] != row["status"]
                || decision["seq"] != row["seq"]
            {
                return None;
            }
            if row["status"] == "delegated" {
                if decision["applied"].is_null() || !decision["version"].is_u64() {
                    return None;
                }
            } else if decision["reply"] != row["reply"]
                || decision["refresh"]["seq"] != row["seq"]
                || decision["refresh"]["project"] != request["project"]
                || decision["refresh"]["expected_instance"] != reply["board"]["instance"]
                || !decision["observed_version"].is_u64()
                || !decision["current_version"].is_u64()
            {
                return None;
            }
            decision["ok"] = json!(true);
            return Some(decision);
        }
        return Some(
            json!({"ok":true,"seq":row["seq"],"status":row["status"],"reply":row["reply"]}),
        );
    }
    if request["expected_instance"].is_string() && reply["instance"] != request["expected_instance"]
        || request["project"].is_string()
            && reply["project"] != request["project"]
            && (read["action"] == "receipt" || reply["project"].is_string())
        || reply["request_id"] != key
    {
        return None;
    }
    let status = reply["status"].as_str()?;
    let done = match read["action"].as_str()? {
        "assist.receipt" => {
            matches!(status, "done" | "cancelled" | "interrupted")
                && request["action"] == "assist.submit"
                && request["project"].is_string()
                && reply["project"] == request["project"]
                && request["operation_id"].is_string()
                && reply["operation_id"] == request["operation_id"]
                && request["revision"].is_u64()
                && reply["revision"] == request["revision"]
                && (reply["share"] == request["share"] || assistant::metadata_only(&reply))
                && reply["policy_version"] == request["expected_policy_version"]
        }
        "receipt" => matches!(
            status,
            "done" | "interrupted" | "confirm" | "waiting" | "clarify"
        ),
        "staffing" => {
            request["project"].is_string()
                && request["expected_instance"].is_string()
                && reply["kind"] == "advice"
                && matches!(status, "done" | "stale" | "invalid")
        }
        _ => false,
    };
    done.then_some(reply)
}

impl AdminClient {
    /// Observe a single foreground operation, including model calls
    /// made conditionally after its local preview.
    pub fn watch_service_wait(mut self, sender: watch::Sender<bool>) -> Self {
        self.service_wait = Some(sender);
        self
    }

    pub fn connect_http(
        base_url: impl Into<String>,
        token: Option<String>,
    ) -> Result<Self, String> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_owned();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err("endpoint must start with http:// or https://".into());
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|err| err.to_string())?;
        let stream_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|err| err.to_string())?;
        Ok(Self {
            concurrent_probes: Default::default(),
            service_wait: None,
            ordered_views: false,
            transport: Transport::Http {
                base_url,
                token: token.filter(|t| !t.trim().is_empty()),
                client,
                stream_client,
            },
        })
    }

    /// Whether a returned path refers to this machine's local daemon.
    pub fn uses_local_socket(&self) -> bool {
        matches!(self.transport, Transport::Unix { .. })
    }

    pub fn connect_unix(socket_path: PathBuf) -> Self {
        Self {
            concurrent_probes: Default::default(),
            service_wait: None,
            ordered_views: false,
            transport: Transport::Unix { socket_path },
        }
    }

    pub async fn ensure_daemon_running(opts: &DaemonLaunchOptions) -> Result<Self, String> {
        Self::connect_or_launch(opts).await
    }

    /// Connect to a live control-plane daemon over UDS, launching `agent-channel serve`
    /// in managed mode if absent and `opts.auto_launch` is true.
    pub async fn connect_or_launch(opts: &DaemonLaunchOptions) -> Result<Self, String> {
        let default_sock = opts.state_dir.join(ADMIN_SOCK_FILE);
        let sock = opts
            .admin_socket
            .clone()
            .unwrap_or_else(|| default_sock.clone());

        if let Ok(client) = probe_unix_daemon(&sock).await {
            return Ok(client);
        }

        if !opts.auto_launch {
            return Err(format!(
                "control plane daemon is not running at {} (--no-auto-launch set)",
                sock.display()
            ));
        }

        if opts
            .admin_socket
            .as_ref()
            .is_some_and(|p| p != &default_sock)
        {
            return Err(format!(
                "daemon is not running at custom socket {}; auto-launch only manages {}",
                sock.display(),
                default_sock.display()
            ));
        }

        ensure_private_dir(&opts.state_dir).map_err(|e| {
            format!(
                "failed to prepare state directory {}: {e}",
                opts.state_dir.display()
            )
        })?;

        crate::storage::maintenance::ensure_unmarked(&opts.state_dir).map_err(|e| e.to_string())?;
        let launch_lock_path = opts.state_dir.join("daemon-launch.lock");
        let _launch_lock = acquire_launch_lock(&launch_lock_path).await?;

        if let Ok(client) = probe_unix_daemon(&sock).await {
            return Ok(client);
        }

        Self::launch_locked(opts, &resolve_agent_channel_binary(), None).await
    }

    async fn launch_locked(
        opts: &DaemonLaunchOptions,
        bin: &Path,
        paused_host_off: Option<bool>,
    ) -> Result<Self, String> {
        let sock = opts.state_dir.join(ADMIN_SOCK_FILE);
        let log_path = opts.state_dir.join("daemon.log");
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&log_path)
            .map_err(|e| format!("failed to open {}: {e}", log_path.display()))?;
        let stderr_file = log_file
            .try_clone()
            .map_err(|e| format!("failed to clone daemon log handle: {e}"))?;

        let mut cmd = Command::new(bin);
        // Only a fresh launch inherits the caller's host policy.
        if let Some(off) = paused_host_off {
            cmd.env("MPA_HOST_MODE", if off { "off" } else { "on" });
        }
        // A pre-M17 executable rejects this option before opening any database.
        cmd.arg("--state-dir")
            .arg(&opts.state_dir)
            .arg("serve")
            .arg("--require-storage-format")
            .arg(crate::storage::FORMAT.to_string());
        if let Some(ref mem_dir) = opts.memory_dir {
            cmd.arg("--memory-dir").arg(mem_dir);
        }
        if let Some(ref data_dir) = opts.data_dir {
            cmd.arg("--data-dir").arg(data_dir);
            cmd.env("MPA_DATA_DIR", data_dir);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(stderr_file));

        // Detach child into its own process group so terminal SIGINT (e.g. during `watch`)
        // does not kill the background control-plane daemon.
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "failed to launch control plane daemon '{}': {e}",
                bin.display()
            )
        })?;

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(client) = probe_unix_daemon(&sock).await {
                return Ok(client);
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|e| format!("failed to poll launched daemon status: {e}"))?
            {
                if let Ok(client) = probe_unix_daemon(&sock).await {
                    return Ok(client);
                }
                let log_tail = read_log_tail(&log_path, 2048);
                return Err(format!(
                    "auto-launched daemon exited early with {status}; log: {log_tail}"
                ));
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let log_tail = read_log_tail(&log_path, 2048);
                return Err(format!(
                    "timed out waiting for control plane daemon at {}; log: {log_tail}",
                    sock.display()
                ));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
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
        let mut storage = crate::storage::StorageGuard::start(
            state_dir,
            None,
            memory_dir_override.as_deref(),
            false,
        )
        .map_err(|e| e.to_string())?;
        let memory = MemoryService::open_guarded(
            state_dir,
            memory_dir_override,
            BTreeSet::new(),
            Some(&mut storage),
        )
        .map_err(|e| e.to_string())?;
        let router = build_router(memory, "standalone", None);
        Ok(Self {
            concurrent_probes: Default::default(),
            service_wait: None,
            ordered_views: false,
            transport: Transport::Standalone {
                router,
                _storage: std::sync::Arc::new(storage),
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
        let Some((request, read)) = body
            .as_ref()
            .and_then(|input| activity::read_for(path, input).map(|read| (input, read)))
        else {
            return self
                .send_json(method, path, body.as_ref(), None)
                .await
                .map(|(value, _)| value);
        };
        let id = crate::store::mint_random_hex(16).map_err(|error| error.to_string())?;
        let _waiting = self.service_wait.clone().map(|tx| {
            tx.send_replace(true);
            ServiceWait(tx)
        });
        // Probe only the original, authenticated read. A second read closes
        // the race between a still-pending snapshot and the call finishing.
        // Legacy servers can supply a final receipt but cannot prove that a
        // missing response is still in flight. Never replay the model call.
        let observe = async {
            loop {
                tokio::time::sleep(crate::secretary::PROBE_AFTER).await;
                for attempt in 0..2 {
                    let check = self.send_json(
                        Method::POST,
                        path,
                        Some(&read),
                        Some((activity::PROBE, &id)),
                    );
                    if let Ok(Ok((receipt, active))) =
                        tokio::time::timeout(Duration::from_secs(3), check).await
                    {
                        if receipt["ok"] == true {
                            if let Some(done) = completed(request, &read, receipt) {
                                return Ok(done);
                            }
                            if active {
                                break;
                            }
                        }
                    }
                    if attempt == 1 {
                        return Err("service_unreachable_check_receipt".into());
                    }
                }
            }
        };
        tokio::select! {
            biased;
            result = self.send_json(method, path, Some(request), Some((activity::CALL, &id))) => result.map(|(value,_)|value),
            result = observe => result,
        }
    }

    async fn send_json(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        header: CallHeader<'_>,
    ) -> Result<(Value, bool), String> {
        let service = header.is_some_and(|(name, _)| name == activity::CALL);
        match &self.transport {
            Transport::Http {
                base_url,
                token,
                client,
                ..
            } => {
                let url = format!("{base_url}{path}");
                let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
                    .map_err(|e| e.to_string())?;
                let mut builder = client.request(req_method, &url);
                if let Some((name, id)) = header {
                    builder = builder.header(name, id);
                }
                if !service {
                    builder = builder.timeout(match path {
                        "/api/v1/director" | "/api/v1/conversation" => Duration::from_secs(150),
                        "/api/v1/config/test" => Self::LEGACY_TEST_BUDGET,
                        _ => Duration::from_secs(60),
                    });
                }
                if let Some(tok) = token {
                    builder = builder.bearer_auth(tok);
                }
                if let Some(json_body) = body {
                    builder = builder.json(json_body);
                }
                let resp = builder
                    .send()
                    .await
                    .map_err(|e| format!("HTTP error: {e}"))?;
                let active = still_active(header, resp.headers());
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
                Ok((parsed, active))
            }
            Transport::Unix { socket_path } => {
                let connect = UnixStream::connect(socket_path);
                let stream = if service {
                    tokio::time::timeout(Duration::from_secs(10), connect)
                        .await
                        .map_err(|_| "timed out connecting to service".to_owned())?
                } else {
                    connect.await
                }
                .map_err(|e| format!("failed to connect to {}: {e}", socket_path.display()))?;
                // Negotiate metadata outside business arguments, fingerprints
                // and probe keys. Older daemons ignore these query fields.
                let path = match (self.ordered_views, path) {
                    (true, "/api/v1/direct") => "/api/v1/direct?ordered=1",
                    (true, "/api/v1/contacts") => "/api/v1/contacts?ordered=1",
                    (true, "/api/v1/conversation") => "/api/v1/conversation?ordered=1",
                    _ => path,
                };
                Self::send_unix(stream, method, path, body, header).await
            }
            Transport::Standalone { router, .. } => {
                let mut builder = Request::builder()
                    .method(method)
                    .uri(path)
                    .header("accept", "application/json");
                if let Some((name, id)) = header {
                    builder = builder.header(name, id);
                }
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
                let active = still_active(header, resp.headers());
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
                Ok((parsed, active))
            }
        }
    }

    // An installer can send a pause through the exact socket whose peer it verified.
    #[cfg(target_os = "linux")]
    async fn request_unix(
        stream: UnixStream,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        Self::send_unix(stream, method, path, body.as_ref(), None)
            .await
            .map(|(value, _)| value)
    }

    async fn send_unix(
        stream: UnixStream,
        method: Method,
        path: &str,
        body: Option<&Value>,
        header: CallHeader<'_>,
    ) -> Result<(Value, bool), String> {
        let (status, parsed, active) =
            Self::unix_response(stream, method, path, body, header).await?;
        if !status.is_success() {
            let msg = parsed["message"]
                .as_str()
                .or_else(|| parsed["error"].as_str())
                .unwrap_or("request failed");
            return Err(format!("HTTP {}: {msg}", status.as_u16()));
        }
        Ok((parsed, active))
    }

    /// Personal chat is restricted to the local admin socket. A caller
    /// reconciling a lost write needs the HTTP status *and* the business
    /// receipt, including structured rejections.
    pub async fn personal_response(&self, body: &Value) -> Result<(u16, Value), String> {
        let Transport::Unix { socket_path } = &self.transport else {
            return Err("local_secretary_only".into());
        };
        let stream = UnixStream::connect(socket_path)
            .await
            .map_err(|e| e.to_string())?;
        let (status, response, _) =
            Self::unix_response(stream, Method::POST, "/api/v1/secretary", Some(body), None)
                .await?;
        Ok((status.as_u16(), response))
    }

    async fn unix_response(
        stream: UnixStream,
        method: Method,
        path: &str,
        body: Option<&Value>,
        header: CallHeader<'_>,
    ) -> Result<(http::StatusCode, Value, bool), String> {
        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| format!("UDS HTTP handshake failed: {e}"))?;
        let mut connection = tokio::task::JoinSet::new();
        connection.spawn(async move {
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
        if let Some((name, id)) = header {
            builder = builder.header(name, id);
        }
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
        let active = still_active(header, resp.headers());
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
        Ok((status, parsed, active))
    }

    pub async fn health(&self) -> Result<HealthInfo, String> {
        let val = self
            .request_json(Method::GET, "/api/v1/health", None)
            .await?;
        parse_value(val)
    }

    pub async fn pause(
        &self,
        roots: &crate::storage::maintenance::Roots,
    ) -> Result<String, String> {
        let result = self
            .request_json(
                Method::POST,
                "/api/v1/maintenance/pause",
                Some(serde_json::to_value(roots).map_err(|e| e.to_string())?),
            )
            .await?;
        Self::pause_id(&result)
    }

    fn pause_id(result: &Value) -> Result<String, String> {
        result["id"]
            .as_str()
            .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
            .ok_or_else(|| "maintenance_missing_id".into())
    }

    pub async fn get_config(&self) -> Result<MaskedMemoryConfig, String> {
        let val = self
            .request_json(Method::GET, "/api/v1/config", None)
            .await?;
        self.read_masked_config(val)
    }

    pub async fn update_config(
        &self,
        update: &ConfigUpdateRequest,
    ) -> Result<MaskedMemoryConfig, String> {
        self.check_protocol(Some(update)).await?;
        let body = serde_json::to_value(update).map_err(|e| e.to_string())?;
        let val = self
            .request_json(Method::PUT, "/api/v1/config", Some(body))
            .await?;
        self.read_masked_config(val)
    }

    async fn check_protocol(&self, update: Option<&ConfigUpdateRequest>) -> Result<(), String> {
        if update
            .and_then(|d| d.llm.as_ref())
            .is_some_and(|l| l.limits.is_some() || l.budget.is_some())
        {
            if !self
                .get_config()
                .await?
                .capabilities
                .iter()
                .any(|c| c == "llm_budget_v1")
            {
                return Err("Upgrade the daemon before using model budgets.".into());
            }
            return Ok(());
        }
        if update.and_then(|d| d.llm.as_ref()).is_some_and(|llm| {
            llm.protocol.is_some() || llm.output_policy.is_some() || llm.send_temperature.is_some()
        }) && !self
            .get_config()
            .await?
            .capabilities
            .iter()
            .any(|c| c == "llm_protocols_v1")
        {
            return Err("Upgrade the daemon before using protocol-specific LLM settings.".into());
        }
        Ok(())
    }

    // The older endpoint runs LLM (up to 300s), embedding (300s) and
    // rerank (30s) serially. Unknown peers get the same bounded allowance.
    const LEGACY_TEST_BUDGET: Duration = Duration::from_secs(300 + 300 + 30 + 5);

    fn read_masked_config(&self, value: Value) -> Result<MaskedMemoryConfig, String> {
        let cfg: MaskedMemoryConfig = parse_value(value["config"].clone())?;
        self.concurrent_probes.store(
            cfg.capabilities
                .iter()
                .any(|cap| cap == "single_model_probe"),
            Ordering::Relaxed,
        );
        Ok(cfg)
    }

    fn probe_budget(&self, path: &str) -> Duration {
        if path == "/api/v1/config/test" && !self.concurrent_probes.load(Ordering::Relaxed) {
            Self::LEGACY_TEST_BUDGET
        } else {
            Duration::from_millis(PROBE_TIMEOUT_MS + 5000)
        }
    }

    async fn probe<T: DeserializeOwned>(
        &self,
        path: &str,
        req: &ConfigTestRequest,
    ) -> Result<T, String> {
        self.check_protocol(req.draft.as_ref()).await?;
        let body = serde_json::to_value(req).map_err(|_| "Invalid model draft")?;
        // Leave transport headroom beyond the concurrent per-target server budget.
        let response = tokio::time::timeout(
            self.probe_budget(path),
            self.request_json(Method::POST, path, Some(body)),
        )
        .await
        .map_err(|_| "Model request timed out. Check the service before retrying.")??;
        parse_value(response)
    }

    pub async fn test_config(&self, req: &ConfigTestRequest) -> Result<ConfigTestResponse, String> {
        if req.target.as_deref() == Some("quick_llm")
            && !self
                .get_config()
                .await?
                .capabilities
                .iter()
                .any(|c| c == "llm_budget_v1")
        {
            return Err("Quick test unavailable on this daemon.".into());
        }
        self.probe("/api/v1/config/test", req).await
    }

    pub async fn discover_models(&self, req: &ConfigTestRequest) -> Result<ModelDiscovery, String> {
        self.probe("/api/v1/config/models", req).await
    }

    pub async fn llm_batches(&self, agent: &str, offset: usize) -> Result<Value, String> {
        crate::memory::config::validate_agent_id_segment(agent)?;
        self.request_json(
            Method::GET,
            &format!("/api/v1/agents/{agent}/llm-batches?offset={offset}"),
            None,
        )
        .await
    }

    pub async fn release_llm_batch(&self, agent: &str, request: Value) -> Result<Value, String> {
        crate::memory::config::validate_agent_id_segment(agent)?;
        self.request_json(
            Method::POST,
            &format!("/api/v1/agents/{agent}/llm-batches"),
            Some(request),
        )
        .await
    }

    pub async fn preview_embeddings(
        &self,
        req: &EmbeddingRequest,
    ) -> Result<EmbeddingPreview, String> {
        let val = self
            .request_json(Method::POST, "/api/v1/embeddings/preview", Some(json!(req)))
            .await?;
        parse_value(val["preview"].clone())
    }

    pub async fn rebuild_embeddings(
        &self,
        req: &EmbeddingPreview,
    ) -> Result<EmbeddingReport, String> {
        let val = self
            .request_json(Method::POST, "/api/v1/embeddings/rebuild", Some(json!(req)))
            .await?;
        parse_value(val["report"].clone())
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

    pub async fn record_skill_use(
        &self,
        agent_id: &str,
        slug: &str,
        request_id: &str,
    ) -> Result<SkillItem, String> {
        let path = format!(
            "/api/v1/agents/{}/skills/{}/use",
            url_encode(agent_id),
            url_encode(slug)
        );
        let val = self
            .request_json(Method::POST, &path, Some(json!({"request_id": request_id})))
            .await?;
        parse_value(val["skill"].clone())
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

    pub async fn episode_page(
        &self,
        agent_id: &str,
        task_id: &str,
        after_id: i64,
        limit: usize,
    ) -> Result<crate::memory::store::episodes::EpisodePage, String> {
        let path = format!(
            "/api/v1/agents/{}/episodes/{}?after_id={after_id}&limit={limit}",
            url_encode(agent_id),
            url_encode(task_id)
        );
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val["page"].clone())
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

    // -----------------------------------------------------------------------
    // M2.2 Control Plane APIs (Projects, Agents, Nonces, Gateway, SSE)
    // -----------------------------------------------------------------------

    pub async fn list_projects(&self) -> Result<Vec<ProjectRecord>, String> {
        let val = self
            .request_json(Method::GET, "/api/v1/projects", None)
            .await?;
        parse_value(val["projects"].clone())
    }

    pub async fn import_head(&self, name: &str, location: &Path) -> Result<ProjectRecord, String> {
        let body = json!({"name":name, "location":location, "head_only":true});
        let val = self
            .request_json(Method::POST, "/api/v1/projects", Some(body))
            .await?;
        parse_value(val["project"].clone())
    }

    pub async fn outstanding_imports(&self) -> Result<Value, String> {
        self.request_json(Method::GET, "/api/v1/project-imports", None)
            .await
    }

    /// A distinct endpoint ensures an older server cannot silently ignore
    /// the idempotency key and perform a second initialization.
    pub async fn import_project(
        &self,
        request: &crate::store::ImportRequest,
    ) -> Result<Value, String> {
        self.request_json(
            Method::POST,
            "/api/v1/project-imports",
            Some(json!(request)),
        )
        .await
    }

    pub async fn create_project(
        &self,
        name: &str,
        location: &Path,
        snapshot: bool,
    ) -> Result<ProjectRecord, String> {
        let body = json!({
            "name": name,
            "location": location.display().to_string(),
            "snapshot": snapshot,
        });
        let val = self
            .request_json(Method::POST, "/api/v1/projects", Some(body))
            .await?;
        parse_value(val["project"].clone())
    }

    pub async fn get_project(&self, name: &str) -> Result<ProjectRecord, String> {
        let path = format!("/api/v1/projects/{}", url_encode(name));
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val["project"].clone())
    }

    pub async fn people(&self, request: Value) -> Result<Value, String> {
        self.request_json(Method::POST, "/api/v1/people", Some(request))
            .await
    }

    pub async fn models(&self, request: Value) -> Result<Value, String> {
        self.request_json(Method::POST, "/api/v1/models", Some(request))
            .await
    }

    pub async fn subscribe_briefings(&self) -> Result<ProjectEventStream, String> {
        self.event_stream("/api/v1/secretary/briefings/events".into())
            .await
    }

    pub fn ordered_views(mut self) -> Self {
        self.ordered_views = true;
        self
    }

    pub async fn subscribe_views(&self) -> Result<ProjectEventStream, String> {
        self.event_stream("/api/v1/personal/views".into()).await
    }

    pub async fn subscribe_personal(&self) -> Result<ProjectEventStream, String> {
        self.event_stream("/api/v1/personal/events".into()).await
    }

    pub async fn subscribe_direct(&self) -> Result<ProjectEventStream, String> {
        self.event_stream("/api/v1/direct/events".into()).await
    }

    pub async fn direct_messages(&self, request: Value) -> Result<Value, String> {
        self.request_json(Method::POST, "/api/v1/direct", Some(request))
            .await
    }

    pub async fn contacts(&self, request: Value) -> Result<Value, String> {
        self.request_json(Method::POST, "/api/v1/contacts", Some(request))
            .await
    }
    pub async fn director(&self, request: Value) -> Result<Value, String> {
        self.request_json(Method::POST, "/api/v1/director", Some(request))
            .await
    }
    pub async fn snapshots(&self, request: Value) -> Result<Value, String> {
        self.request_json(Method::POST, "/api/v1/snapshots", Some(request))
            .await
    }

    pub async fn secretary(&self, mut request: Value) -> Result<Value, String> {
        // Legacy sends always require the same protocol. Never infer a
        // transport capability from a user's punctuation or body.
        if request["action"] == "send" && request.get("requires").is_none() {
            request["requires"] = json!("secretary.followups.v1");
        }
        self.request_json(Method::POST, "/api/v1/secretary", Some(request))
            .await
    }

    pub async fn work_preview(&self, action: &ProjectAction) -> Result<Value, String> {
        self.conversation(action.envelope("work.preview")).await
    }

    pub async fn work_submit(
        &self,
        action: &ProjectAction,
        review: Option<&Value>,
        approve: Option<bool>,
    ) -> Result<Value, String> {
        let req = action.submission(review, approve)?;
        self.conversation(req).await
    }

    pub async fn conversation(&self, request: Value) -> Result<Value, String> {
        self.request_json(Method::POST, "/api/v1/conversation", Some(request))
            .await
    }

    pub async fn subscribe_work_updates(&self) -> Result<ProjectEventStream, String> {
        self.event_stream("/api/v1/secretary/work/events".into())
            .await
    }

    pub async fn subscribe_meeting_updates(
        &self,
        project: &str,
        after: u64,
    ) -> Result<ProjectEventStream, String> {
        self.event_stream(format!(
            "/api/v1/conversation/events?after={after}&project={}&meeting_updates=true",
            url_encode(project)
        ))
        .await
    }

    pub async fn subscribe_conversation(
        &self,
        project: Option<&str>,
        after: u64,
    ) -> Result<ProjectEventStream, String> {
        let mut path = format!("/api/v1/conversation/events?after={after}");
        if let Some(p) = project {
            path.push_str(&format!("&project={}", url_encode(p)));
        }
        self.event_stream(path).await
    }
    pub async fn work(&self, name: &str, request: Value) -> Result<Value, String> {
        self.request_json(
            Method::POST,
            &format!("/api/v1/projects/{}/work", url_encode(name)),
            Some(request),
        )
        .await
    }
    pub async fn work_queue(&self, name: &str) -> Result<crate::store::WorkQueue, String> {
        let path = format!("/api/v1/projects/{}/work-queue", url_encode(name));
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val["queue"].clone())
    }

    pub async fn get_project_detail(&self, name: &str) -> Result<ProjectDetail, String> {
        let path = format!("/api/v1/projects/{}", url_encode(name));
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val)
    }

    pub async fn delete_project(&self, name: &str, force: bool) -> Result<Value, String> {
        let path = format!("/api/v1/projects/{}?force={force}", url_encode(name));
        self.request_json(Method::DELETE, &path, None).await
    }

    pub async fn set_project_leader(
        &self,
        name: &str,
        agent_id: &str,
    ) -> Result<ProjectRecord, String> {
        let path = format!("/api/v1/projects/{}/leader", url_encode(name));
        let val = self
            .request_json(Method::POST, &path, Some(json!({ "agent_id": agent_id })))
            .await?;
        parse_value(val["project"].clone())
    }

    pub async fn pause_project(&self, name: &str) -> Result<ProjectRecord, String> {
        let path = format!("/api/v1/projects/{}/pause", url_encode(name));
        let val = self.request_json(Method::POST, &path, None).await?;
        parse_value(val["project"].clone())
    }

    pub async fn resume_project(&self, name: &str) -> Result<ProjectRecord, String> {
        let path = format!("/api/v1/projects/{}/resume", url_encode(name));
        let val = self.request_json(Method::POST, &path, None).await?;
        parse_value(val["project"].clone())
    }

    pub async fn abort_project(&self, name: &str) -> Result<ProjectRecord, String> {
        let path = format!("/api/v1/projects/{}/abort", url_encode(name));
        let val = self.request_json(Method::POST, &path, None).await?;
        parse_value(val["project"].clone())
    }

    pub async fn git_operation(
        &self,
        name: &str,
        action: &crate::control_plane::GitAction,
    ) -> Result<Value, String> {
        let path = format!("/api/v1/projects/{}/git-operations", url_encode(name));
        self.request_json(Method::POST, &path, Some(json!(action)))
            .await
    }

    /// Do not send a branch-only write to an older, potentially unsafe daemon.
    pub async fn apply_project_branch(&self, _name: &str, branch: &str) -> Result<Value, String> {
        crate::orchestrator::validate_git_branch_name(branch)?;
        Err(crate::orchestrator::GIT_APPLY_GUIDANCE.into())
    }

    pub async fn send_project_message(
        &self,
        name: &str,
        request_id: Option<&str>,
        payload: Value,
    ) -> Result<Value, String> {
        let path = format!("/api/v1/projects/{}/messages", url_encode(name));
        let mut map = Map::new();
        if let Some(rid) = request_id {
            map.insert("request_id".into(), json!(rid));
        }
        map.insert("payload".into(), payload);
        self.request_json(Method::POST, &path, Some(Value::Object(map)))
            .await
    }

    pub async fn list_project_questions(
        &self,
        name: &str,
        status: Option<&str>,
    ) -> Result<Vec<HumanQuestionRecord>, String> {
        let path = match status
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        {
            Some(s) => format!(
                "/api/v1/projects/{}/questions?status={}",
                url_encode(name),
                url_encode(s)
            ),
            None => format!("/api/v1/projects/{}/questions", url_encode(name)),
        };
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val["questions"].clone())
    }

    pub async fn answer_project_question(
        &self,
        name: &str,
        qid: &str,
        answer_text: &str,
        grant_git_once: Option<(String, Option<String>)>,
        grant_git_branch: Option<(String, String)>,
    ) -> Result<Value, String> {
        self.answer_project_question_at(
            name,
            qid,
            answer_text,
            grant_git_once,
            grant_git_branch,
            None,
        )
        .await
    }

    pub async fn answer_project_question_at(
        &self,
        name: &str,
        qid: &str,
        answer_text: &str,
        grant_git_once: Option<(String, Option<String>)>,
        grant_git_branch: Option<(String, String)>,
        expected_instance: Option<&str>,
    ) -> Result<Value, String> {
        let path = format!(
            "/api/v1/projects/{}/questions/{}/answer",
            url_encode(name),
            url_encode(qid)
        );
        let mut map = Map::new();
        map.insert("answer".into(), json!(answer_text));
        if let Some(uid) = expected_instance {
            map.insert("expected_instance".into(), json!(uid));
        }
        if let Some((op, branch)) = grant_git_once {
            map.insert(
                "grant_git_once".into(),
                json!({ "operation": op, "branch": branch }),
            );
        }
        if let Some((op, branch)) = grant_git_branch {
            map.insert(
                "grant_git_branch".into(),
                json!({ "operation": op, "branch": branch }),
            );
        }
        self.request_json(Method::POST, &path, Some(Value::Object(map)))
            .await
    }

    pub async fn subscribe_project_events(
        &self,
        project_name: &str,
    ) -> Result<ProjectEventStream, String> {
        let path = format!("/api/v1/projects/{}/events", url_encode(project_name));
        self.event_stream(path).await
    }

    async fn event_stream(&self, path: String) -> Result<ProjectEventStream, String> {
        match &self.transport {
            Transport::Http {
                base_url,
                token,
                stream_client,
                ..
            } => {
                let url = format!("{base_url}{path}");
                let mut builder = stream_client
                    .get(&url)
                    .header("accept", "text/event-stream");
                if let Some(tok) = token {
                    builder = builder.bearer_auth(tok);
                }
                let resp = builder
                    .send()
                    .await
                    .map_err(|e| format!("SSE connect failed: {e}"))?;
                let status = resp.status();
                if !status.is_success() {
                    let raw = resp
                        .bytes()
                        .await
                        .map_err(|e| format!("Failed to read HTTP response: {e}"))?;
                    return Err(format_http_error(status.as_u16(), &raw));
                }
                Ok(ProjectEventStream::from_http(resp))
            }
            Transport::Unix { socket_path } => {
                let stream = UnixStream::connect(socket_path)
                    .await
                    .map_err(|e| format!("failed to connect to {}: {e}", socket_path.display()))?;
                let io = TokioIo::new(stream);
                let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
                    .await
                    .map_err(|e| format!("UDS SSE handshake failed: {e}"))?;
                let conn_task = tokio::spawn(async move {
                    let _ = conn.await;
                });
                let req = Request::builder()
                    .method(Method::GET)
                    .uri(&path)
                    .header("host", "localhost")
                    .header("accept", "text/event-stream")
                    .body(Full::new(Bytes::new()))
                    .map_err(|e| format!("failed to build SSE request: {e}"))?;
                let resp = sender
                    .send_request(req)
                    .await
                    .map_err(|e| format!("UDS SSE request failed: {e}"))?;
                let status = resp.status();
                if !status.is_success() {
                    let raw = resp
                        .into_body()
                        .collect()
                        .await
                        .map_err(|e| format!("failed to read UDS response: {e}"))?
                        .to_bytes();
                    return Err(format_http_error(status.as_u16(), &raw));
                }
                Ok(ProjectEventStream::from_unix(resp.into_body(), conn_task))
            }
            Transport::Standalone { .. } => {
                Err("HTTP 503: control plane is unavailable in standalone mode".into())
            }
        }
    }

    pub async fn list_orchestrator_agents(&self) -> Result<Vec<AgentRecord>, String> {
        let val = self
            .request_json(Method::GET, "/api/v1/orchestrator/agents", None)
            .await?;
        parse_value(val["agents"].clone())
    }

    pub async fn spawn_orchestrator_agent(
        &self,
        id: &str,
        name: &str,
    ) -> Result<SpawnAgentResult, String> {
        let val = self
            .request_json(
                Method::POST,
                "/api/v1/orchestrator/agents/spawn",
                Some(json!({ "id": id, "name": name })),
            )
            .await?;
        parse_value(val)
    }

    pub async fn hire_orchestrator_agent(
        &self,
        req: &HireAgentRequest,
    ) -> Result<HireAgentResult, String> {
        let path = format!(
            "/api/v1/orchestrator/agents/{}/hire",
            url_encode(&req.agent_id)
        );
        let body = json!({
            "project_name": req.project_name,
            "harness": req.harness.as_str(),
            "is_leader": req.is_leader,
            "role": req.role,
            "model": req.model,
            "sub_model": req.sub_model,
        });
        let val = self.request_json(Method::POST, &path, Some(body)).await?;
        parse_value(val)
    }

    pub async fn switch_orchestrator_agent(
        &self,
        id: &str,
        harness: Option<HarnessKind>,
        model: Option<Option<String>>,
        sub_model: Option<Option<String>>,
    ) -> Result<AgentRecord, String> {
        let path = format!("/api/v1/orchestrator/agents/{}/switch", url_encode(id));
        let mut map = Map::new();
        if let Some(h) = harness {
            map.insert("harness".into(), json!(h.as_str()));
        }
        if let Some(m) = model {
            map.insert(
                "model".into(),
                match m {
                    Some(v) => json!(v),
                    None => Value::Null,
                },
            );
        }
        if let Some(sm) = sub_model {
            map.insert(
                "sub_model".into(),
                match sm {
                    Some(v) => json!(v),
                    None => Value::Null,
                },
            );
        }
        let val = self
            .request_json(Method::POST, &path, Some(Value::Object(map)))
            .await?;
        parse_value(val["agent"].clone())
    }

    pub async fn fire_orchestrator_agent(
        &self,
        id: &str,
        force: bool,
    ) -> Result<FireAgentResult, String> {
        let path = format!(
            "/api/v1/orchestrator/agents/{}/fire?force={force}",
            url_encode(id)
        );
        let val = self
            .request_json(Method::POST, &path, Some(json!({ "force": force })))
            .await?;
        parse_value(val)
    }

    pub async fn kill_orchestrator_agent(
        &self,
        id: &str,
        confirm_id: &str,
    ) -> Result<Value, String> {
        let path = format!("/api/v1/orchestrator/agents/{}/kill", url_encode(id));
        self.request_json(
            Method::POST,
            &path,
            Some(json!({ "confirm_id": confirm_id })),
        )
        .await
    }

    pub async fn restart_orchestrator_agent(&self, id: &str) -> Result<AgentRecord, String> {
        let path = format!("/api/v1/orchestrator/agents/{}/restart", url_encode(id));
        let val = self.request_json(Method::POST, &path, None).await?;
        parse_value(val["agent"].clone())
    }

    pub async fn get_orchestrator_agent_status(
        &self,
        id: &str,
    ) -> Result<AgentStatusDetail, String> {
        let path = format!("/api/v1/orchestrator/agents/{}/status", url_encode(id));
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val)
    }

    pub async fn get_orchestrator_agent_logs(
        &self,
        id: &str,
        tail: usize,
    ) -> Result<Vec<String>, String> {
        let path = format!(
            "/api/v1/orchestrator/agents/{}/logs?tail={tail}",
            url_encode(id)
        );
        let val = self.request_json(Method::GET, &path, None).await?;
        parse_value(val["lines"].clone())
    }

    pub async fn verify_session_nonce(
        &self,
        nonce: &str,
        agent_id: &str,
        project_name: Option<&str>,
        role: Option<&str>,
    ) -> Result<Value, String> {
        let mut map = Map::new();
        map.insert("nonce".into(), json!(nonce));
        map.insert("agent_id".into(), json!(agent_id));
        if let Some(p) = project_name {
            map.insert("project_name".into(), json!(p));
        }
        if let Some(r) = role {
            map.insert("role".into(), json!(r));
        }
        self.request_json(
            Method::POST,
            "/api/v1/orchestrator/sessions/verify",
            Some(Value::Object(map)),
        )
        .await
    }

    pub async fn get_agent_gateway(&self, id: &str) -> Result<Value, String> {
        let path = format!("/api/v1/agents/{}/gateway", url_encode(id));
        self.request_json(Method::GET, &path, None).await
    }
}

enum SseStreamTransport {
    Http(reqwest::Response),
    Unix {
        body: hyper::body::Incoming,
        conn_task: tokio::task::JoinHandle<()>,
    },
}

pub struct ProjectEventStream {
    transport: SseStreamTransport,
    buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
    eof: bool,
}

impl Drop for ProjectEventStream {
    fn drop(&mut self) {
        if let SseStreamTransport::Unix { conn_task, .. } = &self.transport {
            conn_task.abort();
        }
    }
}

impl ProjectEventStream {
    fn from_http(resp: reqwest::Response) -> Self {
        Self {
            transport: SseStreamTransport::Http(resp),
            buf: Vec::new(),
            event_name: None,
            data_lines: Vec::new(),
            eof: false,
        }
    }

    fn from_unix(body: hyper::body::Incoming, conn_task: tokio::task::JoinHandle<()>) -> Self {
        Self {
            transport: SseStreamTransport::Unix { body, conn_task },
            buf: Vec::new(),
            event_name: None,
            data_lines: Vec::new(),
            eof: false,
        }
    }

    fn pop_line(&mut self) -> Option<String> {
        let pos = self.buf.iter().position(|&b| b == b'\n')?;
        let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
        if line.ends_with(b"\n") {
            line.pop();
        }
        if line.ends_with(b"\r") {
            line.pop();
        }
        Some(String::from_utf8_lossy(&line).into_owned())
    }

    fn flush_event(&mut self) -> Result<Option<ProjectEvent>, String> {
        let ev_name = self.event_name.take();
        if self.data_lines.is_empty() {
            return Ok(None);
        }
        let joined = self.data_lines.join("\n");
        self.data_lines.clear();
        if matches!(ev_name.as_deref(), Some("ping" | "lagged")) {
            return Ok(None);
        }
        let ev: ProjectEvent = serde_json::from_str(&joined)
            .map_err(|e| format!("invalid SSE ProjectEvent JSON: {e}"))?;
        Ok(Some(ev))
    }

    pub async fn next_event(&mut self) -> Result<Option<ProjectEvent>, String> {
        loop {
            while let Some(line) = self.pop_line() {
                if line.is_empty() {
                    if let Some(ev) = self.flush_event()? {
                        return Ok(Some(ev));
                    }
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    self.event_name = Some(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                } else if let Some(rest) = line.strip_prefix("data:") {
                    self.data_lines
                        .push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                }
            }

            if self.eof {
                if let Some(ev) = self.flush_event()? {
                    return Ok(Some(ev));
                }
                return Ok(None);
            }

            match &mut self.transport {
                SseStreamTransport::Http(resp) => match resp.chunk().await {
                    Ok(Some(chunk)) => self.buf.extend_from_slice(&chunk),
                    Ok(None) => self.eof = true,
                    Err(e) => return Err(format!("SSE read error: {e}")),
                },
                SseStreamTransport::Unix { body, .. } => loop {
                    match body.frame().await {
                        Some(Ok(frame)) => {
                            if let Ok(data) = frame.into_data() {
                                if !data.is_empty() {
                                    self.buf.extend_from_slice(&data);
                                    break;
                                }
                            }
                        }
                        Some(Err(e)) => return Err(format!("SSE UDS read error: {e}")),
                        None => {
                            self.eof = true;
                            break;
                        }
                    }
                },
            }
        }
    }
}

async fn probe_unix_daemon(sock: &Path) -> Result<AdminClient, String> {
    if !sock.exists() {
        return Err(format!("socket {} does not exist", sock.display()));
    }
    let stream = tokio::time::timeout(Duration::from_secs(1), UnixStream::connect(sock))
        .await
        .map_err(|_| format!("timed out connecting to {}", sock.display()))?
        .map_err(|e| format!("failed to connect to {}: {e}", sock.display()))?;
    drop(stream);

    let client = AdminClient::connect_unix(sock.to_path_buf());
    let health = tokio::time::timeout(Duration::from_secs(2), client.health())
        .await
        .map_err(|_| format!("timed out querying health at {}", sock.display()))??;
    if !health.ok {
        return Err("daemon health returned ok=false".into());
    }
    if !health.control_plane {
        return Err(format!(
            "socket {} is running without control plane",
            sock.display()
        ));
    }
    Ok(client)
}

async fn acquire_launch_lock(path: &Path) -> Result<File, String> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(file);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK)
            && err.kind() != std::io::ErrorKind::WouldBlock
        {
            return Err(format!("failed to lock {}: {err}", path.display()));
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {}", path.display()));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn resolve_agent_channel_binary() -> PathBuf {
    if let Some(env_bin) = std::env::var_os("AGENT_CHANNEL_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_bin);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("agent-channel");
            if sibling.is_file() {
                return sibling;
            }
            if dir.file_name().is_some_and(|n| n == "deps") {
                if let Some(parent) = dir.parent() {
                    let parent_bin = parent.join("agent-channel");
                    if parent_bin.is_file() {
                        return parent_bin;
                    }
                }
            }
        }
    }
    PathBuf::from("agent-channel")
}

fn read_log_tail(path: &Path, max_bytes: usize) -> String {
    let Ok(mut file) = File::open(path) else {
        return "<no daemon log>".into();
    };
    let mut raw = Vec::new();
    if file.read_to_end(&mut raw).is_err() {
        return "<unreadable daemon log>".into();
    }
    let slice = if raw.len() > max_bytes {
        &raw[raw.len() - max_bytes..]
    } else {
        &raw[..]
    };
    String::from_utf8_lossy(slice).trim().to_owned()
}

fn format_http_error(status: u16, raw: &[u8]) -> String {
    let parsed: Value = serde_json::from_slice(raw).unwrap_or_else(|_| {
        json!({
            "ok": false,
            "error": "invalid_json",
            "message": String::from_utf8_lossy(raw).to_string()
        })
    });
    let msg = parsed["message"]
        .as_str()
        .or_else(|| parsed["error"].as_str())
        .unwrap_or("request failed");
    format!("HTTP {status}: {msg}")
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

#[cfg(test)]
mod probe_tests {
    use super::*;

    #[test]
    fn only_model_requests_suspend_the_console_timer() {
        let service_request = |path: &str, req: &Value| activity::read_for(path, req).is_some();
        let path = "/api/v1/secretary";
        for step in [
            "interrupt",
            "recover_interpretation",
            "interpret",
            "receipt",
            "current",
            "edit",
        ] {
            assert!(!service_request(
                path,
                &json!({"action":"draft","step":step})
            ));
        }
        for operation in [
            json!({"action":"delegate","operation":{"kind":"create"}}),
            json!({"action":"delegate","use_host":true,"operation":{"kind":"move"}}),
            json!({"action":"resume","request_id":"old","operation_id":"one"}),
        ] {
            assert_eq!(
                activity::read_for(path, &operation),
                Some(json!({"action":"status"}))
            );
        }
        assert!(!service_request(
            path,
            &json!({"action":"delegate","operation":{"kind":"query"}})
        ));
        for (kind, expected) in [("team", false), ("advice", true)] {
            assert_eq!(
                service_request(
                    path,
                    &json!({"action":"staffing","step":"apply","plan":{"kind":kind}})
                ),
                expected
            );
        }
        assert!(!service_request(
            "/api/v1/conversation",
            &json!({"action":"chat"})
        ));
        assert!(!service_request(
            "/api/v1/director",
            &json!({"action":"inbox"})
        ));
    }

    #[tokio::test]
    async fn legacy_capability_is_independent_of_input_and_never_added_to_structured_calls() {
        use axum::{routing::post, Json};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("call.sock");
        let socket = tokio::net::UnixListener::bind(&path).unwrap();
        let router = Router::new().route(
            "/api/v1/secretary",
            post(|Json(req): Json<Value>| async move { Json(req) }),
        );
        let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        let client = AdminClient::connect_unix(path);
        for body in ["x", "x。y", "x\ny"] {
            let reply = client
                .secretary(json!({"action":"send","request_id":"k","text":body}))
                .await
                .unwrap();
            assert_eq!(reply["text"], body);
            assert_eq!(reply["requires"], "secretary.followups.v1");
        }
        for req in [
            json!({"action":"send","request_id":"k","requires":"other"}),
            json!({"action":"status"}),
            json!({"action":"work.submit","request_id":"k"}),
            json!({"action":"delegate","request_id":"k","project":"app","expected_policy_version":1,"operation":{"kind":"query"}}),
            json!({"action":"resume","request_id":"k","operation_id":"o"}),
        ] {
            assert_eq!(client.secretary(req.clone()).await.unwrap(), req);
        }
        server.abort();
    }

    #[tokio::test]
    async fn half_open_chat_returns_only_the_original_completed_receipt() {
        use axum::{routing::post, Json};
        use tokio::time::{advance, pause, resume, timeout};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let router = Router::new().route(
            "/api/v1/conversation",
            post(move |Json(req): Json<Value>| {
                tx.send(req.clone()).unwrap();
                async move {
                    match req["action"].as_str() {
                        // The provider finished but the original HTTP response was lost.
                        Some("chat") => std::future::pending().await,
                        Some("receipt") => Json(json!({"ok":true,"status":"done","project":"demo",
                        "instance":"original","request_id":"once","summary":"verified"})),
                        _ => Json(json!({"ok":true})),
                    }
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = AdminClient::connect_http(url, Some("loopback-device".into())).unwrap();
        let turn = tokio::spawn(async move {
            client
                .conversation(
                    json!({"action":"chat","project":"demo","expected_instance":"original",
                "request_id":"once","text":"hello","use_host":true}),
                )
                .await
        });
        let bound = Duration::from_secs(2);
        assert_eq!(
            timeout(bound, seen.recv()).await.unwrap().unwrap()["action"],
            "chat"
        );
        pause();
        advance(crate::secretary::PROBE_AFTER).await;
        resume();
        let result = timeout(bound, turn)
            .await
            .expect("completed receipt must release the original waiter")
            .unwrap()
            .unwrap();
        assert_eq!(result["summary"], "verified");
        assert_eq!(
            seen.try_recv().unwrap(),
            json!({"action":"receipt","request_id":"once",
            "project":"demo","expected_instance":"original"})
        );
        assert!(seen.try_recv().is_err());
        server.abort();
    }

    #[test]
    fn probes_reject_foreign_or_uncertain_receipts() {
        let mut request = json!({"project":"demo","expected_instance":"original","request_id":"one",
            "action":"chat","use_host":true,"text":"question"});
        let read = activity::read_for("/api/v1/conversation", &request).unwrap();
        let reply =
            json!({"instance":"original","request_id":"one","project":"demo","status":"done"});
        for field in ["request_id", "instance", "project", "status"] {
            let mut changed = reply.clone();
            changed[field] = json!("different");
            assert!(completed(&request, &read, changed).is_none());
        }
        request["action"] = json!("staffing");
        request["step"] = json!("apply");
        request["plan"] = json!({"kind":"advice"});
        let check = activity::read_for("/api/v1/secretary", &request).unwrap();
        assert_eq!(
            check,
            json!({"action":"staffing","step":"receipt","project":"demo",
            "expected_instance":"original","request_id":"one"})
        );
        let mut pending = reply.clone();
        pending["kind"] = json!("advice");
        pending["status"] = json!("unknown");
        assert!(completed(&request, &check, pending.clone()).is_none());
        pending["status"] = json!("done");
        assert_eq!(completed(&request, &check, pending.clone()), Some(pending));
        let draft = json!({"action":"draft","step":"interpret","request_id":"one",
            "project":"demo","expected_instance":"original"});
        assert!(activity::read_for("/api/v1/secretary", &draft).is_none());
        // No old proposal can satisfy the probe of a live adviser call.
        let old = json!({"status":"review","origin":"interpreted","draft_id":"verified",
            "instance":"original","project":"demo","request_id":"one"});
        assert!(completed(&request, &check, old).is_none());
        let ask = json!({"action":"ask","request_id":"one","project":"demo",
            "expected_instance":"original","text":"question"});
        let check = activity::read_for("/api/v1/director", &ask).unwrap();
        let mut inbox = json!({"board":{"instance":"original"},"entries":[{
            "input":ask,"seq":9,"status":"report","reply":{"summary":"ready"}}]});
        assert_eq!(
            check["receipt_for"],
            json!({"action":"ask","request_id":"one"})
        );
        assert_eq!(completed(&ask, &check, inbox.clone()).unwrap()["seq"], 9);
        let mut tampered = ask.clone();
        tampered["text"] = json!("opaque-payload");
        assert!(completed(&tampered, &check, inbox.clone()).is_none());
        inbox["entries"][0]["input"]["request_id"] = json!("another");
        assert!(completed(&ask, &check, inbox).is_none());
    }

    #[test]
    fn probes_recover_only_matching_terminal_manager_decisions() {
        let ask =
            json!({"action":"advise","project":"demo","request_id":"one","expected_instance":"i"});
        let check = activity::read_for("/api/v1/director", &ask).unwrap();
        for decision in [
            json!({"seq":42,"status":"delegated","version":12,"applied":{"id":"o"}}),
            json!({"seq":42,"status":"stale","observed_version":10,"current_version":12,"reply":{},
                    "refresh":{"seq":42,"action":"refresh","project":"demo","expected_instance":"i"}}),
        ] {
            let mut inbox = json!({"board":{"instance":"i"},"entries":[{"seq":42,"input":ask,"reply":{},
                "status":decision["status"],"decision":decision}]});
            let mut expected = decision.clone();
            expected["ok"] = json!(true);
            assert_eq!(completed(&ask, &check, inbox.clone()), Some(expected));
            inbox["entries"][0]["decision"]["seq"] = json!(43);
            assert!(completed(&ask, &check, inbox.clone()).is_none());
            inbox["entries"][0]["decision"] = Value::Null;
            assert!(completed(&ask, &check, inbox).is_none());
        }
    }

    #[tokio::test]
    async fn paired_http_checks_the_same_project_without_resending_the_turn() {
        use axum::{routing::post, Json};
        use tokio::sync::{mpsc, Notify};
        use tokio::time::{advance, pause, resume, timeout};
        for (path, action, read, server_mode) in [
            ("/api/v1/conversation", "chat", "receipt", "current"),
            ("/api/v1/director", "ask", "inbox", "current"),
            ("/api/v1/conversation", "follow_up", "receipt", "legacy"),
            ("/api/v1/conversation", "follow_up", "receipt", "failed"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let release = Arc::new(Notify::new());
            let gate = release.clone();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let router = Router::new().route(
                path,
                post(move |headers: http::HeaderMap, Json(req): Json<Value>| {
                    assert_eq!(headers["authorization"], "Bearer loopback-device");
                    let gate = gate.clone();
                    tx.send(req.clone()).unwrap();
                    async move {
                        if req["action"] == action {
                            gate.notified().await;
                        }
                        Json(json!({"ok":server_mode!="failed","status":"generating"}))
                    }
                }),
            );
            let router = if server_mode == "current" {
                router.layer(axum::middleware::from_fn_with_state(
                    activity::Calls::default(),
                    activity::track,
                ))
            } else {
                router
            };
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let (active, waiting) = watch::channel(false);
            let client = AdminClient::connect_http(url, Some("loopback-device".into()))
                .unwrap()
                .watch_service_wait(active);
            let mut req = json!({"project":"demo","expected_instance":"original",
                    "action":action,"request_id":"once","text":"hello"});
            if action != "ask" {
                req["use_host"] = json!(true);
            }
            let task =
                tokio::spawn(
                    async move { client.request_json(Method::POST, path, Some(req)).await },
                );
            let limit = Duration::from_secs(3);
            assert_eq!(
                timeout(limit, rx.recv()).await.unwrap().unwrap()["request_id"],
                "once"
            );
            assert!(*waiting.borrow());
            pause();
            advance(crate::secretary::PROBE_AFTER).await;
            resume();
            let mut probe = json!({"project":"demo","expected_instance":"original","action":read});
            if read == "receipt" {
                probe["request_id"] = json!("once");
            } else {
                probe["receipt_for"] = json!({"action":action,"request_id":"once"});
            }
            assert_eq!(timeout(limit, rx.recv()).await.unwrap().unwrap(), probe);
            if server_mode == "current" {
                pause();
                advance(Duration::from_secs(40)).await;
                resume();
                release.notify_one();
                assert_eq!(
                    timeout(limit, task).await.unwrap().unwrap().unwrap()["ok"],
                    true
                );
            } else {
                assert_eq!(timeout(limit, rx.recv()).await.unwrap().unwrap(), probe);
                assert_eq!(
                    timeout(limit, task).await.unwrap().unwrap().unwrap_err(),
                    "service_unreachable_check_receipt"
                );
                release.notify_one();
            }
            assert!(!*waiting.borrow());
            assert!(rx.try_recv().is_err());
            server.abort();
        }
    }

    #[test]
    fn probe_deadline_tracks_capability_across_reloads_and_clones() {
        let client = AdminClient::connect_unix("unused".into());
        let worker = client.clone();
        let test = "/api/v1/config/test";
        let list = "/api/v1/config/models";
        assert_eq!(worker.probe_budget(test), Duration::from_secs(635));
        let mut cfg = json!({"config":crate::memory::config::MemoryConfig::default().masked(None)});
        client.read_masked_config(cfg.clone()).unwrap();
        assert_eq!(worker.probe_budget(test), Duration::from_secs(35));
        cfg["config"]
            .as_object_mut()
            .unwrap()
            .remove("capabilities");
        client.read_masked_config(cfg).unwrap();
        assert_eq!(worker.probe_budget(test), Duration::from_secs(635));
        assert_eq!(worker.probe_budget(list), Duration::from_secs(35));
    }
}
