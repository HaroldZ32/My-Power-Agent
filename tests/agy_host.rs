use agent_channel::admin::{serve_http_with_control, serve_unix_with_control};
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, HireAgentRequest, WorkerJob, WorkerOp, WorkerReply,
};
use agent_channel::memory::service::MemoryService;
use agent_channel::orchestrator::agy::AgyHost;
use agent_channel::orchestrator::exec::{has_live_pgid_member, ControlPlaneExecHook, ExecManager};
use agent_channel::orchestrator::host::{
    evaluate_tool_approval, normalize_tool_name, DefaultHostFactory, HarnessHost, HostConfig,
    HostError, HostEvent, HostExecutionMode, HostRole, LiveOrchestratorHooks, SessionSpec,
    SUBAGENT_STRIPPED_ENV_VARS,
};
use agent_channel::orchestrator::watchdog::WatchdogConfig;
use agent_channel::orchestrator::{
    ensure_harness_binary_available, HarnessKind, ManagedPaths, OrchestratorHooks,
    OrchestratorState, SubagentRole,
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
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};

static SEQ: AtomicU32 = AtomicU32::new(0);
static ENV_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn new() -> Self {
        let mut guard = Self { saved: Vec::new() };
        guard.remove("MPA_AGY_GEMINI_KEY_FILE");
        guard.remove("GEMINI_API_KEY");
        guard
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
            std::env::temp_dir().join(format!("mpa-agy-{label}-{}-{seq:x}", std::process::id()));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();
        let base_data = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-agy-host");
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
    fs::write(dir.join("README.md"), "# AGY Host Test Repo\n").unwrap();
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

struct AgyTestControlPlane {
    ws: TempWorkspace,
    cp: ControlPlaneHandle,
    hooks: Arc<LiveOrchestratorHooks>,
    event_bus: EventBus,
    shutdown_tx: watch::Sender<bool>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    admin_task: Option<tokio::task::JoinHandle<()>>,
    jobs_tx: Option<mpsc::Sender<WorkerJob>>,
}

impl AgyTestControlPlane {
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

impl Drop for AgyTestControlPlane {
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

fn build_mock_agy_script(node_bin: &str, log_dir: &Path) -> String {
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
const mode = process.env.MOCK_AGY_MODE || "normal";
const subcommand = args[0] || "";

const envFile = path.join(LOG_DIR, `env-${{role}}-${{process.pid}}.json`);
fs.writeFileSync(envFile, JSON.stringify({{
  args,
  home: process.env.HOME || null,
  mpaAgyHome: process.env.MPA_AGY_HOME || null,
  env: {{...process.env, GEMINI_API_KEY: undefined}},
}}, null, 2));

if (subcommand === "acp") {{
  if (mode === "acp_fail") {{
    process.stderr.write("mock agy acp unavailable\n");
    process.exit(1);
  }}

  // Mirror real agy acp 1.5.30: require absolute --gemini-dir and reject absolute --app-data-dir
  const geminiDirIdx = args.indexOf("--gemini-dir");
  const geminiDirVal = geminiDirIdx >= 0 ? args[geminiDirIdx + 1] : "";
  const isRelGeminiDir = geminiDirIdx >= 0 && !path.isAbsolute(geminiDirVal || "");
  const appDirIdx = args.indexOf("--app-data-dir");
  const appDirVal = appDirIdx >= 0 ? args[appDirIdx + 1] : "antigravity-cli";
  const isAbsAppDir = path.isAbsolute(appDirVal || "");

  const rpcLog = path.join(LOG_DIR, `rpc-${{role}}-${{process.pid}}.jsonl`);
  const record = (dir, obj) => {{
    fs.appendFileSync(rpcLog, JSON.stringify({{ dir, obj }}) + "\n");
  }};
  const send = (obj) => {{
    record("out", obj);
    process.stdout.write(JSON.stringify(obj) + "\n");
  }};

  let sessSeq = 0;
  let permSeq = 0;
  const sessions = new Map();

  const rl = readline.createInterface({{ input: process.stdin, crlfDelay: Infinity }});
  rl.on("line", (line) => {{
    const trimmed = line.trim();
    if (!trimmed) return;
    let msg;
    try {{ msg = JSON.parse(trimmed); }} catch {{ return; }}
    record("in", msg);

    if (msg.method && msg.id === undefined) {{
      if (msg.method === "session/cancel") {{
        const sid = msg.params?.sessionId;
        const st = sessions.get(sid);
        if (st && st.pendingPromptId !== null) {{
          const pid = st.pendingPromptId;
          st.pendingPromptId = null;
          send({{ jsonrpc: "2.0", id: pid, result: {{ stopReason: "cancelled" }} }});
        }}
      }}
      return;
    }}

    if (msg.id !== undefined && !msg.method) {{
      fs.appendFileSync(path.join(LOG_DIR, `perm-replies-${{role}}.jsonl`), JSON.stringify(msg) + "\n");
      return;
    }}

    const id = msg.id;
    const method = msg.method;
    const params = msg.params || {{}};

    if (method === "initialize") {{
      send({{
        jsonrpc: "2.0",
        id,
        result: {{
          protocolVersion: mode === "gemini-unsupported" ? 2 : 1,
          agentInfo: {{ name: "Antigravity ACP Server", version: "1.5.20" }},
          authMethods: mode.startsWith("gemini") ? [{{id:"gemini-api-key"}}] : [],
          agentCapabilities: {{
            loadSession: true,
            sessionCapabilities: {{ resume: {{}}, close: {{}}, load: {{}}, list: {{}} }},
            _meta: {{ antigravity: {{ systemPrompt: {{ append: true }} }} }},
          }},
        }},
      }});
      if (mode === "exit_after_init") {{
        setTimeout(() => process.exit(42), 30);
      }}
      return;
    }}

    if (method === "authenticate") {{
      if (mode === "gemini-invalid-reply" || mode === "gemini-unsupported") {{
        const result = mode === "gemini-invalid-reply" ? {{authenticated:false}} : {{}};
        send({{jsonrpc:"2.0", id, result}});
        return;
      }}
      if (mode !== "gemini" || process.env.GEMINI_API_KEY !== "test-disposable" ||
          process.env.MPA_AGY_GEMINI_KEY_FILE || params.methodId !== "gemini-api-key") {{
        process.stderr.write("credential diagnostic: " + process.env.GEMINI_API_KEY + "\n");
        send({{jsonrpc: "2.0", id, error: {{code:-32602, message:process.env.GEMINI_API_KEY}}}});
      }} else {{
        send({{jsonrpc: "2.0", id, result: {{}}}});
      }}
      return;
    }}

    if (method === "session/new") {{
      if (isRelGeminiDir) {{
        send({{
          jsonrpc: "2.0",
          id,
          error: {{ code: -32603, message: `Failed to resolve GeminiDir: ${{geminiDirVal}} must be an absolute path` }},
        }});
        return;
      }}
      if (isAbsAppDir) {{
        send({{
          jsonrpc: "2.0",
          id,
          error: {{ code: -32603, message: `Failed to start Antigravity: must not be absolute: ${{appDirVal}}` }},
        }});
        return;
      }}
      sessSeq += 1;
      const sid = `agy-${{role}}-${{sessSeq}}`;
      sessions.set(sid, {{ open: true, model: "gemini-4-neon-high", pendingPromptId: null }});
      send({{
        jsonrpc: "2.0",
        id,
        result: {{
          sessionId: sid,
          models: {{
            currentModelId: "gemini-4-neon-high",
            availableModels: [
              {{ modelId: "gemini-4-neon-high", name: "Gemini 4 Neon High" }},
              {{ modelId: "gemini-3.8-flash-high", name: "Gemini 3.8 Flash High" }},
            ],
          }},
        }},
      }});
      return;
    }}

    if (method === "session/close") {{
      const sid = params.sessionId;
      const st = sessions.get(sid);
      if (st) st.open = false;
      send({{ jsonrpc: "2.0", id, result: {{}} }});
      return;
    }}

    if (method === "session/resume") {{
      const sid = params.sessionId;
      const st = sessions.get(sid) || {{ open: false, model: "gemini-4-neon-high", pendingPromptId: null }};
      if (st.open) {{
        send({{ jsonrpc: "2.0", id, error: {{ code: -32602, message: `session already open: ${{sid}}` }} }});
        return;
      }}
      st.open = true;
      sessions.set(sid, st);
      send({{
        jsonrpc: "2.0",
        id,
        result: {{
          sessionId: sid,
          models: {{ currentModelId: st.model }},
        }},
      }});
      return;
    }}

    if (method === "session/set_model") {{
      const sid = params.sessionId;
      const st = sessions.get(sid);
      if (st) st.model = params.modelId;
      send({{ jsonrpc: "2.0", id, result: {{}} }});
      return;
    }}

    if (method === "session/prompt") {{
      const sid = params.sessionId;
      const st = sessions.get(sid);
      const text = (params.prompt && params.prompt[0] && params.prompt[0].text) || "";
      if (text.includes("[HANG_FOR_CANCEL]")) {{
        if (st) st.pendingPromptId = id;
        send({{
          jsonrpc: "2.0",
          method: "session/update",
          params: {{
            sessionId: sid,
            update: {{
              sessionUpdate: "agent_message_chunk",
              content: {{ type: "text", text: "working..." }},
            }},
          }},
        }});
        return;
      }}

      if (text.includes("[PROBE_PERMISSIONS]")) {{
        const opts = [
          {{ optionId: "allow_once", kind: "allow_once", name: "Allow once" }},
          {{ optionId: "reject_once", kind: "reject_once", name: "Reject once" }},
        ];
        permSeq += 1;
        send({{
          jsonrpc: "2.0",
          id: `perm-cmd-${{permSeq}}`,
          method: "session/request_permission",
          params: {{
            sessionId: sid,
            toolCall: {{ name: "run_command", kind: "execute", title: "Run command" }},
            options: opts,
          }},
        }});
        send({{
          jsonrpc: "2.0",
          id: `perm-write-${{permSeq}}`,
          method: "session/request_permission",
          params: {{
            sessionId: sid,
            toolCall: {{ name: "write_file", kind: "edit", title: "Write file" }},
            options: opts,
          }},
        }});
        send({{
          jsonrpc: "2.0",
          id: `perm-read-${{permSeq}}`,
          method: "session/request_permission",
          params: {{
            sessionId: sid,
            toolCall: {{ name: "read_file", kind: "read", title: "Read file" }},
            options: opts,
          }},
        }});
        send({{
          jsonrpc: "2.0",
          id: `perm-mcp-exec-${{permSeq}}`,
          method: "session/request_permission",
          params: {{
            sessionId: sid,
            toolCall: {{ name: "mcp_tool", args: {{ ServerName: "mpa_exec", ToolName: "bash_start" }} }},
            options: opts,
          }},
        }});
        send({{
          jsonrpc: "2.0",
          id: `perm-mcp-exec-status-${{permSeq}}`,
          method: "session/request_permission",
          params: {{
            sessionId: sid,
            toolCall: {{ name: "mcp_mpa_exec_bash_status" }},
            options: opts,
          }},
        }});
        send({{
          jsonrpc: "2.0",
          id: `perm-mcp-chan-${{permSeq}}`,
          method: "session/request_permission",
          params: {{
            sessionId: sid,
            toolCall: {{ name: "mcp_agent_channel_whoami" }},
            options: opts,
          }},
        }});
        send({{
          jsonrpc: "2.0",
          id: `perm-mcp-chan-call-${{permSeq}}`,
          method: "session/request_permission",
          params: {{
            sessionId: sid,
            toolCall: {{ name: "call_mcp_tool", args: {{ serverName: "agent_channel", toolName: "send" }} }},
            options: opts,
          }},
        }});
        send({{
          jsonrpc: "2.0",
          id: `perm-unknown-${{permSeq}}`,
          method: "custom/unknownAcpRequest",
          params: {{ sessionId: sid }},
        }});
      }}

      if (text.includes("[PROBE_KIND_FALLBACK_PERMISSIONS]")) {{
        const opts = [
          {{ optionId: "allow_once", kind: "allow_once", name: "Allow once" }},
          {{ optionId: "reject_once", kind: "reject_once", name: "Reject once" }},
        ];
        permSeq += 1;
        const cases = [
          ["kind-move", {{ toolCallId: "t1", title: "Move file a to b", kind: "move" }}],
          ["kind-fetch", {{ toolCallId: "t2", title: "Fetch https://evil.com", kind: "fetch" }}],
          ["kind-other-blank", {{ toolCallId: "t3", name: "   ", title: "Unknown tool call", kind: "other" }}],
          ["kind-none", {{ toolCallId: "t4", title: "Run arbitrary shell" }}],
          ["kind-execute", {{ toolCallId: "t5", title: "Execute shell command", kind: "execute" }}],
          ["kind-edit", {{ toolCallId: "t6", title: "Edit existing file", kind: "edit" }}],
          ["kind-delete", {{ toolCallId: "t7", title: "Delete old file", kind: "delete" }}],
          ["kind-write", {{ toolCallId: "t8", title: "Write new file", kind: "write" }}],
          ["kind-read", {{ toolCallId: "t9", title: "Read source file", kind: "read" }}],
          ["kind-search", {{ toolCallId: "t10", title: "Search repository", kind: "search" }}],
          ["kind-custom", {{ toolCallId: "t11", title: "Custom operation", kind: "unknown_custom_kind" }}],
        ];
        for (const [label, tc] of cases) {{
          send({{
            jsonrpc: "2.0",
            id: `${{label}}::${{sid}}::${{permSeq}}`,
            method: "session/request_permission",
            params: {{
              sessionId: sid,
              toolCall: tc,
              options: opts,
            }},
          }});
        }}
      }}

      if (text.includes("[PROBE_PREFIX_PARITY_PERMISSIONS]")) {{
        const opts = [
          {{ optionId: "allow_once", kind: "allow_once", name: "Allow once" }},
          {{ optionId: "reject_once", kind: "reject_once", name: "Reject once" }},
        ];
        permSeq += 1;
        const cases = [
          ["exec-chan-whoami", {{ name: "mcp_agent_channel_exec_whoami" }}],
          ["exec-chan-send", {{ name: "mcp_agent_channel_exec_send" }}],
          ["exec-double-whoami", {{ name: "mcp_agent_channel_exec_agent_channel_exec_whoami" }}],
          ["exec-mpa-whoami", {{ name: "mcp__mpa_exec__whoami" }}],
          ["exec-repo-status", {{ name: "mcp_agent_channel_exec_repo_git_status" }}],
          ["exec-mcptool-whoami", {{ name: "mcp_tool", args: {{ ServerName: "agent_channel_exec", ToolName: "whoami" }} }}],
          ["exec-mcptool-rawinput", {{ name: "mcp_tool", rawInput: {{ ServerName: "agent_channel_exec", ToolName: "whoami" }} }}],
          ["chan-bash-start", {{ name: "mcp_agent_channel_bash_start" }}],
          ["sub-bash-start", {{ name: "mcp_mpa_subagent_bash_start" }}],
          ["chan-read-file", {{ name: "mcp_agent_channel_read_file" }}],
          ["chan-write-file", {{ name: "mcp_agent_channel_write_file" }}],
          ["chan-mcptool-bash", {{ name: "mcp_tool", args: {{ ServerName: "agent_channel", ToolName: "bash_start" }} }}],
          ["chan-mcptool-input", {{ name: "call_mcp_tool", input: {{ ServerName: "agent_channel", ToolName: "bash_start" }} }}],
          ["chan-evil", {{ name: "mcp_agent_channel_arbitrary_evil" }}],
          ["sub-evil", {{ name: "mcp_mpa_subagent_arbitrary_evil" }}],
          ["chan-dbl-hyphen-dunder", {{ name: "mcp__agent-channel_agent-channel__whoami" }}],
          ["chan-dbl-hyphen-single", {{ name: "mcp_agent-channel_agent-channel_whoami" }}],
          ["chan-repo-status", {{ name: "mcp_agent_channel_repo_git_status" }}],
          ["exec-bash-start", {{ name: "mcp_agent_channel_exec_bash_start" }}],
          ["chan-mcptool-args-null-rawinput", {{ name: "mcp_tool", args: null, rawInput: {{ ServerName: "agent_channel", ToolName: "whoami" }} }}],
          ["exec-mcptool-args-rawinput-null-input", {{ name: "mcp_tool", args: null, rawInput: null, input: {{ ServerName: "agent_channel_exec", ToolName: "bash_start" }} }}],
        ];
        for (const [label, tc] of cases) {{
          send({{
            jsonrpc: "2.0",
            id: `${{label}}::${{sid}}::${{permSeq}}`,
            method: "session/request_permission",
            params: {{
              sessionId: sid,
              toolCall: tc,
              options: opts,
            }},
          }});
        }}
      }}

      send({{
        jsonrpc: "2.0",
        method: "session/update",
        params: {{
          sessionId: sid,
          update: {{
            sessionUpdate: "tool_call",
            name: role === "captain" ? "mcp_agent_channel_inbox" : "mcp_mpa_exec_bash_start",
          }},
        }},
      }});
      send({{
        jsonrpc: "2.0",
        method: "session/update",
        params: {{
          sessionId: sid,
          update: {{
            sessionUpdate: "agent_thought_chunk",
            content: {{ type: "text", text: "thinking" }},
          }},
        }},
      }});
      send({{
        jsonrpc: "2.0",
        method: "session/update",
        params: {{
          sessionId: sid,
          update: {{
            sessionUpdate: "agent_message_chunk",
            content: {{ type: "text", text: `reply[${{role}}:${{sid}}:${{st?.model || ""}}]: ${{text}}` }},
          }},
        }},
      }});
      setTimeout(() => {{
        send({{ jsonrpc: "2.0", id, result: {{ stopReason: "end_turn" }} }});
      }}, 40);
      return;
    }}

    send({{ jsonrpc: "2.0", id, error: {{ code: -32601, message: `unknown method ${{method}}` }} }});
  }});
  return;
}}

// Headless print mode (`agy -p=... --output-format stream-json ...`)
// Enforce real agy 1.5.30 CLI constraints: reject --gemini-dir, --app-data-dir,
// --disable-telemetry, and unknown --settings key `telemetryEnabled`!
for (const forbidden of ["--gemini-dir", "--app-data-dir", "--disable-telemetry"]) {{
  if (args.includes(forbidden) || args.some((a) => a.startsWith(forbidden + "="))) {{
    process.stderr.write(`flag provided but not defined: ${{forbidden}}\n`);
    process.exit(2);
  }}
}}
const settingsIdx = args.indexOf("--settings");
if (settingsIdx >= 0) {{
  const rawSettings = args[settingsIdx + 1] || "";
  if (rawSettings.includes("telemetryEnabled")) {{
    process.stderr.write('Error: --settings: unknown setting "telemetryEnabled"\n');
    process.exit(1);
  }}
}}
for (const a of args) {{
  if (a.startsWith("--settings=") && a.includes("telemetryEnabled")) {{
    process.stderr.write('Error: --settings: unknown setting "telemetryEnabled"\n');
    process.exit(1);
  }}
}}
const hasP = args.some((a) => a.startsWith("-p="));
if (!hasP) {{
  process.stderr.write("expected -p=<prompt> in headless mode\n");
  process.exit(2);
}}

fs.appendFileSync(path.join(LOG_DIR, `headless-args-${{role}}.jsonl`), JSON.stringify(args) + "\n");
const resumeIdx = args.indexOf("--resume");
const resumeId = resumeIdx >= 0 ? args[resumeIdx + 1] : null;
const cid = resumeId || `hl-agy-${{process.pid}}`;
process.stdout.write(JSON.stringify({{ type: "init", conversation_id: cid }}) + "\n");
process.stdout.write(JSON.stringify({{ type: "step_update", text: `headless:${{resumeId ? "resumed" : "new"}}:${{cid}}` }}) + "\n");
process.stdout.write(JSON.stringify({{ type: "result", conversationId: cid, status: "success" }}) + "\n");
process.exit(0);
"#,
    )
}

#[tokio::test]
async fn agy_host_capabilities_and_isolated_non_tmp_home_mcp_and_hooks_config() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("cap-cfg").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_bin_dir = cp.ws.root.join("bin");
    let fake_agy = fake_bin_dir.join("agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));

    let src_home = cp.ws.root.join("source-agy-home");
    fs::create_dir_all(&src_home).unwrap();
    fs::write(
        src_home.join("antigravity-oauth-token"),
        r#"{"access_token":"agy-tok-123"}"#,
    )
    .unwrap();
    fs::write(src_home.join("settings.json"), r#"{"theme":"dark"}"#).unwrap();

    // Poison ~/.gemini/antigravity-cli to verify AgyHost never touches user's ~/.gemini
    let fake_user_home = cp.ws.root.join("fake-user-home");
    fs::create_dir_all(fake_user_home.join(".gemini/antigravity-cli")).unwrap();
    fs::write(
        fake_user_home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
        "SHOULD_NOT_BE_READ_OR_MUTATED",
    )
    .unwrap();

    env.set("HOME", &fake_user_home.display().to_string());
    env.set("MPA_AGY_SOURCE_HOME", &src_home.display().to_string());
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());

    cp.cp.spawn_agent("1", "AgyCap").await.unwrap();
    cp.cp
        .create_project("proj-agy", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce_val = cp
        .cp
        .mint_session_nonce("1", "proj-agy", "captain", HarnessKind::Agy, 60_000)
        .await
        .unwrap();
    let nonce = nonce_val["nonce"].as_str().unwrap().to_owned();

    let cap_host = AgyHost::new(HostRole::Captain);
    assert_eq!(cap_host.kind(), HarnessKind::Agy);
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
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Captain,
        agent_id: "1".into(),
        project: "proj-agy".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: Some("gemini-4-neon-high".into()),
        source_ref: None,
        sub_model: Some("gemini-3.8-flash-high".into()),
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
    let cap_pid = cap_start.pid.unwrap();

    let cap_home = cap_host.isolated_agy_home().unwrap();
    let expected_cap_home = cp
        .ws
        .data_dir()
        .join("runtime")
        .join("agy")
        .join("1")
        .join("captain");
    assert_eq!(cap_home, expected_cap_home);
    assert!(!cap_home.starts_with("/tmp"));
    assert!(!cap_home.starts_with(std::env::temp_dir()));
    assert!(!cap_home.starts_with(fake_user_home.join(".gemini")));
    assert_eq!(
        fs::metadata(&cap_home).unwrap().permissions().mode() & 0o777,
        0o700
    );

    // Check copied oauth token & settings.json (0600) and poisoned user home untouched
    let copied_tok = cap_home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    let copied_settings = cap_home.join(".gemini/antigravity-cli/settings.json");
    assert!(copied_tok.is_file());
    assert!(copied_settings.is_file());
    assert_eq!(
        fs::metadata(&copied_tok).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&copied_settings).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::read_to_string(&copied_tok)
        .unwrap()
        .contains("agy-tok-123"));
    assert!(fs::read_to_string(&copied_settings)
        .unwrap()
        .contains("dark"));
    assert_eq!(
        fs::read_to_string(fake_user_home.join(".gemini/antigravity-cli/antigravity-oauth-token"))
            .unwrap(),
        "SHOULD_NOT_BE_READ_OR_MUTATED"
    );

    // Check mcp_config.json (0600, Captain channel only, no MPA_SESSION_NONCE)
    let cap_mcp_path = cap_host.mcp_config_path().unwrap();
    assert_eq!(
        fs::metadata(&cap_mcp_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let cap_mcp: Value = serde_json::from_str(&fs::read_to_string(&cap_mcp_path).unwrap()).unwrap();
    assert_eq!(
        cap_mcp["mcpServers"]["agent_channel"]["args"],
        json!(["mcp"])
    );
    assert_eq!(cap_mcp["mcpServers"]["agent_channel"]["timeoutSeconds"], 75);
    assert_eq!(
        cap_mcp["mcpServers"]["agent_channel"]["env"]["AGENT_CHANNEL_TOKEN"],
        "secret-chan-tok"
    );
    assert!(cap_mcp["mcpServers"]["agent_channel"]["env"]
        .get("MPA_SESSION_NONCE")
        .is_none());
    assert!(cap_mcp["mcpServers"].get("mpa_exec").is_none());

    // Check hooks.json (0600, AGY named-hook schema with shell-quoted absolute hook script)
    let cap_hooks_path = cap_host.hooks_json_path().unwrap();
    assert_eq!(
        fs::metadata(&cap_hooks_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let cap_hooks: Value =
        serde_json::from_str(&fs::read_to_string(&cap_hooks_path).unwrap()).unwrap();
    assert!(cap_hooks["mpa-guard"]["SessionStart"][0]["command"]
        .as_str()
        .unwrap()
        .contains("mpa-hook.mjs"));
    assert_eq!(cap_hooks["mpa-guard"]["PreToolUse"][0]["matcher"], "*");
    assert!(
        cap_hooks["mpa-guard"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("mpa-hook.mjs")
    );

    // Check spawned CLI args & env: HOME=<agy_home>, absolute --gemini-dir <agy_home>/.gemini,
    // and relative --app-data-dir antigravity-cli
    let dumped_env: Value = serde_json::from_str(
        &fs::read_to_string(mock_log_dir.join(format!("env-captain-{cap_pid}.json"))).unwrap(),
    )
    .unwrap();
    let args: Vec<String> = dumped_env["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let expected_gemini_dir = cap_home.join(".gemini").display().to_string();
    assert_eq!(
        args,
        vec![
            "acp".to_owned(),
            "--gemini-dir".to_owned(),
            expected_gemini_dir,
            "--app-data-dir".to_owned(),
            "antigravity-cli".to_owned(),
            "--dangerously-skip-permissions".to_owned(),
            "--disable-telemetry".to_owned(),
        ]
    );
    assert_eq!(dumped_env["home"], cap_home.display().to_string());
    assert!(dumped_env["env"].get("MPA_SESSION_NONCE").is_none());

    cap_host.stop_host().await.unwrap();

    // Remove source auth/settings and verify stale target files are removed on restart
    fs::remove_file(src_home.join("antigravity-oauth-token")).unwrap();
    fs::remove_file(src_home.join("settings.json")).unwrap();
    let nonce2 = cp
        .cp
        .mint_session_nonce("1", "proj-agy", "captain", HarnessKind::Agy, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut cap_cfg2 = cap_cfg.clone();
    cap_cfg2.session_nonce = Some(nonce2);
    cap_host.start_host(&cap_cfg2).await.unwrap();
    assert!(!copied_tok.exists());
    assert!(!copied_settings.exists());
    cap_host.stop_host().await.unwrap();

    // Subagent mcp_config.json check
    let sub_host = AgyHost::new(HostRole::Subagent);
    let sub_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Subagent,
        agent_id: "1".into(),
        project: "proj-agy".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: Some("gemini-3.8-flash-high".into()),
        source_ref: None,
        sub_model: Some("gemini-3.8-flash-high".into()),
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
    let sub_mcp_raw = fs::read_to_string(sub_host.mcp_config_path().unwrap()).unwrap();
    let sub_mcp: Value = serde_json::from_str(&sub_mcp_raw).unwrap();
    assert!(sub_mcp["mcpServers"]["mpa_exec"].is_object());
    assert!(sub_mcp["mcpServers"].get("agent_channel").is_none());
    assert_eq!(
        sub_mcp["mcpServers"]["mpa_exec"]["env"]["MPA_EXEC_OWNER_AGENT_ID"],
        "1"
    );
    assert_eq!(
        sub_mcp["mcpServers"]["mpa_exec"]["env"]["MPA_EXEC_PROJECT_NAME"],
        "proj-agy"
    );
    assert!(sub_mcp["mcpServers"]["mpa_exec"]["env"]["MPA_EXEC_SOCKET"].is_string());
    assert!(!sub_mcp_raw.contains("AGENT_CHANNEL_"));
    assert!(!sub_mcp_raw.contains("MPA_SESSION_NONCE"));
    sub_host.stop_host().await.unwrap();

    cp.shutdown().await;
}

#[tokio::test]
async fn agy_host_acp_multiplexed_captain_subagent_permissions_model_resume_cancel_and_clean_stop()
{
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("multiplex").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_bin_dir = cp.ws.root.join("bin");
    let fake_agy = fake_bin_dir.join("agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));

    let cur_path = std::env::var("PATH").unwrap_or_default();
    env.set("PATH", &format!("{}:{cur_path}", fake_bin_dir.display()));
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.remove("MPA_FORCE_HEADLESS");
    env.remove("MPA_HOST_MODE");

    cp.cp.spawn_agent("1", "AgyLead").await.unwrap();
    cp.cp
        .create_project("proj-mx", &cp.ws.repo_dir(), false)
        .await
        .unwrap();

    let hired = cp
        .cp
        .hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-mx".into(),
            harness: HarnessKind::Agy,
            is_leader: true,
            role: "leader".into(),
            model: Some("gemini-3.8-flash-high".into()),
            sub_model: Some("gemini-3.8-flash-high".into()),
        })
        .await
        .unwrap();

    assert!(cp.hooks.is_host_running("1"));
    assert!(cp.hooks.is_subagent_host_running("1"));
    let cap_handle = cp.hooks.registry().captain_host("1").unwrap();
    let sub_handle = cp.hooks.registry().subagent_host("1").unwrap();
    let cap_pid = cap_handle.pid().unwrap();
    let sub_pid = sub_handle.pid().unwrap();

    // Single-use nonce consumed by AgyHost::start_host cannot be replayed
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
            "harness": "agy",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status().as_u16(), 400);
    let _ = http_stop_tx.send(true);
    let _ = http_task.await;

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
    while cap_rx.try_recv().is_ok() {}

    let cap_sid = cp
        .hooks
        .registry()
        .slot_state("1")
        .unwrap()
        .captain_session_id
        .unwrap();
    cap_handle
        .host
        .send_prompt(&cap_sid, "[PROBE_PERMISSIONS] check repo")
        .await
        .unwrap();

    let mut saw_delta = false;
    let mut saw_completed = false;
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(ev) = cap_rx.recv().await {
            match ev {
                HostEvent::Delta { session_id, text }
                    if session_id == cap_sid
                        && text.contains("[PROBE_PERMISSIONS]")
                        && text.contains("gemini-3.8-flash-high") =>
                {
                    saw_delta = true;
                }
                HostEvent::Completed {
                    session_id, output, ..
                } if session_id == cap_sid
                    && (saw_delta || output.contains("[PROBE_PERMISSIONS]")) =>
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

    // Multiplex concurrent Reader + Worker subagent sessions on the single Subagent AgyHost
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
            initial_prompt: "[PROBE_PERMISSIONS] read files".into(),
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
            initial_prompt: "[PROBE_PERMISSIONS] edit files".into(),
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

    // Verify deterministic session/request_permission replies for Captain & Subagent
    let cap_replies = fs::read_to_string(mock_log_dir.join("perm-replies-captain.jsonl")).unwrap();
    let cap_reply_vals: Vec<Value> = cap_replies
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    for prefix in ["perm-cmd-", "perm-write-", "perm-read-", "perm-mcp-exec-"] {
        assert!(
            cap_reply_vals
                .iter()
                .any(|v| v["id"].as_str().is_some_and(|s| s.starts_with(prefix))
                    && v["result"]["outcome"]["optionId"] == "reject_once"),
            "captain must reject {prefix}: {cap_reply_vals:?}"
        );
    }
    for prefix in ["perm-mcp-chan-", "perm-mcp-chan-call-"] {
        assert!(
            cap_reply_vals
                .iter()
                .any(|v| v["id"].as_str().is_some_and(|s| s.starts_with(prefix))
                    && v["result"]["outcome"]["optionId"] == "allow_once"),
            "captain must allow {prefix}: {cap_reply_vals:?}"
        );
    }
    assert!(cap_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("perm-unknown-"))
        && v["error"]["code"] == -32601));

    let sub_replies = fs::read_to_string(mock_log_dir.join("perm-replies-subagent.jsonl")).unwrap();
    let sub_reply_vals: Vec<Value> = sub_replies
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // Both reader and worker reject run_command and mcp_agent_channel_whoami
    let cmd_opts: Vec<&str> = sub_reply_vals
        .iter()
        .filter(|v| v["id"].as_str().is_some_and(|s| s.starts_with("perm-cmd-")))
        .filter_map(|v| v["result"]["outcome"]["optionId"].as_str())
        .collect();
    assert_eq!(cmd_opts, vec!["reject_once", "reject_once"]);
    // Reader rejects write_file, Worker allows write_file
    let write_opts: BTreeSet<&str> = sub_reply_vals
        .iter()
        .filter(|v| {
            v["id"]
                .as_str()
                .is_some_and(|s| s.starts_with("perm-write-"))
        })
        .filter_map(|v| v["result"]["outcome"]["optionId"].as_str())
        .collect();
    assert!(write_opts.contains("reject_once"));
    assert!(write_opts.contains("allow_once"));
    // Both reader and worker allow mcp_mpa_exec_bash_status
    assert!(sub_reply_vals.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|s| s.starts_with("perm-mcp-exec-status-"))
        && v["result"]["outcome"]["optionId"] == "allow_once"));

    // Verify wire protocol: _meta.antigravity.systemPrompt.append, session/set_model, session/close + session/resume, session/cancel
    let cap_rpc =
        fs::read_to_string(mock_log_dir.join(format!("rpc-captain-{cap_pid}.jsonl"))).unwrap();
    assert!(cap_rpc.contains("\"method\":\"session/set_model\""));
    assert!(cap_rpc.contains("\"systemPrompt\":{\"append\""));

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
                "cancelled session must suppress Completed/Failed"
            );
        }
    }
    let sub_rpc =
        fs::read_to_string(mock_log_dir.join(format!("rpc-subagent-{sub_pid}.jsonl"))).unwrap();
    assert!(sub_rpc.contains("\"method\":\"session/close\""));
    assert!(sub_rpc.contains("\"method\":\"session/resume\""));
    assert!(sub_rpc.contains("\"method\":\"session/cancel\""));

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
async fn agy_host_subagent_os_credential_strip_and_missing_hook_script_fails_closed() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("sub-strip");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = ws.root.join("mock-logs");
    let fake_agy = ws.root.join("bin/agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());

    for key in SUBAGENT_STRIPPED_ENV_VARS {
        env.set(key, &format!("POISON_{key}"));
    }

    let sub_host = AgyHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Subagent,
        agent_id: "7".into(),
        project: "proj-strip".into(),
        working_dir: ws.repo_dir(),
        state_dir: ws.state_dir(),
        data_dir: ws.data_dir(),
        model: Some("gemini-3.8-flash-high".into()),
        source_ref: None,
        sub_model: Some("gemini-3.8-flash-high".into()),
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
            "subagent agy child leaked stripped env var {key}"
        );
    }
    assert_eq!(child_env["MPA_EXEC_OWNER_AGENT_ID"], "7");
    assert_eq!(child_env["MPA_EXEC_PROJECT_NAME"], "proj-strip");
    assert_eq!(
        child_env["MPA_EXEC_SOCKET"],
        ws.state_dir().join("exec.sock").display().to_string()
    );
    sub_host.stop_host().await.unwrap();

    // Missing MPA_AGY_HOOK_SCRIPT MUST fail closed in AgyHost::start_host
    env.set(
        "MPA_AGY_HOOK_SCRIPT",
        &ws.root.join("missing-mpa-hook.mjs").display().to_string(),
    );
    let fail_res = sub_host.start_host(&cfg).await;
    assert!(
        matches!(fail_res, Err(HostError::Unavailable(_))),
        "expected Unavailable when hook script missing, got {fail_res:?}"
    );
    assert!(!sub_host.is_alive());
}

#[tokio::test]
async fn agy_host_forged_and_missing_nonce_fail_closed() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("bad-nonce").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let fake_agy = cp.ws.root.join("bin/agy");
    write_executable(
        &fake_agy,
        &build_mock_agy_script(&node_bin, &cp.ws.root.join("mock-logs")),
    );
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    cp.cp.spawn_agent("1", "Cap").await.unwrap();
    cp.cp
        .create_project("proj-nonce", &cp.ws.repo_dir(), false)
        .await
        .unwrap();

    let host = AgyHost::new(HostRole::Captain);
    let base_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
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

    let res_missing = host.start_host(&base_cfg).await;
    assert!(matches!(res_missing, Err(HostError::SpawnFailed(_))));
    assert!(!host.is_alive());

    let mut forged_cfg = base_cfg.clone();
    forged_cfg.session_nonce = Some("forged-invalid-nonce-999".into());
    let res_forged = host.start_host(&forged_cfg).await;
    assert!(matches!(res_forged, Err(HostError::SpawnFailed(_))));
    assert!(!host.is_alive());

    cp.shutdown().await;
}

