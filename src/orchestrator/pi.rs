mod native;
use crate::memory::config::ensure_private_dir;
use crate::orchestrator::host::{
    apply_subagent_env_isolation_with_cwd, now_ms, resolve_agent_channel_binary, HarnessHost,
    HostCapabilities, HostConfig, HostError, HostEvent, HostExecutionMode, HostFuture, HostRole,
    HostStartInfo, SessionSpec, SessionStartInfo,
};
use crate::orchestrator::{HarnessKind, SubagentRole};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex as AsyncMutex};
use tokio::time::Instant;

const CAPTAIN_EXCLUDE_TOOLS_CSV: &str = "read,write,edit,bash,powershell,grep,find,ls,codemode,tool_search,list_mcp_resources,list_mcp_resource_templates,read_mcp_resource,mcp__agent_channel_exec__*,mcp__agent-channel-exec__*";
const MEMBER_READ_ONLY_EXCLUDE: &str =
    "write,edit,bash,powershell,codemode,mcp__agent_channel_exec__*,mcp__agent-channel-exec__*";
const READER_TOOLS_CSV: &str =
    "read,grep,find,ls,mcp__agent_channel_exec__bash_status,mcp__agent_channel_exec__bash_output";
const READER_EXCLUDE_TOOLS_CSV: &str = "write,edit,bash,powershell,codemode,tool_search,list_mcp_resources,list_mcp_resource_templates,read_mcp_resource,mcp__agent_channel__*,mcp__agent-channel__*,mcp__mpa_subagent__*,mcp__agent_channel_exec__bash_start,mcp__agent_channel_exec__bash_kill,mcp__agent-channel-exec__bash_start,mcp__agent-channel-exec__bash_kill,*__bash_start,*__bash_kill";
const WORKER_TOOLS_CSV: &str = "read,edit,write,grep,find,ls,mcp__agent_channel_exec__*";
const WORKER_EXCLUDE_TOOLS_CSV: &str = "bash,powershell,codemode,tool_search,list_mcp_resources,list_mcp_resource_templates,read_mcp_resource,mcp__agent_channel__*,mcp__agent-channel__*,mcp__mpa_subagent__*";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PiSessionMeta {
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

struct HeadlessSessionParams<'a> {
    cfg: &'a HostConfig,
    agent_dir: &'a Path,
    session_dir: &'a Path,
    session_id: &'a str,
    subagent_role: Option<SubagentRole>,
    model: Option<&'a str>,
    system_prompt: &'a str,
    prompt: &'a str,
    resume_target: Option<&'a str>,
}

struct MultiplexedHandle {
    pgid: i32,
    stdin_tx: mpsc::Sender<String>,
    pending: Arc<AsyncMutex<HashMap<String, oneshot::Sender<Value>>>>,
    writer_task: tokio::task::JoinHandle<()>,
    reader_task: tokio::task::JoinHandle<()>,
    waiter_task: tokio::task::JoinHandle<()>,
}

struct RpcSessionHandle {
    pgid: i32,
    stdin_tx: mpsc::Sender<String>,
    pending: Arc<AsyncMutex<HashMap<String, oneshot::Sender<Value>>>>,
    external_session_id: Option<String>,
    reader_task: tokio::task::JoinHandle<()>,
    writer_task: tokio::task::JoinHandle<()>,
    waiter_task: tokio::task::JoinHandle<()>,
}

/// Only the prompt sender can register a session. Neither incoming frames
/// nor their timestamps can create a live session or revive a closed one.
#[derive(Default)]
struct ModelActivity(std::sync::Mutex<HashMap<String, Option<Instant>>>);

impl ModelActivity {
    fn begin(&self, session: &str) {
        self.0.lock().unwrap().insert(session.to_owned(), None);
    }

    fn observe(&self, session: &str) {
        if let Some(last) = self.0.lock().unwrap().get_mut(session) {
            *last = Some(Instant::now());
        }
    }

    fn sdk_update(&self, frame: &Value) {
        if frame["type"] == "event"
            && frame["event"] == "model_activity"
            && frame.as_object().is_some_and(|m| m.len() == 3)
        {
            if let Some(id) = frame["session_id"].as_str() {
                self.observe(id);
            }
        }
    }

    fn rpc_update(&self, session: &str, frame: &Value) {
        // Pi's RPC serializer validates the assistant role and omits message.
        // The pipe belongs to this session. Ignore contradictory IDs or roles.
        let event = &frame["assistantMessageEvent"];
        if frame["type"] == "message_update"
            && frame
                .get("message")
                .is_none_or(|m| m["role"] == "assistant")
            && frame.get("session_id").is_none_or(|id| id == session)
            && matches!(
                event["type"].as_str(),
                Some("text_delta" | "thinking_delta" | "toolcall_delta")
            )
            && event["delta"].as_str().is_some_and(|s| !s.is_empty())
        {
            self.observe(session);
        }
    }

    fn end(&self, session: &str) {
        self.0.lock().unwrap().remove(session);
    }

    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    fn last(&self, session: &str) -> Option<Instant> {
        self.0.lock().ok()?.get(session).copied().flatten()
    }
}

pub struct PiHost {
    interactions: super::host::native::Interactions,
    activity: Arc<ModelActivity>,
    role: HostRole,
    events: broadcast::Sender<HostEvent>,
    alive: Arc<AtomicBool>,
    intentional_stop: Arc<AtomicBool>,
    pid: Arc<StdRwLock<Option<u32>>>,
    pgid: Arc<StdRwLock<Option<i32>>>,
    mode: StdRwLock<Option<HostExecutionMode>>,
    probe: super::environment::RunProbe,
    config: AsyncMutex<Option<HostConfig>>,
    agent_dir: StdRwLock<Option<PathBuf>>,
    session_dir: StdRwLock<Option<PathBuf>>,
    multiplexed: AsyncMutex<Option<MultiplexedHandle>>,
    sessions: Arc<AsyncMutex<HashMap<String, PiSessionMeta>>>,
    headless: crate::orchestrator::host::HeadlessFallback,
    rpc_sessions: Arc<AsyncMutex<HashMap<String, RpcSessionHandle>>>,
    req_seq: AtomicU64,
}

impl Drop for PiHost {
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
        if let Ok(mut guard) = self.rpc_sessions.try_lock() {
            for (_, handle) in guard.drain() {
                if handle.pgid > 1 {
                    unsafe {
                        libc::kill(-handle.pgid, libc::SIGTERM);
                    }
                }
                handle.writer_task.abort();
                handle.reader_task.abort();
                handle.waiter_task.abort();
            }
        }
        if let Ok(mut guard) = self.multiplexed.try_lock() {
            if let Some(mx) = guard.take() {
                mx.writer_task.abort();
                mx.reader_task.abort();
                mx.waiter_task.abort();
            }
        }
    }
}

impl PiHost {
    fn tracked_session(cfg: &HostConfig) -> bool {
        ["MPA_SNAPSHOT_RUN", "MPA_VERIFICATION_RUN"]
            .iter()
            .any(|key| cfg.channel_env.get(*key).is_some_and(|v| v == "1"))
    }

    pub fn new(role: HostRole) -> Self {
        let (events, _) = broadcast::channel(512);
        Self {
            role,
            events: events.clone(),
            interactions: Default::default(),
            activity: Default::default(),
            alive: Arc::new(AtomicBool::new(false)),
            intentional_stop: Arc::new(AtomicBool::new(false)),
            pid: Arc::new(StdRwLock::new(None)),
            pgid: Arc::new(StdRwLock::new(None)),
            mode: StdRwLock::new(None),
            probe: super::environment::RunProbe::default(),
            config: AsyncMutex::new(None),
            agent_dir: StdRwLock::new(None),
            session_dir: StdRwLock::new(None),
            multiplexed: AsyncMutex::new(None),
            sessions: Arc::new(AsyncMutex::new(HashMap::new())),
            headless: crate::orchestrator::host::HeadlessFallback::new(events),
            rpc_sessions: Arc::new(AsyncMutex::new(HashMap::new())),
            req_seq: AtomicU64::new(1),
        }
    }

    pub fn role(&self) -> HostRole {
        self.role
    }

    pub fn isolated_agent_dir(&self) -> Option<PathBuf> {
        self.agent_dir.read().ok().and_then(|g| g.clone())
    }

