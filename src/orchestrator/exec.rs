use crate::control_plane::ControlPlaneHandle;
use crate::memory::config::validate_ai_agent_id;
use crate::store::mint_random_hex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::future::Future;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::sync::{oneshot, watch, Mutex as AsyncMutex, OwnedRwLockReadGuard, Semaphore};
use tokio::task::JoinSet;

pub const EXEC_SOCK_FILE: &str = "exec.sock";
pub const DEFAULT_TIMEOUT_SEC: u64 = 120;
pub const MAX_TIMEOUT_SEC: u64 = 86_400;
pub const DEFAULT_OUTPUT_LIMIT: usize = 64 * 1024;
pub const MAX_RAW_OUTPUT_LIMIT: usize = 512 * 1024;
pub const MAX_JOB_BUFFER_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_MCP_FRAME_BYTES: usize = 2 * 1024 * 1024;
pub const EXEC_FRAME_MAX_BYTES: usize = 64 * 1024;
pub const KILL_GRACE_MS: u64 = 250;
pub const DRAIN_TIMEOUT_MS: u64 = 500;
pub const HEARTBEAT_THROTTLE_MS: i64 = 1_000;
const MAX_EXEC_CLIENTS: usize = 512;
const MAX_INFLIGHT_PER_CONN: usize = 64;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Debug, Clone)]
pub enum ExecError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    Io(String),
    Internal(String),
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg)
            | Self::NotFound(msg)
            | Self::Conflict(msg)
            | Self::Io(msg)
            | Self::Internal(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ExecError {}

impl ExecError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid_exec_request",
            Self::NotFound(_) => "exec_job_not_found",
            Self::Conflict(_) => "exec_job_conflict",
            Self::Io(_) => "exec_io_error",
            Self::Internal(_) => "exec_internal_error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecJobState {
    Running,
    Exited,
    Killed,
    TimedOut,
    Failed,
}

impl ExecJobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Killed => "killed",
            Self::TimedOut => "timed_out",
            Self::Failed => "failed",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }

    pub fn as_store_status(self, exit_code: Option<i64>) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Exited => match exit_code {
                Some(0) | None => "completed",
                Some(_) => "failed",
            },
            Self::Failed => "failed",
            Self::Killed => "killed",
            Self::TimedOut => "timed_out",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BashStartRequest {
    pub command: String,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub timeout_sec: Option<u64>,
    #[serde(default)]
    pub owner_agent_id: Option<String>,
    #[serde(default)]
    pub subagent_id: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BashStartResult {
    pub job_id: String,
    pub pgid: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BashStatusResult {
    pub job_id: String,
    pub state: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub pgid: i32,
    pub last_output_ms: i64,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BashOutputResult {
    pub data: String,
    pub next_offset: u64,
    pub total_bytes: u64,
    pub eof: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BashKillResult {
    pub job_id: String,
    pub state: String,
    pub status: String,
    pub killed: bool,
    pub exit_code: Option<i64>,
    pub pgid: i32,
}

#[derive(Debug, Clone)]
pub struct ExecJobStartInfo {
    pub job_id: String,
    pub owner_agent_id: Option<String>,
    pub subagent_id: Option<String>,
    pub project_name: Option<String>,
    pub pgid: i32,
    pub pid: u32,
    pub command: String,
    pub cwd: String,
    pub timeout_sec: u64,
    pub started_ms: i64,
}

#[derive(Debug, Clone)]
pub struct ExecJobFinishInfo {
    pub job_id: String,
    pub owner_agent_id: Option<String>,
    pub state: ExecJobState,
    pub exit_code: Option<i64>,
    pub last_output_ms: i64,
    pub finished_ms: i64,
}

pub type ExecHookFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

pub trait ExecPersistenceHook: Send + Sync {
    fn admit_job(&self) -> Result<Option<OwnedRwLockReadGuard<()>>, ExecError> {
        Ok(None)
    }

    fn on_job_started<'a>(&'a self, info: ExecJobStartInfo) -> ExecHookFuture<'a, bool>;
    fn on_job_output<'a>(
        &'a self,
        job_id: &'a str,
        owner_agent_id: &'a str,
        last_output_ms: i64,
    ) -> ExecHookFuture<'a, ()>;
    fn on_job_finished<'a>(&'a self, info: ExecJobFinishInfo) -> ExecHookFuture<'a, ()>;
    fn resolve_agent_workspace<'a>(
        &'a self,
        _owner_agent_id: &'a str,
        _project_name: Option<&'a str>,
    ) -> ExecHookFuture<'a, Option<PathBuf>> {
        Box::pin(async { Ok(None) })
    }
}

#[derive(Debug, Default)]
pub struct NoopExecHook;

impl ExecPersistenceHook for NoopExecHook {
    fn on_job_started<'a>(&'a self, _info: ExecJobStartInfo) -> ExecHookFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }

    fn on_job_output<'a>(
        &'a self,
        _job_id: &'a str,
        _owner_agent_id: &'a str,
        _last_output_ms: i64,
    ) -> ExecHookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn on_job_finished<'a>(&'a self, _info: ExecJobFinishInfo) -> ExecHookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Clone)]
pub struct ControlPlaneExecHook {
    cp: ControlPlaneHandle,
}

impl ControlPlaneExecHook {
    pub fn new(cp: ControlPlaneHandle) -> Self {
        Self { cp }
    }
}

impl ExecPersistenceHook for ControlPlaneExecHook {
    fn admit_job(&self) -> Result<Option<OwnedRwLockReadGuard<()>>, ExecError> {
        let guard = self
            .cp
            .exec_admission
            .clone()
            .try_read_owned()
            .map_err(|_| ExecError::Conflict("upgrade_busy".into()))?;
        // A request on an already connected socket can outlive the pause.
        if self.cp.memory().draining() {
            return Err(ExecError::Conflict("maintenance_active".into()));
        }
        Ok(Some(guard))
    }

    fn on_job_started<'a>(&'a self, info: ExecJobStartInfo) -> ExecHookFuture<'a, bool> {
        Box::pin(async move {
            let Some(ref owner_id) = info.owner_agent_id else {
                return Ok(false);
            };
            self.cp
                .upsert_exec_job(
                    &info.job_id,
                    owner_id,
                    info.subagent_id.as_deref(),
                    info.project_name.as_deref(),
                    Some(i64::from(info.pgid)),
                    Some(i64::from(info.pid)),
                    &info.command,
                    &info.cwd,
                    info.timeout_sec as i64,
                    None,
                )
                .await
                .map_err(|e| e.to_string())?;
            let _ = self
                .cp
                .touch_heartbeat(owner_id, Some(info.started_ms))
                .await;
            Ok(true)
        })
    }

    fn on_job_output<'a>(
        &'a self,
        job_id: &'a str,
        owner_agent_id: &'a str,
        last_output_ms: i64,
    ) -> ExecHookFuture<'a, ()> {
        Box::pin(async move {
            let _ = self
                .cp
                .update_exec_job(job_id, "running", None, Some(last_output_ms))
                .await;
            self.cp
                .touch_heartbeat(owner_agent_id, Some(last_output_ms))
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }

    fn on_job_finished<'a>(&'a self, info: ExecJobFinishInfo) -> ExecHookFuture<'a, ()> {
        Box::pin(async move {
            let Some(ref owner_id) = info.owner_agent_id else {
                return Ok(());
            };
            let store_status = info.state.as_store_status(info.exit_code);
            self.cp
                .update_exec_job(
                    &info.job_id,
                    store_status,
                    info.exit_code,
                    Some(info.last_output_ms),
                )
                .await
                .map_err(|e| e.to_string())?;
            let _ = self
                .cp
                .touch_heartbeat(owner_id, Some(info.finished_ms))
                .await;
            Ok(())
        })
    }

    fn resolve_agent_workspace<'a>(
        &'a self,
        owner_agent_id: &'a str,
        project_name: Option<&'a str>,
    ) -> ExecHookFuture<'a, Option<PathBuf>> {
        Box::pin(async move {
            let Ok(agent) = self.cp.get_agent(owner_agent_id).await else {
                return Ok(None);
            };
            if agent.is_leader {
                return Err("project_leader_cannot_execute".into());
            }
            if let Some(expected_proj) = project_name {
                if agent.project_name.as_deref() != Some(expected_proj) {
                    return Ok(None);
                }
            }
            Ok(agent
                .workspace_path
                .filter(|s| !s.is_empty())
                .map(PathBuf::from))
        })
    }
}

struct JobRuntime {
    state: ExecJobState,
    exit_code: Option<i64>,
    pgid: i32,
    started_ms: i64,
    last_output_ms: i64,
    finished_ms: Option<i64>,
    streams_closed: bool,
    buf: VecDeque<u8>,
    base_offset: u64,
    total_bytes: u64,
    persisted: bool,
    last_heartbeat_sent_ms: i64,
}

struct JobEntry {
    job_id: String,
    owner_agent_id: Option<String>,
    subagent_id: Option<String>,
    runtime: StdMutex<JobRuntime>,
    cancel_tx: StdMutex<Option<oneshot::Sender<()>>>,
    done_rx: watch::Receiver<bool>,
}

struct ExecManagerInner {
    jobs: StdMutex<HashMap<String, Arc<JobEntry>>>,
    session_jobs: StdMutex<HashMap<String, HashSet<String>>>,
    subagent_jobs: StdMutex<HashMap<String, HashSet<String>>>,
    hook: Arc<dyn ExecPersistenceHook>,
    seq: AtomicU64,
}

