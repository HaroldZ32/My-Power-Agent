mod activity;
mod outcomes;
mod permissions;

use crate::memory::config::ensure_private_dir;
use crate::orchestrator::host::{
    apply_subagent_env_isolation_with_cwd, now_ms, resolve_agent_channel_binary, HarnessHost,
    HostCapabilities, HostConfig, HostError, HostEvent, HostExecutionMode, HostFuture, HostRole,
    HostStartInfo, SessionSpec, SessionStartInfo, SUBAGENT_STRIPPED_ENV_VARS,
};
use crate::orchestrator::{HarnessKind, SubagentRole};
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use permissions::Permissions;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex as AsyncMutex};

const ACP_INIT_TIMEOUT: Duration = Duration::from_secs(15);
const ACP_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const DSH_CAPTURE_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DshSessionMeta {
    session_id: String,
    role: HostRole,
    subagent_role: Option<SubagentRole>,
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    system_prompt: String,
    working_dir: PathBuf,
    external_session_id: Option<String>,
}

#[derive(Debug, Clone)]
struct DshSessionState {
    meta: DshSessionMeta,
    turn_buffer: String,
    permissions: Permissions,
    outcomes: outcomes::Calls,
    turn_active: bool,
    cancelled_by_host: bool,
    prompt_task: Option<Arc<tokio::task::AbortHandle>>,
    headless_capture_done: Option<tokio::sync::watch::Receiver<bool>>,
    headless_capture_task: Option<Arc<tokio::task::AbortHandle>>,
}

type PendingMap = AsyncMutex<HashMap<String, oneshot::Sender<Result<Value, HostError>>>>;

struct HeadlessSessionArgs<'a> {
    cfg: &'a HostConfig,
    dsh_home: &'a Path,
    meta_dir: &'a Path,
    role_map_path: &'a Path,
    session_id: &'a str,
    subagent_role: Option<SubagentRole>,
    prompt: &'a str,
    resume_target: Option<&'a str>,
}

struct AcpHostHandle {
    pgid: i32,
    stdin_tx: mpsc::Sender<String>,
    pending: Arc<PendingMap>,
    writer_task: tokio::task::JoinHandle<()>,
    reader_task: tokio::task::JoinHandle<()>,
    waiter_task: tokio::task::JoinHandle<()>,
}

pub struct DshHost {
    interactions: super::host::native::Interactions,
    activity: Arc<activity::ModelActivity>,
    role: HostRole,
    events: broadcast::Sender<HostEvent>,
    alive: Arc<AtomicBool>,
    intentional_stop: Arc<AtomicBool>,
    pid: Arc<StdRwLock<Option<u32>>>,
    pgid: Arc<StdRwLock<Option<i32>>>,
    mode: StdRwLock<Option<HostExecutionMode>>,
    probe: super::environment::RunProbe,
    config: AsyncMutex<Option<HostConfig>>,
    dsh_home: StdRwLock<Option<PathBuf>>,
    meta_dir: StdRwLock<Option<PathBuf>>,
    role_map_path: StdRwLock<Option<PathBuf>>,
    headless_auth_patch: StdRwLock<Option<PathBuf>>,
    acp: AsyncMutex<Option<AcpHostHandle>>,
    sessions: Arc<AsyncMutex<HashMap<String, DshSessionState>>>,
    ext_to_mpa: Arc<AsyncMutex<HashMap<String, String>>>,
    active_ext_sessions: Arc<AsyncMutex<HashSet<String>>>,
    headless: crate::orchestrator::host::HeadlessFallback,
    req_seq: AtomicU64,
}

impl Drop for DshHost {
    fn drop(&mut self) {
        self.intentional_stop.store(true, Ordering::SeqCst);
        self.alive.store(false, Ordering::SeqCst);
        if let Ok(guard) = self.pgid.read() {
            if let Some(pg) = *guard {
                if pg > 1 {
                    unsafe {
                        libc::kill(-pg, libc::SIGTERM);
                    }
                }
            }
        }
        if let Ok(mut guard) = self.acp.try_lock() {
            if let Some(acp) = guard.take() {
                acp.writer_task.abort();
                acp.reader_task.abort();
                acp.waiter_task.abort();
                if let Ok(mut pending) = acp.pending.try_lock() {
                    for (_, tx) in pending.drain() {
                        let _ = tx.send(Err(HostError::HostStopped("dsh host dropped".into())));
                    }
                }
            }
        }
        if let Ok(mut guard) = self.sessions.try_lock() {
            for (_, st) in guard.drain() {
                if let Some(h) = st.prompt_task {
                    h.abort();
                }
                if let Some(h) = st.headless_capture_task {
                    h.abort();
                }
            }
        }
    }
}

pub fn normalize_reasoning_effort(raw: &str) -> Result<Option<&'static str>, HostError> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return Ok(None);
    }
    match norm.as_str() {
        "off" => Ok(Some("off")),
        "low" => Ok(Some("low")),
        "high" => Ok(Some("high")),
        "max" => Ok(Some("max")),
        other => Err(HostError::InvalidConfig(format!(
            "invalid DSH reasoning_effort '{other}'; expected one of: off, low, high, max"
        ))),
    }
}

impl DshHost {
    pub fn new(role: HostRole) -> Self {
        let (events, _) = broadcast::channel(512);
        Self {
            role,
            events: events.clone(),
            interactions: Default::default(),
            activity: Default::default(),
            alive: AtomicBool::new(false).into(),
            intentional_stop: Arc::new(AtomicBool::new(false)),
            pid: Arc::new(StdRwLock::new(None)),
            pgid: Arc::new(StdRwLock::new(None)),
            mode: StdRwLock::new(None),
            probe: super::environment::RunProbe::default(),
            config: AsyncMutex::new(None),
            dsh_home: StdRwLock::new(None),
            meta_dir: StdRwLock::new(None),
            role_map_path: StdRwLock::new(None),
            headless_auth_patch: StdRwLock::new(None),
            acp: AsyncMutex::new(None),
            sessions: Arc::new(AsyncMutex::new(HashMap::new())),
            ext_to_mpa: Arc::new(AsyncMutex::new(HashMap::new())),
            active_ext_sessions: Arc::new(AsyncMutex::new(HashSet::new())),
            headless: crate::orchestrator::host::HeadlessFallback::new(events),
            req_seq: AtomicU64::new(1),
        }
    }

    pub fn role(&self) -> HostRole {
        self.role
    }

    pub fn isolated_dsh_home(&self) -> Option<PathBuf> {
        self.dsh_home.read().ok().and_then(|g| g.clone())
    }

    pub fn role_map_path(&self) -> Option<PathBuf> {
        self.role_map_path.read().ok().and_then(|g| g.clone())
    }

    fn next_req_id(&self) -> u64 {
        self.req_seq.fetch_add(1, Ordering::Relaxed)
    }

    fn is_force_headless() -> bool {
        std::env::var("MPA_FORCE_HEADLESS").is_ok_and(|v| {
            let norm = v.trim().to_ascii_lowercase();
            norm == "1" || norm == "true" || norm == "yes"
        })
    }

