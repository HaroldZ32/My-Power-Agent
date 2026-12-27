use crate::memory::config::ensure_private_dir;
use crate::orchestrator::host::{
    apply_subagent_env_isolation_with_cwd, evaluate_tool_approval, now_ms,
    resolve_agent_channel_binary, HarnessHost, HostCapabilities, HostConfig, HostError, HostEvent,
    HostExecutionMode, HostFuture, HostRole, HostStartInfo, SessionSpec, SessionStartInfo,
    SUBAGENT_STRIPPED_ENV_VARS,
};
use crate::orchestrator::{HarnessKind, SubagentRole};
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex as AsyncMutex};

mod permissions;

const AGY_INIT_TIMEOUT: Duration = Duration::from_secs(15);
const AGY_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const AGY_PROMPT_TIMEOUT: Duration = Duration::from_secs(3600);
const AGY_CAPTURE_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
static PRIVATE_FILE_SEQ: AtomicU64 = AtomicU64::new(1);
const GEMINI_KEY_FILE: &str = "MPA_AGY_GEMINI_KEY_FILE";

/// Use the same ACP selection in the picker and when starting a session.
pub(super) fn current_model_id(session: &Value) -> Option<&str> {
    session["models"]["currentModelId"]
        .as_str()
        .or_else(|| session["currentModelId"].as_str())
}

// The mailbox worker only checks the selected mode. The host opens and
// validates the key file at launch, before sending any part of the Run.
pub(crate) fn snapshot_enabled(source: Option<&super::sources::SourceRef>) -> bool {
    !AgyHost::is_force_headless()
        && match source {
            Some(reference) => reference.kind == super::sources::SourceKind::AgyGemini,
            None => std::env::var_os(GEMINI_KEY_FILE).is_some_and(|p| Path::new(&p).is_absolute()),
        }
}