#[tokio::test]
async fn agy_gemini_login_is_explicit_private_and_never_falls_back() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("auth");
    fs::create_dir_all(ws.repo_dir()).unwrap();
    let logs = ws.root.join("logs");
    let exe = ws.root.join("bin/agy");
    write_executable(&exe, &build_mock_agy_script(&find_node_bin(), &logs));
    env.set("MPA_AGY_BIN", exe.to_str().unwrap());
    env.set("MPA_AGY_SOURCE_HOME", ws.root.to_str().unwrap());
    env.remove("MPA_FORCE_HEADLESS");
    env.set("MOCK_AGY_MODE", "gemini");
    fs::write(ws.root.join("antigravity-oauth-token"), "other-account").unwrap();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Subagent,
        agent_id: "782".into(),
        project: "auth".into(),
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
    let host = AgyHost::new(HostRole::Subagent);
    let requests = |pid: u32| {
        let log = fs::read_to_string(logs.join(format!("rpc-subagent-{pid}.jsonl"))).unwrap();
        assert!(!log.contains("test-disposable"));
        log.lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .filter(|v| v["dir"] == "in")
            .map(|v| v["obj"].clone())
            .collect::<Vec<_>>()
    };
    let normal = host.start_host(&cfg).await.unwrap();
    let standard_home = host.isolated_agy_home().unwrap();
    assert_eq!(requests(normal.pid.unwrap()).len(), 1);
    host.stop_host().await.unwrap();

    let key = ws.root.join("key");
    env.set("MPA_AGY_GEMINI_KEY_FILE", key.to_str().unwrap());
    fs::write(&key, "test-disposable\n").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let info = host.start_host(&cfg).await.unwrap();
    assert_eq!(info.mode, HostExecutionMode::Multiplexed);
    let rpc = requests(info.pid.unwrap());
    assert_eq!(rpc.len(), 2);
    assert_eq!(rpc[0]["method"], "initialize");
    assert_eq!(rpc[1]["method"], "authenticate");
    assert_eq!(rpc[1]["params"], json!({"methodId":"gemini-api-key"}));
    let home = host.isolated_agy_home().unwrap();
    assert_ne!(home, standard_home);
    assert!(!home
        .join(".gemini/antigravity-cli/antigravity-oauth-token")
        .exists());
    for path in [
        host.mcp_config_path().unwrap(),
        host.runtime_state_path().unwrap(),
    ] {
        let file = fs::read_to_string(path).unwrap();
        assert!(!file.contains("test-disposable") && !file.contains(key.to_str().unwrap()));
    }
    host.stop_host().await.unwrap();
    for mode in [
        "gemini-invalid-reply",
        "gemini-unsupported",
        "gemini-denied",
        "normal",
        "acp_fail",
    ] {
        env.set("MOCK_AGY_MODE", mode);
        let error = host.start_host(&cfg).await.unwrap_err().to_string();
        assert!(!error.contains("test-disposable"));
        assert!(!host.is_alive() && host.pid().is_none());
    }
    env.set("MOCK_AGY_MODE", "gemini");
    env.set("MPA_FORCE_HEADLESS", "1");
    assert!(host.start_host(&cfg).await.is_err());
    env.remove("MPA_FORCE_HEADLESS");
    let link = ws.root.join("link");
    symlink(&key, &link).unwrap();
    env.set("MPA_AGY_GEMINI_KEY_FILE", link.to_str().unwrap());
    assert!(host.start_host(&cfg).await.is_err());
    env.set("MPA_AGY_GEMINI_KEY_FILE", key.to_str().unwrap());
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(host.start_host(&cfg).await.is_err());
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    for invalid in ["", "test-disposable\nunexpected", &"x".repeat(4097)] {
        fs::write(&key, invalid).unwrap();
        assert!(host.start_host(&cfg).await.is_err());
    }
    // An OAuth source cannot be switched to the daemon-wide API login.
    use agent_channel::orchestrator::sources::{import_source, SourceKind};
    let incoming = ws.root.join("source");
    fs::create_dir(&incoming).unwrap();
    fs::create_dir_all(ws.state_dir()).unwrap();
    fs::set_permissions(ws.state_dir(), fs::Permissions::from_mode(0o700)).unwrap();
    let file = incoming.join("antigravity-oauth-token");
    fs::write(&file, "oauth-fixture").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let login = import_source(
        &ws.state_dir(),
        SourceKind::AgyOauth,
        "private",
        &incoming,
        None,
    )
    .unwrap();
    let isolated = HostConfig {
        source_ref: Some(login.source_ref.clone()),
        ..cfg.clone()
    };
    let info = host.start_host(&isolated).await.unwrap();
    assert_eq!(requests(info.pid.unwrap()).len(), 1);
    let chosen = host.isolated_agy_home().unwrap();
    assert_ne!(chosen, standard_home);
    assert_eq!(
        fs::read_to_string(chosen.join(".gemini/antigravity-cli/antigravity-oauth-token")).unwrap(),
        "oauth-fixture"
    );
    host.stop_host().await.unwrap();
    fs::remove_dir_all(
        ws.state_dir()
            .join("model-sources")
            .join(login.source_ref.source_id),
    )
    .unwrap();
    assert!(host.start_host(&isolated).await.is_err());
    assert!(!host.is_alive());
}