impl ExecManagerInner {
    fn new(hook: Arc<dyn ExecPersistenceHook>) -> Self {
        Self {
            jobs: StdMutex::new(HashMap::new()),
            session_jobs: StdMutex::new(HashMap::new()),
            subagent_jobs: StdMutex::new(HashMap::new()),
            hook,
            seq: AtomicU64::new(1),
        }
    }

    fn next_job_id(&self) -> String {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        match mint_random_hex(6) {
            Ok(hex) => format!("exec-{hex}-{seq}"),
            Err(_) => format!("exec-{}-{seq}", now_ms()),
        }
    }

    fn force_kill_jobs_sync(&self, target_jobs: Vec<Arc<JobEntry>>) {
        let mut active_pgids = Vec::new();
        for job in &target_jobs {
            if let Some(tx) = job
                .cancel_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                let _ = tx.send(());
            }
            let rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if !rt.state.is_terminal() && rt.pgid > 1 {
                active_pgids.push(rt.pgid);
            }
        }
        if active_pgids.is_empty() {
            return;
        }
        for &pgid in &active_pgids {
            unsafe {
                libc::kill(-pgid, libc::SIGTERM);
            }
        }
        std::thread::sleep(Duration::from_millis(25));
        for &pgid in &active_pgids {
            unsafe {
                if libc::kill(-pgid, 0) == 0 {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
    }

    fn force_kill_session_sync(&self, session_id: &str) {
        let job_ids: Vec<String> = {
            let guard = self.session_jobs.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .get(session_id)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default()
        };
        if job_ids.is_empty() {
            return;
        }
        let entries: Vec<Arc<JobEntry>> = {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            job_ids
                .iter()
                .filter_map(|id| jobs.get(id).cloned())
                .collect()
        };
        self.force_kill_jobs_sync(entries);
    }

    fn force_kill_all_sync(&self) {
        let entries: Vec<Arc<JobEntry>> = {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.values().cloned().collect()
        };
        self.force_kill_jobs_sync(entries);
    }
}

struct ExecDropGuard {
    inner: Arc<ExecManagerInner>,
}

impl Drop for ExecDropGuard {
    fn drop(&mut self) {
        self.inner.force_kill_all_sync();
    }
}

#[derive(Clone)]
pub struct ExecManager {
    inner: Arc<ExecManagerInner>,
    _drop_guard: Arc<ExecDropGuard>,
}

impl Default for ExecManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ExecManager {
    pub fn new() -> Self {
        Self::with_hook(Arc::new(NoopExecHook))
    }

    pub fn with_hook(hook: Arc<dyn ExecPersistenceHook>) -> Self {
        let inner = Arc::new(ExecManagerInner::new(hook));
        let drop_guard = Arc::new(ExecDropGuard {
            inner: inner.clone(),
        });
        Self {
            inner,
            _drop_guard: drop_guard,
        }
    }

    pub async fn bash_start(&self, req: BashStartRequest) -> Result<BashStartResult, ExecError> {
        if req.command.trim().is_empty() {
            return Err(ExecError::Invalid("command must not be empty".into()));
        }
        if req.command.contains('\0') {
            return Err(ExecError::Invalid(
                "command must not contain NUL bytes".into(),
            ));
        }
        let timeout_sec = match req.timeout_sec {
            Some(0) => {
                return Err(ExecError::Invalid(
                    "timeout_sec must be greater than 0".into(),
                ))
            }
            Some(t) if t > MAX_TIMEOUT_SEC => {
                return Err(ExecError::Invalid(format!(
                    "timeout_sec must not exceed {MAX_TIMEOUT_SEC}"
                )))
            }
            Some(t) => t,
            None => DEFAULT_TIMEOUT_SEC,
        };
        if let Some(ref owner_id) = req.owner_agent_id {
            validate_ai_agent_id(owner_id).map_err(ExecError::Invalid)?;
        }

        let validate_cwd_dir = |path: PathBuf| -> Result<PathBuf, ExecError> {
            if path.as_os_str().is_empty() {
                return Err(ExecError::Invalid("cwd must not be empty".into()));
            }
            match fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => Ok(path),
                Ok(_) => Err(ExecError::Invalid(format!(
                    "cwd '{}' is not a directory",
                    path.display()
                ))),
                Err(e) => Err(ExecError::Invalid(format!(
                    "cwd '{}' is invalid: {e}",
                    path.display()
                ))),
            }
        };

        // The role check also applies when the caller supplies an explicit cwd.
        let hook_ws = if let Some(ref owner_id) = req.owner_agent_id {
            self.inner
                .hook
                .resolve_agent_workspace(owner_id, req.project_name.as_deref())
                .await
                .map_err(ExecError::Invalid)?
                .filter(|p| p.is_dir())
        } else {
            None
        };
        let cwd = match req.cwd {
            Some(path) => validate_cwd_dir(path)?,
            None => match hook_ws {
                Some(ws) => ws,
                None => {
                    if let Some(env_cwd) =
                        std::env::var_os("MPA_EXEC_DEFAULT_CWD").filter(|v| !v.is_empty())
                    {
                        validate_cwd_dir(PathBuf::from(env_cwd))?
                    } else {
                        std::env::current_dir().map_err(|e| {
                            ExecError::Io(format!("failed to determine current directory: {e}"))
                        })?
                    }
                }
            },
        };

        let mut cmd = Command::new("bash");
        cmd.arg("-c")
            .arg(&req.command)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("AGENT_CHANNEL_ID")
            .env_remove("AGENT_CHANNEL_TOKEN")
            .env_remove("AGENT_CHANNEL_CREDENTIALS_FILE")
            .env_remove("AGENT_CHANNEL_STATE_DIR")
            .env_remove("MPA_SESSION_NONCE")
            .env_remove("CHANNEL_ID")
            .env_remove("CHANNEL_TOKEN")
            .env_remove("CHANNEL_STATE_DIR")
            .process_group(0);

        // Acquire before spawning and move the guard into the supervisor.
        // Disconnecting during on_job_started must not release a live job.
        let admission = self.inner.hook.admit_job()?;
        let mut child = cmd
            .spawn()
            .map_err(|e| ExecError::Io(format!("failed to spawn bash process: {e}")))?;

        let pid = child.id().ok_or_else(|| {
            ExecError::Internal("spawned process exited before pid could be read".into())
        })?;
        let pgid = i32::try_from(pid).map_err(|_| {
            ExecError::Internal("spawned pid exceeds i32 range for process group".into())
        })?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let job_id = self.inner.next_job_id();
        let started_ms = now_ms();

        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        let (done_tx, done_rx) = watch::channel(false);
        let (started_tx, started_rx) = oneshot::channel::<()>();

        let job = Arc::new(JobEntry {
            job_id: job_id.clone(),
            owner_agent_id: req.owner_agent_id.clone(),
            subagent_id: req.subagent_id.clone(),
            runtime: StdMutex::new(JobRuntime {
                state: ExecJobState::Running,
                exit_code: None,
                pgid,
                started_ms,
                last_output_ms: started_ms,
                finished_ms: None,
                streams_closed: false,
                buf: VecDeque::new(),
                base_offset: 0,
                total_bytes: 0,
                persisted: false,
                last_heartbeat_sent_ms: started_ms,
            }),
            cancel_tx: StdMutex::new(Some(cancel_tx)),
            done_rx,
        });

        {
            let mut jobs = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.insert(job_id.clone(), job.clone());
        }
        if let Some(ref sid) = req.session_id {
            let mut sessions = self
                .inner
                .session_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sessions
                .entry(sid.clone())
                .or_default()
                .insert(job_id.clone());
        }
        if let Some(ref sub_id) = req.subagent_id {
            let mut sub_jobs = self
                .inner
                .subagent_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sub_jobs
                .entry(sub_id.clone())
                .or_default()
                .insert(job_id.clone());
        }

        let hook = self.inner.hook.clone();
        let stdout_task = stdout.map(|out| {
            tokio::spawn(drain_pipe(
                out,
                job.clone(),
                hook.clone(),
                req.owner_agent_id.clone(),
            ))
        });
        let stderr_task = stderr.map(|err| {
            tokio::spawn(drain_pipe(
                err,
                job.clone(),
                hook.clone(),
                req.owner_agent_id.clone(),
            ))
        });

        tokio::spawn(supervise_job(
            admission,
            child,
            pgid,
            timeout_sec,
            job.clone(),
            hook.clone(),
            cancel_rx,
            started_rx,
            done_tx,
            stdout_task,
            stderr_task,
        ));

        let persisted = match hook
            .on_job_started(ExecJobStartInfo {
                job_id: job_id.clone(),
                owner_agent_id: req.owner_agent_id,
                subagent_id: req.subagent_id,
                project_name: req.project_name,
                pgid,
                pid,
                command: req.command,
                cwd: cwd.display().to_string(),
                timeout_sec,
                started_ms,
            })
            .await
        {
            Ok(p) => p,
            Err(err) => {
                eprintln!("exec persistence hook on_job_started failed for {job_id}: {err}");
                false
            }
        };
        if persisted {
            let mut rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt.persisted = true;
        }
        let _ = started_tx.send(());

        Ok(BashStartResult { job_id, pgid })
    }

    pub async fn bash_status(&self, job_id: &str) -> Result<BashStatusResult, ExecError> {
        let job = self.lookup_job(job_id)?;
        let rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let st = rt.state.as_str().to_owned();
        Ok(BashStatusResult {
            job_id: job.job_id.clone(),
            state: st.clone(),
            status: st,
            exit_code: rt.exit_code,
            pgid: rt.pgid,
            last_output_ms: rt.last_output_ms,
            started_ms: rt.started_ms,
            finished_ms: rt.finished_ms,
        })
    }

    pub async fn bash_output(
        &self,
        job_id: &str,
        offset: Option<u64>,
        limit: Option<usize>,
    ) -> Result<BashOutputResult, ExecError> {
        if limit == Some(0) {
            return Err(ExecError::Invalid("limit must be at least 1".into()));
        }
        let job = self.lookup_job(job_id)?;
        let rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());

        let req_offset = offset.unwrap_or(0);
        let evicted = req_offset < rt.base_offset;
        let limit_exceeded = limit.is_some_and(|l| l > MAX_RAW_OUTPUT_LIMIT);
        let raw_limit = limit
            .unwrap_or(DEFAULT_OUTPUT_LIMIT)
            .min(MAX_RAW_OUTPUT_LIMIT);

        let mut start_off = req_offset.max(rt.base_offset);
        if start_off >= rt.total_bytes {
            return Ok(BashOutputResult {
                data: String::new(),
                next_offset: rt.total_bytes,
                total_bytes: rt.total_bytes,
                eof: rt.streams_closed,
                truncated: evicted || limit_exceeded,
            });
        }

        let mut start_idx = (start_off - rt.base_offset) as usize;
        if evicted {
            let mut skipped = 0usize;
            while skipped < 3 && start_idx < rt.buf.len() && is_utf8_cont(rt.buf[start_idx]) {
                start_idx += 1;
                start_off += 1;
                skipped += 1;
            }
            if start_off >= rt.total_bytes {
                return Ok(BashOutputResult {
                    data: String::new(),
                    next_offset: rt.total_bytes,
                    total_bytes: rt.total_bytes,
                    eof: rt.streams_closed,
                    truncated: true,
                });
            }
        }

        let avail = rt.buf.len() - start_idx;
        let copy_len = avail.min(raw_limit.saturating_add(4));
        let window: Vec<u8> = rt
            .buf
            .range(start_idx..start_idx + copy_len)
            .copied()
            .collect();
        let streams_closed = rt.streams_closed;
        let total_bytes = rt.total_bytes;
        drop(rt);

        let (mut data, mut consumed) = slice_utf8_safe(&window, raw_limit, streams_closed);
        let mut frame_capped = false;

        // Ensure the doubled MCP tools/call envelope (content[0].text + structuredContent) fits <= 2 MiB.
        let budget = MAX_MCP_FRAME_BYTES - 1024;
        loop {
            let next_offset = start_off + consumed as u64;
            let eof = streams_closed && next_offset >= total_bytes;
            let candidate = BashOutputResult {
                data: data.clone(),
                next_offset,
                total_bytes,
                eof,
                truncated: evicted || limit_exceeded || frame_capped,
            };
            let candidate_val = serde_json::to_value(&candidate).unwrap_or(Value::Null);
            let mut with_ok = candidate_val;
            if let Some(obj) = with_ok.as_object_mut() {
                obj.insert("ok".into(), json!(true));
            }
            let frame_bytes = estimate_mcp_tools_call_frame_bytes(&with_ok);
            if frame_bytes <= budget || consumed == 0 {
                return Ok(candidate);
            }
            frame_capped = true;
            let target = (consumed.saturating_mul(budget.saturating_sub(512))) / frame_bytes.max(1);
            let next_max = target.min(consumed.saturating_sub(1)).max(1);
            let (shrunk_data, shrunk_len) = slice_utf8_safe(&window, next_max, streams_closed);
            if shrunk_len >= consumed {
                let half = (consumed / 2).max(1);
                let (h_data, h_len) = slice_utf8_safe(&window, half, streams_closed);
                if h_len >= consumed {
                    data = String::new();
                    consumed = 0;
                } else {
                    data = h_data;
                    consumed = h_len;
                }
            } else {
                data = shrunk_data;
                consumed = shrunk_len;
            }
        }
    }