    fn next_req_id(&self) -> String {
        format!("pi-{}", self.req_seq.fetch_add(1, Ordering::Relaxed))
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

    pub(super) fn resolve_node_binary() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("MPA_NODE_BIN").filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if Self::is_executable(&pb) {
                return Some(pb);
            }
            return None;
        }
        Self::find_in_path("node")
    }

    pub(super) fn resolve_pi_binary() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("MPA_PI_BIN").filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if Self::is_executable(&pb) {
                return Some(pb);
            }
            return None;
        }
        if let Some(found) = Self::find_in_path("pi") {
            return Some(found);
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home_dir = PathBuf::from(home);
            for candidate in [
                home_dir.join(".local/bin/pi"),
                home_dir.join(".pi/agent/bin/pi"),
            ] {
                if Self::is_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
        None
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

    pub(super) fn resolve_pi_host_script() -> Option<PathBuf> {
        Self::resolve_plugin_file("MPA_PI_HOST_SCRIPT", "plugins/pi/host.mjs")
    }

    fn resolve_pi_extension_script() -> Option<PathBuf> {
        Self::resolve_plugin_file(
            "MPA_PI_EXTENSION_SCRIPT",
            "plugins/pi/extensions/agent-channel.js",
        )
    }

    pub(super) fn source_agent_dir() -> Option<PathBuf> {
        if let Some(custom) = std::env::var_os("MPA_PI_SOURCE_AGENT_DIR").filter(|v| !v.is_empty())
        {
            return Some(PathBuf::from(custom));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".pi/agent"))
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

    fn prepare_isolated_agent_dir(config: &HostConfig) -> Result<(PathBuf, PathBuf), HostError> {
        let base = config
            .runtime_root()
            .join("runtime")
            .join("pi")
            .join(&config.project)
            .join(&config.agent_id)
            .join(config.role.as_str());
        let agent_dir = base.join("agent");
        let session_dir = base.join("sessions");
        let meta_dir = agent_dir.join("session-meta");

        ensure_private_dir(&base).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&agent_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&session_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&meta_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;

        // Never allow daily mcp.json to exist inside isolated runtime agent_dir.
        let stale_mcp = agent_dir.join("mcp.json");
        if stale_mcp.exists() {
            let _ = fs::remove_file(&stale_mcp);
        }

        if let Some(source) = config.material()? {
            for name in ["auth.json", "models.json"] {
                source.install(name, &agent_dir)?;
            }
            // Only inherit model selection. The SDK must not discover operator
            // extensions, packages or prior daily session paths here.
            let mut defaults = json!({});
            if let Some(bytes) = source.get("settings.json") {
                let original: Value = serde_json::from_slice(bytes)
                    .map_err(|_| HostError::InvalidConfig("invalid_pi_settings".into()))?;
                for key in ["defaultProvider", "defaultModel", "defaultThinkingLevel"] {
                    if let Some(s) = original[key].as_str() {
                        defaults[key] = json!(s);
                    }
                }
            }
            super::sources::write_private(
                &agent_dir,
                "settings.json",
                defaults.to_string().as_bytes(),
            )?;
        } else if let Some(src_dir) = Self::source_agent_dir().filter(|p| p.is_dir()) {
            for fname in ["auth.json", "models.json", "models-store.json"] {
                let src = src_dir.join(fname);
                if src.is_file() {
                    if let Ok(bytes) = fs::read(&src) {
                        Self::write_private_file(&agent_dir.join(fname), &bytes)?;
                    }
                }
            }
            let src_settings = src_dir.join("settings.json");
            if src_settings.is_file() {
                if let Ok(raw) = fs::read_to_string(&src_settings) {
                    let sanitized = if let Ok(mut val) = serde_json::from_str::<Value>(&raw) {
                        if let Some(obj) = val.as_object_mut() {
                            obj.remove("extensions");
                            obj.remove("packages");
                        }
                        serde_json::to_vec_pretty(&val).unwrap_or_else(|_| raw.into_bytes())
                    } else {
                        raw.into_bytes()
                    };
                    Self::write_private_file(&agent_dir.join("settings.json"), &sanitized)?;
                }
            }
        }

        Ok((agent_dir, session_dir))
    }

    fn session_meta_file(agent_dir: &Path, session_id: &str) -> PathBuf {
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
        agent_dir.join("session-meta").join(format!("{safe}.json"))
    }

    fn persist_session_meta(agent_dir: &Path, meta: &PiSessionMeta) {
        if let Ok(bytes) = serde_json::to_vec_pretty(meta) {
            let _ = Self::write_private_file(
                &Self::session_meta_file(agent_dir, &meta.session_id),
                &bytes,
            );
        }
    }

    fn load_session_meta(agent_dir: &Path, session_id: &str) -> Option<PiSessionMeta> {
        let raw = fs::read_to_string(Self::session_meta_file(agent_dir, session_id)).ok()?;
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

    fn resolved_mcp_bin(config: &HostConfig) -> PathBuf {
        let candidate = if config.mcp_bin.file_stem().and_then(|s| s.to_str())
            == Some("agent-channel")
            || config.mcp_bin.is_file()
        {
            config.mcp_bin.clone()
        } else {
            resolve_agent_channel_binary()
        };
        if candidate.is_relative() {
            if let Ok(canon) = fs::canonicalize(&candidate) {
                return canon;
            }
            if candidate.components().count() == 1 {
                if let Some(found) = Self::find_in_path(&candidate.to_string_lossy()) {
                    return fs::canonicalize(&found).unwrap_or(found);
                }
            }
            if let Ok(cwd) = std::env::current_dir() {
                return cwd.join(candidate);
            }
        }
        fs::canonicalize(&candidate).unwrap_or(candidate)
    }

    fn verify_selection(
        &self,
        expected: Option<&str>,
        effort: Option<&str>,
        response: &Value,
    ) -> Result<(), HostError> {
        let id = response["model"].as_str().filter(|s| !s.is_empty());
        let provider = response["provider"].as_str().filter(|s| !s.is_empty());
        let actual = match (provider, id) {
            (Some(p), Some(m)) => Some(format!("{p}/{m}")),
            (_, Some(m)) => Some(m.to_owned()),
            _ => None,
        };
        self.probe
            .session(actual.as_deref(), response["model_version"].as_str());
        let sent = response["sent_effort"].as_str();
        self.probe.sent_effort(HarnessKind::Pi, sent);
        if effort.is_some() && sent != effort {
            // Older bridges may silently ignore an unrecognized field.
            self.probe.reject_effort();
            return Err(HostError::Protocol("host_effort_rejected".into()));
        }
        self.probe
            .checked_effort(HarnessKind::Pi, sent, response["effort"].as_str())?;
        let Some(request) = expected.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        // A provider may also use literal colons in the model ID. Only
        // recognize a shorthand when the SDK applied the very same level.
        let matches_id = |expected: &str| {
            id.is_none_or(|actual| {
                actual == expected
                    || expected
                        .rsplit_once(':')
                        .is_some_and(|(base, level)| base == actual && sent == Some(level))
            })
        };
        let matches = if let Some((p, m)) = request.split_once('/') {
            provider.is_none_or(|v| v == p) && (matches_id(m) || id == Some(request))
        } else {
            matches_id(request)
        };
        if !matches {
            return Err(HostError::Protocol("pi_model_mismatch".into()));
        }
        Ok(())
    }

    fn resolve_model<'a>(
        &self,
        spec_model: Option<&'a str>,
        cfg: &'a HostConfig,
    ) -> Option<&'a str> {
        spec_model.or(match self.role {
            HostRole::Captain => cfg.model.as_deref(),
            HostRole::Subagent => cfg.sub_model.as_deref().or(cfg.model.as_deref()),
        })
    }

    async fn start_multiplexed(
        &self,
        config: &HostConfig,
        agent_dir: &Path,
        session_dir: &Path,
    ) -> Result<HostStartInfo, HostError> {
        let node_bin = Self::resolve_node_binary()
            .ok_or_else(|| HostError::Unavailable("node binary not found on PATH".into()))?;
        let host_script = Self::resolve_pi_host_script()
            .ok_or_else(|| HostError::Unavailable("plugins/pi/host.mjs not found".into()))?;

        let mcp_bin = Self::resolved_mcp_bin(config);
        let mut cmd = Command::new(&node_bin);
        config.isolate_login(&mut cmd, agent_dir);
        cmd.arg(&host_script)
            .current_dir(&config.working_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);

        cmd.env("PI_CODING_AGENT_DIR", agent_dir);
        cmd.env("MPA_ROLE", config.role.as_str());
        cmd.env("AGENT_CHANNEL_BIN", &mcp_bin);
        cmd.env("MPA_STATE_DIR", &config.state_dir);
        if config.source_ref.is_none()
            && std::env::var_os("MPA_PI_SOURCE_AGENT_DIR")
                .filter(|v| !v.is_empty())
                .is_none()
        {
            if let Some(src_dir) = Self::source_agent_dir() {
                cmd.env("MPA_PI_SOURCE_AGENT_DIR", src_dir);
            }
        }
        if config.source_ref.is_some()
            || std::env::var_os("MPA_PI_BIN")
                .filter(|v| !v.is_empty())
                .is_none()
        {
            if let Some(pi_bin) = Self::resolve_pi_binary() {
                cmd.env("MPA_PI_BIN", pi_bin);
            }
        }

        if config.role == HostRole::Subagent {
            let abs_working_dir = fs::canonicalize(&config.working_dir)
                .unwrap_or_else(|_| config.working_dir.clone());
            apply_subagent_env_isolation_with_cwd(
                &mut cmd,
                config.exec_socket.as_deref(),
                &config.agent_id,
                &config.project,
                None,
                Some(&abs_working_dir),
            );
        } else {
            for (k, v) in &config.channel_env {
                cmd.env(k, v);
            }
            cmd.env("MPA_PROJECT_NAME", &config.project);
            if let Some(ref nonce) = config.session_nonce {
                cmd.env("MPA_SESSION_NONCE", nonce);
            }
            if let Some(ref base) = config.daemon_api_base {
                cmd.env("MPA_DAEMON_API_BASE", base);
            }
            if let Some(ref sock) = config.admin_socket {
                cmd.env("MPA_ADMIN_SOCKET", sock);
            }
            if let Some(ref tok) = config.admin_token {
                cmd.env("MPA_ADMIN_TOKEN", tok);
            }
        }

        config.restrict_service_env(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| HostError::SpawnFailed(format!("failed to spawn node host.mjs: {e}")))?;
        let pid = child
            .id()
            .ok_or_else(|| HostError::SpawnFailed("node host.mjs exited immediately".into()))?;
        let pgid = i32::try_from(pid).unwrap_or(-1);

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HostError::SpawnFailed("node host.mjs missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HostError::SpawnFailed("node host.mjs missing stdout".into()))?;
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

        let mut out_lines = BufReader::new(stdout).lines();
        let ready_line =
            match tokio::time::timeout(Duration::from_secs(15), out_lines.next_line()).await {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => {
                    Self::kill_pgid(pgid).await;
                    let _ = child.wait().await;
                    return Err(HostError::SpawnFailed(format!("pi host stdout error: {e}")));
                }
                Err(_) => {
                    Self::kill_pgid(pgid).await;
                    let _ = child.wait().await;
                    return Err(HostError::SpawnFailed(
                        "timed out waiting for pi host ready".into(),
                    ));
                }
            };

        let Some(first_line) = ready_line else {
            let _ = child.wait().await;
            Self::kill_pgid(pgid).await;
            let err_tail = stderr_tail.lock().await.clone();
            return Err(HostError::Unavailable(format!(
                "pi host exited before ready: {err_tail}"
            )));
        };

        let first_val: Value = match serde_json::from_str(&first_line) {
            Ok(val) => val,
            Err(e) => {
                Self::kill_pgid(pgid).await;
                let _ = child.wait().await;
                return Err(HostError::Protocol(format!(
                    "invalid pi host ready line '{first_line}': {e}"
                )));
            }
        };
        match first_val["type"].as_str() {
            Some("ready") => {}
            Some("startup_error") => {
                let msg = first_val["error"]
                    .as_str()
                    .unwrap_or("pi_sdk_unavailable")
                    .to_owned();
                let _ = child.wait().await;
                Self::kill_pgid(pgid).await;
                if msg.contains("pi_sdk_unavailable") {
                    return Err(HostError::Unavailable(msg));
                }
                return Err(HostError::SpawnFailed(msg));
            }
            other => {
                let _ = child.wait().await;
                Self::kill_pgid(pgid).await;
                return Err(HostError::Protocol(format!(
                    "unexpected pi host startup message type {other:?}: {first_line}"
                )));
            }
        }

        let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(128);
        let pending: Arc<AsyncMutex<HashMap<String, oneshot::Sender<Value>>>> =
            Arc::new(AsyncMutex::new(HashMap::new()));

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
        let sessions_ref = self.sessions.clone();
        let interactions = self.interactions.clone();
        let activity = self.activity.clone();
        let ui_tx = stdin_tx.clone();
        let agent_dir_buf = agent_dir.to_path_buf();
        let reader_task = tokio::spawn(async move {
            while let Ok(Some(line)) = out_lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                match val["type"].as_str() {
                    Some("ui_request" | "ui_cancel") => {
                        native::route(&interactions, &val, &ui_tx);
                    }
                    Some("response") => {
                        if let Some(id) = val["id"].as_str() {
                            if let Some(tx) = pending_reader.lock().await.remove(id) {
                                let _ = tx.send(val);
                            }
                        }
                    }
                    Some("event") => {
                        let ev_name = val["event"].as_str().unwrap_or("");
                        let sid = val["session_id"].as_str().unwrap_or("").to_owned();
                        match ev_name {
                            "model_activity" => activity.sdk_update(&val),
                            "heartbeat" => {
                                let ts = val["timestamp_ms"].as_i64().unwrap_or_else(now_ms);
                                let _ = events.send(HostEvent::Heartbeat {
                                    session_id: sid,
                                    timestamp_ms: ts,
                                });
                            }
                            "delta" => {
                                let text = val["text"].as_str().unwrap_or("").to_owned();
                                let _ = events.send(HostEvent::Delta {
                                    session_id: sid,
                                    text,
                                });
                            }
                            "tool_result" | "tool_execution_end" => {
                                if let Some(step) = super::turn_memory::tool_update(
                                    &sid,
                                    &val,
                                    val["tool_name"].as_str(),
                                ) {
                                    let _ = events.send(step);
                                }
                            }
                            "tool_call" => {
                                let tool_name = val["tool_name"].as_str().unwrap_or("").to_owned();
                                let _ = events.send(HostEvent::ToolCall {
                                    call_id: super::turn_memory::call_id(&val),
                                    session_id: sid,
                                    tool_name,
                                });
                            }
                            "completed" => {
                                activity.end(&sid);
                                interactions.close(&sid);
                                let output = val["output"].as_str().unwrap_or("").to_owned();
                                let external_session_id =
                                    val["external_session_id"].as_str().map(str::to_owned);
                                if let Some(ref ext) = external_session_id {
                                    if let Some(meta) = sessions_ref.lock().await.get_mut(&sid) {
                                        meta.external_session_id = Some(ext.clone());
                                        Self::persist_session_meta(&agent_dir_buf, meta);
                                    }
                                }
                                let _ = events.send(HostEvent::Completed {
                                    session_id: sid,
                                    output,
                                    external_session_id,
                                });
                            }
                            "failed" => {
                                activity.end(&sid);
                                interactions.close(&sid);
                                let error = val["error"]
                                    .as_str()
                                    .unwrap_or("pi session failed")
                                    .to_owned();
                                let recoverable = val["recoverable"].as_bool().unwrap_or(true);
                                let _ = events.send(HostEvent::Failed {
                                    session_id: sid,
                                    error,
                                    recoverable,
                                });
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            activity.clear();
            pending_reader.lock().await.clear();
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
            pending_exit.lock().await.clear();
            if !stop_flag.load(Ordering::SeqCst) {
                Self::kill_pgid(pgid).await;
                pending_exit.lock().await.clear();
                let code = status.as_ref().ok().and_then(|s| s.code());
                let err_detail = stderr_exit.lock().await.clone();
                let error = match status {
                    Ok(s) if s.success() => {
                        if err_detail.is_empty() {
                            Some("pi host exited unexpectedly".into())
                        } else {
                            Some(err_detail)
                        }
                    }
                    Ok(s) => Some(if err_detail.is_empty() {
                        format!("pi host exited with status {s}")
                    } else {
                        err_detail
                    }),
                    Err(e) => Some(format!("pi host wait failed: {e}")),
                };
                let _ = events_exit.send(HostEvent::HostExited { code, error });
            }
        });

        let handle = MultiplexedHandle {
            pgid,
            stdin_tx: stdin_tx.clone(),
            pending: pending.clone(),
            writer_task,
            reader_task,
            waiter_task,
        };
        *self.multiplexed.lock().await = Some(handle);
        if self.alive.load(Ordering::SeqCst) {
            if let Ok(mut g) = self.pid.write() {
                *g = Some(pid);
            }
            if let Ok(mut g) = self.pgid.write() {
                *g = Some(pgid);
            }
        }

        let init_payload = json!({
            "id": self.next_req_id(),
            "type": "init",
            "role": config.role.as_str(),
            "agent_id": config.agent_id,
            "project": config.project,
            "working_dir": config.working_dir,
            "agent_dir": agent_dir,
            "session_dir": session_dir,
            "model": config.model,
            "sub_model": config.sub_model,
            "mcp_bin": mcp_bin,
            "state_dir": config.state_dir,
            "exec_socket": config.exec_socket,
            "session_nonce": config.session_nonce,
            "daemon_api_base": config.daemon_api_base,
            "admin_socket": config.admin_socket,
            "admin_token": config.admin_token,
            "channel_env": config.channel_env,
        });

        match self
            .send_mx_command(&stdin_tx, &pending, init_payload, Duration::from_secs(15))
            .await
        {
            Ok(reply) => {
                self.probe.initialize(HarnessKind::Pi, &reply);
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
                if let Some(mx) = self.multiplexed.lock().await.take() {
                    Self::kill_pgid(mx.pgid).await;
                    super::host::stop_transport_tasks([
                        mx.writer_task,
                        mx.reader_task,
                        mx.waiter_task,
                    ])
                    .await;
                }
                if let Ok(mut g) = self.pid.write() {
                    *g = None;
                }
                if let Ok(mut g) = self.pgid.write() {
                    *g = None;
                }
                self.intentional_stop.store(false, Ordering::SeqCst);
                Err(err)
            }
        }
    }

    async fn send_mx_command(
        &self,
        stdin_tx: &mpsc::Sender<String>,
        pending: &AsyncMutex<HashMap<String, oneshot::Sender<Value>>>,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        let req_id = payload["id"]
            .as_str()
            .ok_or_else(|| HostError::Protocol("missing command id".into()))?
            .to_owned();
        let line = serde_json::to_string(&payload)
            .map_err(|e| HostError::Protocol(format!("serialize command failed: {e}")))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut map = pending.lock().await;
            if !self.alive.load(Ordering::SeqCst) {
                return Err(HostError::HostStopped(
                    "pi host exited before sending command".into(),
                ));
            }
            map.insert(req_id.clone(), tx);
        }

        if stdin_tx.send(line).await.is_err() {
            pending.lock().await.remove(&req_id);
            return Err(HostError::HostStopped(
                "pi host stdin closed while sending command".into(),
            ));
        }

        let resp = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(val)) => val,
            Ok(Err(_)) => {
                return Err(HostError::HostStopped(
                    "pi host closed before replying".into(),
                ));
            }
            Err(_) => {
                pending.lock().await.remove(&req_id);
                return Err(HostError::Protocol(format!(
                    "timed out waiting for pi host response to {req_id}"
                )));
            }
        };

        if resp["ok"].as_bool() == Some(true) {
            Ok(resp)
        } else {
            let err_msg = resp["error"]
                .as_str()
                .unwrap_or("pi host command failed")
                .to_owned();
            if err_msg == "host_effort_mismatch" {
                let sent = resp["sent_effort"].as_str();
                self.probe.sent_effort(HarnessKind::Pi, sent);
                self.probe
                    .checked_effort(HarnessKind::Pi, sent, resp["effort"].as_str())?;
            }
            if err_msg.starts_with("host_effort_") || err_msg == "pi_effort_conflict" {
                self.probe.reject_effort();
            }
            if err_msg.contains("invalid_session_nonce") {
                Err(HostError::SpawnFailed(err_msg))
            } else if err_msg.contains("pi_sdk_unavailable") {
                Err(HostError::Unavailable(err_msg))
            } else {
                Err(HostError::ExecutionFailed(err_msg))
            }
        }
    }

    fn build_headless_tool_args(
        role: HostRole,
        subagent_role: Option<SubagentRole>,
    ) -> Vec<String> {
        match role {
            HostRole::Captain => vec![
                "--no-builtin-tools".into(),
                "--exclude-tools".into(),
                CAPTAIN_EXCLUDE_TOOLS_CSV.into(),
            ],
            HostRole::Subagent => match subagent_role.unwrap_or(SubagentRole::Reader) {
                SubagentRole::Reader | SubagentRole::Reviewer => vec![
                    "--tools".into(),
                    READER_TOOLS_CSV.into(),
                    "--exclude-tools".into(),
                    READER_EXCLUDE_TOOLS_CSV.into(),
                ],
                SubagentRole::Worker => vec![
                    "--tools".into(),
                    WORKER_TOOLS_CSV.into(),
                    "--exclude-tools".into(),
                    WORKER_EXCLUDE_TOOLS_CSV.into(),
                ],
            },
        }
    }

    fn build_headless_extra_env(
        &self,
        cfg: &HostConfig,
        agent_dir: &Path,
        session_id: &str,
        subagent_role: Option<SubagentRole>,
    ) -> Vec<(String, String)> {
        let mut env = vec![
            (
                "PI_CODING_AGENT_DIR".into(),
                agent_dir.display().to_string(),
            ),
            ("MPA_ROLE".into(), self.role.as_str().into()),
            (
                "AGENT_CHANNEL_BIN".into(),
                Self::resolved_mcp_bin(cfg).display().to_string(),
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
        } else {
            env.push(("MPA_PROJECT_NAME".into(), cfg.project.clone()));
            env.push(("MPA_SESSION_ID".into(), session_id.to_owned()));
        }
        env
    }

    async fn try_start_headless_rpc(
        &self,
        params: HeadlessSessionParams<'_>,
    ) -> Result<Option<String>, HostError> {
        let HeadlessSessionParams {
            cfg,
            agent_dir,
            session_dir,
            session_id,
            subagent_role,
            model,
            system_prompt,
            prompt,
            resume_target,
        } = params;
        if std::env::var("MPA_PI_HEADLESS_MODE")
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("json"))
        {
            return Err(HostError::Unavailable("forced json headless mode".into()));
        }
        let pi_bin = Self::resolve_pi_binary()
            .ok_or_else(|| HostError::Unavailable("pi binary not found".into()))?;
        let ext_path = Self::resolve_pi_extension_script().ok_or_else(|| {
            HostError::Unavailable("plugins/pi/extensions/agent-channel.js not found".into())
        })?;

        let mut args = vec![
            "--agent-dir".to_owned(),
            agent_dir.display().to_string(),
            "--mode".to_owned(),
            "rpc".to_owned(),
            "--no-approve".to_owned(),
            "-e".to_owned(),
            ext_path.display().to_string(),
        ];
        if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
            args.push("--model".into());
            args.push(m.to_owned());
        }
        if let Some(ext) = resume_target.filter(|s| !s.trim().is_empty()) {
            args.push("--session".into());
            args.push(ext.to_owned());
        } else {
            args.push("--session-dir".into());
            args.push(session_dir.display().to_string());
        }
        if !system_prompt.trim().is_empty() {
            args.push("--append-system-prompt".into());
            args.push(system_prompt.to_owned());
        }
        if cfg.excerpt_only() {
            args.push("--no-builtin-tools".into());
        } else if cfg.source_read_only() && cfg.native_member() {
            args.extend([
                "--exclude-tools".to_owned(),
                MEMBER_READ_ONLY_EXCLUDE.to_owned(),
            ]);
        } else if !cfg.native_member() {
            args.extend(Self::build_headless_tool_args(self.role, subagent_role));
        }

        let mut cmd = Command::new(&pi_bin);
        cmd.args(&args)
            .current_dir(&cfg.working_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);

        if self.role == HostRole::Subagent {
            let abs_working_dir =
                fs::canonicalize(&cfg.working_dir).unwrap_or_else(|_| cfg.working_dir.clone());
            apply_subagent_env_isolation_with_cwd(
                &mut cmd,
                cfg.exec_socket.as_deref(),
                &cfg.agent_id,
                &cfg.project,
                Some(session_id),
                Some(&abs_working_dir),
            );
        } else {
            for (k, v) in &cfg.channel_env {
                cmd.env(k, v);
            }
            if let Some(ref nonce) = cfg.session_nonce {
                cmd.env("MPA_SESSION_NONCE", nonce);
            }
            if let Some(ref base) = cfg.daemon_api_base {
                cmd.env("MPA_DAEMON_API_BASE", base);
            }
            if let Some(ref sock) = cfg.admin_socket {
                cmd.env("MPA_ADMIN_SOCKET", sock);
            }
            if let Some(ref tok) = cfg.admin_token {
                cmd.env("MPA_ADMIN_TOKEN", tok);
            }
        }
        for (k, v) in self.build_headless_extra_env(cfg, agent_dir, session_id, subagent_role) {
            cmd.env(k, v);
        }

        if cfg.excerpt_only() {
            cfg.restrict_service_env(&mut cmd);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| HostError::SpawnFailed(format!("pi --mode rpc spawn failed: {e}")))?;
        let pid = child
            .id()
            .ok_or_else(|| HostError::Unavailable("pi --mode rpc exited immediately".into()))?;
        let pgid = i32::try_from(pid).unwrap_or(-1);

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| HostError::Unavailable("pi rpc missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HostError::Unavailable("pi rpc missing stdout".into()))?;
        let stderr = child.stderr.take();

        let stderr_buf = Arc::new(AsyncMutex::new(String::new()));
        if let Some(err_s) = stderr {
            let err_clone = stderr_buf.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err_s).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut guard = err_clone.lock().await;
                    if guard.len() > 4096 {
                        let mut cut = guard.len() - 2048;
                        while cut < guard.len() && !guard.is_char_boundary(cut) {
                            cut += 1;
                        }
                        let keep = guard.split_off(cut);
                        *guard = keep;
                    }
                    if !guard.is_empty() {
                        guard.push('\n');
                    }
                    guard.push_str(&line);
                }
            });
        }

        let get_state_id = self.next_req_id();
        let get_state_req = json!({ "id": get_state_id, "type": "get_state" }).to_string();
        if stdin.write_all(get_state_req.as_bytes()).await.is_err()
            || stdin.write_all(b"\n").await.is_err()
            || stdin.flush().await.is_err()
        {
            let _ = child.wait().await;
            Self::kill_pgid(pgid).await;
            let err_txt = stderr_buf.lock().await.clone();
            if err_txt.contains("invalid_session_nonce") {
                return Err(HostError::SpawnFailed(err_txt));
            }
            return Err(HostError::Unavailable(format!(
                "pi --mode rpc stdin closed: {err_txt}"
            )));
        }

        let mut lines = BufReader::new(stdout).lines();
        let mut ext_session_id = resume_target.map(str::to_owned);
        let probe_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = probe_deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                let _ = child.kill().await;
                Self::kill_pgid(pgid).await;
                return Err(HostError::Unavailable(
                    "timed out waiting for pi --mode rpc get_state".into(),
                ));
            }
            match tokio::time::timeout(remaining, lines.next_line()).await {
                Ok(Ok(Some(line))) => {
                    let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if let Some(cancel) = native::cli_cancel(&val) {
                        let _ = tokio::time::timeout_at(
                            probe_deadline,
                            stdin.write_all(cancel.as_bytes()),
                        )
                        .await;
                        continue;
                    }
                    if val["type"].as_str() == Some("response")
                        && val["id"].as_str() == Some(get_state_id.as_str())
                    {
                        if val["success"].as_bool() == Some(true) {
                            ext_session_id = val["data"]["sessionFile"]
                                .as_str()
                                .or_else(|| val["data"]["sessionId"].as_str())
                                .map(str::to_owned)
                                .or(ext_session_id);
                            break;
                        }
                        let msg = val["error"].as_str().unwrap_or("rpc get_state failed");
                        let _ = child.kill().await;
                        Self::kill_pgid(pgid).await;
                        if msg.contains("invalid_session_nonce") {
                            return Err(HostError::SpawnFailed(msg.to_owned()));
                        }
                        return Err(HostError::Unavailable(msg.to_owned()));
                    }
                }
                Ok(Ok(None)) | Ok(Err(_)) => {
                    let _ = child.wait().await;
                    Self::kill_pgid(pgid).await;
                    let err_txt = stderr_buf.lock().await.clone();
                    if err_txt.contains("invalid_session_nonce") {
                        return Err(HostError::SpawnFailed(err_txt));
                    }
                    return Err(HostError::Unavailable(format!(
                        "pi --mode rpc exited before get_state: {err_txt}"
                    )));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    Self::kill_pgid(pgid).await;
                    return Err(HostError::Unavailable(
                        "timed out waiting for pi --mode rpc get_state".into(),
                    ));
                }
            }
        }

        let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(64);
        let pending: Arc<AsyncMutex<HashMap<String, oneshot::Sender<Value>>>> =
            Arc::new(AsyncMutex::new(HashMap::new()));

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
        let sid = session_id.to_owned();
        let pending_reader = pending.clone();
        let cli_reply = stdin_tx.clone();
        let ext_for_reader = ext_session_id.clone();
        let activity = self.activity.clone();
        let sessions_ref = self.sessions.clone();
        let agent_dir_buf = agent_dir.to_path_buf();
        let reader_task = tokio::spawn(async move {
            let mut turn_text = String::new();
            let mut last_stop_reason: Option<String> = None;
            let mut last_error_msg: Option<String> = None;
            let mut current_ext = ext_for_reader;
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                match val["type"].as_str() {
                    Some("response") => {
                        if let Some(id) = val["id"].as_str() {
                            if let Some(tx) = pending_reader.lock().await.remove(id) {
                                let _ = tx.send(val);
                            }
                        }
                    }
                    Some("extension_ui_request") => {
                        if let Some(cancel) = native::cli_cancel(&val) {
                            let _ = cli_reply.try_send(cancel.trim_end().to_owned());
                            let _ = events.send(HostEvent::ToolUpdate {
                                session_id: sid.clone(),
                                tool_name: "pi_ui".into(),
                                call_id: None,
                                status: "cancelled".into(),
                                observation: "pi_cli_ui_unavailable".into(),
                            });
                        }
                    }
                    Some("agent_start") | Some("turn_start") | Some("turn_end") => {
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid.clone(),
                            timestamp_ms: now_ms(),
                        });
                    }
                    Some("message_update") => {
                        activity.rpc_update(&sid, &val);
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid.clone(),
                            timestamp_ms: now_ms(),
                        });
                        if val["assistantMessageEvent"]["type"].as_str() == Some("text_delta") {
                            if let Some(delta) = val["assistantMessageEvent"]["delta"].as_str() {
                                if !delta.is_empty() {
                                    turn_text.push_str(delta);
                                    let _ = events.send(HostEvent::Delta {
                                        session_id: sid.clone(),
                                        text: delta.to_owned(),
                                    });
                                }
                            }
                        }
                    }
                    Some("message_end") => {
                        if val["message"]["role"].as_str() == Some("assistant") {
                            last_stop_reason =
                                val["message"]["stopReason"].as_str().map(str::to_owned);
                            last_error_msg =
                                val["message"]["errorMessage"].as_str().map(str::to_owned);
                            if turn_text.is_empty() {
                                if let Some(arr) = val["message"]["content"].as_array() {
                                    for item in arr {
                                        if item["type"].as_str() == Some("text") {
                                            if let Some(t) = item["text"].as_str() {
                                                turn_text.push_str(t);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Some("tool_execution_end") => {
                        if let Some(step) = super::turn_memory::tool_update(&sid, &val, None) {
                            let _ = events.send(step);
                        }
                    }
                    Some("tool_execution_start") => {
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid.clone(),
                            timestamp_ms: now_ms(),
                        });
                        let tool_name = val["toolName"].as_str().unwrap_or("").to_owned();
                        let _ = events.send(HostEvent::ToolCall {
                            call_id: super::turn_memory::call_id(&val),
                            session_id: sid.clone(),
                            tool_name,
                        });
                    }
                    Some("agent_settled") => {
                        activity.end(&sid);
                        let aborted = val["aborted"].as_bool().unwrap_or(false);
                        if aborted || last_stop_reason.as_deref() == Some("aborted") {
                            let _ = events.send(HostEvent::Failed {
                                session_id: sid.clone(),
                                error: last_error_msg
                                    .take()
                                    .unwrap_or_else(|| "pi rpc turn aborted".into()),
                                recoverable: false,
                            });
                        } else if last_stop_reason.as_deref() == Some("error") {
                            let _ = events.send(HostEvent::Failed {
                                session_id: sid.clone(),
                                error: last_error_msg
                                    .take()
                                    .unwrap_or_else(|| "pi rpc turn failed".into()),
                                recoverable: true,
                            });
                        } else {
                            if let Some(ref ext) = current_ext {
                                if let Some(meta) = sessions_ref.lock().await.get_mut(&sid) {
                                    meta.external_session_id = Some(ext.clone());
                                    Self::persist_session_meta(&agent_dir_buf, meta);
                                }
                            }
                            let _ = events.send(HostEvent::Completed {
                                session_id: sid.clone(),
                                output: std::mem::take(&mut turn_text),
                                external_session_id: current_ext.clone(),
                            });
                        }
                        turn_text.clear();
                        last_stop_reason = None;
                        last_error_msg = None;
                    }
                    Some("session_header") => {
                        if let Some(sf) = val["id"].as_str() {
                            if current_ext.is_none() {
                                current_ext = Some(sf.to_owned());
                            }
                        }
                    }
                    _ => {}
                }
            }
            activity.end(&sid);
        });

        let rpc_sessions_ref = self.rpc_sessions.clone();
        let sid_wait = session_id.to_owned();
        let waiter_task = tokio::spawn(async move {
            let _ = child.wait().await;
            rpc_sessions_ref.lock().await.remove(&sid_wait);
        });

        self.rpc_sessions.lock().await.insert(
            session_id.to_owned(),
            RpcSessionHandle {
                pgid,
                stdin_tx: stdin_tx.clone(),
                pending: pending.clone(),
                external_session_id: ext_session_id.clone(),
                reader_task,
                writer_task,
                waiter_task,
            },
        );

        // Disposable snapshot and Git verification workspaces each have
        // a single RPC process group to confirm before collecting results.
        if Self::tracked_session(cfg) {
            if let Ok(mut active) = self.pid.write() {
                *active = Some(pid);
            }
        }

        if !prompt.trim().is_empty() {
            self.send_rpc_prompt(session_id, &stdin_tx, &pending, prompt)
                .await?;
        }

        Ok(ext_session_id)
    }

    async fn send_rpc_prompt(
        &self,
        session_id: &str,
        stdin_tx: &mpsc::Sender<String>,
        pending: &AsyncMutex<HashMap<String, oneshot::Sender<Value>>>,
        prompt: &str,
    ) -> Result<(), HostError> {
        let req_id = self.next_req_id();
        let line = json!({
            "id": req_id,
            "type": "prompt",
            "message": prompt,
            "streamingBehavior": "followUp",
        })
        .to_string();
        let (tx, rx) = oneshot::channel();
        pending.lock().await.insert(req_id.clone(), tx);
        self.activity.begin(session_id);
        if stdin_tx.send(line).await.is_err() {
            self.activity.end(session_id);
            pending.lock().await.remove(&req_id);
            return Err(HostError::HostStopped("pi rpc stdin closed".into()));
        }
        match tokio::time::timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(resp)) => {
                if resp["success"].as_bool() == Some(false) {
                    self.activity.end(session_id);
                    let msg = resp["error"].as_str().unwrap_or("pi rpc prompt error");
                    return Err(HostError::ExecutionFailed(msg.to_owned()));
                }
                Ok(())
            }
            Ok(Err(_)) => {
                self.activity.end(session_id);
                Err(HostError::HostStopped(
                    "pi rpc closed while dispatching prompt".into(),
                ))
            }
            Err(_) => {
                pending.lock().await.remove(&req_id);
                Ok(())
            }
        }
    }

    async fn spawn_headless_json_session(
        &self,
        params: HeadlessSessionParams<'_>,
    ) -> Result<String, HostError> {
        let HeadlessSessionParams {
            cfg,
            agent_dir,
            session_dir,
            session_id,
            subagent_role,
            model,
            system_prompt,
            prompt,
            resume_target,
        } = params;
        let pi_bin = Self::resolve_pi_binary()
            .ok_or_else(|| HostError::Unavailable("pi binary not found".into()))?;
        let ext_path = Self::resolve_pi_extension_script().ok_or_else(|| {
            HostError::Unavailable("plugins/pi/extensions/agent-channel.js not found".into())
        })?;

        let session_file = resume_target
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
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
                session_dir
                    .join(format!("{safe}.jsonl"))
                    .display()
                    .to_string()
            });

        let mut args = vec![
            "--agent-dir".to_owned(),
            agent_dir.display().to_string(),
            "--mode".to_owned(),
            "json".to_owned(),
            "--session".to_owned(),
            session_file.clone(),
            "--no-approve".to_owned(),
            "-e".to_owned(),
            ext_path.display().to_string(),
        ];
        if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
            args.push("--model".into());
            args.push(m.to_owned());
        }
        if !system_prompt.trim().is_empty() {
            args.push("--append-system-prompt".into());
            args.push(system_prompt.to_owned());
        }
        if cfg.excerpt_only() {
            args.push("--no-builtin-tools".into());
        } else if cfg.source_read_only() && cfg.native_member() {
            args.extend([
                "--exclude-tools".to_owned(),
                MEMBER_READ_ONLY_EXCLUDE.to_owned(),
            ]);
        } else if !cfg.native_member() {
            args.extend(Self::build_headless_tool_args(self.role, subagent_role));
        }
        args.push("-p".into());
        if prompt.starts_with('-') {
            args.push("--".into());
        }
        args.push(prompt.to_owned());

        let extra_env = self.build_headless_extra_env(cfg, agent_dir, session_id, subagent_role);
        self.headless
            .spawn_session_process(cfg, session_id, &pi_bin, &args, &extra_env, None)
            .await?;

        Ok(session_file)
    }
}

