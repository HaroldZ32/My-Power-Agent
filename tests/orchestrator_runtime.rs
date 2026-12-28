use agent_channel::admin::{load_or_create_admin_token, serve_http_with_control};
use agent_channel::admin_client::AdminClient;
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, HireAgentRequest, ProjectEvent, WorkerJob, WorkerOp,
    WorkerReply,
};
use agent_channel::memory::service::MemoryService;
use agent_channel::orchestrator::exec::{
    has_live_pgid_member, BashStartRequest, ControlPlaneExecHook, ExecManager,
};
use agent_channel::orchestrator::git::repo_git_log;
use agent_channel::orchestrator::host::{
    apply_subagent_env_isolation, apply_subagent_env_isolation_with_cwd, evaluate_tool_approval,
    ApprovalDecision, DefaultHostFactory, HarnessHost, HostCapabilities, HostConfig, HostError,
    HostEvent, HostExecutionMode, HostFactory, HostFuture, HostRole, HostStartInfo,
    LiveOrchestratorHooks, SessionSpec, SessionStartInfo, SUBAGENT_STRIPPED_ENV_VARS,
};
use agent_channel::orchestrator::subagent::subagent_system_prompt;
use agent_channel::orchestrator::watchdog::WatchdogConfig;
use agent_channel::orchestrator::{
    HarnessKind, ManagedPaths, OrchestratorHooks, OrchestratorState, SubagentRole,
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
            "mpa-orch-rt-{label}-{}-{nanos:x}-{seq:x}",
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
        self.root.join("repo")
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
    fs::write(dir.join("README.md"), "# Test Repo\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "initial commit"]);
}

#[derive(Default)]
struct MockBehavior {
    fail_start_session: bool,
    fail_resume_session: bool,
    indeterminate_resume: bool,
    fail_cold_after_cancel: bool,
    fail_start_host: bool,
    fail_next_send_prompt: bool,
    fail_next_send_prompt_session_not_found: bool,
    send_prompt_delay_ms: Option<u64>,
    auto_complete_initial: bool,
    auto_complete_prompts: bool,
    sync_complete_on_send_prompt: bool,
    on_send_prompt_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    on_resume_session_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    subagent_start_session_delay_ms: Option<u64>,
    complete_subagent_during_start: bool,
    complete_subagent_no_sleep: bool,
}

type ResumedCallRecord = (String, Option<String>, String);

#[derive(Clone)]
struct MockHostController {
    started_configs: Arc<StdMutex<Vec<HostConfig>>>,
    started_sessions: Arc<StdMutex<Vec<SessionSpec>>>,
    resumed_calls: Arc<StdMutex<Vec<ResumedCallRecord>>>,
    sent_prompts: Arc<StdMutex<Vec<(String, String)>>>,
    cancelled_sessions: Arc<StdMutex<Vec<String>>>,
    stopped_count: Arc<AtomicU32>,
    behavior: Arc<StdMutex<MockBehavior>>,
    hosts: Arc<StdMutex<Vec<Arc<MockHarnessHost>>>>,
}

impl MockHostController {
    fn new() -> Self {
        Self {
            started_configs: Arc::new(StdMutex::new(Vec::new())),
            started_sessions: Arc::new(StdMutex::new(Vec::new())),
            resumed_calls: Arc::new(StdMutex::new(Vec::new())),
            sent_prompts: Arc::new(StdMutex::new(Vec::new())),
            cancelled_sessions: Arc::new(StdMutex::new(Vec::new())),
            stopped_count: Arc::new(AtomicU32::new(0)),
            behavior: Arc::new(StdMutex::new(MockBehavior::default())),
            hosts: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    fn builder(
        &self,
        kind: HarnessKind,
    ) -> Arc<dyn Fn(HostRole) -> Arc<dyn HarnessHost> + Send + Sync> {
        let ctrl = self.clone();
        Arc::new(move |role| {
            let pid_base = if role == HostRole::Captain {
                50_000
            } else {
                60_000
            };
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let h = Arc::new(MockHarnessHost::new(kind, pid_base + seq, ctrl.clone()));
            ctrl.hosts.lock().unwrap().push(h.clone());
            h
        })
    }

    fn latest_host(&self, role: HostRole) -> Option<Arc<MockHarnessHost>> {
        self.hosts
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|h| h.last_role() == Some(role))
            .cloned()
    }
}

struct MockHarnessHost {
    kind: HarnessKind,
    mock_pid: u32,
    ctrl: MockHostController,
    events: broadcast::Sender<HostEvent>,
    alive: AtomicBool,
    last_role: StdMutex<Option<HostRole>>,
    cancelled_sessions: StdMutex<Vec<String>>,
}

impl MockHarnessHost {
    fn new(kind: HarnessKind, mock_pid: u32, ctrl: MockHostController) -> Self {
        let (events, _) = broadcast::channel(512);
        Self {
            kind,
            mock_pid,
            ctrl,
            events,
            alive: AtomicBool::new(false),
            last_role: StdMutex::new(None),
            cancelled_sessions: StdMutex::new(Vec::new()),
        }
    }

    fn last_role(&self) -> Option<HostRole> {
        *self.last_role.lock().unwrap()
    }

    fn emit(&self, ev: HostEvent) {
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
            if self.ctrl.behavior.lock().unwrap().fail_start_host {
                return Err(HostError::SpawnFailed("injected start_host failure".into()));
            }
            *self.last_role.lock().unwrap() = Some(config.role);
            self.ctrl
                .started_configs
                .lock()
                .unwrap()
                .push(config.clone());
            self.alive.store(true, Ordering::SeqCst);
            Ok(HostStartInfo {
                pid: Some(self.mock_pid),
                mode: HostExecutionMode::Multiplexed,
            })
        })
    }

    fn start_session<'a>(&'a self, spec: &'a SessionSpec) -> HostFuture<'a, SessionStartInfo> {
        Box::pin(async move {
            if !self.alive.load(Ordering::SeqCst) {
                return Err(HostError::HostStopped("mock host not alive".into()));
            }
            let (delay_ms, complete_during, no_sleep) = {
                let b = self.ctrl.behavior.lock().unwrap();
                if b.fail_start_session {
                    return Err(HostError::SpawnFailed(
                        "injected start_session failure".into(),
                    ));
                }
                if b.fail_cold_after_cancel && spec.resume_from.is_some() {
                    return Err(HostError::SpawnFailed("injected cold start failure".into()));
                }
                (
                    if spec.role == HostRole::Subagent {
                        b.subagent_start_session_delay_ms
                    } else {
                        None
                    },
                    spec.role == HostRole::Subagent
                        && (b.complete_subagent_during_start || b.complete_subagent_no_sleep),
                    b.complete_subagent_no_sleep,
                )
            };
            if let Some(ms) = delay_ms {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            self.ctrl
                .started_sessions
                .lock()
                .unwrap()
                .push(spec.clone());
            let ext_id = format!("ext-{}", spec.session_id);
            if complete_during {
                let _ = self.events.send(HostEvent::Completed {
                    session_id: spec.session_id.clone(),
                    output: "fast done".into(),
                    external_session_id: Some(ext_id.clone()),
                });
                if !no_sleep {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            } else if self.ctrl.behavior.lock().unwrap().auto_complete_initial {
                let ev_tx = self.events.clone();
                let sid = spec.session_id.clone();
                let ext = ext_id.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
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
            self.ctrl.resumed_calls.lock().unwrap().push((
                session_id.to_owned(),
                external_id.map(str::to_owned),
                prompt.to_owned(),
            ));
            let (fail_resume, resume_hook) = {
                let mut b = self.ctrl.behavior.lock().unwrap();
                (b.fail_resume_session, b.on_resume_session_hook.take())
            };
            if let Some(hook) = resume_hook {
                hook();
            }
            if self.ctrl.behavior.lock().unwrap().indeterminate_resume {
                return Err(HostError::ExecutionFailed("response lost".into()));
            }
            if fail_resume {
                return Err(HostError::SessionNotFound(
                    "injected missing session".into(),
                ));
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
                return Err(HostError::HostStopped("mock host not alive".into()));
            }
            let delay_ms = self.ctrl.behavior.lock().unwrap().send_prompt_delay_ms;
            if let Some(ms) = delay_ms {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            let (auto_complete, sync_complete, send_hook) = {
                let mut b = self.ctrl.behavior.lock().unwrap();
                let hook = b.on_send_prompt_hook.take();
                if b.fail_next_send_prompt_session_not_found {
                    b.fail_next_send_prompt_session_not_found = false;
                    drop(b);
                    if let Some(cb) = hook {
                        cb();
                    }
                    return Err(HostError::SessionNotFound(
                        "injected session not found".into(),
                    ));
                }
                if b.fail_next_send_prompt {
                    b.fail_next_send_prompt = false;
                    drop(b);
                    if let Some(cb) = hook {
                        cb();
                    }
                    return Err(HostError::ExecutionFailed(
                        "injected transient send_prompt failure".into(),
                    ));
                }
                (
                    b.auto_complete_prompts,
                    b.sync_complete_on_send_prompt,
                    hook,
                )
            };
            if let Some(cb) = send_hook {
                cb();
            }
            self.ctrl
                .sent_prompts
                .lock()
                .unwrap()
                .push((session_id.to_owned(), prompt.to_owned()));
            if sync_complete {
                let _ = self.events.send(HostEvent::Completed {
                    session_id: session_id.to_owned(),
                    output: "sync completed".into(),
                    external_session_id: None,
                });
                tokio::task::yield_now().await;
            } else if auto_complete {
                let ev_tx = self.events.clone();
                let sid = session_id.to_owned();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = ev_tx.send(HostEvent::Completed {
                        session_id: sid,
                        output: "prompt handled".into(),
                        external_session_id: None,
                    });
                });
            }
            Ok(())
        })
    }

    fn cancel_session<'a>(&'a self, session_id: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            self.cancelled_sessions
                .lock()
                .unwrap()
                .push(session_id.to_owned());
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
            self.ctrl.stopped_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
    }

    fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.events.subscribe()
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn pid(&self) -> Option<u32> {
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
    base_url: Option<String>,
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
            Arc::new(DefaultHostFactory::new()),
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

        let (http_client, base_url, admin_task) = if with_http {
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
                    "runtime-test",
                    Some(cp_clone),
                    Some(eb_clone),
                    rx_clone,
                )
                .await;
            });
            let url = format!("http://{addr}");
            let client = AdminClient::connect_http(url.clone(), Some(token)).unwrap();
            (Some(client), Some(url), Some(task))
        } else {
            (None, None, None)
        };

        Self {
            ws,
            cp,
            hooks,
            exec,
            http_client,
            base_url,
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
}

impl Drop for RuntimeTestHarness {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(t) = self.admin_task.take() {
            t.abort();
        }
        // Dropping jobs_tx happens after self.cp; worker exits cleanly once senders drop.
        let _ = self.worker_thread.take();
    }
}

#[tokio::test]
async fn host_config_captain_vs_subagent_credential_isolation() {
    let h = RuntimeTestHarness::start("iso", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-iso", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "CapOne").await.unwrap();

    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-iso".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("strong-m".into()),
            sub_model: Some("weak-m".into()),
        })
        .await
        .unwrap();

    assert_eq!(hired.agent.lifecycle_status, "running");
    assert!(hired.agent.pid.is_some());
    assert!(hired.agent.subagent_pid.is_some());
    assert!(h.hooks.is_host_running("1"));

    let configs = ctrl.started_configs.lock().unwrap().clone();
    assert_eq!(configs.len(), 2);
    let cap_cfg = configs
        .iter()
        .find(|c| c.role == HostRole::Captain)
        .unwrap();
    let sub_cfg = configs
        .iter()
        .find(|c| c.role == HostRole::Subagent)
        .unwrap();

    assert_eq!(cap_cfg.model.as_deref(), Some("strong-m"));
    assert_eq!(
        cap_cfg.session_nonce.as_deref(),
        Some(hired.session_nonce.as_str())
    );
    assert_eq!(cap_cfg.exec_socket, None);
    assert_eq!(
        cap_cfg
            .channel_env
            .get("AGENT_CHANNEL_ID")
            .map(String::as_str),
        Some("1")
    );
    assert!(cap_cfg.channel_env.contains_key("AGENT_CHANNEL_TOKEN"));
    assert!(cap_cfg
        .channel_env
        .contains_key("AGENT_CHANNEL_CREDENTIALS_FILE"));
    assert!(cap_cfg.channel_env.contains_key("AGENT_CHANNEL_STATE_DIR"));

    assert_eq!(sub_cfg.model.as_deref(), Some("weak-m"));
    assert!(sub_cfg.channel_env.is_empty());
    assert!(sub_cfg.session_nonce.is_none());
    assert_eq!(
        sub_cfg.exec_socket.as_deref(),
        Some(h.cp.exec_socket_path().as_path())
    );

    // Even an explicit sub-model or cwd cannot grant a Leader a write path.
    assert!(!cap_cfg.native_member());
    assert_eq!(cap_cfg.channel_env["MPA_PROJECT_ROLE"], "leader");
    assert_eq!(
        h.cp.subagent_spawn("1", "worker", "write", None)
            .await
            .unwrap_err()
            .code(),
        "leader_cannot_spawn_worker"
    );
    let denied = h
        .exec
        .bash_start(BashStartRequest {
            command: "pwd".into(),
            owner_agent_id: Some("1".into()),
            cwd: Some(hired.workspace_path.clone()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(denied.to_string().contains("project_leader_cannot_execute"));

    // HostConfig::validate rejects credentials or nonce on Subagent
    let mut bad_sub = sub_cfg.clone();
    bad_sub
        .channel_env
        .insert("AGENT_CHANNEL_TOKEN".into(), "leak".into());
    assert!(bad_sub.validate().is_err());

    let mut bad_sub2 = sub_cfg.clone();
    bad_sub2.session_nonce = Some("leak-nonce".into());
    assert!(bad_sub2.validate().is_err());

    // OS-level env_remove verification with poisoned parent env
    let mut cmd = tokio::process::Command::new("env");
    for k in SUBAGENT_STRIPPED_ENV_VARS {
        cmd.env(k, "POISONED_CREDENTIAL");
    }
    apply_subagent_env_isolation(
        &mut cmd,
        sub_cfg.exec_socket.as_deref(),
        "1",
        "proj-iso",
        Some("sub-99"),
    );
    let out = cmd.output().await.unwrap();
    assert!(out.status.success());
    let env_txt = String::from_utf8_lossy(&out.stdout);
    for k in SUBAGENT_STRIPPED_ENV_VARS {
        assert!(
            !env_txt.lines().any(|l| l.starts_with(&format!("{k}="))),
            "leaked env var {k} in:\n{env_txt}"
        );
    }
    assert!(env_txt.contains("MPA_EXEC_OWNER_AGENT_ID=1"));
    assert!(env_txt.contains("MPA_EXEC_PROJECT_NAME=proj-iso"));
    assert!(env_txt.contains("MPA_EXEC_SUBAGENT_ID=sub-99"));

    // Approval policy matrix
    assert_eq!(
        evaluate_tool_approval(HostRole::Captain, None, "subagent_spawn"),
        ApprovalDecision::Allow
    );
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "read_file").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "bash").is_allowed());
    assert!(
        evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reader), "read_file")
            .is_allowed()
    );
    assert!(
        !evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reader), "write_file")
            .is_allowed()
    );
    assert!(
        !evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reader), "bash_start")
            .is_allowed()
    );
    assert!(
        evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Worker), "write_file")
            .is_allowed()
    );
    assert!(
        evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Worker), "bash_start")
            .is_allowed()
    );
    assert!(
        !evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Worker), "bash")
            .is_allowed()
    );
    assert!(
        !evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Worker), "send")
            .is_allowed()
    );
    // Fail-closed default when subagent_role is None -> Reader
    assert!(evaluate_tool_approval(HostRole::Subagent, None, "read_file").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Subagent, None, "write_file").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Subagent, None, "bash_start").is_allowed());
}

