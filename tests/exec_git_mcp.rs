use agent_channel::orchestrator::exec::{
    estimate_mcp_tools_call_frame_bytes, has_live_pgid_member, BashStartRequest, ExecClient,
    ExecManager, MAX_MCP_FRAME_BYTES,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const AGENT_CHANNEL_BIN: &str = env!("CARGO_BIN_EXE_agent-channel");
const MPA_PROJECT_BIN: &str = env!("CARGO_BIN_EXE_mpa_project");
const MPA_AGENT_BIN: &str = env!("CARGO_BIN_EXE_mpa_agent");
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
            "mpa-egm-{label}-{}-{nanos:x}-{seq:x}",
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
        self.root.join("mpa-data")
    }

    fn repo_dir(&self, name: &str) -> PathBuf {
        let p = self.root.join("repos").join(name);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("README.md"), format!("# {name}\n")).unwrap();
        p
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn extract_field(line: &str, key: &str) -> Option<String> {
    let start = line.find(key)? + key.len();
    let rest = &line[start..];
    let end = rest.find([',', ')']).unwrap_or(rest.len());
    Some(rest[..end].trim().to_owned())
}

struct DaemonGuard {
    child: Option<Child>,
    exec_sock: PathBuf,
}

impl DaemonGuard {
    fn spawn(
        state_dir: &Path,
        memory_dir: &Path,
        data_dir: &Path,
        path_override: Option<&std::ffi::OsStr>,
    ) -> Self {
        Self::spawn_with_env(state_dir, memory_dir, data_dir, path_override, &[])
    }

