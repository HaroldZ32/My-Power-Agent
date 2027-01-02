mod mcp;

use agent_channel::admin::{
    load_or_create_admin_token, prepare_admin_unix_listener, serve_http, serve_http_with_control,
    serve_unix, serve_unix_with_control, ADMIN_TOKEN_FILE,
};
use agent_channel::control_plane::{
    ControlPlaneHandle, EventBus, Events, Roster, TokenDigest, WorkerJob, WorkerOp, WorkerReply,
};
use agent_channel::memory::service::{is_memory_op, MemoryService};
use agent_channel::orchestrator::exec::{
    prepare_exec_unix_listener, serve_exec_connection, ControlPlaneExecHook, ExecManager,
};
use agent_channel::orchestrator::{GitSyncAction, OrchestratorState};
use agent_channel::storage::{StorageGuard, FORMAT};
use agent_channel::store::{sha256_bytes, ControlCommand, Error, HomeViews, Store, Wake};
use agent_channel::tui::{run_tui, TuiOptions};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::os::unix::net::UnixStream as BlockingStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, watch, Semaphore};

const FRAME: usize = 64 * 1024;
const MAX_CLIENTS: usize = 2048;

type RawRoster = BTreeMap<String, String>;
type MainResult<T> = Result<T, Box<dyn std::error::Error>>;

fn failure(code: &str) -> Value {
    json!({"ok":false, "error":code})
}

fn success(mut value: Value) -> Value {
    value["ok"] = true.into();
    value
}

fn wake_targets(events: &Events, bus: &EventBus, kind: Wake, targets: &[String]) {
    if kind == Wake::Direct {
        bus.direct_changed(targets);
    }
    if let Ok(guard) = events.read() {
        for target in targets {
            if let Some(watches) = guard.get(target) {
                watches[kind as usize].send_replace(());
            }
        }
    }
}

fn worker(
    mut store: Store,
    mut views: HomeViews,
    mut jobs: mpsc::Receiver<WorkerJob>,
    events: Events,
    event_bus: EventBus,
) {
    while let Some(job) = jobs.blocking_recv() {
        let home = matches!(&job.kind, WorkerOp::Control(cmd) if HomeViews::document(cmd));
        let advancing = matches!(
            &job.kind,
            WorkerOp::Control(ControlCommand::AdvanceAssignment)
        );
        let mut reply = match job.kind {
            WorkerOp::Channel { agent, request } => {
                match store.execute_with_events(&agent, &request) {
                    Ok((result, notification, store_events)) => {
                        if let Some((kind, targets)) = notification {
                            wake_targets(&events, &event_bus, kind, &targets);
                        }
                        for ev in store_events {
                            event_bus.dispatch_store_event(ev);
                        }
                        WorkerReply::Channel(success(result))
                    }
                    Err(Error::Request(code) | Error::Conflict(code) | Error::NotFound(code)) => {
                        WorkerReply::Channel(failure(&code))
                    }
                    Err(Error::Storage(error)) => {
                        // A launcher may close its pipe after reading the startup line.
                        // Logging must never terminate the shared database worker.
                        let _ = writeln!(io::stderr().lock(), "mailbox storage error: {error}");
                        WorkerReply::Channel(failure("storage_error"))
                    }
                }
            }
            WorkerOp::Control(cmd) => match store.execute_control(cmd) {
                Ok(outcome) => {
                    if let Some((kind, targets)) = outcome.wake {
                        wake_targets(&events, &event_bus, kind, &targets);
                    }
                    for ev in outcome.events {
                        event_bus.dispatch_store_event(ev);
                    }
                    WorkerReply::Control(Ok(outcome.value))
                }
                Err(err) => {
                    if matches!(err, Error::Storage(_)) {
                        let _ = writeln!(io::stderr().lock(), "control plane storage error: {err}");
                    }
                    WorkerReply::Control(Err(err))
                }
            },
        };
        // Still on the serial worker. The response may be delayed or
        // dropped after this point without changing its read position.
        let document = match &mut reply {
            WorkerReply::Control(Ok(value)) if home => Some(value),
            _ => None,
        };
        if views.take_assignment_wake() && !advancing {
            event_bus.wake_assignments();
        }
        match views.take_adoption_wakes(&store) {
            Ok(ids) => event_bus.wake_adoptions(ids),
            Err(_) => {
                // Bounded local waits always reread the ledger at timeout.
                let _ = writeln!(io::stderr().lock(), "could not resolve adoption updates");
            }
        }
        if let Some(stamp) = views.finish(document) {
            event_bus.invalidate_home(stamp);
        }
        let _ = job.response.send(reply);
    }
}