    pub async fn bash_kill(&self, job_id: &str) -> Result<BashKillResult, ExecError> {
        let job = self.lookup_job(job_id)?;
        let (already_terminal, state, exit_code, pgid) = {
            let rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
            (rt.state.is_terminal(), rt.state, rt.exit_code, rt.pgid)
        };
        if already_terminal {
            return Ok(BashKillResult {
                job_id: job.job_id.clone(),
                state: state.as_str().to_owned(),
                status: state.as_str().to_owned(),
                killed: matches!(state, ExecJobState::Killed),
                exit_code,
                pgid,
            });
        }

        if let Some(tx) = job
            .cancel_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = tx.send(());
        }

        let mut done_rx = job.done_rx.clone();
        let _ = done_rx.wait_for(|&done| done).await;

        let rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let st = rt.state.as_str().to_owned();
        Ok(BashKillResult {
            job_id: job.job_id.clone(),
            state: st.clone(),
            status: st,
            killed: matches!(rt.state, ExecJobState::Killed),
            exit_code: rt.exit_code,
            pgid: rt.pgid,
        })
    }

    pub async fn shutdown_session(&self, session_id: &str) -> usize {
        let job_ids: Vec<String> = {
            let mut sessions = self
                .inner
                .session_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sessions
                .remove(session_id)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default()
        };
        self.shutdown_job_ids(&job_ids).await
    }

    pub async fn shutdown_all(&self) -> usize {
        let job_ids: Vec<String> = {
            let jobs = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.keys().cloned().collect()
        };
        {
            let mut sessions = self
                .inner
                .session_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sessions.clear();
        }
        self.shutdown_job_ids(&job_ids).await
    }

    pub fn force_kill_session_sync(&self, session_id: &str) {
        self.inner.force_kill_session_sync(session_id);
    }

    pub async fn kill_jobs_for_subagent(&self, subagent_id: &str) -> usize {
        let mut job_ids: Vec<String> = {
            let mut sub_jobs = self
                .inner
                .subagent_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sub_jobs
                .remove(subagent_id)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default()
        };
        if job_ids.is_empty() {
            let jobs = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner());
            job_ids = jobs
                .values()
                .filter(|j| j.subagent_id.as_deref() == Some(subagent_id))
                .map(|j| j.job_id.clone())
                .collect();
        }
        if job_ids.is_empty() {
            return 0;
        }
        self.shutdown_job_ids(&job_ids).await
    }

    pub async fn kill_jobs_for_agent(&self, owner_agent_id: &str) -> usize {
        let job_ids: Vec<String> = {
            let jobs = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.values()
                .filter(|j| j.owner_agent_id.as_deref() == Some(owner_agent_id))
                .map(|j| j.job_id.clone())
                .collect()
        };
        if job_ids.is_empty() {
            return 0;
        }
        self.shutdown_job_ids(&job_ids).await
    }

    pub fn latest_active_output_ms(
        &self,
        agent_id: &str,
        subagent_id: Option<&str>,
    ) -> Option<i64> {
        self.active_output(agent_id, subagent_id).map(|v| v.0)
    }

    pub(super) fn active_groups(&self, agent: &str, session: Option<&str>) -> Vec<u32> {
        let jobs = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.values()
            .filter_map(|job| {
                if job.owner_agent_id.as_deref() != Some(agent)
                    || session.is_some() && job.subagent_id.as_deref() != session
                {
                    return None;
                }
                let rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
                if rt.state.is_terminal() || rt.pgid <= 1 {
                    return None;
                }
                u32::try_from(rt.pgid).ok()
            })
            .collect()
    }

    pub(super) fn active_output(
        &self,
        agent_id: &str,
        subagent_id: Option<&str>,
    ) -> Option<(i64, Option<String>)> {
        let jobs = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let mut latest: Option<(i64, Option<String>)> = None;
        for job in jobs.values() {
            if job.owner_agent_id.as_deref() != Some(agent_id) {
                continue;
            }
            if let Some(target_sub) = subagent_id {
                if job.subagent_id.as_deref() != Some(target_sub) {
                    continue;
                }
            }
            let rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if !rt.state.is_terminal()
                && latest
                    .as_ref()
                    .is_none_or(|(at, _)| rt.last_output_ms > *at)
            {
                // A changing byte count can be a progress spinner. Compare
                // the last visible line, only keeping its digest.
                let mut line = rt
                    .buf
                    .iter()
                    .rev()
                    .copied()
                    .skip_while(u8::is_ascii_whitespace)
                    .take_while(|b| !matches!(b, b'\n' | b'\r'))
                    .take(512)
                    .collect::<Vec<_>>();
                line.reverse();
                let key = (!line.is_empty())
                    .then(|| crate::store::sha256_hex(&String::from_utf8_lossy(&line)));
                latest = Some((rt.last_output_ms, key));
            }
        }
        latest
    }

    async fn shutdown_job_ids(&self, job_ids: &[String]) -> usize {
        let entries: Vec<Arc<JobEntry>> = {
            let jobs = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner());
            job_ids
                .iter()
                .filter_map(|id| jobs.get(id).cloned())
                .collect()
        };
        let mut killed_count = 0usize;
        let mut receivers = Vec::new();
        for job in entries {
            let is_running = {
                let rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
                !rt.state.is_terminal()
            };
            if is_running {
                if let Some(tx) = job
                    .cancel_tx
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    let _ = tx.send(());
                }
                killed_count += 1;
                receivers.push(job.done_rx.clone());
            }
        }
        for mut rx in receivers {
            let _ = rx.wait_for(|&done| done).await;
        }
        killed_count
    }

    fn lookup_job(&self, job_id: &str) -> Result<Arc<JobEntry>, ExecError> {
        if job_id.trim().is_empty() {
            return Err(ExecError::Invalid("job_id must not be empty".into()));
        }
        let jobs = self.inner.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.get(job_id)
            .cloned()
            .ok_or_else(|| ExecError::NotFound(format!("unknown exec job '{job_id}'")))
    }
}