    fn spawn_with_env(
        state_dir: &Path,
        memory_dir: &Path,
        data_dir: &Path,
        path_override: Option<&std::ffi::OsStr>,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let mut cmd = Command::new(AGENT_CHANNEL_BIN);
        cmd.arg("--state-dir")
            .arg(state_dir)
            .arg("serve")
            .arg("--memory-dir")
            .arg(memory_dir)
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--admin-http")
            .arg("127.0.0.1:0")
            .env_remove("AGENT_MEMORY_DIR")
            .env_remove("MPA_DATA_DIR")
            .env("MPA_HOST_MODE", "off")
            .stderr(Stdio::piped());
        if let Some(p) = path_override {
            cmd.env("PATH", p);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let mut line = String::new();
        let mut reader = BufReader::new(child.stderr.take().unwrap());
        reader.read_line(&mut line).unwrap();
        assert!(
            line.starts_with("Listening"),
            "unexpected daemon banner: {line}"
        );
        std::thread::spawn(move || {
            let mut l = String::new();
            while reader.read_line(&mut l).unwrap_or(0) > 0 {
                l.clear();
            }
        });
        let exec_sock =
            PathBuf::from(extract_field(&line, "exec_sock=").expect("missing exec_sock="));
        Self {
            child: Some(child),
            exec_sock,
        }
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            unsafe {
                libc::kill(c.id() as libc::pid_t, libc::SIGTERM);
            }
            let _ = c.wait();
        }
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_stub_harness_bin_dir(root: &Path, names: &[&str]) -> std::ffi::OsString {
    let stub_dir = root.join("stub-bin");
    fs::create_dir_all(&stub_dir).unwrap();
    for name in names {
        let bin_path = stub_dir.join(name);
        fs::write(&bin_path, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin_path, perms).unwrap();
    }
    let mut paths = vec![stub_dir];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).unwrap()
}

fn run_cli(
    bin: &str,
    state_dir: &Path,
    memory_dir: &Path,
    data_dir: &Path,
    args: &[&str],
    path_override: Option<&std::ffi::OsStr>,
) -> std::process::Output {
    let mut cmd = Command::new(bin);
    cmd.arg("--state-dir")
        .arg(state_dir)
        .arg("--memory-dir")
        .arg(memory_dir)
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .env("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN)
        .env_remove("AGENT_MEMORY_DIR")
        .env_remove("MPA_DATA_DIR");
    if let Some(p) = path_override {
        cmd.env("PATH", p);
    }
    cmd.output().unwrap()
}

fn run_git_cmd(repo: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap()
}

fn git_commit_file(repo: &Path, rel_file: &str, content: &str, message: &str) {
    let target = repo.join(rel_file);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&target, content).unwrap();
    assert!(run_git_cmd(repo, &["add", rel_file]).status.success());
    let commit = run_git_cmd(
        repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=TestUser",
            "-c",
            "user.email=test@local",
            "commit",
            "-m",
            message,
        ],
    );
    assert!(
        commit.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
}

struct McpClient {
    child: Option<Child>,
    input: Option<std::process::ChildStdin>,
    output: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl McpClient {
    fn spawn_channel(state_dir: &Path, cred_file: &Path) -> Self {
        let mut cmd = Command::new(AGENT_CHANNEL_BIN);
        cmd.arg("--state-dir")
            .arg(state_dir)
            .arg("mcp")
            .env_remove("AGENT_CHANNEL_ID")
            .env_remove("AGENT_CHANNEL_TOKEN")
            .env("AGENT_CHANNEL_STATE_DIR", state_dir)
            .env("AGENT_CHANNEL_CREDENTIALS_FILE", cred_file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        Self::from_command(cmd)
    }

    fn spawn_exec(
        state_dir: Option<&Path>,
        exec_sock: Option<&Path>,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let mut cmd = Command::new(AGENT_CHANNEL_BIN);
        if let Some(sd) = state_dir {
            cmd.arg("--state-dir").arg(sd);
        }
        cmd.arg("exec-mcp")
            .env_remove("AGENT_CHANNEL_ID")
            .env_remove("AGENT_CHANNEL_TOKEN")
            .env_remove("AGENT_CHANNEL_CREDENTIALS_FILE")
            .env_remove("AGENT_CHANNEL_STATE_DIR")
            .env_remove("MPA_EXEC_SOCKET")
            .env_remove("MPA_DATA_DIR")
            .env_remove("MPA_EXEC_OWNER_AGENT_ID")
            .env_remove("MPA_EXEC_SUBAGENT_ID")
            .env_remove("MPA_EXEC_PROJECT_NAME");
        if let Some(sock) = exec_sock {
            cmd.env("MPA_EXEC_SOCKET", sock);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        Self::from_command(cmd)
    }

    fn from_command(mut cmd: Command) -> Self {
        let mut child = cmd.spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child: Some(child),
            input: Some(input),
            output,
            id: 0,
        }
    }

    fn initialize(&mut self) -> Value {
        let resp = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "exec-git-mcp-test", "version": "1.0"}
            }),
        );
        assert_eq!(resp["result"]["protocolVersion"], "2025-11-25");
        writeln!(
            self.input.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        self.input.as_mut().unwrap().flush().unwrap();
        resp
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        writeln!(
            self.input.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        self.input.as_mut().unwrap().flush().unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        assert!(
            !line.is_empty(),
            "unexpected EOF waiting for response to {method}"
        );
        let val: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(val["id"], id);
        val
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn close_stdin_and_wait(&mut self) -> std::process::ExitStatus {
        drop(self.input.take());
        self.child.take().unwrap().wait().unwrap()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        drop(self.input.take());
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn tool_sc(resp: &Value) -> &Value {
    assert!(resp.get("error").is_none(), "unexpected rpc error: {resp}");
    &resp["result"]["structuredContent"]
}

#[tokio::test]
async fn exec_manager_pgid_timeout_anti_orphan_and_paging() {
    let ws = TempWorkspace::new("exec-core");
    let mgr = Arc::new(ExecManager::new());
    let client = ExecClient::in_process(mgr.clone());

    // 1. PGID isolation & grandchild kill
    let started = client
        .bash_start(BashStartRequest {
            command: "sleep 30 & wait".into(),
            cwd: Some(ws.root.clone()),
            timeout_sec: Some(30),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(started.pgid > 1);
    assert!(has_live_pgid_member(started.pgid));
    let killed = client.bash_kill(&started.job_id).await.unwrap();
    assert!(killed.killed);
    assert_eq!(killed.state, "killed");
    for _ in 0..30 {
        if !has_live_pgid_member(started.pgid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!has_live_pgid_member(started.pgid));

    // 2. Timeout watchdog
    let timed = client
        .bash_start(BashStartRequest {
            command: "sleep 30".into(),
            cwd: Some(ws.root.clone()),
            timeout_sec: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let st = client.bash_status(&timed.job_id).await.unwrap();
        if st.state != "running" {
            assert_eq!(st.state, "timed_out");
            break;
        }
        assert!(Instant::now() < deadline, "timeout watchdog did not fire");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!has_live_pgid_member(timed.pgid));

    // 3. Incremental UTF-8 offset/limit paging
    let paged = client
        .bash_start(BashStartRequest {
            command: "printf 'αβγδεζηθ\\nline2\\n'".into(),
            cwd: Some(ws.root.clone()),
            timeout_sec: Some(10),
            ..Default::default()
        })
        .await
        .unwrap();
    loop {
        let st = client.bash_status(&paged.job_id).await.unwrap();
        if st.state == "exited" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut off = 0u64;
    let mut combined = String::new();
    loop {
        let out = client
            .bash_output(&paged.job_id, Some(off), Some(5))
            .await
            .unwrap();
        combined.push_str(&out.data);
        off = out.next_offset;
        if out.eof {
            break;
        }
    }
    assert_eq!(combined, "αβγδεζηθ\nline2\n");

    // 4. Drop / shutdown_session kills active PGIDs
    let orphan = client
        .bash_start(BashStartRequest {
            command: "sleep 60".into(),
            cwd: Some(ws.root.clone()),
            timeout_sec: Some(120),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(has_live_pgid_member(orphan.pgid));
    drop(client);
    drop(mgr);
    for _ in 0..30 {
        if !has_live_pgid_member(orphan.pgid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!has_live_pgid_member(orphan.pgid));
}

#[test]
fn exec_mcp_standalone_credential_free_and_eof_cleanup() {
    let help = Command::new(AGENT_CHANNEL_BIN)
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_text.contains("exec-mcp"),
        "help missing exec-mcp: {help_text}"
    );

    let ws = TempWorkspace::new("exec-mcp-standalone");
    let isolated_home = ws.root.join("home");
    fs::create_dir_all(&isolated_home).unwrap();
    let home_str = isolated_home.to_string_lossy().to_string();

    // Run exec-mcp completely standalone (no daemon, no --state-dir, poisoned AGENT_CHANNEL_* vars)
    let mut mcp = McpClient::spawn_exec(
        None,
        None,
        &[
            ("HOME", &home_str),
            ("XDG_DATA_HOME", &home_str),
            ("AGENT_CHANNEL_ID", "1"),
            ("AGENT_CHANNEL_TOKEN", "poison-token"),
            ("AGENT_CHANNEL_CREDENTIALS_FILE", "/nonexistent/cred.json"),
            ("AGENT_CHANNEL_STATE_DIR", "/nonexistent/state-dir"),
        ],
    );

    // Pre-initialize server/discover must return -32002
    let pre_discover = mcp.request("server/discover", json!({}));
    assert_eq!(pre_discover["error"]["code"], -32002);

    mcp.initialize();

    // Post-initialize server/discover must return -32601
    let post_discover = mcp.request("server/discover", json!({}));
    assert_eq!(post_discover["error"]["code"], -32601);

    // Strictly 4 tools exposed
    let listed = mcp.request("tools/list", json!({}));
    let names: BTreeSet<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    let expected: BTreeSet<&str> = ["bash_start", "bash_status", "bash_output", "bash_kill"]
        .into_iter()
        .collect();
    assert_eq!(names, expected);

    // Captain tools rejected while server stays healthy
    for forbidden in ["whoami", "send", "memory_add", "subagent_spawn"] {
        let resp = mcp.call(forbidden, json!({}));
        assert_eq!(resp["error"]["code"], -32602);
    }

    // Invalid args rejected BEFORE spawning child process
    let marker0 = ws.root.join("marker0");
    let marker_neg = ws.root.join("marker_neg");
    let r_empty = mcp.call("bash_start", json!({"command": "   "}));
    assert_eq!(r_empty["result"]["isError"], true);
    let r_zero = mcp.call(
        "bash_start",
        json!({"command": format!("touch {}", marker0.display()), "timeout_sec": 0}),
    );
    assert_eq!(r_zero["result"]["isError"], true);
    let r_neg = mcp.call(
        "bash_start",
        json!({"command": format!("touch {}", marker_neg.display()), "timeout_sec": -5}),
    );
    assert_eq!(r_neg["result"]["isError"], true);
    let r_bad_cwd = mcp.call(
        "bash_start",
        json!({"command": "echo nope", "cwd": "/no/such/dir/mpa-test"}),
    );
    assert_eq!(r_bad_cwd["result"]["isError"], true);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!marker0.exists(), "timeout_sec=0 spawned a process!");
    assert!(!marker_neg.exists(), "timeout_sec=-5 spawned a process!");

    // Child env must strip all AGENT_CHANNEL_* vars
    let env_job = mcp.call(
        "bash_start",
        json!({"command": "env", "cwd": ws.root.to_string_lossy()}),
    );
    let env_jid = tool_sc(&env_job)["job_id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let st = mcp.call("bash_status", json!({"job_id": env_jid}));
        if tool_sc(&st)["status"] != "running" {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let env_out = mcp.call(
        "bash_output",
        json!({"job_id": env_jid, "offset": 0, "limit": 65536}),
    );
    let env_sc = tool_sc(&env_out);
    assert_eq!(env_sc["ok"], true);
    assert_eq!(env_sc["data"], env_sc["output"]);
    let env_text = env_sc["output"].as_str().unwrap();
    for var in [
        "AGENT_CHANNEL_ID=",
        "AGENT_CHANNEL_TOKEN=",
        "AGENT_CHANNEL_CREDENTIALS_FILE=",
        "AGENT_CHANNEL_STATE_DIR=",
    ] {
        assert!(!env_text.contains(var), "child env leaked {var}");
    }

    // Large output with max limit: frame with BOTH data and output stays <= 2 MiB
    let big = mcp.call(
        "bash_start",
        json!({"command": "yes \"line_data_payload_1234567890\" | head -n 45000", "cwd": ws.root.to_string_lossy()}),
    );
    let big_jid = tool_sc(&big)["job_id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let st = mcp.call("bash_status", json!({"job_id": big_jid}));
        if tool_sc(&st)["status"] != "running" {
            assert_eq!(tool_sc(&st)["exit_code"], 0);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(25));
    }
    let mut off = 0u64;
    let mut total_collected = String::new();
    for _ in 0..64 {
        let resp = mcp.call(
            "bash_output",
            json!({"job_id": big_jid, "offset": off, "limit": 524288}),
        );
        let frame_len = resp.to_string().len() + 1;
        assert!(
            frame_len <= MAX_MCP_FRAME_BYTES,
            "exec-mcp bash_output frame exceeded 2 MiB: {frame_len}"
        );
        let sc = tool_sc(&resp);
        assert_eq!(sc["data"], sc["output"]);
        assert!(estimate_mcp_tools_call_frame_bytes(sc) <= MAX_MCP_FRAME_BYTES);
        total_collected.push_str(sc["output"].as_str().unwrap());
        off = sc["next_offset"].as_u64().unwrap();
        if sc["eof"] == true {
            break;
        }
    }
    assert!(total_collected.contains("line_data_payload_1234567890"));
    assert!(total_collected.len() > 1_000_000);

    // Closing stdin reaps active sleep PGID
    let sleep_job = mcp.call(
        "bash_start",
        json!({"command": "sleep 60 & wait", "cwd": ws.root.to_string_lossy()}),
    );
    let pgid = tool_sc(&sleep_job)["pgid"].as_i64().unwrap() as i32;
    assert!(has_live_pgid_member(pgid));
    let exit = mcp.close_stdin_and_wait();
    assert!(exit.success());
    for _ in 0..40 {
        if !has_live_pgid_member(pgid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !has_live_pgid_member(pgid),
        "orphan PGID {pgid} survived EOF"
    );
}

#[test]
fn exec_mcp_via_daemon_exec_sock_persists_jobs_and_kills_on_eof() {
    let ws = TempWorkspace::new("exec-mcp-sock");
    let daemon = DaemonGuard::spawn(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir(), None);
    assert!(daemon.exec_sock.exists());

    // Spawn agent "1" so MPA_EXEC_OWNER_AGENT_ID persists to exec_jobs cleanly
    let spawn_out = run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["spawn", "--name", "worker1", "--id", "1"],
        None,
    );
    assert!(spawn_out.status.success());

    let mut mcp = McpClient::spawn_exec(
        Some(&ws.state_dir()),
        Some(&daemon.exec_sock),
        &[("MPA_EXEC_OWNER_AGENT_ID", "1")],
    );
    mcp.initialize();

    let unknown = mcp.call("bash_status", json!({"job_id": "missing-job"}));
    assert_eq!(unknown["result"]["isError"], true);
    assert_eq!(tool_sc(&unknown)["error"], "exec_job_not_found");

    let run = mcp.call(
        "bash_start",
        json!({"command": "echo sock-ok", "cwd": ws.root.to_string_lossy()}),
    );
    let jid = tool_sc(&run)["job_id"].as_str().unwrap().to_owned();
    for _ in 0..40 {
        let st = mcp.call("bash_status", json!({"job_id": jid}));
        if tool_sc(&st)["status"] == "exited" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = mcp.call(
        "bash_output",
        json!({"job_id": jid, "offset": 0, "limit": 4096}),
    );
    assert_eq!(tool_sc(&out)["output"], "sock-ok\n");
    assert_eq!(tool_sc(&out)["data"], "sock-ok\n");

    let bg = mcp.call(
        "bash_start",
        json!({"command": "sleep 60", "cwd": ws.root.to_string_lossy()}),
    );
    let pgid = tool_sc(&bg)["pgid"].as_i64().unwrap() as i32;
    assert!(has_live_pgid_member(pgid));
    let status = mcp.close_stdin_and_wait();
    assert!(status.success());
    for _ in 0..40 {
        if !has_live_pgid_member(pgid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!has_live_pgid_member(pgid));
}

#[test]
fn hub_git_peer_sync_fire_guards_grants_and_conflict_rollback() {
    let ws = TempWorkspace::new("hub-git-mcp");
    let path_override = create_stub_harness_bin_dir(&ws.root, &["codex", "pi"]);
    let _daemon = DaemonGuard::spawn(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(&path_override),
    );
    let zzz = ws.repo_dir("zzz");

    assert!(run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["new", "--name", "p1", "--location", zzz.to_str().unwrap()],
        Some(&path_override),
    )
    .status
    .success());
    for (id, name) in [("1", "leader"), ("2", "peer")] {
        assert!(run_cli(
            MPA_AGENT_BIN,
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            &["spawn", "--name", name, "--id", id],
            Some(&path_override),
        )
        .status
        .success());
    }
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "hire",
            "--harness",
            "codex",
            "--id",
            "1",
            "--project",
            "p1",
            "--leader"
        ],
        Some(&path_override),
    )
    .status
    .success());
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["hire", "--harness", "pi", "--id", "2", "--project", "p1"],
        Some(&path_override),
    )
    .status
    .success());

    let cred1 = ws.state_dir().join("credentials/agent-1.json");
    let cred2 = ws.state_dir().join("credentials/agent-2.json");
    let mut mcp1 = McpClient::spawn_channel(&ws.state_dir(), &cred1);
    let mut mcp2 = McpClient::spawn_channel(&ws.state_dir(), &cred2);
    mcp1.initialize();
    mcp2.initialize();

    let st2 = mcp2.call("mpa_git_status", json!({}));
    assert_eq!(tool_sc(&st2)["ok"], true);
    assert_eq!(tool_sc(&st2)["assigned_branch"], "mpa/agent-2");
    assert_eq!(tool_sc(&st2)["status"]["origin_matches_hub"], true);

    let ws2_path = PathBuf::from(tool_sc(&st2)["workspace_path"].as_str().unwrap());
    // Dirty worktree blocks fire
    fs::write(ws2_path.join("dirty.txt"), "dirty\n").unwrap();
    let fire_dirty = run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "2"],
        Some(&path_override),
    );
    assert!(!fire_dirty.status.success());

    // Commit -> unpushed blocks fire
    git_commit_file(
        &ws2_path,
        "dirty.txt",
        "peer2 change\n",
        "feat: peer2 change",
    );
    let fire_unpushed = run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "2"],
        Some(&path_override),
    );
    assert!(!fire_unpushed.status.success());

    // Push via mpa_git_sync -> unmerged to integration branch still blocks fire (unless --force)
    let push2 = mcp2.call("mpa_git_sync", json!({"action": "push"}));
    assert_eq!(tool_sc(&push2)["ok"], true);
    assert_eq!(tool_sc(&push2)["branch"], "mpa/agent-2");
    let fire_unmerged = run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "2"],
        Some(&path_override),
    );
    assert!(!fire_unmerged.status.success());

    // Leader 1 fetches and merges peer 2's branch from hub.git
    let fetch1 = mcp1.call(
        "mpa_git_sync",
        json!({"action": "fetch", "branch": "mpa/agent-2"}),
    );
    assert_eq!(tool_sc(&fetch1)["ok"], true);
    let merge1 = mcp1.call(
        "mpa_git_sync",
        json!({"action": "merge", "target_branch": "mpa/agent-2"}),
    );
    assert_eq!(tool_sc(&merge1)["ok"], true);
    let push1 = mcp1.call("mpa_git_sync", json!({"action": "push"}));
    assert_eq!(tool_sc(&push1)["ok"], true);

    // Peer 2 cannot call mpa_git_request_merge
    let peer_req = mcp2.call("mpa_git_request_merge", json!({"summary": "please merge"}));
    assert_eq!(peer_req["result"]["isError"], true);
    assert_eq!(tool_sc(&peer_req)["error"], "only_leader_can_ask_human");

    // Leader 1 calls mpa_git_request_merge -> pending question
    let ldr_req = mcp1.call(
        "mpa_git_request_merge",
        json!({"summary": "Ready to merge mpa/agent-1", "branch": "mpa/agent-1"}),
    );
    assert_eq!(tool_sc(&ldr_req)["ok"], true);
    let qid = tool_sc(&ldr_req)["question_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Apply without grant must fail
    let apply_no_grant = run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["apply", "--name", "p1", "--branch", "mpa/agent-1"],
        Some(&path_override),
    );
    assert!(!apply_no_grant.status.success());

    // A legacy once-grant leaves the target unbound.
    assert!(run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "answer",
            "--name",
            "p1",
            "--qid",
            &qid,
            "--grant-git-once",
            "approved once"
        ],
        Some(&path_override),
    )
    .status
    .success());
    assert!(!zzz.join("dirty.txt").exists());
    let apply_again = run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["apply", "--name", "p1", "--branch", "mpa/agent-1"],
        Some(&path_override),
    );
    assert!(!apply_again.status.success());

    assert!(String::from_utf8_lossy(&apply_again.stderr).contains("git_apply_target_required"));
    assert!(!zzz.join("dirty.txt").exists());

    // A conflicting branch grant cannot start a merge in ZZZ.
    git_commit_file(
        &zzz,
        "conflict.txt",
        "origin line\n",
        "feat: origin conflict",
    );
    let st1 = mcp1.call("mpa_git_status", json!({}));
    let ws1_path = PathBuf::from(tool_sc(&st1)["workspace_path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(ws1_path.join("dirty.txt")).unwrap(),
        "peer2 change\n"
    );
    git_commit_file(
        &ws1_path,
        "conflict.txt",
        "agent1 line\n",
        "feat: agent1 conflict",
    );
    assert_eq!(
        tool_sc(&mcp1.call("mpa_git_sync", json!({"action": "push"})))["ok"],
        true
    );

    let q2 = mcp1.call("mpa_git_request_merge", json!({"summary": "branch grant"}));
    let qid2 = tool_sc(&q2)["question_id"].as_str().unwrap().to_owned();
    assert!(run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "answer",
            "--name",
            "p1",
            "--qid",
            &qid2,
            "--grant-git-branch",
            "mpa/agent-1",
            "allow branch"
        ],
        Some(&path_override),
    )
    .status
    .success());
    let conflict_apply = run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["apply", "--name", "p1", "--branch", "mpa/agent-1"],
        Some(&path_override),
    );
    assert!(!conflict_apply.status.success());
    assert!(
        !run_git_cmd(&zzz, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .status
            .success()
    );
    let zzz_porcelain = run_git_cmd(&zzz, &["status", "--porcelain"]);
    assert!(String::from_utf8_lossy(&zzz_porcelain.stdout)
        .trim()
        .is_empty());

    // --force fire succeeds despite unmerged work
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "2", "--force"],
        Some(&path_override),
    )
    .status
    .success());
}

