use agent_channel::admin::{serve_http_with_control, serve_unix_with_control};
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, HireAgentRequest, WorkerJob, WorkerOp, WorkerReply,
};
use agent_channel::memory::service::MemoryService;
use agent_channel::orchestrator::dsh::{normalize_reasoning_effort, DshHost};
use agent_channel::orchestrator::exec::{has_live_pgid_member, ControlPlaneExecHook, ExecManager};
use agent_channel::orchestrator::host::{
    DefaultHostFactory, HarnessHost, HostConfig, HostError, HostEvent, HostExecutionMode, HostRole,
    LiveOrchestratorHooks, SessionSpec, SUBAGENT_STRIPPED_ENV_VARS,
};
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
use tokio::net::{TcpListener, UnixListener};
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
            "mpa-dsh-host-{label}-{}-{nanos:x}-{seq:x}",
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
    fs::write(dir.join("README.md"), "# DSH Host Test Repo\n").unwrap();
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

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct DshTestControlPlane {
    ws: TempWorkspace,
    cp: ControlPlaneHandle,
    hooks: Arc<LiveOrchestratorHooks>,
    shutdown_tx: watch::Sender<bool>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    admin_task: Option<tokio::task::JoinHandle<()>>,
    _jobs_tx: mpsc::Sender<WorkerJob>,
}

impl DshTestControlPlane {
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

impl Drop for DshTestControlPlane {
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

#[tokio::test]
async fn dsh_host_capabilities_and_isolated_dsh_home() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("iso-home");
    init_git_repo(&ws.repo_dir());

    let src_dsh = ws.root.join("src-dsh-home");
    fs::create_dir_all(&src_dsh).unwrap();
    let orig_creds = "provider: deepseek\ntoken: secret-cred-1\n";
    fs::write(src_dsh.join(".credentials.yaml"), orig_creds).unwrap();
    fs::write(src_dsh.join("cordis.patch.yml"), "- id: daily-only\n").unwrap();

    // Pre-seed a stale cordis.patch.yml in the target isolated home to verify removal
    let pre_home = ws
        .data_dir()
        .join("runtime/dsh/proj-dsh-iso/1/captain/home");
    fs::create_dir_all(&pre_home).unwrap();
    fs::write(pre_home.join("cordis.patch.yml"), "- id: stale\n").unwrap();

    let mock_dsh = ws.root.join("bin/dsh");
    write_executable(&mock_dsh, "#!/bin/sh\nexit 0\n");

    env_guard.set("MPA_DSH_SOURCE_HOME", src_dsh.to_str().unwrap());
    env_guard.set("MPA_FORCE_HEADLESS", "1");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    let host = DshHost::new(HostRole::Subagent);
    let caps = host.capabilities();
    assert!(caps.implemented);
    assert!(caps.supports_multiplexing);
    assert!(caps.supports_resume);
    assert!(caps.supports_headless_fallback);

    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-dsh-iso".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("deepseek-official/deepseek-v4-flash".into()),
        source_ref: None,
        sub_model: Some("deepseek-official/deepseek-v4-flash".into()),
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
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);
    assert!(host.is_alive());

    let iso_home = host.isolated_dsh_home().expect("isolated DSH_HOME");
    assert_eq!(
        iso_home,
        ws.data_dir()
            .join("runtime/dsh/proj-dsh-iso/1/subagent/home")
    );
    let home_mode = fs::metadata(&iso_home).unwrap().permissions().mode() & 0o777;
    assert_eq!(home_mode, 0o700);

    let copied_creds = iso_home.join(".credentials.yaml");
    assert!(copied_creds.is_file());
    assert_eq!(fs::read_to_string(&copied_creds).unwrap(), orig_creds);
    let cred_mode = fs::metadata(&copied_creds).unwrap().permissions().mode() & 0o777;
    assert_eq!(cred_mode, 0o600);

    // Must never mutate source home or leave cordis.patch.yml in isolated home
    assert_eq!(
        fs::read_to_string(src_dsh.join(".credentials.yaml")).unwrap(),
        orig_creds
    );
    assert!(src_dsh.join("cordis.patch.yml").exists());
    assert!(!iso_home.join("cordis.patch.yml").exists());

    let role_map = host.role_map_path().expect("role map path");
    assert!(role_map.is_file());
    let map_mode = fs::metadata(&role_map).unwrap().permissions().mode() & 0o777;
    assert_eq!(map_mode, 0o600);

    host.stop_host().await.unwrap();
    assert!(!host.is_alive());

    // Removing .credentials.yaml from source home must clean up stale isolated .credentials.yaml and headless-auth.patch.yml
    fs::remove_file(src_dsh.join(".credentials.yaml")).unwrap();
    host.start_host(&cfg).await.unwrap();
    assert!(!copied_creds.exists());
    assert!(!iso_home
        .parent()
        .unwrap()
        .join("headless-auth.patch.yml")
        .exists());
    host.stop_host().await.unwrap();
    assert!(!host.is_alive());
}

