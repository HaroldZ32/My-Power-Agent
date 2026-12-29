use agent_channel::admin::{load_or_create_admin_token, serve_http_with_control};
use agent_channel::admin_client::AdminClient;
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, HireAgentRequest, WorkerJob, WorkerOp, WorkerReply,
};
use agent_channel::memory::service::MemoryService;
use agent_channel::orchestrator::exec::{
    has_live_pgid_member, BashStartRequest, ControlPlaneExecHook, ExecManager,
};
use agent_channel::orchestrator::git::{repo_git_log, GitSyncAction};
use agent_channel::orchestrator::host::{
    HarnessHost, HostCapabilities, HostConfig, HostError, HostEvent, HostExecutionMode, HostFuture,
    HostRole, HostStartInfo, LiveOrchestratorHooks, SessionSpec, SessionStartInfo,
};
use agent_channel::orchestrator::watchdog::WatchdogConfig;
use agent_channel::orchestrator::{
    HarnessKind, ManagedPaths, OrchestratorHooks, OrchestratorState,
};
use agent_channel::store::{Error as StoreError, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};

static SEQ: AtomicU32 = AtomicU32::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "mpa-xharness-{label}-{}-{nanos:x}-{seq:x}",
            std::process::id()
        ));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();
        Self { root }
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    fn memory_dir(&self) -> PathBuf {
        self.root.join("memory")
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    fn repo_dir(&self) -> PathBuf {
        self.root.join("zzz-repo")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test User"]);
    fs::write(dir.join("README.md"), "# ZZZ Repo\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "initial commit"]);
}

fn commit_in_repo(dir: &Path, file: &str, content: &str, msg: &str) {
    fs::write(dir.join(file), content).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["add", file]);
    run(&[
        "-c",
        "user.name=Agent Tester",
        "-c",
        "user.email=agent@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-m",
        msg,
    ]);
}

#[derive(Clone)]
struct ResumeGate {
    target_kind: Option<HarnessKind>,
    target_role: Option<HostRole>,
    entered_tx: watch::Sender<usize>,
    release_rx: watch::Receiver<bool>,
}

impl ResumeGate {
    fn new(
        target_kind: Option<HarnessKind>,
        target_role: Option<HostRole>,
    ) -> (Self, watch::Receiver<usize>, watch::Sender<bool>) {
        let (entered_tx, entered_rx) = watch::channel(0usize);
        let (release_tx, release_rx) = watch::channel(false);
        (
            Self {
                target_kind,
                target_role,
                entered_tx,
                release_rx,
            },
            entered_rx,
            release_tx,
        )
    }

    fn matches(&self, kind: HarnessKind, role: Option<HostRole>) -> bool {
        self.target_kind.is_none_or(|k| k == kind)
            && self.target_role.is_none_or(|r| Some(r) == role)
    }
}

#[derive(Default)]
struct MockBehavior {
    fail_start_host_for: Option<HarnessKind>,
    fail_start_host_role: Option<HostRole>,
    fail_start_session: bool,
    fail_resume_session: bool,
    auto_complete_initial: bool,
    auto_complete_prompts: bool,
    reject_concurrent_turns: bool,
    host_mode: Option<HostExecutionMode>,
    spawn_real_sleep_child: bool,
    start_host_delay_ms: Option<u64>,
    resume_gate: Option<ResumeGate>,
    start_session_gate: Option<ResumeGate>,
    send_prompt_gate: Option<ResumeGate>,
}

type ResumedCallRecord = (HarnessKind, String, Option<String>, String);
type SendPromptCallRecord = (HarnessKind, String, String, Result<(), String>);

#[derive(Clone)]
struct MockHostController {
    started_configs: Arc<StdMutex<Vec<HostConfig>>>,
    start_host_attempts: Arc<StdMutex<Vec<(HarnessKind, HostRole)>>>,
    started_sessions: Arc<StdMutex<Vec<(HarnessKind, SessionSpec)>>>,
    resumed_calls: Arc<StdMutex<Vec<ResumedCallRecord>>>,
    send_prompt_calls: Arc<StdMutex<Vec<SendPromptCallRecord>>>,
    cancelled_sessions: Arc<StdMutex<Vec<String>>>,
    stopped_hosts: Arc<StdMutex<Vec<(HarnessKind, HostRole, u32)>>>,
    behavior: Arc<StdMutex<MockBehavior>>,
    hosts: Arc<StdMutex<Vec<Arc<MockHarnessHost>>>>,
}

impl MockHostController {
    fn new() -> Self {
        Self {
            started_configs: Arc::new(StdMutex::new(Vec::new())),
            start_host_attempts: Arc::new(StdMutex::new(Vec::new())),
            started_sessions: Arc::new(StdMutex::new(Vec::new())),
            resumed_calls: Arc::new(StdMutex::new(Vec::new())),
            send_prompt_calls: Arc::new(StdMutex::new(Vec::new())),
            cancelled_sessions: Arc::new(StdMutex::new(Vec::new())),
            stopped_hosts: Arc::new(StdMutex::new(Vec::new())),
            behavior: Arc::new(StdMutex::new(MockBehavior::default())),
            hosts: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    fn subagent_start_host_calls(&self) -> usize {
        self.start_host_attempts
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| *r == HostRole::Subagent)
            .count()
    }

    fn builder(
        &self,
        kind: HarnessKind,
    ) -> Arc<dyn Fn(HostRole) -> Arc<dyn HarnessHost> + Send + Sync> {
        let ctrl = self.clone();
        Arc::new(move |role| {
            let pid_base = if role == HostRole::Captain {
                70_000
            } else {
                80_000
            };
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let h = Arc::new(MockHarnessHost::new(kind, pid_base + seq, ctrl.clone()));
            ctrl.hosts.lock().unwrap().push(h.clone());
            h
        })
    }

    fn register_all(&self, hooks: &LiveOrchestratorHooks) {
        for kind in [
            HarnessKind::Codex,
            HarnessKind::Agy,
            HarnessKind::Pi,
            HarnessKind::Dsh,
        ] {
            hooks.register_host_override(kind, self.builder(kind));
        }
    }

    fn latest_alive_host(&self, kind: HarnessKind, role: HostRole) -> Option<Arc<MockHarnessHost>> {
        self.hosts
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|h| h.kind == kind && h.last_role() == Some(role) && h.is_alive())
            .cloned()
    }
}

struct MockHarnessHost {
    kind: HarnessKind,
    mock_pid: u32,
    real_pid: StdMutex<Option<u32>>,
    ctrl: MockHostController,
    events: broadcast::Sender<HostEvent>,
    alive: AtomicBool,
    last_role: StdMutex<Option<HostRole>>,
    initialized_sessions: StdMutex<BTreeSet<String>>,
    in_flight_turns: Arc<AtomicU32>,
    max_concurrent_turns: AtomicU32,
}

impl MockHarnessHost {
    fn new(kind: HarnessKind, mock_pid: u32, ctrl: MockHostController) -> Self {
        let (events, _) = broadcast::channel(512);
        Self {
            kind,
            mock_pid,
            real_pid: StdMutex::new(None),
            ctrl,
            events,
            alive: AtomicBool::new(false),
            last_role: StdMutex::new(None),
            initialized_sessions: StdMutex::new(BTreeSet::new()),
            in_flight_turns: Arc::new(AtomicU32::new(0)),
            max_concurrent_turns: AtomicU32::new(0),
        }
    }

    fn last_role(&self) -> Option<HostRole> {
        *self.last_role.lock().unwrap()
    }

    fn in_flight_turns(&self) -> u32 {
        self.in_flight_turns.load(Ordering::SeqCst)
    }

    fn max_concurrent_turns(&self) -> u32 {
        self.max_concurrent_turns.load(Ordering::SeqCst)
    }

    fn begin_turn(&self) -> Result<(), HostError> {
        let prev = self.in_flight_turns.fetch_add(1, Ordering::SeqCst);
        let cur = prev + 1;
        let _ = self.max_concurrent_turns.fetch_max(cur, Ordering::SeqCst);
        if prev > 0 && self.ctrl.behavior.lock().unwrap().reject_concurrent_turns {
            self.end_turn();
            return Err(HostError::ExecutionFailed(format!(
                "concurrent turn overlap on mock host pid={} (in_flight={cur})",
                self.mock_pid
            )));
        }
        Ok(())
    }

    fn end_turn(&self) {
        let _ = self
            .in_flight_turns
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                Some(v.saturating_sub(1))
            });
    }

    fn emit(&self, ev: HostEvent) {
        if matches!(ev, HostEvent::Completed { .. } | HostEvent::Failed { .. }) {
            self.end_turn();
        }
        let _ = self.events.send(ev);
    }

    fn simulate_crash(&self, code: Option<i32>, err: Option<&str>) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.events.send(HostEvent::HostExited {
            code,
            error: err.map(str::to_owned),
        });
    }
}

impl Drop for MockHarnessHost {
    fn drop(&mut self) {
        if let Some(pid) = *self.real_pid.lock().unwrap() {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
                libc::kill(pid as i32, libc::SIGKILL);
            }
        }
    }
}

impl HarnessHost for MockHarnessHost {
    fn kind(&self) -> HarnessKind {
        self.kind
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
            self.ctrl
                .start_host_attempts
                .lock()
                .unwrap()
                .push((self.kind, config.role));
            let (fail_for, fail_role, delay_ms, spawn_real) = {
                let b = self.ctrl.behavior.lock().unwrap();
                (
                    b.fail_start_host_for,
                    b.fail_start_host_role,
                    b.start_host_delay_ms,
                    b.spawn_real_sleep_child,
                )
            };
            if let Some(ms) = delay_ms {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            if fail_for == Some(self.kind) || fail_role == Some(config.role) {
                return Err(HostError::SpawnFailed(format!(
                    "injected start_host failure for {} role={}",
                    self.kind.as_str(),
                    config.role.as_str()
                )));
            }
            *self.last_role.lock().unwrap() = Some(config.role);
            self.ctrl
                .started_configs
                .lock()
                .unwrap()
                .push(config.clone());
            self.alive.store(true, Ordering::SeqCst);

            let reported_pid = if spawn_real {
                let mut cmd = tokio::process::Command::new("sleep");
                cmd.arg("60")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .process_group(0);
                let mut child = cmd
                    .spawn()
                    .map_err(|e| HostError::SpawnFailed(format!("sleep spawn failed: {e}")))?;
                let pid = child.id().expect("sleep child pid");
                *self.real_pid.lock().unwrap() = Some(pid);
                let ev_tx = self.events.clone();
                let alive_flag = &self.alive as *const AtomicBool as usize;
                // Wait in background for OS exit/SIGKILL and emit HostExited.
                // Note: MockHarnessHost is held in Arc by HostRegistry/controller until after test shutdown.
                let self_weak_pid = pid;
                tokio::spawn(async move {
                    let status = child.wait().await;
                    let _ = self_weak_pid;
                    let _ = alive_flag;
                    let code = status.as_ref().ok().and_then(|s| s.code());
                    let err = match status {
                        Ok(s) if s.success() => None,
                        Ok(s) => Some(format!("subprocess exited: {s}")),
                        Err(e) => Some(format!("subprocess wait error: {e}")),
                    };
                    let _ = ev_tx.send(HostEvent::HostExited { code, error: err });
                });
                pid
            } else {
                self.mock_pid
            };

            let host_mode = self
                .ctrl
                .behavior
                .lock()
                .unwrap()
                .host_mode
                .unwrap_or(HostExecutionMode::Multiplexed);
            Ok(HostStartInfo {
                pid: Some(reported_pid),
                mode: host_mode,
            })
        })
    }

    fn start_session<'a>(&'a self, spec: &'a SessionSpec) -> HostFuture<'a, SessionStartInfo> {
        Box::pin(async move {
            if !self.alive.load(Ordering::SeqCst) {
                return Err(HostError::HostStopped("mock host not alive".into()));
            }
            let (fail_ss, auto_complete, auto_complete_prompts) = {
                let b = self.ctrl.behavior.lock().unwrap();
                (
                    b.fail_start_session,
                    b.auto_complete_initial,
                    b.auto_complete_prompts,
                )
            };
            if fail_ss {
                return Err(HostError::ExecutionFailed(
                    "injected start_session failure".into(),
                ));
            }
            let gate = {
                let b = self.ctrl.behavior.lock().unwrap();
                b.start_session_gate.clone()
            };
            if let Some(mut g) = gate {
                if g.matches(self.kind, self.last_role()) {
                    g.entered_tx.send_modify(|n| *n += 1);
                    let _ = tokio::time::timeout(
                        Duration::from_secs(10),
                        g.release_rx.wait_for(|v| *v),
                    )
                    .await;
                }
            }
            self.initialized_sessions
                .lock()
                .unwrap()
                .insert(spec.session_id.clone());
            self.ctrl
                .started_sessions
                .lock()
                .unwrap()
                .push((self.kind, spec.clone()));
            let ext_id = format!("ext-{}-{}", self.kind.as_str(), spec.session_id);
            if !spec.initial_prompt.trim().is_empty() || auto_complete {
                self.begin_turn()?;
            }
            if auto_complete || (auto_complete_prompts && !spec.initial_prompt.trim().is_empty()) {
                let ev_tx = self.events.clone();
                let in_flight = Arc::clone(&self.in_flight_turns);
                let sid = spec.session_id.clone();
                let ext = ext_id.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = in_flight.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                        Some(v.saturating_sub(1))
                    });
                    let _ = ev_tx.send(HostEvent::Completed {
                        session_id: sid,
                        output: "initial completed".into(),
                        external_session_id: Some(ext),
                    });
                });
            }
            Ok(SessionStartInfo {
                session_id: spec.session_id.clone(),
                external_session_id: Some(ext_id),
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
            if !self.alive.load(Ordering::SeqCst) {
                return Err(HostError::HostStopped("mock host not alive".into()));
            }
            let gate = {
                let b = self.ctrl.behavior.lock().unwrap();
                b.resume_gate.clone()
            };
            if let Some(mut g) = gate {
                if g.matches(self.kind, self.last_role()) {
                    g.entered_tx.send_modify(|n| *n += 1);
                    let _ = tokio::time::timeout(
                        Duration::from_secs(10),
                        g.release_rx.wait_for(|v| *v),
                    )
                    .await;
                }
            }
            self.ctrl.resumed_calls.lock().unwrap().push((
                self.kind,
                session_id.to_owned(),
                external_id.map(str::to_owned),
                prompt.to_owned(),
            ));
            let (fail_rs, auto_complete_prompts) = {
                let b = self.ctrl.behavior.lock().unwrap();
                (b.fail_resume_session, b.auto_complete_prompts)
            };
            if fail_rs {
                // This branch runs before the mock creates or prompts a session.
                // Indeterminate sends must take the separate V22 recovery path.
                return Err(HostError::SessionNotFound("injected absent session".into()));
            }
            self.initialized_sessions
                .lock()
                .unwrap()
                .insert(session_id.to_owned());
            if !prompt.trim().is_empty() {
                self.begin_turn()?;
            }
            if auto_complete_prompts && !prompt.trim().is_empty() {
                let ev_tx = self.events.clone();
                let in_flight = Arc::clone(&self.in_flight_turns);
                let sid = session_id.to_owned();
                let ext = external_id.map(str::to_owned);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = in_flight.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                        Some(v.saturating_sub(1))
                    });
                    let _ = ev_tx.send(HostEvent::Completed {
                        session_id: sid,
                        output: "resumed completed".into(),
                        external_session_id: ext,
                    });
                });
            }
            Ok(SessionStartInfo {
                session_id: session_id.to_owned(),
                external_session_id: external_id.map(str::to_owned),
            })
        })
    }

    fn send_prompt<'a>(&'a self, session_id: &'a str, prompt: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            if !self.alive.load(Ordering::SeqCst) {
                let msg = "mock host not alive".to_owned();
                self.ctrl.send_prompt_calls.lock().unwrap().push((
                    self.kind,
                    session_id.to_owned(),
                    prompt.to_owned(),
                    Err(msg.clone()),
                ));
                return Err(HostError::HostStopped(msg));
            }
            let gate = {
                let b = self.ctrl.behavior.lock().unwrap();
                b.send_prompt_gate.clone()
            };
            if let Some(mut g) = gate {
                if g.matches(self.kind, self.last_role()) {
                    g.entered_tx.send_modify(|n| *n += 1);
                    let _ = tokio::time::timeout(
                        Duration::from_secs(10),
                        g.release_rx.wait_for(|v| *v),
                    )
                    .await;
                }
            }
            if !self.alive.load(Ordering::SeqCst) {
                let msg = "mock host not alive".to_owned();
                self.ctrl.send_prompt_calls.lock().unwrap().push((
                    self.kind,
                    session_id.to_owned(),
                    prompt.to_owned(),
                    Err(msg.clone()),
                ));
                return Err(HostError::HostStopped(msg));
            }
            if !self
                .initialized_sessions
                .lock()
                .unwrap()
                .contains(session_id)
            {
                let msg = format!(
                    "session '{session_id}' not found on host pid={}",
                    self.mock_pid
                );
                self.ctrl.send_prompt_calls.lock().unwrap().push((
                    self.kind,
                    session_id.to_owned(),
                    prompt.to_owned(),
                    Err(msg.clone()),
                ));
                return Err(HostError::SessionNotFound(msg));
            }
            if let Err(err) = self.begin_turn() {
                self.ctrl.send_prompt_calls.lock().unwrap().push((
                    self.kind,
                    session_id.to_owned(),
                    prompt.to_owned(),
                    Err(err.to_string()),
                ));
                return Err(err);
            }
            self.ctrl.send_prompt_calls.lock().unwrap().push((
                self.kind,
                session_id.to_owned(),
                prompt.to_owned(),
                Ok(()),
            ));
            if self.ctrl.behavior.lock().unwrap().auto_complete_prompts {
                let ev_tx = self.events.clone();
                let in_flight = Arc::clone(&self.in_flight_turns);
                let sid = session_id.to_owned();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = in_flight.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                        Some(v.saturating_sub(1))
                    });
                    let _ = ev_tx.send(HostEvent::Completed {
                        session_id: sid,
                        output: "prompt completed".into(),
                        external_session_id: None,
                    });
                });
            }
            Ok(())
        })
    }

    fn cancel_session<'a>(&'a self, session_id: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.ctrl
                .cancelled_sessions
                .lock()
                .unwrap()
                .push(session_id.to_owned());
            Ok(())
        })
    }

    fn stop_host<'a>(&'a self) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.alive.store(false, Ordering::SeqCst);
            if let Some(pid) = self.real_pid.lock().unwrap().take() {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                    libc::kill(pid as i32, libc::SIGKILL);
                }
            }
            let role = self.last_role().unwrap_or(HostRole::Captain);
            self.ctrl
                .stopped_hosts
                .lock()
                .unwrap()
                .push((self.kind, role, self.mock_pid));
            Ok(())
        })
    }

    fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.events.subscribe()
    }

    fn is_alive(&self) -> bool {
        let real_pid = *self.real_pid.lock().unwrap();
        if let Some(pid) = real_pid {
            let alive = unsafe { libc::kill(pid as i32, 0) == 0 };
            if !alive {
                self.alive.store(false, Ordering::SeqCst);
            }
            return alive;
        }
        self.alive.load(Ordering::SeqCst)
    }

    fn pid(&self) -> Option<u32> {
        let real_pid = *self.real_pid.lock().unwrap();
        if let Some(pid) = real_pid {
            if self.is_alive() {
                return Some(pid);
            }
            return None;
        }
        if self.is_alive() {
            Some(self.mock_pid)
        } else {
            None
        }
    }
}

