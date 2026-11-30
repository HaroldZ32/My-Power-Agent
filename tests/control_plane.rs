use agent_channel::admin_client::AdminClient;
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, HireAgentRequest, Roster, WorkerJob, WorkerOp,
    WorkerReply,
};
use agent_channel::memory::config::{
    validate_agent_id_segment, ConfigUpdateRequest, LlmConfigUpdate,
};
use agent_channel::memory::service::{ConversationMessage, MemoryService};
use agent_channel::memory::store::{
    AgentMemoryStore, MemoryStorageManager, MemoryTier, AGENT_DB_FILE,
};
use agent_channel::orchestrator::{
    HarnessKind, HireLaunchContext, HookFuture, ManagedPaths, OrchestratorHooks, OrchestratorState,
    SkeletonOrchestratorHooks,
};
use agent_channel::store::{sha256_hex, ControlCommand, Store, Wake};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Notify};

const BIN: &str = env!("CARGO_BIN_EXE_agent-channel");
static FIXTURE_SEQ: AtomicU32 = AtomicU32::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "mpa-cp-{label}-{}-{nanos:x}-{seq:x}",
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

struct DaemonProcess {
    child: Option<Child>,
}

impl DaemonProcess {
    fn spawn_without_roster(state_dir: &Path, memory_dir: &Path) -> Self {
        let mut child = Command::new(BIN)
            .arg("--state-dir")
            .arg(state_dir)
            .arg("serve")
            .arg("--memory-dir")
            .arg(memory_dir)
            .env_remove("AGENT_MEMORY_DIR")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.starts_with("Listening"), "unexpected stderr: {line}");
        Self { child: Some(child) }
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

impl Drop for DaemonProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn channel_call(sock: &Path, agent_id: &str, token: &str, mut req: Value) -> Value {
    let mut stream = UnixStream::connect(sock).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    req["agent_id"] = agent_id.into();
    req["token"] = token.into();
    writeln!(stream, "{req}").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

struct InProcessHarness {
    _ws: TempWorkspace,
    cp: ControlPlaneHandle,
    jobs: mpsc::Sender<WorkerJob>,
    events: Events,
    worker_thread: Option<std::thread::JoinHandle<()>>,
}

impl InProcessHarness {
    fn new(label: &str, capacity: i64) -> Self {
        Self::new_with_hooks(label, capacity, Arc::new(SkeletonOrchestratorHooks::new()))
    }

    fn new_with_hooks(label: &str, capacity: i64, hooks: Arc<dyn OrchestratorHooks>) -> Self {
        let ws = TempWorkspace::new(label);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(ws.state_dir())
            .unwrap();
        let store = Store::open(
            &ws.state_dir().join("mailbox.sqlite3"),
            capacity,
            BTreeSet::new(),
        )
        .unwrap();
        let memory =
            MemoryService::open(&ws.state_dir(), Some(ws.memory_dir()), BTreeSet::new()).unwrap();
        let roster: Roster = Arc::new(StdRwLock::new(BTreeMap::new()));
        let events: Events = Arc::new(StdRwLock::new(BTreeMap::new()));
        let event_bus = EventBus::new(256);
        let orchestrator = Arc::new(OrchestratorState::with_hooks(
            ManagedPaths::resolve(&ws.state_dir(), Some(&ws.data_dir())),
            hooks,
        ));
        let (jobs, mut rx) = mpsc::channel::<WorkerJob>(256);
        let cp = ControlPlaneHandle::new(
            ws.state_dir(),
            jobs.clone(),
            roster,
            events.clone(),
            event_bus.clone(),
            memory,
            orchestrator,
        );
        let worker_events = events.clone();
        let worker_eb = event_bus;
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
                            Err(e) => WorkerReply::Channel(json!({"ok": false, "error": e.code()})),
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
                        Err(e) => WorkerReply::Control(Err(e)),
                    },
                };
                let _ = job.response.send(reply);
            }
        });
        Self {
            _ws: ws,
            cp,
            jobs,
            events,
            worker_thread: Some(worker_thread),
        }
    }

    async fn channel_op(&self, agent_id: &str, req: Value) -> Value {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.jobs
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
            _ => panic!("unexpected control reply"),
        }
    }
}

impl Drop for InProcessHarness {
    fn drop(&mut self) {
        let (dummy_tx, _) = mpsc::channel(1);
        let _ = std::mem::replace(&mut self.jobs, dummy_tx);
        // Replace jobs inside cp? Not directly accessible, so just rely on test scope ending after drop
        let _ = self.worker_thread.take();
    }
}

#[tokio::test]
async fn managed_serve_without_roster_and_restart_persistence() {
    let ws = TempWorkspace::new("managed-serve");
    {
        let mut daemon = DaemonProcess::spawn_without_roster(&ws.state_dir(), &ws.memory_dir());
        assert!(ws.state_dir().join("channel.sock").exists());
        assert!(ws.state_dir().join("admin.sock").exists());

        let client = AdminClient::connect_auto(&ws.state_dir(), Some(ws.memory_dir()))
            .await
            .unwrap();
        let health = client.health().await.unwrap();
        assert!(health.ok);
        assert_eq!(health.mode, "live-unix");
        let stats = client.stats().await.unwrap();
        assert!(stats.agents.is_empty());
        daemon.stop();
    }

    // Persist an agent in mailbox.sqlite3 as spawn_agent would, then restart without --roster.
    let tok = "a".repeat(64);
    {
        let mut store =
            Store::open(&ws.state_dir().join("mailbox.sqlite3"), 64, BTreeSet::new()).unwrap();
        store
            .execute_control(ControlCommand::SpawnAgent {
                id: "1".into(),
                name: "PersistedOne".into(),
                token_hash: sha256_hex(&tok),
                credentials_path: ws
                    .state_dir()
                    .join("credentials/agent-1.json")
                    .display()
                    .to_string(),
            })
            .unwrap();
    }

    let mut daemon = DaemonProcess::spawn_without_roster(&ws.state_dir(), &ws.memory_dir());
    let sock = ws.state_dir().join("channel.sock");
    let who = channel_call(&sock, "1", &tok, json!({"op": "whoami"}));
    assert_eq!(who["ok"], true, "{who}");
    assert_eq!(who["agent_id"], "1");

    let mem_add = channel_call(
        &sock,
        "1",
        &tok,
        json!({"op": "memory_add", "tier": "l1", "title": "boot", "content": "reloaded"}),
    );
    assert_eq!(mem_add["ok"], true, "{mem_add}");

    let client = AdminClient::connect_auto(&ws.state_dir(), Some(ws.memory_dir()))
        .await
        .unwrap();
    let stats = client.stats().await.unwrap();
    assert_eq!(stats.agents.len(), 1);
    assert_eq!(stats.agents[0].agent_id, "1");
    assert!(stats.agents[0].in_roster);
    daemon.stop();
}

