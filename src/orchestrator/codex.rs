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
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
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

mod native;

const CODEX_INIT_TIMEOUT: Duration = Duration::from_secs(15);
const CODEX_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const CODEX_INTERRUPT_TIMEOUT: Duration = Duration::from_secs(2);
const CODEX_CAPTURE_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
static PRIVATE_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Default, Clone)]
struct InheritedCodexConfig {
    top_level: BTreeMap<String, String>,
    model_providers_sections: Vec<(String, Vec<(String, String)>)>,
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            continue;
        }
        if b == b'"' {
            in_double = true;
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'#' {
            return &line[..i];
        }
    }
    line
}

fn is_single_line_toml_value(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
        return false;
    }
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut brackets = 0i32;
    let mut braces = 0i32;
    for ch in trimmed.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '[' => brackets += 1,
            ']' => brackets -= 1,
            '{' => braces += 1,
            '}' => braces -= 1,
            _ => {}
        }
    }
    !in_double && !in_single && brackets == 0 && braces == 0
}

/// Provider and configured model are distinct. Never expose arbitrary TOML
/// (including provider credentials, headers and URLs) to a discovery caller.
pub(super) fn discovery_defaults(raw: &str) -> (Option<String>, Option<String>) {
    let parsed = parse_safe_source_codex_config(raw);
    let value = |key: &str| {
        let raw = parsed.top_level.get(key)?;
        let plain = raw.strip_prefix('"')?.strip_suffix('"')?;
        super::environment::model(plain)
    };
    (value("model_provider"), value("model"))
}