struct RuntimeTestHarness {
    ws: TempWorkspace,
    cp: ControlPlaneHandle,
    hooks: Arc<LiveOrchestratorHooks>,
    exec: Arc<ExecManager>,
    http_client: Option<AdminClient>,
    shutdown_tx: watch::Sender<bool>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    admin_task: Option<tokio::task::JoinHandle<()>>,
    jobs_tx: mpsc::Sender<WorkerJob>,
}

impl RuntimeTestHarness {
    async fn start(label: &str, watchdog_cfg: WatchdogConfig, with_http: bool) -> Self {
        let ws = TempWorkspace::new(label);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(ws.state_dir())
            .unwrap();
        let store =
            Store::open(&ws.state_dir().join("mailbox.sqlite3"), 64, BTreeSet::new()).unwrap();
        let memory =
            MemoryService::open(&ws.state_dir(), Some(ws.memory_dir()), BTreeSet::new()).unwrap();
        let roster = Arc::new(std::sync::RwLock::new(BTreeMap::new()));
        let events: Events = Arc::new(std::sync::RwLock::new(BTreeMap::new()));
        let event_bus = EventBus::new(1024);
        let paths = ManagedPaths::resolve(&ws.state_dir(), Some(&ws.data_dir()));
        let hooks = LiveOrchestratorHooks::with_config(
            paths.clone(),
            Arc::new(agent_channel::orchestrator::host::DefaultHostFactory::new()),
            watchdog_cfg,
        );
        let orchestrator = Arc::new(OrchestratorState::with_hooks(paths, hooks.clone()));
        let (jobs_tx, mut rx) = mpsc::channel::<WorkerJob>(256);
        let cp = ControlPlaneHandle::new(
            ws.state_dir(),
            jobs_tx.clone(),
            roster,
            events.clone(),
            event_bus.clone(),
            memory.clone(),
            orchestrator,
        );

        let worker_events = events.clone();
        let worker_eb = event_bus.clone();
        let worker_thread = std::thread::spawn(move || {
            let mut store = store;
            while let Some(job) = rx.blocking_recv() {
                let reply = match job.kind {
                    WorkerOp::Channel { agent, request } => {
                        match store.execute_with_events(&agent, &request) {
                            Ok((val, wake, store_events)) => {
                                if let Some((kind, targets)) = wake {
                                    if let Ok(g) = worker_events.read() {
                                        for t in targets {
                                            if let Some(w) = g.get(&t) {
                                                w[kind as usize].send_replace(());
                                            }
                                        }
                                    }
                                }
                                for ev in store_events {
                                    worker_eb.publish_store_event(ev);
                                }
                                let mut out = val;
                                out["ok"] = true.into();
                                WorkerReply::Channel(out)
                            }
                            Err(
                                StoreError::Request(c)
                                | StoreError::Conflict(c)
                                | StoreError::NotFound(c),
                            ) => WorkerReply::Channel(json!({"ok": false, "error": c})),
                            Err(StoreError::Storage(e)) => {
                                WorkerReply::Channel(json!({"ok": false, "error": e.to_string()}))
                            }
                        }
                    }
                    WorkerOp::Control(cmd) => match store.execute_control(cmd) {
                        Ok(outcome) => {
                            if let Some((kind, targets)) = outcome.wake {
                                if let Ok(g) = worker_events.read() {
                                    for t in targets {
                                        if let Some(w) = g.get(&t) {
                                            w[kind as usize].send_replace(());
                                        }
                                    }
                                }
                            }
                            for ev in outcome.events {
                                worker_eb.publish_store_event(ev);
                            }
                            WorkerReply::Control(Ok(outcome.value))
                        }
                        Err(err) => WorkerReply::Control(Err(err)),
                    },
                };
                let _ = job.response.send(reply);
            }
        });

        let exec = Arc::new(ExecManager::with_hook(Arc::new(ControlPlaneExecHook::new(
            cp.clone(),
        ))));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        cp.attach_exec_manager(exec.clone());
        cp.start_runtime(shutdown_rx.clone());

        let (http_client, admin_task) = if with_http {
            let token = load_or_create_admin_token(&ws.state_dir()).unwrap();
            let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = tcp.local_addr().unwrap();
            let cp_clone = cp.clone();
            let eb_clone = event_bus.clone();
            let rx_clone = shutdown_rx.clone();
            let task_token = token.clone();
            let task = tokio::spawn(async move {
                let _ = serve_http_with_control(
                    tcp,
                    memory,
                    task_token,
                    "xharness-test",
                    Some(cp_clone),
                    Some(eb_clone),
                    rx_clone,
                )
                .await;
            });
            let url = format!("http://{addr}");
            let client = AdminClient::connect_http(url, Some(token)).unwrap();
            (Some(client), Some(task))
        } else {
            (None, None)
        };

        Self {
            ws,
            cp,
            hooks,
            exec,
            http_client,
            shutdown_tx,
            worker_thread: Some(worker_thread),
            admin_task,
            jobs_tx,
        }
    }

    async fn channel_op(&self, agent_id: &str, req: Value) -> Value {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.jobs_tx
            .send(WorkerJob {
                kind: WorkerOp::Channel {
                    agent: agent_id.to_owned(),
                    request: Arc::new(req),
                },
                response: tx,
            })
            .await
            .unwrap();
        match rx.await.unwrap() {
            WorkerReply::Channel(v) => v,
            _ => panic!("unexpected reply"),
        }
    }

    async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        self.cp.shutdown_runtime().await;
        let _ = self.exec.shutdown_all().await;
        if let Some(t) = self.admin_task.take() {
            t.abort();
        }
    }
}

impl Drop for RuntimeTestHarness {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(t) = self.admin_task.take() {
            t.abort();
        }
        let _ = self.worker_thread.take();
    }
}

#[tokio::test]
async fn cross_harness_hot_switch_all_four_preserves_state_and_rotates_nonces() {
    let h = RuntimeTestHarness::start("hot-switch-4", WatchdogConfig::default(), true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-sw4", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "SwitchLeader").await.unwrap();
    h.cp.spawn_agent("2", "PeerSender").await.unwrap();

    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-sw4".into(),
            harness: HarnessKind::Codex,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("sm1".into()),
        })
        .await
        .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-sw4".into(),
        harness: HarnessKind::Pi,
        is_leader: false,
        role: "peer".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Seed MemOS memory + skill file, unread channel inbox message, and committed + uncommitted worktree files.
    h.cp.memory()
        .execute_agent_op(
            "1",
            &json!({
                "op": "memory_add",
                "tier": "L2",
                "title": "switch_fact",
                "content": "MPA_HOT_SWITCH_MEMOS_CANARY",
            }),
        )
        .await
        .unwrap();
    let skills_dir = h.ws.memory_dir().join("agents/1/skills");
    fs::create_dir_all(&skills_dir).unwrap();
    fs::write(
        skills_dir.join("deploy-check.md"),
        "# Deploy Check\nKeep me across switch.\n",
    )
    .unwrap();

    let send_res = h
        .channel_op(
            "2",
            json!({
                "op": "send",
                "to": "1",
                "request_id": "unread-before-switch",
                "payload": {"msg": "INBOX_CANARY_BEFORE_SWITCH"},
            }),
        )
        .await;
    assert_eq!(send_res["ok"], true, "{send_res}");

    let ws1 = hired.workspace_path.clone();
    commit_in_repo(
        &ws1,
        "committed.txt",
        "committed-v1\n",
        "feat: before switch",
    );
    fs::write(ws1.join("dirty_wip.txt"), "wip-uncommitted\n").unwrap();

    let http = h.http_client.as_ref().unwrap();
    let mut prev_nonce = hired.session_nonce.clone();
    let verified0 = http
        .verify_session_nonce(&prev_nonce, "1", Some("proj-sw4"), Some("captain"))
        .await
        .unwrap();
    assert_eq!(verified0["valid"], true);

    let hops = [
        (
            HarnessKind::Agy,
            Some(Some("m-agy".to_owned())),
            Some(Some("sm-agy".to_owned())),
        ),
        (
            HarnessKind::Pi,
            Some(Some("m-pi".to_owned())),
            Some(Some("sm-pi".to_owned())),
        ),
        (
            HarnessKind::Dsh,
            Some(Some("m-dsh".to_owned())),
            Some(Some("sm-dsh".to_owned())),
        ),
        (HarnessKind::Codex, Some(None), Some(None)),
    ];

    for (idx, (target_harness, model_opt, sub_model_opt)) in hops.into_iter().enumerate() {
        let prev_stopped = ctrl.stopped_hosts.lock().unwrap().len();
        let switched =
            h.cp.switch_agent(
                "1",
                Some(target_harness),
                model_opt.clone(),
                sub_model_opt.clone(),
            )
            .await
            .unwrap();

        assert_eq!(switched.id, "1");
        assert_eq!(switched.harness.as_deref(), Some(target_harness.as_str()));
        let expected_model = model_opt.clone().unwrap();
        let expected_sub = sub_model_opt.clone().unwrap();
        assert_eq!(switched.model, expected_model);
        assert_eq!(switched.sub_model, expected_sub);
        assert_eq!(
            switched.workspace_path.as_deref(),
            Some(ws1.to_string_lossy().as_ref())
        );

        // Old Captain + Subagent hosts were stopped (no leaked hosts in HostRegistry).
        let now_stopped = ctrl.stopped_hosts.lock().unwrap().len();
        assert_eq!(
            now_stopped - prev_stopped,
            2,
            "hop {idx}: expected previous Captain + Subagent hosts stopped"
        );
        let cap_handle = h.hooks.registry().captain_host("1").unwrap();
        let sub_handle = h.hooks.registry().subagent_host("1");
        assert_eq!(cap_handle.config.harness, target_harness);
        assert_eq!(cap_handle.config.model, expected_model);
        assert_eq!(cap_handle.config.sub_model, expected_sub);
        assert_eq!(sub_handle.is_some(), expected_sub.is_some());
        if let Some(sub_handle) = sub_handle {
            assert_eq!(sub_handle.config.harness, target_harness);
            assert_eq!(sub_handle.config.model, expected_sub);
            assert_eq!(sub_handle.config.sub_model, expected_sub);
        }

        // Previous nonce is revoked (fails verification); new nonce verifies once and rejects replay.
        let prev_err = http
            .verify_session_nonce(&prev_nonce, "1", Some("proj-sw4"), Some("captain"))
            .await
            .unwrap_err();
        assert!(
            prev_err.contains("HTTP 400"),
            "hop {idx} prev_err: {prev_err}"
        );

        let new_nonce = cap_handle
            .config
            .session_nonce
            .clone()
            .expect("fresh nonce minted on switch");
        assert_ne!(new_nonce, prev_nonce);
        let ok_verify = http
            .verify_session_nonce(&new_nonce, "1", Some("proj-sw4"), Some("captain"))
            .await
            .unwrap();
        assert_eq!(ok_verify["valid"], true);
        let replay_err = http
            .verify_session_nonce(&new_nonce, "1", Some("proj-sw4"), Some("captain"))
            .await
            .unwrap_err();
        assert!(
            replay_err.contains("HTTP 400"),
            "replay must fail: {replay_err}"
        );
        prev_nonce = new_nonce;

        // Worktree branch, committed & uncommitted files, MemOS + skills, and unread inbox intact.
        let branch_out = Command::new("git")
            .args([
                "-C",
                ws1.to_str().unwrap(),
                "rev-parse",
                "--abbrev-ref",
                "HEAD",
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&branch_out.stdout).trim(),
            "mpa/agent-1"
        );
        assert_eq!(
            fs::read_to_string(ws1.join("committed.txt")).unwrap(),
            "committed-v1\n"
        );
        assert_eq!(
            fs::read_to_string(ws1.join("dirty_wip.txt")).unwrap(),
            "wip-uncommitted\n"
        );
        assert!(skills_dir.join("deploy-check.md").is_file());

        let mem_search =
            h.cp.memory()
                .execute_agent_op(
                    "1",
                    &json!({
                        "op": "memory_search",
                        "query": "MPA_HOT_SWITCH_MEMOS_CANARY",
                        "limit": 5,
                    }),
                )
                .await
                .unwrap();
        assert!(
            mem_search
                .to_string()
                .contains("MPA_HOT_SWITCH_MEMOS_CANARY"),
            "hop {idx}: MemOS lost: {mem_search}"
        );
    }

    // Read unread inbox message at the very end after all 4 hops!
    let recv = h
        .channel_op("1", json!({ "op": "receive", "wait_ms": 0 }))
        .await;
    assert_eq!(recv["ok"], true, "{recv}");
    assert!(
        recv.to_string().contains("INBOX_CANARY_BEFORE_SWITCH"),
        "inbox lost across 4-harness switches: {recv}"
    );

    h.shutdown().await;
}

