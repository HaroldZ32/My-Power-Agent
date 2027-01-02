mod adoptions;
mod git_operations;
mod project_imports;
pub(crate) mod roles;
use crate::memory::config::ensure_private_dir;
use crate::memory::service::{FireSummary, HireContextSummary, MemoryService};
use crate::memory::store::MemoryError;
use crate::orchestrator::{
    check_agent_fire_git_safety, clone_agent_workspace, clone_hub, ensure_harness_binary_available,
    ensure_project_git_ready, git_workspace_status, repo_git_log, repo_git_status, repo_tree,
    sync_agent_with_hub, validate_git_branch_name, GitDetailedStatus, GitSyncAction, GitSyncResult,
    HarnessKind, HireLaunchContext, ManagedPaths, OrchestratorState, GIT_APPLY_GUIDANCE,
    GIT_APPLY_TARGET_REQUIRED,
};
use crate::store::{
    mint_random_hex, sha256_bytes, validate_ai_agent_id, validate_project_name, AgentRecord,
    ControlCommand, Error as StoreError, ExecJobRecord, FireGuardStatus, GitGrantRecord,
    HumanQuestionRecord, ProjectRecord, StoreEvent, SubagentRecord,
};
pub use git_operations::GitAction;
pub(crate) use roles::ResidentGuard;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};

pub type TokenDigest = [u8; 32];
pub type Roster = Arc<StdRwLock<BTreeMap<String, TokenDigest>>>;
pub type Events = Arc<StdRwLock<BTreeMap<String, [watch::Sender<()>; 4]>>>;

/// Complete a reviewed issuance interrupted after the database commit.
/// A leftover pre-commit file cannot replace another incarnation's token.
pub fn finish_credential(state: &Path, id: &str, digest: &TokenDigest) -> std::io::Result<bool> {
    use std::io::{Error, ErrorKind};
    use std::os::unix::fs::MetadataExt;
    validate_ai_agent_id(id).map_err(|_| Error::from(ErrorKind::InvalidInput))?;
    let directory = state.join("credentials");
    let staged = directory.join(format!(".agent-{id}.json.issuing"));
    let path = directory.join(format!("agent-{id}.json"));
    let meta = match staged.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    if !meta.is_file() || meta.mode() & 0o777 != 0o600 || meta.len() > 4096 {
        return Err(ErrorKind::InvalidData.into());
    }
    let body: Value = serde_json::from_slice(&fs::read(&staged)?)?;
    if body["agent_id"] != id || body["token"].as_str().map(sha256_bytes).as_ref() != Some(digest) {
        // A prior uncommitted creation attempt has no authority.
        return Ok(false);
    }
    if let Err(err) = fs::hard_link(&staged, &path) {
        if err.kind() != ErrorKind::AlreadyExists {
            return Err(err);
        }
        let final_meta = path.symlink_metadata()?;
        if (meta.dev(), meta.ino()) != (final_meta.dev(), final_meta.ino()) {
            return Err(err);
        }
    }
    fs::remove_file(&staged)?;
    fs::File::open(directory)?.sync_all()?;
    Ok(true)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectEvent {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub project_name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub payload: Value,
}

#[derive(Default)]
struct DispatchGates(
    std::sync::Mutex<std::collections::HashMap<String, std::sync::Weak<tokio::sync::RwLock<()>>>>,
);

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<ProjectEvent>,
    // Coalesced, content-free wakeups are never forwarded to project clients.
    direct: tokio::sync::watch::Sender<()>,
    dispatch: Arc<DispatchGates>,
    human_mail: tokio::sync::watch::Sender<()>,
    // Only a local human can subscribe. Never forward private deltas to tx.
    personal: broadcast::Sender<Value>,
    // The private home view is a single local human audience. Never mix
    // invalidation watermarks into a model's internal wakeup stream.
    home: watch::Sender<Value>,
    assignments: watch::Sender<()>,
    adoptions: adoptions::AdoptionWaiters,
    briefings: tokio::sync::watch::Sender<()>,
    seq: Arc<AtomicU64>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(64));
        Self {
            tx,
            seq: Arc::new(AtomicU64::new(1)),
            direct: tokio::sync::watch::channel(()).0,
            dispatch: Default::default(),
            human_mail: tokio::sync::watch::channel(()).0,
            personal: broadcast::channel(256).0,
            home: watch::channel(Value::Null).0,
            assignments: watch::channel(()).0,
            adoptions: Default::default(),
            briefings: tokio::sync::watch::channel(()).0,
        }
    }

    pub fn wake_assignments(&self) {
        self.assignments.send_replace(());
    }

    pub fn publish(
        &self,
        project_name: impl Into<String>,
        kind: impl Into<String>,
        agent_id: Option<String>,
        payload: Value,
    ) -> ProjectEvent {
        let ev = ProjectEvent {
            seq: self.seq.fetch_add(1, Ordering::Relaxed),
            timestamp_ms: now_ms(),
            project_name: project_name.into(),
            kind: kind.into(),
            agent_id,
            payload,
        };
        let _ = self.tx.send(ev.clone());
        ev
    }

    pub(crate) fn dispatch_gate(&self, actor: &str) -> Arc<tokio::sync::RwLock<()>> {
        let mut locks = self.dispatch.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lock) = locks.get(actor).and_then(|l| l.upgrade()) {
            return lock;
        }
        locks.retain(|_, l| l.strong_count() != 0);
        let lock = Arc::new(tokio::sync::RwLock::new(()));
        locks.insert(actor.into(), Arc::downgrade(&lock));
        lock
    }

    pub fn direct_changed(&self, targets: &[String]) {
        if targets.iter().any(|t| t == "0") {
            self.human_mail.send_replace(());
        }
        if targets.is_empty() || targets.iter().any(|t| t != "0") {
            self.direct.send_replace(());
        }
    }

    pub(crate) fn briefing_changed(&self) {
        self.briefings.send_replace(());
    }
    pub(crate) fn subscribe_briefings(&self) -> tokio::sync::watch::Receiver<()> {
        self.briefings.subscribe()
    }
    pub(crate) fn personal_event(&self, event: Value) {
        let _ = self.personal.send(event);
    }

    pub fn invalidate_home(&self, watermark: Value) {
        self.home.send_replace(watermark);
    }

    pub(crate) fn subscribe_home(&self) -> watch::Receiver<Value> {
        self.home.subscribe()
    }

    pub(crate) fn subscribe_personal(&self) -> broadcast::Receiver<Value> {
        self.personal.subscribe()
    }

    pub(crate) fn subscribe_human_mail(&self) -> tokio::sync::watch::Receiver<()> {
        self.human_mail.subscribe()
    }

    pub(crate) fn subscribe_direct(&self) -> tokio::sync::watch::Receiver<()> {
        self.direct.subscribe()
    }

    pub fn dispatch_store_event(&self, ev: StoreEvent) {
        if ev.kind == "personal_manager_queue" {
            self.personal_event(json!({"manager_queue":true}));
        } else if ev.kind == "personal_dispatch_update" {
            self.personal_event(ev.payload);
        } else if ev.kind == "personal_changed" {
            // Keep the private stream separate from public project events.
            self.personal_event(json!({}));
        } else {
            self.publish_store_event(ev);
        }
    }

    pub fn publish_store_event(&self, ev: StoreEvent) -> ProjectEvent {
        self.publish(ev.project_name, ev.kind, ev.agent_id, ev.payload)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ProjectEvent> {
        self.tx.subscribe()
    }
}

pub enum WorkerOp {
    Channel { agent: String, request: Arc<Value> },
    Control(ControlCommand),
}

pub enum WorkerReply {
    Channel(Value),
    Control(crate::store::Result<Value>),
}

pub struct WorkerJob {
    pub kind: WorkerOp,
    pub response: oneshot::Sender<WorkerReply>,
}

