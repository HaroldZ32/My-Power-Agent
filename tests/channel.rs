use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::{fs::DirBuilderExt, net::UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_agent-channel");
static FIXTURE_ID: AtomicU32 = AtomicU32::new(0);

fn token(id: &str) -> String {
    id.repeat(32)
}

struct Fixture {
    root: PathBuf,
    process: Option<Child>,
}

impl Fixture {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ach-{:x}-{stamp:x}-{sequence:x}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        fs::write(
            root.join("roster"),
            json!({
                "1": token("1"), "2": token("2"), "3": token("3"), "4": token("4")
            })
            .to_string(),
        )
        .unwrap();
        let mut fixture = Self {
            root,
            process: None,
        };
        fixture.start();
        fixture
    }

    fn start(&mut self) {
        let mut child = Command::new(BIN)
            .arg("--state-dir")
            .arg(self.root.join("s"))
            .arg("serve")
            .arg("--roster")
            .arg(self.root.join("roster"))
            .arg("--memory-dir")
            .arg(self.root.join("mem"))
            .args(["--capacity", "128"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        self.process = Some(child);
        assert!(line.starts_with("Listening"), "{line}");
    }

    fn crash(&mut self) {
        if let Some(mut child) = self.process.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    fn socket(&self) -> PathBuf {
        self.root.join("s/channel.sock")
    }

    fn call(&self, id: &str, request: Value) -> Value {
        call(&self.socket(), id, request)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.crash();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn call(path: &Path, id: &str, mut request: Value) -> Value {
    let mut socket = UnixStream::connect(path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    request["agent_id"] = id.into();
    if request.get("token").is_none() {
        request["token"] = token(id).into();
    }
    writeln!(socket, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn waiting(fixture: &Fixture, id: &'static str, request: Value) -> mpsc::Receiver<Value> {
    let path = fixture.socket();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        tx.send(call(&path, id, request)).unwrap();
    });
    rx
}

#[test]
fn queue_routing_atomicity_and_recovery() {
    let mut fixture = Fixture::new();
    let cli = Command::new(BIN)
        .arg("--state-dir")
        .arg(fixture.root.join("s"))
        .args(["call", r#"{"op":"whoami"}"#])
        .env("AGENT_CHANNEL_ID", "1")
        .env("AGENT_CHANNEL_TOKEN", token("1"))
        .output()
        .unwrap();
    assert!(cli.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&cli.stdout).unwrap()["agent_id"],
        "1"
    );
    assert_eq!(
        fixture.call("1", json!({"op":"whoami","token":token("2")}))["error"],
        "unauthorized"
    );

    let receive = waiting(&fixture, "2", json!({"op":"receive","wait_ms":2000}));
    std::thread::sleep(Duration::from_millis(25));
    let send = json!({"op":"send","to":"2","request_id":"task","payload":{"task":"work"}});
    let now = Instant::now();
    let sent = fixture.call("1", send.clone());
    let message = receive.recv_timeout(Duration::from_secs(1)).unwrap()["messages"][0].clone();
    eprintln!("Durable send and receiver wake: {:?}", now.elapsed());
    let id = message["id"].clone();
    assert_eq!(id, sent["messages"][0]["id"]);
    assert_eq!(fixture.call("2", json!({"op":"inbox"}))["pending"], 1);
    assert_eq!(
        fixture.call("2", json!({"op":"receive","after_id":id}))["messages"],
        json!([])
    );
    assert_eq!(
        fixture.call("3", json!({"op":"ack","ids":[id]}))["error"],
        "unknown_message"
    );
    assert_eq!(
        fixture.call("2", json!({"op":"ack","ids":[id,999999]}))["error"],
        "unknown_message"
    );
    assert_eq!(fixture.call("2", json!({"op":"inbox"}))["pending"], 1);
    assert_eq!(
        fixture.call("2", json!({"op":"ack","ids":[id]}))["ok"],
        true
    );
    let reply = fixture.call(
        "2",
        json!({"op":"send","to":"1","request_id":"reply","payload":"ok","reply_to":id}),
    );
    assert_eq!(reply["thread_id"], sent["thread_id"]);
    let broadcast = fixture.call(
        "1",
        json!({"op":"send","to":"*","request_id":"group","payload":null}),
    );
    assert_eq!(broadcast["messages"].as_array().unwrap().len(), 3);

    let now = Instant::now();
    std::thread::scope(|threads| {
        for lane in 0..16 {
            let fixture = &fixture;
            threads.spawn(move || {
                for number in 0..8 {
                    if lane == 15 && number == 7 {
                        break;
                    }
                    let result = fixture.call(
                        "2",
                        json!({"op":"send","to":"3",
                        "request_id":format!("{lane}-{number}"),"payload":number}),
                    );
                    assert_eq!(result["ok"], true, "{result}");
                }
            });
        }
    });
    eprintln!(
        "127 durable sends from 16 concurrent clients: {:?}",
        now.elapsed()
    );
    assert_eq!(fixture.call("3", json!({"op":"inbox"}))["pending"], 128);
    assert_eq!(
        fixture.call(
            "1",
            json!({"op":"send","to":"*","request_id":"full","payload":null})
        )["error"],
        "inbox_full:3"
    );
    assert_eq!(fixture.call("2", json!({"op":"inbox"}))["pending"], 1);
    assert_eq!(fixture.call("4", json!({"op":"inbox"}))["pending"], 1);

    fixture.crash();
    fixture.start();
    assert_eq!(fixture.call("1", send), sent);
    assert_eq!(
        fixture.call(
            "1",
            json!({"op":"send","to":"2","request_id":"task","payload":"changed"})
        )["error"],
        "request_id_conflict"
    );
    assert_eq!(
        fixture.call("1", json!({"op":"receive"}))["messages"][0]["payload"],
        "ok"
    );
    assert_eq!(fixture.call("3", json!({"op":"inbox"}))["pending"], 128);
}

#[test]
fn meeting_ready_barrier_and_summary_recovery() {
    let mut fixture = Fixture::new();
    let create = json!({"op":"meeting_create","meeting_id":"m"});
    assert_eq!(fixture.call("1", create)["phase"], "preparing");
    let status = fixture.call("4", json!({"op":"meeting_status","meeting_id":"m"}));
    assert_eq!(status["participants"].as_array().unwrap().len(), 4);
    let ready = json!({"op":"meeting_ready","meeting_id":"m"});
    assert_eq!(fixture.call("1", ready.clone())["phase"], "preparing");
    assert_eq!(fixture.call("2", ready.clone())["phase"], "preparing");
    assert_eq!(fixture.call("3", ready.clone())["phase"], "preparing");
    let summary = json!({"op":"meeting_summary","meeting_id":"m","payload":null});
    assert_eq!(
        fixture.call("1", summary.clone())["error"],
        "meeting_not_ready"
    );
    fixture.crash();
    fixture.start();

    let exchange = waiting(
        &fixture,
        "2",
        json!({"op":"meeting_status","meeting_id":"m","until":"exchange","wait_ms":2000}),
    );
    assert!(exchange.recv_timeout(Duration::from_millis(30)).is_err());
    assert_eq!(fixture.call("4", ready)["phase"], "exchange");
    assert_eq!(
        exchange.recv_timeout(Duration::from_secs(1)).unwrap()["phase"],
        "exchange"
    );
    let complete = waiting(
        &fixture,
        "3",
        json!({"op":"meeting_status","meeting_id":"m","until":"complete","wait_ms":2000}),
    );
    for id in ["1", "2", "3"] {
        assert_eq!(fixture.call(id, summary.clone())["phase"], "exchange");
    }
    assert!(complete.recv_timeout(Duration::from_millis(30)).is_err());
    assert_eq!(fixture.call("4", summary.clone())["phase"], "complete");
    assert_eq!(
        complete.recv_timeout(Duration::from_secs(1)).unwrap()["phase"],
        "complete"
    );

    fixture.crash();
    fixture.start();
    assert_eq!(fixture.call("1", summary)["phase"], "complete");
    assert_eq!(
        fixture.call(
            "1",
            json!({"op":"meeting_summary","meeting_id":"m","payload":"changed"})
        )["error"],
        "summary_conflict"
    );
    let page = fixture.call(
        "2",
        json!({"op":"meeting_summaries","meeting_id":"m","limit":2}),
    );
    assert_eq!(page["summaries"].as_array().unwrap().len(), 2);
    let final_page = fixture.call("3", json!({"op":"meeting_summaries","meeting_id":"m","after_agent_id":page["next_after_agent_id"]}));
    assert_eq!(final_page["summaries"][0]["agent_id"], "3");
    assert!(final_page["next_after_agent_id"].is_null());

    let restricted = json!({"op":"meeting_create","meeting_id":"small","participants":["1","2"]});
    assert_eq!(fixture.call("1", restricted)["ok"], true);
    assert_eq!(
        fixture.call("4", json!({"op":"meeting_summaries","meeting_id":"small"}))["error"],
        "unknown_meeting"
    );
}

struct Mcp {
    child: Child,
    input: std::process::ChildStdin,
    output: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl Mcp {
    fn new(fixture: &Fixture, agent: &str) -> Self {
        let path = fixture.root.join(format!("agent-{agent}.json"));
        use std::os::unix::fs::OpenOptionsExt;
        let mut credentials = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        write!(
            credentials,
            "{}",
            json!({"agent_id":agent,"token":token(agent)})
        )
        .unwrap();
        let mut child = Command::new(BIN)
            .arg("mcp")
            .env_remove("AGENT_CHANNEL_ID")
            .env_remove("AGENT_CHANNEL_TOKEN")
            .env("AGENT_CHANNEL_STATE_DIR", fixture.root.join("s"))
            .env("AGENT_CHANNEL_CREDENTIALS_FILE", path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut mcp = Self {
            child,
            input,
            output,
            id: 0,
        };
        let initialized = mcp.request("initialize", json!({
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}
        }));
        assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
        writeln!(
            mcp.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        mcp
    }

    fn begin(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )
        .unwrap();
        self.id
    }

    fn read(&mut self, id: u64) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["id"], id);
        value
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.begin(method, params);
        self.read(id)
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name":name,"arguments":arguments}))["result"].clone()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_exposes_channel_and_runs_concurrent_calls() {
    let fixture = Fixture::new();
    let mut first = Mcp::new(&fixture, "1");
    let mut second = Mcp::new(&fixture, "2");
    let listed = first.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 47);
    let tool_names: BTreeSet<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in [
        "direct",
        "contacts",
        "project_info",
        "project_peers",
        "ask_human",
        "question_status",
        "mpa_git_status",
        "mpa_git_sync",
        "mpa_git_request_merge",
        "subagent_spawn",
        "subagent_status",
        "subagent_output",
        "subagent_cancel",
        "repo_git_status",
        "repo_git_log",
        "repo_tree",
    ] {
        assert!(
            tool_names.contains(expected),
            "missing extended Captain MCP tool: {expected}"
        );
    }
    for forbidden in ["bash_start", "bash_status", "bash_output", "bash_kill"] {
        assert!(
            !tool_names.contains(forbidden),
            "Captain MCP must never expose {forbidden}"
        );
    }
    assert_eq!(
        first.call("whoami", json!({}))["structuredContent"]["agent_id"],
        "1"
    );
    assert_eq!(
        second.call("whoami", json!({}))["structuredContent"]["agent_id"],
        "2"
    );
    assert_eq!(
        first.request(
            "tools/call",
            json!({"name":"whoami","arguments":{"agent_id":"2"}})
        )["error"]["code"],
        -32602
    );
    let receive = second.begin(
        "tools/call",
        json!({"name":"receive","arguments":{"wait_ms":4000}}),
    );
    assert_eq!(
        second.call("inbox", json!({}))["structuredContent"]["pending"],
        0
    );
    assert_eq!(
        first.call(
            "send",
            json!({"to":"2","request_id":"plugin-delivery","payload":{"task":"work"}})
        )["isError"],
        false
    );
    let received = second.read(receive);
    let message = &received["result"]["structuredContent"]["messages"][0];
    assert_eq!(message["sender"], "1");
    assert_eq!(message["payload"]["task"], "work");
    assert_eq!(
        second.call("ack", json!({"ids":[message["id"]]}))["isError"],
        false
    );
    assert_eq!(
        first.call(
            "meeting_create",
            json!({"meeting_id":"plugins","participants":["1","2"]})
        )["structuredContent"]["phase"],
        "preparing"
    );
    assert_eq!(
        first.call(
            "meeting_summary",
            json!({"meeting_id":"plugins","payload":"early"})
        )["isError"],
        true
    );
    first.call("meeting_ready", json!({"meeting_id":"plugins"}));
    assert_eq!(
        second.call("meeting_ready", json!({"meeting_id":"plugins"}))["structuredContent"]["phase"],
        "exchange"
    );
    first.call(
        "meeting_summary",
        json!({"meeting_id":"plugins","payload":"from 1"}),
    );
    assert_eq!(
        second.call(
            "meeting_summary",
            json!({"meeting_id":"plugins","payload":"from 2"})
        )["structuredContent"]["phase"],
        "complete"
    );
    assert_eq!(
        first.call("meeting_summaries", json!({"meeting_id":"plugins"}))["structuredContent"]
            ["summaries"][1]["payload"],
        "from 2"
    );
}

#[test]
fn mcp_handles_empty_env_fallback_null_arguments_and_version_negotiation() {
    let fixture = Fixture::new();
    let path = fixture.root.join("agent-3.json");
    use std::os::unix::fs::OpenOptionsExt;
    let mut credentials = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    write!(
        credentials,
        "{}",
        json!({"agent_id":"3","token":token("3")})
    )
    .unwrap();
    let mut child = Command::new(BIN)
        .arg("mcp")
        .env("AGENT_CHANNEL_ID", "")
        .env("AGENT_CHANNEL_TOKEN", "")
        .env("AGENT_CHANNEL_STATE_DIR", fixture.root.join("s"))
        .env("AGENT_CHANNEL_CREDENTIALS_FILE", &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.take().unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    let mut mcp = Mcp {
        child,
        input,
        output,
        id: 0,
    };
    let initialized = mcp.request(
        "initialize",
        json!({
            "protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"pi","version":"1.7.0"}
        }),
    );
    assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
    writeln!(
        mcp.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    let omitted_args = mcp.request("tools/call", json!({"name":"whoami"}));
    assert_eq!(omitted_args["result"]["structuredContent"]["agent_id"], "3");
    let null_args = mcp.request("tools/call", json!({"name":"inbox","arguments":null}));
    assert_eq!(null_args["result"]["isError"], false);
    assert_eq!(null_args["result"]["structuredContent"]["pending"], 0);
}

#[test]
fn pi_plugin_manifests_and_extension_bridge() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pi_dir = manifest_dir.join("plugins/pi");

    let pkg: Value =
        serde_json::from_slice(&fs::read(pi_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(pkg["version"], env!("CARGO_PKG_VERSION"));
    let extensions = pkg["pi"]["extensions"].as_array().unwrap();
    assert!(!extensions.is_empty());
    let entry = pi_dir.join(extensions[0].as_str().unwrap());
    assert!(
        entry.is_file(),
        "missing Pi extension entry: {}",
        entry.display()
    );

    let mcp_cfg: Value =
        serde_json::from_slice(&fs::read(pi_dir.join("mcp.json")).unwrap()).unwrap();
    let server = &mcp_cfg["mcpServers"]["agent_channel"];
    assert_eq!(server["command"], "agent-channel");
    assert_eq!(server["args"], json!(["mcp"]));
    assert!(
        server["timeout"].as_u64().unwrap_or(0) >= 75,
        "Pi MCP timeout must exceed 70s server wait"
    );

    let Ok(node_check) = Command::new("node").arg("--version").output() else {
        return;
    };
    if !node_check.status.success() {
        return;
    }

    let fixture = Fixture::new();
    use std::os::unix::fs::OpenOptionsExt;
    let write_cred = |agent: &str| {
        let path = fixture.root.join(format!("pi-agent-{agent}.json"));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        write!(file, "{}", json!({"agent_id":agent,"token":token(agent)})).unwrap();
        path
    };
    let cred1 = write_cred("1");
    let cred2 = write_cred("2");

    let status = Command::new("node")
        .arg(manifest_dir.join("tests/pi_extension.mjs"))
        .arg(&entry)
        .arg(BIN)
        .arg(fixture.root.join("s"))
        .arg(&cred1)
        .arg(&cred2)
        .status()
        .unwrap();
    assert!(status.success(), "Pi extension integration test failed");
}

#[test]
fn roster_only_contacts_survive_restart_and_do_not_follow_reassigned_numbers() {
    let mut f = Fixture::new();
    let contacts = |r: Value| json!({"op":"contacts","request":r});
    let view = f.call("1", contacts(json!({"role":"human"})));
    assert_eq!(view["ok"], true, "{view}");
    assert_eq!(view["contacts"][0]["address"]["id"], "0");
    let member = f.call("1", contacts(json!({"id":"2"})))["contacts"][0].clone();
    assert_eq!(member["address"]["role"], "person");
    assert!(!member.to_string().contains(&token("2")));
    assert!(!member
        .to_string()
        .contains(&agent_channel::store::sha256_hex(&token("2"))));
    f.crash();
    f.start();
    assert_eq!(f.call("2", contacts(json!({})))["me"], member);
    f.crash();
    fs::write(
        f.root.join("roster"),
        json!({"1":token("1"),"2":token("9")}).to_string(),
    )
    .unwrap();
    f.start();
    let old = f.call("1", contacts(json!({"address":member["address"]})));
    assert_eq!(old["error"], "contact_changed");
    let new = f.call("1", contacts(json!({"id":"2"})));
    assert_ne!(
        new["contacts"][0]["address"]["identity"],
        member["address"]["identity"]
    );
    assert_eq!(
        f.call("1", contacts(json!({"id":"3"})))["error"],
        "contact_not_found"
    );
}

#[test]
fn private_wait_wakes_only_on_delivery_and_replays_unacknowledged_after_restart() {
    let mut f = Fixture::new();
    let target = f.call("1", json!({"op":"contacts","request":{"id":"2"}}))["contacts"][0]
        ["address"]
        .clone();
    let list = json!({"op":"direct","request":{"action":"list","unread":true}});
    let mut wait = list.clone();
    wait["wait_ms"] = json!(2500);
    let rx = waiting(&f, "2", wait);
    std::thread::sleep(Duration::from_millis(30));
    let send = json!({"op":"direct","request":{"action":"send","to":[target],"request_id":"first","text":"mine"}});
    let receipt = f.call("1", send.clone());
    assert_eq!(receipt["status"], "delivered", "{receipt}");
    let messages = rx.recv_timeout(Duration::from_secs(2)).unwrap()["items"].clone();
    assert_eq!(messages[0]["text"], "mine");
    assert_eq!(f.call("2", json!({"op":"inbox"}))["pending"], 0);
    f.crash();
    f.start();
    assert_eq!(f.call("1", send), receipt);
    assert_eq!(f.call("2", list.clone())["items"], messages);
    let ack = json!({"op":"direct","request":{"action":"ack","request_id":"ack","message_id":receipt["message_id"]}});
    assert_eq!(
        f.call("3", ack.clone())["error"],
        "direct_message_not_found"
    );
    assert_eq!(f.call("2", ack)["status"], "read");
    assert_eq!(f.call("2", list)["items"], json!([]));
}