#[test]
fn mcp_project_human_and_server_discover_contracts() {
    let ws = TempWorkspace::new("mcp-project-human");
    let path_override = create_stub_harness_bin_dir(&ws.root, &["codex", "pi"]);
    let _daemon = DaemonGuard::spawn(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(&path_override),
    );
    let zzz = ws.repo_dir("zzz");
    assert!(run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["new", "--name", "p1", "--location", zzz.to_str().unwrap()],
        Some(&path_override),
    )
    .status
    .success());
    for (id, name) in [("1", "leader"), ("2", "peer"), ("3", "unhired")] {
        assert!(run_cli(
            MPA_AGENT_BIN,
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            &["spawn", "--name", name, "--id", id],
            Some(&path_override),
        )
        .status
        .success());
    }
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "hire",
            "--harness",
            "codex",
            "--id",
            "1",
            "--project",
            "p1",
            "--leader"
        ],
        Some(&path_override),
    )
    .status
    .success());
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["hire", "--harness", "pi", "--id", "2", "--project", "p1"],
        Some(&path_override),
    )
    .status
    .success());

    let mut mcp3 = McpClient::spawn_channel(
        &ws.state_dir(),
        &ws.state_dir().join("credentials/agent-3.json"),
    );
    assert_eq!(
        mcp3.request("server/discover", json!({}))["error"]["code"],
        -32002
    );
    mcp3.initialize();
    assert_eq!(
        mcp3.request("server/discover", json!({}))["error"]["code"],
        -32601
    );

    let tools = mcp3.request("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(tools.len(), 45);
    let tool_names: BTreeSet<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(!tool_names.contains("bash_start"));
    assert!(!tool_names.contains("bash_output"));

    // Unhired agent rejected
    let u_info = mcp3.call("project_info", json!({}));
    assert_eq!(u_info["result"]["isError"], true);
    assert_eq!(tool_sc(&u_info)["error"], "agent_not_in_project");
    let u_peers = mcp3.call("project_peers", json!({}));
    assert_eq!(u_peers["result"]["isError"], true);
    assert_eq!(tool_sc(&u_peers)["error"], "agent_not_in_project");
    let queue = json!({"action":"queue"});
    assert_eq!(
        tool_sc(&mcp3.call("project_plan", queue.clone()))["error"],
        "agent_not_in_project"
    );

    let mut mcp1 = McpClient::spawn_channel(
        &ws.state_dir(),
        &ws.state_dir().join("credentials/agent-1.json"),
    );
    let mut mcp2 = McpClient::spawn_channel(
        &ws.state_dir(),
        &ws.state_dir().join("credentials/agent-2.json"),
    );
    mcp1.initialize();
    mcp2.initialize();

    let pinfo = mcp1.call("project_info", json!({}));
    assert_eq!(tool_sc(&pinfo)["project_name"], "p1");
    assert_eq!(tool_sc(&pinfo)["is_leader"], true);
    let peers = mcp2.call("project_peers", json!({}));
    let peer_ids: Vec<&str> = tool_sc(&peers)["peers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["agent_id"].as_str())
        .collect();
    assert_eq!(peer_ids, vec!["1", "2"]);
    assert!(!peer_ids.contains(&"0"));

    // The authenticated identity and stored PLAN determine each assignment.
    let mut save = json!({"action":"save","revision":0,"tasks":[
        {"id":"a","owner":"2","scope":"src/lib.rs#parse","outcome":"Handle empty input","depends_on":[],"acceptance":"Empty input returns an error"},
        {"id":"b","owner":"2","scope":"tests/parse.rs#empty","outcome":"Cover empty input","depends_on":["a"],"acceptance":"Regression test passes"}
    ]});
    assert_eq!(
        tool_sc(&mcp2.call("project_plan", save.clone()))["error"],
        "only_leader_can_manage_plan"
    );
    for bad_owner in ["1", "3"] {
        save["tasks"][0]["owner"] = json!(bad_owner);
        assert_eq!(
            tool_sc(&mcp1.call("project_plan", save.clone()))["error"],
            "task_owner_must_be_project_member"
        );
    }
    save["tasks"][0]["owner"] = json!("2");
    let mut bad = save.clone();
    bad["tasks"][0]["depends_on"] = json!(["b"]);
    assert_eq!(
        tool_sc(&mcp1.call("project_plan", bad))["error"],
        "dependency_must_precede_task"
    );
    let mut bad = save.clone();
    bad["tasks"][1]["depends_on"] = json!([]);
    bad["tasks"][1]["scope"] = bad["tasks"][0]["scope"].clone();
    assert_eq!(
        tool_sc(&mcp1.call("project_plan", bad))["error"],
        "unordered_task_scope"
    );
    let mut bad = save.clone();
    bad["tasks"][1]["acceptance"] = json!(" ");
    assert_eq!(
        tool_sc(&mcp1.call("project_plan", bad))["error"],
        "invalid_atomic_task"
    );
    assert_eq!(
        tool_sc(&mcp1.call("project_plan", save.clone()))["revision"],
        1
    );
    assert_eq!(
        tool_sc(&mcp2.call("project_plan", json!({"action":"read"})))["tasks"],
        save["tasks"]
    );
    assert_eq!(
        tool_sc(&mcp1.call("project_plan", save))["error"],
        "stale_plan_revision"
    );
    let assign = json!({"revision":1,"task_id":"a"});
    let blocked = json!({"revision":1,"task_id":"b"});
    let fabricated = json!({"to":"2","request_id":"manual","payload":{
        "kind":"project_assignment","revision":1,"task":{"id":"b"}
    }});
    assert_eq!(
        tool_sc(&mcp1.call("send", fabricated))["error"],
        "use_project_assign"
    );
    assert_eq!(
        tool_sc(&mcp2.call("project_assign", assign.clone()))["error"],
        "only_leader_can_manage_plan"
    );
    assert_eq!(
        tool_sc(&mcp1.call("project_assign", blocked.clone()))["error"],
        "task_dependencies_pending"
    );
    let accept = json!({"action":"accept","revision":1,"task_id":"a","evidence":"Reviewed empty-input result"});
    assert_eq!(
        tool_sc(&mcp1.call("project_plan", accept.clone()))["error"],
        "task_not_assigned"
    );
    let first = mcp1.call("project_assign", assign.clone());
    assert_eq!(tool_sc(&first)["messages"][0]["recipient"], "2");
    let member_queue = mcp2.call("project_plan", queue.clone());
    let orders = &tool_sc(&member_queue)["orders"];
    assert_eq!(orders[0]["status"], "NEEDS_REVIEW");
    assert_eq!(orders[1]["status"], "LOCKED");
    assert_eq!(orders[1]["pending_dependencies"], json!(["a"]));
    let output = run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["--json", "queue", "--name", "p1"],
        Some(&path_override),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(cli["queue"]["orders"], *orders);
    assert_eq!(
        tool_sc(&first),
        tool_sc(&mcp1.call("project_assign", assign))
    );
    let mail = mcp2.call("receive", json!({}));
    let messages = tool_sc(&mail)["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["payload"]["task"]["id"], "a");
    assert_eq!(tool_sc(&mcp1.call("project_plan", accept))["ok"], true);
    let reviewed = mcp1.call("project_plan", queue);
    let current = &tool_sc(&reviewed)["orders"];
    assert_eq!(current[0]["work_order_id"], orders[0]["work_order_id"]);
    assert_eq!(current[0]["status"], "ACCEPTED");
    assert_eq!(current[1]["status"], "READY");
    assert_eq!(current[1]["pending_dependencies"], json!([]));
    assert_eq!(tool_sc(&mcp1.call("project_assign", blocked))["ok"], true);
    assert_eq!(
        tool_sc(&mcp1.call("subagent_spawn", json!({"role":"worker","prompt":"write"})))["error"],
        "leader_cannot_spawn_worker"
    );
    assert_eq!(
        tool_sc(&mcp2.call("subagent_spawn", json!({"role":"reader","prompt":"read"})))["error"],
        "managed_subagents_disabled"
    );

    // Non-leader rejected on ask_human and direct send to "0"
    let bad_ask = mcp2.call("ask_human", json!({"prompt": "peer ask"}));
    assert_eq!(bad_ask["result"]["isError"], true);
    assert_eq!(tool_sc(&bad_ask)["error"], "only_leader_can_ask_human");
    let bad_send0 = mcp2.call(
        "send",
        json!({"to": "0", "request_id": "peer-to-0", "payload": {"msg": "nope"}}),
    );
    assert_eq!(bad_send0["result"]["isError"], true);
    assert_eq!(
        tool_sc(&bad_send0)["error"],
        "only_leader_can_message_human"
    );

    // Unknown question_id
    let unknown_q = mcp1.call("question_status", json!({"question_id": "missing-q"}));
    assert_eq!(unknown_q["result"]["isError"], true);
    assert_eq!(tool_sc(&unknown_q)["error"], "unknown_question");

    // Leader ask_human -> pending -> answer -> answered -> 2nd answer fails
    let ask = mcp1.call(
        "ask_human",
        json!({"prompt": "Choose A or B", "kind": "decision", "options": ["A", "B"]}),
    );
    assert_eq!(tool_sc(&ask)["status"], "pending");
    let qid = tool_sc(&ask)["question_id"].as_str().unwrap().to_owned();
    let qs_pending = mcp1.call("question_status", json!({"question_id": qid}));
    assert_eq!(tool_sc(&qs_pending)["question"]["status"], "pending");

    let inbox = console(&ws, "inbox p1\nq\n", "/missing");
    assert!(
        inbox.contains(&qid) && inbox.contains("mpa_project answer"),
        "{inbox}"
    );

    assert!(run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["answer", "--name", "p1", "--qid", &qid, "A"],
        Some(&path_override),
    )
    .status
    .success());
    let ans2 = run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["answer", "--name", "p1", "--qid", &qid, "B"],
        Some(&path_override),
    );
    assert!(!ans2.status.success());

    let qs_done = mcp1.call("question_status", json!({"question_id": qid}));
    assert_eq!(tool_sc(&qs_done)["question"]["status"], "answered");
    assert_eq!(tool_sc(&qs_done)["question"]["answer_text"], "A");
}

