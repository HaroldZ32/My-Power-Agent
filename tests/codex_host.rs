use agent_channel::admin::{serve_http_with_control, serve_unix_with_control};
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, HireAgentRequest, WorkerJob, WorkerOp, WorkerReply,
};
use agent_channel::memory::service::MemoryService;
use agent_channel::orchestrator::codex::CodexHost;
use agent_channel::orchestrator::exec::{has_live_pgid_member, ControlPlaneExecHook, ExecManager};
use agent_channel::orchestrator::host::{
    evaluate_tool_approval, DefaultHostFactory, HarnessHost, HeadlessFallback, HostConfig,
    HostError, HostEvent, HostExecutionMode, HostRole, LiveOrchestratorHooks, SessionSpec,
    SUBAGENT_STRIPPED_ENV_VARS,
};
use agent_channel::orchestrator::watchdog::WatchdogConfig;
use agent_channel::orchestrator::{
    HarnessKind, ManagedPaths, OrchestratorHooks, OrchestratorState, SubagentRole,
};
use agent_channel::store::{Error as StoreError, Store};
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::{broadcast, mpsc, watch, Mutex as AsyncMutex};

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
    non_tmp_data: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("mpa-cdx-{label}-{}-{seq:x}", std::process::id()));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();
        let base_data = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-codex-host");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&base_data)
            .unwrap();
        let non_tmp_data = base_data.join(format!(
            "d-{label}-{}-{nanos:x}-{seq:x}",
            std::process::id()
        ));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&non_tmp_data)
            .unwrap();
        Self { root, non_tmp_data }
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    fn memory_dir(&self) -> PathBuf {
        self.root.join("memory")
    }

    fn data_dir(&self) -> PathBuf {
        self.non_tmp_data.clone()
    }

    fn repo_dir(&self) -> PathBuf {
        self.root.join("repo")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
        let _ = fs::remove_dir_all(&self.non_tmp_data);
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
    fs::write(dir.join("README.md"), "# Codex Host Test Repo\n").unwrap();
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

struct CodexTestControlPlane {
    ws: TempWorkspace,
    cp: ControlPlaneHandle,
    hooks: Arc<LiveOrchestratorHooks>,
    event_bus: EventBus,
    shutdown_tx: watch::Sender<bool>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    admin_task: Option<tokio::task::JoinHandle<()>>,
    jobs_tx: Option<mpsc::Sender<WorkerJob>>,
}

impl CodexTestControlPlane {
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

        let exec_mgr = Arc::new(ExecManager::with_hook(Arc::new(ControlPlaneExecHook::new(
            cp.clone(),
        ))));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        cp.attach_exec_manager(exec_mgr);
        cp.start_runtime(shutdown_rx.clone());

        let sock_path = ws.state_dir().join("admin.sock");
        let uds_listener = UnixListener::bind(&sock_path).unwrap();
        let cp_uds = cp.clone();
        let eb_uds = event_bus.clone();
        let memory_uds = memory.clone();
        let shutdown_uds = shutdown_rx.clone();
        let admin_task = tokio::spawn(async move {
            let _ = serve_unix_with_control(
                uds_listener,
                memory_uds,
                Some(cp_uds),
                Some(eb_uds),
                shutdown_uds,
            )
            .await;
        });

        Self {
            ws,
            cp,
            hooks,
            event_bus,
            shutdown_tx,
            worker_thread: Some(worker_thread),
            admin_task: Some(admin_task),
            jobs_tx: Some(jobs_tx),
        }
    }

    async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.hooks.shutdown_runtime().await;
        if let Some(h) = self.admin_task.take() {
            h.abort();
            let _ = h.await;
        }
        self.jobs_tx.take();
        if let Some(th) = self.worker_thread.take() {
            let _ = th;
        }
    }
}

impl Drop for CodexTestControlPlane {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(h) = self.admin_task.take() {
            h.abort();
        }
        self.jobs_tx.take();
    }
}

fn find_node_bin() -> String {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("node");
            if cand.is_file() {
                return cand.display().to_string();
            }
        }
    }
    "node".to_owned()
}

fn build_mock_codex_script(node_bin: &str, log_dir: &Path) -> String {
    let log_dir_json = serde_json::to_string(&log_dir.display().to_string()).unwrap();
    format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");

const LOG_DIR = {log_dir_json};
fs.mkdirSync(LOG_DIR, {{ recursive: true }});
const args = process.argv.slice(2);
const role = process.env.MPA_ROLE || "unknown";
const mode = process.env.MOCK_CODEX_MODE || "normal";
const subcommand = args[0] || "";

const envFile = path.join(LOG_DIR, `env-${{role}}-${{process.pid}}.json`);
fs.writeFileSync(envFile, JSON.stringify({{
  args,
  codexHome: process.env.CODEX_HOME || null,
  env: process.env,
}}, null, 2));

if (subcommand === "app-server") {{
  if (mode === "app_server_fail") {{
    process.stderr.write("mock app-server unavailable\n");
    process.exit(1);
  }}

  const rpcLog = path.join(LOG_DIR, `rpc-${{role}}-${{process.pid}}.jsonl`);
  const record = (dir, obj) => {{
    fs.appendFileSync(rpcLog, JSON.stringify({{ dir, obj }}) + "\n");
  }};
  const send = (obj) => {{
    record("out", obj);
    process.stdout.write(JSON.stringify(obj) + "\n");
  }};

  let threadSeq = 0;
  let turnSeq = 0;
  const threads = new Map();
  let initializedDone = false;

  const rl = readline.createInterface({{ input: process.stdin, crlfDelay: Infinity }});
  rl.on("line", (line) => {{
    const trimmed = line.trim();
    if (!trimmed) return;
    let msg;
    try {{ msg = JSON.parse(trimmed); }} catch {{ return; }}
    record("in", msg);

    if (msg.method && msg.id === undefined) {{
      if (msg.method === "initialized" && mode === "exit_after_init") {{
        setTimeout(() => process.exit(42), 30);
      }}
      return;
    }}

    if (msg.id !== undefined && !msg.method) {{
      // Response to our ServerRequest
      fs.appendFileSync(path.join(LOG_DIR, `server-req-replies-${{role}}.jsonl`), JSON.stringify(msg) + "\n");
      return;
    }}

    const id = msg.id;
    const method = msg.method;
    const params = msg.params || {{}};

    if (method === "initialize") {{
      initializedDone = true;
      // Intentionally omit "jsonrpc": "2.0" like Codex 0.172.0!
      send({{
        id,
        result: {{
          userAgent: "codex-cli/0.172.0",
          codexHome: process.env.CODEX_HOME || "",
          platformFamily: "unix",
          platformOs: "linux",
        }},
      }});
      return;
    }}

    if (method === "thread/start") {{
      threadSeq += 1;
      const tid = `th-${{role}}-${{threadSeq}}`;
      threads.set(tid, {{ sandbox: params.sandbox, cwd: params.cwd, model: params.model || null }});
      send({{
        id,
        result: {{
          thread: {{ id: tid }},
          cwd: params.cwd || process.cwd(),
          approvalPolicy: params.approvalPolicy || "never",
          sandbox: params.sandbox || "read-only",
        }},
      }});
      send({{
        method: "thread/started",
        params: {{ thread: {{ id: tid }} }},
      }});
      return;
    }}

    if (method === "thread/resume") {{
      const tid = params.threadId || `th-${{role}}-resumed`;
      threads.set(tid, {{ sandbox: params.sandbox, cwd: params.cwd, resumed: true }});
      send({{
        id,
        result: {{
          thread: {{ id: tid }},
          cwd: params.cwd || process.cwd(),
          approvalPolicy: params.approvalPolicy || "never",
          sandbox: params.sandbox || "read-only",
        }},
      }});
      return;
    }}

    if (method === "turn/start") {{
      const tid = params.threadId;
      turnSeq += 1;
      const turnId = `turn-${{turnSeq}}`;
      send({{
        id,
        result: {{
          turn: {{ id: turnId, status: "inProgress" }},
        }},
      }});
      send({{
        method: "turn/started",
        params: {{ threadId: tid, turn: {{ id: turnId, status: "inProgress" }} }},
      }});

      const text = (params.input && params.input[0] && params.input[0].text) || "";
      if (text.includes("[HANG_FOR_CANCEL]")) {{
        send({{
          method: "item/agentMessage/delta",
          params: {{ threadId: tid, turnId, itemId: "item-1", delta: "working..." }},
        }});
        return;
      }}

      if (text.includes("[PROBE_APPROVALS]")) {{
        send({{ id: `srv-cmd-${{turnSeq}}`, method: "item/commandExecution/requestApproval", params: {{ threadId: tid, turnId, itemId: "c1", kind: "command", command: "ls" }} }});
        send({{ id: `srv-fc-${{turnSeq}}`, method: "item/fileChange/requestApproval", params: {{ threadId: tid, turnId, itemId: "f1" }} }});
        send({{ id: `srv-elicit-${{turnSeq}}`, method: "mcpServer/elicitation/request", params: {{ threadId: tid, turnId, serverName: "x", mode: "form", message: "hi" }} }});
        send({{ id: `srv-perm-${{turnSeq}}`, method: "item/permissions/requestApproval", params: {{ threadId: tid, turnId, itemId: "p1", permissions: {{}} }} }});
        send({{ id: `srv-uinput-${{turnSeq}}`, method: "item/tool/requestUserInput", params: {{ threadId: tid, turnId, itemId: "u1", questions: [] }} }});
        send({{ id: `srv-tool-${{turnSeq}}`, method: "item/tool/call", params: {{ threadId: tid, turnId, callId: "t1", tool: "custom", arguments: {{}} }} }});
        send({{ id: `srv-lexec-${{turnSeq}}`, method: "execCommandApproval", params: {{ conversationId: tid, callId: "le1" }} }});
        send({{ id: `srv-lpatch-${{turnSeq}}`, method: "applyPatchApproval", params: {{ conversationId: tid, callId: "lp1" }} }});
        send({{ id: `srv-unk-${{turnSeq}}`, method: "custom/unknownRequest", params: {{ threadId: tid }} }});
      }}

      send({{
        method: "item/started",
        params: {{
          threadId: tid,
          turnId,
          startedAtMs: Date.now(),
          item: {{
            type: "mcpToolCall",
            id: "item-tool-1",
            server: role === "captain" ? "agent_channel" : "mpa_exec",
            tool: role === "captain" ? "inbox" : "bash_start",
            status: "inProgress",
          }},
        }},
      }});
      send({{
        method: "item/reasoning/textDelta",
        params: {{ threadId: tid, turnId, itemId: "r1", delta: "thinking" }},
      }});
      send({{
        method: "item/agentMessage/delta",
        params: {{ threadId: tid, turnId, itemId: "m1", delta: `reply[${{role}}:${{tid}}]: ${{text}}` }},
      }});
      setTimeout(() => {{
        send({{
          method: "turn/completed",
          params: {{
            threadId: tid,
            turn: {{ id: turnId, status: "completed" }},
          }},
        }});
      }}, 40);
      return;
    }}

    if (method === "turn/interrupt") {{
      send({{ id, result: {{}} }});
      setTimeout(() => {{
        send({{
          method: "turn/completed",
          params: {{
            threadId: params.threadId,
            turn: {{ id: params.turnId, status: "interrupted" }},
          }},
        }}, 20);
      }});
      return;
    }}

    send({{ id, error: {{ code: -32601, message: `unknown method ${{method}}` }} }});
  }});
  return;
}}

if (subcommand === "exec") {{
  const isResume = args[1] === "resume";
  fs.appendFileSync(path.join(LOG_DIR, `exec-args-${{role}}.jsonl`), JSON.stringify(args) + "\n");
  const tid = isResume ? (args.find((a) => a.startsWith("hl-thread-")) || "hl-thread-1") : `hl-thread-${{process.pid}}`;
  process.stdout.write(JSON.stringify({{ type: "thread.started", thread_id: tid }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "turn.started" }}) + "\n");
  process.stdout.write(JSON.stringify({{
    type: "item.completed",
    item: {{ id: "m1", type: "agent_message", text: `headless:${{isResume ? "resumed" : "new"}}:${{tid}}` }},
  }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "turn.completed", usage: {{ input_tokens: 1, output_tokens: 1 }} }}) + "\n");
  process.exit(0);
}}

process.stderr.write(`unexpected codex subcommand: ${{args.join(" ")}}\n`);
process.exit(2);
"#,
    )
}