#[tokio::test]
async fn dsh_host_acp_multiplexed_concurrent_sessions_resume_cancel_and_clean_stop() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let h = DshTestControlPlane::start("acp-mx").await;
    init_git_repo(&h.ws.repo_dir());

    let mock_mcp_bin = h.ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp_bin, "#!/bin/sh\nexit 0\n");

    let log_file = h.ws.root.join("mock_acp_events.jsonl");
    let mock_dsh = h.ws.root.join("bin/dsh");
    let mock_dsh_code = format!(
        r#"#!/usr/bin/env node
import {{ appendFileSync, readFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const logFile = {log_file:?};
const argv = process.argv.slice(2);
const role = process.env.MPA_ROLE || "unknown";
const roleMapPath = process.env.MPA_DSH_ROLE_MAP_FILE || "";
let seq = 0;
const sessions = new Map();
const pendingPerms = new Map();

function log(obj) {{
  appendFileSync(logFile, JSON.stringify({{ role, ...obj }}) + "\n");
}}

function send(obj) {{
  process.stdout.write(JSON.stringify(obj) + "\n");
}}

log({{
  op: "spawn",
  argv,
  dshHome: process.env.DSH_HOME || null,
  permMode: process.env.DSH_PERMISSION_MODE || null,
  telemetry: process.env.DSH_TELEMETRY_DISABLED || null,
  hostMode: process.env.MPA_DSH_HOST_MODE || null,
  nonceInEnv: process.env.MPA_SESSION_NONCE ?? null,
}});

const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);

  // Reply to server-initiated request (session/request_permission)
  if (msg.id !== undefined && msg.method === undefined) {{
    const cb = pendingPerms.get(String(msg.id));
    if (cb) {{
      pendingPerms.delete(String(msg.id));
      cb(msg.result);
    }}
    return;
  }}

  if (msg.method === "initialize") {{
    log({{ op: "initialize", protocolVersion: msg.params?.protocolVersion }});
    send({{
      jsonrpc: "2.0",
      id: msg.id,
      result: {{
        protocolVersion: 1,
        agentInfo: {{ name: "mock-dsh-acp", version: "0.2.2-rc.5" }},
        agentCapabilities: {{
          sessionCapabilities: {{ close: {{}}, list: {{}}, resume: {{}} }}
        }},
      }},
    }});
    return;
  }}

  if (msg.method === "session/new") {{
    seq += 1;
    const sessionId = `dsh-ext-${{role}}-${{seq}}`;
    sessions.set(sessionId, {{
      cwd: msg.params?.cwd,
      mcpServers: msg.params?.mcpServers,
      open: true,
      cancelled: false,
      model: '["deepseek-official","deepseek-chat"]',
      effort: "low",
    }});
    log({{
      op: "session/new",
      sessionId,
      cwd: msg.params?.cwd,
      mcpServers: msg.params?.mcpServers,
    }});
    send({{
      jsonrpc: "2.0",
      id: msg.id,
      result: {{
        sessionId,
        configOptions: [
          {{
            id: "model",
            category: "model",
            type: "select",
            currentValue: '["deepseek-official","deepseek-chat"]',
            options: [
              {{
                group: "deepseek-official",
                name: "DeepSeek",
                options: [
                  {{ value: '["deepseek-official","deepseek-chat"]', name: "deepseek-chat" }},
                  {{ value: '["deepseek-official","deepseek-v4-flash"]', name: "deepseek-v4-flash" }},
                ],
              }},
            ],
          }},
          {{
            id: "reasoning_effort",
            category: "thought_level",
            type: "select",
            currentValue: "low",
            options: [
              {{ value: "off", name: "Off" }},
              {{ value: "low", name: "Low" }},
              {{ value: "high", name: "High" }},
              {{ value: "max", name: "Max" }},
            ],
          }},
        ],
      }},
    }});
    return;
  }}

  if (msg.method === "session/set_config_option") {{
    const {{ sessionId, configId, value }} = msg.params || {{}};
    if (configId === "reasoning_effort" && !["off", "low", "high", "max"].includes(value)) {{
      send({{ jsonrpc: "2.0", id: msg.id, error: {{ code: -32602, message: `unknown reasoning effort ${{value}}` }} }});
      return;
    }}
    log({{ op: "session/set_config_option", sessionId, configId, value }});
    const st = sessions.get(sessionId);
    if (st) {{
      if (configId === "model") st.model = value;
      if (configId === "reasoning_effort") st.effort = value;
    }}
    send({{ jsonrpc: "2.0", id: msg.id, result: {{ configOptions: [] }} }});
    return;
  }}

  if (msg.method === "session/close") {{
    const {{ sessionId }} = msg.params || {{}};
    const st = sessions.get(sessionId);
    if (st) st.open = false;
    log({{ op: "session/close", sessionId }});
    send({{ jsonrpc: "2.0", id: msg.id, result: {{}} }});
    return;
  }}

  if (msg.method === "session/resume") {{
    const {{ sessionId, cwd, mcpServers }} = msg.params || {{}};
    const st = sessions.get(sessionId);
    if (st && st.open) {{
      send({{ jsonrpc: "2.0", id: msg.id, error: {{ code: -32602, message: "session is already active" }} }});
      return;
    }}
    if (st) st.open = true;
    log({{ op: "session/resume", sessionId, cwd, mcpServers }});
    send({{ jsonrpc: "2.0", id: msg.id, result: {{ configOptions: [] }} }});
    return;
  }}

  if (msg.method === "session/cancel") {{
    const {{ sessionId }} = msg.params || {{}};
    const st = sessions.get(sessionId);
    if (st) st.cancelled = true;
    log({{ op: "session/cancel", sessionId }});
    return;
  }}

  if (msg.method === "session/prompt") {{
    const {{ sessionId, prompt }} = msg.params || {{}};
    const text = prompt?.[0]?.text || "";
    const st = sessions.get(sessionId);
    if (st) st.cancelled = false;
    let mappedRole = null;
    if (roleMapPath) {{
      try {{
        const map = JSON.parse(readFileSync(roleMapPath, "utf8"));
        mappedRole = map[sessionId] ?? null;
      }} catch {{}}
    }}
    log({{ op: "session/prompt", sessionId, text, mappedRole }});

    if (text.includes("HOLD_FOR_CANCEL")) {{
      const timer = setInterval(() => {{
        if (st?.cancelled) {{
          clearInterval(timer);
          send({{ jsonrpc: "2.0", id: msg.id, result: {{ stopReason: "cancelled" }} }});
        }}
      }}, 15);
      return;
    }}

    // DSH 0.2.2-rc.5 supplies the title on tool_call and only an ID on
    // request_permission. Concurrent sessions can reuse the same toolCallId.
    const options = [
      {{ kind: "allow_always", optionId: "never" }},
      {{ kind: "allow_once", optionId: "yes" }},
      {{ kind: "reject_once", optionId: "no" }},
    ];
    function probe(test, toolCall, sid = sessionId, choices = options) {{
      const id = `probe-${{msg.id}}-${{test}}`;
      pendingPerms.set(id, (result) => log({{ op: "probe", test, mappedRole, result }}));
      send({{ jsonrpc: "2.0", id, method: "session/request_permission",
        params: {{ sessionId: sid, toolCall, options: choices }} }});
    }}
    const call = {{ toolCallId: "shared-id" }};
    send({{ jsonrpc: "2.0", method: "session/update", params: {{ sessionId,
      update: {{ ...call, sessionUpdate: "tool_call", title: "write_file", status: "in_progress" }} }} }});
    probe("write", call);
    probe("replay", call);
    probe("unknown-session", {{ name: "project_info" }}, "unregistered");
    probe("persistent", {{ name: "project_info" }}, sessionId, [options[0]]);
    probe("read", {{ name: "read_file" }});
    const permId = `perm-${{msg.id}}`;
    pendingPerms.set(permId, (permOutcome) => {{
      log({{ op: "permission_reply", sessionId, mappedRole, permOutcome }});
      send({{
        jsonrpc: "2.0",
        method: "session/update",
        params: {{
          sessionId,
          update: {{ sessionUpdate: "agent_thought_chunk", content: {{ type: "text", text: "thinking" }} }},
        }},
      }});
      send({{
        jsonrpc: "2.0",
        method: "session/update",
        params: {{
          sessionId,
          update: {{ sessionUpdate: "tool_call", toolCallId: "tc-1", title: "mcp__agent_channel__project_info", status: "in_progress" }},
        }},
      }});
      send({{
        jsonrpc: "2.0",
        method: "session/update",
        params: {{
          sessionId,
          update: {{ sessionUpdate: "tool_call_update", toolCallId: "tc-1", status: "completed" }},
        }},
      }});
      const outText = text.includes("Check status")
        ? "wakeup-ack"
        : text.includes("continue work")
        ? "resumed-ok"
        : `dsh-ok:${{mappedRole || role}}`;
      send({{
        jsonrpc: "2.0",
        method: "session/update",
        params: {{
          sessionId,
          update: {{ sessionUpdate: "agent_message_chunk", content: {{ type: "text", text: outText }} }},
        }},
      }});
      send({{ jsonrpc: "2.0", id: msg.id, result: {{ stopReason: "end_turn" }} }});
    }});
    send({{
      jsonrpc: "2.0",
      id: permId,
      method: "session/request_permission",
      params: {{ sessionId, toolCall: {{ title: "mcp__agent_channel__project_info" }} }},
    }});
    return;
  }}
}});
"#
    );
    write_executable(&mock_dsh, &mock_dsh_code);

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.remove("MPA_HOST_MODE");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());
    env_guard.set("AGENT_CHANNEL_BIN", mock_mcp_bin.to_str().unwrap());
    env_guard.set("MPA_DSH_REASONING_EFFORT", "high");

    h.cp.create_project("proj-dsh-mx", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "DshLeader").await.unwrap();

    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-dsh-mx".into(),
            harness: HarnessKind::Dsh,
            is_leader: true,
            role: "leader".into(),
            model: Some("deepseek-official/deepseek-v4-flash".into()),
            sub_model: Some("deepseek-official/deepseek-v4-flash".into()),
        })
        .await
        .unwrap();

    let cap_pid = hired.agent.pid.expect("captain pid");
    let sub_pid = hired.agent.subagent_pid.expect("subagent pid");
    assert_ne!(cap_pid, sub_pid);

    // Nonce must already be consumed by DshHost::start_host! Replay MUST fail.
    let replay_err =
        h.cp.verify_and_consume_nonce(
            &hired.session_nonce,
            "1",
            Some("proj-dsh-mx"),
            Some("captain"),
        )
        .await
        .unwrap_err();
    assert_eq!(replay_err.code(), "invalid_session_nonce");

    // Wait for initial Captain turn to settle -> idle
    let cap_handle = h.hooks.registry().captain_host("1").unwrap();
    let mut cap_rx = cap_handle.host.subscribe_events();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if h.cp.get_agent("1").await.unwrap().lifecycle_status == "idle" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "dsh captain never became idle"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Wakeup via CaptainWakeupDispatcher
    h.cp.send_human_message(
        "proj-dsh-mx",
        "req-dsh-wake-1",
        json!({"text": "Check status"}),
    )
    .await
    .unwrap();

    let mut saw_wakeup = false;
    let wake_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < wake_deadline {
        if let Ok(Ok(HostEvent::Completed { output, .. })) =
            tokio::time::timeout(Duration::from_millis(200), cap_rx.recv()).await
        {
            if output == "wakeup-ack" {
                saw_wakeup = true;
                break;
            }
        }
    }
    assert!(saw_wakeup, "expected wakeup-ack Completed event");

    // Verify AgentLogStore captured tool_call and delta logs
    let logs = h.hooks.logs().read_tail("1", 50).unwrap();
    assert!(
        logs.iter()
            .any(|l| l.contains("wakeup-ack") || l.contains("project_info")),
        "expected AgentLogStore entries, got: {logs:?}"
    );

    // Concurrent subagent sessions (reader + worker) on single Subagent DshHost
    let sub_handle = h.hooks.registry().subagent_host("1").unwrap();
    let mut sub_rx = sub_handle.host.subscribe_events();
    let s1 = sub_handle
        .host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "sub-reader-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "Reader sys".into(),
            initial_prompt: "read task".into(),
            working_dir: h.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    let s2 = sub_handle
        .host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "sub-worker-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Worker),
            model: None,
            system_prompt: "Worker sys".into(),
            initial_prompt: "work task".into(),
            working_dir: h.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert_ne!(s1.external_session_id, s2.external_session_id);

    let mut sub_done = BTreeMap::new();
    let sub_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < sub_deadline && sub_done.len() < 2 {
        if let Ok(Ok(HostEvent::Completed {
            session_id, output, ..
        })) = tokio::time::timeout(Duration::from_millis(200), sub_rx.recv()).await
        {
            sub_done.insert(session_id, output);
        }
    }
    assert_eq!(
        sub_done.get("sub-reader-1").map(String::as_str),
        Some("dsh-ok:reader")
    );
    assert_eq!(
        sub_done.get("sub-worker-1").map(String::as_str),
        Some("dsh-ok:worker")
    );

    // Cancel session MUST send session/cancel and suppress HostEvent::Failed { recoverable: false }
    sub_handle
        .host
        .send_prompt("sub-reader-1", "HOLD_FOR_CANCEL")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    sub_handle
        .host
        .cancel_session("sub-reader-1")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    while let Ok(ev) = sub_rx.try_recv() {
        assert!(
            !matches!(
                ev,
                HostEvent::Failed {
                    recoverable: false,
                    ..
                }
            ),
            "host cancel_session must suppress Failed{{recoverable: false}}: {ev:?}"
        );
    }

    // Resume on Captain DshHost (must close active session first, then session/resume)
    let cap_sid = hired.agent.host_session_id.clone().unwrap();
    let resumed = cap_handle
        .host
        .resume_session(&cap_sid, None, "continue work")
        .await
        .unwrap();
    assert_eq!(resumed.session_id, cap_sid);
    let mut saw_resumed = false;
    let res_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < res_deadline {
        if let Ok(Ok(HostEvent::Completed { output, .. })) =
            tokio::time::timeout(Duration::from_millis(150), cap_rx.recv()).await
        {
            if output == "resumed-ok" {
                saw_resumed = true;
                break;
            }
        }
    }
    assert!(saw_resumed, "expected resumed-ok Completed event");

    // Intentional stop_host MUST suppress HostExited and reap PGID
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
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!has_live_pgid_member(sub_pid as i32));

    // Inspect mock ACP log invariants
    let events: Vec<Value> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events.iter().any(|e| {
        e["op"] == "spawn"
            && e["role"] == "captain"
            && e["permMode"] == "read-only"
            && e["telemetry"] == "1"
            && e["nonceInEnv"].is_null()
    }));
    assert!(events.iter().any(|e| {
        e["op"] == "session/new"
            && e["role"] == "captain"
            && e["mcpServers"][0]["name"] == "agent_channel"
            && e["mcpServers"][0].get("type").is_none()
            && e["mcpServers"][0]["env"]
                .as_array()
                .unwrap()
                .iter()
                .any(|kv| kv["name"] == "AGENT_CHANNEL_TOKEN")
    }));
    assert!(events.iter().any(|e| {
        e["op"] == "session/set_config_option"
            && e["configId"] == "model"
            && e["value"] == r#"["deepseek-official","deepseek-v4-flash"]"#
    }));
    assert!(events.iter().any(|e| {
        e["op"] == "session/set_config_option"
            && e["configId"] == "reasoning_effort"
            && e["value"] == "high"
    }));
    for role in ["captain", "reader", "worker"] {
        let mut seen = std::collections::BTreeSet::new();
        for e in events.iter().filter(|e| {
            e["mappedRole"]
                .as_str()
                .unwrap_or_else(|| e["role"].as_str().unwrap())
                == role
        }) {
            if e["op"] == "permission_reply" {
                let expected = if role == "captain" {
                    "allow-once"
                } else {
                    "reject-once"
                };
                assert_eq!(e["permOutcome"]["outcome"]["optionId"], expected);
                seen.insert("channel");
            }
            if e["op"] != "probe" {
                continue;
            }
            let test = e["test"].as_str().unwrap();
            let outcome = &e["result"]["outcome"];
            seen.insert(test);
            match test {
                "persistent" => assert_eq!(outcome["outcome"], "cancelled"),
                "write" if role == "worker" => assert_eq!(outcome["optionId"], "yes"),
                "read" if role != "captain" => assert_eq!(outcome["optionId"], "yes"),
                _ => assert_eq!(outcome["optionId"], "no", "{role} {test}"),
            }
        }
        assert_eq!(seen.len(), 6, "missing probes for {role}: {seen:?}");
    }
    assert!(events.iter().any(|e| e["op"] == "session/close"));
    assert!(events.iter().any(|e| e["op"] == "session/resume"));
    assert!(events.iter().any(|e| e["op"] == "session/cancel"));

    drop(h);
}