#[test]
fn mcp_subagent_lifecycle_and_max_8_concurrent_limit() {
    let ws = TempWorkspace::new("mcp-subagent");
    let path_override = create_stub_harness_bin_dir(&ws.root, &["codex"]);
    let _daemon = DaemonGuard::spawn(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(&path_override),
    );
    let zzz = ws.repo_dir("zzz");
    assert!(run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["new", "--name", "p1", "--location", zzz.to_str().unwrap()],
        Some(&path_override),
    )
    .status
    .success());
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["spawn", "--name", "cap", "--id", "1"],
        Some(&path_override),
    )
    .status
    .success());
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "hire",
            "--harness",
            "codex",
            "--id",
            "1",
            "--project",
            "p1",
            "--sub-model",
            "sm"
        ],
        Some(&path_override),
    )
    .status
    .success());

    let mut mcp = McpClient::spawn_channel(
        &ws.state_dir(),
        &ws.state_dir().join("credentials/agent-1.json"),
    );
    mcp.initialize();

    let listed = mcp.request("tools/list", json!({}));
    let spawn_def = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "subagent_spawn")
        .unwrap();
    assert_eq!(
        spawn_def["inputSchema"]["properties"]["role"]["enum"],
        json!(["reader", "reviewer", "worker"])
    );

    // Invalid role & empty prompt rejected
    let bad_role = mcp.call("subagent_spawn", json!({"role": "admin", "prompt": "x"}));
    assert_eq!(bad_role["result"]["isError"], true);
    let empty_prompt = mcp.call("subagent_spawn", json!({"role": "reader", "prompt": "   "}));
    assert_eq!(empty_prompt["result"]["isError"], true);

    // Spawn 8 concurrent active subagents
    let mut ids = Vec::new();
    for i in 0..8 {
        let role = match i % 3 {
            0 => "reader",
            1 => "reviewer",
            _ => "worker",
        };
        let spawned = mcp.call(
            "subagent_spawn",
            json!({"role": role, "prompt": format!("task {i}")}),
        );
        assert_eq!(spawned["result"]["isError"], false);
        let sid = tool_sc(&spawned)["subagent_id"]
            .as_str()
            .unwrap()
            .to_owned();
        ids.push(sid);
    }

    // 9th active spawn rejected atomically
    let ninth = mcp.call(
        "subagent_spawn",
        json!({"role": "worker", "prompt": "overflow"}),
    );
    assert_eq!(ninth["result"]["isError"], true);
    assert_eq!(tool_sc(&ninth)["error"], "subagent_limit_reached");

    // Status (list & single) + output + unknown errors
    let list_res = mcp.call("subagent_status", json!({}));
    assert_eq!(tool_sc(&list_res)["active_count"], 8);
    assert_eq!(tool_sc(&list_res)["subagents"].as_array().unwrap().len(), 8);

    let single_res = mcp.call("subagent_status", json!({"subagent_id": ids[0]}));
    assert_eq!(tool_sc(&single_res)["subagent_id"], ids[0]);
    assert_eq!(tool_sc(&single_res)["status"], "queued");

    let out_res = mcp.call("subagent_output", json!({"subagent_id": ids[0]}));
    assert_eq!(tool_sc(&out_res)["subagent_id"], ids[0]);

    let missing_out = mcp.call("subagent_output", json!({"subagent_id": "nonexistent-sub"}));
    assert_eq!(missing_out["result"]["isError"], true);
    assert_eq!(tool_sc(&missing_out)["error"], "subagent_not_found");

    // Fire blocked while active subagents exist
    let blocked_fire = run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "1"],
        Some(&path_override),
    );
    assert!(!blocked_fire.status.success());

    // Cancel one frees slot; duplicate cancel MUST fail (T2-F13-05)
    let cancel_one = mcp.call("subagent_cancel", json!({"subagent_id": ids[0]}));
    assert_eq!(cancel_one["result"]["isError"], false);
    assert_eq!(tool_sc(&cancel_one)["status"], "cancelled");

    let dup_cancel = mcp.call("subagent_cancel", json!({"subagent_id": ids[0]}));
    assert_eq!(dup_cancel["result"]["isError"], true);
    assert_eq!(tool_sc(&dup_cancel)["error"], "subagent_already_terminal");

    let replacement = mcp.call(
        "subagent_spawn",
        json!({"role": "reader", "prompt": "slot freed"}),
    );
    assert_eq!(replacement["result"]["isError"], false);
    let rep_id = tool_sc(&replacement)["subagent_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Cancel remaining active subagents so fire succeeds
    for sid in ids.iter().skip(1).chain(std::iter::once(&rep_id)) {
        let c = mcp.call("subagent_cancel", json!({"subagent_id": sid}));
        assert_eq!(c["result"]["isError"], false);
    }
    let unblocked_fire = run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "1"],
        Some(&path_override),
    );
    assert!(unblocked_fire.status.success());
}