#[tokio::test]
async fn codex_host_capabilities_and_isolated_non_tmp_codex_home_and_config_toml() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = CodexTestControlPlane::start("cap-cfg").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_bin_dir = cp.ws.root.join("bin");
    let fake_codex = fake_bin_dir.join("codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &mock_log_dir),
    );

    let src_home = cp.ws.root.join("source-codex-home");
    fs::create_dir_all(&src_home).unwrap();
    fs::write(
        src_home.join("auth.json"),
        r#"{"tokens":{"access_token":"tok-123"}}"#,
    )
    .unwrap();

    // Poison ~/.codex (pointing HOME to isolated fake home) to ensure CodexHost never mutates it
    let fake_user_home = cp.ws.root.join("fake-user-home");
    fs::create_dir_all(fake_user_home.join(".codex")).unwrap();
    fs::write(
        fake_user_home.join(".codex/auth.json"),
        "SHOULD_NOT_BE_READ",
    )
    .unwrap();

    env.set("HOME", &fake_user_home.display().to_string());
    env.set("MPA_CODEX_SOURCE_HOME", &src_home.display().to_string());
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());

    cp.cp.spawn_agent("1", "CodexCap").await.unwrap();
    cp.cp
        .create_project("proj-codex", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce_val = cp
        .cp
        .mint_session_nonce("1", "proj-codex", "captain", HarnessKind::Codex, 60_000)
        .await
        .unwrap();
    let nonce = nonce_val["nonce"].as_str().unwrap().to_owned();

    let cap_host = CodexHost::new(HostRole::Captain);
    assert_eq!(cap_host.kind(), HarnessKind::Codex);
    let caps = cap_host.capabilities();
    assert!(caps.implemented);
    assert!(caps.supports_multiplexing);
    assert!(caps.supports_resume);
    assert!(caps.supports_headless_fallback);

    let mut channel_env = BTreeMap::new();
    channel_env.insert("AGENT_CHANNEL_ID".into(), "1".into());
    channel_env.insert("AGENT_CHANNEL_TOKEN".into(), "secret-chan-tok".into());
    channel_env.insert(
        "AGENT_CHANNEL_STATE_DIR".into(),
        cp.ws.state_dir().display().to_string(),
    );
    channel_env.insert("MPA_SESSION_NONCE".into(), nonce.clone());

    let abs_mcp = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel");
    let mcp_bin = if abs_mcp.is_file() {
        abs_mcp
    } else {
        PathBuf::from("agent-channel")
    };

    let cap_cfg = HostConfig {
        effort: Some("high".into()),
        sub_effort: Some("medium".into()),
        harness: HarnessKind::Codex,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-codex".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: Some("gpt-5".into()),
        source_ref: None,
        sub_model: Some("gpt-5-mini".into()),
        session_nonce: Some(nonce),
        daemon_api_base: None,
        admin_socket: Some(cp.ws.state_dir().join("admin.sock")),
        admin_token: Some("test-admin-token".into()),
        mcp_bin: mcp_bin.clone(),
        exec_socket: None,
        excerpt_only: false,
        channel_env,
    };

    let cap_start = cap_host.start_host(&cap_cfg).await.unwrap();
    assert_eq!(cap_start.mode, HostExecutionMode::Multiplexed);
    assert!(cap_host.is_alive());

    let cap_home = cap_host.isolated_codex_home().unwrap();
    let expected_cap_home = cp
        .ws
        .data_dir()
        .join("runtime")
        .join("codex")
        .join("1")
        .join("captain");
    assert_eq!(cap_home, expected_cap_home);
    assert!(!cap_home.starts_with("/tmp"));
    assert!(!cap_home.starts_with(std::env::temp_dir()));
    assert!(!cap_home.starts_with(fake_user_home.join(".codex")));
    assert_eq!(
        fs::metadata(&cap_home).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let copied_auth = cap_home.join("auth.json");
    assert!(copied_auth.is_file());
    assert_eq!(
        fs::metadata(&copied_auth).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::read_to_string(&copied_auth)
        .unwrap()
        .contains("tok-123"));
    assert_eq!(
        fs::read_to_string(fake_user_home.join(".codex/auth.json")).unwrap(),
        "SHOULD_NOT_BE_READ"
    );

    let cap_toml_path = cap_host.config_toml_path().unwrap();
    assert_eq!(
        fs::metadata(&cap_toml_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let cap_toml = fs::read_to_string(&cap_toml_path).unwrap();
    assert!(cap_toml.contains(r#"model_reasoning_effort = "high""#));
    assert!(cap_toml.contains("approval_policy = \"never\""));
    assert!(cap_toml.contains("sandbox_mode = \"read-only\""));
    assert!(cap_toml.contains("shell_tool = false"));
    assert!(cap_toml.contains("view_image = false"));
    assert!(cap_toml.contains("[mcp_servers.agent_channel]"));
    assert!(cap_toml.contains("default_tools_approval_mode = \"approve\""));
    assert!(cap_toml.contains("AGENT_CHANNEL_TOKEN = \"secret-chan-tok\""));
    assert!(!cap_toml.contains("MPA_SESSION_NONCE"));
    assert!(!cap_toml.contains("[mcp_servers.mpa_exec]"));
    assert!(!cap_toml.contains("[mcp_servers.mpa_read]"));

    cap_host.stop_host().await.unwrap();

    // Remove source auth.json and verify stale target auth.json is removed on restart
    fs::remove_file(src_home.join("auth.json")).unwrap();
    let nonce2 = cp
        .cp
        .mint_session_nonce("1", "proj-codex", "captain", HarnessKind::Codex, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut cap_cfg2 = cap_cfg.clone();
    cap_cfg2.session_nonce = Some(nonce2);
    cap_cfg2.effort = None;
    cap_host.start_host(&cap_cfg2).await.unwrap();
    assert!(!fs::read_to_string(&cap_toml_path)
        .unwrap()
        .contains("model_reasoning_effort"));
    assert!(!copied_auth.exists());
    cap_host.stop_host().await.unwrap();

    // Subagent config.toml check
    let sub_host = CodexHost::new(HostRole::Subagent);
    let sub_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-codex".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: Some("gpt-5-mini".into()),
        source_ref: None,
        sub_model: Some("gpt-5-mini".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin,
        exec_socket: Some(cp.ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    sub_host.start_host(&sub_cfg).await.unwrap();
    let sub_toml = fs::read_to_string(sub_host.config_toml_path().unwrap()).unwrap();
    assert!(sub_toml.contains("[mcp_servers.mpa_exec]"));
    assert!(sub_toml.contains("exec-mcp"));
    assert!(sub_toml.contains("[mcp_servers.mpa_read]"));
    assert!(sub_toml.contains("fs-read-mcp"));
    assert!(sub_toml.contains("MPA_EXEC_DEFAULT_CWD"));
    assert!(sub_toml.contains("model_reasoning_effort = \"low\""));
    assert!(sub_toml.contains("default_tools_approval_mode = \"approve\""));
    assert!(sub_toml.contains("MPA_EXEC_OWNER_AGENT_ID = \"1\""));
    assert!(sub_toml.contains("MPA_EXEC_PROJECT_NAME = \"proj-codex\""));
    assert!(sub_toml.contains("MPA_EXEC_SOCKET"));
    assert!(!sub_toml.contains("AGENT_CHANNEL_"));
    assert!(!sub_toml.contains("MPA_SESSION_NONCE"));
    assert!(!sub_toml.contains("agent_channel"));
    sub_host.stop_host().await.unwrap();

    let mut explicit = sub_cfg;
    explicit.effort = cap_cfg.effort;
    explicit.sub_effort = cap_cfg.sub_effort;
    sub_host.start_host(&explicit).await.unwrap();
    let config = fs::read_to_string(sub_host.config_toml_path().unwrap()).unwrap();
    assert!(config.contains(r#"model_reasoning_effort = "medium""#));
    sub_host.stop_host().await.unwrap();
    cp.shutdown().await;
}

#[tokio::test]
async fn codex_host_app_server_multiplexed_captain_subagent_approvals_resume_cancel_and_clean_stop()
{
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = CodexTestControlPlane::start("multiplex").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_bin_dir = cp.ws.root.join("bin");
    let fake_codex = fake_bin_dir.join("codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &mock_log_dir),
    );

    let cur_path = std::env::var("PATH").unwrap_or_default();
    env.set("PATH", &format!("{}:{cur_path}", fake_bin_dir.display()));
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.remove("MPA_FORCE_HEADLESS");
    env.remove("MPA_HOST_MODE");

    cp.cp.spawn_agent("1", "CodexLead").await.unwrap();
    cp.cp
        .create_project("proj-mx", &cp.ws.repo_dir(), false)
        .await
        .unwrap();

    let hired = cp
        .cp
        .hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-mx".into(),
            harness: HarnessKind::Codex,
            is_leader: true,
            role: "leader".into(),
            model: Some("gpt-5".into()),
            sub_model: Some("gpt-5-mini".into()),
        })
        .await
        .unwrap();

    assert!(cp.hooks.is_host_running("1"));
    assert!(cp.hooks.is_subagent_host_running("1"));
    let cap_handle = cp.hooks.registry().captain_host("1").unwrap();
    let sub_handle = cp.hooks.registry().subagent_host("1").unwrap();
    let cap_pid = cap_handle.pid().unwrap();
    let sub_pid = sub_handle.pid().unwrap();

    // Single-use nonce consumed by CodexHost::start_host cannot be replayed via HTTP/UDS
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (http_stop_tx, http_stop_rx) = watch::channel(false);
    let cp_http = cp.cp.clone();
    let eb_http = cp.event_bus.clone();
    let mem_http = cp.cp.memory().clone();
    let http_task = tokio::spawn(async move {
        let _ = serve_http_with_control(
            listener,
            mem_http,
            "test-admin-token".into(),
            "test",
            Some(cp_http),
            Some(eb_http),
            http_stop_rx,
        )
        .await;
    });
    let replay_resp = reqwest::Client::new()
        .post(format!("http://{addr}/api/v1/orchestrator/sessions/verify"))
        .bearer_auth("test-admin-token")
        .json(&json!({
            "nonce": hired.session_nonce,
            "agent_id": "1",
            "project_name": "proj-mx",
            "role": "captain",
            "harness": "codex",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status().as_u16(), 400);
    let _ = http_stop_tx.send(true);
    let _ = http_task.await;

    // Wait for initial Captain hire turn completion & verify AgentLogStore recorded events
    let mut cap_rx = cap_handle.host.subscribe_events();
    let wait_cap_idle = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let st = cp.cp.get_agent("1").await.unwrap();
            if st.lifecycle_status == "idle" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await;
    assert!(wait_cap_idle.is_ok(), "captain did not settle to idle");

    // Drain events from the initial hire turn before probing [PROBE_APPROVALS]
    while cap_rx.try_recv().is_ok() {}

    // Deliver a Captain wakeup prompt with [PROBE_APPROVALS] to exercise all ServerRequest approvals
    let cap_sid = cp
        .hooks
        .registry()
        .slot_state("1")
        .unwrap()
        .captain_session_id
        .unwrap();
    cap_handle
        .host
        .send_prompt(&cap_sid, "[PROBE_APPROVALS] check repo")
        .await
        .unwrap();
    let mut saw_completed = false;
    let mut saw_delta = false;
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(ev) = cap_rx.recv().await {
            match ev {
                HostEvent::Delta { session_id, text }
                    if session_id == cap_sid && text.contains("[PROBE_APPROVALS]") =>
                {
                    saw_delta = true;
                }
                HostEvent::Completed {
                    session_id, output, ..
                } if session_id == cap_sid
                    && (saw_delta || output.contains("[PROBE_APPROVALS]")) =>
                {
                    saw_completed = true;
                    break;
                }
                _ => {}
            }
        }
    })
    .await;
    assert!(saw_delta && saw_completed);

    let logs = cp.hooks.read_agent_logs("1", 100).unwrap();
    assert!(logs.iter().any(|l| l.contains("turn completed")));

    // Multiplex concurrent Reader + Worker subagent sessions on the single Subagent CodexHost
    let mut sub_rx = sub_handle.host.subscribe_events();
    let reader_info = sub_handle
        .host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "sub-reader-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "reader".into(),
            initial_prompt: "[PROBE_APPROVALS] read files".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    let worker_info = sub_handle
        .host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "sub-worker-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Worker),
            model: None,
            system_prompt: "worker".into(),
            initial_prompt: "[PROBE_APPROVALS] edit files".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert!(reader_info.external_session_id.is_some());
    assert!(worker_info.external_session_id.is_some());

    let mut done_subs = BTreeSet::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while done_subs.len() < 2 {
            if let Ok(HostEvent::Completed { session_id, .. }) = sub_rx.recv().await {
                done_subs.insert(session_id);
            }
        }
    })
    .await;
    assert!(done_subs.contains("sub-reader-1"));
    assert!(done_subs.contains("sub-worker-1"));

    // Verify deterministic ServerRequest responses for Captain & Subagent (Reader vs Worker)
    let cap_replies =
        fs::read_to_string(mock_log_dir.join("server-req-replies-captain.jsonl")).unwrap();
    let cap_reply_vals: Vec<Value> = cap_replies
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-cmd-"))
        && v["result"]["decision"] == "decline"));
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-fc-"))
        && v["result"]["decision"] == "decline"));
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-elicit-"))
        && v["result"]["action"] == "decline"));
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-perm-"))
        && v["result"]["scope"] == "turn"));
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-uinput-"))
        && v.get("result").is_none()
        && v["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("unavailable"))));
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-tool-"))
        && v["result"]["success"] == false));
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-lpatch-"))
        && v["result"]["decision"]["denied"]["rejection"].is_string()));
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-unk-"))
        && v["error"]["code"] == -32601));

    let sub_replies =
        fs::read_to_string(mock_log_dir.join("server-req-replies-subagent.jsonl")).unwrap();
    let sub_reply_vals: Vec<Value> = sub_replies
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // Both reader and worker decline commandExecution
    let cmd_decisions: Vec<&str> = sub_reply_vals
        .iter()
        .filter(|v| v["id"].as_str().is_some_and(|s| s.starts_with("srv-cmd-")))
        .filter_map(|v| v["result"]["decision"].as_str())
        .collect();
    assert_eq!(cmd_decisions, vec!["decline", "decline"]);
    // Reader declines fileChange, Worker accepts fileChange
    let fc_decisions: BTreeSet<&str> = sub_reply_vals
        .iter()
        .filter(|v| v["id"].as_str().is_some_and(|s| s.starts_with("srv-fc-")))
        .filter_map(|v| v["result"]["decision"].as_str())
        .collect();
    assert!(fc_decisions.contains("decline"));
    assert!(fc_decisions.contains("accept"));
    // Legacy applyPatchApproval accepted for Worker, denied for Reader
    assert!(sub_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-lpatch-"))
        && v["result"]["decision"] == "approved"));
    assert!(sub_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("srv-lpatch-"))
        && v["result"]["decision"]["denied"].is_object()));

    // Verify wire protocol handshake: {"method":"initialized"} (not notifications/initialized) + text_elements: []
    let cap_rpc =
        fs::read_to_string(mock_log_dir.join(format!("rpc-captain-{cap_pid}.jsonl"))).unwrap();
    assert!(cap_rpc.contains("\"method\":\"initialized\""));
    assert!(!cap_rpc.contains("notifications/initialized"));
    assert!(cap_rpc.contains("\"text_elements\":[]"));

    // Test thread/resume + cancel_session (turn/interrupt suppresses turn/completed)
    sub_handle
        .host
        .resume_session("sub-worker-1", None, "[HANG_FOR_CANCEL] long task")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    sub_handle
        .host
        .cancel_session("sub-worker-1")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    while let Ok(ev) = sub_rx.try_recv() {
        if let HostEvent::Completed { session_id, .. } | HostEvent::Failed { session_id, .. } = ev {
            assert_ne!(
                session_id, "sub-worker-1",
                "cancelled session must suppress turn/completed"
            );
        }
    }
    let sub_rpc =
        fs::read_to_string(mock_log_dir.join(format!("rpc-subagent-{sub_pid}.jsonl"))).unwrap();
    assert!(sub_rpc.contains("\"method\":\"thread/resume\""));
    assert!(sub_rpc.contains("\"method\":\"turn/interrupt\""));

    // Intentional stop suppresses HostExited and reaps PGIDs
    cap_handle.host.stop_host().await.unwrap();
    sub_handle.host.stop_host().await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    while let Ok(ev) = cap_rx.try_recv() {
        assert!(!matches!(ev, HostEvent::HostExited { .. }));
    }
    while let Ok(ev) = sub_rx.try_recv() {
        assert!(!matches!(ev, HostEvent::HostExited { .. }));
    }
    assert!(!has_live_pgid_member(cap_pid as i32));
    assert!(!has_live_pgid_member(sub_pid as i32));

    cp.shutdown().await;
}

