mod progress;
mod transport;
use progress::{Progress, State};

use crate::control_plane::ControlPlaneHandle;
use crate::orchestrator::exec::ExecManager;
use crate::orchestrator::host::{
    deliver_claimed_or_queued_captain_prompts, now_ms, spawn_captain_event_listener_parts,
    AgentLogStore, HostConfig, HostError, HostEvent, HostExecutionMode, HostHandle, HostRegistry,
    HostRole, LiveOrchestratorHooks, SessionSpec,
};
use crate::orchestrator::subagent::{subagent_system_prompt, SubagentManager};
use crate::orchestrator::SubagentRole;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock as StdRwLock};
use std::time::Duration;
use tokio::sync::watch;

const RECENT_TOOLS_CAP: usize = 16;

#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    pub tick_interval: Duration,
    pub stale_timeout: Duration,
    pub base_backoff: Duration,
    pub max_retries: u32,
    pub healthy_reset_window: Duration,
    pub db_heartbeat_throttle: Duration,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            tick_interval: Duration::from_secs(2),
            stale_timeout: Duration::from_secs(60),
            base_backoff: Duration::from_secs(1),
            max_retries: 3,
            healthy_reset_window: Duration::from_secs(60),
            db_heartbeat_throttle: Duration::from_secs(1),
        }
    }
}

fn read_positive_u64_env(keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(ms) = std::env::var(key)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
        {
            return Some(ms);
        }
    }
    None
}

impl WatchdogConfig {
    pub(crate) fn recovery_delay(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(10);
        self.base_backoff.saturating_mul(1u32 << shift)
    }

    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Some(ms) = read_positive_u64_env(&["MPA_WATCHDOG_TICK_MS", "MPA_WATCHDOG_POLL_MS"]) {
            cfg.tick_interval = Duration::from_millis(ms);
        }
        if let Some(ms) = read_positive_u64_env(&[
            "MPA_WATCHDOG_STALE_TIMEOUT_MS",
            "MPA_WATCHDOG_TIMEOUT_MS",
            "MPA_WATCHDOG_STALL_MS",
        ]) {
            cfg.stale_timeout = Duration::from_millis(ms);
        }
        if let Some(ms) = read_positive_u64_env(&[
            "MPA_WATCHDOG_BASE_BACKOFF_MS",
            "MPA_WATCHDOG_BACKOFF_BASE_MS",
        ]) {
            cfg.base_backoff = Duration::from_millis(ms);
        }
        if let Some(retries) = std::env::var("MPA_WATCHDOG_MAX_RETRIES")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
        {
            cfg.max_retries = retries;
        }
        if let Some(ms) = std::env::var("MPA_WATCHDOG_HEALTHY_RESET_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
        {
            cfg.healthy_reset_window = Duration::from_millis(ms);
        }
        cfg
    }

    pub fn with_tick_interval(mut self, d: Duration) -> Self {
        self.tick_interval = d;
        self
    }

    pub fn with_stale_timeout(mut self, d: Duration) -> Self {
        self.stale_timeout = d;
        self
    }

    pub fn with_base_backoff(mut self, d: Duration) -> Self {
        self.base_backoff = d;
        self
    }