#[test]
fn mcp_repo_metadata_tools_read_only_and_path_traversal_guards() {
    let ws = TempWorkspace::new("mcp-repo-meta");
    let path_override = create_stub_harness_bin_dir(&ws.root, &["codex"]);
    let _daemon = DaemonGuard::spawn(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(&path_override),
    );
    let zzz = ws.repo_dir("zzz");
    fs::create_dir_all(zzz.join("src")).unwrap();
    fs::write(zzz.join("src/main.rs"), "fn main() {}\n").unwrap();

    assert!(run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["new", "--name", "p1", "--location", zzz.to_str().unwrap()],
        Some(&path_override),
    )
    .status
    .success());
    for (id, name) in [("1", "cap"), ("2", "unhired")] {
        assert!(run_cli(
            MPA_AGENT_BIN,
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            &["spawn", "--name", name, "--id", id],
            Some(&path_override),
        )
        .status
        .success());
    }
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "hire",
            "--harness",
            "codex",
            "--id",
            "1",
            "--project",
            "p1",
            "--leader"
        ],
        Some(&path_override),
    )
    .status
    .success());

    // Unhired agent rejected
    let mut mcp_unhired = McpClient::spawn_channel(
        &ws.state_dir(),
        &ws.state_dir().join("credentials/agent-2.json"),
    );
    mcp_unhired.initialize();
    for tool_name in ["repo_git_status", "repo_git_log", "repo_tree"] {
        let resp = mcp_unhired.call(tool_name, json!({}));
        assert_eq!(resp["result"]["isError"], true);
        assert_eq!(tool_sc(&resp)["error"], "agent_not_in_project");
    }

    let mut mcp = McpClient::spawn_channel(
        &ws.state_dir(),
        &ws.state_dir().join("credentials/agent-1.json"),
    );
    mcp.initialize();

    let pinfo = mcp.call("project_info", json!({}));
    let ws1 = PathBuf::from(tool_sc(&pinfo)["workspace_path"].as_str().unwrap());
    let outside_secret = ws.root.join("outside_secret.txt");
    fs::write(&outside_secret, "do-not-read\n").unwrap();
    std::os::unix::fs::symlink(&outside_secret, ws1.join("secret_link")).unwrap();
    std::os::unix::fs::symlink(ws.root.as_path(), ws1.join("root_link")).unwrap();

    // Valid read-only calls
    let r_status = mcp.call("repo_git_status", json!({"path": "src"}));
    assert_eq!(r_status["result"]["isError"], false);
    assert_eq!(tool_sc(&r_status)["clean"], true);

    let r_log = mcp.call("repo_git_log", json!({"limit": 5, "path": "src"}));
    assert_eq!(r_log["result"]["isError"], false);
    assert_eq!(tool_sc(&r_log)["count"], 1);

    let r_tree = mcp.call("repo_tree", json!({"max_depth": 2, "max_entries": 50}));
    assert_eq!(r_tree["result"]["isError"], false);
    let tree_entries = tool_sc(&r_tree)["entries"].as_array().unwrap();
    assert!(tree_entries.iter().any(|e| e["path"] == "src/main.rs"));
    assert!(tree_entries.iter().all(|e| e["name"] != ".git"));
    assert!(!tree_entries
        .iter()
        .any(|e| e["path"].as_str().unwrap_or("").starts_with("root_link/")));

    // Traversal, absolute path, flag injection, .git, symlink escape rejected
    for bad in [
        "../outside_secret.txt",
        "/etc/passwd",
        "-p",
        "--stat",
        ".git",
        ".git/config",
        "secret_link",
        "root_link/outside_secret.txt",
    ] {
        assert_eq!(
            mcp.call("repo_git_status", json!({"path": bad}))["result"]["isError"],
            true
        );
        assert_eq!(
            mcp.call("repo_git_log", json!({"path": bad}))["result"]["isError"],
            true
        );
        assert_eq!(
            mcp.call("repo_tree", json!({"path": bad}))["result"]["isError"],
            true
        );
    }
    assert_eq!(
        mcp.call("repo_git_log", json!({"branch": "--upload-pack=sh"}))["result"]["isError"],
        true
    );
}