struct Channel {
    roster: Roster,
    events: Events,
    jobs: mpsc::Sender<WorkerJob>,
    memory: MemoryService,
    control: ControlPlaneHandle,
}

fn control_error_value(err: agent_channel::control_plane::ControlError) -> Value {
    json!({
        "ok": false,
        "error": err.code(),
        "message": err.to_string(),
    })
}

fn optional_str_arg<'a>(request: &'a Value, key: &str) -> Result<Option<&'a str>, &'static str> {
    match request.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err("invalid_argument"),
    }
}

fn optional_positive_usize_arg(request: &Value, key: &str) -> Result<Option<usize>, &'static str> {
    match request.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let Some(n) = v.as_u64() else {
                return Err("invalid_argument");
            };
            if n == 0 {
                return Err("invalid_argument");
            }
            usize::try_from(n).map(Some).map_err(|_| "invalid_argument")
        }
    }
}

impl Channel {
    async fn request(
        &self,
        request: Value,
        receipt: &mut Option<agent_channel::secretary::ServiceReceipt>,
    ) -> Value {
        let Some(agent) = request["agent_id"].as_str() else {
            return failure("unauthorized");
        };
        let Some(token) = request["token"].as_str() else {
            return failure("unauthorized");
        };
        let provided_digest = sha256_bytes(token);
        let authorized = match self.roster.read() {
            Ok(guard) => guard
                .get(agent)
                .is_some_and(|expected| bool::from(expected.ct_eq(&provided_digest))),
            Err(_) => return failure("storage_error"),
        };
        if !authorized {
            if let Some(mut response) = self
                .control
                .scoped_run_call(agent, &provided_digest, &request)
                .await
            {
                if response["ok"] != false {
                    response["ok"] = json!(true);
                }
                return response;
            }
        }
        // An already claimed Run keeps only its existing scoped capability
        // until it returns its evidence. Resident clients may not start work.
        if self.memory.draining() {
            return failure("maintenance_active");
        }
        if !authorized {
            if let Some(mut response) = self
                .control
                .scoped_service_call(agent, &provided_digest, &request, receipt)
                .await
            {
                if response["ok"] != false {
                    response["ok"] = json!(true);
                }
                return response;
            }
        }
        if !authorized {
            return failure("unauthorized");
        }
        if let Some(op) = request["op"].as_str() {
            if is_memory_op(op) {
                return match self.memory.execute_agent_op(agent, &request).await {
                    Ok(result) => success(result),
                    Err(err) => json!({
                        "ok": false,
                        "error": err.code(),
                        "message": err.to_string(),
                    }),
                };
            }
            match op {
                "mpa_git_status" => {
                    return match self.control.mpa_git_status(agent).await {
                        Ok(report) => match serde_json::to_value(report) {
                            Ok(val) => success(val),
                            Err(_) => failure("storage_error"),
                        },
                        Err(err) => control_error_value(err),
                    };
                }
                "mpa_git_sync" => {
                    let Some(action_raw) = request.get("action").and_then(Value::as_str) else {
                        return failure("invalid_git_sync_action");
                    };
                    let Ok(action) = GitSyncAction::parse(action_raw) else {
                        return failure("invalid_git_sync_action");
                    };
                    let target_branch = match (
                        optional_str_arg(&request, "target_branch"),
                        optional_str_arg(&request, "branch"),
                    ) {
                        (Ok(Some(tb)), Ok(Some(b))) if tb != b => {
                            return failure("invalid_branch_name")
                        }
                        (Ok(Some(tb)), Ok(_)) => Some(tb),
                        (Ok(None), Ok(Some(b))) => Some(b),
                        (Ok(None), Ok(None)) => None,
                        _ => return failure("invalid_branch_name"),
                    };
                    let attempt = match request.get("attempt") {
                        None => None,
                        Some(Value::String(id)) if !id.is_empty() => Some(id.as_str()),
                        _ => return failure("invalid_order_attempt"),
                    };
                    return match self
                        .control
                        .mpa_git_sync_with_files(
                            agent,
                            action,
                            target_branch,
                            attempt,
                            request.get("paths"),
                        )
                        .await
                    {
                        Ok(res) => match serde_json::to_value(res) {
                            Ok(val) => success(val),
                            Err(_) => failure("storage_error"),
                        },
                        Err(err) => control_error_value(err),
                    };
                }
                "repo_git_status" => {
                    let Ok(path) = optional_str_arg(&request, "path") else {
                        return failure("invalid_repo_path");
                    };
                    return match self.control.repo_git_status(agent, path).await {
                        Ok(val) => success(val),
                        Err(err) => control_error_value(err),
                    };
                }
                "repo_git_log" => {
                    let Ok(limit) = optional_positive_usize_arg(&request, "limit") else {
                        return failure("invalid_limit");
                    };
                    let Ok(branch) = optional_str_arg(&request, "branch") else {
                        return failure("invalid_branch_name");
                    };
                    let Ok(path) = optional_str_arg(&request, "path") else {
                        return failure("invalid_repo_path");
                    };
                    return match self.control.repo_git_log(agent, limit, branch, path).await {
                        Ok(val) => success(val),
                        Err(err) => control_error_value(err),
                    };
                }
                "repo_tree" => {
                    let Ok(path) = optional_str_arg(&request, "path") else {
                        return failure("invalid_repo_path");
                    };
                    let Ok(max_depth) = optional_positive_usize_arg(&request, "max_depth") else {
                        return failure("invalid_max_depth");
                    };
                    let Ok(max_entries) = optional_positive_usize_arg(&request, "max_entries")
                    else {
                        return failure("invalid_max_entries");
                    };
                    return match self
                        .control
                        .repo_tree(agent, path, max_depth, max_entries)
                        .await
                    {
                        Ok(val) => success(val),
                        Err(err) => control_error_value(err),
                    };
                }
                "subagent_spawn" => {
                    let Some(role) = request.get("role").and_then(Value::as_str) else {
                        return failure("invalid_subagent_role");
                    };
                    let Some(prompt) = request.get("prompt").and_then(Value::as_str) else {
                        return failure("invalid_prompt");
                    };
                    let Ok(model) = optional_str_arg(&request, "model") else {
                        return failure("invalid_model");
                    };
                    return match self
                        .control
                        .subagent_spawn(agent, role, prompt, model)
                        .await
                    {
                        Ok(val) => success(val),
                        Err(err) => control_error_value(err),
                    };
                }
                "subagent_status" => {
                    let subagent_id = match (
                        optional_str_arg(&request, "subagent_id"),
                        optional_str_arg(&request, "id"),
                    ) {
                        (Ok(Some(sid)), _) => Some(sid),
                        (Ok(None), Ok(Some(id))) => Some(id),
                        (Ok(None), Ok(None)) => None,
                        _ => return failure("invalid_subagent_id"),
                    };
                    let Ok(status) = optional_str_arg(&request, "status") else {
                        return failure("invalid_subagent_status");
                    };
                    return match self
                        .control
                        .subagent_status(agent, subagent_id, status)
                        .await
                    {
                        Ok(val) => success(val),
                        Err(err) => control_error_value(err),
                    };
                }
                "subagent_output" => {
                    let subagent_id = match (
                        optional_str_arg(&request, "subagent_id"),
                        optional_str_arg(&request, "id"),
                    ) {
                        (Ok(Some(sid)), _) => sid,
                        (Ok(None), Ok(Some(id))) => id,
                        _ => return failure("invalid_subagent_id"),
                    };
                    return match self.control.subagent_output(agent, subagent_id).await {
                        Ok(val) => success(val),
                        Err(err) => control_error_value(err),
                    };
                }
                "subagent_cancel" => {
                    let subagent_id = match (
                        optional_str_arg(&request, "subagent_id"),
                        optional_str_arg(&request, "id"),
                    ) {
                        (Ok(Some(sid)), _) => sid,
                        (Ok(None), Ok(Some(id))) => id,
                        _ => return failure("invalid_subagent_id"),
                    };
                    return match self.control.subagent_cancel(agent, subagent_id).await {
                        Ok(val) => success(val),
                        Err(err) => control_error_value(err),
                    };
                }
                _ => {}
            }
        }
        let direct = request["op"] == "direct" && request["request"]["action"] == "list";
        let can_wait =
            direct || matches!(request["op"].as_str(), Some("receive" | "meeting_status"));
        let wait = if can_wait {
            match request.get("wait_ms").map_or(Some(0), Value::as_u64) {
                Some(n @ 0..=60_000) => n,
                _ => return failure("invalid_wait_ms"),
            }
        } else {
            0
        };
        let until = if request["op"] == "meeting_status" {
            match request.get("until").map(Value::as_str) {
                Some(Some(phase @ ("exchange" | "complete"))) => Some(phase),
                Some(_) => return failure("invalid_until"),
                None => None,
            }
        } else {
            None
        };
        let event = match until {
            Some("exchange") => Wake::Exchange,
            Some("complete") => Wake::Complete,
            _ if direct => Wake::Direct,
            _ => Wake::Mail,
        };
        let until = until.map(str::to_owned);
        let agent = agent.to_owned();
        let mut changes = match self.events.read() {
            Ok(guard) => match guard.get(&agent) {
                Some(watches) => watches[event as usize].subscribe(),
                None => return failure("unauthorized"),
            },
            Err(_) => return failure("storage_error"),
        };
        let mut drain = self.memory.maintenance();
        let request = Arc::new(request);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait);
        loop {
            // Mark the observed generation before reading so a concurrent commit cannot be missed.
            changes.borrow_and_update();
            let (response, result) = oneshot::channel();
            if self
                .jobs
                .send(WorkerJob {
                    kind: WorkerOp::Channel {
                        agent: agent.clone(),
                        request: request.clone(),
                    },
                    response,
                })
                .await
                .is_err()
            {
                return failure("storage_error");
            }
            let Ok(WorkerReply::Channel(value)) = result.await else {
                return failure("storage_error");
            };
            let pending = match request["op"].as_str() {
                Some("receive") => value["messages"].as_array().is_some_and(Vec::is_empty),
                Some("direct") if direct => value["items"].as_array().is_some_and(Vec::is_empty),
                Some("meeting_status") if until.as_deref() == Some("exchange") => {
                    value["phase"] == "preparing"
                }
                Some("meeting_status") if until.as_deref() == Some("complete") => {
                    value["ok"] == true && value["phase"] != "complete"
                }
                _ => false,
            };
            if !pending || tokio::time::Instant::now() >= deadline {
                return value;
            }
            if *drain.borrow() {
                return value;
            }
            tokio::select! {
                _=drain.changed()=>return value,
                _=tokio::time::sleep_until(deadline)=>return value,
                result=changes.changed()=>if result.is_err(){return failure("unauthorized");}
            }
        }
    }

    async fn handle(
        &self,
        stream: UnixStream,
        mut shutdown: watch::Receiver<bool>,
    ) -> io::Result<()> {
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut frame = Vec::new();
        loop {
            frame.clear();
            let mut limited = (&mut reader).take((FRAME + 1) as u64);
            if *shutdown.borrow() {
                return Ok(());
            }
            let size = tokio::select! {
                _=shutdown.changed()=>return Ok(()),
                _=tokio::time::sleep(Duration::from_secs(75))=>return Ok(()),
                n=limited.read_until(b'\n',&mut frame)=>n?,
            };
            if size == 0 {
                return Ok(());
            }
            let mut receipt = None;
            let response = if size > FRAME {
                failure("frame_too_large")
            } else if !frame.ends_with(b"\n") {
                return Ok(());
            } else {
                match serde_json::from_slice(&frame) {
                    Ok(request) => self.request(request, &mut receipt).await,
                    Err(_) => failure("invalid_json"),
                }
            };
            let mut bytes = response.to_string().into_bytes();
            bytes.push(b'\n');
            match tokio::time::timeout(Duration::from_secs(5), write.write_all(&bytes)).await {
                Ok(result) => result?,
                Err(_) => return Ok(()),
            }
            drop(receipt);
            if size > FRAME {
                return Ok(());
            }
        }
    }
}