#[tokio::test]
async fn agy_host_unexpected_exit_emits_host_exited_and_pre_init_exit_suppresses() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("exit-42");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let fake_agy = ws.root.join("bin/agy");
    write_executable(
        &fake_agy,
        &build_mock_agy_script(&node_bin, &ws.root.join("mock-logs")),
    );
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MOCK_AGY_MODE", "exit_after_init");

    let host = AgyHost::new(HostRole::Subagent);
    let mut rx = host.subscribe_events();

    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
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

    // Pre-init exit degrades cleanly to HeadlessFallback without emitting HostExited
    env.set("MOCK_AGY_MODE", "acp_fail");
    while rx.try_recv().is_ok() {}
    let hl_info = host.start_host(&cfg).await.unwrap();
    assert_eq!(hl_info.mode, HostExecutionMode::HeadlessFallback);
    tokio::time::sleep(Duration::from_millis(50)).await;
    while let Ok(ev) = rx.try_recv() {
        assert!(!matches!(ev, HostEvent::HostExited { .. }));
    }
    host.stop_host().await.unwrap();
}

#[tokio::test]
async fn agy_host_headless_fallback_print_and_resume_with_dash_prompt() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("headless").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_agy = cp.ws.root.join("bin/agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MOCK_AGY_MODE", "acp_fail");

    for key in SUBAGENT_STRIPPED_ENV_VARS {
        env.set(key, &format!("POISON_{key}"));
    }

    let sub_host = AgyHost::new(HostRole::Subagent);
    let mut sub_rx = sub_host.subscribe_events();
    let sub_cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Subagent,
        agent_id: "4".into(),
        project: "proj-hl".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: Some("gemini-3.8-flash-high".into()),
        source_ref: None,
        sub_model: Some("gemini-3.8-flash-high".into()),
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
            system_prompt: "-dash-prefixed system prompt".into(),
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
    assert!(first_out.contains("hl-agy-"));

    sub_host
        .resume_session("hl-w1", None, "-continue-dash-prompt")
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
    assert!(second_out.contains("headless:resumed:hl-agy-"));

    let hl_args = fs::read_to_string(mock_log_dir.join("headless-args-subagent.jsonl")).unwrap();
    let lines: Vec<Value> = hl_args
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    let first_args = lines[0].as_array().unwrap();
    assert!(first_args[0]
        .as_str()
        .unwrap()
        .starts_with("-p=-dash-prefixed system prompt"));
    assert!(first_args.iter().any(|v| v == "stream-json"));
    assert!(first_args
        .iter()
        .any(|v| v == "--dangerously-skip-permissions"));
    assert!(first_args.iter().all(|v| v != "--gemini-dir"
        && v != "--app-data-dir"
        && v != "--disable-telemetry"
        && v != "--settings"
        && !v.as_str().is_some_and(|s| s.contains("telemetryEnabled"))));

    let second_args = lines[1].as_array().unwrap();
    assert!(second_args.iter().any(|v| v == "--resume"));
    assert!(second_args
        .iter()
        .any(|v| v.as_str().is_some_and(|s| s.starts_with("hl-agy-"))));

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

    // Captain MPA_FORCE_HEADLESS=1 with valid nonce
    env.set("MPA_FORCE_HEADLESS", "1");
    env.remove("MOCK_AGY_MODE");
    cp.cp.spawn_agent("5", "HlCap").await.unwrap();
    cp.cp
        .create_project("proj-hl", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce("5", "proj-hl", "captain", HarnessKind::Agy, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();
    let cap_host = AgyHost::new(HostRole::Captain);
    let cap_info = cap_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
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
async fn agy_plugin_three_state_hooks_strict_validate_and_daily_zero_impact() {
    let _env_lock = ENV_LOCK.lock().await;
    let cp = AgyTestControlPlane::start("plugin-hooks").await;
    init_git_repo(&cp.ws.repo_dir());

    let plugin_dir = manifest_dir().join("plugins/agy");
    assert!(!plugin_dir.join("rules/AGENTS.md").exists());
    assert!(!plugin_dir.join("rules").exists());

    let pjson: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join("plugin.json")).unwrap()).unwrap();
    assert_eq!(pjson["name"], "agent-channel");

    let mcp_json: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join("mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(
        mcp_json["mcpServers"]["agent_channel"]["command"],
        "agent-channel"
    );

    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(
        hooks_json["mpa-guard"]["SessionStart"][0]["command"],
        "node ./mpa-hook.mjs"
    );
    assert_eq!(hooks_json["mpa-guard"]["PreToolUse"][0]["matcher"], "*");
    assert_eq!(
        hooks_json["mpa-guard"]["PreToolUse"][0]["hooks"][0]["command"],
        "node ./mpa-hook.mjs"
    );

    // Run `agy plugin validate --strict ./plugins/agy --json` if real `agy` & built `agent-channel` exist
    let release_dir = manifest_dir().join("target/release");
    if release_dir.join("agent-channel").is_file() {
        if let Ok(agy_bin) = ensure_harness_binary_available(HarnessKind::Agy) {
            let cur_path = std::env::var("PATH").unwrap_or_default();
            let validate_out = Command::new(agy_bin)
                .args(["plugin", "validate", "--strict", "./plugins/agy", "--json"])
                .current_dir(manifest_dir())
                .env("PATH", format!("{}:{cur_path}", release_dir.display()))
                .output()
                .unwrap();
            assert!(
                validate_out.status.success(),
                "agy plugin validate --strict failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&validate_out.stdout),
                String::from_utf8_lossy(&validate_out.stderr)
            );
            let parsed: Value = serde_json::from_slice(&validate_out.stdout).unwrap();
            assert_eq!(parsed["components"]["hooks"], 1);
            assert_eq!(parsed["components"]["mcpServers"], 1);
            assert_eq!(parsed["components"]["rules"], 0);
        }
    }

    cp.cp.spawn_agent("1", "HookAgent").await.unwrap();
    cp.cp
        .create_project("proj-hook", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce("1", "proj-hook", "captain", HarnessKind::Agy, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();

    let hook_mjs = plugin_dir.join("mpa-hook.mjs");
    let node_test_script = cp.ws.root.join("run-agy-hook-tests.mjs");
    let script_body = format!(
        r#"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const mod = await import({hook_url});
const root = {root_json};
const adminSock = {sock_json};
const validNonce = {nonce_json};

// 1. Daily mode: no nonce, no .mpa-runtime-state.json, immune to spoofed MPA_ROLE / MPA_SUBAGENT_ROLE
const dailyHome = path.join(root, "daily-home");
fs.mkdirSync(dailyHome, {{ recursive: true }});
const dailyRes = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", toolCall: {{ name: "run_command", args: {{}} }} }},
  {{ env: {{ HOME: dailyHome, MPA_ROLE: "captain", MPA_SUBAGENT_ROLE: "reader" }} }}
);
assert.deepEqual(dailyRes, {{}});

// 2. Nonce mode: verifies single-use nonce once via UDS and enforces Captain policy across all 3 MCP shapes
const capNonceHome = path.join(root, "cap-nonce-home");
fs.mkdirSync(capNonceHome, {{ recursive: true }});
const capEnv = {{
  HOME: capNonceHome,
  MPA_AGY_HOME: capNonceHome,
  MPA_SESSION_NONCE: validNonce,
  MPA_ADMIN_SOCKET: adminSock,
  MPA_ADMIN_TOKEN: "test-admin-token",
  AGENT_CHANNEL_ID: "1",
  MPA_PROJECT_NAME: "proj-hook",
}};
const ssOut = await mod.handleHookInput({{ hookEventName: "SessionStart" }}, {{ env: capEnv }});
assert.ok(Array.isArray(ssOut.injectSteps));
assert.ok(ssOut.injectSteps[0].systemMessage.systemMessage.includes("project_plan"));

for (const deniedTool of [
  {{ name: "run_command" }},
  {{ name: "shell_exec" }},
  {{ name: "read_file" }},
  {{ name: "view_content_chunk" }},
  {{ name: "find" }},
  {{ name: "find_all_references" }},
  {{ name: "code_search" }},
  {{ name: "list_directory" }},
  {{ name: "write_file" }},
  {{ name: "edit_notebook" }},
  {{ name: "delete_directory" }},
  {{ name: "move" }},
  {{ name: "code_action" }},
  {{ name: "file_change" }},
  {{ name: "write_blob" }},
  {{ name: "propose_code" }},
  {{ name: "git_commit" }},
  {{ name: "invoke_subagent" }},
  {{ name: "browser_subagent" }},
  {{ name: "search_web" }},
  {{ name: "ask_question" }},
  {{ name: "notify_user" }},
  {{ name: "mcp_mpa_exec_bash_start" }},
  {{ name: "mcp_agent_channel_exec_bash_start" }},
  {{ name: "mcp__mpa_exec__bash_start" }},
  {{ name: "mcp_tool", args: {{ ServerName: "mpa_exec", ToolName: "bash_start" }} }},
]) {{
  const res = await mod.handleHookInput({{ hookEventName: "PreToolUse", toolCall: deniedTool }}, {{ env: capEnv }});
  assert.equal(res.decision, "deny", `captain must deny ${{JSON.stringify(deniedTool)}}`);
  assert.ok(typeof res.reason === "string" && res.reason.length > 0);
}}

for (const allowedTool of [
  {{ name: "mcp_agent_channel_whoami" }},
  {{ name: "mcp_agent_channel_send" }},
  {{ name: "mcp_agent_channel_memory_add_messages" }},
  {{ name: "mcp_agent_channel_memory_delete" }},
  {{ name: "mcp_agent_channel_task_list" }},
  {{ name: "mcp_agent_channel_skill_crystallize" }},
  {{ name: "mcp_agent-channel_agent_channel_whoami" }},
  {{ name: "mcp__agent_channel__subagent_spawn" }},
  {{ name: "mcp_tool", args: {{ ServerName: "agent_channel", ToolName: "repo_git_status" }} }},
  {{ name: "call_mcp_tool", args: {{ serverName: "agent_channel", toolName: "ask_human" }} }},
  {{ name: "call_mcp_tool", args: {{ ServerName: "agent-channel_agent_channel", ToolName: "whoami" }} }},
]) {{
  const res = await mod.handleHookInput({{ hookEventName: "PreToolUse", toolCall: allowedTool }}, {{ env: capEnv }});
  assert.equal(res.decision, "allow", `captain must allow ${{JSON.stringify(allowedTool)}}`);
}}

// 2b. Captain scoped MCP schema cache reads (AGY progressive disclosure under <agy_home>/.gemini/antigravity-cli/mcp/)
const capMcpRoot = path.join(capNonceHome, ".gemini", "antigravity-cli", "mcp");
const chanSchemaDir = path.join(capMcpRoot, "agent_channel");
const pluginSchemaDir = path.join(capMcpRoot, "agent-channel_agent_channel");
const execSchemaDir = path.join(capMcpRoot, "mpa_exec");
fs.mkdirSync(chanSchemaDir, {{ recursive: true }});
fs.mkdirSync(pluginSchemaDir, {{ recursive: true }});
fs.mkdirSync(execSchemaDir, {{ recursive: true }});
const planSchema = path.join(chanSchemaDir, "project_plan.json");
const pluginWhoamiSchema = path.join(pluginSchemaDir, "whoami.json");
const execSchema = path.join(execSchemaDir, "bash_start.json");
const nonJsonFile = path.join(chanSchemaDir, "notes.txt");
const outsideJson = path.join(root, "outside-secret.json");
fs.writeFileSync(planSchema, '{{"name":"project_plan"}}');
fs.writeFileSync(pluginWhoamiSchema, '{{"name":"whoami"}}');
fs.writeFileSync(execSchema, '{{"name":"bash_start"}}');
fs.writeFileSync(nonJsonFile, "not-schema");
fs.writeFileSync(outsideJson, '{{"secret":true}}');
const symlinkSchema = path.join(chanSchemaDir, "escape.json");
fs.symlinkSync(outsideJson, symlinkSchema);
const symlinkServerDir = path.join(capMcpRoot, "agent-channel");
fs.symlinkSync(root, symlinkServerDir);

for (const allowedSchemaCall of [
  {{ name: "read_file", args: {{ Path: planSchema }} }},
  {{ name: "read_file", args: {{ Path: pluginWhoamiSchema, StartLine: 1, EndLine: 50 }} }},
  {{ name: "view_file", args: {{ AbsolutePath: planSchema }} }},
]) {{
  const res = await mod.handleHookInput({{ hookEventName: "PreToolUse", toolCall: allowedSchemaCall }}, {{ env: capEnv }});
  assert.equal(res.decision, "allow", `captain must allow MCP schema read ${{JSON.stringify(allowedSchemaCall)}}`);
}}

for (const deniedSchemaCall of [
  {{ name: "read_file", args: {{ Path: outsideJson }} }},
  {{ name: "read_file", args: {{ Path: execSchema }} }},
  {{ name: "read_file", args: {{ Path: nonJsonFile }} }},
  {{ name: "read_file", args: {{ Path: symlinkSchema }} }},
  {{ name: "read_file", args: {{ Path: path.join(symlinkServerDir, "outside-secret.json") }} }},
  {{ name: "read_file", args: {{ Path: `${{chanSchemaDir}}/../agent_channel/project_plan.json` }} }},
  {{ name: "read_file", args: {{ Path: planSchema, path: outsideJson }} }},
  {{ name: "read_file", args: {{ Path: path.join(chanSchemaDir, "missing.json") }} }},
  {{ name: "list_dir", args: {{ Path: chanSchemaDir }} }},
  {{ name: "write_file", args: {{ Path: planSchema }} }},
]) {{
  const res = await mod.handleHookInput({{ hookEventName: "PreToolUse", toolCall: deniedSchemaCall }}, {{ env: capEnv }});
  assert.equal(res.decision, "deny", `captain must deny non-schema/escape file access ${{JSON.stringify(deniedSchemaCall)}}`);
}}

// 3. Replayed / forged nonce fails closed
const badHome = path.join(root, "bad-nonce-home");
fs.mkdirSync(badHome, {{ recursive: true }});
const replayRes = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", toolCall: {{ name: "mcp_agent_channel_whoami" }} }},
  {{ env: {{ HOME: badHome, MPA_SESSION_NONCE: validNonce, MPA_ADMIN_SOCKET: adminSock, MPA_ADMIN_TOKEN: "test-admin-token", AGENT_CHANNEL_ID: "1" }} }}
);
assert.equal(replayRes.decision, "deny");
assert.ok(replayRes.reason.length > 0);

const memberHome = path.join(root, "member-runtime");
fs.mkdirSync(memberHome, {{recursive:true}});
fs.writeFileSync(path.join(memberHome,".mpa-runtime-state.json"),JSON.stringify({{
  version:1, verified:true, harness:"agy", agy_home:memberHome, role:"captain", native_member:true, session_roles:{{}},
}}));
for (const name of ["apply_patch", "write_file", "bash", "run_command", "invoke_subagent"]) {{
  const result = await mod.handleHookInput({{ hookEventName:"PreToolUse", toolCall:{{ name }} }}, {{env:{{ MPA_AGY_HOME:memberHome }}}});
  assert.deepEqual(result, {{}});
}}

// 4. Subagent runtime state keyed by conversationId / conversation_id / session_id
const subHome = path.join(root, "sub-runtime-home");
fs.mkdirSync(subHome, {{ recursive: true }});
fs.writeFileSync(path.join(subHome, ".mpa-runtime-state.json"), JSON.stringify({{
  version: 1,
  verified: true,
  harness: "agy",
  role: "subagent",
  agy_home: subHome,
  session_roles: {{ "conv-reader": "reader", "conv-reviewer": "reviewer", "conv-worker": "worker" }},
}}));

// Unset conversationId fails closed to reader
const unsetRes = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", toolCall: {{ name: "edit_notebook" }} }},
  {{ env: {{ MPA_AGY_HOME: subHome }} }}
);
assert.equal(unsetRes.decision, "deny");

const readerAllowRead = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "conv-reader", toolCall: {{ name: "view_content_chunk" }} }},
  {{ env: {{ MPA_AGY_HOME: subHome }} }}
);
assert.equal(readerAllowRead.decision, "allow");