#[tokio::test]
async fn dsh_host_unexpected_exit_emits_host_exited() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("crash-exit");
    init_git_repo(&ws.repo_dir());

    let mock_mcp = ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let mock_dsh = ws.root.join("bin/dsh");
    write_executable(
        &mock_dsh,
        r#"#!/usr/bin/env node
import { createInterface } from "node:readline";
const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 1 } }) + "\n");
    setTimeout(() => {
      process.stderr.write("simulated dsh acp crash\n");
      process.exit(42);
    }, 30);
  }
});
"#,
    );

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    let host = DshHost::new(HostRole::Subagent);
    let mut rx = host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-dsh-crash".into(),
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
        mcp_bin: mock_mcp,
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
    assert!(error
        .unwrap_or_default()
        .contains("simulated dsh acp crash"));
    assert!(!host.is_alive());
}

#[tokio::test]
async fn dsh_host_subagent_os_credential_strip_and_mcp_servers_isolation() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("sub-strip");
    init_git_repo(&ws.repo_dir());

    for var in SUBAGENT_STRIPPED_ENV_VARS {
        env_guard.set(var, &format!("poison-{var}"));
    }

    let mock_mcp = ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let dump_file = ws.root.join("subagent_acp_dump.json");
    let mock_dsh = ws.root.join("bin/dsh");
    let mock_code = format!(
        r#"#!/usr/bin/env node
import {{ writeFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const dumpFile = {dump_file:?};
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {{
    process.stdout.write(JSON.stringify({{ jsonrpc: "2.0", id: msg.id, result: {{ protocolVersion: 1 }} }}) + "\n");
    return;
  }}
  if (msg.method === "session/new") {{
    writeFileSync(dumpFile, JSON.stringify({{
      processEnv: process.env,
      mcpServers: msg.params?.mcpServers,
    }}, null, 2));
    process.stdout.write(JSON.stringify({{ jsonrpc: "2.0", id: msg.id, result: {{ sessionId: "ext-sub-strip", configOptions: [] }} }}) + "\n");
    return;
  }}
  if (msg.method === "session/prompt") {{
    process.stdout.write(JSON.stringify({{ jsonrpc: "2.0", id: msg.id, result: {{ stopReason: "end_turn" }} }}) + "\n");
    return;
  }}
  if (msg.method === "session/close") {{
    process.stdout.write(JSON.stringify({{ jsonrpc: "2.0", id: msg.id, result: {{}} }}) + "\n");
  }}
}});
"#
    );
    write_executable(&mock_dsh, &mock_code);

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    let host = DshHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Subagent,
        agent_id: "7".into(),
        project: "proj-dsh-strip".into(),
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
        mcp_bin: mock_mcp.clone(),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::Multiplexed);

    host.start_session(&SessionSpec {
        effort: None,
        session_id: "sub-strip-1".into(),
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
    tokio::time::sleep(Duration::from_millis(50)).await;
    host.stop_host().await.unwrap();

    let dumped: Value = serde_json::from_str(&fs::read_to_string(&dump_file).unwrap()).unwrap();
    for var in SUBAGENT_STRIPPED_ENV_VARS {
        assert!(
            dumped["processEnv"].get(var).is_none(),
            "forbidden env var {var} leaked into subagent dsh acp process!"
        );
    }

    let servers = dumped["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["name"], "agent_channel_exec");
    assert!(servers[0].get("type").is_none());
    let cmd_str = servers[0]["command"].as_str().unwrap();
    assert!(Path::new(cmd_str).is_absolute());
    assert_eq!(
        servers[0]["args"],
        json!(["--state-dir", ws.state_dir().to_str().unwrap(), "exec-mcp"])
    );
    let env_entries = servers[0]["env"].as_array().unwrap();
    for kv in env_entries {
        let name = kv["name"].as_str().unwrap();
        assert!(
            !SUBAGENT_STRIPPED_ENV_VARS.contains(&name),
            "forbidden env var {name} leaked into mcpServers[0].env!"
        );
    }
    assert!(env_entries
        .iter()
        .any(|kv| kv["name"] == "MPA_EXEC_SUBAGENT_ID" && kv["value"] == "sub-strip-1"));
    assert!(env_entries
        .iter()
        .any(|kv| kv["name"] == "MPA_EXEC_OWNER_AGENT_ID" && kv["value"] == "7"));
    assert!(env_entries
        .iter()
        .any(|kv| kv["name"] == "MPA_EXEC_PROJECT_NAME" && kv["value"] == "proj-dsh-strip"));
}

#[tokio::test]
async fn dsh_host_forged_and_missing_nonce_fail_closed() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let h = DshTestControlPlane::start("forged-nonce").await;
    init_git_repo(&h.ws.repo_dir());

    let mock_mcp = h.ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");
    let mock_dsh = h.ws.root.join("bin/dsh");
    write_executable(&mock_dsh, "#!/bin/sh\nexit 0\n");

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    let host = DshHost::new(HostRole::Captain);
    let forged_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-forged".into(),
        working_dir: h.ws.repo_dir(),
        state_dir: h.ws.state_dir(),
        data_dir: h.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: Some("forged-dsh-nonce-999".into()),
        daemon_api_base: None,
        admin_socket: Some(h.ws.state_dir().join("admin.sock")),
        admin_token: None,
        mcp_bin: mock_mcp.clone(),
        exec_socket: None,
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    let err = host.start_host(&forged_cfg).await.unwrap_err();
    assert!(
        matches!(err, HostError::SpawnFailed(_)),
        "expected SpawnFailed for forged nonce, got: {err:?}"
    );
    assert!(!host.is_alive());

    let mut missing_cfg = forged_cfg.clone();
    missing_cfg.session_nonce = None;
    let err_missing = host.start_host(&missing_cfg).await.unwrap_err();
    assert!(
        matches!(err_missing, HostError::SpawnFailed(_)),
        "expected SpawnFailed for missing nonce, got: {err_missing:?}"
    );
    assert!(!host.is_alive());
}

#[tokio::test]
async fn dsh_host_headless_fallback_and_reasoning_effort_validation() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let h = DshTestControlPlane::start("headless-fb").await;
    init_git_repo(&h.ws.repo_dir());

    // Validate reasoning_effort helper contract strictly
    assert_eq!(normalize_reasoning_effort("").unwrap(), None);
    assert_eq!(normalize_reasoning_effort("   ").unwrap(), None);
    assert_eq!(normalize_reasoning_effort("OFF").unwrap(), Some("off"));
    assert_eq!(normalize_reasoning_effort("low").unwrap(), Some("low"));
    assert_eq!(normalize_reasoning_effort("high").unwrap(), Some("high"));
    assert_eq!(normalize_reasoning_effort("max").unwrap(), Some("max"));
    assert!(matches!(
        normalize_reasoning_effort("medium"),
        Err(HostError::InvalidConfig(_))
    ));

    let src_dsh = h.ws.root.join("src-dsh");
    fs::create_dir_all(&src_dsh).unwrap();
    fs::write(src_dsh.join(".credentials.yaml"), "token: cred\n").unwrap();
    env_guard.set("MPA_DSH_SOURCE_HOME", src_dsh.to_str().unwrap());

    let mock_mcp = h.ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let log_file = h.ws.root.join("headless_calls.jsonl");
    let mock_dsh = h.ws.root.join("bin/dsh");
    let mock_script = format!(
        r#"#!/usr/bin/env node
import {{ appendFileSync }} from "node:fs";

const args = process.argv.slice(2);
appendFileSync({log_file:?}, JSON.stringify({{
  args,
  role: process.env.MPA_ROLE ?? null,
  subRole: process.env.MPA_SUBAGENT_ROLE ?? null,
  hostMode: process.env.MPA_DSH_HOST_MODE ?? null,
  singleSession: process.env.MPA_DSH_SINGLE_SESSION ?? null,
  nonce: process.env.MPA_SESSION_NONCE ?? null,
  channelId: process.env.AGENT_CHANNEL_ID ?? null,
  channelToken: process.env.AGENT_CHANNEL_TOKEN ?? null,
  deepseekKey: process.env.DEEPSEEK_API_KEY ?? null,
  execOwner: process.env.MPA_EXEC_OWNER_AGENT_ID ?? null,
  execSub: process.env.MPA_EXEC_SUBAGENT_ID ?? null,
}}) + "\n");

if (!args.includes("headless")) {{
  process.exit(1);
}}
const sidIdx = args.indexOf("--session-id");
const sid = sidIdx >= 0 ? args[sidIdx + 1] : `session-hl-${{process.env.MPA_ROLE}}`;
process.stdout.write(JSON.stringify({{ type: "session", sessionId: sid, cwd: process.cwd() }}) + "\n");
process.stdout.write(JSON.stringify({{ type: "text", text: "hl-text" }}) + "\n");
process.stdout.write(JSON.stringify({{ type: "final", sessionId: sid, reason: null, text: "hl-done" }}) + "\n");
"#
    );
    write_executable(&mock_dsh, &mock_script);

    env_guard.set("MPA_FORCE_HEADLESS", "1");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());
    env_guard.set("DEEPSEEK_API_KEY", "sk-test-provider-123");

    // 1. Captain HeadlessFallback with real single-use nonce verified against DshTestControlPlane
    h.cp.create_project("proj-dsh-hl", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "HlCap").await.unwrap();
    env_guard.set("MPA_HOST_MODE", "off");
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-dsh-hl".into(),
            harness: HarnessKind::Dsh,
            is_leader: true,
            role: "leader".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    env_guard.remove("MPA_HOST_MODE");

    let mut ch_env = BTreeMap::new();
    ch_env.insert("AGENT_CHANNEL_ID".into(), "1".into());
    ch_env.insert("AGENT_CHANNEL_TOKEN".into(), "tok-cap-hl".into());

    let cap_host = DshHost::new(HostRole::Captain);
    let mut cap_ev = cap_host.subscribe_events();
    let cap_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-dsh-hl".into(),
        working_dir: h.ws.repo_dir(),
        state_dir: h.ws.state_dir(),
        data_dir: h.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: Some(hired.session_nonce),
        daemon_api_base: None,
        admin_socket: Some(h.ws.state_dir().join("admin.sock")),
        admin_token: None,
        mcp_bin: mock_mcp.clone(),
        exec_socket: None,
        excerpt_only: false,
        channel_env: ch_env,
    };

    let info = cap_host.start_host(&cap_cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);

    cap_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "cap-hl-1".into(),
            role: HostRole::Captain,
            subagent_role: None,
            model: None,
            system_prompt: "Captain".into(),
            initial_prompt: "turn1".into(),
            working_dir: h.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut completed_count = 0;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(HostEvent::Completed { .. })) =
            tokio::time::timeout(Duration::from_millis(100), cap_ev.recv()).await
        {
            completed_count += 1;
            break;
        }
    }
    assert_eq!(completed_count, 1);

    // Follow-up send_prompt MUST deterministically pass --session-id session-hl-captain immediately after Completed!
    cap_host.send_prompt("cap-hl-1", "turn2").await.unwrap();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline2 {
        if let Ok(Ok(HostEvent::Completed { .. })) =
            tokio::time::timeout(Duration::from_millis(100), cap_ev.recv()).await
        {
            completed_count += 1;
            break;
        }
    }
    assert_eq!(completed_count, 2);
    cap_host.stop_host().await.unwrap();

    // 2. Subagent HeadlessFallback: strips AGENT_CHANNEL_*, preserves DEEPSEEK_API_KEY & MPA_EXEC_*
    env_guard.set("AGENT_CHANNEL_TOKEN", "poison-token");
    env_guard.set("AGENT_CHANNEL_ID", "poison-id");
    let sub_host = DshHost::new(HostRole::Subagent);
    let mut sub_ev = sub_host.subscribe_events();
    let sub_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-dsh-hl".into(),
        working_dir: h.ws.repo_dir(),
        state_dir: h.ws.state_dir(),
        data_dir: h.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: mock_mcp,
        exec_socket: Some(h.ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    sub_host.start_host(&sub_cfg).await.unwrap();
    sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "sub-hl-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "Reader".into(),
            initial_prompt: "inspect".into(),
            working_dir: h.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    let mut sub_ok = false;
    let deadline3 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline3 {
        if let Ok(Ok(HostEvent::Completed { .. })) =
            tokio::time::timeout(Duration::from_millis(100), sub_ev.recv()).await
        {
            sub_ok = true;
            break;
        }
    }
    assert!(sub_ok);
    sub_host.stop_host().await.unwrap();

    let calls: Vec<Value> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(calls.len(), 3);

    // Turn 1 Captain
    assert_eq!(calls[0]["role"], "captain");
    assert_eq!(calls[0]["hostMode"], "headless");
    assert_eq!(calls[0]["channelId"], "1");
    assert_eq!(calls[0]["channelToken"], "tok-cap-hl");
    assert_eq!(calls[0]["deepseekKey"], "sk-test-provider-123");
    assert!(calls[0]["nonce"].is_null());
    let args0 = calls[0]["args"].as_array().unwrap();
    assert!(args0.iter().any(|a| a == "headless"));
    assert!(args0.iter().any(|a| a == "--json"));
    assert!(args0.iter().any(|a| a
        .as_str()
        .unwrap_or("")
        .ends_with("headless-auth.patch.yml")));

    // Turn 2 Captain resume with --session-id
    let args1 = calls[1]["args"].as_array().unwrap();
    let sid_pos = args1.iter().position(|a| a == "--session-id").unwrap();
    assert_eq!(args1[sid_pos + 1], "session-hl-captain");

    // Subagent HeadlessFallback
    assert_eq!(calls[2]["role"], "subagent");
    assert_eq!(calls[2]["subRole"], "reader");
    assert_eq!(calls[2]["singleSession"], "1");
    assert!(calls[2]["channelId"].is_null());
    assert!(calls[2]["channelToken"].is_null());
    assert!(calls[2]["nonce"].is_null());
    assert_eq!(calls[2]["execOwner"], "1");
    assert_eq!(calls[2]["execSub"], "sub-hl-1");
}