#[test]
fn fs_read_mcp_is_credential_free_and_strictly_root_confined() {
    let ws = TempWorkspace::new("fs-read-mcp");
    let root = ws.root.join("workspace");
    let zzz = ws.root.join("zzz-protected");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(&zzz).unwrap();
    fs::write(root.join("src/lib.rs"), "line1\npub fn hello() {}\nline3\n").unwrap();
    fs::write(root.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
    let secret = zzz.join("secret.txt");
    fs::write(&secret, "TOP_SECRET_ZZZ\n").unwrap();
    std::os::unix::fs::symlink(&secret, root.join("escape_file_link")).unwrap();
    std::os::unix::fs::symlink(&zzz, root.join("escape_dir_link")).unwrap();

    // Spawn fs-read-mcp WITHOUT any AGENT_CHANNEL_* credentials (and with poisoned creds ignored).
    let mut cmd = Command::new(AGENT_CHANNEL_BIN);
    cmd.arg("fs-read-mcp")
        .arg("--root")
        .arg(&root)
        .env_remove("AGENT_CHANNEL_ID")
        .env_remove("AGENT_CHANNEL_TOKEN")
        .env_remove("AGENT_CHANNEL_CREDENTIALS_FILE")
        .env_remove("AGENT_CHANNEL_STATE_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut mcp = McpClient::from_command(cmd);
    mcp.initialize();

    let list_resp = mcp.request("tools/list", json!({}));
    let tool_names: BTreeSet<String> = list_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        tool_names,
        ["find_by_name", "grep_search", "list_dir", "read_file"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );

    // Valid read_file with line range
    let rf = mcp.call(
        "read_file",
        json!({"path": "src/lib.rs", "start_line": 2, "end_line": 2}),
    );
    assert_eq!(rf["result"]["isError"], false);
    assert_eq!(tool_sc(&rf)["content"], "pub fn hello() {}\n");
    assert_eq!(tool_sc(&rf)["total_lines"], 3);

    // Valid list_dir skips .git and does not descend into symlinks
    let ld = mcp.call("list_dir", json!({"max_depth": 3}));
    assert_eq!(ld["result"]["isError"], false);
    let entries = tool_sc(&ld)["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["path"] == "src/lib.rs"));
    assert!(entries.iter().all(|e| e["name"] != ".git"));
    assert!(!entries
        .iter()
        .any(|e| e["path"].as_str().unwrap_or("").contains("secret.txt")));

    // Valid grep_search & find_by_name
    let gs = mcp.call("grep_search", json!({"pattern": "hello"}));
    assert_eq!(gs["result"]["isError"], false);
    assert_eq!(tool_sc(&gs)["matches"].as_array().unwrap().len(), 1);
    assert_eq!(tool_sc(&gs)["matches"][0]["path"], "src/lib.rs");

    let fb = mcp.call("find_by_name", json!({"pattern": "*.rs"}));
    assert_eq!(fb["result"]["isError"], false);
    assert_eq!(tool_sc(&fb)["matches"].as_array().unwrap().len(), 1);
    assert_eq!(tool_sc(&fb)["matches"][0]["path"], "src/lib.rs");

    // Traversal, absolute path outside root, and symlink escape to ZZZ MUST be rejected
    for bad in [
        "../zzz-protected/secret.txt",
        secret.to_str().unwrap(),
        "escape_file_link",
        "escape_dir_link/secret.txt",
    ] {
        let r = mcp.call("read_file", json!({"path": bad}));
        assert_eq!(
            r["result"]["isError"], true,
            "expected read_file({bad}) to fail"
        );
        assert_eq!(tool_sc(&r)["error"], "path_outside_workspace");

        let g = mcp.call("grep_search", json!({"pattern": "TOP_SECRET", "path": bad}));
        assert_eq!(
            g["result"]["isError"], true,
            "expected grep_search({bad}) to fail"
        );
    }
}

#[test]
fn exec_mcp_defaults_omitted_cwd_to_mpa_exec_default_cwd_when_set() {
    let ws = TempWorkspace::new("exec-default-cwd");
    let target_dir = ws.root.join("agent-ws");
    let other_dir = ws.root.join("other-dir");
    fs::create_dir_all(&target_dir).unwrap();
    fs::create_dir_all(&other_dir).unwrap();

    let mut mcp = McpClient::spawn_exec(
        None,
        None,
        &[("MPA_EXEC_DEFAULT_CWD", target_dir.to_str().unwrap())],
    );
    mcp.initialize();

    let start = mcp.call("bash_start", json!({"command": "pwd"}));
    assert_eq!(start["result"]["isError"], false);
    let job_id = tool_sc(&start)["job_id"].as_str().unwrap().to_owned();

    let mut output = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let st = mcp.call("bash_status", json!({"job_id": job_id}));
        if tool_sc(&st)["state"] != "running" {
            let out = mcp.call("bash_output", json!({"job_id": job_id}));
            output = tool_sc(&out)["output"].as_str().unwrap().to_owned();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        fs::canonicalize(output.trim()).unwrap(),
        fs::canonicalize(&target_dir).unwrap()
    );

    // Explicit cwd still overrides MPA_EXEC_DEFAULT_CWD
    let start2 = mcp.call(
        "bash_start",
        json!({"command": "pwd", "cwd": other_dir.to_str().unwrap()}),
    );
    assert_eq!(start2["result"]["isError"], false);
    let job_id2 = tool_sc(&start2)["job_id"].as_str().unwrap().to_owned();
    let mut output2 = String::new();
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline2 {
        let st = mcp.call("bash_status", json!({"job_id": job_id2}));
        if tool_sc(&st)["state"] != "running" {
            let out = mcp.call("bash_output", json!({"job_id": job_id2}));
            output2 = tool_sc(&out)["output"].as_str().unwrap().to_owned();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        fs::canonicalize(output2.trim()).unwrap(),
        fs::canonicalize(&other_dir).unwrap()
    );
}

#[tokio::test]
async fn daemon_hook_workspace_takes_precedence_over_mpa_exec_default_cwd() {
    let ws = TempWorkspace::new("g4-hook-vs-default-cwd");
    let zzz = ws.repo_dir("zzz-g4");
    assert!(run_git_cmd(&zzz, &["init", "-b", "main"]).status.success());
    git_commit_file(&zzz, "README.md", "# g4\n", "init");
    let other_dir = ws.root.join("daemon-default-cwd");
    fs::create_dir_all(&other_dir).unwrap();
    let path_override = create_stub_harness_bin_dir(&ws.root, &["codex"]);

    let daemon = DaemonGuard::spawn_with_env(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(&path_override),
        &[("MPA_EXEC_DEFAULT_CWD", other_dir.to_str().unwrap())],
    );
    let exec_sock = daemon.exec_sock.clone();

    assert!(run_cli(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["new", "--name", "p1", "--location", zzz.to_str().unwrap()],
        Some(&path_override),
    )
    .status
    .success());
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["spawn", "--name", "leader", "--id", "1"],
        Some(&path_override),
    )
    .status
    .success());
    assert!(run_cli(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "hire",
            "--harness",
            "codex",
            "--id",
            "1",
            "--project",
            "p1",
            "--role",
            "member"
        ],
        Some(&path_override),
    )
    .status
    .success());

    let expected_agent_ws = ws.data_dir().join("workspaces/p1/agents/1");
    assert!(expected_agent_ws.is_dir());

    let client = ExecClient::connect_unix(&exec_sock).await.unwrap();

    // 1. With owner_agent_id="1" & project_name="p1" & cwd=None, hook workspace MUST win over MPA_EXEC_DEFAULT_CWD
    let start = tokio::time::timeout(
        Duration::from_secs(5),
        client.bash_start(BashStartRequest {
            command: "pwd".into(),
            cwd: None,
            timeout_sec: Some(10),
            owner_agent_id: Some("1".into()),
            subagent_id: None,
            project_name: Some("p1".into()),
            session_id: None,
        }),
    )
    .await
    .expect("bash_start timed out")
    .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut pwd_out = String::new();
    while tokio::time::Instant::now() < deadline {
        let st = client.bash_status(&start.job_id).await.unwrap();
        if st.state != "running" {
            pwd_out = client
                .bash_output(&start.job_id, None, None)
                .await
                .unwrap()
                .data;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        fs::canonicalize(pwd_out.trim()).unwrap(),
        fs::canonicalize(&expected_agent_ws).unwrap(),
        "MPA_EXEC_DEFAULT_CWD hijacked hired agent's workspace"
    );

    // 2. Without owner_agent_id (hook returns None), MPA_EXEC_DEFAULT_CWD fallback MUST still apply
    let fallback = client
        .bash_start(BashStartRequest {
            command: "pwd".into(),
            cwd: None,
            timeout_sec: Some(10),
            owner_agent_id: None,
            subagent_id: None,
            project_name: None,
            session_id: None,
        })
        .await
        .unwrap();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut pwd_fallback = String::new();
    while tokio::time::Instant::now() < deadline2 {
        let st = client.bash_status(&fallback.job_id).await.unwrap();
        if st.state != "running" {
            pwd_fallback = client
                .bash_output(&fallback.job_id, None, None)
                .await
                .unwrap()
                .data;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        fs::canonicalize(pwd_fallback.trim()).unwrap(),
        fs::canonicalize(&other_dir).unwrap()
    );
}

#[test]
fn fs_read_mcp_handles_oversized_single_line_utf8_without_empty_or_eof_scan() {
    let ws = TempWorkspace::new("fs-read-oversized-line");
    let root = ws.root.join("workspace");
    fs::create_dir_all(&root).unwrap();

    // 1. >512 KiB single-line UTF-8 file with 4-byte emoji characters straddling the 512 KiB boundary
    let mut big_line = "a".repeat(512 * 1024 - 1);
    big_line.push_str(&"🦀".repeat(50_000));
    fs::write(root.join("oneline.txt"), &big_line).unwrap();

    // 2. Multi-line file whose line 2 exceeds 512 KiB
    let mut multi = String::from("line1-ok\n");
    multi.push_str(&"b".repeat(600 * 1024));
    fs::write(root.join("multiline.txt"), &multi).unwrap();

    let mut cmd = Command::new(AGENT_CHANNEL_BIN);
    cmd.arg("fs-read-mcp")
        .arg("--root")
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut mcp = McpClient::from_command(cmd);
    mcp.initialize();

    let r1 = mcp.call(
        "read_file",
        json!({"path": "oneline.txt", "start_line": 1, "end_line": 5}),
    );
    assert_eq!(r1["result"]["isError"], false, "{r1}");
    let sc1 = tool_sc(&r1);
    assert_eq!(sc1["truncated"], true, "{sc1}");
    assert_eq!(sc1["end_line"], 1, "{sc1}");
    let content1 = sc1["content"].as_str().unwrap();
    assert!(
        !content1.is_empty(),
        "oversized line returned empty content"
    );
    assert!(
        content1.len() <= 512 * 1024,
        "content exceeded 512 KiB: {}",
        content1.len()
    );
    assert!(
        content1.len() >= 512 * 1024 - 3,
        "expected full UTF-8-safe prefix up to 512 KiB, got {}",
        content1.len()
    );
    assert!(content1.starts_with("aaaa"));

    let r2 = mcp.call(
        "read_file",
        json!({"path": "multiline.txt", "start_line": 1, "end_line": 5}),
    );
    assert_eq!(r2["result"]["isError"], false, "{r2}");
    let sc2 = tool_sc(&r2);
    assert_eq!(sc2["truncated"], true, "{sc2}");
    assert_eq!(sc2["end_line"], 1, "{sc2}");
    assert_eq!(sc2["content"], "line1-ok\n");
}

// Exercise the real daemon, CLI, nonce verification, host adapter, and memory
// writer without using a model service or inheriting a real Codex profile.
#[test]
fn work_daemon_cold_runs_and_secretary_approval() {
    let ws = TempWorkspace::new("cold");
    let path = create_stub_harness_bin_dir(&ws.root, &["codex"]);
    let fake = ws.root.join("stub-bin/codex");
    fs::write(&fake,r#"#!/usr/bin/env python3
import sys,json,os
def emit(**kw):
    print(json.dumps(kw),flush=True)
if 'exec' in sys.argv:
    req=json.load(sys.stdin)
    emit(summary="propose",operation=dict(action="create",outcome=req["user"],scope="demo",acceptance="report"))
    sys.exit()
for line in sys.stdin:
    r=json.loads(line)
    if 'id' not in r: continue
    method=r.get("method")
    if method=="thread/start":
        emit(id=r["id"],result={"thread":{"id":"thread"}})
    elif method=="turn/start":
        import subprocess
        def call(**args):
            result=subprocess.run([os.environ["AGENT_CHANNEL_BIN"],"call",json.dumps(args)],capture_output=True,timeout=4)
            return json.loads(result.stdout)
        assert os.environ["MPA_WORK_RUN"]=="1"
        assert call(op="whoami")["agent_id"]=="61"
        info=call(op="project_info")
        assert info["project_name"]=="cold" and info["is_leader"]
        found=call(op="project_kb_search",query="callback")["items"]
        assert len(found)==1
        key=found[0]["id"]
        assert call(op="project_kb_get",id=key)["items"][0]["entry"]["content"]=="once"
        assert call(op="project_kb_history",id=key)["items"][0]["revision"]==1
        assert call(op="project_plan",action="queue")["project"]=="cold"
        assert call(op="project_plan",action="save")["error"]=="run_operation_denied"
        assert call(op="memory_list")["error"]=="run_operation_denied"
        assert call(op="mpa_git_sync",action="push")["error"]=="run_operation_denied"
        emit(id=r["id"],result={"turn":{"id":"t","status":"inProgress"}})
        msg={"threadId":"thread","turn":{"id":"t","status":"inProgress"}}
        emit(method="turn/started",params=msg)
        emit(method="item/agentMessage/delta",params={"threadId":"thread","turnId":"t","delta":"Checking the queue."})
        emit(method="item/completed",params={"threadId":"thread","turnId":"t","item":{"type":"agentMessage","phase":"commentary","text":"Checking the queue."}})
        emit(method="item/started",params={"threadId":"thread","turnId":"t","item":{"type":"agentMessage","phase":"final_answer"}})
        text=json.dumps(dict(action="submit",evidence="process-"+str(os.getpid())))
        emit(method="item/agentMessage/delta",params={"threadId":"thread","turnId":"t","delta":text})
        msg["turn"]["status"]="completed"
        emit(method="turn/completed",params=msg)
    else:
        emit(id=r["id"],result={"userAgent":"fixture"})
"#).unwrap();
    let home = ws.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let _daemon = DaemonGuard::spawn_with_env(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(&path),
        &[
            ("MPA_HOST_MODE", "on"),
            ("MPA_CODEX_BIN", fake.to_str().unwrap()),
            ("CODEX_HOME", home.to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
            ("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN),
        ],
    );
    let cli = |bin, args: &[&str]| {
        let output = run_cli(
            bin,
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            args,
            Some(&path),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    cli(
        MPA_PROJECT_BIN,
        &[
            "--json",
            "new",
            "--name",
            "cold",
            "--location",
            ws.repo_dir("sample").to_str().unwrap(),
        ],
    );
    cli(
        MPA_AGENT_BIN,
        &["--json", "spawn", "--name", "lead", "--id", "61"],
    );
    let director = |r: Value| cli(MPA_PROJECT_BIN, &["director", &r.to_string()]);
    let work = |r: Value| cli(MPA_PROJECT_BIN, &["work", "--name", "cold", &r.to_string()]);
    let write = |mut r: Value| {
        r["version"] = work(json!({"action":"list"}))["version"].clone();
        r["request_id"] = json!(format!("request-{}", r["version"]));
        work(r)
    };
    write(json!({"action":"enable"}));
    write(json!({"action":"join","agent":"61","harness":"codex"}));
    write(json!({"action":"leader","agent":"61"}));
    let seed = json!({"action":"seed","entry":{"kind":"overview","title":"callback","content":"once","basis":"verified"},"request_id":"seed","version":3});
    cli(
        MPA_PROJECT_BIN,
        &["knowledge", "--name", "cold", &seed.to_string()],
    );
    for i in 1..=2 {
        let ask = json!({"action":"ask","project":"cold","text":format!("goal-{i}"),"request_id":format!("goal-{i}")});
        let proposal = director(ask.clone());
        assert_eq!(proposal["status"], "pending");
        assert_eq!(director(ask)["seq"], proposal["seq"]);
        director(json!({"action":"decide","project":"cold","seq":proposal["seq"],"approve":true}));
    }
    write(json!({"action":"automatic","on":true}));
    let begin = Instant::now();
    loop {
        let board = work(json!({"action":"list"}));
        let orders = board["orders"].as_array().unwrap();
        assert_eq!(orders.len(), 2);
        assert!(!orders.iter().any(|o| o["state"] == "FAILED"), "{board}");
        if orders.iter().all(|o| o["state"] == "SUBMITTED") {
            assert_ne!(orders[0]["result"], orders[1]["result"]);
            break;
        }
        assert!(begin.elapsed() < Duration::from_secs(15), "{board}");
        std::thread::sleep(Duration::from_millis(80));
    }
    // The short CLI must show the actual evidence and use the latest
    // version for human review, including projects created by mpa_project.
    let review = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_mpa"))
            .env_clear()
            .env("PATH", &path)
            .env("HOME", &home)
            .env("AGENT_CHANNEL_STATE_DIR", ws.state_dir())
            .current_dir(ws.root.join("repos/sample"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let status = review(&["status"]);
    assert!(status.contains("process-") && status.contains("mpa accept"));
    let id = status
        .split_whitespace()
        .find(|s| s.starts_with("WO-"))
        .unwrap();
    assert!(review(&["accept", id, "checked"]).contains("ACCEPTED"));
    // The second displayed task must use its own ID and preserve the first review.
    let reviewed = console(&ws, "3\n1\n4\n1\nverified in menu\nb\nq\n", "/missing");
    assert!(
        reviewed.contains("process-") && reviewed.contains("Accepted"),
        "{reviewed}"
    );
    let board = work(json!({"action":"list"}));
    assert_eq!(board["orders"][0]["note"], "checked");
    assert_eq!(board["orders"][1]["state"], "ACCEPTED");
    assert_eq!(board["orders"][1]["note"], "verified in menu");
    let inbox = director(json!({"action":"inbox","project":"cold"}));
    assert_eq!(inbox["entries"].as_array().unwrap().len(), 2);
    let dir = fs::read_dir(ws.memory_dir().join("work/cold"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("61");
    let store = agent_channel::memory::store::AgentMemoryStore::open("61".into(), dir).unwrap();
    let (memories, count) = store.list_memories(None, None, None, 5, 0).unwrap();
    assert_eq!(count, 2);
    for m in memories {
        assert_eq!(m.metadata["project"], "cold");
        assert!(m.task_id.as_deref().unwrap().starts_with("WO-"));
        assert_eq!(m.metadata["order"], m.task_id.unwrap());
    }
}

#[test]
fn mpa_first_run_from_installed_binaries_without_shell_helpers() {
    let ws = TempWorkspace::new("first");
    let repo = ws.repo_dir("sample repo");
    let home = ws.root.join("empty home");
    let bin = home.join(".local/bin");
    let install = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_mpa"))
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "")
            .env("MPA_PI_BIN", AGENT_CHANNEL_BIN)
            .env("MPA_AGY_BIN", AGENT_CHANNEL_BIN)
            .arg("install")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let instructions = install(&[]);
    for hint in ["export PATH=", "run mpa", "mpa --help", "mpa --lang zh"] {
        assert!(instructions.contains(hint), "{instructions}");
    }
    assert!(!home.join(".pi").exists());
    assert!(!home.join(".gemini").exists());
    assert!(home
        .join(".local/share/my-power-agent/plugins/pi/host.mjs")
        .is_file());
    let settings = home.join(".pi/agent/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, r#"{"theme":"keep","packages":["other"]}"#).unwrap();
    for _ in 0..2 {
        install(&["--harnesses", "pi,agy"]);
        let pi: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_eq!(pi["theme"], "keep");
        assert_eq!(pi["packages"][0], "other");
        assert_eq!(pi["packages"].as_array().unwrap().len(), 2);
        let agy: Value = serde_json::from_slice(
            &fs::read(home.join(".gemini/config/plugins/agent-channel/mcp_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            agy["mcpServers"]["agent_channel"]["command"],
            json!(bin.join("agent-channel"))
        );
    }
    assert!(run_git_cmd(&repo, &["init"]).status.success());
    git_commit_file(&repo, "README.md", "# sample", "init");
    let _daemon = DaemonGuard::spawn(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir(), None);
    let cli = |args: &[&str], ok: bool| {
        let out = Command::new(bin.join("mpa"))
            .env_clear()
            .env("MPA_LANG", "zh")
            .env("HOME", &home)
            .env("AGENT_CHANNEL_STATE_DIR", ws.state_dir())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("MPA_CODEX_BIN", AGENT_CHANNEL_BIN)
            .env("MPA_PI_BIN", "/missing")
            .env("MPA_DSH_BIN", "/missing")
            .env("MPA_AGY_BIN", "/missing")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{args:?} {out:?}");
        String::from_utf8(if ok { out.stdout } else { out.stderr }).unwrap()
    };
    assert!(cli(&[], true).contains("mpa init"));
    assert!(cli(&["doctor"], true).contains("mpa init codex"));
    let help = cli(&["0", "--help"], true);
    for hint in [
        "0 号指挥台",
        "答复 app WO-",
        "停止 app",
        "批准 app 7",
        "mpa_project answer",
    ] {
        assert!(help.contains(hint), "{help}");
    }
    assert!(cli(&["--lang", "en", "0", "--help"], true).contains("Local console"));
    assert!(cli(&["--lang", "en", "memory", "status"], true).contains("Task embeddings"));
    assert!(cli(&["--lang", "invalid"], false).contains("en|zh"));
    let status = cli(&["memory", "status"], true);
    let fields: Vec<_> = status.split_whitespace().collect();
    assert!(
        fields.windows(2).any(|pair| pair == ["工单嵌入", "关闭"]),
        "{status}"
    );
    assert!(cli(&["memory", "test"], false).contains("没有启用模型"));
    fs::write(repo.join("local.txt"), "private").unwrap();
    fs::write(repo.join("README.md"), "staged").unwrap();
    assert!(run_git_cmd(&repo, &["add", "README.md"]).status.success());
    fs::write(repo.join("README.md"), "unstaged").unwrap();
    let status = run_git_cmd(&repo, &["status", "--porcelain"]).stdout;
    let staged = run_git_cmd(&repo, &["rev-parse", ":README.md"]).stdout;
    assert!(cli(&["doctor"], true).contains("HEAD"));
    assert!(cli(&["init"], true).contains("HEAD"));
    let hub = ws.data_dir().join("workspaces/sample-repo/hub.git");
    assert_eq!(
        run_git_cmd(&hub, &["show", "HEAD:README.md"]).stdout,
        b"# sample"
    );
    assert!(!run_git_cmd(
        &hub,
        &[
            "cat-file",
            "-e",
            std::str::from_utf8(&staged).unwrap().trim()
        ]
    )
    .status
    .success());
    assert!(!run_git_cmd(&hub, &["show", "HEAD:local.txt"])
        .status
        .success());
    assert_eq!(
        run_git_cmd(&repo, &["status", "--porcelain"]).stdout,
        status
    );
    assert_eq!(
        run_git_cmd(&repo, &["rev-parse", ":README.md"]).stdout,
        staged
    );
    assert_eq!(fs::read(repo.join("README.md")).unwrap(), b"unstaged");
    let before = cli(&["status"], true);
    assert!(before.contains("sample-repo"));
    assert_eq!(before.matches("codex").count(), 2);
    cli(&["init"], true);
    assert_eq!(cli(&["status"], true), before);
    let output = cli(&["task", "检查启动命令"], true);
    assert!(output.contains("READY") && output.contains("mpa start"));
    assert!(cli(&["--lang", "en", "0", "status sample-repo"], true).contains("READY · Queued"));
    assert!(cli(&["start"], true).contains("mpa stop"));
    assert!(cli(&["stop"], true).contains("mpa start"));
    assert_eq!(
        run_git_cmd(&repo, &["status", "--porcelain"]).stdout,
        status
    );
    let empty = ws.root.join("empty project");
    let unborn = ws.root.join("unborn");
    fs::create_dir(&unborn).unwrap();
    assert!(run_git_cmd(&unborn, &["init"]).status.success());
    let batch = format!("初始化项目 {}、{}", empty.display(), unborn.display());
    let result = cli(&["0", &batch], true);
    assert_eq!(result.matches("首次空提交").count(), 2);
    assert!(!cli(&["0", &batch], true).contains("首次空提交"));
    for dir in [&empty, &unborn] {
        assert_eq!(
            run_git_cmd(dir, &["rev-list", "--count", "HEAD"]).stdout,
            b"1\n"
        );
        assert!(run_git_cmd(dir, &["ls-tree", "-r", "HEAD"])
            .stdout
            .is_empty());
    }
    assert!(cli(&["projects"], true).contains("empty-project"));
    assert!(cli(&["0", "下单 empty-project 初始化应用"], true).contains("READY"));
    assert!(cli(&["-p", "empty-project", "status"], true).contains("初始化应用"));
    assert!(cli(&["0", "收件箱 empty-project"], true).contains("收件箱"));
    assert!(!cli(&["status"], true).contains("初始化应用"));
    let loose = ws.repo_dir("loose");
    assert!(cli(&["init", loose.to_str().unwrap()], false).contains("目录非空"));
    assert!(!loose.join(".git").exists());
}

fn console(ws: &TempWorkspace, input: &str, client: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mpa"))
        .env_clear()
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_MESSAGES", "fr_FR.UTF-8")
        .env("HOME", &ws.root)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("AGENT_CHANNEL_STATE_DIR", ws.state_dir())
        .env("AGENT_MEMORY_DIR", ws.memory_dir())
        .env("MPA_DATA_DIR", ws.data_dir())
        .env("MPA_CODEX_BIN", client)
        .env("MPA_PI_BIN", "/missing")
        .env("MPA_DSH_BIN", "/missing")
        .env("MPA_AGY_BIN", "/missing")
        .current_dir(&ws.root)
        .arg("0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn mpa_guided_console_switches_language_and_requires_opt_in() {
    let ws = TempWorkspace::new("guided");
    let state = ws.state_dir();
    let invoke = |input: &str, client: &str| console(&ws, input, client);
    let practice = invoke("0\n1\n1\ny\nL\n0\n1\n2\nq\n", "/missing");
    assert!(practice.contains("Agent 0 is you") && practice.contains("0 号就是你"));
    assert!(practice.contains("Sample accepted") && practice.contains("模拟验收完成"));
    assert!(!state.exists(), "practice should not start the daemon");

    let _daemon = DaemonGuard::spawn(&state, &ws.memory_dir(), &ws.data_dir(), None);
    let local = invoke("3\n2\n~/my app\nb\nq\n", "/missing");
    assert!(
        local.contains("No projects yet") && local.contains("No AI client found"),
        "{local}"
    );
    let queued = invoke(
        "3\n1\n1\n1\nInspect README\n2\n\nL\nb\nq\n",
        AGENT_CHANNEL_BIN,
    );
    assert!(
        queued.contains("Queued  Inspect README") && queued.contains("等待执行  Inspect README"),
        "{queued}"
    );
    assert!(queued.contains("Charges may apply") && !queued.contains("Auto-run on"));
    let stopped = invoke(
        "3\n1\n2\ny\n1\nUnconfirmed\nn\n2\nb\nstatus my-app\n",
        AGENT_CHANNEL_BIN,
    );
    assert!(
        stopped.contains("Auto-run on") && stopped.contains("Running tasks can finish"),
        "{stopped}"
    );
    assert!(!stopped.contains("Unconfirmed"));
    let reopened = invoke("3\n1\n", AGENT_CHANNEL_BIN);
    assert!(reopened.contains("Auto-run off") && reopened.contains("Queued  Inspect README"));
}

#[test]
fn secretary_host_cannot_forge_user_actions_or_reuse_its_scoped_token() {
    let ws = TempWorkspace::new("secretary");
    let path = create_stub_harness_bin_dir(&ws.root, &["codex"]);
    let fake = ws.root.join("stub-bin/codex");
    let home = ws.root.join("private");
    fs::create_dir_all(&home).unwrap();
    fs::write(&fake,r#"#!/usr/bin/env python3
import sys,os,json,subprocess
def emit(**args):
    print(json.dumps(args),flush=True)
for line in sys.stdin:
    r=json.loads(line)
    if "id" not in r: continue
    if r.get("method")=="thread/start":
        emit(id=r["id"],result={"thread":{"id":"fixture"}})
    elif r.get("method")=="turn/start":
        assert "MPA_ADMIN_TOKEN" not in os.environ
        assert not os.environ.get("MPA_PROJECT_NAME")
        assert os.environ["MPA_PROJECT_ROLE"]=="secretary"
        def call(**kw):
            p=subprocess.run([os.environ["AGENT_CHANNEL_BIN"],"call",json.dumps(kw)],capture_output=True,timeout=4)
            return json.loads(p.stdout)
        identity=call(op="whoami")
        assert identity["agent_id"]!="0" and identity["role"]=="secretary"
        assert call(op="inbox")["error"]=="service_operation_denied"
        assert call(op="mpa_git_sync",action="push")["error"]=="service_operation_denied"
        assert call(op="project_plan",action="work",request={"action":"create"})["error"]=="service_operation_denied"
        assert call(op="secretary_step",step_id="wrong")["error"]=="service_operation_denied"
        ctx=call(op="secretary_context")
        assert ctx["next"]["action"]=="create"
        step=ctx["next"]["id"]
        assert call(op="secretary_step",step_id=step,text="forged")["error"]=="service_operation_denied"
        step_reply=call(op="secretary_step",step_id=step)
        assert step_reply["status"]=="done"
        assert call(op="secretary_step",step_id=step)["order_id"]==step_reply["order_id"]
        with open(os.environ["MPA_TEST_MARKER"],"w") as f:
            f.write(json.dumps({"agent_id":identity["agent_id"],"token":os.environ["AGENT_CHANNEL_TOKEN"]}))
        emit(id=r["id"],result={"turn":{"id":"t","status":"inProgress"}})
        msg={"threadId":"fixture","turn":{"id":"t","status":"inProgress"}}
        emit(method="turn/started",params=msg)
        emit(method="item/agentMessage/delta",params={"threadId":"fixture","turnId":"t","delta":"completed"})
        msg["turn"]["status"]="completed"
        emit(method="turn/completed",params=msg)
    else:
        emit(id=r["id"],result={"userAgent":"fixture"})
"#).unwrap();
    let marker = home.join("revoked.json");
    let _daemon = DaemonGuard::spawn_with_env(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(&path),
        &[
            ("MPA_HOST_MODE", "on"),
            ("MPA_CODEX_BIN", fake.to_str().unwrap()),
            ("CODEX_HOME", home.to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
            ("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN),
            ("MPA_ADMIN_TOKEN", "do-not-forward"),
            ("MPA_TEST_MARKER", marker.to_str().unwrap()),
        ],
    );
    let cli = |bin, args: &[&str]| {
        let o = run_cli(
            bin,
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            args,
            Some(&path),
        );
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice::<Value>(&o.stdout).unwrap()
    };
    let root = ws.repo_dir("sample");
    cli(
        MPA_PROJECT_BIN,
        &[
            "--json",
            "new",
            "--name",
            "app",
            "--location",
            root.to_str().unwrap(),
        ],
    );
    cli(
        MPA_AGENT_BIN,
        &["--json", "spawn", "--name", "lead", "--id", "17"],
    );
    let secretary = |r: Value| cli(MPA_PROJECT_BIN, &["secretary", &r.to_string()]);
    secretary(json!({"action":"configure","version":0,"policy":{
        "roots":{"app":root},"team":[{"agent":"17","harness":"pi"}],
        "allow":["team","create"],"secretary":{"harness":"codex","model":"fixture"}}}));
    assert_eq!(
        secretary(json!({"action":"send","request_id":"team","text":"接管 app"}))["status"],
        "done"
    );
    let req = json!({"action":"send","request_id":"goal","text":"app 交办 补测试","use_host":true});
    let out = secretary(req.clone());
    assert_eq!(out["status"], "done", "{out}");
    let mut auth: Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
    auth["op"] = json!("whoami");
    let mut socket =
        std::os::unix::net::UnixStream::connect(ws.state_dir().join("channel.sock")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    writeln!(socket, "{auth}").unwrap();
    let mut raw = String::new();
    BufReader::new(socket).read_line(&mut raw).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap()["error"],
        "unauthorized"
    );
    assert_eq!(secretary(req), out);
    assert_eq!(
        cli(
            MPA_PROJECT_BIN,
            &["work", "--name", "app", r#"{"action":"list"}"#]
        )["orders"][0]["outcome"],
        "补测试"
    );
}

#[path = "exec_git_mcp/snapshot_runs.rs"]
mod snapshot_runs;