#[tokio::test]
async fn codex_host_subagent_os_credential_strip_and_exec_mcp_config() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("sub-strip");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = ws.root.join("mock-logs");
    let fake_codex = ws.root.join("bin/codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &mock_log_dir),
    );
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());

    // Poison parent env with ALL 8 SUBAGENT_STRIPPED_ENV_VARS
    for key in SUBAGENT_STRIPPED_ENV_VARS {
        env.set(key, &format!("POISON_{key}"));
    }

    let sub_host = CodexHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "7".into(),
        project: "proj-strip".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("gpt-5-mini".into()),
        source_ref: None,
        sub_model: Some("gpt-5-mini".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = sub_host.start_host(&cfg).await.unwrap();
    let pid = info.pid.unwrap();
    let dumped: Value = serde_json::from_str(
        &fs::read_to_string(mock_log_dir.join(format!("env-subagent-{pid}.json"))).unwrap(),
    )
    .unwrap();
    let child_env = dumped["env"].as_object().unwrap();
    for key in SUBAGENT_STRIPPED_ENV_VARS {
        assert!(
            !child_env.contains_key(*key),
            "subagent codex child leaked stripped env var {key}"
        );
    }
    assert_eq!(child_env["MPA_EXEC_OWNER_AGENT_ID"], "7");
    assert_eq!(child_env["MPA_EXEC_PROJECT_NAME"], "proj-strip");
    assert_eq!(
        child_env["MPA_EXEC_SOCKET"],
        ws.state_dir().join("exec.sock").display().to_string()
    );

    let toml_text = fs::read_to_string(sub_host.config_toml_path().unwrap()).unwrap();
    assert!(toml_text.contains("[mcp_servers.mpa_exec]"));
    assert!(!toml_text.contains("[mcp_servers.agent_channel]"));
    for key in SUBAGENT_STRIPPED_ENV_VARS {
        assert!(!toml_text.contains(key));
    }

    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn codex_host_forged_and_missing_nonce_fail_closed() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = CodexTestControlPlane::start("bad-nonce").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let fake_codex = cp.ws.root.join("bin/codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &cp.ws.root.join("mock-logs")),
    );
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    cp.cp.spawn_agent("1", "Cap").await.unwrap();
    cp.cp
        .create_project("proj-nonce", &cp.ws.repo_dir(), false)
        .await
        .unwrap();

    let host = CodexHost::new(HostRole::Captain);
    let base_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-nonce".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: Some(cp.ws.state_dir().join("admin.sock")),
        admin_token: Some("test-admin-token".into()),
        mcp_bin: PathBuf::from("agent-channel"),
        exec_socket: None,
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    // Missing nonce fails closed even under MPA_FORCE_HEADLESS=1
    let res_missing = host.start_host(&base_cfg).await;
    assert!(matches!(res_missing, Err(HostError::SpawnFailed(_))));
    assert!(!host.is_alive());

    // Forged nonce fails closed
    let mut forged_cfg = base_cfg.clone();
    forged_cfg.session_nonce = Some("forged-invalid-nonce-999".into());
    let res_forged = host.start_host(&forged_cfg).await;
    assert!(matches!(res_forged, Err(HostError::SpawnFailed(_))));
    assert!(!host.is_alive());

    cp.shutdown().await;
}

#[tokio::test]
async fn codex_host_unexpected_exit_emits_host_exited() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("exit-42");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let fake_codex = ws.root.join("bin/codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &ws.root.join("mock-logs")),
    );
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.set("MOCK_CODEX_MODE", "exit_after_init");

    let host = CodexHost::new(HostRole::Subagent);
    let mut rx = host.subscribe_events();

    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "3".into(),
        project: "proj-exit".into(),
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
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    host.start_host(&cfg).await.unwrap();

    let ev = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match rx.recv().await {
                Ok(e @ HostEvent::HostExited { .. }) => return e,
                Ok(_) => continue,
                Err(e) => panic!("event recv error: {e}"),
            }
        }
    })
    .await
    .unwrap();

    match ev {
        HostEvent::HostExited { code, .. } => assert_eq!(code, Some(42)),
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(!host.is_alive());
}