#[tokio::test]
async fn dsh_plugin_yaml_and_guard_plugin_node_tests() {
    let _lock = ENV_LOCK.lock().await;
    let ws = TempWorkspace::new("plugin-guard");

    // 1. Verify cordis.patch.yml remains untouched daily baseline
    let cordis_raw =
        fs::read_to_string(manifest_dir().join("plugins/dsh/cordis.patch.yml")).unwrap();
    assert!(cordis_raw.contains("id: mcp-agent-channel"));
    assert!(cordis_raw.contains("serverName: agent_channel"));
    assert!(!cordis_raw.contains("disabled:"));
    assert!(!cordis_raw.contains("mpa-dsh-guard"));

    // 2. Verify captain.patch.yml & subagent.patch.yml contents
    let captain_patch = manifest_dir().join("plugins/dsh/captain.patch.yml");
    let subagent_patch = manifest_dir().join("plugins/dsh/subagent.patch.yml");
    let guard_plugin = manifest_dir().join("plugins/dsh/guard-plugin.mjs");
    let captain_raw = fs::read_to_string(&captain_patch).unwrap();
    let subagent_raw = fs::read_to_string(&subagent_patch).unwrap();

    for required_disabled in [
        "tool-fs",
        "tool-fs-search",
        "tool-bash",
        "tool-pwsh",
        "tool-jobs",
        "tool-subagent",
        "tool-subagent-fork",
        "tool-subagent-control",
        "tool-workflow",
        "tool-agent-team",
        "tool-web",
        "user-questions",
        "plan-mode",
        "tool-goal",
        "tool-todo",
        "tool-skill",
        "tool-plugin-manager",
        "mcp-resources",
    ] {
        assert!(
            captain_raw.contains(&format!("id: {required_disabled}")),
            "captain.patch.yml missing {required_disabled}"
        );
    }
    assert!(captain_raw.contains("id: mcp-agent-channel"));
    assert!(captain_raw.contains("id: mpa-leader-guard"));
    let member = fs::read_to_string(manifest_dir().join("plugins/dsh/member.patch.yml")).unwrap();
    assert!(member.contains("id: mcp-agent-channel"));
    assert!(!member.contains("disabled: true"));
    assert!(subagent_raw.contains("id: mpa-dsh-guard"));
    assert!(subagent_raw.contains("id: mcp-agent-channel-exec"));
    assert!(!subagent_raw.contains("id: tool-fs\n"));
    assert!(!subagent_raw.contains("id: tool-fs-search\n"));
    for forbidden_var in SUBAGENT_STRIPPED_ENV_VARS {
        assert!(
            !subagent_raw.contains(forbidden_var),
            "subagent.patch.yml must not reference {forbidden_var}"
        );
    }

    // 3. If real `dsh` binary is installed, validate --dump-config composition in isolated DSH_HOME
    if let Some(dsh_bin) = std::env::var_os("PATH").and_then(|pv| {
        std::env::split_paths(&pv)
            .map(|d| d.join("dsh"))
            .find(|p| p.is_file())
    }) {
        let iso_dsh = ws.root.join("iso-dsh-dump");
        fs::create_dir_all(&iso_dsh).unwrap();

        let cap_dump = Command::new(&dsh_bin)
            .env("DSH_HOME", &iso_dsh)
            .args([
                "--profile",
                "headless",
                "--patch",
                captain_patch.to_str().unwrap(),
                "--dump-config",
            ])
            .output()
            .unwrap();
        assert!(
            cap_dump.status.success(),
            "dsh captain --dump-config failed: {}",
            String::from_utf8_lossy(&cap_dump.stderr)
        );
        let cap_yaml = String::from_utf8_lossy(&cap_dump.stdout);
        assert!(cap_yaml.contains("mcp-agent-channel"));

        let sub_dump = Command::new(&dsh_bin)
            .env("DSH_HOME", &iso_dsh)
            .args([
                "--profile",
                "acp",
                "--patch",
                subagent_patch.to_str().unwrap(),
                "--dump-config",
            ])
            .output()
            .unwrap();
        assert!(
            sub_dump.status.success(),
            "dsh subagent --dump-config failed: {}",
            String::from_utf8_lossy(&sub_dump.stderr)
        );
        let sub_yaml = String::from_utf8_lossy(&sub_dump.stdout);
        assert!(sub_yaml.contains("mpa-dsh-guard"));
        assert!(sub_yaml.contains("guard-plugin.mjs"));

        // Regression: headless subagent.patch.yml with MPA_STATE_DIR unset MUST NOT emit --state-dir "" or ''
        let sub_hl_unset = Command::new(&dsh_bin)
            .env("DSH_HOME", &iso_dsh)
            .env_remove("MPA_STATE_DIR")
            .args([
                "--profile",
                "headless",
                "--patch",
                subagent_patch.to_str().unwrap(),
                "--dump-config",
            ])
            .output()
            .unwrap();
        assert!(
            sub_hl_unset.status.success(),
            "dsh subagent headless --dump-config (MPA_STATE_DIR unset) failed: {}",
            String::from_utf8_lossy(&sub_hl_unset.stderr)
        );
        let sub_hl_unset_yaml = String::from_utf8_lossy(&sub_hl_unset.stdout);
        assert!(sub_hl_unset_yaml.contains("mcp-agent-channel-exec"));
        assert!(sub_hl_unset_yaml.contains("exec-mcp"));
        assert!(
            !sub_hl_unset_yaml.contains("--state-dir\n      - ''")
                && !sub_hl_unset_yaml.contains("--state-dir\n      - \"\"")
                && !sub_hl_unset_yaml.contains("process.env.MPA_STATE_DIR ||"),
            "subagent.patch.yml must not emit empty --state-dir arg:\n{sub_hl_unset_yaml}"
        );
        assert!(
            sub_hl_unset_yaml.contains(": [\"exec-mcp\"]")
                || sub_hl_unset_yaml.contains(": ['exec-mcp']"),
            "subagent.patch.yml should conditionally omit --state-dir when MPA_STATE_DIR is unset:\n{sub_hl_unset_yaml}"
        );

        let sub_hl_set = Command::new(&dsh_bin)
            .env("DSH_HOME", &iso_dsh)
            .env("MPA_STATE_DIR", "/tmp/mpa-state-probe")
            .args([
                "--profile",
                "headless",
                "--patch",
                subagent_patch.to_str().unwrap(),
                "--dump-config",
            ])
            .output()
            .unwrap();
        assert!(
            sub_hl_set.status.success(),
            "dsh subagent headless --dump-config (MPA_STATE_DIR set) failed: {}",
            String::from_utf8_lossy(&sub_hl_set.stderr)
        );
        let sub_hl_set_yaml = String::from_utf8_lossy(&sub_hl_set.stdout);
        let sub_hl_set_norm = sub_hl_set_yaml
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(sub_hl_set_yaml.contains("mcp-agent-channel-exec"));
        assert!(sub_hl_set_norm.contains("[\"--state-dir\", process.env.MPA_STATE_DIR"));
    }

    // Verify subagent.patch.yml !!js args expression evaluates cleanly for both unset and set MPA_STATE_DIR
    let eval_out = Command::new("node")
        .args([
            "--input-type=module",
            "-e",
            r#"
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const yml = readFileSync(process.argv[1], "utf8");
const m = yml.match(/args:\s*!!js\s*'([^']+)'/);
assert.ok(m, "expected !!js args expression in subagent.patch.yml");
const expr = m[1];
const unsetArgs = Array.from(vm.runInNewContext(expr, { process: { env: {} } }));
assert.deepEqual(unsetArgs, ["exec-mcp"]);
const emptyArgs = Array.from(vm.runInNewContext(expr, { process: { env: { MPA_STATE_DIR: "" } } }));
assert.deepEqual(emptyArgs, ["exec-mcp"]);
const setArgs = Array.from(vm.runInNewContext(expr, { process: { env: { MPA_STATE_DIR: "/tmp/mpa-state-probe" } } }));
assert.deepEqual(setArgs, ["--state-dir", "/tmp/mpa-state-probe", "exec-mcp"]);
"#,
        ])
        .arg(&subagent_patch)
        .output()
        .unwrap();
    assert!(
        eval_out.status.success(),
        "subagent.patch.yml !!js args evaluation failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&eval_out.stdout),
        String::from_utf8_lossy(&eval_out.stderr)
    );

    // 4. Node unit tests on plugins/dsh/guard-plugin.mjs
    let role_map_path = ws.root.join("session-roles.json");
    fs::write(
        &role_map_path,
        r#"{"sess-r":"reader","sess-rev":"reviewer","sess-w":"worker","sess-bad":"captain"}"#,
    )
    .unwrap();

    let test_script = ws.root.join("test_guard.mjs");
    fs::write(
        &test_script,
        format!(
            r#"import assert from "node:assert/strict";
import {{ utimesSync, writeFileSync }} from "node:fs";
import {{ pathToFileURL }} from "node:url";

const mod = await import(pathToFileURL({guard_path:?}).href);
assert.equal(mod.name, "mpa-dsh-guard");
assert.deepEqual(mod.inject, ["tools"]);

let registeredGuard = null;
mod.apply(
  {{
    tools: {{
      guard(fn) {{
        registeredGuard = fn;
      }},
    }},
  }},
  {{ mapPath: {map_path:?} }}
);

assert.equal(typeof registeredGuard, "function");
assert.notEqual(registeredGuard.constructor.name, "AsyncFunction");

function callGuard(sessionId, toolName, args = {{}}) {{
  return registeredGuard({{
    name: toolName,
    arguments: Object.freeze(args),
    agent: sessionId ? {{ session: {{ id: sessionId }} }} : undefined,
  }});
}}

const leaderGuard = mod.createGuardFn({{leader:true}});
for (const name of ["write","edit","subagent","bash","unknown_tool","mcp__agent_channel_exec__bash_start"]) {{
  assert.equal(typeof leaderGuard({{name}}), "string");
}}
assert.equal(leaderGuard({{name:"mcp__agent_channel__project_plan"}}), undefined);

// Reader session: allows read-only FS + bash_status/output, blocks write/edit/bash/bash_start/channel
for (const okTool of ["read", "read_image", "glob", "grep", "find", "ls", "read_file", "mcp__agent_channel_exec__bash_status", "mcp__agent_channel_exec__bash_output"]) {{
  assert.equal(callGuard("sess-r", okTool), undefined, `reader must allow ${{okTool}}`);
}}
for (const badTool of ["write", "edit", "apply_patch", "bash", "pwsh", "job_list", "mcp__agent_channel_exec__bash_start", "mcp__agent_channel_exec__bash_kill", "mcp__agent_channel__send", "unknown_tool"]) {{
  const res = callGuard("sess-r", badTool);
  assert.equal(typeof res, "string", `reader must block ${{badTool}} with string, got ${{typeof res}}`);
  assert.ok(res.includes("Blocked by MPA reader guard"));
}}

// Reviewer session: same read-only parity
assert.equal(callGuard("sess-rev", "read"), undefined);
assert.equal(typeof callGuard("sess-rev", "write"), "string");

// Worker session: allows reader + write/edit/apply_patch + exec-mcp, blocks native bash/pwsh/job_*/channel/unknown
for (const okTool of ["read", "write", "edit", "apply_patch", "mcp__agent_channel_exec__bash_start", "mcp__agent_channel_exec__bash_status", "mcp__agent_channel_exec__bash_output", "mcp__agent_channel_exec__bash_kill"]) {{
  assert.equal(callGuard("sess-w", okTool), undefined, `worker must allow ${{okTool}}`);
}}
for (const badTool of ["bash", "pwsh", "job_output", "mcp__agent_channel__send", "mcp__agent_channel__subagent_spawn", "unknown_tool"]) {{
  const res = callGuard("sess-w", badTool);
  assert.equal(typeof res, "string", `worker must block ${{badTool}}`);
  assert.ok(res.includes("Blocked by MPA worker guard"));
}}

// Fail-closed default ("reader") for missing, unknown, or invalid-role session
assert.equal(typeof callGuard("unmapped-session", "write"), "string");
assert.equal(callGuard("unmapped-session", "read"), undefined);
assert.equal(typeof callGuard(null, "write"), "string");
assert.equal(typeof callGuard("sess-bad", "write"), "string");
assert.equal(typeof callGuard("sess-bad", "mcp__agent_channel__send"), "string");

// Dynamic reload on miss / update
writeFileSync(
  {map_path:?},
  JSON.stringify({{ "sess-r": "reader", "sess-new-w": "worker" }})
);
assert.equal(callGuard("sess-new-w", "write"), undefined, "dynamic reload must pick up new worker session");

// Same-mtimeMs + same-size in-place downgrade ("worker" -> "reader") must take effect immediately
const fixedDate = new Date(1700000000000);
writeFileSync({map_path:?}, JSON.stringify({{ "acp-same-mtime": "worker" }}));
utimesSync({map_path:?}, fixedDate, fixedDate);
assert.equal(callGuard("acp-same-mtime", "write"), undefined);

writeFileSync({map_path:?}, JSON.stringify({{ "acp-same-mtime": "reader" }}));
utimesSync({map_path:?}, fixedDate, fixedDate);
const downgraded = callGuard("acp-same-mtime", "write");
assert.equal(typeof downgraded, "string", "same-mtimeMs downgrade must immediately block write");
assert.ok(downgraded.includes("Blocked by MPA reader guard"));

// Corrupt map file fails closed to reader
writeFileSync({map_path:?}, "{{not-json");
assert.equal(typeof callGuard("sess-new-w", "write"), "string");

// Single-session headless fallback
const roleSingle = mod.resolveSessionRole(null, {{
  mapPath: "/nonexistent/roles.json",
  env: {{ MPA_DSH_SINGLE_SESSION: "1", MPA_ROLE: "subagent", MPA_SUBAGENT_ROLE: "worker" }},
}});
assert.equal(roleSingle, "worker");
assert.equal(mod.normalizeDshToolName("mcp__agent_channel_exec__bash_start"), "bash_start");
"#,
            guard_path = guard_plugin.to_str().unwrap(),
            map_path = role_map_path.to_str().unwrap(),
        ),
    )
    .unwrap();

    let out = Command::new("node").arg(&test_script).output().unwrap();
    assert!(
        out.status.success(),
        "guard-plugin.mjs node tests failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn dsh_host_http_verify_captain_nonce_and_fail_closed() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let h = DshTestControlPlane::start("http-nonce").await;
    init_git_repo(&h.ws.repo_dir());

    let memory =
        MemoryService::open(&h.ws.state_dir(), Some(h.ws.memory_dir()), BTreeSet::new()).unwrap();
    let bearer_token = "test-dsh-http-admin-token-0123456789abcdef".to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (http_shutdown_tx, http_shutdown_rx) = watch::channel(false);
    let cp_clone = h.cp.clone();
    let tok_clone = bearer_token.clone();
    let http_task = tokio::spawn(async move {
        let _ = serve_http_with_control(
            listener,
            memory,
            tok_clone,
            "live-http",
            Some(cp_clone),
            None,
            http_shutdown_rx,
        )
        .await;
    });

    let mock_mcp = h.ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");
    let mock_dsh = h.ws.root.join("bin/dsh");
    write_executable(&mock_dsh, "#!/bin/sh\nexit 0\n");

    // Separate state_dir without admin.sock so DshHost::verify_captain_nonce MUST use HTTP daemon_api_base
    let no_sock_state_dir = h.ws.root.join("http-only-state");
    fs::create_dir_all(&no_sock_state_dir).unwrap();

    h.cp.create_project("proj-dsh-http", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    h.cp.spawn_agent("1", "HttpCap").await.unwrap();
    env_guard.set("MPA_HOST_MODE", "off");
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-dsh-http".into(),
            harness: HarnessKind::Dsh,
            is_leader: true,
            role: "leader".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    env_guard.remove("MPA_HOST_MODE");

    env_guard.set("MPA_FORCE_HEADLESS", "1");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    let api_base = format!("http://{addr}");
    let base_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-dsh-http".into(),
        working_dir: h.ws.repo_dir(),
        state_dir: no_sock_state_dir,
        data_dir: h.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: Some(hired.session_nonce.clone()),
        daemon_api_base: Some(api_base),
        admin_socket: None,
        admin_token: Some(bearer_token.clone()),
        mcp_bin: mock_mcp,
        exec_socket: None,
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    // 1. Missing bearer token -> HTTP 401 -> fail closed (nonce NOT consumed)
    let host = DshHost::new(HostRole::Captain);
    let mut missing_tok_cfg = base_cfg.clone();
    missing_tok_cfg.admin_token = None;
    let err_missing = host.start_host(&missing_tok_cfg).await.unwrap_err();
    assert!(
        matches!(err_missing, HostError::SpawnFailed(ref m) if m.contains("401")),
        "expected HTTP 401 SpawnFailed, got: {err_missing:?}"
    );
    assert!(!host.is_alive());

    // 2. Wrong bearer token -> HTTP 401 -> fail closed
    let mut bad_tok_cfg = base_cfg.clone();
    bad_tok_cfg.admin_token = Some("wrong-token".into());
    let err_bad_tok = host.start_host(&bad_tok_cfg).await.unwrap_err();
    assert!(
        matches!(err_bad_tok, HostError::SpawnFailed(ref m) if m.contains("401")),
        "expected HTTP 401 SpawnFailed, got: {err_bad_tok:?}"
    );
    assert!(!host.is_alive());

    // 3. Forged nonce with valid bearer token -> HTTP 400/404 -> fail closed
    let mut forged_cfg = base_cfg.clone();
    forged_cfg.session_nonce = Some("forged-http-nonce".into());
    let err_forged = host.start_host(&forged_cfg).await.unwrap_err();
    assert!(
        matches!(err_forged, HostError::SpawnFailed(_)),
        "expected SpawnFailed for forged nonce over HTTP, got: {err_forged:?}"
    );
    assert!(!host.is_alive());

    // 4. Valid bearer token + valid single-use nonce -> succeeds and consumes nonce
    let info = host.start_host(&base_cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);
    assert!(host.is_alive());

    let replay_err =
        h.cp.verify_and_consume_nonce(
            &hired.session_nonce,
            "1",
            Some("proj-dsh-http"),
            Some("captain"),
        )
        .await
        .unwrap_err();
    assert_eq!(replay_err.code(), "invalid_session_nonce");

    host.stop_host().await.unwrap();
    let _ = http_shutdown_tx.send(true);
    let _ = http_task.await;
}

#[tokio::test]
async fn dsh_host_resume_rollback_and_stop_host_drains_pending() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("resume-stop");
    init_git_repo(&ws.repo_dir());

    let mock_mcp = ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let log_file = ws.root.join("acp_ops.jsonl");
    let mock_dsh = ws.root.join("bin/dsh");
    let mock_code = format!(
        r#"#!/usr/bin/env node
import {{ appendFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const logFile = {log_file:?};
function log(obj) {{
  appendFileSync(logFile, JSON.stringify(obj) + "\n");
}}
function send(obj) {{
  process.stdout.write(JSON.stringify(obj) + "\n");
}}

let seq = 0;
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {{
    send({{ jsonrpc: "2.0", id: msg.id, result: {{ protocolVersion: 1 }} }});
    return;
  }}
  if (msg.method === "session/new") {{
    seq += 1;
    const sessionId = `ext-rb-${{seq}}`;
    log({{ op: "session/new", sessionId }});
    send({{ jsonrpc: "2.0", id: msg.id, result: {{ sessionId, configOptions: [] }} }});
    return;
  }}
  if (msg.method === "session/resume") {{
    const sessionId = msg.params?.sessionId;
    log({{ op: "session/resume", sessionId }});
    send({{ jsonrpc: "2.0", id: msg.id, result: {{ configOptions: [] }} }});
    return;
  }}
  if (msg.method === "session/set_config_option") {{
    const {{ sessionId, configId, value }} = msg.params || {{}};
    log({{ op: "session/set_config_option", sessionId, configId, value }});
    if (configId === "reasoning_effort" && value === "low") {{
      send({{ jsonrpc: "2.0", id: msg.id, error: {{ code: -32602, message: "rejected low effort" }} }});
      return;
    }}
    send({{ jsonrpc: "2.0", id: msg.id, result: {{ configOptions: [] }} }});
    return;
  }}
  if (msg.method === "session/close") {{
    log({{ op: "session/close", sessionId: msg.params?.sessionId }});
    send({{ jsonrpc: "2.0", id: msg.id, result: {{}} }});
    return;
  }}
  if (msg.method === "session/prompt") {{
    log({{ op: "session/prompt", sessionId: msg.params?.sessionId }});
    // Intentionally never reply to keep waiter in acp.pending until stop_host
  }}
}});
"#
    );
    write_executable(&mock_dsh, &mock_code);

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.remove("MPA_DSH_REASONING_EFFORT");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    let host = DshHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Subagent,
        agent_id: "3".into(),
        project: "proj-dsh-rb".into(),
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
        mcp_bin: mock_mcp,
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    host.start_host(&cfg).await.unwrap();
    let started = host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "sub-rb-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Worker),
            model: None,
            system_prompt: String::new(),
            initial_prompt: String::new(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert_eq!(started.external_session_id.as_deref(), Some("ext-rb-1"));

    // Cause apply_session_config_options to fail during resume_session
    env_guard.set("MPA_DSH_REASONING_EFFORT", "low");
    let resume_err = host
        .resume_session("sub-rb-1", None, "after fail")
        .await
        .unwrap_err();
    assert!(
        matches!(resume_err, HostError::ExecutionFailed(ref m) if m.contains("rejected low effort")),
        "expected ExecutionFailed from set_config_option, got: {resume_err:?}"
    );

    // Retry with valid effort -> must succeed cleanly (verifying rollback left state consistent)
    env_guard.set("MPA_DSH_REASONING_EFFORT", "high");
    let resumed_ok = host
        .resume_session("sub-rb-1", None, "HANG_FOREVER")
        .await
        .unwrap();
    assert_eq!(resumed_ok.external_session_id.as_deref(), Some("ext-rb-1"));

    // Allow session/prompt to enter acp.pending, then stop_host must drain pending promptly without hanging
    tokio::time::sleep(Duration::from_millis(30)).await;
    tokio::time::timeout(Duration::from_secs(3), host.stop_host())
        .await
        .expect("stop_host must not hang")
        .unwrap();

    let ops: Vec<Value> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let close_count = ops.iter().filter(|o| o["op"] == "session/close").count();
    assert!(
        close_count >= 2,
        "expected session/close on pre-resume, rollback, and stop_host; ops: {ops:?}"
    );
}