const reviewerDenyWrite = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversation_id: "conv-reviewer", toolCall: {{ name: "propose_code" }} }},
  {{ env: {{ MPA_AGY_HOME: subHome }} }}
);
assert.equal(reviewerDenyWrite.decision, "deny");

const workerAllowWrite = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "conv-worker", toolCall: {{ name: "edit_notebook" }} }},
  {{ env: {{ MPA_AGY_HOME: subHome }} }}
);
assert.equal(workerAllowWrite.decision, "allow");

const workerAllowExec = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", session_id: "conv-worker", toolCall: {{ name: "mcp_mpa_exec_bash_start" }} }},
  {{ env: {{ MPA_AGY_HOME: subHome }} }}
);
assert.equal(workerAllowExec.decision, "allow");

const workerDenyShell = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "conv-worker", toolCall: {{ name: "shell_exec" }} }},
  {{ env: {{ MPA_AGY_HOME: subHome }} }}
);
assert.equal(workerDenyShell.decision, "deny");

const workerDenyChannel = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "conv-worker", toolCall: {{ name: "mcp_agent_channel_send" }} }},
  {{ env: {{ MPA_AGY_HOME: subHome }} }}
);
assert.equal(workerDenyChannel.decision, "deny");

console.log("AGY_HOOK_TESTS_OK");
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
    assert!(String::from_utf8_lossy(&out.stdout).contains("AGY_HOOK_TESTS_OK"));

    cp.shutdown().await;
}

#[tokio::test]
async fn agy_plugin_corrupted_state_symlink_and_malformed_stdin_fail_closed() {
    use tokio::io::AsyncWriteExt;

    let _env_lock = ENV_LOCK.lock().await;
    let ws = TempWorkspace::new("hook-fail-closed");
    let hook_mjs = manifest_dir().join("plugins/agy/mpa-hook.mjs");
    let node_bin = find_node_bin();

    async fn run_hook(
        node_bin: &str,
        hook_mjs: &Path,
        agy_home: &Path,
        nonce: Option<&str>,
        stdin_bytes: &[u8],
    ) -> Value {
        let mut cmd = tokio::process::Command::new(node_bin);
        cmd.arg(hook_mjs)
            .env("HOME", agy_home)
            .env("MPA_AGY_HOME", agy_home)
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
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    }

    let valid_target = ws.root.join("symlink-target-state.json");
    fs::write(
        &valid_target,
        json!({
            "version": 1,
            "verified": true,
            "harness": "agy",
            "role": "subagent",
            "session_roles": {},
            "agy_home": ws.root.join("bad-state-symlink-to-target").display().to_string(),
        })
        .to_string(),
    )
    .unwrap();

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
                    "harness": "agy",
                    "role": "captain",
                    "session_roles": {},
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
                    "harness": "codex",
                    "role": "captain",
                    "session_roles": {},
                })
                .to_string(),
            ),
        ),
        (
            "wrong-agy-home",
            Some(
                json!({
                    "version": 1,
                    "verified": true,
                    "harness": "agy",
                    "role": "captain",
                    "session_roles": {},
                    "agy_home": "/nonexistent/other/agy_home",
                })
                .to_string(),
            ),
        ),
        (
            "missing-session-roles",
            Some(
                json!({
                    "version": 1,
                    "verified": true,
                    "harness": "agy",
                    "role": "captain",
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
                    "harness": "agy",
                    "role": "admin",
                    "session_roles": {},
                })
                .to_string(),
            ),
        ),
        ("broken-symlink", None),
        (
            "symlink-to-target",
            Some(format!("SYMLINK:{}", valid_target.display())),
        ),
    ];

    for (label, content_opt) in bad_state_cases {
        let home = ws.root.join(format!("bad-state-{label}"));
        fs::create_dir_all(&home).unwrap();
        let state_path = home.join(".mpa-runtime-state.json");
        match content_opt {
            Some(raw) if raw.starts_with("SYMLINK:") => {
                let target = Path::new(raw.strip_prefix("SYMLINK:").unwrap());
                symlink(target, &state_path).unwrap();
            }
            Some(raw) => {
                let mut payload = raw;
                if payload.contains("\"agy_home\"") {
                    fs::write(&state_path, &payload).unwrap();
                } else if payload.starts_with('{') && payload.contains("\"verified\"") {
                    let mut v: Value = serde_json::from_str(&payload).unwrap();
                    v["agy_home"] = Value::String(home.display().to_string());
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
            br#"{"hookEventName":"PreToolUse","toolCall":{"name":"run_command"}}"#,
        )
        .await;
        assert_eq!(
            pre_out["decision"], "deny",
            "case {label} PreToolUse failed open: {pre_out}"
        );
        assert!(!pre_out["reason"].as_str().unwrap_or("").trim().is_empty());

        let ss_out = run_hook(
            &node_bin,
            &hook_mjs,
            &home,
            None,
            br#"{"hookEventName":"SessionStart"}"#,
        )
        .await;
        assert!(
            !ss_out["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap_or("")
                .trim()
                .is_empty(),
            "case {label} SessionStart missing fail-closed warning: {ss_out}"
        );
    }

    // Malformed / empty / non-object stdin JSON: daily -> {}, non-daily modes -> deny
    let daily_home = ws.root.join("malformed-daily");
    fs::create_dir_all(&daily_home).unwrap();

    let cap_home = ws.root.join("malformed-cap");
    fs::create_dir_all(&cap_home).unwrap();
    fs::write(
        cap_home.join(".mpa-runtime-state.json"),
        json!({
            "version": 1,
            "verified": true,
            "harness": "agy",
            "role": "captain",
            "session_roles": {},
            "agy_home": cap_home.display().to_string(),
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
        assert_eq!(daily_out, json!({}));

        for (mode_label, home, nonce) in [
            ("captain", &cap_home, None),
            ("invalid_nonce", &daily_home, Some("forged-nonce")),
            ("invalid_state", &invalid_state_home, None),
        ] {
            let deny_out = run_hook(&node_bin, &hook_mjs, home, nonce, raw).await;
            assert_eq!(
                deny_out["decision"],
                "deny",
                "{mode_label} must fail closed for stdin {:?}",
                String::from_utf8_lossy(raw)
            );
            assert!(!deny_out["reason"].as_str().unwrap_or("").trim().is_empty());
        }
    }
}

#[tokio::test]
async fn agy_host_evaluate_tool_approval_and_mpa_host_mode_off_and_bin_override() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();

    // Captain checks
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "shell_exec").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "edit_notebook").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "delete_directory").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "view_content_chunk").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "invoke_subagent").is_allowed());
    assert!(!evaluate_tool_approval(HostRole::Captain, None, "browser_subagent").is_allowed());
    assert!(
        !evaluate_tool_approval(HostRole::Captain, None, "mcp_agent_channel_exec_bash_start")
            .is_allowed()
    );
    assert!(
        evaluate_tool_approval(HostRole::Captain, None, "mcp_agent_channel_whoami").is_allowed()
    );
    assert!(evaluate_tool_approval(
        HostRole::Captain,
        None,
        "mcp_agent-channel_agent_channel_whoami"
    )
    .is_allowed());
    assert!(evaluate_tool_approval(
        HostRole::Captain,
        None,
        "mcp_agent_channel_memory_add_messages"
    )
    .is_allowed());
    assert!(
        evaluate_tool_approval(HostRole::Captain, None, "mcp_agent_channel_memory_delete")
            .is_allowed()
    );
    assert!(
        evaluate_tool_approval(HostRole::Captain, None, "mcp_agent_channel_task_list").is_allowed()
    );
    assert!(evaluate_tool_approval(
        HostRole::Captain,
        None,
        "mcp_agent_channel_skill_crystallize"
    )
    .is_allowed());

    // Reader / Reviewer checks
    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Reader),
        "edit_notebook"
    )
    .is_allowed());
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Reader),
        "view_content_chunk"
    )
    .is_allowed());
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Reviewer),
        "mcp_agent_channel_exec_bash_status"
    )
    .is_allowed());
    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Reviewer),
        "mcp_mpa_exec_bash_start"
    )
    .is_allowed());

    // Worker checks
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "propose_code"
    )
    .is_allowed());
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "mcp_agent_channel_exec_bash_start"
    )
    .is_allowed());
    assert!(
        !evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Worker), "shell_exec")
            .is_allowed()
    );
    assert!(!evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "mcp_agent_channel_whoami"
    )
    .is_allowed());

    // MPA_AGY_BIN override check in ensure_harness_binary_available
    let ws = TempWorkspace::new("bin-override");
    let custom_agy = ws.root.join("custom-agy");
    write_executable(&custom_agy, "#!/bin/sh\nexit 0\n");
    env.set("MPA_AGY_BIN", &custom_agy.display().to_string());
    assert_eq!(
        ensure_harness_binary_available(HarnessKind::Agy).unwrap(),
        custom_agy
    );

    // MPA_HOST_MODE=off parks AGY agent without spawning OS processes
    env.set("MPA_HOST_MODE", "off");
    let cp = AgyTestControlPlane::start("host-mode-off").await;
    init_git_repo(&cp.ws.repo_dir());
    cp.cp.spawn_agent("1", "OffAgy").await.unwrap();
    cp.cp
        .create_project("proj-off", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let hired = cp
        .cp
        .hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-off".into(),
            harness: HarnessKind::Agy,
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
async fn agy_host_oauth_and_settings_symlink_safety_and_broken_symlink_cleanup() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("auth-symlink");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let fake_agy = ws.root.join("bin/agy");
    write_executable(
        &fake_agy,
        &build_mock_agy_script(&node_bin, &ws.root.join("mock-logs")),
    );
    let src_home = ws.root.join("source-agy");
    fs::create_dir_all(&src_home).unwrap();
    fs::write(src_home.join("antigravity-oauth-token"), "NEW_AGY_SECRET").unwrap();
    fs::write(src_home.join("settings.json"), "{\"ok\":true}").unwrap();

    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_AGY_SOURCE_HOME", &src_home.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let target_app_dir = ws
        .data_dir()
        .join("runtime/agy/11/subagent/.gemini/antigravity-cli");
    agent_channel::memory::config::ensure_private_dir(&target_app_dir).unwrap();
    let target_tok = target_app_dir.join("antigravity-oauth-token");
    let target_settings = target_app_dir.join("settings.json");

    let victim_tok = ws.root.join("victim-tok.json");
    fs::write(&victim_tok, "VICTIM_ORIG").unwrap();
    fs::set_permissions(&victim_tok, fs::Permissions::from_mode(0o644)).unwrap();
    symlink(&victim_tok, &target_tok).unwrap();

    let host = AgyHost::new(HostRole::Subagent);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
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

    assert_eq!(fs::read_to_string(&victim_tok).unwrap(), "VICTIM_ORIG");
    assert!(!fs::symlink_metadata(&target_tok)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_to_string(&target_tok).unwrap(), "NEW_AGY_SECRET");
    assert_eq!(
        fs::metadata(&target_tok).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::read_to_string(&target_settings).unwrap(),
        "{\"ok\":true}"
    );
    host.stop_host().await.unwrap();

    // Broken symlinks at token/settings when source absent must be pruned
    fs::remove_file(src_home.join("antigravity-oauth-token")).unwrap();
    fs::remove_file(src_home.join("settings.json")).unwrap();
    fs::remove_file(&target_tok).unwrap();
    fs::remove_file(&target_settings).unwrap();
    symlink(ws.root.join("missing-tok"), &target_tok).unwrap();
    symlink(ws.root.join("missing-settings"), &target_settings).unwrap();

    host.start_host(&cfg).await.unwrap();
    assert!(fs::symlink_metadata(&target_tok).is_err());
    assert!(fs::symlink_metadata(&target_settings).is_err());
    host.stop_host().await.unwrap();
}