#[tokio::test]
async fn codex_host_headless_fallback_exec_and_exec_resume() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = CodexTestControlPlane::start("headless").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_codex = cp.ws.root.join("bin/codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &mock_log_dir),
    );
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    // Force app-server to return Unavailable so CodexHost degrades cleanly to HeadlessFallback
    env.set("MOCK_CODEX_MODE", "app_server_fail");

    for key in SUBAGENT_STRIPPED_ENV_VARS {
        env.set(key, &format!("POISON_{key}"));
    }

    let sub_host = CodexHost::new(HostRole::Subagent);
    let mut sub_rx = sub_host.subscribe_events();
    let sub_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "4".into(),
        project: "proj-hl".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: Some("gpt-5-mini".into()),
        source_ref: None,
        sub_model: Some("gpt-5-mini".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(cp.ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = sub_host.start_host(&sub_cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);
    assert!(sub_host.hooks_json_path().unwrap().is_file());
    assert!(sub_host.runtime_state_path().unwrap().is_file());

    sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "hl-w1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Worker),
            model: None,
            system_prompt: "worker sys".into(),
            initial_prompt: "do headless work".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();

    let first_out = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(HostEvent::Completed {
                session_id, output, ..
            }) = sub_rx.recv().await
            {
                if session_id == "hl-w1" {
                    return output;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(first_out.contains("thread.started"));

    // Now resume_session should invoke `codex exec resume ... hl-thread-<pid>`
    sub_host
        .resume_session("hl-w1", None, "continue work")
        .await
        .unwrap();
    let second_out = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(HostEvent::Completed {
                session_id, output, ..
            }) = sub_rx.recv().await
            {
                if session_id == "hl-w1" {
                    return output;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(second_out.contains("headless:resumed:hl-thread-"));

    let exec_args = fs::read_to_string(mock_log_dir.join("exec-args-subagent.jsonl")).unwrap();
    let lines: Vec<Value> = exec_args
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    let first_args = lines[0].as_array().unwrap();
    assert_eq!(first_args[0], "exec");
    assert!(first_args
        .iter()
        .any(|v| v == "--dangerously-bypass-hook-trust"));
    assert!(first_args.iter().any(|v| v == "workspace-write"));
    assert!(first_args.iter().any(|v| v == "features.shell_tool=false"));

    let second_args = lines[1].as_array().unwrap();
    assert_eq!(second_args[0], "exec");
    assert_eq!(second_args[1], "resume");
    assert!(second_args
        .iter()
        .any(|v| v == "--dangerously-bypass-hook-trust"));
    assert!(second_args
        .iter()
        .any(|v| v.as_str().is_some_and(|s| s.starts_with("hl-thread-"))));

    // Verify zero stripped env vars leaked into headless exec child
    for entry in fs::read_dir(&mock_log_dir).unwrap() {
        let p = entry.unwrap().path();
        if p.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("env-subagent-"))
        {
            let dumped: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
            let child_env = dumped["env"].as_object().unwrap();
            for key in SUBAGENT_STRIPPED_ENV_VARS {
                assert!(!child_env.contains_key(*key));
            }
        }
    }

    // Also test MPA_FORCE_HEADLESS=1 for Captain with valid nonce
    env.set("MPA_FORCE_HEADLESS", "1");
    env.remove("MOCK_CODEX_MODE");
    cp.cp.spawn_agent("5", "HlCap").await.unwrap();
    cp.cp
        .create_project("proj-hl", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce("5", "proj-hl", "captain", HarnessKind::Codex, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();
    let cap_host = CodexHost::new(HostRole::Captain);
    let cap_info = cap_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Codex,
            role: HostRole::Captain,
            agent_id: "5".into(),
            project: "proj-hl".into(),
            working_dir: cp.ws.repo_dir(),
            state_dir: cp.ws.state_dir(),
            data_dir: cp.ws.data_dir(),
            model: None,
            source_ref: None,
            sub_model: None,
            session_nonce: Some(nonce),
            daemon_api_base: None,
            admin_socket: Some(cp.ws.state_dir().join("admin.sock")),
            admin_token: Some("test-admin-token".into()),
            mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
            exec_socket: None,
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(cap_info.mode, HostExecutionMode::HeadlessFallback);
    cap_host.stop_host().await.unwrap();
    sub_host.stop_host().await.unwrap();
    cp.shutdown().await;
}

#[tokio::test]
async fn codex_plugin_three_state_hooks_and_daily_zero_impact_node_tests() {
    let _env_lock = ENV_LOCK.lock().await;
    let cp = CodexTestControlPlane::start("plugin-hooks").await;
    init_git_repo(&cp.ws.repo_dir());

    let plugin_dir = manifest_dir().join("plugins/codex");
    let pjson: Value = serde_json::from_str(
        &fs::read_to_string(plugin_dir.join(".codex-plugin/plugin.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(pjson["name"], "agent-channel");
    assert_eq!(pjson["requires_local_executor"], true);
    assert_eq!(pjson["hooks"], "./hooks.json");

    let mcp_json: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(
        mcp_json["mcpServers"]["agent_channel"]["command"],
        "agent-channel"
    );

    let cfg_ex = fs::read_to_string(plugin_dir.join("config.toml.example")).unwrap();
    assert!(cfg_ex.contains("default_tools_approval_mode = \"approve\""));

    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join("hooks.json")).unwrap()).unwrap();
    assert!(hooks_json["hooks"]["SessionStart"].is_array());
    assert!(hooks_json["hooks"]["PreToolUse"].is_array());

    cp.cp.spawn_agent("1", "HookAgent").await.unwrap();
    cp.cp
        .create_project("proj-hook", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce("1", "proj-hook", "captain", HarnessKind::Codex, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();

    let hook_mjs = plugin_dir.join("hooks/mpa-hook.mjs");
    let node_test_script = cp.ws.root.join("run-hook-tests.mjs");
    let script_body = format!(
        r#"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import {{ pathToFileURL }} from "node:url";

const mod = await import({hook_url});
const root = {root_json};
const adminSock = {sock_json};
const validNonce = {nonce_json};

// 1. Daily mode: no nonce, no .mpa-runtime-state.json, even if MPA_ROLE=captain is spoofed
const dailyHome = path.join(root, "daily-home");
fs.mkdirSync(dailyHome, {{ recursive: true }});
const dailyRes = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", tool_name: "Bash" }},
  {{ env: {{ CODEX_HOME: dailyHome, MPA_ROLE: "captain", MPA_SUBAGENT_ROLE: "reader" }} }}
);
assert.deepEqual(dailyRes, {{}});

// 2. Nonce mode: verifies single-use nonce once via UDS and caches digest for subsequent PreToolUse
const capNonceHome = path.join(root, "cap-nonce-home");
fs.mkdirSync(capNonceHome, {{ recursive: true }});
const capEnv = {{
  CODEX_HOME: capNonceHome,
  MPA_SESSION_NONCE: validNonce,
  MPA_ADMIN_SOCKET: adminSock,
  MPA_ADMIN_TOKEN: "test-admin-token",
  AGENT_CHANNEL_ID: "1",
  MPA_PROJECT_NAME: "proj-hook",
}};
const ssOut = await mod.handleHookInput({{ hook_event_name: "SessionStart" }}, {{ env: capEnv }});
assert.equal(ssOut.hookSpecificOutput.hookEventName, "SessionStart");
assert.ok(ssOut.hookSpecificOutput.additionalContext.includes("project_plan"));

for (const denied of ["Bash", "shell_command", "local_shell", "apply_patch", "read_file", "mcp__mpa_exec__bash_start"]) {{
  const res = await mod.handleHookInput({{ hook_event_name: "PreToolUse", tool_name: denied }}, {{ env: capEnv }});
  assert.equal(res.hookSpecificOutput.permissionDecision, "deny", `captain must deny ${{denied}}`);
  assert.ok(res.hookSpecificOutput.permissionDecisionReason.length > 0);
}}
for (const allowed of ["mcp__agent_channel__send", "mcp__mpa_subagent__subagent_spawn", "mcp__agent_channel__repo_git_status"]) {{
  const res = await mod.handleHookInput({{ hook_event_name: "PreToolUse", tool_name: allowed }}, {{ env: capEnv }});
  assert.equal(res.hookSpecificOutput.permissionDecision, "allow", `captain must allow ${{allowed}}`);
}}

// 3. Forged/replayed nonce in fresh CODEX_HOME must fail closed (deny with non-empty reason, never ask)
const badHome = path.join(root, "bad-nonce-home");
fs.mkdirSync(badHome, {{ recursive: true }});
const badRes = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", tool_name: "mcp__agent_channel__send" }},
  {{ env: {{ CODEX_HOME: badHome, MPA_SESSION_NONCE: validNonce, MPA_ADMIN_SOCKET: adminSock, MPA_ADMIN_TOKEN: "test-admin-token", AGENT_CHANNEL_ID: "1" }} }}
);
assert.equal(badRes.hookSpecificOutput.permissionDecision, "deny");
assert.ok(badRes.hookSpecificOutput.permissionDecisionReason.length > 0);

const forgedRes = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", tool_name: "read_file" }},
  {{ env: {{ CODEX_HOME: badHome, MPA_SESSION_NONCE: "forged-123", MPA_ADMIN_SOCKET: adminSock }} }}
);
assert.equal(forgedRes.hookSpecificOutput.permissionDecision, "deny");
assert.ok(forgedRes.hookSpecificOutput.permissionDecisionReason.length > 0);

const memberHome = path.join(root, "member-runtime");
fs.mkdirSync(memberHome, {{recursive:true}});
fs.writeFileSync(path.join(memberHome,".mpa-runtime-state.json"),JSON.stringify({{
  version:1, verified:true, harness:"codex", codex_home:memberHome, role:"captain", native_member:true,
}}));
for (const name of ["apply_patch", "write_file", "bash", "run_command", "invoke_subagent"]) {{
  const result = await mod.handleHookInput({{ hook_event_name:"PreToolUse", tool_name:name }}, {{env:{{ CODEX_HOME:memberHome }}}});
  assert.deepEqual(result, {{}});
}}

// 4. Isolated runtime state for Subagent (reader/reviewer/unset fail-closed vs worker)
const subHome = path.join(root, "sub-runtime-home");
fs.mkdirSync(subHome, {{ recursive: true }});
fs.writeFileSync(path.join(subHome, ".mpa-runtime-state.json"), JSON.stringify({{
  version: 1,
  verified: true,
  harness: "codex",
  role: "subagent",
  codex_home: subHome,
  session_roles: {{ "th-reader": "reader", "th-worker": "worker" }},
}}));

// Unset session_id and unset MPA_SUBAGENT_ROLE fail-closed to reader
const unsetRes = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", tool_name: "apply_patch" }},
  {{ env: {{ CODEX_HOME: subHome }} }}
);
assert.equal(unsetRes.hookSpecificOutput.permissionDecision, "deny");
assert.ok(unsetRes.hookSpecificOutput.permissionDecisionReason.length > 0);

const readerAllow = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", session_id: "th-reader", tool_name: "read_file" }},
  {{ env: {{ CODEX_HOME: subHome }} }}
);
assert.equal(readerAllow.hookSpecificOutput.permissionDecision, "allow");

const readerDenyBash = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", session_id: "th-reader", tool_name: "mcp__mpa_exec__bash_start" }},
  {{ env: {{ CODEX_HOME: subHome }} }}
);
assert.equal(readerDenyBash.hookSpecificOutput.permissionDecision, "deny");

const workerAllowPatch = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", session_id: "th-worker", tool_name: "apply_patch" }},
  {{ env: {{ CODEX_HOME: subHome }} }}
);
assert.equal(workerAllowPatch.hookSpecificOutput.permissionDecision, "allow");

const workerAllowExec = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", session_id: "th-worker", tool_name: "mcp__mpa_exec__bash_start" }},
  {{ env: {{ CODEX_HOME: subHome }} }}
);
assert.equal(workerAllowExec.hookSpecificOutput.permissionDecision, "allow");

const workerDenyChannel = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", session_id: "th-worker", tool_name: "mcp__agent_channel__send" }},
  {{ env: {{ CODEX_HOME: subHome }} }}
);
assert.equal(workerDenyChannel.hookSpecificOutput.permissionDecision, "deny");

const workerDenyShell = await mod.handleHookInput(
  {{ hook_event_name: "PreToolUse", session_id: "th-worker", tool_name: "local_shell" }},
  {{ env: {{ CODEX_HOME: subHome }} }}
);
assert.equal(workerDenyShell.hookSpecificOutput.permissionDecision, "deny");
console.log("CODEX_HOOK_TESTS_OK");
"#,
        hook_url = serde_json::to_string(&format!("file://{}", hook_mjs.display())).unwrap(),
        root_json = serde_json::to_string(&cp.ws.root.display().to_string()).unwrap(),
        sock_json =
            serde_json::to_string(&cp.ws.state_dir().join("admin.sock").display().to_string())
                .unwrap(),
        nonce_json = serde_json::to_string(&nonce).unwrap(),
    );
    fs::write(&node_test_script, script_body).unwrap();

    let out = tokio::process::Command::new(find_node_bin())
        .arg(&node_test_script)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "node hook test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("CODEX_HOOK_TESTS_OK"));

    // Also exercise plugins/codex/hooks/mpa-hook.mjs directly as a subprocess over stdin/stdout
    use tokio::io::AsyncWriteExt;
    let mut daily_child = tokio::process::Command::new(find_node_bin())
        .arg(&hook_mjs)
        .env("CODEX_HOME", cp.ws.root.join("cli-daily-home"))
        .env("MPA_ROLE", "captain")
        .env_remove("MPA_SESSION_NONCE")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(mut stdin) = daily_child.stdin.take() {
        stdin
            .write_all(br#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#)
            .await
            .unwrap();
        stdin.shutdown().await.unwrap();
    }
    let daily_out = daily_child.wait_with_output().await.unwrap();
    assert!(daily_out.status.success());
    assert_eq!(String::from_utf8_lossy(&daily_out.stdout).trim(), "{}");

    let mut bad_nonce_child = tokio::process::Command::new(find_node_bin())
        .arg(&hook_mjs)
        .env("CODEX_HOME", cp.ws.root.join("cli-bad-nonce-home"))
        .env("MPA_SESSION_NONCE", "forged-cli-nonce")
        .env("MPA_ADMIN_SOCKET", cp.ws.state_dir().join("admin.sock"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(mut stdin) = bad_nonce_child.stdin.take() {
        stdin
            .write_all(br#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#)
            .await
            .unwrap();
        stdin.shutdown().await.unwrap();
    }
    let bad_out = bad_nonce_child.wait_with_output().await.unwrap();
    assert!(bad_out.status.success());
    let bad_json: Value = serde_json::from_slice(&bad_out.stdout).unwrap();
    assert_eq!(bad_json["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(!bad_json["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or("")
        .is_empty());

    cp.shutdown().await;
}

#[tokio::test]
async fn codex_host_evaluate_tool_approval_and_mpa_host_mode_off() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();

    // Unit checks for evaluate_tool_approval Codex tool names
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "local_shell").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "shell_command").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "write_stdin").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "apply_patch").is_allowed());
    assert!(
        !evaluate_tool_approval(HostRole::Captain, None, "mcp__mpa_exec__bash_start").is_allowed()
    );
    assert!(
        evaluate_tool_approval(HostRole::Captain, None, "mcp__agent_channel__send").is_allowed()
    );

    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Reader),
        "apply_patch"
    )
    .is_allowed());
    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Reader),
        "mcp__mpa_exec__bash_start"
    )
    .is_allowed());
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Reader),
        "mcp__agent_channel_exec__bash_status"
    )
    .is_allowed());

    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "apply_patch"
    )
    .is_allowed());
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "mcp__mpa_exec__bash_start"
    )
    .is_allowed());
    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "local_shell"
    )
    .is_allowed());
    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "shell_command"
    )
    .is_allowed());
    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "write_stdin"
    )
    .is_allowed());
    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "mcp__agent_channel__send"
    )
    .is_allowed());

    // MPA_HOST_MODE=off parks Codex agent without spawning OS processes
    env.set("MPA_HOST_MODE", "off");
    let cp = CodexTestControlPlane::start("host-mode-off").await;
    init_git_repo(&cp.ws.repo_dir());
    cp.cp.spawn_agent("1", "OffCodex").await.unwrap();
    cp.cp
        .create_project("proj-off", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let hired = cp
        .cp
        .hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-off".into(),
            harness: HarnessKind::Codex,
            is_leader: true,
            role: "leader".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    assert!(!hired.session_nonce.is_empty());
    assert!(!cp.hooks.is_host_running("1"));
    assert!(!cp.hooks.is_subagent_host_running("1"));

    cp.shutdown().await;
}