#[tokio::test]
async fn session_nonce_http_and_uds_verify_contract() {
    let h = RuntimeTestHarness::start("nonce", WatchdogConfig::default(), true).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-nonce", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-nonce".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();

    // Wait for auto_complete_initial so lifecycle transitions to idle for fire later
    tokio::time::sleep(Duration::from_millis(60)).await;

    let base_url = h.base_url.as_ref().unwrap().to_owned();
    let token = fs::read_to_string(h.ws.state_dir().join("admin.token"))
        .unwrap()
        .trim()
        .to_owned();
    let http = reqwest::Client::new();

    // 1. Verify WITHOUT agent_id (plugin-style verify with harness + role)
    let resp = http
        .post(format!("{base_url}/api/v1/orchestrator/sessions/verify"))
        .bearer_auth(&token)
        .json(&json!({
            "nonce": hired.session_nonce,
            "harness": "pi",
            "role": "captain",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["valid"], true);
    assert_eq!(body["agent_id"], "1");
    assert_eq!(body["harness"], "pi");

    // 2. Replay fails with HTTP 400 invalid_session_nonce
    let replay = http
        .post(format!("{base_url}/api/v1/orchestrator/sessions/verify"))
        .bearer_auth(&token)
        .json(&json!({ "nonce": hired.session_nonce }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status().as_u16(), 400);
    let replay_body: Value = replay.json().await.unwrap();
    assert_eq!(replay_body["error"], "invalid_session_nonce");

    // 3. GET query verify works on freshly minted nonce, mismatch fails
    let minted2 =
        h.cp.mint_session_nonce("1", "proj-nonce", "captain", HarnessKind::Pi, 60_000)
            .await
            .unwrap();
    let nonce2 = minted2["nonce"].as_str().unwrap().to_owned();
    let bad_harness = http
        .get(format!(
            "{base_url}/api/v1/orchestrator/sessions/verify?nonce={nonce2}&harness=dsh"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_harness.status().as_u16(), 400);

    let ok_get = http
        .get(format!(
            "{base_url}/api/v1/orchestrator/sessions/verify?nonce={nonce2}&harness=pi&role=captain"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_get.status().as_u16(), 200);
    let ok_body: Value = ok_get.json().await.unwrap();
    assert_eq!(ok_body["valid"], true);

    // 4. Status endpoint contains top-level last_heartbeat_ms, captain_pid, subagent_pid, subagent_host
    let status_resp = http
        .get(format!("{base_url}/api/v1/orchestrator/agents/1/status"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status().as_u16(), 200);
    let status_json: Value = status_resp.json().await.unwrap();
    assert!(status_json["last_heartbeat_ms"].as_i64().is_some());
    assert!(status_json["captain_pid"].as_i64().is_some());
    assert!(status_json["subagent_pid"].as_i64().is_some());
    assert_eq!(status_json["subagent_host"]["running"], true);

    // 5. Revoked after fire
    let minted3 =
        h.cp.mint_session_nonce("1", "proj-nonce", "captain", HarnessKind::Pi, 60_000)
            .await
            .unwrap();
    let nonce3 = minted3["nonce"].as_str().unwrap().to_owned();
    h.cp.fire_agent("1", true).await.unwrap();
    let revoked_resp = http
        .post(format!("{base_url}/api/v1/orchestrator/sessions/verify"))
        .bearer_auth(&token)
        .json(&json!({ "nonce": nonce3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_resp.status().as_u16(), 400);
}

#[tokio::test]
async fn subagent_manager_roles_queue_dual_model_and_cancel() {
    let h = RuntimeTestHarness::start("sub8", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-sub", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-sub".into(),
        harness: HarnessKind::Pi,
        is_leader: false,
        role: "member".into(),
        model: Some("cap-strong".into()),
        sub_model: Some("sub-default-weak".into()),
    })
    .await
    .unwrap();

    let mut sub_ids = Vec::new();
    for i in 0..8 {
        let role = match i % 3 {
            0 => "reader",
            1 => "reviewer",
            _ => "worker",
        };
        let model_override = if i == 0 {
            Some("custom-reader-model")
        } else {
            None
        };
        let res =
            h.cp.subagent_spawn("1", role, &format!("task {i}"), model_override)
                .await
                .unwrap();
        assert_eq!(res["status"], "running");
        sub_ids.push(res["subagent_id"].as_str().unwrap().to_owned());
    }

    // Queue beyond host capacity. Cancellation of a queued request must
    // not start it, even after the next live session exits.
    let ninth =
        h.cp.subagent_spawn("1", "worker", "task 9", None)
            .await
            .unwrap();
    assert_eq!(ninth["status"], "queued");
    let tenth =
        h.cp.subagent_spawn("1", "reader", "task 10", None)
            .await
            .unwrap();
    assert_eq!(tenth["status"], "queued");
    h.cp.subagent_cancel("1", tenth["subagent_id"].as_str().unwrap())
        .await
        .unwrap();

    // Verify dual-model & role specs on MockHarnessHost
    {
        let sessions = ctrl.started_sessions.lock().unwrap();
        let sub_specs: Vec<_> = sessions
            .iter()
            .filter(|s| s.role == HostRole::Subagent)
            .collect();
        assert_eq!(sub_specs.len(), 8);
        assert_eq!(sub_specs[0].subagent_role, Some(SubagentRole::Reader));
        assert_eq!(sub_specs[0].model.as_deref(), Some("custom-reader-model"));
        assert_eq!(sub_specs[1].subagent_role, Some(SubagentRole::Reviewer));
        assert_eq!(sub_specs[1].model.as_deref(), Some("sub-default-weak"));
        assert_eq!(sub_specs[2].subagent_role, Some(SubagentRole::Worker));
    }

    // Start an exec_job owned by sub_ids[2] (worker) and cancel sub_ids[2]
    let started_job = h
        .exec
        .bash_start(BashStartRequest {
            command: "sleep 60".into(),
            cwd: Some(h.ws.root.clone()),
            timeout_sec: Some(60),
            owner_agent_id: Some("1".into()),
            subagent_id: Some(sub_ids[2].clone()),
            project_name: Some("proj-sub".into()),
            session_id: None,
        })
        .await
        .unwrap();
    assert!(has_live_pgid_member(started_job.pgid));

    h.cp.set_project_status("proj-sub", "paused").await.unwrap();
    let cancelled = h.cp.subagent_cancel("1", &sub_ids[2]).await.unwrap();
    assert_eq!(cancelled["status"], "cancelled");

    // Verify child PGID was killed immediately
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!has_live_pgid_member(started_job.pgid));
    let job_st = h.exec.bash_status(&started_job.job_id).await.unwrap();
    assert_eq!(job_st.state, "killed");
    assert!(ctrl
        .cancelled_sessions
        .lock()
        .unwrap()
        .contains(&sub_ids[2]));

    // A prior request starts automatically when the session is released.
    let queued = ninth["subagent_id"].as_str().unwrap();
    let held = h.cp.get_subagent(queued).await.unwrap();
    assert_eq!(held.status, "queued");
    assert!(held.host_session_id.is_none());
    h.cp.set_project_status("proj-sub", "active").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if h.cp.get_subagent(queued).await.unwrap().status == "running" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let launches = ctrl
        .started_sessions
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.role == HostRole::Subagent)
        .map(|s| s.session_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(launches.len(), 9);
    assert_eq!(launches[8], queued);

    // Complete a subagent via HostEvent::Completed and verify output_summary + Captain wakeup
    let sub_host = ctrl.latest_host(HostRole::Subagent).unwrap();
    sub_host.emit(HostEvent::Completed {
        session_id: sub_ids[0].clone(),
        output: "reader found foo.rs".into(),
        external_session_id: Some("ext-sub-0".into()),
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let out = h.cp.subagent_output("1", &sub_ids[0]).await.unwrap();
    assert_eq!(out["status"], "completed");
    assert_eq!(out["output_summary"], "reader found foo.rs");
}

#[tokio::test]
async fn dual_source_watchdog_heartbeat_from_host_and_exec() {
    // Allow scheduling jitter on shared runners. Exercise each source for
    // two full stale windows, including an interval without any host events.
    let stale = Duration::from_millis(600);
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(30))
        .with_stale_timeout(stale)
        .with_base_backoff(Duration::from_millis(20))
        .with_db_heartbeat_throttle(Duration::from_millis(25));
    let h = RuntimeTestHarness::start("hb", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-hb", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-hb".into(),
            harness: HarnessKind::Pi,
            is_leader: false,
            role: "member".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();

    let cap_host = ctrl.latest_host(HostRole::Captain).unwrap();
    let cap_sid = hired.agent.host_session_id.clone().unwrap();
    let hb0 = hired.agent.last_heartbeat_ms.unwrap_or(0);

    // Case A: HostEvent::Delta keeps heartbeat fresh across > 2 * stale_timeout
    for _ in 0..12 {
        tokio::time::sleep(stale / 6).await;
        cap_host.emit(HostEvent::Delta {
            session_id: cap_sid.clone(),
            text: "working...".into(),
        });
    }
    let hb1 =
        h.cp.get_agent("1")
            .await
            .unwrap()
            .last_heartbeat_ms
            .unwrap();
    assert!(hb1 > hb0, "expected heartbeat advance ({hb1} > {hb0})");
    assert!(ctrl.resumed_calls.lock().unwrap().is_empty());

    // Case B: Stop host events, keep mpa-exec job producing output
    let job = h
        .exec
        .bash_start(BashStartRequest {
            command: "while :; do echo tick; sleep 0.08; done".into(),
            cwd: Some(h.ws.root.clone()),
            timeout_sec: Some(15),
            owner_agent_id: Some("1".into()),
            subagent_id: None,
            project_name: Some("proj-hb".into()),
            session_id: None,
        })
        .await
        .unwrap();
    // A job's startup alone updates the DB heartbeat. Wait for actual
    // output spanning the observation window before checking the watchdog.
    let status = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let status = h.exec.bash_status(&job.job_id).await.unwrap();
            assert_eq!(status.state, "running", "{status:?}");
            if status.last_output_ms - status.started_ms >= (2 * stale).as_millis() as i64 {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("exec did not produce sustained output");
    let hb2 =
        h.cp.get_agent("1")
            .await
            .unwrap()
            .last_heartbeat_ms
            .unwrap();
    assert!(
        hb2 > hb1 && hb2 - status.started_ms >= stale.as_millis() as i64,
        "expected heartbeat from sustained exec output ({hb1} -> {hb2}, {status:?})"
    );
    assert!(
        ctrl.resumed_calls.lock().unwrap().is_empty(),
        "active exec output must prevent false stall recovery"
    );
    let _ = h.exec.bash_kill(&job.job_id).await;
}

#[tokio::test]
async fn v22_indeterminate_resume_never_falls_back_to_a_second_prompt() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_stale_timeout(Duration::from_millis(600))
        .with_base_backoff(Duration::from_millis(20));
    let h = RuntimeTestHarness::start("ambiguous", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));
    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("unconfirmed", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Test").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "unconfirmed".into(),
            harness: HarnessKind::Pi,
            is_leader: false,
            role: "member".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();
    ctrl.behavior.lock().unwrap().indeterminate_resume = true;
    let original = ctrl.started_sessions.lock().unwrap().len();
    ctrl.latest_host(HostRole::Captain)
        .unwrap()
        .emit(HostEvent::Failed {
            session_id: hired.agent.host_session_id.unwrap(),
            error: "wedged".into(),
            recoverable: true,
        });
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.cp.get_agent("1").await.unwrap().lifecycle_status != "degraded" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("uncertain delivery requires reconciliation");
    assert_eq!(ctrl.resumed_calls.lock().unwrap().len(), 1);
    assert_eq!(ctrl.started_sessions.lock().unwrap().len(), original);
    let stopped = h.cp.get_agent("1").await.unwrap();
    assert_eq!(stopped.recovery_attempts, 1);
    assert_eq!(
        stopped.last_error.as_deref(),
        Some("session_recovery_requires_reconciliation")
    );
    let snapshot: Value =
        serde_json::from_str(stopped.recovery_snapshot_json.as_deref().unwrap()).unwrap();
    assert_eq!(snapshot["attempt"], 1);
    assert_eq!(
        snapshot["reason"],
        "session_recovery_requires_reconciliation"
    );
}

#[tokio::test]
async fn watchdog_two_level_recovery_backoff_resume_and_cold_fallback() {
    async fn wait_for_recovery(
        events: &mut broadcast::Receiver<ProjectEvent>,
        kind: &str,
        role: &str,
    ) {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.kind == kind && event.payload["role"] == role {
                    break;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing {kind} for {role}"));
    }

    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_stale_timeout(Duration::from_millis(600))
        .with_base_backoff(Duration::from_millis(25))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("rec", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-rec", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-rec".into(),
            harness: HarnessKind::Pi,
            is_leader: false,
            role: "member".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();

    // Start an exec job so recovery snapshot captures active bash_id
    let exec_job = h
        .exec
        .bash_start(BashStartRequest {
            command: "sleep 30".into(),
            cwd: Some(h.ws.root.clone()),
            timeout_sec: Some(30),
            owner_agent_id: Some("1".into()),
            subagent_id: None,
            project_name: Some("proj-rec".into()),
            session_id: None,
        })
        .await
        .unwrap();

    // Level 1a: Silence Captain -> Watchdog cancels and calls resume_session with active bash_id
    let mut events = h.cp.subscribe_events();
    let cap_host = ctrl.latest_host(HostRole::Captain).unwrap();
    let cap_sid = hired.agent.host_session_id.clone().unwrap();
    cap_host.emit(HostEvent::ToolCall {
        call_id: None,
        session_id: cap_sid.clone(),
        tool_name: "subagent_spawn".into(),
    });
    wait_for_recovery(&mut events, "session_resumed", "captain").await;
    {
        let resumed = ctrl.resumed_calls.lock().unwrap();
        assert!(
            !resumed.is_empty(),
            "expected Level-1 resume_session call on stall"
        );
        assert!(resumed[0].2.contains(&exec_job.job_id));
    }
    let agent_after_l1a = h.cp.get_agent("1").await.unwrap();
    assert!(agent_after_l1a.recovery_snapshot_json.is_some());
    assert!(agent_after_l1a.recovery_attempts >= 1);

    // Level 1b: Force resume_session to fail -> cold start_session fallback
    ctrl.behavior.lock().unwrap().fail_resume_session = true;
    let before_sessions = ctrl.started_sessions.lock().unwrap().len();
    cap_host.emit(HostEvent::Failed {
        session_id: cap_sid.clone(),
        error: "session wedged".into(),
        recoverable: true,
    });
    wait_for_recovery(&mut events, "session_resumed", "captain").await;
    {
        let sessions = ctrl.started_sessions.lock().unwrap();
        assert!(
            sessions.len() > before_sessions,
            "expected cold start_session fallback when resume_session fails"
        );
        let cold = sessions.last().unwrap();
        assert!(cold.initial_prompt.contains("RECOVERY RESUME"));
        assert!(cold.initial_prompt.contains(&exec_job.job_id));
    }

    // Level 2: Simulate HostExited crash on Subagent host with an active subagent -> batch resume
    ctrl.behavior.lock().unwrap().fail_resume_session = false;
    if let Some(cur_cap_sid) = h
        .hooks
        .registry()
        .slot_state("1")
        .and_then(|s| s.captain_session_id)
    {
        cap_host.emit(HostEvent::Completed {
            session_id: cur_cap_sid,
            output: "captain turn finished before L2 subagent test".into(),
            external_session_id: None,
        });
    }
    let sub_res =
        h.cp.subagent_spawn("1", "worker", "keep building", None)
            .await
            .unwrap();
    let sub_id = sub_res["subagent_id"].as_str().unwrap().to_owned();
    let sub_host1 = ctrl.latest_host(HostRole::Subagent).unwrap();
    let resumed_before_l2 = ctrl.resumed_calls.lock().unwrap().len();
    sub_host1.simulate_crash(Some(137), Some("SIGKILL"));

    wait_for_recovery(&mut events, "host_resumed", "subagent").await;
    let sub_host2 = ctrl.latest_host(HostRole::Subagent).unwrap();
    assert!(
        !Arc::ptr_eq(&sub_host1, &sub_host2),
        "expected respawned Subagent host"
    );
    assert!(sub_host2.is_alive());
    let resumed_after_l2 = ctrl.resumed_calls.lock().unwrap().clone();
    assert!(
        resumed_after_l2.len() > resumed_before_l2
            && resumed_after_l2[resumed_before_l2..]
                .iter()
                .any(|(sid, _, _)| sid == &sub_id),
        "expected batch-resume of active subagent {sub_id}"
    );

    let _ = h.exec.bash_kill(&exec_job.job_id).await;
}

#[tokio::test]
async fn watchdog_leader_exhaustion_alert_and_peer_human_gate() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_stale_timeout(Duration::from_millis(750))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("leader-deg", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-deg", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.spawn_agent("2", "Peer").await.unwrap();
    // Finish each initial turn after its session is registered. Hiring the
    // peer can run Git long enough to stall a still-active leader on CI.
    async fn hire_idle(
        h: &RuntimeTestHarness,
        ctrl: &MockHostController,
        id: &str,
        is_leader: bool,
    ) -> PathBuf {
        let hired =
            h.cp.hire_agent(HireAgentRequest {
                agent_id: id.into(),
                project_name: "proj-deg".into(),
                harness: HarnessKind::Pi,
                is_leader,
                role: if is_leader { "leader" } else { "peer" }.into(),
                model: Some("m1".into()),
                sub_model: Some("m2".into()),
            })
            .await
            .unwrap();
        let sid = hired.agent.host_session_id.unwrap();
        ctrl.latest_host(HostRole::Captain)
            .unwrap()
            .emit(HostEvent::Completed {
                external_session_id: Some(format!("ext-{sid}")),
                session_id: sid,
                output: "initial completed".into(),
            });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let status = h.cp.get_agent(id).await.unwrap().lifecycle_status;
            let idle = h
                .hooks
                .registry()
                .slot_state(id)
                .is_some_and(|s| !s.captain_turn_active);
            if status == "idle" && idle {
                return hired.workspace_path;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "Captain {id} did not finish initialization ({status}, idle slot: {idle})"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    let leader_workspace = hire_idle(&h, &ctrl, "1", true).await;
    hire_idle(&h, &ctrl, "2", false).await;
    assert!(ctrl.resumed_calls.lock().unwrap().is_empty());

    // While Leader is healthy, Peer "2" gets only_leader_can_*
    let peer_ask_healthy = h
        .channel_op("2", json!({ "op": "ask_human", "prompt": "hi human" }))
        .await;
    assert_eq!(peer_ask_healthy["error"], "only_leader_can_ask_human");
    let peer_send_healthy = h
        .channel_op(
            "2",
            json!({ "op": "send", "to": "0", "request_id": "r-healthy", "payload": {"t": 1} }),
        )
        .await;
    assert_eq!(peer_send_healthy["error"], "only_leader_can_message_human");

    // Record a MemOS memory for Leader "1" before failure to verify preservation on degradation
    let mem_add =
        h.cp.memory()
            .execute_agent_op(
                "1",
                &json!({
                    "op": "memory_add",
                    "content": "leader critical architectural note",
                    "tier": "L2",
                    "tags": ["arch"],
                }),
            )
            .await
            .unwrap();
    assert!(
        mem_add["memory"]["id"].as_i64().is_some(),
        "unexpected memory_add response: {mem_add}"
    );

    // Subscribe to EventBus before exhausting Leader "1"
    let mut eb_rx = h.cp.subscribe_events();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = true;
        b.fail_cold_after_cancel = true;
    }
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-deg", "stuck".into())
        .await;
    // Wait for stale + 2 retries exhaustion
    let mut saw_leader_degraded = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), eb_rx.recv()).await {
            Ok(Ok(ProjectEvent { kind, payload, .. })) if kind == "leader_degraded" => {
                assert_eq!(payload["severity"], "critical");
                assert_eq!(payload["leader_blocked"], true);
                saw_leader_degraded = true;
                break;
            }
            Ok(Ok(_)) => continue,
            _ => continue,
        }
    }
    assert!(
        saw_leader_degraded,
        "expected high-priority leader_degraded event"
    );

    let leader_after = h.cp.get_agent("1").await.unwrap();
    assert_eq!(leader_after.lifecycle_status, "degraded");
    // Leader is NEVER auto-switched
    let proj_after = h.cp.get_project("proj-deg").await.unwrap();
    assert_eq!(proj_after.leader_id.as_deref(), Some("1"));
    // Git worktree & MemOS preserved
    assert!(leader_workspace.exists());
    assert!(h.ws.memory_dir().join("agents/1/memory.sqlite3").exists());
    let mem_search =
        h.cp.memory()
            .execute_agent_op(
                "1",
                &json!({ "op": "memory_search", "query": "architectural note" }),
            )
            .await
            .unwrap();
    assert!(
        !mem_search["hits"].as_array().unwrap_or(&vec![]).is_empty()
            || !mem_search["results"]
                .as_array()
                .unwrap_or(&vec![])
                .is_empty(),
        "expected preserved memory search results: {mem_search}"
    );
    // Alert question recorded
    let qs =
        h.cp.list_questions("proj-deg", Some("pending"))
            .await
            .unwrap();
    assert!(qs.iter().any(|q| q.kind == "alert" && q.asked_by == "1"));

    // Peer "2" is blocked with leader_degraded on send("0"), ask_human, mpa_git_request_merge
    let peer_send_deg = h
        .channel_op(
            "2",
            json!({ "op": "send", "to": "0", "request_id": "r-deg", "payload": {"t": 2} }),
        )
        .await;
    assert_eq!(peer_send_deg["error"], "leader_degraded");
    let peer_ask_deg = h
        .channel_op("2", json!({ "op": "ask_human", "prompt": "blocked?" }))
        .await;
    assert_eq!(peer_ask_deg["error"], "leader_degraded");
    let peer_merge_deg = h
        .channel_op(
            "2",
            json!({ "op": "mpa_git_request_merge", "summary": "merge?" }),
        )
        .await;
    assert_eq!(peer_merge_deg["error"], "leader_degraded");

    // Recover by human restarting Leader "1"
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = false;
        b.fail_cold_after_cancel = false;
    }
    let restarted = h.cp.restart_agent("1").await.unwrap();
    assert_eq!(restarted.lifecycle_status, "running");

    // Leader "1" can ask_human again; Peer "2" gets only_leader_can_ask_human
    let leader_ask_ok = h
        .channel_op("1", json!({ "op": "ask_human", "prompt": "recovered?" }))
        .await;
    assert_eq!(leader_ask_ok["ok"], true);
    let peer_ask_after = h
        .channel_op("2", json!({ "op": "ask_human", "prompt": "peer check" }))
        .await;
    assert_eq!(peer_ask_after["error"], "only_leader_can_ask_human");

    // Also verify set-leader unblocks if Leader "1" degrades again
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = true;
        b.fail_cold_after_cancel = true;
    }
    h.cp.update_agent_host_runtime(
        "1",
        Some("degraded"),
        None,
        None,
        None,
        Some(Some("manual degrade check".into())),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let blocked_again = h
        .channel_op(
            "2",
            json!({ "op": "ask_human", "prompt": "still blocked?" }),
        )
        .await;
    assert_eq!(blocked_again["error"], "leader_degraded");
    h.cp.set_leader("proj-deg", "2").await.unwrap();
    let peer2_now_leader = h
        .channel_op("2", json!({ "op": "ask_human", "prompt": "now leader" }))
        .await;
    assert_eq!(peer2_now_leader["ok"], true);
}

#[tokio::test]
async fn watchdog_respects_project_paused_and_abort_cleans_all() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_stale_timeout(Duration::from_millis(120))
        .with_base_backoff(Duration::from_millis(15));
    let h = RuntimeTestHarness::start("pause-abort", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-pa", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-pa".into(),
            harness: HarnessKind::Pi,
            is_leader: false,
            role: "member".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();

    // Pause project -> no recovery for > 3 * stale_timeout
    let paused = h.cp.set_project_status("proj-pa", "paused").await.unwrap();
    assert_eq!(paused.status, "paused");
    assert_eq!(
        h.cp.get_agent("1").await.unwrap().lifecycle_status,
        "paused"
    );

    tokio::time::sleep(Duration::from_millis(380)).await;
    assert!(
        ctrl.resumed_calls.lock().unwrap().is_empty(),
        "paused project must suppress stall detection"
    );

    // Resume project -> heartbeat refreshed, agent returns to running
    let resumed = h.cp.set_project_status("proj-pa", "active").await.unwrap();
    assert_eq!(resumed.status, "active");
    // The project commit clears paused to idle. A separate watchdog task
    // then publishes the active host state under the runtime DB lock.
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let status = h.cp.get_agent("1").await.unwrap().lifecycle_status;
            if status == "running" {
                assert!(
                    h.hooks
                        .registry()
                        .slot_state("1")
                        .unwrap()
                        .captain_turn_active
                );
                break;
            }
            assert_eq!(status, "idle");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the active captain must resume after the project commit");

    // Spawn subagent + start exec_job, then abort project
    let sub =
        h.cp.subagent_spawn("1", "worker", "abortable", None)
            .await
            .unwrap();
    let sub_id = sub["subagent_id"].as_str().unwrap().to_owned();
    let job = h
        .exec
        .bash_start(BashStartRequest {
            command: "sleep 60".into(),
            cwd: Some(h.ws.root.clone()),
            timeout_sec: Some(60),
            owner_agent_id: Some("1".into()),
            subagent_id: Some(sub_id.clone()),
            project_name: Some("proj-pa".into()),
            session_id: None,
        })
        .await
        .unwrap();
    assert!(has_live_pgid_member(job.pgid));

    let aborted = h.cp.set_project_status("proj-pa", "aborted").await.unwrap();
    assert_eq!(aborted.status, "aborted");
    tokio::time::sleep(Duration::from_millis(120)).await;

    assert!(!h.hooks.is_host_running("1"));
    assert!(!has_live_pgid_member(job.pgid));
    let sub_after = h.cp.subagent_output("1", &sub_id).await.unwrap();
    assert_eq!(sub_after["status"], "cancelled");
    let nonce_err =
        h.cp.verify_and_consume_nonce(&hired.session_nonce, "1", Some("proj-pa"), Some("captain"))
            .await
            .unwrap_err();
    assert_eq!(nonce_err.code(), "invalid_session_nonce");
}

#[tokio::test]
async fn resident_work_replays_only_outstanding_actions_for_the_current_identity() {
    use agent_channel::store::WorkCommand;

    let h = RuntimeTestHarness::start("replay", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    ctrl.behavior.lock().unwrap().auto_complete_prompts = true;
    ctrl.behavior.lock().unwrap().auto_complete_initial = true;
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));
    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("replay", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    let last_prompt = || {
        ctrl.started_sessions
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|s| s.role == HostRole::Captain)
            .unwrap()
            .initial_prompt
            .clone()
    };
    for id in ["1", "2", "3"] {
        h.cp.spawn_agent(id, &format!("Agent{id}")).await.unwrap();
        h.cp.hire_agent(HireAgentRequest {
            agent_id: id.into(),
            project_name: "replay".into(),
            harness: HarnessKind::Pi,
            is_leader: id == "1",
            role: if id == "1" { "leader" } else { "peer" }.into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
        assert!(!last_prompt().contains("project_plan"));
        h.hooks.on_agent_fired(id, "replay").await.unwrap();
    }
    let user = |request| WorkCommand::User {
        project: "replay".into(),
        request,
    };
    let goal =
        h.cp.work(user(json!({"action":"create","version":0,"request_id":"g",
        "outcome":"do not echo goal","scope":"lib","acceptance":"test"})))
            .await
            .unwrap();
    h.cp.restart_agent("1").await.unwrap();
    assert!(last_prompt().contains("project_plan"), "{}", last_prompt());
    assert!(!last_prompt().contains("do not echo"));
    // Lose a broadcast while a slot is live. Neither the missing event
    // nor the last event carries a usable work hint.
    let (tx, rx) = broadcast::channel(1);
    for seq in [1, 2] {
        tx.send(ProjectEvent {
            seq,
            timestamp_ms: 0,
            project_name: "replay".into(),
            kind: "unrelated".into(),
            agent_id: None,
            payload: json!({}),
        })
        .unwrap();
    }
    drop(tx);
    let (_stop, shutdown) = watch::channel(false);
    h.hooks.wakeups().clone().run_loop(rx, shutdown).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if ctrl
                .sent_prompts
                .lock()
                .unwrap()
                .iter()
                .any(|(_, p)| p.contains("Outstanding work"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("lost event did not replay a targeted work hint");
    let work = |request: Value| json!({"op":"project_plan","action":"work","request":request});
    let child = h.channel_op("1", work(json!({"action":"create","parent":goal["id"],"owner":"2",
        "outcome":"do not echo child","scope":"lib","acceptance":"test","version":1,"request_id":"c"}))).await;
    assert_eq!(child["ok"], true, "{child}");
    h.cp.restart_agent("3").await.unwrap();
    assert!(!last_prompt().contains("project_plan"));
    h.cp.restart_agent("2").await.unwrap();
    assert!(last_prompt().contains("project_plan"));
    assert!(!last_prompt().contains("do not echo"));
    let started = h
        .channel_op(
            "2",
            work(json!({"action":"start","id":child["id"],
        "version":2,"request_id":"start"})),
        )
        .await;
    assert_eq!(started["ok"], true, "{started}");
    h.cp.restart_agent("2").await.unwrap();
    assert!(last_prompt().contains("project_plan"));
    let submitted = h
        .channel_op(
            "2",
            work(json!({"action":"submit","id":child["id"],
        "evidence":"tested","version":3,"request_id":"submit"})),
        )
        .await;
    assert_eq!(submitted["ok"], true, "{submitted}");
    h.cp.restart_agent("2").await.unwrap();
    assert!(!last_prompt().contains("project_plan"));
    h.cp.set_leader("replay", "3").await.unwrap();
    h.cp.restart_agent("3").await.unwrap();
    assert!(last_prompt().contains("project_plan"));
    h.cp.restart_agent("1").await.unwrap();
    assert!(!last_prompt().contains("project_plan"));
    let board = h.cp.work(user(json!({"action":"list"}))).await.unwrap();
    assert_eq!(board["orders"][0]["owner"], "3", "{board}");
}

#[tokio::test]
async fn captain_wakeup_delivery_on_human_message_channel_and_answer() {
    let h = RuntimeTestHarness::start("wake", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-wake", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.spawn_agent("2", "Peer").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-wake".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-wake".into(),
        harness: HarnessKind::Pi,
        is_leader: false,
        role: "peer".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        while ["1", "2"].iter().any(|id| {
            h.hooks
                .registry()
                .slot_state(id)
                .unwrap()
                .captain_turn_active
        }) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("initial Captain turns did not complete");

    // 1. Human message -> Leader "1"
    h.cp.send_human_message("proj-wake", "req-h1", json!({"text": "Start sprint"}))
        .await
        .unwrap();
    // 2. Peer "2" -> Leader "1"
    let send_res = h
        .channel_op(
            "2",
            json!({ "op": "send", "to": "1", "request_id": "req-p1", "payload": {"msg": "ready"} }),
        )
        .await;
    assert_eq!(send_res["ok"], true);
    // 3. Leader asks human -> human answers -> Leader "1"
    let ask_res = h
        .channel_op(
            "1",
            json!({ "op": "ask_human", "prompt": "Approve plan?", "question_id": "q-wake-1" }),
        )
        .await;
    assert_eq!(ask_res["ok"], true);
    h.cp.answer_question("proj-wake", "q-wake-1", "Approved", None, None)
        .await
        .unwrap();
    // 4. Meeting create -> Peer "2" woken
    let m_res = h
        .channel_op(
            "1",
            json!({ "op": "meeting_create", "meeting_id": "m-wake-1", "participants": ["1", "2"] }),
        )
        .await;
    assert_eq!(m_res["ok"], true);

    // The Leader handles three wakeups serially. Under load the peer's
    // meeting notification can arrive before the Leader drains its queue.
    let expected = [
        "human message",
        "peer message from agent 2",
        "q-wake-1",
        "m-wake-1",
    ];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        {
            let prompts = ctrl.sent_prompts.lock().unwrap();
            let missing = expected
                .iter()
                .find(|&&text| !prompts.iter().any(|(_, prompt)| prompt.contains(text)));
            let Some(missing) = missing else { break };
            assert!(
                tokio::time::Instant::now() < deadline,
                "missing wakeup {missing:?} in {prompts:?}"
            );
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn agent_logs_file_persistence_tail_and_restart() {
    let h = RuntimeTestHarness::start("logs", WatchdogConfig::default(), true).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    // Also verify repo_git_log trailing `--` disambiguation when a committed file shares branch name "main"
    fs::write(h.ws.repo_dir().join("main"), "ambiguous filename\n").unwrap();
    assert!(Command::new("git")
        .args(["add", "main"])
        .current_dir(h.ws.repo_dir())
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-m", "add file named main"])
        .current_dir(h.ws.repo_dir())
        .status()
        .unwrap()
        .success());
    let log_res = repo_git_log(&h.ws.repo_dir(), Some(5), Some("main"), None).unwrap();
    assert_eq!(log_res["count"], 2);

    h.cp.create_project("proj-logs", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-logs".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();

    let cap_host = ctrl.latest_host(HostRole::Captain).unwrap();
    cap_host.emit(HostEvent::Delta {
        session_id: hired.agent.host_session_id.unwrap(),
        text: "hello log file".into(),
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    h.cp.restart_agent("1").await.unwrap();

    let log_path = h.ws.data_dir().join("logs").join("agent-1.log");
    assert!(
        log_path.exists(),
        "expected persistent log at {}",
        log_path.display()
    );

    let client = h.http_client.as_ref().unwrap();
    let lines = client.get_orchestrator_agent_logs("1", 5).await.unwrap();
    assert!(!lines.is_empty() && lines.len() <= 5);
    let all_lines = client.get_orchestrator_agent_logs("1", 100).await.unwrap();
    assert!(all_lines.iter().any(|l| l.contains("hired agent 1")));
    assert!(all_lines.iter().any(|l| l.contains("hello log file")));
    assert!(all_lines.iter().any(|l| l.contains("restarted agent 1")));

    let err404 = client
        .get_orchestrator_agent_logs("999", 50)
        .await
        .unwrap_err();
    assert!(err404.contains("HTTP 404"), "got: {err404}");
}

#[tokio::test]
async fn offline_stub_compatibility_regression() {
    let h = RuntimeTestHarness::start("offline", WatchdogConfig::default(), false).await;
    // Register override, then force host mode off to verify offline fallback too
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));
    h.hooks.set_host_mode_off(true);

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-off", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "StubCap").await.unwrap();

    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-off".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: None,
            sub_model: Some("sm".into()),
        })
        .await
        .unwrap();
    assert_eq!(hired.agent.lifecycle_status, "idle");
    assert!(!h.hooks.is_host_running("1"));
    assert!(ctrl.started_configs.lock().unwrap().is_empty());

    // Subagent spawn + cancel still works in SQLite queued mode
    let sub =
        h.cp.subagent_spawn("1", "reader", "offline queued task", None)
            .await
            .unwrap();
    assert_eq!(sub["status"], "queued");
    let sid = sub["subagent_id"].as_str().unwrap();
    let cancelled = h.cp.subagent_cancel("1", sid).await.unwrap();
    assert_eq!(cancelled["status"], "cancelled");

    // Immediate fire succeeds cleanly
    let fired = h.cp.fire_agent("1", true).await.unwrap();
    assert!(fired.fired);
}

struct TestStubHost {
    kind: HarnessKind,
    events: broadcast::Sender<HostEvent>,
}

impl TestStubHost {
    fn new(kind: HarnessKind) -> Self {
        let (events, _) = broadcast::channel(16);
        Self { kind, events }
    }
}

impl HarnessHost for TestStubHost {
    fn kind(&self) -> HarnessKind {
        self.kind
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            implemented: false,
            supports_multiplexing: false,
            supports_resume: false,
            supports_headless_fallback: false,
        }
    }

    fn start_host<'a>(&'a self, _config: &'a HostConfig) -> HostFuture<'a, HostStartInfo> {
        Box::pin(async move {
            Err(HostError::Unavailable(format!(
                "harness '{}' test stub host is unimplemented",
                self.kind.as_str()
            )))
        })
    }

    fn start_session<'a>(&'a self, _spec: &'a SessionSpec) -> HostFuture<'a, SessionStartInfo> {
        Box::pin(async move {
            Err(HostError::Unavailable(format!(
                "harness '{}' test stub host is unimplemented",
                self.kind.as_str()
            )))
        })
    }

    fn resume_session<'a>(
        &'a self,
        _session_id: &'a str,
        _external_id: Option<&'a str>,
        _prompt: &'a str,
    ) -> HostFuture<'a, SessionStartInfo> {
        Box::pin(async move {
            Err(HostError::Unavailable(format!(
                "harness '{}' test stub host is unimplemented",
                self.kind.as_str()
            )))
        })
    }

    fn send_prompt<'a>(&'a self, _session_id: &'a str, _prompt: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move {
            Err(HostError::Unavailable(format!(
                "harness '{}' test stub host is unimplemented",
                self.kind.as_str()
            )))
        })
    }

    fn cancel_session<'a>(&'a self, _session_id: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async move { Ok(()) })
    }

    fn stop_host<'a>(&'a self) -> HostFuture<'a, ()> {
        Box::pin(async move { Ok(()) })
    }

    fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.events.subscribe()
    }

    fn is_alive(&self) -> bool {
        false
    }

    fn pid(&self) -> Option<u32> {
        None
    }
}

#[tokio::test]
async fn headless_fallback_and_m4_1_stub_host_contracts() {
    use agent_channel::orchestrator::agy::AgyHost;
    use agent_channel::orchestrator::codex::CodexHost;
    use agent_channel::orchestrator::dsh::DshHost;
    use agent_channel::orchestrator::host::{HeadlessFallback, HostFactory};
    use agent_channel::orchestrator::pi::PiHost;

    // 1. All 4 HarnessHosts (PiHost, DshHost, CodexHost, AgyHost) are implemented
    let pi = PiHost::new(HostRole::Captain);
    assert_eq!(pi.kind(), HarnessKind::Pi);
    assert!(pi.capabilities().implemented);
    assert!(pi.capabilities().supports_multiplexing);
    assert!(!pi.is_alive());
    assert!(pi.pid().is_none());

    let dsh = DshHost::new(HostRole::Subagent);
    assert_eq!(dsh.kind(), HarnessKind::Dsh);
    assert!(dsh.capabilities().implemented);
    assert!(dsh.capabilities().supports_multiplexing);
    assert!(dsh.capabilities().supports_resume);
    assert!(dsh.capabilities().supports_headless_fallback);
    assert!(!dsh.is_alive());
    assert!(dsh.pid().is_none());

    let codex = CodexHost::new(HostRole::Subagent);
    assert_eq!(codex.kind(), HarnessKind::Codex);
    assert!(codex.capabilities().implemented);
    assert!(codex.capabilities().supports_multiplexing);
    assert!(codex.capabilities().supports_resume);
    assert!(codex.capabilities().supports_headless_fallback);
    assert!(!codex.is_alive());
    assert!(codex.pid().is_none());

    let agy = DefaultHostFactory::new().create(HarnessKind::Agy, HostRole::Subagent);
    assert_eq!(agy.kind(), HarnessKind::Agy);
    assert!(agy.capabilities().implemented);
    assert!(agy.capabilities().supports_multiplexing);
    assert!(agy.capabilities().supports_resume);
    assert!(agy.capabilities().supports_headless_fallback);
    assert!(!agy.is_alive());
    assert!(agy.pid().is_none());
    let agy_direct = AgyHost::new(HostRole::Captain);
    assert_eq!(agy_direct.kind(), HarnessKind::Agy);
    assert!(agy_direct.capabilities().implemented);

    let stub = TestStubHost::new(HarnessKind::Agy);
    assert!(!stub.capabilities().implemented);
    assert!(!stub.is_alive());

    let ws = TempWorkspace::new("headless");
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-hl".into(),
        working_dir: ws.root.clone(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("sub-m".into()),
        source_ref: None,
        sub_model: Some("sub-m".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from("agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    assert!(matches!(
        stub.start_host(&cfg).await,
        Err(HostError::Unavailable(_))
    ));

    // 2. HeadlessFallback spawns subprocess, strips subagent creds, streams Delta + Completed
    let (tx, mut rx) = broadcast::channel(64);
    let hl = HeadlessFallback::new(tx);
    let pid = hl
        .spawn_session_process(
            &cfg,
            "hl-sub-1",
            Path::new("sh"),
            &["-c".into(), "env; echo HL_DONE".into()],
            &[],
            None,
        )
        .await
        .unwrap();
    assert!(pid > 0);

    let mut output = String::new();
    let mut completed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
            Ok(Ok(HostEvent::Completed { output: out, .. })) => {
                output = out;
                completed = true;
                break;
            }
            Ok(Ok(_)) => continue,
            _ => continue,
        }
    }
    assert!(completed, "HeadlessFallback did not emit Completed");
    assert!(output.contains("HL_DONE"));
    assert!(output.contains("MPA_EXEC_SUBAGENT_ID=hl-sub-1"));
    for k in SUBAGENT_STRIPPED_ENV_VARS {
        assert!(!output.lines().any(|l| l.starts_with(&format!("{k}="))));
    }
    hl.stop_all().await;
}