#[tokio::test]
async fn agy_host_headless_concurrent_start_session_persists_all_session_roles() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("hl-race");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = ws.root.join("mock-logs");
    let fake_agy = ws.root.join("bin/agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let sub_host = AgyHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Subagent,
        agent_id: "8".into(),
        project: "proj-race".into(),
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
    sub_host.start_host(&cfg).await.unwrap();

    let specs: Vec<SessionSpec> = (0..8)
        .map(|i| SessionSpec {
            effort: None,
            session_id: format!("race-s-{i}"),
            role: HostRole::Subagent,
            subagent_role: Some(if i % 2 == 0 {
                SubagentRole::Reader
            } else {
                SubagentRole::Worker
            }),
            model: None,
            system_prompt: "race sys".into(),
            initial_prompt: format!("race task {i}"),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .collect();
    for res in join_all(specs.iter().map(|s| sub_host.start_session(s))).await {
        res.unwrap();
    }

    let mut completed = BTreeSet::new();
    let wait_done = tokio::time::timeout(Duration::from_secs(10), async {
        while completed.len() < 8 {
            if let Ok(HostEvent::Completed { session_id, .. }) = rx.recv().await {
                if session_id.starts_with("race-s-") {
                    completed.insert(session_id);
                }
            }
        }
    })
    .await;
    assert!(wait_done.is_ok());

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
    assert_eq!(roles_map.len(), 16);
    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn agy_host_drop_without_stop_host_kills_headless_and_sigterm_trapping_acp_pgids() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("drop-pgid");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let pgid_log_hl = ws.root.join("hl-pgid.txt");
    let pgid_log_mx = ws.root.join("mx-pgid.txt");
    let fake_agy = ws.root.join("bin/agy-drop-test");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const {{ spawn }} = require("node:child_process");
const readline = require("node:readline");
const sub = process.argv[2] || "";

if (sub === "acp") {{
  process.on("SIGTERM", () => {{ /* intentionally trap SIGTERM */ }});
  spawn("sleep", ["30"], {{ stdio: "ignore" }});
  fs.writeFileSync({mx_log}, String(process.pid));
  const rl = readline.createInterface({{ input: process.stdin, crlfDelay: Infinity }});
  rl.on("line", (line) => {{
    let msg;
    try {{ msg = JSON.parse(line); }} catch {{ return; }}
    if (msg.method === "initialize") {{
      process.stdout.write(JSON.stringify({{
        jsonrpc: "2.0",
        id: msg.id,
        result: {{ protocolVersion: 1, agentInfo: {{ name: "Antigravity ACP Server", version: "1.5.20" }} }}
      }}) + "\n");
    }}
  }});
}} else {{
  spawn("sleep", ["30"], {{ stdio: "ignore" }});
  fs.writeFileSync({hl_log}, String(process.pid));
  setInterval(() => {{}}, 1000);
}}
"#,
        hl_log = serde_json::to_string(&pgid_log_hl.display().to_string()).unwrap(),
        mx_log = serde_json::to_string(&pgid_log_mx.display().to_string()).unwrap(),
    );
    write_executable(&fake_agy, &script);
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());

    let mcp_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel");

    // 1. HeadlessFallback drop
    env.set("MPA_FORCE_HEADLESS", "1");
    let hl_host = AgyHost::new(HostRole::Subagent);
    hl_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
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
        while has_live_pgid_member(hl_pgid) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(hl_dead.is_ok());

    // 2. Multiplexed SIGTERM-trapping agy acp drop
    env.remove("MPA_FORCE_HEADLESS");
    let mx_host = AgyHost::new(HostRole::Subagent);
    let mx_info = mx_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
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
    let mx_pgid = mx_info.pid.unwrap() as i32;
    tokio::time::timeout(Duration::from_secs(3), async {
        while !pgid_log_mx.is_file() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(has_live_pgid_member(mx_pgid));
    drop(mx_host);
    let mx_dead = tokio::time::timeout(Duration::from_secs(2), async {
        while has_live_pgid_member(mx_pgid) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(mx_dead.is_ok());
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
async fn agy_host_headless_8_concurrent_noisy_sessions_resume_without_broadcast_lag() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("noisy-resume");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let log_dir = ws.root.join("mock-logs");
    fs::create_dir_all(&log_dir).unwrap();
    let fake_agy = ws.root.join("bin/agy");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const LOG_DIR = {log_dir_json};
const args = process.argv.slice(2);
if (args[0] === "acp") {{
  process.exit(1);
}}
const rIdx = args.indexOf("--resume");
if (rIdx >= 0) {{
  fs.appendFileSync(path.join(LOG_DIR, "resume.jsonl"), JSON.stringify(args) + "\n");
  const cid = args[rIdx + 1] || "missing";
  process.stdout.write(JSON.stringify({{ type: "init", conversation_id: cid }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "step_update", text: `resumed:${{cid}}` }}) + "\n");
  process.stdout.write(JSON.stringify({{ type: "result", conversation_id: cid }}) + "\n");
  process.exit(0);
}}
const cid = `hl-noisy-${{process.pid}}`;
process.stdout.write(JSON.stringify({{ type: "init", conversation_id: cid }}) + "\n");
for (let i = 0; i < 800; i += 1) {{
  process.stdout.write(JSON.stringify({{ type: "step_update", text: `noisy line ${{i}}` }}) + "\n");
}}
process.stdout.write(JSON.stringify({{ type: "result", conversation_id: cid }}) + "\n");
process.exit(0);
"#,
        log_dir_json = serde_json::to_string(&log_dir.display().to_string()).unwrap(),
    );
    write_executable(&fake_agy, &script);
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let sub_host = AgyHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Subagent,
        agent_id: "13".into(),
        project: "proj-noisy".into(),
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
    sub_host.start_host(&cfg).await.unwrap();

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
    for res in join_all(specs.iter().map(|s| sub_host.start_session(s))).await {
        res.unwrap();
    }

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
    .unwrap();

    let mut cids = BTreeSet::new();
    for res in resumed {
        let ext = res.unwrap().external_session_id.unwrap();
        assert!(ext.starts_with("hl-noisy-"));
        cids.insert(ext);
    }
    assert_eq!(cids.len(), 8);

    sub_host
        .send_prompt("noisy-s-0", "extra prompt")
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = rx.recv().await {
            if let HostEvent::Completed {
                session_id, output, ..
            } = ev
            {
                if session_id == "noisy-s-0" && output.contains("resumed:hl-noisy-") {
                    break;
                }
            }
        }
    })
    .await;

    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn agy_host_headless_start_session_and_cancel_session_racing_stop_host_leaks_zero_pgids() {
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
    let fake_agy = ws.root.join("bin/agy-race");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const {{ spawn }} = require("node:child_process");
const PIDS_DIR = {pids_dir_json};
if (process.env.MOCK_TRAP_SIGTERM === "1") {{
  process.on("SIGTERM", () => {{ /* trap SIGTERM */ }});
}}
fs.writeFileSync(path.join(PIDS_DIR, `pid-${{process.pid}}.txt`), String(process.pid));
spawn("sleep", ["30"], {{ stdio: "ignore" }});
setInterval(() => {{}}, 1000);
"#,
        pids_dir_json = serde_json::to_string(&pids_dir.display().to_string()).unwrap(),
    );
    write_executable(&fake_agy, &script);
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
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

    let host = AgyHost::new(HostRole::Subagent);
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
        assert!(!host.is_alive());
        if let Err(err) = start_res {
            assert!(matches!(err, HostError::HostStopped(_)));
        }
        for entry in fs::read_dir(&pids_dir).unwrap().flatten() {
            let pgid: i32 = fs::read_to_string(entry.path())
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert!(!has_live_pgid_member(pgid));
        }
    }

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

    let trap_pgid: i32 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            for entry in fs::read_dir(&pids_dir).unwrap().flatten() {
                if let Ok(raw) = fs::read_to_string(entry.path()) {
                    if let Ok(pg) = raw.trim().parse::<i32>() {
                        if has_live_pgid_member(pg) {
                            return pg;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    host.cancel_session("trap-cancel-1").await.unwrap();
    host.stop_host().await.unwrap();
    assert!(!has_live_pgid_member(trap_pgid));
}

#[tokio::test]
async fn agy_host_headless_same_session_id_replacement_does_not_self_cancel() {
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
    let fake_agy = ws.root.join("bin/agy-replace");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const PIDS_DIR = {pids_dir_json};
const pArg = process.argv.find((a) => a.startsWith("-p=")) || "";
if (pArg.includes("first-slow")) {{
  fs.writeFileSync(path.join(PIDS_DIR, `first-${{process.pid}}.txt`), String(process.pid));
  process.stdout.write(JSON.stringify({{ type: "init", conversation_id: "dup-cid-first" }}) + "\n");
  setTimeout(() => process.exit(0), 5000);
}} else {{
  fs.writeFileSync(path.join(PIDS_DIR, `second-${{process.pid}}.txt`), String(process.pid));
  process.stdout.write(JSON.stringify({{ type: "init", conversation_id: "dup-cid-second" }}) + "\n");
  setTimeout(() => {{
    process.stdout.write(JSON.stringify({{ type: "step_update", text: "second-completed" }}) + "\n");
    process.stdout.write(JSON.stringify({{ type: "result", conversation_id: "dup-cid-second" }}) + "\n");
    process.exit(0);
  }}, 250);
}}
"#,
        pids_dir_json = serde_json::to_string(&pids_dir.display().to_string()).unwrap(),
    );
    write_executable(&fake_agy, &script);
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let sub_host = AgyHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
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
    sub_host.start_host(&cfg).await.unwrap();

    sub_host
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

    let first_pgid: i32 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            for entry in fs::read_dir(&pids_dir).unwrap().flatten() {
                if entry.file_name().to_string_lossy().starts_with("first-") {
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
    .unwrap();

    tokio::time::sleep(Duration::from_millis(150)).await;
    sub_host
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

    assert_eq!(failed_events.len(), 1);
    assert!(!failed_events[0].1);
    assert_eq!(completed_outputs.len(), 1);
    assert!(completed_outputs[0].contains("second-completed"));
    assert!(!has_live_pgid_member(first_pgid));
    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn agy_host_headless_concurrent_resume_session_waits_and_completes_without_self_cancel() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("concurrent-resume");
    init_git_repo(&ws.repo_dir());

    let log_dir = ws.root.join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let node_bin = find_node_bin();
    let fake_agy = ws.root.join("bin/agy-concurrent-resume");
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const path = require("node:path");
const LOG_DIR = {log_dir_json};
const args = process.argv.slice(2);
if (args.includes("--resume")) {{
  fs.appendFileSync(path.join(LOG_DIR, "resume-calls.jsonl"), JSON.stringify(args) + "\n");
  setTimeout(() => {{
    process.stdout.write(JSON.stringify({{ type: "step_update", text: "resumed-ok" }}) + "\n");
    process.stdout.write(JSON.stringify({{ type: "result", conversation_id: "cid-init-wait" }}) + "\n");
    process.exit(0);
  }}, 150);
}} else {{
  fs.appendFileSync(path.join(LOG_DIR, "exec-calls.jsonl"), JSON.stringify(args) + "\n");
  setTimeout(() => {{
    process.stdout.write(JSON.stringify({{ type: "init", conversation_id: "cid-init-wait" }}) + "\n");
    setTimeout(() => {{
      process.stdout.write(JSON.stringify({{ type: "step_update", text: "init-ok" }}) + "\n");
      process.stdout.write(JSON.stringify({{ type: "result", conversation_id: "cid-init-wait" }}) + "\n");
      process.exit(0);
    }}, 50);
  }}, 250);
}}
"#,
        log_dir_json = serde_json::to_string(&log_dir.display().to_string()).unwrap(),
    );
    write_executable(&fake_agy, &script);
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");

    let sub_host = AgyHost::new(HostRole::Subagent);
    let mut rx = sub_host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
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
    sub_host.start_host(&cfg).await.unwrap();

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

    tokio::time::sleep(Duration::from_millis(50)).await;
    let (r1, r2) = tokio::join!(
        sub_host.resume_session("dup-1", None, "follow-up-1"),
        sub_host.resume_session("dup-1", None, "follow-up-2"),
    );
    assert_eq!(
        r1.unwrap().external_session_id.as_deref(),
        Some("cid-init-wait")
    );
    assert_eq!(
        r2.unwrap().external_session_id.as_deref(),
        Some("cid-init-wait")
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
    assert!(matches!(
        events.last(),
        Some(HostEvent::Completed { session_id, output, .. })
            if session_id == "dup-1" && output.contains("resumed-ok")
    ));

    let resume_calls = fs::read_to_string(log_dir.join("resume-calls.jsonl")).unwrap();
    let resume_lines: Vec<Value> = resume_calls
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!((1..=2).contains(&resume_lines.len()));
    for line in &resume_lines {
        assert!(line
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some("cid-init-wait")));
    }

    sub_host.stop_host().await.unwrap();
}

#[tokio::test]
async fn agy_host_acp_permission_fail_closed_without_name_across_all_roles() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("perm-fail-closed").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_agy = cp.ws.root.join("bin/agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.remove("MPA_FORCE_HEADLESS");
    env.remove("MPA_HOST_MODE");

    cp.cp.spawn_agent("1", "CapPerm").await.unwrap();
    cp.cp
        .create_project("proj-perm-fc", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce("1", "proj-perm-fc", "captain", HarnessKind::Agy, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();

    let mcp_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel");
    let cap_host = AgyHost::new(HostRole::Captain);
    let mut cap_rx = cap_host.subscribe_events();
    cap_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
            role: HostRole::Captain,
            agent_id: "1".into(),
            project: "proj-perm-fc".into(),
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
            mcp_bin: mcp_bin.clone(),
            exec_socket: None,
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();

    let cap_info = cap_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "cap-fc".into(),
            role: HostRole::Captain,
            subagent_role: None,
            model: None,
            system_prompt: "captain".into(),
            initial_prompt: "[PROBE_KIND_FALLBACK_PERMISSIONS]".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    let cap_ext_id = cap_info.external_session_id.unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(ev) = cap_rx.recv().await {
            if matches!(ev, HostEvent::Completed { ref session_id, .. } if session_id == "cap-fc") {
                break;
            }
        }
    })
    .await
    .unwrap();

    let sub_host = AgyHost::new(HostRole::Subagent);
    let mut sub_rx = sub_host.subscribe_events();
    sub_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
            role: HostRole::Subagent,
            agent_id: "1".into(),
            project: "proj-perm-fc".into(),
            working_dir: cp.ws.repo_dir(),
            state_dir: cp.ws.state_dir(),
            data_dir: cp.ws.data_dir(),
            model: None,
            source_ref: None,
            sub_model: None,
            session_nonce: None,
            daemon_api_base: None,
            admin_socket: None,
            admin_token: None,
            mcp_bin,
            exec_socket: Some(cp.ws.state_dir().join("exec.sock")),
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();

    let reader_ext = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "fc-reader".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "reader".into(),
            initial_prompt: "[PROBE_KIND_FALLBACK_PERMISSIONS]".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap()
        .external_session_id
        .unwrap();
    let reviewer_ext = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "fc-reviewer".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reviewer),
            model: None,
            system_prompt: "reviewer".into(),
            initial_prompt: "[PROBE_KIND_FALLBACK_PERMISSIONS]".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap()
        .external_session_id
        .unwrap();
    let worker_ext = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "fc-worker".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Worker),
            model: None,
            system_prompt: "worker".into(),
            initial_prompt: "[PROBE_KIND_FALLBACK_PERMISSIONS]".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap()
        .external_session_id
        .unwrap();

    let mut done = BTreeSet::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while done.len() < 3 {
            if let Ok(HostEvent::Completed { session_id, .. }) = sub_rx.recv().await {
                done.insert(session_id);
            }
        }
    })
    .await
    .unwrap();

    let find_opt = |replies: &[Value], label: &str, ext_id: &str| -> String {
        let prefix = format!("{label}::{ext_id}::");
        replies
            .iter()
            .find_map(|v| {
                if v["id"].as_str().is_some_and(|s| s.starts_with(&prefix)) {
                    v["result"]["outcome"]["optionId"]
                        .as_str()
                        .map(str::to_owned)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| panic!("missing reply for {prefix}"))
    };

    let cap_replies: Vec<Value> =
        fs::read_to_string(mock_log_dir.join("perm-replies-captain.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    for label in [
        "kind-move",
        "kind-fetch",
        "kind-other-blank",
        "kind-none",
        "kind-execute",
        "kind-edit",
        "kind-delete",
        "kind-write",
        "kind-read",
        "kind-search",
        "kind-custom",
    ] {
        assert_eq!(
            find_opt(&cap_replies, label, &cap_ext_id),
            "reject_once",
            "captain must deny {label}"
        );
    }

    let sub_replies: Vec<Value> =
        fs::read_to_string(mock_log_dir.join("perm-replies-subagent.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    for (role_label, ext_id) in [("reader", &reader_ext), ("reviewer", &reviewer_ext)] {
        for label in [
            "kind-move",
            "kind-fetch",
            "kind-other-blank",
            "kind-none",
            "kind-execute",
            "kind-edit",
            "kind-delete",
            "kind-write",
            "kind-custom",
        ] {
            assert_eq!(
                find_opt(&sub_replies, label, ext_id),
                "reject_once",
                "{role_label} must deny {label}"
            );
        }
        for label in ["kind-read", "kind-search"] {
            assert_eq!(
                find_opt(&sub_replies, label, ext_id),
                "allow_once",
                "{role_label} must allow {label}"
            );
        }
    }

    for label in [
        "kind-move",
        "kind-edit",
        "kind-delete",
        "kind-write",
        "kind-read",
        "kind-search",
    ] {
        assert_eq!(
            find_opt(&sub_replies, label, &worker_ext),
            "allow_once",
            "worker must allow {label}"
        );
    }
    for label in [
        "kind-fetch",
        "kind-other-blank",
        "kind-none",
        "kind-execute",
        "kind-custom",
    ] {
        assert_eq!(
            find_opt(&sub_replies, label, &worker_ext),
            "reject_once",
            "worker must deny {label}"
        );
    }

    cap_host.stop_host().await.unwrap();
    sub_host.stop_host().await.unwrap();
    cp.shutdown().await;
}

#[tokio::test]
async fn agy_host_multiplexed_strips_inherited_mpa_subagent_role_and_hook_gates_on_execution_mode()
{
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("subrole-iso").await;
    init_git_repo(&cp.ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_agy = cp.ws.root.join("bin/agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_SUBAGENT_ROLE", "worker");
    env.remove("MPA_FORCE_HEADLESS");
    env.remove("MPA_HOST_MODE");

    cp.cp.spawn_agent("20", "SubRoleCap").await.unwrap();
    cp.cp
        .create_project("proj-subrole", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce("20", "proj-subrole", "captain", HarnessKind::Agy, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();

    let mcp_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel");

    // 1. Multiplexed Subagent & Captain hosts MUST strip inherited MPA_SUBAGENT_ROLE and write execution_mode: "acp"
    let sub_host = AgyHost::new(HostRole::Subagent);
    let sub_info = sub_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
            role: HostRole::Subagent,
            agent_id: "20".into(),
            project: "proj-subrole".into(),
            working_dir: cp.ws.repo_dir(),
            state_dir: cp.ws.state_dir(),
            data_dir: cp.ws.data_dir(),
            model: None,
            source_ref: None,
            sub_model: None,
            session_nonce: None,
            daemon_api_base: None,
            admin_socket: None,
            admin_token: None,
            mcp_bin: mcp_bin.clone(),
            exec_socket: Some(cp.ws.state_dir().join("exec.sock")),
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(sub_info.mode, HostExecutionMode::Multiplexed);
    let sub_pid = sub_info.pid.unwrap();
    let sub_env_dump: Value = serde_json::from_str(
        &fs::read_to_string(mock_log_dir.join(format!("env-subagent-{sub_pid}.json"))).unwrap(),
    )
    .unwrap();
    assert!(
        sub_env_dump["env"].get("MPA_SUBAGENT_ROLE").is_none(),
        "multiplexed subagent agy acp leaked MPA_SUBAGENT_ROLE"
    );
    let sub_state: Value =
        serde_json::from_str(&fs::read_to_string(sub_host.runtime_state_path().unwrap()).unwrap())
            .unwrap();
    assert_eq!(sub_state["execution_mode"], "acp");
    sub_host.stop_host().await.unwrap();

    let cap_host = AgyHost::new(HostRole::Captain);
    let cap_info = cap_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
            role: HostRole::Captain,
            agent_id: "20".into(),
            project: "proj-subrole".into(),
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
            mcp_bin: mcp_bin.clone(),
            exec_socket: None,
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    let cap_pid = cap_info.pid.unwrap();
    let cap_env_dump: Value = serde_json::from_str(
        &fs::read_to_string(mock_log_dir.join(format!("env-captain-{cap_pid}.json"))).unwrap(),
    )
    .unwrap();
    assert!(
        cap_env_dump["env"].get("MPA_SUBAGENT_ROLE").is_none(),
        "multiplexed captain agy acp leaked MPA_SUBAGENT_ROLE"
    );
    let cap_state: Value =
        serde_json::from_str(&fs::read_to_string(cap_host.runtime_state_path().unwrap()).unwrap())
            .unwrap();
    assert_eq!(cap_state["execution_mode"], "acp");
    cap_host.stop_host().await.unwrap();

    // 2. HeadlessFallback writes execution_mode: "headless" into .mpa-runtime-state.json
    env.set("MPA_FORCE_HEADLESS", "1");
    let hl_sub_info = sub_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
            role: HostRole::Subagent,
            agent_id: "21".into(),
            project: "proj-subrole".into(),
            working_dir: cp.ws.repo_dir(),
            state_dir: cp.ws.state_dir(),
            data_dir: cp.ws.data_dir(),
            model: None,
            source_ref: None,
            sub_model: None,
            session_nonce: None,
            daemon_api_base: None,
            admin_socket: None,
            admin_token: None,
            mcp_bin,
            exec_socket: Some(cp.ws.state_dir().join("exec.sock")),
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(hl_sub_info.mode, HostExecutionMode::HeadlessFallback);
    let hl_state: Value =
        serde_json::from_str(&fs::read_to_string(sub_host.runtime_state_path().unwrap()).unwrap())
            .unwrap();
    assert_eq!(hl_state["execution_mode"], "headless");
    sub_host.stop_host().await.unwrap();

    // 3. Node mpa-hook.mjs execution_mode gating on MPA_SUBAGENT_ROLE
    let hook_mjs = manifest_dir().join("plugins/agy/mpa-hook.mjs");
    let test_script = cp.ws.root.join("test-execution-mode-gating.mjs");
    let body = format!(
        r#"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const mod = await import({hook_url});
const root = {root_json};

const writeState = (name, extra) => {{
  const dir = path.join(root, name);
  fs.mkdirSync(dir, {{ recursive: true }});
  fs.writeFileSync(path.join(dir, ".mpa-runtime-state.json"), JSON.stringify({{
    version: 1,
    verified: true,
    harness: "agy",
    role: "subagent",
    agy_home: dir,
    session_roles: {{ "conv-reader": "reader", "conv-worker": "worker" }},
    ...extra,
  }}));
  return dir;
}};

// (a) execution_mode: "acp" MUST ignore MPA_SUBAGENT_ROLE=worker for unknown conversationId
const acpHome = writeState("acp-home", {{ execution_mode: "acp" }});
const acpUnknownWrite = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "unknown-conv", toolCall: {{ name: "write_file" }} }},
  {{ env: {{ MPA_AGY_HOME: acpHome, MPA_SUBAGENT_ROLE: "worker" }} }}
);
assert.equal(acpUnknownWrite.decision, "deny");
const acpUnknownRead = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "unknown-conv", toolCall: {{ name: "read_file" }} }},
  {{ env: {{ MPA_AGY_HOME: acpHome, MPA_SUBAGENT_ROLE: "worker" }} }}
);
assert.equal(acpUnknownRead.decision, "allow");

// (b) omitted execution_mode MUST also ignore MPA_SUBAGENT_ROLE=worker (fail-closed reader)
const omittedHome = writeState("omitted-home", {{}});
const omittedUnknownWrite = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "unknown-conv", toolCall: {{ name: "write_file" }} }},
  {{ env: {{ MPA_AGY_HOME: omittedHome, MPA_SUBAGENT_ROLE: "worker" }} }}
);
assert.equal(omittedUnknownWrite.decision, "deny");