    fn is_executable(path: &Path) -> bool {
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            if (meta.permissions().mode() & 0o111) == 0 {
                return false;
            }
            let Ok(cstr) = CString::new(path.as_os_str().as_bytes()) else {
                return false;
            };
            unsafe { libc::access(cstr.as_ptr(), libc::X_OK) == 0 }
        }
        #[cfg(not(unix))]
        {
            true
        }
    }

    fn find_in_path(name: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(name);
            if Self::is_executable(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    pub(super) fn resolve_dsh_binary() -> Option<PathBuf> {
        crate::orchestrator::ensure_harness_binary_available(HarnessKind::Dsh).ok()
    }

    // An ACP agent may publish a version independent of the installed CLI.
    // Accept metadata only for the actual package entry point being launched.
    fn package_version(binary: &Path) -> Option<String> {
        use std::io::Read;
        let entry = binary.canonicalize().ok()?;
        if !entry.ends_with("lib/bin.js") {
            return None;
        }
        let path = entry.parent()?.parent()?.join("package.json");
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > 65536 {
            return None;
        }
        let pkg: Value = serde_json::from_reader(file.take(65537)).ok()?;
        if pkg["name"] != "@deepseek-ai/dsh"
            || !matches!(
                pkg["bin"]["dsh"].as_str(),
                Some("lib/bin.js" | "./lib/bin.js")
            )
        {
            return None;
        }
        Some(pkg["version"].as_str()?.to_owned())
    }

    fn resolve_plugin_file(env_key: &str, rel_path: &str) -> Option<PathBuf> {
        if let Some(p) = std::env::var_os(env_key).filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
        let manifest_candidate = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel_path);
        if manifest_candidate.is_file() {
            return Some(manifest_candidate);
        }
        if let Ok(cwd) = std::env::current_dir() {
            let cwd_candidate = cwd.join(rel_path);
            if cwd_candidate.is_file() {
                return Some(cwd_candidate);
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                for ancestor in parent.ancestors().take(4) {
                    let candidate = ancestor.join(rel_path);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let data_candidate = PathBuf::from(home)
                .join(".local/share/my-power-agent")
                .join(rel_path);
            if data_candidate.is_file() {
                return Some(data_candidate);
            }
        }
        None
    }

    fn permission_mode(cfg: &HostConfig) -> &'static str {
        match cfg.role {
            HostRole::Captain if cfg.native_member() && !cfg.source_read_only() => {
                "workspace-write"
            }
            HostRole::Captain => "read-only",
            HostRole::Subagent if cfg.excerpt_only() => "read-only",
            HostRole::Subagent => "danger-full-access",
        }
    }

    fn resolve_role_patch(&self, cfg: &HostConfig) -> Option<PathBuf> {
        match self.role {
            HostRole::Captain if cfg.native_member() => {
                Self::resolve_plugin_file("MPA_DSH_MEMBER_PATCH", "plugins/dsh/member.patch.yml")
            }
            HostRole::Captain => {
                Self::resolve_plugin_file("MPA_DSH_CAPTAIN_PATCH", "plugins/dsh/captain.patch.yml")
            }
            HostRole::Subagent => Self::resolve_plugin_file(
                "MPA_DSH_SUBAGENT_PATCH",
                "plugins/dsh/subagent.patch.yml",
            ),
        }
    }

    fn resolve_abs_mcp_bin(cfg: &HostConfig) -> Result<PathBuf, HostError> {
        let candidate = if cfg.mcp_bin.is_absolute()
            || cfg.mcp_bin.file_stem().and_then(|s| s.to_str()) == Some("agent-channel")
                && cfg.mcp_bin.is_file()
        {
            cfg.mcp_bin.clone()
        } else {
            resolve_agent_channel_binary()
        };

        let resolved = if candidate.is_absolute() {
            candidate
        } else if let Some(found) = Self::find_in_path(&candidate.to_string_lossy()) {
            found
        } else if let Some(found) = [
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/agent-channel"),
        ]
        .into_iter()
        .find(|p| p.is_file())
        {
            found
        } else {
            return Err(HostError::InvalidConfig(format!(
                "dsh host requires an absolute agent-channel binary path (could not resolve '{}')",
                cfg.mcp_bin.display()
            )));
        };

        Ok(fs::canonicalize(&resolved).unwrap_or(resolved))
    }

    pub(super) fn source_dsh_home() -> Option<PathBuf> {
        if let Some(custom) = std::env::var_os("MPA_DSH_SOURCE_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(custom));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".dsh"))
    }

    fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), HostError> {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| HostError::SpawnFailed(format!("open {}: {e}", path.display())))?;
        f.write_all(bytes)
            .map_err(|e| HostError::SpawnFailed(format!("write {}: {e}", path.display())))?;
        #[cfg(unix)]
        {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .map_err(|e| HostError::SpawnFailed(format!("chmod {}: {e}", path.display())))?;
        }
        Ok(())
    }

    fn write_private_atomic(path: &Path, bytes: &[u8], seq: u64) -> Result<(), HostError> {
        let parent = path
            .parent()
            .ok_or_else(|| HostError::SpawnFailed(format!("no parent for {}", path.display())))?;
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.json");
        let tmp = parent.join(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
        Self::write_private_file(&tmp, bytes)?;
        fs::rename(&tmp, path)
            .map_err(|e| HostError::SpawnFailed(format!("rename {}: {e}", path.display())))?;
        Ok(())
    }

    fn prepare_isolated_dsh_home(
        config: &HostConfig,
    ) -> Result<(PathBuf, PathBuf, PathBuf, Option<PathBuf>), HostError> {
        let base = config
            .runtime_root()
            .join("runtime")
            .join("dsh")
            .join(&config.project)
            .join(&config.agent_id)
            .join(config.role.as_str());
        let dsh_home = base.join("home");
        let meta_dir = base.join("session-meta");
        let role_map_path = base.join("session-roles.json");

        ensure_private_dir(&base).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&dsh_home).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&meta_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;

        // Never allow daily cordis.patch.yml to linger in isolated runtime DSH_HOME.
        let stale_patch = dsh_home.join("cordis.patch.yml");
        if stale_patch.exists() {
            let _ = fs::remove_file(&stale_patch);
        }

        let target_creds = dsh_home.join(".credentials.yaml");
        let mut has_creds = false;
        if let Some(source) = config.material()? {
            source.install(".credentials.yaml", &dsh_home)?;
            has_creds = true;
        } else if let Some(src_home) = Self::source_dsh_home().filter(|p| p.is_dir()) {
            let src_creds = src_home.join(".credentials.yaml");
            if src_creds.is_file() {
                if let Ok(bytes) = fs::read(&src_creds) {
                    Self::write_private_file(&target_creds, &bytes)?;
                    has_creds = true;
                } else if target_creds.exists() {
                    let _ = fs::remove_file(&target_creds);
                }
            } else if target_creds.exists() {
                let _ = fs::remove_file(&target_creds);
            }
        } else if target_creds.is_file() {
            has_creds = true;
        }

        let patch_path = base.join("headless-auth.patch.yml");
        let auth_patch = if has_creds {
            let content = concat!(
                "- id: credentials\n  disabled: false\n",
                "- id: authorization\n  disabled: false\n",
                "- id: deepseek-account\n  disabled: false\n",
            );
            Self::write_private_file(&patch_path, content.as_bytes())?;
            Some(patch_path)
        } else {
            if patch_path.exists() {
                let _ = fs::remove_file(&patch_path);
            }
            None
        };

        if config.role == HostRole::Subagent {
            Self::write_private_file(&role_map_path, b"{}\n")?;
        }

        Ok((dsh_home, meta_dir, role_map_path, auth_patch))
    }

    fn session_meta_file(meta_dir: &Path, session_id: &str) -> PathBuf {
        let safe: String = session_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        meta_dir.join(format!("{safe}.json"))
    }

    fn persist_session_meta(meta_dir: &Path, meta: &DshSessionMeta) {
        if let Ok(bytes) = serde_json::to_vec_pretty(meta) {
            let _ = Self::write_private_file(
                &Self::session_meta_file(meta_dir, &meta.session_id),
                &bytes,
            );
        }
    }

    fn load_session_meta(meta_dir: &Path, session_id: &str) -> Option<DshSessionMeta> {
        let raw = fs::read_to_string(Self::session_meta_file(meta_dir, session_id)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    async fn kill_pgid(pgid: i32) {
        if pgid <= 1 {
            return;
        }
        unsafe {
            if libc::kill(-pgid, 0) != 0 {
                return;
            }
            libc::kill(-pgid, libc::SIGTERM);
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        unsafe {
            if libc::kill(-pgid, 0) == 0 {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }

    fn resolve_model<'a>(
        &self,
        spec_model: Option<&'a str>,
        cfg: &'a HostConfig,
    ) -> Option<&'a str> {
        spec_model
            .filter(|m| !m.trim().is_empty())
            .or(match self.role {
                HostRole::Captain => cfg.model.as_deref(),
                HostRole::Subagent => cfg.sub_model.as_deref().or(cfg.model.as_deref()),
            })
            .filter(|m| !m.trim().is_empty())
    }

    async fn verify_captain_nonce(config: &HostConfig) -> Result<(), HostError> {
        let nonce = config
            .session_nonce
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HostError::SpawnFailed("invalid_session_nonce: missing session_nonce".into())
            })?;

        let body = json!({
            "nonce": nonce,
            "agent_id": config.agent_id,
            "project_name": config.project,
            "role": "captain",
            "harness": "dsh",
        });

        let uds_candidate = config
            .admin_socket
            .as_ref()
            .filter(|p| p.exists())
            .cloned()
            .or_else(|| {
                let default_sock = config.state_dir.join("admin.sock");
                default_sock.exists().then_some(default_sock)
            });

        let (status_code, parsed) = if let Some(sock_path) = uds_candidate {
            let stream =
                tokio::time::timeout(Duration::from_secs(5), UnixStream::connect(&sock_path))
                    .await
                    .map_err(|_| {
                        HostError::SpawnFailed(format!(
                            "invalid_session_nonce: timed out connecting to {}",
                            sock_path.display()
                        ))
                    })?
                    .map_err(|e| {
                        HostError::SpawnFailed(format!(
                            "invalid_session_nonce: failed to connect to {}: {e}",
                            sock_path.display()
                        ))
                    })?;

            let io = TokioIo::new(stream);
            let (mut sender, conn) =
                hyper::client::conn::http1::handshake(io)
                    .await
                    .map_err(|e| {
                        HostError::SpawnFailed(format!(
                            "invalid_session_nonce: UDS handshake failed: {e}"
                        ))
                    })?;
            tokio::spawn(async move {
                let _ = conn.await;
            });

            let req = Request::builder()
                .method(Method::POST)
                .uri("/api/v1/orchestrator/sessions/verify")
                .header("host", "localhost")
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(body.to_string())))
                .map_err(|e| {
                    HostError::SpawnFailed(format!(
                        "invalid_session_nonce: build request failed: {e}"
                    ))
                })?;

            let resp = tokio::time::timeout(Duration::from_secs(10), sender.send_request(req))
                .await
                .map_err(|_| {
                    HostError::SpawnFailed(
                        "invalid_session_nonce: timed out waiting for daemon verify".into(),
                    )
                })?
                .map_err(|e| {
                    HostError::SpawnFailed(format!(
                        "invalid_session_nonce: UDS verify request failed: {e}"
                    ))
                })?;

            let status = resp.status();
            let raw = resp
                .into_body()
                .collect()
                .await
                .map_err(|e| {
                    HostError::SpawnFailed(format!(
                        "invalid_session_nonce: read UDS response failed: {e}"
                    ))
                })?
                .to_bytes();
            let parsed: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| {
                json!({
                    "ok": false,
                    "error": "invalid_json",
                    "message": String::from_utf8_lossy(&raw).to_string()
                })
            });
            (status.as_u16(), parsed)
        } else if let Some(base) = config
            .daemon_api_base
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|e| {
                    HostError::SpawnFailed(format!(
                        "invalid_session_nonce: HTTP client build failed: {e}"
                    ))
                })?;
            let url = format!(
                "{}/api/v1/orchestrator/sessions/verify",
                base.trim_end_matches('/')
            );
            let mut builder = client.post(&url).json(&body);
            if let Some(tok) = config
                .admin_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                builder = builder.bearer_auth(tok);
            }
            let resp = builder.send().await.map_err(|e| {
                HostError::SpawnFailed(format!("invalid_session_nonce: HTTP verify failed: {e}"))
            })?;
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            let parsed: Value = serde_json::from_str(&text)
                .unwrap_or_else(|_| json!({"ok": false, "error": "invalid_json", "message": text}));
            (status, parsed)
        } else {
            let sock_hint = config
                .admin_socket
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| config.state_dir.join("admin.sock").display().to_string());
            return Err(HostError::SpawnFailed(format!(
                "invalid_session_nonce: daemon unreachable (missing {sock_hint} and daemon_api_base)"
            )));
        };

        if !(200..300).contains(&status_code) {
            let detail = parsed["message"]
                .as_str()
                .or_else(|| parsed["error"].as_str())
                .unwrap_or("verification rejected");
            return Err(HostError::SpawnFailed(format!(
                "invalid_session_nonce: HTTP {status_code}: {detail}"
            )));
        }

        if parsed["ok"].as_bool() != Some(true) || parsed["valid"].as_bool() != Some(true) {
            let detail = parsed["message"]
                .as_str()
                .or_else(|| parsed["error"].as_str())
                .unwrap_or("nonce verification returned invalid");
            return Err(HostError::SpawnFailed(format!(
                "invalid_session_nonce: {detail}"
            )));
        }
        if let Some(role) = parsed["role"].as_str() {
            if role != "captain" {
                return Err(HostError::SpawnFailed(format!(
                    "invalid_session_nonce: role mismatch '{role}'"
                )));
            }
        }
        if let Some(aid) = parsed["agent_id"].as_str() {
            if aid != config.agent_id {
                return Err(HostError::SpawnFailed(format!(
                    "invalid_session_nonce: agent_id mismatch '{aid}'"
                )));
            }
        }

        Ok(())
    }

    fn build_acp_mcp_servers(
        &self,
        cfg: &HostConfig,
        abs_mcp_bin: &Path,
        session_id: &str,
    ) -> Value {
        match self.role {
            HostRole::Captain => {
                let env_arr: Vec<Value> = cfg
                    .channel_env
                    .iter()
                    .filter(|(k, _)| k.as_str() != "MPA_SESSION_NONCE")
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!([{
                    "name": "agent_channel",
                    "command": abs_mcp_bin.display().to_string(),
                    "args": ["mcp"],
                    "env": env_arr,
                }])
            }
            HostRole::Subagent if cfg.excerpt_only() => json!([]),
            HostRole::Subagent => {
                let abs_cwd = Self::abs_working_dir(&cfg.working_dir);
                let mut env_arr = vec![
                    json!({ "name": "MPA_EXEC_OWNER_AGENT_ID", "value": cfg.agent_id }),
                    json!({ "name": "MPA_EXEC_PROJECT_NAME", "value": cfg.project }),
                    json!({ "name": "MPA_EXEC_SUBAGENT_ID", "value": session_id }),
                    json!({ "name": "MPA_EXEC_DEFAULT_CWD", "value": abs_cwd.display().to_string() }),
                ];
                if let Some(ref sock) = cfg.exec_socket {
                    env_arr.push(json!({
                        "name": "MPA_EXEC_SOCKET",
                        "value": sock.display().to_string(),
                    }));
                }
                json!([{
                    "name": "agent_channel_exec",
                    "command": abs_mcp_bin.display().to_string(),
                    "args": ["--state-dir", cfg.state_dir.display().to_string(), "exec-mcp"],
                    "env": env_arr,
                }])
            }
        }
    }

    fn abs_working_dir(working_dir: &Path) -> PathBuf {
        if working_dir.is_absolute() {
            fs::canonicalize(working_dir).unwrap_or_else(|_| working_dir.to_path_buf())
        } else if let Ok(cwd) = std::env::current_dir() {
            let joined = cwd.join(working_dir);
            fs::canonicalize(&joined).unwrap_or(joined)
        } else {
            working_dir.to_path_buf()
        }
    }

    fn json_id_key(id: &Value) -> Option<String> {
        if let Some(n) = id.as_u64() {
            Some(format!("u:{n}"))
        } else if let Some(n) = id.as_i64() {
            Some(format!("i:{n}"))
        } else {
            id.as_str().map(|s| format!("s:{s}"))
        }
    }

    async fn send_acp_request(
        &self,
        stdin_tx: &mpsc::Sender<String>,
        pending: &PendingMap,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        let id_num = self.next_req_id();
        let req_val = json!({
            "jsonrpc": "2.0",
            "id": id_num,
            "method": method,
            "params": params,
        });
        let id_key = format!("u:{id_num}");
        let line = serde_json::to_string(&req_val)
            .map_err(|e| HostError::Protocol(format!("serialize ACP request failed: {e}")))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut map = pending.lock().await;
            if !self.alive.load(Ordering::SeqCst) {
                return Err(HostError::HostStopped(format!(
                    "dsh acp host exited before {method}"
                )));
            }
            map.insert(id_key.clone(), tx);
        }

        if stdin_tx.send(line).await.is_err() {
            pending.lock().await.remove(&id_key);
            return Err(HostError::HostStopped(format!(
                "dsh acp stdin closed while sending {method}"
            )));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(HostError::HostStopped(format!(
                "dsh acp closed before replying to {method}"
            ))),
            Err(_) => {
                pending.lock().await.remove(&id_key);
                Err(HostError::Protocol(format!(
                    "timed out waiting for dsh acp response to {method}"
                )))
            }
        }
    }

    async fn send_acp_notification(
        stdin_tx: &mpsc::Sender<String>,
        method: &str,
        params: Value,
    ) -> Result<(), HostError> {
        let notif = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&notif)
            .map_err(|e| HostError::Protocol(format!("serialize ACP notification failed: {e}")))?;
        stdin_tx.send(line).await.map_err(|_| {
            HostError::HostStopped(format!("dsh acp stdin closed while sending {method}"))
        })
    }

    pub(super) fn collect_option_choices(options_val: &Value, out: &mut Vec<(String, String)>) {
        let Some(arr) = options_val.as_array() else {
            return;
        };
        for item in arr {
            if let Some(nested) = item.get("options") {
                Self::collect_option_choices(nested, out);
            } else if let Some(val) = item.get("value").and_then(Value::as_str) {
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(val)
                    .to_owned();
                out.push((val.to_owned(), name));
            }
        }
    }

    fn match_model_option_value(target: &str, choices: &[(String, String)]) -> Option<String> {
        let t = target.trim();
        if t.is_empty() {
            return None;
        }
        // 1. Exact value match (e.g. '["deepseek-official","deepseek-v4-flash"]')
        if let Some((val, _)) = choices.iter().find(|(v, _)| v == t) {
            return Some(val.clone());
        }
        // A display name does not identify a provider. Require a unique
        // match for bare IDs and never treat a label as a qualified ID.
        let mut found = None;
        for (val, name) in choices {
            let matches = match serde_json::from_str::<[String; 2]>(val) {
                Ok([provider, id]) => {
                    t == format!("{provider}/{id}")
                        || t == format!("{provider}:{id}")
                        || (!t.contains(['/', ':']) && t == id)
                }
                Err(_) => !t.contains(['/', ':']) && t == name,
            };
            if matches {
                if found.is_some_and(|v| v != val) {
                    return None;
                }
                found = Some(val);
            }
        }
        found.cloned()
    }

    pub(super) fn display_model(name: &str) -> String {
        serde_json::from_str::<[String; 2]>(name)
            .map(|pair| pair.join("/"))
            .unwrap_or_else(|_| name.to_owned())
    }

    fn format_fallback_model_value(target: &str) -> String {
        let t = target.trim();
        if t.starts_with('[') {
            return t.to_owned();
        }
        if let Some((prov, model)) = t.split_once('/') {
            if !prov.is_empty() && !model.is_empty() {
                return serde_json::to_string(&[prov, model]).unwrap_or_else(|_| t.to_owned());
            }
        }
        if let Some((prov, model)) = t.split_once(':') {
            if !prov.is_empty() && !model.is_empty() {
                return serde_json::to_string(&[prov, model]).unwrap_or_else(|_| t.to_owned());
            }
        }
        t.to_owned()
    }

    fn selected_model(&self, reply: &Value, expected: &str) -> Result<Option<String>, HostError> {
        let mut selected = None;
        for option in reply["configOptions"].as_array().into_iter().flatten() {
            if option["id"] == "model" || option["category"] == "model" {
                if let Some(v) = option.get("currentValue") {
                    if v != expected {
                        self.probe
                            .session(v.as_str().map(Self::display_model).as_deref(), None);
                        return Err(HostError::Unavailable(
                            "DSH did not select the requested model".into(),
                        ));
                    }
                    selected = Some(expected.to_owned());
                }
            }
        }
        Ok(selected)
    }

    async fn apply_session_config_options(
        &self,
        stdin_tx: &mpsc::Sender<String>,
        pending: &PendingMap,
        ext_id: &str,
        config_options: Option<&Value>,
        target_model: Option<&str>,
        explicit: Option<&str>,
    ) -> Result<(), HostError> {
        let opts_arr = config_options.and_then(Value::as_array);
        let model_opt = opts_arr.and_then(|arr| {
            arr.iter().find(|o| {
                o["id"].as_str() == Some("model") || o["category"].as_str() == Some("model")
            })
        });
        let changed;
        let mut active_options = config_options;
        let mut selected = model_opt
            .and_then(|opt| opt["currentValue"].as_str())
            .map(str::to_owned);
        if let Some(model) = target_model.map(str::trim).filter(|s| !s.is_empty()) {
            if model_opt.is_none() && opts_arr.is_some_and(|arr| !arr.is_empty()) {
                return Err(HostError::Unavailable("DSH has no model selector".into()));
            }
            let mut choices = Vec::new();
            if let Some(options) = model_opt.and_then(|opt| opt.get("options")) {
                Self::collect_option_choices(options, &mut choices);
            }
            let target = if choices.is_empty() {
                Self::format_fallback_model_value(model)
            } else {
                Self::match_model_option_value(model, &choices).ok_or_else(|| {
                    HostError::Unavailable("requested model not offered by DSH".into())
                })?
            };
            if selected.as_deref() != Some(target.as_str()) {
                let id = model_opt.and_then(|o| o["id"].as_str()).unwrap_or("model");
                changed = self
                    .send_acp_request(
                        stdin_tx,
                        pending,
                        "session/set_config_option",
                        json!({"sessionId":ext_id,"configId":id,"value":target}),
                        ACP_CONTROL_TIMEOUT,
                    )
                    .await?;
                selected = self.selected_model(&changed, &target)?;
                // A model switch can change both the selector ID and the
                // choices. Never use the previous model's currentValue.
                active_options = changed.get("configOptions");
            }
        }
        self.probe.session(
            selected.as_deref().map(Self::display_model).as_deref(),
            None,
        );

        let requested = if explicit.is_some() {
            explicit
        } else {
            std::env::var("MPA_DSH_REASONING_EFFORT")
                .ok()
                .as_deref()
                .map(normalize_reasoning_effort)
                .transpose()?
                .flatten()
        };
        let selector = Self::effort_option(active_options);
        let current = selector.and_then(|o| o["currentValue"].as_str());
        let Some(level) = requested else {
            return self.probe.checked_effort(HarnessKind::Dsh, None, current);
        };
        debug_assert!(super::discovery::effort::DSH.contains(&level));
        if explicit.is_some() {
            let mut offered = Vec::new();
            if let Some(option) = selector {
                Self::collect_option_choices(&option["options"], &mut offered);
            }
            if selected.is_none() || !offered.iter().any(|(v, _)| v == level) {
                self.probe.reject_effort();
                return Err(HostError::InvalidConfig("host_effort_not_offered".into()));
            }
        }
        if current == Some(level) {
            return self
                .probe
                .checked_effort(HarnessKind::Dsh, requested, current);
        }
        let id = selector
            .and_then(|o| o["id"].as_str())
            .unwrap_or("reasoning_effort");
        self.probe.sent_effort(HarnessKind::Dsh, requested);
        let reply = self
            .send_acp_request(
                stdin_tx,
                pending,
                "session/set_config_option",
                json!({"sessionId":ext_id, "configId":id, "value":level}),
                ACP_CONTROL_TIMEOUT,
            )
            .await
            .map_err(|err| {
                self.probe.reject_effort();
                if explicit.is_some() && matches!(err, HostError::ExecutionFailed(_)) {
                    HostError::ExecutionFailed("host_effort_rejected".into())
                } else {
                    err
                }
            })?;
        if let Some(expected) = selected {
            self.selected_model(&reply, &expected)?;
        }
        let reported = Self::effort_option(reply.get("configOptions"))
            .and_then(|o| o["currentValue"].as_str());
        self.probe
            .checked_effort(HarnessKind::Dsh, requested, reported)
    }

    fn effort_option(options: Option<&Value>) -> Option<&Value> {
        options?
            .as_array()?
            .iter()
            .find(|o| o["id"] == "reasoning_effort" || o["category"] == "thought_level")
    }

    async fn sync_role_map(&self) -> Result<(), HostError> {
        if self.role != HostRole::Subagent {
            return Ok(());
        }
        let Some(role_map_path) = self.role_map_path() else {
            return Ok(());
        };
        let mut map = serde_json::Map::new();
        {
            let guard = self.sessions.lock().await;
            for st in guard.values() {
                if let Some(ref ext_id) = st.meta.external_session_id {
                    let sub_role = st.meta.subagent_role.unwrap_or(SubagentRole::Reader);
                    map.insert(ext_id.clone(), Value::String(sub_role.as_str().to_owned()));
                }
            }
        }
        let bytes = serde_json::to_vec_pretty(&Value::Object(map))
            .map_err(|e| HostError::SpawnFailed(format!("serialize session-roles.json: {e}")))?;
        let seq = self.next_req_id();
        Self::write_private_atomic(&role_map_path, &bytes, seq)
    }

    async fn spawn_acp_prompt(
        &self,
        stdin_tx: mpsc::Sender<String>,
        pending: Arc<PendingMap>,
        session_id: String,
        ext_id: String,
        prompt_text: String,
    ) -> Result<(), HostError> {
        let req_id = self.next_req_id();
        let req_key = format!("u:{req_id}");
        let req_val = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/prompt",
            "params": {
                "sessionId": ext_id,
                "prompt": [{ "type": "text", "text": prompt_text }],
            },
        });
        let line = serde_json::to_string(&req_val)
            .map_err(|e| HostError::Protocol(format!("serialize session/prompt failed: {e}")))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut map = pending.lock().await;
            if !self.alive.load(Ordering::SeqCst) {
                return Err(HostError::HostStopped(
                    "dsh acp host exited before session/prompt".into(),
                ));
            }
            map.insert(req_key.clone(), tx);
        }

        {
            let mut guard = self.sessions.lock().await;
            if let Some(st) = guard.get_mut(&session_id) {
                if let Some(prev) = st.prompt_task.take() {
                    prev.abort();
                }
                st.turn_buffer.clear();
                self.activity.reset(&session_id);
                st.permissions = Permissions::start(req_key.clone());
                st.turn_active = true;
                st.cancelled_by_host = false;
            }
        }

        if stdin_tx.send(line).await.is_err() {
            pending.lock().await.remove(&req_key);
            self.activity.finish(&req_key);
            let mut guard = self.sessions.lock().await;
            if let Some(st) = guard.get_mut(&session_id) {
                st.turn_active = false;
                st.permissions = Permissions::default();
            }
            return Err(HostError::HostStopped(
                "dsh acp stdin closed while sending session/prompt".into(),
            ));
        }

        let sessions_ref = self.sessions.clone();
        let events = self.events.clone();
        let meta_dir = self.meta_dir.read().ok().and_then(|g| g.clone());
        let intentional_stop = self.intentional_stop.clone();

        let task_sid = session_id.clone();
        let native = self.interactions.clone();
        let jh = tokio::spawn(async move {
            // The attempt monitor owns progress and cancellation. Session
            // teardown or EOF resolves any pending transport waiter.
            let outcome = rx.await.unwrap_or_else(|_| {
                Err(HostError::HostStopped(
                    "dsh acp closed during session/prompt".into(),
                ))
            });

            native.close(&task_sid);
            let (output, cancelled_by_host, meta_to_persist) = {
                let mut guard = sessions_ref.lock().await;
                if let Some(st) = guard.get_mut(&task_sid) {
                    st.turn_active = false;
                    st.permissions = Permissions::default();
                    st.prompt_task = None;
                    let was_cancelled = st.cancelled_by_host;
                    st.cancelled_by_host = false;
                    let buf = std::mem::take(&mut st.turn_buffer);
                    if st.meta.external_session_id.as_deref() != Some(ext_id.as_str()) {
                        st.meta.external_session_id = Some(ext_id.clone());
                    }
                    (buf, was_cancelled, Some(st.meta.clone()))
                } else {
                    (String::new(), false, None)
                }
            };

            if intentional_stop.load(Ordering::SeqCst) || cancelled_by_host {
                return;
            }

            match outcome {
                Ok(result) => {
                    let stop_reason = result["stopReason"].as_str().unwrap_or("end_turn");
                    if stop_reason == "cancelled" {
                        let _ = events.send(HostEvent::Failed {
                            session_id: task_sid,
                            error: "dsh session cancelled".into(),
                            recoverable: true,
                        });
                    } else {
                        if let (Some(dir), Some(meta)) =
                            (meta_dir.as_ref(), meta_to_persist.as_ref())
                        {
                            Self::persist_session_meta(dir, meta);
                        }
                        let final_output = if output.is_empty() {
                            result["output"]
                                .as_str()
                                .or_else(|| result["text"].as_str())
                                .unwrap_or("")
                                .to_owned()
                        } else {
                            output
                        };
                        let _ = events.send(HostEvent::Completed {
                            session_id: task_sid,
                            output: final_output,
                            external_session_id: Some(ext_id),
                        });
                    }
                }
                Err(err) => {
                    if matches!(err, HostError::HostStopped(_)) {
                        return;
                    }
                    let _ = events.send(HostEvent::Failed {
                        session_id: task_sid,
                        error: err.to_string(),
                        recoverable: true,
                    });
                }
            }
        });

        let abort_handle = Arc::new(jh.abort_handle());
        if let Some(st) = self.sessions.lock().await.get_mut(&session_id) {
            st.prompt_task = Some(abort_handle);
        }

        Ok(())
    }

    async fn start_multiplexed(
        &self,
        config: &HostConfig,
        dsh_home: &Path,
        role_map_path: &Path,
    ) -> Result<HostStartInfo, HostError> {
        let dsh_bin = Self::resolve_dsh_binary()
            .ok_or_else(|| HostError::Unavailable("dsh binary not found".into()))?;
        let package = Self::package_version(&dsh_bin);
        let role_patch = self.resolve_role_patch(config).ok_or_else(|| {
            HostError::Unavailable(format!(
                "DSH {} patch overlay not found",
                config.role.as_str()
            ))
        })?;
        let abs_mcp_bin = Self::resolve_abs_mcp_bin(config)?;

        let mut cmd = Command::new(&dsh_bin);
        config.isolate_login(&mut cmd, dsh_home);
        cmd.arg("--profile")
            .arg("acp")
            .arg("--patch")
            .arg(&role_patch);
        if let Some(extra_patch) = std::env::var("MPA_DSH_EXTRA_PATCH")
            .ok()
            .filter(|_| config.source_ref.is_none())
        {
            let trimmed = extra_patch.trim();
            if !trimmed.is_empty() {
                cmd.arg("--patch").arg(trimmed);
            }
        }
        cmd.current_dir(&config.working_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);

        if let Some(source) = config.material()? {
            cmd.current_dir(dsh_home);
            if let Some(base) = source.endpoint()? {
                cmd.env("DEEPSEEK_BASE_URL", base);
            }
        }
        cmd.env("DSH_HOME", dsh_home);
        cmd.env("DSH_PERMISSION_MODE", Self::permission_mode(config));
        cmd.env("DSH_TELEMETRY_DISABLED", "1");
        cmd.env("MPA_ROLE", config.role.as_str());
        cmd.env("MPA_DSH_HOST_MODE", "acp");
        cmd.env("AGENT_CHANNEL_BIN", &abs_mcp_bin);
        cmd.env("MPA_STATE_DIR", &config.state_dir);

        if config.role == HostRole::Subagent {
            let abs_cwd = Self::abs_working_dir(&config.working_dir);
            apply_subagent_env_isolation_with_cwd(
                &mut cmd,
                config.exec_socket.as_deref(),
                &config.agent_id,
                &config.project,
                None,
                Some(&abs_cwd),
            );
            cmd.env("MPA_DSH_ROLE_MAP_FILE", role_map_path);
            cmd.env("MPA_DSH_GUARD_MAP", role_map_path);
        } else {
            cmd.env_remove("MPA_SESSION_NONCE");
            cmd.env("MPA_PROJECT_NAME", &config.project);
            for (k, v) in &config.channel_env {
                if k != "MPA_SESSION_NONCE" {
                    cmd.env(k, v);
                }
            }
        }

        config.restrict_service_env(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| HostError::Unavailable(format!("failed to spawn dsh acp: {e}")))?;
        let pid = child
            .id()
            .ok_or_else(|| HostError::Unavailable("dsh acp exited immediately".into()))?;
        let pgid = i32::try_from(pid).unwrap_or(-1);

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HostError::Unavailable("dsh acp missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HostError::Unavailable("dsh acp missing stdout".into()))?;
        let stderr = child.stderr.take();

        let stderr_tail = Arc::new(AsyncMutex::new(String::new()));
        if let Some(err_stream) = stderr {
            let tail_clone = stderr_tail.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err_stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut buf = tail_clone.lock().await;
                    if buf.len() > 4096 {
                        let mut cut = buf.len() - 2048;
                        while cut < buf.len() && !buf.is_char_boundary(cut) {
                            cut += 1;
                        }
                        let keep = buf.split_off(cut);
                        *buf = keep;
                    }
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(&line);
                }
            });
        }

        let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(256);
        let pending: Arc<PendingMap> = Arc::new(AsyncMutex::new(HashMap::new()));

        let writer_task = tokio::spawn(async move {
            let mut writer = stdin;
            while let Some(line) = stdin_rx.recv().await {
                if writer.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if writer.write_all(b"\n").await.is_err() {
                    break;
                }
                let _ = writer.flush().await;
            }
        });

        let events = self.events.clone();
        let pending_reader = pending.clone();
        let activity = self.activity.clone();
        let sessions_ref = self.sessions.clone();
        let ext_to_mpa_ref = self.ext_to_mpa.clone();
        let stdin_reply_tx = stdin_tx.clone();
        let role = config.role;
        let native_member = config.native_member();
        let native = self.interactions.clone();
        let stopping = self.intentional_stop.clone();
        let work_run = config
            .channel_env
            .get("MPA_WORK_RUN")
            .is_some_and(|v| v == "1");
        let reader_task = tokio::spawn(async move {
            let mut out_lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = out_lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };

                // 1. JSON-RPC Response (has "id" and "result" or "error", no "method")
                if val.get("method").is_none()
                    && (val.get("result").is_some() || val.get("error").is_some())
                {
                    if let Some(key) = val.get("id").and_then(Self::json_id_key) {
                        if let Some(tx) = pending_reader.lock().await.remove(&key) {
                            activity.finish(&key);
                            if let Some(err_obj) = val.get("error") {
                                let code = err_obj["code"].as_i64().unwrap_or(-32603);
                                let msg = err_obj["message"]
                                    .as_str()
                                    .unwrap_or("dsh acp JSON-RPC error");
                                let _ = tx.send(Err(HostError::ExecutionFailed(format!(
                                    "ACP error ({code}): {msg}"
                                ))));
                            } else {
                                let _ = tx.send(Ok(val["result"].clone()));
                            }
                        }
                    }
                    continue;
                }

                // 2. Server -> Client Request (has "id" and "method")
                if let (Some(req_id), Some(method)) = (val.get("id"), val["method"].as_str()) {
                    let reply = if method == "session/request_permission" {
                        let params = &val["params"];
                        let external = params["sessionId"].as_str().unwrap_or_default();
                        let sid = ext_to_mpa_ref.lock().await.get(external).cloned();
                        // The reader removes the pending key before waking the prompt
                        // task. A late request must fail even before that task runs.
                        let allow = if let Some(sid) = sid {
                            let pending = pending_reader.lock().await;
                            let mut sessions = sessions_ref.lock().await;
                            if let Some(st) = sessions.get_mut(&sid).filter(|st| {
                                !stopping.load(Ordering::SeqCst)
                                    && st.active_for(external, role)
                                    && pending.contains_key(&st.permissions.request)
                            }) {
                                if st.permissions.duplicate(req_id) {
                                    continue;
                                }
                                let view = st.permissions.directory(&params["toolCall"]);
                                let allowed = st.approve(&params["toolCall"], native_member);
                                if let Some(view) = view.filter(|_| allowed && native.active(&sid))
                                {
                                    if super::host::acp::dispatch(
                                        &native,
                                        &sid,
                                        req_id,
                                        params,
                                        &view,
                                        &stdin_reply_tx,
                                    ) {
                                        continue;
                                    }
                                    false
                                } else {
                                    allowed
                                }
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "outcome": permissions::outcome(params, allow) }
                        })
                    } else {
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": -32601,
                                "message": format!("method not supported: {method}"),
                            }
                        })
                    };
                    if let Ok(line) = serde_json::to_string(&reply) {
                        let _ = stdin_reply_tx.send(line).await;
                    }
                    continue;
                }

                // 3. Server -> Client Notification (e.g. "session/update")
                if val["method"].as_str() == Some("session/update") {
                    let params = &val["params"];
                    let Some(ext_sid) = params["sessionId"].as_str() else {
                        continue;
                    };
                    let mpa_sid = {
                        let map = ext_to_mpa_ref.lock().await;
                        map.get(ext_sid).cloned()
                    };
                    let Some(sid) = mpa_sid else {
                        continue;
                    };

                    let update = &params["update"];
                    let kind = update["sessionUpdate"].as_str().unwrap_or("");
                    if work_run && !stopping.load(Ordering::SeqCst) && activity::model_chunk(&val) {
                        let pending = pending_reader.lock().await;
                        let sessions = sessions_ref.lock().await;
                        if let Some(st) = sessions.get(&sid) {
                            activity.observe(
                                &sid,
                                ext_sid,
                                role,
                                st,
                                pending.contains_key(&st.permissions.request),
                            );
                        }
                    }
                    let mut result_name = None;
                    if matches!(kind, "tool_call" | "tool_call_update") {
                        // The response reader may already have settled the request
                        // before the task waiting on its result clears turn_active.
                        let pending = pending_reader.lock().await;
                        let mut sessions = sessions_ref.lock().await;
                        if let Some(st) = sessions.get_mut(&sid) {
                            if work_run {
                                let request = &st.permissions.request;
                                if stopping.load(Ordering::SeqCst)
                                    || st.meta.session_id != sid
                                    || !st.active_for(ext_sid, role)
                                    || request.is_empty()
                                    || !pending.contains_key(request)
                                {
                                    continue;
                                }
                                result_name = Some(st.outcomes.observe(request, &val));
                            }
                            if st.active_for(ext_sid, role) {
                                if st.permissions.observe(update) {
                                    if let Some(call) = update["toolCallId"].as_str() {
                                        native.finish_call(&sid, call);
                                    }
                                }
                                // Only post-tool text can be a work delivery.
                                if work_run && kind == "tool_call" {
                                    st.turn_buffer.clear();
                                }
                            }
                        } else if work_run {
                            continue;
                        }
                    }
                    match kind {
                        "agent_message_chunk" => {
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid.clone(),
                                timestamp_ms: now_ms(),
                            });
                            let text = update["content"]["text"].as_str().unwrap_or("");
                            if !text.is_empty() {
                                if let Some(st) = sessions_ref.lock().await.get_mut(&sid) {
                                    st.turn_buffer.push_str(text);
                                }
                                let _ = events.send(HostEvent::Delta {
                                    session_id: sid,
                                    text: text.to_owned(),
                                });
                            }
                        }
                        "tool_call_update" => {
                            if let Some(step) =
                                super::turn_memory::tool_update(&sid, update, result_name)
                            {
                                let _ = events.send(step);
                            }
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid,
                                timestamp_ms: now_ms(),
                            });
                        }
                        "agent_thought_chunk" | "usage_update" | "config_option_update" => {
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid,
                                timestamp_ms: now_ms(),
                            });
                        }
                        "tool_call" => {
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid.clone(),
                                timestamp_ms: now_ms(),
                            });
                            let tool_name = update["title"]
                                .as_str()
                                .or_else(|| update["name"].as_str())
                                .unwrap_or("tool")
                                .to_owned();
                            let _ = events.send(HostEvent::ToolCall {
                                call_id: super::turn_memory::call_id(update),
                                session_id: sid.clone(),
                                tool_name,
                            });
                            if matches!(
                                update["status"].as_str(),
                                Some("completed" | "failed" | "cancelled")
                            ) {
                                if let Some(step) =
                                    super::turn_memory::tool_update(&sid, update, result_name)
                                {
                                    let _ = events.send(step);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }

            // Fail any pending RPC waiters on EOF so callers don't wait for timeout
            let mut drained = pending_reader.lock().await;
            activity.clear();
            for (_, tx) in drained.drain() {
                let _ = tx.send(Err(HostError::HostStopped("dsh acp stdout closed".into())));
            }
        });

        let alive_flag = self.alive.clone();
        self.alive.store(true, Ordering::SeqCst);
        let stop_flag = self.intentional_stop.clone();
        let pid_ref = self.pid.clone();
        let pgid_ref = self.pgid.clone();
        let events_exit = self.events.clone();
        let stderr_exit = stderr_tail.clone();
        let pending_exit = pending.clone();
        let waiter_task = tokio::spawn(async move {
            let status = child.wait().await;
            alive_flag.store(false, Ordering::SeqCst);
            if let Ok(mut g) = pid_ref.write() {
                *g = None;
            }
            if let Ok(mut g) = pgid_ref.write() {
                *g = None;
            }
            {
                let mut drained = pending_exit.lock().await;
                for (_, tx) in drained.drain() {
                    let _ = tx.send(Err(HostError::HostStopped("dsh acp host exited".into())));
                }
            }
            if !stop_flag.load(Ordering::SeqCst) {
                Self::kill_pgid(pgid).await;
                {
                    let mut drained = pending_exit.lock().await;
                    for (_, tx) in drained.drain() {
                        let _ = tx.send(Err(HostError::HostStopped("dsh acp host exited".into())));
                    }
                }
                let code = status.as_ref().ok().and_then(|s| s.code());
                let err_detail = stderr_exit.lock().await.clone();
                let error = match status {
                    Ok(s) if s.success() => {
                        if err_detail.is_empty() {
                            Some("dsh acp host exited unexpectedly".into())
                        } else {
                            Some(err_detail)
                        }
                    }
                    Ok(s) => Some(if err_detail.is_empty() {
                        format!("dsh acp host exited with status {s}")
                    } else {
                        err_detail
                    }),
                    Err(e) => Some(format!("dsh acp host wait failed: {e}")),
                };
                let _ = events_exit.send(HostEvent::HostExited { code, error });
            }
        });

        let handle = AcpHostHandle {
            pgid,
            stdin_tx: stdin_tx.clone(),
            pending: pending.clone(),
            writer_task,
            reader_task,
            waiter_task,
        };
        *self.acp.lock().await = Some(handle);
        if self.alive.load(Ordering::SeqCst) {
            if let Ok(mut g) = self.pid.write() {
                *g = Some(pid);
            }
            if let Ok(mut g) = self.pgid.write() {
                *g = Some(pgid);
            }
        }

        let init_res = self
            .send_acp_request(
                &stdin_tx,
                &pending,
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {},
                }),
                ACP_INIT_TIMEOUT,
            )
            .await;

        match init_res {
            Ok(reply) => {
                self.probe.initialize(HarnessKind::Dsh, &reply);
                if let Some(version) = package {
                    self.probe.package(&version);
                }
                if let Ok(mut m) = self.mode.write() {
                    *m = Some(HostExecutionMode::Multiplexed);
                }
                Ok(HostStartInfo {
                    pid: Some(pid),
                    mode: HostExecutionMode::Multiplexed,
                })
            }
            Err(err) => {
                self.intentional_stop.store(true, Ordering::SeqCst);
                self.alive.store(false, Ordering::SeqCst);
                if let Some(acp) = self.acp.lock().await.take() {
                    Self::kill_pgid(acp.pgid).await;
                    super::host::stop_transport_tasks([
                        acp.writer_task,
                        acp.reader_task,
                        acp.waiter_task,
                    ])
                    .await;
                    let mut pending = acp.pending.lock().await;
                    for (_, tx) in pending.drain() {
                        let _ = tx.send(Err(HostError::HostStopped(
                            "dsh acp initialize failed".into(),
                        )));
                    }
                }
                if let Ok(mut g) = self.pid.write() {
                    *g = None;
                }
                if let Ok(mut g) = self.pgid.write() {
                    *g = None;
                }
                self.intentional_stop.store(false, Ordering::SeqCst);
                let err_tail = stderr_tail.lock().await.clone();
                Err(HostError::Unavailable(if err_tail.is_empty() {
                    format!("dsh acp initialize failed: {err}")
                } else {
                    format!("dsh acp initialize failed: {err}; stderr: {err_tail}")
                }))
            }
        }
    }

    fn build_headless_extra_env(
        &self,
        cfg: &HostConfig,
        dsh_home: &Path,
        abs_mcp_bin: &Path,
        role_map_path: &Path,
        subagent_role: Option<SubagentRole>,
    ) -> Vec<(String, String)> {
        let mut env = vec![
            ("DSH_HOME".into(), dsh_home.display().to_string()),
            (
                "DSH_PERMISSION_MODE".into(),
                Self::permission_mode(cfg).into(),
            ),
            ("DSH_TELEMETRY_DISABLED".into(), "1".into()),
            ("MPA_ROLE".into(), self.role.as_str().into()),
            ("MPA_DSH_HOST_MODE".into(), "headless".into()),
            ("MPA_DSH_SINGLE_SESSION".into(), "1".into()),
            (
                "AGENT_CHANNEL_BIN".into(),
                abs_mcp_bin.display().to_string(),
            ),
            ("MPA_STATE_DIR".into(), cfg.state_dir.display().to_string()),
        ];
        if self.role == HostRole::Subagent {
            env.push((
                "MPA_SUBAGENT_ROLE".into(),
                subagent_role
                    .unwrap_or(SubagentRole::Reader)
                    .as_str()
                    .to_owned(),
            ));
            env.push((
                "MPA_DSH_ROLE_MAP_FILE".into(),
                role_map_path.display().to_string(),
            ));
            env.push((
                "MPA_DSH_GUARD_MAP".into(),
                role_map_path.display().to_string(),
            ));
        } else {
            env.push(("MPA_PROJECT_NAME".into(), cfg.project.clone()));
        }
        env
    }

    async fn spawn_headless_dsh_session(
        &self,
        args: HeadlessSessionArgs<'_>,
    ) -> Result<Option<String>, HostError> {
        let HeadlessSessionArgs {
            cfg,
            dsh_home,
            meta_dir,
            role_map_path,
            session_id,
            subagent_role,
            prompt,
            resume_target,
        } = args;
        let dsh_bin = Self::resolve_dsh_binary()
            .ok_or_else(|| HostError::Unavailable("dsh binary not found".into()))?;
        let role_patch = self.resolve_role_patch(cfg).ok_or_else(|| {
            HostError::Unavailable(format!(
                "DSH {} patch overlay not found",
                self.role.as_str()
            ))
        })?;
        let abs_mcp_bin = Self::resolve_abs_mcp_bin(cfg)?;

        let mut args = vec![
            "--profile".to_owned(),
            "headless".to_owned(),
            "--patch".to_owned(),
            role_patch.display().to_string(),
        ];
        if let Some(auth_patch) = self.headless_auth_patch.read().ok().and_then(|g| g.clone()) {
            if auth_patch.is_file() {
                args.push("--patch".into());
                args.push(auth_patch.display().to_string());
            }
        }
        if let Some(ext) = resume_target.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--session-id".into());
            args.push(ext.to_owned());
        }
        args.push("--json".into());
        args.push("--approval-policy".into());
        args.push("never".into());
        args.push("--permission-mode".into());
        args.push(Self::permission_mode(cfg).into());
        if prompt.starts_with('-') {
            args.push("--".into());
        }
        args.push(prompt.to_owned());

        let extra_env = self.build_headless_extra_env(
            cfg,
            dsh_home,
            &abs_mcp_bin,
            role_map_path,
            subagent_role,
        );

        // Subscribe via dedicated observer channel and install completion signal BEFORE spawning so zero
        // Delta/Completed events are missed (even under broadcast lag) and resume_session/send_prompt
        // deterministically awaits external_session_id capture.
        let (obs_tx, mut obs_rx) = mpsc::unbounded_channel::<HostEvent>();
        let (capture_tx, capture_rx) = tokio::sync::watch::channel(false);
        let sessions_ref = self.sessions.clone();
        let meta_dir_buf = meta_dir.to_path_buf();
        let sid_owned = session_id.to_owned();
        let intentional_stop = self.intentional_stop.clone();

        let extract_ext_id = |line: &str| -> Option<String> {
            let val = serde_json::from_str::<Value>(line.trim()).ok()?;
            if matches!(val["type"].as_str(), Some("session") | Some("final")) {
                return val["sessionId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            None
        };

        let capture_jh = tokio::spawn(async move {
            let mut captured_ext: Option<String> = None;
            loop {
                if intentional_stop.load(Ordering::SeqCst) {
                    break;
                }
                match obs_rx.recv().await {
                    Some(HostEvent::Delta {
                        session_id: ev_sid,
                        text,
                    }) if ev_sid == sid_owned => {
                        if let Some(ext_id) = extract_ext_id(&text) {
                            captured_ext = Some(ext_id.clone());
                            if let Some(st) = sessions_ref.lock().await.get_mut(&sid_owned) {
                                st.meta.external_session_id = Some(ext_id);
                                Self::persist_session_meta(&meta_dir_buf, &st.meta);
                            }
                        }
                    }
                    Some(HostEvent::Completed {
                        session_id: ev_sid,
                        output,
                        ..
                    }) if ev_sid == sid_owned => {
                        if captured_ext.is_none() {
                            for line in output.lines() {
                                if let Some(ext_id) = extract_ext_id(line) {
                                    captured_ext = Some(ext_id);
                                    break;
                                }
                            }
                        }
                        if let Some(st) = sessions_ref.lock().await.get_mut(&sid_owned) {
                            if let Some(ref ext_id) = captured_ext {
                                st.meta.external_session_id = Some(ext_id.clone());
                            }
                            st.turn_active = false;
                            st.permissions = Permissions::default();
                            Self::persist_session_meta(&meta_dir_buf, &st.meta);
                        }
                        break;
                    }
                    Some(HostEvent::Failed {
                        session_id: ev_sid, ..
                    }) if ev_sid == sid_owned => {
                        if let Some(st) = sessions_ref.lock().await.get_mut(&sid_owned) {
                            st.turn_active = false;
                            st.permissions = Permissions::default();
                        }
                        break;
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            let _ = capture_tx.send(true);
        });

        let capture_abort = Arc::new(capture_jh.abort_handle());
        {
            let mut guard = self.sessions.lock().await;
            if let Some(st) = guard.get_mut(session_id) {
                if let Some(prev) = st.headless_capture_task.take() {
                    prev.abort();
                }
                st.headless_capture_done = Some(capture_rx);
                st.headless_capture_task = Some(capture_abort);
            }
        }

        let mut sanitized_cfg = cfg.clone();
        sanitized_cfg.session_nonce = None;
        sanitized_cfg.channel_env.remove("MPA_SESSION_NONCE");
        if self.role == HostRole::Subagent {
            for k in SUBAGENT_STRIPPED_ENV_VARS {
                sanitized_cfg.channel_env.remove(*k);
            }
        }

        if let Err(err) = self
            .headless
            .spawn_session_process_with_observer(
                &sanitized_cfg,
                session_id,
                &dsh_bin,
                &args,
                &extra_env,
                None,
                Some(obs_tx),
            )
            .await
        {
            let mut guard = self.sessions.lock().await;
            if let Some(st) = guard.get_mut(session_id) {
                if let Some(h) = st.headless_capture_task.take() {
                    h.abort();
                }
                st.headless_capture_done = None;
                st.turn_active = false;
                st.permissions = Permissions::default();
            }
            return Err(err);
        }

        Ok(resume_target.map(str::to_owned))
    }

    fn combine_system_and_prompt(system_prompt: &str, prompt: &str) -> String {
        let sys = system_prompt.trim();
        if sys.is_empty() {
            prompt.to_owned()
        } else if prompt.trim().is_empty() {
            sys.to_owned()
        } else {
            format!("{sys}\n\n{prompt}")
        }
    }
}

impl HarnessHost for DshHost {
    fn last_model_activity(&self, session_id: &str) -> Option<tokio::time::Instant> {
        if !self.is_alive() || self.intentional_stop.load(Ordering::SeqCst) {
            return None;
        }
        self.activity.last(session_id)
    }

    fn kind(&self) -> HarnessKind {
        HarnessKind::Dsh
    }

    fn runtime_probe(&self) -> Option<&super::environment::RunProbe> {
        Some(&self.probe)
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            implemented: true,
            supports_multiplexing: true,
            supports_resume: true,
            supports_headless_fallback: true,
        }
    }

    fn start_host<'a>(&'a self, config: &'a HostConfig) -> HostFuture<'a, HostStartInfo> {
        Box::pin(async move {
            config.validate()?;
            if config.role != self.role {
                return Err(HostError::InvalidConfig(format!(
                    "DshHost role mismatch: host is {}, config is {}",
                    self.role.as_str(),
                    config.role.as_str()
                )));
            }

            self.stop_host().await?;
            self.probe.reset();
            self.intentional_stop.store(false, Ordering::SeqCst);

            // Captain nonce verification MUST happen once and fail closed (never HeadlessFallback).
            if self.role == HostRole::Captain {
                Self::verify_captain_nonce(config).await?;
            }

            let (dsh_home, meta_dir, role_map_path, auth_patch) =
                Self::prepare_isolated_dsh_home(config)?;
            if let Ok(mut g) = self.dsh_home.write() {
                *g = Some(dsh_home.clone());
            }
            if let Ok(mut g) = self.meta_dir.write() {
                *g = Some(meta_dir);
            }
            if let Ok(mut g) = self.role_map_path.write() {
                *g = Some(role_map_path.clone());
            }
            if let Ok(mut g) = self.headless_auth_patch.write() {
                *g = auth_patch;
            }

            // Never retain consumed session_nonce for child processes.
            let mut sanitized_cfg = config.clone();
            sanitized_cfg.session_nonce = None;
            *self.config.lock().await = Some(sanitized_cfg.clone());

            if !Self::is_force_headless() {
                match self
                    .start_multiplexed(&sanitized_cfg, &dsh_home, &role_map_path)
                    .await
                {
                    Ok(info) => return Ok(info),
                    Err(HostError::Unavailable(reason)) => {
                        if Self::resolve_dsh_binary().is_none() {
                            return Err(HostError::Unavailable(format!(
                                "dsh ACP unavailable ({reason}) and no dsh CLI binary found"
                            )));
                        }
                    }
                    Err(err) => return Err(err),
                }
            }

            config.check_fallback()?;
            if Self::resolve_dsh_binary().is_none() {
                return Err(HostError::Unavailable(
                    "dsh CLI binary not found for HeadlessFallback".into(),
                ));
            }
            if self.resolve_role_patch(config).is_none() {
                return Err(HostError::Unavailable(format!(
                    "DSH {} patch overlay not found for HeadlessFallback",
                    self.role.as_str()
                )));
            }
            let _ = Self::resolve_abs_mcp_bin(&sanitized_cfg)?;

            if let Ok(mut m) = self.mode.write() {
                *m = Some(HostExecutionMode::HeadlessFallback);
            }
            self.headless.mark_alive();
            self.alive.store(true, Ordering::SeqCst);
            Ok(HostStartInfo {
                pid: None,
                mode: HostExecutionMode::HeadlessFallback,
            })
        })
    }

    fn start_session<'a>(&'a self, spec: &'a SessionSpec) -> HostFuture<'a, SessionStartInfo> {
        Box::pin(async move {
            if !self.is_alive() {
                return Err(HostError::HostStopped("dsh host is not running".into()));
            }
            if spec.role != self.role {
                return Err(HostError::InvalidConfig(format!(
                    "session role {} does not match DshHost role {}",
                    spec.role.as_str(),
                    self.role.as_str()
                )));
            }
            let cfg = self
                .config
                .lock()
                .await
                .clone()
                .ok_or_else(|| HostError::HostStopped("dsh host config missing".into()))?;
            let dsh_home = self
                .isolated_dsh_home()
                .ok_or_else(|| HostError::HostStopped("dsh isolated DSH_HOME missing".into()))?;
            let meta_dir = self
                .meta_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .ok_or_else(|| HostError::HostStopped("dsh meta_dir missing".into()))?;
            let role_map_path = self
                .role_map_path()
                .ok_or_else(|| HostError::HostStopped("dsh role_map_path missing".into()))?;

            if cfg.source_ref.is_some() && spec.resume_from.is_some() {
                return Err(HostError::InvalidConfig("use_bound_resume_session".into()));
            }
            self.probe.begin_session();
            let effort = cfg.session_effort(spec.effort.as_deref())?;
            let resolved_model = self
                .resolve_model(spec.model.as_deref(), &cfg)
                .map(str::to_owned);

            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.acp.lock().await;
                    let acp = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("dsh acp host gone".into()))?;
                    (acp.stdin_tx.clone(), acp.pending.clone())
                };

                let abs_mcp_bin = Self::resolve_abs_mcp_bin(&cfg)?;
                let abs_cwd = Self::abs_working_dir(&spec.working_dir);
                let mcp_servers = self.build_acp_mcp_servers(&cfg, &abs_mcp_bin, &spec.session_id);

                let new_res = self
                    .send_acp_request(
                        &stdin_tx,
                        &pending,
                        "session/new",
                        json!({
                            "cwd": abs_cwd.display().to_string(),
                            "mcpServers": mcp_servers,
                        }),
                        ACP_CONTROL_TIMEOUT,
                    )
                    .await?;

                let ext_id = new_res["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::Protocol("dsh acp session/new missing sessionId".into())
                    })?
                    .to_owned();

                let meta = DshSessionMeta {
                    effort: effort.clone(),
                    session_id: spec.session_id.clone(),
                    role: spec.role,
                    subagent_role: spec.subagent_role,
                    model: resolved_model.clone(),
                    system_prompt: spec.system_prompt.clone(),
                    working_dir: abs_cwd,
                    external_session_id: Some(ext_id.clone()),
                };

                self.ext_to_mpa
                    .lock()
                    .await
                    .insert(ext_id.clone(), spec.session_id.clone());
                self.sessions.lock().await.insert(
                    spec.session_id.clone(),
                    DshSessionState {
                        meta: meta.clone(),
                        turn_buffer: String::new(),
                        permissions: Permissions::default(),
                        outcomes: outcomes::Calls::default(),
                        turn_active: false,
                        cancelled_by_host: false,
                        prompt_task: None,
                        headless_capture_done: None,
                        headless_capture_task: None,
                    },
                );

                if let Err(err) = self.sync_role_map().await {
                    self.ext_to_mpa.lock().await.remove(&ext_id);
                    self.active_ext_sessions.lock().await.remove(&ext_id);
                    self.sessions.lock().await.remove(&spec.session_id);
                    let _ = self
                        .send_acp_request(
                            &stdin_tx,
                            &pending,
                            "session/close",
                            json!({ "sessionId": ext_id }),
                            Duration::from_secs(2),
                        )
                        .await;
                    return Err(err);
                }

                if let Err(err) = self
                    .apply_session_config_options(
                        &stdin_tx,
                        &pending,
                        &ext_id,
                        new_res.get("configOptions"),
                        resolved_model.as_deref(),
                        effort.as_deref(),
                    )
                    .await
                {
                    self.probe.reject_configuration();
                    self.ext_to_mpa.lock().await.remove(&ext_id);
                    self.active_ext_sessions.lock().await.remove(&ext_id);
                    self.sessions.lock().await.remove(&spec.session_id);
                    let _ = self
                        .send_acp_request(
                            &stdin_tx,
                            &pending,
                            "session/close",
                            json!({ "sessionId": ext_id }),
                            Duration::from_secs(2),
                        )
                        .await;
                    return Err(err);
                }

                self.active_ext_sessions.lock().await.insert(ext_id.clone());
                Self::persist_session_meta(&meta_dir, &meta);
                if !spec.initial_prompt.trim().is_empty() {
                    let full_prompt =
                        Self::combine_system_and_prompt(&spec.system_prompt, &spec.initial_prompt);
                    self.spawn_acp_prompt(
                        stdin_tx,
                        pending,
                        spec.session_id.clone(),
                        ext_id.clone(),
                        full_prompt,
                    )
                    .await?;
                }

                return Ok(SessionStartInfo {
                    session_id: spec.session_id.clone(),
                    external_session_id: Some(ext_id),
                });
            }

            if effort.is_some() {
                self.probe.reject_effort();
                return Err(HostError::Unavailable(
                    "host_effort_requires_managed_session".into(),
                ));
            }

            // HeadlessFallback
            let full_prompt =
                Self::combine_system_and_prompt(&spec.system_prompt, &spec.initial_prompt);
            let meta = DshSessionMeta {
                effort: effort.clone(),
                session_id: spec.session_id.clone(),
                role: spec.role,
                subagent_role: spec.subagent_role,
                model: resolved_model,
                system_prompt: spec.system_prompt.clone(),
                working_dir: Self::abs_working_dir(&spec.working_dir),
                external_session_id: spec.resume_from.clone(),
            };
            Self::persist_session_meta(&meta_dir, &meta);
            if let Some(prev) = self.sessions.lock().await.insert(
                spec.session_id.clone(),
                DshSessionState {
                    meta,
                    turn_buffer: String::new(),
                    permissions: Permissions::default(),
                    outcomes: outcomes::Calls::default(),
                    turn_active: true,
                    cancelled_by_host: false,
                    prompt_task: None,
                    headless_capture_done: None,
                    headless_capture_task: None,
                },
            ) {
                if let Some(h) = prev.prompt_task {
                    h.abort();
                }
                if let Some(h) = prev.headless_capture_task {
                    h.abort();
                }
            }

            let ext_id = self
                .spawn_headless_dsh_session(HeadlessSessionArgs {
                    cfg: &cfg,
                    dsh_home: &dsh_home,
                    meta_dir: &meta_dir,
                    role_map_path: &role_map_path,
                    session_id: &spec.session_id,
                    subagent_role: spec.subagent_role,
                    prompt: &full_prompt,
                    resume_target: spec.resume_from.as_deref(),
                })
                .await?;

            Ok(SessionStartInfo {
                session_id: spec.session_id.clone(),
                external_session_id: ext_id,
            })
        })
    }

    fn resume_session<'a>(
        &'a self,
        session_id: &'a str,
        external_id: Option<&'a str>,
        prompt: &'a str,
    ) -> HostFuture<'a, SessionStartInfo> {
        Box::pin(async move {
            if !self.is_alive() {
                return Err(HostError::HostStopped("dsh host is not running".into()));
            }
            let cfg = self
                .config
                .lock()
                .await
                .clone()
                .ok_or_else(|| HostError::HostStopped("dsh host config missing".into()))?;
            let dsh_home = self
                .isolated_dsh_home()
                .ok_or_else(|| HostError::HostStopped("dsh isolated DSH_HOME missing".into()))?;
            let meta_dir = self
                .meta_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .ok_or_else(|| HostError::HostStopped("dsh meta_dir missing".into()))?;
            let role_map_path = self
                .role_map_path()
                .ok_or_else(|| HostError::HostStopped("dsh role_map_path missing".into()))?;

            // Wait for any in-flight headless external_session_id capture without stripping the handle.
            let capture_rx = {
                let guard = self.sessions.lock().await;
                guard
                    .get(session_id)
                    .and_then(|st| st.headless_capture_done.clone())
            };
            if let Some(mut rx) = capture_rx {
                let _ =
                    tokio::time::timeout(DSH_CAPTURE_WAIT_TIMEOUT, rx.wait_for(|&done| done)).await;
            }

            let disk_meta = Self::load_session_meta(&meta_dir, session_id);
            let cached_meta = {
                let guard = self.sessions.lock().await;
                guard.get(session_id).map(|st| st.meta.clone())
            }
            .map(|mut mem| {
                if mem.external_session_id.is_none() {
                    if let Some(disk_ext) = disk_meta
                        .as_ref()
                        .and_then(|d| d.external_session_id.clone())
                    {
                        mem.external_session_id = Some(disk_ext);
                    }
                }
                mem
            })
            .or(disk_meta);

            if cfg.source_ref.is_some()
                && external_id.is_some()
                && cached_meta
                    .as_ref()
                    .and_then(|m| m.external_session_id.as_deref())
                    != external_id
            {
                return Err(HostError::InvalidConfig("foreign_source_session".into()));
            }
            self.probe.begin_session();
            let effort =
                cfg.session_effort(cached_meta.as_ref().and_then(|m| m.effort.as_deref()))?;
            let effective_ext = external_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    cached_meta
                        .as_ref()
                        .and_then(|m| m.external_session_id.clone())
                });

            let sub_role = cached_meta.as_ref().and_then(|m| m.subagent_role);
            let model_owned = cached_meta
                .as_ref()
                .and_then(|m| m.model.clone())
                .or_else(|| self.resolve_model(None, &cfg).map(str::to_owned));
            let working_dir = cached_meta
                .as_ref()
                .map(|m| m.working_dir.clone())
                .unwrap_or_else(|| Self::abs_working_dir(&cfg.working_dir));

            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.acp.lock().await;
                    let acp = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("dsh acp host gone".into()))?;
                    (acp.stdin_tx.clone(), acp.pending.clone())
                };

                let abs_mcp_bin = Self::resolve_abs_mcp_bin(&cfg)?;
                let mcp_servers = self.build_acp_mcp_servers(&cfg, &abs_mcp_bin, session_id);

                let (ext_id, config_opts) = if let Some(target_ext) = effective_ext {
                    // dsh-acp rejects session/resume if the session is still open on this host.
                    let was_active = self.active_ext_sessions.lock().await.remove(&target_ext);
                    if was_active {
                        let _ = self
                            .send_acp_request(
                                &stdin_tx,
                                &pending,
                                "session/close",
                                json!({ "sessionId": target_ext }),
                                Duration::from_secs(5),
                            )
                            .await;
                    }
                    let res = self
                        .send_acp_request(
                            &stdin_tx,
                            &pending,
                            "session/resume",
                            json!({
                                "sessionId": target_ext,
                                "cwd": working_dir.display().to_string(),
                                "mcpServers": mcp_servers,
                            }),
                            ACP_CONTROL_TIMEOUT,
                        )
                        .await?;
                    (target_ext, res.get("configOptions").cloned())
                } else {
                    let res = self
                        .send_acp_request(
                            &stdin_tx,
                            &pending,
                            "session/new",
                            json!({
                                "cwd": working_dir.display().to_string(),
                                "mcpServers": mcp_servers,
                            }),
                            ACP_CONTROL_TIMEOUT,
                        )
                        .await?;
                    let new_ext = res["sessionId"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            HostError::Protocol("dsh acp session/new missing sessionId".into())
                        })?
                        .to_owned();
                    (new_ext, res.get("configOptions").cloned())
                };

                let mut meta = cached_meta.unwrap_or(DshSessionMeta {
                    effort: effort.clone(),
                    session_id: session_id.to_owned(),
                    role: self.role,
                    subagent_role: sub_role,
                    model: model_owned.clone(),
                    system_prompt: String::new(),
                    working_dir,
                    external_session_id: None,
                });
                meta.external_session_id = Some(ext_id.clone());

                let prev_session_state = self.sessions.lock().await.get(session_id).cloned();
                self.ext_to_mpa
                    .lock()
                    .await
                    .insert(ext_id.clone(), session_id.to_owned());
                {
                    let mut guard = self.sessions.lock().await;
                    let entry =
                        guard
                            .entry(session_id.to_owned())
                            .or_insert_with(|| DshSessionState {
                                meta: meta.clone(),
                                turn_buffer: String::new(),
                                permissions: Permissions::default(),
                                outcomes: outcomes::Calls::default(),
                                turn_active: false,
                                cancelled_by_host: false,
                                prompt_task: None,
                                headless_capture_done: None,
                                headless_capture_task: None,
                            });
                    entry.permissions = Permissions::default();
                    self.activity.reset(session_id);
                    entry.meta = meta.clone();
                }

                if let Err(err) = self.sync_role_map().await {
                    self.ext_to_mpa.lock().await.remove(&ext_id);
                    self.active_ext_sessions.lock().await.remove(&ext_id);
                    {
                        let mut guard = self.sessions.lock().await;
                        if let Some(prev) = prev_session_state {
                            guard.insert(session_id.to_owned(), prev);
                        } else {
                            guard.remove(session_id);
                        }
                    }
                    let _ = self
                        .send_acp_request(
                            &stdin_tx,
                            &pending,
                            "session/close",
                            json!({ "sessionId": ext_id }),
                            Duration::from_secs(2),
                        )
                        .await;
                    return Err(err);
                }

                if let Err(err) = self
                    .apply_session_config_options(
                        &stdin_tx,
                        &pending,
                        &ext_id,
                        config_opts.as_ref(),
                        model_owned.as_deref(),
                        effort.as_deref(),
                    )
                    .await
                {
                    self.ext_to_mpa.lock().await.remove(&ext_id);
                    self.active_ext_sessions.lock().await.remove(&ext_id);
                    {
                        let mut guard = self.sessions.lock().await;
                        if let Some(prev) = prev_session_state {
                            guard.insert(session_id.to_owned(), prev);
                        } else {
                            guard.remove(session_id);
                        }
                    }
                    let _ = self.sync_role_map().await;
                    let _ = self
                        .send_acp_request(
                            &stdin_tx,
                            &pending,
                            "session/close",
                            json!({ "sessionId": ext_id }),
                            Duration::from_secs(2),
                        )
                        .await;
                    return Err(err);
                }

                self.active_ext_sessions.lock().await.insert(ext_id.clone());
                Self::persist_session_meta(&meta_dir, &meta);

                if !prompt.trim().is_empty() {
                    self.spawn_acp_prompt(
                        stdin_tx,
                        pending,
                        session_id.to_owned(),
                        ext_id.clone(),
                        prompt.to_owned(),
                    )
                    .await?;
                }

                return Ok(SessionStartInfo {
                    session_id: session_id.to_owned(),
                    external_session_id: Some(ext_id),
                });
            }

            if effort.is_some() {
                self.probe.reject_effort();
                return Err(HostError::Unavailable(
                    "host_effort_requires_managed_session".into(),
                ));
            }

            // HeadlessFallback resume
            let mut meta = cached_meta.unwrap_or(DshSessionMeta {
                effort: effort.clone(),
                session_id: session_id.to_owned(),
                role: self.role,
                subagent_role: sub_role,
                model: model_owned,
                system_prompt: String::new(),
                working_dir,
                external_session_id: effective_ext.clone(),
            });
            meta.external_session_id = effective_ext.clone();
            Self::persist_session_meta(&meta_dir, &meta);
            {
                let mut guard = self.sessions.lock().await;
                let entry = guard
                    .entry(session_id.to_owned())
                    .or_insert_with(|| DshSessionState {
                        meta: meta.clone(),
                        turn_buffer: String::new(),
                        permissions: Permissions::default(),
                        outcomes: outcomes::Calls::default(),
                        turn_active: true,
                        cancelled_by_host: false,
                        prompt_task: None,
                        headless_capture_done: None,
                        headless_capture_task: None,
                    });
                entry.meta = meta;
                entry.turn_active = true;
            }

            let next_ext = self
                .spawn_headless_dsh_session(HeadlessSessionArgs {
                    cfg: &cfg,
                    dsh_home: &dsh_home,
                    meta_dir: &meta_dir,
                    role_map_path: &role_map_path,
                    session_id,
                    subagent_role: sub_role,
                    prompt,
                    resume_target: effective_ext.as_deref(),
                })
                .await?;

            Ok(SessionStartInfo {
                session_id: session_id.to_owned(),
                external_session_id: next_ext,
            })
        })
    }

    fn send_prompt<'a>(&'a self, session_id: &'a str, prompt: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            if !self.is_alive() {
                return Err(HostError::HostStopped("dsh host is not running".into()));
            }
            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.acp.lock().await;
                    let acp = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("dsh acp host gone".into()))?;
                    (acp.stdin_tx.clone(), acp.pending.clone())
                };
                let ext_id = {
                    let guard = self.sessions.lock().await;
                    guard
                        .get(session_id)
                        .and_then(|st| st.meta.external_session_id.clone())
                }
                .ok_or_else(|| {
                    HostError::SessionNotFound(format!("dsh session '{session_id}' not found"))
                })?;

                // Failed resume keeps metadata for retry but closes the ACP session.
                if !self.active_ext_sessions.lock().await.contains(&ext_id) {
                    return Err(HostError::SessionNotFound(session_id.into()));
                }
                self.spawn_acp_prompt(
                    stdin_tx,
                    pending,
                    session_id.to_owned(),
                    ext_id,
                    prompt.to_owned(),
                )
                .await?;
                return Ok(());
            }

            // HeadlessFallback follow-up turn uses --session-id resume
            self.resume_session(session_id, None, prompt).await?;
            Ok(())
        })
    }

    fn cancel_session<'a>(&'a self, session_id: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.interactions.close(session_id);
            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let ext_id = {
                    let mut guard = self.sessions.lock().await;
                    if let Some(st) = guard.get_mut(session_id) {
                        st.cancelled_by_host = true;
                        self.activity.reset(session_id);
                        st.turn_active = false;
                        st.permissions = Permissions::default();
                        st.meta.external_session_id.clone()
                    } else {
                        None
                    }
                };
                if let Some(ext) = ext_id {
                    let stdin_tx_opt = {
                        let guard = self.acp.lock().await;
                        guard.as_ref().map(|a| a.stdin_tx.clone())
                    };
                    if let Some(stdin_tx) = stdin_tx_opt {
                        let _ = Self::send_acp_notification(
                            &stdin_tx,
                            "session/cancel",
                            json!({ "sessionId": ext }),
                        )
                        .await;
                    }
                }
                return Ok(());
            }

            self.headless.cancel_session(session_id).await;
            Ok(())
        })
    }

    fn stop_host<'a>(&'a self) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.intentional_stop.store(true, Ordering::SeqCst);

            let acp_opt = self.acp.lock().await.take();
            if let Some(acp) = acp_opt {
                let active_exts: Vec<String> = {
                    let mut guard = self.active_ext_sessions.lock().await;
                    guard.drain().collect()
                };
                if self.alive.load(Ordering::SeqCst) {
                    for ext_id in active_exts {
                        let _ = self
                            .send_acp_request(
                                &acp.stdin_tx,
                                &acp.pending,
                                "session/close",
                                json!({ "sessionId": ext_id }),
                                Duration::from_millis(300),
                            )
                            .await;
                    }
                }
                self.alive.store(false, Ordering::SeqCst);
                drop(acp.stdin_tx);
                Self::kill_pgid(acp.pgid).await;
                super::host::stop_transport_tasks([
                    acp.writer_task,
                    acp.reader_task,
                    acp.waiter_task,
                ])
                .await;
                {
                    let mut pending = acp.pending.lock().await;
                    for (_, tx) in pending.drain() {
                        let _ = tx.send(Err(HostError::HostStopped("dsh host stopped".into())));
                    }
                }
            }
            self.alive.store(false, Ordering::SeqCst);

            {
                let mut guard = self.sessions.lock().await;
                for st in guard.values_mut() {
                    if let Some(h) = st.prompt_task.take() {
                        h.abort();
                    }
                    if let Some(h) = st.headless_capture_task.take() {
                        h.abort();
                    }
                    st.headless_capture_done = None;
                    st.turn_active = false;
                    st.permissions = Permissions::default();
                }
            }
            self.ext_to_mpa.lock().await.clear();
            self.activity.clear();
            self.active_ext_sessions.lock().await.clear();

            self.headless.stop_all().await;
            if let Ok(mut guard) = self.pid.write() {
                *guard = None;
            }
            if let Ok(mut guard) = self.pgid.write() {
                *guard = None;
            }
            Ok(())
        })
    }

    fn bind_native(&self, session: &str) -> Option<super::host::native::Binding> {
        self.interactions.bind(session, self.events.clone())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.events.subscribe()
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn pid(&self) -> Option<u32> {
        self.pid.read().ok().and_then(|g| *g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_tuple_wins_over_labels_and_ambiguous_bare_names_are_rejected() {
        let choices = [
            (r#"["other","same"]"#.to_string(), "right/same".to_string()),
            (r#"["right","same"]"#.to_string(), "right model".to_string()),
        ];
        let pick = |s| DshHost::match_model_option_value(s, &choices);
        assert_eq!(pick("right/same"), Some(choices[1].0.clone()));
        assert_eq!(pick("right:same"), Some(choices[1].0.clone()));
        assert_eq!(pick("same"), None);
        assert_eq!(pick("missing/same"), None);
    }

    #[tokio::test]
    async fn spawn_acp_prompt_rejects_when_host_not_alive_without_leaking_pending() {
        let host = DshHost::new(HostRole::Captain);
        assert!(!host.is_alive());
        let (stdin_tx, _stdin_rx) = mpsc::channel::<String>(8);
        let pending: Arc<PendingMap> = Arc::new(AsyncMutex::new(HashMap::new()));
        let err = host
            .spawn_acp_prompt(
                stdin_tx,
                pending.clone(),
                "cap-1".into(),
                "ext-1".into(),
                "hello".into(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, HostError::HostStopped(_)));
        assert!(pending.lock().await.is_empty());
    }
}