fn parse_safe_source_codex_config(raw: &str) -> InheritedCodexConfig {
    const SAFE_TOP_KEYS: &[&str] = &[
        "model",
        "model_provider",
        "chatgpt_base_url",
        "model_reasoning_effort",
        "model_reasoning_summary",
        "model_verbosity",
        "model_context_window",
        "model_auto_compact_token_limit",
    ];

    let mut out = InheritedCodexConfig::default();
    let mut active_provider_idx: Option<usize> = None;
    let mut in_top_level = true;
    let mut skipping_multiline: Option<&'static str> = None;

    for raw_line in raw.lines() {
        if let Some(end_delim) = skipping_multiline {
            if raw_line.contains(end_delim) {
                skipping_multiline = None;
            }
            continue;
        }
        let trimmed = strip_toml_comment(raw_line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("[[") {
            in_top_level = false;
            active_provider_idx = None;
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_top_level = false;
            let header = trimmed[1..trimmed.len() - 1].trim();
            if header.starts_with("model_providers.") && header.len() > "model_providers.".len() {
                if let Some(pos) = out
                    .model_providers_sections
                    .iter()
                    .position(|(h, _)| h == header)
                {
                    active_provider_idx = Some(pos);
                } else {
                    out.model_providers_sections
                        .push((header.to_owned(), Vec::new()));
                    active_provider_idx = Some(out.model_providers_sections.len() - 1);
                }
            } else {
                active_provider_idx = None;
            }
            continue;
        }
        let Some((k_raw, v_raw)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k_raw.trim();
        let val = v_raw.trim();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        if val.starts_with("\"\"\"") && !val[3..].contains("\"\"\"") {
            skipping_multiline = Some("\"\"\"");
            continue;
        }
        if val.starts_with("'''") && !val[3..].contains("'''") {
            skipping_multiline = Some("'''");
            continue;
        }
        if !is_single_line_toml_value(val) {
            continue;
        }
        if in_top_level {
            if SAFE_TOP_KEYS.contains(&key) {
                out.top_level.insert(key.to_owned(), val.to_owned());
            }
        } else if let Some(idx) = active_provider_idx {
            out.model_providers_sections[idx]
                .1
                .push((key.to_owned(), val.to_owned()));
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CodexSessionMeta {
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
struct CodexSessionState {
    ready_for_prompts: bool,
    meta: CodexSessionMeta,
    turn_buffer: String,
    turn_active: bool,
    cancelled_by_host: bool,
    active_turn_id: Option<String>,
    cancelled_turn_ids: HashSet<String>,
    completed_turn_ids: VecDeque<String>,
    headless_capture_done: Option<tokio::sync::watch::Receiver<bool>>,
    headless_capture_task: Option<Arc<tokio::task::AbortHandle>>,
}

type PendingMap = AsyncMutex<HashMap<String, oneshot::Sender<Result<Value, HostError>>>>;

struct HeadlessSessionArgs<'a> {
    cfg: &'a HostConfig,
    codex_home: &'a Path,
    meta_dir: &'a Path,
    runtime_state_path: &'a Path,
    session_id: &'a str,
    subagent_role: Option<SubagentRole>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    working_dir: &'a Path,
    prompt: &'a str,
    resume_target: Option<&'a str>,
}

struct AppServerHandle {
    pgid: i32,
    stdin_tx: mpsc::Sender<String>,
    pending: Arc<PendingMap>,
    writer_task: tokio::task::JoinHandle<()>,
    reader_task: tokio::task::JoinHandle<()>,
    waiter_task: tokio::task::JoinHandle<()>,
}

pub struct CodexHost {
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
    codex_home: StdRwLock<Option<PathBuf>>,
    meta_dir: StdRwLock<Option<PathBuf>>,
    config_toml_path: StdRwLock<Option<PathBuf>>,
    hooks_json_path: StdRwLock<Option<PathBuf>>,
    runtime_state_path: StdRwLock<Option<PathBuf>>,
    app_server: AsyncMutex<Option<AppServerHandle>>,
    sessions: Arc<AsyncMutex<HashMap<String, CodexSessionState>>>,
    thread_to_mpa: Arc<AsyncMutex<HashMap<String, String>>>,
    active_turns: Arc<AsyncMutex<HashMap<String, String>>>,
    runtime_state_lock: Arc<AsyncMutex<()>>,
    headless: crate::orchestrator::host::HeadlessFallback,
    req_seq: Arc<AtomicU64>,
}

impl Drop for CodexHost {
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
        if let Ok(mut guard) = self.app_server.try_lock() {
            if let Some(srv) = guard.take() {
                if srv.pgid > 1 {
                    unsafe {
                        libc::kill(-srv.pgid, libc::SIGKILL);
                    }
                }
                srv.writer_task.abort();
                srv.reader_task.abort();
                srv.waiter_task.abort();
                if let Ok(mut pending) = srv.pending.try_lock() {
                    for (_, tx) in pending.drain() {
                        let _ = tx.send(Err(HostError::HostStopped("codex host dropped".into())));
                    }
                }
            }
        }
        if let Ok(mut guard) = self.sessions.try_lock() {
            for (_, st) in guard.drain() {
                if let Some(h) = st.headless_capture_task {
                    h.abort();
                }
            }
        }
    }
}

impl CodexHost {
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
            codex_home: StdRwLock::new(None),
            meta_dir: StdRwLock::new(None),
            config_toml_path: StdRwLock::new(None),
            hooks_json_path: StdRwLock::new(None),
            runtime_state_path: StdRwLock::new(None),
            app_server: AsyncMutex::new(None),
            sessions: Arc::new(AsyncMutex::new(HashMap::new())),
            thread_to_mpa: Arc::new(AsyncMutex::new(HashMap::new())),
            active_turns: Arc::new(AsyncMutex::new(HashMap::new())),
            runtime_state_lock: Arc::new(AsyncMutex::new(())),
            headless: crate::orchestrator::host::HeadlessFallback::new(events),
            req_seq: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn role(&self) -> HostRole {
        self.role
    }

    pub fn isolated_codex_home(&self) -> Option<PathBuf> {
        self.codex_home.read().ok().and_then(|g| g.clone())
    }

    pub fn config_toml_path(&self) -> Option<PathBuf> {
        self.config_toml_path.read().ok().and_then(|g| g.clone())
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

    pub fn resolve_codex_binary() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("MPA_CODEX_BIN").filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if Self::is_executable(&pb) {
                return Some(pb);
            }
            return None;
        }
        if let Some(found) = Self::find_in_path("codex") {
            return Some(found);
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home_dir = PathBuf::from(home);
            for candidate in [
                home_dir.join(".local/bin/codex"),
                home_dir.join(".npm-global/bin/codex"),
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

    fn resolve_hook_script() -> Option<PathBuf> {
        Self::resolve_plugin_file("MPA_CODEX_HOOK_SCRIPT", "plugins/codex/hooks/mpa-hook.mjs")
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
                "codex host requires an absolute agent-channel binary path (could not resolve '{}')",
                cfg.mcp_bin.display()
            )));
        };

        Ok(fs::canonicalize(&resolved).unwrap_or(resolved))
    }

    pub(super) fn source_codex_home(target_codex_home: &Path) -> Option<PathBuf> {
        if let Some(custom) = std::env::var_os("MPA_CODEX_SOURCE_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(custom));
        }
        if let Some(env_home) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
            let candidate = PathBuf::from(env_home);
            let same_target = candidate == target_codex_home
                || matches!(
                    (fs::canonicalize(&candidate), fs::canonicalize(target_codex_home)),
                    (Ok(a), Ok(b)) if a == b
                );
            if !same_target {
                return Some(candidate);
            }
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".codex"))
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

    fn toml_escape(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len() + 2);
        out.push('"');
        for ch in raw.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    fn toml_bare_or_quoted_key(key: &str) -> String {
        if !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            key.to_owned()
        } else {
            Self::toml_escape(key)
        }
    }

    fn shell_quote(raw: &Path) -> String {
        let s = raw.display().to_string();
        let escaped = s.replace('\'', "'\"'\"'");
        format!("'{escaped}'")
    }

    fn render_config_toml(
        &self,
        cfg: &HostConfig,
        abs_mcp_bin: &Path,
        inherited: &InheritedCodexConfig,
    ) -> String {
        let mut out = String::new();
        out.push_str("approval_policy = \"never\"\n");
        out.push_str(&format!(
            "sandbox_mode = \"{}\"\n",
            self.sandbox_for_session(cfg, None)
        ));
        if let Some(model) = self.resolve_model(None, cfg) {
            out.push_str(&format!("model = {}\n", Self::toml_escape(model)));
        } else if let Some(inherited_model) = inherited.top_level.get("model") {
            out.push_str(&format!("model = {inherited_model}\n"));
        }

        let subagent_effort_override = if self.role == HostRole::Subagent {
            std::env::var("MPA_CODEX_SUBAGENT_REASONING_EFFORT")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        } else {
            None
        };
        if let Some(effort) = cfg
            .configured_effort()
            .or(subagent_effort_override.as_deref())
        {
            out.push_str(&format!(
                "model_reasoning_effort = {}\n",
                Self::toml_escape(effort)
            ));
        } else if let Some(inherited_effort) = inherited.top_level.get("model_reasoning_effort") {
            out.push_str(&format!("model_reasoning_effort = {inherited_effort}\n"));
        } else if self.role == HostRole::Subagent {
            out.push_str("model_reasoning_effort = \"low\"\n");
        }

        for (k, v) in &inherited.top_level {
            if matches!(k.as_str(), "model" | "model_reasoning_effort") {
                continue;
            }
            out.push_str(&format!("{k} = {v}\n"));
        }

        if cfg.service_role().is_some() {
            out.push_str("web_search = \"disabled\"\n");
        }
        out.push_str("\n[features]\n");
        if self.interactions.bound()
            && matches!(
                cfg.channel_env.get("MPA_PROJECT_ROLE").map(String::as_str),
                Some("personal" | "personal_secretary" | "personal_dispatch")
            )
            && self.role == HostRole::Captain
        {
            out.push_str("default_mode_request_user_input = true\n");
        }
        if cfg.service_role().is_some() {
            out.push_str("multi_agent = false\ngoals = false\n");
        }
        out.push_str(&format!("shell_tool = {}\n", cfg.native_member()));
        out.push_str(&format!("view_image = {}\n", cfg.native_member()));

        for (section_header, entries) in &inherited.model_providers_sections {
            out.push_str(&format!("\n[{section_header}]\n"));
            for (k, v) in entries {
                out.push_str(&format!("{k} = {v}\n"));
            }
        }

        match self.role {
            HostRole::Captain => {
                out.push_str("\n[mcp_servers.agent_channel]\n");
                out.push_str(&format!(
                    "command = {}\n",
                    Self::toml_escape(&abs_mcp_bin.display().to_string())
                ));
                out.push_str("args = [\"mcp\"]\n");
                out.push_str("tool_timeout_sec = 75\n");
                out.push_str("default_tools_approval_mode = \"approve\"\n");

                let filtered_env: BTreeMap<&str, &str> = cfg
                    .channel_env
                    .iter()
                    .filter(|(k, _)| k.as_str() != "MPA_SESSION_NONCE")
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                if !filtered_env.is_empty() {
                    out.push_str("\n[mcp_servers.agent_channel.env]\n");
                    for (k, v) in filtered_env {
                        out.push_str(&format!(
                            "{} = {}\n",
                            Self::toml_bare_or_quoted_key(k),
                            Self::toml_escape(v)
                        ));
                    }
                }
            }
            HostRole::Subagent if cfg.excerpt_only() => {}
            HostRole::Subagent => {
                let abs_state_dir = Self::abs_path(&cfg.state_dir);
                let abs_working_dir = Self::abs_path(&cfg.working_dir);
                out.push_str("\n[mcp_servers.mpa_exec]\n");
                out.push_str(&format!(
                    "command = {}\n",
                    Self::toml_escape(&abs_mcp_bin.display().to_string())
                ));
                out.push_str(&format!(
                    "args = [\"--state-dir\", {}, \"exec-mcp\"]\n",
                    Self::toml_escape(&abs_state_dir.display().to_string())
                ));
                out.push_str("tool_timeout_sec = 75\n");
                out.push_str("default_tools_approval_mode = \"approve\"\n");
                out.push_str("\n[mcp_servers.mpa_exec.env]\n");
                out.push_str(&format!(
                    "MPA_EXEC_OWNER_AGENT_ID = {}\n",
                    Self::toml_escape(&cfg.agent_id)
                ));
                out.push_str(&format!(
                    "MPA_EXEC_PROJECT_NAME = {}\n",
                    Self::toml_escape(&cfg.project)
                ));
                out.push_str(&format!(
                    "MPA_EXEC_DEFAULT_CWD = {}\n",
                    Self::toml_escape(&abs_working_dir.display().to_string())
                ));
                if let Some(ref sock) = cfg.exec_socket {
                    let abs_sock = Self::abs_path(sock);
                    out.push_str(&format!(
                        "MPA_EXEC_SOCKET = {}\n",
                        Self::toml_escape(&abs_sock.display().to_string())
                    ));
                }

                out.push_str("\n[mcp_servers.mpa_read]\n");
                out.push_str(&format!(
                    "command = {}\n",
                    Self::toml_escape(&abs_mcp_bin.display().to_string())
                ));
                out.push_str(&format!(
                    "args = [\"fs-read-mcp\", \"--root\", {}]\n",
                    Self::toml_escape(&abs_working_dir.display().to_string())
                ));
                out.push_str("tool_timeout_sec = 30\n");
                out.push_str("default_tools_approval_mode = \"approve\"\n");
            }
        }
        out
    }

    fn build_runtime_state_json(
        &self,
        cfg: &HostConfig,
        codex_home: &Path,
        session_roles: &BTreeMap<String, String>,
    ) -> Value {
        json!({
            "version": 1,
            "verified": true,
            "harness": "codex",
            "role": self.role.as_str(),
            "native_member": cfg.native_member(),
            "execution_mode": "app-server",
            "agent_id": cfg.agent_id,
            "project": cfg.project,
            "subagent_role": Value::Null,
            "session_roles": session_roles,
            "codex_home": Self::abs_path(codex_home).display().to_string(),
        })
    }

    fn write_hooks_json(hooks_path: &Path, hook_script: &Path) -> Result<(), HostError> {
        let cmd = format!("node {}", Self::shell_quote(hook_script));
        let payload = json!({
            "hooks": {
                "SessionStart": [{
                    "matcher": "*",
                    "hooks": [{
                        "type": "command",
                        "command": cmd,
                    }]
                }],
                "PreToolUse": [{
                    "matcher": "*",
                    "hooks": [{
                        "type": "command",
                        "command": cmd,
                    }]
                }]
            }
        });
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| HostError::SpawnFailed(format!("serialize hooks.json: {e}")))?;
        Self::write_private_file(hooks_path, &bytes)
    }

    fn prepare_isolated_codex_home(
        &self,
        config: &HostConfig,
    ) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf, PathBuf), HostError> {
        let abs_data_dir = Self::abs_path(&config.runtime_root());
        let codex_home = abs_data_dir
            .join("runtime")
            .join("codex")
            .join(&config.agent_id)
            .join(config.role.as_str());
        let meta_dir = codex_home.join("session-meta");
        let config_toml_path = codex_home.join("config.toml");
        let hooks_json_path = codex_home.join("hooks.json");
        let runtime_state_path = codex_home.join(".mpa-runtime-state.json");

        ensure_private_dir(&codex_home).map_err(|e| HostError::SpawnFailed(e.to_string()))?;
        ensure_private_dir(&meta_dir).map_err(|e| HostError::SpawnFailed(e.to_string()))?;

        // Copy auth.json (0600) and safe model/provider defaults from source Codex home.
        let target_auth = codex_home.join("auth.json");
        let mut copied_auth = false;
        let mut inherited_cfg = InheritedCodexConfig::default();
        if let Some(source) = config.material()? {
            source.install("auth.json", &codex_home)?;
            copied_auth = true;
            if let Some(bytes) = source.get("config.toml") {
                let raw = std::str::from_utf8(bytes)
                    .map_err(|_| HostError::InvalidConfig("invalid_source_config".into()))?;
                inherited_cfg = parse_safe_source_codex_config(raw);
                for (_, entries) in &mut inherited_cfg.model_providers_sections {
                    entries.retain(|(key, _)| {
                        matches!(
                            key.as_str(),
                            "base_url"
                                | "name"
                                | "wire_api"
                                | "requires_openai_auth"
                                | "supports_websockets"
                                | "request_max_retries"
                                | "stream_max_retries"
                                | "stream_idle_timeout_ms"
                        )
                    });
                }
            }
        } else if let Some(src_home) = Self::source_codex_home(&codex_home) {
            let src_auth = src_home.join("auth.json");
            if src_auth.is_file() {
                let bytes = fs::read(&src_auth).map_err(|e| {
                    HostError::SpawnFailed(format!("read {}: {e}", src_auth.display()))
                })?;
                Self::write_private_file(&target_auth, &bytes)?;
                copied_auth = true;
            }
            let src_config = src_home.join("config.toml");
            if src_config.is_file() {
                if let Ok(raw_cfg) = fs::read_to_string(&src_config) {
                    inherited_cfg = parse_safe_source_codex_config(&raw_cfg);
                }
            }
        }
        if !copied_auth && fs::symlink_metadata(&target_auth).is_ok() {
            let _ = fs::remove_file(&target_auth);
        }

        let abs_mcp_bin = Self::resolve_abs_mcp_bin(config)?;
        let config_toml = self.render_config_toml(config, &abs_mcp_bin, &inherited_cfg);
        Self::write_private_file(&config_toml_path, config_toml.as_bytes())?;

        let runtime_state = self.build_runtime_state_json(config, &codex_home, &BTreeMap::new());
        let state_bytes = serde_json::to_vec_pretty(&runtime_state)
            .map_err(|e| HostError::SpawnFailed(format!("serialize runtime state: {e}")))?;
        Self::write_private_file(&runtime_state_path, &state_bytes)?;

        if let Some(hook_script) = Self::resolve_hook_script() {
            Self::write_hooks_json(&hooks_json_path, &hook_script)?;
        } else if fs::symlink_metadata(&hooks_json_path).is_ok() {
            let _ = fs::remove_file(&hooks_json_path);
        }

        Ok((
            codex_home,
            meta_dir,
            config_toml_path,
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

    fn persist_session_meta(meta_dir: &Path, meta: &CodexSessionMeta) {
        if let Ok(bytes) = serde_json::to_vec_pretty(meta) {
            let _ = Self::write_private_file(
                &Self::session_meta_file(meta_dir, &meta.session_id),
                &bytes,
            );
        }
    }

    fn load_session_meta(meta_dir: &Path, session_id: &str) -> Option<CodexSessionMeta> {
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

    fn sandbox_for_session(
        &self,
        cfg: &HostConfig,
        subagent_role: Option<SubagentRole>,
    ) -> &'static str {
        match self.role {
            HostRole::Captain if cfg.native_member() && !cfg.source_read_only() => {
                "workspace-write"
            }
            HostRole::Captain => "read-only",
            HostRole::Subagent => match subagent_role.unwrap_or(SubagentRole::Reader) {
                SubagentRole::Worker => "workspace-write",
                SubagentRole::Reader | SubagentRole::Reviewer => "read-only",
            },
        }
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
            "harness": "codex",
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

    async fn send_rpc_request(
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
            .map_err(|e| HostError::Protocol(format!("serialize codex request failed: {e}")))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut map = pending.lock().await;
            if !self.alive.load(Ordering::SeqCst) {
                return Err(HostError::HostStopped(format!(
                    "codex app-server exited before {method}"
                )));
            }
            map.insert(id_key.clone(), tx);
        }

        if stdin_tx.send(line).await.is_err() {
            pending.lock().await.remove(&id_key);
            return Err(HostError::HostStopped(format!(
                "codex app-server stdin closed while sending {method}"
            )));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(HostError::HostStopped(format!(
                "codex app-server closed before replying to {method}"
            ))),
            Err(_) => {
                pending.lock().await.remove(&id_key);
                Err(HostError::Protocol(format!(
                    "timed out waiting for codex app-server response to {method}"
                )))
            }
        }
    }

    async fn send_initialized_notification(
        stdin_tx: &mpsc::Sender<String>,
    ) -> Result<(), HostError> {
        // Codex 0.172.0 ClientNotification.ts expects exact {"method":"initialized"}
        let line = serde_json::to_string(&json!({ "method": "initialized" }))
            .map_err(|e| HostError::Protocol(format!("serialize initialized failed: {e}")))?;
        stdin_tx.send(line).await.map_err(|_| {
            HostError::HostStopped("codex app-server stdin closed on initialized".into())
        })
    }

    fn build_server_request_reply(
        host_role: HostRole,
        subagent_role: Option<SubagentRole>,
        req_id: &Value,
        method: &str,
    ) -> Value {
        let is_worker =
            host_role == HostRole::Subagent && subagent_role == Some(SubagentRole::Worker);
        match method {
            "item/commandExecution/requestApproval" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "decision": "decline" },
            }),
            "item/fileChange/requestApproval" => {
                let decision = if is_worker { "accept" } else { "decline" };
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": { "decision": decision },
                })
            }
            "mcpServer/elicitation/request" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "action": "decline",
                    "content": null,
                    "_meta": null,
                },
            }),
            "item/permissions/requestApproval" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "permissions": {},
                    "scope": "turn",
                },
            }),
            "item/tool/requestUserInput" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code":-32001,"message":"User input cancelled or unavailable in this session. No response was supplied."},
            }),
            "item/tool/call" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "contentItems": [],
                    "success": false,
                },
            }),
            "applyPatchApproval" => {
                let result = if is_worker {
                    json!({ "decision": "approved" })
                } else {
                    json!({ "decision": { "denied": { "rejection": "blocked by MPA policy" } } })
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": result,
                })
            }
            "execCommandApproval" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "decision": {
                        "denied": { "rejection": "blocked by MPA policy" }
                    }
                },
            }),
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32601,
                    "message": format!("unsupported server request method: {method}"),
                },
            }),
        }
    }

    fn extract_tool_call_name(item: &Value) -> Option<String> {
        match item["type"].as_str().unwrap_or("") {
            "mcpToolCall" => {
                let server = item["server"].as_str().unwrap_or("").trim();
                let tool = item["tool"].as_str().unwrap_or("tool").trim();
                Some(if server.is_empty() {
                    tool.to_owned()
                } else {
                    format!("mcp__{server}__{tool}")
                })
            }
            "dynamicToolCall" => Some(
                item["tool"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("dynamicToolCall")
                    .to_owned(),
            ),
            "commandExecution"
            | "fileChange"
            | "webSearch"
            | "imageView"
            | "collabAgentToolCall" => Some(item["type"].as_str().unwrap_or("tool").to_owned()),
            "userMessage" | "agentMessage" | "reasoning" | "plan" | "contextCompaction" => None,
            _ => None,
        }
    }

    async fn resolve_roles_for_thread(
        host_role: HostRole,
        thread_id: Option<&str>,
        thread_to_mpa: &AsyncMutex<HashMap<String, String>>,
        sessions: &AsyncMutex<HashMap<String, CodexSessionState>>,
    ) -> (HostRole, Option<SubagentRole>) {
        if let Some(tid) = thread_id.map(str::trim).filter(|s| !s.is_empty()) {
            let sid_opt = thread_to_mpa.lock().await.get(tid).cloned();
            if let Some(sid) = sid_opt {
                if let Some(st) = sessions.lock().await.get(&sid) {
                    return (st.meta.role, st.meta.subagent_role);
                }
            }
        }
        // Fail closed when session metadata cannot be resolved
        (
            host_role,
            if host_role == HostRole::Subagent {
                Some(SubagentRole::Reader)
            } else {
                None
            },
        )
    }

    async fn start_multiplexed(
        &self,
        config: &HostConfig,
        codex_home: &Path,
    ) -> Result<HostStartInfo, HostError> {
        let codex_bin = Self::resolve_codex_binary()
            .ok_or_else(|| HostError::Unavailable("codex binary not found".into()))?;

        let mut cmd = Command::new(&codex_bin);
        config.isolate_login(&mut cmd, codex_home);
        cmd.arg("app-server")
            .current_dir(&config.working_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);

        cmd.env("CODEX_HOME", codex_home);
        if config.source_ref.is_some() {
            cmd.env("AGENT_CHANNEL_BIN", Self::resolve_abs_mcp_bin(config)?);
        }
        cmd.env("MPA_ROLE", config.role.as_str());
        cmd.env("MPA_STATE_DIR", &config.state_dir);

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
            cmd.env_remove("MPA_SUBAGENT_ROLE");
            cmd.env("MPA_PROJECT_NAME", &config.project);
            for (k, v) in &config.channel_env {
                if k != "MPA_SESSION_NONCE" && k != "MPA_SUBAGENT_ROLE" {
                    cmd.env(k, v);
                }
            }
        }

        config.restrict_service_env(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| {
            HostError::Unavailable(format!("failed to spawn codex app-server: {e}"))
        })?;
        let pid = child
            .id()
            .ok_or_else(|| HostError::Unavailable("codex app-server exited immediately".into()))?;
        let pgid = i32::try_from(pid).unwrap_or(-1);

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HostError::Unavailable("codex app-server missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HostError::Unavailable("codex app-server missing stdout".into()))?;
        let stderr = child.stderr.take();

        let stderr_tail = Arc::new(AsyncMutex::new(String::new()));
        if let Some(err_stream) = stderr {
            let tail_clone = stderr_tail.clone();
            let err_role = config.role.as_str();
            let err_agent_id = config.agent_id.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err_stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !line.trim().is_empty() {
                        eprintln!("[codex][{err_role}:{err_agent_id}] stderr: {line}");
                    }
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
        let thread_to_mpa_ref = self.thread_to_mpa.clone();
        let active_turns_ref = self.active_turns.clone();
        let meta_dir_opt = self.meta_dir.read().ok().and_then(|g| g.clone());
        let intentional_stop = self.intentional_stop.clone();
        let host_role = self.role;
        let stdin_reply_tx = stdin_tx.clone();
        let native = native::Route::new(
            self.interactions.clone(),
            sessions_ref.clone(),
            stdin_reply_tx.clone(),
        );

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

                // 1. Response (Codex 0.172.0 omits "jsonrpc": "2.0" on responses)
                if val.get("method").is_none()
                    && (val.get("result").is_some() || val.get("error").is_some())
                {
                    if let Some(key) = val.get("id").and_then(Self::json_id_key) {
                        if let Some(tx) = pending_reader.lock().await.remove(&key) {
                            if let Some(err_obj) = val.get("error") {
                                let code = err_obj["code"].as_i64().unwrap_or(-32603);
                                let msg = err_obj["message"]
                                    .as_str()
                                    .unwrap_or("codex app-server JSON-RPC error");
                                let _ = tx.send(Err(HostError::ExecutionFailed(format!(
                                    "codex RPC error ({code}): {msg}"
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
                    let thread_id = params["threadId"]
                        .as_str()
                        .or_else(|| params["thread"]["id"].as_str())
                        .or_else(|| params["conversationId"].as_str());
                    if let Some(tid) = thread_id.map(str::trim).filter(|s| !s.is_empty()) {
                        let sid_opt = thread_to_mpa_ref.lock().await.get(tid).cloned();
                        if let Some(sid) = sid_opt {
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid.clone(),
                                timestamp_ms: now_ms(),
                            });
                            if native
                                .dispatch(&sid, req_id, method, params)
                                .await
                                .is_some()
                            {
                                continue;
                            }
                        }
                    }
                    let (eff_role, eff_sub_role) = Self::resolve_roles_for_thread(
                        host_role,
                        thread_id,
                        &thread_to_mpa_ref,
                        &sessions_ref,
                    )
                    .await;
                    let reply =
                        Self::build_server_request_reply(eff_role, eff_sub_role, req_id, method);
                    if let Ok(reply_line) = serde_json::to_string(&reply) {
                        let _ = stdin_reply_tx.send(reply_line).await;
                    }
                    continue;
                }

                // 3. Server -> Client Notification (Codex 0.172.0 omits "jsonrpc": "2.0")
                let Some(method) = val["method"].as_str() else {
                    continue;
                };
                let params = &val["params"];
                let thread_id = params["threadId"]
                    .as_str()
                    .or_else(|| params["thread"]["id"].as_str())
                    .or_else(|| params["conversationId"].as_str());
                let Some(tid) = thread_id else {
                    if method == "error" {
                        eprintln!(
                            "[codex][{}] error notification (no threadId): {val}",
                            host_role.as_str()
                        );
                    }
                    continue;
                };
                let sid_opt = {
                    let map = thread_to_mpa_ref.lock().await;
                    map.get(tid).cloned()
                };
                let Some(sid) = sid_opt else {
                    continue;
                };

                match method {
                    "serverRequest/resolved" => native.resolved(&sid, &params["requestId"]).await,
                    "item/agentMessage/delta" => {
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid.clone(),
                            timestamp_ms: now_ms(),
                        });
                        let delta = params["delta"].as_str().unwrap_or("");
                        if !delta.is_empty() {
                            if let Some(st) = sessions_ref.lock().await.get_mut(&sid) {
                                st.turn_buffer.push_str(delta);
                            }
                            let _ = events.send(HostEvent::Delta {
                                session_id: sid,
                                text: delta.to_owned(),
                            });
                        }
                    }
                    "item/reasoning/textDelta"
                    | "item/reasoning/summaryTextDelta"
                    | "item/reasoning/summaryPartAdded"
                    | "item/commandExecution/outputDelta"
                    | "item/fileChange/outputDelta"
                    | "item/mcpToolCall/progress"
                    | "thread/started"
                    | "thread/tokenUsage/updated"
                    | "turn/diff/updated"
                    | "turn/plan/updated"
                    | "rawResponseItem/completed"
                    | "modelRerouted"
                    | "hook/started"
                    | "hook/completed" => {
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid,
                            timestamp_ms: now_ms(),
                        });
                    }
                    "thread/status/changed" => {
                        if params["status"]["type"].as_str() == Some("systemError") {
                            let err_msg = params["status"]["error"]["message"]
                                .as_str()
                                .or_else(|| params["error"]["message"].as_str())
                                .unwrap_or("codex thread systemError")
                                .to_owned();
                            eprintln!(
                                "[codex][{sid}] thread/status/changed systemError: {err_msg}"
                            );
                            active_turns_ref.lock().await.remove(&sid);
                            let cancelled = {
                                let mut guard = sessions_ref.lock().await;
                                if let Some(st) = guard.get_mut(&sid) {
                                    st.turn_active = false;
                                    st.active_turn_id = None;
                                    let c = st.cancelled_by_host;
                                    st.cancelled_by_host = false;
                                    c
                                } else {
                                    false
                                }
                            };
                            if !cancelled && !intentional_stop.load(Ordering::SeqCst) {
                                let _ = events.send(HostEvent::Failed {
                                    session_id: sid,
                                    error: err_msg,
                                    recoverable: true,
                                });
                            }
                        } else {
                            let _ = events.send(HostEvent::Heartbeat {
                                session_id: sid,
                                timestamp_ms: now_ms(),
                            });
                        }
                    }
                    "turn/started" => {
                        if let Some(turn_id) =
                            params["turn"]["id"].as_str().filter(|s| !s.is_empty())
                        {
                            let mut accepted = false;
                            if let Some(st) = sessions_ref.lock().await.get_mut(&sid) {
                                if st.turn_active
                                    && st.active_turn_id.is_none()
                                    && !st.cancelled_turn_ids.contains(turn_id)
                                    && !st.completed_turn_ids.iter().any(|t| t == turn_id)
                                {
                                    st.active_turn_id = Some(turn_id.to_owned());
                                    accepted = true;
                                }
                            }
                            if accepted {
                                active_turns_ref
                                    .lock()
                                    .await
                                    .insert(sid.clone(), turn_id.to_owned());
                            }
                        }
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid,
                            timestamp_ms: now_ms(),
                        });
                    }
                    "item/started" => {
                        // A turn can contain progress messages before the final answer.
                        // Stream all deltas, but only keep the last assistant message.
                        if params["item"]["type"] == "agentMessage" {
                            if let Some(st) = sessions_ref.lock().await.get_mut(&sid) {
                                st.turn_buffer.clear();
                            }
                        }
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid.clone(),
                            timestamp_ms: now_ms(),
                        });
                        if let Some(tool_name) = Self::extract_tool_call_name(&params["item"]) {
                            let _ = events.send(HostEvent::ToolCall {
                                call_id: super::turn_memory::call_id(&params["item"]),
                                session_id: sid,
                                tool_name,
                            });
                        }
                    }
                    "item/completed" => {
                        if let Some(name) = Self::extract_tool_call_name(&params["item"]) {
                            if let Some(step) =
                                super::turn_memory::tool_update(&sid, &params["item"], Some(&name))
                            {
                                let _ = events.send(step);
                            }
                        }
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid.clone(),
                            timestamp_ms: now_ms(),
                        });
                        if params["item"]["type"].as_str() == Some("agentMessage") {
                            if let Some(text) = params["item"]["text"].as_str() {
                                if !text.is_empty() {
                                    if let Some(st) = sessions_ref.lock().await.get_mut(&sid) {
                                        st.turn_buffer = text.to_owned();
                                    }
                                }
                            }
                        }
                    }
                    "turn/completed" => {
                        let completed_turn_id = params["turn"]["id"]
                            .as_str()
                            .or_else(|| params["turnId"].as_str())
                            .filter(|s| !s.is_empty());
                        let (skip_stale_cancelled, output, was_cancelled, meta_to_persist) = {
                            let mut guard = sessions_ref.lock().await;
                            if let Some(st) = guard.get_mut(&sid) {
                                if let Some(c_tid) = completed_turn_id {
                                    if !st.completed_turn_ids.iter().any(|t| t == c_tid) {
                                        if st.completed_turn_ids.len() >= 64 {
                                            st.completed_turn_ids.pop_front();
                                        }
                                        st.completed_turn_ids.push_back(c_tid.to_owned());
                                    }
                                    if st.cancelled_turn_ids.remove(c_tid)
                                        || st
                                            .active_turn_id
                                            .as_deref()
                                            .is_some_and(|a_tid| a_tid != c_tid)
                                    {
                                        (true, String::new(), true, None)
                                    } else {
                                        st.turn_active = false;
                                        st.active_turn_id = None;
                                        let cancelled = st.cancelled_by_host;
                                        st.cancelled_by_host = false;
                                        let buf = std::mem::take(&mut st.turn_buffer);
                                        (false, buf, cancelled, Some(st.meta.clone()))
                                    }
                                } else {
                                    st.turn_active = false;
                                    st.active_turn_id = None;
                                    let cancelled = st.cancelled_by_host;
                                    st.cancelled_by_host = false;
                                    let buf = std::mem::take(&mut st.turn_buffer);
                                    (false, buf, cancelled, Some(st.meta.clone()))
                                }
                            } else {
                                (false, String::new(), false, None)
                            }
                        };

                        if skip_stale_cancelled {
                            continue;
                        }
                        native.broker.close(&sid);
                        active_turns_ref.lock().await.remove(&sid);

                        if was_cancelled || intentional_stop.load(Ordering::SeqCst) {
                            continue;
                        }

                        let status = params["turn"]["status"].as_str().unwrap_or("completed");
                        match status {
                            "interrupted" => {
                                let _ = events.send(HostEvent::Failed {
                                    session_id: sid,
                                    error: "codex turn interrupted".into(),
                                    recoverable: true,
                                });
                            }
                            "failed" => {
                                let err_msg = params["turn"]["error"]["message"]
                                    .as_str()
                                    .unwrap_or("codex turn failed")
                                    .to_owned();
                                let _ = events.send(HostEvent::Failed {
                                    session_id: sid,
                                    error: err_msg,
                                    recoverable: true,
                                });
                            }
                            _ => {
                                if let (Some(dir), Some(meta)) =
                                    (meta_dir_opt.as_ref(), meta_to_persist.as_ref())
                                {
                                    Self::persist_session_meta(dir, meta);
                                }
                                let final_output = if output.is_empty() {
                                    params["turn"]["output"].as_str().unwrap_or("").to_owned()
                                } else {
                                    output
                                };
                                let _ = events.send(HostEvent::Completed {
                                    session_id: sid,
                                    output: final_output,
                                    external_session_id: Some(tid.to_owned()),
                                });
                            }
                        }
                    }
                    "error" => {
                        eprintln!(
                            "[codex][{sid}] error notification (willRetry={:?}): {val}",
                            params["willRetry"].as_bool()
                        );
                        let _ = events.send(HostEvent::Heartbeat {
                            session_id: sid.clone(),
                            timestamp_ms: now_ms(),
                        });
                        if params["willRetry"].as_bool() == Some(false) {
                            let err_msg = params["error"]["message"]
                                .as_str()
                                .unwrap_or("codex turn error")
                                .to_owned();
                            active_turns_ref.lock().await.remove(&sid);
                            let cancelled = {
                                let mut guard = sessions_ref.lock().await;
                                if let Some(st) = guard.get_mut(&sid) {
                                    st.turn_active = false;
                                    st.active_turn_id = None;
                                    let c = st.cancelled_by_host;
                                    st.cancelled_by_host = false;
                                    c
                                } else {
                                    false
                                }
                            };
                            if !cancelled && !intentional_stop.load(Ordering::SeqCst) {
                                let _ = events.send(HostEvent::Failed {
                                    session_id: sid,
                                    error: err_msg,
                                    recoverable: true,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }

            let mut drained = pending_reader.lock().await;
            for (_, tx) in drained.drain() {
                let _ = tx.send(Err(HostError::HostStopped(
                    "codex app-server stdout closed".into(),
                )));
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
                    let _ = tx.send(Err(HostError::HostStopped(
                        "codex app-server exited".into(),
                    )));
                }
            }
            if !stop_flag.load(Ordering::SeqCst) {
                Self::kill_pgid(pgid).await;
                {
                    let mut drained = pending_exit.lock().await;
                    for (_, tx) in drained.drain() {
                        let _ = tx.send(Err(HostError::HostStopped(
                            "codex app-server exited".into(),
                        )));
                    }
                }
                if initialized_exit.load(Ordering::SeqCst) {
                    let code = status.as_ref().ok().and_then(|s| s.code());
                    let err_detail = stderr_exit.lock().await.clone();
                    let error = match status {
                        Ok(s) if s.success() => {
                            if err_detail.is_empty() {
                                Some("codex app-server exited unexpectedly".into())
                            } else {
                                Some(err_detail)
                            }
                        }
                        Ok(s) => Some(if err_detail.is_empty() {
                            format!("codex app-server exited with status {s}")
                        } else {
                            err_detail
                        }),
                        Err(e) => Some(format!("codex app-server wait failed: {e}")),
                    };
                    let _ = events_exit.send(HostEvent::HostExited { code, error });
                }
            }
        });

        let handle = AppServerHandle {
            pgid,
            stdin_tx: stdin_tx.clone(),
            pending: pending.clone(),
            writer_task,
            reader_task,
            waiter_task,
        };
        *self.app_server.lock().await = Some(handle);
        if self.alive.load(Ordering::SeqCst) {
            if let Ok(mut g) = self.pid.write() {
                *g = Some(pid);
            }
            if let Ok(mut g) = self.pgid.write() {
                *g = Some(pgid);
            }
        }

        let init_res = self
            .send_rpc_request(
                &stdin_tx,
                &pending,
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "mpa-codex-host",
                        "title": null,
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": {
                        "experimentalApi": true,
                        "requestAttestation": false,
                        "optOutNotificationMethods": null,
                    },
                }),
                CODEX_INIT_TIMEOUT,
            )
            .await;

        let init_outcome = match init_res {
            Ok(reply) => {
                self.probe.initialize(HarnessKind::Codex, &reply);
                Self::send_initialized_notification(&stdin_tx).await
            }
            Err(err) => Err(err),
        };

        match init_outcome {
            Ok(()) => {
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
                if let Some(srv) = self.app_server.lock().await.take() {
                    Self::kill_pgid(srv.pgid).await;
                    super::host::stop_transport_tasks([
                        srv.writer_task,
                        srv.reader_task,
                        srv.waiter_task,
                    ])
                    .await;
                    let mut pending = srv.pending.lock().await;
                    for (_, tx) in pending.drain() {
                        let _ = tx.send(Err(HostError::HostStopped(
                            "codex app-server initialize failed".into(),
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
                    format!("codex app-server initialize failed: {err}")
                } else {
                    format!("codex app-server initialize failed: {err}; stderr: {err_tail}")
                }))
            }
        }
    }

    /// Check the actual app-server connected to this login. A discovery
    /// result from another process cannot authorize a level on its own.
    async fn open_thread(
        &self,
        stdin_tx: &mpsc::Sender<String>,
        pending: &PendingMap,
        method: &str,
        mut params: Value,
        effort: Option<&str>,
    ) -> Result<Value, HostError> {
        let requested = params["model"].as_str().map(str::to_owned);
        if let Some(level) = effort {
            let models = self
                .send_rpc_request(
                    stdin_tx,
                    pending,
                    "model/list",
                    json!({"limit":256}),
                    CODEX_CONTROL_TIMEOUT,
                )
                .await
                .inspect_err(|_| self.probe.reject_effort())?;
            let offered = requested.as_deref().is_some_and(|expected| {
                models["data"].as_array().into_iter().flatten().any(|row| {
                    row["model"].as_str().or_else(|| row["id"].as_str()) == Some(expected)
                        && row["supportedReasoningEfforts"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|v| v["reasoningEffort"] == level)
                })
            });
            if !offered {
                self.probe.reject_effort();
                return Err(HostError::InvalidConfig("host_effort_not_offered".into()));
            }
            params["config"]["model_reasoning_effort"] = json!(level);
            self.probe.sent_effort(HarnessKind::Codex, effort);
        }
        let result = self
            .send_rpc_request(stdin_tx, pending, method, params, CODEX_CONTROL_TIMEOUT)
            .await
            .map_err(|err| {
                if effort.is_some() && matches!(err, HostError::ExecutionFailed(_)) {
                    self.probe.reject_effort();
                    HostError::ExecutionFailed("host_effort_rejected".into())
                } else {
                    err
                }
            })?;
        self.probe.checked_model(
            requested.as_deref(),
            result["model"].as_str(),
            result["modelVersion"].as_str(),
        )?;
        self.probe.checked_effort(
            HarnessKind::Codex,
            effort,
            result["reasoningEffort"].as_str(),
        )?;
        Ok(result)
    }

    async fn send_turn_start(
        &self,
        stdin_tx: &mpsc::Sender<String>,
        pending: &PendingMap,
        session_id: &str,
        thread_id: &str,
        prompt: &str,
    ) -> Result<(), HostError> {
        let effort = {
            let mut guard = self.sessions.lock().await;
            if let Some(st) = guard.get_mut(session_id) {
                if !st.ready_for_prompts
                    || st.meta.external_session_id.as_deref() != Some(thread_id)
                {
                    return Err(HostError::SessionNotFound(session_id.into()));
                }
                st.turn_buffer.clear();
                st.turn_active = true;
                st.cancelled_by_host = false;
                st.active_turn_id = None;
                st.meta.effort.clone()
            } else {
                return Err(HostError::SessionNotFound(session_id.into()));
            }
        };
        let mut params = json!({
            "threadId": thread_id,
            "input": [{ "type": "text", "text": prompt, "text_elements": [] }],
        });
        if let Some(level) = &effort {
            params["effort"] = json!(level);
        }
        let res = self
            .send_rpc_request(
                stdin_tx,
                pending,
                "turn/start",
                params,
                CODEX_CONTROL_TIMEOUT,
            )
            .await;

        match res {
            Ok(val) => {
                if let Some(turn_id) = val["turn"]["id"]
                    .as_str()
                    .or_else(|| val["turnId"].as_str())
                    .filter(|s| !s.is_empty())
                {
                    let accepted = {
                        let mut guard = self.sessions.lock().await;
                        if let Some(st) = guard.get_mut(session_id) {
                            if st.turn_active
                                && !st.cancelled_turn_ids.contains(turn_id)
                                && !st.completed_turn_ids.iter().any(|t| t == turn_id)
                            {
                                st.active_turn_id = Some(turn_id.to_owned());
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if accepted {
                        self.active_turns
                            .lock()
                            .await
                            .insert(session_id.to_owned(), turn_id.to_owned());
                    }
                }
                Ok(())
            }
            Err(err) => {
                let rejected = effort.is_some() && matches!(err, HostError::ExecutionFailed(_));
                if let Some(st) = self.sessions.lock().await.get_mut(session_id) {
                    st.turn_active = false;
                    if rejected {
                        st.ready_for_prompts = false;
                    }
                }
                if rejected {
                    self.probe.reject_effort();
                    return Err(HostError::ExecutionFailed("host_effort_rejected".into()));
                }
                Err(err)
            }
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

    async fn spawn_headless_codex_session(
        &self,
        args_in: HeadlessSessionArgs<'_>,
    ) -> Result<Option<String>, HostError> {
        let HeadlessSessionArgs {
            cfg,
            codex_home,
            meta_dir,
            runtime_state_path,
            session_id,
            subagent_role,
            model,
            effort,
            working_dir,
            prompt,
            resume_target,
        } = args_in;

        let codex_bin = Self::resolve_codex_binary()
            .ok_or_else(|| HostError::Unavailable("codex binary not found".into()))?;

        let sandbox_mode = self.sandbox_for_session(cfg, subagent_role);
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
            if let Some(tid) = resume_target.map(str::trim).filter(|s| !s.is_empty()) {
                Self::record_runtime_session_role(
                    &self.runtime_state_lock,
                    runtime_state_path,
                    tid,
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
            return Err(HostError::HostStopped("codex host stopped".into()));
        }

        let mut args: Vec<String> = Vec::new();
        if let Some(thread_id) = resume_target.map(str::trim).filter(|s| !s.is_empty()) {
            args.extend([
                "exec".to_owned(),
                "resume".to_owned(),
                "--dangerously-bypass-hook-trust".to_owned(),
                "--json".to_owned(),
                "--skip-git-repo-check".to_owned(),
                "-c".to_owned(),
                format!("features.shell_tool={}", cfg.native_member()),
                "-c".to_owned(),
                format!("features.view_image={}", cfg.native_member()),
                "-c".to_owned(),
                "approval_policy=\"never\"".to_owned(),
                "-c".to_owned(),
                format!("sandbox_mode=\"{sandbox_mode}\""),
            ]);
            if let Some(level) = effort {
                args.push("-c".to_owned());
                args.push(format!(
                    "model_reasoning_effort={}",
                    Self::toml_escape(level)
                ));
            }
            if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
                args.push("-m".to_owned());
                args.push(m.to_owned());
            }
            args.push(thread_id.to_owned());
            if prompt.starts_with('-') {
                args.push("--".to_owned());
            }
            args.push(prompt.to_owned());
        } else {
            args.extend([
                "exec".to_owned(),
                "--dangerously-bypass-hook-trust".to_owned(),
                "--json".to_owned(),
                "--skip-git-repo-check".to_owned(),
                "-C".to_owned(),
                working_dir.display().to_string(),
                "-s".to_owned(),
                sandbox_mode.to_owned(),
                "-c".to_owned(),
                format!("features.shell_tool={}", cfg.native_member()),
                "-c".to_owned(),
                format!("features.view_image={}", cfg.native_member()),
                "-c".to_owned(),
                "approval_policy=\"never\"".to_owned(),
            ]);
            if let Some(level) = effort {
                args.push("-c".to_owned());
                args.push(format!(
                    "model_reasoning_effort={}",
                    Self::toml_escape(level)
                ));
            }
            if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
                args.push("-m".to_owned());
                args.push(m.to_owned());
            }
            if prompt.starts_with('-') {
                args.push("--".to_owned());
            }
            args.push(prompt.to_owned());
        }

        self.probe.sent_effort(HarnessKind::Codex, effort);
        let mut extra_env = vec![
            ("CODEX_HOME".into(), codex_home.display().to_string()),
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

        let extract_thread_id = |line: &str| -> Option<String> {
            let val = serde_json::from_str::<Value>(line.trim()).ok()?;
            if val["type"].as_str() == Some("thread.started") {
                return val["thread_id"]
                    .as_str()
                    .or_else(|| val["threadId"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            None
        };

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
                        if let Some(tid) = extract_thread_id(&text) {
                            captured_ext = Some(tid.clone());
                            if host_role == HostRole::Subagent {
                                Self::record_runtime_session_role(
                                    &runtime_state_lock,
                                    &state_path_buf,
                                    &tid,
                                    effective_sub_role,
                                    &req_seq_ref,
                                )
                                .await;
                                recorded_ext = true;
                            }
                            if let Some(st) = sessions_ref.lock().await.get_mut(&sid_owned) {
                                st.meta.external_session_id = Some(tid);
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
                                if let Some(tid) = extract_thread_id(line) {
                                    captured_ext = Some(tid);
                                    break;
                                }
                            }
                        }
                        let tid_to_record = captured_ext.clone();
                        if !recorded_ext {
                            if let Some(ref tid) = tid_to_record {
                                if host_role == HostRole::Subagent {
                                    Self::record_runtime_session_role(
                                        &runtime_state_lock,
                                        &state_path_buf,
                                        tid,
                                        effective_sub_role,
                                        &req_seq_ref,
                                    )
                                    .await;
                                }
                            }
                        }
                        if let Some(st) = sessions_ref.lock().await.get_mut(&sid_owned) {
                            if let Some(ref tid) = tid_to_record {
                                st.meta.external_session_id = Some(tid.clone());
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
                &codex_bin,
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

impl HarnessHost for CodexHost {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Codex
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
                    "CodexHost role mismatch: host is {}, config is {}",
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

            let (codex_home, meta_dir, config_toml_path, hooks_json_path, runtime_state_path) = {
                let _state_guard = self.runtime_state_lock.lock().await;
                self.prepare_isolated_codex_home(config)?
            };

            if let Ok(mut g) = self.codex_home.write() {
                *g = Some(codex_home.clone());
            }
            if let Ok(mut g) = self.meta_dir.write() {
                *g = Some(meta_dir);
            }
            if let Ok(mut g) = self.config_toml_path.write() {
                *g = Some(config_toml_path);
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
                match self.start_multiplexed(&sanitized_cfg, &codex_home).await {
                    Ok(info) => return Ok(info),
                    Err(err) if config.configured_effort().is_some() => return Err(err),
                    Err(HostError::Unavailable(reason)) => {
                        if Self::resolve_codex_binary().is_none() {
                            return Err(HostError::Unavailable(format!(
                                "codex app-server unavailable ({reason}) and no codex CLI binary found"
                            )));
                        }
                    }
                    Err(err) => return Err(err),
                }
            }

            config.check_fallback()?;
            if Self::resolve_codex_binary().is_none() {
                return Err(HostError::Unavailable(
                    "codex CLI binary not found for HeadlessFallback".into(),
                ));
            }
            if Self::resolve_hook_script().is_none() {
                return Err(HostError::Unavailable(
                    "codex plugin hook script plugins/codex/hooks/mpa-hook.mjs not found".into(),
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
                return Err(HostError::HostStopped("codex host is not running".into()));
            }
            if spec.role != self.role {
                return Err(HostError::InvalidConfig(format!(
                    "session role {} does not match CodexHost role {}",
                    spec.role.as_str(),
                    self.role.as_str()
                )));
            }

            let cfg = self
                .config
                .lock()
                .await
                .clone()
                .ok_or_else(|| HostError::HostStopped("codex host config missing".into()))?;
            if !self.is_alive() {
                return Err(HostError::HostStopped("codex host is not running".into()));
            }
            let codex_home = self.isolated_codex_home().ok_or_else(|| {
                HostError::HostStopped("codex isolated CODEX_HOME missing".into())
            })?;
            let meta_dir = self
                .meta_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .ok_or_else(|| HostError::HostStopped("codex meta_dir missing".into()))?;
            let runtime_state_path = self
                .runtime_state_path()
                .ok_or_else(|| HostError::HostStopped("codex runtime_state_path missing".into()))?;

            if cfg.source_ref.is_some() && spec.resume_from.is_some() {
                return Err(HostError::InvalidConfig("use_bound_resume_session".into()));
            }
            self.probe.begin_session();
            let effort = cfg.session_effort(spec.effort.as_deref())?;
            let resolved_model = self
                .resolve_model(spec.model.as_deref(), &cfg)
                .map(str::to_owned);
            let abs_cwd = Self::abs_path(&spec.working_dir);
            let sandbox = self.sandbox_for_session(&cfg, spec.subagent_role);

            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                if let Some(previous) = self.sessions.lock().await.get_mut(&spec.session_id) {
                    previous.ready_for_prompts = false;
                }
                let (stdin_tx, pending) = {
                    let guard = self.app_server.lock().await;
                    let srv = guard.as_ref().ok_or_else(|| {
                        HostError::HostStopped("codex app-server host gone".into())
                    })?;
                    (srv.stdin_tx.clone(), srv.pending.clone())
                };

                let mut params = json!({
                    "cwd": abs_cwd.display().to_string(),
                    "approvalPolicy": "never",
                    "sandbox": sandbox,
                    "developerInstructions": spec.system_prompt,
                    "config": {
                        "features.shell_tool": cfg.native_member(),
                        "features.view_image": cfg.native_member(),
                    },
                });
                if let Some(ref m) = resolved_model {
                    params["model"] = Value::String(m.clone());
                }

                let start_res = self
                    .open_thread(
                        &stdin_tx,
                        &pending,
                        "thread/start",
                        params,
                        effort.as_deref(),
                    )
                    .await?;
                let thread_id = start_res["thread"]["id"]
                    .as_str()
                    .or_else(|| start_res["threadId"].as_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::Protocol("codex thread/start missing thread.id".into())
                    })?
                    .to_owned();

                let meta = CodexSessionMeta {
                    effort: effort.clone(),
                    session_id: spec.session_id.clone(),
                    role: spec.role,
                    subagent_role: spec.subagent_role,
                    model: resolved_model,
                    system_prompt: spec.system_prompt.clone(),
                    working_dir: abs_cwd,
                    external_session_id: Some(thread_id.clone()),
                };

                self.thread_to_mpa
                    .lock()
                    .await
                    .insert(thread_id.clone(), spec.session_id.clone());
                self.sessions.lock().await.insert(
                    spec.session_id.clone(),
                    CodexSessionState {
                        ready_for_prompts: true,
                        meta: meta.clone(),
                        turn_buffer: String::new(),
                        turn_active: false,
                        cancelled_by_host: false,
                        active_turn_id: None,
                        cancelled_turn_ids: HashSet::new(),
                        completed_turn_ids: VecDeque::new(),
                        headless_capture_done: None,
                        headless_capture_task: None,
                    },
                );
                Self::persist_session_meta(&meta_dir, &meta);

                if !spec.initial_prompt.trim().is_empty() {
                    self.send_turn_start(
                        &stdin_tx,
                        &pending,
                        &spec.session_id,
                        &thread_id,
                        &spec.initial_prompt,
                    )
                    .await?;
                }

                return Ok(SessionStartInfo {
                    session_id: spec.session_id.clone(),
                    external_session_id: Some(thread_id),
                });
            }

            // HeadlessFallback
            if !self.is_alive() || !self.headless.is_alive() {
                return Err(HostError::HostStopped("codex host is not running".into()));
            }
            let full_prompt =
                Self::combine_system_and_prompt(&spec.system_prompt, &spec.initial_prompt);
            let meta = CodexSessionMeta {
                effort: effort.clone(),
                session_id: spec.session_id.clone(),
                role: spec.role,
                subagent_role: spec.subagent_role,
                model: resolved_model.clone(),
                system_prompt: spec.system_prompt.clone(),
                working_dir: abs_cwd.clone(),
                external_session_id: spec.resume_from.clone(),
            };
            Self::persist_session_meta(&meta_dir, &meta);
            if let Some(prev) = self.sessions.lock().await.insert(
                spec.session_id.clone(),
                CodexSessionState {
                    ready_for_prompts: true,
                    meta,
                    turn_buffer: String::new(),
                    turn_active: true,
                    cancelled_by_host: false,
                    active_turn_id: None,
                    cancelled_turn_ids: HashSet::new(),
                    completed_turn_ids: VecDeque::new(),
                    headless_capture_done: None,
                    headless_capture_task: None,
                },
            ) {
                if let Some(h) = prev.headless_capture_task {
                    h.abort();
                }
            }

            let ext_id = self
                .spawn_headless_codex_session(HeadlessSessionArgs {
                    cfg: &cfg,
                    effort: effort.as_deref(),
                    codex_home: &codex_home,
                    meta_dir: &meta_dir,
                    runtime_state_path: &runtime_state_path,
                    session_id: &spec.session_id,
                    subagent_role: spec.subagent_role,
                    model: resolved_model.as_deref(),
                    working_dir: &abs_cwd,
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
                return Err(HostError::HostStopped("codex host is not running".into()));
            }

            let cfg = self
                .config
                .lock()
                .await
                .clone()
                .ok_or_else(|| HostError::HostStopped("codex host config missing".into()))?;
            if !self.is_alive() {
                return Err(HostError::HostStopped("codex host is not running".into()));
            }
            let codex_home = self.isolated_codex_home().ok_or_else(|| {
                HostError::HostStopped("codex isolated CODEX_HOME missing".into())
            })?;
            let meta_dir = self
                .meta_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .ok_or_else(|| HostError::HostStopped("codex meta_dir missing".into()))?;
            let runtime_state_path = self
                .runtime_state_path()
                .ok_or_else(|| HostError::HostStopped("codex runtime_state_path missing".into()))?;

            // Wait for any in-flight headless thread_id capture before reading cached meta.
            let capture_rx = {
                let guard = self.sessions.lock().await;
                guard
                    .get(session_id)
                    .and_then(|st| st.headless_capture_done.clone())
            };
            if let Some(mut rx) = capture_rx {
                let _ = tokio::time::timeout(CODEX_CAPTURE_WAIT_TIMEOUT, rx.wait_for(|&done| done))
                    .await;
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
            let sandbox = self.sandbox_for_session(&cfg, sub_role);

            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                if let Some(previous) = self.sessions.lock().await.get_mut(session_id) {
                    previous.ready_for_prompts = false;
                }
                let (stdin_tx, pending) = {
                    let guard = self.app_server.lock().await;
                    let srv = guard.as_ref().ok_or_else(|| {
                        HostError::HostStopped("codex app-server host gone".into())
                    })?;
                    (srv.stdin_tx.clone(), srv.pending.clone())
                };

                let thread_id = if let Some(target_thread) = effective_ext {
                    let mut params = json!({
                        "threadId": target_thread,
                        "cwd": working_dir.display().to_string(),
                        "approvalPolicy": "never",
                        "sandbox": sandbox,
                        "developerInstructions": system_prompt,
                        "config": {
                            "features.shell_tool": cfg.native_member(),
                            "features.view_image": cfg.native_member(),
                        },
                    });
                    if let Some(ref m) = model_owned {
                        params["model"] = Value::String(m.clone());
                    }
                    let res = self
                        .open_thread(
                            &stdin_tx,
                            &pending,
                            "thread/resume",
                            params,
                            effort.as_deref(),
                        )
                        .await?;
                    res["thread"]["id"]
                        .as_str()
                        .or_else(|| res["threadId"].as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&target_thread)
                        .to_owned()
                } else {
                    let mut params = json!({
                        "cwd": working_dir.display().to_string(),
                        "approvalPolicy": "never",
                        "sandbox": sandbox,
                        "developerInstructions": system_prompt,
                        "config": {
                            "features.shell_tool": cfg.native_member(),
                            "features.view_image": cfg.native_member(),
                        },
                    });
                    if let Some(ref m) = model_owned {
                        params["model"] = Value::String(m.clone());
                    }
                    let res = self
                        .open_thread(
                            &stdin_tx,
                            &pending,
                            "thread/start",
                            params,
                            effort.as_deref(),
                        )
                        .await?;
                    res["thread"]["id"]
                        .as_str()
                        .or_else(|| res["threadId"].as_str())
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            HostError::Protocol("codex thread/start missing thread.id".into())
                        })?
                        .to_owned()
                };

                let mut meta = cached_meta.unwrap_or(CodexSessionMeta {
                    effort: effort.clone(),
                    session_id: session_id.to_owned(),
                    role: self.role,
                    subagent_role: sub_role,
                    model: model_owned,
                    system_prompt,
                    working_dir,
                    external_session_id: None,
                });
                meta.external_session_id = Some(thread_id.clone());

                self.thread_to_mpa
                    .lock()
                    .await
                    .insert(thread_id.clone(), session_id.to_owned());
                {
                    let mut guard = self.sessions.lock().await;
                    let entry =
                        guard
                            .entry(session_id.to_owned())
                            .or_insert_with(|| CodexSessionState {
                                ready_for_prompts: true,
                                meta: meta.clone(),
                                turn_buffer: String::new(),
                                turn_active: false,
                                cancelled_by_host: false,
                                active_turn_id: None,
                                cancelled_turn_ids: HashSet::new(),
                                completed_turn_ids: VecDeque::new(),
                                headless_capture_done: None,
                                headless_capture_task: None,
                            });
                    entry.meta = meta.clone();
                    entry.ready_for_prompts = true;
                }
                Self::persist_session_meta(&meta_dir, &meta);

                if !prompt.trim().is_empty() {
                    self.send_turn_start(&stdin_tx, &pending, session_id, &thread_id, prompt)
                        .await?;
                }

                return Ok(SessionStartInfo {
                    session_id: session_id.to_owned(),
                    external_session_id: Some(thread_id),
                });
            }

            // HeadlessFallback resume
            let mut meta = cached_meta.unwrap_or(CodexSessionMeta {
                effort: effort.clone(),
                session_id: session_id.to_owned(),
                role: self.role,
                subagent_role: sub_role,
                model: model_owned.clone(),
                system_prompt,
                working_dir: working_dir.clone(),
                external_session_id: effective_ext.clone(),
            });
            meta.external_session_id = effective_ext.clone();
            Self::persist_session_meta(&meta_dir, &meta);
            {
                let mut guard = self.sessions.lock().await;
                let entry =
                    guard
                        .entry(session_id.to_owned())
                        .or_insert_with(|| CodexSessionState {
                            ready_for_prompts: true,
                            meta: meta.clone(),
                            turn_buffer: String::new(),
                            turn_active: true,
                            cancelled_by_host: false,
                            active_turn_id: None,
                            cancelled_turn_ids: HashSet::new(),
                            completed_turn_ids: VecDeque::new(),
                            headless_capture_done: None,
                            headless_capture_task: None,
                        });
                entry.meta = meta;
                entry.turn_active = true;
            }

            let next_ext = self
                .spawn_headless_codex_session(HeadlessSessionArgs {
                    cfg: &cfg,
                    effort: effort.as_deref(),
                    codex_home: &codex_home,
                    meta_dir: &meta_dir,
                    runtime_state_path: &runtime_state_path,
                    session_id,
                    subagent_role: sub_role,
                    model: model_owned.as_deref(),
                    working_dir: &working_dir,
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
                return Err(HostError::HostStopped("codex host is not running".into()));
            }
            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let (stdin_tx, pending) = {
                    let guard = self.app_server.lock().await;
                    let srv = guard.as_ref().ok_or_else(|| {
                        HostError::HostStopped("codex app-server host gone".into())
                    })?;
                    (srv.stdin_tx.clone(), srv.pending.clone())
                };
                let thread_id = {
                    let guard = self.sessions.lock().await;
                    guard
                        .get(session_id)
                        .and_then(|st| st.meta.external_session_id.clone())
                }
                .ok_or_else(|| {
                    HostError::SessionNotFound(format!("codex session '{session_id}' not found"))
                })?;

                self.send_turn_start(&stdin_tx, &pending, session_id, &thread_id, prompt)
                    .await?;
                return Ok(());
            }

            // HeadlessFallback follow-up turn uses `codex exec resume`
            self.resume_session(session_id, None, prompt).await?;
            Ok(())
        })
    }

    fn cancel_session<'a>(&'a self, session_id: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.interactions.close(session_id);
            let mode = self.mode.read().ok().and_then(|g| *g);
            if mode == Some(HostExecutionMode::Multiplexed) {
                let turn_from_map = self.active_turns.lock().await.remove(session_id);
                let (thread_id, turn_from_state) = {
                    let mut guard = self.sessions.lock().await;
                    if let Some(st) = guard.get_mut(session_id) {
                        st.cancelled_by_host = true;
                        st.turn_active = false;
                        let t = st.active_turn_id.take();
                        (st.meta.external_session_id.clone(), t)
                    } else {
                        (None, None)
                    }
                };
                let turn_id = turn_from_state.or(turn_from_map);
                if let Some(ref t) = turn_id {
                    if let Some(st) = self.sessions.lock().await.get_mut(session_id) {
                        if st.cancelled_turn_ids.len() >= 64 {
                            st.cancelled_turn_ids.clear();
                        }
                        st.cancelled_turn_ids.insert(t.clone());
                    }
                }
                if let (Some(tid), Some(turn)) = (thread_id, turn_id) {
                    let rpc_opt = {
                        let guard = self.app_server.lock().await;
                        guard
                            .as_ref()
                            .map(|s| (s.stdin_tx.clone(), s.pending.clone()))
                    };
                    if let Some((stdin_tx, pending)) = rpc_opt {
                        let _ = self
                            .send_rpc_request(
                                &stdin_tx,
                                &pending,
                                "turn/interrupt",
                                json!({
                                    "threadId": tid,
                                    "turnId": turn,
                                }),
                                CODEX_INTERRUPT_TIMEOUT,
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
            self.alive.store(false, Ordering::SeqCst);

            if let Some(srv) = self.app_server.lock().await.take() {
                drop(srv.stdin_tx);
                Self::kill_pgid(srv.pgid).await;
                super::host::stop_transport_tasks([
                    srv.writer_task,
                    srv.reader_task,
                    srv.waiter_task,
                ])
                .await;
                let mut pending = srv.pending.lock().await;
                for (_, tx) in pending.drain() {
                    let _ = tx.send(Err(HostError::HostStopped("codex host stopped".into())));
                }
            }

            {
                let mut guard = self.sessions.lock().await;
                for st in guard.values_mut() {
                    if let Some(h) = st.headless_capture_task.take() {
                        h.abort();
                    }
                    st.headless_capture_done = None;
                    st.turn_active = false;
                }
            }
            self.thread_to_mpa.lock().await.clear();
            self.active_turns.lock().await.clear();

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