#[tokio::test]
async fn dynamic_spawn_hire_fire_kill_and_project_constraints() {
    let h = InProcessHarness::new("lifecycle", 64);

    for bad in ["0", "00", "01", "abc", "", "1234567890123456789"] {
        assert!(
            h.cp.spawn_agent(bad, "Bad").await.is_err(),
            "accepted {bad}"
        );
    }

    let s1 = h.cp.spawn_agent("1", "Alpha").await.unwrap();
    let s2 = h.cp.spawn_agent("2", "Beta").await.unwrap();
    let _s3 = h.cp.spawn_agent("3", "Gamma").await.unwrap();

    let meta = fs::metadata(&s1.credentials_path).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    let cred_json: Value =
        serde_json::from_slice(&fs::read(&s1.credentials_path).unwrap()).unwrap();
    assert_eq!(cred_json["agent_id"], "1");
    assert!(cred_json["token"].as_str().unwrap().len() == 64);

    // Immediately usable in MemOS
    let added =
        h.cp.memory()
            .execute_agent_op(
                "1",
                &json!({"op": "memory_add", "content": "initial spawn memory"}),
            )
            .await
            .unwrap();
    assert_eq!(added["dedup_action"], "created");

    let repo_a = h._ws.repo_dir("proj-a");
    let repo_b = h._ws.repo_dir("proj-b");
    h.cp.create_project("proj-a", &repo_a, false).await.unwrap();
    h.cp.create_project("proj-b", &repo_b, false).await.unwrap();

    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-a".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "lead".into(),
        model: Some("gpt-5".into()),
        sub_model: Some("gpt-5-mini".into()),
    })
    .await
    .unwrap();

    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-a".into(),
        harness: HarnessKind::Pi,
        is_leader: false,
        role: "dev".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // 1-project-per-agent constraint
    let err_multi_proj =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "2".into(),
            project_name: "proj-b".into(),
            harness: HarnessKind::Dsh,
            is_leader: false,
            role: "dev".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap_err();
    assert!(err_multi_proj.to_string().contains("agent_already_hired"));

    // 1-leader-per-project constraint
    let err_multi_leader =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "3".into(),
            project_name: "proj-a".into(),
            harness: HarnessKind::Agy,
            is_leader: true,
            role: "lead2".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err_multi_leader.code(), "project_already_has_leader");

    // set_leader transfers leader cleanly
    let proj_after = h.cp.set_leader("proj-a", "2").await.unwrap();
    assert_eq!(proj_after.leader_id.as_deref(), Some("2"));
    h.cp.set_leader("proj-a", "1").await.unwrap();

    // kill while hired must block
    let kill_hired = h.cp.kill_agent("2", "2").await.unwrap_err();
    assert!(kill_hired.to_string().contains("agent_still_hired"));

    // fire "2", then wrong confirm_id rejected, then re-hire into proj-b, fire, kill
    h.cp.fire_agent("2", false).await.unwrap();
    assert!(h.cp.kill_agent("2", "999").await.is_err());

    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-b".into(),
        harness: HarnessKind::Dsh,
        is_leader: true,
        role: "lead-b".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();
    h.cp.fire_agent("2", false).await.unwrap();
    let killed = h.cp.kill_agent("2", "2").await.unwrap();
    assert_eq!(killed["killed"], true);
    assert!(!s2.credentials_path.exists());
}