fn parse_roster(path: &Path) -> MainResult<RawRoster> {
    let roster: RawRoster = serde_json::from_slice(&fs::read(path)?)?;
    let tokens: BTreeSet<_> = roster.values().collect();
    if !(1..=1024).contains(&roster.len())
        || roster.len() != tokens.len()
        || roster.iter().any(|(id, token)| {
            !(1..=18).contains(&id.len())
                || id.starts_with('0')
                || !id.bytes().all(|b| b.is_ascii_digit())
                || !(32..=128).contains(&token.len())
                || !token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
    {
        return Err("roster must map 1–1024 distinct numeric agent IDs to unique tokens".into());
    }
    Ok(roster)
}

async fn serve(
    directory: &Path,
    roster_path: Option<&Path>,
    capacity: i64,
    admin_http: Option<&str>,
    memory_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
) -> MainResult<()> {
    let static_roster = match roster_path {
        Some(path) => parse_roster(path)?,
        None => BTreeMap::new(),
    };
    let mut storage =
        StorageGuard::start(directory, data_dir.as_deref(), memory_dir.as_deref(), true)?;

    storage.require_launch(!static_roster.is_empty())?;
    let path = directory.join("channel.sock");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&path)?,
        Ok(_) => return Err("channel.sock must be a Unix socket".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let static_ids: BTreeSet<String> = static_roster.keys().cloned().collect();
    let mut store = Store::open(&directory.join("mailbox.sqlite3"), capacity, static_ids)?;

    let mut auth_map: BTreeMap<String, TokenDigest> = BTreeMap::new();
    for (id, token) in static_roster {
        auth_map.insert(id, sha256_bytes(&token));
    }
    store.bind_static_contacts(&auth_map)?;
    for (id, digest) in store.load_agent_auth()? {
        agent_channel::control_plane::finish_credential(directory, &id, &digest)?;
        auth_map.entry(id).or_insert(digest);
    }
    let roster_ids: BTreeSet<String> = auth_map.keys().cloned().collect();
    let memory = MemoryService::open_guarded(
        directory,
        memory_dir,
        roster_ids.clone(),
        Some(&mut storage),
    )?;
    let (admin_unix_listener, admin_sock_path) = prepare_admin_unix_listener(directory)?;
    let (exec_unix_listener, exec_sock_path) = prepare_exec_unix_listener(directory)?;
    let admin_http_binding = match admin_http {
        Some(addr) => {
            let token = load_or_create_admin_token(directory)?;
            let tcp = TcpListener::bind(addr).await?;
            let bound_addr = tcp.local_addr()?;
            Some((tcp, bound_addr, token))
        }
        None => None,
    };

    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = UnixListener::bind(&path)?;
    let roster: Roster = Arc::new(StdRwLock::new(auth_map));
    let events: Events = Arc::new(StdRwLock::new(
        roster_ids
            .into_iter()
            .map(|id| (id, std::array::from_fn(|_| watch::channel(()).0)))
            .collect(),
    ));
    let event_bus = EventBus::new(4096);
    let orchestrator = Arc::new(OrchestratorState::for_daemon(&storage));
    let pid_path = directory.join("daemon.pid");
    {
        let mut pid_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&pid_path)?;
        writeln!(pid_file, "{}", std::process::id())?;
        pid_file.sync_all()?;
    }
    let (jobs, receiver) = mpsc::channel(MAX_CLIENTS);
    let control_plane = ControlPlaneHandle::new(
        directory.to_path_buf(),
        jobs.clone(),
        roster.clone(),
        events.clone(),
        event_bus.clone(),
        memory.clone(),
        orchestrator,
    );
    let channel = Arc::new(Channel {
        roster,
        events: events.clone(),
        jobs,
        memory: memory.clone(),
        control: control_plane.clone(),
    });
    let views = store.observe_home()?;
    let worker_thread =
        std::thread::spawn(move || worker(store, views, receiver, events, event_bus.clone()));

    if let Err(err) = control_plane.reconcile_stale_exec_jobs().await {
        eprintln!("warning: failed to reconcile stale exec_jobs: {err}");
    }
    let exec_manager = Arc::new(ExecManager::with_hook(Arc::new(ControlPlaneExecHook::new(
        control_plane.clone(),
    ))));

    let (admin_shutdown_tx, admin_shutdown_rx) = watch::channel(false);
    let snapshot_notice = match control_plane.recover_snapshots().await? {
        0 => String::new(),
        n => format!(", snapshot_attention={n}"),
    };
    control_plane.recover_secretary().await?;
    control_plane.attach_exec_manager(exec_manager.clone());
    let mut maintenance = memory.maintenance();
    let (background_tx, background_rx) = watch::channel(false);
    control_plane.start_runtime(background_rx.clone());
    let assignment_watch = {
        let cp = control_plane.clone();
        let stop = background_rx.clone();
        tokio::spawn(async move { cp.watch_assignments(stop).await })
    };
    let manager_watch = {
        let cp = control_plane.clone();
        let stop = background_rx.clone();
        tokio::spawn(async move { cp.manager_watch(stop).await })
    };
    let secretary_watch = {
        let cp = control_plane.clone();
        let stop = background_rx.clone();
        tokio::spawn(async move { cp.secretary_watch(stop).await })
    };
    let mut work_task = {
        let cp = control_plane.clone();
        let stop = admin_shutdown_rx.clone();
        tokio::spawn(async move { cp.run_work_scheduler(stop).await })
    };
    let scheduler_task = memory.spawn_scheduler(background_rx.clone());
    let admin_unix_task = {
        let mem = memory.clone();
        let cp = control_plane.clone();
        let eb = control_plane.event_bus().clone();
        let rx = admin_shutdown_rx.clone();
        tokio::spawn(async move {
            let _ = serve_unix_with_control(admin_unix_listener, mem, Some(cp), Some(eb), rx).await;
        })
    };
    let admin_http_task = admin_http_binding.map(|(tcp, bound_addr, token)| {
        let mem = memory.clone();
        let cp = control_plane.clone();
        let eb = control_plane.event_bus().clone();
        let rx = admin_shutdown_rx.clone();
        let task = tokio::spawn(async move {
            let _ =
                serve_http_with_control(tcp, mem, token, "live-http", Some(cp), Some(eb), rx).await;
        });
        (task, bound_addr)
    });

    let limit = Arc::new(Semaphore::new(MAX_CLIENTS));
    let mut clients = tokio::task::JoinSet::new();
    let mut exec_clients = tokio::task::JoinSet::new();
    let resolved_mem_dir = memory.resolved_memory_dir().await;
    if let Some((_, ref bound_addr)) = admin_http_task {
        eprintln!(
            "Listening on {} (admin_sock={}, exec_sock={}, memory_dir={}, admin_http=http://{bound_addr}, admin_token={}{snapshot_notice})",
            path.display(),
            admin_sock_path.display(),
            exec_sock_path.display(),
            resolved_mem_dir.display(),
            directory.join(ADMIN_TOKEN_FILE).display()
        );
    } else {
        eprintln!(
            "Listening on {} (admin_sock={}, exec_sock={}, memory_dir={}{snapshot_notice})",
            path.display(),
            admin_sock_path.display(),
            exec_sock_path.display(),
            resolved_mem_dir.display()
        );
    }
    let mut draining = false;
    let mut drained = false;
    let result = loop {
        tokio::select! {
            _ = maintenance.changed(), if !draining => {
                draining=true;
                background_tx.send_replace(true);
                control_plane.stop_secretary();
            }
            joined=&mut work_task, if draining=>{
                drained=true;
                break joined.map_err(io::Error::other);
            }
            _ = interrupt.recv() => break Ok(()),
            _ = terminate.recv() => break Ok(()),
            _ = clients.join_next(), if !clients.is_empty() => {}
            _ = exec_clients.join_next(), if !exec_clients.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if let Ok(permit) = limit.clone().try_acquire_owned() {
                        let channel = channel.clone();
                        let shutdown=admin_shutdown_rx.clone();
                        clients.spawn(async move {
                            let _permit = permit;
                            let _ = channel.handle(stream,shutdown).await;
                        });
                    } else {
                        let _ = stream.try_write(b"{\"ok\":false,\"error\":\"busy\"}\n");
                    }
                }
                Err(error) => break Err(error),
            },
            accepted = exec_unix_listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if memory.draining() {
                        let _=stream.try_write(b"{\"ok\":false,\"error\":\"maintenance_active\"}\n");
                    } else if let Ok(permit) = limit.clone().try_acquire_owned() {
                        let mgr = exec_manager.clone();
                        let rx = background_rx.clone();
                        exec_clients.spawn(async move {
                            let _permit = permit;
                            let _ = serve_exec_connection(stream, mgr, rx).await;
                        });
                    } else {
                        let _ = stream.try_write(b"{\"ok\":false,\"error\":\"busy\"}\n");
                    }
                }
                Err(error) => break Err(error),
            }
        }
    };
    background_tx.send_replace(true);
    let _ = admin_shutdown_tx.send(true);
    control_plane.stop_secretary();
    drop(listener);
    drop(exec_unix_listener);
    exec_manager.shutdown_all().await;
    if drained {
        while let Some(joined) = clients.join_next().await {
            joined?;
        }
        while let Some(joined) = exec_clients.join_next().await {
            joined?;
        }
    } else {
        clients.shutdown().await;
        exec_clients.shutdown().await;
        let _ = work_task.await;
    }
    for task in [
        assignment_watch,
        manager_watch,
        secretary_watch,
        scheduler_task,
        admin_unix_task,
    ] {
        let joined = task.await;
        if drained {
            joined?;
        }
    }
    if let Some((task, _)) = admin_http_task {
        let joined = task.await;
        if drained {
            joined?;
        }
    }
    control_plane.shutdown_runtime().await;
    drop(exec_manager);
    drop(control_plane);
    drop(channel);
    worker_thread
        .join()
        .map_err(|_| "storage worker panicked")?;
    let _ = fs::remove_file(&pid_path);
    let _ = fs::remove_file(&admin_sock_path);
    let _ = fs::remove_file(&exec_sock_path);
    fs::remove_file(path)?;
    result?;
    if drained {
        memory.flush_for_maintenance().await?;
        storage.finish_pause(&memory.resolved_memory_dir().await)?;
    }
    Ok(())
}