#[tokio::test]
async fn hot_switch_and_restart_clean_up_subagents_and_exec_jobs() {
    let h = RuntimeTestHarness::start("sw-cleanup", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-clean", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "CleanCap").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-clean".into(),
            harness: HarnessKind::Codex,
            is_leader: false,
            role: "member".into(),
            model: None,
            sub_model: Some("sm".into()),
        })
        .await
        .unwrap();

    // Fill all 8 subagent slots and spawn a real long-running `sleep 60` exec_job.
    let mut sub_ids = Vec::new();
    for i in 0..8 {
        let spawned =
            h.cp.subagent_spawn("1", "worker", &format!("work {i}"), None)
                .await
                .unwrap();
        sub_ids.push(spawned["subagent_id"].as_str().unwrap().to_owned());
    }
    let queued =
        h.cp.subagent_spawn("1", "worker", "await session", None)
            .await
            .unwrap();
    assert_eq!(queued["status"], "queued");

    let job1 = h
        .exec
        .bash_start(BashStartRequest {
            command: "sleep 60".into(),
            cwd: Some(hired.workspace_path.clone()),
            timeout_sec: Some(120),
            owner_agent_id: Some("1".into()),
            subagent_id: Some(sub_ids[0].clone()),
            project_name: Some("proj-clean".into()),
            session_id: Some(sub_ids[0].clone()),
        })
        .await
        .unwrap();
    assert!(has_live_pgid_member(job1.pgid));

    // Switch harness -> must cancel running and queued subagents, kill exec_job PGID, and free all 8 slots.
    h.cp.switch_agent("1", Some(HarnessKind::Agy), None, None)
        .await
        .unwrap();
    assert!(
        !has_live_pgid_member(job1.pgid),
        "exec_job PGID must be killed on switch"
    );
    let jobs_after_sw =
        h.cp.list_exec_jobs(Some("1"), None, Some("running"))
            .await
            .unwrap();
    assert!(
        jobs_after_sw.is_empty(),
        "running exec_jobs leaked: {jobs_after_sw:?}"
    );
    let subs_after_sw = h.cp.list_subagents(Some("1"), None, None).await.unwrap();
    assert!(
        subs_after_sw.iter().all(|s| s.status == "cancelled"),
        "expected all subagents cancelled on switch: {subs_after_sw:?}"
    );
    assert!(h.hooks.subagents().active_subagent_ids("1").is_empty());

    // Verify all 8 slots are freed (can spawn 8 new subagents) + spawn another `sleep 60` job, then test `restart`.
    let mut sub2_ids = Vec::new();
    for i in 0..8 {
        let spawned =
            h.cp.subagent_spawn("1", "reader", &format!("post-switch {i}"), None)
                .await
                .unwrap();
        sub2_ids.push(spawned["subagent_id"].as_str().unwrap().to_owned());
    }
    let job2 = h
        .exec
        .bash_start(BashStartRequest {
            command: "sleep 60".into(),
            cwd: Some(hired.workspace_path.clone()),
            timeout_sec: Some(120),
            owner_agent_id: Some("1".into()),
            subagent_id: Some(sub2_ids[0].clone()),
            project_name: Some("proj-clean".into()),
            session_id: Some(sub2_ids[0].clone()),
        })
        .await
        .unwrap();
    assert!(has_live_pgid_member(job2.pgid));

    h.cp.restart_agent("1").await.unwrap();
    assert!(
        !has_live_pgid_member(job2.pgid),
        "exec_job PGID must be killed on restart"
    );
    let jobs_after_rst =
        h.cp.list_exec_jobs(Some("1"), None, Some("running"))
            .await
            .unwrap();
    assert!(jobs_after_rst.is_empty());
    let subs_after_rst =
        h.cp.list_subagents(Some("1"), None, Some("running"))
            .await
            .unwrap();
    assert!(subs_after_rst.is_empty());

    // Mark Captain idle so `fire_agent` succeeds without any lingering subagent/exec_job blockers.
    h.cp.update_agent_host_runtime("1", Some("idle"), None, None, None, None, None, None, None)
        .await
        .unwrap();
    let fired = h.cp.fire_agent("1", true).await.unwrap();
    assert!(fired.fired);

    h.shutdown().await;
}

#[tokio::test]
async fn hot_switch_failure_and_watchdog_race_and_project_state_guards() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(250))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("sw-guards", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-guards", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "LeaderGuard").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-guards".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http.subscribe_project_events("proj-guards").await.unwrap();

    // (a) Mid-switch failure: inject Agy start_host failure after Codex host teardown.
    ctrl.behavior.lock().unwrap().fail_start_host_for = Some(HarnessKind::Agy);
    let sw_err =
        h.cp.switch_agent("1", Some(HarnessKind::Agy), None, None)
            .await
            .unwrap_err();
    assert!(
        sw_err.to_string().contains("injected start_host failure"),
        "unexpected error: {sw_err}"
    );
    ctrl.behavior.lock().unwrap().fail_start_host_for = None;

    let deg = h.cp.get_agent("1").await.unwrap();
    assert_eq!(
        deg.lifecycle_status, "degraded",
        "mid-switch failure must NOT leave zombie running"
    );
    assert_eq!(deg.pid, None);
    assert_eq!(deg.subagent_pid, None);
    assert_eq!(deg.host_session_id, None);
    assert!(deg
        .last_error
        .as_deref()
        .unwrap_or("")
        .contains("start_host failure"));
    assert!(!h.hooks.is_host_running("1"));

    // Verify `leader_degraded` SSE event was published.
    let mut saw_leader_degraded = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(100), sse.next_event()).await
        {
            if ev.kind == "leader_degraded" {
                assert_eq!(ev.payload["severity"], "critical");
                assert_eq!(ev.payload["priority"], "high");
                assert_eq!(ev.payload["leader_blocked"], true);
                saw_leader_degraded = true;
                break;
            }
        }
    }
    assert!(
        saw_leader_degraded,
        "expected leader_degraded SSE on mid-switch failure"
    );

    // Rescue via switch to Pi -> recovers cleanly to live running host.
    let rescued =
        h.cp.switch_agent("1", Some(HarnessKind::Pi), None, None)
            .await
            .unwrap();
    assert_eq!(rescued.lifecycle_status, "running");
    assert!(rescued.pid.is_some());
    assert_eq!(rescued.recovery_snapshot_json, None);

    // (b) Watchdog crash recovery race during backoff sleep vs concurrent switch.
    let host_a = ctrl
        .latest_alive_host(HarnessKind::Pi, HostRole::Captain)
        .unwrap();
    host_a.simulate_crash(Some(137), Some("simulated crash during race"));
    // Give watchdog listener ~30ms to enter run_host_crash_recovery's 250ms backoff sleep.
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Immediately switch to Dsh while crash recovery for Pi is sleeping in backoff!
    let sw_race =
        h.cp.switch_agent(
            "1",
            Some(HarnessKind::Dsh),
            Some(Some("dsh-race".into())),
            None,
        )
        .await
        .unwrap();
    assert_eq!(sw_race.harness.as_deref(), Some("dsh"));
    let host_b = h.hooks.registry().captain_host("1").unwrap();
    let host_b_nonce = host_b.config.session_nonce.clone().unwrap();

    // Wait past the 250ms backoff window; stale Pi recovery must abort without revoking Dsh's nonce or replacing host_b!
    tokio::time::sleep(Duration::from_millis(400)).await;
    let host_now = h.hooks.registry().captain_host("1").unwrap();
    assert!(
        Arc::ptr_eq(&host_now, &host_b),
        "stale crash recovery must NOT overwrite switched host B"
    );
    assert!(host_b.host.is_alive());
    let verify_b = http
        .verify_session_nonce(&host_b_nonce, "1", Some("proj-guards"), Some("captain"))
        .await
        .unwrap();
    assert_eq!(
        verify_b["valid"], true,
        "host B nonce must NOT be revoked by stale recovery"
    );

    // (c) Project `paused` preserves paused status across switch & restart; `aborted` rejects both.
    h.cp.set_project_status("proj-guards", "paused")
        .await
        .unwrap();
    let sw_paused =
        h.cp.switch_agent("1", Some(HarnessKind::Codex), None, None)
            .await
            .unwrap();
    assert_eq!(sw_paused.lifecycle_status, "paused");
    assert!(
        h.hooks.registry().slot_state("1").unwrap().paused,
        "CaptainSlotState::paused must stay true when switching in paused project"
    );
    let rst_paused = h.cp.restart_agent("1").await.unwrap();
    assert_eq!(rst_paused.lifecycle_status, "paused");
    assert!(
        h.hooks.registry().slot_state("1").unwrap().paused,
        "CaptainSlotState::paused must stay true when restarting in paused project"
    );

    h.cp.set_project_status("proj-guards", "aborted")
        .await
        .unwrap();
    let sw_aborted =
        h.cp.switch_agent("1", Some(HarnessKind::Pi), None, None)
            .await
            .unwrap_err();
    assert_eq!(sw_aborted.code(), "project_aborted");
    let rst_aborted = h.cp.restart_agent("1").await.unwrap_err();
    assert_eq!(rst_aborted.code(), "project_aborted");

    h.shutdown().await;
}