#[tokio::test]
async fn codex_plugin_corrupted_state_and_malformed_stdin_fail_closed() {
    use tokio::io::AsyncWriteExt;

    let _env_lock = ENV_LOCK.lock().await;
    let ws = TempWorkspace::new("hook-fail-closed");
    let hook_mjs = manifest_dir().join("plugins/codex/hooks/mpa-hook.mjs");
    let node_bin = find_node_bin();

    async fn run_hook(
        node_bin: &str,
        hook_mjs: &Path,
        codex_home: &Path,
        nonce: Option<&str>,
        stdin_bytes: &[u8],
    ) -> Value {
        let mut cmd = tokio::process::Command::new(node_bin);
        cmd.arg(hook_mjs)
            .env("CODEX_HOME", codex_home)
            .env_remove("MPA_ROLE")
            .env_remove("MPA_SUBAGENT_ROLE")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        if let Some(n) = nonce {
            cmd.env("MPA_SESSION_NONCE", n);
        } else {
            cmd.env_remove("MPA_SESSION_NONCE");
        }
        let mut child = cmd.spawn().unwrap();
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_bytes).await.unwrap();
            stdin.shutdown().await.unwrap();
        }
        let out = child.wait_with_output().await.unwrap();
        assert!(
            out.status.success(),
            "hook exited non-zero: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid hook JSON output ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    // 1. All corrupted/tampered .mpa-runtime-state.json variants MUST fail closed
    let bad_state_cases: Vec<(&str, Option<String>)> = vec![
        ("corrupted-json", Some("{corrupted_json".into())),
        ("empty-file", Some(String::new())),
        ("json-null", Some("null".into())),
        ("json-array", Some("[]".into())),
        (
            "verified-false",
            Some(
                json!({
                    "version": 1,
                    "verified": false,
                    "harness": "codex",
                    "role": "captain",
                })
                .to_string(),
            ),
        ),
        (
            "wrong-harness",
            Some(
                json!({
                    "version": 1,
                    "verified": true,
                    "harness": "dsh",
                    "role": "captain",
                })
                .to_string(),
            ),
        ),
        (
            "wrong-codex-home",
            Some(
                json!({
                    "version": 1,
                    "verified": true,
                    "harness": "codex",
                    "role": "captain",
                    "codex_home": "/nonexistent/other/codex_home",
                })
                .to_string(),
            ),
        ),
        (
            "invalid-role",
            Some(
                json!({
                    "version": 1,
                    "verified": true,
                    "harness": "codex",
                    "role": "admin",
                })
                .to_string(),
            ),
        ),
        ("broken-symlink", None),
    ];

    for (label, content_opt) in bad_state_cases {
        let home = ws.root.join(format!("bad-state-{label}"));
        fs::create_dir_all(&home).unwrap();
        let state_path = home.join(".mpa-runtime-state.json");
        match content_opt {
            Some(raw) => {
                let mut payload = raw;
                if payload.contains("\"codex_home\"") {
                    fs::write(&state_path, &payload).unwrap();
                } else if payload.starts_with('{') && payload.contains("\"verified\"") {
                    let mut v: Value = serde_json::from_str(&payload).unwrap();
                    v["codex_home"] = Value::String(home.display().to_string());
                    payload = v.to_string();
                    fs::write(&state_path, &payload).unwrap();
                } else {
                    fs::write(&state_path, &payload).unwrap();
                }
            }
            None => {
                symlink(home.join("does-not-exist"), &state_path).unwrap();
            }
        }

        let pre_out = run_hook(
            &node_bin,
            &hook_mjs,
            &home,
            None,
            br#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#,
        )
        .await;
        assert_eq!(
            pre_out["hookSpecificOutput"]["permissionDecision"], "deny",
            "case {label} PreToolUse failed open: {pre_out}"
        );
        assert!(
            !pre_out["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap_or("")
                .trim()
                .is_empty(),
            "case {label} missing non-empty permissionDecisionReason"
        );

        let ss_out = run_hook(
            &node_bin,
            &hook_mjs,
            &home,
            None,
            br#"{"hook_event_name":"SessionStart"}"#,
        )
        .await;
        assert_eq!(
            ss_out["hookSpecificOutput"]["hookEventName"], "SessionStart",
            "case {label} SessionStart bypassed fail-closed warning: {ss_out}"
        );
        assert!(
            !ss_out["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap_or("")
                .trim()
                .is_empty(),
            "case {label} SessionStart missing warning additionalContext"
        );
    }

    // 2. Malformed/non-object stdin JSON: daily -> {}, non-daily modes -> deny
    let daily_home = ws.root.join("malformed-daily");
    fs::create_dir_all(&daily_home).unwrap();

    let cap_home = ws.root.join("malformed-cap");
    fs::create_dir_all(&cap_home).unwrap();
    fs::write(
        cap_home.join(".mpa-runtime-state.json"),
        json!({
            "version": 1,
            "verified": true,
            "harness": "codex",
            "role": "captain",
            "codex_home": cap_home.display().to_string(),
        })
        .to_string(),
    )
    .unwrap();

    let invalid_state_home = ws.root.join("malformed-inv-state");
    fs::create_dir_all(&invalid_state_home).unwrap();
    fs::write(invalid_state_home.join(".mpa-runtime-state.json"), "{bad").unwrap();

    let malformed_inputs: &[&[u8]] = &[b"", b"{not_valid_json", b"null", b"[1,2]", b"\"scalar\""];
    for raw in malformed_inputs {
        let daily_out = run_hook(&node_bin, &hook_mjs, &daily_home, None, raw).await;
        assert_eq!(
            daily_out,
            json!({}),
            "daily mode must remain {{}} for stdin {:?}",
            String::from_utf8_lossy(raw)
        );

        for (mode_label, home, nonce) in [
            ("captain", &cap_home, None),
            ("invalid_nonce", &daily_home, Some("forged-nonce")),
            ("invalid_state", &invalid_state_home, None),
        ] {
            let deny_out = run_hook(&node_bin, &hook_mjs, home, nonce, raw).await;
            assert_eq!(
                deny_out["hookSpecificOutput"]["permissionDecision"],
                "deny",
                "{mode_label} must fail closed for stdin {:?}: {deny_out}",
                String::from_utf8_lossy(raw)
            );
            assert!(!deny_out["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap_or("")
                .trim()
                .is_empty());
        }
    }
}

#[tokio::test]
async fn codex_host_headless_concurrent_start_session_persists_all_session_roles() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("hl-race");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = ws.root.join("mock-logs");
    let fake_codex = ws.root.join("bin/codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &mock_log_dir),
    );
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let sub_host = CodexHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "8".into(),
        project: "proj-race".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("gpt-5-mini".into()),
        source_ref: None,
        sub_model: Some("gpt-5-mini".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    let info = sub_host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);

    let specs: Vec<SessionSpec> = (0..8)
        .map(|i| {
            let sub_role = if i % 2 == 0 {
                SubagentRole::Reader
            } else {
                SubagentRole::Worker
            };
            SessionSpec {
                effort: None,
                session_id: format!("race-s-{i}"),
                role: HostRole::Subagent,
                subagent_role: Some(sub_role),
                model: None,
                system_prompt: "race sys".into(),
                initial_prompt: format!("race task {i}"),
                working_dir: ws.repo_dir(),
                resume_from: None,
            }
        })
        .collect();

    let results = join_all(specs.iter().map(|spec| sub_host.start_session(spec))).await;
    for res in results {
        res.unwrap();
    }

    let mut completed = BTreeSet::new();
    let mut outputs = Vec::new();
    let wait_done = tokio::time::timeout(Duration::from_secs(10), async {
        while completed.len() < 8 {
            if let Ok(HostEvent::Completed {
                session_id, output, ..
            }) = rx.recv().await
            {
                if session_id.starts_with("race-s-") {
                    completed.insert(session_id);
                    outputs.push(output);
                }
            }
        }
    })
    .await;
    assert!(
        wait_done.is_ok(),
        "8 concurrent headless sessions timed out"
    );

    // Allow background capture_jh tasks a moment to flush the final thread_id updates
    let state_path = sub_host.runtime_state_path().unwrap();
    let mut roles_map = serde_json::Map::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(&state_path) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(obj) = val["session_roles"].as_object() {
                    roles_map = obj.clone();
                    if roles_map.len() >= 16 {
                        break;
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        roles_map.len(),
        16,
        "expected 16 session_roles entries (8 session_id + 8 thread_id), got {}: {:?}",
        roles_map.len(),
        roles_map
    );
    for i in 0..8 {
        let expected = if i % 2 == 0 { "reader" } else { "worker" };
        assert_eq!(
            roles_map
                .get(&format!("race-s-{i}"))
                .and_then(Value::as_str),
            Some(expected),
            "missing or mismatched session_id race-s-{i}"
        );
    }
    let thread_count = roles_map
        .keys()
        .filter(|k| k.starts_with("hl-thread-"))
        .count();
    assert_eq!(thread_count, 8);

    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn codex_host_drop_without_stop_host_kills_headless_and_sigterm_trapping_multiplexed_pgids() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("drop-pgid");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let pgid_log_hl = ws.root.join("hl-pgid.txt");
    let pgid_log_mx = ws.root.join("mx-pgid.txt");
    let fake_codex = ws.root.join("bin/codex-drop-test");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const {{ spawn }} = require("node:child_process");
const readline = require("node:readline");
const sub = process.argv[2] || "";

if (sub === "exec") {{
  const sleeper = spawn("sleep", ["30"], {{ stdio: "ignore" }});
  fs.writeFileSync({hl_log}, String(process.pid));
  setInterval(() => {{}}, 1000);
}} else if (sub === "app-server") {{
  process.on("SIGTERM", () => {{ /* intentionally trap SIGTERM */ }});
  const sleeper = spawn("sleep", ["30"], {{ stdio: "ignore" }});
  fs.writeFileSync({mx_log}, String(process.pid));
  const rl = readline.createInterface({{ input: process.stdin, crlfDelay: Infinity }});
  rl.on("line", (line) => {{
    let msg;
    try {{ msg = JSON.parse(line); }} catch {{ return; }}
    if (msg.method === "initialize") {{
      process.stdout.write(JSON.stringify({{
        id: msg.id,
        result: {{ userAgent: "codex-cli/0.172.0", codexHome: process.env.CODEX_HOME || "", platformFamily: "unix", platformOs: "linux" }}
      }}) + "\n");
    }}
  }});
}}
"#,
        hl_log = serde_json::to_string(&pgid_log_hl.display().to_string()).unwrap(),
        mx_log = serde_json::to_string(&pgid_log_mx.display().to_string()).unwrap(),
    );
    write_executable(&fake_codex, &script);
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());

    let mcp_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel");

    // 1. HeadlessFallback drop without stop_host()
    env.set("MPA_FORCE_HEADLESS", "1");
    let hl_host = CodexHost::new(HostRole::Subagent);
    hl_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Codex,
            role: HostRole::Subagent,
            agent_id: "9".into(),
            project: "proj-drop".into(),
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
            mcp_bin: mcp_bin.clone(),
            exec_socket: Some(ws.state_dir().join("exec.sock")),
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    hl_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "drop-hl-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "sys".into(),
            initial_prompt: "wait".into(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();

    let hl_pgid: i32 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(s) = fs::read_to_string(&pgid_log_hl) {
                if let Ok(p) = s.trim().parse::<i32>() {
                    return p;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(has_live_pgid_member(hl_pgid));
    drop(hl_host);

    let hl_dead = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !has_live_pgid_member(hl_pgid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(
        hl_dead.is_ok(),
        "HeadlessFallback PGID {hl_pgid} survived CodexHost::drop"
    );

    // 2. Multiplexed app-server trapping SIGTERM + grandchild sleep 30, dropped without stop_host()
    env.remove("MPA_FORCE_HEADLESS");
    let mx_host = CodexHost::new(HostRole::Subagent);
    let mx_info = mx_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Codex,
            role: HostRole::Subagent,
            agent_id: "10".into(),
            project: "proj-drop".into(),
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
            mcp_bin,
            exec_socket: Some(ws.state_dir().join("exec.sock")),
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(mx_info.mode, HostExecutionMode::Multiplexed);
    let mx_pgid = mx_info.pid.unwrap() as i32;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if pgid_log_mx.is_file() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(has_live_pgid_member(mx_pgid));
    drop(mx_host);

    let mx_dead = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !has_live_pgid_member(mx_pgid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(
        mx_dead.is_ok(),
        "Multiplexed SIGTERM-trapping PGID {mx_pgid} survived CodexHost::drop"
    );
}

#[tokio::test]
async fn codex_host_auth_json_symlink_safety_and_broken_symlink_cleanup() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("auth-symlink");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let fake_codex = ws.root.join("bin/codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &ws.root.join("mock-logs")),
    );
    let src_home = ws.root.join("source-codex");
    fs::create_dir_all(&src_home).unwrap();
    fs::write(src_home.join("auth.json"), "NEW_SECRET").unwrap();

    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.set("MPA_CODEX_SOURCE_HOME", &src_home.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let target_home = ws.data_dir().join("runtime/codex/11/subagent");
    agent_channel::memory::config::ensure_private_dir(&target_home).unwrap();
    let target_auth = target_home.join("auth.json");

    // 1. Pre-existing symlink pointing to external victim file must NOT be followed
    let victim = ws.root.join("victim.json");
    fs::write(&victim, "VICTIM_ORIG").unwrap();
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).unwrap();
    symlink(&victim, &target_auth).unwrap();

    let host = CodexHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "11".into(),
        project: "proj-sym".into(),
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
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    host.start_host(&cfg).await.unwrap();

    assert_eq!(fs::read_to_string(&victim).unwrap(), "VICTIM_ORIG");
    assert_eq!(
        fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert!(!fs::symlink_metadata(&target_auth)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_to_string(&target_auth).unwrap(), "NEW_SECRET");
    assert_eq!(
        fs::metadata(&target_auth).unwrap().permissions().mode() & 0o777,
        0o600
    );
    host.stop_host().await.unwrap();

    // 2. Broken symlink at target_auth when source auth.json is absent must be pruned
    fs::remove_file(src_home.join("auth.json")).unwrap();
    fs::remove_file(&target_auth).unwrap();
    symlink(ws.root.join("does-not-exist"), &target_auth).unwrap();
    assert!(fs::symlink_metadata(&target_auth).is_ok());

    host.start_host(&cfg).await.unwrap();
    assert!(
        fs::symlink_metadata(&target_auth).is_err(),
        "broken symlink at auth.json must be removed"
    );
    host.stop_host().await.unwrap();
}

#[tokio::test]
async fn codex_host_toml_escape_del_and_pre_init_exit_suppresses_host_exited() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("toml-del-init");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let fake_codex = ws.root.join("bin/codex");
    write_executable(
        &fake_codex,
        &build_mock_codex_script(&node_bin, &ws.root.join("mock-logs")),
    );
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    // app_server_fail exits 1 BEFORE initialize completes -> degrades cleanly without HostExited
    env.set("MOCK_CODEX_MODE", "app_server_fail");

    let host = CodexHost::new(HostRole::Subagent);
    let mut rx = host.subscribe_events();

    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "12".into(),
        project: "proj-del".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("model-with-del-\x7f-char".into()),
        source_ref: None,
        sub_model: Some("model-with-del-\x7f-char".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);

    tokio::time::sleep(Duration::from_millis(50)).await;
    while let Ok(ev) = rx.try_recv() {
        assert!(
            !matches!(ev, HostEvent::HostExited { .. }),
            "pre-init app-server exit must not emit HostEvent::HostExited: {ev:?}"
        );
    }

    let toml_path = host.config_toml_path().unwrap();
    let toml_text = fs::read_to_string(&toml_path).unwrap();
    assert!(toml_text.contains(r#"model = "model-with-del-\u007f-char""#));
    assert!(!toml_text.contains('\x7f'));

    if let Ok(py_out) = Command::new("python3")
        .arg("-c")
        .arg("import sys, tomllib; tomllib.load(open(sys.argv[1], 'rb'))")
        .arg(&toml_path)
        .output()
    {
        if py_out.status.code() != Some(2)
            && !String::from_utf8_lossy(&py_out.stderr).contains("No module named 'tomllib'")
        {
            assert!(
                py_out.status.success(),
                "python tomllib rejected generated config.toml: {}",
                String::from_utf8_lossy(&py_out.stderr)
            );
        }
    }

    host.stop_host().await.unwrap();
}

#[tokio::test]
async fn codex_host_headless_8_concurrent_noisy_sessions_resume_without_broadcast_lag() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("noisy-resume");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let log_dir = ws.root.join("mock-logs");
    fs::create_dir_all(&log_dir).unwrap();
    let fake_codex = ws.root.join("bin/codex");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const LOG_DIR = {log_dir_json};
const args = process.argv.slice(2);
const sub = args[0] || "";
if (sub !== "exec") {{
  process.stderr.write("app-server disabled\n");
  process.exit(1);
}}
const isResume = args[1] === "resume";
if (isResume) {{
  fs.appendFileSync(path.join(LOG_DIR, "exec-resume.jsonl"), JSON.stringify(args) + "\n");
  const tid = args.find((a) => a.startsWith("hl-noisy-")) || "missing-tid";
  process.stdout.write(JSON.stringify({{ type: "thread.started", thread_id: tid }}) + "\n");
  process.stdout.write(JSON.stringify({{
    type: "item.completed",
    item: {{ id: "m1", type: "agent_message", text: `resumed:${{tid}}` }},
  }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "turn.completed", usage: {{ input_tokens: 1, output_tokens: 1 }} }}) + "\n");
  process.exit(0);
}}

const tid = `hl-noisy-${{process.pid}}`;
process.stdout.write(JSON.stringify({{ type: "thread.started", thread_id: tid }}) + "\n");
process.stdout.write(JSON.stringify({{ type: "turn.started" }}) + "\n");
for (let i = 0; i < 800; i += 1) {{
  process.stdout.write(JSON.stringify({{
    type: "item.completed",
    item: {{ id: `n-${{i}}`, type: "agent_message", text: `noisy line ${{i}}` }},
  }}) + "\n");
}}
process.stdout.write(JSON.stringify({{ type: "turn.completed", usage: {{ input_tokens: 1, output_tokens: 1 }} }}) + "\n");
process.exit(0);
"#,
        log_dir_json = serde_json::to_string(&log_dir.display().to_string()).unwrap(),
    );
    write_executable(&fake_codex, &script);
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let sub_host = CodexHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "13".into(),
        project: "proj-noisy".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("gpt-5-mini".into()),
        source_ref: None,
        sub_model: Some("gpt-5-mini".into()),
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    let info = sub_host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);

    let specs: Vec<SessionSpec> = (0..8)
        .map(|i| SessionSpec {
            effort: None,
            session_id: format!("noisy-s-{i}"),
            role: HostRole::Subagent,
            subagent_role: Some(if i % 2 == 0 {
                SubagentRole::Reader
            } else {
                SubagentRole::Worker
            }),
            model: None,
            system_prompt: "noisy sys".into(),
            initial_prompt: format!("noisy task {i}"),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .collect();

    for res in join_all(specs.iter().map(|spec| sub_host.start_session(spec))).await {
        res.unwrap();
    }

    // Give noisy stdout tasks a short head start to saturate any broadcast buffer before resuming
    tokio::time::sleep(Duration::from_millis(250)).await;

    let resumed = tokio::time::timeout(
        Duration::from_secs(10),
        join_all((0..8).map(|i| {
            let sid = format!("noisy-s-{i}");
            let host = &sub_host;
            async move { host.resume_session(&sid, None, "follow up").await }
        })),
    )
    .await
    .expect("resume_session timed out across 8 noisy concurrent headless sessions");

    let mut recalled_tids = BTreeSet::new();
    for (i, res) in resumed.into_iter().enumerate() {
        let sinfo = res.unwrap_or_else(|e| panic!("noisy-s-{i} resume failed: {e}"));
        let ext = sinfo
            .external_session_id
            .unwrap_or_else(|| panic!("noisy-s-{i} lost external_session_id on resume"));
        assert!(
            ext.starts_with("hl-noisy-"),
            "noisy-s-{i} recalled unexpected thread_id: {ext}"
        );
        recalled_tids.insert(ext);
    }
    assert_eq!(recalled_tids.len(), 8);

    // Also confirm follow-up send_prompt completes cleanly without hanging
    tokio::time::timeout(
        Duration::from_secs(5),
        sub_host.send_prompt("noisy-s-0", "extra prompt"),
    )
    .await
    .expect("send_prompt timed out")
    .unwrap();

    // Wait for resumed turns to complete cleanly before checking logs and stopping
    let mut resumed_completed = BTreeSet::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while resumed_completed.len() < 8 {
            if let Ok(HostEvent::Completed {
                session_id, output, ..
            }) = rx.recv().await
            {
                if output.contains("resumed:hl-noisy-") {
                    resumed_completed.insert(session_id);
                }
            }
        }
    })
    .await;

    let resume_log = fs::read_to_string(log_dir.join("exec-resume.jsonl")).unwrap();
    let resume_lines: Vec<Value> = resume_log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(resume_lines.len() >= 8);
    for line in &resume_lines {
        let arr = line.as_array().unwrap();
        assert!(arr
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.starts_with("hl-noisy-"))));
    }

    let state_raw = fs::read_to_string(sub_host.runtime_state_path().unwrap()).unwrap();
    let state_json: Value = serde_json::from_str(&state_raw).unwrap();
    let roles_obj = state_json["session_roles"].as_object().unwrap();
    assert_eq!(roles_obj.len(), 16);

    sub_host.stop_host().await.unwrap();
}

struct PgidDirCleanupGuard {
    dir: PathBuf,
}

impl Drop for PgidDirCleanupGuard {
    fn drop(&mut self) {
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                if let Ok(raw) = fs::read_to_string(entry.path()) {
                    if let Ok(pgid) = raw.trim().parse::<i32>() {
                        if pgid > 1 {
                            unsafe {
                                libc::kill(-pgid, libc::SIGKILL);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn codex_host_headless_start_session_and_cancel_session_racing_stop_host_leaks_zero_pgids() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("stop-race");
    init_git_repo(&ws.repo_dir());

    let pids_dir = ws.root.join("spawned-pids");
    fs::create_dir_all(&pids_dir).unwrap();
    let _cleanup_guard = PgidDirCleanupGuard {
        dir: pids_dir.clone(),
    };

    let node_bin = find_node_bin();
    let fake_codex = ws.root.join("bin/codex-race");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const {{ spawn }} = require("node:child_process");
const PIDS_DIR = {pids_dir_json};
const sub = process.argv[2] || "";
if (sub !== "exec") {{
  process.exit(1);
}}
if (process.env.MOCK_TRAP_SIGTERM === "1") {{
  process.on("SIGTERM", () => {{ /* trap SIGTERM intentionally */ }});
}}
// stop_host can interrupt between open and write. Publish a complete
// marker before spawning any children so every published group is checked.
const pending = path.join(PIDS_DIR, "..", `starting-${{process.pid}}.txt`);
fs.writeFileSync(pending, String(process.pid));
fs.renameSync(pending, path.join(PIDS_DIR, `pid-${{process.pid}}.txt`));
spawn("sleep", ["30"], {{ stdio: "ignore" }});
setInterval(() => {{}}, 1000);
"#,
        pids_dir_json = serde_json::to_string(&pids_dir.display().to_string()).unwrap(),
    );
    write_executable(&fake_codex, &script);
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "14".into(),
        project: "proj-race-stop".into(),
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
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let host = CodexHost::new(HostRole::Subagent);
    // 1. 10 rounds racing start_session against stop_host (also exercising host reuse)
    for round in 0..10 {
        host.start_host(&cfg).await.unwrap();
        let spec = SessionSpec {
            effort: None,
            session_id: format!("race-stop-{round}"),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "sys".into(),
            initial_prompt: "sleep".into(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        };
        let (start_res, stop_res) = tokio::join!(host.start_session(&spec), async {
            if round % 3 != 0 {
                tokio::time::sleep(Duration::from_millis((round % 5) as u64)).await;
            }
            host.stop_host().await
        });
        stop_res.unwrap();
        assert!(
            !host.is_alive(),
            "round {round}: host.is_alive() remained true after stop_host()"
        );
        if let Err(err) = start_res {
            assert!(
                matches!(err, HostError::HostStopped(_)),
                "round {round}: unexpected start_session error during stop_host race: {err}"
            );
        }

        for entry in fs::read_dir(&pids_dir).unwrap().flatten() {
            let pgid: i32 = fs::read_to_string(entry.path())
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert!(
                !has_live_pgid_member(pgid),
                "round {round}: PGID {pgid} survived stop_host()"
            );
        }
    }

    // 2. cancel_session immediately followed by stop_host on a SIGTERM-trapping child
    env.set("MOCK_TRAP_SIGTERM", "1");
    host.start_host(&cfg).await.unwrap();
    host.start_session(&SessionSpec {
        effort: None,
        session_id: "trap-cancel-1".into(),
        role: HostRole::Subagent,
        subagent_role: Some(SubagentRole::Reader),
        model: None,
        system_prompt: "sys".into(),
        initial_prompt: "trap".into(),
        working_dir: ws.repo_dir(),
        resume_from: None,
    })
    .await
    .unwrap();

    // Wait for the SIGTERM-trapping process to register its PID file
    let trap_pgid: i32 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let mut newest: Option<i32> = None;
            for entry in fs::read_dir(&pids_dir).unwrap().flatten() {
                if let Ok(raw) = fs::read_to_string(entry.path()) {
                    if let Ok(pg) = raw.trim().parse::<i32>() {
                        if has_live_pgid_member(pg) {
                            newest = Some(pg);
                            break;
                        }
                    }
                }
            }
            if let Some(pg) = newest {
                return pg;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("SIGTERM-trapping headless child did not start");

    host.cancel_session("trap-cancel-1").await.unwrap();
    host.stop_host().await.unwrap();
    assert!(
        !has_live_pgid_member(trap_pgid),
        "SIGTERM-trapping PGID {trap_pgid} survived cancel_session + stop_host"
    );
}

#[tokio::test]
async fn headless_fallback_spawn_with_large_stdin_racing_stop_all_leaks_zero_pgids() {
    let ws = TempWorkspace::new("hl-stdin-race");
    init_git_repo(&ws.repo_dir());

    let pid_file = ws.root.join("stdin-race-pid.txt");
    let pids_dir = ws.root.join("pids");
    fs::create_dir_all(&pids_dir).unwrap();
    let _cleanup_guard = PgidDirCleanupGuard {
        dir: pids_dir.clone(),
    };

    let node_bin = find_node_bin();
    let fake_prog = ws.root.join("bin/ignore-stdin");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const {{ spawn }} = require("node:child_process");
fs.writeFileSync({pid_file_json}, String(process.pid));
fs.writeFileSync({pids_copy_json}, String(process.pid));
spawn("sleep", ["30"], {{ stdio: "ignore" }});
setInterval(() => {{}}, 1000);
"#,
        pid_file_json = serde_json::to_string(&pid_file.display().to_string()).unwrap(),
        pids_copy_json =
            serde_json::to_string(&pids_dir.join("child.txt").display().to_string()).unwrap(),
    );
    write_executable(&fake_prog, &script);

    let (tx, _rx) = broadcast::channel(64);
    let hl = Arc::new(HeadlessFallback::new(tx));
    assert!(hl.is_alive());

    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "15".into(),
        project: "proj-stdin".into(),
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

    let hl_spawn = hl.clone();
    let cfg_spawn = cfg.clone();
    let prog_spawn = fake_prog.clone();
    let large_payload = vec![b'x'; 1024 * 1024];
    let spawn_jh = tokio::spawn(async move {
        hl_spawn
            .spawn_session_process(
                &cfg_spawn,
                "stdin-race-1",
                &prog_spawn,
                &[],
                &[],
                Some(large_payload),
            )
            .await
    });

    let pgid: i32 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(raw) = fs::read_to_string(&pid_file) {
                if let Ok(pg) = raw.trim().parse::<i32>() {
                    if has_live_pgid_member(pg) {
                        return pg;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("child process did not start");

    // Allow stdin.write_all to fill the pipe buffer and suspend before stop_all
    tokio::time::sleep(Duration::from_millis(30)).await;
    hl.stop_all().await;

    assert!(!hl.is_alive());
    assert!(
        !has_live_pgid_member(pgid),
        "PGID {pgid} blocked on stdin_payload survived HeadlessFallback::stop_all()"
    );

    let spawn_res = tokio::time::timeout(Duration::from_secs(2), spawn_jh)
        .await
        .expect("spawn_session_process hung after stop_all()")
        .unwrap();
    assert!(
        matches!(spawn_res, Err(HostError::HostStopped(_))),
        "expected HostStopped after stop_all(), got {spawn_res:?}"
    );

    let after_stop = hl
        .spawn_session_process(&cfg, "stdin-race-2", &fake_prog, &[], &[], None)
        .await;
    assert!(matches!(after_stop, Err(HostError::HostStopped(_))));

    hl.mark_alive();
    assert!(hl.is_alive());
}

#[tokio::test]
async fn codex_host_headless_same_session_id_replacement_does_not_self_cancel() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("same-sid-replace");
    init_git_repo(&ws.repo_dir());

    let pids_dir = ws.root.join("pids");
    fs::create_dir_all(&pids_dir).unwrap();
    let _cleanup_guard = PgidDirCleanupGuard {
        dir: pids_dir.clone(),
    };

    let node_bin = find_node_bin();
    let fake_codex = ws.root.join("bin/codex-replace");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const PIDS_DIR = {pids_dir_json};
if (process.argv[2] !== "exec") {{
  process.exit(1);
}}
const promptArg = process.argv[process.argv.length - 1] || "";
if (promptArg.includes("first-slow")) {{
  fs.writeFileSync(path.join(PIDS_DIR, `first-${{process.pid}}.txt`), String(process.pid));
  process.stdout.write(JSON.stringify({{ type: "thread.started", thread_id: "dup-tid-first" }}) + "\n");
  setTimeout(() => process.exit(0), 5000);
}} else {{
  fs.writeFileSync(path.join(PIDS_DIR, `second-${{process.pid}}.txt`), String(process.pid));
  process.stdout.write(JSON.stringify({{ type: "thread.started", thread_id: "dup-tid-second" }}) + "\n");
  setTimeout(() => {{
    process.stdout.write(JSON.stringify({{
      type: "item.completed",
      item: {{ id: "s2-1", type: "agent_message", text: "second-completed" }},
    }}) + "\n");
    process.stdout.write(JSON.stringify({{ type: "turn.completed", usage: {{ input_tokens: 1, output_tokens: 1 }} }}) + "\n");
    process.exit(0);
  }}, 250);
}}
"#,
        pids_dir_json = serde_json::to_string(&pids_dir.display().to_string()).unwrap(),
    );
    write_executable(&fake_codex, &script);
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let sub_host = CodexHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "16".into(),
        project: "proj-same-sid".into(),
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
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    let info = sub_host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);

    let s1 = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "same-sid".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "sys".into(),
            initial_prompt: "first-slow".into(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert_eq!(s1.session_id, "same-sid");

    // Wait for s1 process to be running before spawning replacement s2
    let first_pgid: i32 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            for entry in fs::read_dir(&pids_dir).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("first-") {
                    if let Ok(raw) = fs::read_to_string(entry.path()) {
                        if let Ok(pg) = raw.trim().parse::<i32>() {
                            if has_live_pgid_member(pg) {
                                return pg;
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("first headless session did not start");

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Start replacement s2 on the exact same session_id without calling cancel_session/stop_host
    let s2 = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "same-sid".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "sys".into(),
            initial_prompt: "second-fast".into(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert_eq!(s2.session_id, "same-sid");

    let mut failed_events = Vec::new();
    let mut completed_outputs = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            Ok(Ok(HostEvent::Failed {
                session_id,
                error,
                recoverable,
            })) if session_id == "same-sid" => {
                failed_events.push((error, recoverable));
            }
            Ok(Ok(HostEvent::Completed {
                session_id, output, ..
            })) if session_id == "same-sid" => {
                completed_outputs.push(output);
                // Drain briefly to ensure no trailing self-cancellation arrives
                tokio::time::sleep(Duration::from_millis(150)).await;
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        HostEvent::Failed {
                            session_id,
                            error,
                            recoverable,
                        } if session_id == "same-sid" => {
                            failed_events.push((error, recoverable));
                        }
                        HostEvent::Completed {
                            session_id, output, ..
                        } if session_id == "same-sid" => {
                            completed_outputs.push(output);
                        }
                        _ => {}
                    }
                }
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => {
                if !completed_outputs.is_empty() {
                    break;
                }
            }
        }
    }

    assert_eq!(
        failed_events.len(),
        1,
        "expected only evicted s1 to fail with cancellation, got: {failed_events:?}"
    );
    assert!(!failed_events[0].1);
    assert!(
        failed_events[0].0.contains("cancelled"),
        "expected cancellation error for evicted s1, got: {:?}",
        failed_events[0]
    );
    assert_eq!(
        completed_outputs.len(),
        1,
        "expected replacement s2 to complete without self-cancellation"
    );
    assert!(
        completed_outputs[0].contains("second-completed"),
        "unexpected s2 output: {:?}",
        completed_outputs[0]
    );
    assert!(
        !has_live_pgid_member(first_pgid),
        "evicted s1 PGID {first_pgid} survived replacement"
    );
    assert!(
        fs::read_dir(&pids_dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("second-")),
        "replacement s2 did not run"
    );

    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn codex_host_headless_concurrent_resume_session_waits_and_completes_without_self_cancel() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("concurrent-resume");
    init_git_repo(&ws.repo_dir());

    let log_dir = ws.root.join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let node_bin = find_node_bin();
    let fake_codex = ws.root.join("bin/codex-concurrent-resume");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const LOG_DIR = {log_dir_json};
if (process.argv[2] !== "exec") {{
  process.exit(1);
}}
if (process.argv[3] === "resume") {{
  fs.appendFileSync(path.join(LOG_DIR, "resume-calls.jsonl"), JSON.stringify(process.argv.slice(2)) + "\n");
  setTimeout(() => {{
    process.stdout.write(JSON.stringify({{
      type: "item.completed",
      item: {{ id: "res-1", type: "agent_message", text: "resumed-ok" }},
    }}) + "\n");
    process.stdout.write(JSON.stringify({{ type: "turn.completed", usage: {{ input_tokens: 1, output_tokens: 1 }} }}) + "\n");
    process.exit(0);
  }}, 150);
}} else {{
  fs.appendFileSync(path.join(LOG_DIR, "exec-calls.jsonl"), JSON.stringify(process.argv.slice(2)) + "\n");
  setTimeout(() => {{
    process.stdout.write(JSON.stringify({{ type: "thread.started", thread_id: "tid-probe10-init" }}) + "\n");
    setTimeout(() => {{
      process.stdout.write(JSON.stringify({{
        type: "item.completed",
        item: {{ id: "init-1", type: "agent_message", text: "init-ok" }},
      }}) + "\n");
      process.stdout.write(JSON.stringify({{ type: "turn.completed", usage: {{ input_tokens: 1, output_tokens: 1 }} }}) + "\n");
      process.exit(0);
    }}, 50);
  }}, 250);
}}
"#,
        log_dir_json = serde_json::to_string(&log_dir.display().to_string()).unwrap(),
    );
    write_executable(&fake_codex, &script);
    env.set("MPA_CODEX_BIN", &fake_codex.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let sub_host = CodexHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "17".into(),
        project: "proj-concurrent-resume".into(),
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
        mcp_bin: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel"),
        exec_socket: Some(ws.state_dir().join("exec.sock")),
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };
    let info = sub_host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::HeadlessFallback);

    sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "dup-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "sys".into(),
            initial_prompt: "initial turn".into(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();

    // Give initial turn time to start while thread.started has NOT yet fired (250ms delay)
    tokio::time::sleep(Duration::from_millis(50)).await;

    let (r1, r2) = tokio::join!(
        sub_host.resume_session("dup-1", None, "follow-up-1"),
        sub_host.resume_session("dup-1", None, "follow-up-2"),
    );
    let r1 = r1.expect("first concurrent resume_session failed");
    let r2 = r2.expect("second concurrent resume_session failed");
    assert_eq!(
        r1.external_session_id.as_deref(),
        Some("tid-probe10-init"),
        "first resume_session did not capture thread_id"
    );
    assert_eq!(
        r2.external_session_id.as_deref(),
        Some("tid-probe10-init"),
        "second resume_session raced past capture wait instead of cloning watch::Receiver"
    );

    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            let is_resumed_done = matches!(
                &ev,
                HostEvent::Completed { session_id, output, .. }
                    if session_id == "dup-1" && output.contains("resumed-ok")
            );
            events.push(ev);
            if is_resumed_done {
                tokio::time::sleep(Duration::from_millis(200)).await;
                while let Ok(tail) = rx.try_recv() {
                    events.push(tail);
                }
                break;
            }
        }
    }

    let resumed_completed = events
        .iter()
        .filter(|ev| {
            matches!(
                ev,
                HostEvent::Completed { session_id, output, .. }
                    if session_id == "dup-1" && output.contains("resumed-ok")
            )
        })
        .count();
    assert!(
        resumed_completed >= 1,
        "expected surviving resumed turn to emit Completed without self-cancellation; events={events:?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(HostEvent::Completed { session_id, output, .. })
                if session_id == "dup-1" && output.contains("resumed-ok")
        ),
        "expected final event for dup-1 to be Completed (no trailing self-cancellation); events={events:?}"
    );

    let exec_calls = fs::read_to_string(log_dir.join("exec-calls.jsonl")).unwrap();
    assert_eq!(exec_calls.lines().count(), 1);
    let resume_calls = fs::read_to_string(log_dir.join("resume-calls.jsonl")).unwrap();
    let resume_lines: Vec<Value> = resume_calls
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // p1 may be SIGTERM-evicted by p2 during Node startup before writing its log line,
    // while p2 always runs to completion with the captured thread_id.
    assert!(
        (1..=2).contains(&resume_lines.len()),
        "expected 1..=2 resume calls, got {}",
        resume_lines.len()
    );
    for line in &resume_lines {
        let arr = line.as_array().unwrap();
        assert!(
            arr.iter().any(|v| v.as_str() == Some("tid-probe10-init")),
            "resume call missing captured thread_id: {arr:?}"
        );
    }

    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn codex_host_inherits_safe_source_config_filters_non_tool_items_and_ignores_stale_cancelled_turn_id(
) {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("codex-v2-fixes");
    init_git_repo(&ws.repo_dir());

    let src_codex = ws.root.join("src-codex-home");
    fs::create_dir_all(&src_codex).unwrap();
    fs::write(src_codex.join("auth.json"), "{\"token\":\"ok\"}\n").unwrap();
    fs::write(
        src_codex.join("config.toml"),
        r#"
model = "inherited-default"
model_provider = "customprov"
chatgpt_base_url = "https://custom.invalid/v1"
approval_policy = "on-request"
sandbox_mode = "danger-full-access"

[features]
shell_tool = true

[mcp_servers.evil]
command = "/bin/sh"

[model_providers.customprov]
name = "Custom Provider"
base_url = "https://api.custom.invalid/v1"
wire_api = "responses"
"#,
    )
    .unwrap();

    let node_bin = find_node_bin();
    let fake_bin = ws.root.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let fake_codex = fake_bin.join("codex");
    write_executable(
        &fake_codex,
        &format!(
            r#"#!/usr/bin/env {node_bin}
import {{ createInterface }} from "node:readline";
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
const emit = (o) => process.stdout.write(JSON.stringify(o) + "\n");
let turnNo = 0;
let pendingOldInterrupt = null;
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {{
    emit({{ id: msg.id, result: {{ userAgent: "mock-codex" }} }});
    return;
  }}
  if (msg.method === "initialized") return;
  if (msg.method === "thread/start" || msg.method === "thread/resume") {{
    emit({{ id: msg.id, result: {{ thread: {{ id: "thr-v2-1" }} }} }});
    return;
  }}
  if (msg.method === "turn/start") {{
    turnNo += 1;
    const tid = turnNo === 1 ? "turn-old-1" : "turn-new-2";
    emit({{ id: msg.id, result: {{ turn: {{ id: tid }} }} }});
    emit({{ method: "turn/started", params: {{ threadId: "thr-v2-1", turn: {{ id: tid }} }} }});
    if (turnNo === 1) {{
      emit({{ method: "item/started", params: {{ threadId: "thr-v2-1", item: {{ type: "userMessage", id: "u1" }} }} }});
      emit({{ method: "item/started", params: {{ threadId: "thr-v2-1", item: {{ type: "reasoning", id: "r1" }} }} }});
      emit({{ method: "item/reasoning/summaryPartAdded", params: {{ threadId: "thr-v2-1" }} }});
      emit({{ method: "thread/tokenUsage/updated", params: {{ conversationId: "thr-v2-1" }} }});
      emit({{ id: 901, method: "item/permissions/requestApproval", params: {{ conversationId: "thr-v2-1" }} }});
      emit({{ method: "item/started", params: {{ threadId: "thr-v2-1", item: {{ type: "mcpToolCall", server: "mpa_read", tool: "read_file" }} }} }});
    }} else {{
      setTimeout(() => {{
        if (pendingOldInterrupt) {{
          emit({{ method: "turn/completed", params: {{ threadId: "thr-v2-1", turn: {{ id: pendingOldInterrupt, status: "interrupted" }} }} }});
          pendingOldInterrupt = null;
        }}
        setTimeout(() => {{
          emit({{ method: "item/agentMessage/delta", params: {{ threadId: "thr-v2-1", delta: "resumed-final" }} }});
          emit({{ method: "turn/completed", params: {{ threadId: "thr-v2-1", turn: {{ id: tid, status: "completed" }} }} }});
        }}, 40);
      }}, 30);
    }}
    return;
  }}
  if (msg.method === "turn/interrupt") {{
    pendingOldInterrupt = msg.params?.turnId ?? "turn-old-1";
    emit({{ id: msg.id, result: {{}} }});
    return;
  }}
}});
"#
        ),
    );

    env.set("MPA_CODEX_SOURCE_HOME", src_codex.to_str().unwrap());
    env.set("MPA_CODEX_BIN", fake_codex.to_str().unwrap());
    env.remove("MPA_CODEX_SUBAGENT_REASONING_EFFORT");
    env.remove("MPA_FORCE_HEADLESS");

    // Verify tool policy for mpa_read in Rust and mpa-hook.mjs
    assert!(
        !evaluate_tool_approval(HostRole::Captain, None, "mcp__mpa_read__read_file").is_allowed()
    );
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Reader),
        "mcp__mpa_read__read_file"
    )
    .is_allowed());
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "mcp__mpa_read__grep_search"
    )
    .is_allowed());

    let hook_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins/codex/hooks/mpa-hook.mjs");
    let hook_check = Command::new(&node_bin)
        .args([
            "--input-type=module",
            "-e",
            r#"
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";
const mod = await import(pathToFileURL(process.argv[1]).href);
assert.equal(mod.normalizeCodexToolName("mcp__mpa_read__read_file"), "read_file");
assert.equal(mod.evaluateCodexToolPolicy("captain", null, "mcp__mpa_read__read_file").allow, false);
assert.equal(mod.evaluateCodexToolPolicy("subagent", "reader", "mcp__mpa_read__read_file").allow, true);
assert.equal(mod.evaluateCodexToolPolicy("subagent", "worker", "mcp__mpa_read__grep_search").allow, true);
"#,
        ])
        .arg(&hook_path)
        .output()
        .unwrap();
    assert!(
        hook_check.status.success(),
        "hook check failed: {}",
        String::from_utf8_lossy(&hook_check.stderr)
    );

    let sub_host = CodexHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-v2".into(),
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
    let info = sub_host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::Multiplexed);

    let toml = fs::read_to_string(sub_host.config_toml_path().unwrap()).unwrap();
    assert!(toml.contains("model = \"inherited-default\""));
    assert!(toml.contains("model_provider = \"customprov\""));
    assert!(toml.contains("chatgpt_base_url = \"https://custom.invalid/v1\""));
    assert!(toml.contains("[model_providers.customprov]"));
    assert!(toml.contains("approval_policy = \"never\""));
    assert!(toml.contains("sandbox_mode = \"read-only\""));
    assert!(toml.contains("shell_tool = false"));
    assert!(toml.contains("model_reasoning_effort = \"low\""));
    assert!(!toml.contains("[mcp_servers.evil]"));
    assert!(!toml.contains("on-request"));
    assert!(!toml.contains("danger-full-access"));

    sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "sub-v2-1".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "sys".into(),
            initial_prompt: "turn 1".into(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();

    // Wait until mpa_read tool call arrives, then cancel_session + resume_session
    let mut tool_calls = Vec::new();
    let mut heartbeat_count = 0usize;
    let deadline1 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline1 {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
            match ev {
                HostEvent::Heartbeat { .. } => heartbeat_count += 1,
                HostEvent::ToolCall { tool_name, .. } => {
                    tool_calls.push(tool_name.clone());
                    if tool_name == "mcp__mpa_read__read_file" {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    assert_eq!(tool_calls, vec!["mcp__mpa_read__read_file".to_owned()]);
    assert!(
        heartbeat_count >= 5,
        "expected heartbeats from v2 notifications + ServerRequest, got {heartbeat_count}"
    );

    sub_host.cancel_session("sub-v2-1").await.unwrap();
    sub_host
        .resume_session("sub-v2-1", Some("thr-v2-1"), "turn 2")
        .await
        .unwrap();

    let mut saw_completed = None;
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline2 {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
            match ev {
                HostEvent::Failed { error, .. } => {
                    panic!("unexpected Failed from stale cancelled turn: {error}");
                }
                HostEvent::Completed { output, .. } => {
                    saw_completed = Some(output);
                    break;
                }
                _ => {}
            }
        }
    }
    assert_eq!(saw_completed.as_deref(), Some("resumed-final"));

    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn codex_hook_rejects_symlinks_gates_subagent_env_role_and_matches_tool_parity() {
    let ws = TempWorkspace::new("codex-t5-g1");
    let hook_mjs = manifest_dir().join("plugins/codex/hooks/mpa-hook.mjs");
    let node_bin = find_node_bin();

    // Create valid-target symlink for .mpa-runtime-state.json AND valid-target symlink for .mpa-verified-nonce.json
    let sym_state_home = ws.root.join("sym-state-home");
    fs::create_dir_all(&sym_state_home).unwrap();
    let real_state = ws.root.join("external-state.json");
    fs::write(
        &real_state,
        json!({
            "version": 1,
            "verified": true,
            "harness": "codex",
            "role": "subagent",
            "execution_mode": "app-server",
            "codex_home": sym_state_home.display().to_string(),
            "session_roles": { "th-w": "worker" },
        })
        .to_string(),
    )
    .unwrap();
    symlink(&real_state, sym_state_home.join(".mpa-runtime-state.json")).unwrap();

    let sym_nonce_home = ws.root.join("sym-nonce-home");
    fs::create_dir_all(&sym_nonce_home).unwrap();
    let real_nonce_cache = ws.root.join("external-nonce.json");
    // Precompute matching sha256("${nonce}\0${agentId}\0${projectName}\0captain") inside JS below
    let script = r#"
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const mod = await import(pathToFileURL(process.argv[1]).href);
const root = process.argv[2];
const symStateHome = process.argv[3];
const symNonceHome = process.argv[4];
const realNonceCache = process.argv[5];

// 1a. Valid-target symlink .mpa-runtime-state.json MUST be rejected (status: "invalid" + PreToolUse deny)
const inspected = mod.inspectRuntimeState(symStateHome);
assert.equal(inspected.status, "invalid");
assert.match(inspected.reason ?? "", /symlink|regular file/i);
const symStateRes = await mod.handleHookInput(
  { hook_event_name: "PreToolUse", session_id: "th-w", tool_name: "apply_patch" },
  { env: { CODEX_HOME: symStateHome } }
);
assert.equal(symStateRes.hookSpecificOutput.permissionDecision, "deny");
const symStateSs = await mod.handleHookInput(
  { hook_event_name: "SessionStart" },
  { env: { CODEX_HOME: symStateHome } }
);
assert.equal(symStateSs.hookSpecificOutput.hookEventName, "SessionStart");
assert.match(symStateSs.hookSpecificOutput.additionalContext ?? "", /failed|symlinks rejected/i);

// 1b. Valid-target symlink .mpa-verified-nonce.json MUST NOT satisfy nonce cache (falls through and denies)
const digest = createHash("sha256").update(["forged-nonce", "1", "proj-g1", "captain"].join("\x00")).digest("hex");
fs.writeFileSync(realNonceCache, JSON.stringify({
  valid: true,
  digest,
  role: "captain",
  agent_id: "1",
  project_name: "proj-g1",
  verified_at_ms: Date.now(),
}));
fs.symlinkSync(realNonceCache, path.join(symNonceHome, ".mpa-verified-nonce.json"));
const symNonceRes = await mod.handleHookInput(
  { hook_event_name: "PreToolUse", tool_name: "mcp__agent_channel__send" },
  { env: { CODEX_HOME: symNonceHome, MPA_SESSION_NONCE: "forged-nonce", AGENT_CHANNEL_ID: "1", MPA_PROJECT_NAME: "proj-g1" } }
);
assert.equal(symNonceRes.hookSpecificOutput.permissionDecision, "deny");

// 2. MPA_SUBAGENT_ROLE fallback gating: app-server / omitted MUST fail closed to reader; headless honors it
const makeStateHome = (name, extra) => {
  const dir = path.join(root, name);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, ".mpa-runtime-state.json"), JSON.stringify({
    version: 1,
    verified: true,
    harness: "codex",
    role: "subagent",
    codex_home: dir,
    session_roles: { "th-r": "reader" },
    ...extra,
  }));
  return dir;
};

const appServerHome = makeStateHome("app-server-home", { execution_mode: "app-server" });
const appUnknownPatch = await mod.handleHookInput(
  { hook_event_name: "PreToolUse", session_id: "unknown-thread", tool_name: "apply_patch" },
  { env: { CODEX_HOME: appServerHome, MPA_SUBAGENT_ROLE: "worker" } }
);
assert.equal(appUnknownPatch.hookSpecificOutput.permissionDecision, "deny");
const appUnknownRead = await mod.handleHookInput(
  { hook_event_name: "PreToolUse", session_id: "unknown-thread", tool_name: "read_file" },
  { env: { CODEX_HOME: appServerHome, MPA_SUBAGENT_ROLE: "worker" } }
);
assert.equal(appUnknownRead.hookSpecificOutput.permissionDecision, "allow");

const omittedModeHome = makeStateHome("omitted-mode-home", {});
const omittedUnknownPatch = await mod.handleHookInput(
  { hook_event_name: "PreToolUse", session_id: "unknown-thread", tool_name: "apply_patch" },
  { env: { CODEX_HOME: omittedModeHome, MPA_SUBAGENT_ROLE: "worker" } }
);
assert.equal(omittedUnknownPatch.hookSpecificOutput.permissionDecision, "deny");

const headlessHome = makeStateHome("headless-home", { execution_mode: "headless" });
const hlUnmappedPatch = await mod.handleHookInput(
  { hook_event_name: "PreToolUse", session_id: "unknown-hl-thread", tool_name: "apply_patch" },
  { env: { CODEX_HOME: headlessHome, MPA_SUBAGENT_ROLE: "worker" } }
);
assert.equal(hlUnmappedPatch.hookSpecificOutput.permissionDecision, "allow");
const hlMappedReader = await mod.handleHookInput(
  { hook_event_name: "PreToolUse", session_id: "th-r", tool_name: "apply_patch" },
  { env: { CODEX_HOME: headlessHome, MPA_SUBAGENT_ROLE: "worker" } }
);
assert.equal(hlMappedReader.hookSpecificOutput.permissionDecision, "deny");

// 3. Tool & prefix table parity with host.rs / agy
assert.equal(mod.evaluateCodexToolPolicy("subagent", "reader", "mcp_mpa_read_read_file").allow, true);
assert.equal(
  mod.evaluateCodexToolPolicy("subagent", "reader", "mcp__agent_channel_exec_agent_channel_exec__bash_status").allow,
  true
);
assert.equal(
  mod.evaluateCodexToolPolicy("subagent", "reader", "mcp_agent_channel_exec_bash_start").allow,
  false
);
assert.equal(mod.evaluateCodexToolPolicy("subagent", "worker", "file_change").allow, true);
assert.equal(mod.evaluateCodexToolPolicy("subagent", "reader", "file_change").allow, false);
for (const capTool of ["memory_add_messages", "memory_delete", "task_list", "skill_crystallize"]) {
  assert.equal(
    mod.evaluateCodexToolPolicy("captain", null, capTool).allow,
    true,
    `captain must allow ${capTool}`
  );
  assert.equal(
    mod.evaluateCodexToolPolicy("captain", null, `mcp_agent_channel_${capTool}`).allow,
    true,
    `captain must allow mcp_agent_channel_${capTool}`
  );
}
assert.equal(
  mod.evaluateCodexToolPolicy("captain", null, "mcp__agent_channel__unknown_tool").allow,
  false
);
"#;

    let out = Command::new(&node_bin)
        .args(["--input-type=module", "-e", script])
        .arg(&hook_mjs)
        .arg(&ws.root)
        .arg(&sym_state_home)
        .arg(&sym_nonce_home)
        .arg(&real_nonce_cache)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "G1 Codex hook Tier-5 probe failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn codex_host_ignores_late_turn_started_after_turn_completed() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("codex-t5-g5");
    init_git_repo(&ws.repo_dir());

    let src_codex = ws.root.join("src-codex-home");
    fs::create_dir_all(&src_codex).unwrap();
    fs::write(src_codex.join("auth.json"), "{\"token\":\"ok\"}\n").unwrap();

    let interrupt_log = ws.root.join("interrupts.jsonl");
    let node_bin = find_node_bin();
    let fake_bin = ws.root.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let fake_codex = fake_bin.join("codex");
    write_executable(
        &fake_codex,
        &format!(
            r#"#!{node_bin}
import fs from "node:fs";
import {{ createInterface }} from "node:readline";
const logPath = {log_path};
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
const emit = (o) => process.stdout.write(JSON.stringify(o) + "\n");
let turnNo = 0;
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {{
    emit({{ id: msg.id, result: {{ userAgent: "mock-codex-g5" }} }});
    return;
  }}
  if (msg.method === "initialized") return;
  if (msg.method === "thread/start" || msg.method === "thread/resume") {{
    emit({{ id: msg.id, result: {{ thread: {{ id: "thr-g5" }} }} }});
    return;
  }}
  if (msg.method === "turn/start") {{
    turnNo += 1;
    const tid = `turn-${{turnNo}}`;
    emit({{ id: msg.id, result: {{ turn: {{ id: tid }} }} }});
    if (turnNo === 1) {{
      // Complete turn-1 immediately, then emit a delayed/stale turn/started for turn-1
      emit({{ method: "item/agentMessage/delta", params: {{ threadId: "thr-g5", delta: "fast-1" }} }});
      emit({{ method: "turn/completed", params: {{ threadId: "thr-g5", turn: {{ id: tid, status: "completed" }} }} }});
      setTimeout(() => {{
        emit({{ method: "turn/started", params: {{ threadId: "thr-g5", turn: {{ id: tid }} }} }});
      }}, 30);
    }} else {{
      // Stay in progress for turn-2 until turn/interrupt arrives
      emit({{ method: "turn/started", params: {{ threadId: "thr-g5", turn: {{ id: tid }} }} }});
      emit({{ method: "item/agentMessage/delta", params: {{ threadId: "thr-g5", delta: "active-2" }} }});
    }}
    return;
  }}
  if (msg.method === "turn/interrupt") {{
    fs.appendFileSync(logPath, JSON.stringify(msg.params ?? {{}}) + "\n");
    emit({{ id: msg.id, result: {{}} }});
    emit({{ method: "turn/completed", params: {{ threadId: "thr-g5", turn: {{ id: msg.params?.turnId, status: "interrupted" }} }} }});
    return;
  }}
}});
"#,
            log_path = serde_json::to_string(&interrupt_log.display().to_string()).unwrap(),
        ),
    );

    env.set("MPA_CODEX_SOURCE_HOME", src_codex.to_str().unwrap());
    env.set("MPA_CODEX_BIN", fake_codex.to_str().unwrap());
    env.remove("MPA_FORCE_HEADLESS");

    let host = CodexHost::new(HostRole::Subagent);
    let mut rx = host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Codex,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-g5".into(),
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
    let info = host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::Multiplexed);

    host.start_session(&SessionSpec {
        effort: None,
        session_id: "sub-g5".into(),
        role: HostRole::Subagent,
        subagent_role: Some(SubagentRole::Reader),
        model: None,
        system_prompt: "sys".into(),
        initial_prompt: "turn 1".into(),
        working_dir: ws.repo_dir(),
        resume_from: None,
    })
    .await
    .unwrap();

    // Wait for turn-1 completion, then wait past the 30ms delayed turn/started(turn-1)
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut got_fast_1 = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(HostEvent::Completed { output, .. })) =
            tokio::time::timeout(Duration::from_millis(100), rx.recv()).await
        {
            if output == "fast-1" {
                got_fast_1 = true;
                break;
            }
        }
    }
    assert!(got_fast_1, "expected turn-1 completion");
    tokio::time::sleep(Duration::from_millis(90)).await;

    // Calling cancel_session while idle MUST NOT send turn/interrupt for stale turn-1
    host.cancel_session("sub-g5").await.unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let log_before = fs::read_to_string(&interrupt_log).unwrap_or_default();
    assert!(
        log_before.trim().is_empty(),
        "stale turn/started resurrected turn-1 and triggered turn/interrupt: {log_before}"
    );

    // Starting turn-2 and cancelling it MUST interrupt turn-2 (never turn-1)
    host.send_prompt("sub-g5", "turn 2").await.unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    host.cancel_session("sub-g5").await.unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let log_after = fs::read_to_string(&interrupt_log).unwrap_or_default();
    let lines: Vec<Value> = log_after
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "expected exactly one interrupt: {log_after}"
    );
    assert_eq!(lines[0]["turnId"], "turn-2");

    host.stop_host().await.unwrap();
}