async fn drain_pipe<R>(
    mut reader: R,
    job: Arc<JobEntry>,
    hook: Arc<dyn ExecPersistenceHook>,
    owner_agent_id: Option<String>,
) where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut chunk = [0u8; 16 * 1024];
    let mut hb_tasks = JoinSet::new();
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                let ts = now_ms();
                let should_emit_hb = {
                    let mut rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    rt.total_bytes = rt.total_bytes.saturating_add(n as u64);
                    rt.buf.extend(&chunk[..n]);
                    if rt.buf.len() > MAX_JOB_BUFFER_BYTES {
                        let excess = rt.buf.len() - MAX_JOB_BUFFER_BYTES;
                        rt.buf.drain(..excess);
                        rt.base_offset = rt.base_offset.saturating_add(excess as u64);
                    }
                    rt.last_output_ms = rt.last_output_ms.max(ts);
                    if rt.persisted
                        && owner_agent_id.is_some()
                        && ts.saturating_sub(rt.last_heartbeat_sent_ms) >= HEARTBEAT_THROTTLE_MS
                    {
                        rt.last_heartbeat_sent_ms = ts;
                        true
                    } else {
                        false
                    }
                };
                if should_emit_hb {
                    if let Some(ref owner) = owner_agent_id {
                        while hb_tasks.try_join_next().is_some() {}
                        let hook = hook.clone();
                        let job_id = job.job_id.clone();
                        let owner = owner.clone();
                        hb_tasks.spawn(async move {
                            let _ = hook.on_job_output(&job_id, &owner, ts).await;
                        });
                    }
                }
            }
            Err(_) => break,
        }
    }
    while hb_tasks.join_next().await.is_some() {}
}

#[allow(clippy::too_many_arguments)]
async fn supervise_job(
    _admission: Option<OwnedRwLockReadGuard<()>>,
    mut child: tokio::process::Child,
    pgid: i32,
    timeout_sec: u64,
    job: Arc<JobEntry>,
    hook: Arc<dyn ExecPersistenceHook>,
    cancel_rx: oneshot::Receiver<()>,
    started_rx: oneshot::Receiver<()>,
    done_tx: watch::Sender<bool>,
    mut stdout_task: Option<tokio::task::JoinHandle<()>>,
    mut stderr_task: Option<tokio::task::JoinHandle<()>>,
) {
    enum Outcome {
        Natural(io::Result<std::process::ExitStatus>),
        Cancelled,
        TimedOut,
    }

    enum DrainEvent {
        StdoutDone,
        StderrDone,
        Cancelled,
        TimedOut,
    }

    let timeout = tokio::time::sleep(Duration::from_secs(timeout_sec));
    tokio::pin!(timeout);
    tokio::pin!(cancel_rx);

    let outcome = tokio::select! {
        wait_res = child.wait() => Outcome::Natural(wait_res),
        _ = &mut cancel_rx => Outcome::Cancelled,
        _ = &mut timeout => Outcome::TimedOut,
    };

    let (mut final_state, wait_status) = match outcome {
        Outcome::Natural(Ok(status)) => (ExecJobState::Exited, Some(status)),
        Outcome::Natural(Err(_)) => (ExecJobState::Failed, None),
        Outcome::Cancelled | Outcome::TimedOut => {
            let state = match outcome {
                Outcome::TimedOut => ExecJobState::TimedOut,
                _ => ExecJobState::Killed,
            };
            let status = terminate_pgid_and_reap(&mut child, pgid).await;
            (state, status)
        }
    };

    // Wait for stdout/stderr readers to drain before exposing eof=true,
    // while keeping timeout and cancel_rx active in case a background grandchild
    // holds pipe FDs open after the parent shell exits.
    let was_killed = !matches!(outcome, Outcome::Natural(_));
    let mut drain_killed = false;
    if !was_killed {
        while stdout_task.is_some() || stderr_task.is_some() {
            let ev = tokio::select! {
                _ = async {
                    if let Some(ref mut h) = stdout_task {
                        let _ = h.await;
                    }
                }, if stdout_task.is_some() => DrainEvent::StdoutDone,
                _ = async {
                    if let Some(ref mut h) = stderr_task {
                        let _ = h.await;
                    }
                }, if stderr_task.is_some() => DrainEvent::StderrDone,
                _ = &mut cancel_rx => DrainEvent::Cancelled,
                _ = &mut timeout => DrainEvent::TimedOut,
            };
            match ev {
                DrainEvent::StdoutDone => stdout_task = None,
                DrainEvent::StderrDone => stderr_task = None,
                DrainEvent::Cancelled => {
                    final_state = ExecJobState::Killed;
                    drain_killed = true;
                    break;
                }
                DrainEvent::TimedOut => {
                    final_state = ExecJobState::TimedOut;
                    drain_killed = true;
                    break;
                }
            }
        }
        if drain_killed {
            kill_pgid_graceful(pgid, Duration::from_millis(KILL_GRACE_MS)).await;
        }
    }
    await_reader(stdout_task, was_killed || drain_killed).await;
    await_reader(stderr_task, was_killed || drain_killed).await;

    let exit_code = wait_status.map(extract_exit_code);
    let finished_ms = now_ms();

    // Ensure on_job_started has finished (or been aborted) before persisting on_job_finished.
    let started_aborted = started_rx.await.is_err();

    let (persisted, last_output_ms) = {
        let mut rt = job.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.streams_closed = true;
        rt.state = final_state;
        rt.exit_code = exit_code;
        rt.finished_ms = Some(finished_ms);
        (rt.persisted, rt.last_output_ms)
    };

    if persisted || (started_aborted && job.owner_agent_id.is_some()) {
        if let Err(err) = hook
            .on_job_finished(ExecJobFinishInfo {
                job_id: job.job_id.clone(),
                owner_agent_id: job.owner_agent_id.clone(),
                state: final_state,
                exit_code,
                last_output_ms,
                finished_ms,
            })
            .await
        {
            if !(started_aborted && !persisted && err.contains("exec_job_not_found")) {
                eprintln!(
                    "exec persistence hook on_job_finished failed for {}: {err}",
                    job.job_id
                );
            }
        }
    }

    let _ = done_tx.send(true);
}