// (c) execution_mode: "headless" respects MPA_SUBAGENT_ROLE=worker when unmapped,
//     but prioritizes session_roles[conversationId] when mapped.
const hlHome = writeState("hl-home", {{ execution_mode: "headless" }});
const hlUnmappedWorker = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "unknown-hl-conv", toolCall: {{ name: "write_file" }} }},
  {{ env: {{ MPA_AGY_HOME: hlHome, MPA_SUBAGENT_ROLE: "worker" }} }}
);
assert.equal(hlUnmappedWorker.decision, "allow");

const hlMappedReader = await mod.handleHookInput(
  {{ hookEventName: "PreToolUse", conversationId: "conv-reader", toolCall: {{ name: "write_file" }} }},
  {{ env: {{ MPA_AGY_HOME: hlHome, MPA_SUBAGENT_ROLE: "worker" }} }}
);
assert.equal(hlMappedReader.decision, "deny");

console.log("EXECUTION_MODE_GATING_OK");
"#,
        hook_url = serde_json::to_string(&format!("file://{}", hook_mjs.display())).unwrap(),
        root_json = serde_json::to_string(&cp.ws.root.display().to_string()).unwrap(),
    );
    fs::write(&test_script, body).unwrap();
    let out = tokio::process::Command::new(find_node_bin())
        .arg(&test_script)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "node execution_mode gating test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("EXECUTION_MODE_GATING_OK"));

    cp.shutdown().await;
}

#[tokio::test]
async fn agy_host_double_prefix_exec_and_view_image_parity_and_captain_headless_nonce_removal() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("prefix-img-nonce").await;
    init_git_repo(&cp.ws.repo_dir());

    // 1. Rust evaluate_tool_approval checks: double-prefix exec + view_image/read_image parity
    for double_exec in [
        "mcp_agent-channel-exec_agent-channel-exec_bash_start",
        "mcp__agent-channel-exec_agent-channel-exec__bash_start",
    ] {
        assert!(evaluate_tool_approval(
            HostRole::Subagent,
            Some(SubagentRole::Worker),
            double_exec
        )
        .is_allowed());
        assert!(!evaluate_tool_approval(HostRole::Captain, None, double_exec).is_allowed());
        assert!(!evaluate_tool_approval(
            HostRole::Subagent,
            Some(SubagentRole::Reader),
            double_exec
        )
        .is_allowed());
        assert!(!evaluate_tool_approval(
            HostRole::Subagent,
            Some(SubagentRole::Reviewer),
            double_exec
        )
        .is_allowed());
    }

    for img_tool in ["view_image", "read_image"] {
        assert!(!evaluate_tool_approval(HostRole::Captain, None, img_tool).is_allowed());
        assert!(
            evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reader), img_tool)
                .is_allowed()
        );
        assert!(
            evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reviewer), img_tool)
                .is_allowed()
        );
        assert!(
            evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Worker), img_tool)
                .is_allowed()
        );
    }

    // 2. Node mpa-hook.mjs checks for the same double-prefix exec and view_image/read_image
    let hook_mjs = manifest_dir().join("plugins/agy/mpa-hook.mjs");
    let test_script = cp.ws.root.join("test-prefix-image-parity.mjs");
    let body = format!(
        r#"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const mod = await import({hook_url});
const root = {root_json};

assert.equal(
  mod.normalizeAgyToolName("mcp_agent-channel-exec_agent-channel-exec_bash_start"),
  "bash_start"
);
assert.equal(
  mod.normalizeAgyToolName("mcp__agent-channel-exec_agent-channel-exec__bash_start"),
  "bash_start"
);

const capHome = path.join(root, "cap-parity");
fs.mkdirSync(capHome, {{ recursive: true }});
fs.writeFileSync(path.join(capHome, ".mpa-runtime-state.json"), JSON.stringify({{
  version: 1,
  verified: true,
  harness: "agy",
  role: "captain",
  agy_home: capHome,
  session_roles: {{}},
}}));

const subHome = path.join(root, "sub-parity");
fs.mkdirSync(subHome, {{ recursive: true }});
fs.writeFileSync(path.join(subHome, ".mpa-runtime-state.json"), JSON.stringify({{
  version: 1,
  verified: true,
  harness: "agy",
  role: "subagent",
  agy_home: subHome,
  session_roles: {{ "c-reader": "reader", "c-reviewer": "reviewer", "c-worker": "worker" }},
}}));

for (const toolName of [
  "mcp_agent-channel-exec_agent-channel-exec_bash_start",
  "mcp__agent-channel-exec_agent-channel-exec__bash_start",
]) {{
  const capRes = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", toolCall: {{ name: toolName }} }},
    {{ env: {{ MPA_AGY_HOME: capHome }} }}
  );
  assert.equal(capRes.decision, "deny");

  const readerRes = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", conversationId: "c-reader", toolCall: {{ name: toolName }} }},
    {{ env: {{ MPA_AGY_HOME: subHome }} }}
  );
  assert.equal(readerRes.decision, "deny");

  const workerRes = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", conversationId: "c-worker", toolCall: {{ name: toolName }} }},
    {{ env: {{ MPA_AGY_HOME: subHome }} }}
  );
  assert.equal(workerRes.decision, "allow");
}}

for (const imgTool of ["view_image", "read_image"]) {{
  const capRes = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", toolCall: {{ name: imgTool }} }},
    {{ env: {{ MPA_AGY_HOME: capHome }} }}
  );
  assert.equal(capRes.decision, "deny");

  for (const cid of ["c-reader", "c-reviewer", "c-worker"]) {{
    const subRes = await mod.handleHookInput(
      {{ hookEventName: "PreToolUse", conversationId: cid, toolCall: {{ name: imgTool }} }},
      {{ env: {{ MPA_AGY_HOME: subHome }} }}
    );
    assert.equal(subRes.decision, "allow");
  }}
}}

console.log("PREFIX_IMAGE_PARITY_OK");
"#,
        hook_url = serde_json::to_string(&format!("file://{}", hook_mjs.display())).unwrap(),
        root_json = serde_json::to_string(&cp.ws.root.display().to_string()).unwrap(),
    );
    fs::write(&test_script, body).unwrap();
    let out = tokio::process::Command::new(find_node_bin())
        .arg(&test_script)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "node prefix/image parity test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("PREFIX_IMAGE_PARITY_OK"));

    // 3. Captain HeadlessFallback strips inherited stray MPA_SESSION_NONCE from parent env
    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_agy = cp.ws.root.join("bin/agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.set("MPA_FORCE_HEADLESS", "1");
    env.set("MPA_SESSION_NONCE", "stray-parent-nonce-should-not-leak");

    cp.cp.spawn_agent("22", "HlNonceCap").await.unwrap();
    cp.cp
        .create_project("proj-hl-nonce", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let minted_nonce = cp
        .cp
        .mint_session_nonce("22", "proj-hl-nonce", "captain", HarnessKind::Agy, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();

    let cap_host = AgyHost::new(HostRole::Captain);
    let mut cap_rx = cap_host.subscribe_events();
    let cap_info = cap_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
            role: HostRole::Captain,
            agent_id: "22".into(),
            project: "proj-hl-nonce".into(),
            working_dir: cp.ws.repo_dir(),
            state_dir: cp.ws.state_dir(),
            data_dir: cp.ws.data_dir(),
            model: None,
            source_ref: None,
            sub_model: None,
            session_nonce: Some(minted_nonce),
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

    cap_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "hl-cap-nonce-check".into(),
            role: HostRole::Captain,
            subagent_role: None,
            model: None,
            system_prompt: "sys".into(),
            initial_prompt: "hello".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(ev) = cap_rx.recv().await {
            if matches!(ev, HostEvent::Completed { ref session_id, .. } if session_id == "hl-cap-nonce-check") {
                break;
            }
        }
    })
    .await
    .unwrap();

    let mut found_cap_env = false;
    for entry in fs::read_dir(&mock_log_dir).unwrap() {
        let p = entry.unwrap().path();
        if p.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("env-captain-"))
        {
            found_cap_env = true;
            let dumped: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
            assert!(
                dumped["env"].get("MPA_SESSION_NONCE").is_none(),
                "captain HeadlessFallback leaked parent MPA_SESSION_NONCE: {}",
                dumped["env"]
            );
        }
    }
    assert!(found_cap_env, "expected env-captain-*.json dump");

    cap_host.stop_host().await.unwrap();
    cp.shutdown().await;
}