#[tokio::test]
async fn cross_harness_collaboration_meeting_ask_human_grant_and_apply_to_zzz() {
    let h = RuntimeTestHarness::start("collab-zzz", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-collab", &h.ws.repo_dir(), false)
        .await
        .unwrap();

    let hires = [
        ("1", "CodexLead", HarnessKind::Codex, true, "leader"),
        ("2", "AgyPeer", HarnessKind::Agy, false, "peer"),
        ("3", "PiPeer", HarnessKind::Pi, false, "peer"),
        ("4", "DshPeer", HarnessKind::Dsh, false, "peer"),
    ];
    let mut workspaces = BTreeMap::new();
    for (id, name, harness, is_leader, role) in hires {
        h.cp.spawn_agent(id, name).await.unwrap();
        let res =
            h.cp.hire_agent(HireAgentRequest {
                agent_id: id.into(),
                project_name: "proj-collab".into(),
                harness,
                is_leader,
                role: role.into(),
                model: None,
                sub_model: None,
            })
            .await
            .unwrap();
        workspaces.insert(id.to_owned(), res.workspace_path);
    }

    // Default meeting_create excludes ID "0" and includes all 4 AI members across all 4 harnesses.
    let mc = h
        .channel_op(
            "1",
            json!({ "op": "meeting_create", "meeting_id": "sprint-sync" }),
        )
        .await;
    assert_eq!(mc["ok"], true, "{mc}");
    for id in ["1", "2", "3", "4"] {
        let r = h
            .channel_op(
                id,
                json!({ "op": "meeting_ready", "meeting_id": "sprint-sync" }),
            )
            .await;
        assert_eq!(r["ok"], true, "agent {id} ready failed: {r}");
    }
    for id in ["1", "2", "3", "4"] {
        let s = h
            .channel_op(
                id,
                json!({
                    "op": "meeting_summary",
                    "meeting_id": "sprint-sync",
                    "payload": { "agent": id, "plan": format!("part-{id}") }
                }),
            )
            .await;
        assert_eq!(s["ok"], true, "agent {id} summary failed: {s}");
    }
    let summaries = h
        .channel_op(
            "1",
            json!({ "op": "meeting_summaries", "meeting_id": "sprint-sync" }),
        )
        .await;
    let sum_str = summaries.to_string();
    for id in ["1", "2", "3", "4"] {
        assert!(
            sum_str.contains(&format!("part-{id}")),
            "missing {id}: {sum_str}"
        );
    }

    // Peer "2" (agy) commits + pushes, then hot-switches mid-sprint to pi and commits + pushes again!
    commit_in_repo(
        &workspaces["2"],
        "peer2_agy.txt",
        "from agy\n",
        "feat: agy work",
    );
    h.cp.mpa_git_sync("2", GitSyncAction::Push, None)
        .await
        .unwrap();
    h.cp.switch_agent("2", Some(HarnessKind::Pi), None, None)
        .await
        .unwrap();
    commit_in_repo(
        &workspaces["2"],
        "peer2_pi.txt",
        "from pi after switch\n",
        "feat: pi work",
    );
    h.cp.mpa_git_sync("2", GitSyncAction::Push, None)
        .await
        .unwrap();

    commit_in_repo(
        &workspaces["3"],
        "peer3_pi.txt",
        "from peer3 pi\n",
        "feat: peer3",
    );
    h.cp.mpa_git_sync("3", GitSyncAction::Push, None)
        .await
        .unwrap();
    commit_in_repo(
        &workspaces["4"],
        "peer4_dsh.txt",
        "from peer4 dsh\n",
        "feat: peer4",
    );
    h.cp.mpa_git_sync("4", GitSyncAction::Push, None)
        .await
        .unwrap();

    // Leader "1" (codex) fetches & merges all peer branches into mpa/agent-1 and pushes to hub.git.
    commit_in_repo(
        &workspaces["1"],
        "lead1_codex.txt",
        "from codex leader\n",
        "feat: leader",
    );
    h.cp.mpa_git_sync("1", GitSyncAction::Fetch, None)
        .await
        .unwrap();
    for b in ["mpa/agent-2", "mpa/agent-3", "mpa/agent-4"] {
        h.cp.mpa_git_sync("1", GitSyncAction::Merge, Some(b))
            .await
            .unwrap();
    }
    h.cp.mpa_git_sync("1", GitSyncAction::Push, None)
        .await
        .unwrap();

    // Non-leader peer cannot call ask_human.
    let peer_ask = h
        .channel_op(
            "2",
            json!({
                "op": "ask_human",
                "prompt": "Can peer ask directly?",
                "kind": "git_merge"
            }),
        )
        .await;
    assert_eq!(peer_ask["ok"], false, "non-leader ask_human must fail");

    // A human answers the Leader, but grants no specific destination.
    let req_merge =
        h.cp.mpa_git_request_merge(
            "1",
            Some("mpa/agent-1"),
            "Merge combined 4-harness work to ZZZ",
            true,
            Some("req-merge-1"),
        )
        .await
        .unwrap();
    let qid = req_merge["question_id"].as_str().unwrap().to_owned();

    h.cp.answer_question(
        "proj-collab",
        &qid,
        "Approved once",
        Some(("merge_to_origin".into(), Some("mpa/agent-1".into()))),
        None,
    )
    .await
    .unwrap();

    let refused =
        h.cp.apply_project_branch("proj-collab", "mpa/agent-1")
            .await
            .unwrap_err();
    assert_eq!(refused.code(), "git_apply_target_required");
    let leader = &workspaces["1"];

    for (f, expected) in [
        ("lead1_codex.txt", "from codex leader\n"),
        ("peer2_agy.txt", "from agy\n"),
        ("peer2_pi.txt", "from pi after switch\n"),
        ("peer3_pi.txt", "from peer3 pi\n"),
        ("peer4_dsh.txt", "from peer4 dsh\n"),
    ] {
        assert!(!h.ws.repo_dir().join(f).exists());
        assert_eq!(
            fs::read_to_string(leader.join(f)).unwrap(),
            expected,
            "missing merged file {f}"
        );
    }
    let log = repo_git_log(leader, Some(10), None, None).unwrap();
    assert!(log.to_string().contains("feat: leader"));
    assert!(!h.cp.list_git_grants("proj-collab").await.unwrap()[0].used);

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_sigkill_recovery_resume_and_cold_resume_fallback() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(20))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("sigkill-cold", wd_cfg, false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.spawn_real_sleep_child = true;
        b.fail_resume_session = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-kill", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "SigkillCap").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-kill".into(),
            harness: HarnessKind::Codex,
            is_leader: false,
            role: "member".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();

    let cap_pid = hired.agent.pid.expect("real sleep child pid") as i32;
    let cap_handle = h.hooks.registry().captain_host("1").unwrap();
    let cap_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();

    // Emit a tool call so recent_tools has recorded history, and start an active exec_job.
    let sid = hired.agent.host_session_id.clone().unwrap();
    cap_host.emit(HostEvent::ToolCall {
        call_id: None,
        session_id: sid.clone(),
        tool_name: "subagent_spawn".into(),
    });
    let job = h
        .exec
        .bash_start(BashStartRequest {
            command: "sleep 60".into(),
            cwd: Some(hired.workspace_path.clone()),
            timeout_sec: Some(120),
            owner_agent_id: Some("1".into()),
            subagent_id: None,
            project_name: Some("proj-kill".into()),
            session_id: Some(sid),
        })
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(30)).await;

    // Send real OS SIGKILL to the Captain subprocess PID!
    unsafe {
        assert_eq!(libc::kill(cap_pid, libc::SIGKILL), 0);
    }

    // Wait for Watchdog Level-2 to detect exit, attempt resume_session (fails), and cold-start with RECOVERY RESUME.
    let cold_prompt = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let new_handle = h.hooks.registry().captain_host("1").unwrap();
            if !Arc::ptr_eq(&new_handle, &cap_handle) {
                let starts = ctrl.started_sessions.lock().unwrap();
                if let Some((_, spec)) = starts
                    .iter()
                    .find(|(_, s)| s.initial_prompt.contains("RECOVERY RESUME"))
                {
                    break spec.initial_prompt.clone();
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for SIGKILL cold-resume fallback"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };

    assert!(cold_prompt.contains("RECOVERY RESUME"));
    assert!(
        cold_prompt.contains(&job.job_id),
        "cold-resume prompt must include active exec_job ID {}: {cold_prompt}",
        job.job_id
    );
    assert!(
        cold_prompt.contains("subagent_spawn"),
        "cold-resume prompt must include recent tool history: {cold_prompt}"
    );
    let post = h.cp.get_agent("1").await.unwrap();
    assert_eq!(post.lifecycle_status, "running");
    assert_ne!(post.pid, Some(i64::from(cap_pid)));

    h.shutdown().await;
}

#[tokio::test]
async fn leader_retry_exhaustion_sse_alert_peer_blocking_and_all_four_rescues() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2)
        .with_healthy_reset_window(Duration::from_secs(60));
    let h = RuntimeTestHarness::start("rescue-all4", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        ctrl.behavior.lock().unwrap().auto_complete_initial = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-rescue4", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "LeadCodex").await.unwrap();
    h.cp.spawn_agent("2", "PeerAgy").await.unwrap();

    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-rescue4".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-rescue4".into(),
        harness: HarnessKind::Agy,
        is_leader: false,
        role: "peer".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http.subscribe_project_events("proj-rescue4").await.unwrap();

    // Helper closure-style crash loop to exhaust max_retries=2 on Leader "1".
    async fn exhaust_leader_retries(
        h: &RuntimeTestHarness,
        ctrl: &MockHostController,
        kind: HarnessKind,
    ) {
        for crash_num in 1..=3 {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
            let target = loop {
                let found = ctrl
                    .hosts
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|mh| {
                        mh.kind == kind
                            && mh.last_role() == Some(HostRole::Captain)
                            && mh.is_alive()
                    })
                    .cloned();
                if let Some(mh) = found {
                    break mh;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for live Captain on crash {crash_num}"
                );
                tokio::time::sleep(Duration::from_millis(15)).await;
            };
            target.simulate_crash(Some(137), Some("simulated SIGKILL"));
            if crash_num < 3 {
                let d2 = tokio::time::Instant::now() + Duration::from_secs(4);
                while tokio::time::Instant::now() < d2 {
                    let cur = h.hooks.registry().captain_host("1");
                    if cur.is_some_and(|c| c.host.is_alive())
                        && h.cp.get_agent("1").await.unwrap().recovery_attempts >= crash_num
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            }
        }
    }

    exhaust_leader_retries(&h, &ctrl, HarnessKind::Codex).await;

    // Wait for `leader_degraded` SSE event with critical/high/leader_blocked metadata & no auto-switch.
    let mut saw_crit = false;
    let d_sse = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d_sse {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(100), sse.next_event()).await
        {
            if ev.kind == "leader_degraded" {
                assert_eq!(ev.payload["severity"], "critical");
                assert_eq!(ev.payload["priority"], "high");
                assert_eq!(ev.payload["leader_blocked"], true);
                saw_crit = true;
                break;
            }
        }
    }
    assert!(saw_crit, "expected critical leader_degraded SSE event");

    let proj = h.cp.get_project("proj-rescue4").await.unwrap();
    assert_eq!(
        proj.leader_id.as_deref(),
        Some("1"),
        "leader MUST NOT auto-switch on exhaustion"
    );
    assert_eq!(
        h.cp.get_agent("1").await.unwrap().lifecycle_status,
        "degraded"
    );

    // Verify `set-leader` rejects promoting a degraded agent, while promoting healthy peer is allowed.
    let bad_set_leader = h.cp.set_leader("proj-rescue4", "1").await.unwrap_err();
    assert_eq!(bad_set_leader.code(), "agent_degraded");

    // Peer "2" blocked on send(to="0"), ask_human, and mpa_git_request_merge while leader is degraded.
    let p_send = h
        .channel_op(
            "2",
            json!({ "op": "send", "to": "0", "request_id": "p-0", "payload": {"hi": 1} }),
        )
        .await;
    assert_eq!(p_send["error"], "leader_degraded");
    let p_ask = h
        .channel_op("2", json!({ "op": "ask_human", "prompt": "blocked?" }))
        .await;
    assert_eq!(p_ask["error"], "leader_degraded");
    let p_git = h
        .channel_op(
            "2",
            json!({ "op": "mpa_git_request", "operation": "merge_to_origin", "branch": "mpa/agent-2" }),
        )
        .await;
    assert_eq!(p_git["error"], "leader_degraded");

    // Rescue 1: `switch` Leader "1" from codex -> dsh.
    let res_sw =
        h.cp.switch_agent("1", Some(HarnessKind::Dsh), None, None)
            .await
            .unwrap();
    assert!(matches!(
        res_sw.lifecycle_status.as_str(),
        "running" | "idle"
    ));
    let ok_lead_send = h
        .channel_op(
            "1",
            json!({ "op": "send", "to": "0", "request_id": "lead-ok-1", "payload": {"ok": 1} }),
        )
        .await;
    assert_eq!(ok_lead_send["ok"], true, "{ok_lead_send}");

    // Rescue 2: Exhaust Leader "1" (now Dsh) -> `restart` Leader "1".
    exhaust_leader_retries(&h, &ctrl, HarnessKind::Dsh).await;
    let d_deg2 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d_deg2 {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "degraded" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        h.cp.get_agent("1").await.unwrap().lifecycle_status,
        "degraded"
    );
    let res_rst = h.cp.restart_agent("1").await.unwrap();
    assert!(matches!(
        res_rst.lifecycle_status.as_str(),
        "running" | "idle"
    ));
    assert!(h.hooks.is_host_running("1"));

    // Rescue 3: Exhaust Leader "1" again -> `set-leader` to healthy Peer "2", verify slot/watchdog sync & unblocking.
    exhaust_leader_retries(&h, &ctrl, HarnessKind::Dsh).await;
    let d_deg3 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d_deg3 {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "degraded" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let proj_sl = h.cp.set_leader("proj-rescue4", "2").await.unwrap();
    assert_eq!(proj_sl.leader_id.as_deref(), Some("2"));
    assert!(h.hooks.registry().slot_state("2").unwrap().is_leader);
    let peer_now_leader_send = h
        .channel_op(
            "2",
            json!({ "op": "send", "to": "0", "request_id": "new-lead-2", "payload": {"ok": 2} }),
        )
        .await;
    assert_eq!(peer_now_leader_send["ok"], true, "{peer_now_leader_send}");

    // Rescue 4: `abort` project -> stops all hosts, revokes nonces, kills exec_jobs, sets project aborted.
    h.cp.restart_agent("1").await.unwrap();
    let job_abort = h
        .exec
        .bash_start(BashStartRequest {
            command: "sleep 60".into(),
            cwd: Some(PathBuf::from(
                h.cp.get_agent("1").await.unwrap().workspace_path.unwrap(),
            )),
            timeout_sec: Some(120),
            owner_agent_id: Some("1".into()),
            subagent_id: None,
            project_name: Some("proj-rescue4".into()),
            session_id: None,
        })
        .await
        .unwrap();
    assert!(has_live_pgid_member(job_abort.pgid));

    let aborted =
        h.cp.set_project_status("proj-rescue4", "aborted")
            .await
            .unwrap();
    assert_eq!(aborted.status, "aborted");
    let d_abort = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_abort {
        if !has_live_pgid_member(job_abort.pgid) && !h.hooks.is_host_running("2") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!has_live_pgid_member(job_abort.pgid));
    assert!(!h.hooks.is_host_running("2"));
    assert_eq!(
        h.cp.get_agent("2").await.unwrap().lifecycle_status,
        "stopped"
    );
    let sl_aborted = h.cp.set_leader("proj-rescue4", "2").await.unwrap_err();
    assert_eq!(sl_aborted.code(), "project_aborted");

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_post_replace_host_resume_race_with_switch_and_restart_captain_and_subagent() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("wd-race-post", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-post-race", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "PostRaceCap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-post-race".into(),
        harness: HarnessKind::Codex,
        is_leader: false,
        role: "member".into(),
        model: None,
        sub_model: Some("sm".into()),
    })
    .await
    .unwrap();

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http
        .subscribe_project_events("proj-post-race")
        .await
        .unwrap();

    // (1) Captain crash -> enters resume_session post-replace_host -> switch_agent(Dsh) wins cleanly.
    let (gate1, mut entered1, release1) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate1);

    let orig_codex_cap = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    orig_codex_cap.simulate_crash(Some(137), Some("cap crash before switch"));

    tokio::time::timeout(Duration::from_secs(4), entered1.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Codex Captain resume_session")
        .unwrap();

    let stale_codex_cap_handle = h.hooks.registry().captain_host("1").unwrap();
    assert!(!Arc::ptr_eq(
        &stale_codex_cap_handle.host as &Arc<dyn HarnessHost>,
        &(orig_codex_cap.clone() as Arc<dyn HarnessHost>)
    ));
    let stale_codex_pid = stale_codex_cap_handle.pid().map(i64::from);

    let switched =
        h.cp.switch_agent("1", Some(HarnessKind::Dsh), None, None)
            .await
            .unwrap();
    let dsh_pid = switched.pid.expect("switched Dsh pid");
    let dsh_sid = switched
        .host_session_id
        .clone()
        .expect("switched Dsh session id");
    let dsh_handle = h.hooks.registry().captain_host("1").unwrap();
    let dsh_nonce = dsh_handle.config.session_nonce.clone().unwrap();

    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release1.send(true);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let after_sw = h.cp.get_agent("1").await.unwrap();
    assert_eq!(after_sw.harness.as_deref(), Some("dsh"));
    assert_eq!(after_sw.pid, Some(dsh_pid));
    assert_eq!(after_sw.host_session_id.as_deref(), Some(dsh_sid.as_str()));
    assert!(Arc::ptr_eq(
        &h.hooks.registry().captain_host("1").unwrap(),
        &dsh_handle
    ));
    assert!(!stale_codex_cap_handle.host.is_alive());
    let verify_dsh = http
        .verify_session_nonce(&dsh_nonce, "1", Some("proj-post-race"), Some("captain"))
        .await
        .unwrap();
    assert_eq!(verify_dsh["valid"], true);

    // (2) Captain crash -> enters resume_session post-replace_host -> restart_agent wins cleanly.
    let (gate2, mut entered2, release2) =
        ResumeGate::new(Some(HarnessKind::Dsh), Some(HostRole::Captain));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate2);

    let crashed_dsh_cap = ctrl
        .latest_alive_host(HarnessKind::Dsh, HostRole::Captain)
        .unwrap();
    crashed_dsh_cap.simulate_crash(Some(137), Some("cap crash before restart"));

    tokio::time::timeout(Duration::from_secs(4), entered2.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Dsh Captain resume_session")
        .unwrap();
    let stale_dsh_cap_handle = h.hooks.registry().captain_host("1").unwrap();

    let restarted = h.cp.restart_agent("1").await.unwrap();
    let rst_pid = restarted.pid.expect("restarted pid");
    let rst_sid = restarted
        .host_session_id
        .clone()
        .expect("restarted session id");
    let rst_handle = h.hooks.registry().captain_host("1").unwrap();
    let rst_nonce = rst_handle.config.session_nonce.clone().unwrap();

    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release2.send(true);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let after_rst = h.cp.get_agent("1").await.unwrap();
    assert_eq!(after_rst.pid, Some(rst_pid));
    assert_eq!(after_rst.host_session_id.as_deref(), Some(rst_sid.as_str()));
    assert!(Arc::ptr_eq(
        &h.hooks.registry().captain_host("1").unwrap(),
        &rst_handle
    ));
    assert!(!stale_dsh_cap_handle.host.is_alive());
    let verify_rst = http
        .verify_session_nonce(&rst_nonce, "1", Some("proj-post-race"), Some("captain"))
        .await
        .unwrap();
    assert_eq!(verify_rst["valid"], true);

    // (3) Subagent crash -> enters resume_session post-replace_host -> switch_agent(Agy) wins cleanly.
    let sub1 =
        h.cp.subagent_spawn("1", "worker", "active work 1", None)
            .await
            .unwrap();
    let sub1_id = sub1["subagent_id"].as_str().unwrap().to_owned();
    let d_sub1 = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < d_sub1 {
        if h.cp.get_subagent(&sub1_id).await.unwrap().status == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (gate3, mut entered3, release3) =
        ResumeGate::new(Some(HarnessKind::Dsh), Some(HostRole::Subagent));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate3);

    let orig_dsh_sub = ctrl
        .latest_alive_host(HarnessKind::Dsh, HostRole::Subagent)
        .unwrap();
    orig_dsh_sub.simulate_crash(Some(137), Some("subagent crash before switch"));

    tokio::time::timeout(Duration::from_secs(4), entered3.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Dsh Subagent resume_session")
        .unwrap();
    let stale_dsh_sub_handle = h.hooks.registry().subagent_host("1").unwrap();
    let stale_dsh_sub_pid = stale_dsh_sub_handle.pid().map(i64::from);

    let sw_agy =
        h.cp.switch_agent("1", Some(HarnessKind::Agy), None, None)
            .await
            .unwrap();
    let agy_sub_pid = sw_agy.subagent_pid.expect("switched Agy subagent pid");
    let agy_sub_handle = h.hooks.registry().subagent_host("1").unwrap();

    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release3.send(true);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let after_sub_sw = h.cp.get_agent("1").await.unwrap();
    assert_eq!(after_sub_sw.subagent_pid, Some(agy_sub_pid));
    assert_ne!(Some(agy_sub_pid), stale_dsh_sub_pid);
    assert!(Arc::ptr_eq(
        &h.hooks.registry().subagent_host("1").unwrap(),
        &agy_sub_handle
    ));
    assert!(!stale_dsh_sub_handle.host.is_alive());

    // (4) Subagent crash -> enters resume_session post-replace_host -> restart_agent wins cleanly.
    let sub2 =
        h.cp.subagent_spawn("1", "reader", "active work 2", None)
            .await
            .unwrap();
    let sub2_id = sub2["subagent_id"].as_str().unwrap().to_owned();
    let d_sub2 = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < d_sub2 {
        if h.cp.get_subagent(&sub2_id).await.unwrap().status == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (gate4, mut entered4, release4) =
        ResumeGate::new(Some(HarnessKind::Agy), Some(HostRole::Subagent));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate4);

    let orig_agy_sub = ctrl
        .latest_alive_host(HarnessKind::Agy, HostRole::Subagent)
        .unwrap();
    orig_agy_sub.simulate_crash(Some(137), Some("subagent crash before restart"));

    tokio::time::timeout(Duration::from_secs(4), entered4.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Agy Subagent resume_session")
        .unwrap();
    let stale_agy_sub_handle = h.hooks.registry().subagent_host("1").unwrap();

    let rst_agy = h.cp.restart_agent("1").await.unwrap();
    let rst_sub_pid = rst_agy.subagent_pid.expect("restarted Agy subagent pid");
    let rst_sub_handle = h.hooks.registry().subagent_host("1").unwrap();

    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release4.send(true);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let after_sub_rst = h.cp.get_agent("1").await.unwrap();
    assert_eq!(after_sub_rst.subagent_pid, Some(rst_sub_pid));
    assert!(Arc::ptr_eq(
        &h.hooks.registry().subagent_host("1").unwrap(),
        &rst_sub_handle
    ));
    assert!(!stale_agy_sub_handle.host.is_alive());

    // Drain all SSE events and verify ZERO stale `host_resumed` events were emitted.
    while let Ok(Ok(Some(ev))) =
        tokio::time::timeout(Duration::from_millis(40), sse.next_event()).await
    {
        assert_ne!(
            ev.kind, "host_resumed",
            "unexpected stale host_resumed SSE event (stale_codex_pid={stale_codex_pid:?}): {ev:?}"
        );
    }

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_post_replace_host_resume_race_with_idle_fire_agent() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("wd-race-fire", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    ctrl.behavior.lock().unwrap().auto_complete_initial = true;
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-fire-race", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "FireRaceCap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-fire-race".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Wait for auto_complete_initial to park the agent as `idle`.
    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "idle" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http
        .subscribe_project_events("proj-fire-race")
        .await
        .unwrap();

    let (gate, mut entered, release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate);

    let cap_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    cap_host.simulate_crash(Some(137), Some("crash before idle fire"));

    tokio::time::timeout(Duration::from_secs(4), entered.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter resume_session")
        .unwrap();
    let stale_handle = h.hooks.registry().captain_host("1").unwrap();

    // Fire the idle agent while Watchdog recovery is inside resume_session!
    let fired = h.cp.fire_agent("1", true).await.unwrap();
    assert!(fired.fired);

    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release.send(true);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let after = h.cp.get_agent("1").await.unwrap();
    assert_eq!(after.project_name, None);
    assert_eq!(after.lifecycle_status, "idle");
    assert_eq!(after.pid, None);
    assert_eq!(after.subagent_pid, None);
    assert_eq!(after.host_session_id, None);
    assert!(!h.hooks.is_host_running("1"));
    assert!(!stale_handle.host.is_alive());

    while let Ok(Ok(Some(ev))) =
        tokio::time::timeout(Duration::from_millis(40), sse.next_event()).await
    {
        assert_ne!(
            ev.kind, "host_resumed",
            "fired agent must not emit stale host_resumed SSE: {ev:?}"
        );
    }

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_set_leader_race_preserves_promoted_is_leader() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2)
        .with_healthy_reset_window(Duration::from_secs(60));
    let h = RuntimeTestHarness::start("wd-set-leader", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-sl-race", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "LeadInit").await.unwrap();
    h.cp.spawn_agent("2", "PeerPromoted").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-sl-race".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-sl-race".into(),
        harness: HarnessKind::Agy,
        is_leader: false,
        role: "peer".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let (gate, mut entered, release) =
        ResumeGate::new(Some(HarnessKind::Agy), Some(HostRole::Captain));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate);

    let peer_host = ctrl
        .latest_alive_host(HarnessKind::Agy, HostRole::Captain)
        .unwrap();
    peer_host.simulate_crash(Some(137), Some("crash during set-leader"));

    tokio::time::timeout(Duration::from_secs(4), entered.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Agy resume_session")
        .unwrap();

    // Promote agent "2" to Leader while its Watchdog crash recovery is in flight!
    let proj_after_sl = h.cp.set_leader("proj-sl-race", "2").await.unwrap();
    assert_eq!(proj_after_sl.leader_id.as_deref(), Some("2"));

    let mut events = h.cp.subscribe_events();
    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release.send(true);

    // A role change retires the writable replacement and starts a restricted
    // session. The old resume must never reclaim the promoted slot.
    let promoted = h.hooks.registry().captain_host("2").unwrap();
    assert!(!promoted.config.native_member());
    assert!(h
        .hooks
        .registry()
        .captain_host("1")
        .unwrap()
        .config
        .native_member());
    assert!(h.hooks.registry().slot_state("2").unwrap().is_leader);
    assert!(h.cp.get_agent("2").await.unwrap().is_leader);

    // A mock can be alive before the watchdog has resumed its session.
    // Crash the promoted captain and each confirmed replacement in turn.
    let mut pid = promoted.pid().unwrap();
    for crash in 1..=3 {
        let target = ctrl
            .latest_alive_host(HarnessKind::Agy, HostRole::Captain)
            .expect("promoted captain must be running");
        assert_eq!(target.pid(), Some(pid));
        target.simulate_crash(Some(137), Some("exhaust promoted leader"));

        let event = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let ev = events.recv().await.unwrap();
                if ev.project_name == "proj-sl-race"
                    && ev.agent_id.as_deref() == Some("2")
                    && ((ev.kind == "host_resumed" && ev.payload["role"] == "captain")
                        || matches!(ev.kind.as_str(), "leader_degraded" | "agent_degraded"))
                {
                    break ev;
                }
            }
        })
        .await
        .expect("watchdog did not finish recovering the promoted captain");

        let agent = h.cp.get_agent("2").await.unwrap();
        assert!(agent.is_leader);
        if crash == 3 {
            assert_eq!(event.kind, "leader_degraded");
            assert_eq!(agent.lifecycle_status, "degraded");
            assert_eq!(agent.recovery_attempts, 2);
        } else {
            assert_eq!(event.kind, "host_resumed");
            assert_eq!(event.payload["attempt"], crash);
            let resumed = h.hooks.registry().captain_host("2").unwrap();
            let next_pid = resumed.pid().unwrap();
            assert_ne!(next_pid, pid);
            assert_eq!(event.payload["pid"], next_pid);
            assert_eq!(agent.pid, Some(i64::from(next_pid)));
            assert_eq!(agent.recovery_attempts, crash);
            pid = next_pid;
        }
    }

    let logs2 = h.hooks.read_agent_logs("2", 200).unwrap().join("\n");
    assert!(
        logs2.contains("agent 2 marked degraded (is_leader=true)"),
        "Watchdog overwrote is_leader to false! Logs:\n{logs2}"
    );

    h.shutdown().await;
}

#[tokio::test]
async fn model_only_switch_failure_subagent_start_host_and_captain_start_session_degraded() {
    let h = RuntimeTestHarness::start("sw-model-only-fail", WatchdogConfig::default(), true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-mfail", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "ModelFailLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-mfail".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("sm1".into()),
    })
    .await
    .unwrap();

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http.subscribe_project_events("proj-mfail").await.unwrap();

    // (a) harness = None model-only switch fails in Subagent::start_host -> clean degraded transition.
    ctrl.behavior.lock().unwrap().fail_start_host_role = Some(HostRole::Subagent);
    let err1 =
        h.cp.switch_agent("1", None, Some(Some("m2".into())), None)
            .await
            .unwrap_err();
    assert!(err1.to_string().contains("start_host failure"), "{err1}");
    ctrl.behavior.lock().unwrap().fail_start_host_role = None;

    let deg1 = h.cp.get_agent("1").await.unwrap();
    assert_eq!(deg1.lifecycle_status, "degraded");
    assert_eq!(deg1.harness.as_deref(), Some("codex"));
    assert_eq!(deg1.model.as_deref(), Some("m2"));
    assert_eq!(deg1.pid, None);
    assert_eq!(deg1.subagent_pid, None);
    assert_eq!(deg1.host_session_id, None);
    assert!(!h.hooks.is_host_running("1"));
    assert!(!h.hooks.is_subagent_host_running("1"));

    let mut saw_deg1 = false;
    let d1 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d1 {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(80), sse.next_event()).await
        {
            if ev.kind == "leader_degraded" {
                saw_deg1 = true;
                break;
            }
        }
    }
    assert!(
        saw_deg1,
        "expected leader_degraded SSE after Subagent::start_host failure"
    );

    // Rescue with model-only switch.
    let rescued =
        h.cp.switch_agent("1", None, Some(Some("m2-ok".into())), None)
            .await
            .unwrap();
    assert_eq!(rescued.lifecycle_status, "running");
    assert!(rescued.pid.is_some());
    assert!(rescued.subagent_pid.is_some());

    // (b) harness = None model-only switch fails in Captain::start_session -> clean degraded transition.
    ctrl.behavior.lock().unwrap().fail_start_session = true;
    let err2 =
        h.cp.switch_agent("1", None, Some(Some("m3".into())), None)
            .await
            .unwrap_err();
    assert!(err2.to_string().contains("start_session failure"), "{err2}");
    ctrl.behavior.lock().unwrap().fail_start_session = false;

    let deg2 = h.cp.get_agent("1").await.unwrap();
    assert_eq!(deg2.lifecycle_status, "degraded");
    assert_eq!(deg2.model.as_deref(), Some("m3"));
    assert_eq!(deg2.pid, None);
    assert_eq!(deg2.subagent_pid, None);
    assert_eq!(deg2.host_session_id, None);
    assert!(!h.hooks.is_host_running("1"));
    assert!(!h.hooks.is_subagent_host_running("1"));

    let mut saw_deg2 = false;
    let d2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d2 {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(80), sse.next_event()).await
        {
            if ev.kind == "leader_degraded" {
                saw_deg2 = true;
                break;
            }
        }
    }
    assert!(
        saw_deg2,
        "expected leader_degraded SSE after Captain::start_session failure"
    );

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_subagent_host_exhaustion_bounds_respawns_no_infinite_loop() {
    let max_retries = 2u32;
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(10))
        .with_max_retries(max_retries);
    let h = RuntimeTestHarness::start("wd-sub-exhaust", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-sub-exhaust", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "SubExhaustLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-sub-exhaust".into(),
        harness: HarnessKind::Codex,
        is_leader: false,
        role: "member".into(),
        model: None,
        sub_model: Some("sm".into()),
    })
    .await
    .unwrap();

    let sub =
        h.cp.subagent_spawn("1", "worker", "work before subagent host crash", None)
            .await
            .unwrap();
    let sub_id = sub["subagent_id"].as_str().unwrap().to_owned();
    let d_run = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < d_run {
        if h.cp.get_subagent(&sub_id).await.unwrap().status == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(h.cp.get_subagent(&sub_id).await.unwrap().status, "running");

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http
        .subscribe_project_events("proj-sub-exhaust")
        .await
        .unwrap();

    let initial_sub_calls = ctrl.subagent_start_host_calls();
    assert_eq!(initial_sub_calls, 1);

    // Inject Subagent start_host failures and crash the initial Subagent host.
    ctrl.behavior.lock().unwrap().fail_start_host_role = Some(HostRole::Subagent);
    let orig_sub = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Subagent)
        .unwrap();
    orig_sub.simulate_crash(Some(137), Some("SIGKILL subagent host"));

    // Wait for subagent_host_degraded + subagent_failed SSE events.
    let mut saw_sub_failed = false;
    let mut saw_sub_host_degraded = false;
    let d_deg = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d_deg && !(saw_sub_failed && saw_sub_host_degraded) {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(80), sse.next_event()).await
        {
            if ev.kind == "subagent_failed"
                && ev.payload["subagent_id"].as_str() == Some(sub_id.as_str())
            {
                saw_sub_failed = true;
            } else if ev.kind == "subagent_host_degraded"
                && ev.agent_id.as_deref() == Some("1")
                && ev.payload["role"].as_str() == Some("subagent")
            {
                saw_sub_host_degraded = true;
            }
        }
    }
    assert!(saw_sub_failed, "expected subagent_failed SSE on exhaustion");
    assert!(
        saw_sub_host_degraded,
        "expected subagent_host_degraded SSE on exhaustion"
    );

    // Let >= 12 check_tick intervals (20ms each) elapse and verify zero infinite respawn loop.
    tokio::time::sleep(Duration::from_millis(280)).await;
    let total_sub_calls = ctrl.subagent_start_host_calls();
    let respawn_calls = total_sub_calls - initial_sub_calls;
    assert_eq!(
        respawn_calls, max_retries as usize,
        "expected strictly {max_retries} subagent start_host respawn calls (no infinite loop), got {respawn_calls} (total={total_sub_calls})"
    );

    // Dead subagent host must be cleared from HostRegistry and SQLite subagent_pid cleared,
    // while Captain remains alive and running.
    assert!(
        h.hooks.registry().subagent_host("1").is_none(),
        "dead subagent host must be cleared from HostRegistry on exhaustion"
    );
    assert!(!h.hooks.is_subagent_host_running("1"));
    assert!(
        h.hooks.is_host_running("1"),
        "Captain host must remain alive when only Subagent host exhausts retries"
    );
    let agent_after = h.cp.get_agent("1").await.unwrap();
    assert_eq!(agent_after.subagent_pid, None);
    assert_eq!(agent_after.lifecycle_status, "running");
    assert!(agent_after.pid.is_some());
    assert_eq!(h.cp.get_subagent(&sub_id).await.unwrap().status, "failed");

    // Rescue via switch_agent restores a healthy Subagent host cleanly.
    ctrl.behavior.lock().unwrap().fail_start_host_role = None;
    let switched =
        h.cp.switch_agent("1", Some(HarnessKind::Pi), None, None)
            .await
            .unwrap();
    assert!(switched.subagent_pid.is_some());
    assert!(h.hooks.is_subagent_host_running("1"));

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_subagent_cancel_during_resume_does_not_resurrect_ghost_session() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_millis(70))
        .with_base_backoff(Duration::from_millis(10))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("wd-sub-cancel-race", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-sub-cancel", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "SubCancelLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-sub-cancel".into(),
        harness: HarnessKind::Codex,
        is_leader: false,
        role: "member".into(),
        model: None,
        sub_model: Some("sm".into()),
    })
    .await
    .unwrap();

    let sub =
        h.cp.subagent_spawn("1", "worker", "cancellable subagent task", None)
            .await
            .unwrap();
    let sub_id = sub["subagent_id"].as_str().unwrap().to_owned();
    let d_run = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < d_run {
        if h.cp.get_subagent(&sub_id).await.unwrap().status == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(h.cp.get_subagent(&sub_id).await.unwrap().status, "running");

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http
        .subscribe_project_events("proj-sub-cancel")
        .await
        .unwrap();

    let (gate, mut entered, release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Subagent));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate);

    let orig_sub = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Subagent)
        .unwrap();
    orig_sub.simulate_crash(Some(137), Some("sub crash during resume"));

    tokio::time::timeout(Duration::from_secs(4), entered.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Subagent resume_session")
        .unwrap();

    // Cancel the subagent while Level-2 host recovery is blocked inside new_host.resume_session!
    ctrl.behavior.lock().unwrap().resume_gate = None;
    let cancel_res = h.cp.subagent_cancel("1", &sub_id).await.unwrap();
    assert_eq!(cancel_res["status"], "cancelled");
    let cancel_count_before_release = ctrl
        .cancelled_sessions
        .lock()
        .unwrap()
        .iter()
        .filter(|sid| *sid == &sub_id)
        .count();

    let _ = release.send(true);

    // Wait for host_resumed SSE for role=subagent and verify resumed_subagents == 0.
    let mut saw_host_resumed = false;
    let d_res = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_res {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(80), sse.next_event()).await
        {
            if ev.kind == "host_resumed" && ev.payload["role"].as_str() == Some("subagent") {
                assert_eq!(
                    ev.payload["resumed_subagents"].as_u64(),
                    Some(0),
                    "cancelled subagent must not count as resumed: {ev:?}"
                );
                saw_host_resumed = true;
                break;
            }
        }
    }
    assert!(saw_host_resumed, "expected host_resumed for subagent host");

    // Wait well past stale_timeout (70ms) across multiple check_tick cycles (20ms).
    tokio::time::sleep(Duration::from_millis(240)).await;

    assert_eq!(
        h.cp.get_subagent(&sub_id).await.unwrap().status,
        "cancelled"
    );
    let cancel_count_after = ctrl
        .cancelled_sessions
        .lock()
        .unwrap()
        .iter()
        .filter(|sid| *sid == &sub_id)
        .count();
    assert!(
        cancel_count_after > cancel_count_before_release,
        "new_host.cancel_session must be called when resumed subagent was already cancelled"
    );

    let sub_resumes: Vec<_> = ctrl
        .resumed_calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, sid, _, _)| sid == &sub_id)
        .cloned()
        .collect();
    assert_eq!(
        sub_resumes.len(),
        1,
        "cancelled subagent must NOT be resurrected into Watchdog.subagent_sessions or trigger stalled recovery; resumes={sub_resumes:?}"
    );
    let logs = h.hooks.read_agent_logs("1", 200).unwrap().join("\n");
    assert!(
        !logs.contains(&format!("for subagent {sub_id} (subagent session stalled")),
        "ghost cancelled subagent triggered stalled recovery! Logs:\n{logs}"
    );

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_pause_during_post_replace_host_resume_keeps_slot_and_db_consistent() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("wd-pause-post-replace", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-pause-post", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "PausePostLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-pause-post".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: Some("sm".into()),
    })
    .await
    .unwrap();

    let orig_agent = h.cp.get_agent("1").await.unwrap();
    let orig_cap_pid = orig_agent.pid.expect("initial captain pid");
    let orig_sub_pid = orig_agent.subagent_pid.expect("initial subagent pid");

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http
        .subscribe_project_events("proj-pause-post")
        .await
        .unwrap();

    // Part 1: Pause project while Captain crash recovery is inside post-replace_host resume_session.
    let (gate_cap, mut entered_cap, release_cap) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate_cap);

    let orig_cap_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    orig_cap_host.simulate_crash(Some(137), Some("cap crash before pause"));

    tokio::time::timeout(Duration::from_secs(4), entered_cap.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Captain resume_session")
        .unwrap();

    let new_cap_handle = h.hooks.registry().captain_host("1").unwrap();
    let new_cap_pid = new_cap_handle.pid().map(i64::from).expect("new cap pid");
    assert_ne!(new_cap_pid, orig_cap_pid);
    let new_cap_nonce = new_cap_handle.config.session_nonce.clone().unwrap();

    let paused =
        h.cp.set_project_status("proj-pause-post", "paused")
            .await
            .unwrap();
    assert_eq!(paused.status, "paused");

    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release_cap.send(true);
    tokio::time::sleep(Duration::from_millis(100)).await;

    // While paused, new_cap_handle must stay alive & registered, SQLite pid must match new_cap_pid,
    // lifecycle_status must remain "paused", and nonce must stay valid.
    assert!(new_cap_handle.host.is_alive());
    assert!(h.hooks.is_host_running("1"));
    assert!(Arc::ptr_eq(
        &h.hooks.registry().captain_host("1").unwrap(),
        &new_cap_handle
    ));
    let paused_agent = h.cp.get_agent("1").await.unwrap();
    assert_eq!(paused_agent.lifecycle_status, "paused");
    assert_eq!(paused_agent.pid, Some(new_cap_pid));
    let verify_nonce = http
        .verify_session_nonce(
            &new_cap_nonce,
            "1",
            Some("proj-pause-post"),
            Some("captain"),
        )
        .await
        .unwrap();
    assert_eq!(verify_nonce["valid"], true);

    while let Ok(Ok(Some(ev))) =
        tokio::time::timeout(Duration::from_millis(40), sse.next_event()).await
    {
        assert_ne!(
            ev.kind, "host_resumed",
            "must not emit host_resumed while project is paused: {ev:?}"
        );
    }

    // Resume project -> clean transition to running/idle keeping the same live handle & pid.
    let resumed_proj =
        h.cp.set_project_status("proj-pause-post", "active")
            .await
            .unwrap();
    assert_eq!(resumed_proj.status, "active");
    tokio::time::sleep(Duration::from_millis(60)).await;
    let active_agent = h.cp.get_agent("1").await.unwrap();
    assert!(matches!(
        active_agent.lifecycle_status.as_str(),
        "running" | "idle"
    ));
    assert_eq!(active_agent.pid, Some(new_cap_pid));
    assert!(Arc::ptr_eq(
        &h.hooks.registry().captain_host("1").unwrap(),
        &new_cap_handle
    ));

    // Part 2: Pause project while Subagent crash recovery is inside post-replace_host resume_session.
    let sub =
        h.cp.subagent_spawn("1", "reader", "pause during subagent resume", None)
            .await
            .unwrap();
    let sub_id = sub["subagent_id"].as_str().unwrap().to_owned();
    let d_sub = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < d_sub {
        if h.cp.get_subagent(&sub_id).await.unwrap().status == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (gate_sub, mut entered_sub, release_sub) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Subagent));
    ctrl.behavior.lock().unwrap().resume_gate = Some(gate_sub);

    let orig_sub_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Subagent)
        .unwrap();
    orig_sub_host.simulate_crash(Some(137), Some("sub crash before pause"));

    tokio::time::timeout(Duration::from_secs(4), entered_sub.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Subagent resume_session")
        .unwrap();

    let new_sub_handle = h.hooks.registry().subagent_host("1").unwrap();
    let new_sub_pid = new_sub_handle.pid().map(i64::from).expect("new sub pid");
    assert_ne!(new_sub_pid, orig_sub_pid);

    h.cp.set_project_status("proj-pause-post", "paused")
        .await
        .unwrap();
    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release_sub.send(true);
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(new_sub_handle.host.is_alive());
    assert!(h.hooks.is_subagent_host_running("1"));
    assert!(Arc::ptr_eq(
        &h.hooks.registry().subagent_host("1").unwrap(),
        &new_sub_handle
    ));
    let paused_after_sub = h.cp.get_agent("1").await.unwrap();
    assert_eq!(paused_after_sub.lifecycle_status, "paused");
    assert_eq!(paused_after_sub.subagent_pid, Some(new_sub_pid));

    while let Ok(Ok(Some(ev))) =
        tokio::time::timeout(Duration::from_millis(40), sse.next_event()).await
    {
        assert_ne!(
            ev.kind, "host_resumed",
            "must not emit subagent host_resumed while project is paused: {ev:?}"
        );
    }

    h.cp.set_project_status("proj-pause-post", "active")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        h.cp.get_agent("1").await.unwrap().subagent_pid,
        Some(new_sub_pid)
    );
    assert!(Arc::ptr_eq(
        &h.hooks.registry().subagent_host("1").unwrap(),
        &new_sub_handle
    ));

    h.shutdown().await;
}