#[tokio::test]
async fn degraded_leader_wakeup_does_not_resurrect_or_bypass_gate() {
    let h = RuntimeTestHarness::start("deg-wake", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-dw", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.spawn_agent("2", "Peer").await.unwrap();
    let hired1 =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-dw".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-dw".into(),
        harness: HarnessKind::Pi,
        is_leader: false,
        role: "peer".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    // Wait for initial Captain turn to complete (idle)
    tokio::time::sleep(Duration::from_millis(80)).await;
    let cap_host1 = ctrl
        .hosts
        .lock()
        .unwrap()
        .iter()
        .find(|host| host.last_role() == Some(HostRole::Captain))
        .cloned()
        .unwrap();
    let cap_sid = hired1.agent.host_session_id.clone().unwrap();

    // Emit unrecoverable Failed while idle -> Leader marked degraded, slot removed, nonce revoked
    cap_host1.emit(HostEvent::Failed {
        session_id: cap_sid.clone(),
        error: "unrecoverable driver crash".into(),
        recoverable: false,
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "degraded" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Leader never transitioned to degraded"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(h.hooks.registry().captain_host("1").is_none());
    let nonce_err =
        h.cp.verify_and_consume_nonce(&hired1.session_nonce, "1", Some("proj-dw"), Some("captain"))
            .await
            .unwrap_err();
    assert_eq!(nonce_err.code(), "invalid_session_nonce");

    let deg_rec = h.cp.get_agent("1").await.unwrap();
    assert_eq!(deg_rec.pid, None);
    assert_eq!(deg_rec.subagent_pid, None);
    assert_eq!(deg_rec.host_session_id, None);
    let snap: Value =
        serde_json::from_str(deg_rec.recovery_snapshot_json.as_deref().unwrap()).unwrap();
    assert_eq!(snap["session_id"].as_str(), Some(cap_sid.as_str()));
    assert!(hired1.workspace_path.exists());

    // Send human message and direct wakeup while degraded -> must stay "degraded"
    h.cp.send_human_message("proj-dw", "req-dw-1", json!({"text": "hello?"}))
        .await
        .unwrap();
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-dw", "synthetic wakeup".into())
        .await;
    let _ =
        h.cp.update_agent_host_runtime_if_active(
            "1",
            Some("running"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    assert_eq!(
        h.cp.get_agent("1").await.unwrap().lifecycle_status,
        "degraded"
    );
    let peer_ask = h
        .channel_op(
            "2",
            json!({ "op": "ask_human", "prompt": "still blocked?" }),
        )
        .await;
    assert_eq!(peer_ask["error"], "leader_degraded");
    let peer_send = h
        .channel_op(
            "2",
            json!({ "op": "send", "to": "0", "request_id": "r-dw-0", "payload": {"t": 1} }),
        )
        .await;
    assert_eq!(peer_send["error"], "leader_degraded");
}

#[tokio::test]
async fn wakeup_probe2a_completed_drain_delivers_msg2_without_msg3() {
    let h = RuntimeTestHarness::start("wake-p2a", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-p2a", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-p2a".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();
    let cap_host = ctrl.latest_host(HostRole::Captain).unwrap();
    let cap_sid = hired.agent.host_session_id.clone().unwrap();

    // Initial turn is active: queue MSG_1 and MSG_2
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-p2a", "MSG_1".into())
        .await;
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-p2a", "MSG_2".into())
        .await;
    assert_eq!(
        h.hooks
            .registry()
            .slot_state("1")
            .unwrap()
            .wakeup_queue
            .len(),
        2
    );

    // Inject transient send_prompt failure on MSG_1 when initial turn completes.
    // Do NOT send MSG_3: MSG_2 must be drained and delivered automatically!
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_next_send_prompt = true;
        b.auto_complete_prompts = true;
    }
    cap_host.emit(HostEvent::Completed {
        session_id: cap_sid,
        output: "initial done".into(),
        external_session_id: None,
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let slot = h.hooks.registry().slot_state("1").unwrap();
            if !slot.captain_turn_active
                && slot.wakeup_queue.is_empty()
                && h.cp.get_agent("1").await.unwrap().lifecycle_status == "idle"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Captain did not finish draining queued prompts");

    let delivered: Vec<String> = ctrl
        .sent_prompts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(
        delivered,
        vec!["MSG_2"],
        "MSG_2 must be delivered automatically without MSG_3 after MSG_1 send_prompt fails"
    );
    let slot_after = h.hooks.registry().slot_state("1").unwrap();
    assert!(!slot_after.captain_turn_active);
    assert!(slot_after.wakeup_queue.is_empty());
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");

    // Also verify deliver_prompt Err branch with empty queue leaves agent idle and healthy
    ctrl.behavior.lock().unwrap().fail_next_send_prompt = true;
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-p2a", "MSG_FAIL_SOLO".into())
        .await;
    assert!(
        !h.hooks
            .registry()
            .slot_state("1")
            .unwrap()
            .captain_turn_active
    );
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");
}

#[tokio::test]
async fn wakeup_probe2b_concurrent_deliver_prompt_failure_delivers_msg2_without_msg3() {
    let h = RuntimeTestHarness::start("wake-p2b", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-p2b", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-p2b".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    // Wait for initial turn to become idle
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if !h
            .hooks
            .registry()
            .slot_state("1")
            .unwrap()
            .captain_turn_active
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Send MSG_1 with in-flight delay + transient failure, and send MSG_2 concurrently 20ms later.
    // Never send MSG_3: MSG_2 must be delivered automatically!
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.send_prompt_delay_ms = Some(100);
        b.fail_next_send_prompt = true;
        b.auto_complete_prompts = true;
    }
    let wakeups1 = h.hooks.wakeups().clone();
    let t1 = tokio::spawn(async move {
        wakeups1
            .deliver_prompt("1", "proj-p2b", "MSG_1".into())
            .await;
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-p2b", "MSG_2".into())
        .await;
    t1.await.unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;

    let delivered: Vec<String> = ctrl
        .sent_prompts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(
        delivered,
        vec!["MSG_2"],
        "MSG_2 must NOT be stranded when concurrent deliver_prompt fails on MSG_1"
    );
    let slot_after = h.hooks.registry().slot_state("1").unwrap();
    assert!(!slot_after.captain_turn_active);
    assert!(slot_after.wakeup_queue.is_empty());
    assert_eq!(h.cp.get_agent("1").await.unwrap().lifecycle_status, "idle");
}

async fn wait_for_captain_idle(
    h: &RuntimeTestHarness,
    ctrl: &MockHostController,
    sent: usize,
    queued: usize,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let slot = h.hooks.registry().slot_state("1").unwrap();
        let delivered = ctrl.sent_prompts.lock().unwrap().len();
        let active = slot.captain_turn_active;
        let pending = slot.wakeup_queue.len();
        if !active && delivered == sent && pending == queued {
            break;
        }
        assert!(
            delivered <= sent && tokio::time::Instant::now() < deadline,
            "expected {sent} sent and {queued} queued, got {delivered} sent, {pending} queued and active={active}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn wakeup_fifo_order_preserved_when_msg2_queued_and_msg3_arrives() {
    let h = RuntimeTestHarness::start("wake-fifo", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-fifo", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-fifo".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();
    let cap_host = ctrl.latest_host(HostRole::Captain).unwrap();
    let cap_sid = hired.agent.host_session_id.clone().unwrap();

    // 1. Queue MSG_2 while initial turn is active, then pause project and complete initial turn.
    //    MSG_2 remains in slot.state.wakeup_queue while captain_turn_active == false.
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-fifo", "MSG_2".into())
        .await;
    h.cp.set_project_status("proj-fifo", "paused")
        .await
        .unwrap();
    cap_host.emit(HostEvent::Completed {
        session_id: cap_sid.clone(),
        output: "initial done while paused".into(),
        external_session_id: None,
    });
    wait_for_captain_idle(&h, &ctrl, 0, 1).await;
    let slot_paused = h.hooks.registry().slot_state("1").unwrap();
    assert!(!slot_paused.captain_turn_active);
    assert_eq!(
        slot_paused.wakeup_queue.iter().collect::<Vec<_>>(),
        vec!["MSG_2"]
    );

    // 2. Now queue MSG_3 while paused and resume project (or deliver MSG_3 right on unpaused slot):
    //    Delivery order MUST be strictly ["MSG_2", "MSG_3"], NEVER ["MSG_3", "MSG_2"].
    ctrl.behavior.lock().unwrap().auto_complete_prompts = true;
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-fifo", "MSG_3".into())
        .await;
    h.cp.set_project_status("proj-fifo", "active")
        .await
        .unwrap();
    wait_for_captain_idle(&h, &ctrl, 2, 0).await;

    let delivered_pause_resume: Vec<String> = ctrl
        .sent_prompts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(
        delivered_pause_resume,
        vec!["MSG_2", "MSG_3"],
        "pause/resume must preserve FIFO order ['MSG_2', 'MSG_3']"
    );

    // 3. Also directly test enqueue_or_claim_captain_turn + deliver_prompt FIFO when
    //    slot.state.wakeup_queue is non-empty and captain_turn_active == false.
    ctrl.sent_prompts.lock().unwrap().clear();
    // The second send can still be in flight after the old 120 ms sleep on busy runners.
    ctrl.behavior.lock().unwrap().send_prompt_delay_ms = Some(150);
    h.hooks.registry().set_project_paused("proj-fifo", true);
    assert!(h
        .hooks
        .registry()
        .enqueue_or_claim_captain_turn("1", "MSG_2B".into())
        .is_none());
    h.hooks.registry().set_project_paused("proj-fifo", false);
    h.hooks
        .wakeups()
        .deliver_prompt("1", "proj-fifo", "MSG_3B".into())
        .await;
    wait_for_captain_idle(&h, &ctrl, 2, 0).await;

    let delivered_direct: Vec<String> = ctrl
        .sent_prompts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(
        delivered_direct,
        vec!["MSG_2B", "MSG_3B"],
        "deliver_prompt with non-empty wakeup_queue must preserve strict FIFO order"
    );
}

#[tokio::test]
async fn restart_revokes_session_nonce_in_offline_and_stub_mode_and_switch_refreshes() {
    let h = RuntimeTestHarness::start("restart-nonce", WatchdogConfig::default(), true).await;
    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-rn", &h.ws.repo_dir(), false)
        .await
        .unwrap();

    let base_url = h.base_url.as_ref().unwrap().to_owned();
    let token = fs::read_to_string(h.ws.state_dir().join("admin.token"))
        .unwrap()
        .trim()
        .to_owned();
    let http = reqwest::Client::new();

    // 1. Offline mode (MPA_HOST_MODE=off equivalent)
    h.hooks.set_host_mode_off(true);
    h.cp.spawn_agent("1", "OffCap").await.unwrap();
    let hired_off =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-rn".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    h.cp.restart_agent("1").await.unwrap();
    let verify_off = http
        .post(format!("{base_url}/api/v1/orchestrator/sessions/verify"))
        .bearer_auth(&token)
        .json(&json!({ "nonce": hired_off.session_nonce }))
        .send()
        .await
        .unwrap();
    assert_eq!(verify_off.status().as_u16(), 400);

    // 2. Stub harness mode (TestStubHost implemented == false, host_mode_off == false)
    h.hooks.set_host_mode_off(false);
    h.hooks.register_host_override(
        HarnessKind::Agy,
        Arc::new(|_| Arc::new(TestStubHost::new(HarnessKind::Agy))),
    );
    h.cp.spawn_agent("2", "StubPeer").await.unwrap();
    let hired_stub =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "2".into(),
            project_name: "proj-rn".into(),
            harness: HarnessKind::Agy,
            is_leader: false,
            role: "peer".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    h.cp.restart_agent("2").await.unwrap();
    let verify_stub = http
        .post(format!("{base_url}/api/v1/orchestrator/sessions/verify"))
        .bearer_auth(&token)
        .json(&json!({ "nonce": hired_stub.session_nonce }))
        .send()
        .await
        .unwrap();
    assert_eq!(verify_stub.status().as_u16(), 400);

    // 3. switch_agent returns refreshed post-hook AgentRecord
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));
    let switched =
        h.cp.switch_agent(
            "2",
            Some(HarnessKind::Pi),
            Some(Some("new-model".into())),
            None,
        )
        .await
        .unwrap();
    assert_eq!(switched.lifecycle_status, "running");
    assert!(switched.pid.is_some());
    assert!(switched.host_session_id.is_some());
}

#[tokio::test]
async fn subagent_cancel_during_in_flight_start_session_cancels_and_skips_watchdog() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_stale_timeout(Duration::from_millis(90))
        .with_base_backoff(Duration::from_millis(15));
    let h = RuntimeTestHarness::start("sub-cancel-race", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-scr", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-scr".into(),
        harness: HarnessKind::Pi,
        is_leader: false,
        role: "member".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    ctrl.behavior
        .lock()
        .unwrap()
        .subagent_start_session_delay_ms = Some(150);
    let cp_clone = h.cp.clone();
    let spawn_task = tokio::spawn(async move {
        cp_clone
            .subagent_spawn("1", "worker", "slow start", None)
            .await
    });

    // Wait until SQLite has the queued subagent row while start_session is still sleeping
    let sub_id = loop {
        let list = h.cp.list_subagents(Some("1"), None, None).await.unwrap();
        if let Some(first) = list.first() {
            break first.id.clone();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };

    let cancel_res = h.cp.subagent_cancel("1", &sub_id).await.unwrap();
    assert_eq!(cancel_res["status"], "cancelled");

    let spawn_res = spawn_task.await.unwrap().unwrap();
    assert_eq!(spawn_res["status"], "cancelled");

    let out = h.cp.subagent_output("1", &sub_id).await.unwrap();
    assert_eq!(out["status"], "cancelled");
    assert!(
        h.hooks.subagents().active_subagent_ids("1").is_empty(),
        "cancelled subagent must not remain in active"
    );
    let sub_host = ctrl.latest_host(HostRole::Subagent).unwrap();
    assert!(
        sub_host
            .cancelled_sessions
            .lock()
            .unwrap()
            .contains(&sub_id),
        "dispatch_spawned must cancel the host session when DB became cancelled in flight"
    );

    // Wait > 2 * stale_timeout and confirm Watchdog never calls resume_session
    tokio::time::sleep(Duration::from_millis(240)).await;
    assert!(
        !ctrl
            .resumed_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(sid, _, _)| sid == &sub_id),
        "Watchdog must NOT resume a cancelled subagent"
    );
}

#[tokio::test]
async fn fast_completing_subagent_stays_completed_without_watchdog_or_active_leak() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_stale_timeout(Duration::from_millis(90))
        .with_base_backoff(Duration::from_millis(15));
    let h = RuntimeTestHarness::start("sub-fast", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-fast", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-fast".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    ctrl.behavior.lock().unwrap().complete_subagent_during_start = true;
    let spawned =
        h.cp.subagent_spawn("1", "reader", "instant task", None)
            .await
            .unwrap();
    let sub_id = spawned["subagent_id"].as_str().unwrap().to_owned();
    assert_eq!(spawned["status"], "completed");

    let out = h.cp.subagent_output("1", &sub_id).await.unwrap();
    assert_eq!(out["status"], "completed");
    assert_eq!(out["output_summary"], "fast done");
    assert!(
        h.hooks.subagents().active_subagent_ids("1").is_empty(),
        "completed subagent must be pruned from active"
    );

    tokio::time::sleep(Duration::from_millis(240)).await;
    assert!(
        !ctrl
            .resumed_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(sid, _, _)| sid == &sub_id),
        "fast-completed subagent must not leak into Watchdog"
    );
}

#[tokio::test]
async fn watchdog_l1_sleeping_aborts_cleanly_on_l2_host_respawn() {
    // Drive only the original stall. A slow test client can otherwise trigger
    // a fresh L1 timeout while waiting to complete the replacement's turn.
    let stale = Duration::from_millis(90);
    let backoff = Duration::from_millis(250);
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_secs(30))
        .with_stale_timeout(stale)
        .with_base_backoff(backoff)
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("l1-l2-race", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-l1l2", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-l1l2".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();

    let cap_host1 = ctrl.latest_host(HostRole::Captain).unwrap();
    let cap_sid = hired.agent.host_session_id.clone().unwrap();

    // Probe first. Only sustained absence of progress may cancel the session.
    tokio::time::sleep(stale * 2).await;
    h.hooks.watchdog().check_tick().await;
    assert!(cap_host1.cancelled_sessions.lock().unwrap().is_empty());
    tokio::time::sleep(stale * 3).await;
    h.hooks.watchdog().check_tick().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if cap_host1
            .cancelled_sessions
            .lock()
            .unwrap()
            .contains(&cap_sid)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Level-1 recovery never triggered"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // While Level-1 is sleeping in backoff, simulate HostExited crash -> Level-2 respawns cap_host2
    let mut events = h.cp.event_bus().subscribe();
    cap_host1.simulate_crash(Some(137), Some("SIGKILL"));

    // A live process can still be waiting for its session and event listener.
    // Sending Completed before registration would make the new turn go stale.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.kind == "host_resumed"
                && event.agent_id.as_deref() == Some("1")
                && event.payload["role"] == "captain"
            {
                break;
            }
        }
    })
    .await
    .expect("Level-2 never resumed Captain host");
    let cap_host2 = ctrl.latest_host(HostRole::Captain).unwrap();
    assert!(!Arc::ptr_eq(&cap_host2, &cap_host1) && cap_host2.is_alive());

    // Keep cap_host2 healthy (idle) by completing its resumed turn so only stale L1 could touch it
    let cap2_sid = h
        .hooks
        .registry()
        .slot_state("1")
        .and_then(|s| s.captain_session_id)
        .expect("resumed Captain must have a registered session");
    cap_host2.emit(HostEvent::Completed {
        session_id: cap2_sid,
        output: "respawned turn finished".into(),
        external_session_id: None,
    });

    // Check the idle host past the same threshold and allow a full L1 backoff.
    wait_for_captain_idle(&h, &ctrl, 0, 0).await;
    tokio::time::sleep(stale * 2).await;
    h.hooks.watchdog().check_tick().await;
    tokio::time::sleep(backoff).await;
    assert!(cap_host2.is_alive());
    assert!(Arc::ptr_eq(
        &cap_host2,
        &ctrl.latest_host(HostRole::Captain).unwrap()
    ));
    assert!(
        cap_host2.cancelled_sessions.lock().unwrap().is_empty(),
        "stale L1 recovery must NOT call cancel_session on newly respawned host"
    );
    let st_after = h.cp.get_agent("1").await.unwrap().lifecycle_status;
    assert!(
        matches!(st_after.as_str(), "running" | "idle"),
        "stale L1 recovery must NOT mark respawned agent degraded (got {st_after})"
    );
}

#[tokio::test]
async fn shutdown_runtime_after_l2_respawn_exits_without_deadlock() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_stale_timeout(Duration::from_millis(500))
        .with_base_backoff(Duration::from_millis(20))
        .with_max_retries(2);
    let mut h = RuntimeTestHarness::start("sigterm-l2", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-term", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-term".into(),
        harness: HarnessKind::Pi,
        is_leader: false,
        role: "member".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();
    h.cp.subagent_spawn("1", "worker", "keep alive", None)
        .await
        .unwrap();

    let cap_host1 = ctrl.latest_host(HostRole::Captain).unwrap();
    let sub_host1 = ctrl.latest_host(HostRole::Subagent).unwrap();
    cap_host1.simulate_crash(Some(137), Some("SIGKILL"));
    sub_host1.simulate_crash(Some(137), Some("SIGKILL"));

    // Wait for both hosts to respawn via Level-2 recovery
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let cap_cur = ctrl.latest_host(HostRole::Captain).unwrap();
        let sub_cur = ctrl.latest_host(HostRole::Subagent).unwrap();
        if !Arc::ptr_eq(&cap_cur, &cap_host1)
            && !Arc::ptr_eq(&sub_cur, &sub_host1)
            && cap_cur.is_alive()
            && sub_cur.is_alive()
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Level-2 did not respawn both hosts"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Mimic main.rs SIGTERM shutdown sequence; MockHarnessHost::stop_host does NOT emit HostExited
    let _ = h.shutdown_tx.send(true);
    h.cp.shutdown_runtime().await;
    let worker_thread = h.worker_thread.take().unwrap();
    drop(h);

    let joined = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::spawn_blocking(move || worker_thread.join()),
    )
    .await
    .expect("worker_thread.join() deadlocked after Level-2 respawn shutdown!");
    joined.unwrap().unwrap();
}

#[tokio::test]
async fn subagent_fast_completion_without_sleep_does_not_leak_watchdog() {
    // Drive the stale check after the captain has handled all ten notifications.
    // A slow mock prompt during delivery must not trigger captain recovery.
    let stale = Duration::from_millis(80);
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_secs(30))
        .with_stale_timeout(stale)
        .with_base_backoff(Duration::from_millis(15));
    let h = RuntimeTestHarness::start("sub-nosleep", cfg, false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-fns", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-fns".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    ctrl.behavior.lock().unwrap().complete_subagent_no_sleep = true;
    let mut sub_ids = Vec::new();
    for i in 0..10 {
        let spawned =
            h.cp.subagent_spawn("1", "reader", &format!("instant-{i}"), None)
                .await
                .unwrap();
        let sub_id = spawned["subagent_id"].as_str().unwrap().to_owned();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let out = h.cp.subagent_output("1", &sub_id).await.unwrap();
            if out["status"] == "completed" {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        sub_ids.push(sub_id);
    }

    wait_for_captain_idle(&h, &ctrl, sub_ids.len(), 0).await;
    {
        let notifications = ctrl.sent_prompts.lock().unwrap();
        for id in &sub_ids {
            assert!(notifications.iter().any(|(_, text)| text.contains(id)));
        }
    }
    // Cross the stale threshold, then allow any recovery task its first backoff.
    tokio::time::sleep(stale * 2).await;
    h.hooks.watchdog().check_tick().await;
    tokio::time::sleep(stale).await;
    assert!(
        h.hooks.subagents().active_subagent_ids("1").is_empty(),
        "no completed subagents may remain in active"
    );
    let resumed = ctrl.resumed_calls.lock().unwrap();
    assert!(
        !resumed.iter().any(|(sid, _, _)| sub_ids.contains(sid)),
        "fast-completed subagents must never be resumed by Watchdog: {resumed:?}"
    );
    assert!(
        resumed.is_empty(),
        "expected zero Watchdog resume calls, got: {resumed:?}"
    );
}

#[tokio::test]
async fn update_subagent_status_preserves_terminal_output_and_error() {
    let h = RuntimeTestHarness::start("sub-status-mono", WatchdogConfig::default(), false).await;
    h.hooks.set_host_mode_off(true);
    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-ssm", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-ssm".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let created =
        h.cp.upsert_subagent(
            "sub-mono-1",
            "1",
            "proj-ssm",
            "reader",
            None,
            "prompt",
            "queued",
            None,
        )
        .await
        .unwrap();
    assert_eq!(created.status, "queued");

    let completed =
        h.cp.update_subagent_status(
            "sub-mono-1",
            "completed",
            Some("hsid-1"),
            Some("final answer"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(completed.status, "completed");
    assert_eq!(completed.output_summary.as_deref(), Some("final answer"));

    // Subsequent UpdateSubagentStatus must NOT overwrite status, host_session_id, output_summary, or error_text
    let after =
        h.cp.update_subagent_status(
            "sub-mono-1",
            "failed",
            Some("hsid-overwrite"),
            Some("clobbered"),
            Some("late error"),
        )
        .await
        .unwrap();
    assert_eq!(after.status, "completed");
    assert_eq!(after.host_session_id.as_deref(), Some("hsid-1"));
    assert_eq!(after.output_summary.as_deref(), Some("final answer"));
    assert_eq!(after.error_text, None);
}

#[tokio::test]
async fn host_crash_recovery_stops_failed_replacement_host_before_retry() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2);
    let h = RuntimeTestHarness::start("l2-stop-fail", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-l2stop", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-l2stop".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    // Make both resume_session and cold start_session fail during L2 recovery
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.fail_resume_session = true;
        b.fail_start_session = true;
    }
    let cap_host1 = ctrl.latest_host(HostRole::Captain).unwrap();
    cap_host1.simulate_crash(Some(137), Some("SIGKILL"));

    // Wait for L2 exhaustion -> mark_agent_degraded
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "degraded" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "agent did not reach degraded after L2 exhaustion"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Both failed replacement Captain hosts (attempts 1 and 2) + Subagent host from mark_agent_degraded must be stopped
    let stopped = ctrl.stopped_count.load(Ordering::Relaxed);
    assert!(
        stopped >= 3,
        "expected each failed replacement host (2 attempts) + subagent host stopped, got stopped_count={stopped}"
    );
    let captain_hosts: Vec<_> = ctrl
        .hosts
        .lock()
        .unwrap()
        .iter()
        .filter(|mh| mh.last_role() == Some(HostRole::Captain))
        .cloned()
        .collect();
    assert_eq!(captain_hosts.len(), 3, "initial + 2 respawn attempts");
    assert!(
        !captain_hosts[1].is_alive() && !captain_hosts[2].is_alive(),
        "both failed replacement Captain hosts must be stopped cleanly"
    );
}

#[tokio::test]
async fn wakeup_pause_msg2_resume_deliver_msg3_preserves_fifo_across_iterations() {
    let h = RuntimeTestHarness::start("wake-p3c", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-p3c", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-p3c".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    // Wait for initial turn to become idle
    let init_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if !h
            .hooks
            .registry()
            .slot_state("1")
            .unwrap()
            .captain_turn_active
        {
            break;
        }
        assert!(tokio::time::Instant::now() < init_deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    for i in 0..15 {
        ctrl.sent_prompts.lock().unwrap().clear();
        if i % 2 == 1 {
            ctrl.behavior.lock().unwrap().send_prompt_delay_ms = Some(10);
        } else {
            ctrl.behavior.lock().unwrap().send_prompt_delay_ms = None;
        }

        h.cp.set_project_status("proj-p3c", "paused").await.unwrap();
        let msg2 = format!("MSG_2_{i}");
        let msg3 = format!("MSG_3_{i}");
        h.hooks
            .wakeups()
            .deliver_prompt("1", "proj-p3c", msg2.clone())
            .await;

        h.cp.set_project_status("proj-p3c", "active").await.unwrap();
        h.hooks
            .wakeups()
            .deliver_prompt("1", "proj-p3c", msg3.clone())
            .await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let count = ctrl.sent_prompts.lock().unwrap().len();
            let active = h
                .hooks
                .registry()
                .slot_state("1")
                .unwrap()
                .captain_turn_active;
            if count == 2 && !active {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "iteration {i}: timed out waiting for MSG_2/MSG_3 delivery (count={count}, active={active})"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let delivered: Vec<String> = ctrl
            .sent_prompts
            .lock()
            .unwrap()
            .iter()
            .map(|(_, p)| p.clone())
            .collect();
        assert_eq!(
            delivered,
            vec![msg2, msg3],
            "iteration {i}: pause(MSG_2) -> resume -> deliver_prompt(MSG_3) inverted FIFO order"
        );
    }
}

#[tokio::test]
async fn wakeup_pause_human_messages_resume_then_human_msg3_preserves_fifo() {
    let h = RuntimeTestHarness::start("wake-p3e", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.auto_complete_prompts = true;
        b.send_prompt_delay_ms = Some(50);
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-p3e", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-p3e".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    // Wait for initial turn to become idle
    let init_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if !h
            .hooks
            .registry()
            .slot_state("1")
            .unwrap()
            .captain_turn_active
        {
            break;
        }
        assert!(tokio::time::Instant::now() < init_deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    for i in 0..5 {
        ctrl.sent_prompts.lock().unwrap().clear();

        h.cp.set_project_status("proj-p3e", "paused").await.unwrap();
        let tag_2a = format!("API_MSG_2A_{i}");
        let tag_2b = format!("API_MSG_2B_{i}");
        let tag_3 = format!("API_MSG_3_{i}");
        h.cp.send_human_message("proj-p3e", &format!("r2a-{i}"), json!({ "msg": tag_2a }))
            .await
            .unwrap();
        h.cp.send_human_message("proj-p3e", &format!("r2b-{i}"), json!({ "msg": tag_2b }))
            .await
            .unwrap();
        if i % 2 == 0 {
            // Give EventBus run_loop time to buffer both into paused_buffer before resume
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        h.cp.set_project_status("proj-p3e", "active").await.unwrap();
        if i % 2 == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        h.cp.send_human_message("proj-p3e", &format!("r3-{i}"), json!({ "msg": tag_3 }))
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let count = ctrl.sent_prompts.lock().unwrap().len();
            let active = h
                .hooks
                .registry()
                .slot_state("1")
                .unwrap()
                .captain_turn_active;
            if count == 3 && !active {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "iteration {i}: timed out waiting for 3 human messages (count={count}, active={active})"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let delivered: Vec<String> = ctrl
            .sent_prompts
            .lock()
            .unwrap()
            .iter()
            .map(|(_, p)| p.clone())
            .collect();
        let idx_2a = delivered.iter().position(|p| p.contains(&tag_2a));
        let idx_2b = delivered.iter().position(|p| p.contains(&tag_2b));
        let idx_3 = delivered.iter().position(|p| p.contains(&tag_3));
        assert_eq!(
            (idx_2a, idx_2b, idx_3),
            (Some(0), Some(1), Some(2)),
            "iteration {i}: expected strict FIFO API_MSG_2A < API_MSG_2B < API_MSG_3, got delivered={delivered:?}"
        );
    }
}

struct EnvRestoreGuard {
    saved: Vec<(String, Option<std::ffi::OsString>)>,
}

impl EnvRestoreGuard {
    fn new(keys: &[&str]) -> Self {
        let saved = keys
            .iter()
            .map(|k| ((*k).to_owned(), std::env::var_os(k)))
            .collect();
        Self { saved }
    }

    fn set(&self, key: &str, val: &str) {
        std::env::set_var(key, val);
    }

    fn remove(&self, key: &str) {
        std::env::remove_var(key);
    }
}

impl Drop for EnvRestoreGuard {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..) {
            if let Some(prev) = v {
                std::env::set_var(&k, prev);
            } else {
                std::env::remove_var(&k);
            }
        }
    }
}

static RUNTIME_ENV_LOCK: StdMutex<()> = StdMutex::new(());

async fn acquire_async_env_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

#[test]
fn watchdog_config_from_env_supports_legacy_aliases_and_canonical_precedence() {
    let _lock = RUNTIME_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let env_guard = EnvRestoreGuard::new(&[
        "MPA_WATCHDOG_TICK_MS",
        "MPA_WATCHDOG_POLL_MS",
        "MPA_WATCHDOG_STALE_TIMEOUT_MS",
        "MPA_WATCHDOG_TIMEOUT_MS",
        "MPA_WATCHDOG_STALL_MS",
        "MPA_WATCHDOG_BASE_BACKOFF_MS",
        "MPA_WATCHDOG_BACKOFF_BASE_MS",
        "MPA_WATCHDOG_MAX_RETRIES",
        "MPA_WATCHDOG_HEALTHY_RESET_MS",
    ]);

    for k in [
        "MPA_WATCHDOG_TICK_MS",
        "MPA_WATCHDOG_POLL_MS",
        "MPA_WATCHDOG_STALE_TIMEOUT_MS",
        "MPA_WATCHDOG_TIMEOUT_MS",
        "MPA_WATCHDOG_STALL_MS",
        "MPA_WATCHDOG_BASE_BACKOFF_MS",
        "MPA_WATCHDOG_BACKOFF_BASE_MS",
        "MPA_WATCHDOG_MAX_RETRIES",
        "MPA_WATCHDOG_HEALTHY_RESET_MS",
    ] {
        env_guard.remove(k);
    }

    // 1. Legacy fallback aliases only (tier2_05 + tier3_exec_subagent_watchdog)
    env_guard.set("MPA_WATCHDOG_POLL_MS", "350");
    env_guard.set("MPA_WATCHDOG_STALL_MS", "3200");
    env_guard.set("MPA_WATCHDOG_BACKOFF_BASE_MS", "250");
    env_guard.set("MPA_WATCHDOG_MAX_RETRIES", "2");
    let cfg_stall = WatchdogConfig::from_env();
    assert_eq!(cfg_stall.tick_interval, Duration::from_millis(350));
    assert_eq!(cfg_stall.stale_timeout, Duration::from_millis(3200));
    assert_eq!(cfg_stall.base_backoff, Duration::from_millis(250));
    assert_eq!(cfg_stall.max_retries, 2);

    // 2. MPA_WATCHDOG_TIMEOUT_MS takes precedence over MPA_WATCHDOG_STALL_MS
    env_guard.set("MPA_WATCHDOG_TIMEOUT_MS", "4500");
    let cfg_timeout = WatchdogConfig::from_env();
    assert_eq!(cfg_timeout.stale_timeout, Duration::from_millis(4500));

    // 3. Canonical MPA_WATCHDOG_* keys win over all legacy aliases
    env_guard.set("MPA_WATCHDOG_TICK_MS", "111");
    env_guard.set("MPA_WATCHDOG_STALE_TIMEOUT_MS", "2222");
    env_guard.set("MPA_WATCHDOG_BASE_BACKOFF_MS", "333");
    let cfg_canonical = WatchdogConfig::from_env();
    assert_eq!(cfg_canonical.tick_interval, Duration::from_millis(111));
    assert_eq!(cfg_canonical.stale_timeout, Duration::from_millis(2222));
    assert_eq!(cfg_canonical.base_backoff, Duration::from_millis(333));
}

#[tokio::test]
async fn watchdog_mark_degraded_clears_runtime_and_switch_rescues_without_override() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = acquire_async_env_lock().await;
    let env_guard = EnvRestoreGuard::new(&[
        "MPA_FORCE_HEADLESS",
        "MPA_DSH_BIN",
        "MPA_DSH_SOURCE_HOME",
        "MPA_DAEMON_API_BASE",
        "AGENT_CHANNEL_BIN",
    ]);

    let h = RuntimeTestHarness::start("switch-rescue", WatchdogConfig::default(), true).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
    }
    // Register override ONLY for Pi (Dsh has NO override, so has_override(Dsh) == false).
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    // Set up executable fake `dsh` + dummy `agent-channel` + empty DSH source home for non-override DshHost rescue.
    let bin_dir = h.ws.root.join("fake-bins");
    let empty_dsh_home = h.ws.root.join("empty-dsh-home");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&empty_dsh_home).unwrap();
    let fake_dsh = bin_dir.join("dsh");
    fs::write(
        &fake_dsh,
        "#!/bin/sh\necho '{\"type\":\"text\",\"text\":\"ok\"}'\nexit 0\n",
    )
    .unwrap();
    let mut perms = fs::metadata(&fake_dsh).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_dsh, perms).unwrap();

    let fake_ac = bin_dir.join("agent-channel");
    fs::write(&fake_ac, "#!/bin/sh\nexit 0\n").unwrap();
    let mut ac_perms = fs::metadata(&fake_ac).unwrap().permissions();
    ac_perms.set_mode(0o755);
    fs::set_permissions(&fake_ac, ac_perms).unwrap();

    env_guard.set("MPA_FORCE_HEADLESS", "1");
    env_guard.set("MPA_DSH_BIN", fake_dsh.to_str().unwrap());
    env_guard.set("MPA_DSH_SOURCE_HOME", empty_dsh_home.to_str().unwrap());
    env_guard.set("MPA_DAEMON_API_BASE", h.base_url.as_deref().unwrap());
    env_guard.set("AGENT_CHANNEL_BIN", fake_ac.to_str().unwrap());

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-rescue", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.spawn_agent("2", "StoppedPeer").await.unwrap();

    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-rescue".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-rescue".into(),
        harness: HarnessKind::Pi,
        is_leader: false,
        role: "peer".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    let pre_deg = h.cp.get_agent("1").await.unwrap();
    assert!(pre_deg.pid.is_some());
    assert!(pre_deg.subagent_pid.is_some());
    assert!(pre_deg.host_session_id.is_some());

    // Simulate agent 2 being intentionally stopped (slot removed + lifecycle_status = "stopped").
    let (cap2, sub2) = h.hooks.registry().remove_slot("2");
    if let Some(c) = cap2 {
        let _ = c.host.stop_host().await;
    }
    if let Some(s) = sub2 {
        let _ = s.host.stop_host().await;
    }
    h.cp.update_agent_host_runtime(
        "2",
        Some("stopped"),
        Some(None),
        Some(None),
        Some(None),
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();

    // Mark Leader 1 degraded via Watchdog -> clears runtime PIDs/session_id and removes slot (`had_live == false`).
    h.hooks
        .watchdog()
        .mark_agent_degraded("1", "proj-rescue", "simulated exhaustion")
        .await;

    let degraded = h.cp.get_agent("1").await.unwrap();
    assert_eq!(degraded.lifecycle_status, "degraded");
    assert_eq!(
        degraded.pid, None,
        "mark_agent_degraded must clear stale pid"
    );
    assert_eq!(
        degraded.subagent_pid, None,
        "mark_agent_degraded must clear stale subagent_pid"
    );
    assert_eq!(
        degraded.host_session_id, None,
        "mark_agent_degraded must clear stale host_session_id"
    );
    assert!(!h.hooks.is_host_running("1"));
    assert!(!h.hooks.registry().factory().has_override(HarnessKind::Dsh));

    // Rescue degraded Leader 1 via switch_agent to non-override Dsh (`had_live == false && has_override == false`).
    let switched =
        h.cp.switch_agent(
            "1",
            Some(HarnessKind::Dsh),
            Some(Some("dsh-m".into())),
            None,
        )
        .await
        .unwrap();
    assert_eq!(switched.harness.as_deref(), Some("dsh"));
    assert_eq!(switched.model.as_deref(), Some("dsh-m"));
    assert!(
        h.hooks.is_host_running("1"),
        "switch_agent must relaunch live Captain+Subagent hosts when rescuing a degraded agent even without has_override"
    );
    assert!(switched.host_session_id.is_some());
    assert_eq!(switched.last_error, None);
    assert_eq!(switched.recovery_attempts, 0);

    // Switching an intentionally stopped agent to non-override Dsh must NOT auto-launch hosts.
    let switched_stopped =
        h.cp.switch_agent("2", Some(HarnessKind::Dsh), None, None)
            .await
            .unwrap();
    assert_eq!(switched_stopped.lifecycle_status, "idle");
    assert!(
        !h.hooks.is_host_running("2"),
        "switch_agent must NOT auto-launch hosts for an intentionally stopped agent"
    );
}

#[tokio::test]
async fn v20_repeated_crashes_reset_only_after_new_verified_evidence() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(1);
    let h = RuntimeTestHarness::start("crash-progress", cfg, false).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));
    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("recover", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Member").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "recover".into(),
            harness: HarnessKind::Pi,
            is_leader: false,
            role: "member".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();
    let sid = hired.agent.host_session_id.unwrap();
    let mut events = h.cp.subscribe_events();
    for (n, output) in ["first", "second", "third", "fourth", "first"]
        .iter()
        .enumerate()
    {
        let repeated = n == 4;
        h.hooks
            .watchdog()
            .record_host_event(
                "1",
                HostRole::Captain,
                &HostEvent::ToolUpdate {
                    session_id: sid.clone(),
                    call_id: Some(format!("operation-{n}")),
                    tool_name: "read".into(),
                    status: "completed".into(),
                    observation: (*output).into(),
                },
            )
            .await;
        let current = ctrl.latest_host(HostRole::Captain).unwrap();
        current.simulate_crash(Some(137), Some("injected exit"));
        let event = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.agent_id.as_deref() == Some("1")
                    && (event.kind == "agent_degraded"
                        || event.kind == "host_resumed" && event.payload["role"] == "captain")
                {
                    break event;
                }
            }
        })
        .await
        .expect("missing host recovery result");
        if repeated {
            assert_eq!(event.kind, "agent_degraded");
        } else {
            assert_eq!(event.kind, "host_resumed");
            assert_eq!(event.payload["attempt"], 1);
            assert_eq!(
                h.cp.get_agent("1").await.unwrap().host_session_id.as_ref(),
                Some(&sid)
            );
        }
    }
    assert_eq!(ctrl.resumed_calls.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn watchdog_consecutive_host_crashes_exhaust_max_retries_and_degrade() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_secs(5))
        .with_base_backoff(Duration::from_millis(15))
        .with_max_retries(2)
        .with_healthy_reset_window(Duration::from_secs(60));
    let h = RuntimeTestHarness::start("l2-consec", cfg, false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-consec", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-consec".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    // Crash initial Captain + 2 successful respawns -> 3rd crash must exhaust max_retries=2 and mark degraded
    for crash_num in 1..=3 {
        let cur_cap = loop {
            let captains: Vec<_> = ctrl
                .hosts
                .lock()
                .unwrap()
                .iter()
                .filter(|mh| mh.last_role() == Some(HostRole::Captain) && mh.is_alive())
                .cloned()
                .collect();
            if let Some(last) = captains.into_iter().last() {
                break last;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let prev_count = ctrl
            .hosts
            .lock()
            .unwrap()
            .iter()
            .filter(|mh| mh.last_role() == Some(HostRole::Captain))
            .count();
        cur_cap.simulate_crash(Some(137), Some("SIGKILL"));

        if crash_num <= 2 {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                let count = ctrl
                    .hosts
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|mh| mh.last_role() == Some(HostRole::Captain))
                    .count();
                if count > prev_count {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "expected respawn after crash #{crash_num}"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "degraded" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "consecutive host crashes must exhaust max_retries and mark agent degraded"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let proj = h.cp.get_project("proj-consec").await.unwrap();
    assert_eq!(proj.leader_id.as_deref(), Some("1"));
}

#[tokio::test]
async fn prompts_and_subagent_isolation_enforce_workspace_and_default_cwd() {
    let h = RuntimeTestHarness::start("iso-cwd", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    ctrl.behavior.lock().unwrap().auto_complete_initial = true;
    h.hooks
        .register_host_override(HarnessKind::Dsh, ctrl.builder(HarnessKind::Dsh));
    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-iso-cwd", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "AgentOne").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-iso-cwd".into(),
            harness: HarnessKind::Dsh,
            is_leader: false,
            role: "member".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();

    // 0. Captain system prompt & initial prompt include workspace_path, branch_name, and ZZZ prohibition
    {
        let sessions = ctrl.started_sessions.lock().unwrap();
        let cap_spec = sessions
            .first()
            .expect("expected hired Captain SessionSpec");
        assert!(cap_spec
            .system_prompt
            .contains(&hired.workspace_path.display().to_string()));
        assert!(cap_spec.system_prompt.contains("mpa/agent-1"));
        assert!(cap_spec.system_prompt.contains("ZZZ"));
        assert!(cap_spec.system_prompt.contains("native tools directly"));
        assert!(!cap_spec.system_prompt.contains("subagent_spawn"));
        assert!(!h.hooks.is_subagent_host_running("1"));
        assert!(cap_spec
            .initial_prompt
            .contains(&hired.workspace_path.display().to_string()));
    }

    // 1. Subagent prompts include workspace_path, branch_name, ZZZ prohibition, and reviewer non-exec guidance
    let branch = "mpa/agent-1";
    for role in [
        SubagentRole::Reader,
        SubagentRole::Reviewer,
        SubagentRole::Worker,
    ] {
        let p = subagent_system_prompt(role, "proj-iso-cwd", "1", &hired.workspace_path, branch);
        assert!(
            p.contains(&hired.workspace_path.display().to_string()),
            "missing workspace_path in {role:?} prompt: {p}"
        );
        assert!(p.contains(branch), "missing branch in {role:?} prompt: {p}");
        assert!(
            p.contains("ZZZ"),
            "missing ZZZ prohibition in {role:?} prompt: {p}"
        );
        if role == SubagentRole::Reviewer {
            assert!(p.contains("bash_start"));
            assert!(p.contains("./test.sh"));
        }
    }

    // 2. apply_subagent_env_isolation_with_cwd sets MPA_EXEC_DEFAULT_CWD and strips channel creds
    let mut cmd = tokio::process::Command::new("env");
    for k in SUBAGENT_STRIPPED_ENV_VARS {
        cmd.env(k, "POISONED");
    }
    apply_subagent_env_isolation_with_cwd(
        &mut cmd,
        Some(&h.ws.state_dir().join("exec.sock")),
        "1",
        "proj-iso-cwd",
        Some("sub-1"),
        Some(&hired.workspace_path),
    );
    let env_out = cmd.output().await.unwrap();
    assert!(env_out.status.success());
    let env_txt = String::from_utf8_lossy(&env_out.stdout);
    for k in SUBAGENT_STRIPPED_ENV_VARS {
        assert!(!env_txt.lines().any(|l| l.starts_with(&format!("{k}="))));
    }
    assert!(env_txt.contains(&format!(
        "MPA_EXEC_DEFAULT_CWD={}",
        hired.workspace_path.display()
    )));

    // 3. ExecManager::bash_start with ControlPlaneExecHook resolves hired agent workspace when cwd is None
    let res = h
        .exec
        .bash_start(BashStartRequest {
            command: "pwd".into(),
            cwd: None,
            timeout_sec: Some(10),
            owner_agent_id: Some("1".into()),
            subagent_id: Some("sub-1".into()),
            project_name: Some("proj-iso-cwd".into()),
            session_id: None,
        })
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut pwd_out = String::new();
    while tokio::time::Instant::now() < deadline {
        let st = h.exec.bash_status(&res.job_id).await.unwrap();
        if st.state != "running" {
            pwd_out = h
                .exec
                .bash_output(&res.job_id, None, None)
                .await
                .unwrap()
                .data;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        fs::canonicalize(pwd_out.trim()).unwrap(),
        fs::canonicalize(&hired.workspace_path).unwrap()
    );

    // 4. DSH subagent.patch.yml forwards MPA_EXEC_DEFAULT_CWD
    let dsh_patch = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins/dsh/subagent.patch.yml"),
    )
    .unwrap();
    assert!(dsh_patch.contains("MPA_EXEC_DEFAULT_CWD"));
}

#[tokio::test]
async fn captain_wakeup_sync_completion_does_not_overwrite_idle_back_to_running() {
    let h = RuntimeTestHarness::start("g3-sync-complete", WatchdogConfig::default(), false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
        b.sync_complete_on_send_prompt = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-g3a", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-g3a".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    // Wait for initial turn completion -> idle
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "idle" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for initial idle"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    for i in 0..5 {
        h.cp.send_human_message(
            "proj-g3a",
            &format!("req-sync-{i}"),
            json!({"text": format!("ping {i}")}),
        )
        .await
        .unwrap();
        let wait_dl = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let prompts = ctrl.sent_prompts.lock().unwrap().len();
            let status = h.cp.get_agent("1").await.unwrap().lifecycle_status;
            if prompts > i && status == "idle" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < wait_dl,
                "agent stuck in lifecycle_status={status} after synchronous completion on iter {i}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn captain_wakeup_session_not_found_deferred_transitions_running_to_idle() {
    for pause_on_resume in [false, true] {
        let label = if pause_on_resume {
            "g3-snf-resume-def"
        } else {
            "g3-snf-send-def"
        };
        let proj = if pause_on_resume {
            "proj-g3b"
        } else {
            "proj-g3c"
        };
        let h = RuntimeTestHarness::start(label, WatchdogConfig::default(), false).await;
        let ctrl = MockHostController::new();
        {
            let mut b = ctrl.behavior.lock().unwrap();
            b.auto_complete_initial = true;
            b.auto_complete_prompts = true;
        }
        h.hooks
            .register_host_override(HarnessKind::Pi, ctrl.builder(HarnessKind::Pi));

        init_git_repo(&h.ws.repo_dir());
        h.cp.create_project(proj, &h.ws.repo_dir(), false)
            .await
            .unwrap();
        h.cp.spawn_agent("1", "Cap").await.unwrap();
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: proj.into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if h.cp.get_agent("1").await.unwrap().lifecycle_status == "idle" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for initial idle"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let hooks = h.hooks.clone();
        let proj_owned = proj.to_owned();
        let hook_fired = Arc::new(tokio::sync::Notify::new());
        let hook_fired_tx = hook_fired.clone();
        let hook_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = hooks.on_project_paused(&proj_owned);
            hook_fired_tx.notify_one();
        });
        {
            let mut b = ctrl.behavior.lock().unwrap();
            b.fail_next_send_prompt_session_not_found = true;
            if pause_on_resume {
                b.fail_resume_session = true;
                b.on_resume_session_hook = Some(hook_fn);
            } else {
                b.on_send_prompt_hook = Some(hook_fn);
            }
        }

        h.cp.send_human_message(proj, "req-snf", json!({"text": "deferred prompt"}))
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(2), hook_fired.notified())
            .await
            .expect("timed out waiting for SessionNotFound / pause hook to fire");

        // Must transition back to "idle" instead of leaking "running" in SQLite
        let idle_dl = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let st = h.cp.get_agent("1").await.unwrap().lifecycle_status;
            if st == "idle" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < idle_dl,
                "lifecycle_status leaked as '{st}' after SessionNotFound -> Deferred (pause_on_resume={pause_on_resume})"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        // Unpause and ensure the deferred prompt is still queued and gets delivered cleanly
        ctrl.behavior.lock().unwrap().fail_resume_session = false;
        h.hooks.on_project_resumed(proj).unwrap();

        let deliver_dl = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let delivered = ctrl
                .sent_prompts
                .lock()
                .unwrap()
                .iter()
                .any(|(_, p)| p.contains("deferred prompt"));
            let st = h.cp.get_agent("1").await.unwrap().lifecycle_status;
            if delivered && st == "idle" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deliver_dl,
                "deferred prompt did not deliver after resume (delivered={delivered}, status={st})"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
}

#[tokio::test]
async fn sigkill_mid_captain_session_recovery_yields_to_host_respawn_without_degrading() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(20))
        .with_stale_timeout(Duration::from_millis(80))
        .with_base_backoff(Duration::from_millis(200))
        .with_max_retries(3);
    let h = RuntimeTestHarness::start("sigkill-mid-l1", cfg, true).await;
    let ctrl = MockHostController::new();
    h.hooks
        .register_host_override(HarnessKind::Dsh, ctrl.builder(HarnessKind::Dsh));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-l1-kill", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-l1-kill".into(),
        harness: HarnessKind::Dsh,
        is_leader: true,
        role: "leader".into(),
        model: Some("m1".into()),
        sub_model: Some("m2".into()),
    })
    .await
    .unwrap();

    let orig_cap = ctrl.latest_host(HostRole::Captain).unwrap();
    let orig_handle = h.hooks.registry().captain_host("1").unwrap();

    // Wait for Level-1 stall recovery (SIGSTOP equivalent: no heartbeat, turn stays active)
    let stall_dl = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let logs = h.hooks.read_agent_logs("1", 50).unwrap_or_default();
        if logs
            .iter()
            .any(|l| l.contains("watchdog resume attempt 1/3"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < stall_dl,
            "watchdog did not enter Level-1 recovery; logs={logs:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Inject SIGKILL mid-Level-1 recovery
    orig_cap.simulate_crash(Some(137), Some("SIGKILL"));

    // Watchdog must yield Level-1 recovery and respawn a new Captain host PID without mark_agent_degraded
    let respawn_dl = tokio::time::Instant::now() + Duration::from_secs(5);
    let new_pid = loop {
        let rec = h.cp.get_agent("1").await.unwrap();
        assert_ne!(
            rec.lifecycle_status, "degraded",
            "agent must NOT be marked degraded when host dies mid-Level-1 recovery"
        );
        if let Some(cur) = h.hooks.registry().captain_host("1") {
            if !Arc::ptr_eq(&cur, &orig_handle) && cur.host.is_alive() {
                if let Some(pid) = cur.pid() {
                    if rec.pid == Some(i64::from(pid)) {
                        break pid;
                    }
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < respawn_dl,
            "timed out waiting for Level-2 captain respawn; rec={rec:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_ne!(new_pid, orig_cap.mock_pid);

    // Also verify /api/v1/orchestrator/agents/1/status exposes live captain_pid, turn_active, wakeup_queue_len
    let base_url = h.base_url.as_ref().unwrap();
    let token = fs::read_to_string(h.ws.state_dir().join("admin.token"))
        .unwrap()
        .trim()
        .to_owned();
    let status_json: Value = reqwest::Client::new()
        .get(format!("{base_url}/api/v1/orchestrator/agents/1/status"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_json["captain_pid"], json!(i64::from(new_pid)));
    assert!(status_json["turn_active"].is_boolean());
    assert!(status_json["wakeup_queue_len"].is_u64());
}

#[tokio::test]
async fn host_failed_non_recoverable_when_dead_delegates_to_host_exited_respawn() {
    let cfg = WatchdogConfig::default()
        .with_tick_interval(Duration::from_millis(25))
        .with_base_backoff(Duration::from_millis(20));
    let h = RuntimeTestHarness::start("dead-failed-respawn", cfg, false).await;
    let ctrl = MockHostController::new();
    {
        let mut b = ctrl.behavior.lock().unwrap();
        b.auto_complete_initial = true;
    }
    h.hooks
        .register_host_override(HarnessKind::Agy, ctrl.builder(HarnessKind::Agy));

    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("proj-dead-fail", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-dead-fail".into(),
            harness: HarnessKind::Agy,
            is_leader: true,
            role: "leader".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap();

    let orig_cap = ctrl.latest_host(HostRole::Captain).unwrap();
    let orig_handle = h.hooks.registry().captain_host("1").unwrap();
    let cap_sid = hired.agent.host_session_id.unwrap();

    // Mark host dead WITHOUT emitting HostExited, then emit HostEvent::Failed { recoverable: false }
    orig_cap.alive.store(false, Ordering::SeqCst);
    orig_cap.emit(HostEvent::Failed {
        session_id: cap_sid,
        error: "agy acp closed during session/prompt".into(),
        recoverable: false,
    });

    let dl = tokio::time::Instant::now() + Duration::from_secs(4);
    let new_pid = loop {
        let rec = h.cp.get_agent("1").await.unwrap();
        assert_ne!(
            rec.lifecycle_status, "degraded",
            "dead host emitting Failed(recoverable=false) must delegate to HostExited respawn, not mark_agent_degraded"
        );
        if let Some(cur) = h.hooks.registry().captain_host("1") {
            if !Arc::ptr_eq(&cur, &orig_handle) && cur.host.is_alive() {
                if let Some(pid) = cur.pid() {
                    break pid;
                }
            }
        }
        assert!(tokio::time::Instant::now() < dl);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_ne!(new_pid, orig_cap.mock_pid);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_turn_memory_across_harnesses_and_subagents() {
    let h = RuntimeTestHarness::start("mem-turns", WatchdogConfig::default(), true).await;
    let ctrl = MockHostController::new();
    ctrl.behavior.lock().unwrap().auto_complete_initial = true;
    let kinds = [
        HarnessKind::Dsh,
        HarnessKind::Codex,
        HarnessKind::Agy,
        HarnessKind::Pi,
    ];
    for kind in kinds {
        h.hooks.register_host_override(kind, ctrl.builder(kind));
    }
    init_git_repo(&h.ws.repo_dir());
    h.cp.create_project("turns", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Captain").await.unwrap();
    h.cp.spawn_agent("2", "Peer").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "turns".into(),
        harness: kinds[0],
        is_leader: false,
        role: "member".into(),
        model: Some("model".into()),
        sub_model: Some("sub".into()),
    })
    .await
    .unwrap();
    let mem = h.cp.memory();
    let idle = || async {
        tokio::time::timeout(Duration::from_secs(3), async {
            while h.hooks.captain_turn_active("1") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        mem.flush_captures().await.unwrap();
    };
    idle().await;
    mem.execute_agent_op(
        "2",
        &json!({"op":"memory_add","content":"quasar peer-only"}),
    )
    .await
    .unwrap();
    mem.execute_agent_op(
        "1",
        &json!({"op":"memory_add","content":"quasar private-note"}),
    )
    .await
    .unwrap();
    mem.execute_agent_op(
        "1",
        &json!({"op":"kb_upsert","title":"quasar","content":"shared-guide"}),
    )
    .await
    .unwrap();
    for (i, kind) in kinds.iter().enumerate() {
        if i > 0 {
            h.cp.switch_agent("1", Some(*kind), None, None)
                .await
                .unwrap();
            idle().await;
        }
        let prompt = if i == 0 {
            "investigate quasar migration errors"
        } else {
            "continue quasar"
        };
        h.hooks
            .wakeups()
            .deliver_prompt("1", "turns", prompt.into())
            .await;
        let (sid, wire) = ctrl.sent_prompts.lock().unwrap().last().unwrap().clone();
        assert!(
            wire.contains("private-note")
                && wire.contains("shared-guide")
                && !wire.contains("peer-only"),
            "{wire}"
        );
        if i > 0 {
            assert!(wire.contains("evidence-0"), "{wire}");
        }
        let host = ctrl.latest_host(HostRole::Captain).unwrap();
        for call in ["c1", "c2"] {
            host.emit(HostEvent::ToolCall {
                call_id: Some(call.into()),
                session_id: sid.clone(),
                tool_name: "build".into(),
            });
        }
        host.emit(HostEvent::ToolUpdate {
            session_id: sid.clone(),
            tool_name: "build".into(),
            call_id: Some("c2".into()),
            status: "completed".into(),
            observation: "second finished first".into(),
        });
        host.emit(HostEvent::ToolUpdate {
            session_id: sid.clone(),
            tool_name: "build".into(),
            call_id: Some("c1".into()),
            status: "failed".into(),
            observation: "exit code 3".into(),
        });
        host.emit(HostEvent::Completed {
            session_id: sid,
            output: format!("evidence-{i}\nAuthorization: Bearer do-not-store"),
            external_session_id: None,
        });
        idle().await;
    }
    let (tasks, total) = mem.list_tasks("1".into(), 50, 0).await.unwrap();
    assert_eq!(total, 1, "{tasks:?}");
    let id = &tasks[0].task_id;
    let page = h
        .http_client
        .as_ref()
        .unwrap()
        .episode_page("1", id, 0, 2)
        .await
        .unwrap();
    assert_eq!(page.traces.len(), 2);
    assert_eq!(page.episode.message_count, 8);
    let page2 = mem
        .execute_agent_op(
            "1",
            &json!({"op":"task_list","task_id":id,"after_id":page.next_after_id.unwrap()}),
        )
        .await
        .unwrap();
    assert_eq!(page2["traces"].as_array().unwrap().len(), 2);
    assert_eq!(page2["traces"][1]["metadata"]["trace"]["harness"], "pi");
    assert!(mem
        .episode_page("2".into(), id.clone(), 0, 2)
        .await
        .is_err());
    let trace = &page.traces[0];
    assert_eq!(
        trace.metadata["trace"]["steps"][0]["observation"],
        "exit code 3"
    );
    assert_eq!(
        trace.metadata["trace"]["steps"][1]["observation"],
        "second finished first"
    );
    assert!(!trace.content.contains("do-not-store") && !trace.content.contains("private-note"));
    assert!(!trace.metadata.to_string().contains("do-not-store"));
    h.cp.restart_agent("1").await.unwrap();
    idle().await;
    ctrl.behavior.lock().unwrap().sync_complete_on_send_prompt = true;
    h.hooks
        .wakeups()
        .deliver_prompt("1", "turns", "new task: quasar".into())
        .await;
    idle().await;
    assert!(ctrl
        .sent_prompts
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .1
        .contains("evidence-0"));
    assert_eq!(
        mem.episode_page("1".into(), id.clone(), 0, 5)
            .await
            .unwrap()
            .episode
            .status,
        "completed"
    );

    let sub =
        h.cp.subagent_spawn("1", "reader", "quasar", None)
            .await
            .unwrap();
    let sid = sub["subagent_id"].as_str().unwrap();
    let spec = ctrl
        .started_sessions
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.session_id == sid)
        .unwrap()
        .clone();
    assert!(spec.initial_prompt.contains("shared-guide"));
    assert!(
        !spec.initial_prompt.contains("private-note")
            && !spec.initial_prompt.contains("evidence-0")
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        while h.cp.subagent_output("1", sid).await.unwrap()["status"] != "completed" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    mem.flush_captures().await.unwrap();
    let (tasks, _) = mem.list_tasks("1".into(), 50, 0).await.unwrap();
    let sub_task = tasks.iter().find(|t| t.session_id.ends_with(sid)).unwrap();
    assert_eq!(sub_task.status, "completed");
    let page = mem
        .episode_page("1".into(), sub_task.task_id.clone(), 0, 10)
        .await
        .unwrap();
    assert_eq!(page.traces[0].metadata["trace"]["role"], "reader");
    assert!(page.traces[0].metadata["parent_episode_id"].is_string());
    ctrl.behavior.lock().unwrap().auto_complete_initial = false;
    let pending =
        h.cp.subagent_spawn("1", "reader", "quasar cancel", None)
            .await
            .unwrap();
    let pending_id = pending["subagent_id"].as_str().unwrap();
    h.cp.subagent_cancel("1", pending_id).await.unwrap();
    mem.flush_captures().await.unwrap();
    let (tasks, count) = mem.list_tasks("1".into(), 50, 0).await.unwrap();
    assert_eq!(
        tasks
            .iter()
            .find(|t| t.session_id.ends_with(pending_id))
            .unwrap()
            .outcome,
        "cancelled"
    );
    mem.update_config(
        serde_json::from_value(json!({"consolidation":{"auto_capture":false,"auto_recall":false}}))
            .unwrap(),
    )
    .await
    .unwrap();
    h.hooks
        .wakeups()
        .deliver_prompt("1", "turns", "new task: quasar disabled".into())
        .await;
    idle().await;
    assert_eq!(
        ctrl.sent_prompts.lock().unwrap().last().unwrap().1,
        "new task: quasar disabled"
    );
    assert_eq!(mem.list_tasks("1".into(), 50, 0).await.unwrap().1, count);
    h.cp.shutdown_runtime().await;
}