#[tokio::test]
async fn dsh_host_headless_capture_ignores_broadcast_lag_and_aborts_stale_capture_task() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("dsh-hl-lag");
    init_git_repo(&ws.repo_dir());

    let mock_mcp = ws.root.join("mock-mcp");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let log_file = ws.root.join("dsh-hl-lag.jsonl");
    let mock_dsh = ws.root.join("mock-dsh-hl-lag");
    let mock_script = format!(
        r#"#!/usr/bin/env node
import {{ appendFileSync }} from "node:fs";
const args = process.argv.slice(2);
const sidIdx = args.indexOf("--session-id");
const requestedSid = sidIdx >= 0 ? args[sidIdx + 1] : null;
const prompt = args[args.length - 1] ?? "";
appendFileSync({log_file:?}, JSON.stringify({{ requestedSid, prompt }}) + "\n");

if (!requestedSid) {{
  // Emit > 600 delta lines to overflow a 512-slot broadcast channel if broadcast were used.
  for (let i = 0; i < 650; i++) {{
    process.stdout.write(JSON.stringify({{ type: "text", text: `noise-${{i}}` }}) + "\n");
  }}
  const emittedSid = prompt.includes("second-start") ? "ext-lag-2" : "ext-lag-1";
  process.stdout.write(JSON.stringify({{ type: "session", sessionId: emittedSid }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "final", sessionId: emittedSid, text: "ok" }}) + "\n");
}} else {{
  process.stdout.write(JSON.stringify({{ type: "session", sessionId: requestedSid }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "final", sessionId: requestedSid, text: "resumed" }}) + "\n");
}}
"#
    );
    write_executable(&mock_dsh, &mock_script);

    env_guard.set("MPA_FORCE_HEADLESS", "1");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    let host = DshHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Subagent,
        agent_id: "4".into(),
        project: "proj-dsh-lag".into(),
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
        mcp_bin: mock_mcp,
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    host.start_host(&cfg).await.unwrap();
    host.start_session(&SessionSpec {
        effort: None,
        session_id: "sub-lag-1".into(),
        role: HostRole::Subagent,
        subagent_role: Some(SubagentRole::Worker),
        model: None,
        system_prompt: String::new(),
        initial_prompt: "first-start".into(),
        working_dir: ws.repo_dir(),
        resume_from: None,
    })
    .await
    .unwrap();

    // Two sequential resumes must both observe the captured external_session_id ("ext-lag-1"),
    // proving dedicated observer channel survived >600-line burst and resume_session cloned watch rx.
    let r1 = host
        .resume_session("sub-lag-1", None, "resume-one")
        .await
        .unwrap();
    assert_eq!(r1.external_session_id.as_deref(), Some("ext-lag-1"));
    let r2 = host
        .resume_session("sub-lag-1", None, "resume-two")
        .await
        .unwrap();
    assert_eq!(r2.external_session_id.as_deref(), Some("ext-lag-1"));

    // Replacing the session via start_session aborts prior capture task and captures the new ID.
    host.start_session(&SessionSpec {
        effort: None,
        session_id: "sub-lag-1".into(),
        role: HostRole::Subagent,
        subagent_role: Some(SubagentRole::Worker),
        model: None,
        system_prompt: String::new(),
        initial_prompt: "second-start".into(),
        working_dir: ws.repo_dir(),
        resume_from: None,
    })
    .await
    .unwrap();
    let r3 = host
        .resume_session("sub-lag-1", None, "resume-three")
        .await
        .unwrap();
    assert_eq!(r3.external_session_id.as_deref(), Some("ext-lag-2"));

    host.stop_host().await.unwrap();
}

