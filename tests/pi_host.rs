use agent_channel::admin::serve_unix_with_control;
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, HireAgentRequest, WorkerJob, WorkerOp, WorkerReply,
};
use agent_channel::memory::service::MemoryService;
use agent_channel::orchestrator::exec::{has_live_pgid_member, ControlPlaneExecHook, ExecManager};
use agent_channel::orchestrator::host::{
    DefaultHostFactory, HarnessHost, HostConfig, HostError, HostEvent, HostExecutionMode, HostRole,
    LiveOrchestratorHooks, SessionSpec, SUBAGENT_STRIPPED_ENV_VARS,
};
use agent_channel::orchestrator::pi::PiHost;
use agent_channel::orchestrator::watchdog::WatchdogConfig;
use agent_channel::orchestrator::{
    HarnessKind, ManagedPaths, OrchestratorHooks, OrchestratorState, SubagentRole,
};
use agent_channel::store::{Error as StoreError, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};

static SEQ: AtomicU32 = AtomicU32::new(0);
static ENV_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn new() -> Self {
        Self { saved: Vec::new() }
    }

    fn set(&mut self, key: &str, val: &str) {
        if !self.saved.iter().any(|(k, _)| k == key) {
            self.saved.push((key.to_owned(), std::env::var(key).ok()));
        }
        std::env::set_var(key, val);
    }

    fn remove(&mut self, key: &str) {
        if !self.saved.iter().any(|(k, _)| k == key) {
            self.saved.push((key.to_owned(), std::env::var(key).ok()));
        }
        std::env::remove_var(key);
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, prev) in self.saved.iter().rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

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
            "mpa-pi-host-{label}-{}-{nanos:x}-{seq:x}",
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
    fs::write(dir.join("README.md"), "# Pi Host Test Repo\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "initial commit"]);
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

struct PiTestControlPlane {
    ws: TempWorkspace,
    cp: ControlPlaneHandle,
    hooks: Arc<LiveOrchestratorHooks>,
    shutdown_tx: watch::Sender<bool>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    admin_task: Option<tokio::task::JoinHandle<()>>,
    _jobs_tx: mpsc::Sender<WorkerJob>,
}

impl PiTestControlPlane {
    async fn start(label: &str) -> Self {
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
            WatchdogConfig::default(),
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
        cp.attach_exec_manager(exec);
        cp.start_runtime(shutdown_rx.clone());

        let sock_path = ws.state_dir().join("admin.sock");
        let uds = UnixListener::bind(&sock_path).unwrap();
        let cp_clone = cp.clone();
        let eb_clone = event_bus.clone();
        let rx_clone = shutdown_rx.clone();
        let admin_task = tokio::spawn(async move {
            let _ = serve_unix_with_control(uds, memory, Some(cp_clone), Some(eb_clone), rx_clone)
                .await;
        });

        Self {
            ws,
            cp,
            hooks,
            shutdown_tx,
            worker_thread: Some(worker_thread),
            admin_task: Some(admin_task),
            _jobs_tx: jobs_tx,
        }
    }
}

impl Drop for PiTestControlPlane {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(t) = self.admin_task.take() {
            t.abort();
        }
        if let Some(wt) = self.worker_thread.take() {
            let _ = wt;
        }
    }
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[tokio::test]
async fn pi_host_capabilities_and_isolated_agent_dir() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("isolated-dir");
    init_git_repo(&ws.repo_dir());

    let src_pi_dir = ws.root.join("src-pi-agent");
    fs::create_dir_all(&src_pi_dir).unwrap();
    fs::write(
        src_pi_dir.join("auth.json"),
        r#"{"zai-coding-cn":{"key":"k1"}}"#,
    )
    .unwrap();
    fs::write(src_pi_dir.join("models.json"), r#"{"providers":{}}"#).unwrap();
    fs::write(src_pi_dir.join("models-store.json"), r#"{"models":[]}"#).unwrap();
    fs::write(
        src_pi_dir.join("settings.json"),
        r#"{"defaultProvider":"zai-coding-cn","defaultModel":"glm-5.3","extensions":["./user-ext.js"],"packages":["user-pkg"]}"#,
    )
    .unwrap();
    fs::write(
        src_pi_dir.join("mcp.json"),
        r#"{"mcpServers":{"daily_secret":{"command":"echo"}}}"#,
    )
    .unwrap();

    let mock_pi = ws.root.join("bin/pi");
    write_executable(&mock_pi, "#!/bin/sh\nexit 0\n");

    env_guard.set("MPA_PI_SOURCE_AGENT_DIR", src_pi_dir.to_str().unwrap());
    env_guard.set("MPA_FORCE_HEADLESS", "1");
    env_guard.set("MPA_PI_BIN", mock_pi.to_str().unwrap());

    let host = PiHost::new(HostRole::Captain);
    let caps = host.capabilities();
    assert!(caps.implemented);
    assert!(caps.supports_multiplexing);
    assert!(caps.supports_resume);
    assert!(caps.supports_headless_fallback);

    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Pi,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-iso".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("zai-coding-cn/glm-5.3".into()),
        source_ref: None,
        sub_model: Some("zai-coding-cn/glm-5.3-flash".into()),
        session_nonce: Some("n1".into()),
        daemon_api_base: None,
        admin_socket: Some(ws.state_dir().join("admin.sock")),
        admin_token: None,
        mcp_bin: PathBuf::from("agent-channel"),
        exec_socket: None,
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);
    assert!(host.is_alive());

    let iso_dir = host.isolated_agent_dir().expect("isolated agent dir");
    assert!(iso_dir.starts_with(ws.data_dir().join("runtime/pi/proj-iso/1/captain/agent")));
    assert!(iso_dir.join("auth.json").is_file());
    assert!(iso_dir.join("models.json").is_file());
    assert!(iso_dir.join("models-store.json").is_file());
    assert!(iso_dir.join("settings.json").is_file());
    // Must NEVER copy daily mcp.json
    assert!(!iso_dir.join("mcp.json").exists());

    // Sanitized settings.json strips extensions/packages without mutating source
    let copied_settings: Value =
        serde_json::from_str(&fs::read_to_string(iso_dir.join("settings.json")).unwrap()).unwrap();
    assert!(copied_settings.get("extensions").is_none());
    assert!(copied_settings.get("packages").is_none());
    assert_eq!(copied_settings["defaultModel"], "glm-5.3");

    let orig_settings: Value =
        serde_json::from_str(&fs::read_to_string(src_pi_dir.join("settings.json")).unwrap())
            .unwrap();
    assert!(orig_settings.get("extensions").is_some());
    assert!(src_pi_dir.join("mcp.json").exists());

    // Mode 0600 on copied credentials
    let mode = fs::metadata(iso_dir.join("auth.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    host.stop_host().await.unwrap();
    assert!(!host.is_alive());
}

#[tokio::test]
async fn pi_host_multiplexed_protocol_wakeup_resume_cancel_and_clean_stop() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let h = PiTestControlPlane::start("mx-proto").await;
    init_git_repo(&h.ws.repo_dir());

    let log_file = h.ws.root.join("mock_host_events.jsonl");
    let mock_host = h.ws.root.join("mock_host.mjs");
    let ext_url = format!(
        "file://{}",
        manifest_dir()
            .join("plugins/pi/extensions/agent-channel.js")
            .display()
    );
    let mock_host_code = format!(
        r#"import {{ appendFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";
import {{ verifySessionNonce }} from {ext_url:?};

const logFile = {log_file:?};
const sessions = new Map();

function log(obj) {{
  appendFileSync(logFile, JSON.stringify(obj) + "\n");
}}
function emit(obj) {{
  process.stdout.write(JSON.stringify(obj) + "\n");
}}

let initRole = null;
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", async (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  const cmd = msg.type;
  if (cmd === "init") {{
    initRole = msg.role;
    if (msg.role === "captain") {{
      const nonce = msg.session_nonce || process.env.MPA_SESSION_NONCE;
      delete process.env.MPA_SESSION_NONCE;
      const verified = await verifySessionNonce({{
        nonce,
        agentId: msg.agent_id,
        projectName: msg.project,
        role: "captain",
        harness: "pi",
        adminSocket: msg.admin_socket,
        stateDir: msg.state_dir,
      }});
      log({{ op: "init", role: msg.role, verified, envNonceAfter: process.env.MPA_SESSION_NONCE ?? null }});
    }} else {{
      log({{ op: "init", role: msg.role }});
    }}
    emit({{ type: "response", id: msg.id, command: "init", ok: true, pid: process.pid }});
    return;
  }}
  if (cmd === "start_session") {{
    const extId = `/tmp/fake-${{msg.session_id}}.jsonl`;
    sessions.set(msg.session_id, {{ extId, model: msg.model, subRole: msg.subagent_role }});
    log({{ op: "start_session", role: initRole, session_id: msg.session_id, model: msg.model, prompt: msg.initial_prompt }});
    const mismatch = msg.session_id === "mismatch" ? {{ model: "glm-5.3", provider: "foreign" }} : {{}};
    emit({{ type: "response", id: msg.id, command: "start_session", ok: true, session_id: msg.session_id, external_session_id: extId, ...mismatch }});
    return;
  }}
  if (cmd === "send_prompt") {{
    log({{ op: "send_prompt", session_id: msg.session_id, prompt: msg.prompt }});
    emit({{ type: "response", id: msg.id, command: "send_prompt", ok: true, session_id: msg.session_id }});
    const session = sessions.get(msg.session_id);
    if (!session.started) {{
      session.started = true;
      const extId = session.extId;
    setTimeout(() => {{
      emit({{ type: "event", event: "heartbeat", session_id: msg.session_id, timestamp_ms: Date.now() }});
      emit({{ type: "event", event: "tool_call", session_id: msg.session_id, tool_name: "mcp__agent_channel__project_info" }});
      emit({{ type: "event", event: "delta", session_id: msg.session_id, text: "hello-" }});
      emit({{ type: "event", event: "completed", session_id: msg.session_id, output: "hello-world", external_session_id: extId }});
    }}, 40);
      return;
    }}
    setTimeout(() => {{
      emit({{ type: "event", event: "tool_call", session_id: msg.session_id, toolCallId:"p1", tool_name:"inspect" }});
      emit({{ type: "event", event: "tool_result", session_id: msg.session_id, toolCallId:"p1", tool_name:"inspect", isError:false, result:"visible result" }});
      emit({{ type: "event", event: "delta", session_id: msg.session_id, text: "wakeup-ack" }});
      emit({{ type: "event", event: "completed", session_id: msg.session_id, output: "wakeup-ack", external_session_id: sessions.get(msg.session_id)?.extId ?? null }});
    }}, 30);
    return;
  }}
  if (cmd === "resume_session") {{
    log({{ op: "resume_session", session_id: msg.session_id, external_id: msg.external_id, prompt: msg.prompt }});
    const extId = msg.external_id || `/tmp/fake-${{msg.session_id}}.jsonl`;
    emit({{ type: "response", id: msg.id, command: "resume_session", ok: true, session_id: msg.session_id, external_session_id: extId }});
    return;
  }}
  if (cmd === "cancel_session") {{
    log({{ op: "cancel_session", session_id: msg.session_id }});
    emit({{ type: "response", id: msg.id, command: "cancel_session", ok: true, session_id: msg.session_id }});
    return;
  }}
  if (cmd === "shutdown") {{
    log({{ op: "shutdown", role: initRole }});
    emit({{ type: "response", id: msg.id, command: "shutdown", ok: true }});
    process.exit(0);
  }}
}});

emit({{ type: "ready", pid: process.pid }});
"#,
    );
    fs::write(&mock_host, mock_host_code).unwrap();

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.remove("MPA_HOST_MODE");
    env_guard.set("MPA_PI_HOST_SCRIPT", mock_host.to_str().unwrap());

    h.cp.create_project("proj-mx", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "PiLeader").await.unwrap();

    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-mx".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: Some("zai-coding-cn/glm-5.3".into()),
            sub_model: Some("zai-coding-cn/glm-5.3-flash".into()),
        })
        .await
        .unwrap();

    let cap_pid = hired.agent.pid.expect("captain pid");
    let sub_pid = hired.agent.subagent_pid.expect("subagent pid");
    assert_ne!(cap_pid, sub_pid);

    // Nonce must already be consumed by mock host.mjs init! Replay MUST fail.
    let replay_err =
        h.cp.verify_and_consume_nonce(&hired.session_nonce, "1", Some("proj-mx"), Some("captain"))
            .await
            .unwrap_err();
    assert_eq!(replay_err.code(), "invalid_session_nonce");

    // Wait for initial Captain turn to complete (status -> idle)
    let cap_handle = h.hooks.registry().captain_host("1").unwrap();
    let mut cap_rx = cap_handle.host.subscribe_events();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "idle" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "captain never became idle"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Deliver a human message -> CaptainWakeupDispatcher sends prompt to running PiHost
    h.cp.send_human_message("proj-mx", "req-wake-1", json!({"text": "Check status"}))
        .await
        .unwrap();

    let mut saw_wakeup_completed = false;
    let wake_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < wake_deadline {
        if let Ok(Ok(HostEvent::Completed { output, .. })) =
            tokio::time::timeout(Duration::from_millis(200), cap_rx.recv()).await
        {
            if output == "wakeup-ack" {
                saw_wakeup_completed = true;
                break;
            }
        }
    }
    assert!(saw_wakeup_completed, "expected wakeup-ack Completed event");

    tokio::time::timeout(Duration::from_secs(3), async {
        while h.hooks.captain_turn_active("1") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mem = h.cp.memory();
    mem.flush_captures().await.unwrap();
    let tasks = mem.list_tasks("1".into(), 5, 0).await.unwrap().0;
    let page = mem
        .episode_page("1".into(), tasks[0].task_id.clone(), 0, 5)
        .await
        .unwrap();
    let trace = &page.traces[0].metadata["trace"];
    assert_eq!(trace["action"], "Check status");
    assert_eq!(trace["steps"][0]["call_id"], "p1");
    assert_eq!(trace["steps"][0]["observation"], "visible result");

    // Test resume_session and cancel_session directly on Captain PiHost
    let sid = hired.agent.host_session_id.clone().unwrap();
    let resumed = cap_handle
        .host
        .resume_session(&sid, None, "continue work")
        .await
        .unwrap();
    assert_eq!(resumed.session_id, sid);
    cap_handle.host.cancel_session(&sid).await.unwrap();

    // Same model ID from another provider is a mismatch. Neither handshake
    // nor send_prompt may receive the private task before approval.
    let denied = cap_handle
        .host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "mismatch".into(),
            role: HostRole::Captain,
            subagent_role: None,
            model: Some("zai-coding-cn/glm-5.3".into()),
            system_prompt: String::new(),
            initial_prompt: "private-prompt-never".into(),
            working_dir: cap_handle.config.working_dir.clone(),
            resume_from: None,
        })
        .await
        .unwrap_err();
    assert_eq!(denied.to_string(), "pi_model_mismatch");
    assert!(!fs::read_to_string(&log_file)
        .unwrap()
        .contains("private-prompt-never"));
    // Intentional stop_host MUST NOT emit HostExited
    let mut stop_rx = cap_handle.host.subscribe_events();
    cap_handle.host.stop_host().await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    while let Ok(ev) = stop_rx.try_recv() {
        assert!(
            !matches!(ev, HostEvent::HostExited { .. }),
            "intentional stop_host must not emit HostExited: {ev:?}"
        );
    }

    assert!(!has_live_pgid_member(cap_pid as i32));
    h.hooks.shutdown_runtime().await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!has_live_pgid_member(sub_pid as i32));

    let log_txt = fs::read_to_string(&log_file).unwrap();
    assert!(log_txt.contains(r#""op":"init","role":"captain""#));
    assert!(log_txt.contains(r#""envNonceAfter":null"#));
    assert!(log_txt.contains(r#""op":"send_prompt""#));
    assert!(log_txt.contains(r#""op":"resume_session""#));
    assert!(log_txt.contains(r#""op":"cancel_session""#));
    assert!(log_txt.contains(r#""op":"shutdown""#));

    drop(h);
}

#[tokio::test]
async fn pi_host_subagent_os_credential_strip_and_exec_mcp_env() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("sub-strip");
    init_git_repo(&ws.repo_dir());

    // Poison parent env with every forbidden credential variable
    for var in SUBAGENT_STRIPPED_ENV_VARS {
        env_guard.set(var, &format!("poison-{var}"));
    }

    let env_dump = ws.root.join("subagent_env_dump.json");
    let mock_sub_host = ws.root.join("mock_sub_host.mjs");
    let ext_url = format!(
        "file://{}",
        manifest_dir()
            .join("plugins/pi/extensions/agent-channel.js")
            .display()
    );
    let mock_code = format!(
        r#"import {{ writeFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";
import {{ buildExecServerConfig, evaluatePiToolPolicy }} from {ext_url:?};

const dumpFile = {env_dump:?};
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === "init") {{
    const execCfg = buildExecServerConfig(process.env, {{
      command: msg.mcp_bin,
      stateDir: msg.state_dir,
      execSocket: msg.exec_socket,
      ownerAgentId: msg.agent_id,
      projectName: msg.project,
      subagentId: "sub-test-1",
    }});
    writeFileSync(dumpFile, JSON.stringify({{
      processEnv: process.env,
      execCfg,
      readerWrite: evaluatePiToolPolicy("subagent", "reader", "write"),
      workerWrite: evaluatePiToolPolicy("subagent", "worker", "write"),
      workerBash: evaluatePiToolPolicy("subagent", "worker", "bash"),
      workerExec: evaluatePiToolPolicy("subagent", "worker", "mcp__agent_channel_exec__bash_start"),
    }}, null, 2));
    process.stdout.write(JSON.stringify({{ type: "response", id: msg.id, command: "init", ok: true, pid: process.pid }}) + "\n");
    return;
  }}
  if (msg.type === "shutdown") {{
    process.stdout.write(JSON.stringify({{ type: "response", id: msg.id, command: "shutdown", ok: true }}) + "\n");
    process.exit(0);
  }}
  process.stdout.write(JSON.stringify({{ type: "response", id: msg.id, command: msg.type, ok: true }}) + "\n");
}});
process.stdout.write(JSON.stringify({{ type: "ready", pid: process.pid }}) + "\n");
"#
    );
    fs::write(&mock_sub_host, mock_code).unwrap();

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.set("MPA_PI_HOST_SCRIPT", mock_sub_host.to_str().unwrap());

    let host = PiHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Pi,
        role: HostRole::Subagent,
        agent_id: "7".into(),
        project: "proj-strip".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("zai-coding-cn/glm-5.3-flash".into()),
        source_ref: None,
        sub_model: Some("zai-coding-cn/glm-5.3-flash".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from("/usr/local/bin/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::Multiplexed);
    host.stop_host().await.unwrap();

    let dumped: Value = serde_json::from_str(&fs::read_to_string(&env_dump).unwrap()).unwrap();
    for var in SUBAGENT_STRIPPED_ENV_VARS {
        assert!(
            dumped["processEnv"].get(var).is_none(),
            "forbidden env var {var} leaked into subagent host process!"
        );
        assert!(
            dumped["execCfg"]["env"].get(var).is_none(),
            "forbidden env var {var} leaked into exec-mcp config env!"
        );
    }
    assert_eq!(
        dumped["processEnv"]["MPA_EXEC_SOCKET"],
        ws.state_dir().join("exec.sock").to_str().unwrap()
    );
    assert_eq!(dumped["processEnv"]["MPA_EXEC_OWNER_AGENT_ID"], "7");
    assert_eq!(dumped["processEnv"]["MPA_EXEC_PROJECT_NAME"], "proj-strip");
    assert_eq!(
        dumped["execCfg"]["args"],
        json!(["--state-dir", ws.state_dir().to_str().unwrap(), "exec-mcp"])
    );
    assert_eq!(dumped["readerWrite"]["allow"], false);
    assert_eq!(dumped["workerWrite"]["allow"], true);
    assert_eq!(dumped["workerBash"]["allow"], false);
    assert_eq!(dumped["workerExec"]["allow"], true);
}

#[tokio::test]
async fn pi_host_headless_fallback_rpc_and_json_modes() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("headless-modes");
    init_git_repo(&ws.repo_dir());

    let log_file = ws.root.join("headless_calls.log");
    let mock_pi = ws.root.join("bin/pi");
    // Mock pi handles both --mode rpc (unless MPA_TEST_FAIL_RPC=1) and --mode json
    let mock_pi_script = format!(
        r#"#!/usr/bin/env node
import {{ appendFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const args = process.argv.slice(2);
appendFileSync({log_file:?}, JSON.stringify({{
  args,
  role: process.env.MPA_ROLE ?? null,
  subRole: process.env.MPA_SUBAGENT_ROLE ?? null,
  nonce: process.env.MPA_SESSION_NONCE ?? null,
  adminSocket: process.env.MPA_ADMIN_SOCKET ?? null,
  adminToken: process.env.MPA_ADMIN_TOKEN ?? null,
  agentDir: process.env.PI_CODING_AGENT_DIR ?? null,
  channelId: process.env.AGENT_CHANNEL_ID ?? null,
}}) + "\n");

if (args.includes("rpc")) {{
  if (process.env.MPA_TEST_FAIL_RPC === "1") {{
    process.stderr.write("rpc disabled\n");
    process.exit(1);
  }}
  const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
  rl.on("line", (line) => {{
    if (!line.trim()) return;
    const req = JSON.parse(line);
    if (req.type === "get_state") {{
      process.stdout.write(JSON.stringify({{
        id: req.id,
        type: "response",
        command: "get_state",
        success: true,
        data: {{ sessionFile: "/tmp/rpc-session-1.jsonl", sessionId: "rpc-1" }}
      }}) + "\n");
      return;
    }}
    if (req.type === "prompt") {{
      process.stdout.write(JSON.stringify({{ id: req.id, type: "response", command: "prompt", success: true, data: {{ disposition: "immediate" }} }}) + "\n");
      setTimeout(() => {{
        process.stdout.write(JSON.stringify({{ type: "message_update", assistantMessageEvent: {{ type: "text_delta", delta: "rpc:" + req.message }} }}) + "\n");
        process.stdout.write(JSON.stringify({{ type: "message_end", message: {{ role: "assistant", stopReason: "stop", content: [{{ type: "text", text: "rpc:" + req.message }}] }} }}) + "\n");
        process.stdout.write(JSON.stringify({{ type: "agent_settled", aborted: false }}) + "\n");
      }}, 15);
      return;
    }}
    if (req.type === "abort") {{
      process.exit(0);
    }}
  }});
}} else if (args.includes("json")) {{
  process.stdout.write("json-fallback-ok\n");
  process.exit(0);
}} else {{
  process.exit(0);
}}
"#
    );
    write_executable(&mock_pi, &mock_pi_script);

    env_guard.set("MPA_FORCE_HEADLESS", "1");
    env_guard.set("MPA_PI_BIN", mock_pi.to_str().unwrap());
    env_guard.remove("MPA_TEST_FAIL_RPC");

    // 1. Primary HeadlessFallback: --mode rpc for Captain
    let cap_host = PiHost::new(HostRole::Captain);
    let mut cap_ev = cap_host.subscribe_events();
    let mut ch_env = BTreeMap::new();
    ch_env.insert("AGENT_CHANNEL_ID".into(), "1".into());
    ch_env.insert("MPA_VERIFICATION_RUN".into(), "1".into());
    ch_env.insert("MPA_SNAPSHOT_RUN".into(), "0".into());
    let cap_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Pi,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-fb".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("zai-coding-cn/glm-5.3".into()),
        source_ref: None,
        sub_model: None,
        session_nonce: Some("fb-nonce-1".into()),
        daemon_api_base: None,
        admin_socket: Some(ws.state_dir().join("admin.sock")),
        admin_token: Some("tok-admin-1".into()),
        mcp_bin: PathBuf::from("agent-channel"),
        exec_socket: None,
        excerpt_only: false,
        channel_env: ch_env,
    };

    let info = cap_host.start_host(&cap_cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);

    let sinfo = cap_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "cap-fb-1".into(),
            role: HostRole::Captain,
            subagent_role: None,
            model: None,
            system_prompt: "Captain system".into(),
            initial_prompt: "ping1".into(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert_eq!(
        sinfo.external_session_id.as_deref(),
        Some("/tmp/rpc-session-1.jsonl")
    );

    let mut rpc_outputs = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(HostEvent::Completed { output, .. })) =
            tokio::time::timeout(Duration::from_millis(100), cap_ev.recv()).await
        {
            rpc_outputs.push(output);
            break;
        }
    }
    assert_eq!(rpc_outputs, vec!["rpc:ping1"]);
    assert!(
        cap_host.pid().is_some_and(|pid| pid > 1),
        "verification needs the RPC process group"
    );

    // Second turn via send_prompt
    cap_host.send_prompt("cap-fb-1", "ping2").await.unwrap();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline2 {
        if let Ok(Ok(HostEvent::Completed { output, .. })) =
            tokio::time::timeout(Duration::from_millis(100), cap_ev.recv()).await
        {
            rpc_outputs.push(output);
            break;
        }
    }
    assert_eq!(rpc_outputs, vec!["rpc:ping1", "rpc:ping2"]);
    cap_host.stop_host().await.unwrap();
    assert_eq!(cap_host.pid(), None);

    // 2. Secondary HeadlessFallback: --mode json -p when --mode rpc exits 1
    env_guard.set("MPA_TEST_FAIL_RPC", "1");
    let sub_host = PiHost::new(HostRole::Subagent);
    let mut sub_ev = sub_host.subscribe_events();
    let sub_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Pi,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-fb".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("zai-coding-cn/glm-5.3-flash".into()),
        source_ref: None,
        sub_model: Some("zai-coding-cn/glm-5.3-flash".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from("agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    sub_host.start_host(&sub_cfg).await.unwrap();
    let sub_info = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "sub-fb-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "Reader".into(),
            initial_prompt: "inspect".into(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert!(sub_info
        .external_session_id
        .as_deref()
        .unwrap()
        .ends_with("sub-fb-1.jsonl"));

    let mut json_completed = false;
    let deadline3 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline3 {
        if let Ok(Ok(HostEvent::Completed { output, .. })) =
            tokio::time::timeout(Duration::from_millis(100), sub_ev.recv()).await
        {
            assert!(output.contains("json-fallback-ok"));
            json_completed = true;
            break;
        }
    }
    assert!(json_completed, "expected --mode json Completed event");
    sub_host.stop_host().await.unwrap();

    let calls: Vec<Value> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(calls.iter().any(|c| {
        c["role"] == "captain"
            && c["nonce"] == "fb-nonce-1"
            && c["adminToken"] == "tok-admin-1"
            && c["args"].as_array().unwrap().iter().any(|a| a == "rpc")
    }));
    assert!(calls.iter().any(|c| {
        c["role"] == "subagent"
            && c["subRole"] == "reader"
            && c["nonce"].is_null()
            && c["channelId"].is_null()
            && c["args"].as_array().unwrap().iter().any(|a| a == "json")
    }));
}

#[tokio::test]
async fn pi_host_forged_nonce_fails_closed() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let h = PiTestControlPlane::start("forged-nonce").await;
    init_git_repo(&h.ws.repo_dir());

    let mock_pi = h.ws.root.join("bin/pi");
    write_executable(&mock_pi, "#!/bin/sh\nexit 0\n");

    // Mock host.mjs that runs the real verifySessionNonce from agent-channel.js
    let mock_host = h.ws.root.join("verify_host.mjs");
    let ext_url = format!(
        "file://{}",
        manifest_dir()
            .join("plugins/pi/extensions/agent-channel.js")
            .display()
    );
    fs::write(
        &mock_host,
        format!(
            r#"import {{ createInterface }} from "node:readline";
import {{ verifySessionNonce }} from {ext_url:?};
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", async (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === "init") {{
    try {{
      await verifySessionNonce({{
        nonce: msg.session_nonce,
        agentId: msg.agent_id,
        projectName: msg.project,
        role: "captain",
        harness: "pi",
        adminSocket: msg.admin_socket,
        stateDir: msg.state_dir,
      }});
      process.stdout.write(JSON.stringify({{ type: "response", id: msg.id, command: "init", ok: true }}) + "\n");
    }} catch (err) {{
      process.stdout.write(JSON.stringify({{ type: "response", id: msg.id, command: "init", ok: false, error: err.message }}) + "\n");
      process.exit(13);
    }}
  }}
}});
process.stdout.write(JSON.stringify({{ type: "ready", pid: process.pid }}) + "\n");
"#
        ),
    )
    .unwrap();

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.set("MPA_PI_HOST_SCRIPT", mock_host.to_str().unwrap());
    env_guard.set("MPA_PI_BIN", mock_pi.to_str().unwrap());

    let host = PiHost::new(HostRole::Captain);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Pi,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-forged".into(),
        working_dir: h.ws.repo_dir(),
        state_dir: h.ws.state_dir(),
        data_dir: h.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: Some("forged-bad-nonce-999".into()),
        daemon_api_base: None,
        admin_socket: Some(h.ws.state_dir().join("admin.sock")),
        admin_token: None,
        mcp_bin: PathBuf::from("agent-channel"),
        exec_socket: None,
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    // Must fail closed (SpawnFailed) and NEVER fall back to HeadlessFallback
    let err = host.start_host(&cfg).await.unwrap_err();
    assert!(
        matches!(err, HostError::SpawnFailed(_)),
        "expected SpawnFailed for forged nonce, got: {err:?}"
    );
    assert!(!host.is_alive());
}

#[tokio::test]
async fn pi_plugin_three_state_and_single_verify_node_tests() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    env_guard.set("MPA_HOST_MODE", "off");
    let h = PiTestControlPlane::start("three-state").await;
    init_git_repo(&h.ws.repo_dir());

    h.cp.create_project("proj-3s", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "Cap3S").await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-3s".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "leader".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();

    let ext_path = manifest_dir().join("plugins/pi/extensions/agent-channel.js");
    let script_path = h.ws.root.join("verify_3state.mjs");
    fs::write(
        &script_path,
        format!(
            r#"import assert from "node:assert/strict";
import {{ pathToFileURL }} from "node:url";

const mod = await import(pathToFileURL({ext_path:?}).href);
const ext = mod.default;

function makeMockPi() {{
  const mcp = [];
  const excluded = new Set();
  const handlers = new Map();
  let active = ["read", "write", "edit", "bash", "mcp__agent_channel__whoami"];
  return {{
    mcp, excluded, handlers,
    getActive() {{ return active; }},
    api: {{
      registerMcpServer(name, cfg) {{ mcp.push({{ name, cfg }}); }},
      excludeTools(list) {{ for (const t of list) excluded.add(t); }},
      getActiveTools() {{ return active; }},
      setActiveTools(list) {{ active = list; }},
      on(ev, fn) {{
        if (!handlers.has(ev)) handlers.set(ev, []);
        handlers.get(ev).push(fn);
      }},
    }},
    async emit(ev, payload) {{
      let out;
      for (const fn of handlers.get(ev) ?? []) {{
        const r = await fn(payload, {{}});
        if (r !== undefined) out = r;
      }}
      return out;
    }},
  }};
}}

async function withEnv(overrides, fn) {{
  const saved = {{ ...process.env }};
  try {{
    for (const [k, v] of Object.entries(overrides)) {{
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }}
    return await fn();
  }} finally {{
    for (const k of Object.keys(process.env)) {{
      if (!(k in saved)) delete process.env[k];
    }}
    Object.assign(process.env, saved);
  }}
}}

// 1. Daily mode: untouched
await withEnv({{
  MPA_ROLE: undefined,
  MPA_SESSION_NONCE: undefined,
  AGENT_CHANNEL_STATE_DIR: {state_dir:?},
}}, async () => {{
  const m = makeMockPi();
  await ext(m.api);
  assert.equal(m.mcp.length, 1);
  assert.equal(m.mcp[0].name, "agent_channel");
  assert.equal(m.excluded.size, 0);
  assert.equal(m.handlers.has("tool_call"), false);
}});

const member = makeMockPi();
await mod.createMpaExtensionFactory({{
  mode: "captain", preverifiedCaptain:true,
  channelEnv: {{MPA_PROJECT_ROLE:"member",MPA_MANAGED_SUBAGENTS:"0"}}
}})(member.api);
assert.equal(member.mcp[0].cfg.env.MPA_PROJECT_ROLE, "member");
assert.equal(member.excluded.size,0);
assert.equal(member.handlers.has("tool_call"),false);

// The SDK receives channelEnv directly. The headless CLI reads it from env.
for (const source of ["channelEnv", "env"]) {{
  const ro = makeMockPi();
  await mod.createMpaExtensionFactory({{
    mode: "captain", preverifiedCaptain: true,
    [source]: {{MPA_PROJECT_ROLE: "member", MPA_SOURCE_READ_ONLY: "1"}},
  }})(ro.api);
  assert.equal(ro.mcp.length, 1);
  for (const name of ["write", "edit", "bash", "powershell", "codemode",
                      "mcp__agent_channel_exec__*", "mcp__agent-channel-exec__*"]) {{
    assert.ok(ro.excluded.has(name), name);
  }}
  await ro.emit("before_agent_start", {{}});
  assert.deepEqual(ro.getActive(), ["read", "mcp__agent_channel__whoami"]);
  for (const toolName of ["write", "edit", "apply_patch", "bash", "powershell", "codemode",
                          "mcp__agent_channel_exec__bash_start", "mcp__agent-channel-exec__bash_start"]) {{
    assert.equal((await ro.emit("tool_call", {{toolName}}))?.block, true, toolName);
  }}
  for (const toolName of ["read", "grep", "find", "ls", "mcp__agent_channel__whoami",
                          "mcp__agent_channel__project_info", "mcp__agent_channel__project_work"]) {{
    assert.notEqual((await ro.emit("tool_call", {{toolName}}))?.block, true, toolName);
  }}
}}

// 2. Captain mode: valid nonce verifies ONCE, blocks native tools, allows agent_channel & mpa_subagent
await withEnv({{
  MPA_ROLE: "captain",
  MPA_SESSION_NONCE: {valid_nonce:?},
  MPA_ADMIN_SOCKET: {admin_sock:?},
  MPA_PROJECT_NAME: "proj-3s",
  AGENT_CHANNEL_ID: "1",
  AGENT_CHANNEL_STATE_DIR: {state_dir:?},
  AGENT_CHANNEL_CREDENTIALS_FILE: {cred_path:?},
}}, async () => {{
  const m = makeMockPi();
  await ext(m.api);
  assert.equal(m.mcp.length, 1);
  assert.equal(m.mcp[0].name, "agent_channel");
  assert.equal(m.mcp[0].cfg.exposure, "direct");
  for (const blocked of ["read", "write", "edit", "bash", "powershell", "mcp__agent_channel_exec__bash_start"]) {{
    const res = await m.emit("tool_call", {{ toolName: blocked }});
    assert.equal(res?.block, true, `captain must block ${{blocked}}`);
  }}
  for (const allowed of ["mcp__agent_channel__whoami", "mcp__mpa_subagent__subagent_spawn", "mcp__agent_channel__repo_tree"]) {{
    const res = await m.emit("tool_call", {{ toolName: allowed }});
    assert.notEqual(res?.block, true, `captain must allow ${{allowed}}`);
  }}
  await m.emit("before_agent_start", {{}});
  assert.deepEqual(m.getActive(), ["mcp__agent_channel__whoami"]);
}});

// 3a. Forged nonce MUST fail closed and register NO mcp or guards
await withEnv({{
  MPA_ROLE: "captain",
  MPA_SESSION_NONCE: "forged-nonce-000",
  MPA_ADMIN_SOCKET: {admin_sock:?},
  MPA_PROJECT_NAME: "proj-3s",
  AGENT_CHANNEL_ID: "1",
  AGENT_CHANNEL_STATE_DIR: {state_dir:?},
}}, async () => {{
  const m = makeMockPi();
  await assert.rejects(() => ext(m.api), /invalid_session_nonce/);
  assert.equal(m.mcp.length, 0);
  assert.equal(m.excluded.size, 0);
  assert.equal(m.handlers.size, 0);
}});

// 3b. Replaying the already-consumed nonce directly against daemon MUST fail closed
await assert.rejects(
  () => mod.verifySessionNonce({{
    nonce: {valid_nonce:?},
    agentId: "1",
    projectName: "proj-3s",
    role: "captain",
    harness: "pi",
    adminSocket: {admin_sock:?},
    stateDir: {state_dir:?},
  }}),
  /invalid_session_nonce/,
);

// 4. Subagent reader (and unset role fail-closed default): only exec-mcp, strips creds, blocks write/edit/bash/bash_start
for (const subRole of ["reader", "reviewer", undefined]) {{
  await withEnv({{
    MPA_ROLE: "subagent",
    MPA_SUBAGENT_ROLE: subRole,
    MPA_STATE_DIR: {state_dir:?},
    MPA_EXEC_SOCKET: {exec_sock:?},
    AGENT_CHANNEL_ID: "1",
    AGENT_CHANNEL_TOKEN: "secret",
    AGENT_CHANNEL_STATE_DIR: {state_dir:?},
  }}, async () => {{
    const m = makeMockPi();
    await ext(m.api);
    assert.equal(m.mcp.length, 1);
    assert.equal(m.mcp[0].name, "agent_channel_exec");
    assert.equal(m.mcp[0].cfg.env.AGENT_CHANNEL_ID, undefined);
    assert.equal(m.mcp[0].cfg.env.AGENT_CHANNEL_TOKEN, undefined);
    assert.equal(m.mcp[0].cfg.env.AGENT_CHANNEL_STATE_DIR, undefined);
    assert.equal((await m.emit("tool_call", {{ toolName: "read" }}))?.block, undefined);
    assert.equal((await m.emit("tool_call", {{ toolName: "mcp__agent_channel_exec__bash_status" }}))?.block, undefined);
    assert.equal((await m.emit("tool_call", {{ toolName: "write" }}))?.block, true);
    assert.equal((await m.emit("tool_call", {{ toolName: "edit" }}))?.block, true);
    assert.equal((await m.emit("tool_call", {{ toolName: "bash" }}))?.block, true);
    assert.equal((await m.emit("tool_call", {{ toolName: "mcp__agent_channel_exec__bash_start" }}))?.block, true);
    assert.equal((await m.emit("tool_call", {{ toolName: "mcp__agent_channel__send" }}))?.block, true);
  }});
}}

// 5. Subagent worker: allows write/edit/exec-mcp, blocks native bash & agent_channel
await withEnv({{
  MPA_ROLE: "subagent",
  MPA_SUBAGENT_ROLE: "worker",
  MPA_STATE_DIR: {state_dir:?},
  MPA_EXEC_SOCKET: {exec_sock:?},
}}, async () => {{
  const m = makeMockPi();
  await ext(m.api);
  assert.equal(m.mcp[0].name, "agent_channel_exec");
  assert.equal((await m.emit("tool_call", {{ toolName: "write" }}))?.block, undefined);
  assert.equal((await m.emit("tool_call", {{ toolName: "edit" }}))?.block, undefined);
  assert.equal((await m.emit("tool_call", {{ toolName: "mcp__agent_channel_exec__bash_start" }}))?.block, undefined);
  assert.equal((await m.emit("tool_call", {{ toolName: "bash" }}))?.block, true);
  assert.equal((await m.emit("tool_call", {{ toolName: "mcp__agent_channel__send" }}))?.block, true);
}});
"#,
            ext_path = ext_path.to_str().unwrap(),
            state_dir = h.ws.state_dir().to_str().unwrap(),
            valid_nonce = hired.session_nonce,
            admin_sock = h.ws.state_dir().join("admin.sock").to_str().unwrap(),
            cred_path = hired.agent.credentials_path.as_str(),
            exec_sock = h.ws.state_dir().join("exec.sock").to_str().unwrap(),
        ),
    )
    .unwrap();

    let out = tokio::process::Command::new("node")
        .arg(&script_path)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "3-state node verification failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn pi_host_unexpected_exit_emits_host_exited() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("crash-exit");
    init_git_repo(&ws.repo_dir());

    let mock_host = ws.root.join("crash_host.mjs");
    fs::write(
        &mock_host,
        r#"import { createInterface } from "node:readline";
const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === "init") {
    process.stdout.write(JSON.stringify({ type: "response", id: msg.id, command: "init", ok: true, pid: process.pid }) + "\n");
    setTimeout(() => {
      process.stderr.write("simulated crash\n");
      process.exit(42);
    }, 30);
  }
});
process.stdout.write(JSON.stringify({ type: "ready", pid: process.pid }) + "\n");
"#,
    )
    .unwrap();

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.set("MPA_PI_HOST_SCRIPT", mock_host.to_str().unwrap());

    let host = PiHost::new(HostRole::Subagent);
    let mut rx = host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Pi,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-crash".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from("agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    host.start_host(&cfg).await.unwrap();
    let mut saw_exit = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(HostEvent::HostExited { code, error })) =
            tokio::time::timeout(Duration::from_millis(100), rx.recv()).await
        {
            saw_exit = Some((code, error));
            break;
        }
    }
    let (code, error) = saw_exit.expect("expected HostEvent::HostExited on crash");
    assert_eq!(code, Some(42));
    assert!(error.unwrap_or_default().contains("simulated crash"));
    assert!(!host.is_alive());
}