impl HarnessHost for PiHost {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Pi
    }

    fn runtime_probe(&self) -> Option<&super::environment::RunProbe> {
        Some(&self.probe)
    }

    fn last_model_activity(&self, session_id: &str) -> Option<Instant> {
        self.activity.last(session_id)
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
                    "PiHost role mismatch: host is {}, config is {}",
                    self.role.as_str(),
                    config.role.as_str()
                )));
            }

            self.stop_host().await?;
            self.probe.reset();
            self.intentional_stop.store(false, Ordering::SeqCst);

            let (agent_dir, session_dir) = Self::prepare_isolated_agent_dir(config)?;
            if let Ok(mut g) = self.agent_dir.write() {
                *g = Some(agent_dir.clone());
            }
            if let Ok(mut g) = self.session_dir.write() {
                *g = Some(session_dir.clone());
            }
            *self.config.lock().await = Some(config.clone());

            if !Self::is_force_headless() {
                match self
                    .start_multiplexed(config, &agent_dir, &session_dir)
                    .await
                {
                    Ok(info) => return Ok(info),
                    Err(HostError::Unavailable(reason)) => {
                        if Self::resolve_pi_binary().is_none() {
                            return Err(HostError::Unavailable(format!(
                                "pi multiplexed SDK unavailable ({reason}) and no pi CLI binary found"
                            )));
                        }
                    }
                    Err(err) => return Err(err),
                }
            }

            config.check_fallback()?;
            if Self::resolve_pi_binary().is_none() {
                return Err(HostError::Unavailable(
                    "pi CLI binary not found for HeadlessFallback".into(),
                ));
            }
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
                return Err(HostError::HostStopped("pi host is not running".into()));
            }
            if spec.role != self.role {
                return Err(HostError::InvalidConfig(format!(
                    "session role {} does not match PiHost role {}",
                    spec.role.as_str(),
                    self.role.as_str()
                )));
            }
            let cfg = self
                .config
                .lock()
                .await
                .clone()
                .ok_or_else(|| HostError::HostStopped("pi host config missing".into()))?;
            let agent_dir = self
                .isolated_agent_dir()
                .ok_or_else(|| HostError::HostStopped("pi isolated agent_dir missing".into()))?;
            let session_dir = self
                .session_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .ok_or_else(|| HostError::HostStopped("pi session_dir missing".into()))?;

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
                    let guard = self.multiplexed.lock().await;
                    let mx = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("pi multiplexed host gone".into()))?;
                    (mx.stdin_tx.clone(), mx.pending.clone())
                };
                let payload = json!({
                    "id": self.next_req_id(),
                    "type": "start_session",
                    "interactive":self.interactions.active(&spec.session_id),
                    "session_id": spec.session_id,
                    "role": spec.role.as_str(),
                    "subagent_role": spec.subagent_role.map(|r| r.as_str()),
                    "model": resolved_model,
                    "effort": effort,
                    "system_prompt": spec.system_prompt,
                    "initial_prompt": "",
                    "working_dir": spec.working_dir,
                    "resume_from": spec.resume_from,
                });
                // The bridge may have replaced the session even if verification fails.
                // Keep persisted metadata for retry, but only route to a checked session.
                self.sessions.lock().await.remove(&spec.session_id);
                self.activity.end(&spec.session_id);
                let resp = self
                    .send_mx_command(&stdin_tx, &pending, payload, Duration::from_secs(30))
                    .await?;
                self.verify_selection(resolved_model.as_deref(), effort.as_deref(), &resp)?;
                let ext_id = resp["external_session_id"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| spec.resume_from.clone());
                let meta = PiSessionMeta {
                    effort: effort.clone(),
                    session_id: spec.session_id.clone(),
                    role: spec.role,
                    subagent_role: spec.subagent_role,
                    model: resolved_model,
                    system_prompt: spec.system_prompt.clone(),
                    working_dir: spec.working_dir.clone(),
                    external_session_id: ext_id.clone(),
                };
                Self::persist_session_meta(&agent_dir, &meta);
                self.sessions
                    .lock()
                    .await
                    .insert(spec.session_id.clone(), meta);
                if !spec.initial_prompt.trim().is_empty() {
                    self.send_prompt(&spec.session_id, &spec.initial_prompt)
                        .await?;
                }
                return Ok(SessionStartInfo {
                    session_id: spec.session_id.clone(),
                    external_session_id: ext_id,
                });
            }

            if effort.is_some() {
                self.probe.reject_effort();
                return Err(HostError::Unavailable(
                    "host_effort_requires_managed_session".into(),
                ));
            }

            // HeadlessFallback
            let ext_id = match self
                .try_start_headless_rpc(HeadlessSessionParams {
                    cfg: &cfg,
                    agent_dir: &agent_dir,
                    session_dir: &session_dir,
                    session_id: &spec.session_id,
                    subagent_role: spec.subagent_role,
                    model: resolved_model.as_deref(),
                    system_prompt: &spec.system_prompt,
                    prompt: &spec.initial_prompt,
                    resume_target: spec.resume_from.as_deref(),
                })
                .await
            {
                Ok(ext) => ext,
                Err(e) if Self::tracked_session(&cfg) => return Err(e),
                Err(HostError::Unavailable(_)) => {
                    let sf = self
                        .spawn_headless_json_session(HeadlessSessionParams {
                            cfg: &cfg,
                            agent_dir: &agent_dir,
                            session_dir: &session_dir,
                            session_id: &spec.session_id,
                            subagent_role: spec.subagent_role,
                            model: resolved_model.as_deref(),
                            system_prompt: &spec.system_prompt,
                            prompt: &spec.initial_prompt,
                            resume_target: spec.resume_from.as_deref(),
                        })
                        .await?;
                    Some(sf)
                }
                Err(e) => return Err(e),
            };

            let meta = PiSessionMeta {
                effort: effort.clone(),
                session_id: spec.session_id.clone(),
                role: spec.role,
                subagent_role: spec.subagent_role,
                model: resolved_model,
                system_prompt: spec.system_prompt.clone(),
                working_dir: spec.working_dir.clone(),
                external_session_id: ext_id.clone(),
            };
            Self::persist_session_meta(&agent_dir, &meta);
            self.sessions
                .lock()
                .await
                .insert(spec.session_id.clone(), meta);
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
                return Err(HostError::HostStopped("pi host is not running".into()));
            }
            let cfg = self
                .config
                .lock()
                .await
                .clone()
                .ok_or_else(|| HostError::HostStopped("pi host config missing".into()))?;
            let agent_dir = self
                .isolated_agent_dir()
                .ok_or_else(|| HostError::HostStopped("pi isolated agent_dir missing".into()))?;
            let session_dir = self
                .session_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .ok_or_else(|| HostError::HostStopped("pi session_dir missing".into()))?;

            let cached_meta = {
                let guard = self.sessions.lock().await;
                guard.get(session_id).cloned()
            }
            .or_else(|| Self::load_session_meta(&agent_dir, session_id));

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
            let effective_ext = external_id.map(str::to_owned).or_else(|| {
                cached_meta
                    .as_ref()
                    .and_then(|m| m.external_session_id.clone())
            });

            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.multiplexed.lock().await;
                    let mx = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("pi multiplexed host gone".into()))?;
                    (mx.stdin_tx.clone(), mx.pending.clone())
                };
                let expected = cached_meta
                    .as_ref()
                    .and_then(|m| m.model.as_deref())
                    .or_else(|| self.resolve_model(None, &cfg));
                let payload = json!({
                    "id": self.next_req_id(),
                    "type": "resume_session",
                    "session_id": session_id,
                    "external_id": effective_ext,
                    "role": cached_meta.as_ref().map(|m| m.role.as_str()).unwrap_or(self.role.as_str()),
                    "subagent_role": cached_meta.as_ref().and_then(|m| m.subagent_role).map(|r| r.as_str()),
                    "model": expected,
                    "effort": effort,
                    "system_prompt": cached_meta.as_ref().map(|m| m.system_prompt.clone()).unwrap_or_default(),
                    "working_dir": cached_meta.as_ref().map(|m| m.working_dir.clone()).unwrap_or_else(|| cfg.working_dir.clone()),
                    "prompt": "",
                });
                // The bridge may have replaced the session even if verification fails.
                // Keep persisted metadata for retry, but only route to a checked session.
                self.sessions.lock().await.remove(session_id);
                self.activity.end(session_id);
                let resp = self
                    .send_mx_command(&stdin_tx, &pending, payload, Duration::from_secs(30))
                    .await?;
                self.verify_selection(expected, effort.as_deref(), &resp)?;
                let next_ext = resp["external_session_id"]
                    .as_str()
                    .map(str::to_owned)
                    .or(effective_ext);
                let mut meta = cached_meta.unwrap_or(PiSessionMeta {
                    effort: effort.clone(),
                    session_id: session_id.to_owned(),
                    role: self.role,
                    subagent_role: None,
                    model: self.resolve_model(None, &cfg).map(str::to_owned),
                    system_prompt: String::new(),
                    working_dir: cfg.working_dir.clone(),
                    external_session_id: None,
                });
                meta.external_session_id = next_ext.clone();
                Self::persist_session_meta(&agent_dir, &meta);
                self.sessions
                    .lock()
                    .await
                    .insert(session_id.to_owned(), meta);
                if !prompt.trim().is_empty() {
                    self.send_prompt(session_id, prompt).await?;
                }
                return Ok(SessionStartInfo {
                    session_id: session_id.to_owned(),
                    external_session_id: next_ext,
                });
            }

            if effort.is_some() {
                self.probe.reject_effort();
                return Err(HostError::Unavailable(
                    "host_effort_requires_managed_session".into(),
                ));
            }

            // HeadlessFallback resume
            let existing_rpc = {
                let guard = self.rpc_sessions.lock().await;
                guard.get(session_id).map(|h| {
                    (
                        h.stdin_tx.clone(),
                        h.pending.clone(),
                        h.external_session_id.clone(),
                    )
                })
            };
            if let Some((stdin_tx, pending, rpc_ext)) = existing_rpc {
                if !prompt.trim().is_empty() {
                    self.send_rpc_prompt(session_id, &stdin_tx, &pending, prompt)
                        .await?;
                }
                return Ok(SessionStartInfo {
                    session_id: session_id.to_owned(),
                    external_session_id: rpc_ext.or(effective_ext),
                });
            }

            let sub_role = cached_meta.as_ref().and_then(|m| m.subagent_role);
            let model_owned = cached_meta
                .as_ref()
                .and_then(|m| m.model.clone())
                .or_else(|| self.resolve_model(None, &cfg).map(str::to_owned));
            let sys_owned = cached_meta
                .as_ref()
                .map(|m| m.system_prompt.clone())
                .unwrap_or_default();

            let next_ext = match self
                .try_start_headless_rpc(HeadlessSessionParams {
                    cfg: &cfg,
                    agent_dir: &agent_dir,
                    session_dir: &session_dir,
                    session_id,
                    subagent_role: sub_role,
                    model: model_owned.as_deref(),
                    system_prompt: &sys_owned,
                    prompt,
                    resume_target: effective_ext.as_deref(),
                })
                .await
            {
                Ok(ext) => ext,
                Err(HostError::Unavailable(_)) => {
                    let sf = self
                        .spawn_headless_json_session(HeadlessSessionParams {
                            cfg: &cfg,
                            agent_dir: &agent_dir,
                            session_dir: &session_dir,
                            session_id,
                            subagent_role: sub_role,
                            model: model_owned.as_deref(),
                            system_prompt: &sys_owned,
                            prompt,
                            resume_target: effective_ext.as_deref(),
                        })
                        .await?;
                    Some(sf)
                }
                Err(e) => return Err(e),
            };

            let mut meta = cached_meta.unwrap_or(PiSessionMeta {
                effort: effort.clone(),
                session_id: session_id.to_owned(),
                role: self.role,
                subagent_role: sub_role,
                model: model_owned,
                system_prompt: sys_owned,
                working_dir: cfg.working_dir.clone(),
                external_session_id: None,
            });
            meta.external_session_id = next_ext.clone();
            Self::persist_session_meta(&agent_dir, &meta);
            self.sessions
                .lock()
                .await
                .insert(session_id.to_owned(), meta);
            Ok(SessionStartInfo {
                session_id: session_id.to_owned(),
                external_session_id: next_ext,
            })
        })
    }

    fn send_prompt<'a>(&'a self, session_id: &'a str, prompt: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            if !self.is_alive() {
                return Err(HostError::HostStopped("pi host is not running".into()));
            }
            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.multiplexed.lock().await;
                    let mx = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("pi multiplexed host gone".into()))?;
                    (mx.stdin_tx.clone(), mx.pending.clone())
                };
                if !self.sessions.lock().await.contains_key(session_id) {
                    return Err(HostError::SessionNotFound(session_id.into()));
                }
                let payload = json!({
                    "id": self.next_req_id(),
                    "type": "send_prompt",
                    "session_id": session_id,
                    "prompt": prompt,
                });
                self.activity.begin(session_id);
                self.send_mx_command(&stdin_tx, &pending, payload, Duration::from_secs(10))
                    .await
                    .inspect_err(|_| self.activity.end(session_id))?;
                return Ok(());
            }

            let rpc_entry = {
                let guard = self.rpc_sessions.lock().await;
                guard
                    .get(session_id)
                    .map(|h| (h.stdin_tx.clone(), h.pending.clone()))
            };
            if let Some((stdin_tx, pending)) = rpc_entry {
                return self
                    .send_rpc_prompt(session_id, &stdin_tx, &pending, prompt)
                    .await;
            }

            // Headless --mode json single-turn follow-up using resume_session
            self.resume_session(session_id, None, prompt).await?;
            Ok(())
        })
    }

    fn cancel_session<'a>(&'a self, session_id: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.activity.end(session_id);
            self.interactions.close(session_id);
            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let maybe_mx = {
                    let guard = self.multiplexed.lock().await;
                    guard
                        .as_ref()
                        .map(|mx| (mx.stdin_tx.clone(), mx.pending.clone()))
                };
                if let Some((stdin_tx, pending)) = maybe_mx {
                    let payload = json!({
                        "id": self.next_req_id(),
                        "type": "cancel_session",
                        "session_id": session_id,
                    });
                    let _ = self
                        .send_mx_command(&stdin_tx, &pending, payload, Duration::from_secs(5))
                        .await;
                }
                return Ok(());
            }

            let rpc_handle = self.rpc_sessions.lock().await.remove(session_id);
            if let Some(h) = rpc_handle {
                let abort_line = json!({ "id": self.next_req_id(), "type": "abort" }).to_string();
                let _ = h.stdin_tx.send(abort_line).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                Self::kill_pgid(h.pgid).await;
                super::host::stop_transport_tasks([h.writer_task, h.reader_task, h.waiter_task])
                    .await;
            }
            self.headless.cancel_session(session_id).await;
            Ok(())
        })
    }

    fn stop_host<'a>(&'a self) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.intentional_stop.store(true, Ordering::SeqCst);
            self.activity.clear();

            let mx_opt = self.multiplexed.lock().await.take();
            if let Some(mx) = mx_opt {
                if self.alive.load(Ordering::SeqCst) {
                    let shutdown_req = json!({
                        "id": self.next_req_id(),
                        "type": "shutdown",
                    });
                    let _ = self
                        .send_mx_command(
                            &mx.stdin_tx,
                            &mx.pending,
                            shutdown_req,
                            Duration::from_secs(2),
                        )
                        .await;
                }
                self.alive.store(false, Ordering::SeqCst);
                Self::kill_pgid(mx.pgid).await;
                super::host::stop_transport_tasks([mx.writer_task, mx.reader_task, mx.waiter_task])
                    .await;
            }
            self.alive.store(false, Ordering::SeqCst);

            let rpc_list: Vec<RpcSessionHandle> = {
                let mut guard = self.rpc_sessions.lock().await;
                guard.drain().map(|(_, v)| v).collect()
            };
            for h in rpc_list {
                Self::kill_pgid(h.pgid).await;
                super::host::stop_transport_tasks([h.writer_task, h.reader_task, h.waiter_task])
                    .await;
            }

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

    #[tokio::test(start_paused = true)]
    async fn pi_model_activity_is_scoped_to_a_live_prompt_and_uses_local_time() {
        let host = PiHost::new(HostRole::Captain);
        let run = crate::store::mint_random_hex(12).unwrap();
        let other = crate::store::mint_random_hex(12).unwrap();
        let mut frame = json!({"type":"event","event":"model_activity","session_id":run});
        host.activity.sdk_update(&frame);
        assert_eq!(host.last_model_activity(&run), None);
        host.activity.begin(&run);
        host.activity.begin(&other);
        host.activity.sdk_update(&frame);
        let at = Instant::now();
        assert_eq!(host.last_model_activity(&run), Some(at));
        assert_eq!(host.last_model_activity(&other), None);
        tokio::time::advance(Duration::from_secs(1)).await;
        frame["timestamp_ms"] = json!(i64::MAX);
        host.activity.sdk_update(&frame);
        frame["event"] = json!("heartbeat");
        host.activity.sdk_update(&frame);
        assert_eq!(host.last_model_activity(&run), Some(at));
        host.activity.end(&run);
        frame.as_object_mut().unwrap().remove("timestamp_ms");
        frame["event"] = json!("model_activity");
        host.activity.sdk_update(&frame);
        assert_eq!(host.last_model_activity(&run), None);
    }

    #[test]
    fn pi_rpc_model_activity_requires_an_assistant_delta_on_the_bound_pipe() {
        let host = PiHost::new(HostRole::Captain);
        let run = crate::store::mint_random_hex(12).unwrap();
        let value = crate::store::mint_random_hex(12).unwrap();
        let mut frame = json!({"type":"message_update","assistantMessageEvent":{"delta":value}});
        for kind in ["thinking_delta", "text_delta", "toolcall_delta"] {
            host.activity.begin(&run);
            frame["assistantMessageEvent"]["type"] = json!(kind);
            host.activity.rpc_update(&run, &frame);
            assert!(host.last_model_activity(&run).is_some());
        }
        host.activity.begin(&run);
        frame["session_id"] = json!(value);
        host.activity.rpc_update(&run, &frame);
        frame["session_id"] = json!(run);
        frame["message"] = json!({"role":"user"});
        host.activity.rpc_update(&run, &frame);
        frame["message"]["role"] = json!("assistant");
        frame["assistantMessageEvent"]["type"] = json!("thinking_start");
        host.activity.rpc_update(&run, &frame);
        frame["assistantMessageEvent"] = json!({"type":"thinking_delta","delta":""});
        host.activity.rpc_update(&run, &frame);
        assert_eq!(host.last_model_activity(&run), None);
    }
}