#[tokio::test]
async fn dsh_host_start_session_with_non_empty_system_prompt_and_empty_initial_prompt_skips_turn() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let ws = TempWorkspace::new("dsh-empty-init");
    init_git_repo(&ws.repo_dir());

    let mock_mcp = ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let rpc_log = ws.root.join("dsh-empty-init-rpc.jsonl");
    let mock_dsh = ws.root.join("bin/dsh");
    let mock_code = format!(
        r#"#!/usr/bin/env node
import {{ appendFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const logFile = {rpc_log:?};
function log(obj) {{
  appendFileSync(logFile, JSON.stringify(obj) + "\n");
}}
function send(obj) {{
  process.stdout.write(JSON.stringify(obj) + "\n");
}}

let seq = 0;
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  log({{ op: msg.method ?? "reply", params: msg.params ?? null }});
  if (msg.method === "initialize") {{
    send({{ jsonrpc: "2.0", id: msg.id, result: {{ protocolVersion: 1 }} }});
    return;
  }}
  if (msg.method === "session/new") {{
    seq += 1;
    send({{
      jsonrpc: "2.0",
      id: msg.id,
      result: {{ sessionId: `ext-empty-${{seq}}`, configOptions: [] }},
    }});
    return;
  }}
  if (msg.method === "session/prompt") {{
    const text = msg.params?.prompt?.[0]?.text ?? "";
    send({{
      jsonrpc: "2.0",
      method: "session/update",
      params: {{
        sessionId: msg.params.sessionId,
        update: {{ sessionUpdate: "agent_message_chunk", content: {{ type: "text", text: `reply:${{text}}` }} }},
      }},
    }});
    send({{ jsonrpc: "2.0", id: msg.id, result: {{ stopReason: "end_turn" }} }});
    return;
  }}
  if (msg.method === "session/close") {{
    send({{ jsonrpc: "2.0", id: msg.id, result: {{}} }});
  }}
}});
"#
    );
    write_executable(&mock_dsh, &mock_code);

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.remove("MPA_HOST_MODE");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    let host = DshHost::new(HostRole::Subagent);
    let mut rx = host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Subagent,
        agent_id: "5".into(),
        project: "proj-dsh-empty".into(),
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
        mcp_bin: mock_mcp,
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    host.start_host(&cfg).await.unwrap();
    let started = host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "dsh-paused-init".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "Respawned host for agent 5 in project 'proj-dsh-empty'.".into(),
            initial_prompt: String::new(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert_eq!(started.external_session_id.as_deref(), Some("ext-empty-1"));

    // Allow any asynchronous tasks to run; zero Completed events and zero session/prompt RPCs may occur.
    tokio::time::sleep(Duration::from_millis(120)).await;
    while let Ok(ev) = rx.try_recv() {
        assert!(
            !matches!(ev, HostEvent::Completed { .. }),
            "DshHost::start_session must NOT emit Completed when initial_prompt is empty: {ev:?}"
        );
    }

    let ops_before: Vec<Value> = fs::read_to_string(&rpc_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        ops_before
            .iter()
            .filter(|v| v["op"] == "session/new")
            .count(),
        1
    );
    assert_eq!(
        ops_before
            .iter()
            .filter(|v| v["op"] == "session/prompt")
            .count(),
        0,
        "DshHost::start_session must NOT send session/prompt when initial_prompt is empty: {ops_before:?}"
    );

    // Session MUST be registered in self.sessions so subsequent send_prompt works cleanly.
    host.send_prompt("dsh-paused-init", "wake after pause")
        .await
        .unwrap();
    let completed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(HostEvent::Completed {
                session_id, output, ..
            }) = rx.recv().await
            {
                if session_id == "dsh-paused-init" {
                    break output;
                }
            }
        }
    })
    .await
    .expect("expected Completed after follow-up send_prompt");
    assert_eq!(completed, "reply:wake after pause");

    host.stop_host().await.unwrap();
}