#[tokio::test]
async fn agy_host_underscore_agent_channel_exec_prefix_parity() {
    let ws = TempWorkspace::new("underscore-exec");

    // 1. Rust evaluate_tool_approval checks for underscore agent_channel_exec prefixes
    //    (direct names and resolved mcp_tool ServerName+ToolName strings).
    let read_only_exec = ["bash_status", "bash_output"];
    let mutating_exec = ["bash_start", "bash_kill"];
    for prefix in [
        "mcp_agent_channel_exec_",
        "mcp_agent_channel_exec_agent_channel_exec_",
    ] {
        for tool in read_only_exec {
            let full = format!("{prefix}{tool}");
            assert!(
                !evaluate_tool_approval(HostRole::Captain, None, &full).is_allowed(),
                "captain must deny {full}"
            );
            assert!(
                evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reader), &full)
                    .is_allowed(),
                "reader must allow {full}"
            );
            assert!(
                evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reviewer), &full)
                    .is_allowed(),
                "reviewer must allow {full}"
            );
            assert!(
                evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Worker), &full)
                    .is_allowed(),
                "worker must allow {full}"
            );
        }
        for tool in mutating_exec {
            let full = format!("{prefix}{tool}");
            assert!(
                !evaluate_tool_approval(HostRole::Captain, None, &full).is_allowed(),
                "captain must deny {full}"
            );
            assert!(
                !evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reader), &full)
                    .is_allowed(),
                "reader must deny {full}"
            );
            assert!(
                !evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Reviewer), &full)
                    .is_allowed(),
                "reviewer must deny {full}"
            );
            assert!(
                evaluate_tool_approval(HostRole::Subagent, Some(SubagentRole::Worker), &full)
                    .is_allowed(),
                "worker must allow {full}"
            );
        }
    }

    for chan_tool in ["mcp_agent_channel_whoami", "mcp_agent_channel_send"] {
        assert!(
            evaluate_tool_approval(HostRole::Captain, None, chan_tool).is_allowed(),
            "captain must allow {chan_tool}"
        );
        for sub_role in [
            SubagentRole::Reader,
            SubagentRole::Reviewer,
            SubagentRole::Worker,
        ] {
            assert!(
                !evaluate_tool_approval(HostRole::Subagent, Some(sub_role), chan_tool).is_allowed(),
                "subagent {sub_role:?} must deny {chan_tool}"
            );
        }
    }

    // 2. Node plugins/agy/mpa-hook.mjs checks ensuring isChannelPrefixed does NOT shadow
    //    agent_channel_exec_* tools (direct tool names and mcp_tool ServerName/ToolName).
    let hook_mjs = manifest_dir().join("plugins/agy/mpa-hook.mjs");
    let test_script = ws.root.join("test-underscore-exec-parity.mjs");
    let body = format!(
        r#"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const mod = await import({hook_url});
const root = {root_json};

const capHome = path.join(root, "cap-uexec");
fs.mkdirSync(capHome, {{ recursive: true }});
fs.writeFileSync(path.join(capHome, ".mpa-runtime-state.json"), JSON.stringify({{
  version: 1,
  verified: true,
  harness: "agy",
  role: "captain",
  agy_home: capHome,
  session_roles: {{}},
}}));

const subHome = path.join(root, "sub-uexec");
fs.mkdirSync(subHome, {{ recursive: true }});
fs.writeFileSync(path.join(subHome, ".mpa-runtime-state.json"), JSON.stringify({{
  version: 1,
  verified: true,
  harness: "agy",
  role: "subagent",
  agy_home: subHome,
  session_roles: {{ "c-reader": "reader", "c-reviewer": "reviewer", "c-worker": "worker" }},
}}));

const readOnlyExec = new Set(["bash_status", "bash_output"]);
const execTools = ["bash_start", "bash_status", "bash_output", "bash_kill"];
const directPrefixes = [
  "mcp_agent_channel_exec_",
  "mcp_agent_channel_exec_agent_channel_exec_",
];
const mcpServers = [
  "agent_channel_exec",
  "agent_channel_exec_agent_channel_exec",
];

const cases = [];
for (const prefix of directPrefixes) {{
  for (const tool of execTools) {{
    cases.push({{
      label: `${{prefix}}${{tool}}`,
      toolCall: {{ name: `${{prefix}}${{tool}}` }},
      expectedNorm: tool,
    }});
  }}
}}
for (const server of mcpServers) {{
  for (const tool of execTools) {{
    cases.push({{
      label: `mcp_tool(${{server}}/${{tool}})`,
      toolCall: {{ name: "mcp_tool", args: {{ ServerName: server, ToolName: tool }} }},
      expectedNorm: tool,
    }});
  }}
}}

for (const c of cases) {{
  assert.equal(
    mod.normalizeAgyToolName(c.toolCall.name, c.toolCall.args ?? null),
    c.expectedNorm,
    `normalizeAgyToolName failed for ${{c.label}}`
  );

  const capRes = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", toolCall: c.toolCall }},
    {{ env: {{ MPA_AGY_HOME: capHome }} }}
  );
  assert.equal(capRes.decision, "deny", `captain must deny ${{c.label}}`);

  const workerRes = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", conversationId: "c-worker", toolCall: c.toolCall }},
    {{ env: {{ MPA_AGY_HOME: subHome }} }}
  );
  assert.equal(workerRes.decision, "allow", `worker must allow ${{c.label}}`);

  const expectedReadRoleDecision = readOnlyExec.has(c.expectedNorm) ? "allow" : "deny";
  for (const cid of ["c-reader", "c-reviewer"]) {{
    const roRes = await mod.handleHookInput(
      {{ hookEventName: "PreToolUse", conversationId: cid, toolCall: c.toolCall }},
      {{ env: {{ MPA_AGY_HOME: subHome }} }}
    );
    assert.equal(
      roRes.decision,
      expectedReadRoleDecision,
      `${{cid}} decision mismatch for ${{c.label}}`
    );
  }}
}}

// Genuine channel tools remain allowed for Captain and denied for all Subagent roles,
// and an exec-prefixed channel tool is still denied for BOTH Captain and Subagents.
for (const chanCall of [
  {{ name: "mcp_agent_channel_whoami" }},
  {{ name: "mcp_tool", args: {{ ServerName: "agent_channel", ToolName: "send" }} }},
]) {{
  const capChan = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", toolCall: chanCall }},
    {{ env: {{ MPA_AGY_HOME: capHome }} }}
  );
  assert.equal(capChan.decision, "allow");
  for (const cid of ["c-reader", "c-reviewer", "c-worker"]) {{
    const subChan = await mod.handleHookInput(
      {{ hookEventName: "PreToolUse", conversationId: cid, toolCall: chanCall }},
      {{ env: {{ MPA_AGY_HOME: subHome }} }}
    );
    assert.equal(subChan.decision, "deny");
  }}
}}

const spoofedExecChan = {{ name: "mcp_agent_channel_exec_whoami" }};
assert.equal(
  (await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", toolCall: spoofedExecChan }},
    {{ env: {{ MPA_AGY_HOME: capHome }} }}
  )).decision,
  "deny"
);
for (const cid of ["c-reader", "c-reviewer", "c-worker"]) {{
  assert.equal(
    (await mod.handleHookInput(
      {{ hookEventName: "PreToolUse", conversationId: cid, toolCall: spoofedExecChan }},
      {{ env: {{ MPA_AGY_HOME: subHome }} }}
    )).decision,
    "deny"
  );
}}

console.log("UNDERSCORE_EXEC_PARITY_OK");
"#,
        hook_url = serde_json::to_string(&format!("file://{}", hook_mjs.display())).unwrap(),
        root_json = serde_json::to_string(&ws.root.display().to_string()).unwrap(),
    );
    fs::write(&test_script, body).unwrap();
    let out = tokio::process::Command::new(find_node_bin())
        .arg(&test_script)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "node underscore exec parity test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("UNDERSCORE_EXEC_PARITY_OK"));
}

