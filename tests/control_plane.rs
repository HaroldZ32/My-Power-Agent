use agent_channel::admin::ADMIN_SOCK_FILE;
use agent_channel::admin_client::{AdminClient, DaemonLaunchOptions};
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, HireAgentRequest, ProjectEvent, Roster, WorkerJob,
    WorkerOp, WorkerReply,
};
use agent_channel::memory::config::{
    validate_agent_id_segment, ConfigUpdateRequest, LlmConfigUpdate,
};
use agent_channel::memory::service::{ConversationMessage, MemoryService};
use agent_channel::memory::store::{
    AgentMemoryStore, MemoryStorageManager, MemoryTier, AGENT_DB_FILE,
};
use agent_channel::orchestrator::exec::{
    has_live_pgid_member, BashStartRequest, ExecClient, EXEC_SOCK_FILE,
};
use agent_channel::orchestrator::{
    GitSyncAction, HarnessKind, HireLaunchContext, HookFuture, ManagedPaths, OrchestratorHooks,
    OrchestratorState, SkeletonOrchestratorHooks,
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

    let contact = json!({"op":"contacts","request":{"role":"human"}});
    let view = channel_call(&sock, "1", &tok, contact.clone());
    assert_eq!(view["ok"], true, "{view}");
    assert_eq!(view["me"]["address"]["id"], "1");
    assert_eq!(view["contacts"][0]["address"]["id"], "0");
    assert_eq!(
        channel_call(&sock, "1", "bad", contact)["error"],
        "unauthorized"
    );
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let from_user = local.contacts(json!({"id":"1"})).await.unwrap();
    assert_eq!(from_user["contacts"][0], view["me"]);
    assert_eq!(from_user["me"]["address"]["role"], "human");
    let dm = json!({"op":"direct","request":{"action":"send","text":"private smoke","to":[view["contacts"][0]["address"]],"request_id":"to-zero"}});
    assert_eq!(
        channel_call(&sock, "1", "bad", dm.clone())["error"],
        "unauthorized"
    );
    let sent = channel_call(&sock, "1", &tok, dm);
    assert_eq!(sent["status"], "delivered", "{sent}");
    let mine = local
        .direct_messages(json!({"action":"list","unread":true}))
        .await
        .unwrap();
    assert_eq!(mine["items"][0]["text"], "private smoke");
    let reply=local.direct_messages(json!({"action":"send","text":"private answer","request_id":"back","to":[view["me"]["address"]],"reply_to":sent["message_id"]})).await.unwrap();
    assert_eq!(reply["thread_id"], sent["thread_id"]);
    let theirs = channel_call(
        &sock,
        "1",
        &tok,
        json!({"op":"direct","request":{"action":"list","unread":true}}),
    );
    assert_eq!(theirs["items"][0]["text"], "private answer");
    assert_eq!(
        channel_call(&sock, "1", &tok, json!({"op":"inbox"}))["pending"],
        0
    );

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
        post(|Json(body): Json<Value>| async move {
            let payload = body["messages"][1]["content"]
                .as_str()
                .unwrap()
                .split_once('\n')
                .unwrap()
                .1;
            let rows: Vec<Value> = serde_json::from_str(payload).unwrap();
            let source_ids = rows.iter().map(|r| &r["id"]).collect::<Vec<_>>();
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
                                "source_ids": source_ids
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

// ---------------------------------------------------------------------------
// M2.2 Integration Tests (/api/v1 REST, SSE, WebSocket, Gateway, Auto-Launch, CLIs)
// ---------------------------------------------------------------------------

const MPA_PROJECT_BIN: &str = env!("CARGO_BIN_EXE_mpa_project");
const MPA_AGENT_BIN: &str = env!("CARGO_BIN_EXE_mpa_agent");

struct HttpDaemonProcess {
    child: Option<Child>,
    http_url: String,
    token: String,
}

impl HttpDaemonProcess {
    fn spawn_serve(state_dir: &Path, memory_dir: &Path, data_dir: &Path) -> Self {
        Self::spawn_serve_with_path(state_dir, memory_dir, data_dir, None)
    }

    fn spawn_serve_with_path(
        state_dir: &Path,
        memory_dir: &Path,
        data_dir: &Path,
        path_override: Option<&std::ffi::OsStr>,
    ) -> Self {
        Self::spawn_with_features(state_dir, memory_dir, data_dir, path_override, &[])
    }

    fn spawn_with_features(
        state_dir: &Path,
        memory_dir: &Path,
        data_dir: &Path,
        path_override: Option<&std::ffi::OsStr>,
        features: &[&str],
    ) -> Self {
        let mut cmd = Command::new(BIN);
        cmd.env_remove("MPA_PUBLICATION_PREVIEW");
        cmd.env_remove("MPA_VERSION_EVIDENCE");
        cmd.env_remove("MPA_EFFECTIVE_WAITS");
        cmd.env_remove("MPA_SCHEDULE_REPLAY");
        for feature in features {
            cmd.env(feature, "on");
        }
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
            cmd.env("HOME", state_dir);
        }
        let mut child = cmd.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.starts_with("Listening"), "unexpected stderr: {line}");
        let http_url = extract_field(&line, "admin_http=").expect("missing admin_http=");
        let token_path = extract_field(&line, "admin_token=").expect("missing admin_token=");
        let token = fs::read_to_string(token_path).unwrap().trim().to_owned();
        Self {
            child: Some(child),
            http_url,
            token,
        }
    }

    fn spawn_admin_serve(state_dir: &Path, memory_dir: &Path) -> Self {
        let mut child = Command::new(BIN)
            .arg("--state-dir")
            .arg(state_dir)
            .arg("admin-serve")
            .arg("--listen")
            .arg("127.0.0.1:0")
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
        assert!(
            line.contains("Admin API listening on http://"),
            "unexpected stderr: {line}"
        );
        let addr_part = line
            .split("Admin API listening on ")
            .nth(1)
            .unwrap()
            .split(" and ")
            .next()
            .unwrap()
            .trim()
            .to_owned();
        let token_path = line
            .split("token: ")
            .nth(1)
            .unwrap()
            .split(',')
            .next()
            .unwrap()
            .trim()
            .to_owned();
        let token = fs::read_to_string(token_path).unwrap().trim().to_owned();
        Self {
            child: Some(child),
            http_url: addr_part,
            token,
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

impl Drop for HttpDaemonProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn extract_field(line: &str, key: &str) -> Option<String> {
    let start = line.find(key)? + key.len();
    let rest = &line[start..];
    let end = rest.find([',', ')']).unwrap_or(rest.len());
    Some(rest[..end].trim().to_owned())
}

struct AutoLaunchedDaemonGuard {
    state_dir: PathBuf,
}

impl AutoLaunchedDaemonGuard {
    fn read_pid(&self) -> Option<i32> {
        let raw = fs::read_to_string(self.state_dir.join("daemon.pid")).ok()?;
        raw.trim().parse::<i32>().ok()
    }

    fn kill_if_alive(&self, sig: i32) {
        if let Some(pid) = self.read_pid() {
            if pid > 1 {
                unsafe {
                    libc::kill(pid, sig);
                }
                for _ in 0..40 {
                    let alive = unsafe { libc::kill(pid, 0) } == 0;
                    if !alive {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
}

impl Drop for AutoLaunchedDaemonGuard {
    fn drop(&mut self) {
        self.kill_if_alive(libc::SIGTERM);
    }
}

/// Minimal pure-Rust RFC 6455 WebSocket test client over `tokio::net::TcpStream`
/// (requires zero external WebSocket crates in `Cargo.lock`).
struct WsTestClient {
    stream: tokio::net::TcpStream,
    buf: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
enum WsFrame {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

impl WsTestClient {
    async fn connect(http_base_url: &str, path: &str, bearer_token: Option<&str>) -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let host_port = http_base_url
            .strip_prefix("http://")
            .expect("expected http:// URL");
        let mut stream = tokio::net::TcpStream::connect(host_port).await.unwrap();
        let mut req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        if let Some(tok) = bearer_token {
            req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut buf = Vec::new();
        let header_end = loop {
            let mut chunk = [0u8; 1024];
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "EOF before WebSocket handshake completed");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        assert!(
            head.starts_with("HTTP/1.1 101"),
            "expected 101 Switching Protocols, got:\n{head}"
        );
        assert!(
            head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
            "missing RFC 6455 Sec-WebSocket-Accept header in:\n{head}"
        );
        buf.drain(..header_end);
        Self { stream, buf }
    }

    async fn read_exact_from_buf(&mut self, len: usize) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        while self.buf.len() < len {
            let mut chunk = [0u8; 4096];
            let n = self.stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "unexpected WebSocket EOF");
            self.buf.extend_from_slice(&chunk[..n]);
        }
        self.buf.drain(..len).collect()
    }

    async fn recv_frame(&mut self) -> WsFrame {
        loop {
            let hdr = self.read_exact_from_buf(2).await;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = (hdr[1] & 0x7f) as usize;
            if len == 126 {
                let ext = self.read_exact_from_buf(2).await;
                len = u16::from_be_bytes([ext[0], ext[1]]) as usize;
            } else if len == 127 {
                let ext = self.read_exact_from_buf(8).await;
                len = u64::from_be_bytes(ext.try_into().unwrap()) as usize;
            }
            let mask_key = if masked {
                Some(self.read_exact_from_buf(4).await)
            } else {
                None
            };
            let mut payload = self.read_exact_from_buf(len).await;
            if let Some(mask) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            match opcode {
                0x1 => return WsFrame::Text(String::from_utf8(payload).unwrap()),
                0x8 => return WsFrame::Close,
                0x9 => return WsFrame::Ping(payload),
                0xA => return WsFrame::Pong(payload),
                _ => continue,
            }
        }
    }

    async fn send_masked_frame(&mut self, opcode: u8, payload: &[u8]) {
        use tokio::io::AsyncWriteExt;
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else if payload.len() <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn send_text(&mut self, text: &str) {
        self.send_masked_frame(0x1, text.as_bytes()).await;
    }

    async fn send_ping(&mut self, data: &[u8]) {
        self.send_masked_frame(0x9, data).await;
    }

    async fn send_close(&mut self) {
        self.send_masked_frame(0x8, &[]).await;
    }
}

fn create_stub_harness_bin_dir(root: &Path, names: &[&str]) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt;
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

fn run_cli_cmd(
    bin: &str,
    state_dir: &Path,
    memory_dir: &Path,
    data_dir: &Path,
    args: &[&str],
) -> std::process::Output {
    run_cli_cmd_with_path(bin, state_dir, memory_dir, data_dir, args, None)
}

fn run_cli_cmd_with_path(
    bin: &str,
    state_dir: &Path,
    memory_dir: &Path,
    data_dir: &Path,
    args: &[&str],
    path_override: Option<&std::ffi::OsStr>,
) -> std::process::Output {
    let mut cmd = cli_command(bin, state_dir, memory_dir, data_dir, args);
    if let Some(p) = path_override {
        cmd.env("PATH", p);
    }
    cmd.output().unwrap()
}

fn cli_command(
    bin: &str,
    state_dir: &Path,
    memory_dir: &Path,
    data_dir: &Path,
    args: &[&str],
) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("--state-dir")
        .arg(state_dir)
        .arg("--memory-dir")
        .arg(memory_dir)
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .env("AGENT_CHANNEL_BIN", BIN)
        .env_remove("AGENT_MEMORY_DIR")
        .env_remove("MPA_DATA_DIR");
    cmd
}

#[tokio::test]
async fn standalone_admin_serve_returns_503_for_control_plane_routes() {
    let ws = TempWorkspace::new("standalone-503");
    let daemon = HttpDaemonProcess::spawn_admin_serve(&ws.state_dir(), &ws.memory_dir());
    let http_client =
        AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();
    let unix_client = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));

    let health = http_client.health().await.unwrap();
    assert!(health.ok);
    assert!(!health.control_plane);

    let unix_health = unix_client.health().await.unwrap();
    assert!(unix_health.ok);
    assert!(!unix_health.control_plane);

    for client in [&http_client, &unix_client] {
        let err = client.list_projects().await.unwrap_err();
        assert!(err.contains("HTTP 503"), "expected 503, got: {err}");

        let err = client.list_orchestrator_agents().await.unwrap_err();
        assert!(err.contains("HTTP 503"), "expected 503, got: {err}");

        let err = client.get_agent_gateway("1").await.unwrap_err();
        assert!(err.contains("HTTP 503"), "expected 503, got: {err}");

        let err = match client.subscribe_project_events("demo").await {
            Ok(_) => panic!("expected 503 from standalone SSE subscribe"),
            Err(e) => e,
        };
        assert!(err.contains("HTTP 503"), "expected 503, got: {err}");
    }
}

#[tokio::test]
async fn publication_preview_is_closed_by_default_even_on_the_local_socket() {
    let ws = TempWorkspace::new("preview-off");
    let _daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let unix = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    for action in ["relation.sources", "relation.adoption.preview"] {
        let error = unix
            .work("unavailable", json!({"action":action}))
            .await
            .unwrap_err();
        assert!(error.contains("publication_preview_disabled"), "{error}");
    }
    for action in VERSION_EVIDENCE_ACTIONS {
        let error = unix
            .work("unavailable", json!({"action":action}))
            .await
            .unwrap_err();
        assert!(error.contains("version_evidence_disabled"), "{error}");
    }
    for action in ["relation.input.review", "relation.input.set"] {
        let error = unix
            .work("unavailable", json!({"action":action}))
            .await
            .unwrap_err();
        assert!(error.contains("required_input_disabled"), "{error}");
    }
    for action in ["relation.input.get", "relation.input.release"] {
        let error = unix
            .work("unavailable", json!({"action":action}))
            .await
            .unwrap_err();
        assert!(error.contains("project_not_found"), "{error}");
    }
}

const VERSION_EVIDENCE_ACTIONS: [&str; 6] = [
    "relation.version.publish",
    "relation.version.revoke",
    "relation.adoption.bind",
    "relation.adoption.cancel",
    "relation.adoption.check",
    "relation.adoption.status",
];

#[tokio::test]
async fn http_and_uds_rest_control_plane_bearer_auth_and_full_lifecycle() {
    let ws = TempWorkspace::new("rest-full");
    let stub_path = create_stub_harness_bin_dir(&ws.root, &["dsh", "codex", "agy", "pi"]);
    let daemon = HttpDaemonProcess::spawn_with_features(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(stub_path.as_os_str()),
        &["MPA_PUBLICATION_PREVIEW", "MPA_SCHEDULE_REPLAY"],
    );

    // 1. Missing / wrong Bearer token rejected with 401
    let no_auth = AdminClient::connect_http(&daemon.http_url, None).unwrap();
    let err = no_auth.list_projects().await.unwrap_err();
    assert!(err.contains("HTTP 401"), "expected 401, got: {err}");

    let bad_auth = AdminClient::connect_http(&daemon.http_url, Some("wrong-token".into())).unwrap();
    let err = bad_auth.list_orchestrator_agents().await.unwrap_err();
    assert!(err.contains("HTTP 401"), "expected 401, got: {err}");

    let http = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();
    let unix = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));

    let health = http.health().await.unwrap();
    assert!(health.ok && health.control_plane);
    assert!(ws.state_dir().join("daemon.pid").exists());

    // 2. Reject ID "0" and leading '-' project names
    let zero_err = http
        .spawn_orchestrator_agent("0", "Human")
        .await
        .unwrap_err();
    assert!(
        zero_err.contains("HTTP 400") && zero_err.contains("reserved_human_id"),
        "got: {zero_err}"
    );
    let repo = ws.repo_dir("proj-rest");
    let dash_err = http.create_project("-bad", &repo, false).await.unwrap_err();
    assert!(dash_err.contains("HTTP 400"), "got: {dash_err}");

    // 3. Spawn agents 1 & 2, create project, hire both
    let sp1 = http
        .spawn_orchestrator_agent("1", "LeaderOne")
        .await
        .unwrap();
    assert_eq!(sp1.agent.id, "1");
    let sp2 = unix.spawn_orchestrator_agent("2", "PeerTwo").await.unwrap();
    assert_eq!(sp2.agent.id, "2");

    let proj = http
        .create_project("proj-rest", &repo, false)
        .await
        .unwrap();
    assert_eq!(proj.name, "proj-rest");
    assert_eq!(http.list_projects().await.unwrap().len(), 1);
    assert!(no_auth
        .work_queue("proj-rest")
        .await
        .unwrap_err()
        .contains("401"));
    assert!(http
        .work_queue("missing")
        .await
        .unwrap_err()
        .contains("404"));
    let queue = http.work_queue("proj-rest").await.unwrap();
    assert_eq!(queue.project_name, "proj-rest");
    assert_eq!(queue.revision, 0);
    for action in [
        "relation.input.review",
        "relation.input.set",
        "relation.input.get",
        "relation.input.release",
    ] {
        let error = http
            .work("proj-rest", json!({"action":action}))
            .await
            .unwrap_err();
        assert!(error.contains("required_input_local_only"), "{error}");
    }
    for action in ["relation.joint.preview", "relation.joint.compare"] {
        assert!(http
            .work("proj-rest", json!({"action":action}))
            .await
            .unwrap_err()
            .contains("joint_material_local_only"));
        assert!(unix
            .work("proj-rest", json!({"action":action}))
            .await
            .unwrap_err()
            .contains("joint_material_disabled"));
    }
    for action in VERSION_EVIDENCE_ACTIONS {
        assert!(http
            .work("proj-rest", json!({"action":action}))
            .await
            .unwrap_err()
            .contains("version_evidence_local_only"));
        assert!(unix
            .work("proj-rest", json!({"action":action}))
            .await
            .unwrap_err()
            .contains("version_evidence_disabled"));
    }
    assert!(queue.orders.is_empty());
    let reviewed_text = json!({"action":"accept","text_acceptance":{"order_id":"x"}});
    assert!(http
        .work("proj-rest", reviewed_text.clone())
        .await
        .unwrap_err()
        .contains("text_acceptance_local_only"));
    assert!(!unix
        .work("proj-rest", reviewed_text)
        .await
        .unwrap_err()
        .contains("text_acceptance_local_only"));
    for action in ["relation.sources", "relation.adoption.preview"] {
        assert!(http
            .work("proj-rest", json!({"action":action}))
            .await
            .unwrap_err()
            .contains("publication_preview_local_only"));
        assert!(unix
            .work("proj-rest", json!({"action":action}))
            .await
            .unwrap_err()
            .contains("requires_work_project"));
    }

    let desk = reqwest::get(format!("{}/desk", daemon.http_url.trim_end_matches('/')))
        .await
        .unwrap();
    assert!(desk.status().is_success());
    assert!(desk.text().await.unwrap().contains("项目指挥台"));
    let paired = unix
        .director(json!({"action":"pair","project":"proj-rest","label":"tablet"}))
        .await
        .unwrap();
    let device = AdminClient::connect_http(
        &daemon.http_url,
        Some(paired["token"].as_str().unwrap().to_owned()),
    )
    .unwrap();
    let replay = json!({"action":"coordination.replay"});
    assert_eq!(
        unix.director(replay.clone()).await.unwrap()["format"],
        "order_turns.v1"
    );
    for client in [&http, &device] {
        assert!(client
            .director(replay.clone())
            .await
            .unwrap_err()
            .contains("schedule_replay_local_only"));
    }
    let inbox = json!({"action":"inbox","project":"proj-rest"});
    for op in ["preview", "grant", "list", "revoke"] {
        for client in [&http, &device] {
            assert!(client
                .director(json!({"action":format!("coordination.priority.{op}")}))
                .await
                .unwrap_err()
                .contains("claim_priority_local_only"));
        }
    }
    assert_eq!(
        device.director(inbox.clone()).await.unwrap()["board"]["project"],
        "proj-rest"
    );
    assert!(device
        .director(json!({"action":"inbox","project":"other"}))
        .await
        .is_err());
    assert!(device
        .work("proj-rest", json!({"action":"list"}))
        .await
        .is_err());
    assert!(device
        .director(json!({"action":"pair","project":"proj-rest","label":"other"}))
        .await
        .is_err());
    let denied = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/projects/proj-rest/apply",
            daemon.http_url.trim_end_matches('/')
        ))
        .bearer_auth(paired["token"].as_str().unwrap())
        .json(&json!({"branch":"mpa/agent-1"}))
        .send()
        .await
        .unwrap();
    for client in [&no_auth, &device] {
        let forbidden = client.outstanding_imports().await.unwrap_err();
        assert!(forbidden.contains("401"), "{forbidden}");
        let err = client
            .git_operation(
                "proj-rest",
                &agent_channel::control_plane::GitAction::Approve {
                    operation_id: "untrusted".into(),
                    digest: "untrusted".into(),
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("401"), "{err}");
    }
    assert_eq!(denied.status(), 401);
    unix.director(json!({"action":"unpair","project":"proj-rest","label":"tablet"}))
        .await
        .unwrap();
    assert!(device.director(inbox).await.is_err());

    let hire1 = http
        .hire_orchestrator_agent(&HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-rest".into(),
            harness: HarnessKind::Codex,
            is_leader: true,
            role: "leader".into(),
            model: Some("gpt-5".into()),
            sub_model: Some("gpt-5-mini".into()),
        })
        .await
        .unwrap();
    assert!(hire1.agent.is_leader);
    let hire2 = unix
        .hire_orchestrator_agent(&HireAgentRequest {
            agent_id: "2".into(),
            project_name: "proj-rest".into(),
            harness: HarnessKind::Pi,
            is_leader: false,
            role: "reviewer".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    assert!(!hire2.agent.is_leader);

    // 4. Verify & consume session nonce once (replay must fail)
    let verified = http
        .verify_session_nonce(
            &hire1.session_nonce,
            "1",
            Some("proj-rest"),
            Some("captain"),
        )
        .await
        .unwrap();
    assert_eq!(verified["valid"], true);
    let replay_err = http
        .verify_session_nonce(
            &hire1.session_nonce,
            "1",
            Some("proj-rest"),
            Some("captain"),
        )
        .await
        .unwrap_err();
    assert!(replay_err.contains("HTTP 400"), "got: {replay_err}");

    // 5. Switch agent: explicit null clears `model` while omitted `sub_model` stays unchanged
    let switched = http
        .switch_orchestrator_agent("1", Some(HarnessKind::Dsh), Some(None), None)
        .await
        .unwrap();
    assert_eq!(switched.harness.as_deref(), Some("dsh"));
    assert_eq!(switched.model, None);
    assert_eq!(switched.sub_model.as_deref(), Some("gpt-5-mini"));

    // 6. Restart & logs on unknown ID "999" return 404 cleanly (not 200 empty)
    let rst_404 = http.restart_orchestrator_agent("999").await.unwrap_err();
    assert!(rst_404.contains("HTTP 404"), "got: {rst_404}");
    let log_404 = http
        .get_orchestrator_agent_logs("999", 50)
        .await
        .unwrap_err();
    assert!(log_404.contains("HTTP 404"), "got: {log_404}");

    let restarted = unix.restart_orchestrator_agent("1").await.unwrap();
    assert_eq!(restarted.id, "1");
    let logs = unix.get_orchestrator_agent_logs("1", 50).await.unwrap();
    assert!(logs.iter().any(|l| l.contains("restarted agent 1")));

    // 7. Project lifecycle: pause/resume/set-leader/message (omitted request_id)/questions/answer/apply
    let paused = http.pause_project("proj-rest").await.unwrap();
    assert_eq!(paused.status, "paused");
    let resumed = unix.resume_project("proj-rest").await.unwrap();
    assert_eq!(resumed.status, "active");

    let msg_res = http
        .send_project_message("proj-rest", None, json!({"text": "Build feature X"}))
        .await
        .unwrap();
    assert_eq!(msg_res["sender"], "0");
    assert_eq!(msg_res["recipient"], "1");

    // Leader asks human for git merge permission via channel.sock
    let creds1: Value =
        serde_json::from_str(&fs::read_to_string(&sp1.credentials_path).unwrap()).unwrap();
    let tok1 = creds1["token"].as_str().unwrap();
    let ask_res = channel_call(
        &ws.state_dir().join("channel.sock"),
        "1",
        tok1,
        json!({
            "op": "mpa_git_request",
            "operation": "merge_to_origin",
            "branch": "mpa/agent-1",
            "reason": "Ready to merge",
        }),
    );
    assert_eq!(ask_res["ok"], true, "{ask_res}");
    let qid = ask_res["question_id"].as_str().unwrap().to_owned();

    let qs = unix
        .list_project_questions("proj-rest", Some("pending"))
        .await
        .unwrap();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].id, qid);

    // Reject conflicting grant_git_once + grant_git_branch simultaneously
    let bad_answer = http
        .answer_project_question(
            "proj-rest",
            &qid,
            "Both",
            Some(("merge_to_origin".into(), None)),
            Some(("merge_to_origin".into(), "mpa/agent-1".into())),
        )
        .await
        .unwrap_err();
    assert!(bad_answer.contains("HTTP 400"), "got: {bad_answer}");

    // Valid answer with once-grant
    let ans = http
        .answer_project_question(
            "proj-rest",
            &qid,
            "Approved once",
            Some(("merge_to_origin".into(), Some("mpa/agent-1".into()))),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ans["question"]["status"], "answered");
    assert_eq!(ans["git_grant"]["scope"], "once");

    // Commit and push on agent-1 workspace, then apply via API
    fs::write(hire1.workspace_path.join("api_file.txt"), "from api\n").unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args(["add", "api_file.txt"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@local",
            "commit",
            "-m",
            "api feature",
        ])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args(["push", "origin", "mpa/agent-1"])
        .status()
        .unwrap()
        .success());

    // An old client posting a moving branch must be stopped on the server.
    let url = format!(
        "{}/api/v1/projects/proj-rest/apply",
        daemon.http_url.trim_end_matches('/')
    );
    let response = reqwest::Client::new()
        .post(&url)
        .bearer_auth(&daemon.token)
        .json(&json!({"branch":"mpa/agent-1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    let err: Value = response.json().await.unwrap();
    assert_eq!(err["error"], "git_apply_target_required");
    assert!(err["message"]
        .as_str()
        .unwrap()
        .contains("mpa_project status"));
    assert!(!repo.join("api_file.txt").exists());

    let detail = http.get_project_detail("proj-rest").await.unwrap();
    assert_eq!(detail.project.members.len(), 2);
    assert_eq!(detail.git_grants.len(), 1);
    assert!(!detail.git_grants[0].used);

    // 8. Leader handoff, fire & kill guards, delete guards
    let handed = http.set_project_leader("proj-rest", "2").await.unwrap();
    assert_eq!(handed.leader_id.as_deref(), Some("2"));

    let kill_hired = http.kill_orchestrator_agent("1", "1").await.unwrap_err();
    assert!(kill_hired.contains("HTTP 409"), "got: {kill_hired}");

    // Agent 1 pushed a branch not yet merged to origin/HEAD in hub.git -> non-forced fire returns 409
    let fire1_blocked = http.fire_orchestrator_agent("1", false).await.unwrap_err();
    assert!(
        fire1_blocked.contains("HTTP 409") && fire1_blocked.contains("git_workspace_not_clean"),
        "got: {fire1_blocked}"
    );
    let fired1 = http.fire_orchestrator_agent("1", true).await.unwrap();
    assert!(fired1.fired);
    let kill_mismatch = http.kill_orchestrator_agent("1", "2").await.unwrap_err();
    assert!(kill_mismatch.contains("HTTP 400"), "got: {kill_mismatch}");
    let killed1 = http.kill_orchestrator_agent("1", "1").await.unwrap();
    assert_eq!(killed1["killed"], true);

    // Project delete blocked while member 2 is still hired
    let del_blocked = http.delete_project("proj-rest", false).await.unwrap_err();
    assert!(del_blocked.contains("HTTP 409"), "got: {del_blocked}");

    let aborted = http.abort_project("proj-rest").await.unwrap();
    assert_eq!(aborted.status, "aborted");
    let del_forced = http.delete_project("proj-rest", true).await.unwrap();
    assert_eq!(del_forced["deleted"], true);
}

#[tokio::test]
async fn sse_and_websocket_project_events_and_agent_gateway() {
    let ws = TempWorkspace::new("events-ws-gw");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let http = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();
    let unix = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));

    http.spawn_orchestrator_agent("1", "Alpha").await.unwrap();
    http.spawn_orchestrator_agent("2", "Beta").await.unwrap();

    let repo_a = ws.repo_dir("proj-a");
    let repo_b = ws.repo_dir("proj-b");
    http.create_project("proj-a", &repo_a, false).await.unwrap();
    http.create_project("proj-b", &repo_b, false).await.unwrap();

    http.hire_orchestrator_agent(&HireAgentRequest {
        agent_id: "1".into(),
        project_name: "proj-a".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();
    http.hire_orchestrator_agent(&HireAgentRequest {
        agent_id: "2".into(),
        project_name: "proj-b".into(),
        harness: HarnessKind::Pi,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Missing project returns 404 on /events
    let missing_sse = match http.subscribe_project_events("no-such-proj").await {
        Ok(_) => panic!("expected 404 for unknown project"),
        Err(e) => e,
    };
    assert!(missing_sse.contains("HTTP 404"), "got: {missing_sse}");

    // Broken Upgrade: websocket request (missing Sec-WebSocket-Key) returns 400, not 200 SSE
    let raw_client = reqwest::Client::new();
    let bad_ws_resp = raw_client
        .get(format!("{}/api/v1/projects/proj-a/events", daemon.http_url))
        .bearer_auth(&daemon.token)
        .header("Upgrade", "websocket")
        .send()
        .await
        .unwrap();
    assert!(
        bad_ws_resp.status().is_client_error(),
        "expected 4xx for malformed WS upgrade, got {}",
        bad_ws_resp.status()
    );

    // Subscribe over HTTP SSE, UDS SSE, and HTTP WebSocket on proj-a
    let mut sse_http = http.subscribe_project_events("proj-a").await.unwrap();
    let mut sse_unix = unix.subscribe_project_events("proj-a").await.unwrap();
    let mut ws_proj_a = WsTestClient::connect(
        &daemon.http_url,
        "/api/v1/projects/proj-a/events",
        Some(&daemon.token),
    )
    .await;

    // Emit an event on proj-b first (must NOT leak into proj-a streams)
    http.send_project_message("proj-b", Some("msg-b-1"), json!({"text": "only b"}))
        .await
        .unwrap();
    http.pause_project("proj-b").await.unwrap();

    // Emit events on proj-a
    http.send_project_message("proj-a", Some("msg-a-1"), json!({"text": "hello a"}))
        .await
        .unwrap();
    http.pause_project("proj-a").await.unwrap();

    async fn read_two_sse(
        stream: &mut agent_channel::admin_client::ProjectEventStream,
    ) -> Vec<ProjectEvent> {
        let mut out = Vec::new();
        for _ in 0..2 {
            let ev = tokio::time::timeout(Duration::from_secs(5), stream.next_event())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            out.push(ev);
        }
        out
    }

    let http_evs = read_two_sse(&mut sse_http).await;
    let unix_evs = read_two_sse(&mut sse_unix).await;
    let mut ws_evs = Vec::new();
    for _ in 0..2 {
        let frame = tokio::time::timeout(Duration::from_secs(5), ws_proj_a.recv_frame())
            .await
            .unwrap();
        let WsFrame::Text(txt) = frame else {
            panic!("expected WS text frame, got {frame:?}");
        };
        ws_evs.push(serde_json::from_str::<ProjectEvent>(&txt).unwrap());
    }

    for evs in [&http_evs, &unix_evs, &ws_evs] {
        assert!(evs.iter().all(|e| e.project_name == "proj-a"), "{evs:?}");
        assert_eq!(evs[0].kind, "human_message");
        assert_eq!(evs[1].kind, "project_status");
    }
    ws_proj_a.send_close().await;

    // Reserved single-agent gateway HTTP JSON + error cases + WebSocket 101
    let gw = http.get_agent_gateway("1").await.unwrap();
    assert_eq!(gw["ok"], true);
    assert_eq!(gw["agent_id"], "1");
    assert_eq!(gw["gateway_status"], "reserved");
    assert_eq!(gw["websocket_supported"], true);

    let gw_zero = http.get_agent_gateway("0").await.unwrap_err();
    assert!(gw_zero.contains("HTTP 400"), "got: {gw_zero}");
    let gw_missing = http.get_agent_gateway("999").await.unwrap_err();
    assert!(gw_missing.contains("HTTP 404"), "got: {gw_missing}");

    let mut ws_gw = WsTestClient::connect(
        &daemon.http_url,
        "/api/v1/agents/1/gateway",
        Some(&daemon.token),
    )
    .await;
    let ready = ws_gw.recv_frame().await;
    let WsFrame::Text(ready_txt) = ready else {
        panic!("expected gateway_ready text frame, got {ready:?}");
    };
    let ready_json: Value = serde_json::from_str(&ready_txt).unwrap();
    assert_eq!(ready_json["event"], "gateway_ready");
    assert_eq!(ready_json["agent_id"], "1");

    ws_gw.send_ping(b"hi").await;
    assert_eq!(ws_gw.recv_frame().await, WsFrame::Pong(b"hi".to_vec()));

    ws_gw.send_text("hello").await;
    let WsFrame::Text(notice_txt) = ws_gw.recv_frame().await else {
        panic!("expected gateway_reserved notice");
    };
    let notice: Value = serde_json::from_str(&notice_txt).unwrap();
    assert_eq!(notice["error"], "gateway_reserved");
    ws_gw.send_close().await;
}

// The CLI may start a daemon that outlives it. Wait for the CLI itself, not
// EOF on pipes that a concurrent spawn could have inherited on macOS.
async fn launch_list(ws: &TempWorkspace, phase: &str, args: &[&str]) -> std::process::Output {
    let stdout = ws.root.join(format!("{phase}.out"));
    let stderr = ws.root.join(format!("{phase}.err"));
    let mut cmd = tokio::process::Command::from(cli_command(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        args,
    ));
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout).unwrap())
        .stderr(fs::File::create(&stderr).unwrap());

    // Allow for lock acquisition (15s), startup (10s) and health probes.
    let status = tokio::time::timeout(Duration::from_secs(40), cmd.status())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{phase}: mpa_project list timed out: {}",
                fs::read_to_string(&stderr).unwrap_or_default()
            )
        })
        .unwrap();
    std::process::Output {
        status,
        stdout: fs::read(stdout).unwrap(),
        stderr: fs::read(stderr).unwrap(),
    }
}

#[tokio::test]
async fn auto_daemon_launch_stale_socket_recovery_and_concurrent_race() {
    // 1. --no-auto-launch fails cleanly when absent
    let ws1 = TempWorkspace::new("autolaunch-1");
    let _guard1 = AutoLaunchedDaemonGuard {
        state_dir: ws1.state_dir(),
    };
    let no_launch_err = AdminClient::connect_or_launch(&DaemonLaunchOptions {
        state_dir: ws1.state_dir(),
        admin_socket: None,
        memory_dir: Some(ws1.memory_dir()),
        data_dir: Some(ws1.data_dir()),
        auto_launch: false,
    })
    .await
    .err()
    .expect("expected error with auto_launch=false");
    assert!(
        no_launch_err.contains("--no-auto-launch"),
        "{no_launch_err}"
    );

    let cli_no_launch = launch_list(&ws1, "no-launch", &["--no-auto-launch", "list"]).await;
    assert!(!cli_no_launch.status.success());

    // 2. Cold auto-launch via AdminClient::connect_or_launch
    let client = AdminClient::connect_or_launch(&DaemonLaunchOptions {
        state_dir: ws1.state_dir(),
        admin_socket: None,
        memory_dir: Some(ws1.memory_dir()),
        data_dir: Some(ws1.data_dir()),
        auto_launch: true,
    })
    .await
    .unwrap();
    let health = tokio::time::timeout(Duration::from_secs(5), client.health())
        .await
        .expect("cold launch health check timed out")
        .unwrap();
    assert!(health.ok && health.control_plane);
    assert!(ws1.state_dir().join("admin.sock").exists());
    assert!(ws1.state_dir().join("channel.sock").exists());
    let pid1 = fs::read_to_string(ws1.state_dir().join("daemon.pid"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    let pid_meta = fs::metadata(ws1.state_dir().join("daemon.pid")).unwrap();
    assert_eq!(pid_meta.mode() & 0o077, 0);

    // 3. Stale socket recovery after SIGKILL (admin.sock left behind)
    unsafe {
        libc::kill(pid1, libc::SIGKILL);
    }
    for _ in 0..40 {
        if unsafe { libc::kill(pid1, 0) } != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(ws1.state_dir().join("admin.sock").exists());

    let recovered = launch_list(&ws1, "recovery", &["list", "--json"]).await;
    assert!(
        recovered.status.success(),
        "stale socket recovery failed: {}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    let rec_json: Value = serde_json::from_slice(&recovered.stdout).unwrap();
    assert_eq!(rec_json["ok"], true);
    let pid2 = fs::read_to_string(ws1.state_dir().join("daemon.pid"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_ne!(pid1, pid2);

    // 4. Concurrent auto-launch race: 4 simultaneous CLI invocations converge on 1 daemon
    let ws2 = TempWorkspace::new("autolaunch-race");
    let _guard2 = AutoLaunchedDaemonGuard {
        state_dir: ws2.state_dir(),
    };
    let clients = ["race-1", "race-2", "race-3", "race-4"]
        .map(|phase| launch_list(&ws2, phase, &["list", "--json"]));
    for out in futures_util::future::join_all(clients).await {
        assert!(
            out.status.success(),
            "concurrent CLI failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(parsed["ok"], true);
    }
    let race_pid = fs::read_to_string(ws2.state_dir().join("daemon.pid"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert!(unsafe { libc::kill(race_pid, 0) } == 0);
}

#[tokio::test]
async fn compiled_mpa_project_and_mpa_agent_cli_e2e() {
    let ws = TempWorkspace::new("cli-e2e");
    let stub_path = create_stub_harness_bin_dir(&ws.root, &["dsh", "codex", "agy", "pi"]);
    let _guard = AutoLaunchedDaemonGuard {
        state_dir: ws.state_dir(),
    };

    // 1. mpa_agent spawn rejects ID "0", succeeds for "1" & "2" (auto-launching daemon)
    let spawn0 = run_cli_cmd_with_path(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["spawn", "--id", "0", "--name", "Zero"],
        Some(stub_path.as_os_str()),
    );
    assert!(!spawn0.status.success());

    let spawn1 = run_cli_cmd_with_path(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["--json", "spawn", "--id", "1", "--name", "Alice"],
        Some(stub_path.as_os_str()),
    );
    assert!(
        spawn1.status.success(),
        "{}",
        String::from_utf8_lossy(&spawn1.stderr)
    );
    let sp1_json: Value = serde_json::from_slice(&spawn1.stdout).unwrap();
    let creds1_path = PathBuf::from(sp1_json["credentials_path"].as_str().unwrap());
    assert!(creds1_path.exists());

    let spawn2 = run_cli_cmd(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["spawn", "--id", "2", "--name", "Bob", "--json"],
    );
    assert!(
        spawn2.status.success(),
        "{}",
        String::from_utf8_lossy(&spawn2.stderr)
    );
    let sp2_json: Value = serde_json::from_slice(&spawn2.stdout).unwrap();
    let creds2_path = PathBuf::from(sp2_json["credentials_path"].as_str().unwrap());
    assert!(creds2_path.exists());

    // 2. mpa_project new rejects dirty git repo without --snapshot, accepts with --snapshot
    let repo = ws.repo_dir("cli-proj");
    assert!(Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["init"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["add", "README.md"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "-c",
            "user.name=Init",
            "-c",
            "user.email=init@local",
            "commit",
            "-m",
            "init",
        ])
        .status()
        .unwrap()
        .success());
    fs::write(repo.join("dirty.txt"), "uncommitted\n").unwrap();

    let repo_str = repo.display().to_string();
    let new_dirty = run_cli_cmd(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["new", "--name", "cli-proj", "--location", &repo_str],
    );
    assert!(!new_dirty.status.success());

    let new_snap = run_cli_cmd(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "new",
            "--name",
            "cli-proj",
            "--location",
            &repo_str,
            "--snapshot",
            "--json",
        ],
    );
    assert!(
        new_snap.status.success(),
        "{}",
        String::from_utf8_lossy(&new_snap.stderr)
    );

    assert!(String::from_utf8_lossy(&new_snap.stderr).contains("may stage and commit"));
    let committed = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["show", "HEAD:dirty.txt"])
        .output()
        .unwrap();
    assert!(committed.status.success());
    assert_eq!(committed.stdout, b"uncommitted\n");

    // 3. Hire 1 (leader) & 2 (peer), seed memory files for purge check later
    let hire1 = run_cli_cmd(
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
            "cli-proj",
            "--leader",
            "--model",
            "gpt-5",
            "--sub-model",
            "gpt-5-mini",
            "--json",
        ],
    );
    assert!(
        hire1.status.success(),
        "{}",
        String::from_utf8_lossy(&hire1.stderr)
    );
    let hire1_json: Value = serde_json::from_slice(&hire1.stdout).unwrap();
    let ws1_path = PathBuf::from(hire1_json["workspace_path"].as_str().unwrap());

    let hire2 = run_cli_cmd(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "hire",
            "--harness",
            "dsh",
            "--id",
            "2",
            "--project",
            "cli-proj",
            "--role",
            "reviewer",
        ],
    );
    assert!(
        hire2.status.success(),
        "{}",
        String::from_utf8_lossy(&hire2.stderr)
    );

    // 4. Spawn `mpa_project watch --name cli-proj --json` child, send a message, verify live event
    let mut watch_child = Command::new(MPA_PROJECT_BIN)
        .arg("--state-dir")
        .arg(ws.state_dir())
        .arg("--memory-dir")
        .arg(ws.memory_dir())
        .arg("--data-dir")
        .arg(ws.data_dir())
        .args(["watch", "--name", "cli-proj", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut watch_reader = BufReader::new(watch_child.stdout.take().unwrap());
    tokio::time::sleep(Duration::from_millis(150)).await;

    let send_out = run_cli_cmd(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "send",
            "--name",
            "cli-proj",
            "Implement CLI feature",
            "--json",
        ],
    );
    assert!(
        send_out.status.success(),
        "{}",
        String::from_utf8_lossy(&send_out.stderr)
    );

    let mut watch_line = String::new();
    watch_reader.read_line(&mut watch_line).unwrap();
    let watch_ev: ProjectEvent = serde_json::from_str(&watch_line).unwrap();
    assert_eq!(watch_ev.project_name, "cli-proj");
    assert_eq!(watch_ev.kind, "human_message");

    unsafe {
        libc::kill(watch_child.id() as libc::pid_t, libc::SIGTERM);
    }
    let watch_status = watch_child.wait().unwrap();
    assert!(watch_status.success(), "watch failed: {watch_status}");

    // 5. Status, pause, resume, set-leader, questions, answer (--grant-git-once must NOT swallow positional answer!), apply
    for args in [
        vec!["status", "--name", "cli-proj", "--json"],
        vec!["pause", "--name", "cli-proj"],
        vec!["resume", "--name", "cli-proj"],
        vec!["set-leader", "--name", "cli-proj", "--id", "2"],
        vec!["set-leader", "--name", "cli-proj", "--id", "1"],
    ] {
        let out = run_cli_cmd(
            MPA_PROJECT_BIN,
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            &args,
        );
        assert!(
            out.status.success(),
            "failed {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let creds1: Value = serde_json::from_str(&fs::read_to_string(&creds1_path).unwrap()).unwrap();
    let tok1 = creds1["token"].as_str().unwrap();
    let ask = channel_call(
        &ws.state_dir().join("channel.sock"),
        "1",
        tok1,
        json!({
            "op": "mpa_git_request",
            "operation": "merge_to_origin",
            "branch": "mpa/agent-1",
            "reason": "CLI merge check",
        }),
    );
    assert_eq!(ask["ok"], true, "{ask}");
    let qid = ask["question_id"].as_str().unwrap().to_owned();

    let qs_out = run_cli_cmd(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "questions",
            "--name",
            "cli-proj",
            "--status",
            "pending",
            "--json",
        ],
    );
    assert!(qs_out.status.success());
    let qs_json: Value = serde_json::from_slice(&qs_out.stdout).unwrap();
    assert_eq!(qs_json["questions"].as_array().unwrap().len(), 1);

    let ans_out = run_cli_cmd(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &[
            "answer",
            "--name",
            "cli-proj",
            "--qid",
            &qid,
            "--grant-git-once",
            "Approved merge",
            "--json",
        ],
    );
    assert!(
        ans_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ans_out.stderr)
    );
    let ans_json: Value = serde_json::from_slice(&ans_out.stdout).unwrap();
    assert_eq!(ans_json["question"]["answer_text"], "Approved merge");
    assert_eq!(ans_json["git_grant"]["scope"], "once");

    // A legacy grant cannot authorize a commit pushed after approval.
    fs::write(ws1_path.join("cli.txt"), "cli work\n").unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&ws1_path)
        .args(["add", "cli.txt"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&ws1_path)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@local",
            "commit",
            "-m",
            "cli commit",
        ])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&ws1_path)
        .args(["push", "origin", "mpa/agent-1"])
        .status()
        .unwrap()
        .success());

    let apply_out = run_cli_cmd(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["apply", "--name", "cli-proj", "--branch", "mpa/agent-1"],
    );
    assert!(!apply_out.status.success());
    assert!(String::from_utf8_lossy(&apply_out.stderr).contains("git_apply_target_required"));
    assert!(!repo.join("cli.txt").exists());

    // 6. mpa_agent list, status, switch, restart, logs
    for args in [
        vec!["list", "--json"],
        vec!["status", "--id", "1", "--json"],
        vec![
            "switch",
            "--id",
            "1",
            "--harness",
            "agy",
            "--model",
            "gemini-2.5-pro",
            "--clear-sub-model",
            "--json",
        ],
        vec!["restart", "--id", "1", "--json"],
        vec!["logs", "--id", "1", "--tail", "50", "--json"],
    ] {
        let out = run_cli_cmd(
            MPA_AGENT_BIN,
            &ws.state_dir(),
            &ws.memory_dir(),
            &ws.data_dir(),
            &args,
        );
        assert!(
            out.status.success(),
            "failed {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 7. Dirty workspace blocks `mpa_agent fire --id 1` without `--force`, succeeds with `--force`
    fs::write(ws1_path.join("uncommitted.txt"), "dirty\n").unwrap();
    let fire_blocked = run_cli_cmd(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "1"],
    );
    assert!(!fire_blocked.status.success());

    // Kill while still hired must fail cleanly before stdin confirmation
    let kill_hired = run_cli_cmd(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["kill", "--id", "1"],
    );
    assert!(!kill_hired.status.success());
    assert!(
        String::from_utf8_lossy(&kill_hired.stderr).contains("agent_still_hired"),
        "{}",
        String::from_utf8_lossy(&kill_hired.stderr)
    );

    let fire1_force = run_cli_cmd(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "1", "--force"],
    );
    assert!(
        fire1_force.status.success(),
        "{}",
        String::from_utf8_lossy(&fire1_force.stderr)
    );

    let fire2 = run_cli_cmd(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["fire", "--id", "2"],
    );
    assert!(
        fire2.status.success(),
        "{}",
        String::from_utf8_lossy(&fire2.stderr)
    );

    // 8. mpa_agent kill interactive double confirmation & physical MemOS purge
    // Seed a memory for agent 1 and agent 2 so their MemOS directories exist on disk.
    let creds2: Value = serde_json::from_str(&fs::read_to_string(&creds2_path).unwrap()).unwrap();
    let tok2 = creds2["token"].as_str().unwrap();
    for (aid, tok) in [("1", tok1), ("2", tok2)] {
        let add_mem = channel_call(
            &ws.state_dir().join("channel.sock"),
            aid,
            tok,
            json!({
                "op": "memory_add",
                "tier": "L1",
                "title": format!("Seed {aid}"),
                "content": format!("Memory seed for agent {aid}"),
            }),
        );
        assert_eq!(add_mem["ok"], true, "{add_mem}");
    }
    assert!(ws.memory_dir().join("agents").join("1").exists());
    assert!(ws.memory_dir().join("agents").join("2").exists());

    let run_kill_stdin = |id: &str, stdin_data: &str| {
        let mut child = Command::new(MPA_AGENT_BIN)
            .arg("--state-dir")
            .arg(ws.state_dir())
            .arg("--memory-dir")
            .arg(ws.memory_dir())
            .arg("--data-dir")
            .arg(ws.data_dir())
            .args(["kill", "--id", id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin_data.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };

    // Mismatch on second line -> fails & preserves MemOS dir
    let kill_mismatch = run_kill_stdin("1", "1\n2\n");
    assert!(!kill_mismatch.status.success());
    assert!(ws.memory_dir().join("agents").join("1").exists());

    // Single-line EOF -> fails & preserves MemOS dir
    let kill_eof = run_kill_stdin("1", "1\n");
    assert!(!kill_eof.status.success());
    assert!(ws.memory_dir().join("agents").join("1").exists());

    // Matching double confirmation -> succeeds & physically removes creds + MemOS dir
    let kill_ok = run_kill_stdin("1", "1\n1\n");
    assert!(
        kill_ok.status.success(),
        "{}",
        String::from_utf8_lossy(&kill_ok.stderr)
    );
    assert!(!creds1_path.exists());
    assert!(!ws.memory_dir().join("agents").join("1").exists());

    // Explicit --confirm-id 2 -> succeeds & physically removes creds + MemOS dir
    let kill2_ok = run_cli_cmd(
        MPA_AGENT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["kill", "--id", "2", "--confirm-id", "2", "--json"],
    );
    assert!(
        kill2_ok.status.success(),
        "{}",
        String::from_utf8_lossy(&kill2_ok.stderr)
    );
    assert!(!creds2_path.exists());
    assert!(!ws.memory_dir().join("agents").join("2").exists());

    // 9. Abort & delete project
    let abort_out = run_cli_cmd(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["abort", "--name", "cli-proj"],
    );
    assert!(abort_out.status.success());

    let del_out = run_cli_cmd(
        MPA_PROJECT_BIN,
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        &["delete", "--name", "cli-proj"],
    );
    assert!(
        del_out.status.success(),
        "{}",
        String::from_utf8_lossy(&del_out.stderr)
    );
}

#[tokio::test]
async fn http_questions_status_query_normalization() {
    let ws = TempWorkspace::new("q-status-norm");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let http = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();

    let sp1 = http.spawn_orchestrator_agent("1", "LeaderQ").await.unwrap();
    let repo = ws.repo_dir("q-norm");
    http.create_project("q-norm", &repo, false).await.unwrap();
    http.hire_orchestrator_agent(&HireAgentRequest {
        agent_id: "1".into(),
        project_name: "q-norm".into(),
        harness: HarnessKind::Codex,
        is_leader: true,
        role: "leader".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    let creds1: Value =
        serde_json::from_str(&fs::read_to_string(&sp1.credentials_path).unwrap()).unwrap();
    let tok1 = creds1["token"].as_str().unwrap();

    let q1_res = channel_call(
        &ws.state_dir().join("channel.sock"),
        "1",
        tok1,
        json!({
            "op": "ask_human",
            "prompt": "Question one?",
            "kind": "clarification",
        }),
    );
    assert_eq!(q1_res["ok"], true, "{q1_res}");
    let q1_id = q1_res["question_id"].as_str().unwrap().to_owned();

    let q2_res = channel_call(
        &ws.state_dir().join("channel.sock"),
        "1",
        tok1,
        json!({
            "op": "ask_human",
            "prompt": "Question two?",
            "kind": "decision",
        }),
    );
    assert_eq!(q2_res["ok"], true, "{q2_res}");
    let q2_id = q2_res["question_id"].as_str().unwrap().to_owned();

    // A stale Work page must not answer a reused question ID or create a grant.
    let stale = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/projects/q-norm/questions/{q1_id}/answer",
            daemon.http_url
        ))
        .bearer_auth(&daemon.token)
        .json(&json!({"answer":"old decision","expected_instance":"retired","grant_git_once":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<Value>().await.unwrap()["error"],
        "stale_project_instance"
    );

    // Answer q1 so we have 1 answered and 1 pending
    http.answer_project_question("q-norm", &q1_id, "Yes to Q1", None, None)
        .await
        .unwrap();

    let raw = reqwest::Client::new();
    let fetch_q = |suffix: &str| {
        let url = format!(
            "{}/api/v1/projects/q-norm/questions{suffix}",
            daemon.http_url
        );
        raw.get(url).bearer_auth(&daemon.token).send()
    };

    for suffix in ["?status=all", "?status=ALL", "?status=", ""] {
        let resp = fetch_q(suffix).await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "suffix={suffix}");
        let body: Value = resp.json().await.unwrap();
        let qs = body["questions"].as_array().unwrap();
        assert_eq!(qs.len(), 2, "suffix={suffix} body={body}");
    }

    let pending_resp = fetch_q("?status=pending").await.unwrap();
    assert_eq!(pending_resp.status(), reqwest::StatusCode::OK);
    let pending_body: Value = pending_resp.json().await.unwrap();
    let pending_qs = pending_body["questions"].as_array().unwrap();
    assert_eq!(pending_qs.len(), 1);
    assert_eq!(pending_qs[0]["id"], q2_id);

    let answered_resp = fetch_q("?status=answered").await.unwrap();
    assert_eq!(answered_resp.status(), reqwest::StatusCode::OK);
    let answered_body: Value = answered_resp.json().await.unwrap();
    let answered_qs = answered_body["questions"].as_array().unwrap();
    assert_eq!(answered_qs.len(), 1);
    assert_eq!(answered_qs[0]["id"], q1_id);
}

#[tokio::test]
async fn mpa_project_new_relative_location_with_mismatched_daemon_cwd() {
    let ws = TempWorkspace::new("rel-location");
    let daemon_cwd = ws.root.join("daemon-cwd");
    let cli_cwd = ws.root.join("cli-cwd");
    let sub_cwd = ws.root.join("sub-cwd");
    let rel_repo = cli_cwd.join("my-rel-repo");
    let dot_repo = ws.root.join("dot-repo");
    let nested_dir = ws.root.join("other-parent").join("nested");
    let sym_target_repo = ws.root.join("other-parent").join("bar2");
    fs::create_dir_all(&daemon_cwd).unwrap();
    fs::create_dir_all(&sub_cwd).unwrap();
    fs::create_dir_all(&rel_repo).unwrap();
    fs::create_dir_all(&dot_repo).unwrap();
    fs::create_dir_all(&nested_dir).unwrap();
    fs::create_dir_all(&sym_target_repo).unwrap();
    std::os::unix::fs::symlink(&nested_dir, ws.root.join("sym_foo")).unwrap();
    fs::write(rel_repo.join("README.md"), "# rel\n").unwrap();
    fs::write(dot_repo.join("README.md"), "# dot\n").unwrap();
    fs::write(sym_target_repo.join("README.md"), "# bar2\n").unwrap();

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(ws.state_dir())
        .unwrap();

    // Launch daemon explicitly with current_dir == daemon_cwd (different from CLI cwd)
    let mut child = Command::new(BIN)
        .current_dir(&daemon_cwd)
        .arg("--state-dir")
        .arg(ws.state_dir())
        .arg("serve")
        .arg("--memory-dir")
        .arg(ws.memory_dir())
        .arg("--data-dir")
        .arg(ws.data_dir())
        .env_remove("AGENT_MEMORY_DIR")
        .env_remove("MPA_DATA_DIR")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.starts_with("Listening"), "unexpected stderr: {line}");
    let _daemon = DaemonProcess { child: Some(child) };

    // 1. Relative ./my-rel-repo from cli_cwd
    let out1 = Command::new(MPA_PROJECT_BIN)
        .current_dir(&cli_cwd)
        .arg("--state-dir")
        .arg(ws.state_dir())
        .arg("--memory-dir")
        .arg(ws.memory_dir())
        .arg("--data-dir")
        .arg(ws.data_dir())
        .args([
            "--no-auto-launch",
            "--json",
            "new",
            "--name",
            "rel-proj",
            "--location",
            "./my-rel-repo",
        ])
        .env("AGENT_CHANNEL_BIN", BIN)
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "relative ./my-rel-repo failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let j1: Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(
        j1["project"]["location"].as_str().unwrap(),
        fs::canonicalize(&rel_repo).unwrap().display().to_string()
    );

    // 2. Relative "." from dot_repo
    let out2 = Command::new(MPA_PROJECT_BIN)
        .current_dir(&dot_repo)
        .arg("--state-dir")
        .arg(ws.state_dir())
        .arg("--memory-dir")
        .arg(ws.memory_dir())
        .arg("--data-dir")
        .arg(ws.data_dir())
        .args([
            "--no-auto-launch",
            "--json",
            "new",
            "--name",
            "dot-proj",
            "--location",
            ".",
        ])
        .env("AGENT_CHANNEL_BIN", BIN)
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "relative '.' failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let j2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(
        j2["project"]["location"].as_str().unwrap(),
        fs::canonicalize(&dot_repo).unwrap().display().to_string()
    );

    // 2b. Relative ../sym_foo/../bar2 preserves symlink semantics across '..'
    let out2b = Command::new(MPA_PROJECT_BIN)
        .current_dir(&sub_cwd)
        .arg("--state-dir")
        .arg(ws.state_dir())
        .arg("--memory-dir")
        .arg(ws.memory_dir())
        .arg("--data-dir")
        .arg(ws.data_dir())
        .args([
            "--no-auto-launch",
            "--json",
            "new",
            "--name",
            "sym-mid-proj",
            "--location",
            "../sym_foo/../bar2",
        ])
        .env("AGENT_CHANNEL_BIN", BIN)
        .output()
        .unwrap();
    assert!(
        out2b.status.success(),
        "relative ../sym_foo/../bar2 failed: {}",
        String::from_utf8_lossy(&out2b.stderr)
    );
    let j2b: Value = serde_json::from_slice(&out2b.stdout).unwrap();
    assert_eq!(
        j2b["project"]["location"].as_str().unwrap(),
        fs::canonicalize(&sym_target_repo)
            .unwrap()
            .display()
            .to_string()
    );

    // 3. Non-existent relative leaf and non-existent parent fail cleanly without registering
    for (proj_name, bad_loc) in [
        ("missing-leaf-proj", "./no-such-leaf"),
        ("missing-parent-proj", "./no-such-parent/leaf"),
    ] {
        let out_bad = Command::new(MPA_PROJECT_BIN)
            .current_dir(&cli_cwd)
            .arg("--state-dir")
            .arg(ws.state_dir())
            .arg("--memory-dir")
            .arg(ws.memory_dir())
            .arg("--data-dir")
            .arg(ws.data_dir())
            .args([
                "--no-auto-launch",
                "new",
                "--name",
                proj_name,
                "--location",
                bad_loc,
            ])
            .env("AGENT_CHANNEL_BIN", BIN)
            .output()
            .unwrap();
        assert!(!out_bad.status.success(), "expected failure for {bad_loc}");
    }

    let client = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let projs = client.list_projects().await.unwrap();
    assert_eq!(projs.len(), 3);
}

#[tokio::test]
async fn daemon_exec_sock_persistence_heartbeat_fire_guard_and_reconcile() {
    let ws = TempWorkspace::new("daemon-exec-sock");
    let mut daemon =
        HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let http = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();

    let exec_sock = ws.state_dir().join(EXEC_SOCK_FILE);
    assert!(exec_sock.exists());
    let sock_meta = fs::metadata(&exec_sock).unwrap();
    assert_eq!(sock_meta.mode() & 0o777, 0o600);

    http.spawn_orchestrator_agent("1", "ExecAgent")
        .await
        .unwrap();
    let repo = ws.repo_dir("exec-proj");
    http.create_project("exec-proj", &repo, false)
        .await
        .unwrap();
    http.hire_orchestrator_agent(&HireAgentRequest {
        agent_id: "1".into(),
        project_name: "exec-proj".into(),
        harness: HarnessKind::Codex,
        is_leader: false,
        role: "member".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    // Connect credential-free ExecClient to exec.sock
    let exec_client = ExecClient::connect_unix(&exec_sock).await.unwrap();

    // 1. Anonymous (owner_agent_id=None) job runs purely in memory without FK errors
    let anon = exec_client
        .bash_start(BashStartRequest {
            command: "echo anon_ok".into(),
            cwd: Some(repo.clone()),
            timeout_sec: Some(15),
            ..Default::default()
        })
        .await
        .unwrap();
    for _ in 0..100 {
        let st = exec_client.bash_status(&anon.job_id).await.unwrap();
        if st.state != "running" {
            assert_eq!(st.state, "exited");
            assert_eq!(st.exit_code, Some(0));
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 2. Attributed job persists exec_jobs, updates agents.last_heartbeat_ms, and blocks fire_agent
    let before = http.get_orchestrator_agent_status("1").await.unwrap();
    let before_hb = before.agent.last_heartbeat_ms.unwrap_or(0);

    let job = exec_client
        .bash_start(BashStartRequest {
            command: "while true; do echo tick; sleep 1.1; done".into(),
            cwd: Some(repo.clone()),
            timeout_sec: Some(60),
            owner_agent_id: Some("1".into()),
            project_name: Some("exec-proj".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(job.pgid > 1);

    let detail_running = http.get_orchestrator_agent_status("1").await.unwrap();
    let running = detail_running
        .exec_jobs
        .iter()
        .find(|j| j.id == job.job_id)
        .expect("missing persisted exec job");
    assert_eq!(running.status, "running");
    assert_eq!(running.pgid, Some(i64::from(job.pgid)));
    let hb_start = detail_running.agent.last_heartbeat_ms.unwrap_or(0);
    assert!(hb_start >= before_hb && hb_start > 0);

    // Output is throttled, then persisted separately from the Agent heartbeat.
    // A slow initial status request may already have observed several ticks.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail = http.get_orchestrator_agent_status("1").await.unwrap();
            let current = detail
                .exec_jobs
                .iter()
                .find(|j| j.id == job.job_id)
                .expect("running exec job disappeared");
            assert_eq!(current.status, "running");
            let heartbeat = detail.agent.last_heartbeat_ms.unwrap_or(0);
            if current.last_output_ms > running.last_output_ms
                && heartbeat > hb_start
                && heartbeat >= current.last_output_ms
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("timed out waiting for a new output heartbeat on the running job");

    // fire_agent must be blocked while exec_job is running (even with --force)
    let fire_blocked = http.fire_orchestrator_agent("1", true).await.unwrap_err();
    assert!(
        fire_blocked.contains("HTTP 409") && fire_blocked.contains("active_exec_jobs:1"),
        "expected active_exec_jobs busy guard, got: {fire_blocked}"
    );

    // Kill job and verify DB status transitions to killed and fire_agent unblocks
    let killed = exec_client.bash_kill(&job.job_id).await.unwrap();
    assert!(killed.killed);
    assert_eq!(killed.state, "killed");

    for _ in 0..100 {
        if !has_live_pgid_member(job.pgid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!has_live_pgid_member(job.pgid));

    let detail_after = http.get_orchestrator_agent_status("1").await.unwrap();
    let rec = detail_after
        .exec_jobs
        .iter()
        .find(|j| j.id == job.job_id)
        .unwrap();
    assert_eq!(rec.status, "killed");
    assert!(rec.finished_ms.is_some());

    let fired = http.fire_orchestrator_agent("1", true).await.unwrap();
    assert!(fired.fired);

    // 3. Startup stale exec_jobs reconciliation
    drop(exec_client);
    daemon.stop();
    {
        let mut store =
            Store::open(&ws.state_dir().join("mailbox.sqlite3"), 64, BTreeSet::new()).unwrap();
        store
            .execute_control(ControlCommand::UpsertExecJob {
                id: "stale-job-restart".into(),
                owner_agent_id: "1".into(),
                subagent_id: None,
                project_name: Some("exec-proj".into()),
                pgid: Some(999_999),
                pid: Some(999_999),
                command: "sleep 999".into(),
                cwd: repo.display().to_string(),
                timeout_sec: 60,
                log_path: None,
            })
            .unwrap();
    }
    let daemon2 = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let http2 = AdminClient::connect_http(&daemon2.http_url, Some(daemon2.token.clone())).unwrap();
    let detail_reconciled = http2.get_orchestrator_agent_status("1").await.unwrap();
    let stale_rec = detail_reconciled
        .exec_jobs
        .iter()
        .find(|j| j.id == "stale-job-restart")
        .unwrap();
    assert_eq!(stale_rec.status, "killed");
    assert!(stale_rec.finished_ms.is_some());
}

#[tokio::test]
async fn m3_2_git_hub_isolation_grants_apply_and_conflict_abort() {
    let h = InProcessHarness::new("m3-2-grants", 16);
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.spawn_agent("2", "Peer").await.unwrap();

    // Non-git directory gets auto-initialized and bare hub has no external origin remote
    let repo = h._ws.repo_dir("proj-grants");
    let proj =
        h.cp.create_project("proj-grants", &repo, false)
            .await
            .unwrap();
    let hub_origin_check = Command::new("git")
        .arg("-C")
        .arg(&proj.hub_git_path)
        .args(["remote", "get-url", "origin"])
        .output()
        .unwrap();
    assert!(!hub_origin_check.status.success());

    // Dirty ZZZ is rejected without --snapshot and accepted with --snapshot
    let dirty_repo = h._ws.repo_dir("proj-dirty");
    assert!(Command::new("git")
        .arg("-C")
        .arg(&dirty_repo)
        .args(["init"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&dirty_repo)
        .args(["add", "README.md"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&dirty_repo)
        .args([
            "-c",
            "user.name=Init",
            "-c",
            "user.email=init@local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "init",
        ])
        .status()
        .unwrap()
        .success());
    fs::write(dirty_repo.join("untracked.txt"), "dirty\n").unwrap();
    assert_eq!(
        h.cp.create_project("proj-dirty", &dirty_repo, false)
            .await
            .unwrap_err()
            .code(),
        "working tree has uncommitted changes; commit/stash first or pass --snapshot"
    );
    h.cp.create_project("proj-dirty", &dirty_repo, true)
        .await
        .unwrap();

    let hire1 =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-grants".into(),
            harness: HarnessKind::Codex,
            is_leader: true,
            role: "leader".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    let hire2 =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "2".into(),
            project_name: "proj-grants".into(),
            harness: HarnessKind::Dsh,
            is_leader: false,
            role: "worker".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    assert_eq!(hire1.branch_name, "mpa/agent-1");
    assert_eq!(hire2.branch_name, "mpa/agent-2");

    // Agent 1 and Agent 2 commit and push work to hub.git
    fs::write(hire1.workspace_path.join("a1.txt"), "one\n").unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args(["add", "a1.txt"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args([
            "-c",
            "user.name=A1",
            "-c",
            "user.email=a1@local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "a1 feature",
        ])
        .status()
        .unwrap()
        .success());
    h.cp.mpa_git_sync("1", GitSyncAction::Push, None)
        .await
        .unwrap();

    fs::write(hire2.workspace_path.join("a2.txt"), "two\n").unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire2.workspace_path)
        .args(["add", "a2.txt"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire2.workspace_path)
        .args([
            "-c",
            "user.name=A2",
            "-c",
            "user.email=a2@local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "a2 feature",
        ])
        .status()
        .unwrap()
        .success());
    h.cp.mpa_git_sync("2", GitSyncAction::Push, None)
        .await
        .unwrap();

    // 1. Apply without grant must fail with git_grant_required
    let no_grant =
        h.cp.apply_project_branch("proj-grants", "mpa/agent-1")
            .await
            .unwrap_err();
    assert_eq!(no_grant.code(), "git_grant_required");

    // 2. Non-leader cannot call mpa_git_request_merge (either via ControlPlane or channel op)
    let non_leader_err =
        h.cp.mpa_git_request_merge("2", None, "Merge peer 2", true, None)
            .await
            .unwrap_err();
    assert_eq!(non_leader_err.code(), "only_leader_can_ask_human");
    let non_leader_ch = h
        .channel_op(
            "2",
            json!({"op": "mpa_git_request_merge", "summary": "Merge peer 2"}),
        )
        .await;
    assert_eq!(non_leader_ch["ok"], false);
    assert_eq!(non_leader_ch["error"], "only_leader_can_ask_human");

    // 3. Leader requests merge via channel op & ControlPlane, answer with grant-once
    let req_ch = h
        .channel_op(
            "1",
            json!({
                "op": "mpa_git_request_merge",
                "summary": "Apply agent 1 changes",
                "blocking": true,
                "request_id": "merge-req-1",
            }),
        )
        .await;
    assert_eq!(req_ch["ok"], true, "{req_ch}");
    assert_eq!(req_ch["branch"], "mpa/agent-1");
    let qid1 = req_ch["question_id"].as_str().unwrap().to_owned();

    let qs = h.cp.list_questions("proj-grants", None).await.unwrap();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].kind, "git_merge");
    let meta = qs[0].metadata.as_ref().unwrap();
    assert_eq!(meta["operation"], "merge_to_origin");
    assert_eq!(meta["branch"], "mpa/agent-1");
    assert_eq!(meta["blocking"], true);

    h.cp.answer_question(
        "proj-grants",
        &qid1,
        "Approved once",
        Some(("apply".into(), None)),
        None,
    )
    .await
    .unwrap();

    // Refusal must neither consume the grant nor emit a success event.
    let mut events = h.cp.subscribe_events();
    let refused =
        h.cp.apply_project_branch("proj-grants", "mpa/agent-1")
            .await
            .unwrap_err();
    assert_eq!(refused.code(), "git_apply_target_required");
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    assert!(!repo.join("a1.txt").exists());
    assert!(!h.cp.list_git_grants("proj-grants").await.unwrap()[0].used);
    let consumed =
        h.cp.consume_git_grant("proj-grants", "apply", Some("mpa/agent-1"))
            .await
            .unwrap();
    assert_eq!(consumed["grant"]["used"], true);

    let second_err =
        h.cp.apply_project_branch("proj-grants", "mpa/agent-1")
            .await
            .unwrap_err();
    assert_eq!(second_err.code(), "git_grant_required");

    // 4. A branch grant can match the source but cannot specify a destination.
    let req2 =
        h.cp.mpa_git_request_merge("1", Some("mpa/agent-2"), "Apply agent 2", false, None)
            .await
            .unwrap();
    let qid2 = req2["question_id"].as_str().unwrap().to_owned();
    h.cp.answer_question(
        "proj-grants",
        &qid2,
        "Approved branch 2",
        None,
        Some(("merge_to_origin".into(), "mpa/agent-2".into())),
    )
    .await
    .unwrap();

    let mismatch_err =
        h.cp.apply_project_branch("proj-grants", "mpa/agent-1")
            .await
            .unwrap_err();
    assert_eq!(mismatch_err.code(), "git_grant_required");

    let granted =
        h.cp.check_git_grant("proj-grants", "apply", Some("mpa/agent-2"))
            .await
            .unwrap();
    assert_eq!(granted["grant"]["scope"], "branch");
    assert_eq!(
        h.cp.apply_project_branch("proj-grants", "mpa/agent-2")
            .await
            .unwrap_err()
            .code(),
        "git_apply_target_required"
    );
    assert!(!repo.join("a2.txt").exists());

    // The same mutable branch must not authorize a subsequent commit.
    fs::write(hire2.workspace_path.join("a2_v2.txt"), "two-v2\n").unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire2.workspace_path)
        .args(["add", "a2_v2.txt"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire2.workspace_path)
        .args([
            "-c",
            "user.name=A2",
            "-c",
            "user.email=a2@local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "a2 v2",
        ])
        .status()
        .unwrap()
        .success());
    h.cp.mpa_git_sync("2", GitSyncAction::Push, None)
        .await
        .unwrap();
    assert_eq!(
        h.cp.apply_project_branch("proj-grants", "mpa/agent-2")
            .await
            .unwrap_err()
            .code(),
        "git_apply_target_required"
    );
    assert!(!repo.join("a2_v2.txt").exists());

    // 5. A conflicting change must never start a merge in the user's repository.
    fs::write(repo.join("README.md"), "origin conflict edit\n").unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["add", "README.md"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "-c",
            "user.name=Orig",
            "-c",
            "user.email=orig@local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "origin conflict",
        ])
        .status()
        .unwrap()
        .success());

    fs::write(
        hire1.workspace_path.join("README.md"),
        "agent1 conflict edit\n",
    )
    .unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args(["add", "README.md"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args([
            "-c",
            "user.name=A1",
            "-c",
            "user.email=a1@local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "agent1 conflict",
        ])
        .status()
        .unwrap()
        .success());
    h.cp.mpa_git_sync("1", GitSyncAction::Push, None)
        .await
        .unwrap();

    let req_conflict =
        h.cp.mpa_git_request_merge(
            "1",
            Some("mpa/agent-1"),
            "Apply conflicting readme",
            true,
            None,
        )
        .await
        .unwrap();
    let qid_c = req_conflict["question_id"].as_str().unwrap().to_owned();
    h.cp.answer_question(
        "proj-grants",
        &qid_c,
        "Try conflict",
        Some(("merge_to_origin".into(), Some("mpa/agent-1".into()))),
        None,
    )
    .await
    .unwrap();

    let conflict_err =
        h.cp.apply_project_branch("proj-grants", "mpa/agent-1")
            .await
            .unwrap_err();
    assert_eq!(conflict_err.code(), "git_apply_target_required");
    let merge_head_out = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "-q", "--verify", "MERGE_HEAD"])
        .output()
        .unwrap();
    assert!(!merge_head_out.status.success(), "MERGE_HEAD left behind!");
    let porcelain_out = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&porcelain_out.stdout)
            .trim()
            .is_empty(),
        "ZZZ dirty after failed merge"
    );

    // The once grant for mpa/agent-1 must still be unused after failed merge
    let check_after =
        h.cp.check_git_grant("proj-grants", "apply", Some("mpa/agent-1"))
            .await
            .unwrap();
    assert_eq!(check_after["allowed"], true);
    assert_eq!(check_after["grant"]["scope"], "once");
    assert_eq!(check_after["grant"]["used"], false);
}

#[tokio::test]
async fn m3_2_fire_git_guards_and_peer_git_sync() {
    let h = InProcessHarness::new("m3-2-fire-sync", 16);
    let mut rx = h.cp.subscribe_events();

    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.spawn_agent("2", "Peer").await.unwrap();
    let repo = h._ws.repo_dir("proj-sync");
    let proj =
        h.cp.create_project("proj-sync", &repo, false)
            .await
            .unwrap();

    let hire1 =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-sync".into(),
            harness: HarnessKind::Codex,
            is_leader: true,
            role: "leader".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    let hire2 =
        h.cp.hire_agent(HireAgentRequest {
            agent_id: "2".into(),
            project_name: "proj-sync".into(),
            harness: HarnessKind::Pi,
            is_leader: false,
            role: "worker".into(),
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();

    // Dirty worktree blocks fire
    fs::write(hire1.workspace_path.join("wip.txt"), "dirty\n").unwrap();
    let dirty_fire = h.cp.fire_agent("1", false).await.unwrap_err();
    assert!(dirty_fire
        .code()
        .contains("git_workspace_not_clean:dirty=1"));

    // Unpushed commit blocks fire
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args(["add", "wip.txt"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args([
            "-c",
            "user.name=A1",
            "-c",
            "user.email=a1@local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "wip commit",
        ])
        .status()
        .unwrap()
        .success());
    let unpushed_fire = h.cp.fire_agent("1", false).await.unwrap_err();
    assert!(unpushed_fire.code().contains("unpushed=1"));

    // Pushed-but-unmerged commit blocks fire, emits git_synced event
    let pushed =
        h.cp.mpa_git_sync("1", GitSyncAction::Push, None)
            .await
            .unwrap();
    assert!(pushed.updated);
    let mut saw_git_synced = false;
    while let Ok(ev) = rx.try_recv() {
        if ev.kind == "git_synced" && ev.agent_id.as_deref() == Some("1") {
            saw_git_synced = true;
        }
    }
    assert!(saw_git_synced, "expected git_synced event on EventBus");

    let unmerged_fire = h.cp.fire_agent("1", false).await.unwrap_err();
    assert!(unmerged_fire.code().contains("unmerged=1"));

    // Agent 2 inspects status, fetches & merges Agent 1's branch via hub.git
    let st2 = h.cp.mpa_git_status("2").await.unwrap();
    assert!(st2.status.origin_matches_hub);
    assert!(st2.status.hub_branches.iter().any(|b| b == "mpa/agent-1"));

    h.cp.mpa_git_sync("2", GitSyncAction::Fetch, Some("mpa/agent-1"))
        .await
        .unwrap();
    h.cp.mpa_git_sync("2", GitSyncAction::Merge, Some("mpa/agent-1"))
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(hire2.workspace_path.join("wip.txt")).unwrap(),
        "dirty\n"
    );

    // Once mpa/agent-1 is merged into hub.git's default HEAD branch, Agent 1 fire without --force succeeds!
    let hub_head_out = Command::new("git")
        .arg("-C")
        .arg(&proj.hub_git_path)
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .unwrap();
    let hub_head = String::from_utf8_lossy(&hub_head_out.stdout)
        .trim()
        .to_owned();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire1.workspace_path)
        .args(["push", "origin", &format!("mpa/agent-1:{hub_head}")])
        .status()
        .unwrap()
        .success());
    let fired1 = h.cp.fire_agent("1", false).await.unwrap();
    assert!(fired1.fired);

    // Tampered external origin on Agent 2 blocks mpa_git_sync and non-forced fire
    let evil = h._ws.root.join("evil.git");
    assert!(Command::new("git")
        .args(["init", "--bare", evil.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&hire2.workspace_path)
        .args(["remote", "set-url", "origin", evil.to_str().unwrap()])
        .status()
        .unwrap()
        .success());
    let sync_err =
        h.cp.mpa_git_sync("2", GitSyncAction::Fetch, None)
            .await
            .unwrap_err();
    assert!(sync_err.to_string().contains("origin_remote_mismatch"));
    let fire2_err = h.cp.fire_agent("2", false).await.unwrap_err();
    assert!(fire2_err.to_string().contains("origin_remote_mismatch"));

    // --force bypasses git safety guard
    let fired2 = h.cp.fire_agent("2", true).await.unwrap();
    assert!(fired2.fired);
}

#[tokio::test]
async fn m3_2_tier2_switch_unhired_missing_binary_and_aborted_send() {
    use std::os::unix::fs::PermissionsExt;

    let ws = TempWorkspace::new("t2-fixes");
    let isolated_bin = ws.root.join("isolated-bin");
    fs::create_dir_all(&isolated_bin).unwrap();
    // Only `codex` is executable; `agy` is a dangling symlink; `dsh`/`pi` are absent.
    let codex_bin = isolated_bin.join("codex");
    fs::write(&codex_bin, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&codex_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&codex_bin, perms).unwrap();
    std::os::unix::fs::symlink("/nonexistent/missing-agy", isolated_bin.join("agy")).unwrap();

    let isolated_path = std::env::join_paths([
        isolated_bin,
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ])
    .unwrap();

    let daemon = HttpDaemonProcess::spawn_serve_with_path(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(isolated_path.as_os_str()),
    );
    let http = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();

    // 1. T2-F17-03: switch on unhired agent fails cleanly without mutating harness
    let sp1 = http
        .spawn_orchestrator_agent("1", "SwitchTarget")
        .await
        .unwrap();
    let unhired_err = http
        .switch_orchestrator_agent("1", Some(HarnessKind::Codex), None, None)
        .await
        .unwrap_err();
    assert!(
        unhired_err.contains("HTTP 409") && unhired_err.contains("agent_not_hired"),
        "got: {unhired_err}"
    );
    let agent_after_unhired = http.get_orchestrator_agent_status("1").await.unwrap();
    assert_eq!(agent_after_unhired.agent.harness, None);
    assert_eq!(agent_after_unhired.agent.project_name, None);

    // Hire agent 1 with codex, seed MemOS and a git commit in worktree
    let repo = ws.repo_dir("proj-t2");
    http.create_project("proj-t2", &repo, false).await.unwrap();
    let hired = http
        .hire_orchestrator_agent(&HireAgentRequest {
            agent_id: "1".into(),
            project_name: "proj-t2".into(),
            harness: HarnessKind::Codex,
            is_leader: true,
            role: "leader".into(),
            model: Some("gpt-5".into()),
            sub_model: None,
        })
        .await
        .unwrap();

    let creds1: Value =
        serde_json::from_str(&fs::read_to_string(&sp1.credentials_path).unwrap()).unwrap();
    let tok1 = creds1["token"].as_str().unwrap();
    let mem_add = channel_call(
        &ws.state_dir().join("channel.sock"),
        "1",
        tok1,
        json!({
            "op": "memory_add",
            "tier": "L2",
            "title": "switch_keep",
            "content": "preserve_memos_marker",
        }),
    );
    assert_eq!(mem_add["ok"], true, "{mem_add}");
    fs::write(hired.workspace_path.join("keep.txt"), "worktree_intact\n").unwrap();

    // 2. T2-F17-05: switch to missing (`pi`) or dangling symlink (`agy`) fails & preserves DB/MemOS/worktree
    for bad_harness in [HarnessKind::Pi, HarnessKind::Agy] {
        let bad_sw = http
            .switch_orchestrator_agent("1", Some(bad_harness), Some(Some("new-m".into())), None)
            .await
            .unwrap_err();
        assert!(
            bad_sw.contains("HTTP 400") && bad_sw.contains("missing_harness_binary"),
            "expected missing_harness_binary 400 for {bad_harness:?}, got: {bad_sw}"
        );
        let st = http.get_orchestrator_agent_status("1").await.unwrap();
        assert_eq!(st.agent.harness.as_deref(), Some("codex"));
        assert_eq!(st.agent.model.as_deref(), Some("gpt-5"));
        assert_eq!(
            fs::read_to_string(hired.workspace_path.join("keep.txt")).unwrap(),
            "worktree_intact\n"
        );
        let mem_search = channel_call(
            &ws.state_dir().join("channel.sock"),
            "1",
            tok1,
            json!({
                "op": "memory_search",
                "query": "preserve_memos_marker",
                "limit": 5,
            }),
        );
        assert_eq!(mem_search["ok"], true, "{mem_search}");
        assert!(
            mem_search.to_string().contains("preserve_memos_marker"),
            "MemOS entry lost: {mem_search}"
        );
    }

    // Model-only switch (harness = None) succeeds
    let model_only = http
        .switch_orchestrator_agent("1", None, Some(Some("o3".into())), None)
        .await
        .unwrap();
    assert_eq!(model_only.harness.as_deref(), Some("codex"));
    assert_eq!(model_only.model.as_deref(), Some("o3"));

    // 3. T2-F08-05: restart & logs on unknown ID "999" return 404
    let rst_404 = http.restart_orchestrator_agent("999").await.unwrap_err();
    assert!(rst_404.contains("HTTP 404"), "got: {rst_404}");
    let log_404 = http
        .get_orchestrator_agent_logs("999", 20)
        .await
        .unwrap_err();
    assert!(log_404.contains("HTTP 404"), "got: {log_404}");

    // 4. T2-F17-04: send_human_message on aborted project returns 409 project_aborted
    let aborted = http.abort_project("proj-t2").await.unwrap();
    assert_eq!(aborted.status, "aborted");
    let send_aborted = http
        .send_project_message("proj-t2", Some("req-after-abort"), json!({"text": "hello"}))
        .await
        .unwrap_err();
    assert!(
        send_aborted.contains("HTTP 409") && send_aborted.contains("project_aborted"),
        "got: {send_aborted}"
    );
}

#[tokio::test]
async fn non_leader_peer_cannot_consume_leader_git_grant() {
    let h = InProcessHarness::new("g2-git-consume-auth", 16);
    let repo = h._ws.repo_dir("repo-g2");
    h.cp.create_project("p1", &repo, true).await.unwrap();
    h.cp.spawn_agent("1", "Leader").await.unwrap();
    h.cp.spawn_agent("2", "Peer").await.unwrap();
    h.cp.hire_agent(HireAgentRequest {
        agent_id: "1".into(),
        project_name: "p1".into(),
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
        project_name: "p1".into(),
        harness: HarnessKind::Codex,
        is_leader: false,
        role: "peer".into(),
        model: None,
        sub_model: None,
    })
    .await
    .unwrap();

    h.cp.create_git_grant(
        "g1",
        "p1",
        "once",
        Some("mpa/agent-1"),
        "merge_to_origin",
        None,
    )
    .await
    .unwrap();

    // Non-leader peer "2" MUST be rejected when trying to consume Leader's once grant
    let peer_consume = h
        .channel_op(
            "2",
            json!({
                "op": "mpa_git_consume",
                "operation": "merge_to_origin",
                "branch": "mpa/agent-1",
            }),
        )
        .await;
    assert_eq!(peer_consume["ok"], false, "{peer_consume}");
    assert_eq!(
        peer_consume["error"], "only_leader_can_consume_git_grant",
        "{peer_consume}"
    );

    // Leader's once grant MUST still be intact and unused
    let leader_check = h
        .channel_op(
            "1",
            json!({
                "op": "mpa_git_check",
                "operation": "merge_to_origin",
                "branch": "mpa/agent-1",
            }),
        )
        .await;
    assert_eq!(leader_check["ok"], true, "{leader_check}");
    assert_eq!(leader_check["allowed"], true, "{leader_check}");
    assert_eq!(leader_check["grant"]["used"], false, "{leader_check}");

    // Leader CAN consume the grant
    let leader_consume = h
        .channel_op(
            "1",
            json!({
                "op": "mpa_git_consume",
                "operation": "merge_to_origin",
                "branch": "mpa/agent-1",
            }),
        )
        .await;
    assert_eq!(leader_consume["ok"], true, "{leader_consume}");
    assert_eq!(leader_consume["consumed"], true, "{leader_consume}");
    assert_eq!(leader_consume["grant"]["used"], true, "{leader_consume}");
}

#[tokio::test]
async fn legacy_apply_rejects_switched_checkout_without_touching_user_state() {
    let h = InProcessHarness::new("apply-target", 16);
    let repo = h._ws.repo_dir("app");
    let git = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@local",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&repo, &["init", "-b", "develop"]);
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-m", "base"]);
    git(&repo, &["remote", "add", "origin", "../external.git"]);
    let project = h.cp.create_project("app", &repo, false).await.unwrap();
    let hub = Path::new(&project.hub_git_path);
    let branch = "mpa/delivery";
    let publish = |label: &str| {
        let parent = git(hub, &["rev-parse", branch]);
        let commit = git(
            hub,
            &["commit-tree", "HEAD^{tree}", "-p", &parent, "-m", label],
        );
        git(
            hub,
            &["update-ref", "refs/heads/mpa/delivery", &commit, &parent],
        );
        commit
    };
    git(hub, &["branch", branch, "develop"]);
    let approved = publish("A");
    h.cp.create_git_grant("grant-A", "app", "once", Some(branch), "apply", None)
        .await
        .unwrap();

    git(&repo, &["checkout", "-b", "unrelated"]);
    fs::write(repo.join(".git/FETCH_HEAD"), "user fetch\n").unwrap();
    let snapshot = || {
        let mut state = BTreeMap::new();
        for file in [
            ".git/HEAD",
            ".git/config",
            ".git/index",
            ".git/FETCH_HEAD",
            ".git/MERGE_HEAD",
            "README.md",
            "notes",
        ] {
            state.insert(file, fs::read(repo.join(file)).ok());
        }
        state.insert("refs", Some(git(&repo, &["for-each-ref"]).into_bytes()));
        state
    };
    for case in [
        "switched",
        "dirty",
        "advanced-source",
        "advanced-target",
        "detached",
        "replaced",
    ] {
        match case {
            "switched" => {}
            "dirty" => {
                fs::write(repo.join("README.md"), "staged").unwrap();
                git(&repo, &["add", "README.md"]);
                fs::write(repo.join("README.md"), "unstaged").unwrap();
                fs::write(repo.join("notes"), "untracked").unwrap();
            }
            "advanced-source" => {
                git(&repo, &["add", "notes"]);
                git(&repo, &["commit", "-am", "user edits"]);
                git(&repo, &["checkout", "develop"]);
                assert_ne!(publish("B"), approved);
            }
            "advanced-target" => {
                git(hub, &["update-ref", "refs/heads/mpa/delivery", &approved]);
                git(&repo, &["commit", "--allow-empty", "-m", "advance develop"]);
            }
            "detached" => {
                git(&repo, &["checkout", "--detach", "HEAD"]);
            }
            "replaced" => {
                fs::rename(&repo, repo.with_extension("old")).unwrap();
                fs::create_dir(&repo).unwrap();
                git(&repo, &["init", "-b", "develop"]);
                git(&repo, &["commit", "--allow-empty", "-m", "replacement"]);
            }
            _ => unreachable!(),
        }
        let before = snapshot();
        let result = h.cp.apply_project_branch("app", branch).await;
        assert_eq!(snapshot(), before, "unexpected write in {case}");
        assert_eq!(
            result.unwrap_err().code(),
            "git_apply_target_required",
            "{case}"
        );
        assert!(!h.cp.list_git_grants("app").await.unwrap()[0].used);
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    h.jobs
        .send(WorkerJob {
            kind: WorkerOp::Control(ControlCommand::RevokeGitGrant {
                project_name: "app".into(),
                grant_id: "grant-A".into(),
            }),
            response: tx,
        })
        .await
        .unwrap();
    assert!(matches!(rx.await.unwrap(), WorkerReply::Control(Ok(_))));
    let before = snapshot();
    assert_eq!(
        h.cp.apply_project_branch("app", branch)
            .await
            .unwrap_err()
            .code(),
        "git_grant_required"
    );
    h.cp.create_git_grant("grant-B", "app", "once", Some(branch), "apply", None)
        .await
        .unwrap();
    h.cp.delete_project("app", false).await.unwrap();
    h.cp.create_project("app", &repo, false).await.unwrap();
    assert!(h.cp.list_git_grants("app").await.unwrap().is_empty());
    assert_eq!(
        h.cp.apply_project_branch("app", branch)
            .await
            .unwrap_err()
            .code(),
        "git_grant_required"
    );
    assert_eq!(snapshot(), before);
}

#[tokio::test]
async fn legacy_apply_client_never_posts_to_an_old_daemon() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let client = AdminClient::connect_http(&endpoint, None).unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        client.apply_project_branch("app", "mpa/agent-1"),
    )
    .await
    .unwrap();
    assert!(result.unwrap_err().contains("git_apply_target_required"));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn closed_log_pipe_does_not_kill_the_database_worker_on_storage_errors() {
    let ws = TempWorkspace::new("log-pipe");
    // The launcher reads the startup line and closes the stderr pipe.
    let path = create_stub_harness_bin_dir(&ws.root, &["codex"]);
    let _daemon = HttpDaemonProcess::spawn_serve_with_path(
        &ws.state_dir(),
        &ws.memory_dir(),
        &ws.data_dir(),
        Some(path.as_os_str()),
    );
    let admin = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let db = rusqlite::Connection::open(ws.state_dir().join("mailbox.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER deny_agent BEFORE INSERT ON agents
        BEGIN SELECT RAISE(ABORT,'storage_fixture_denied_agent'); END;",
    )
    .unwrap();
    let err = admin
        .spawn_orchestrator_agent("801", "sender")
        .await
        .unwrap_err();
    assert!(err.contains("storage_fixture_denied_agent"), "{err}");
    db.execute_batch("DROP TRIGGER deny_agent").unwrap();
    assert!(admin.list_orchestrator_agents().await.unwrap().is_empty());
    let sender = admin
        .spawn_orchestrator_agent("801", "sender")
        .await
        .unwrap();
    admin
        .spawn_orchestrator_agent("802", "receiver")
        .await
        .unwrap();
    admin
        .create_project("recover", &ws.repo_dir("recover"), false)
        .await
        .unwrap();
    for (id, leader) in [("801", true), ("802", false)] {
        admin
            .hire_orchestrator_agent(&HireAgentRequest {
                agent_id: id.into(),
                project_name: "recover".into(),
                harness: HarnessKind::Codex,
                is_leader: leader,
                role: "tester".into(),
                model: None,
                sub_model: None,
            })
            .await
            .unwrap();
    }
    let credentials: Value =
        serde_json::from_slice(&fs::read(sender.credentials_path).unwrap()).unwrap();
    let send = || {
        channel_call(
            &ws.state_dir().join("channel.sock"),
            "801",
            credentials["token"].as_str().unwrap(),
            json!({"op":"send","to":"802","request_id":"recover","payload":"once"}),
        )
    };
    db.execute_batch(
        "CREATE TRIGGER deny_message BEFORE INSERT ON submissions
        BEGIN SELECT RAISE(ABORT,'storage_fixture_denied_message'); END;",
    )
    .unwrap();
    assert_eq!(send()["error"], "storage_error");
    db.execute_batch("DROP TRIGGER deny_message").unwrap();
    let sent = send();
    assert_eq!(sent["ok"], true, "{sent}");
    assert_eq!(sent["submission_id"], send()["submission_id"]);
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM submissions WHERE request_id='recover'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn secretary_delegates_a_single_goal_without_manager_or_user_credentials() {
    let ws = TempWorkspace::new("secretary");
    let root = ws.repo_dir("app");
    for args in [
        &["init", "-q"][..],
        &["add", "README.md"],
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "initial",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(&root)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let start =
        || HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let daemon = start();
    let client = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    let status = client.secretary(json!({"action":"status"})).await.unwrap();
    let id = status["agent_id"].as_str().unwrap();
    assert!(id.parse::<u64>().unwrap() > 0);
    assert!(client.spawn_orchestrator_agent(id, "dup").await.is_err());
    assert!(client.list_orchestrator_agents().await.unwrap().is_empty());
    assert!(client.director(json!({"action":"manager"})).await.unwrap()["agent"].is_null());
    for id in ["1", "2"] {
        client.spawn_orchestrator_agent(id, "member").await.unwrap();
    }
    let address = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();
    let policy = json!({"roots":{"app":root},"team":[{"agent":"1","harness":"codex"},{"agent":"2","harness":"pi"}],
        "allow":["import","team","create","move","answer","rework","automatic"]});
    let setup = json!({"action":"configure","version":0,"policy":policy});
    assert!(address.secretary(setup.clone()).await.is_err());
    let configured = client.secretary(setup.clone()).await.unwrap();
    assert_eq!(configured["version"], 1);
    assert!(client.secretary(setup).await.is_err());
    let request = json!({"action":"delegate","project":"app","request_id":"goal-1","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true},"text":"o1"});
    let (first, second) = tokio::join!(
        client.secretary(request.clone()),
        client.secretary(request.clone())
    );
    let first = first.unwrap();
    assert_eq!(first, second.unwrap());
    assert_eq!(first["status"], "confirm");
    assert_eq!(first["personnel_changes"][0]["agent"], "1");
    assert_eq!(first["personnel_changes"][1]["agent"], "2");
    let first=client.secretary(json!({"action":"confirm","approve":true,"operation_id":first["operation_id"],"version":first["version"]})).await.unwrap();
    assert_eq!(first["status"], "done", "{first}");
    assert_eq!(first["steps"].as_array().unwrap().len(), 3);
    assert!(first["order_id"].as_str().unwrap().starts_with("WO-"));
    assert_eq!(first["agent_id"], id);
    assert_eq!(first["instance"].as_str().unwrap().len(), 32);
    let project = client.work("app", json!({"action":"list"})).await.unwrap();
    assert_eq!(project["instance"], first["instance"]);
    assert_eq!(project["leader"], "1");
    assert_eq!(project["automatic"], false);
    assert_eq!(project["orders"][0]["outcome"], "o1");
    assert!(client
        .secretary(json!({"action":"delegate","project":"app","request_id":"goal-1","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true},"text":"o2"}))
        .await
        .is_err());
    assert!(client
        .secretary(
            json!({"action":"delegate","project":"app","request_id":"forge","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true},"text":"o1","source":"report"})
        )
        .await
        .is_err());
    let progress = client
        .secretary(json!({"action":"delegate","project":"app","request_id":"read","expected_policy_version":1,"operation":{"kind":"query"}}))
        .await
        .unwrap();
    assert_eq!(progress["board"]["orders"].as_array().unwrap().len(), 1);
    let more = client
        .secretary(
            json!({"action":"delegate","project":"app","request_id":"goal-2","expected_policy_version":1,"operation":{"kind":"create","work_kind":"change","takeover":true},"text":"o2"}),
        )
        .await
        .unwrap();
    assert_eq!(more["steps"].as_array().unwrap().len(), 1);
    let b = client.work("app", json!({"action":"list"})).await.unwrap();
    let ambiguous = client
        .secretary(
            json!({"action":"delegate","project":"app","request_id":"amb","expected_policy_version":1,"operation":{"kind":"move","position":1,"board_version":b["version"]}}),
        )
        .await
        .unwrap();
    assert_eq!(ambiguous["status"], "clarify");
    assert_eq!(ambiguous["choices"].as_array().unwrap().len(), 2);
    let auto = client
        .secretary(json!({"action":"delegate","project":"app","request_id":"auto","expected_policy_version":1,"operation":{"kind":"automatic","on":true,"expected_version":b["version"]}}))
        .await
        .unwrap();
    assert_eq!(auto["status"], "confirm");
    let shared = json!({"action":"confirm","project":"app","operation_id":auto["operation_id"],"version":auto["version"],"approve":true});
    assert!(client.conversation(request.clone()).await.is_err());
    assert!(client.conversation(shared).await.is_err());
    let summary = auto["summary"].as_str().unwrap();
    for scope in [
        "只恢复 app 的自动执行",
        "保留单项暂缓",
        "不授予额外的外部写入权限",
    ] {
        assert!(summary.contains(scope), "{auto}");
    }
    assert!(!summary.contains("费用"));
    assert_eq!(
        client.work("app", json!({"action":"list"})).await.unwrap()["automatic"],
        false
    );
    client
        .secretary(json!({"action":"configure","version":1,"policy":{}}))
        .await
        .unwrap();
    assert!(client.secretary(json!({"action":"confirm","operation_id":auto["operation_id"],"version":auto["version"],"approve":true})).await.is_err());
    drop(daemon);
    let _daemon = start();
    assert_eq!(
        client.secretary(json!({"action":"status"})).await.unwrap()["agent_id"],
        id
    );
    assert_eq!(
        client
            .secretary(json!({"action":"receipt","request_id":"goal-1"}))
            .await
            .unwrap(),
        first
    );
    assert_eq!(client.secretary(request).await.unwrap(), first);
    let after = client.work("app", json!({"action":"list"})).await.unwrap();
    assert_eq!(after["orders"].as_array().unwrap().len(), 2);
    assert_eq!(after["automatic"], false);
}

#[path = "control_plane/conversation.rs"]
mod conversation;

#[path = "control_plane/wait_race.rs"]
mod wait_race;

#[path = "control_plane/snapshots.rs"]
mod snapshots;

#[path = "control_plane/snapshot_import.rs"]
mod snapshot_import;

#[tokio::test]
async fn local_names_are_unambiguous_replayable_and_bound_to_the_agent_incarnation() {
    let ws = TempWorkspace::new("display");
    let daemon = HttpDaemonProcess::spawn_serve(&ws.state_dir(), &ws.memory_dir(), &ws.data_dir());
    let http = AdminClient::connect_http(&daemon.http_url, Some(daemon.token.clone())).unwrap();
    let local = AdminClient::connect_unix(ws.state_dir().join(ADMIN_SOCK_FILE));
    assert!(http
        .people(json!({"action":"list"}))
        .await
        .unwrap_err()
        .contains("people_local_only"));
    let list = local.people(json!({"action":"list"})).await.unwrap();
    assert_eq!(list["people"][0]["role"], "secretary");
    assert!(http
        .people(json!({"action":"availability"}))
        .await
        .unwrap_err()
        .contains("people_local_only"));
    assert!(list["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("people.availability.v1")));
    let first = local
        .people(json!({"action":"availability"}))
        .await
        .unwrap();
    assert_eq!(first["people"][0]["reason"], "reserved_secretary");
    assert_eq!(first["candidates"], json!([]));
    let cli = std::process::Command::new(MPA_AGENT_BIN)
        .arg("--state-dir")
        .arg(ws.state_dir())
        .args(["--no-auto-launch", "--json", "availability"])
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let content: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(content["observation"], first["observation"]);
    assert_eq!(content["people"], first["people"]);
    for (id, label) in [("10", "Testan Carter"), ("11", "Testan Brook")] {
        let agent = local
            .spawn_orchestrator_agent(id, label)
            .await
            .unwrap()
            .agent;
        assert_eq!(agent.display_name, label);
    }
    let ambiguous = local
        .people(json!({"action":"resolve","query":"TESTAN"}))
        .await
        .unwrap();
    assert_eq!(ambiguous["ambiguous"], true);
    assert_eq!(ambiguous["people"].as_array().unwrap().len(), 2);
    let exact = local
        .people(json!({"action":"resolve","query":"testan   carter"}))
        .await
        .unwrap();
    assert_eq!(exact["people"][0]["id"], "10");
    assert!(local
        .people(json!({"action":"preview_rename","id":"10","display_name":"x\ny"}))
        .await
        .is_err());
    let mut apply = local
        .people(json!({"action":"preview_rename","id":"10","display_name":"Sophia Reed"}))
        .await
        .unwrap()["apply"]
        .take();
    apply["request_id"] = "rename-once".into();
    let reply = local.people(apply.clone()).await.unwrap();
    assert_eq!(reply["person"]["revision"], 2);
    assert_eq!(reply, local.people(apply.clone()).await.unwrap());
    let mut stale = apply.clone();
    stale["display_name"] = "Another".into();
    assert!(local
        .people(stale.clone())
        .await
        .unwrap_err()
        .contains("request_id_conflict"));
    stale["request_id"] = "stale".into();
    assert!(local
        .people(stale.clone())
        .await
        .unwrap_err()
        .contains("stale_person_revision"));
    let agents = local.list_orchestrator_agents().await.unwrap();
    assert_eq!(agents[0].name, "Testan Carter");
    assert_eq!(agents[0].display_name, "Sophia Reed");
    local.kill_orchestrator_agent("10", "10").await.unwrap();
    let other = local
        .spawn_orchestrator_agent("10", "Testan Carter")
        .await
        .unwrap();
    assert_ne!(other.agent.identity, agents[0].identity);
    for request in [stale, apply] {
        assert!(local
            .people(request)
            .await
            .unwrap_err()
            .contains("stale_person_identity"));
    }
}

#[tokio::test]
async fn v09_unassigned_resident_cannot_publish_or_merge_into_a_scoped_project() {
    use agent_channel::store::WorkCommand;
    let h = InProcessHarness::new("resident-hub", 16);
    let name = "resident-project";
    let repo = h._ws.repo_dir(name);
    let project = h.cp.create_project(name, &repo, false).await.unwrap();
    for (agent, leader) in [("1", true), ("2", false)] {
        h.cp.spawn_agent(agent, &format!("member-{agent}"))
            .await
            .unwrap();
        h.cp.hire_agent(HireAgentRequest {
            agent_id: agent.into(),
            project_name: name.into(),
            harness: HarnessKind::Codex,
            is_leader: leader,
            role: if leader {
                "leader".into()
            } else {
                "worker".into()
            },
            model: None,
            sub_model: None,
        })
        .await
        .unwrap();
    }
    let initial =
        h.cp.mpa_git_sync("2", GitSyncAction::Push, None)
            .await
            .unwrap();
    let peer = h.cp.mpa_git_status("2").await.unwrap();
    let git = |repo: &Path, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@local",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let hub_head = || {
        git(
            Path::new(&project.hub_git_path),
            &["rev-parse", &peer.assigned_branch],
        )
    };
    let before = hub_head();
    assert_eq!(initial.head_sha.as_deref(), Some(before.as_str()));
    let user = |request| WorkCommand::User {
        project: name.into(),
        request,
    };
    let board = h.cp.work(user(json!({"action":"list"}))).await.unwrap();
    h.cp.work(user(
        json!({"action":"create","work_kind":"read_only","outcome":"o","scope":"s","acceptance":"a",
        "dispatch_intent":"execute","version":board["version"],"request_id":"r1"}),
    ))
    .await
    .unwrap();
    let ws = Path::new(&peer.workspace_path);
    fs::write(ws.join("unassigned"), b"change").unwrap();
    git(ws, &["add", "unassigned"]);
    git(ws, &["commit", "-m", "fixture"]);
    let candidate = git(ws, &["rev-parse", "HEAD"]);
    assert_ne!(candidate, before);
    for (action, branch, reason) in [
        (GitSyncAction::Push, None, "read_only_assignment"),
        (
            GitSyncAction::Push,
            Some("mpa/agent-1"),
            "order_branch_only",
        ),
        (
            GitSyncAction::Merge,
            Some("mpa/agent-1"),
            "order_branch_only",
        ),
    ] {
        let denied = h.cp.mpa_git_sync("2", action, branch).await.unwrap_err();
        assert_eq!(denied.code(), reason);
    }
    h.cp.mpa_git_sync("2", GitSyncAction::Fetch, None)
        .await
        .unwrap();
    assert_eq!(hub_head(), before);
    assert_eq!(git(ws, &["rev-parse", "HEAD"]), candidate);
    assert_eq!(fs::read(ws.join("unassigned")).unwrap(), b"change");
}