#[tokio::test]
async fn dsh_host_sigkill_during_prompt_emits_host_exited_without_non_recoverable_failed() {
    let _lock = ENV_LOCK.lock().await;
    let mut env_guard = EnvGuard::new();
    let h = DshTestControlPlane::start("sigkill-prompt").await;
    init_git_repo(&h.ws.repo_dir());

    let mock_mcp = h.ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let mock_dsh = h.ws.root.join("bin/dsh");
    let mock_code = r#"#!/usr/bin/env node
import { createInterface } from "node:readline";

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    send({
      jsonrpc: "2.0",
      id: msg.id,
      result: { protocolVersion: 1, agentCapabilities: {} },
    });
    return;
  }
  if (msg.method === "session/new") {
    send({
      jsonrpc: "2.0",
      id: msg.id,
      result: { sessionId: "ext-dsh-kill-1" },
    });
    return;
  }
  if (msg.method === "session/prompt") {
    // Emit delta chunk so test knows session/prompt is actively in flight, then hang until SIGKILL
    send({
      jsonrpc: "2.0",
      method: "session/update",
      params: {
        sessionId: msg.params.sessionId,
        update: {
          sessionUpdate: "agent_message_chunk",
          content: { type: "text", text: "in-flight" },
        },
      },
    });
    return;
  }
});
"#;
    write_executable(&mock_dsh, mock_code);

    env_guard.remove("MPA_FORCE_HEADLESS");
    env_guard.remove("MPA_HOST_MODE");
    env_guard.set("MPA_DSH_BIN", mock_dsh.to_str().unwrap());

    h.cp.spawn_agent("6", "DshKillCap").await.unwrap();
    h.cp.create_project("proj-dsh-kill", &h.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce =
        h.cp.mint_session_nonce("6", "proj-dsh-kill", "captain", HarnessKind::Dsh, 60_000)
            .await
            .unwrap()["nonce"]
            .as_str()
            .unwrap()
            .to_owned();

    let host = DshHost::new(HostRole::Captain);
    let mut rx = host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Dsh,
        role: HostRole::Captain,
        agent_id: "6".into(),
        project: "proj-dsh-kill".into(),
        working_dir: h.ws.repo_dir(),
        state_dir: h.ws.state_dir(),
        data_dir: h.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: Some(nonce),
        daemon_api_base: None,
        admin_socket: Some(h.ws.state_dir().join("admin.sock")),
        admin_token: None,
        mcp_bin: mock_mcp,
        exec_socket: None,
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = host.start_host(&cfg).await.unwrap();
    let pid = info.pid.expect("expected live dsh pid");
    host.start_session(&SessionSpec {
        effort: None,
        session_id: "dsh-kill-sess".into(),
        role: HostRole::Captain,
        subagent_role: None,
        model: None,
        system_prompt: "test".into(),
        initial_prompt: "hang during prompt".into(),
        working_dir: h.ws.repo_dir(),
        resume_from: None,
    })
    .await
    .unwrap();

    // Wait until session/prompt is actively in flight
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(HostEvent::Delta { session_id, text }) = rx.recv().await {
                if session_id == "dsh-kill-sess" && text == "in-flight" {
                    break;
                }
            }
        }
    })
    .await
    .expect("expected Delta confirming session/prompt is in flight");

    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }

    let mut saw_host_exited = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(150), rx.recv()).await {
            Ok(Ok(HostEvent::Failed {
                recoverable: false,
                error,
                ..
            })) => {
                panic!("unexpected non-recoverable HostEvent::Failed on SIGKILL: {error}");
            }
            Ok(Ok(HostEvent::HostExited { .. })) => {
                saw_host_exited = true;
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) => break,
            Err(_) => {
                if saw_host_exited {
                    break;
                }
            }
        }
    }
    assert!(
        saw_host_exited,
        "expected HostEvent::HostExited after SIGKILL during session/prompt"
    );
    assert!(!host.is_alive());
}