async fn admin_serve(
    directory: &Path,
    listen: &str,
    memory_dir: Option<PathBuf>,
) -> MainResult<()> {
    let mut storage = StorageGuard::start(directory, None, memory_dir.as_deref(), false)?;
    let memory =
        MemoryService::open_guarded(directory, memory_dir, BTreeSet::new(), Some(&mut storage))?;
    let (unix_listener, unix_path) = prepare_admin_unix_listener(directory)?;
    let token = load_or_create_admin_token(directory)?;
    let tcp_listener = TcpListener::bind(listen).await?;
    let bound_addr = tcp_listener.local_addr()?;

    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let scheduler_task = memory.spawn_scheduler(shutdown_rx.clone());
    let unix_task = {
        let mem = memory.clone();
        let rx = shutdown_rx.clone();
        tokio::spawn(async move { serve_unix(unix_listener, mem, rx).await })
    };
    let http_task = {
        let mem = memory.clone();
        let rx = shutdown_rx.clone();
        tokio::spawn(
            async move { serve_http(tcp_listener, mem, token, "standalone-http", rx).await },
        )
    };

    let resolved_mem_dir = memory.resolved_memory_dir().await;
    eprintln!(
        "Admin API listening on http://{bound_addr} and {} (token: {}, memory_dir: {})",
        unix_path.display(),
        directory.join(ADMIN_TOKEN_FILE).display(),
        resolved_mem_dir.display()
    );
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    let _ = shutdown_tx.send(true);
    let _ = scheduler_task.await;
    let _ = unix_task.await;
    let _ = http_task.await;
    let _ = fs::remove_file(&unix_path);
    Ok(())
}