#[tokio::test]
async fn subagent_spawn_after_subagent_host_degraded_fails_cleanly_and_does_not_block_fire() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(10))
        .with_max_retries(1);
    let h = RuntimeTestHarness::start("sub-deg-spawn", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-sub-deg", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "SubDegLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-sub-deg".into(),
        harness: HarnessKind::Codex,
        is_leader: false,
        role: "member".into(),
        model: None,
        sub_model: Some("sm".into()),
    })
    .await
    .unwrap();

    // Wait for Captain to become idle so fire_agent only checks active subagents.
    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "idle" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http.subscribe_project_events("proj-sub-deg").await.unwrap();

    ctrl.behavior.lock().unwrap().fail_start_host_role = Some(HostRole::Subagent);
    let orig_sub = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Subagent)
        .unwrap();
    orig_sub.simulate_crash(Some(137), Some("SIGKILL subagent host"));

    let mut saw_degraded = false;
    let d_deg = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d_deg {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(80), sse.next_event()).await
        {
            if ev.kind == "subagent_host_degraded" && ev.agent_id.as_deref() == Some("1") {
                saw_degraded = true;
                break;
            }
        }
    }
    assert!(saw_degraded, "expected subagent_host_degraded SSE");
    assert!(h.hooks.registry().subagent_host("1").is_none());
    assert!(h.hooks.is_host_running("1"));

    // Calling subagent_spawn while subagent host is degraded must return an explicit error
    // and leave ZERO "queued" or "running" subagents in SQLite.
    let err =
        h.cp.subagent_spawn("1", "worker", "should fail cleanly", None)
            .await
            .unwrap_err();
    assert_eq!(
        err.code(),
        "subagent_host_degraded",
        "unexpected error: {err}"
    );

    let all_subs = h.cp.list_subagents(Some("1"), None, None).await.unwrap();
    assert!(
        all_subs
            .iter()
            .all(|s| !matches!(s.status.as_str(), "queued" | "running")),
        "no queued/running subagent may remain after subagent_host_degraded spawn: {all_subs:?}"
    );
    assert!(
        all_subs.iter().any(|s| s.status == "failed"
            && s.error_text
                .as_deref()
                .is_some_and(|e| e.contains("degraded/unavailable"))),
        "expected failed subagent record explaining degraded subagent host: {all_subs:?}"
    );

    let mut saw_sub_failed = false;
    let d_sf = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < d_sf {
        if let Ok(Ok(Some(ev))) =
            tokio::time::timeout(Duration::from_millis(60), sse.next_event()).await
        {
            if ev.kind == "subagent_failed" && ev.agent_id.as_deref() == Some("1") {
                saw_sub_failed = true;
                break;
            }
        }
    }
    assert!(saw_sub_failed, "expected subagent_failed SSE");

    // Wait for any subagent_failed wakeup turn on Captain to complete back to idle before firing.
    let d_cap_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_cap_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // fire_agent must succeed cleanly without agent_busy:active_subagents.
    let fired = h.cp.fire_agent("1", true).await.unwrap();
    assert!(fired.fired);

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_pause_before_captain_resume_session_delivers_wakeup_after_project_resume() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("wd-pause-pre-sess", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    ctrl.behavior.lock().unwrap().auto_complete_initial = true;
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-pause-presess", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "PausePreSessLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-pause-presess".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Wait for initial turn completion so Captain is idle (captain_turn_active == false).
    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let turn_active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !turn_active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    let http = h.http_client.as_ref().unwrap();
    let mut sse = http
        .subscribe_project_events("proj-pause-presess")
        .await
        .unwrap();

    // Pause between replace_host_if_current and cold start_session by holding resume_session
    // (which fails with fail_resume_session=true) on a barrier before start_session initializes
    // any session on new_handle.
    let (gate, mut entered, release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = true;
        b.resume_gate = Some(gate);
    }

    let orig_cap_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    let orig_cap_handle = h.hooks.registry().captain_host("1").unwrap();
    let previous_sid = h.cp.get_agent("1").await.unwrap().host_session_id.unwrap();
    orig_cap_host.simulate_crash(Some(137), Some("cap crash before pre-session pause"));

    tokio::time::timeout(Duration::from_secs(4), entered.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Captain resume_session after replace_host_if_current")
        .unwrap();

    let new_cap_handle = h.hooks.registry().captain_host("1").unwrap();
    assert!(!Arc::ptr_eq(&new_cap_handle, &orig_cap_handle));
    let new_cap_pid = new_cap_handle.pid().map(i64::from).expect("new cap pid");

    // Pause project BEFORE cold start_session has initialized any session on new_cap_handle.
    let paused =
        h.cp.set_project_status("proj-pause-presess", "paused")
            .await
            .unwrap();
    assert_eq!(paused.status, "paused");

    // The watchdog publishes the replacement PID before it attempts resume.
    // The database and registry can still agree on the previous session here.
    let ready_session = || async {
        let agent = h.cp.get_agent("1").await.unwrap();
        let slot = h.hooks.registry().slot_state("1")?;
        let sid = slot.captain_session_id?;
        (!slot.captain_session_initializing
            && agent.pid == Some(new_cap_pid)
            && agent.host_session_id.as_ref() == Some(&sid))
        .then_some(sid)
    };
    assert_eq!(ready_session().await, None, "resume is still blocked");

    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release.send(true);

    let initialized_sid = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let Some(sid) = ready_session().await {
                break sid;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("paused cold start must initialize and persist the replacement session");

    assert_ne!(
        initialized_sid, previous_sid,
        "forced cold start reused a stale session"
    );
    assert!(new_cap_handle.host.is_alive());
    assert_eq!(
        h.cp.get_agent("1").await.unwrap().lifecycle_status,
        "paused"
    );

    // Zero host_resumed SSE events may be emitted while paused.
    while let Ok(Ok(Some(ev))) =
        tokio::time::timeout(Duration::from_millis(40), sse.next_event()).await
    {
        assert_ne!(
            ev.kind, "host_resumed",
            "must not emit host_resumed while paused: {ev:?}"
        );
    }

    // Verify DB-level conditional guard prevents paused-runtime updates when lifecycle != paused or project mismatches.
    let stale_guard_check =
        h.cp.update_agent_host_runtime_if_paused(
            "1",
            "wrong-project",
            None,
            Some(Some(999_999)),
            None,
            Some(Some("bogus-sid".into())),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(stale_guard_check.pid, Some(new_cap_pid));
    assert_eq!(
        stale_guard_check.host_session_id.as_deref(),
        Some(initialized_sid.as_str())
    );

    // Resume project and send a human message to the idle Captain.
    let resumed =
        h.cp.set_project_status("proj-pause-presess", "active")
            .await
            .unwrap();
    assert_eq!(resumed.status, "active");

    h.cp.send_human_message(
        "proj-pause-presess",
        "req-post-resume",
        json!({ "text": "hello leader after pause-resume" }),
    )
    .await
    .unwrap();

    // Verify send_prompt delivered cleanly to the initialized session with ZERO SessionNotFound errors.
    let d_wake = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|(_, _, _, res)| res.is_ok()),
            "unexpected send_prompt failure (e.g. SessionNotFound): {calls:?}"
        );
        if calls.iter().any(|(kind, sid, prompt, res)| {
            *kind == HarnessKind::Codex
                && sid == &initialized_sid
                && prompt.contains("hello leader after pause-resume")
                && res.is_ok()
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_wake,
            "timed out waiting for wakeup send_prompt delivery; calls={calls:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Also confirm update_agent_host_runtime_if_paused refuses to overwrite once lifecycle is no longer paused.
    let active_guard_check =
        h.cp.update_agent_host_runtime_if_paused(
            "1",
            "proj-pause-presess",
            Some("paused"),
            Some(Some(888_888)),
            None,
            Some(Some("stale-sid".into())),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_ne!(active_guard_check.lifecycle_status, "paused");
    assert_eq!(active_guard_check.pid, Some(new_cap_pid));
    assert_eq!(
        active_guard_check.host_session_id.as_deref(),
        Some(initialized_sid.as_str())
    );

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_paused_resume_and_start_both_fail_preserves_buffered_and_post_resume_wakeups() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(40))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("wd-paused-both-fail-wakeup", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        ctrl.behavior.lock().unwrap().auto_complete_prompts = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-both-fail", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "BothFailLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-both-fail".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Wait for initial Captain hire turn to finish cleanly -> idle.
    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    let (gate, mut entered, release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = true;
        b.fail_start_session = true;
        b.resume_gate = Some(gate);
    }

    let orig_cap_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    orig_cap_host.simulate_crash(Some(137), Some("crash before paused both-fail"));

    tokio::time::timeout(Duration::from_secs(4), entered.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Captain resume_session")
        .unwrap();

    let failed_handle = h.hooks.registry().captain_host("1").unwrap();
    // Pause while inside resume_session, then release so both resume_session and start_session fail while paused.
    h.cp.set_project_status("proj-both-fail", "paused")
        .await
        .unwrap();
    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release.send(true);

    // Wait for paused both-fail path to stop failed_handle (!is_alive()) and clear session.
    let d_stop = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_stop {
        let a = h.cp.get_agent("1").await.unwrap();
        if !failed_handle.host.is_alive()
            && a.pid.is_none()
            && a.host_session_id.is_none()
            && a.last_error
                .as_deref()
                .is_some_and(|e| e.contains("paused recovery session failed"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(!failed_handle.host.is_alive());
    assert_eq!(
        h.cp.get_agent("1").await.unwrap().lifecycle_status,
        "paused"
    );

    // Probe 5: Wakeup sent while paused and Captain host is stopped (!is_alive()) must be buffered, NOT dropped.
    h.cp.send_human_message(
        "proj-both-fail",
        "req-probe5-buffered",
        json!({ "text": "WAKEUP_BUFFERED_WHILE_PAUSED" }),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        ctrl.send_prompt_calls.lock().unwrap().is_empty(),
        "must not deliver wakeup while project is paused"
    );

    // Allow recovery on resume (testing resume_session recovery path) and unpause project.
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = false;
        b.fail_start_session = false;
    }
    h.cp.set_project_status("proj-both-fail", "active")
        .await
        .unwrap();

    // Probe 5c: Wakeup sent IMMEDIATELY after resume_project (before Watchdog respawns Captain)
    // must ALSO be preserved in wakeup_queue (without dropping on !is_alive()) and delivered cleanly!
    h.cp.send_human_message(
        "proj-both-fail",
        "req-probe5c-post-resume",
        json!({ "text": "WAKEUP_POST_RESUME_PRE_RESPAWN" }),
    )
    .await
    .unwrap();

    let d_deliver = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        let delivered: Vec<String> = calls
            .iter()
            .filter_map(|(_, _, p, res)| if res.is_ok() { Some(p.clone()) } else { None })
            .collect();
        let has_buffered = delivered
            .iter()
            .position(|p| p.contains("WAKEUP_BUFFERED_WHILE_PAUSED"));
        let has_post = delivered
            .iter()
            .position(|p| p.contains("WAKEUP_POST_RESUME_PRE_RESPAWN"));
        if let (Some(i1), Some(i2)) = (has_buffered, has_post) {
            assert!(
                i1 < i2,
                "buffered wakeup must be delivered before post-resume wakeup: {delivered:?}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_deliver,
            "timed out waiting for buffered + post-resume wakeups; calls={calls:?}, slot_q={:?}",
            h.hooks.registry().slot_state("1").map(|s| s.wakeup_queue)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Wait for turns to drain back to idle with empty wakeup_queue.
    let d_settled = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_settled {
        let a = h.cp.get_agent("1").await.unwrap();
        let slot = h.hooks.registry().slot_state("1").unwrap();
        if a.lifecycle_status == "idle" && !slot.captain_turn_active && slot.wakeup_queue.is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let final_agent = h.cp.get_agent("1").await.unwrap();
    let final_slot = h.hooks.registry().slot_state("1").unwrap();
    assert_eq!(final_agent.lifecycle_status, "idle");
    assert!(!final_slot.captain_turn_active);
    assert!(final_slot.wakeup_queue.is_empty());
    assert!(h.hooks.is_host_running("1"));

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_paused_host_exit_cold_fallback_preserves_buffered_and_post_resume_wakeups() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(40))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("wd-paused-exit-cold", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        ctrl.behavior.lock().unwrap().auto_complete_prompts = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-paused-exit", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "PausedExitLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-paused-exit".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Pause project first, THEN Captain host exits while paused (notify_host_exited defers respawn).
    h.cp.set_project_status("proj-paused-exit", "paused")
        .await
        .unwrap();
    let orig_cap = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    orig_cap.simulate_crash(Some(137), Some("exited while paused"));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!h.hooks.is_host_running("1"));

    // Wakeup while paused with dead Captain host.
    h.cp.send_human_message(
        "proj-paused-exit",
        "req-exit-paused-1",
        json!({ "text": "WAKEUP_PAUSED_DEAD_HOST" }),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Force cold start_session path on resume respawn (resume_session fails, start_session succeeds).
    ctrl.behavior.lock().unwrap().fail_resume_session = true;
    h.cp.set_project_status("proj-paused-exit", "active")
        .await
        .unwrap();

    // Immediate post-resume wakeup before respawn completes.
    h.cp.send_human_message(
        "proj-paused-exit",
        "req-exit-post-2",
        json!({ "text": "WAKEUP_AFTER_RESUME_COLD" }),
    )
    .await
    .unwrap();

    let d_deliver = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        let delivered: Vec<String> = calls
            .iter()
            .filter_map(|(_, _, p, res)| if res.is_ok() { Some(p.clone()) } else { None })
            .collect();
        if let (Some(i1), Some(i2)) = (
            delivered
                .iter()
                .position(|p| p.contains("WAKEUP_PAUSED_DEAD_HOST")),
            delivered
                .iter()
                .position(|p| p.contains("WAKEUP_AFTER_RESUME_COLD")),
        ) {
            assert!(i1 < i2, "FIFO order broken: {delivered:?}");
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_deliver,
            "timed out waiting for cold-respawn wakeup delivery; calls={calls:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_headless_fallback_paused_crash_recovery_skips_turn_and_recovers_on_resume() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(20))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("wd-hl-paused", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.host_mode = Some(HostExecutionMode::HeadlessFallback);
        b.auto_complete_prompts = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-hl-paused", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "HeadlessLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-hl-paused".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Record baseline start_session count before crash.
    let starts_before = ctrl.started_sessions.lock().unwrap().len();

    // Hold inside resume_session (with fail_resume_session = true) so we pause deterministically
    // after replace_host_if_current installed the HeadlessFallback handle and before cold start_session.
    let (gate, mut entered, release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = true;
        b.resume_gate = Some(gate);
    }
    let orig_cap = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    orig_cap.simulate_crash(Some(137), Some("headless crash before pause"));

    tokio::time::timeout(Duration::from_secs(4), entered.wait_for(|n| *n >= 1))
        .await
        .expect("watchdog must enter Captain resume_session")
        .unwrap();

    h.cp.set_project_status("proj-hl-paused", "paused")
        .await
        .unwrap();
    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = release.send(true);

    // Wait for paused HeadlessFallback branch to stop new_handle and reconcile DB.
    let d_paused = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_paused {
        let a = h.cp.get_agent("1").await.unwrap();
        if !h.hooks.is_host_running("1")
            && a.lifecycle_status == "paused"
            && a.pid.is_none()
            && a.recovery_attempts >= 1
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    ctrl.behavior.lock().unwrap().fail_resume_session = false;
    assert!(!h.hooks.is_host_running("1"));
    assert_eq!(
        h.cp.get_agent("1").await.unwrap().lifecycle_status,
        "paused"
    );
    assert_eq!(
        ctrl.started_sessions.lock().unwrap().len(),
        starts_before,
        "HeadlessFallback paused recovery must NOT call start_session while paused"
    );

    // Wakeup buffered while paused -> resume_project -> Watchdog respawns Captain and delivers wakeup!
    h.cp.send_human_message(
        "proj-hl-paused",
        "req-hl-wake",
        json!({ "text": "WAKEUP_HEADLESS_AFTER_RESUME" }),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    h.cp.set_project_status("proj-hl-paused", "active")
        .await
        .unwrap();

    let d_wake = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        if calls
            .iter()
            .any(|(_, _, p, res)| p.contains("WAKEUP_HEADLESS_AFTER_RESUME") && res.is_ok())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_wake,
            "timed out waiting for HeadlessFallback wakeup after resume: calls={calls:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    h.shutdown().await;
}

#[tokio::test]
async fn deliver_prompt_in_flight_crash_handoffs_to_idle_and_recovering_replacement_host() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("in-flight-handoff", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-p4-handoff", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "HandoffLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-p4-handoff".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Wait for initial hire turn to settle -> idle.
    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    // --- Part 1 (Probe 4): Replacement host H2 is already idle when orig.send_prompt returns Err(HostStopped) ---
    let (sp_gate1, mut sp_entered1, sp_release1) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    ctrl.behavior.lock().unwrap().send_prompt_gate = Some(sp_gate1);

    let orig_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    let orig_handle = h.hooks.registry().captain_host("1").unwrap();

    h.cp.send_human_message(
        "proj-p4-handoff",
        "req-p4-idle-h2",
        json!({ "text": "P4_IN_FLIGHT_PROMPT" }),
    )
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(4), sp_entered1.wait_for(|n| *n >= 1))
        .await
        .expect("orig.send_prompt must enter send_prompt_gate")
        .unwrap();

    // Crash orig while orig.send_prompt is still blocked in flight, and let Watchdog respawn H2 to idle.
    orig_host.simulate_crash(
        Some(137),
        Some("crash while send_prompt in flight (probe 4)"),
    );

    let d_h2_idle = tokio::time::Instant::now() + Duration::from_secs(4);
    let h2_handle = loop {
        let cur = h.hooks.registry().captain_host("1");
        let slot = h.hooks.registry().slot_state("1");
        let agent = h.cp.get_agent("1").await.unwrap();
        if let (Some(cur_h), Some(sl)) = (cur, slot) {
            if !Arc::ptr_eq(&cur_h, &orig_handle)
                && cur_h.host.is_alive()
                && !sl.captain_turn_active
                && !sl.captain_session_initializing
                && agent.lifecycle_status == "idle"
            {
                break cur_h;
            }
        }
        assert!(
            tokio::time::Instant::now() < d_h2_idle,
            "timed out waiting for H2 to finish recovery turn and reach idle"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    // Release orig.send_prompt so it sees !alive and returns Err(HostStopped("mock host not alive")).
    ctrl.behavior.lock().unwrap().send_prompt_gate = None;
    let _ = sp_release1.send(true);

    let d_p4 = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        if calls
            .iter()
            .any(|(_, _, p, res)| p.contains("P4_IN_FLIGHT_PROMPT") && res.is_ok())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_p4,
            "P4_IN_FLIGHT_PROMPT was dropped instead of handing off to idle H2! calls={calls:?}, slot={:?}",
            h.hooks.registry().slot_state("1").map(|s| (s.captain_turn_active, s.wakeup_queue))
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Settle back to idle before Part 2.
    let d_settle1 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_settle1 {
        let a = h.cp.get_agent("1").await.unwrap();
        let sl = h.hooks.registry().slot_state("1").unwrap();
        if a.lifecycle_status == "idle" && !sl.captain_turn_active && sl.wakeup_queue.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(Arc::ptr_eq(
        &h.hooks.registry().captain_host("1").unwrap(),
        &h2_handle
    ));

    // --- Part 2 (Probe 4b): Replacement host H3 is STILL mid-resume_session (captain_turn_active == true) ---
    let (sp_gate2, mut sp_entered2, sp_release2) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    let (res_gate2, mut res_entered2, res_release2) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.send_prompt_gate = Some(sp_gate2);
        b.resume_gate = Some(res_gate2);
    }

    let h2_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();

    h.cp.send_human_message(
        "proj-p4-handoff",
        "req-p4b-active-h3",
        json!({ "text": "P4B_IN_FLIGHT_PROMPT" }),
    )
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(4), sp_entered2.wait_for(|n| *n >= 1))
        .await
        .expect("H2.send_prompt must enter send_prompt_gate")
        .unwrap();

    // Crash H2 while H2.send_prompt is blocked; Watchdog installs H3 and holds inside H3.resume_session.
    h2_host.simulate_crash(
        Some(137),
        Some("crash while send_prompt in flight (probe 4b)"),
    );

    tokio::time::timeout(Duration::from_secs(4), res_entered2.wait_for(|n| *n >= 1))
        .await
        .expect("Watchdog must enter H3.resume_session")
        .unwrap();

    let h3_handle = h.hooks.registry().captain_host("1").unwrap();
    assert!(!Arc::ptr_eq(&h3_handle, &h2_handle));
    assert!(
        h.hooks
            .registry()
            .slot_state("1")
            .unwrap()
            .captain_turn_active,
        "H3 must have captain_turn_active == true while inside resume_session"
    );

    // Release H2.send_prompt WHILE H3 is still blocked inside resume_session!
    ctrl.behavior.lock().unwrap().send_prompt_gate = None;
    let _ = sp_release2.send(true);

    // Wait for H2.send_prompt's Err(HostStopped) to be recorded by MockHarnessHost and processed.
    let d_err = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_err {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        if calls
            .iter()
            .any(|(_, _, p, res)| p.contains("P4B_IN_FLIGHT_PROMPT") && res.is_err())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Verify H3's captain_turn_active was NOT clobbered to false, and P4B_IN_FLIGHT_PROMPT is queued!
    let slot_mid_recovery = h.hooks.registry().slot_state("1").unwrap();
    assert!(
        slot_mid_recovery.captain_turn_active,
        "H3 captain_turn_active must stay true while H3 is in resume_session! queue={:?}",
        slot_mid_recovery.wakeup_queue
    );
    assert!(
        slot_mid_recovery
            .wakeup_queue
            .iter()
            .any(|p| p.contains("P4B_IN_FLIGHT_PROMPT")),
        "P4B_IN_FLIGHT_PROMPT must be requeued in H3 wakeup_queue while H3 recovers: {:?}",
        slot_mid_recovery.wakeup_queue
    );

    // Now release H3.resume_session and verify P4B_IN_FLIGHT_PROMPT is delivered on H3!
    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = res_release2.send(true);

    let d_p4b = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        if calls
            .iter()
            .any(|(_, _, p, res)| p.contains("P4B_IN_FLIGHT_PROMPT") && res.is_ok())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_p4b,
            "timed out waiting for P4B_IN_FLIGHT_PROMPT delivery on H3; calls={calls:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let d_settle2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_settle2 {
        let a = h.cp.get_agent("1").await.unwrap();
        let sl = h.hooks.registry().slot_state("1").unwrap();
        if a.lifecycle_status == "idle" && !sl.captain_turn_active && sl.wakeup_queue.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let final_slot = h.hooks.registry().slot_state("1").unwrap();
    assert!(!final_slot.captain_turn_active);
    assert!(!final_slot.captain_session_initializing);
    assert!(final_slot.wakeup_queue.is_empty());

    h.shutdown().await;
}

#[tokio::test]
async fn drain_resumed_project_waits_for_watchdog_paused_session_init_no_duplicate_start() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("drain-waits-paused-init", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-p5-init", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "PausedInitLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-p5-init".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Wait for initial Captain hire turn to settle -> idle.
    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    // Hold inside Watchdog's resume_session (which fails with fail_resume_session=true),
    // then pause project and arm start_session_gate to hold inside Watchdog's cold start_session.
    let (res_gate, mut res_entered, res_release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    let (ss_gate, mut ss_entered, ss_release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = true;
        b.resume_gate = Some(res_gate);
        b.start_session_gate = Some(ss_gate);
    }

    let orig_cap = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    let orig_handle = h.hooks.registry().captain_host("1").unwrap();
    orig_cap.simulate_crash(
        Some(137),
        Some("crash before paused cold init (probe 5/5b)"),
    );

    tokio::time::timeout(Duration::from_secs(4), res_entered.wait_for(|n| *n >= 1))
        .await
        .expect("Watchdog must enter resume_session after replacing host")
        .unwrap();

    let h2_handle = h.hooks.registry().captain_host("1").unwrap();
    assert!(!Arc::ptr_eq(&h2_handle, &orig_handle));
    assert!(
        h.hooks
            .registry()
            .slot_state("1")
            .unwrap()
            .captain_session_initializing,
        "captain_session_initializing must be true while Watchdog initializes replacement host"
    );

    // Pause project and buffer a wakeup while paused.
    h.cp.set_project_status("proj-p5-init", "paused")
        .await
        .unwrap();
    h.cp.send_human_message(
        "proj-p5-init",
        "req-p5-buffered",
        json!({ "text": "P5_BUFFERED_WAKEUP" }),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;

    let starts_before = ctrl.started_sessions.lock().unwrap().len();

    // Release resume_session (fails -> falls through to cold start_session with paused_before_cold=true).
    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = res_release.send(true);

    tokio::time::timeout(Duration::from_secs(4), ss_entered.wait_for(|n| *n >= 1))
        .await
        .expect("Watchdog must enter paused cold start_session")
        .unwrap();

    // Verify captain_turn_active == false AND captain_session_initializing == true while cold start_session is in flight.
    let slot_during_init = h.hooks.registry().slot_state("1").unwrap();
    assert!(!slot_during_init.captain_turn_active);
    assert!(slot_during_init.captain_session_initializing);

    // Probe 5 & 5b: Resume project + send immediate post-resume wakeup WHILE Watchdog's cold start_session is in flight!
    h.cp.set_project_status("proj-p5-init", "active")
        .await
        .unwrap();
    h.cp.send_human_message(
        "proj-p5-init",
        "req-p5b-post-resume",
        json!({ "text": "P5B_POST_RESUME_WAKEUP" }),
    )
    .await
    .unwrap();

    // Give drain_resumed_project & deliver_prompt time to run concurrently while start_session_gate is held.
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Assert NO send_prompt (no SessionNotFound!) and NO duplicate start_session occurred while init is in flight!
    assert!(
        ctrl.send_prompt_calls.lock().unwrap().is_empty(),
        "drain_resumed_project/deliver_prompt must NOT send_prompt while Watchdog session init is in flight: {:?}",
        ctrl.send_prompt_calls.lock().unwrap()
    );
    assert_eq!(
        ctrl.started_sessions.lock().unwrap().len(),
        starts_before,
        "must NOT invoke duplicate concurrent start_session while Watchdog start_session is in flight"
    );

    // Release Watchdog's cold start_session!
    ctrl.behavior.lock().unwrap().start_session_gate = None;
    let _ = ss_release.send(true);

    // Verify both wakeups are delivered in strict FIFO order to Watchdog's single cold-started session!
    let d_deliver = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|(_, _, _, res)| res.is_ok()),
            "unexpected send_prompt failure (SessionNotFound): {calls:?}"
        );
        let delivered: Vec<String> = calls.iter().map(|(_, _, p, _)| p.clone()).collect();
        if let (Some(i1), Some(i2)) = (
            delivered
                .iter()
                .position(|p| p.contains("P5_BUFFERED_WAKEUP")),
            delivered
                .iter()
                .position(|p| p.contains("P5B_POST_RESUME_WAKEUP")),
        ) {
            assert!(i1 < i2, "FIFO order broken: {delivered:?}");
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_deliver,
            "timed out waiting for FIFO wakeup delivery after paused cold init; calls={calls:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Verify ONLY 1 cold start_session happened (no "cap-1-wakeup-..." duplicate session).
    let all_starts = ctrl.started_sessions.lock().unwrap().clone();
    let new_starts: Vec<_> = all_starts.into_iter().skip(starts_before).collect();
    assert_eq!(
        new_starts.len(),
        1,
        "expected exactly 1 Watchdog cold start_session, got {}: {:?}",
        new_starts.len(),
        new_starts
            .iter()
            .map(|(_, s)| (&s.session_id, &s.initial_prompt))
            .collect::<Vec<_>>()
    );
    assert!(
        new_starts[0].1.session_id.starts_with("cap-1-host-"),
        "expected Watchdog cold session id cap-1-host-*, got {}",
        new_starts[0].1.session_id
    );
    assert!(
        new_starts[0].1.initial_prompt.is_empty(),
        "paused_before_cold start_session must have empty initial_prompt, got {:?}",
        new_starts[0].1.initial_prompt
    );

    let d_settled = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_settled {
        let a = h.cp.get_agent("1").await.unwrap();
        let sl = h.hooks.registry().slot_state("1").unwrap();
        if a.lifecycle_status == "idle"
            && !sl.captain_turn_active
            && !sl.captain_session_initializing
            && sl.wakeup_queue.is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let final_slot = h.hooks.registry().slot_state("1").unwrap();
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");
    assert!(!final_slot.captain_turn_active);
    assert!(!final_slot.captain_session_initializing);
    assert!(final_slot.wakeup_queue.is_empty());

    h.shutdown().await;
}

#[tokio::test]
async fn probe_a_started_turn_completed_before_commit_strands_wakeup() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("probe-a-completed-before-commit", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-pa", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "ProbeALead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-pa".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Wait for initial Captain hire turn to settle -> idle.
    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    let persisted_sid =
        h.cp.get_agent("1")
            .await
            .unwrap()
            .host_session_id
            .expect("initial host_session_id must be persisted");

    // Hold Watchdog inside new_host.resume_session (started_turn == true), with auto_complete_prompts disabled
    // so we deterministically emit HostEvent::Completed BEFORE Watchdog commits sinfo.session_id.
    let (res_gate, mut res_entered, res_release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_prompts = false;
        b.resume_gate = Some(res_gate);
    }

    let orig_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    let orig_handle = h.hooks.registry().captain_host("1").unwrap();
    orig_host.simulate_crash(
        Some(137),
        Some("crash for probe A started_turn completed before commit"),
    );

    tokio::time::timeout(Duration::from_secs(4), res_entered.wait_for(|n| *n >= 1))
        .await
        .expect("Watchdog must enter new_host.resume_session")
        .unwrap();

    let new_handle = h.hooks.registry().captain_host("1").unwrap();
    assert!(!Arc::ptr_eq(&new_handle, &orig_handle));
    let slot_in_resume = h.hooks.registry().slot_state("1").unwrap();
    assert!(slot_in_resume.captain_turn_active);
    assert!(slot_in_resume.captain_session_initializing);

    let new_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    assert!(!Arc::ptr_eq(&new_host, &orig_host));

    // Emit HostEvent::Completed BEFORE Watchdog clears captain_session_initializing.
    new_host.emit(HostEvent::Completed {
        session_id: persisted_sid,
        output: "early recovery completion".into(),
        external_session_id: None,
    });

    // Wait for listener's pop_next_captain_wakeup_or_idle_if_matching to clear captain_turn_active = false
    // while captain_session_initializing remains true.
    let d_turn_cleared = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let sl = h.hooks.registry().slot_state("1").unwrap();
        if !sl.captain_turn_active {
            assert!(
                sl.captain_session_initializing,
                "captain_session_initializing must still be true before resume_gate releases"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_turn_cleared,
            "timed out waiting for HostEvent::Completed to clear captain_turn_active"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Send a wakeup while captain_session_initializing == true && captain_turn_active == false.
    h.cp.send_human_message(
        "proj-pa",
        "req-probe-a",
        json!({ "text": "PROBE_A_STRANDED" }),
    )
    .await
    .unwrap();

    let d_queued = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let sl = h.hooks.registry().slot_state("1").unwrap();
        if sl
            .wakeup_queue
            .iter()
            .any(|p| p.contains("PROBE_A_STRANDED"))
        {
            assert!(!sl.captain_turn_active);
            assert!(sl.captain_session_initializing);
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_queued,
            "timed out waiting for PROBE_A_STRANDED to enter wakeup_queue"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        ctrl.send_prompt_calls.lock().unwrap().is_empty(),
        "must NOT dispatch send_prompt before Watchdog commits session: {:?}",
        ctrl.send_prompt_calls.lock().unwrap()
    );

    // Re-enable auto_complete_prompts for the drained wakeup turn, then release resume_gate.
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_prompts = true;
        b.resume_gate = None;
    }
    let _ = res_release.send(true);

    let d_delivered = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        if calls
            .iter()
            .any(|(_, _, p, res)| p.contains("PROBE_A_STRANDED") && res.is_ok())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_delivered,
            "PROBE_A_STRANDED was stranded after Watchdog commit! calls={calls:?}, slot={:?}",
            h.hooks.registry().slot_state("1").map(|s| (
                s.captain_turn_active,
                s.captain_session_initializing,
                s.wakeup_queue
            ))
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let d_settled = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_settled {
        let a = h.cp.get_agent("1").await.unwrap();
        let sl = h.hooks.registry().slot_state("1").unwrap();
        if a.lifecycle_status == "idle"
            && !sl.captain_turn_active
            && !sl.captain_session_initializing
            && sl.wakeup_queue.is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let final_slot = h.hooks.registry().slot_state("1").unwrap();
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");
    assert!(!final_slot.captain_turn_active);
    assert!(!final_slot.captain_session_initializing);
    assert!(final_slot.wakeup_queue.is_empty());

    h.shutdown().await;
}

#[tokio::test]
async fn watchdog_pause_mid_recovery_turn_preserves_turn_active_no_concurrent_overlap() {
    let wd_cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("pause-mid-rec-turn", wd_cfg, true).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = false;
        b.reject_concurrent_turns = true;
    }
    ctrl.register_all(&h.hooks);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-pmrt", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "PauseMidRecLead").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-pmrt".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Wait for initial Captain hire turn to settle -> idle.
    let d_idle = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_idle {
        let a = h.cp.get_agent("1").await.unwrap();
        let active = h
            .hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active);
        if a.lifecycle_status == "idle" && !active {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    let persisted_sid =
        h.cp.get_agent("1")
            .await
            .unwrap()
            .host_session_id
            .expect("initial host_session_id must be persisted");

    // Hold Watchdog inside new_host.resume_session with paused_before_session == false
    // (non-empty recovery turn) and auto_complete_prompts == false.
    let (res_gate, mut res_entered, res_release) =
        ResumeGate::new(Some(HarnessKind::Codex), Some(HostRole::Captain));
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_prompts = false;
        b.resume_gate = Some(res_gate);
    }

    let orig_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    let orig_handle = h.hooks.registry().captain_host("1").unwrap();
    orig_host.simulate_crash(Some(137), Some("crash for pause mid recovery turn test"));

    tokio::time::timeout(Duration::from_secs(4), res_entered.wait_for(|n| *n >= 1))
        .await
        .expect("Watchdog must enter new_host.resume_session")
        .unwrap();

    let new_handle = h.hooks.registry().captain_host("1").unwrap();
    assert!(!Arc::ptr_eq(&new_handle, &orig_handle));
    let new_pid = new_handle.pid().map(i64::from).expect("new captain pid");
    let new_host = ctrl
        .latest_alive_host(HarnessKind::Codex, HostRole::Captain)
        .unwrap();
    assert!(!Arc::ptr_eq(&new_host, &orig_host));

    // Pause project BEFORE releasing resume_gate, and buffer a message while paused.
    let paused_proj =
        h.cp.set_project_status("proj-pmrt", "paused")
            .await
            .unwrap();
    assert_eq!(paused_proj.status, "paused");
    h.cp.send_human_message(
        "proj-pmrt",
        "req-pmrt-buffered",
        json!({ "text": "PMRT_BUFFERED_MSG" }),
    )
    .await
    .unwrap();

    // Release resume_gate: resume_session starts the non-empty recovery turn (in_flight_turns=1)
    // and Watchdog commits sinfo.session_id while paused.
    ctrl.behavior.lock().unwrap().resume_gate = None;
    let _ = res_release.send(true);

    let d_committed = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let sl = h.hooks.registry().slot_state("1").unwrap();
        let ag = h.cp.get_agent("1").await.unwrap();
        if !sl.captain_session_initializing
            && sl.captain_session_id.is_some()
            && ag.pid == Some(new_pid)
        {
            assert!(
                sl.captain_turn_active,
                "captain_turn_active must stay true after Watchdog commits paused in-flight recovery turn"
            );
            assert!(sl.paused);
            assert_eq!(ag.lifecycle_status, "paused");
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_committed,
            "timed out waiting for Watchdog to commit recovery session while paused"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    assert_eq!(new_host.in_flight_turns(), 1);
    assert_eq!(new_host.max_concurrent_turns(), 1);
    assert!(ctrl.send_prompt_calls.lock().unwrap().is_empty());

    // Enable auto_complete_prompts for the buffered message once it is eventually dispatched,
    // then resume the project while the recovery turn has NOT completed yet.
    ctrl.behavior.lock().unwrap().auto_complete_prompts = true;
    let resumed_proj =
        h.cp.set_project_status("proj-pmrt", "active")
            .await
            .unwrap();
    assert_eq!(resumed_proj.status, "active");

    // Verify buffered message is NOT dispatched while the recovery turn is still in flight.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        ctrl.send_prompt_calls.lock().unwrap().is_empty(),
        "buffered message must NOT be dispatched before HostEvent::Completed for recovery turn: {:?}",
        ctrl.send_prompt_calls.lock().unwrap()
    );
    assert_eq!(new_host.in_flight_turns(), 1);
    assert_eq!(new_host.max_concurrent_turns(), 1);
    assert!(
        h.hooks
            .registry()
            .slot_state("1")
            .is_some_and(|s| s.captain_turn_active),
        "captain_turn_active must stay true until HostEvent::Completed"
    );
    assert_eq!(
        h.cp.get_agent("1").await.unwrap().lifecycle_status,
        "running"
    );

    // Fire HostEvent::Completed for the recovery turn; buffered message should now be dispatched.
    new_host.emit(HostEvent::Completed {
        session_id: persisted_sid,
        output: "recovery turn completed".into(),
        external_session_id: None,
    });

    let d_delivered = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let calls = ctrl.send_prompt_calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|(_, _, _, res)| res.is_ok()),
            "unexpected send_prompt failure / overlap: {calls:?}"
        );
        if calls
            .iter()
            .any(|(_, _, p, res)| p.contains("PMRT_BUFFERED_MSG") && res.is_ok())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < d_delivered,
            "timed out waiting for PMRT_BUFFERED_MSG delivery after recovery Completed; calls={calls:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let d_settled = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d_settled {
        let a = h.cp.get_agent("1").await.unwrap();
        let sl = h.hooks.registry().slot_state("1").unwrap();
        if a.lifecycle_status == "idle"
            && !sl.captain_turn_active
            && !sl.captain_session_initializing
            && sl.wakeup_queue.is_empty()
            && new_host.in_flight_turns() == 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let final_slot = h.hooks.registry().slot_state("1").unwrap();
    assert_eq!(
        new_host.max_concurrent_turns(),
        1,
        "expected zero concurrent turn overlaps on new_host"
    );
    assert_eq!(new_host.in_flight_turns(), 0);
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");
    assert!(!final_slot.captain_turn_active);
    assert!(!final_slot.captain_session_initializing);
    assert!(final_slot.wakeup_queue.is_empty());

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secretary_rebuilds_the_selected_project_after_host_and_model_switch() {
    let h = RuntimeTestHarness::start("subjects", WatchdogConfig::default(), false).await;
    for (i, project) in ["alpha", "beta"].iter().enumerate() {
        let dir = h.ws.root.join(project);
        init_git_repo(&dir);
        h.cp.create_project(project, &dir, false).await.unwrap();
        h.cp.secretary_request(json!({"action":"track","project":project,
             "request_id":format!("goal-{i}"),"text":format!("private-{project}"),"waiting_for":"87"})).await.unwrap();
        h.cp.secretary_request(json!({"action":"remember","project":project,
             "request_id":format!("memory-{i}"),"kind":"experience","text":format!("prior-{project}")})).await.unwrap();
    }
    let agent =
        h.cp.secretary_request(json!({"action":"status"}))
            .await
            .unwrap()["agent_id"]
            .clone();
    for (version, harness) in ["pi", "dsh", "codex", "agy"].iter().enumerate() {
        let config =
            h.cp.secretary_request(
                json!({"action":"configure","version":version,"policy":{"secretary":{
            "harness":harness,"model":format!("sample-{version}")}}}),
            )
            .await
            .unwrap();
        assert_eq!(agent, config["agent_id"]);
        for (chosen, other) in [("alpha", "beta"), ("beta", "alpha")] {
            let context =
                h.cp.secretary_request(json!({"action":"context","project":chosen,"budget":4096}))
                    .await
                    .unwrap();
            assert_eq!(context["notes"][0]["text"], format!("prior-{chosen}"));
            assert_eq!(context["open"][0]["goal"], format!("private-{chosen}"));
            assert!(!context.to_string().contains(other));
        }
    }
    h.shutdown().await;
}

#[tokio::test]
async fn resident_preview_tracks_live_jobs_and_partial_restart_replays_without_new_hosts() {
    use agent_channel::orchestrator::sources::{import_source, SourceKind};
    use agent_channel::store::WorkCommand;
    use std::os::unix::fs::PermissionsExt;
    let h = RuntimeTestHarness::start("resident-preview", WatchdogConfig::default(), true).await;
    let ctrl = MockHostController::new();
    ctrl.register_all(&h.hooks);
    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("team", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    let mut hired = vec![];
    for id in ["1", "2"] {
        h.cp.spawn_agent(id, &format!("captain{id}")).await.unwrap();
        hired.push(
            h.cp.hire_agent(HireAgentRequest {
                agent_id: id.into(),
                project_name: "team".into(),
                harness: HarnessKind::Codex,
                is_leader: false,
                role: "member".into(),
                model: Some(format!("old{id}")),
                sub_model: Some("small".into()),
            })
            .await
            .unwrap(),
        );
    }
    let apply = |request| h.cp.work(WorkCommand::Models { request });
    let auth = h.ws.root.join("auth.json");
    fs::write(&auth, r#"{"login":"fixture"}"#).unwrap();
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).unwrap();
    let source = import_source(
        &h.ws.state_dir(),
        SourceKind::Pi,
        "Pi Test",
        &h.ws.root,
        None,
    )
    .unwrap()
    .source_ref;
    apply(
        json!({"action":"create","version":0,"profile_id":"daily","name":"Daily",
        "harness":"pi","model":"local/steady","source_ref":source,"request_id":"new"}),
    )
    .await
    .unwrap();
    let list = || apply(json!({"action":"resident.list","project":"team"}));
    let roster = list().await.unwrap();
    let preview = json!({"action":"resident.preview","project":"team","expected_instance":roster["instance"],
        "version":roster["version"],"changes":[{"agent":"1","profile_id":"daily","revision":1},
        {"agent":"2","harness":"agy","model":"device","sub_model":null}]});
    let draft = apply(preview.clone()).await.unwrap();
    let sub =
        h.cp.subagent_spawn("1", "worker", "one", None)
            .await
            .unwrap();
    let id = sub["subagent_id"].as_str().unwrap();
    let job = h
        .exec
        .bash_start(BashStartRequest {
            command: "sleep 60".into(),
            cwd: Some(hired[0].workspace_path.clone()),
            timeout_sec: Some(120),
            owner_agent_id: Some("1".into()),
            subagent_id: Some(id.into()),
            project_name: Some("team".into()),
            session_id: Some(id.into()),
        })
        .await
        .unwrap();
    let mut request = preview.clone();
    request["action"] = json!("resident.apply");
    request["request_id"] = json!("switch");
    request["preview"] = draft["preview"].clone();
    assert_eq!(
        apply(request.clone()).await.unwrap_err().code(),
        "role_preview_changed"
    );
    assert!(has_live_pgid_member(job.pgid));
    let fresh = apply(preview).await.unwrap();
    assert_eq!(fresh["effects"][0]["impact"]["active_subagents"], 1);
    assert_eq!(fresh["effects"][0]["impact"]["active_exec_jobs"], 1);
    assert_eq!(fresh["effects"][0]["sub_model"], "small");
    assert!(fresh["effects"][1]["sub_model"].is_null());
    request["preview"] = fresh["preview"].clone();
    ctrl.behavior.lock().unwrap().fail_start_host_for = Some(HarnessKind::Agy);
    let receipt = apply(request.clone()).await.unwrap();
    assert!(!receipt.to_string().contains("credentials_path"));
    assert_eq!(receipt["effects"][0]["result"], "started", "{receipt}");
    assert_eq!(receipt["effects"][1]["result"], "degraded");
    // The second host failed before opening a session. Its old report must
    // not be copied into the receipt, nor may it inherit the first host's.
    assert!(receipt["effects"][1].get("observation").is_none());
    assert!(receipt["effects"][1]["reason"]
        .as_str()
        .unwrap()
        .contains("start_host failure"));
    assert!(!has_live_pgid_member(job.pgid));
    assert_eq!(
        h.cp.list_subagents(Some("1"), None, None).await.unwrap()[0].status,
        "cancelled"
    );
    for rec in &hired {
        assert!(h
            .cp
            .verify_and_consume_nonce(
                &rec.session_nonce,
                &rec.agent.id,
                Some("team"),
                Some("captain")
            )
            .await
            .is_err());
    }
    for role in [HostRole::Captain, HostRole::Subagent] {
        let configs = ctrl.started_configs.lock().unwrap();
        let cfg = configs
            .iter()
            .rev()
            .find(|c| c.agent_id == "1" && c.role == role)
            .unwrap();
        assert_eq!(cfg.source_ref.as_ref(), Some(&source));
    }
    let count = ctrl.start_host_attempts.lock().unwrap().len();
    assert_eq!(apply(request.clone()).await.unwrap(), receipt);
    assert_eq!(ctrl.start_host_attempts.lock().unwrap().len(), count);
    request["changes"][1]["model"] = json!("changed");
    assert_eq!(
        apply(request).await.unwrap_err().code(),
        "request_id_conflict"
    );
    let state = list().await.unwrap();
    assert_eq!(state["preferences"]["1"]["codex"]["model"], "old1");
    assert_eq!(state["seats"]["1"]["profile_id"], "daily");
    assert!(state["sub_models"]["2"].is_null());
    h.cp.switch_agent("1", Some(HarnessKind::Dsh), Some(None), None)
        .await
        .unwrap();
    let state = list().await.unwrap();
    assert_eq!(state["preferences"]["1"]["pi"]["source_ref"], json!(source));
    assert!(state["seats"]["1"]["model"].is_null());
    assert!(state["seats"]["1"]["source_ref"].is_null());
    assert!(h
        .http_client
        .as_ref()
        .unwrap()
        .models(json!({"action":"resident.list","project":"team"}))
        .await
        .is_err());
    h.shutdown().await;
}