#[tokio::test]
async fn pi_host_resolves_sdk_under_isolated_home_and_enforces_reviewer_and_default_cwd() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("isolated-home-sdk");
    init_git_repo(&ws.repo_dir());

    let host_script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins/pi/host.mjs");
    let ext_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins/pi/extensions/agent-channel.js");

    // 1. Verify reviewer non-retry denial message + defaultCwd -> MPA_EXEC_DEFAULT_CWD in agent-channel.js
    let js_test = ws.root.join("check_pi_ext.mjs");
    fs::write(
        &js_test,
        format!(
            r#"import assert from "node:assert/strict";
import {{ pathToFileURL }} from "node:url";
const mod = await import(pathToFileURL({ext:?}).href);
const d = mod.evaluatePiToolPolicy("subagent", "reviewer", "mcp__agent_channel_exec__bash_start");
assert.equal(d.allow, false);
assert.ok(d.reason.startsWith("subagent role 'reviewer' forbids mutating tool 'mcp__agent_channel_exec__bash_start'"));
assert.ok(d.reason.includes("do NOT retry"));
const execCfg = mod.buildExecServerConfig({{}}, {{
  command: "/bin/agent-channel",
  stateDir: "/tmp/state",
  defaultCwd: "/tmp/agent-ws",
}});
assert.equal(execCfg.env.MPA_EXEC_DEFAULT_CWD, "/tmp/agent-ws");
"#,
            ext = ext_path.to_str().unwrap()
        ),
    )
    .unwrap();
    let js_out = Command::new("node").arg(&js_test).output().unwrap();
    assert!(
        js_out.status.success(),
        "agent-channel.js check failed: {}",
        String::from_utf8_lossy(&js_out.stderr)
    );

    // 2. Build a fake Pi installation under source_home/.pi/agent/install/releases/1.7.0
    //    and symlink isolated_local_bin/pi -> source_home/.pi/agent/bin/pi.
    let isolated_home = ws.root.join("isolated-home");
    let source_agent_dir = ws.root.join("source-home/.pi/agent");
    let sdk_pkg = source_agent_dir
        .join("install/releases/1.7.0/node_modules/@earendil-works/pi-coding-agent/dist");
    let mcp_pkg =
        source_agent_dir.join("install/releases/1.7.0/node_modules/@earendil-works/pi-mcp/dist");
    fs::create_dir_all(&sdk_pkg).unwrap();
    fs::create_dir_all(&mcp_pkg).unwrap();
    fs::create_dir_all(source_agent_dir.join("bin")).unwrap();
    fs::create_dir_all(isolated_home.join(".local/bin")).unwrap();

    fs::write(source_agent_dir.join("install/current-version"), "1.7.0\n").unwrap();
    fs::write(
        sdk_pkg.join("index.js"),
        r#"export class ModelRuntime { static async create() { return {}; } }
export class DefaultResourceLoader { constructor() {} async reload() {} }
export const SettingsManager = { create() { return {}; } };
export const SessionManager = { inMemory() { return {}; } };
export function createMcpExtension() { return () => {}; }
export async function createAgentSession() { return { session: { subscribe() { return () => {}; }, bindExtensions: async () => {} } }; }
"#,
    )
    .unwrap();
    fs::write(
        mcp_pkg.join("index.js"),
        "export const version = '0.1.0';\n",
    )
    .unwrap();

    let real_pi_bin = source_agent_dir.join("bin/pi");
    fs::write(&real_pi_bin, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&real_pi_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let symlink_pi = isolated_home.join(".local/bin/pi");
    std::os::unix::fs::symlink(&real_pi_bin, &symlink_pi).unwrap();

    let node_bin = std::env::var_os("PATH")
        .and_then(|pv| {
            std::env::split_paths(&pv)
                .map(|d| d.join("node"))
                .find(|p| p.is_file())
        })
        .unwrap_or_else(|| PathBuf::from("node"));
    let node_only_path = node_bin
        .parent()
        .map(|p| format!("{}:/usr/bin:/bin", p.display()))
        .unwrap_or_else(|| "/usr/bin:/bin".to_owned());

    // Case A: Resolve via MPA_PI_SOURCE_AGENT_DIR with isolated HOME and MPA_PI_SDK_PATH unset
    let out_a = Command::new(&node_bin)
        .arg(&host_script)
        .env("HOME", &isolated_home)
        .env("MPA_PI_SOURCE_AGENT_DIR", &source_agent_dir)
        .env_remove("MPA_PI_SDK_PATH")
        .env_remove("PI_CODING_AGENT_SDK_PATH")
        .env_remove("PI_PACKAGE_DIR")
        .env_remove("MPA_PI_BIN")
        .env_remove("PI_BIN")
        .env("PATH", &node_only_path)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stdout_a = String::from_utf8_lossy(&out_a.stdout);
    assert!(
        stdout_a.contains("\"type\":\"ready\""),
        "expected host.mjs ready via MPA_PI_SOURCE_AGENT_DIR, got stdout={stdout_a} stderr={}",
        String::from_utf8_lossy(&out_a.stderr)
    );

    // Case B: Resolve via MPA_PI_BIN symlink -> ../install/current-version (MPA_PI_SOURCE_AGENT_DIR unset)
    let out_b = Command::new(&node_bin)
        .arg(&host_script)
        .env("HOME", &isolated_home)
        .env("MPA_PI_BIN", &symlink_pi)
        .env_remove("MPA_PI_SOURCE_AGENT_DIR")
        .env_remove("MPA_PI_SDK_PATH")
        .env_remove("PI_CODING_AGENT_SDK_PATH")
        .env_remove("PI_PACKAGE_DIR")
        .env_remove("PI_BIN")
        .env("PATH", &node_only_path)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stdout_b = String::from_utf8_lossy(&out_b.stdout);
    assert!(
        stdout_b.contains("\"type\":\"ready\""),
        "expected host.mjs ready via MPA_PI_BIN symlink ../install/current-version, got stdout={stdout_b} stderr={}",
        String::from_utf8_lossy(&out_b.stderr)
    );

    // Case C: End-to-end PiHost::start_host in Multiplexed mode under isolated HOME with MPA_PI_SDK_PATH unset
    env_guard.set("HOME", isolated_home.to_str().unwrap());
    env_guard.set("PATH", &node_only_path);
    env_guard.set(
        "MPA_PI_SOURCE_AGENT_DIR",
        source_agent_dir.to_str().unwrap(),
    );
    env_guard.set("MPA_PI_BIN", symlink_pi.to_str().unwrap());
    env_guard.remove("MPA_PI_SDK_PATH");
    env_guard.remove("PI_CODING_AGENT_SDK_PATH");
    env_guard.remove("PI_PACKAGE_DIR");
    env_guard.remove("MPA_PI_HOST_SCRIPT");
    env_guard.remove("MPA_FORCE_HEADLESS");

    let pi_host = PiHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Pi,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-iso-sdk".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from(env!("CARGO_BIN_EXE_agent-channel")),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    let start_info = pi_host.start_host(&cfg).await.unwrap();
    assert_eq!(start_info.mode, HostExecutionMode::Multiplexed);
    assert!(start_info.pid.is_some());
    pi_host.stop_host().await.unwrap();
}

#[test]
fn channel_role_tools_cross_host_policy() {
    let status = Command::new("node")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/role_tools.mjs"))
        .status()
        .expect("run cross-host tool policy checks");
    assert!(status.success());
}