    pub fn with_max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }

    pub fn with_healthy_reset_window(mut self, d: Duration) -> Self {
        self.healthy_reset_window = d;
        self
    }

    pub fn with_db_heartbeat_throttle(mut self, d: Duration) -> Self {
        self.db_heartbeat_throttle = d;
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoverySnapshot {
    pub session_id: String,
    pub external_session_id: Option<String>,
    pub role: HostRole,
    pub subagent_role: Option<SubagentRole>,
    pub task_description: String,
    pub active_exec_job_ids: Vec<String>,
    pub recent_tools: Vec<String>,
    pub attempt: u32,
    pub reason: String,
    pub captured_ms: i64,
}

#[derive(Clone)]
struct MonitoredCaptain {
    agent_id: String,
    project_name: String,
    session_id: String,
    external_session_id: Option<String>,
    task_description: String,
    is_leader: bool,
    host_handle: Option<Arc<HostHandle>>,
    last_heartbeat_ms: i64,
    last_db_heartbeat_ms: i64,
    recent_tools: VecDeque<String>,
    turn_active: bool,
    recovery_attempts: u32,
    progress: Progress,
    recovering: bool,
}

#[derive(Clone)]
struct MonitoredSubagent {
    subagent_id: String,
    captain_id: String,
    project_name: String,
    role: SubagentRole,
    model: Option<String>,
    external_session_id: Option<String>,
    task_description: String,
    host_handle: Option<Arc<HostHandle>>,
    last_heartbeat_ms: i64,
    last_db_heartbeat_ms: i64,
    recent_tools: VecDeque<String>,
    recovery_attempts: u32,
    progress: Progress,
    recovering: bool,
}

pub struct Watchdog {
    config: WatchdogConfig,
    registry: Arc<HostRegistry>,
    logs: Arc<AgentLogStore>,
    cp: StdRwLock<Option<ControlPlaneHandle>>,
    exec: StdRwLock<Option<Arc<ExecManager>>>,
    subagents: OnceLock<std::sync::Weak<SubagentManager>>,
    self_arc: OnceLock<std::sync::Weak<Watchdog>>,
    shutdown_tx: OnceLock<watch::Sender<bool>>,
    fallback_shutdown_rx: StdRwLock<Option<watch::Receiver<bool>>>,
    listener_tasks: StdMutex<Vec<tokio::task::JoinHandle<()>>>,
    captains: StdRwLock<HashMap<String, MonitoredCaptain>>,
    subagent_sessions: StdRwLock<HashMap<String, MonitoredSubagent>>,
    paused_projects: StdRwLock<HashSet<String>>,
    aborted_projects: StdRwLock<HashSet<String>>,
    host_recovering: StdRwLock<HashMap<(String, HostRole), u64>>,
    host_recovery_gen: AtomicU64,
    host_recovery_history: StdRwLock<HashMap<(String, HostRole), (u32, i64)>>,
}

impl Watchdog {
    pub fn new(
        config: WatchdogConfig,
        registry: Arc<HostRegistry>,
        logs: Arc<AgentLogStore>,
    ) -> Self {
        Self {
            config,
            registry,
            logs,
            cp: StdRwLock::new(None),
            exec: StdRwLock::new(None),
            subagents: OnceLock::new(),
            self_arc: OnceLock::new(),
            shutdown_tx: OnceLock::new(),
            fallback_shutdown_rx: StdRwLock::new(None),
            listener_tasks: StdMutex::new(Vec::new()),
            captains: StdRwLock::new(HashMap::new()),
            subagent_sessions: StdRwLock::new(HashMap::new()),
            paused_projects: StdRwLock::new(HashSet::new()),
            aborted_projects: StdRwLock::new(HashSet::new()),
            host_recovering: StdRwLock::new(HashMap::new()),
            host_recovery_gen: AtomicU64::new(1),
            host_recovery_history: StdRwLock::new(HashMap::new()),
        }
    }

    pub fn attach_self(&self, self_arc: Arc<Watchdog>) {
        let _ = self.self_arc.set(Arc::downgrade(&self_arc));
    }

    pub fn attach_shutdown_tx(&self, tx: watch::Sender<bool>) {
        let _ = self.shutdown_tx.set(tx);
    }

    fn subscribe_shutdown(&self) -> Option<watch::Receiver<bool>> {
        if let Some(tx) = self.shutdown_tx.get() {
            return Some(tx.subscribe());
        }
        self.fallback_shutdown_rx
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    fn track_listener_task(&self, jh: tokio::task::JoinHandle<()>) {
        if let Ok(mut guard) = self.listener_tasks.lock() {
            guard.retain(|h| !h.is_finished());
            guard.push(jh);
        }
    }

    pub async fn drain_listener_tasks(&self) {
        let tasks: Vec<tokio::task::JoinHandle<()>> = {
            let mut guard = self
                .listener_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for t in tasks {
            let _ = t.await;
        }
    }

    async fn sleep_with_shutdown(&self, dur: Duration) -> bool {
        let Some(mut srx) = self.subscribe_shutdown() else {
            tokio::time::sleep(dur).await;
            return false;
        };
        if *srx.borrow() {
            return true;
        }
        tokio::select! {
            _ = tokio::time::sleep(dur) => false,
            _ = srx.changed() => *srx.borrow(),
        }
    }

    pub fn attach_control_plane(&self, cp: ControlPlaneHandle) {
        if let Ok(mut guard) = self.cp.write() {
            *guard = Some(cp);
        }
    }

    pub fn attach_exec_manager(&self, exec: Arc<ExecManager>) {
        if let Ok(mut guard) = self.exec.write() {
            *guard = Some(exec);
        }
    }

    pub fn attach_subagent_manager(&self, subagents: Arc<SubagentManager>) {
        let _ = self.subagents.set(Arc::downgrade(&subagents));
    }

    pub fn clear_runtime_refs(&self) {
        if let Ok(mut guard) = self.cp.write() {
            *guard = None;
        }
        if let Ok(mut guard) = self.exec.write() {
            *guard = None;
        }
    }

    fn cp(&self) -> Option<ControlPlaneHandle> {
        self.cp.read().ok().and_then(|g| g.clone())
    }

    fn exec(&self) -> Option<Arc<ExecManager>> {
        self.exec.read().ok().and_then(|g| g.clone())
    }

    fn subagents(&self) -> Option<Arc<SubagentManager>> {
        self.subagents.get().and_then(|w| w.upgrade())
    }

    fn self_arc(&self) -> Option<Arc<Watchdog>> {
        self.self_arc.get().and_then(|w| w.upgrade())
    }

    pub fn register_captain(
        &self,
        agent_id: &str,
        project_name: &str,
        session_id: &str,
        external_session_id: Option<String>,
        task_description: &str,
        is_leader: bool,
    ) {
        let now = now_ms();
        let host_handle = self.registry.captain_host(agent_id);
        if let Ok(mut guard) = self.aborted_projects.write() {
            guard.remove(project_name);
        }
        if let Ok(mut guard) = self.captains.write() {
            // Transport replacement does not turn a repeated lookup into
            // new evidence. A distinct user turn gets its own history.
            let progress = guard
                .get(agent_id)
                .filter(|cap| cap.project_name == project_name && cap.session_id == session_id)
                .map_or_else(|| Progress::new(now), |cap| cap.progress.reconnected(now));
            guard.insert(
                agent_id.to_owned(),
                MonitoredCaptain {
                    agent_id: agent_id.to_owned(),
                    project_name: project_name.to_owned(),
                    session_id: session_id.to_owned(),
                    external_session_id,
                    task_description: task_description.to_owned(),
                    is_leader,
                    host_handle,
                    last_heartbeat_ms: now,
                    last_db_heartbeat_ms: now,
                    recent_tools: VecDeque::new(),
                    turn_active: true,
                    recovery_attempts: 0,
                    progress,
                    recovering: false,
                },
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_subagent(
        &self,
        subagent_id: &str,
        captain_id: &str,
        project_name: &str,
        role: SubagentRole,
        model: Option<String>,
        external_session_id: Option<String>,
        task_description: &str,
    ) {
        let now = now_ms();
        let host_handle = self.registry.subagent_host(captain_id);
        if let Ok(mut guard) = self.subagent_sessions.write() {
            let progress = guard
                .get(subagent_id)
                .filter(|sub| sub.project_name == project_name && sub.captain_id == captain_id)
                .map_or_else(|| Progress::new(now), |sub| sub.progress.reconnected(now));
            guard.insert(
                subagent_id.to_owned(),
                MonitoredSubagent {
                    subagent_id: subagent_id.to_owned(),
                    captain_id: captain_id.to_owned(),
                    project_name: project_name.to_owned(),
                    role,
                    model,
                    external_session_id,
                    task_description: task_description.to_owned(),
                    host_handle,
                    last_heartbeat_ms: now,
                    last_db_heartbeat_ms: now,
                    recent_tools: VecDeque::new(),
                    recovery_attempts: 0,
                    progress,
                    recovering: false,
                },
            );
        }
    }

    pub fn deregister_subagent(&self, subagent_id: &str) {
        if let Ok(mut guard) = self.subagent_sessions.write() {
            guard.remove(subagent_id);
        }
    }

    pub(super) fn take_reviewed_slot(
        &self,
        agent_id: &str,
        project: &str,
        review: super::ReviewedHostStop,
    ) -> Option<super::AgentHostSlot> {
        // Block new session recovery claims through detach. An in-flight
        // resume may have started its session before publishing the new ID.
        let mut captains = self.captains.write().ok()?;
        let recovering = self.host_recovering.read().ok()?;
        if captains.get(agent_id)?.recovering
            || recovering.contains_key(&(agent_id.to_owned(), HostRole::Captain))
            || recovering.contains_key(&(agent_id.to_owned(), HostRole::Subagent))
        {
            return None;
        }
        let slot = self
            .registry
            .take_reviewed_slot(agent_id, project, review)?;
        captains.remove(agent_id);
        Some(slot)
    }

    pub fn deregister_agent(&self, agent_id: &str) {
        if let Ok(mut guard) = self.captains.write() {
            guard.remove(agent_id);
        }
        if let Ok(mut guard) = self.subagent_sessions.write() {
            guard.retain(|_, v| v.captain_id != agent_id);
        }
        if let Ok(mut guard) = self.host_recovering.write() {
            guard.remove(&(agent_id.to_owned(), HostRole::Captain));
            guard.remove(&(agent_id.to_owned(), HostRole::Subagent));
        }
        if let Ok(mut guard) = self.host_recovery_history.write() {
            guard.remove(&(agent_id.to_owned(), HostRole::Captain));
            guard.remove(&(agent_id.to_owned(), HostRole::Subagent));
        }
    }

    pub fn set_captain_turn_active(
        &self,
        agent_id: &str,
        active: bool,
        task_description: Option<String>,
    ) {
        let now = now_ms();
        if let Ok(mut guard) = self.captains.write() {
            if let Some(cap) = guard.get_mut(agent_id) {
                if active && (!cap.turn_active || task_description.is_some()) {
                    cap.progress = Progress::new(now);
                    cap.recovery_attempts = 0;
                }
                cap.turn_active = active;
                cap.last_heartbeat_ms = now;
                if let Some(task) = task_description {
                    cap.task_description = task;
                }
            }
        }
    }

    pub fn update_captain_session(
        &self,
        agent_id: &str,
        session_id: &str,
        external_session_id: Option<String>,
        turn_active: bool,
    ) {
        let now = now_ms();
        if let Ok(mut guard) = self.captains.write() {
            if let Some(cap) = guard.get_mut(agent_id) {
                if cap.session_id != session_id || (!cap.turn_active && turn_active) {
                    cap.progress.resume(now);
                }
                cap.session_id = session_id.to_owned();
                if external_session_id.is_some() {
                    cap.external_session_id = external_session_id;
                }
                cap.host_handle = self.registry.captain_host(agent_id);
                cap.turn_active = turn_active;
                cap.last_heartbeat_ms = now;
            }
        }
    }

    pub fn on_project_paused(&self, project_name: &str) {
        if let Ok(mut guard) = self.paused_projects.write() {
            guard.insert(project_name.to_owned());
        }
    }

    pub fn on_project_resumed(&self, project_name: &str) {
        if let Ok(mut guard) = self.paused_projects.write() {
            guard.remove(project_name);
        }
        let now = now_ms();
        let mut agent_ids = Vec::new();
        if let Ok(mut guard) = self.captains.write() {
            for cap in guard.values_mut() {
                if cap.project_name == project_name {
                    cap.last_heartbeat_ms = now;
                    cap.last_db_heartbeat_ms = now;
                    cap.progress.advance(now);
                    agent_ids.push(cap.agent_id.clone());
                }
            }
        }
        if let Ok(mut guard) = self.subagent_sessions.write() {
            for sub in guard.values_mut() {
                if sub.project_name == project_name {
                    sub.last_heartbeat_ms = now;
                    sub.last_db_heartbeat_ms = now;
                    sub.progress.advance(now);
                }
            }
        }
        let cp_opt = self.cp();
        let wd_opt = self.self_arc();
        if cp_opt.is_some() || wd_opt.is_some() {
            let registry = self.registry.clone();
            let proj_owned = project_name.to_owned();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    for aid in agent_ids {
                        if let Some(ref cp) = cp_opt {
                            let _ = cp.touch_heartbeat(&aid, Some(now)).await;
                            let db_lock = registry.runtime_db_lock(&aid);
                            let _db_guard = db_lock.lock().await;
                            if registry.is_captain_running(&aid) {
                                let is_active = registry
                                    .slot_state(&aid)
                                    .is_some_and(|s| s.captain_turn_active);
                                let next_st = if is_active { "running" } else { "idle" };
                                let _ = cp
                                    .update_agent_host_runtime_if_active(
                                        &aid,
                                        Some(next_st),
                                        None,
                                        None,
                                        None,
                                        None,
                                        None,
                                        None,
                                        Some(now),
                                    )
                                    .await;
                            }
                        }
                        if let Some(ref wd) = wd_opt {
                            if !wd.is_project_paused_or_aborted(&proj_owned) {
                                if registry
                                    .captain_host(&aid)
                                    .is_some_and(|h| !h.host.is_alive())
                                {
                                    wd.notify_host_exited(
                                        &aid,
                                        HostRole::Captain,
                                        None,
                                        Some(
                                            "captain host !is_alive() detected on project resume"
                                                .into(),
                                        ),
                                    )
                                    .await;
                                }
                                if registry
                                    .subagent_host(&aid)
                                    .is_some_and(|h| !h.host.is_alive())
                                {
                                    wd.notify_host_exited(
                                        &aid,
                                        HostRole::Subagent,
                                        None,
                                        Some(
                                            "subagent host !is_alive() detected on project resume"
                                                .into(),
                                        ),
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                });
            }
        }
    }

    pub fn on_project_aborted(&self, project_name: &str) {
        if let Ok(mut guard) = self.aborted_projects.write() {
            guard.insert(project_name.to_owned());
        }
        if let Ok(mut guard) = self.paused_projects.write() {
            guard.remove(project_name);
        }
        if let Ok(mut guard) = self.captains.write() {
            guard.retain(|_, c| c.project_name != project_name);
        }
        if let Ok(mut guard) = self.subagent_sessions.write() {
            guard.retain(|_, s| s.project_name != project_name);
        }
    }

    pub fn on_leader_changed(&self, project_name: &str, new_leader_id: &str) {
        if let Ok(mut guard) = self.captains.write() {
            for cap in guard.values_mut() {
                if cap.project_name == project_name {
                    cap.is_leader = cap.agent_id == new_leader_id;
                }
            }
        }
    }

    fn is_project_paused(&self, project_name: &str) -> bool {
        self.paused_projects
            .read()
            .map(|g| g.contains(project_name))
            .unwrap_or(false)
    }

    fn is_project_aborted(&self, project_name: &str) -> bool {
        self.aborted_projects
            .read()
            .map(|g| g.contains(project_name))
            .unwrap_or(false)
    }

    fn is_project_paused_or_aborted(&self, project_name: &str) -> bool {
        self.is_project_paused(project_name) || self.is_project_aborted(project_name)
    }

    fn verified_progress(&self, agent_id: &str, role: HostRole) {
        if let Ok(mut history) = self.host_recovery_history.write() {
            history.remove(&(agent_id.to_owned(), role));
        }
    }

    pub async fn record_host_event(&self, agent_id: &str, role: HostRole, ev: &HostEvent) {
        let now = now_ms();
        let throttle_ms = self.config.db_heartbeat_throttle.as_millis() as i64;
        // Host timestamps are untrusted. A future timestamp cannot grant
        // a permanent lease or make an old attempt look current.
        let event_ts = now;
        let (session_id, tool_name) = match ev {
            HostEvent::Heartbeat { session_id, .. }
            | HostEvent::Delta { session_id, .. }
            | HostEvent::ToolUpdate { session_id, .. }
            | HostEvent::Interaction { session_id, .. }
            | HostEvent::Completed { session_id, .. } => (session_id.as_str(), None),
            HostEvent::ToolCall {
                session_id,
                tool_name,
                ..
            } => (session_id.as_str(), Some(tool_name.as_str())),
            HostEvent::Failed { .. } | HostEvent::HostExited { .. } => return,
        };
        let mut advanced = false;
        let mut flush_captain = false;
        let mut flush_subagent = false;

        match role {
            HostRole::Captain => {
                if let Ok(mut guard) = self.captains.write() {
                    if let Some(cap) = guard.get_mut(agent_id) {
                        if cap.session_id != session_id || cap.recovering {
                            return;
                        }
                        cap.last_heartbeat_ms = cap.last_heartbeat_ms.max(event_ts);
                        if let Some(tool) = tool_name {
                            if cap.recent_tools.len() >= RECENT_TOOLS_CAP {
                                cap.recent_tools.pop_front();
                            }
                            cap.recent_tools.push_back(tool.to_owned());
                        }
                        advanced = cap.progress.event(now, ev);
                        if advanced {
                            cap.recovery_attempts = 0;
                        }
                        if now.saturating_sub(cap.last_db_heartbeat_ms) >= throttle_ms {
                            cap.last_db_heartbeat_ms = now;
                            flush_captain = true;
                        }
                    }
                }
            }
            HostRole::Subagent => {
                if let Ok(mut guard) = self.subagent_sessions.write() {
                    let Some(sub) = guard.get_mut(session_id) else {
                        return;
                    };
                    if sub.captain_id != agent_id || sub.recovering {
                        return;
                    }
                    {
                        sub.last_heartbeat_ms = sub.last_heartbeat_ms.max(event_ts);
                        if let Some(tool) = tool_name {
                            if sub.recent_tools.len() >= RECENT_TOOLS_CAP {
                                sub.recent_tools.pop_front();
                            }
                            sub.recent_tools.push_back(tool.to_owned());
                        }
                        advanced = sub.progress.event(now, ev);
                        if advanced {
                            sub.recovery_attempts = 0;
                        }
                        if now.saturating_sub(sub.last_db_heartbeat_ms) >= throttle_ms {
                            sub.last_db_heartbeat_ms = now;
                            flush_subagent = true;
                        }
                    }
                }
                if let Ok(mut guard) = self.captains.write() {
                    if let Some(cap) = guard.get_mut(agent_id) {
                        if advanced && !cap.recovering {
                            cap.progress.advance(now);
                            cap.recovery_attempts = 0;
                        }
                        cap.last_heartbeat_ms = cap.last_heartbeat_ms.max(event_ts);
                        if now.saturating_sub(cap.last_db_heartbeat_ms) >= throttle_ms {
                            cap.last_db_heartbeat_ms = now;
                            flush_captain = true;
                        }
                    }
                }
            }
        }

        if advanced {
            self.verified_progress(agent_id, role);
        }
        if let Some(cp) = self.cp() {
            if flush_captain {
                let _ = cp.touch_heartbeat(agent_id, Some(event_ts)).await;
            }
            if flush_subagent {
                let _ = cp
                    .update_subagent_runtime(
                        session_id,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(event_ts),
                        None,
                        None,
                    )
                    .await;
            }
        }
    }

    pub async fn notify_session_failed(
        &self,
        agent_id: &str,
        role: HostRole,
        session_id: &str,
        error: &str,
    ) {
        match role {
            HostRole::Captain => {
                let cap_opt = {
                    let mut guard = self.captains.write().unwrap_or_else(|e| e.into_inner());
                    guard.get_mut(agent_id).and_then(|c| {
                        if c.session_id != session_id
                            || c.recovering
                            || self.is_project_paused_or_aborted(&c.project_name)
                        {
                            None
                        } else {
                            c.recovering = true;
                            Some(c.clone())
                        }
                    })
                };
                if let Some(cap) = cap_opt {
                    self.spawn_captain_session_recovery(
                        cap,
                        format!("recoverable session failure: {error}"),
                    );
                }
            }
            HostRole::Subagent => {
                let sub_opt = {
                    let mut guard = self
                        .subagent_sessions
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    guard.get_mut(session_id).and_then(|s| {
                        if s.captain_id != agent_id
                            || s.recovering
                            || self.is_project_paused_or_aborted(&s.project_name)
                        {
                            None
                        } else {
                            s.recovering = true;
                            Some(s.clone())
                        }
                    })
                };
                if let Some(sub) = sub_opt {
                    self.spawn_subagent_session_recovery(
                        sub,
                        format!("recoverable subagent failure: {error}"),
                    );
                }
            }
        }
    }

    pub async fn notify_host_exited(
        &self,
        agent_id: &str,
        role: HostRole,
        code: Option<i32>,
        error: Option<String>,
    ) {
        let Some(slot_state) = self.registry.slot_state(agent_id) else {
            return;
        };
        if self.is_project_paused_or_aborted(&slot_state.project_name) {
            return;
        }
        let Some(orig_handle) = (match role {
            HostRole::Captain => self.registry.captain_host(agent_id),
            HostRole::Subagent => self.registry.subagent_host(agent_id),
        }) else {
            return;
        };
        let gen = {
            let mut guard = self
                .host_recovering
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let key = (agent_id.to_owned(), role);
            if guard.contains_key(&key) {
                return;
            }
            let next_gen = self.host_recovery_gen.fetch_add(1, Ordering::Relaxed);
            guard.insert(key, next_gen);
            next_gen
        };
        let reason = format!("host process exited (code={code:?}, error={error:?})");
        self.spawn_host_crash_recovery(agent_id.to_owned(), role, reason, orig_handle, gen);
    }

    pub async fn mark_agent_degraded(&self, agent_id: &str, project_name: &str, reason: &str) {
        self.degrade_after(agent_id, project_name, reason, 0).await;
    }

    async fn degrade_after(&self, agent_id: &str, project_name: &str, reason: &str, attempts: u32) {
        let cap_snap = self
            .captains
            .read()
            .ok()
            .and_then(|g| g.get(agent_id).cloned());
        let is_leader = cap_snap.as_ref().is_some_and(|c| c.is_leader);
        self.deregister_agent(agent_id);
        if let Some(sub_mgr) = self.subagents() {
            sub_mgr.cancel_for_agent(agent_id);
        }
        let (cap_handle, sub_handle) = self.registry.remove_slot(agent_id);
        if let Some(h) = cap_handle {
            let _ = h.bounded_stop().await;
        }
        if let Some(h) = sub_handle {
            let _ = h.bounded_stop().await;
        }
        let snapshot = self
            .build_recovery_snapshot(
                agent_id,
                HostRole::Captain,
                None,
                cap_snap.as_ref().map_or("", |c| c.session_id.as_str()),
                cap_snap
                    .as_ref()
                    .and_then(|c| c.external_session_id.clone()),
                cap_snap
                    .as_ref()
                    .map_or("degraded", |c| c.task_description.as_str()),
                cap_snap
                    .as_ref()
                    .map_or_else(Vec::new, |c| c.recent_tools.iter().cloned().collect()),
                attempts,
                reason,
            )
            .await;
        let snapshot_json = serde_json::to_string(&snapshot).ok();
        self.logs.append_line(
            agent_id,
            &format!("agent {agent_id} marked degraded (is_leader={is_leader}): {reason}"),
        );
        if let Some(cp) = self.cp() {
            let _ = cp.cancel_agent_subagents(agent_id, Some(reason)).await;
            let _ = cp.revoke_session_nonces(agent_id).await;
            let _ = cp
                .update_agent_host_runtime(
                    agent_id,
                    Some("degraded"),
                    Some(None),
                    Some(None),
                    Some(None),
                    Some(Some(reason.to_owned())),
                    Some(i64::from(attempts)),
                    Some(snapshot_json),
                    None,
                )
                .await;
            let current_leader = cp
                .get_agent(agent_id)
                .await
                .map(|a| a.is_leader)
                .unwrap_or(is_leader);
            if current_leader {
                let alert_prompt = format!(
                    "CRITICAL: Project Leader (agent {agent_id}) is degraded after {attempts} recovery attempts: {reason}. Workspace & MemOS preserved. Check the previous receipts before choosing `restart`, `switch`, `set-leader`, or `abort`."
                );
                let _ = cp
                    .record_human_alert(
                        project_name,
                        agent_id,
                        &alert_prompt,
                        Some(json!({
                            "severity": "critical",
                            "priority": "high",
                            "leader_blocked": true,
                            "agent_id": agent_id,
                            "reason": reason,
                        })),
                    )
                    .await;
                cp.event_bus().publish(
                    project_name,
                    "leader_degraded",
                    Some(agent_id.to_owned()),
                    json!({
                        "severity": "critical",
                        "priority": "high",
                        "leader_blocked": true,
                        "agent_id": agent_id,
                        "reason": reason,
                    }),
                );
            } else {
                cp.event_bus().publish(
                    project_name,
                    "agent_degraded",
                    Some(agent_id.to_owned()),
                    json!({
                        "severity": "high",
                        "agent_id": agent_id,
                        "reason": reason,
                    }),
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_recovery_snapshot(
        &self,
        agent_id: &str,
        role: HostRole,
        subagent_role: Option<SubagentRole>,
        session_id: &str,
        external_session_id: Option<String>,
        task_description: &str,
        recent_tools: Vec<String>,
        attempt: u32,
        reason: &str,
    ) -> RecoverySnapshot {
        let mut active_exec_job_ids = Vec::new();
        if let Some(cp) = self.cp() {
            if let Ok(jobs) = cp
                .list_exec_jobs(Some(agent_id), None, Some("running"))
                .await
            {
                for job in jobs {
                    if role == HostRole::Subagent {
                        if job.subagent_id.as_deref() == Some(session_id) {
                            active_exec_job_ids.push(job.id);
                        }
                    } else {
                        active_exec_job_ids.push(job.id);
                    }
                }
            }
        }
        RecoverySnapshot {
            session_id: session_id.to_owned(),
            external_session_id,
            role,
            subagent_role,
            task_description: task_description.to_owned(),
            active_exec_job_ids,
            recent_tools,
            attempt,
            reason: reason.to_owned(),
            captured_ms: now_ms(),
        }
    }

    fn format_recovery_prompt(snap: &RecoverySnapshot) -> String {
        format!(
            "RECOVERY RESUME (attempt {}): Previous session '{}' interrupted ({}).\n\
             Task: {}\n\
             Active mpa-exec bash job IDs: {:?}\n\
             Recent tool calls: {:?}\n\
             Continue from existing workspace/exec state without duplicating completed side effects.",
            snap.attempt,
            snap.session_id,
            snap.reason,
            snap.task_description,
            snap.active_exec_job_ids,
            snap.recent_tools
        )
    }

    fn backoff_duration(&self, attempt: u32) -> Duration {
        self.config.recovery_delay(attempt)
    }

    fn spawn_captain_session_recovery(&self, cap: MonitoredCaptain, reason: String) {
        let Some(wd) = self.self_arc() else {
            return;
        };
        tokio::spawn(async move {
            wd.run_captain_session_recovery(cap, reason).await;
        });
    }

    async fn run_captain_session_recovery(&self, mut cap: MonitoredCaptain, reason: String) {
        let clear_recovering_if_same = || {
            if let Ok(mut guard) = self.captains.write() {
                if let Some(entry) = guard.get_mut(&cap.agent_id) {
                    if entry.session_id == cap.session_id {
                        entry.recovering = false;
                    }
                }
            }
        };
        let Some(orig_handle) = cap
            .host_handle
            .clone()
            .or_else(|| self.registry.captain_host(&cap.agent_id))
        else {
            clear_recovering_if_same();
            return;
        };

        let max_retries = self.config.max_retries;
        let mut attempt = cap.recovery_attempts + 1;
        let mut uncertain = None;
        while attempt <= max_retries {
            if self.is_project_paused_or_aborted(&cap.project_name) {
                clear_recovering_if_same();
                return;
            }
            let Some(handle) = self.registry.captain_host(&cap.agent_id) else {
                clear_recovering_if_same();
                return;
            };
            if !Arc::ptr_eq(&handle, &orig_handle) {
                clear_recovering_if_same();
                return;
            }
            if !handle.host.is_alive() {
                clear_recovering_if_same();
                self.notify_host_exited(
                    &cap.agent_id,
                    HostRole::Captain,
                    None,
                    Some("host died during Level-1 recovery".into()),
                )
                .await;
                return;
            }

            self.logs.append_line(
                &cap.agent_id,
                &format!(
                    "watchdog resume attempt {attempt}/{max_retries} for captain session {} ({reason})",
                    cap.session_id
                ),
            );
            let cancelled = handle.bounded_cancel(&cap.session_id).await;
            if matches!(cancelled, Err(HostError::HostStopped(_))) {
                clear_recovering_if_same();
                self.notify_host_exited(
                    &cap.agent_id,
                    HostRole::Captain,
                    None,
                    Some("host died during Level-1 cancel_session".into()),
                )
                .await;
                return;
            }
            if !matches!(cancelled, Ok(()) | Err(HostError::SessionNotFound(_))) {
                // Without a cancellation acknowledgement, a new session
                // could race the original one. Preserve the old receipt.
                uncertain = Some("session_cancellation_requires_reconciliation");
                break;
            }
            if !handle.host.is_alive() {
                clear_recovering_if_same();
                self.notify_host_exited(
                    &cap.agent_id,
                    HostRole::Captain,
                    None,
                    Some("host died during Level-1 recovery".into()),
                )
                .await;
                return;
            }

            let snap = self
                .build_recovery_snapshot(
                    &cap.agent_id,
                    HostRole::Captain,
                    None,
                    &cap.session_id,
                    cap.external_session_id.clone(),
                    &cap.task_description,
                    cap.recent_tools.iter().cloned().collect(),
                    attempt,
                    &reason,
                )
                .await;
            let snap_json = serde_json::to_string(&snap).ok();
            if let Some(cp) = self.cp() {
                let _ = cp
                    .update_agent_host_runtime(
                        &cap.agent_id,
                        None,
                        None,
                        None,
                        None,
                        Some(Some(reason.clone())),
                        Some(i64::from(attempt)),
                        Some(snap_json),
                        None,
                    )
                    .await;
            }

            if self
                .sleep_with_shutdown(self.backoff_duration(attempt))
                .await
            {
                clear_recovering_if_same();
                return;
            }
            if self.is_project_paused_or_aborted(&cap.project_name) {
                clear_recovering_if_same();
                return;
            }
            let Some(cur_handle) = self.registry.captain_host(&cap.agent_id) else {
                clear_recovering_if_same();
                return;
            };
            if !Arc::ptr_eq(&cur_handle, &orig_handle) {
                clear_recovering_if_same();
                return;
            }
            if !orig_handle.host.is_alive() {
                clear_recovering_if_same();
                self.notify_host_exited(
                    &cap.agent_id,
                    HostRole::Captain,
                    None,
                    Some("host died during Level-1 recovery backoff".into()),
                )
                .await;
                return;
            }

            let recovery_prompt = Self::format_recovery_prompt(&snap);
            let mut method = "resume";
            let res = match orig_handle
                .bounded_resume(
                    &cap.session_id,
                    cap.external_session_id.as_deref(),
                    &recovery_prompt,
                )
                .await
            {
                Ok(info) => Ok(info),
                Err(resume_err) if !transport::unsent(&resume_err) => Err(resume_err),
                Err(resume_err) => {
                    if !orig_handle.host.is_alive() {
                        clear_recovering_if_same();
                        if self
                            .registry
                            .captain_host(&cap.agent_id)
                            .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
                        {
                            self.notify_host_exited(
                                &cap.agent_id,
                                HostRole::Captain,
                                None,
                                Some(format!(
                                    "host died during Level-1 resume_session: {resume_err}"
                                )),
                            )
                            .await;
                        }
                        return;
                    }
                    if !self
                        .registry
                        .captain_host(&cap.agent_id)
                        .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
                    {
                        clear_recovering_if_same();
                        return;
                    }
                    method = "cold_start";
                    self.logs.append_line(
                        &cap.agent_id,
                        &format!(
                            "cold-resume fallback for captain session {}: {resume_err}",
                            cap.session_id
                        ),
                    );
                    let new_sid = format!("cap-{}-r{}-{}", cap.agent_id, attempt, now_ms());
                    let cold_spec = SessionSpec {
                        session_id: new_sid,
                        role: HostRole::Captain,
                        subagent_role: None,
                        effort: orig_handle.config.effort.clone(),
                        model: orig_handle.config.model.clone(),
                        system_prompt: LiveOrchestratorHooks::recovered_captain_system_prompt(
                            &self.registry,
                            &orig_handle.config,
                        ),
                        initial_prompt: recovery_prompt,
                        working_dir: orig_handle.config.working_dir.clone(),
                        resume_from: cap.external_session_id.clone(),
                    };
                    orig_handle.bounded_start(&cold_spec).await
                }
            };

            if self.is_project_paused_or_aborted(&cap.project_name)
                || !self
                    .registry
                    .captain_host(&cap.agent_id)
                    .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
            {
                clear_recovering_if_same();
                return;
            }

            match res {
                Ok(info) => {
                    let now = now_ms();
                    orig_handle.record_external_session(
                        &info.session_id,
                        info.external_session_id.clone(),
                    );
                    self.registry.set_captain_session(
                        &cap.agent_id,
                        Some(info.session_id.clone()),
                        info.external_session_id.clone(),
                        true,
                    );
                    if let Ok(mut guard) = self.captains.write() {
                        if let Some(entry) = guard.get_mut(&cap.agent_id) {
                            entry.session_id = info.session_id.clone();
                            entry.external_session_id = info.external_session_id.clone();
                            entry.last_heartbeat_ms = now;
                            entry.progress.resume(now);
                            entry.recovery_attempts = attempt;
                            entry.recovering = false;
                        }
                    }
                    if let Some(cp) = self.cp() {
                        let _ = cp
                            .update_agent_host_runtime_if_active(
                                &cap.agent_id,
                                Some("running"),
                                None,
                                None,
                                Some(Some(info.session_id.clone())),
                                Some(None),
                                Some(i64::from(attempt)),
                                None,
                                Some(now),
                            )
                            .await;
                        cp.event_bus().publish(
                            &cap.project_name,
                            "session_resumed",
                            Some(cap.agent_id.clone()),
                            json!({
                                "role": "captain",
                                "session_id": info.session_id,
                                "attempt": attempt,
                                "method": method,
                                "active_exec_jobs": snap.active_exec_job_ids,
                            }),
                        );
                    }
                    return;
                }
                Err(err) => {
                    if !transport::unsent(&err) {
                        uncertain = Some("session_recovery_requires_reconciliation");
                        break;
                    }
                    if !orig_handle.host.is_alive() {
                        clear_recovering_if_same();
                        if self
                            .registry
                            .captain_host(&cap.agent_id)
                            .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
                        {
                            self.notify_host_exited(
                                &cap.agent_id,
                                HostRole::Captain,
                                None,
                                Some(format!("host died during Level-1 recovery: {err}")),
                            )
                            .await;
                        }
                        return;
                    }
                    self.logs.append_line(
                        &cap.agent_id,
                        &format!(
                            "watchdog captain session recovery attempt {attempt} failed: {err}"
                        ),
                    );
                    cap.recovery_attempts = attempt;
                    attempt += 1;
                }
            }
        }

        if self.is_project_paused_or_aborted(&cap.project_name)
            || !self
                .registry
                .captain_host(&cap.agent_id)
                .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
        {
            clear_recovering_if_same();
            return;
        }
        if uncertain.is_none() && !orig_handle.host.is_alive() {
            clear_recovering_if_same();
            self.notify_host_exited(
                &cap.agent_id,
                HostRole::Captain,
                None,
                Some("host died before Level-1 exhaustion".into()),
            )
            .await;
            return;
        }

        self.degrade_after(
            &cap.agent_id,
            &cap.project_name,
            uncertain.unwrap_or(&reason),
            attempt.min(max_retries),
        )
        .await;
    }

    fn spawn_subagent_session_recovery(&self, sub: MonitoredSubagent, reason: String) {
        let Some(wd) = self.self_arc() else {
            return;
        };
        tokio::spawn(async move {
            wd.run_subagent_session_recovery(sub, reason).await;
        });
    }

    async fn run_subagent_session_recovery(&self, mut sub: MonitoredSubagent, reason: String) {
        let clear_recovering = || {
            if let Ok(mut guard) = self.subagent_sessions.write() {
                if let Some(entry) = guard.get_mut(&sub.subagent_id) {
                    entry.recovering = false;
                }
            }
        };
        let is_monitored_subagent = || {
            self.subagent_sessions
                .read()
                .ok()
                .is_some_and(|g| g.contains_key(&sub.subagent_id))
        };
        let Some(orig_handle) = sub
            .host_handle
            .clone()
            .or_else(|| self.registry.subagent_host(&sub.captain_id))
        else {
            clear_recovering();
            return;
        };

        let max_retries = self.config.max_retries;
        let mut attempt = sub.recovery_attempts + 1;
        let mut uncertain = None;
        while attempt <= max_retries {
            if self.is_project_paused_or_aborted(&sub.project_name) || !is_monitored_subagent() {
                clear_recovering();
                return;
            }
            let Some(handle) = self.registry.subagent_host(&sub.captain_id) else {
                clear_recovering();
                return;
            };
            if !Arc::ptr_eq(&handle, &orig_handle) {
                clear_recovering();
                return;
            }
            if !handle.host.is_alive() {
                clear_recovering();
                self.notify_host_exited(
                    &sub.captain_id,
                    HostRole::Subagent,
                    None,
                    Some("subagent host died during Level-1 recovery".into()),
                )
                .await;
                return;
            }

            self.logs.append_line(
                &sub.captain_id,
                &format!(
                    "watchdog resume attempt {attempt}/{max_retries} for subagent {} ({reason})",
                    sub.subagent_id
                ),
            );
            let cancelled = handle.bounded_cancel(&sub.subagent_id).await;
            if matches!(cancelled, Err(HostError::HostStopped(_))) {
                clear_recovering();
                self.notify_host_exited(
                    &sub.captain_id,
                    HostRole::Subagent,
                    None,
                    Some("subagent host died during Level-1 cancel_session".into()),
                )
                .await;
                return;
            }
            if !matches!(cancelled, Ok(()) | Err(HostError::SessionNotFound(_))) {
                // Without a cancellation acknowledgement, a new session
                // could race the original one. Preserve the old receipt.
                uncertain = Some("subagent_cancellation_requires_reconciliation");
                break;
            }
            if !handle.host.is_alive() {
                clear_recovering();
                self.notify_host_exited(
                    &sub.captain_id,
                    HostRole::Subagent,
                    None,
                    Some("subagent host died during Level-1 recovery".into()),
                )
                .await;
                return;
            }

            let snap = self
                .build_recovery_snapshot(
                    &sub.captain_id,
                    HostRole::Subagent,
                    Some(sub.role),
                    &sub.subagent_id,
                    sub.external_session_id.clone(),
                    &sub.task_description,
                    sub.recent_tools.iter().cloned().collect(),
                    attempt,
                    &reason,
                )
                .await;
            let snap_json = serde_json::to_string(&snap).ok();
            if let Some(cp) = self.cp() {
                let _ = cp
                    .update_subagent_runtime(
                        &sub.subagent_id,
                        None,
                        None,
                        None,
                        None,
                        Some(Some(reason.clone())),
                        None,
                        Some(i64::from(attempt)),
                        Some(snap_json),
                    )
                    .await;
            }

            if self
                .sleep_with_shutdown(self.backoff_duration(attempt))
                .await
            {
                clear_recovering();
                return;
            }
            if self.is_project_paused_or_aborted(&sub.project_name) || !is_monitored_subagent() {
                clear_recovering();
                return;
            }
            let Some(cur_handle) = self.registry.subagent_host(&sub.captain_id) else {
                clear_recovering();
                return;
            };
            if !Arc::ptr_eq(&cur_handle, &orig_handle) {
                clear_recovering();
                return;
            }
            if !orig_handle.host.is_alive() {
                clear_recovering();
                self.notify_host_exited(
                    &sub.captain_id,
                    HostRole::Subagent,
                    None,
                    Some("subagent host died during Level-1 recovery backoff".into()),
                )
                .await;
                return;
            }

            let recovery_prompt = Self::format_recovery_prompt(&snap);
            let mut method = "resume";
            let res = match orig_handle
                .bounded_resume(
                    &sub.subagent_id,
                    sub.external_session_id.as_deref(),
                    &recovery_prompt,
                )
                .await
            {
                Ok(info) => Ok(info),
                Err(resume_err) if !transport::unsent(&resume_err) => Err(resume_err),
                Err(resume_err) => {
                    if !orig_handle.host.is_alive() {
                        clear_recovering();
                        if self
                            .registry
                            .subagent_host(&sub.captain_id)
                            .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
                        {
                            self.notify_host_exited(
                                &sub.captain_id,
                                HostRole::Subagent,
                                None,
                                Some(format!(
                                    "subagent host died during Level-1 resume_session: {resume_err}"
                                )),
                            )
                            .await;
                        }
                        return;
                    }
                    if !is_monitored_subagent()
                        || !self
                            .registry
                            .subagent_host(&sub.captain_id)
                            .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
                    {
                        clear_recovering();
                        return;
                    }
                    method = "cold_start";
                    self.logs.append_line(
                        &sub.captain_id,
                        &format!(
                            "cold-resume fallback for subagent {}: {resume_err}",
                            sub.subagent_id
                        ),
                    );
                    let branch_name = self
                        .registry
                        .slot_state(&sub.captain_id)
                        .map(|s| s.branch_name)
                        .unwrap_or_else(|| format!("mpa/agent-{}", sub.captain_id));
                    let cold_spec = SessionSpec {
                        session_id: sub.subagent_id.clone(),
                        role: HostRole::Subagent,
                        subagent_role: Some(sub.role),
                        effort: orig_handle.config.sub_effort.clone(),
                        model: sub
                            .model
                            .clone()
                            .or_else(|| orig_handle.config.sub_model.clone()),
                        system_prompt: subagent_system_prompt(
                            sub.role,
                            &sub.project_name,
                            &sub.captain_id,
                            &orig_handle.config.working_dir,
                            &branch_name,
                        ),
                        initial_prompt: recovery_prompt,
                        working_dir: orig_handle.config.working_dir.clone(),
                        resume_from: sub.external_session_id.clone(),
                    };
                    orig_handle.bounded_start(&cold_spec).await
                }
            };

            if self.is_project_paused_or_aborted(&sub.project_name)
                || !is_monitored_subagent()
                || !self
                    .registry
                    .subagent_host(&sub.captain_id)
                    .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
            {
                clear_recovering();
                return;
            }

            match res {
                Ok(info) => {
                    let now = now_ms();
                    orig_handle.record_external_session(
                        &sub.subagent_id,
                        info.external_session_id.clone(),
                    );
                    if let Ok(mut guard) = self.subagent_sessions.write() {
                        if let Some(entry) = guard.get_mut(&sub.subagent_id) {
                            entry.external_session_id = info.external_session_id.clone();
                            entry.last_heartbeat_ms = now;
                            entry.progress.resume(now);
                            entry.recovery_attempts = attempt;
                            entry.recovering = false;
                        }
                    }
                    if let Some(cp) = self.cp() {
                        let updated = cp
                            .update_subagent_runtime(
                                &sub.subagent_id,
                                Some("running"),
                                Some(Some(info.session_id.clone())),
                                Some(info.external_session_id.clone()),
                                None,
                                Some(None),
                                Some(now),
                                Some(i64::from(attempt)),
                                None,
                            )
                            .await;
                        if updated.is_ok_and(|u| u.status == "running") {
                            cp.event_bus().publish(
                                &sub.project_name,
                                "session_resumed",
                                Some(sub.captain_id.clone()),
                                json!({
                                    "role": "subagent",
                                    "subagent_id": sub.subagent_id,
                                    "session_id": info.session_id,
                                    "attempt": attempt,
                                    "method": method,
                                    "active_exec_jobs": snap.active_exec_job_ids,
                                }),
                            );
                        } else {
                            self.deregister_subagent(&sub.subagent_id);
                            if let Some(sub_mgr) = self.subagents() {
                                sub_mgr.remove_active(&sub.subagent_id);
                            }
                            let _ = orig_handle.bounded_cancel(&sub.subagent_id).await;
                        }
                    }
                    return;
                }
                Err(err) => {
                    if !transport::unsent(&err) {
                        uncertain = Some("subagent_recovery_requires_reconciliation");
                        break;
                    }
                    if !orig_handle.host.is_alive() {
                        clear_recovering();
                        if self
                            .registry
                            .subagent_host(&sub.captain_id)
                            .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
                        {
                            self.notify_host_exited(
                                &sub.captain_id,
                                HostRole::Subagent,
                                None,
                                Some(format!("subagent host died during Level-1 recovery: {err}")),
                            )
                            .await;
                        }
                        return;
                    }
                    self.logs.append_line(
                        &sub.captain_id,
                        &format!(
                            "watchdog subagent {} recovery attempt {attempt} failed: {err}",
                            sub.subagent_id
                        ),
                    );
                    sub.recovery_attempts = attempt;
                    attempt += 1;
                }
            }
        }

        if self.is_project_paused_or_aborted(&sub.project_name)
            || !is_monitored_subagent()
            || !self
                .registry
                .subagent_host(&sub.captain_id)
                .is_some_and(|cur| Arc::ptr_eq(&cur, &orig_handle))
        {
            clear_recovering();
            return;
        }
        if uncertain.is_none() && !orig_handle.host.is_alive() {
            clear_recovering();
            self.notify_host_exited(
                &sub.captain_id,
                HostRole::Subagent,
                None,
                Some("subagent host died before Level-1 exhaustion".into()),
            )
            .await;
            return;
        }

        // Preserve the receipt boundary when a response went missing.
        self.deregister_subagent(&sub.subagent_id);
        if let Some(sub_mgr) = self.subagents() {
            sub_mgr.remove_active(&sub.subagent_id);
        }
        if let Some(exec) = self.exec() {
            let _ = exec.kill_jobs_for_subagent(&sub.subagent_id).await;
        }
        if let Some(cp) = self.cp() {
            let err_msg = uncertain.map(str::to_owned).unwrap_or_else(|| {
                format!("subagent exhausted {max_retries} recovery attempts: {reason}")
            });
            if let Ok(updated) = cp
                .update_subagent_runtime(
                    &sub.subagent_id,
                    Some("failed"),
                    None,
                    None,
                    None,
                    Some(Some(err_msg.clone())),
                    Some(now_ms()),
                    Some(i64::from(attempt.min(max_retries))),
                    None,
                )
                .await
            {
                if updated.status == "failed" {
                    cp.event_bus().publish(
                        &sub.project_name,
                        "subagent_failed",
                        Some(sub.captain_id.clone()),
                        json!({
                            "subagent_id": sub.subagent_id,
                            "status": "failed",
                            "error": err_msg,
                        }),
                    );
                }
            }
        }
    }

    fn is_host_recovery_gen_current(&self, agent_id: &str, role: HostRole, gen: u64) -> bool {
        self.host_recovering
            .read()
            .ok()
            .is_some_and(|g| g.get(&(agent_id.to_owned(), role)) == Some(&gen))
    }

    fn is_host_recovery_current(
        &self,
        agent_id: &str,
        role: HostRole,
        gen: u64,
        expected_handle: &Arc<HostHandle>,
    ) -> bool {
        if !self.is_host_recovery_gen_current(agent_id, role, gen) {
            return false;
        }
        match role {
            HostRole::Captain => self
                .registry
                .captain_host(agent_id)
                .is_some_and(|cur| Arc::ptr_eq(&cur, expected_handle)),
            HostRole::Subagent => self
                .registry
                .subagent_host(agent_id)
                .is_some_and(|cur| Arc::ptr_eq(&cur, expected_handle)),
        }
    }

    fn replace_host_if_current(
        &self,
        agent_id: &str,
        role: HostRole,
        gen: u64,
        expected_handle: &Arc<HostHandle>,
        new_handle: Arc<HostHandle>,
    ) -> bool {
        let Ok(guard) = self.host_recovering.read() else {
            return false;
        };
        if guard.get(&(agent_id.to_owned(), role)) != Some(&gen) {
            return false;
        }
        self.registry
            .replace_host_if_matching(agent_id, role, expected_handle, new_handle)
    }

    async fn abort_superseded_host_recovery(&self, agent_id: &str, handle: &Arc<HostHandle>) {
        self.registry
            .set_captain_session_initializing(agent_id, handle, false);
        let _ = handle.bounded_stop().await;
        if let (Some(cp), Some(nonce)) = (self.cp(), handle.config.session_nonce.as_deref()) {
            let _ = cp.revoke_session_nonce(agent_id, nonce).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn reconcile_paused_host_runtime(
        &self,
        cp: &ControlPlaneHandle,
        agent_id: &str,
        project_name: &str,
        role: HostRole,
        gen: u64,
        expected_handle: &Arc<HostHandle>,
        new_pid: Option<i64>,
        captain_session_id: Option<String>,
        attempt: u32,
        now: i64,
        recovery_turn_started: bool,
    ) {
        if role == HostRole::Captain
            && !recovery_turn_started
            && self.is_project_paused(project_name)
        {
            let cleared_turn = if let Some(ref sid) = captain_session_id {
                self.registry.commit_paused_captain_session_if_matching(
                    agent_id,
                    expected_handle,
                    sid.clone(),
                    None,
                ) == Some(false)
            } else {
                self.registry
                    .clear_captain_turn_active_if_matching(agent_id, expected_handle)
            };
            if cleared_turn {
                if let Ok(mut guard) = self.captains.write() {
                    if let Some(entry) = guard.get_mut(agent_id) {
                        entry.host_handle = Some(expected_handle.clone());
                        if let Some(ref sid) = captain_session_id {
                            entry.session_id = sid.clone();
                        }
                        entry.turn_active = false;
                    }
                }
            }
        }
        if !self.is_host_recovery_current(agent_id, role, gen, expected_handle)
            || self.is_project_aborted(project_name)
        {
            self.abort_superseded_host_recovery(agent_id, expected_handle)
                .await;
            return;
        }
        let Ok(agent_rec) = cp.get_agent(agent_id).await else {
            return;
        };
        if !self.is_host_recovery_current(agent_id, role, gen, expected_handle)
            || self.is_project_aborted(project_name)
        {
            self.abort_superseded_host_recovery(agent_id, expected_handle)
                .await;
            return;
        }
        if agent_rec.project_name.as_deref() != Some(project_name)
            || matches!(
                agent_rec.lifecycle_status.as_str(),
                "degraded" | "failed" | "stopped"
            )
        {
            return;
        }
        let (pid_arg, sub_pid_arg, sess_arg) = match role {
            HostRole::Captain => (Some(new_pid), None, captain_session_id.map(Some)),
            HostRole::Subagent => (None, Some(new_pid), None),
        };
        let _ = cp
            .update_agent_host_runtime_if_paused(
                agent_id,
                project_name,
                None,
                pid_arg,
                sub_pid_arg,
                sess_arg,
                Some(None),
                Some(i64::from(attempt)),
                None,
                Some(now),
            )
            .await;
        if !self.is_host_recovery_current(agent_id, role, gen, expected_handle)
            || self.is_project_aborted(project_name)
        {
            if self.is_project_aborted(project_name) {
                let _ = cp
                    .update_agent_host_runtime(
                        agent_id,
                        Some("stopped"),
                        Some(None),
                        Some(None),
                        Some(None),
                        None,
                        None,
                        None,
                        None,
                    )
                    .await;
            }
            self.abort_superseded_host_recovery(agent_id, expected_handle)
                .await;
        }
    }

    fn spawn_host_crash_recovery(
        &self,
        agent_id: String,
        role: HostRole,
        reason: String,
        orig_handle: Arc<HostHandle>,
        gen: u64,
    ) {
        let Some(wd) = self.self_arc() else {
            return;
        };
        tokio::spawn(async move {
            wd.run_host_crash_recovery(&agent_id, role, reason, orig_handle, gen)
                .await;
            if let Ok(mut guard) = wd.host_recovering.write() {
                let key = (agent_id, role);
                if guard.get(&key) == Some(&gen) {
                    guard.remove(&key);
                }
            }
        });
    }

    async fn run_host_crash_recovery(
        &self,
        agent_id: &str,
        role: HostRole,
        reason: String,
        orig_handle: Arc<HostHandle>,
        gen: u64,
    ) {
        let max_retries = self.config.max_retries;
        let Some(initial_slot) = self.registry.slot_state(agent_id) else {
            return;
        };
        let mut expected_handle = orig_handle;
        let prior_attempts = self
            .host_recovery_history
            .read()
            .ok()
            .and_then(|g| g.get(&(agent_id.to_owned(), role)).copied())
            .map(|(attempts, _)| attempts)
            .unwrap_or(0);
        let mut attempt = prior_attempts.saturating_add(1);
        let mut uncertain = None;

        while attempt <= max_retries {
            if self.is_project_paused_or_aborted(&initial_slot.project_name)
                || !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
            {
                return;
            }
            let Some(slot) = self.registry.slot_state(agent_id) else {
                return;
            };
            self.logs.append_line(
                agent_id,
                &format!(
                    "watchdog host crash recovery attempt {attempt}/{max_retries} for agent {agent_id} role={} ({reason})",
                    role.as_str()
                ),
            );
            if self
                .sleep_with_shutdown(self.backoff_duration(attempt))
                .await
            {
                return;
            }
            if self.is_project_paused_or_aborted(&slot.project_name)
                || self.registry.slot_state(agent_id).is_none()
                || !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
            {
                return;
            }

            let Some(old_handle) = (match role {
                HostRole::Captain => self.registry.captain_host(agent_id),
                HostRole::Subagent => self.registry.subagent_host(agent_id),
            }) else {
                return;
            };
            if !Arc::ptr_eq(&old_handle, &expected_handle) {
                return;
            }

            let mut new_cfg: HostConfig = old_handle.config.clone();
            if role == HostRole::Captain {
                if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                    || self.is_project_paused_or_aborted(&slot.project_name)
                {
                    return;
                }
                if let Some(cp) = self.cp() {
                    if let Some(old_nonce) = old_handle.config.session_nonce.as_deref() {
                        let _ = cp.revoke_session_nonce(agent_id, old_nonce).await;
                    }
                    if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                        || self.is_project_paused_or_aborted(&slot.project_name)
                    {
                        return;
                    }
                    if let Ok(nonce_val) = cp
                        .mint_session_nonce(
                            agent_id,
                            &slot.project_name,
                            "captain",
                            slot.harness,
                            86_400_000,
                        )
                        .await
                    {
                        if let Some(n) = nonce_val["nonce"].as_str() {
                            new_cfg.session_nonce = Some(n.to_owned());
                        }
                    }
                }
            } else {
                new_cfg.channel_env = BTreeMap::new();
                new_cfg.session_nonce = None;
            }
            if let Err(err) = new_cfg.validate() {
                if let (Some(cp), Some(nonce)) = (self.cp(), new_cfg.session_nonce.as_deref()) {
                    let _ = cp.revoke_session_nonce(agent_id, nonce).await;
                }
                self.logs.append_line(
                    agent_id,
                    &format!("host respawn config invalid for {agent_id}: {err}"),
                );
                attempt += 1;
                continue;
            }

            if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                || self.is_project_paused_or_aborted(&slot.project_name)
            {
                if let (Some(cp), Some(nonce)) = (self.cp(), new_cfg.session_nonce.as_deref()) {
                    let _ = cp.revoke_session_nonce(agent_id, nonce).await;
                }
                return;
            }

            let new_host = self.registry.create_host(slot.harness, role);
            let start = match old_handle.check_resident().await {
                Ok(()) => transport::launching(new_host.start_host(&new_cfg)).await,
                Err(e) => Err(e),
            };
            match start {
                Ok(info) => {
                    if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                        || self.is_project_paused_or_aborted(&slot.project_name)
                    {
                        let _ = tokio::time::timeout(Duration::from_secs(15), new_host.stop_host())
                            .await;
                        if let (Some(cp), Some(nonce)) =
                            (self.cp(), new_cfg.session_nonce.as_deref())
                        {
                            let _ = cp.revoke_session_nonce(agent_id, nonce).await;
                        }
                        return;
                    }
                    let new_handle = Arc::new(
                        HostHandle::new(new_host.clone(), new_cfg, info, self.logs.clone())
                            .with_guard(old_handle.guard.clone())
                            .with_memory(self.cp().map(|cp| cp.memory().clone())),
                    );
                    if !self.replace_host_if_current(
                        agent_id,
                        role,
                        gen,
                        &expected_handle,
                        new_handle.clone(),
                    ) || self.is_project_aborted(&slot.project_name)
                    {
                        self.abort_superseded_host_recovery(agent_id, &new_handle)
                            .await;
                        return;
                    }
                    expected_handle = new_handle.clone();
                    let new_pid = new_handle.pid().map(i64::from);
                    let now = now_ms();
                    if !self.is_project_paused(&slot.project_name)
                        && !self.is_project_aborted(&slot.project_name)
                    {
                        if let Some(cp) = self.cp() {
                            let (pid_arg, sub_pid_arg) = match role {
                                HostRole::Captain => (Some(new_pid), None),
                                HostRole::Subagent => (None, Some(new_pid)),
                            };
                            let _ = cp
                                .update_agent_host_runtime_if_active(
                                    agent_id,
                                    None,
                                    pid_arg,
                                    sub_pid_arg,
                                    None,
                                    None,
                                    None,
                                    None,
                                    Some(now),
                                )
                                .await;
                        }
                        if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                            || self.is_project_aborted(&slot.project_name)
                        {
                            self.abort_superseded_host_recovery(agent_id, &new_handle)
                                .await;
                            return;
                        }
                    }

                    if role == HostRole::Captain {
                        if let Some(wd) = self.self_arc() {
                            let jh = spawn_captain_event_listener_parts(
                                agent_id.to_owned(),
                                slot.project_name.clone(),
                                new_handle.clone(),
                                self.registry.clone(),
                                wd,
                                self.logs.clone(),
                                self.cp(),
                                self.subscribe_shutdown(),
                            );
                            self.track_listener_task(jh);
                        }
                        if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                            || self.is_project_aborted(&slot.project_name)
                        {
                            self.abort_superseded_host_recovery(agent_id, &new_handle)
                                .await;
                            return;
                        }
                        let mut persisted_sid = slot
                            .captain_session_id
                            .clone()
                            .unwrap_or_else(|| format!("cap-{agent_id}-{now}"));
                        let mut persisted_ext = slot.captain_external_session_id.clone();
                        let mut task_desc = format!("Resume project '{}'", slot.project_name);
                        let mut recent_tools: Vec<String> = self
                            .captains
                            .read()
                            .ok()
                            .and_then(|g| {
                                g.get(agent_id)
                                    .map(|c| c.recent_tools.iter().cloned().collect())
                            })
                            .unwrap_or_default();
                        let mut cp_is_leader: Option<bool> = None;
                        if let Some(cp) = self.cp() {
                            if let Ok(agent_rec) = cp.get_agent(agent_id).await {
                                cp_is_leader = Some(agent_rec.is_leader);
                                if let Some(hsid) = agent_rec.host_session_id {
                                    persisted_sid = hsid;
                                }
                                if let Some(snap_raw) = agent_rec.recovery_snapshot_json {
                                    if let Ok(parsed) =
                                        serde_json::from_str::<RecoverySnapshot>(&snap_raw)
                                    {
                                        persisted_ext = parsed.external_session_id;
                                        task_desc = parsed.task_description;
                                        if recent_tools.is_empty() {
                                            recent_tools = parsed.recent_tools;
                                        }
                                    }
                                }
                            }
                        }
                        if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                            || self.is_project_aborted(&slot.project_name)
                        {
                            self.abort_superseded_host_recovery(agent_id, &new_handle)
                                .await;
                            return;
                        }
                        let snap = self
                            .build_recovery_snapshot(
                                agent_id,
                                HostRole::Captain,
                                None,
                                &persisted_sid,
                                persisted_ext.clone(),
                                &task_desc,
                                recent_tools,
                                attempt,
                                &reason,
                            )
                            .await;
                        if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                            || self.is_project_aborted(&slot.project_name)
                        {
                            self.abort_superseded_host_recovery(agent_id, &new_handle)
                                .await;
                            return;
                        }
                        let is_multiplexed = new_handle
                            .mode
                            .read()
                            .ok()
                            .is_some_and(|m| *m == HostExecutionMode::Multiplexed);
                        if self.is_project_paused(&slot.project_name) && !is_multiplexed {
                            self.abort_superseded_host_recovery(agent_id, &new_handle)
                                .await;
                            if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                                || self.is_project_aborted(&slot.project_name)
                            {
                                return;
                            }
                            self.registry
                                .clear_captain_session_if_matching(agent_id, &new_handle);
                            if let Some(cp) = self.cp() {
                                self.reconcile_paused_host_runtime(
                                    &cp,
                                    agent_id,
                                    &slot.project_name,
                                    role,
                                    gen,
                                    &expected_handle,
                                    None,
                                    None,
                                    attempt,
                                    now,
                                    false,
                                )
                                .await;
                            }
                            if self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                                && !self.is_project_paused(&slot.project_name)
                                && !self.is_project_aborted(&slot.project_name)
                            {
                                continue;
                            }
                            return;
                        }
                        let paused_before_session = self.is_project_paused(&slot.project_name);
                        let mut recovery_turn_started = !paused_before_session;
                        if paused_before_session {
                            self.registry
                                .clear_captain_turn_active_if_matching(agent_id, &new_handle);
                        } else {
                            self.registry.set_captain_session_if_matching(
                                agent_id,
                                &new_handle,
                                None,
                                None,
                                true,
                                true,
                            );
                        }
                        let resume_prompt = if paused_before_session {
                            String::new()
                        } else {
                            Self::format_recovery_prompt(&snap)
                        };
                        let resume_res = match new_handle
                            .bounded_resume(
                                &persisted_sid,
                                persisted_ext.as_deref(),
                                &resume_prompt,
                            )
                            .await
                        {
                            Ok(s) => Ok(s),
                            Err(error) if !transport::unsent(&error) => Err(error),
                            Err(_) => {
                                if !self.is_host_recovery_current(
                                    agent_id,
                                    role,
                                    gen,
                                    &expected_handle,
                                ) || self.is_project_aborted(&slot.project_name)
                                {
                                    self.abort_superseded_host_recovery(agent_id, &new_handle)
                                        .await;
                                    return;
                                }
                                let paused_before_cold = self.is_project_paused(&slot.project_name);
                                if paused_before_cold && !is_multiplexed {
                                    self.abort_superseded_host_recovery(agent_id, &new_handle)
                                        .await;
                                    if !self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    ) || self.is_project_aborted(&slot.project_name)
                                    {
                                        return;
                                    }
                                    self.registry
                                        .clear_captain_session_if_matching(agent_id, &new_handle);
                                    if let Some(cp) = self.cp() {
                                        self.reconcile_paused_host_runtime(
                                            &cp,
                                            agent_id,
                                            &slot.project_name,
                                            role,
                                            gen,
                                            &expected_handle,
                                            None,
                                            None,
                                            attempt,
                                            now,
                                            false,
                                        )
                                        .await;
                                    }
                                    if self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    ) && !self.is_project_paused(&slot.project_name)
                                        && !self.is_project_aborted(&slot.project_name)
                                    {
                                        continue;
                                    }
                                    return;
                                }
                                recovery_turn_started = !paused_before_cold;
                                if paused_before_cold {
                                    self.registry.clear_captain_turn_active_if_matching(
                                        agent_id,
                                        &new_handle,
                                    );
                                } else {
                                    self.registry.set_captain_session_if_matching(
                                        agent_id,
                                        &new_handle,
                                        None,
                                        None,
                                        true,
                                        true,
                                    );
                                }
                                let cold_prompt = if paused_before_cold {
                                    String::new()
                                } else {
                                    Self::format_recovery_prompt(&snap)
                                };
                                let cold = SessionSpec {
                                    session_id: format!("cap-{agent_id}-host-{now}"),
                                    role: HostRole::Captain,
                                    subagent_role: None,
                                    effort: new_handle.config.effort.clone(),
                                    model: new_handle.config.model.clone(),
                                    system_prompt:
                                        LiveOrchestratorHooks::recovered_captain_system_prompt(
                                            &self.registry,
                                            &new_handle.config,
                                        ),
                                    initial_prompt: cold_prompt,
                                    working_dir: new_handle.config.working_dir.clone(),
                                    resume_from: persisted_ext,
                                };
                                new_handle.bounded_start(&cold).await
                            }
                        };
                        match resume_res {
                            Ok(sinfo) => {
                                if !self.is_host_recovery_current(
                                    agent_id,
                                    role,
                                    gen,
                                    &expected_handle,
                                ) || self.is_project_aborted(&slot.project_name)
                                {
                                    self.abort_superseded_host_recovery(agent_id, &new_handle)
                                        .await;
                                    return;
                                }
                                let live_is_leader =
                                    match self.registry.slot_state(agent_id).map(|s| s.is_leader) {
                                        Some(v) => v,
                                        None => {
                                            if let Some(cp) = self.cp() {
                                                let res = cp
                                                    .get_agent(agent_id)
                                                    .await
                                                    .map(|a| a.is_leader)
                                                    .unwrap_or_else(|_| {
                                                        cp_is_leader.unwrap_or(slot.is_leader)
                                                    });
                                                if !self.is_host_recovery_current(
                                                    agent_id,
                                                    role,
                                                    gen,
                                                    &expected_handle,
                                                ) || self.is_project_aborted(&slot.project_name)
                                                {
                                                    self.abort_superseded_host_recovery(
                                                        agent_id,
                                                        &new_handle,
                                                    )
                                                    .await;
                                                    return;
                                                }
                                                res
                                            } else {
                                                cp_is_leader.unwrap_or(slot.is_leader)
                                            }
                                        }
                                    };
                                let paused_at_commit = self.is_project_paused(&slot.project_name);
                                new_handle.record_external_session(
                                    &sinfo.session_id,
                                    sinfo.external_session_id.clone(),
                                );
                                let committed_turn_active =
                                    if paused_at_commit && !recovery_turn_started {
                                        self.registry.commit_paused_captain_session_if_matching(
                                            agent_id,
                                            &new_handle,
                                            sinfo.session_id.clone(),
                                            sinfo.external_session_id.clone(),
                                        )
                                    } else {
                                        self.registry.commit_captain_session_if_matching(
                                            agent_id,
                                            &new_handle,
                                            sinfo.session_id.clone(),
                                            sinfo.external_session_id.clone(),
                                        )
                                    };
                                let Some(turn_active) = committed_turn_active else {
                                    self.abort_superseded_host_recovery(agent_id, &new_handle)
                                        .await;
                                    return;
                                };
                                self.register_captain(
                                    agent_id,
                                    &slot.project_name,
                                    &sinfo.session_id,
                                    sinfo.external_session_id,
                                    &task_desc,
                                    live_is_leader,
                                );
                                let live_turn_active = turn_active
                                    && self
                                        .registry
                                        .slot_state(agent_id)
                                        .is_some_and(|s| s.captain_turn_active);
                                if !live_turn_active {
                                    self.set_captain_turn_active(agent_id, false, None);
                                }
                                if let Ok(mut guard) = self.captains.write() {
                                    if let Some(entry) = guard.get_mut(agent_id) {
                                        entry.recovery_attempts = attempt;
                                        entry.progress.resume(now);
                                    }
                                }
                                if let Ok(mut guard) = self.host_recovery_history.write() {
                                    guard.insert(
                                        (agent_id.to_owned(), HostRole::Captain),
                                        (attempt, now),
                                    );
                                }
                                if let Some(cp) = self.cp() {
                                    if self.is_project_paused(&slot.project_name) {
                                        self.reconcile_paused_host_runtime(
                                            &cp,
                                            agent_id,
                                            &slot.project_name,
                                            role,
                                            gen,
                                            &expected_handle,
                                            new_pid,
                                            Some(sinfo.session_id.clone()),
                                            attempt,
                                            now,
                                            recovery_turn_started,
                                        )
                                        .await;
                                        if !self.is_host_recovery_current(
                                            agent_id,
                                            role,
                                            gen,
                                            &expected_handle,
                                        ) || self.is_project_aborted(&slot.project_name)
                                            || self.is_project_paused(&slot.project_name)
                                        {
                                            return;
                                        }
                                    }
                                    let slot_turn_active = self
                                        .registry
                                        .slot_state(agent_id)
                                        .is_some_and(|s| s.captain_turn_active);
                                    if !slot_turn_active {
                                        self.set_captain_turn_active(agent_id, false, None);
                                    }
                                    let pre_db_turn_active = !self
                                        .is_project_paused(&slot.project_name)
                                        && slot_turn_active;
                                    let active_status = if pre_db_turn_active {
                                        "running"
                                    } else {
                                        "idle"
                                    };
                                    let _ = cp
                                        .update_agent_host_runtime_if_active(
                                            agent_id,
                                            Some(active_status),
                                            Some(new_pid),
                                            None,
                                            Some(Some(sinfo.session_id.clone())),
                                            Some(None),
                                            Some(i64::from(attempt)),
                                            None,
                                            Some(now),
                                        )
                                        .await;
                                    if !self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    ) || self.is_project_aborted(&slot.project_name)
                                    {
                                        self.abort_superseded_host_recovery(agent_id, &new_handle)
                                            .await;
                                        return;
                                    }
                                    if self.is_project_paused(&slot.project_name) {
                                        self.reconcile_paused_host_runtime(
                                            &cp,
                                            agent_id,
                                            &slot.project_name,
                                            role,
                                            gen,
                                            &expected_handle,
                                            new_pid,
                                            Some(sinfo.session_id.clone()),
                                            attempt,
                                            now,
                                            recovery_turn_started,
                                        )
                                        .await;
                                        if !self.is_host_recovery_current(
                                            agent_id,
                                            role,
                                            gen,
                                            &expected_handle,
                                        ) || self.is_project_aborted(&slot.project_name)
                                            || self.is_project_paused(&slot.project_name)
                                        {
                                            return;
                                        }
                                    }
                                    if pre_db_turn_active
                                        && self
                                            .registry
                                            .slot_state(agent_id)
                                            .is_some_and(|s| !s.captain_turn_active)
                                    {
                                        self.set_captain_turn_active(agent_id, false, None);
                                        if self.registry.slot_state(agent_id).is_some_and(|s| {
                                            !s.captain_turn_active
                                                && !s.paused
                                                && s.wakeup_queue.is_empty()
                                        }) {
                                            if let Ok(rec) = cp.get_agent(agent_id).await {
                                                if rec.lifecycle_status == "running"
                                                    && self.is_host_recovery_current(
                                                        agent_id,
                                                        role,
                                                        gen,
                                                        &expected_handle,
                                                    )
                                                    && !self.is_project_paused_or_aborted(
                                                        &slot.project_name,
                                                    )
                                                    && self
                                                        .registry
                                                        .slot_state(agent_id)
                                                        .is_some_and(|s| {
                                                            !s.captain_turn_active
                                                                && !s.paused
                                                                && s.wakeup_queue.is_empty()
                                                        })
                                                {
                                                    let _ = cp
                                                        .update_agent_host_runtime_if_active(
                                                            agent_id,
                                                            Some("idle"),
                                                            None,
                                                            None,
                                                            None,
                                                            None,
                                                            None,
                                                            None,
                                                            Some(now_ms()),
                                                        )
                                                        .await;
                                                }
                                            }
                                        }
                                    }
                                    if !self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    ) || self.is_project_aborted(&slot.project_name)
                                    {
                                        self.abort_superseded_host_recovery(agent_id, &new_handle)
                                            .await;
                                        return;
                                    }
                                    cp.event_bus().publish(
                                        &slot.project_name,
                                        "host_resumed",
                                        Some(agent_id.to_owned()),
                                        json!({
                                            "role": "captain",
                                            "pid": new_pid,
                                            "attempt": attempt,
                                        }),
                                    );
                                }
                                if !self.is_project_paused_or_aborted(&slot.project_name)
                                    && self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    )
                                {
                                    if let Some(next_prompt) =
                                        self.registry.claim_next_idle_captain_wakeup(agent_id)
                                    {
                                        let wd_arc = self.self_arc();
                                        let reg = self.registry.clone();
                                        let logs = self.logs.clone();
                                        let cp_opt = self.cp();
                                        let aid_owned = agent_id.to_owned();
                                        let h_clone = new_handle.clone();
                                        let sid_owned = sinfo.session_id;
                                        tokio::spawn(async move {
                                            deliver_claimed_or_queued_captain_prompts(
                                                &reg,
                                                &logs,
                                                wd_arc.as_ref(),
                                                cp_opt.as_ref(),
                                                &aid_owned,
                                                &h_clone,
                                                &sid_owned,
                                                Some(next_prompt),
                                                true,
                                            )
                                            .await;
                                        });
                                    }
                                }
                                return;
                            }
                            Err(err) => {
                                self.abort_superseded_host_recovery(agent_id, &new_handle)
                                    .await;
                                if !self.is_host_recovery_current(
                                    agent_id,
                                    role,
                                    gen,
                                    &expected_handle,
                                ) || self.is_project_aborted(&slot.project_name)
                                {
                                    return;
                                }
                                if self.is_project_paused(&slot.project_name) {
                                    self.registry
                                        .clear_captain_session_if_matching(agent_id, &new_handle);
                                    if let Some(cp) = self.cp() {
                                        let _ = cp
                                            .update_agent_host_runtime_if_paused(
                                                agent_id,
                                                &slot.project_name,
                                                None,
                                                Some(None),
                                                None,
                                                Some(None),
                                                Some(Some(format!(
                                                    "paused recovery session failed: {err}"
                                                ))),
                                                Some(i64::from(attempt)),
                                                None,
                                                Some(now),
                                            )
                                            .await;
                                    }
                                    if self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    ) && !self.is_project_paused(&slot.project_name)
                                        && !self.is_project_aborted(&slot.project_name)
                                    {
                                        self.logs.append_line(
                                            agent_id,
                                            &format!(
                                                "project '{}' resumed during paused captain recovery cleanup; continuing recovery immediately",
                                                slot.project_name
                                            ),
                                        );
                                        attempt += 1;
                                        continue;
                                    }
                                    return;
                                }
                                self.registry
                                    .clear_captain_turn_active_if_matching(agent_id, &new_handle);
                                self.logs.append_line(
                                    agent_id,
                                    &format!("respawned captain session failed: {err}"),
                                );
                                if !transport::unsent(&err) {
                                    uncertain = Some("session_recovery_requires_reconciliation");
                                    break;
                                }
                                attempt += 1;
                                continue;
                            }
                        }
                    } else {
                        if let Some(sub_mgr) = self.subagents() {
                            sub_mgr.spawn_subagent_event_listener(
                                agent_id,
                                new_handle.clone(),
                                self.subscribe_shutdown(),
                            );
                        }
                        if self.is_project_paused(&slot.project_name) {
                            if let Some(cp) = self.cp() {
                                self.reconcile_paused_host_runtime(
                                    &cp,
                                    agent_id,
                                    &slot.project_name,
                                    role,
                                    gen,
                                    &expected_handle,
                                    new_pid,
                                    None,
                                    attempt,
                                    now,
                                    false,
                                )
                                .await;
                            }
                            return;
                        }
                        let mut resumed_count = 0usize;
                        if let Some(cp) = self.cp() {
                            if let Ok(list) = cp.list_subagents(Some(agent_id), None, None).await {
                                if !self.is_host_recovery_current(
                                    agent_id,
                                    role,
                                    gen,
                                    &expected_handle,
                                ) || self.is_project_aborted(&slot.project_name)
                                {
                                    self.abort_superseded_host_recovery(agent_id, &new_handle)
                                        .await;
                                    return;
                                }
                                for sub in list {
                                    // Queued work belongs exclusively to the atomic dispatch
                                    // queue. A recorded host id may already have been sent.
                                    if sub.status != "running" {
                                        continue;
                                    }
                                    if !self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    ) || self.is_project_aborted(&slot.project_name)
                                    {
                                        self.abort_superseded_host_recovery(agent_id, &new_handle)
                                            .await;
                                        return;
                                    }
                                    if self.is_project_paused(&slot.project_name) {
                                        break;
                                    }
                                    let sub_role = SubagentRole::parse(&sub.role)
                                        .unwrap_or(SubagentRole::Worker);
                                    let sub_recent_tools: Vec<String> = self
                                        .subagent_sessions
                                        .read()
                                        .ok()
                                        .and_then(|g| {
                                            g.get(&sub.id)
                                                .map(|s| s.recent_tools.iter().cloned().collect())
                                        })
                                        .unwrap_or_default();
                                    let snap = self
                                        .build_recovery_snapshot(
                                            agent_id,
                                            HostRole::Subagent,
                                            Some(sub_role),
                                            &sub.id,
                                            sub.external_session_id.clone(),
                                            &sub.prompt,
                                            sub_recent_tools,
                                            attempt,
                                            &reason,
                                        )
                                        .await;
                                    if !self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    ) || self.is_project_aborted(&slot.project_name)
                                    {
                                        self.abort_superseded_host_recovery(agent_id, &new_handle)
                                            .await;
                                        return;
                                    }
                                    if self.is_project_paused(&slot.project_name) {
                                        break;
                                    }
                                    // Cancellation may have won during snapshot capture.
                                    if !cp.get_subagent(&sub.id).await.is_ok_and(|current| {
                                        current.status == "running"
                                            && current.host_session_id == sub.host_session_id
                                    }) {
                                        continue;
                                    }
                                    let prompt = Self::format_recovery_prompt(&snap);
                                    let r = match new_handle
                                        .bounded_resume(
                                            &sub.id,
                                            sub.external_session_id.as_deref(),
                                            &prompt,
                                        )
                                        .await
                                    {
                                        Ok(s) => Ok(s),
                                        Err(error) if !transport::unsent(&error) => Err(error),
                                        Err(_) => {
                                            if !self.is_host_recovery_current(
                                                agent_id,
                                                role,
                                                gen,
                                                &expected_handle,
                                            ) || self.is_project_aborted(&slot.project_name)
                                            {
                                                self.abort_superseded_host_recovery(
                                                    agent_id,
                                                    &new_handle,
                                                )
                                                .await;
                                                return;
                                            }
                                            if self.is_project_paused(&slot.project_name) {
                                                break;
                                            }
                                            let branch_name = self
                                                .registry
                                                .slot_state(agent_id)
                                                .map(|s| s.branch_name)
                                                .unwrap_or_else(|| format!("mpa/agent-{agent_id}"));
                                            let spec = SessionSpec {
                                                session_id: sub.id.clone(),
                                                role: HostRole::Subagent,
                                                subagent_role: Some(sub_role),
                                                effort: new_handle.config.sub_effort.clone(),
                                                model: sub.model.clone().or_else(|| {
                                                    new_handle.config.sub_model.clone()
                                                }),
                                                system_prompt: subagent_system_prompt(
                                                    sub_role,
                                                    &sub.project_name,
                                                    agent_id,
                                                    &new_handle.config.working_dir,
                                                    &branch_name,
                                                ),
                                                initial_prompt: prompt,
                                                working_dir: new_handle.config.working_dir.clone(),
                                                resume_from: sub.external_session_id.clone(),
                                            };
                                            new_handle.bounded_start(&spec).await
                                        }
                                    };
                                    if !self.is_host_recovery_current(
                                        agent_id,
                                        role,
                                        gen,
                                        &expected_handle,
                                    ) || self.is_project_aborted(&slot.project_name)
                                    {
                                        self.abort_superseded_host_recovery(agent_id, &new_handle)
                                            .await;
                                        return;
                                    }
                                    if r.is_err() {
                                        self.deregister_subagent(&sub.id);
                                        if let Some(mgr) = self.subagents() {
                                            mgr.remove_active(&sub.id);
                                        }
                                        let _ = new_handle.bounded_cancel(&sub.id).await;
                                        let _ = cp
                                            .update_subagent_runtime(
                                                &sub.id,
                                                Some("failed"),
                                                None,
                                                None,
                                                None,
                                                Some(Some(
                                                    "subagent_recovery_requires_reconciliation"
                                                        .into(),
                                                )),
                                                Some(now_ms()),
                                                Some(i64::from(attempt)),
                                                None,
                                            )
                                            .await;
                                        continue;
                                    }
                                    if let Ok(sinfo) = r {
                                        if let Ok(updated) = cp
                                            .update_subagent_runtime(
                                                &sub.id,
                                                Some("running"),
                                                Some(Some(sinfo.session_id.clone())),
                                                Some(sinfo.external_session_id.clone()),
                                                None,
                                                Some(None),
                                                Some(now_ms()),
                                                Some(i64::from(attempt)),
                                                None,
                                            )
                                            .await
                                        {
                                            if !self.is_host_recovery_current(
                                                agent_id,
                                                role,
                                                gen,
                                                &expected_handle,
                                            ) || self.is_project_aborted(&slot.project_name)
                                            {
                                                self.abort_superseded_host_recovery(
                                                    agent_id,
                                                    &new_handle,
                                                )
                                                .await;
                                                return;
                                            }
                                            if updated.status == "running" {
                                                resumed_count += 1;
                                                new_handle.record_external_session(
                                                    &sub.id,
                                                    sinfo.external_session_id.clone(),
                                                );
                                                self.register_subagent(
                                                    &sub.id,
                                                    agent_id,
                                                    &sub.project_name,
                                                    sub_role,
                                                    sub.model.clone(),
                                                    sinfo.external_session_id.clone(),
                                                    &sub.prompt,
                                                );
                                                if let Ok(latest) = cp.get_subagent(&sub.id).await {
                                                    if !self.is_host_recovery_current(
                                                        agent_id,
                                                        role,
                                                        gen,
                                                        &expected_handle,
                                                    ) || self
                                                        .is_project_aborted(&slot.project_name)
                                                    {
                                                        self.abort_superseded_host_recovery(
                                                            agent_id,
                                                            &new_handle,
                                                        )
                                                        .await;
                                                        return;
                                                    }
                                                    if latest.status != "running" {
                                                        self.deregister_subagent(&sub.id);
                                                        if let Some(sub_mgr) = self.subagents() {
                                                            sub_mgr.remove_active(&sub.id);
                                                        }
                                                        let _ = new_handle
                                                            .bounded_cancel(&sub.id)
                                                            .await;
                                                        if latest.status == "cancelled" {
                                                            if let Some(exec) = self.exec() {
                                                                let _ = exec
                                                                    .kill_jobs_for_subagent(&sub.id)
                                                                    .await;
                                                            }
                                                        }
                                                        resumed_count =
                                                            resumed_count.saturating_sub(1);
                                                    }
                                                }
                                            } else {
                                                self.deregister_subagent(&sub.id);
                                                if let Some(sub_mgr) = self.subagents() {
                                                    sub_mgr.remove_active(&sub.id);
                                                }
                                                let _ = new_handle.bounded_cancel(&sub.id).await;
                                                if updated.status == "cancelled" {
                                                    if let Some(exec) = self.exec() {
                                                        let _ = exec
                                                            .kill_jobs_for_subagent(&sub.id)
                                                            .await;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                                || self.is_project_aborted(&slot.project_name)
                            {
                                self.abort_superseded_host_recovery(agent_id, &new_handle)
                                    .await;
                                return;
                            }
                            if let Ok(mut guard) = self.host_recovery_history.write() {
                                guard.insert(
                                    (agent_id.to_owned(), HostRole::Subagent),
                                    (attempt, now),
                                );
                            }
                            if self.is_project_paused(&slot.project_name) {
                                self.reconcile_paused_host_runtime(
                                    &cp,
                                    agent_id,
                                    &slot.project_name,
                                    role,
                                    gen,
                                    &expected_handle,
                                    new_pid,
                                    None,
                                    attempt,
                                    now,
                                    false,
                                )
                                .await;
                                return;
                            }
                            let _ = cp
                                .update_agent_host_runtime_if_active(
                                    agent_id,
                                    None,
                                    None,
                                    Some(new_pid),
                                    None,
                                    None,
                                    None,
                                    None,
                                    Some(now),
                                )
                                .await;
                            if !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                                || self.is_project_aborted(&slot.project_name)
                            {
                                self.abort_superseded_host_recovery(agent_id, &new_handle)
                                    .await;
                                return;
                            }
                            if self.is_project_paused(&slot.project_name) {
                                self.reconcile_paused_host_runtime(
                                    &cp,
                                    agent_id,
                                    &slot.project_name,
                                    role,
                                    gen,
                                    &expected_handle,
                                    new_pid,
                                    None,
                                    attempt,
                                    now,
                                    false,
                                )
                                .await;
                                return;
                            }
                            cp.event_bus().publish(
                                &slot.project_name,
                                "host_resumed",
                                Some(agent_id.to_owned()),
                                json!({
                                    "role": "subagent",
                                    "pid": new_pid,
                                    "attempt": attempt,
                                    "resumed_subagents": resumed_count,
                                }),
                            );
                        } else if let Ok(mut guard) = self.host_recovery_history.write() {
                            guard.insert((agent_id.to_owned(), HostRole::Subagent), (attempt, now));
                        }
                        return;
                    }
                }
                Err(err) => {
                    let _ =
                        tokio::time::timeout(Duration::from_secs(15), new_host.stop_host()).await;
                    if let (Some(cp), Some(nonce)) = (self.cp(), new_cfg.session_nonce.as_deref()) {
                        let _ = cp.revoke_session_nonce(agent_id, nonce).await;
                    }
                    self.logs.append_line(
                        agent_id,
                        &format!(
                            "watchdog host respawn attempt {attempt} failed for {agent_id} role={}: {}",
                            role.as_str(),new_cfg.launch_error(&err)
                        ),
                    );
                    if new_host.is_alive() {
                        uncertain = Some("host_shutdown_requires_reconciliation");
                        break;
                    }
                    attempt += 1;
                }
            }
        }

        // Never present an ambiguous first attempt as a full retry streak.
        if self.is_project_paused_or_aborted(&initial_slot.project_name)
            || !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
        {
            return;
        }
        if role == HostRole::Captain {
            self.degrade_after(
                agent_id,
                &initial_slot.project_name,
                uncertain.unwrap_or(&reason),
                attempt.min(max_retries),
            )
            .await;
        } else {
            let err_msg = uncertain.map(str::to_owned).unwrap_or_else(|| {
                format!("subagent host exhausted {max_retries} respawn attempts: {reason}")
            });
            self.logs.append_line(agent_id, &err_msg);
            if let Some(cp) = self.cp() {
                let sub_mgr = self.subagents();
                if let Ok(list) = cp.list_subagents(Some(agent_id), None, None).await {
                    if self.is_project_paused_or_aborted(&initial_slot.project_name)
                        || !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                    {
                        return;
                    }
                    for sub in list {
                        if sub.status == "running" {
                            self.deregister_subagent(&sub.id);
                            if let Some(ref mgr) = sub_mgr {
                                mgr.remove_active(&sub.id);
                            }
                            if let Some(exec) = self.exec() {
                                let _ = exec.kill_jobs_for_subagent(&sub.id).await;
                            }
                            if let Ok(updated) = cp
                                .update_subagent_runtime(
                                    &sub.id,
                                    Some("failed"),
                                    None,
                                    None,
                                    None,
                                    Some(Some(err_msg.clone())),
                                    Some(now_ms()),
                                    Some(i64::from(attempt.min(max_retries))),
                                    None,
                                )
                                .await
                            {
                                if updated.status == "failed" {
                                    cp.event_bus().publish(
                                        &sub.project_name,
                                        "subagent_failed",
                                        Some(agent_id.to_owned()),
                                        json!({
                                            "subagent_id": sub.id,
                                            "status": "failed",
                                            "error": reason,
                                        }),
                                    );
                                }
                            }
                        }
                    }
                }
                if self.is_project_paused_or_aborted(&initial_slot.project_name)
                    || !self.is_host_recovery_current(agent_id, role, gen, &expected_handle)
                {
                    return;
                }
                let removed = self
                    .registry
                    .clear_subagent_host_if_matching(agent_id, &expected_handle);
                if let Ok(mut guard) = self.host_recovery_history.write() {
                    guard.remove(&(agent_id.to_owned(), HostRole::Subagent));
                }
                if self.is_host_recovery_gen_current(agent_id, role, gen)
                    && self.registry.slot_state(agent_id).is_some()
                    && self.registry.subagent_host(agent_id).is_none()
                    && !self.is_project_paused_or_aborted(&initial_slot.project_name)
                {
                    let _ = cp
                        .update_agent_host_runtime_if_active(
                            agent_id,
                            None,
                            None,
                            Some(None),
                            None,
                            Some(Some(err_msg.clone())),
                            None,
                            None,
                            None,
                        )
                        .await;
                    if self.is_host_recovery_gen_current(agent_id, role, gen)
                        && self.registry.slot_state(agent_id).is_some()
                        && self.registry.subagent_host(agent_id).is_none()
                        && !self.is_project_paused_or_aborted(&initial_slot.project_name)
                    {
                        cp.event_bus().publish(
                            &initial_slot.project_name,
                            "subagent_host_degraded",
                            Some(agent_id.to_owned()),
                            json!({
                                "severity": "high",
                                "agent_id": agent_id,
                                "role": "subagent",
                                "max_retries": max_retries,
                                "reason": err_msg,
                            }),
                        );
                    }
                }
                if let Some(h) = removed {
                    let _ = h.bounded_stop().await;
                }
            } else {
                if let Some(sub_mgr) = self.subagents() {
                    sub_mgr.cancel_for_agent(agent_id);
                } else if let Ok(mut guard) = self.subagent_sessions.write() {
                    guard.retain(|_, v| v.captain_id != agent_id);
                }
                if let Ok(mut guard) = self.host_recovery_history.write() {
                    guard.remove(&(agent_id.to_owned(), HostRole::Subagent));
                }
                if let Some(h) = self
                    .registry
                    .clear_subagent_host_if_matching(agent_id, &expected_handle)
                {
                    let _ = h.bounded_stop().await;
                }
            }
        }
    }

    pub async fn check_tick(&self) {
        let now = now_ms();
        let stale_ms = self.config.stale_timeout.as_millis() as i64;
        let throttle_ms = self.config.db_heartbeat_throttle.as_millis() as i64;

        let cap_snapshot: Vec<MonitoredCaptain> = self
            .captains
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();

        for cap in cap_snapshot {
            if self.is_project_paused_or_aborted(&cap.project_name) {
                continue;
            }
            if let Some(handle) = self.registry.captain_host(&cap.agent_id) {
                if !handle.host.is_alive() {
                    self.notify_host_exited(
                        &cap.agent_id,
                        HostRole::Captain,
                        None,
                        Some("captain host !is_alive() detected by watchdog".into()),
                    )
                    .await;
                    continue;
                }
            }
            if let Some(sub_handle) = self.registry.subagent_host(&cap.agent_id) {
                if !sub_handle.host.is_alive() {
                    self.notify_host_exited(
                        &cap.agent_id,
                        HostRole::Subagent,
                        None,
                        Some("subagent host !is_alive() detected by watchdog".into()),
                    )
                    .await;
                }
            }

            let mut output = None;
            if let Some(exec) = self.exec() {
                if let Some((exec_ms, key)) = exec.active_output(&cap.agent_id, None) {
                    output = Some((exec_ms.min(now), key));
                    if exec_ms > cap.last_heartbeat_ms {
                        let mut should_flush = false;
                        if let Ok(mut guard) = self.captains.write() {
                            if let Some(entry) = guard.get_mut(&cap.agent_id) {
                                entry.last_heartbeat_ms = exec_ms;
                                if now.saturating_sub(entry.last_db_heartbeat_ms) >= throttle_ms {
                                    entry.last_db_heartbeat_ms = now;
                                    should_flush = true;
                                }
                            }
                        }
                        if should_flush {
                            if let Some(cp) = self.cp() {
                                let _ = cp.touch_heartbeat(&cap.agent_id, Some(exec_ms)).await;
                            }
                        }
                    }
                }
            }

            if !cap.turn_active || cap.recovering {
                continue;
            }
            let sample = cap
                .progress
                .sample(
                    now,
                    stale_ms,
                    self.exec(),
                    &cap.agent_id,
                    None,
                    cap.host_handle.as_ref(),
                )
                .await;
            let claimed = {
                let mut guard = self.captains.write().unwrap_or_else(|e| e.into_inner());
                guard.get_mut(&cap.agent_id).and_then(|entry| {
                    if entry.recovering || !entry.turn_active || entry.session_id != cap.session_id
                    {
                        return None;
                    }
                    if let Some((at, key)) = output {
                        if entry.progress.exec(at, key) {
                            entry.recovery_attempts = 0;
                            self.verified_progress(&cap.agent_id, HostRole::Captain);
                        }
                    }
                    entry.progress.sampled(now,stale_ms,sample);
                    match entry.progress.assess(now, stale_ms) {
                        State::Probe => {
                            self.logs.append_line(
                                &cap.agent_id,
                                "watchdog: captain is alive, waiting for verified progress",
                            );
                            None
                        }
                        State::CommandReview => {
                            self.logs.append_line(&cap.agent_id,"watchdog: active command without a new checkpoint, review the current captain task");
                            None
                        }
                        State::Stalled => {
                            entry.recovering = true;
                            Some(entry.clone())
                        }
                        _ => None,
                    }
                })
            };
            if let Some(cap) = claimed {
                self.spawn_captain_session_recovery(
                    cap,
                    "captain session stalled after probe; check saved evidence".into(),
                );
            }
        }

        let sub_snapshot: Vec<MonitoredSubagent> = self
            .subagent_sessions
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();

        for sub in sub_snapshot {
            if self.is_project_paused_or_aborted(&sub.project_name) {
                continue;
            }
            if let Some(handle) = self.registry.subagent_host(&sub.captain_id) {
                if !handle.host.is_alive() {
                    self.notify_host_exited(
                        &sub.captain_id,
                        HostRole::Subagent,
                        None,
                        Some("subagent host !is_alive() detected by watchdog".into()),
                    )
                    .await;
                    continue;
                }
            }

            let mut output = None;
            if let Some(exec) = self.exec() {
                if let Some((exec_ms, key)) =
                    exec.active_output(&sub.captain_id, Some(&sub.subagent_id))
                {
                    output = Some((exec_ms.min(now), key));
                    if exec_ms > sub.last_heartbeat_ms {
                        let mut should_flush = false;
                        if let Ok(mut guard) = self.subagent_sessions.write() {
                            if let Some(entry) = guard.get_mut(&sub.subagent_id) {
                                entry.last_heartbeat_ms = exec_ms;
                                if now.saturating_sub(entry.last_db_heartbeat_ms) >= throttle_ms {
                                    entry.last_db_heartbeat_ms = now;
                                    should_flush = true;
                                }
                            }
                        }
                        if should_flush {
                            if let Some(cp) = self.cp() {
                                let _ = cp
                                    .update_subagent_runtime(
                                        &sub.subagent_id,
                                        None,
                                        None,
                                        None,
                                        None,
                                        None,
                                        Some(exec_ms),
                                        None,
                                        None,
                                    )
                                    .await;
                                let _ = cp.touch_heartbeat(&sub.captain_id, Some(exec_ms)).await;
                            }
                        }
                    }
                }
            }

            if sub.recovering {
                continue;
            }
            let sample = sub
                .progress
                .sample(
                    now,
                    stale_ms,
                    self.exec(),
                    &sub.captain_id,
                    Some(&sub.subagent_id),
                    sub.host_handle.as_ref(),
                )
                .await;
            let claimed = {
                let mut guard = self
                    .subagent_sessions
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                guard.get_mut(&sub.subagent_id).and_then(|entry| {
                    if entry.recovering || entry.captain_id != sub.captain_id {
                        return None;
                    }
                    if let Some((at, key)) = output {
                        if entry.progress.exec(at, key) {
                            entry.recovery_attempts = 0;
                            self.verified_progress(&sub.captain_id, HostRole::Subagent);
                        }
                    }
                    entry.progress.sampled(now,stale_ms,sample);
                    match entry.progress.assess(now, stale_ms) {
                        State::Probe => {
                            self.logs.append_line(
                                &sub.captain_id,
                                &format!(
                                    "watchdog: subagent {} is alive, waiting for verified progress",
                                    sub.subagent_id
                                ),
                            );
                            None
                        }
                        State::CommandReview => {
                            self.logs.append_line(&sub.captain_id,&format!("watchdog: active command without a new checkpoint, review subagent {}",sub.subagent_id));
                            None
                        }
                        State::Stalled => {
                            entry.recovering = true;
                            Some(entry.clone())
                        }
                        _ => None,
                    }
                })
            };
            if let Some(sub) = claimed {
                self.spawn_subagent_session_recovery(
                    sub,
                    "subagent session stalled after probe; check saved evidence".into(),
                );
            }
        }
    }

    pub async fn run_loop(self: Arc<Self>, mut shutdown_rx: watch::Receiver<bool>) {
        let _ = self.self_arc.set(Arc::downgrade(&self));
        if let Ok(mut guard) = self.fallback_shutdown_rx.write() {
            *guard = Some(shutdown_rx.clone());
        }
        let mut interval = tokio::time::interval(self.config.tick_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    self.check_tick().await;
                }
            }
        }
    }
}