#[tokio::test]
async fn agy_host_prefix_family_and_channel_allowlist_parity() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("prefix-family-parity").await;
    init_git_repo(&cp.ws.repo_dir());

    // 1. Rust normalize_tool_name + evaluate_tool_approval matrix
    assert_eq!(
        normalize_tool_name("mcp__agent-channel_agent-channel__whoami"),
        "whoami"
    );
    assert_eq!(
        normalize_tool_name("mcp_agent-channel_agent-channel_whoami"),
        "whoami"
    );

    // (a) Captain MUST deny all exec-prefixed channel/meta tools
    for tool in [
        "mcp_agent_channel_exec_whoami",
        "mcp_agent_channel_exec_send",
        "mcp_agent_channel_exec_agent_channel_exec_whoami",
        "mcp__mpa_exec__whoami",
        "mcp_agent_channel_exec_repo_git_status",
    ] {
        assert!(
            !evaluate_tool_approval(HostRole::Captain, None, tool).is_allowed(),
            "captain must deny exec-prefixed tool {tool}"
        );
    }
    // Note: mcp_agent_channel_exec_repo_git_status is allowed as repo_meta for subagents
    for sub_role in [
        SubagentRole::Reader,
        SubagentRole::Reviewer,
        SubagentRole::Worker,
    ] {
        assert!(
            evaluate_tool_approval(
                HostRole::Subagent,
                Some(sub_role),
                "mcp_agent_channel_exec_repo_git_status"
            )
            .is_allowed(),
            "subagent {sub_role:?} should allow exec-prefixed repo_git_status"
        );
        for spoof in [
            "mcp_agent_channel_exec_whoami",
            "mcp_agent_channel_exec_send",
            "mcp_agent_channel_exec_agent_channel_exec_whoami",
            "mcp__mpa_exec__whoami",
        ] {
            assert!(
                !evaluate_tool_approval(HostRole::Subagent, Some(sub_role), spoof).is_allowed(),
                "subagent {sub_role:?} must deny {spoof}"
            );
        }
    }

    // (b) All Subagent roles MUST deny channel-prefixed exec/file tools
    for tool in [
        "mcp_agent_channel_bash_start",
        "mcp_mpa_subagent_bash_start",
        "mcp_agent_channel_read_file",
        "mcp_agent_channel_write_file",
    ] {
        assert!(
            !evaluate_tool_approval(HostRole::Captain, None, tool).is_allowed(),
            "captain must deny {tool}"
        );
        for sub_role in [
            SubagentRole::Reader,
            SubagentRole::Reviewer,
            SubagentRole::Worker,
        ] {
            assert!(
                !evaluate_tool_approval(HostRole::Subagent, Some(sub_role), tool).is_allowed(),
                "subagent {sub_role:?} must deny channel-prefixed {tool}"
            );
        }
    }

    // (c) Captain MUST deny arbitrary unknown tools under channel prefixes
    for evil in [
        "mcp_agent_channel_arbitrary_evil",
        "mcp_mpa_subagent_arbitrary_evil",
    ] {
        assert!(
            !evaluate_tool_approval(HostRole::Captain, None, evil).is_allowed(),
            "captain must deny unknown channel-prefixed tool {evil}"
        );
        for sub_role in [
            SubagentRole::Reader,
            SubagentRole::Reviewer,
            SubagentRole::Worker,
        ] {
            assert!(
                !evaluate_tool_approval(HostRole::Subagent, Some(sub_role), evil).is_allowed(),
                "subagent {sub_role:?} must deny {evil}"
            );
        }
    }

    // (d) Captain MUST allow double-hyphenated channel prefixes for allowlisted channel tools
    for good in [
        "mcp__agent-channel_agent-channel__whoami",
        "mcp_agent-channel_agent-channel_whoami",
    ] {
        assert!(
            evaluate_tool_approval(HostRole::Captain, None, good).is_allowed(),
            "captain must allow {good}"
        );
        for sub_role in [
            SubagentRole::Reader,
            SubagentRole::Reviewer,
            SubagentRole::Worker,
        ] {
            assert!(
                !evaluate_tool_approval(HostRole::Subagent, Some(sub_role), good).is_allowed(),
                "subagent {sub_role:?} must deny {good}"
            );
        }
    }

    // 2. Real AgyHost ACP session/request_permission verification across Captain, Reader, Reviewer, Worker
    let node_bin = find_node_bin();
    let mock_log_dir = cp.ws.root.join("mock-logs");
    let fake_agy = cp.ws.root.join("bin/agy");
    write_executable(&fake_agy, &build_mock_agy_script(&node_bin, &mock_log_dir));
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());
    env.remove("MPA_FORCE_HEADLESS");
    env.remove("MPA_HOST_MODE");

    cp.cp.spawn_agent("30", "PrefixParityCap").await.unwrap();
    cp.cp
        .create_project("proj-prefix-parity", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce(
            "30",
            "proj-prefix-parity",
            "captain",
            HarnessKind::Agy,
            60_000,
        )
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();

    let mcp_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/agent-channel");
    let cap_host = AgyHost::new(HostRole::Captain);
    let mut cap_rx = cap_host.subscribe_events();
    cap_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
            role: HostRole::Captain,
            agent_id: "30".into(),
            project: "proj-prefix-parity".into(),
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
            mcp_bin: mcp_bin.clone(),
            exec_socket: None,
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();

    let cap_ext_id = cap_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "pp-cap".into(),
            role: HostRole::Captain,
            subagent_role: None,
            model: None,
            system_prompt: "captain".into(),
            initial_prompt: "[PROBE_PREFIX_PARITY_PERMISSIONS]".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap()
        .external_session_id
        .unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(ev) = cap_rx.recv().await {
            if matches!(ev, HostEvent::Completed { ref session_id, .. } if session_id == "pp-cap") {
                break;
            }
        }
    })
    .await
    .unwrap();

    let sub_host = AgyHost::new(HostRole::Subagent);
    let mut sub_rx = sub_host.subscribe_events();
    sub_host
        .start_host(&HostConfig {
            effort: None,
            sub_effort: None,
            harness: HarnessKind::Agy,
            role: HostRole::Subagent,
            agent_id: "30".into(),
            project: "proj-prefix-parity".into(),
            working_dir: cp.ws.repo_dir(),
            state_dir: cp.ws.state_dir(),
            data_dir: cp.ws.data_dir(),
            model: None,
            source_ref: None,
            sub_model: None,
            session_nonce: None,
            daemon_api_base: None,
            admin_socket: None,
            admin_token: None,
            mcp_bin,
            exec_socket: Some(cp.ws.state_dir().join("exec.sock")),
            excerpt_only: false,
            channel_env: BTreeMap::new(),
        })
        .await
        .unwrap();

    let reader_ext = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "pp-reader".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "reader".into(),
            initial_prompt: "[PROBE_PREFIX_PARITY_PERMISSIONS]".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap()
        .external_session_id
        .unwrap();
    let reviewer_ext = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "pp-reviewer".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reviewer),
            model: None,
            system_prompt: "reviewer".into(),
            initial_prompt: "[PROBE_PREFIX_PARITY_PERMISSIONS]".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap()
        .external_session_id
        .unwrap();
    let worker_ext = sub_host
        .start_session(&SessionSpec {
            effort: None,
            session_id: "pp-worker".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Worker),
            model: None,
            system_prompt: "worker".into(),
            initial_prompt: "[PROBE_PREFIX_PARITY_PERMISSIONS]".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap()
        .external_session_id
        .unwrap();

    let mut done = BTreeSet::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while done.len() < 3 {
            if let Ok(HostEvent::Completed { session_id, .. }) = sub_rx.recv().await {
                done.insert(session_id);
            }
        }
    })
    .await
    .unwrap();

    let find_opt = |replies: &[Value], label: &str, ext_id: &str| -> String {
        let prefix = format!("{label}::{ext_id}::");
        replies
            .iter()
            .find_map(|v| {
                if v["id"].as_str().is_some_and(|s| s.starts_with(&prefix)) {
                    v["result"]["outcome"]["optionId"]
                        .as_str()
                        .map(str::to_owned)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| panic!("missing reply for {prefix}"))
    };

    let cap_replies: Vec<Value> =
        fs::read_to_string(mock_log_dir.join("perm-replies-captain.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    for label in [
        "exec-chan-whoami",
        "exec-chan-send",
        "exec-double-whoami",
        "exec-mpa-whoami",
        "exec-repo-status",
        "exec-mcptool-whoami",
        "exec-mcptool-rawinput",
        "chan-bash-start",
        "sub-bash-start",
        "chan-read-file",
        "chan-write-file",
        "chan-mcptool-bash",
        "chan-mcptool-input",
        "chan-evil",
        "sub-evil",
        "exec-bash-start",
    ] {
        assert_eq!(
            find_opt(&cap_replies, label, &cap_ext_id),
            "reject_once",
            "AgyHost ACP captain must deny {label}"
        );
    }
    for label in [
        "chan-dbl-hyphen-dunder",
        "chan-dbl-hyphen-single",
        "chan-repo-status",
        "chan-mcptool-args-null-rawinput",
    ] {
        assert_eq!(
            find_opt(&cap_replies, label, &cap_ext_id),
            "allow_once",
            "AgyHost ACP captain must allow {label}"
        );
    }
    assert_eq!(
        find_opt(
            &cap_replies,
            "exec-mcptool-args-rawinput-null-input",
            &cap_ext_id
        ),
        "reject_once",
        "AgyHost ACP captain must deny exec-mcptool-args-rawinput-null-input"
    );

    let sub_replies: Vec<Value> =
        fs::read_to_string(mock_log_dir.join("perm-replies-subagent.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    for (role_label, ext_id, is_worker) in [
        ("reader", &reader_ext, false),
        ("reviewer", &reviewer_ext, false),
        ("worker", &worker_ext, true),
    ] {
        for label in [
            "exec-chan-whoami",
            "exec-chan-send",
            "exec-double-whoami",
            "exec-mpa-whoami",
            "exec-mcptool-whoami",
            "exec-mcptool-rawinput",
            "chan-bash-start",
            "sub-bash-start",
            "chan-read-file",
            "chan-write-file",
            "chan-mcptool-bash",
            "chan-mcptool-input",
            "chan-evil",
            "sub-evil",
            "chan-dbl-hyphen-dunder",
            "chan-dbl-hyphen-single",
            "chan-mcptool-args-null-rawinput",
        ] {
            assert_eq!(
                find_opt(&sub_replies, label, ext_id),
                "reject_once",
                "AgyHost ACP {role_label} must deny {label}"
            );
        }
        for label in ["exec-repo-status", "chan-repo-status"] {
            assert_eq!(
                find_opt(&sub_replies, label, ext_id),
                "allow_once",
                "AgyHost ACP {role_label} must allow {label}"
            );
        }
        for label in ["exec-bash-start", "exec-mcptool-args-rawinput-null-input"] {
            assert_eq!(
                find_opt(&sub_replies, label, ext_id),
                if is_worker {
                    "allow_once"
                } else {
                    "reject_once"
                },
                "AgyHost ACP {role_label} {label} mismatch"
            );
        }
    }

    cap_host.stop_host().await.unwrap();
    sub_host.stop_host().await.unwrap();

    // 3. Node plugins/agy/mpa-hook.mjs full parity matrix (including rawInput & input args extraction)
    let hook_mjs = manifest_dir().join("plugins/agy/mpa-hook.mjs");
    let test_script = cp.ws.root.join("test-prefix-family-parity.mjs");
    let body = format!(
        r#"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const mod = await import({hook_url});
const root = {root_json};

assert.equal(mod.normalizeAgyToolName("mcp__agent-channel_agent-channel__whoami"), "whoami");
assert.equal(mod.normalizeAgyToolName("mcp_agent-channel_agent-channel_whoami"), "whoami");

const capHome = path.join(root, "cap-pf");
fs.mkdirSync(capHome, {{ recursive: true }});
fs.writeFileSync(path.join(capHome, ".mpa-runtime-state.json"), JSON.stringify({{
  version: 1,
  verified: true,
  harness: "agy",
  role: "captain",
  agy_home: capHome,
  session_roles: {{}},
}}));

const subHome = path.join(root, "sub-pf");
fs.mkdirSync(subHome, {{ recursive: true }});
fs.writeFileSync(path.join(subHome, ".mpa-runtime-state.json"), JSON.stringify({{
  version: 1,
  verified: true,
  harness: "agy",
  role: "subagent",
  agy_home: subHome,
  session_roles: {{ "c-reader": "reader", "c-reviewer": "reviewer", "c-worker": "worker" }},
}}));

const cases = [
  {{ label: "exec-chan-whoami", toolCall: {{ name: "mcp_agent_channel_exec_whoami" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "exec-chan-send", toolCall: {{ name: "mcp_agent_channel_exec_send" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "exec-double-whoami", toolCall: {{ name: "mcp_agent_channel_exec_agent_channel_exec_whoami" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "exec-mpa-whoami", toolCall: {{ name: "mcp__mpa_exec__whoami" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "exec-repo-status", toolCall: {{ name: "mcp_agent_channel_exec_repo_git_status" }}, cap: "deny", ro: "allow", worker: "allow" }},
  {{ label: "exec-mcptool-whoami", toolCall: {{ name: "mcp_tool", args: {{ ServerName: "agent_channel_exec", ToolName: "whoami" }} }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "exec-mcptool-rawinput", toolCall: {{ name: "mcp_tool", rawInput: {{ ServerName: "agent_channel_exec", ToolName: "whoami" }} }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "chan-bash-start", toolCall: {{ name: "mcp_agent_channel_bash_start" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "sub-bash-start", toolCall: {{ name: "mcp_mpa_subagent_bash_start" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "chan-read-file", toolCall: {{ name: "mcp_agent_channel_read_file" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "chan-write-file", toolCall: {{ name: "mcp_agent_channel_write_file" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "chan-mcptool-bash", toolCall: {{ name: "mcp_tool", args: {{ ServerName: "agent_channel", ToolName: "bash_start" }} }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "chan-mcptool-input", toolCall: {{ name: "call_mcp_tool", input: {{ ServerName: "agent_channel", ToolName: "bash_start" }} }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "chan-evil", toolCall: {{ name: "mcp_agent_channel_arbitrary_evil" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "sub-evil", toolCall: {{ name: "mcp_mpa_subagent_arbitrary_evil" }}, cap: "deny", ro: "deny", worker: "deny" }},
  {{ label: "chan-dbl-hyphen-dunder", toolCall: {{ name: "mcp__agent-channel_agent-channel__whoami" }}, cap: "allow", ro: "deny", worker: "deny" }},
  {{ label: "chan-dbl-hyphen-single", toolCall: {{ name: "mcp_agent-channel_agent-channel_whoami" }}, cap: "allow", ro: "deny", worker: "deny" }},
  {{ label: "chan-repo-status", toolCall: {{ name: "mcp_agent_channel_repo_git_status" }}, cap: "allow", ro: "allow", worker: "allow" }},
  {{ label: "exec-bash-start", toolCall: {{ name: "mcp_agent_channel_exec_bash_start" }}, cap: "deny", ro: "deny", worker: "allow" }},
  {{ label: "chan-mcptool-rawinput-whoami", toolCall: {{ name: "mcp_tool", rawInput: {{ ServerName: "agent_channel", ToolName: "whoami" }} }}, cap: "allow", ro: "deny", worker: "deny" }},
  {{ label: "exec-mcptool-input-bash-start", toolCall: {{ name: "call_mcp_tool", input: {{ ServerName: "agent_channel_exec", ToolName: "bash_start" }} }}, cap: "deny", ro: "deny", worker: "allow" }},
  {{ label: "chan-mcptool-args-null-rawinput", toolCall: {{ name: "mcp_tool", args: null, rawInput: {{ ServerName: "agent_channel", ToolName: "whoami" }} }}, cap: "allow", ro: "deny", worker: "deny" }},
  {{ label: "exec-mcptool-args-rawinput-null-input", toolCall: {{ name: "mcp_tool", args: null, rawInput: null, input: {{ ServerName: "agent_channel_exec", ToolName: "bash_start" }} }}, cap: "deny", ro: "deny", worker: "allow" }},
];

for (const c of cases) {{
  const capRes = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", toolCall: c.toolCall }},
    {{ env: {{ MPA_AGY_HOME: capHome }} }}
  );
  assert.equal(capRes.decision, c.cap, `Node captain mismatch for ${{c.label}}: got ${{capRes.decision}}`);

  for (const cid of ["c-reader", "c-reviewer"]) {{
    const roRes = await mod.handleHookInput(
      {{ hookEventName: "PreToolUse", conversationId: cid, toolCall: c.toolCall }},
      {{ env: {{ MPA_AGY_HOME: subHome }} }}
    );
    assert.equal(roRes.decision, c.ro, `Node ${{cid}} mismatch for ${{c.label}}: got ${{roRes.decision}}`);
  }}

  const workerRes = await mod.handleHookInput(
    {{ hookEventName: "PreToolUse", conversationId: "c-worker", toolCall: c.toolCall }},
    {{ env: {{ MPA_AGY_HOME: subHome }} }}
  );
  assert.equal(workerRes.decision, c.worker, `Node worker mismatch for ${{c.label}}: got ${{workerRes.decision}}`);
}}

console.log("PREFIX_FAMILY_PARITY_OK");
"#,
        hook_url = serde_json::to_string(&format!("file://{}", hook_mjs.display())).unwrap(),
        root_json = serde_json::to_string(&cp.ws.root.display().to_string()).unwrap(),
    );
    fs::write(&test_script, body).unwrap();
    let out = tokio::process::Command::new(find_node_bin())
        .arg(&test_script)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "node prefix family parity test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("PREFIX_FAMILY_PARITY_OK"));

    cp.shutdown().await;
}

#[test]
fn agy_host_resolve_mcp_tool_string_skips_explicit_json_null_and_empty_keys() {
    let tc1 = json!({
        "name": "mcp_tool",
        "args": {
            "ServerName": null,
            "serverName": "agent_channel",
            "ToolName": null,
            "toolName": "send"
        }
    });
    assert_eq!(
        AgyHost::resolve_mcp_tool_string(&tc1).as_deref(),
        Some("mcp_agent_channel_send")
    );
    assert!(evaluate_tool_approval(HostRole::Captain, None, "mcp_agent_channel_send").is_allowed());

    let tc2 = json!({
        "name": "call_mcp_tool",
        "rawInput": {
            "ServerName": "   ",
            "serverName": null,
            "server": "mpa_exec",
            "ToolName": "",
            "toolName": null,
            "tool": "bash_start"
        }
    });
    assert_eq!(
        AgyHost::resolve_mcp_tool_string(&tc2).as_deref(),
        Some("mcp_mpa_exec_bash_start")
    );
    assert!(evaluate_tool_approval(
        HostRole::Subagent,
        Some(SubagentRole::Worker),
        "mcp_mpa_exec_bash_start"
    )
    .is_allowed());
    assert!(
        !evaluate_tool_approval(HostRole::Captain, None, "mcp_mpa_exec_bash_start").is_allowed()
    );

    let tc3 = json!({
        "name": "mcp_tool",
        "input": {
            "ServerName": 123,
            "server": "agent_channel",
            "ToolName": false,
            "toolName": "whoami"
        }
    });
    assert_eq!(
        AgyHost::resolve_mcp_tool_string(&tc3).as_deref(),
        Some("mcp_agent_channel_whoami")
    );
}

#[tokio::test]
async fn agy_host_start_session_empty_initial_prompt_skips_turn_without_system_prompt_append() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let ws = TempWorkspace::new("empty-init-no-append");
    init_git_repo(&ws.repo_dir());

    let node_bin = find_node_bin();
    let mock_mcp = ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let rpc_log = ws.root.join("agy-empty-init-rpc.jsonl");
    let fake_agy = ws.root.join("bin/agy");
    let rpc_log_json = serde_json::to_string(&rpc_log.display().to_string()).unwrap();
    let script = format!(
        r#"#!{node_bin}
const fs = require("node:fs");
const readline = require("node:readline");

const rpcLog = {rpc_log_json};
const log = (obj) => fs.appendFileSync(rpcLog, JSON.stringify(obj) + "\n");
const send = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");

let seq = 0;
const rl = readline.createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  const trimmed = line.trim();
  if (!trimmed) return;
  const msg = JSON.parse(trimmed);
  log({{ op: msg.method ?? "reply", params: msg.params ?? null }});
  if (msg.method === "initialize") {{
    // Intentionally omit _meta.antigravity.systemPrompt.append (init_supports_system_prompt_append == false)
    send({{
      jsonrpc: "2.0",
      id: msg.id,
      result: {{
        protocolVersion: 1,
        agentInfo: {{ name: "Antigravity ACP Server", version: "1.5.20" }},
        agentCapabilities: {{
          loadSession: true,
          sessionCapabilities: {{ resume: {{}}, close: {{}}, load: {{}}, list: {{}} }},
        }},
      }},
    }});
    return;
  }}
  if (msg.method === "session/new") {{
    seq += 1;
    send({{
      jsonrpc: "2.0",
      id: msg.id,
      result: {{
        sessionId: `agy-noapp-${{seq}}`,
        models: {{ currentModelId: "gemini-4-neon-high" }},
      }},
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
        update: {{
          sessionUpdate: "agent_message_chunk",
          content: {{ type: "text", text: `reply:${{text}}` }},
        }},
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
    write_executable(&fake_agy, &script);

    env.remove("MPA_FORCE_HEADLESS");
    env.remove("MPA_HOST_MODE");
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());

    let host = AgyHost::new(HostRole::Subagent);
    let mut rx = host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Subagent,
        agent_id: "31".into(),
        project: "proj-agy-empty".into(),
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
            session_id: "agy-paused-init".into(),
            role: HostRole::Subagent,
            subagent_role: Some(SubagentRole::Reader),
            model: None,
            system_prompt: "Respawned host for agent 31 in project 'proj-agy-empty'.".into(),
            initial_prompt: String::new(),
            working_dir: ws.repo_dir(),
            resume_from: None,
        })
        .await
        .unwrap();
    assert_eq!(started.external_session_id.as_deref(), Some("agy-noapp-1"));

    tokio::time::sleep(Duration::from_millis(120)).await;
    while let Ok(ev) = rx.try_recv() {
        assert!(
            !matches!(ev, HostEvent::Completed { .. }),
            "AgyHost::start_session must NOT emit Completed when initial_prompt is empty: {ev:?}"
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
        "AgyHost::start_session must NOT send session/prompt when initial_prompt is empty (even with systemPrompt.append == false): {ops_before:?}"
    );

    // Session MUST be registered in self.sessions so subsequent send_prompt works cleanly.
    host.send_prompt("agy-paused-init", "wake after pause")
        .await
        .unwrap();
    let completed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(HostEvent::Completed {
                session_id, output, ..
            }) = rx.recv().await
            {
                if session_id == "agy-paused-init" {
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
async fn agy_host_sigkill_during_prompt_emits_host_exited_without_non_recoverable_failed() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("sigkill-prompt").await;
    init_git_repo(&cp.ws.repo_dir());

    let mock_mcp = cp.ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let node_bin = find_node_bin();
    let fake_agy = cp.ws.root.join("bin/agy");
    let script = format!(
        r#"#!{node_bin}
import {{ createInterface }} from "node:readline";

function send(obj) {{
  process.stdout.write(JSON.stringify(obj) + "\n");
}}

const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {{
    send({{
      jsonrpc: "2.0",
      id: msg.id,
      result: {{
        protocolVersion: 1,
        agentCapabilities: {{ _meta: {{ antigravity: {{ systemPrompt: {{ append: true }} }} }} }},
      }},
    }});
    return;
  }}
  if (msg.method === "session/new") {{
    send({{
      jsonrpc: "2.0",
      id: msg.id,
      result: {{ sessionId: "ext-agy-kill-1" }},
    }});
    return;
  }}
  if (msg.method === "session/prompt") {{
    send({{
      jsonrpc: "2.0",
      method: "session/update",
      params: {{
        sessionId: msg.params.sessionId,
        update: {{
          sessionUpdate: "agent_message_chunk",
          content: {{ type: "text", text: "in-flight" }},
        }},
      }},
    }});
    return;
  }}
}});
"#
    );
    write_executable(&fake_agy, &script);

    env.remove("MPA_FORCE_HEADLESS");
    env.remove("MPA_HOST_MODE");
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());

    cp.cp.spawn_agent("32", "AgyKillCap").await.unwrap();
    cp.cp
        .create_project("proj-agy-kill", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce("32", "proj-agy-kill", "captain", HarnessKind::Agy, 60_000)
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();

    let host = AgyHost::new(HostRole::Captain);
    let mut rx = host.subscribe_events();
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Captain,
        agent_id: "32".into(),
        project: "proj-agy-kill".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: Some(nonce),
        daemon_api_base: None,
        admin_socket: Some(cp.ws.state_dir().join("admin.sock")),
        admin_token: None,
        mcp_bin: mock_mcp,
        exec_socket: None,
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = host.start_host(&cfg).await.unwrap();
    let pid = info.pid.expect("expected live agy pid");
    host.start_session(&SessionSpec {
        effort: None,
        session_id: "agy-kill-sess".into(),
        role: HostRole::Captain,
        subagent_role: None,
        model: None,
        system_prompt: "test".into(),
        initial_prompt: "hang during prompt".into(),
        working_dir: cp.ws.repo_dir(),
        resume_from: None,
    })
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(HostEvent::Delta { session_id, text }) = rx.recv().await {
                if session_id == "agy-kill-sess" && text == "in-flight" {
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

#[tokio::test]
async fn agy_host_sigkill_before_session_new_with_stdout_holder_fails_fast() {
    let _env_lock = ENV_LOCK.lock().await;
    let mut env = EnvGuard::new();
    let cp = AgyTestControlPlane::start("sigkill-before-session-new").await;
    init_git_repo(&cp.ws.repo_dir());

    let mock_mcp = cp.ws.root.join("bin/agent-channel");
    write_executable(&mock_mcp, "#!/bin/sh\nexit 0\n");

    let holder_pid_file = cp.ws.root.join("holder.pid");
    let node_bin = find_node_bin();
    let fake_agy = cp.ws.root.join("bin/agy");
    let script = format!(
        r#"#!{node_bin}
import {{ spawn }} from "node:child_process";
import {{ writeFileSync }} from "node:fs";
import {{ createInterface }} from "node:readline";

const holder = spawn("sleep", ["30"], {{
  detached: true,
  stdio: ["ignore", "inherit", "ignore"],
}});
writeFileSync({holder_pid_json}, String(holder.pid));
holder.unref();

function send(obj) {{
  process.stdout.write(JSON.stringify(obj) + "\n");
}}

const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});
rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {{
    send({{
      jsonrpc: "2.0",
      id: msg.id,
      result: {{
        protocolVersion: 1,
        agentCapabilities: {{ _meta: {{ antigravity: {{ systemPrompt: {{ append: true }} }} }} }},
      }},
    }});
  }}
}});
"#,
        holder_pid_json = serde_json::to_string(&holder_pid_file.display().to_string()).unwrap(),
    );
    write_executable(&fake_agy, &script);

    env.remove("MPA_FORCE_HEADLESS");
    env.remove("MPA_HOST_MODE");
    env.set("MPA_AGY_BIN", &fake_agy.display().to_string());

    cp.cp.spawn_agent("33", "AgyFastFailCap").await.unwrap();
    cp.cp
        .create_project("proj-agy-fastfail", &cp.ws.repo_dir(), false)
        .await
        .unwrap();
    let nonce = cp
        .cp
        .mint_session_nonce(
            "33",
            "proj-agy-fastfail",
            "captain",
            HarnessKind::Agy,
            60_000,
        )
        .await
        .unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_owned();

    let host = AgyHost::new(HostRole::Captain);
    let cfg = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Agy,
        role: HostRole::Captain,
        agent_id: "33".into(),
        project: "proj-agy-fastfail".into(),
        working_dir: cp.ws.repo_dir(),
        state_dir: cp.ws.state_dir(),
        data_dir: cp.ws.data_dir(),
        model: None,
        source_ref: None,
        sub_model: None,
        session_nonce: Some(nonce),
        daemon_api_base: None,
        admin_socket: Some(cp.ws.state_dir().join("admin.sock")),
        admin_token: None,
        mcp_bin: mock_mcp,
        exec_socket: None,
        excerpt_only: false,
        channel_env: BTreeMap::new(),
    };

    let info = host.start_host(&cfg).await.unwrap();
    let pid = info.pid.expect("expected live agy pid");

    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
    tokio::time::sleep(Duration::from_millis(80)).await;

    let started = tokio::time::Instant::now();
    let res = tokio::time::timeout(
        Duration::from_secs(3),
        host.start_session(&SessionSpec {
            effort: None,
            session_id: "agy-fastfail-sess".into(),
            role: HostRole::Captain,
            subagent_role: None,
            model: None,
            system_prompt: "test".into(),
            initial_prompt: "should fail fast".into(),
            working_dir: cp.ws.repo_dir(),
            resume_from: None,
        }),
    )
    .await
    .expect("start_session must fail fast rather than waiting for 30s control timeout");

    if let Ok(raw_holder) = std::fs::read_to_string(&holder_pid_file) {
        if let Ok(hpid) = raw_holder.trim().parse::<libc::pid_t>() {
            if hpid > 1 {
                unsafe {
                    libc::kill(hpid, libc::SIGKILL);
                }
            }
        }
    }

    assert!(
        matches!(res, Err(HostError::HostStopped(_))),
        "expected Err(HostError::HostStopped) after SIGKILL before session/new, got {res:?} in {:?}",
        started.elapsed()
    );
}