#[tokio::test]
async fn reserved_human_id_zero_routing_and_memos_invariants() {
    let h = InProcessHarness::new("id-zero", 2);

    // Every MemOS and ControlPlane entrypoint must forbid "0"
    assert!(h.cp.spawn_agent("0", "Human").await.is_err());
    assert!(h.cp.memory().register_agent("0").is_err());
    assert!(h.cp.memory().unregister_agent("0").is_err());
    assert!(h.cp.memory().purge_agent_memory("0").await.is_err());
    assert!(h.cp.memory().on_agent_hire("0").await.is_err());
    assert!(h.cp.memory().on_agent_fire("0").await.is_err());
    assert!(h
        .cp
        .memory()
        .execute_agent_op("0", &json!({"op": "memory_list"}))
        .await
        .is_err());
    let mut mgr = MemoryStorageManager::open(h._ws.memory_dir()).unwrap();
    assert!(mgr.agent_mut("0").is_err());
    assert!(AgentMemoryStore::open("0".into(), h._ws.memory_dir().join("agents/0")).is_err());
    assert!(!h._ws.memory_dir().join("agents/0").exists());

    for bad_zero_prefixed in ["01", "007"] {
        assert!(validate_agent_id_segment(bad_zero_prefixed).is_err());
        assert!(mgr.agent_mut(bad_zero_prefixed).is_err());
        assert!(AgentMemoryStore::open(
            bad_zero_prefixed.into(),
            h._ws.memory_dir().join("agents").join(bad_zero_prefixed)
        )
        .is_err());
        assert!(h
            .cp
            .memory()
            .execute_agent_op(bad_zero_prefixed, &json!({"op": "memory_list"}))
            .await
            .is_err());
    }

    h.cp.spawn_agent("1", "LeaderA").await.unwrap();
    h.cp.spawn_agent("2", "PeerA").await.unwrap();
    h.cp.spawn_agent("3", "OtherB").await.unwrap();

    let repo_a = h._ws.repo_dir("proj-a");
    let repo_b = h._ws.repo_dir("proj-b");
    h.cp.create_project("proj-a", &repo_a, false).await.unwrap();
    h.cp.create_project("proj-b", &repo_b, false).await.unwrap();

    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-a".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "lead".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-a".into(),
        harness: HarnessKind::Codex,
        is_leader: false,
        role: "peer".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "3".into(),
        project_name: "proj-b".into(),
        harness: HarnessKind::Agy,
        is_leader: true,
        role: "lead".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Broadcast "*" targets only active AI members in same project (excluding "0" and "3")
    let bcast = h
        .channel_op(
            "1",
            json!({"op": "send", "to": "*", "request_id": "r1", "payload": {"msg": "hi peers"}}),
        )
        .await;
    assert_eq!(bcast["ok"], true, "{bcast}");
    let msgs = bcast["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["recipient"], "2");

    // Default meeting_create includes only {"1", "2"}
    let mtg = h
        .channel_op("1", json!({"op": "meeting_create", "meeting_id": "m-a"}))
        .await;
    assert_eq!(mtg["ok"], true, "{mtg}");
    let status = h
        .channel_op("1", json!({"op": "meeting_status", "meeting_id": "m-a"}))
        .await;
    let part_ids: Vec<&str> = status["participants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["agent_id"].as_str().unwrap())
        .collect();
    assert_eq!(part_ids, vec!["1", "2"]);

    // Explicit meeting_create cannot include "0" or cross-project "3"
    let bad_zero = h
        .channel_op(
            "1",
            json!({"op": "meeting_create", "meeting_id": "m-bad-0", "participants": ["1", "0"]}),
        )
        .await;
    assert_eq!(bad_zero["ok"], false);
    let bad_cross = h
        .channel_op(
            "1",
            json!({"op": "meeting_create", "meeting_id": "m-bad-3", "participants": ["1", "3"]}),
        )
        .await;
    assert_eq!(bad_cross["ok"], false);

    // Non-Leader direct send to "0" and ask_human are mechanically rejected
    let non_leader_send = h
        .channel_op(
            "2",
            json!({"op": "send", "to": "0", "request_id": "r-nl", "payload": {"msg": "bypass"}}),
        )
        .await;
    assert_eq!(non_leader_send["error"], "only_leader_can_message_human");

    let non_leader_ask = h
        .channel_op("2", json!({"op": "ask_human", "prompt": "Should we do X?"}))
        .await;
    assert_eq!(non_leader_ask["error"], "only_leader_can_ask_human");

    // Leader can send to "0" even past capacity (capacity = 2)
    for i in 0..4 {
        let ok = h
            .channel_op(
                "1",
                json!({"op": "send", "to": "0", "request_id": format!("h-{i}"), "payload": {"n": i}}),
            )
            .await;
        assert_eq!(ok["ok"], true, "failed at {i}: {ok}");
    }

    // Leader ask_human + human answer wakes Leader "1" with sender="0"
    let mut rx_bus = h.cp.subscribe_events();
    let mut leader_watch =
        h.events.read().unwrap().get("1").unwrap()[Wake::Mail as usize].subscribe();
    leader_watch.borrow_and_update();

    let ask = h
        .channel_op(
            "1",
            json!({"op": "ask_human", "prompt": "Approve merge?", "kind": "git_merge"}),
        )
        .await;
    assert_eq!(ask["ok"], true, "{ask}");
    let qid = ask["question_id"].as_str().unwrap().to_owned();

    let ans =
        h.cp.answer_question(
            "proj-a",
            &qid,
            "Yes, merge once",
            Some(("merge_to_origin".into(), Some("mpa/agent-1".into()))),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ans["delivered_to"], "1");

    // Watch channel for Leader "1" must be woken
    tokio::time::timeout(Duration::from_secs(1), leader_watch.changed())
        .await
        .unwrap()
        .unwrap();

    // Leader receives sender="0" message
    let inbox = h
        .channel_op("1", json!({"op": "receive", "limit": 10}))
        .await;
    let delivered = inbox["messages"].as_array().unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["sender"], "0");
    assert_eq!(delivered[0]["payload"]["question_id"], qid);

    // send_human_message also delivers with sender="0"
    h.cp.send_human_message("proj-a", "req-h-msg", json!({"task": "build feature"}))
        .await
        .unwrap();
    let inbox2 = h
        .channel_op("1", json!({"op": "receive", "limit": 10}))
        .await;
    let delivered2 = inbox2["messages"].as_array().unwrap();
    assert_eq!(delivered2.len(), 2);
    assert_eq!(delivered2[1]["sender"], "0");
    assert_eq!(delivered2[1]["payload"]["task"], "build feature");

    // EventBus received human_question_created, question_answered, human_message
    let mut seen_kinds = Vec::new();
    while let Ok(ev) = rx_bus.try_recv() {
        seen_kinds.push(ev.kind);
    }
    assert!(seen_kinds.contains(&"human_question_created".to_owned()));
    assert!(seen_kinds.contains(&"question_answered".to_owned()));
    assert!(seen_kinds.contains(&"human_message".to_owned()));
}

#[tokio::test]
async fn session_nonces_mint_verify_and_revoke() {
    let h = InProcessHarness::new("nonces", 16);
    h.cp.spawn_agent("1", "NonceAgent").await.unwrap();
    let repo = h._ws.repo_dir("proj-n");
    h.cp.create_project("proj-n", &repo, false).await.unwrap();

    let minted =
        h.cp.mint_session_nonce("1", "proj-n", "captain", HarnessKind::Codex, 60_000)
            .await
            .unwrap();
    let nonce = minted["nonce"].as_str().unwrap().to_owned();

    // Mismatched agent or project fails without consuming
    assert!(h
        .cp
        .verify_and_consume_nonce(&nonce, "2", Some("proj-n"), Some("captain"))
        .await
        .is_err());
    assert!(h
        .cp
        .verify_and_consume_nonce(&nonce, "1", Some("other"), Some("captain"))
        .await
        .is_err());
    assert!(h
        .cp
        .verify_and_consume_nonce("deadbeef", "1", Some("proj-n"), Some("captain"))
        .await
        .is_err());

    // Valid tuple succeeds once, replay fails
    let ok =
        h.cp.verify_and_consume_nonce(&nonce, "1", Some("proj-n"), Some("captain"))
            .await
            .unwrap();
    assert_eq!(ok["valid"], true);
    assert!(h
        .cp
        .verify_and_consume_nonce(&nonce, "1", Some("proj-n"), Some("captain"))
        .await
        .is_err());

    // Explicit revoke invalidates unconsumed nonce
    let minted2 =
        h.cp.mint_session_nonce("1", "proj-n", "captain", HarnessKind::Pi, 60_000)
            .await
            .unwrap();
    let nonce2 = minted2["nonce"].as_str().unwrap().to_owned();
    h.cp.revoke_session_nonces("1").await.unwrap();
    assert!(h
        .cp
        .verify_and_consume_nonce(&nonce2, "1", Some("proj-n"), Some("captain"))
        .await
        .is_err());

    // Hire mints a valid nonce and fire revokes it
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-n".into(),
            harness: HarnessKind::Dsh,
            is_leader: true,
            role: "lead".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    h.cp.fire_agent("1", false).await.unwrap();
    assert!(h
        .cp
        .verify_and_consume_nonce(&hired.session_nonce, "1", Some("proj-n"), Some("captain"))
        .await
        .is_err());
}

#[tokio::test]
async fn fire_busy_subagent_exec_job_and_git_dirty_guards() {
    let h = InProcessHarness::new("fire-guards", 16);
    h.cp.spawn_agent("1", "WorkerOne").await.unwrap();
    let repo = h._ws.repo_dir("proj-fg");
    h.cp.create_project("proj-fg", &repo, false).await.unwrap();

    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-fg".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "lead".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();

    // 1. Running status blocks even with force=true
    h.cp.update_agent_runtime("1", Some("running"), None, None, None)
        .await
        .unwrap();
    let busy_err = h.cp.fire_agent("1", true).await.unwrap_err();
    assert!(busy_err.to_string().contains("agent_lifecycle_running"));
    h.cp.update_agent_runtime("1", Some("idle"), None, None, None)
        .await
        .unwrap();

    // 2. Active subagent blocks even with force=true
    h.cp.upsert_subagent(
        "sub-1",
        "1",
        "proj-fg",
        "reader",
        None,
        "inspect files",
        "running",
        None,
    )
    .await
    .unwrap();
    let sub_err = h.cp.fire_agent("1", true).await.unwrap_err();
    assert!(sub_err.to_string().contains("active_subagents:1"));
    h.cp.update_subagent_status("sub-1", "completed", None, Some("done"), None)
        .await
        .unwrap();

    // 3. Active exec_job blocks even with force=true
    h.cp.upsert_exec_job(
        "job-1",
        "1",
        None,
        Some("proj-fg"),
        Some(1234),
        Some(1234),
        "cargo test",
        &hired.workspace_path.display().to_string(),
        60,
        None,
    )
    .await
    .unwrap();
    let exec_err = h.cp.fire_agent("1", true).await.unwrap_err();
    assert!(exec_err.to_string().contains("active_exec_jobs:1"));
    h.cp.update_exec_job("job-1", "completed", Some(0), None)
        .await
        .unwrap();

    // 4. Dirty git workspace blocks fire(false) but allows fire(true)
    fs::write(hired.workspace_path.join("uncommitted.txt"), "dirty\n").unwrap();
    let dirty_err = h.cp.fire_agent("1", false).await.unwrap_err();
    assert!(dirty_err.to_string().contains("git_workspace_not_clean"));

    let forced = h.cp.fire_agent("1", true).await.unwrap();
    assert!(forced.fired);
}

#[tokio::test]
async fn purge_agent_memory_evicts_sqlite_wal_and_resists_scheduler_race() {
    let h = InProcessHarness::new("purge-race", 16);
    h.cp.spawn_agent("4", "PurgeTarget").await.unwrap();
    let repo = h._ws.repo_dir("proj-pr");
    h.cp.create_project("proj-pr", &repo, false).await.unwrap();

    h.cp.hire_agent(HireAgentRequest {
        agent_id: "4".into(),
        project_name: "proj-pr".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "lead".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Write L1, L2, and crystallize a local skill (creates .sqlite3, -wal, -shm, skills/*.md)
    h.cp.memory()
        .execute_agent_op(
            "4",
            &json!({"op": "memory_add", "tier": "l1", "title": "trace1", "content": "debugged issue"}),
        )
        .await
        .unwrap();
    h.cp.memory()
        .execute_agent_op(
            "4",
            &json!({"op": "memory_add", "tier": "l2", "title": "policy1", "content": "always run cargo test"}),
        )
        .await
        .unwrap();
    h.cp.memory()
        .execute_agent_op("4", &json!({"op": "skill_crystallize", "mode": "local"}))
        .await
        .unwrap();

    let agent_mem_dir = h._ws.memory_dir().join("agents/4");
    assert!(agent_mem_dir.join(AGENT_DB_FILE).exists());
    assert!(agent_mem_dir.join("skills").exists());

    // fire preserves MemOS directory
    h.cp.fire_agent("4", false).await.unwrap();
    assert!(agent_mem_dir.join(AGENT_DB_FILE).exists());

    // Add a fresh unconsolidated L1 trace so consolidate() hits the LLM endpoint
    h.cp.memory()
        .execute_agent_op(
            "4",
            &json!({"op": "memory_add", "tier": "l1", "title": "trace2", "content": "fresh trace for race test"}),
        )
        .await
        .unwrap();

    // Mock LLM server that pauses in-flight consolidate() so we can race kill+purge against it
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let entered_srv = entered.clone();
    let release_srv = release.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let entered = entered_srv.clone();
            let release = release_srv.clone();
            async move {
                entered.notify_one();
                release.notified().await;
                Json(json!({
                    "choices": [{
                        "message": {
                            "content": json!({
                                "memories": [{
                                    "title": "distilled",
                                    "content": "should not be written after purge",
                                    "tags": ["race"],
                                    "importance": 0.8,
                                    "source_ids": [1]
                                }]
                            }).to_string()
                        }
                    }]
                }))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    h.cp.memory()
        .update_config(ConfigUpdateRequest {
            llm: Some(LlmConfigUpdate {
                enabled: Some(true),
                provider: Some("custom".into()),
                base_url: Some(format!("http://{addr}/v1")),
                model: Some("mock".into()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();

    let mem_clone = h.cp.memory().clone();
    let race_task = tokio::spawn(async move {
        mem_clone
            .consolidate("4".into(), "l1_to_l2", "llm", None)
            .await
    });

    // Wait until consolidate() is mid-flight inside the mock HTTP LLM call
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("consolidate did not reach mock LLM endpoint in time");

    // Kill and purge "4" while consolidate() is suspended
    let killed = h.cp.kill_agent("4", "4").await.unwrap();
    assert_eq!(killed["killed"], true);
    assert_eq!(killed["memory_purged"], true);
    assert!(!agent_mem_dir.exists(), "agent memory dir must be deleted");

    // Release mock LLM response; consolidate() must fail cleanly and NOT recreate directory
    release.notify_one();
    let race_res = race_task.await.unwrap();
    assert!(
        race_res.is_err(),
        "mid-flight consolidate should fail after purge"
    );
    assert!(
        !agent_mem_dir.exists(),
        "mid-flight consolidate must not recreate purged directory"
    );

    let stats = h.cp.memory().stats().await.unwrap();
    assert!(stats.agents.iter().all(|a| a.agent_id != "4"));
    assert!(h
        .cp
        .memory()
        .execute_agent_op("4", &json!({"op": "memory_list"}))
        .await
        .is_err());

    // Re-spawning "4" works cleanly again
    h.cp.spawn_agent("4", "RebornFour").await.unwrap();
    let stats_reborn = h.cp.memory().stats().await.unwrap();
    assert!(stats_reborn.agents.iter().any(|a| a.agent_id == "4"));

    srv_handle.abort();
}

#[tokio::test]
async fn hire_and_fire_memos_hooks_local_and_llm_modes() {
    let h = InProcessHarness::new("hire-fire-memos", 16);
    h.cp.spawn_agent("6", "HookAgent").await.unwrap();

    // 1. on_agent_hire on brand-new agent succeeds with empty summary & no DB creation
    let empty_hire = h.cp.memory().on_agent_hire("6").await.unwrap();
    assert!(!empty_hire.has_existing_memory);
    assert_eq!(empty_hire.l2_total, 0);
    assert_eq!(empty_hire.l3_total, 0);
    assert_eq!(empty_hire.skills_total, 0);
    assert!(!h
        ._ws
        .memory_dir()
        .join("agents/6")
        .join(AGENT_DB_FILE)
        .exists());

    // 2. Ingest messages (open task) + L2 + L3 + local skill with LLM disabled
    h.cp.memory()
        .add_messages(
            "6".into(),
            "sess-1".into(),
            Some("task-open-1".into()),
            vec![
                ConversationMessage {
                    role: "user".into(),
                    content: "Implement feature X and run tests".into(),
                },
                ConversationMessage {
                    role: "assistant".into(),
                    content: "Implemented feature X and verified tests pass".into(),
                },
            ],
            vec!["work".into()],
            true,
        )
        .await
        .unwrap();
    h.cp.memory()
        .add_memory(
            "6".into(),
            MemoryTier::L2,
            "Testing rule".into(),
            "Always run cargo test --locked".into(),
            vec!["testing".into()],
            json!({}),
            None,
            None,
            None,
            0.85,
            vec![],
            Some(false),
        )
        .await
        .unwrap();
    h.cp.memory()
        .add_memory(
            "6".into(),
            MemoryTier::L3,
            "Architecture".into(),
            "Daemon uses single SQLite writer".into(),
            vec!["arch".into()],
            json!({}),
            None,
            None,
            None,
            0.9,
            vec![],
            Some(false),
        )
        .await
        .unwrap();
    h.cp.memory()
        .crystallize_skills("6".into(), "local", None)
        .await
        .unwrap();

    // Add an empty-trace open task directly to verify on_agent_fire handles it safely
    {
        let mut mgr = MemoryStorageManager::open(h._ws.memory_dir()).unwrap();
        mgr.agent_mut("6")
            .unwrap()
            .resolve_or_create_task("sess-empty", Some("task-empty-open"), 120, true)
            .unwrap();
    }

    // 3. on_agent_fire in local mode summarizes open task, consolidates, and preserves memory
    let fire_local = h.cp.memory().on_agent_fire("6").await.unwrap();
    assert_eq!(fire_local.mode, "local");
    assert_eq!(fire_local.tasks_summarized, 1);
    assert_eq!(fire_local.summarized_task_ids, vec!["task-open-1"]);
    assert!(fire_local.memory_preserved);
    assert!(fire_local.l2_created >= 1);

    // 4. Subsequent on_agent_hire loads L2/L3/Skills and formatted context
    let populated_hire = h.cp.memory().on_agent_hire("6").await.unwrap();
    assert!(populated_hire.has_existing_memory);
    assert!(populated_hire.l2_total >= 1);
    assert!(populated_hire.l3_total >= 1);
    assert!(populated_hire.skills_total >= 1);
    assert!(populated_hire
        .formatted_prompt_context
        .contains("Always run cargo test --locked"));
    assert!(populated_hire
        .formatted_prompt_context
        .contains("Daemon uses single SQLite writer"));

    // 5. Mock LLM on_agent_fire path
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async move {
            Json(json!({
                "choices": [{
                    "message": {
                        "content": json!({
                            "title": "LLM Task Summary",
                            "goal": "Fix Y",
                            "summary": "Fixed Y cleanly",
                            "key_steps": ["edit", "test"],
                            "outcome": "passing",
                            "artifacts": ["src/lib.rs"],
                            "tags": ["llm"],
                            "memories": [{
                                "title": "LLM Policy",
                                "content": "Verified with mock LLM",
                                "tags": ["llm"],
                                "importance": 0.9,
                                "source_ids": [1]
                            }]
                        }).to_string()
                    }
                }]
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    h.cp.memory()
        .update_config(ConfigUpdateRequest {
            llm: Some(LlmConfigUpdate {
                enabled: Some(true),
                provider: Some("custom".into()),
                base_url: Some(format!("http://{addr}/v1")),
                model: Some("mock".into()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();

    h.cp.memory()
        .add_messages(
            "6".into(),
            "sess-2".into(),
            Some("task-open-llm".into()),
            vec![ConversationMessage {
                role: "user".into(),
                content: "Run LLM fire hook".into(),
            }],
            vec![],
            true,
        )
        .await
        .unwrap();

    let fire_llm = h.cp.memory().on_agent_fire("6").await.unwrap();
    assert_eq!(fire_llm.mode, "llm");
    assert_eq!(fire_llm.tasks_summarized, 1);
    assert_eq!(fire_llm.summarized_task_ids, vec!["task-open-llm"]);
    assert!(fire_llm.memory_preserved);

    srv.abort();
}

#[tokio::test]
async fn ask_human_and_git_request_survive_fire_and_kill_agent() {
    let h = InProcessHarness::new("kill-after-ask", 16);
    h.cp.spawn_agent("1", "LeaderOne").await.unwrap();
    let repo = h._ws.repo_dir("proj-ask-kill");
    h.cp.create_project("proj-ask-kill", &repo, false)
        .await
        .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-ask-kill".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "lead".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let q1 = h
        .channel_op(
            "1",
            json!({"op": "ask_human", "prompt": "Need clarification", "request_id": "ask-1"}),
        )
        .await;
    assert_eq!(q1["ok"], true, "{q1}");

    let q2 = h
        .channel_op(
            "1",
            json!({
                "op": "mpa_git_request",
                "operation": "merge_to_origin",
                "branch": "mpa/agent-1",
                "reason": "ready to merge",
                "request_id": "git-req-1"
            }),
        )
        .await;
    assert_eq!(q2["ok"], true, "{q2}");
    let q2_id = q2["question_id"].as_str().unwrap().to_owned();

    h.cp.answer_question(
        "proj-ask-kill",
        &q2_id,
        "Approved once",
        Some(("merge_to_origin".into(), Some("mpa/agent-1".into()))),
        None,
    )
    .await
    .unwrap();

    h.cp.fire_agent("1", false).await.unwrap();
    let killed = h.cp.kill_agent("1", "1").await.unwrap();
    assert_eq!(killed["killed"], true);

    // Question audit history remains intact for the project after agent kill
    let qs = h.cp.list_questions("proj-ask-kill", None).await.unwrap();
    assert_eq!(qs.len(), 2);
}

#[tokio::test]
async fn duplicate_spawn_preserves_existing_agent_credentials() {
    let h = InProcessHarness::new("dup-spawn", 16);
    let s1 = h.cp.spawn_agent("1", "Alpha").await.unwrap();
    let orig_bytes = fs::read(&s1.credentials_path).unwrap();

    let dup_err = h.cp.spawn_agent("1", "Duplicate").await.unwrap_err();
    assert_eq!(dup_err.code(), "agent_id_already_exists");

    assert!(s1.credentials_path.exists());
    let after_bytes = fs::read(&s1.credentials_path).unwrap();
    assert_eq!(after_bytes, orig_bytes);
}

#[tokio::test]
async fn rejects_malicious_git_branch_names_everywhere() {
    let h = InProcessHarness::new("branch-validation", 16);
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    let repo = h._ws.repo_dir("proj-branch");
    h.cp.create_project("proj-branch", &repo, false)
        .await
        .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-branch".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "lead".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let evil = "--upload-pack=/bin/false";
    let apply_err =
        h.cp.apply_project_branch("proj-branch", evil)
            .await
            .unwrap_err();
    assert!(
        apply_err.to_string().contains("invalid git branch name"),
        "{apply_err}"
    );

    let grant_err =
        h.cp.create_git_grant(
            "g-bad",
            "proj-branch",
            "once",
            Some(evil),
            "merge_to_origin",
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(grant_err.code(), "invalid_branch_name");

    assert_eq!(
        h.cp.check_git_grant("proj-branch", "merge_to_origin", Some(evil))
            .await
            .unwrap_err()
            .code(),
        "invalid_branch_name"
    );
    assert_eq!(
        h.cp.consume_git_grant("proj-branch", "merge_to_origin", Some(evil))
            .await
            .unwrap_err()
            .code(),
        "invalid_branch_name"
    );

    for op in ["mpa_git_check", "mpa_git_consume", "mpa_git_request"] {
        let resp = h
            .channel_op(
                "1",
                json!({
                    "op": op,
                    "operation": "merge_to_origin",
                    "branch": evil
                }),
            )
            .await;
        assert_eq!(resp["ok"], false, "{op}: {resp}");
        assert_eq!(resp["error"], "invalid_branch_name", "{op}: {resp}");
    }
}

#[tokio::test]
async fn delete_project_force_cleans_hub_and_workspaces_for_recreate() {
    let h = InProcessHarness::new("delete-recreate", 16);
    h.cp.spawn_agent("1", "Alpha").await.unwrap();

    let repo_a = h._ws.repo_dir("repo-a");
    fs::write(repo_a.join("file_a.txt"), "from a\n").unwrap();
    let repo_b = h._ws.repo_dir("repo-b");
    fs::write(repo_b.join("file_b.txt"), "from b\n").unwrap();

    h.cp.create_project("proj-recreate", &repo_a, true)
        .await
        .unwrap();
    let hired_a =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-recreate".into(),
            harness: HarnessKind::Codex,
            is_leader: true,
            role: "lead".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    assert!(hired_a.workspace_path.join("file_a.txt").exists());

    // Delete without force must fail while members exist
    assert_eq!(
        h.cp.delete_project("proj-recreate", false)
            .await
            .unwrap_err()
            .code(),
        "project_has_active_members"
    );

    // Force delete fires member, revokes nonce, and removes stale hub.git/workspace
    h.cp.delete_project("proj-recreate", true).await.unwrap();
    assert!(h
        .cp
        .verify_and_consume_nonce(
            &hired_a.session_nonce,
            "1",
            Some("proj-recreate"),
            Some("captain")
        )
        .await
        .is_err());
    let ws_root =
        h.cp.orchestrator()
            .paths
            .project_workspace_root("proj-recreate")
            .unwrap();
    assert!(
        !ws_root.exists(),
        "project workspace root should be removed"
    );

    // Recreate with same name pointing at repo_b
    h.cp.create_project("proj-recreate", &repo_b, true)
        .await
        .unwrap();
    let hired_b =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-recreate".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "lead".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    assert!(
        hired_b.workspace_path.join("file_b.txt").exists(),
        "recreated project must contain file_b.txt"
    );
    assert!(
        !hired_b.workspace_path.join("file_a.txt").exists(),
        "recreated project must NOT retain stale file_a.txt"
    );
}

struct FailingHireHooks {
    fail_hire: std::sync::atomic::AtomicBool,
    inner: SkeletonOrchestratorHooks,
}

impl OrchestratorHooks for FailingHireHooks {
    fn on_agent_hired<'a>(&'a self, ctx: HireLaunchContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if self.fail_hire.load(Ordering::SeqCst) {
                return Err("simulated hook launch failure".into());
            }
            self.inner.on_agent_hired(ctx).await
        })
    }

    fn on_agent_switched<'a>(
        &'a self,
        agent_id: &'a str,
        harness: HarnessKind,
        model: Option<&'a str>,
        sub_model: Option<&'a str>,
    ) -> HookFuture<'a, ()> {
        self.inner
            .on_agent_switched(agent_id, harness, model, sub_model)
    }

    fn on_agent_fired<'a>(
        &'a self,
        agent_id: &'a str,
        project_name: &'a str,
    ) -> HookFuture<'a, ()> {
        self.inner.on_agent_fired(agent_id, project_name)
    }

    fn on_agent_restarted<'a>(&'a self, agent_id: &'a str) -> HookFuture<'a, ()> {
        self.inner.on_agent_restarted(agent_id)
    }

    fn on_project_paused(&self, project_name: &str) -> Result<(), String> {
        self.inner.on_project_paused(project_name)
    }

    fn on_project_resumed(&self, project_name: &str) -> Result<(), String> {
        self.inner.on_project_resumed(project_name)
    }

    fn on_project_aborted(&self, project_name: &str) -> Result<(), String> {
        self.inner.on_project_aborted(project_name)
    }

    fn is_host_running(&self, agent_id: &str) -> bool {
        self.inner.is_host_running(agent_id)
    }

    fn read_agent_logs(&self, agent_id: &str, tail_lines: usize) -> Result<Vec<String>, String> {
        self.inner.read_agent_logs(agent_id, tail_lines)
    }
}

#[tokio::test]
async fn hire_agent_rolls_back_on_post_commit_hook_failure() {
    let hooks = Arc::new(FailingHireHooks {
        fail_hire: std::sync::atomic::AtomicBool::new(true),
        inner: SkeletonOrchestratorHooks::new(),
    });
    let h = InProcessHarness::new_with_hooks("hire-rollback", 16, hooks.clone());
    h.cp.spawn_agent("1", "RollbackAgent").await.unwrap();
    let repo = h._ws.repo_dir("proj-rb");
    h.cp.create_project("proj-rb", &repo, false).await.unwrap();

    let err =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-rb".into(),
            harness: HarnessKind::Dsh,
            is_leader: true,
            role: "lead".into(),
            model: Some("m1".into()),
            sub_model: Some("m2".into()),
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("simulated hook launch failure"));

    let agent = h.cp.get_agent("1").await.unwrap();
    assert_eq!(agent.project_name, None);
    assert_eq!(agent.lifecycle_status, "idle");
    assert_eq!(agent.harness, None);
    assert_eq!(agent.model, None);
    assert_eq!(agent.sub_model, None);

    let proj = h.cp.get_project("proj-rb").await.unwrap();
    assert_eq!(proj.leader_id, None);
    assert!(proj.members.is_empty());

    let ws_dir =
        h.cp.orchestrator()
            .paths
            .agent_workspace_dir("proj-rb", "1")
            .unwrap();
    assert!(!ws_dir.exists());

    // fire_agent reports agent_not_hired (not stuck in starting)
    assert_eq!(
        h.cp.fire_agent("1", true).await.unwrap_err().code(),
        "agent_not_hired"
    );

    // Subsequent hire succeeds once hook recovers
    hooks.fail_hire.store(false, Ordering::SeqCst);
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-rb".into(),
        harness: HarnessKind::Dsh,
        is_leader: true,
        role: "lead".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();
    h.cp.fire_agent("1", false).await.unwrap();
    let killed = h.cp.kill_agent("1", "1").await.unwrap();
    assert_eq!(killed["killed"], true);
}

#[tokio::test]
async fn detached_head_commit_blocks_non_forced_fire() {
    let h = InProcessHarness::new("detached-head-fire", 16);
    h.cp.spawn_agent("1", "DetachedWorker").await.unwrap();
    let repo = h._ws.repo_dir("proj-dh");
    h.cp.create_project("proj-dh", &repo, false).await.unwrap();
    let hired =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-dh".into(),
            harness: HarnessKind::Pi,
            is_leader: true,
            role: "lead".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();

    let detach = Command::new("git")
        .arg("-C")
        .arg(&hired.workspace_path)
        .args(["checkout", "--detach", "HEAD"])
        .output()
        .unwrap();
    assert!(detach.status.success());

    let commit = Command::new("git")
        .arg("-C")
        .arg(&hired.workspace_path)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@local",
            "commit",
            "--allow-empty",
            "-m",
            "orphan commit",
        ])
        .output()
        .unwrap();
    assert!(commit.status.success());

    let err = h.cp.fire_agent("1", false).await.unwrap_err();
    assert!(
        err.to_string().contains("git_workspace_not_clean"),
        "expected git_workspace_not_clean, got: {err}"
    );

    let forced = h.cp.fire_agent("1", true).await.unwrap();
    assert!(forced.fired);
}

#[tokio::test]
async fn ask_human_and_send_human_message_are_idempotent() {
    let h = InProcessHarness::new("idempotent-human", 2);
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    let repo = h._ws.repo_dir("proj-idem");
    h.cp.create_project("proj-idem", &repo, false)
        .await
        .unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-idem".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "lead".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // 1. ask_human idempotent retry without explicit question_id
    let ask1 = h
        .channel_op(
            "1",
            json!({"op": "ask_human", "prompt": "Deploy now?", "request_id": "ask-dup"}),
        )
        .await;
    assert_eq!(ask1["ok"], true, "{ask1}");
    let ask2 = h
        .channel_op(
            "1",
            json!({"op": "ask_human", "prompt": "Deploy now?", "request_id": "ask-dup"}),
        )
        .await;
    assert_eq!(ask2["ok"], true, "{ask2}");
    assert_eq!(ask2["question_id"], ask1["question_id"]);
    assert_eq!(ask2["submission_id"], ask1["submission_id"]);
    assert_eq!(
        h.cp.list_questions("proj-idem", None).await.unwrap().len(),
        1
    );

    // Mismatched payload with same request_id returns request_id_conflict (never storage_error)
    let ask_conflict = h
        .channel_op(
            "1",
            json!({"op": "ask_human", "prompt": "Different prompt?", "request_id": "ask-dup"}),
        )
        .await;
    assert_eq!(ask_conflict["ok"], false);
    assert_eq!(ask_conflict["error"], "request_id_conflict");

    // Empty or over-long request_id rejected
    let bad_req = h
        .channel_op(
            "1",
            json!({"op": "ask_human", "prompt": "Q?", "request_id": ""}),
        )
        .await;
    assert_eq!(bad_req["error"], "invalid_request_id");

    // 2. send_human_message idempotent retry (and succeeds even if inbox later reaches capacity)
    let hm1 =
        h.cp.send_human_message("proj-idem", "hm-dup", json!({"task": "step 1"}))
            .await
            .unwrap();
    let hm_fill =
        h.cp.send_human_message("proj-idem", "hm-fill", json!({"task": "step 2"}))
            .await
            .unwrap();
    assert_ne!(hm1["message_id"], hm_fill["message_id"]);

    // Replay of hm-dup succeeds idempotently even though leader inbox is at capacity=2
    let hm1_retry =
        h.cp.send_human_message("proj-idem", "hm-dup", json!({"task": "step 1"}))
            .await
            .unwrap();
    assert_eq!(hm1_retry["submission_id"], hm1["submission_id"]);
    assert_eq!(hm1_retry["message_id"], hm1["message_id"]);

    // Mismatched payload with same request_id returns request_id_conflict
    let hm_conflict =
        h.cp.send_human_message("proj-idem", "hm-dup", json!({"task": "changed"}))
            .await
            .unwrap_err();
    assert_eq!(hm_conflict.code(), "request_id_conflict");

    // Empty request_id rejected
    let hm_bad =
        h.cp.send_human_message("proj-idem", "", json!({"task": "empty"}))
            .await
            .unwrap_err();
    assert_eq!(hm_bad.code(), "invalid_request_id");
}