#[derive(Debug)]
pub enum ControlError {
    Invalid(String),
    Conflict(String),
    NotFound(String),
    Internal(String),
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict(code) if code == GIT_APPLY_TARGET_REQUIRED => {
                f.write_str(GIT_APPLY_GUIDANCE)
            }
            Self::Conflict(code)
                if matches!(
                    code.as_str(),
                    "git_target_checked_out"
                        | "git_merge_conflict"
                        | "git_merge_unavailable"
                        | "git_target_exists"
                        | "git_target_changed"
                        | "git_target_missing"
                ) =>
            {
                write!(f,"{code}. Review the new baseline or request a new delivery branch with --target-ref refs/heads/delivery/NAME and omit --merge.")
            }
            Self::Invalid(msg)
            | Self::Conflict(msg)
            | Self::NotFound(msg)
            | Self::Internal(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ControlError {}

impl ControlError {
    pub fn code(&self) -> &str {
        match self {
            Self::Invalid(code) | Self::Conflict(code) | Self::NotFound(code) => code,
            Self::Internal(_) => "internal_error",
        }
    }
}

impl From<StoreError> for ControlError {
    fn from(value: StoreError) -> Self {
        match value {
            StoreError::Request(code) => Self::Invalid(code),
            StoreError::Conflict(code) => Self::Conflict(code),
            StoreError::NotFound(code) => Self::NotFound(code),
            StoreError::Storage(err) => Self::Internal(format!("storage error: {err}")),
        }
    }
}

impl From<MemoryError> for ControlError {
    fn from(value: MemoryError) -> Self {
        match value {
            MemoryError::Invalid(msg) => Self::Invalid(msg),
            MemoryError::NotFound(msg) => Self::NotFound(msg),
            MemoryError::Conflict(msg) => Self::Conflict(msg),
            MemoryError::Config(msg) | MemoryError::External(msg) => Self::Internal(msg),
            MemoryError::Storage(err) => Self::Internal(format!("memory storage error: {err}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnAgentResult {
    pub agent: AgentRecord,
    pub credentials_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HireAgentRequest {
    pub agent_id: String,
    pub project_name: String,
    pub harness: HarnessKind,
    pub is_leader: bool,
    pub role: String,
    pub model: Option<String>,
    pub sub_model: Option<String>,
}

/// A local user confirms a specific running resident, not just a reusable ID.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StopAgentRequest {
    confirm_id: String,
    expected_identity: String,
    expected_project: String,
    expected_instance: String,
    expected_host_session_id: String,
    expected_pid: i64,
    expected_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HireAgentResult {
    pub agent: AgentRecord,
    pub session_nonce: String,
    pub workspace_path: PathBuf,
    pub branch_name: String,
    pub memory_context: HireContextSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FireAgentResult {
    pub fired: bool,
    pub agent: AgentRecord,
    pub project_name: String,
    pub fire_summary: FireSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MpaGitStatusReport {
    pub agent_id: String,
    pub project_name: String,
    pub assigned_branch: String,
    pub workspace_path: String,
    pub hub_git_path: String,
    pub status: GitDetailedStatus,
    pub grants: Vec<GitGrantRecord>,
}

#[derive(Clone)]
pub struct ControlPlaneHandle {
    state_dir: PathBuf,
    jobs: mpsc::Sender<WorkerJob>,
    roster: Roster,
    events: Events,
    event_bus: EventBus,
    memory: MemoryService,
    orchestrator: Arc<OrchestratorState>,
    pub(crate) secretary_lock: Arc<Mutex<()>>,
    pub(crate) services: crate::secretary::Services,
    // Claimed meeting Runs drain with work. Their leases must outlive
    // the background management services stopped by a maintenance pause.
    pub(crate) meeting_services: crate::secretary::Services,
    pub(crate) manager_lock: Arc<Mutex<()>>,
    pub(crate) submission_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) run_tokens:
        Arc<tokio::sync::RwLock<BTreeMap<TokenDigest, crate::orchestrator::liveness::WorkLease>>>,
    pub(crate) lifecycle_lock: Arc<Mutex<()>>,
    pub(crate) exec_admission: Arc<tokio::sync::RwLock<()>>,
    pub(crate) snapshot_lock: Arc<tokio::sync::RwLock<()>>,
    pub(crate) git_publications: Arc<crate::delivery::GitLocks>,
}

impl ControlPlaneHandle {
    pub fn new(
        state_dir: PathBuf,
        jobs: mpsc::Sender<WorkerJob>,
        roster: Roster,
        events: Events,
        event_bus: EventBus,
        memory: MemoryService,
        orchestrator: Arc<OrchestratorState>,
    ) -> Self {
        let handle = Self {
            state_dir,
            jobs,
            roster,
            events,
            event_bus,
            memory,
            orchestrator,
            secretary_lock: Default::default(),
            services: Default::default(),
            meeting_services: Default::default(),
            manager_lock: Default::default(),
            submission_lock: Default::default(),
            run_tokens: Default::default(),
            lifecycle_lock: Arc::new(Mutex::new(())),
            exec_admission: Default::default(),
            // Bound simultaneous restore workers and their scratch space.
            snapshot_lock: Arc::new(tokio::sync::RwLock::with_max_readers((), 4)),
            git_publications: Default::default(),
        };
        handle
            .orchestrator
            .hooks()
            .attach_control_plane(handle.clone());
        handle
    }

    pub fn attach_exec_manager(&self, exec: Arc<crate::orchestrator::exec::ExecManager>) {
        self.orchestrator.hooks().attach_exec_manager(exec);
    }

    pub fn start_runtime(&self, shutdown_rx: watch::Receiver<bool>) {
        self.orchestrator.hooks().start_runtime(shutdown_rx);
    }

    pub async fn shutdown_runtime(&self) {
        let _ = self.orchestrator.hooks().shutdown_runtime().await;
        self.memory.drain_automatic().await;
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn exec_socket_path(&self) -> PathBuf {
        self.state_dir
            .join(crate::orchestrator::exec::EXEC_SOCK_FILE)
    }

    pub(crate) fn roster(&self) -> &Roster {
        &self.roster
    }

    // Subscribe before the first indexed read. A writer racing with a read
    // advances the watch version, including between the reply and select.
    pub async fn watch_assignments(&self, mut stop: watch::Receiver<bool>) {
        use std::time::Duration;
        let mut wake = self.event_bus.assignments.subscribe();
        while !*stop.borrow() {
            wake.borrow_and_update();
            let delay = match self.send_control(ControlCommand::AdvanceAssignment).await {
                Ok(reply) => {
                    self.assignment_signal(&reply).await;
                    reply["due_ms"]
                        .as_i64()
                        .map(|due| due.saturating_sub(now_ms()).max(0) as u64)
                }
                Err(_) if self.jobs.is_closed() => break,
                Err(_) => Some(1_000),
            };
            if delay == Some(0) {
                tokio::task::yield_now().await;
                continue;
            }
            tokio::select! {
                _=stop.changed()=>break,
                res=wake.changed()=>if res.is_err(){wake=self.event_bus.assignments.subscribe()},
                _=tokio::time::sleep(Duration::from_millis(delay.unwrap_or(0))),if delay.is_some()=>{},
            }
        }
    }

    pub fn event_bus(&self) -> &EventBus {
        &self.event_bus
    }

    pub fn memory(&self) -> &MemoryService {
        &self.memory
    }

    pub fn orchestrator(&self) -> &Arc<OrchestratorState> {
        &self.orchestrator
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<ProjectEvent> {
        self.event_bus.subscribe()
    }

    pub(crate) async fn send_control_for_secretary(
        &self,
        cmd: ControlCommand,
    ) -> Result<Value, ControlError> {
        self.send_control(cmd).await
    }

    async fn send_control(&self, cmd: ControlCommand) -> Result<Value, ControlError> {
        let (tx, rx) = oneshot::channel();
        self.jobs
            .send(WorkerJob {
                kind: WorkerOp::Control(cmd),
                response: tx,
            })
            .await
            .map_err(|_| ControlError::Internal("control plane worker closed".into()))?;
        let reply = rx
            .await
            .map_err(|_| ControlError::Internal("control plane worker dropped response".into()))?;
        match reply {
            WorkerReply::Control(res) => res.map_err(ControlError::from),
            WorkerReply::Channel(_) => Err(ControlError::Internal(
                "unexpected channel reply for control op".into(),
            )),
        }
    }

    pub async fn spawn_agent(
        &self,
        id: &str,
        name: &str,
    ) -> Result<SpawnAgentResult, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.spawn_agent_locked(id, name, None).await
    }

    pub(crate) async fn spawn_agent_locked(
        &self,
        id: &str,
        name: &str,
        staffing: Option<Value>,
    ) -> Result<SpawnAgentResult, ControlError> {
        validate_ai_agent_id(id)?;
        if name.trim().is_empty() || name.len() > 128 {
            return Err(ControlError::Invalid("invalid_agent_name".into()));
        }

        let raw_token = mint_random_hex(32)?;
        let digest = sha256_bytes(&raw_token);
        let token_hash = hex::encode(digest);

        let creds_dir = self.state_dir.join("credentials");
        ensure_private_dir(&creds_dir).map_err(|e| {
            ControlError::Internal(format!("failed to create credentials dir: {e}"))
        })?;
        let creds_path = creds_dir.join(format!("agent-{id}.json"));
        let reviewed = staffing.is_some();
        let creds_tmp = if reviewed {
            if self
                .roster
                .read()
                .map_err(|_| ControlError::Internal("roster lock poisoned".into()))?
                .contains_key(id)
                || creds_path.symlink_metadata().is_ok()
            {
                return Err(ControlError::Conflict("agent_id_already_exists".into()));
            }
            creds_dir.join(format!(".agent-{id}.json.issuing"))
        } else {
            creds_dir.join(format!(".agent-{id}.json.tmp.{}", std::process::id()))
        };
        let creds_body = json!({
            "agent_id": id,
            "token": raw_token,
        });
        // A pending reviewed attempt may have committed without delivering
        // its receipt. Preserve the only recoverable credential until checked.
        if !reviewed {
            let _ = fs::remove_file(&creds_tmp);
        }
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&creds_tmp)
                .map_err(|error| {
                    if reviewed && error.kind() == std::io::ErrorKind::AlreadyExists {
                        ControlError::Conflict("staffing_reconcile_required".into())
                    } else {
                        ControlError::Internal(format!("failed to create credential file: {error}"))
                    }
                })?;
            let write_res = (|| -> Result<(), std::io::Error> {
                writeln!(file, "{creds_body}")?;
                file.sync_all()?;
                if reviewed {
                    fs::File::open(&creds_dir)?.sync_all()?;
                }
                Ok(())
            })();
            if let Err(e) = write_res {
                let _ = fs::remove_file(&creds_tmp);
                return Err(ControlError::Internal(format!(
                    "failed to write credential file: {e}"
                )));
            }
        }

        let inserted = if let Some(mut request) = staffing {
            request["phase"] = json!("issue");
            request["token_hash"] = json!(token_hash);
            request["credentials_path"] = json!(creds_path);
            self.secretary_store(request).await
        } else {
            self.send_control(ControlCommand::SpawnAgent {
                id: id.to_owned(),
                name: name.trim().to_owned(),
                token_hash,
                credentials_path: creds_path.display().to_string(),
            })
            .await
        };
        let val = match inserted {
            Ok(v) => v,
            Err(err) => {
                if !reviewed || !matches!(err, ControlError::Internal(_)) {
                    let _ = fs::remove_file(&creds_tmp);
                }
                return Err(err);
            }
        };

        if reviewed && val["state"] == "obsolete" {
            // Validation ran in the issue transaction. A drift receipt proves
            // that no record was inserted, so no credential may be published.
            let _ = fs::remove_file(&creds_tmp);
            return Err(ControlError::Conflict("plan_conditions_changed".into()));
        }
        if reviewed {
            if !matches!(finish_credential(&self.state_dir, id, &digest), Ok(true)) {
                return Err(ControlError::Internal("credential_pending_restart".into()));
            }
        } else if let Err(e) = fs::rename(&creds_tmp, &creds_path) {
            let _ = fs::remove_file(&creds_tmp);
            let _ = self
                .send_control(ControlCommand::KillAgent {
                    id: id.to_owned(),
                    confirm_id: id.to_owned(),
                })
                .await;
            return Err(ControlError::Internal(format!(
                "failed to rename credential file: {e}"
            )));
        }

        let agent: AgentRecord = match serde_json::from_value(val) {
            Ok(a) => a,
            Err(e) => {
                if reviewed {
                    return Err(ControlError::Internal("credential_pending_restart".into()));
                }
                let _ = self
                    .send_control(ControlCommand::KillAgent {
                        id: id.to_owned(),
                        confirm_id: id.to_owned(),
                    })
                    .await;
                let _ = fs::remove_file(&creds_path);
                return Err(ControlError::Internal(format!("invalid agent record: {e}")));
            }
        };

        if let Err(err) = (|| -> Result<(), ControlError> {
            {
                let mut roster_guard = self
                    .roster
                    .write()
                    .map_err(|_| ControlError::Internal("roster lock poisoned".into()))?;
                roster_guard.insert(id.to_owned(), digest);
            }
            {
                let mut events_guard = self
                    .events
                    .write()
                    .map_err(|_| ControlError::Internal("events lock poisoned".into()))?;
                events_guard
                    .entry(id.to_owned())
                    .or_insert_with(|| std::array::from_fn(|_| watch::channel(()).0));
            }
            self.memory.register_agent(id)?;
            Ok(())
        })() {
            if reviewed {
                return Err(ControlError::Internal("credential_pending_restart".into()));
            }
            let _ = self.roster.write().map(|mut g| g.remove(id));
            let _ = self.events.write().map(|mut g| g.remove(id));
            let _ = self
                .send_control(ControlCommand::KillAgent {
                    id: id.to_owned(),
                    confirm_id: id.to_owned(),
                })
                .await;
            let _ = fs::remove_file(&creds_path);
            return Err(err);
        }

        Ok(SpawnAgentResult {
            agent,
            credentials_path: creds_path,
        })
    }

    pub async fn get_agent(&self, id: &str) -> Result<AgentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::GetAgent { id: id.to_owned() })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid agent record: {e}")))
    }

    pub(crate) fn verify_issued_contact(&self, id: &str) -> Result<(), ControlError> {
        use std::os::unix::fs::MetadataExt;
        validate_ai_agent_id(id)?;
        let pending = || ControlError::Conflict("credential_pending_restart".into());
        let digest = self
            .roster
            .read()
            .map_err(|_| pending())?
            .get(id)
            .copied()
            .ok_or_else(pending)?;
        let path = self
            .state_dir
            .join("credentials")
            .join(format!("agent-{id}.json"));
        let meta = path.symlink_metadata().map_err(|_| pending())?;
        if !meta.is_file() || meta.mode() & 0o777 != 0o600 || meta.len() > 4096 {
            return Err(pending());
        }
        let body: Value = serde_json::from_slice(&fs::read(path).map_err(|_| pending())?)
            .map_err(|_| pending())?;
        if body["agent_id"] != id || body["token"].as_str().map(sha256_bytes) != Some(digest) {
            return Err(pending());
        }
        Ok(())
    }

    pub(crate) fn installed_harnesses() -> Vec<&'static str> {
        use crate::orchestrator::{ensure_harness_binary_available, HarnessKind::*};
        [Codex, Dsh, Agy, Pi]
            .into_iter()
            .filter(|h| ensure_harness_binary_available(*h).is_ok())
            .map(|h| h.as_str())
            .collect()
    }

    pub async fn people(&self, request: Value) -> Result<Value, ControlError> {
        let command = if request["action"] == "availability" {
            ControlCommand::CheckedAvailability {
                request,
                installed: Self::installed_harnesses(),
            }
        } else {
            ControlCommand::People(request)
        };
        self.send_control(command).await
    }

    pub async fn list_agents(&self) -> Result<Vec<AgentRecord>, ControlError> {
        let val = self.send_control(ControlCommand::ListAgents).await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid agent list: {e}")))
    }

    pub async fn update_agent_runtime(
        &self,
        id: &str,
        lifecycle_status: Option<&str>,
        pid: Option<Option<i64>>,
        host_session_id: Option<Option<String>>,
        last_error: Option<Option<String>>,
    ) -> Result<AgentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpdateAgentRuntime {
                id: id.to_owned(),
                lifecycle_status: lifecycle_status.map(str::to_owned),
                pid,
                host_session_id,
                last_error,
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid agent record: {e}")))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_agent_host_runtime(
        &self,
        id: &str,
        lifecycle_status: Option<&str>,
        pid: Option<Option<i64>>,
        subagent_pid: Option<Option<i64>>,
        host_session_id: Option<Option<String>>,
        last_error: Option<Option<String>>,
        recovery_attempts: Option<i64>,
        recovery_snapshot_json: Option<Option<String>>,
        last_heartbeat_ms: Option<i64>,
    ) -> Result<AgentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpdateAgentHostRuntime {
                id: id.to_owned(),
                lifecycle_status: lifecycle_status.map(str::to_owned),
                pid,
                subagent_pid,
                host_session_id,
                last_error,
                recovery_attempts,
                recovery_snapshot_json,
                last_heartbeat_ms,
                preserve_inactive_status: false,
                expected_project_name: None,
                require_paused_status: false,
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid agent record: {e}")))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_agent_host_runtime_if_active(
        &self,
        id: &str,
        lifecycle_status: Option<&str>,
        pid: Option<Option<i64>>,
        subagent_pid: Option<Option<i64>>,
        host_session_id: Option<Option<String>>,
        last_error: Option<Option<String>>,
        recovery_attempts: Option<i64>,
        recovery_snapshot_json: Option<Option<String>>,
        last_heartbeat_ms: Option<i64>,
    ) -> Result<AgentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpdateAgentHostRuntime {
                id: id.to_owned(),
                lifecycle_status: lifecycle_status.map(str::to_owned),
                pid,
                subagent_pid,
                host_session_id,
                last_error,
                recovery_attempts,
                recovery_snapshot_json,
                last_heartbeat_ms,
                preserve_inactive_status: true,
                expected_project_name: None,
                require_paused_status: false,
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid agent record: {e}")))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_agent_host_runtime_if_paused(
        &self,
        id: &str,
        expected_project_name: &str,
        lifecycle_status: Option<&str>,
        pid: Option<Option<i64>>,
        subagent_pid: Option<Option<i64>>,
        host_session_id: Option<Option<String>>,
        last_error: Option<Option<String>>,
        recovery_attempts: Option<i64>,
        recovery_snapshot_json: Option<Option<String>>,
        last_heartbeat_ms: Option<i64>,
    ) -> Result<AgentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpdateAgentHostRuntime {
                id: id.to_owned(),
                lifecycle_status: lifecycle_status.map(str::to_owned),
                pid,
                subagent_pid,
                host_session_id,
                last_error,
                recovery_attempts,
                recovery_snapshot_json,
                last_heartbeat_ms,
                preserve_inactive_status: false,
                expected_project_name: Some(expected_project_name.to_owned()),
                require_paused_status: true,
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid agent record: {e}")))
    }

    pub async fn create_project(
        &self,
        name: &str,
        location: &Path,
        snapshot: bool,
    ) -> Result<ProjectRecord, ControlError> {
        self.create_project_with_options(name, location, snapshot, false)
            .await
    }

    pub(crate) async fn create_project_with_options(
        &self,
        name: &str,
        location: &Path,
        snapshot: bool,
        head_only: bool,
    ) -> Result<ProjectRecord, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.create_project_locked(name, location, snapshot, head_only, None)
            .await
    }

    pub(crate) async fn create_project_locked(
        &self,
        name: &str,
        location: &Path,
        snapshot: bool,
        head_only: bool,
        chat_plan: Option<(&str, &str, Option<Value>)>,
    ) -> Result<ProjectRecord, ControlError> {
        self.check_project_available(name, location).await?;
        if head_only {
            if snapshot || !location.is_absolute() || !location.join(".git").exists() {
                return Err(ControlError::Invalid(
                    "head_only requires an absolute repository root and excludes snapshot".into(),
                ));
            }
            let head = crate::orchestrator::git::run_git(
                &["rev-parse", "--verify", "HEAD^{commit}"],
                Some(location),
            )
            .map_err(ControlError::Conflict)?;
            if !head.status.success() {
                return Err(ControlError::Conflict("missing HEAD commit".into()));
            }
        } else {
            ensure_project_git_ready(location, snapshot).map_err(ControlError::Conflict)?;
        }
        let ws_root = self
            .orchestrator
            .paths
            .project_workspace_root(name)
            .map_err(ControlError::Invalid)?;
        let ws_root_existed = ws_root.exists();
        let hub_git = self
            .orchestrator
            .paths
            .hub_git_dir(name)
            .map_err(ControlError::Invalid)?;
        clone_hub(location, &hub_git, head_only).map_err(ControlError::Internal)?;

        let canonical_loc = fs::canonicalize(location).unwrap_or_else(|_| location.to_path_buf());
        let cmd = match chat_plan {
            Some((req_id, ws_mode, pending_staffing)) => ControlCommand::CreateProjectChecked {
                name: name.to_owned(),
                location: canonical_loc.display().to_string(),
                hub_git_path: hub_git.display().to_string(),
                workspace_mode: ws_mode.to_owned(),
                pending_staffing,
                chat_request_id: req_id.to_owned(),
            },
            None => ControlCommand::CreateProject {
                name: name.to_owned(),
                location: canonical_loc.display().to_string(),
                hub_git_path: hub_git.display().to_string(),
            },
        };
        let val = match self.send_control(cmd).await {
            Ok(v) => v,
            Err(err) => {
                if !ws_root_existed && ws_root.exists() {
                    let _ = fs::remove_dir_all(&ws_root);
                }
                return Err(err);
            }
        };
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid project record: {e}")))
    }

    pub async fn get_project(&self, name: &str) -> Result<ProjectRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::GetProject {
                name: name.to_owned(),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid project record: {e}")))
    }

    pub(crate) async fn snapshot_ledger(
        &self,
        ledger: crate::snapshot::Ledger,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::Work(crate::store::WorkCommand::Snapshot(
            Box::new(ledger),
        )))
        .await
    }

    pub(crate) async fn joint_authorization(
        &self,
        project: &str,
        request: &Value,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::Work(
            crate::store::WorkCommand::JointAuthorization {
                project: project.into(),
                request: request.clone(),
            },
        ))
        .await
    }

    pub async fn work(&self, command: crate::store::WorkCommand) -> Result<Value, ControlError> {
        use crate::store::WorkCommand;
        if let WorkCommand::User { project, request } = &command {
            if crate::delivery::handled(request) {
                return self.delivery_request(project, request).await;
            }
            if matches!(
                request["action"].as_str(),
                Some("version.promote" | "version.restore")
            ) {
                return self.update_version(project, request).await;
            }
        }
        if let WorkCommand::Models { request } = &command {
            if request["action"]
                .as_str()
                .is_some_and(|a| a.starts_with("resident.") || a.starts_with("service."))
            {
                return self.role_models(request.clone()).await;
            }
        }
        // Serialize changes to seats with workspace creation during resident hire.
        let edits_seats = match &command {
            WorkCommand::User { request, .. } => matches!(
                request["action"].as_str(),
                Some(
                    "enable"
                        | "join"
                        | "leave"
                        | "leader"
                        | "runtime.set"
                        | "runtime.batch"
                        | "runtime.forget"
                )
            ),
            WorkCommand::Models { .. } => true,
            WorkCommand::Director { request, .. } => {
                matches!(request["action"].as_str(), Some("appoint" | "dismiss"))
            }
            _ => false,
        };
        let _cancel = if matches!(&command,WorkCommand::User{request,..}
            if matches!(request["action"].as_str(),Some("cancel"|"cancel.batch")))
        {
            Some(self.submission_lock.lock().await)
        } else {
            None
        };
        let _guard = if edits_seats {
            Some(self.lifecycle_lock.lock().await)
        } else {
            None
        };
        let command = match command {
            WorkCommand::User { project, request }
                if matches!(
                    request["action"].as_str(),
                    Some(
                        "runtime.preview"
                            | "runtime.batch"
                            | "meeting.preview"
                            | "meeting.open"
                            | "meeting.resume"
                    )
                ) || (request["action"] == "join" && request.get("person_review").is_some()) =>
            {
                // Resolve executables outside the SQLite transaction. The store
                // still checks replay before inspecting current availability.
                let installed = Self::installed_harnesses();
                WorkCommand::CheckedRuntime {
                    project,
                    request,
                    installed,
                }
            }
            other => other,
        };
        self.send_control(ControlCommand::Work(command)).await
    }
    pub async fn work_queue(&self, name: &str) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::GetWorkQueue {
            name: name.to_owned(),
        })
        .await
    }

    pub async fn list_projects(&self) -> Result<Vec<ProjectRecord>, ControlError> {
        let val = self.send_control(ControlCommand::ListProjects).await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid project list: {e}")))
    }

    pub async fn set_leader(
        &self,
        project_name: &str,
        agent_id: &str,
    ) -> Result<ProjectRecord, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.set_leader_locked(project_name, agent_id, None, None, None)
            .await
    }

    pub(crate) async fn set_leader_locked(
        &self,
        project_name: &str,
        agent_id: &str,
        expected_instance: Option<&str>,
        expected_leader: Option<Option<String>>,
        chat_request_id: Option<&str>,
    ) -> Result<ProjectRecord, ControlError> {
        let before = self.get_project(project_name).await?;
        let hooks = self.orchestrator.hooks();
        let changing = before.leader_id.as_deref() != Some(agent_id);
        let eligible = changing
            && matches!(before.status.as_str(), "active" | "paused")
            && before.members.iter().any(|m| {
                m.agent_id == agent_id
                    && !matches!(m.lifecycle_status.as_str(), "degraded" | "failed")
            });
        let restart_target = eligible
            && hooks
                .prepare_promotion(agent_id)
                .await
                .map_err(ControlError::Internal)?;
        let result = self
            .send_control(ControlCommand::SetProjectLeaderChecked {
                project_name: project_name.to_owned(),
                agent_id: agent_id.to_owned(),
                expected_instance: expected_instance.map(str::to_owned),
                expected_leader,
                chat_request_id: chat_request_id.map(str::to_owned),
            })
            .await;
        if result.is_ok() {
            hooks
                .on_leader_changed(project_name, agent_id)
                .map_err(ControlError::Internal)?;
        }
        // Start fresh sessions with the persisted role even if the transaction
        // failed. A resumed thread would retain its old instructions and tools.
        let promoted = if restart_target {
            hooks.on_agent_restarted(agent_id).await
        } else {
            Ok(())
        };
        let val = result?;
        if let Some(previous) = before
            .leader_id
            .filter(|id| changing && hooks.is_host_running(id))
        {
            hooks
                .on_agent_restarted(&previous)
                .await
                .map_err(ControlError::Internal)?;
        }
        promoted.map_err(ControlError::Internal)?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid project record: {e}")))
    }

    /// A deferred start is bound to the same project instance and appointment.
    /// Missing process metadata alone must never authorize a launch.
    pub(crate) async fn paused_start_marker(
        &self,
        project: &ProjectRecord,
        agent: &AgentRecord,
    ) -> Result<String, ControlError> {
        if agent.project_name.as_deref() != Some(project.name.as_str()) {
            return Err(ControlError::Conflict("agent_project_changed".into()));
        }
        let seat = self
            .work(crate::store::WorkCommand::RoleLaunch {
                project: Some(project.name.clone()),
                owner: agent.id.clone(),
                version: None,
            })
            .await?;
        let binding = seat["resident_binding"]
            .as_str()
            .ok_or_else(|| ControlError::Conflict("resident_selection_changed".into()))?;
        Ok(json!({"deferred_resident_start":binding,"identity":agent.identity}).to_string())
    }

    async fn start_deferred_residents(&self, project: &ProjectRecord) {
        for member in &project.members {
            let id = &member.agent_id;
            if member.lifecycle_status != "idle" || self.orchestrator.hooks().is_host_running(id) {
                continue;
            }
            let Ok(agent) = self.get_agent(id).await else {
                continue;
            };
            let Some(marker) = agent.recovery_snapshot_json.as_deref() else {
                continue;
            };
            if agent.pid.is_some()
                || agent.subagent_pid.is_some()
                || agent.host_session_id.is_some()
                || agent.lifecycle_status != "idle"
                || self
                    .paused_start_marker(project, &agent)
                    .await
                    .ok()
                    .as_deref()
                    != Some(marker)
            {
                continue;
            }
            // The status transition already committed. Restart reports a failed
            // launch against the affected seat, independently of its peers.
            let _ = self.restart_agent_locked(id, None).await;
        }
    }

    pub async fn set_project_status(
        &self,
        project_name: &str,
        status: &str,
    ) -> Result<ProjectRecord, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.set_project_status_locked(project_name, status, None, None, None, None, None, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn set_project_status_locked(
        &self,
        project_name: &str,
        status: &str,
        expected_instance: Option<&str>,
        expected_status: Option<&str>,
        expected_board_version: Option<u64>,
        expected_residents: Option<usize>,
        expected_active_runs: Option<usize>,
        chat_request_id: Option<&str>,
    ) -> Result<ProjectRecord, ControlError> {
        let resuming =
            status == "active" && self.get_project(project_name).await?.status == "paused";
        let val = self
            .send_control(ControlCommand::SetProjectStatusChecked {
                project_name: project_name.to_owned(),
                status: status.to_owned(),
                expected_instance: expected_instance.map(str::to_owned),
                expected_status: expected_status.map(str::to_owned),
                expected_board_version,
                expected_residents,
                expected_active_runs,
                chat_request_id: chat_request_id.map(str::to_owned),
            })
            .await?;
        let project: ProjectRecord = serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid project record: {e}")))?;
        match status {
            "paused" => {
                self.orchestrator
                    .hooks()
                    .on_project_paused(project_name)
                    .map_err(ControlError::Internal)?;
            }
            "active" => {
                self.orchestrator
                    .hooks()
                    .on_project_resumed(project_name)
                    .map_err(ControlError::Internal)?;
                if resuming && !project.members.is_empty() {
                    self.start_deferred_residents(&project).await;
                    return self.get_project(project_name).await;
                }
            }
            "aborted" => {
                self.orchestrator
                    .hooks()
                    .on_project_aborted(project_name)
                    .map_err(ControlError::Internal)?;
            }
            _ => {}
        }
        Ok(project)
    }

    pub async fn delete_project(
        &self,
        project_name: &str,
        force: bool,
    ) -> Result<Value, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.delete_project_locked(project_name, force, None, None, None, None, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn delete_project_locked(
        &self,
        project_name: &str,
        force: bool,
        expected_instance: Option<&str>,
        expected_status: Option<&str>,
        expected_board_version: Option<u64>,
        expected_residents: Option<usize>,
        chat_request_id: Option<&str>,
    ) -> Result<Value, ControlError> {
        let _snapshots = self.snapshot_lock.write().await;
        validate_project_name(project_name)?;
        if expected_instance.is_some() || expected_board_version.is_some() {
            let board = self
                .work(crate::store::WorkCommand::User {
                    project: project_name.to_owned(),
                    request: json!({"action": "list"}),
                })
                .await?;
            if let Some(want_uid) = expected_instance {
                if board["instance"].as_str() != Some(want_uid) {
                    return Err(ControlError::Conflict("stale_project_instance".into()));
                }
            }
            if let Some(want_ver) = expected_board_version {
                if board["version"].as_u64() != Some(want_ver) {
                    return Err(ControlError::Conflict("stale_work_version".into()));
                }
            }
        }
        let proj = self.get_project(project_name).await?;
        if let Some(want_st) = expected_status {
            if proj.status != want_st {
                return Err(ControlError::Conflict("project_status_changed".into()));
            }
        }
        if let Some(want_res) = expected_residents {
            if proj.members.len() != want_res {
                return Err(ControlError::Conflict("project_members_changed".into()));
            }
        }
        if !proj.members.is_empty() && !force {
            return Err(ControlError::Conflict("project_has_active_members".into()));
        }
        self.git_record(project_name, crate::store::GitCommand::CheckDeletion)
            .await?;
        if force && !proj.members.is_empty() {
            for member in &proj.members {
                let _ = self.revoke_session_nonces(&member.agent_id).await;
                self.orchestrator
                    .hooks()
                    .on_agent_fired(&member.agent_id, project_name)
                    .await
                    .map_err(ControlError::Internal)?;
                let _ = self.memory.on_agent_fire(&member.agent_id).await;
            }
        }
        let res = self
            .send_control(ControlCommand::DeleteProjectChecked {
                project_name: project_name.to_owned(),
                force,
                expected_instance: expected_instance.map(str::to_owned),
                expected_status: expected_status.map(str::to_owned),
                expected_board_version,
                expected_residents,
                chat_request_id: chat_request_id.map(str::to_owned),
            })
            .await?;
        let ws_root = self
            .orchestrator
            .paths
            .project_workspace_root(project_name)
            .map_err(ControlError::Invalid)?;
        // Snapshot-native projects never claimed a name-based Hub. A
        // directory placed there afterwards does not belong to this UID.
        if !proj.hub_git_path.is_empty() && ws_root.exists() {
            fs::remove_dir_all(&ws_root).map_err(|e| {
                ControlError::Internal(format!(
                    "failed to remove project workspace '{}': {e}",
                    ws_root.display()
                ))
            })?;
        }
        Ok(res)
    }

    async fn rollback_failed_hire(
        &self,
        agent_id: &str,
        project_name: &str,
        restored_leader_id: Option<String>,
        workspace_path: &Path,
        remove_workspace: bool,
        chat_request_id: Option<&str>,
    ) {
        let _ = self.revoke_session_nonces(agent_id).await;
        let _ = self
            .send_control(ControlCommand::RollbackHire {
                agent_id: agent_id.to_owned(),
                project_name: project_name.to_owned(),
                restored_leader_id,
                chat_request_id: chat_request_id.map(str::to_owned),
            })
            .await;
        if remove_workspace && workspace_path.exists() {
            let _ = fs::remove_dir_all(workspace_path);
        }
    }

    pub async fn hire_agent(&self, req: HireAgentRequest) -> Result<HireAgentResult, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.hire_agent_locked(req, None, None, None, None, None)
            .await
    }

    pub(crate) async fn hire_agent_locked(
        &self,
        req: HireAgentRequest,
        seat_preference: Option<Value>,
        expected_instance: Option<&str>,
        expected_status: Option<&str>,
        expected_members_count: Option<usize>,
        chat_request_id: Option<&str>,
    ) -> Result<HireAgentResult, ControlError> {
        validate_ai_agent_id(&req.agent_id)?;
        validate_project_name(&req.project_name)?;

        let mut resuming_committed_hire = false;
        if let Some(req_id) = chat_request_id {
            let done_step = self
                .send_control(ControlCommand::ChatPlanStep {
                    request_id: req_id.to_owned(),
                    step: "person".into(),
                    write: None,
                    delete: false,
                })
                .await?;
            if done_step["step"].is_object() {
                let live_agent = self.get_agent(&req.agent_id).await?;
                let ws_path = live_agent
                    .workspace_path
                    .as_deref()
                    .map(PathBuf::from)
                    .unwrap_or_default();
                let br_name = live_agent.branch_name.clone().unwrap_or_default();
                let mem_ctx = self.memory.on_agent_hire(&req.agent_id).await?;
                return Ok(HireAgentResult {
                    agent: live_agent,
                    session_nonce: String::new(),
                    workspace_path: ws_path,
                    branch_name: br_name,
                    memory_context: mem_ctx,
                });
            }
            let db_step = self
                .send_control(ControlCommand::ChatPlanStep {
                    request_id: req_id.to_owned(),
                    step: "person_hire_db".into(),
                    write: None,
                    delete: false,
                })
                .await?;
            if db_step["step"].is_object() {
                resuming_committed_hire = true;
            }
        }

        let agent = self.get_agent(&req.agent_id).await?;
        if let Some(ref existing_proj) = agent.project_name {
            if !(resuming_committed_hire && existing_proj == &req.project_name) {
                return Err(ControlError::Conflict(format!(
                    "agent_already_hired:{existing_proj}"
                )));
            }
        }
        let proj = self.get_project(&req.project_name).await?;
        if proj.snapshot_id.is_some() {
            return Err(ControlError::Conflict(
                "snapshot_requires_on_demand_team".into(),
            ));
        }
        if proj.status == "deleted" || proj.status == "aborted" {
            return Err(ControlError::Conflict("project_not_hireable".into()));
        }
        if !resuming_committed_hire {
            if let Some(want_st) = expected_status {
                if proj.status != want_st {
                    return Err(ControlError::Conflict("project_status_changed".into()));
                }
            }
            if let Some(want_cnt) = expected_members_count {
                if proj.members.len() != want_cnt {
                    return Err(ControlError::Conflict("project_members_changed".into()));
                }
            }
            if req.is_leader && proj.leader_id.is_some() {
                return Err(ControlError::Conflict("project_already_has_leader".into()));
            }
        }
        self.send_control(ControlCommand::Work(
            crate::store::WorkCommand::CheckResident {
                agent: req.agent_id.clone(),
                project: req.project_name.clone(),
            },
        ))
        .await?;
        let restored_leader_id = if resuming_committed_hire && req.is_leader {
            None
        } else {
            proj.leader_id.clone()
        };
        let hired_role = req.role.clone();
        let hired_is_leader = req.is_leader;

        let workspace_path = self
            .orchestrator
            .paths
            .agent_workspace_dir(&req.project_name, &req.agent_id)
            .map_err(ControlError::Invalid)?;
        let ws_existed_before = workspace_path.exists();
        let branch_name = ManagedPaths::agent_branch_name(&req.agent_id);
        if !resuming_committed_hire || !workspace_path.exists() {
            clone_agent_workspace(Path::new(&proj.hub_git_path), &workspace_path, &branch_name)
                .map_err(ControlError::Internal)?;
        }

        let _hired_val = match self
            .send_control(ControlCommand::HireAgentChecked(Box::new(
                crate::store::HireAgentCheckedArgs {
                    agent_id: req.agent_id.clone(),
                    project_name: req.project_name.clone(),
                    harness: req.harness.as_str().to_owned(),
                    is_leader: req.is_leader,
                    role: req.role.clone(),
                    model: req.model.clone(),
                    sub_model: req.sub_model.clone(),
                    seat_preference,
                    workspace_path: workspace_path.display().to_string(),
                    branch_name: branch_name.clone(),
                    expected_instance: expected_instance.map(str::to_owned),
                    expected_status: expected_status.map(str::to_owned),
                    expected_members_count,
                    chat_request_id: chat_request_id.map(str::to_owned),
                },
            )))
            .await
        {
            Ok(v) => v,
            Err(err) => {
                if !ws_existed_before && workspace_path.exists() {
                    let _ = fs::remove_dir_all(&workspace_path);
                }
                return Err(err);
            }
        };

        let nonce_val = match self
            .send_control(ControlCommand::MintSessionNonce {
                agent_id: req.agent_id.clone(),
                project_name: req.project_name.clone(),
                role: "captain".into(),
                harness: req.harness.as_str().to_owned(),
                ttl_ms: 86_400_000,
            })
            .await
        {
            Ok(v) => v,
            Err(err) => {
                self.rollback_failed_hire(
                    &req.agent_id,
                    &req.project_name,
                    restored_leader_id,
                    &workspace_path,
                    !ws_existed_before,
                    chat_request_id,
                )
                .await;
                return Err(err);
            }
        };
        let Some(session_nonce) = nonce_val["nonce"].as_str().map(str::to_owned) else {
            self.rollback_failed_hire(
                &req.agent_id,
                &req.project_name,
                restored_leader_id,
                &workspace_path,
                !ws_existed_before,
                chat_request_id,
            )
            .await;
            return Err(ControlError::Internal(
                "missing minted session nonce".into(),
            ));
        };

        let memory_context = match self.memory.on_agent_hire(&req.agent_id).await {
            Ok(ctx) => ctx,
            Err(err) => {
                self.rollback_failed_hire(
                    &req.agent_id,
                    &req.project_name,
                    restored_leader_id,
                    &workspace_path,
                    !ws_existed_before,
                    chat_request_id,
                )
                .await;
                return Err(err.into());
            }
        };
        let memory_context_json = serde_json::to_value(&memory_context).unwrap_or(Value::Null);

        let launch_ctx = HireLaunchContext {
            agent_id: req.agent_id.clone(),
            project_name: req.project_name.clone(),
            harness: req.harness,
            is_leader: req.is_leader,
            role: req.role,
            model: req.model,
            sub_model: req.sub_model,
            workspace_path: workspace_path.clone(),
            branch_name: branch_name.clone(),
            session_nonce: session_nonce.clone(),
            credentials_path: PathBuf::from(&agent.credentials_path),
            memory_context_summary: memory_context_json,
        };

        if let Err(err) = self
            .orchestrator
            .hooks()
            .on_agent_hired(launch_ctx)
            .await
            .map_err(ControlError::Internal)
        {
            self.rollback_failed_hire(
                &req.agent_id,
                &req.project_name,
                restored_leader_id,
                &workspace_path,
                !ws_existed_before,
                chat_request_id,
            )
            .await;
            return Err(err);
        }

        // In M2.1 skeleton mode (no real OS child host spawned yet), park lifecycle_status as 'idle'
        // (or 'paused' if the project is currently paused) unless a real HarnessHost reports a live host.
        let offline_status = if proj.status == "paused" {
            "paused"
        } else {
            "idle"
        };
        let final_agent: AgentRecord = if !self.orchestrator.hooks().is_host_running(&req.agent_id)
        {
            match self
                .update_agent_runtime(&req.agent_id, Some(offline_status), None, None, None)
                .await
            {
                Ok(a) => a,
                Err(err) => {
                    let _ = self
                        .orchestrator
                        .hooks()
                        .on_agent_fired(&req.agent_id, &req.project_name)
                        .await;
                    self.rollback_failed_hire(
                        &req.agent_id,
                        &req.project_name,
                        restored_leader_id,
                        &workspace_path,
                        !ws_existed_before,
                        chat_request_id,
                    )
                    .await;
                    return Err(err);
                }
            }
        } else {
            self.get_agent(&req.agent_id).await?
        };

        if let Some(req_id) = chat_request_id {
            let step_val = json!({
                "kind": "person",
                "action": "resident_hire",
                "agent": final_agent.id,
                "identity": final_agent.identity,
                "name": final_agent.display_name,
                "project": req.project_name,
                "instance": expected_instance,
                "role": hired_role,
                "is_leader": hired_is_leader,
                "harness": final_agent.harness,
                "model": final_agent.model,
                "sub_model": final_agent.sub_model,
                "status": final_agent.lifecycle_status,
                "host_running": self.orchestrator.hooks().is_host_running(&req.agent_id),
            });
            let _ = self
                .send_control(ControlCommand::ChatPlanStep {
                    request_id: req_id.to_owned(),
                    step: "person".into(),
                    write: Some(step_val),
                    delete: false,
                })
                .await?;
        }

        Ok(HireAgentResult {
            agent: final_agent,
            session_nonce,
            workspace_path,
            branch_name,
            memory_context,
        })
    }

    pub async fn switch_agent(
        &self,
        agent_id: &str,
        harness: Option<HarnessKind>,
        model: Option<Option<String>>,
        sub_model: Option<Option<String>>,
    ) -> Result<AgentRecord, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        validate_ai_agent_id(agent_id)?;
        let existing = self.get_agent(agent_id).await?;
        if existing.project_name.is_none() {
            return Err(ControlError::Conflict("agent_not_hired".into()));
        }
        let effective_harness = harness.or_else(|| {
            existing
                .harness
                .as_deref()
                .and_then(|h| HarnessKind::parse(h).ok())
        });
        if let Some(target_harness) = effective_harness {
            if !self.orchestrator.hooks().has_host_override(target_harness) {
                ensure_harness_binary_available(target_harness).map_err(|msg| {
                    ControlError::Invalid(format!("missing_harness_binary: {msg}"))
                })?;
            }
        }
        let val = self
            .send_control(ControlCommand::SwitchAgent {
                agent_id: agent_id.to_owned(),
                harness: harness.map(|h| h.as_str().to_owned()),
                model,
                sub_model,
            })
            .await?;
        self.finish_switch(agent_id, val, &mut Default::default())
            .await
    }

    async fn finish_switch(
        &self,
        agent_id: &str,
        val: Value,
        observation: &mut crate::orchestrator::ResidentObservation,
    ) -> Result<AgentRecord, ControlError> {
        let was_degraded_or_failed = val["was_degraded_or_failed"].as_bool().unwrap_or(false);
        let agent_val = if val.get("agent").is_some() {
            val["agent"].clone()
        } else {
            val
        };
        let agent: AgentRecord = serde_json::from_value(agent_val)
            .map_err(|e| ControlError::Internal(format!("invalid agent record: {e}")))?;
        if let Some(ref h_str) = agent.harness {
            if let Ok(kind) = HarnessKind::parse(h_str) {
                if let Err(err) = self
                    .orchestrator
                    .hooks()
                    .on_agent_switched_with_observation(
                        agent_id,
                        kind,
                        agent.model.as_deref(),
                        agent.sub_model.as_deref(),
                        was_degraded_or_failed,
                        observation,
                    )
                    .await
                {
                    if !self.orchestrator.hooks().is_host_running(agent_id) {
                        if let Ok(cur) = self.get_agent(agent_id).await {
                            if cur.lifecycle_status != "degraded" {
                                let _ = self.revoke_session_nonces(agent_id).await;
                                let _ = self
                                    .update_agent_host_runtime(
                                        agent_id,
                                        Some("degraded"),
                                        Some(None),
                                        Some(None),
                                        Some(None),
                                        Some(Some(err.clone())),
                                        None,
                                        None,
                                        None,
                                    )
                                    .await;
                                if let Some(ref proj_name) = cur.project_name {
                                    if cur.is_leader {
                                        let _ = self
                                            .record_human_alert(
                                                proj_name,
                                                agent_id,
                                                &format!("CRITICAL: Project Leader (agent {agent_id}) failed during switch and is degraded: {err}"),
                                                Some(json!({
                                                    "severity": "critical",
                                                    "priority": "high",
                                                    "leader_blocked": true,
                                                    "agent_id": agent_id,
                                                    "reason": err,
                                                })),
                                            )
                                            .await;
                                        self.event_bus.publish(
                                            proj_name,
                                            "leader_degraded",
                                            Some(agent_id.to_owned()),
                                            json!({
                                                "severity": "critical",
                                                "priority": "high",
                                                "leader_blocked": true,
                                                "agent_id": agent_id,
                                                "reason": err,
                                            }),
                                        );
                                    } else {
                                        self.event_bus.publish(
                                            proj_name,
                                            "agent_degraded",
                                            Some(agent_id.to_owned()),
                                            json!({
                                                "severity": "high",
                                                "agent_id": agent_id,
                                                "reason": err,
                                            }),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    return Err(ControlError::Internal(err));
                }
            }
        }
        self.get_agent(agent_id).await
    }

    pub async fn fire_agent(
        &self,
        agent_id: &str,
        force: bool,
    ) -> Result<FireAgentResult, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.fire_agent_locked(agent_id, force, None).await
    }

    pub(crate) async fn fire_agent_locked(
        &self,
        agent_id: &str,
        force: bool,
        checked: Option<(&str, &str, &str)>,
    ) -> Result<FireAgentResult, ControlError> {
        validate_ai_agent_id(agent_id)?;

        let guard_val = self
            .send_control(ControlCommand::CheckFireGuards {
                id: agent_id.to_owned(),
            })
            .await?;
        let guard: FireGuardStatus = serde_json::from_value(guard_val)
            .map_err(|e| ControlError::Internal(format!("invalid fire guard status: {e}")))?;
        let Some(project_name) = guard.project_name.clone() else {
            return Err(ControlError::Conflict("agent_not_hired".into()));
        };
        if let Some((want_proj, want_uid, _)) = checked {
            if project_name != want_proj {
                return Err(ControlError::Conflict("agent_project_changed".into()));
            }
            let board = self
                .send_control(ControlCommand::Work(crate::store::WorkCommand::User {
                    project: project_name.clone(),
                    request: json!({"action": "list"}),
                }))
                .await?;
            if board["instance"].as_str() != Some(want_uid) {
                return Err(ControlError::Conflict("stale_project_instance".into()));
            }
        }
        if !guard.busy_reasons.is_empty() {
            return Err(ControlError::Conflict(format!(
                "agent_busy:{}",
                guard.busy_reasons.join(",")
            )));
        }

        if !force {
            if let Some(ref ws) = guard.workspace_path {
                let proj = self.get_project(&project_name).await?;
                let ws_path = PathBuf::from(ws);
                let hub_path = PathBuf::from(proj.hub_git_path);
                let branch_owned = guard.branch_name.clone();
                tokio::task::spawn_blocking(move || {
                    check_agent_fire_git_safety(&ws_path, Some(&hub_path), branch_owned.as_deref())
                })
                .await
                .map_err(|e| ControlError::Internal(format!("git fire safety task failed: {e}")))?
                .map_err(ControlError::Conflict)?;
            }
        }

        self.orchestrator
            .hooks()
            .on_agent_fired(agent_id, &project_name)
            .await
            .map_err(ControlError::Internal)?;

        let fire_summary = self.memory.on_agent_fire(agent_id).await?;

        let fired_val = self
            .send_control(ControlCommand::FireAgentChecked {
                id: agent_id.to_owned(),
                expected_project: checked.map(|(p, _, _)| p.to_owned()),
                expected_instance: checked.map(|(_, u, _)| u.to_owned()),
                force,
                chat_request_id: checked.map(|(_, _, r)| r.to_owned()),
            })
            .await?;
        let agent: AgentRecord = serde_json::from_value(fired_val["agent"].clone())
            .map_err(|e| ControlError::Internal(format!("invalid agent record: {e}")))?;

        Ok(FireAgentResult {
            fired: true,
            agent,
            project_name,
            fire_summary,
        })
    }

    pub(crate) async fn stop_reviewed_agent(
        &self,
        agent_id: &str,
        request: StopAgentRequest,
    ) -> Result<AgentRecord, ControlError> {
        if request.confirm_id != agent_id {
            return Err(ControlError::Invalid("confirm_id_mismatch".into()));
        }
        let _guard = self.lifecycle_lock.lock().await;
        let review = self
            .orchestrator
            .hooks()
            .review_host_stop(
                agent_id,
                &request.expected_project,
                &request.expected_host_session_id,
                request.expected_pid,
            )
            .ok_or_else(|| ControlError::Conflict("resident_target_changed".into()))?;
        self.stop_agent_locked(
            agent_id,
            Some((&request.expected_project, &request.expected_instance)),
            None,
            Some((&request, review)),
        )
        .await
    }

    pub async fn stop_agent(&self, agent_id: &str) -> Result<AgentRecord, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.stop_agent_locked(agent_id, None, None, None).await
    }

    pub(crate) async fn stop_agent_locked(
        &self,
        agent_id: &str,
        checked: Option<(&str, &str)>,
        chat_request_id: Option<&str>,
        review: Option<(&StopAgentRequest, crate::orchestrator::ReviewedHostStop)>,
    ) -> Result<AgentRecord, ControlError> {
        validate_ai_agent_id(agent_id)?;
        let existing = self.get_agent(agent_id).await?;
        let Some(project_name) = existing.project_name.clone() else {
            return Err(ControlError::Conflict("agent_not_hired".into()));
        };
        let proj = self.get_project(&project_name).await?;
        if proj.status == "deleted" {
            return Err(ControlError::Conflict("project_deleted".into()));
        }
        if let Some((want_proj, want_uid)) = checked {
            if project_name != want_proj {
                return Err(ControlError::Conflict("agent_project_changed".into()));
            }
            let board = self
                .send_control(ControlCommand::Work(crate::store::WorkCommand::User {
                    project: project_name.clone(),
                    request: json!({"action": "list"}),
                }))
                .await?;
            if board["instance"].as_str() != Some(want_uid) {
                return Err(ControlError::Conflict("stale_project_instance".into()));
            }
        }
        let hooks = self.orchestrator.hooks();
        if let Some((request, review)) = review {
            let current = self.get_agent(agent_id).await?;
            if current.identity != request.expected_identity
                || current.project_name.as_deref() != Some(&request.expected_project)
                || current.lifecycle_status != request.expected_status
                || current.host_session_id.as_deref() != Some(&request.expected_host_session_id)
            {
                return Err(ControlError::Conflict("resident_target_changed".into()));
            }
            let cleanup = hooks
                .detach_reviewed_stop(agent_id, &project_name, review)
                .ok_or_else(|| ControlError::Conflict("resident_target_changed".into()))?;
            // Never leave detached hosts running if the store is unavailable.
            let revoke = self.revoke_session_nonces(agent_id).await;
            cleanup.await.map_err(ControlError::Internal)?;
            revoke?;
        } else {
            self.revoke_session_nonces(agent_id).await?;
            hooks
                .on_agent_stopped(agent_id, &project_name)
                .await
                .map_err(ControlError::Internal)?;
        }
        let stopped_val = self
            .send_control(ControlCommand::StopAgentChecked {
                id: agent_id.to_owned(),
                expected_project: checked.map(|(p, _)| p.to_owned()),
                expected_instance: checked.map(|(_, u)| u.to_owned()),
                chat_request_id: chat_request_id.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(stopped_val)
            .map_err(|e| ControlError::Internal(format!("invalid agent record: {e}")))
    }

    pub async fn kill_agent(
        &self,
        agent_id: &str,
        confirm_id: &str,
    ) -> Result<Value, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.kill_agent_locked(agent_id, confirm_id, None).await
    }

    pub(crate) async fn kill_agent_locked(
        &self,
        agent_id: &str,
        confirm_id: &str,
        checked: Option<(&str, i64, &str)>,
    ) -> Result<Value, ControlError> {
        validate_ai_agent_id(agent_id)?;
        if agent_id != confirm_id {
            return Err(ControlError::Invalid("confirm_id_mismatch".into()));
        }

        let killed = self
            .send_control(ControlCommand::KillAgentChecked {
                id: agent_id.to_owned(),
                confirm_id: confirm_id.to_owned(),
                expected_identity: checked.map(|(ident, _, _)| ident.to_owned()),
                expected_revision: checked.map(|(_, rev, _)| rev),
                chat_request_id: checked.map(|(_, _, req_id)| req_id.to_owned()),
            })
            .await?;

        if let Ok(mut guard) = self.roster.write() {
            guard.remove(agent_id);
        }
        if let Ok(mut guard) = self.events.write() {
            guard.remove(agent_id);
        }
        if let Some(creds_path) = killed["credentials_path"].as_str() {
            let _ = fs::remove_file(creds_path);
        }

        let purged = self.memory.purge_agent_memory(agent_id).await?;
        if let Some((want_ident, _, req_id)) = checked {
            let step_val = json!({
                "kind": "person",
                "action": "resident_kill",
                "agent": agent_id,
                "identity": killed["identity"].as_str().unwrap_or(want_ident),
                "name": killed["name"],
                "status": "killed",
                "killed": killed["killed"] == true,
            });
            let _ = self
                .send_control(ControlCommand::ChatPlanStep {
                    request_id: req_id.to_owned(),
                    step: "person".into(),
                    write: Some(step_val),
                    delete: false,
                })
                .await?;
        }
        Ok(json!({
            "killed": killed["killed"],
            "agent_id": agent_id,
            "memory_purged": purged,
        }))
    }

    pub async fn restart_agent(&self, agent_id: &str) -> Result<AgentRecord, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        self.restart_agent_locked(agent_id, None).await
    }

    pub(crate) async fn restart_agent_locked(
        &self,
        agent_id: &str,
        checked: Option<(&str, &str, &str, &Value)>,
    ) -> Result<AgentRecord, ControlError> {
        validate_ai_agent_id(agent_id)?;
        let existing = self.get_agent(agent_id).await?;
        let mut target_paused = false;
        if let Some(ref proj_name) = existing.project_name {
            let proj = self.get_project(proj_name).await?;
            if proj.status == "deleted" {
                return Err(ControlError::Conflict("project_deleted".into()));
            }
            if proj.status == "aborted" {
                return Err(ControlError::Conflict("project_aborted".into()));
            }
            target_paused = proj.status == "paused";
            if let Some((want_proj, want_uid, _, _)) = checked {
                if proj_name != want_proj {
                    return Err(ControlError::Conflict("agent_project_changed".into()));
                }
                let board = self
                    .send_control(ControlCommand::Work(crate::store::WorkCommand::User {
                        project: proj_name.clone(),
                        request: json!({"action": "list"}),
                    }))
                    .await?;
                if board["instance"].as_str() != Some(want_uid) {
                    return Err(ControlError::Conflict("stale_project_instance".into()));
                }
            }
        } else if checked.is_some() {
            return Err(ControlError::Conflict("agent_not_hired".into()));
        }
        if let Some((want_proj, want_uid, req_id, before_status)) = checked {
            let done_step = self
                .send_control(ControlCommand::ChatPlanStep {
                    request_id: req_id.to_owned(),
                    step: "person".into(),
                    write: None,
                    delete: false,
                })
                .await?;
            if done_step["step"].is_object() {
                return Ok(existing);
            }
            let started_step = self
                .send_control(ControlCommand::ChatPlanStep {
                    request_id: req_id.to_owned(),
                    step: "person_restart_started".into(),
                    write: None,
                    delete: false,
                })
                .await?;
            if let Some(started) = started_step["step"].as_object() {
                let prev_ms = started
                    .get("before_updated_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let prev_st = started
                    .get("before_status")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if self.orchestrator.hooks().is_host_running(agent_id)
                    || existing.updated_ms > prev_ms
                    || existing.lifecycle_status != prev_st
                {
                    let step_val = json!({
                        "kind": "person",
                        "action": "resident_restart",
                        "agent": existing.id,
                        "identity": existing.identity,
                        "name": existing.display_name,
                        "project": want_proj,
                        "instance": want_uid,
                        "before_status": before_status,
                        "status": existing.lifecycle_status,
                        "host_running": self.orchestrator.hooks().is_host_running(agent_id),
                    });
                    let _ = self
                        .send_control(ControlCommand::ChatPlanStep {
                            request_id: req_id.to_owned(),
                            step: "person".into(),
                            write: Some(step_val),
                            delete: false,
                        })
                        .await?;
                    return Ok(existing);
                }
            } else {
                let _ = self
                    .send_control(ControlCommand::ChatPlanStep {
                        request_id: req_id.to_owned(),
                        step: "person_restart_started".into(),
                        write: Some(json!({
                            "before_updated_ms": existing.updated_ms,
                            "before_status": existing.lifecycle_status,
                        })),
                        delete: false,
                    })
                    .await?;
            }
        }
        let _ = self.revoke_session_nonces(agent_id).await?;
        self.orchestrator
            .hooks()
            .on_agent_restarted(agent_id)
            .await
            .map_err(ControlError::Internal)?;
        let mut updated = self.get_agent(agent_id).await?;
        if existing.project_name.is_some()
            && !self.orchestrator.hooks().is_host_running(agent_id)
            && matches!(
                updated.lifecycle_status.as_str(),
                "stopped" | "degraded" | "failed"
            )
        {
            let offline_status = if target_paused { "paused" } else { "idle" };
            updated = self
                .update_agent_runtime(
                    agent_id,
                    Some(offline_status),
                    Some(None),
                    Some(None),
                    Some(None),
                )
                .await?;
        }
        if let Some((want_proj, want_uid, req_id, before_status)) = checked {
            let step_val = json!({
                "kind": "person",
                "action": "resident_restart",
                "agent": updated.id,
                "identity": updated.identity,
                "name": updated.display_name,
                "project": want_proj,
                "instance": want_uid,
                "before_status": before_status,
                "status": updated.lifecycle_status,
                "host_running": self.orchestrator.hooks().is_host_running(agent_id),
            });
            let _ = self
                .send_control(ControlCommand::ChatPlanStep {
                    request_id: req_id.to_owned(),
                    step: "person".into(),
                    write: Some(step_val),
                    delete: false,
                })
                .await?;
        }
        Ok(updated)
    }

    pub async fn agent_logs(
        &self,
        agent_id: &str,
        tail_lines: usize,
    ) -> Result<Vec<String>, ControlError> {
        validate_ai_agent_id(agent_id)?;
        let _ = self.get_agent(agent_id).await?;
        self.orchestrator
            .hooks()
            .read_agent_logs(agent_id, tail_lines)
            .map_err(ControlError::Invalid)
    }

    pub async fn send_human_message(
        &self,
        project_name: &str,
        request_id: &str,
        payload: Value,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::SendHumanMessage {
            project_name: project_name.to_owned(),
            request_id: request_id.to_owned(),
            payload,
        })
        .await
    }

    pub async fn list_questions(
        &self,
        project_name: &str,
        status: Option<&str>,
    ) -> Result<Vec<HumanQuestionRecord>, ControlError> {
        let val = self
            .send_control(ControlCommand::ListQuestions {
                project_name: project_name.to_owned(),
                status: status.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid questions list: {e}")))
    }

    pub async fn answer_question(
        &self,
        project_name: &str,
        question_id: &str,
        answer_text: &str,
        grant_git_once: Option<(String, Option<String>)>,
        grant_git_branch: Option<(String, String)>,
    ) -> Result<Value, ControlError> {
        self.answer_question_at(
            project_name,
            question_id,
            answer_text,
            grant_git_once,
            grant_git_branch,
            None,
        )
        .await
    }

    pub(crate) async fn answer_question_at(
        &self,
        project_name: &str,
        question_id: &str,
        answer_text: &str,
        grant_git_once: Option<(String, Option<String>)>,
        grant_git_branch: Option<(String, String)>,
        expected_instance: Option<&str>,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::AnswerQuestion {
            project_name: project_name.to_owned(),
            expected_instance: expected_instance.map(str::to_owned),
            question_id: question_id.to_owned(),
            answer_text: answer_text.to_owned(),
            grant_git_once,
            grant_git_branch,
        })
        .await
    }

    pub async fn mint_session_nonce(
        &self,
        agent_id: &str,
        project_name: &str,
        role: &str,
        harness: HarnessKind,
        ttl_ms: i64,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::MintSessionNonce {
            agent_id: agent_id.to_owned(),
            project_name: project_name.to_owned(),
            role: role.to_owned(),
            harness: harness.as_str().to_owned(),
            ttl_ms,
        })
        .await
    }

    pub async fn verify_and_consume_nonce(
        &self,
        nonce: &str,
        agent_id: &str,
        project_name: Option<&str>,
        role: Option<&str>,
    ) -> Result<Value, ControlError> {
        self.verify_and_consume_nonce_full(nonce, Some(agent_id), project_name, role, None)
            .await
    }

    pub async fn verify_and_consume_nonce_full(
        &self,
        nonce: &str,
        agent_id: Option<&str>,
        project_name: Option<&str>,
        role: Option<&str>,
        harness: Option<&str>,
    ) -> Result<Value, ControlError> {
        for sessions in [&self.services, &self.meeting_services] {
            if let Some(result) = sessions.verify(nonce, agent_id, project_name, role, harness) {
                return result;
            }
        }
        self.send_control(ControlCommand::VerifyAndConsumeNonce {
            nonce: nonce.to_owned(),
            agent_id: agent_id.map(str::to_owned),
            project_name: project_name.map(str::to_owned),
            role: role.map(str::to_owned),
            harness: harness.map(str::to_owned),
        })
        .await
    }

    pub async fn record_human_alert(
        &self,
        project_name: &str,
        asked_by: &str,
        prompt: &str,
        metadata: Option<Value>,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::RecordHumanAlert {
            project_name: project_name.to_owned(),
            asked_by: asked_by.to_owned(),
            prompt: prompt.to_owned(),
            metadata,
        })
        .await
    }

    pub async fn revoke_session_nonces(&self, agent_id: &str) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::RevokeSessionNonces {
            agent_id: agent_id.to_owned(),
        })
        .await
    }

    pub async fn revoke_session_nonce(
        &self,
        agent_id: &str,
        nonce: &str,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::RevokeSessionNonce {
            agent_id: agent_id.to_owned(),
            nonce: nonce.to_owned(),
        })
        .await
    }

    pub async fn create_git_grant(
        &self,
        id: &str,
        project_name: &str,
        scope: &str,
        branch: Option<&str>,
        operation: &str,
        question_id: Option<&str>,
    ) -> Result<GitGrantRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::CreateGitGrant {
                id: id.to_owned(),
                project_name: project_name.to_owned(),
                scope: scope.to_owned(),
                branch: branch.map(str::to_owned),
                operation: operation.to_owned(),
                question_id: question_id.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid git grant record: {e}")))
    }

    pub async fn check_git_grant(
        &self,
        project_name: &str,
        operation: &str,
        branch: Option<&str>,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::CheckGitGrant {
            project_name: project_name.to_owned(),
            operation: operation.to_owned(),
            branch: branch.map(str::to_owned),
        })
        .await
    }

    pub async fn consume_git_grant(
        &self,
        project_name: &str,
        operation: &str,
        branch: Option<&str>,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::ConsumeGitGrant {
            project_name: project_name.to_owned(),
            operation: operation.to_owned(),
            branch: branch.map(str::to_owned),
        })
        .await
    }

    pub async fn list_git_grants(
        &self,
        project_name: &str,
    ) -> Result<Vec<GitGrantRecord>, ControlError> {
        let val = self
            .send_control(ControlCommand::ListGitGrants {
                project_name: project_name.to_owned(),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid git grant list: {e}")))
    }

    pub async fn apply_project_branch(
        &self,
        project_name: &str,
        branch: &str,
    ) -> Result<Value, ControlError> {
        let _guard = self.lifecycle_lock.lock().await;
        validate_git_branch_name(branch).map_err(ControlError::Invalid)?;
        let proj = self.get_project(project_name).await?;
        if proj.status == "deleted" {
            return Err(ControlError::Conflict("project_deleted".into()));
        }
        let check = self
            .check_git_grant(project_name, "merge_to_origin", Some(branch))
            .await?;
        if check["allowed"].as_bool() != Some(true) {
            return Err(ControlError::Conflict("git_grant_required".into()));
        }
        // A legacy grant authorizes no specific target. Leave it unused.
        Err(ControlError::Conflict(GIT_APPLY_TARGET_REQUIRED.into()))
    }

    pub async fn mpa_git_status(&self, agent_id: &str) -> Result<MpaGitStatusReport, ControlError> {
        validate_ai_agent_id(agent_id)?;
        let agent = self.get_agent(agent_id).await?;
        let Some(project_name) = agent.project_name.clone() else {
            return Err(ControlError::Conflict("agent_not_in_project".into()));
        };
        let Some(workspace_path) = agent.workspace_path.clone() else {
            return Err(ControlError::Conflict("agent_missing_workspace".into()));
        };
        let assigned_branch = agent
            .branch_name
            .clone()
            .unwrap_or_else(|| ManagedPaths::agent_branch_name(agent_id));
        let proj = self.get_project(&project_name).await?;
        let grants = self.list_git_grants(&project_name).await?;
        let ws = PathBuf::from(&workspace_path);
        let hub = PathBuf::from(&proj.hub_git_path);
        let branch_for_task = assigned_branch.clone();
        let status = tokio::task::spawn_blocking(move || {
            git_workspace_status(&ws, Some(&hub), Some(&branch_for_task))
        })
        .await
        .map_err(|e| ControlError::Internal(format!("git status task failed: {e}")))?
        .map_err(ControlError::Internal)?;

        Ok(MpaGitStatusReport {
            agent_id: agent_id.to_owned(),
            project_name,
            assigned_branch,
            workspace_path,
            hub_git_path: proj.hub_git_path,
            status,
            grants,
        })
    }

    pub async fn mpa_git_sync(
        &self,
        agent_id: &str,
        action: GitSyncAction,
        target_branch: Option<&str>,
    ) -> Result<GitSyncResult, ControlError> {
        self.mpa_git_sync_with_files(agent_id, action, target_branch, None, None)
            .await
    }

    pub async fn mpa_git_sync_with_files(
        &self,
        agent_id: &str,
        action: GitSyncAction,
        target_branch: Option<&str>,
        attempt: Option<&str>,
        files: Option<&Value>,
    ) -> Result<GitSyncResult, ControlError> {
        if (files.is_some() && attempt.is_none())
            || (attempt.is_some() && action != GitSyncAction::Push)
        {
            return Err(ControlError::Invalid("invalid_order_attempt".into()));
        }
        validate_ai_agent_id(agent_id)?;
        if let Some(tb) = target_branch {
            validate_git_branch_name(tb).map_err(ControlError::Invalid)?;
        }
        let agent = self.get_agent(agent_id).await?;
        let Some(project_name) = agent.project_name.clone() else {
            return Err(ControlError::Conflict("agent_not_in_project".into()));
        };
        let Some(workspace_path) = agent.workspace_path.clone() else {
            return Err(ControlError::Conflict("agent_missing_workspace".into()));
        };
        let assigned_branch = agent
            .branch_name
            .clone()
            .unwrap_or_else(|| ManagedPaths::agent_branch_name(agent_id));
        let proj = self.get_project(&project_name).await?;
        let ws = PathBuf::from(&workspace_path);
        let hub = PathBuf::from(&proj.hub_git_path);
        let target_owned = target_branch.map(str::to_owned);
        let _publishing = self.submission_lock.lock().await;
        let scope = self
            .work(crate::store::WorkCommand::ResidentScope {
                agent: agent_id.into(),
                project: project_name.clone(),
            })
            .await?;
        // Long-lived residents must bind any new commit to this live
        // assignment. Never fall through to unrestricted repository sync.
        if let Some(run) = attempt {
            if scope["run"] != run || !scope["order"]["dispatch_scope"].is_object() {
                return Err(ControlError::Conflict("stale_order_attempt".into()));
            }
        }
        let res = if !scope.is_null() && action != GitSyncAction::Fetch {
            if action != GitSyncAction::Push || target_branch.is_some_and(|b| b != assigned_branch)
            {
                return Err(ControlError::Conflict("order_branch_only".into()));
            }
            self.push_resident_work(scope, &project_name, &ws, &hub, &assigned_branch, files)
                .await
                .map_err(ControlError::Conflict)?
        } else {
            tokio::task::spawn_blocking(move || {
                sync_agent_with_hub(&ws, &hub, &assigned_branch, action, target_owned.as_deref())
            })
            .await
            .map_err(|e| ControlError::Internal(format!("git sync task failed: {e}")))?
            .map_err(ControlError::Conflict)?
        };

        self.event_bus.publish(
            &project_name,
            "git_synced",
            Some(agent_id.to_owned()),
            serde_json::to_value(&res).unwrap_or(Value::Null),
        );
        Ok(res)
    }

    pub async fn mpa_git_request_merge(
        &self,
        agent_id: &str,
        branch: Option<&str>,
        summary: &str,
        blocking: bool,
        request_id: Option<&str>,
    ) -> Result<Value, ControlError> {
        validate_ai_agent_id(agent_id)?;
        if let Some(b) = branch {
            validate_git_branch_name(b).map_err(ControlError::Invalid)?;
        }
        if summary.trim().is_empty() || summary.len() > 16 * 1024 {
            return Err(ControlError::Invalid("invalid_summary".into()));
        }
        let agent = self.get_agent(agent_id).await?;
        if agent.project_name.is_none() {
            return Err(ControlError::Conflict("agent_not_in_project".into()));
        }
        self.send_control(ControlCommand::RequestGitMerge {
            agent_id: agent_id.to_owned(),
            branch: branch.map(str::to_owned),
            summary: summary.to_owned(),
            blocking,
            request_id: request_id.map(str::to_owned),
            question_id: None,
        })
        .await
    }

    pub async fn resolve_agent_workspace(&self, agent_id: &str) -> Result<PathBuf, ControlError> {
        validate_ai_agent_id(agent_id)?;
        let val = self
            .send_control(ControlCommand::ResolveAgentWorkspace {
                id: agent_id.to_owned(),
            })
            .await?;
        if val["mode"].as_str() == Some("managed") {
            let Some(ws) = val["workspace_path"].as_str().filter(|s| !s.is_empty()) else {
                return Err(ControlError::Conflict("agent_not_in_project".into()));
            };
            return Ok(PathBuf::from(ws));
        }
        if let Some(root) = std::env::var_os("MPA_LEGACY_REPO_ROOT").filter(|p| !p.is_empty()) {
            return Ok(PathBuf::from(root));
        }
        std::env::current_dir()
            .map_err(|e| ControlError::Internal(format!("failed to determine repo root: {e}")))
    }

    pub async fn repo_git_status(
        &self,
        agent_id: &str,
        path: Option<&str>,
    ) -> Result<Value, ControlError> {
        let ws = self.resolve_agent_workspace(agent_id).await?;
        let path_owned = path.map(str::to_owned);
        tokio::task::spawn_blocking(move || repo_git_status(&ws, path_owned.as_deref()))
            .await
            .map_err(|e| ControlError::Internal(format!("repo_git_status task failed: {e}")))?
            .map_err(ControlError::Invalid)
    }

    pub async fn repo_git_log(
        &self,
        agent_id: &str,
        limit: Option<usize>,
        branch: Option<&str>,
        path: Option<&str>,
    ) -> Result<Value, ControlError> {
        let ws = self.resolve_agent_workspace(agent_id).await?;
        let branch_owned = branch.map(str::to_owned);
        let path_owned = path.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            repo_git_log(&ws, limit, branch_owned.as_deref(), path_owned.as_deref())
        })
        .await
        .map_err(|e| ControlError::Internal(format!("repo_git_log task failed: {e}")))?
        .map_err(ControlError::Invalid)
    }

    pub async fn repo_tree(
        &self,
        agent_id: &str,
        path: Option<&str>,
        max_depth: Option<usize>,
        max_entries: Option<usize>,
    ) -> Result<Value, ControlError> {
        let ws = self.resolve_agent_workspace(agent_id).await?;
        let path_owned = path.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            repo_tree(&ws, path_owned.as_deref(), max_depth, max_entries)
        })
        .await
        .map_err(|e| ControlError::Internal(format!("repo_tree task failed: {e}")))?
        .map_err(ControlError::Invalid)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_subagent(
        &self,
        id: &str,
        captain_id: &str,
        project_name: &str,
        role: &str,
        model: Option<&str>,
        prompt: &str,
        status: &str,
        host_session_id: Option<&str>,
    ) -> Result<SubagentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpsertSubagent {
                id: id.to_owned(),
                captain_id: captain_id.to_owned(),
                project_name: project_name.to_owned(),
                role: role.to_owned(),
                model: model.map(str::to_owned),
                prompt: prompt.to_owned(),
                status: status.to_owned(),
                host_session_id: host_session_id.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid subagent record: {e}")))
    }

    pub async fn update_subagent_status(
        &self,
        id: &str,
        status: &str,
        host_session_id: Option<&str>,
        output_summary: Option<&str>,
        error_text: Option<&str>,
    ) -> Result<SubagentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpdateSubagentStatus {
                id: id.to_owned(),
                status: status.to_owned(),
                host_session_id: host_session_id.map(str::to_owned),
                output_summary: output_summary.map(str::to_owned),
                error_text: error_text.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid subagent record: {e}")))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_subagent_runtime(
        &self,
        id: &str,
        status: Option<&str>,
        host_session_id: Option<Option<String>>,
        external_session_id: Option<Option<String>>,
        output_summary: Option<Option<String>>,
        error_text: Option<Option<String>>,
        last_heartbeat_ms: Option<i64>,
        recovery_attempts: Option<i64>,
        recovery_snapshot_json: Option<Option<String>>,
    ) -> Result<SubagentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpdateSubagentRuntime {
                id: id.to_owned(),
                status: status.map(str::to_owned),
                host_session_id,
                external_session_id,
                output_summary,
                error_text,
                last_heartbeat_ms,
                recovery_attempts,
                recovery_snapshot_json,
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid subagent record: {e}")))
    }

    pub async fn subagent_spawn(
        &self,
        captain_id: &str,
        role: &str,
        prompt: &str,
        model: Option<&str>,
    ) -> Result<Value, ControlError> {
        let mut val = self
            .send_control(ControlCommand::SubagentSpawn {
                captain_id: captain_id.to_owned(),
                role: role.to_owned(),
                prompt: prompt.to_owned(),
                model: model.map(str::to_owned),
            })
            .await?;
        let rec: SubagentRecord = serde_json::from_value(val["subagent"].clone())
            .map_err(|e| ControlError::Internal(format!("invalid subagent record: {e}")))?;
        let dispatched = self
            .orchestrator
            .hooks()
            .dispatch_subagent(rec)
            .await
            .map_err(|err| {
                if err == "subagent_host_degraded" {
                    ControlError::Conflict(err)
                } else {
                    ControlError::Internal(err)
                }
            })?;
        val["status"] = json!(dispatched.status);
        val["host_session_id"] = json!(dispatched.host_session_id);
        val["subagent"] = serde_json::to_value(&dispatched)
            .map_err(|e| ControlError::Internal(format!("serialize subagent failed: {e}")))?;
        Ok(val)
    }

    pub async fn subagent_status(
        &self,
        captain_id: &str,
        subagent_id: Option<&str>,
        status: Option<&str>,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::SubagentStatus {
            captain_id: captain_id.to_owned(),
            subagent_id: subagent_id.map(str::to_owned),
            status: status.map(str::to_owned),
        })
        .await
    }

    pub async fn subagent_output(
        &self,
        captain_id: &str,
        subagent_id: &str,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::SubagentOutput {
            captain_id: captain_id.to_owned(),
            subagent_id: subagent_id.to_owned(),
        })
        .await
    }

    pub async fn subagent_cancel(
        &self,
        captain_id: &str,
        subagent_id: &str,
    ) -> Result<Value, ControlError> {
        let val = self
            .send_control(ControlCommand::SubagentCancel {
                captain_id: captain_id.to_owned(),
                subagent_id: subagent_id.to_owned(),
            })
            .await?;
        self.orchestrator
            .hooks()
            .cancel_subagent(captain_id, subagent_id)
            .await
            .map_err(ControlError::Internal)?;
        Ok(val)
    }

    pub async fn cancel_agent_subagents(
        &self,
        captain_id: &str,
        reason: Option<&str>,
    ) -> Result<Vec<SubagentRecord>, ControlError> {
        let val = self
            .send_control(ControlCommand::CancelAgentSubagents {
                captain_id: captain_id.to_owned(),
                reason: reason.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid subagent list: {e}")))
    }

    pub async fn get_subagent(&self, id: &str) -> Result<SubagentRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::GetSubagent { id: id.to_owned() })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid subagent record: {e}")))
    }

    pub(crate) async fn claim_queued_subagent(
        &self,
        captain_id: &str,
    ) -> Result<Option<SubagentRecord>, ControlError> {
        let value = self
            .send_control(ControlCommand::ClaimQueuedSubagent {
                captain_id: captain_id.to_owned(),
            })
            .await?;
        serde_json::from_value(value)
            .map_err(|e| ControlError::Internal(format!("invalid queued subagent: {e}")))
    }

    pub async fn list_subagents(
        &self,
        captain_id: Option<&str>,
        project_name: Option<&str>,
        status: Option<&str>,
    ) -> Result<Vec<SubagentRecord>, ControlError> {
        let val = self
            .send_control(ControlCommand::ListSubagents {
                captain_id: captain_id.map(str::to_owned),
                project_name: project_name.map(str::to_owned),
                status: status.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid subagent list: {e}")))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_exec_job(
        &self,
        id: &str,
        owner_agent_id: &str,
        subagent_id: Option<&str>,
        project_name: Option<&str>,
        pgid: Option<i64>,
        pid: Option<i64>,
        command: &str,
        cwd: &str,
        timeout_sec: i64,
        log_path: Option<&str>,
    ) -> Result<ExecJobRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpsertExecJob {
                id: id.to_owned(),
                owner_agent_id: owner_agent_id.to_owned(),
                subagent_id: subagent_id.map(str::to_owned),
                project_name: project_name.map(str::to_owned),
                pgid,
                pid,
                command: command.to_owned(),
                cwd: cwd.to_owned(),
                timeout_sec,
                log_path: log_path.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid exec_job record: {e}")))
    }

    pub async fn update_exec_job(
        &self,
        id: &str,
        status: &str,
        exit_code: Option<i64>,
        last_output_ms: Option<i64>,
    ) -> Result<ExecJobRecord, ControlError> {
        let val = self
            .send_control(ControlCommand::UpdateExecJob {
                id: id.to_owned(),
                status: status.to_owned(),
                exit_code,
                last_output_ms,
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid exec_job record: {e}")))
    }

    pub async fn list_exec_jobs(
        &self,
        owner_agent_id: Option<&str>,
        project_name: Option<&str>,
        status: Option<&str>,
    ) -> Result<Vec<ExecJobRecord>, ControlError> {
        let val = self
            .send_control(ControlCommand::ListExecJobs {
                owner_agent_id: owner_agent_id.map(str::to_owned),
                project_name: project_name.map(str::to_owned),
                status: status.map(str::to_owned),
            })
            .await?;
        serde_json::from_value(val)
            .map_err(|e| ControlError::Internal(format!("invalid exec_job list: {e}")))
    }

    pub async fn touch_heartbeat(
        &self,
        agent_id: &str,
        timestamp_ms: Option<i64>,
    ) -> Result<Value, ControlError> {
        self.send_control(ControlCommand::TouchHeartbeat {
            id: agent_id.to_owned(),
            timestamp_ms,
        })
        .await
    }

    pub async fn reconcile_stale_exec_jobs(&self) -> Result<u64, ControlError> {
        let val = self
            .send_control(ControlCommand::ReconcileStaleExecJobs)
            .await?;
        Ok(val["reconciled"].as_u64().unwrap_or(0))
    }
}