fn call(directory: &Path, arg: &str) -> MainResult<bool> {
    let mut input = Vec::new();
    if arg == "-" {
        use std::io::Read;
        io::stdin()
            .take((FRAME + 1) as u64)
            .read_to_end(&mut input)?;
    } else {
        input.extend_from_slice(arg.as_bytes());
    }
    if input.len() > FRAME {
        return Err("request exceeds frame limit".into());
    }
    let mut request: Value = serde_json::from_slice(&input)?;
    if !request.is_object() {
        return Err("request must be a JSON object".into());
    }
    request["agent_id"] = std::env::var("AGENT_CHANNEL_ID")?.into();
    request["token"] = std::env::var("AGENT_CHANNEL_TOKEN")?.into();
    let mut bytes = request.to_string().into_bytes();
    bytes.push(b'\n');
    if bytes.len() > FRAME {
        return Err("request exceeds frame limit".into());
    }
    let mut socket = BlockingStream::connect(directory.join("channel.sock"))?;
    socket.set_read_timeout(Some(Duration::from_secs(75)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    socket.write_all(&bytes)?;
    let mut response = String::new();
    io::BufReader::new(socket).read_line(&mut response)?;
    let value: Value = serde_json::from_str(&response)?;
    print!("{response}");
    Ok(value["ok"] == true)
}

async fn run() -> MainResult<bool> {
    let mut args = std::env::args().skip(1).peekable();
    let mut directory = std::env::var_os("AGENT_CHANNEL_STATE_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".agent-channel"));
    if args.peek().is_some_and(|arg| arg == "--state-dir") {
        args.next();
        directory = args.next().ok_or("missing --state-dir path")?.into();
    }
    match args.next().as_deref() {
        Some(mode @ ("storage-check" | "storage-migrate")) => {
            let mut data = None;
            let mut memory = None;
            while let Some(flag) = args.next() {
                let target = match flag.as_str() {
                    "--memory-dir" => &mut memory,
                    "--data-dir" => &mut data,
                    _ => return Err(format!("unknown option: {flag}").into()),
                };
                *target = Some(PathBuf::from(args.next().ok_or("missing storage path")?));
            }
            let report = StorageGuard::offline(
                &directory,
                data.as_deref(),
                memory.as_deref(),
                mode == "storage-migrate",
            )?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(true)
        }
        Some("serve") => {
            let mut roster = None;
            let mut capacity = 256;
            let mut admin_http = None;
            let mut memory_dir = None;
            let mut data_dir = None;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--require-storage-format" => {
                        if args
                            .next()
                            .ok_or("missing storage version")?
                            .parse::<i64>()?
                            != FORMAT
                        {
                            return Err("incompatible_storage_client".into());
                        }
                    }
                    "--roster" => roster = args.next().map(PathBuf::from),
                    "--capacity" => capacity = args.next().ok_or("missing capacity")?.parse()?,
                    "--admin-http" => {
                        admin_http = Some(args.next().ok_or("missing --admin-http address")?)
                    }
                    "--memory-dir" => {
                        memory_dir = Some(PathBuf::from(
                            args.next().ok_or("missing --memory-dir path")?,
                        ))
                    }
                    "--data-dir" => {
                        data_dir =
                            Some(PathBuf::from(args.next().ok_or("missing --data-dir path")?))
                    }
                    _ => return Err(format!("unknown option: {flag}").into()),
                }
            }
            if !(1..=100_000).contains(&capacity) {
                return Err("--capacity must be between 1 and 100000".into());
            }
            serve(
                &directory,
                roster.as_deref(),
                capacity,
                admin_http.as_deref(),
                memory_dir,
                data_dir,
            )
            .await?;
            Ok(true)
        }
        Some("admin-serve") => {
            let mut listen = "127.0.0.1:7788".to_owned();
            let mut memory_dir = None;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--listen" => listen = args.next().ok_or("missing --listen address")?,
                    "--memory-dir" => {
                        memory_dir = Some(PathBuf::from(
                            args.next().ok_or("missing --memory-dir path")?,
                        ))
                    }
                    _ => return Err(format!("unknown option: {flag}").into()),
                }
            }
            admin_serve(&directory, &listen, memory_dir).await?;
            Ok(true)
        }
        Some("tui" | "memory-tui") => {
            let mut endpoint = None;
            let mut token = std::env::var("AGENT_MEMORY_ADMIN_TOKEN").ok();
            let mut memory_dir = None;
            let mut check_only = false;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--endpoint" => endpoint = Some(args.next().ok_or("missing --endpoint URL")?),
                    "--token" => token = Some(args.next().ok_or("missing --token value")?),
                    "--memory-dir" => {
                        memory_dir = Some(PathBuf::from(
                            args.next().ok_or("missing --memory-dir path")?,
                        ))
                    }
                    "--check" => check_only = true,
                    _ => return Err(format!("unknown option: {flag}").into()),
                }
            }
            run_tui(TuiOptions {
                state_dir: directory,
                memory_dir,
                endpoint,
                token,
                check_only,
            })
            .await?;
            Ok(true)
        }
        Some("mcp") if args.next().is_none() => {
            mcp::serve(&directory).await?;
            Ok(true)
        }
        Some("exec-mcp") if args.next().is_none() => {
            mcp::serve_exec(&directory).await?;
            Ok(true)
        }
        Some("fs-read-mcp") => {
            let mut root = std::env::var_os("MPA_READ_ROOT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--root" => {
                        root = Some(PathBuf::from(args.next().ok_or("missing --root path")?));
                    }
                    _ => return Err(format!("unknown option: {flag}").into()),
                }
            }
            let root = root.ok_or("fs-read-mcp requires --root DIR or MPA_READ_ROOT")?;
            mcp::serve_fs_read(&root).await?;
            Ok(true)
        }
        Some("call") => {
            let request = args.next().ok_or("missing JSON request")?;
            if args.next().is_some() {
                return Err("unexpected argument after JSON request".into());
            }
            call(&directory, &request)
        }
        Some("--help" | "-h") | None => {
            println!("agent-channel [--state-dir DIR] storage-check|storage-migrate [--data-dir DIR] [--memory-dir DIR]\nagent-channel [--state-dir DIR] serve [--roster FILE] [--capacity N] [--memory-dir DIR] [--data-dir DIR] [--admin-http 127.0.0.1:PORT]\nagent-channel [--state-dir DIR] admin-serve [--listen 127.0.0.1:PORT] [--memory-dir DIR]\nagent-channel [--state-dir DIR] tui [--memory-dir DIR] [--endpoint URL] [--token TOKEN] [--check]\nagent-channel [--state-dir DIR] call JSON|-\nagent-channel [--state-dir DIR] mcp\nagent-channel [--state-dir DIR] exec-mcp\nagent-channel fs-read-mcp --root DIR");
            Ok(true)
        }
        Some(command) => Err(format!("unknown command: {command}").into()),
    }
}

fn main() -> std::process::ExitCode {
    if let Err(error) = agent_channel::cli_common::use_runtime() {
        eprintln!("agent-channel: {error}");
        return std::process::ExitCode::FAILURE;
    }
    serve_cli()
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn serve_cli() -> std::process::ExitCode {
    match run().await {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(error) => {
            eprintln!("agent-channel: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