// This operator setting is deliberately independent of whatever credentials
// happen to be in the daemon's environment or the user's interactive profile.
pub(super) fn gemini_key() -> Result<Option<String>, HostError> {
    let Some(path) = std::env::var_os(GEMINI_KEY_FILE) else {
        return Ok(None);
    };
    let invalid = || {
        HostError::InvalidConfig(
            "MPA_AGY_GEMINI_KEY_FILE requires an absolute, private 0600 key file".into(),
        )
    };
    if !Path::new(&path).is_absolute() {
        return Err(invalid());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| invalid())?;
    let meta = file.metadata().map_err(|_| invalid())?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.mode() & 0o7777 != 0o600
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(invalid());
    }
    let mut bytes = String::new();
    file.take(4099)
        .read_to_string(&mut bytes)
        .map_err(|_| invalid())?;
    let key = bytes
        .strip_suffix("\r\n")
        .or_else(|| bytes.strip_suffix('\n'))
        .unwrap_or(&bytes);
    if !(1..=4096).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(invalid());
    }
    Ok(Some(key.to_owned()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AgySessionMeta {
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
struct AgySessionState {
    permissions: permissions::Permissions,
    meta: AgySessionMeta,
    turn_buffer: String,
    turn_active: bool,
    cancelled_by_host: bool,
    prompt_task: Option<Arc<tokio::task::AbortHandle>>,
    headless_capture_done: Option<tokio::sync::watch::Receiver<bool>>,
    headless_capture_task: Option<Arc<tokio::task::AbortHandle>>,
}

type PendingMap = AsyncMutex<HashMap<String, oneshot::Sender<Result<Value, HostError>>>>;

struct HeadlessSessionArgs<'a> {
    cfg: &'a HostConfig,
    agy_home: &'a Path,
    meta_dir: &'a Path,
    runtime_state_path: &'a Path,
    session_id: &'a str,
    subagent_role: Option<SubagentRole>,
    model: Option<&'a str>,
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

pub struct AgyHost {
    interactions: super::host::native::Interactions,
    role: HostRole,
    events: broadcast::Sender<HostEvent>,
    alive: Arc<AtomicBool>,
    intentional_stop: Arc<AtomicBool>,
    pid: Arc<StdRwLock<Option<u32>>>,
    pgid: Arc<StdRwLock<Option<i32>>>,
    mode: StdRwLock<Option<HostExecutionMode>>,
    probe: super::environment::RunProbe,
    config: AsyncMutex<Option<HostConfig>>,
    agy_home: StdRwLock<Option<PathBuf>>,
    meta_dir: StdRwLock<Option<PathBuf>>,
    mcp_config_path: StdRwLock<Option<PathBuf>>,
    hooks_json_path: StdRwLock<Option<PathBuf>>,
    runtime_state_path: StdRwLock<Option<PathBuf>>,
    acp: AsyncMutex<Option<AcpHostHandle>>,
    gemini_authenticated: AtomicBool,
    init_supports_system_prompt_append: Arc<AtomicBool>,
    sessions: Arc<AsyncMutex<HashMap<String, AgySessionState>>>,
    ext_to_mpa: Arc<AsyncMutex<HashMap<String, String>>>,
    active_ext_sessions: Arc<AsyncMutex<HashSet<String>>>,
    runtime_state_lock: Arc<AsyncMutex<()>>,
    headless: crate::orchestrator::host::HeadlessFallback,
    req_seq: Arc<AtomicU64>,
}

impl Drop for AgyHost {
    fn drop(&mut self) {
        self.intentional_stop.store(true, Ordering::SeqCst);
        self.alive.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.pgid.write() {
            if let Some(pg) = guard.take() {
                if pg > 1 {
                    unsafe {
                        libc::kill(-pg, libc::SIGKILL);
                    }
                }
            }
        }
        if let Ok(mut guard) = self.acp.try_lock() {
            if let Some(acp) = guard.take() {
                if acp.pgid > 1 {
                    unsafe {
                        libc::kill(-acp.pgid, libc::SIGKILL);
                    }
                }
                acp.writer_task.abort();
                acp.reader_task.abort();
                acp.waiter_task.abort();
                if let Ok(mut pending) = acp.pending.try_lock() {
                    for (_, tx) in pending.drain() {
                        let _ = tx.send(Err(HostError::HostStopped("agy host dropped".into())));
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

impl AgyHost {
    pub fn new(role: HostRole) -> Self {
        let (events, _) = broadcast::channel(512);
        Self {
            role,
            events: events.clone(),
            interactions: Default::default(),
            alive: Arc::new(AtomicBool::new(false)),
            intentional_stop: Arc::new(AtomicBool::new(false)),
            pid: Arc::new(StdRwLock::new(None)),
            pgid: Arc::new(StdRwLock::new(None)),
            mode: StdRwLock::new(None),
            probe: super::environment::RunProbe::default(),
            config: AsyncMutex::new(None),
            agy_home: StdRwLock::new(None),
            meta_dir: StdRwLock::new(None),
            mcp_config_path: StdRwLock::new(None),
            hooks_json_path: StdRwLock::new(None),
            runtime_state_path: StdRwLock::new(None),
            acp: AsyncMutex::new(None),
            gemini_authenticated: AtomicBool::new(false),
            init_supports_system_prompt_append: Arc::new(AtomicBool::new(false)),
            sessions: Arc::new(AsyncMutex::new(HashMap::new())),
            ext_to_mpa: Arc::new(AsyncMutex::new(HashMap::new())),
            active_ext_sessions: Arc::new(AsyncMutex::new(HashSet::new())),
            runtime_state_lock: Arc::new(AsyncMutex::new(())),
            headless: crate::orchestrator::host::HeadlessFallback::new(events),
            req_seq: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn role(&self) -> HostRole {
        self.role
    }

    pub fn isolated_agy_home(&self) -> Option<PathBuf> {
        self.agy_home.read().ok().and_then(|g| g.clone())
    }

    pub fn mcp_config_path(&self) -> Option<PathBuf> {
        self.mcp_config_path.read().ok().and_then(|g| g.clone())
    }

    pub fn hooks_json_path(&self) -> Option<PathBuf> {
        self.hooks_json_path.read().ok().and_then(|g| g.clone())
    }

    pub fn runtime_state_path(&self) -> Option<PathBuf> {
        self.runtime_state_path.read().ok().and_then(|g| g.clone())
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

    pub fn resolve_agy_binary() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("MPA_AGY_BIN").filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if Self::is_executable(&pb) {
                return Some(pb);
            }
            return None;
        }
        if let Some(found) = Self::find_in_path("agy") {
            return Some(found);
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home_dir = PathBuf::from(home);
            for candidate in [
                home_dir.join(".local/bin/agy"),
                home_dir.join(".npm-global/bin/agy"),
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
                return Some(fs::canonicalize(&pb).unwrap_or(pb));
            }
            return None;
        }
        let manifest_candidate = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel_path);
        if manifest_candidate.is_file() {
            return Some(fs::canonicalize(&manifest_candidate).unwrap_or(manifest_candidate));
        }
        if let Ok(cwd) = std::env::current_dir() {
            let cwd_candidate = cwd.join(rel_path);
            if cwd_candidate.is_file() {
                return Some(fs::canonicalize(&cwd_candidate).unwrap_or(cwd_candidate));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                for ancestor in parent.ancestors().take(4) {
                    let candidate = ancestor.join(rel_path);
                    if candidate.is_file() {
                        return Some(fs::canonicalize(&candidate).unwrap_or(candidate));
                    }
                }
            }
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let data_candidate = PathBuf::from(home)
                .join(".local/share/my-power-agent")
                .join(rel_path);
            if data_candidate.is_file() {
                return Some(fs::canonicalize(&data_candidate).unwrap_or(data_candidate));
            }
        }
        None
    }

    pub fn resolve_hook_script() -> Option<PathBuf> {
        Self::resolve_plugin_file("MPA_AGY_HOOK_SCRIPT", "plugins/agy/mpa-hook.mjs")
    }

    fn abs_path(path: &Path) -> PathBuf {
        if path.is_absolute() {
            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        } else if let Ok(cwd) = std::env::current_dir() {
            let joined = cwd.join(path);
            fs::canonicalize(&joined).unwrap_or(joined)
        } else {
            path.to_path_buf()
        }
    }

    fn resolve_abs_mcp_bin(cfg: &HostConfig) -> Result<PathBuf, HostError> {
        let candidate = if cfg.mcp_bin.is_absolute()
            || (cfg.mcp_bin.file_stem().and_then(|s| s.to_str()) == Some("agent-channel")
                && cfg.mcp_bin.is_file())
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
                "agy host requires an absolute agent-channel binary path (could not resolve '{}')",
                cfg.mcp_bin.display()
            )));
        };

        Ok(fs::canonicalize(&resolved).unwrap_or(resolved))
    }

    fn paths_refer_to_same(a: &Path, b: &Path) -> bool {
        a == b
            || matches!(
                (fs::canonicalize(a), fs::canonicalize(b)),
                (Ok(ca), Ok(cb)) if ca == cb
            )
    }

    pub(super) fn source_agy_app_dir(target_app_dir: &Path) -> Option<PathBuf> {
        if let Some(custom) = std::env::var_os("MPA_AGY_SOURCE_HOME").filter(|v| !v.is_empty()) {
            let raw = PathBuf::from(custom);
            let nested = raw.join(".gemini").join("antigravity-cli");
            let candidate = if nested.is_dir() { nested } else { raw };
            if !Self::paths_refer_to_same(&candidate, target_app_dir) {
                return Some(candidate);
            }
            return None;
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let candidate = PathBuf::from(home).join(".gemini").join("antigravity-cli");
            if !Self::paths_refer_to_same(&candidate, target_app_dir) {
                return Some(candidate);
            }
        }
        None
    }

    fn prune_broken_symlink(path: &Path) {
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() && !path.exists() {
                let _ = fs::remove_file(path);
            }
        }
    }

    fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), HostError> {
        let seq = PRIVATE_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        Self::write_private_atomic(path, bytes, seq)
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
        if fs::symlink_metadata(&tmp).is_ok() {
            let _ = fs::remove_file(&tmp);
        }

        let write_res = (|| -> Result<(), HostError> {
            let mut opts = OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            opts.mode(0o600);
            let mut f = opts
                .open(&tmp)
                .map_err(|e| HostError::SpawnFailed(format!("open {}: {e}", tmp.display())))?;
            f.write_all(bytes)
                .map_err(|e| HostError::SpawnFailed(format!("write {}: {e}", tmp.display())))?;
            f.sync_all()
                .map_err(|e| HostError::SpawnFailed(format!("sync {}: {e}", tmp.display())))?;
            #[cfg(unix)]
            {
                fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
                    .map_err(|e| HostError::SpawnFailed(format!("chmod {}: {e}", tmp.display())))?;
            }
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }

        // POSIX rename atomically replaces any existing file or symlink at `path`
        // without ever following or mutating a symlink target.
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(HostError::SpawnFailed(format!(
                "rename {} -> {}: {err}",
                tmp.display(),
                path.display()
            )));
        }
        Ok(())
    }

    fn shell_quote(raw: &Path) -> String {
        let s = raw.display().to_string();
        let escaped = s.replace('\'', "'\"'\"'");
        format!("'{escaped}'")
    }

    fn render_mcp_config(&self, cfg: &HostConfig, abs_mcp_bin: &Path) -> Value {
        match self.role {
            HostRole::Captain => {
                let filtered_env: BTreeMap<String, String> = cfg
                    .channel_env
                    .iter()
                    .filter(|(k, _)| k.as_str() != "MPA_SESSION_NONCE")
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                json!({
                    "mcpServers": {
                        "agent_channel": {
                            "command": abs_mcp_bin.display().to_string(),
                            "args": ["mcp"],
                            "timeoutSeconds": 75,
                            "env": filtered_env,
                        }
                    }
                })
            }
            HostRole::Subagent if cfg.excerpt_only() => json!({"mcpServers":{}}),
            HostRole::Subagent => {
                let abs_state_dir = Self::abs_path(&cfg.state_dir);
                let abs_working_dir = Self::abs_path(&cfg.working_dir);
                let mut env_map = serde_json::Map::new();
                env_map.insert(
                    "MPA_EXEC_OWNER_AGENT_ID".into(),
                    Value::String(cfg.agent_id.clone()),
                );
                env_map.insert(
                    "MPA_EXEC_PROJECT_NAME".into(),
                    Value::String(cfg.project.clone()),
                );
                env_map.insert(
                    "MPA_EXEC_DEFAULT_CWD".into(),
                    Value::String(abs_working_dir.display().to_string()),
                );
                if let Some(ref sock) = cfg.exec_socket {
                    let abs_sock = Self::abs_path(sock);
                    env_map.insert(
                        "MPA_EXEC_SOCKET".into(),
                        Value::String(abs_sock.display().to_string()),
                    );
                }
                json!({
                    "mcpServers": {
                        "mpa_exec": {
                            "command": abs_mcp_bin.display().to_string(),
                            "args": [
                                "--state-dir",
                                abs_state_dir.display().to_string(),
                                "exec-mcp"
                            ],
                            "timeoutSeconds": 75,
                            "env": Value::Object(env_map),
                        }
                    }
                })
            }
        }
    }

    fn write_hooks_json(hooks_path: &Path, hook_script: &Path) -> Result<(), HostError> {
        let cmd = format!("node {}", Self::shell_quote(hook_script));
        let payload = json!({
            "mpa-guard": {
                "SessionStart": [{
                    "command": cmd,
                }],
                "PreToolUse": [{
                    "matcher": "*",
                    "hooks": [{
                        "command": cmd,
                    }],
                }],
            }
        });
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| HostError::SpawnFailed(format!("serialize hooks.json: {e}")))?;
        Self::write_private_file(hooks_path, &bytes)
    }

    fn build_runtime_state_json(
        &self,
        cfg: &HostConfig,
        agy_home: &Path,
        session_roles: &BTreeMap<String, String>,
        execution_mode: &str,
    ) -> Value {
        json!({
            "version": 1,
            "verified": true,
            "harness": "agy",
            "role": self.role.as_str(),
            "native_member": cfg.native_member() && !cfg.source_read_only(),
            "meeting": cfg.service_role()==Some(super::ServiceRole::Meeting),
            "agent_id": cfg.agent_id,
            "project": cfg.project,
            "execution_mode": execution_mode,
            "subagent_role": Value::Null,
            "session_roles": session_roles,
            "agy_home": Self::abs_path(agy_home).display().to_string(),
        })
    }

    fn prepare_isolated_agy_home(
        &self,
        config: &HostConfig,
        gemini: bool,
        source: Option<&super::sources::Material>,
    ) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf, PathBuf), HostError> {
        // Fail closed immediately if plugins/agy/mpa-hook.mjs is missing, since AGY
        // enforces tool isolation via PreToolUse hooks in both ACP and headless modes.
        let hook_script = Self::resolve_hook_script().ok_or_else(|| {
            HostError::Unavailable(
                "agy plugin hook script plugins/agy/mpa-hook.mjs not found".into(),
            )
        })?;

        let abs_data_dir = Self::abs_path(&config.runtime_root());
        let agy_home = abs_data_dir
            .join("runtime")
            .join(if gemini { "agy-gemini" } else { "agy" })
            .join(&config.agent_id)
            .join(config.role.as_str());
        let gemini_dir = agy_home.join(".gemini");
        let app_data_dir = gemini_dir.join("antigravity-cli");
        let config_dir = gemini_dir.join("config");
        let meta_dir = agy_home.join("session-meta");
        let mcp_config_path = config_dir.join("mcp_config.json");
        let hooks_json_path = config_dir.join("hooks.json");
        let runtime_state_path = agy_home.join(".mpa-runtime-state.json");

        ensure_private_dir(&agy_home).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&gemini_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&app_data_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&config_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&meta_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;

        // Prune any pre-existing broken symlinks before atomic writes.
        for candidate in [
            &mcp_config_path,
            &hooks_json_path,
            &runtime_state_path,
            &agy_home.join(".mpa-verified-nonce.json"),
        ] {
            Self::prune_broken_symlink(candidate);
        }

        // Copy antigravity-oauth-token and settings.json (0600) safely without mutating ~/.gemini.
        // Keep the two login methods in different profiles, including the
        // ACP cache. Never copy OAuth credentials into an API-key session.
        let src_app_dir = if gemini || source.is_some() {
            None
        } else {
            Self::source_agy_app_dir(&app_data_dir)
        };
        for fname in ["antigravity-oauth-token", "settings.json"] {
            let target_file = app_data_dir.join(fname);
            Self::prune_broken_symlink(&target_file);
            if let Some(source) = source {
                source.install(fname, &app_data_dir)?;
                continue;
            }
            let mut copied = false;
            if let Some(ref src_dir) = src_app_dir {
                let src_file = src_dir.join(fname);
                if src_file.is_file() {
                    let bytes = fs::read(&src_file).map_err(|e| {
                        HostError::SpawnFailed(format!("read {}: {e}", src_file.display()))
                    })?;
                    Self::write_private_file(&target_file, &bytes)?;
                    copied = true;
                }
            }
            if !copied && fs::symlink_metadata(&target_file).is_ok() {
                let _ = fs::remove_file(&target_file);
            }
        }

        let abs_mcp_bin = Self::resolve_abs_mcp_bin(config)?;
        let mcp_cfg = self.render_mcp_config(config, &abs_mcp_bin);
        let mcp_bytes = serde_json::to_vec_pretty(&mcp_cfg)
            .map_err(|e| HostError::SpawnFailed(format!("serialize mcp_config.json: {e}")))?;
        Self::write_private_file(&mcp_config_path, &mcp_bytes)?;

        Self::write_hooks_json(&hooks_json_path, &hook_script)?;

        let runtime_state =
            self.build_runtime_state_json(config, &agy_home, &BTreeMap::new(), "acp");
        let state_bytes = serde_json::to_vec_pretty(&runtime_state)
            .map_err(|e| HostError::SpawnFailed(format!("serialize runtime state: {e}")))?;
        Self::write_private_file(&runtime_state_path, &state_bytes)?;

        Ok((
            agy_home,
            meta_dir,
            mcp_config_path,
            hooks_json_path,
            runtime_state_path,
        ))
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

    fn persist_session_meta(meta_dir: &Path, meta: &AgySessionMeta) {
        if let Ok(bytes) = serde_json::to_vec_pretty(meta) {
            let _ = Self::write_private_file(
                &Self::session_meta_file(meta_dir, &meta.session_id),
                &bytes,
            );
        }
    }

    fn load_session_meta(meta_dir: &Path, session_id: &str) -> Option<AgySessionMeta> {
        let raw = fs::read_to_string(Self::session_meta_file(meta_dir, session_id)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    async fn record_runtime_session_role(
        lock: &AsyncMutex<()>,
        runtime_state_path: &Path,
        key: &str,
        subagent_role: SubagentRole,
        req_seq: &AtomicU64,
    ) {
        if key.trim().is_empty() {
            return;
        }
        let _guard = lock.lock().await;
        let seq = req_seq.fetch_add(1, Ordering::Relaxed);
        let Ok(raw) = fs::read_to_string(runtime_state_path) else {
            return;
        };
        let Ok(mut val) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        if !val["session_roles"].is_object() {
            val["session_roles"] = json!({});
        }
        if let Some(obj) = val["session_roles"].as_object_mut() {
            obj.insert(
                key.to_owned(),
                Value::String(subagent_role.as_str().to_owned()),
            );
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&val) {
            let _ = Self::write_private_atomic(runtime_state_path, &bytes, seq);
        }
    }

    async fn set_runtime_execution_mode(
        lock: &AsyncMutex<()>,
        runtime_state_path: &Path,
        execution_mode: &str,
        req_seq: &AtomicU64,
    ) {
        let _guard = lock.lock().await;
        let seq = req_seq.fetch_add(1, Ordering::Relaxed);
        let Ok(raw) = fs::read_to_string(runtime_state_path) else {
            return;
        };
        let Ok(mut val) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        val["execution_mode"] = Value::String(execution_mode.to_owned());
        if let Ok(bytes) = serde_json::to_vec_pretty(&val) {
            let _ = Self::write_private_atomic(runtime_state_path, &bytes, seq);
        }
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
            "harness": "agy",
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

            let mut req_builder = Request::builder()
                .method(Method::POST)
                .uri("/api/v1/orchestrator/sessions/verify")
                .header("host", "localhost")
                .header("accept", "application/json")
                .header("content-type", "application/json");
            if let Some(tok) = config
                .admin_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                req_builder = req_builder.header("authorization", format!("Bearer {tok}"));
            }
            let req = req_builder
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
            .map_err(|e| HostError::Protocol(format!("serialize agy ACP request failed: {e}")))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut map = pending.lock().await;
            if !self.alive.load(Ordering::SeqCst) {
                return Err(HostError::HostStopped(format!(
                    "agy acp host exited before {method}"
                )));
            }
            map.insert(id_key.clone(), tx);
        }

        if stdin_tx.send(line).await.is_err() {
            pending.lock().await.remove(&id_key);
            return Err(HostError::HostStopped(format!(
                "agy acp stdin closed while sending {method}"
            )));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(HostError::HostStopped(format!(
                "agy acp closed before replying to {method}"
            ))),
            Err(_) => {
                pending.lock().await.remove(&id_key);
                Err(HostError::Protocol(format!(
                    "timed out waiting for agy acp response to {method}"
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
            HostError::HostStopped(format!("agy acp stdin closed while sending {method}"))
        })
    }

    pub fn resolve_mcp_tool_string(tool_call: &Value) -> Option<String> {
        let raw_name = tool_call["name"]
            .as_str()
            .or_else(|| tool_call["toolName"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let lower = raw_name.to_ascii_lowercase();
        if lower == "mcp_tool" || lower == "call_mcp_tool" {
            if let Some(args_obj) = tool_call
                .get("args")
                .and_then(Value::as_object)
                .or_else(|| tool_call.get("rawInput").and_then(Value::as_object))
                .or_else(|| tool_call.get("input").and_then(Value::as_object))
            {
                let str_field = |key: &str| {
                    args_obj
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                };
                let server = str_field("ServerName")
                    .or_else(|| str_field("serverName"))
                    .or_else(|| str_field("server"));
                let tool = str_field("ToolName")
                    .or_else(|| str_field("toolName"))
                    .or_else(|| str_field("tool"));
                if let (Some(s), Some(t)) = (server, tool) {
                    return Some(format!("mcp_{s}_{t}"));
                }
            }
        }
        Some(raw_name.to_owned())
    }

    fn evaluate_acp_permission(
        eff_role: HostRole,
        eff_sub_role: Option<SubagentRole>,
        params: &Value,
    ) -> bool {
        let tool_call = &params["toolCall"];
        if let Some(tool_name) = Self::resolve_mcp_tool_string(tool_call) {
            return evaluate_tool_approval(eff_role, eff_sub_role, &tool_name).is_allowed();
        }

        let kind = tool_call["kind"]
            .as_str()
            .map(|s| s.trim().to_ascii_lowercase());
        let title = tool_call["title"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(t) = title {
            if !t.chars().any(char::is_whitespace) {
                return evaluate_tool_approval(eff_role, eff_sub_role, t).is_allowed();
            }
        }

        let is_worker =
            eff_role == HostRole::Subagent && eff_sub_role == Some(SubagentRole::Worker);
        match kind.as_deref() {
            Some("execute") => false,
            Some("edit" | "delete" | "write" | "move") => is_worker,
            Some("read" | "search") => eff_role == HostRole::Subagent,
            _ => false,
        }
    }

    fn permission_allowed(
        eff_role: HostRole,
        eff_sub_role: Option<SubagentRole>,
        params: &Value,
        native_member: bool,
        meeting: bool,
    ) -> bool {
        if meeting {
            matches!(
                Self::resolve_mcp_tool_string(&params["toolCall"]).as_deref(),
                Some("mcp_agent_channel_whoami" | "mcp__agent_channel__whoami" | "whoami")
            )
        } else {
            native_member || Self::evaluate_acp_permission(eff_role, eff_sub_role, params)
        }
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

    fn build_session_params(&self, working_dir: &Path, system_prompt: &str) -> Value {
        let mut params = json!({
            "cwd": working_dir.display().to_string(),
            "mcpServers": [],
        });
        let sys = system_prompt.trim();
        if !sys.is_empty()
            && self
                .init_supports_system_prompt_append
                .load(Ordering::SeqCst)
        {
            params["_meta"] = json!({
                "antigravity": {
                    "systemPrompt": {
                        "append": sys,
                    }
                }
            });
        }
        params
    }

    async fn apply_session_model(
        &self,
        stdin_tx: &mpsc::Sender<String>,
        pending: &PendingMap,
        ext_id: &str,
        session_resp: &Value,
        target_model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<(), HostError> {
        // Never derive an ID from a suffix. Only the tested Gemini login
        // and an exact, currently offered native value can select a level.
        let known = self.gemini_authenticated.load(Ordering::SeqCst)
            && self
                .probe
                .agent_version()
                .as_deref()
                .is_some_and(super::discovery::effort::agy_variant_version);
        let level_of = |id: &str| {
            let listed = session_resp["models"]["availableModels"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| v["modelId"] == id);
            if known && listed {
                super::discovery::effort::family(id).and_then(|(_, level)| level)
            } else {
                None
            }
        };
        if effort.is_some() && target_model.and_then(level_of) != effort {
            self.probe.reject_effort();
            return Err(HostError::InvalidConfig("host_effort_not_offered".into()));
        }
        let current = current_model_id(session_resp);
        let target = target_model.map(str::trim).filter(|s| !s.is_empty());
        let Some(model) = target.filter(|m| current != Some(*m)) else {
            self.probe
                .session(current, session_resp["modelVersion"].as_str());
            return self
                .probe
                .checked_effort(HarnessKind::Agy, effort, current.and_then(level_of));
        };
        self.probe.sent_effort(HarnessKind::Agy, level_of(model));
        let reply = self
            .send_acp_request(
                stdin_tx,
                pending,
                "session/set_model",
                json!({
                    "sessionId": ext_id,
                    "modelId": model,
                }),
                AGY_CONTROL_TIMEOUT,
            )
            .await
            .map_err(|err| {
                if effort.is_some() && matches!(err, HostError::ExecutionFailed(_)) {
                    self.probe.reject_effort();
                    HostError::ExecutionFailed("host_effort_rejected".into())
                } else {
                    err
                }
            })?;
        // A normal ACP acknowledgement is empty. If the host includes a
        // selection, do not send the prompt after a contradictory reply.
        for reported in [
            reply["models"].get("currentModelId"),
            reply.get("currentModelId"),
            reply.get("modelId"),
        ]
        .into_iter()
        .flatten()
        {
            if reported.as_str() != Some(model) {
                self.probe
                    .session(reported.as_str(), reply["modelVersion"].as_str());
                self.probe.checked_effort(
                    HarnessKind::Agy,
                    effort,
                    reported.as_str().and_then(level_of),
                )?;
                return Err(HostError::Protocol(
                    "AGY did not select the requested model".into(),
                ));
            }
        }
        let reported = current_model_id(&reply).or_else(|| reply["modelId"].as_str());
        self.probe.session(reported, reply["modelVersion"].as_str());
        self.probe
            .checked_effort(HarnessKind::Agy, effort, reported.and_then(level_of))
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
                    "agy acp host exited before session/prompt".into(),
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
                st.permissions = permissions::Permissions::start(req_key.clone());
                st.turn_active = true;
                st.cancelled_by_host = false;
            }
        }

        if stdin_tx.send(line).await.is_err() {
            pending.lock().await.remove(&req_key);
            let mut guard = self.sessions.lock().await;
            if let Some(st) = guard.get_mut(&session_id) {
                st.turn_active = false;
            }
            return Err(HostError::HostStopped(
                "agy acp stdin closed while sending session/prompt".into(),
            ));
        }

        let sessions_ref = self.sessions.clone();
        let events = self.events.clone();
        let pending_ref = pending;
        let meta_dir = self.meta_dir.read().ok().and_then(|g| g.clone());
        let intentional_stop = self.intentional_stop.clone();

        let task_sid = session_id.clone();
        let native = self.interactions.clone();
        let jh = tokio::spawn(async move {
            let outcome = match tokio::time::timeout(AGY_PROMPT_TIMEOUT, rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(HostError::HostStopped(
                    "agy acp closed during session/prompt".into(),
                )),
                Err(_) => {
                    pending_ref.lock().await.remove(&req_key);
                    Err(HostError::Protocol(
                        "timed out waiting for agy session/prompt".into(),
                    ))
                }
            };

            native.close(&task_sid);
            let (output, cancelled_by_host, meta_to_persist) = {
                let mut guard = sessions_ref.lock().await;
                if let Some(st) = guard.get_mut(&task_sid) {
                    st.turn_active = false;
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
                            error: "agy session cancelled".into(),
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
        agy_home: &Path,
        key: Option<&str>,
        endpoint: Option<&str>,
    ) -> Result<HostStartInfo, HostError> {
        let agy_bin = Self::resolve_agy_binary()
            .ok_or_else(|| HostError::Unavailable("agy binary not found".into()))?;

        let mut cmd = Command::new(&agy_bin);
        config.isolate_login(&mut cmd, agy_home);
        // CRITICAL: pass absolute --gemini-dir <agy_home>/.gemini (agy 1.5.30+ requires an
        // absolute path) and relative --app-data-dir antigravity-cli with HOME=<agy_home>.
        // Passing an absolute --app-data-dir fails session/new!
        let gemini_dir = Self::abs_path(agy_home).join(".gemini");
        cmd.arg("acp")
            .arg("--gemini-dir")
            .arg(&gemini_dir)
            .arg("--app-data-dir")
            .arg("antigravity-cli");
        // Bound human sessions and meetings must receive the actual ACP options.
        if config.service_role() != Some(super::ServiceRole::Meeting) && !self.interactions.bound()
        {
            cmd.arg("--dangerously-skip-permissions");
        }
        cmd.arg("--disable-telemetry")
            .current_dir(&config.working_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);

        cmd.env("HOME", agy_home);
        cmd.env("MPA_AGY_HOME", agy_home);
        cmd.env("MPA_ROLE", config.role.as_str());
        cmd.env("MPA_STATE_DIR", &config.state_dir);
        cmd.env_remove("MPA_SUBAGENT_ROLE");

        if config.role == HostRole::Subagent {
            let abs_working_dir = Self::abs_path(&config.working_dir);
            apply_subagent_env_isolation_with_cwd(
                &mut cmd,
                config.exec_socket.as_deref(),
                &config.agent_id,
                &config.project,
                None,
                Some(&abs_working_dir),
            );
        } else {
            cmd.env_remove("MPA_SESSION_NONCE");
            cmd.env("MPA_PROJECT_NAME", &config.project);
            for (k, v) in &config.channel_env {
                if k != "MPA_SESSION_NONCE" && k != "MPA_SUBAGENT_ROLE" {
                    cmd.env(k, v);
                }
            }
        }

        config.restrict_service_env(&mut cmd);
        if let Some(url) = endpoint {
            for name in [
                "GOOGLE_GEMINI_BASE_URL",
                "GEMINI_API_BASE_URL",
                "GOOGLE_API_BASE_URL",
            ] {
                cmd.env(name, url);
            }
        }
        let gemini = key.is_some();
        if let Some(key) = key {
            cmd.env_remove(GEMINI_KEY_FILE)
                .env_remove("GOOGLE_API_KEY")
                .env("GEMINI_API_KEY", key)
                // Provider diagnostics may contain credentials.
                .stderr(Stdio::null());
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| HostError::Unavailable(format!("failed to spawn agy acp: {e}")))?;
        let pid = child
            .id()
            .ok_or_else(|| HostError::Unavailable("agy acp exited immediately".into()))?;
        let pgid = i32::try_from(pid).unwrap_or(-1);

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HostError::Unavailable("agy acp missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HostError::Unavailable("agy acp missing stdout".into()))?;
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
        let sessions_ref = self.sessions.clone();
        let ext_to_mpa_ref = self.ext_to_mpa.clone();
        let native_member = config.native_member() && !config.source_read_only();
        let native = self.interactions.clone();
        let stopping = self.intentional_stop.clone();
        let meeting = config.service_role() == Some(super::ServiceRole::Meeting);
        let host_role = self.role;
        let stdin_reply_tx = stdin_tx.clone();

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

                // 1. JSON-RPC Response
                if val.get("method").is_none()
                    && (val.get("result").is_some() || val.get("error").is_some())
                {
                    if let Some(key) = val.get("id").and_then(Self::json_id_key) {
                        if let Some(tx) = pending_reader.lock().await.remove(&key) {
                            if let Some(err_obj) = val.get("error") {
                                let code = err_obj["code"].as_i64().unwrap_or(-32603);
                                let msg = err_obj["message"]
                                    .as_str()
                                    .filter(|_| !gemini)
                                    .unwrap_or("agy acp JSON-RPC error");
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

                // 2. Server -> Client Request (has non-null "id" and "method")
                if let (Some(req_id), Some(method)) = (
                    val.get("id").filter(|v| !v.is_null()),
                    val["method"].as_str(),
                ) {
                    let params = &val["params"];
                    let reply = if method == "session/request_permission" {
                        let ext_sid = params["sessionId"]
                            .as_str()
                            .or_else(|| params["conversationId"].as_str());
                        let ext = ext_sid.unwrap_or_default();
                        let session = ext_to_mpa_ref.lock().await.get(ext).cloned();
                        let mut allowed = false;
                        if let Some(sid) = session {
                            let pending = pending_reader.lock().await;
                            let mut sessions = sessions_ref.lock().await;
                            if let Some(st) = sessions.get_mut(&sid).filter(|s| {
                                s.turn_active
                                    && !s.cancelled_by_host
                                    && s.meta.role == host_role
                                    && s.meta.external_session_id.as_deref() == Some(ext)
                                    && pending.contains_key(&s.permissions.prompt)
                                    && !stopping.load(Ordering::SeqCst)
                            }) {
                                if st.permissions.duplicate(req_id) {
                                    continue;
                                }
                                let call = &params["toolCall"];
                                allowed = st.permissions.consume(call)
                                    && Self::permission_allowed(
                                        st.meta.role,
                                        st.meta.subagent_role,
                                        params,
                                        native_member,
                                        meeting,
                                    );
                                if let Some(view) = permissions::directory(call)
                                    .filter(|_| allowed && native.active(&sid))
                                {
                                    if super::host::acp::dispatch(
                                        &native,
                                        &sid,
                                        req_id,
                                        params,
                                        view,
                                        &stdin_reply_tx,
                                    ) {
                                        continue;
                                    }
                                    allowed = false;
                                }
                            }
                        }
                        json!({"jsonrpc":"2.0","id":req_id,"result":{"outcome":super::host::acp::outcome(params,allowed)}})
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
                    if let Ok(reply_line) = serde_json::to_string(&reply) {
                        let _ = stdin_reply_tx.send(reply_line).await;
                    }
                    continue;
                }

                // 3. Server -> Client Notification ("session/update")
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
                    if matches!(
                        update["sessionUpdate"].as_str(),
                        Some("tool_call" | "tool_call_update")
                    ) {
                        if let Some(st) = sessions_ref.lock().await.get_mut(&sid) {
                            if st.turn_active && st.permissions.observe(update) {
                                if let Some(call) = update["toolCallId"].as_str() {
                                    native.finish_call(&sid, call);
                                }
                            }
                        }
                    }
                    match update["sessionUpdate"].as_str().unwrap_or("") {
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
                            if let Some(step) = super::turn_memory::tool_update(&sid, update, None)
                            {
                                let _ = events.send(step);
                            }
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid,
                                timestamp_ms: now_ms(),
                            });
                        }
                        "agent_thought_chunk"
                        | "usage_update"
                        | "config_option_update"
                        | "current_mode_update"
                        | "plan" => {
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid,
                                timestamp_ms: now_ms(),
                            });
                        }
                        "tool_call" => {
                            // ACP streams progress and the final result as identical
                            // chunks. Only post-tool text can be a work delivery.
                            if work_run {
                                if let Some(st) = sessions_ref.lock().await.get_mut(&sid) {
                                    st.turn_buffer.clear();
                                }
                            }
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid.clone(),
                                timestamp_ms: now_ms(),
                            });
                            let tool_name = update["name"]
                                .as_str()
                                .or_else(|| update["title"].as_str())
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
                                    super::turn_memory::tool_update(&sid, update, None)
                                {
                                    let _ = events.send(step);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }

            let mut drained = pending_reader.lock().await;
            for (_, tx) in drained.drain() {
                let _ = tx.send(Err(HostError::HostStopped("agy acp stdout closed".into())));
            }
        });

        let alive_flag = self.alive.clone();
        self.alive.store(true, Ordering::SeqCst);
        let stop_flag = self.intentional_stop.clone();
        let initialized = Arc::new(AtomicBool::new(false));
        let initialized_exit = initialized.clone();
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
                    let _ = tx.send(Err(HostError::HostStopped("agy acp host exited".into())));
                }
            }
            if !stop_flag.load(Ordering::SeqCst) {
                Self::kill_pgid(pgid).await;
                {
                    let mut drained = pending_exit.lock().await;
                    for (_, tx) in drained.drain() {
                        let _ = tx.send(Err(HostError::HostStopped("agy acp host exited".into())));
                    }
                }
                if initialized_exit.load(Ordering::SeqCst) {
                    let code = status.as_ref().ok().and_then(|s| s.code());
                    let err_detail = stderr_exit.lock().await.clone();
                    let error = match status {
                        Ok(s) if s.success() => {
                            if err_detail.is_empty() {
                                Some("agy acp host exited unexpectedly".into())
                            } else {
                                Some(err_detail)
                            }
                        }
                        Ok(s) => Some(if err_detail.is_empty() {
                            format!("agy acp host exited with status {s}")
                        } else {
                            err_detail
                        }),
                        Err(e) => Some(format!("agy acp host wait failed: {e}")),
                    };
                    let _ = events_exit.send(HostEvent::HostExited { code, error });
                }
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

        let init_res = async {
            let val = self
                .send_acp_request(
                    &stdin_tx,
                    &pending,
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientCapabilities": {},
                    }),
                    AGY_INIT_TIMEOUT,
                )
                .await?;
            if gemini {
                let method = "gemini-api-key";
                if val["protocolVersion"] != 1
                    || !val["authMethods"]
                        .as_array()
                        .is_some_and(|entries| entries.iter().any(|m| m["id"] == method))
                {
                    return Err(HostError::Unavailable(
                        "AGY requires ACP v1 with gemini-api-key".into(),
                    ));
                }
                let reply = self
                    .send_acp_request(
                        &stdin_tx,
                        &pending,
                        "authenticate",
                        json!({"methodId":method}),
                        AGY_CONTROL_TIMEOUT,
                    )
                    .await?;
                // ACP v1 returns an empty result (optionally with metadata).
                // Unknown flags are not evidence of a completed login.
                if !reply.as_object().is_some_and(|fields| {
                    fields
                        .iter()
                        .all(|(name, value)| name == "_meta" && value.is_object())
                }) {
                    return Err(HostError::Unavailable(
                        "AGY rejected Gemini authentication".into(),
                    ));
                }
            }
            Ok(val)
        }
        .await;

        match init_res {
            Ok(val) => {
                self.probe.initialize(HarnessKind::Agy, &val);
                self.gemini_authenticated.store(gemini, Ordering::SeqCst);
                let supports_append = val["agentCapabilities"]["_meta"]["antigravity"]
                    ["systemPrompt"]["append"]
                    .as_bool()
                    .or_else(|| val["_meta"]["antigravity"]["systemPrompt"]["append"].as_bool())
                    .unwrap_or(false);
                self.init_supports_system_prompt_append
                    .store(supports_append, Ordering::SeqCst);
                initialized.store(true, Ordering::SeqCst);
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
                            "agy acp initialize failed".into(),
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
                    format!("agy acp initialize failed: {err}")
                } else {
                    format!("agy acp initialize failed: {err}; stderr: {err_tail}")
                }))
            }
        }
    }

    fn extract_headless_conversation_id(line: &str) -> Option<String> {
        let val = serde_json::from_str::<Value>(line.trim()).ok()?;
        for key in [
            "conversationId",
            "conversation_id",
            "sessionId",
            "session_id",
        ] {
            if let Some(s) = val[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_owned());
            }
        }
        for container in ["init", "result", "session"] {
            for key in [
                "conversationId",
                "conversation_id",
                "sessionId",
                "session_id",
            ] {
                if let Some(s) = val[container][key]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.to_owned());
                }
            }
        }
        None
    }

    async fn spawn_headless_agy_session(
        &self,
        args_in: HeadlessSessionArgs<'_>,
    ) -> Result<Option<String>, HostError> {
        let HeadlessSessionArgs {
            cfg,
            agy_home,
            meta_dir,
            runtime_state_path,
            session_id,
            subagent_role,
            model,
            prompt,
            resume_target,
        } = args_in;

        let agy_bin = Self::resolve_agy_binary()
            .ok_or_else(|| HostError::Unavailable("agy binary not found".into()))?;
        let effective_sub_role = subagent_role.unwrap_or(SubagentRole::Reader);

        if self.role == HostRole::Subagent {
            Self::record_runtime_session_role(
                &self.runtime_state_lock,
                runtime_state_path,
                session_id,
                effective_sub_role,
                &self.req_seq,
            )
            .await;
            if let Some(ext) = resume_target.map(str::trim).filter(|s| !s.is_empty()) {
                Self::record_runtime_session_role(
                    &self.runtime_state_lock,
                    runtime_state_path,
                    ext,
                    effective_sub_role,
                    &self.req_seq,
                )
                .await;
            }
        }
        Self::set_runtime_execution_mode(
            &self.runtime_state_lock,
            runtime_state_path,
            "headless",
            &self.req_seq,
        )
        .await;

        if !self.is_alive() || !self.headless.is_alive() {
            if let Some(st) = self.sessions.lock().await.get_mut(session_id) {
                st.turn_active = false;
            }
            return Err(HostError::HostStopped("agy host stopped".into()));
        }

        // CRITICAL: `agy -p=...` rejects `--gemini-dir`, `--app-data-dir`, `--disable-telemetry`,
        // and `--settings '{"telemetryEnabled":false}'` (telemetry has no settings.json key in
        // agy CLI; unknown settings exit non-zero immediately).
        // Use `-p=<prompt>` (with `=` so prompts starting with `-` are never misparsed) +
        // `--output-format stream-json --dangerously-skip-permissions` + isolated HOME=<agy_home>.
        let mut args = vec![
            format!("-p={prompt}"),
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--dangerously-skip-permissions".to_owned(),
        ];
        if let Some(ext) = resume_target.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--resume".to_owned());
            args.push(ext.to_owned());
        }
        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--model".to_owned());
            args.push(m.to_owned());
        }

        let mut extra_env = vec![
            ("HOME".into(), agy_home.display().to_string()),
            ("MPA_AGY_HOME".into(), agy_home.display().to_string()),
            ("MPA_ROLE".into(), self.role.as_str().into()),
            ("MPA_STATE_DIR".into(), cfg.state_dir.display().to_string()),
        ];
        if self.role == HostRole::Subagent {
            extra_env.push((
                "MPA_SUBAGENT_ROLE".into(),
                effective_sub_role.as_str().to_owned(),
            ));
        } else {
            extra_env.push(("MPA_PROJECT_NAME".into(), cfg.project.clone()));
        }

        let (obs_tx, mut obs_rx) = mpsc::unbounded_channel::<HostEvent>();
        let (capture_tx, capture_rx) = tokio::sync::watch::channel(false);
        let sessions_ref = self.sessions.clone();
        let meta_dir_buf = meta_dir.to_path_buf();
        let state_path_buf = runtime_state_path.to_path_buf();
        let sid_owned = session_id.to_owned();
        let intentional_stop = self.intentional_stop.clone();
        let host_role = self.role;
        let runtime_state_lock = self.runtime_state_lock.clone();
        let req_seq_ref = self.req_seq.clone();

        let capture_jh = tokio::spawn(async move {
            let mut captured_ext: Option<String> = None;
            let mut recorded_ext = false;
            loop {
                if intentional_stop.load(Ordering::SeqCst) {
                    break;
                }
                match obs_rx.recv().await {
                    Some(HostEvent::Delta {
                        session_id: ev_sid,
                        text,
                    }) if ev_sid == sid_owned => {
                        if let Some(ext) = Self::extract_headless_conversation_id(&text) {
                            captured_ext = Some(ext.clone());
                            if host_role == HostRole::Subagent {
                                Self::record_runtime_session_role(
                                    &runtime_state_lock,
                                    &state_path_buf,
                                    &ext,
                                    effective_sub_role,
                                    &req_seq_ref,
                                )
                                .await;
                                recorded_ext = true;
                            }
                            if let Some(st) = sessions_ref.lock().await.get_mut(&sid_owned) {
                                st.meta.external_session_id = Some(ext);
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
                                if let Some(ext) = Self::extract_headless_conversation_id(line) {
                                    captured_ext = Some(ext);
                                    break;
                                }
                            }
                        }
                        let ext_to_record = captured_ext.clone();
                        if !recorded_ext {
                            if let Some(ref ext) = ext_to_record {
                                if host_role == HostRole::Subagent {
                                    Self::record_runtime_session_role(
                                        &runtime_state_lock,
                                        &state_path_buf,
                                        ext,
                                        effective_sub_role,
                                        &req_seq_ref,
                                    )
                                    .await;
                                }
                            }
                        }
                        if let Some(st) = sessions_ref.lock().await.get_mut(&sid_owned) {
                            if let Some(ref ext) = ext_to_record {
                                st.meta.external_session_id = Some(ext.clone());
                            }
                            st.turn_active = false;
                            Self::persist_session_meta(&meta_dir_buf, &st.meta);
                        }
                        break;
                    }
                    Some(HostEvent::Failed {
                        session_id: ev_sid, ..
                    }) if ev_sid == sid_owned => {
                        if let Some(st) = sessions_ref.lock().await.get_mut(&sid_owned) {
                            st.turn_active = false;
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
                &agy_bin,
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
            }
            return Err(err);
        }

        Ok(resume_target.map(str::to_owned))
    }
}

impl HarnessHost for AgyHost {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Agy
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
                    "AgyHost role mismatch: host is {}, config is {}",
                    self.role.as_str(),
                    config.role.as_str()
                )));
            }

            self.stop_host().await?;
            self.probe.reset();
            self.gemini_authenticated.store(false, Ordering::SeqCst);
            self.intentional_stop.store(false, Ordering::SeqCst);
            self.init_supports_system_prompt_append
                .store(false, Ordering::SeqCst);
            let source = config.material()?;
            let key = if let Some(m) = &source {
                if m.get("gemini.key").is_some() {
                    Some(m.key()?.to_owned())
                } else {
                    None
                }
            } else {
                gemini_key()?
            };
            let endpoint = source.as_ref().map(|m| m.endpoint()).transpose()?.flatten();
            if key.is_some() && Self::is_force_headless() {
                return Err(HostError::InvalidConfig(
                    "AGY Gemini authentication requires ACP".into(),
                ));
            }

            // Captain nonce verification MUST happen once and fail closed (never HeadlessFallback).
            if self.role == HostRole::Captain {
                Self::verify_captain_nonce(config).await?;
            }

            let (agy_home, meta_dir, mcp_config_path, hooks_json_path, runtime_state_path) = {
                let _state_guard = self.runtime_state_lock.lock().await;
                self.prepare_isolated_agy_home(config, key.is_some(), source.as_ref())?
            };

            if let Ok(mut g) = self.agy_home.write() {
                *g = Some(agy_home.clone());
            }
            if let Ok(mut g) = self.meta_dir.write() {
                *g = Some(meta_dir);
            }
            if let Ok(mut g) = self.mcp_config_path.write() {
                *g = Some(mcp_config_path);
            }
            if let Ok(mut g) = self.hooks_json_path.write() {
                *g = Some(hooks_json_path);
            }
            if let Ok(mut g) = self.runtime_state_path.write() {
                *g = Some(runtime_state_path.clone());
            }

            // Never retain consumed session_nonce for child processes.
            let mut sanitized_cfg = config.clone();
            sanitized_cfg.session_nonce = None;
            sanitized_cfg.channel_env.remove("MPA_SESSION_NONCE");
            *self.config.lock().await = Some(sanitized_cfg.clone());

            if !Self::is_force_headless() {
                match self
                    .start_multiplexed(
                        &sanitized_cfg,
                        &agy_home,
                        key.as_deref(),
                        endpoint.as_deref(),
                    )
                    .await
                {
                    Ok(info) => return Ok(info),
                    Err(HostError::Unavailable(reason)) if key.is_none() => {
                        if Self::resolve_agy_binary().is_none() {
                            return Err(HostError::Unavailable(format!(
                                "agy acp unavailable ({reason}) and no agy CLI binary found"
                            )));
                        }
                    }
                    Err(err) => return Err(err),
                }
            }

            config.check_fallback()?;
            if Self::resolve_agy_binary().is_none() {
                return Err(HostError::Unavailable(
                    "agy CLI binary not found for HeadlessFallback".into(),
                ));
            }
            if Self::resolve_hook_script().is_none() {
                return Err(HostError::Unavailable(
                    "agy plugin hook script plugins/agy/mpa-hook.mjs not found".into(),
                ));
            }
            let _ = Self::resolve_abs_mcp_bin(&sanitized_cfg)?;

            Self::set_runtime_execution_mode(
                &self.runtime_state_lock,
                &runtime_state_path,
                "headless",
                &self.req_seq,
            )
            .await;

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
                return Err(HostError::HostStopped("agy host is not running".into()));
            }
            if spec.role != self.role {
                return Err(HostError::InvalidConfig(format!(
                    "session role {} does not match AgyHost role {}",
                    spec.role.as_str(),
                    self.role.as_str()
                )));
            }

            let cfg = self
                .config
                .lock()
                .await
                .clone()
                .ok_or_else(|| HostError::HostStopped("agy host config missing".into()))?;
            if !self.is_alive() {
                return Err(HostError::HostStopped("agy host is not running".into()));
            }
            let agy_home = self
                .isolated_agy_home()
                .ok_or_else(|| HostError::HostStopped("agy isolated HOME missing".into()))?;
            let meta_dir = self
                .meta_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .ok_or_else(|| HostError::HostStopped("agy meta_dir missing".into()))?;
            let runtime_state_path = self
                .runtime_state_path()
                .ok_or_else(|| HostError::HostStopped("agy runtime_state_path missing".into()))?;

            if cfg.source_ref.is_some() && spec.resume_from.is_some() {
                return Err(HostError::InvalidConfig("use_bound_resume_session".into()));
            }
            self.probe.begin_session();
            let effort = cfg.session_effort(spec.effort.as_deref())?;
            let resolved_model = self
                .resolve_model(spec.model.as_deref(), &cfg)
                .map(str::to_owned);
            let abs_cwd = Self::abs_path(&spec.working_dir);

            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.acp.lock().await;
                    let acp = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("agy acp host gone".into()))?;
                    (acp.stdin_tx.clone(), acp.pending.clone())
                };

                let new_params = self.build_session_params(&abs_cwd, &spec.system_prompt);
                let new_res = self
                    .send_acp_request(
                        &stdin_tx,
                        &pending,
                        "session/new",
                        new_params,
                        AGY_CONTROL_TIMEOUT,
                    )
                    .await?;

                let ext_id = new_res["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::Protocol("agy acp session/new missing sessionId".into())
                    })?
                    .to_owned();

                let meta = AgySessionMeta {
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
                    AgySessionState {
                        meta: meta.clone(),
                        turn_buffer: String::new(),
                        turn_active: false,
                        permissions: Default::default(),
                        cancelled_by_host: false,
                        prompt_task: None,
                        headless_capture_done: None,
                        headless_capture_task: None,
                    },
                );

                if self.role == HostRole::Subagent {
                    Self::record_runtime_session_role(
                        &self.runtime_state_lock,
                        &runtime_state_path,
                        &ext_id,
                        spec.subagent_role.unwrap_or(SubagentRole::Reader),
                        &self.req_seq,
                    )
                    .await;
                }

                if let Err(err) = self
                    .apply_session_model(
                        &stdin_tx,
                        &pending,
                        &ext_id,
                        &new_res,
                        resolved_model.as_deref(),
                        effort.as_deref(),
                    )
                    .await
                {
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
                    let prompt_text = if self
                        .init_supports_system_prompt_append
                        .load(Ordering::SeqCst)
                    {
                        spec.initial_prompt.clone()
                    } else {
                        Self::combine_system_and_prompt(&spec.system_prompt, &spec.initial_prompt)
                    };

                    self.spawn_acp_prompt(
                        stdin_tx,
                        pending,
                        spec.session_id.clone(),
                        ext_id.clone(),
                        prompt_text,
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
            if !self.is_alive() || !self.headless.is_alive() {
                return Err(HostError::HostStopped("agy host is not running".into()));
            }
            let full_prompt =
                Self::combine_system_and_prompt(&spec.system_prompt, &spec.initial_prompt);
            let meta = AgySessionMeta {
                effort: effort.clone(),
                session_id: spec.session_id.clone(),
                role: spec.role,
                subagent_role: spec.subagent_role,
                model: resolved_model.clone(),
                system_prompt: spec.system_prompt.clone(),
                working_dir: abs_cwd,
                external_session_id: spec.resume_from.clone(),
            };
            Self::persist_session_meta(&meta_dir, &meta);
            if let Some(prev) = self.sessions.lock().await.insert(
                spec.session_id.clone(),
                AgySessionState {
                    meta,
                    turn_buffer: String::new(),
                    turn_active: true,
                    permissions: Default::default(),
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
                .spawn_headless_agy_session(HeadlessSessionArgs {
                    cfg: &cfg,
                    agy_home: &agy_home,
                    meta_dir: &meta_dir,
                    runtime_state_path: &runtime_state_path,
                    session_id: &spec.session_id,
                    subagent_role: spec.subagent_role,
                    model: resolved_model.as_deref(),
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
                return Err(HostError::HostStopped("agy host is not running".into()));
            }

            let cfg = self
                .config
                .lock()
                .await
                .clone()
                .ok_or_else(|| HostError::HostStopped("agy host config missing".into()))?;
            if !self.is_alive() {
                return Err(HostError::HostStopped("agy host is not running".into()));
            }
            let agy_home = self
                .isolated_agy_home()
                .ok_or_else(|| HostError::HostStopped("agy isolated HOME missing".into()))?;
            let meta_dir = self
                .meta_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .ok_or_else(|| HostError::HostStopped("agy meta_dir missing".into()))?;
            let runtime_state_path = self
                .runtime_state_path()
                .ok_or_else(|| HostError::HostStopped("agy runtime_state_path missing".into()))?;

            // Wait for any in-flight headless conversation_id capture without stripping the handle.
            let capture_rx = {
                let guard = self.sessions.lock().await;
                guard
                    .get(session_id)
                    .and_then(|st| st.headless_capture_done.clone())
            };
            if let Some(mut rx) = capture_rx {
                let _ =
                    tokio::time::timeout(AGY_CAPTURE_WAIT_TIMEOUT, rx.wait_for(|&done| done)).await;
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
                .unwrap_or_else(|| Self::abs_path(&cfg.working_dir));
            let system_prompt = cached_meta
                .as_ref()
                .map(|m| m.system_prompt.clone())
                .unwrap_or_default();

            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.acp.lock().await;
                    let acp = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("agy acp host gone".into()))?;
                    (acp.stdin_tx.clone(), acp.pending.clone())
                };

                let (ext_id, session_resp) = if let Some(target_ext) = effective_ext {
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
                    let mut params = self.build_session_params(&working_dir, &system_prompt);
                    params["sessionId"] = Value::String(target_ext.clone());
                    let res = self
                        .send_acp_request(
                            &stdin_tx,
                            &pending,
                            "session/resume",
                            params,
                            AGY_CONTROL_TIMEOUT,
                        )
                        .await?;
                    let resumed_id = res["sessionId"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&target_ext)
                        .to_owned();
                    (resumed_id, res)
                } else {
                    let params = self.build_session_params(&working_dir, &system_prompt);
                    let res = self
                        .send_acp_request(
                            &stdin_tx,
                            &pending,
                            "session/new",
                            params,
                            AGY_CONTROL_TIMEOUT,
                        )
                        .await?;
                    let new_ext = res["sessionId"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            HostError::Protocol("agy acp session/new missing sessionId".into())
                        })?
                        .to_owned();
                    (new_ext, res)
                };

                let mut meta = cached_meta.unwrap_or(AgySessionMeta {
                    effort: effort.clone(),
                    session_id: session_id.to_owned(),
                    role: self.role,
                    subagent_role: sub_role,
                    model: model_owned.clone(),
                    system_prompt,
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
                            .or_insert_with(|| AgySessionState {
                                meta: meta.clone(),
                                turn_buffer: String::new(),
                                turn_active: false,
                                permissions: Default::default(),
                                cancelled_by_host: false,
                                prompt_task: None,
                                headless_capture_done: None,
                                headless_capture_task: None,
                            });
                    entry.meta = meta.clone();
                }

                if self.role == HostRole::Subagent {
                    Self::record_runtime_session_role(
                        &self.runtime_state_lock,
                        &runtime_state_path,
                        &ext_id,
                        sub_role.unwrap_or(SubagentRole::Reader),
                        &self.req_seq,
                    )
                    .await;
                }

                if let Err(err) = self
                    .apply_session_model(
                        &stdin_tx,
                        &pending,
                        &ext_id,
                        &session_resp,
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
            let mut meta = cached_meta.unwrap_or(AgySessionMeta {
                effort: effort.clone(),
                session_id: session_id.to_owned(),
                role: self.role,
                subagent_role: sub_role,
                model: model_owned.clone(),
                system_prompt,
                working_dir,
                external_session_id: effective_ext.clone(),
            });
            meta.external_session_id = effective_ext.clone();
            Self::persist_session_meta(&meta_dir, &meta);
            {
                let mut guard = self.sessions.lock().await;
                let entry = guard
                    .entry(session_id.to_owned())
                    .or_insert_with(|| AgySessionState {
                        meta: meta.clone(),
                        turn_buffer: String::new(),
                        turn_active: true,
                        permissions: Default::default(),
                        cancelled_by_host: false,
                        prompt_task: None,
                        headless_capture_done: None,
                        headless_capture_task: None,
                    });
                entry.meta = meta;
                entry.turn_active = true;
            }

            let next_ext = self
                .spawn_headless_agy_session(HeadlessSessionArgs {
                    cfg: &cfg,
                    agy_home: &agy_home,
                    meta_dir: &meta_dir,
                    runtime_state_path: &runtime_state_path,
                    session_id,
                    subagent_role: sub_role,
                    model: model_owned.as_deref(),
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
                return Err(HostError::HostStopped("agy host is not running".into()));
            }
            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.acp.lock().await;
                    let acp = guard
                        .as_ref()
                        .ok_or_else(|| HostError::HostStopped("agy acp host gone".into()))?;
                    (acp.stdin_tx.clone(), acp.pending.clone())
                };
                let ext_id = {
                    let guard = self.sessions.lock().await;
                    guard
                        .get(session_id)
                        .and_then(|st| st.meta.external_session_id.clone())
                }
                .ok_or_else(|| {
                    HostError::SessionNotFound(format!("agy session '{session_id}' not found"))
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

            // HeadlessFallback follow-up turn uses `agy -p=... --resume <id>`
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
                        st.turn_active = false;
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

            {
                let mut guard = self.sessions.lock().await;
                if let Some(st) = guard.get_mut(session_id) {
                    st.cancelled_by_host = true;
                    st.turn_active = false;
                }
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
                        let _ = tx.send(Err(HostError::HostStopped("agy host stopped".into())));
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
                }
            }
            self.ext_to_mpa.lock().await.clear();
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

    #[tokio::test]
    async fn spawn_acp_prompt_rejects_when_host_not_alive_without_leaking_pending() {
        let host = AgyHost::new(HostRole::Captain);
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