async fn kill_pgid_graceful(pgid: i32, grace: Duration) {
    if pgid <= 1 || !has_live_pgid_member(pgid) {
        return;
    }
    unsafe {
        libc::kill(-pgid, libc::SIGTERM);
    }
    let deadline = tokio::time::Instant::now() + grace;
    while tokio::time::Instant::now() < deadline {
        if !has_live_pgid_member(pgid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    if has_live_pgid_member(pgid) {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
        for _ in 0..10 {
            if !has_live_pgid_member(pgid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

async fn terminate_pgid_and_reap(
    child: &mut tokio::process::Child,
    pgid: i32,
) -> Option<std::process::ExitStatus> {
    if pgid > 1 {
        unsafe {
            libc::kill(-pgid, libc::SIGTERM);
        }
    }
    let grace = tokio::time::sleep(Duration::from_millis(KILL_GRACE_MS));
    tokio::pin!(grace);
    let status = tokio::select! {
        res = child.wait() => res.ok(),
        _ = &mut grace => {
            if pgid > 1 {
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
            child.wait().await.ok()
        }
    };
    // Ensure any surviving grandchild processes in -pgid (after parent exit) are also killed.
    if pgid > 1 && has_live_pgid_member(pgid) {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if has_live_pgid_member(pgid) {
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    status
}

pub fn has_live_pgid_member(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    if unsafe { libc::kill(-pgid, 0) } != 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = fs::read_dir("/proc") {
            let mut parsed_any = false;
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if !name_str.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                    continue;
                };
                let Some(rparen) = stat.rfind(')') else {
                    continue;
                };
                let rest = stat[rparen + 1..].trim_start();
                let mut fields = rest.split_ascii_whitespace();
                let Some(state) = fields.next() else {
                    continue;
                };
                let _ppid = fields.next();
                let Some(pgrp_str) = fields.next() else {
                    continue;
                };
                parsed_any = true;
                if let Ok(proc_pgrp) = pgrp_str.parse::<i32>() {
                    if proc_pgrp == pgid && !matches!(state, "Z" | "X") {
                        return true;
                    }
                }
            }
            if parsed_any {
                return false;
            }
        }
    }
    true
}

async fn await_reader(handle: Option<tokio::task::JoinHandle<()>>, bounded: bool) {
    let Some(handle) = handle else {
        return;
    };
    if bounded {
        let abort_handle = handle.abort_handle();
        if tokio::time::timeout(Duration::from_millis(DRAIN_TIMEOUT_MS), handle)
            .await
            .is_err()
        {
            abort_handle.abort();
        }
    } else {
        let _ = handle.await;
    }
}

fn extract_exit_code(status: std::process::ExitStatus) -> i64 {
    use std::os::unix::process::ExitStatusExt;
    if let Some(code) = status.code() {
        i64::from(code)
    } else if let Some(sig) = status.signal() {
        128 + i64::from(sig)
    } else {
        -1
    }
}

fn is_utf8_cont(b: u8) -> bool {
    (b & 0xC0) == 0x80
}

fn utf8_char_width(lead: u8) -> usize {
    if lead < 0x80 {
        1
    } else if (lead & 0xE0) == 0xC0 {
        2
    } else if (lead & 0xF0) == 0xE0 {
        3
    } else if (lead & 0xF8) == 0xF0 {
        4
    } else {
        1
    }
}

fn utf8_incomplete_tail_len(bytes: &[u8]) -> usize {
    let len = bytes.len();
    for back in 1..=3.min(len) {
        let idx = len - back;
        let b = bytes[idx];
        if !is_utf8_cont(b) {
            let expected = utf8_char_width(b);
            if expected > back && std::str::from_utf8(&bytes[idx..]).is_err() {
                // Only hold back if bytes[idx..] could still become valid with more bytes.
                let prefix_ok = match expected {
                    2 => matches!(b, 0xC2..=0xDF),
                    3 => matches!(b, 0xE0..=0xEF),
                    4 => matches!(b, 0xF0..=0xF4),
                    _ => false,
                };
                if prefix_ok {
                    return back;
                }
            }
            return 0;
        }
    }
    0
}

fn slice_utf8_safe(slice: &[u8], max_bytes: usize, streams_closed: bool) -> (String, usize) {
    if slice.is_empty() || max_bytes == 0 {
        return (String::new(), 0);
    }
    let mut end = max_bytes.min(slice.len());
    if end < slice.len() && is_utf8_cont(slice[end]) {
        let mut back = 0usize;
        while back < 3 && end > 0 && is_utf8_cont(slice[end]) {
            end -= 1;
            back += 1;
        }
        if end == 0 {
            let width = utf8_char_width(slice[0]);
            if width <= slice.len() {
                end = width;
            } else if streams_closed {
                end = slice.len();
            } else {
                return (String::new(), 0);
            }
        }
    }
    if !streams_closed && end == slice.len() {
        let tail_incomplete = utf8_incomplete_tail_len(&slice[..end]);
        end = end.saturating_sub(tail_incomplete);
    }
    let data = String::from_utf8_lossy(&slice[..end]).into_owned();
    (data, end)
}

pub fn estimate_mcp_tools_call_frame_bytes(result: &Value) -> usize {
    let envelope = json!({
        "jsonrpc": "2.0",
        "id": 9_999_999_999_i64,
        "result": {
            "isError": result.get("ok").and_then(Value::as_bool) != Some(true),
            "content": [{"type": "text", "text": result.to_string()}],
            "structuredContent": result,
        }
    });
    envelope.to_string().len() + 1
}

// ============================================================================
// Daemon exec.sock Server (Credential-Free, Session-Scoped Anti-Orphan)
// ============================================================================

pub fn prepare_exec_unix_listener(state_dir: &Path) -> io::Result<(UnixListener, PathBuf)> {
    let path = state_dir.join(EXEC_SOCK_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_socket() => fs::remove_file(&path)?,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "exec.sock exists and is not a Unix socket",
            ))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    Ok((listener, path))
}

struct SessionGuard {
    manager: Arc<ExecManager>,
    session_id: String,
    armed: bool,
}

impl SessionGuard {
    fn new(manager: Arc<ExecManager>, session_id: String) -> Self {
        Self {
            manager,
            session_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if self.armed {
            self.manager.force_kill_session_sync(&self.session_id);
        }
    }
}

fn exec_failure(id: Option<&Value>, code: &str, message: impl Into<String>) -> Value {
    let mut out = json!({
        "ok": false,
        "error": code,
        "message": message.into(),
    });
    if let Some(req_id) = id {
        out["id"] = req_id.clone();
    }
    out
}

fn exec_success(id: Option<&Value>, mut payload: Value) -> Value {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        if let Some(req_id) = id {
            obj.insert("id".into(), req_id.clone());
        }
    }
    payload
}

fn parse_optional_positive_u64(val: Option<&Value>, field: &str) -> Result<Option<u64>, ExecError> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let Some(n) = v.as_u64() else {
        return Err(ExecError::Invalid(format!(
            "{field} must be a positive integer"
        )));
    };
    if n == 0 {
        return Err(ExecError::Invalid(format!(
            "{field} must be greater than 0"
        )));
    }
    Ok(Some(n))
}

fn parse_optional_u64(val: Option<&Value>, field: &str) -> Result<Option<u64>, ExecError> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let Some(n) = v.as_u64() else {
        return Err(ExecError::Invalid(format!(
            "{field} must be a non-negative integer"
        )));
    };
    Ok(Some(n))
}

fn parse_optional_string(val: Option<&Value>, field: &str) -> Result<Option<String>, ExecError> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    v.as_str()
        .map(|s| Some(s.to_owned()))
        .ok_or_else(|| ExecError::Invalid(format!("{field} must be a string")))
}

async fn dispatch_exec_request(manager: &ExecManager, session_id: &str, request: Value) -> Value {
    let req_id = request.get("id").cloned();
    let Some(obj) = request.as_object() else {
        return exec_failure(
            req_id.as_ref(),
            "invalid_exec_request",
            "request must be a JSON object",
        );
    };
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return exec_failure(req_id.as_ref(), "invalid_exec_request", "missing op");
    };

    let res: Result<Value, ExecError> = match op {
        "bash_start" => {
            (|| async {
                let command = obj
                    .get("command")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ExecError::Invalid("command must be a string".into()))?
                    .to_owned();
                let cwd = parse_optional_string(obj.get("cwd"), "cwd")?.map(PathBuf::from);
                let timeout_sec =
                    parse_optional_positive_u64(obj.get("timeout_sec"), "timeout_sec")?;
                let owner_agent_id =
                    parse_optional_string(obj.get("owner_agent_id"), "owner_agent_id")?;
                let subagent_id = parse_optional_string(obj.get("subagent_id"), "subagent_id")?;
                let project_name = parse_optional_string(obj.get("project_name"), "project_name")?;
                let out = manager
                    .bash_start(BashStartRequest {
                        command,
                        cwd,
                        timeout_sec,
                        owner_agent_id,
                        subagent_id,
                        project_name,
                        session_id: Some(session_id.to_owned()),
                    })
                    .await?;
                serde_json::to_value(out)
                    .map_err(|e| ExecError::Internal(format!("serialization error: {e}")))
            })()
            .await
        }
        "bash_status" => {
            (|| async {
                let job_id = obj
                    .get("job_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ExecError::Invalid("job_id must be a string".into()))?;
                let out = manager.bash_status(job_id).await?;
                serde_json::to_value(out)
                    .map_err(|e| ExecError::Internal(format!("serialization error: {e}")))
            })()
            .await
        }
        "bash_output" => {
            (|| async {
                let job_id = obj
                    .get("job_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ExecError::Invalid("job_id must be a string".into()))?;
                let offset = parse_optional_u64(obj.get("offset"), "offset")?;
                let limit = parse_optional_positive_u64(obj.get("limit"), "limit")?
                    .map(|n| usize::try_from(n).unwrap_or(usize::MAX));
                let out = manager.bash_output(job_id, offset, limit).await?;
                serde_json::to_value(out)
                    .map_err(|e| ExecError::Internal(format!("serialization error: {e}")))
            })()
            .await
        }
        "bash_kill" => {
            (|| async {
                let job_id = obj
                    .get("job_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ExecError::Invalid("job_id must be a string".into()))?;
                let out = manager.bash_kill(job_id).await?;
                serde_json::to_value(out)
                    .map_err(|e| ExecError::Internal(format!("serialization error: {e}")))
            })()
            .await
        }
        "shutdown_session" => {
            let killed_jobs = manager.shutdown_session(session_id).await;
            Ok(json!({ "killed_jobs": killed_jobs }))
        }
        other => Err(ExecError::Invalid(format!("unknown exec op '{other}'"))),
    };

    match res {
        Ok(val) => exec_success(req_id.as_ref(), val),
        Err(err) => exec_failure(req_id.as_ref(), err.code(), err.to_string()),
    }
}

async fn write_exec_frame(
    writer: &Arc<AsyncMutex<OwnedWriteHalf>>,
    payload: &Value,
) -> io::Result<()> {
    let mut bytes = payload.to_string().into_bytes();
    bytes.push(b'\n');
    let mut guard = writer.lock().await;
    tokio::time::timeout(Duration::from_secs(10), guard.write_all(&bytes))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "exec.sock write timed out"))??;
    Ok(())
}

pub async fn serve_exec_connection(
    stream: UnixStream,
    manager: Arc<ExecManager>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> io::Result<()> {
    let session_id = format!(
        "exec-sess-{}",
        mint_random_hex(8).unwrap_or_else(|_| format!("{}", now_ms()))
    );
    let mut guard = SessionGuard::new(manager.clone(), session_id.clone());

    let (read, write) = stream.into_split();
    let writer = Arc::new(AsyncMutex::new(write));
    let mut reader = BufReader::new(read);
    let mut frame = Vec::new();
    let inflight_limit = Arc::new(Semaphore::new(MAX_INFLIGHT_PER_CONN));
    let mut inflight = JoinSet::new();

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let read_cap = (EXEC_FRAME_MAX_BYTES + 1).saturating_sub(frame.len()) as u64;
        let mut limited = (&mut reader).take(read_cap);
        let size = tokio::select! {
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            _ = inflight.join_next(), if !inflight.is_empty() => {
                continue;
            }
            read_res = limited.read_until(b'\n', &mut frame) => read_res?,
        };
        if frame.len() > EXEC_FRAME_MAX_BYTES {
            let err = exec_failure(None, "frame_too_large", "request exceeds frame limit");
            let _ = write_exec_frame(&writer, &err).await;
            break;
        }
        if size == 0 {
            if !frame.is_empty() {
                let err = exec_failure(None, "invalid_json", "incomplete JSON frame before EOF");
                let _ = write_exec_frame(&writer, &err).await;
            }
            break;
        }
        if !frame.ends_with(b"\n") {
            let err = exec_failure(None, "invalid_json", "incomplete JSON frame before EOF");
            let _ = write_exec_frame(&writer, &err).await;
            break;
        }
        let req_res = serde_json::from_slice::<Value>(&frame);
        frame.clear();
        let req: Value = match req_res {
            Ok(v) => v,
            Err(_) => {
                let err = exec_failure(None, "invalid_json", "invalid JSON frame");
                if write_exec_frame(&writer, &err).await.is_err() {
                    break;
                }
                continue;
            }
        };

        let Ok(permit) = inflight_limit.clone().acquire_owned().await else {
            break;
        };
        let mgr = manager.clone();
        let sid = session_id.clone();
        let wr = writer.clone();
        inflight.spawn(async move {
            let _permit = permit;
            let resp = dispatch_exec_request(&mgr, &sid, req).await;
            let _ = write_exec_frame(&wr, &resp).await;
        });
    }

    inflight.shutdown().await;
    manager.shutdown_session(&session_id).await;
    guard.disarm();
    Ok(())
}

pub async fn serve_exec_unix(
    listener: UnixListener,
    manager: Arc<ExecManager>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> io::Result<()> {
    let limit = Arc::new(Semaphore::new(MAX_EXEC_CLIENTS));
    let mut clients = JoinSet::new();
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if let Ok(permit) = limit.clone().try_acquire_owned() {
                        let mgr = manager.clone();
                        let rx = shutdown_rx.clone();
                        clients.spawn(async move {
                            let _permit = permit;
                            let _ = serve_exec_connection(stream, mgr, rx).await;
                        });
                    } else {
                        let _ = stream.try_write(b"{\"ok\":false,\"error\":\"busy\"}\n");
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }
    drop(listener);
    manager.shutdown_all().await;
    clients.shutdown().await;
    Ok(())
}

// ============================================================================
// ExecClient (UnixSocket Persistent Session + In-Process Fallback)
// ============================================================================

struct UnixExecClient {
    writer: AsyncMutex<OwnedWriteHalf>,
    pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
    reader_task: tokio::task::JoinHandle<()>,
}

impl Drop for UnixExecClient {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

#[derive(Clone)]
enum ExecClientInner {
    Unix(Arc<UnixExecClient>),
    InProcess {
        manager: Arc<ExecManager>,
        session_id: String,
    },
}

#[derive(Clone)]
pub struct ExecClient {
    inner: ExecClientInner,
}

impl ExecClient {
    pub async fn connect_unix(path: impl AsRef<Path>) -> Result<Self, ExecError> {
        let stream = UnixStream::connect(path.as_ref())
            .await
            .map_err(|e| ExecError::Io(format!("failed to connect exec.sock: {e}")))?;
        let (read, write) = stream.into_split();
        let pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<Value>>>> =
            Arc::new(StdMutex::new(HashMap::new()));
        let pending_reader = pending.clone();
        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(read);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&line) {
                            if let Some(id) = val.get("id").and_then(Value::as_u64) {
                                let tx = pending_reader
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .remove(&id);
                                if let Some(sender) = tx {
                                    let _ = sender.send(val);
                                }
                            }
                        }
                    }
                }
            }
            let leftover: Vec<oneshot::Sender<Value>> = {
                let mut guard = pending_reader.lock().unwrap_or_else(|e| e.into_inner());
                guard.drain().map(|(_, tx)| tx).collect()
            };
            for tx in leftover {
                let _ = tx.send(json!({
                    "ok": false,
                    "error": "exec_io_error",
                    "message": "exec.sock connection closed",
                }));
            }
        });

        Ok(Self {
            inner: ExecClientInner::Unix(Arc::new(UnixExecClient {
                writer: AsyncMutex::new(write),
                pending,
                next_id: AtomicU64::new(1),
                reader_task,
            })),
        })
    }

    pub fn in_process(manager: Arc<ExecManager>) -> Self {
        let session_id = format!(
            "exec-local-{}",
            mint_random_hex(6).unwrap_or_else(|_| format!("{}", now_ms()))
        );
        Self {
            inner: ExecClientInner::InProcess {
                manager,
                session_id,
            },
        }
    }

    async fn call_unix(
        &self,
        client: &UnixExecClient,
        mut req: Map<String, Value>,
    ) -> Result<Value, ExecError> {
        let id = client.next_id.fetch_add(1, Ordering::Relaxed);
        req.insert("id".into(), json!(id));
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = client.pending.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(id, tx);
        }
        let mut bytes = Value::Object(req).to_string().into_bytes();
        bytes.push(b'\n');
        {
            let mut writer = client.writer.lock().await;
            if let Err(err) = writer.write_all(&bytes).await {
                client
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                return Err(ExecError::Io(format!(
                    "failed to write to exec.sock: {err}"
                )));
            }
        }
        let resp = rx.await.map_err(|_| {
            ExecError::Io("exec.sock connection closed before response arrived".into())
        })?;
        if resp["ok"] == true {
            Ok(resp)
        } else {
            let code = resp["error"].as_str().unwrap_or("exec_internal_error");
            let msg = resp["message"].as_str().unwrap_or(code).to_owned();
            Err(match code {
                "invalid_exec_request" => ExecError::Invalid(msg),
                "exec_job_not_found" => ExecError::NotFound(msg),
                "exec_job_conflict" => ExecError::Conflict(msg),
                "exec_io_error" => ExecError::Io(msg),
                _ => ExecError::Internal(msg),
            })
        }
    }

    pub async fn bash_start(
        &self,
        mut req: BashStartRequest,
    ) -> Result<BashStartResult, ExecError> {
        match &self.inner {
            ExecClientInner::InProcess {
                manager,
                session_id,
            } => {
                if req.session_id.is_none() {
                    req.session_id = Some(session_id.clone());
                }
                manager.bash_start(req).await
            }
            ExecClientInner::Unix(client) => {
                let mut map = Map::new();
                map.insert("op".into(), json!("bash_start"));
                map.insert("command".into(), json!(req.command));
                if let Some(cwd) = req.cwd {
                    map.insert("cwd".into(), json!(cwd.display().to_string()));
                }
                if let Some(t) = req.timeout_sec {
                    map.insert("timeout_sec".into(), json!(t));
                }
                if let Some(aid) = req.owner_agent_id {
                    map.insert("owner_agent_id".into(), json!(aid));
                }
                if let Some(sid) = req.subagent_id {
                    map.insert("subagent_id".into(), json!(sid));
                }
                if let Some(proj) = req.project_name {
                    map.insert("project_name".into(), json!(proj));
                }
                let val = self.call_unix(client, map).await?;
                serde_json::from_value(val)
                    .map_err(|e| ExecError::Internal(format!("invalid bash_start reply: {e}")))
            }
        }
    }

    pub async fn bash_status(&self, job_id: &str) -> Result<BashStatusResult, ExecError> {
        match &self.inner {
            ExecClientInner::InProcess { manager, .. } => manager.bash_status(job_id).await,
            ExecClientInner::Unix(client) => {
                let mut map = Map::new();
                map.insert("op".into(), json!("bash_status"));
                map.insert("job_id".into(), json!(job_id));
                let val = self.call_unix(client, map).await?;
                serde_json::from_value(val)
                    .map_err(|e| ExecError::Internal(format!("invalid bash_status reply: {e}")))
            }
        }
    }

    pub async fn bash_output(
        &self,
        job_id: &str,
        offset: Option<u64>,
        limit: Option<usize>,
    ) -> Result<BashOutputResult, ExecError> {
        match &self.inner {
            ExecClientInner::InProcess { manager, .. } => {
                manager.bash_output(job_id, offset, limit).await
            }
            ExecClientInner::Unix(client) => {
                let mut map = Map::new();
                map.insert("op".into(), json!("bash_output"));
                map.insert("job_id".into(), json!(job_id));
                if let Some(off) = offset {
                    map.insert("offset".into(), json!(off));
                }
                if let Some(lim) = limit {
                    map.insert("limit".into(), json!(lim));
                }
                let val = self.call_unix(client, map).await?;
                serde_json::from_value(val)
                    .map_err(|e| ExecError::Internal(format!("invalid bash_output reply: {e}")))
            }
        }
    }

    pub async fn bash_kill(&self, job_id: &str) -> Result<BashKillResult, ExecError> {
        match &self.inner {
            ExecClientInner::InProcess { manager, .. } => manager.bash_kill(job_id).await,
            ExecClientInner::Unix(client) => {
                let mut map = Map::new();
                map.insert("op".into(), json!("bash_kill"));
                map.insert("job_id".into(), json!(job_id));
                let val = self.call_unix(client, map).await?;
                serde_json::from_value(val)
                    .map_err(|e| ExecError::Internal(format!("invalid bash_kill reply: {e}")))
            }
        }
    }

    pub async fn shutdown_session(&self) -> Result<usize, ExecError> {
        match &self.inner {
            ExecClientInner::InProcess {
                manager,
                session_id,
            } => Ok(manager.shutdown_session(session_id).await),
            ExecClientInner::Unix(client) => {
                let mut map = Map::new();
                map.insert("op".into(), json!("shutdown_session"));
                let val = self.call_unix(client, map).await?;
                Ok(val["killed_jobs"].as_u64().unwrap_or(0) as usize)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::AtomicU32;
    use tokio::io::AsyncWriteExt;

    static TEST_SEQ: AtomicU32 = AtomicU32::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mpa-exec-unit-{label}-{}-{:x}-{seq:x}",
                std::process::id(),
                now_ms()
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    async fn wait_terminal(mgr: &ExecManager, job_id: &str) -> BashStatusResult {
        for _ in 0..200 {
            let st = mgr.bash_status(job_id).await.unwrap();
            if st.state != "running" {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("job {job_id} did not reach terminal state in time");
    }

    async fn wait_pgid_gone(pgid: i32) {
        for _ in 0..150 {
            if !has_live_pgid_member(pgid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("process group -{pgid} still has live processes");
    }

    #[tokio::test]
    async fn upgrade_fence_blocks_starts_on_an_existing_exec_client() {
        use crate::control_plane::EventBus;
        use crate::memory::service::MemoryService;
        use crate::orchestrator::{ManagedPaths, OrchestratorState};

        let temp = TempDir::new("admission");
        let state = temp.path.join("state");
        let memory =
            MemoryService::open(&state, Some(temp.path.join("memory")), Default::default())
                .unwrap();
        let paths = ManagedPaths::resolve(&state, Some(&temp.path.join("data")));
        let cp = ControlPlaneHandle::new(
            state,
            tokio::sync::mpsc::channel(1).0,
            Default::default(),
            Default::default(),
            EventBus::new(8),
            memory,
            Arc::new(OrchestratorState::new(paths)),
        );
        let manager = Arc::new(ExecManager::with_hook(Arc::new(ControlPlaneExecHook::new(
            cp.clone(),
        ))));
        let client = ExecClient::in_process(manager.clone());
        let req = BashStartRequest {
            command: "true".into(),
            cwd: Some(temp.path.clone()),
            ..Default::default()
        };
        let fence = cp.exec_admission.try_write().unwrap();
        assert!(matches!(
            client.bash_start(req.clone()).await,
            Err(ExecError::Conflict(reason)) if reason == "upgrade_busy"
        ));
        assert!(manager.inner.jobs.lock().unwrap().is_empty());
        drop(fence);
        let job = client.bash_start(req).await.unwrap();
        assert_eq!(
            wait_terminal(&manager, &job.job_id).await.exit_code,
            Some(0)
        );
        assert!(cp.exec_admission.try_write().is_ok());
    }

    #[tokio::test]
    async fn bash_start_validation_and_pgid_isolation_and_cred_strip() {
        let mgr = ExecManager::new();
        let tmp = TempDir::new("validate");

        assert!(mgr
            .bash_start(BashStartRequest {
                command: "   ".into(),
                ..Default::default()
            })
            .await
            .is_err());

        assert!(mgr
            .bash_start(BashStartRequest {
                command: "echo\0bad".into(),
                ..Default::default()
            })
            .await
            .is_err());

        assert!(mgr
            .bash_start(BashStartRequest {
                command: "echo hi".into(),
                timeout_sec: Some(0),
                ..Default::default()
            })
            .await
            .is_err());

        assert!(mgr
            .bash_start(BashStartRequest {
                command: "echo hi".into(),
                cwd: Some(tmp.path.join("does-not-exist")),
                ..Default::default()
            })
            .await
            .is_err());

        // Valid start: check PGID == PID (getpgid(pid) == pid) and AGENT_CHANNEL_* stripping
        struct EnvRestore(Vec<(&'static str, Option<String>)>);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                for (k, v) in &self.0 {
                    match v {
                        Some(val) => std::env::set_var(k, val),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }
        let keys = [
            "AGENT_CHANNEL_ID",
            "AGENT_CHANNEL_TOKEN",
            "AGENT_CHANNEL_CREDENTIALS_FILE",
            "AGENT_CHANNEL_STATE_DIR",
        ];
        let _restore = EnvRestore(
            keys.iter()
                .map(|&k| {
                    let prev = std::env::var(k).ok();
                    std::env::set_var(k, "secret-value-must-be-stripped");
                    (k, prev)
                })
                .collect(),
        );

        let started = mgr
            .bash_start(BashStartRequest {
                command: "python3 -c 'import os; print(os.getpid(), os.getpgrp()); print(os.environ.get(\"AGENT_CHANNEL_ID\", \"NONE\"), os.environ.get(\"AGENT_CHANNEL_TOKEN\", \"NONE\"), os.environ.get(\"AGENT_CHANNEL_CREDENTIALS_FILE\", \"NONE\"), os.environ.get(\"AGENT_CHANNEL_STATE_DIR\", \"NONE\"))'".into(),
                cwd: Some(tmp.path.clone()),
                timeout_sec: Some(10),
                ..Default::default()
            })
            .await
            .unwrap();
        drop(_restore);
        assert!(started.pgid > 1);
        let st = wait_terminal(&mgr, &started.job_id).await;
        assert_eq!(st.state, "exited");
        assert_eq!(st.status, "exited");
        assert_eq!(st.exit_code, Some(0));
        assert_eq!(st.pgid, started.pgid);
        assert!(st.finished_ms.is_some());

        let out = mgr
            .bash_output(&started.job_id, Some(0), None)
            .await
            .unwrap();
        assert!(out.eof);
        assert!(!out.truncated);
        let lines: Vec<&str> = out.data.lines().collect();
        assert_eq!(lines.len(), 2, "unexpected output: {:?}", out.data);
        let pid_pgid: Vec<&str> = lines[0].split_whitespace().collect();
        assert_eq!(pid_pgid.len(), 2);
        assert_eq!(pid_pgid[0], pid_pgid[1], "child must be PGID leader");
        assert_eq!(
            lines[1], "NONE NONE NONE NONE",
            "credentials leaked into child env: {}",
            lines[1]
        );
    }

    #[tokio::test]
    async fn bash_output_utf8_paging_ring_eviction_and_mcp_2mib_cap() {
        let mgr = ExecManager::new();

        // 1. Multi-byte UTF-8 boundary-safe paging (3-byte CJK chars)
        let started = mgr
            .bash_start(BashStartRequest {
                command: "printf '你好世界你好世界'".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let st = wait_terminal(&mgr, &started.job_id).await;
        assert_eq!(st.exit_code, Some(0));

        let mut collected = String::new();
        let mut offset = 0u64;
        loop {
            let page = mgr
                .bash_output(&started.job_id, Some(offset), Some(4))
                .await
                .unwrap();
            assert!(
                !page.data.contains('\u{FFFD}'),
                "replacement char in {:?}",
                page.data
            );
            collected.push_str(&page.data);
            offset = page.next_offset;
            if page.eof {
                break;
            }
        }
        assert_eq!(collected, "你好世界你好世界");

        // 2. Requested limit > MAX_RAW_OUTPUT_LIMIT sets truncated = true
        let capped = mgr
            .bash_output(&started.job_id, Some(0), Some(MAX_RAW_OUTPUT_LIMIT + 1))
            .await
            .unwrap();
        assert!(capped.truncated);

        // 3. Control-character flood shrinks so doubled MCP tools/call frame stays <= 2 MiB
        let flood = mgr
            .bash_start(BashStartRequest {
                command: "python3 -c \"import sys; sys.stdout.write('\\x01' * 300000)\"".into(),
                timeout_sec: Some(30),
                ..Default::default()
            })
            .await
            .unwrap();
        let flood_st = wait_terminal(&mgr, &flood.job_id).await;
        assert_eq!(flood_st.exit_code, Some(0));

        let page = mgr
            .bash_output(&flood.job_id, Some(0), Some(MAX_RAW_OUTPUT_LIMIT))
            .await
            .unwrap();
        assert!(page.truncated);
        assert!(!page.eof);
        let mut as_val = serde_json::to_value(&page).unwrap();
        as_val["ok"] = json!(true);
        let frame_size = estimate_mcp_tools_call_frame_bytes(&as_val);
        assert!(
            frame_size <= MAX_MCP_FRAME_BYTES,
            "MCP frame exceeded 2 MiB: {frame_size}"
        );
        // Drain rest to confirm forward progress and eventual EOF
        let page2 = mgr
            .bash_output(
                &flood.job_id,
                Some(page.next_offset),
                Some(MAX_RAW_OUTPUT_LIMIT),
            )
            .await
            .unwrap();
        assert!(page2.next_offset > page.next_offset);

        // 4. Ring buffer eviction (> MAX_JOB_BUFFER_BYTES = 8 MiB) marks truncated = true when offset < base_offset
        let ring = mgr
            .bash_start(BashStartRequest {
                command: "python3 -c \"import sys; sys.stdout.write('A' * (9 * 1024 * 1024))\""
                    .into(),
                timeout_sec: Some(30),
                ..Default::default()
            })
            .await
            .unwrap();
        let ring_st = wait_terminal(&mgr, &ring.job_id).await;
        assert_eq!(ring_st.exit_code, Some(0));
        let evicted_page = mgr.bash_output(&ring.job_id, Some(0), None).await.unwrap();
        assert!(evicted_page.truncated);
        assert!(evicted_page.total_bytes >= 9 * 1024 * 1024);
        assert!(evicted_page.next_offset > 0);
    }

    #[tokio::test]
    async fn bash_kill_terminates_parent_and_grandchild_and_is_idempotent() {
        let mgr = ExecManager::new();
        let started = mgr
            .bash_start(BashStartRequest {
                command: "sleep 60 & wait".into(),
                timeout_sec: Some(60),
                ..Default::default()
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(unsafe { libc::kill(-started.pgid, 0) }, 0);

        let killed = mgr.bash_kill(&started.job_id).await.unwrap();
        assert!(killed.killed);
        assert_eq!(killed.state, "killed");
        assert_eq!(killed.status, "killed");
        wait_pgid_gone(started.pgid).await;

        // Idempotent second kill
        let killed2 = mgr.bash_kill(&started.job_id).await.unwrap();
        assert!(killed2.killed);
        assert_eq!(killed2.state, "killed");
    }

    #[tokio::test]
    async fn timeout_watchdog_kills_hung_pgid_and_marks_timed_out() {
        let mgr = ExecManager::new();
        let started = mgr
            .bash_start(BashStartRequest {
                command: "sleep 60 & wait".into(),
                timeout_sec: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();

        let st = wait_terminal(&mgr, &started.job_id).await;
        assert_eq!(st.state, "timed_out");
        assert_eq!(st.status, "timed_out");
        wait_pgid_gone(started.pgid).await;
    }

    #[tokio::test]
    async fn exec_manager_drop_cleans_up_active_pgids() {
        let pgid;
        {
            let mgr = ExecManager::new();
            let started = mgr
                .bash_start(BashStartRequest {
                    command: "sleep 60 & wait".into(),
                    timeout_sec: Some(60),
                    ..Default::default()
                })
                .await
                .unwrap();
            pgid = started.pgid;
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert_eq!(unsafe { libc::kill(-pgid, 0) }, 0);
        }
        // Dropping mgr must kill active PGID synchronously without shutdown_all()
        wait_pgid_gone(pgid).await;
    }

    #[tokio::test]
    async fn exec_sock_permissions_session_eof_and_shutdown_session_isolation() {
        let tmp = TempDir::new("sock");
        let (listener, sock_path) = prepare_exec_unix_listener(&tmp.path).unwrap();
        let meta = fs::metadata(&sock_path).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);

        let mgr = Arc::new(ExecManager::new());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let server_task = tokio::spawn(serve_exec_unix(listener, mgr.clone(), shutdown_rx));

        // Client A and Client B connect without any AGENT_CHANNEL_* credentials
        let client_a = ExecClient::connect_unix(&sock_path).await.unwrap();
        let client_b = ExecClient::connect_unix(&sock_path).await.unwrap();

        // Reject negative timeout_sec over raw exec.sock JSON
        let mut raw = UnixStream::connect(&sock_path).await.unwrap();
        raw.write_all(
            b"{\"id\":1,\"op\":\"bash_start\",\"command\":\"echo hi\",\"timeout_sec\":-5}\n",
        )
        .await
        .unwrap();
        let mut raw_reader = BufReader::new(raw);
        let mut line = String::new();
        raw_reader.read_line(&mut line).await.unwrap();
        let err_json: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err_json["ok"], false);
        assert_eq!(err_json["error"], "invalid_exec_request");

        let job_a = client_a
            .bash_start(BashStartRequest {
                command: "sleep 60 & wait".into(),
                timeout_sec: Some(60),
                ..Default::default()
            })
            .await
            .unwrap();
        let job_b = client_b
            .bash_start(BashStartRequest {
                command: "sleep 60 & wait".into(),
                timeout_sec: Some(60),
                ..Default::default()
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(unsafe { libc::kill(-job_a.pgid, 0) }, 0);
        assert_eq!(unsafe { libc::kill(-job_b.pgid, 0) }, 0);

        // Client A explicit shutdown_session kills A's job while leaving B's job untouched
        let killed_a = client_a.shutdown_session().await.unwrap();
        assert_eq!(killed_a, 1);
        wait_pgid_gone(job_a.pgid).await;
        assert_eq!(unsafe { libc::kill(-job_b.pgid, 0) }, 0);

        // Dropping Client B (EOF on socket) kills B's job automatically
        drop(client_b);
        wait_pgid_gone(job_b.pgid).await;

        drop(client_a);
        let _ = shutdown_tx.send(true);
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn background_grandchild_fd_holder_timeout_kill_and_disconnect() {
        let mgr = Arc::new(ExecManager::new());

        // (a) timeout_sec still fires and kills grandchild holding stdout/stderr open
        let timed = mgr
            .bash_start(BashStartRequest {
                command: "sleep 15 & echo parent_done".into(),
                timeout_sec: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
        let st_timed = wait_terminal(&mgr, &timed.job_id).await;
        assert_eq!(st_timed.state, "timed_out");
        assert_eq!(st_timed.status, "timed_out");
        wait_pgid_gone(timed.pgid).await;
        let out_timed = mgr.bash_output(&timed.job_id, Some(0), None).await.unwrap();
        assert!(out_timed.eof);
        assert!(out_timed.data.contains("parent_done"));

        // (b) bash_kill terminates grandchild promptly without hanging
        let to_kill = mgr
            .bash_start(BashStartRequest {
                command: "sleep 15 & echo parent_done2".into(),
                timeout_sec: Some(30),
                ..Default::default()
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        let killed = tokio::time::timeout(Duration::from_secs(3), mgr.bash_kill(&to_kill.job_id))
            .await
            .expect("bash_kill hung on grandchild FD holder")
            .unwrap();
        assert!(killed.killed);
        assert_eq!(killed.state, "killed");
        wait_pgid_gone(to_kill.pgid).await;

        // (c) abrupt exec.sock disconnect kills grandchild FD holder promptly with no orphan
        let tmp = TempDir::new("fd-holder-sock");
        let (listener, sock_path) = prepare_exec_unix_listener(&tmp.path).unwrap();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let server_task = tokio::spawn(serve_exec_unix(listener, mgr.clone(), shutdown_rx));

        let client = ExecClient::connect_unix(&sock_path).await.unwrap();
        let started_sock = client
            .bash_start(BashStartRequest {
                command: "sleep 15 & echo bye".into(),
                timeout_sec: Some(30),
                ..Default::default()
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(has_live_pgid_member(started_sock.pgid));

        drop(client);
        wait_pgid_gone(started_sock.pgid).await;

        let _ = shutdown_tx.send(true);
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn exec_sock_split_frame_preserves_partial_bytes_across_inflight_completion() {
        let tmp = TempDir::new("split-frame");
        let (listener, sock_path) = prepare_exec_unix_listener(&tmp.path).unwrap();
        let mgr = Arc::new(ExecManager::new());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let server_task = tokio::spawn(serve_exec_unix(listener, mgr.clone(), shutdown_rx));

        let stream = UnixStream::connect(&sock_path).await.unwrap();
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);

        // Start a job that ignores SIGTERM so bash_kill stays in-flight for ~KILL_GRACE_MS (250ms)
        write_half
            .write_all(b"{\"id\":1,\"op\":\"bash_start\",\"command\":\"trap '' TERM; sleep 5\"}\n")
            .await
            .unwrap();
        write_half.flush().await.unwrap();

        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let start_resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(start_resp["ok"], true);
        let job_id = start_resp["job_id"].as_str().unwrap().to_owned();

        tokio::time::sleep(Duration::from_millis(80)).await;

        // Dispatch bash_kill (takes ~250ms), then immediately send the first half of request 3
        let kill_req = format!("{{\"id\":2,\"op\":\"bash_kill\",\"job_id\":\"{job_id}\"}}\n");
        write_half.write_all(kill_req.as_bytes()).await.unwrap();
        write_half
            .write_all(b"{\"id\":3,\"op\":\"bash_")
            .await
            .unwrap();
        write_half.flush().await.unwrap();

        // Wait for bash_kill response; inflight.join_next() runs while request 3 is half-read
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        let kill_resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(kill_resp["id"], 2);
        assert_eq!(kill_resp["ok"], true);
        assert_eq!(kill_resp["state"], "killed");

        // Send the second half of request 3; previously frame.clear() wiped the prefix
        let rest_req = format!("status\",\"job_id\":\"{job_id}\"}}\n");
        write_half.write_all(rest_req.as_bytes()).await.unwrap();
        write_half.flush().await.unwrap();

        line.clear();
        reader.read_line(&mut line).await.unwrap();
        let status_resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(status_resp["id"], 3);
        assert_eq!(status_resp["ok"], true);
        assert_eq!(status_resp["state"], "killed");

        drop(write_half);
        drop(reader);
        let _ = shutdown_tx.send(true);
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn bash_start_aborted_mid_on_job_started_still_calls_on_job_finished() {
        struct SlowStartHook {
            started_entered: Arc<tokio::sync::Notify>,
            gate: Arc<tokio::sync::Notify>,
            finished_tx: StdMutex<Option<oneshot::Sender<ExecJobFinishInfo>>>,
        }

        impl ExecPersistenceHook for SlowStartHook {
            fn on_job_started<'a>(&'a self, _info: ExecJobStartInfo) -> ExecHookFuture<'a, bool> {
                Box::pin(async move {
                    self.started_entered.notify_one();
                    self.gate.notified().await;
                    Ok(true)
                })
            }

            fn on_job_output<'a>(
                &'a self,
                _job_id: &'a str,
                _owner_agent_id: &'a str,
                _last_output_ms: i64,
            ) -> ExecHookFuture<'a, ()> {
                Box::pin(async { Ok(()) })
            }

            fn on_job_finished<'a>(&'a self, info: ExecJobFinishInfo) -> ExecHookFuture<'a, ()> {
                Box::pin(async move {
                    if let Some(tx) = self
                        .finished_tx
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        let _ = tx.send(info);
                    }
                    Ok(())
                })
            }
        }

        let started_entered = Arc::new(tokio::sync::Notify::new());
        let gate = Arc::new(tokio::sync::Notify::new());
        let (finished_tx, finished_rx) = oneshot::channel();
        let hook = Arc::new(SlowStartHook {
            started_entered: started_entered.clone(),
            gate: gate.clone(),
            finished_tx: StdMutex::new(Some(finished_tx)),
        });
        let mgr = ExecManager::with_hook(hook);

        let mgr_clone = mgr.clone();
        let start_handle = tokio::spawn(async move {
            mgr_clone
                .bash_start(BashStartRequest {
                    command: "echo fast".into(),
                    timeout_sec: Some(10),
                    owner_agent_id: Some("1".into()),
                    ..Default::default()
                })
                .await
        });

        // Wait until bash_start is inside on_job_started, then abort it (simulating disconnect)
        started_entered.notified().await;
        start_handle.abort();
        let _ = start_handle.await;

        let finish_info = tokio::time::timeout(Duration::from_secs(3), finished_rx)
            .await
            .expect("on_job_finished was not invoked after aborted bash_start")
            .unwrap();
        assert_eq!(finish_info.owner_agent_id.as_deref(), Some("1"));
        assert_eq!(finish_info.state, ExecJobState::Exited);
    }
}
