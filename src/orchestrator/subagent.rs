use crate::control_plane::{ControlError, ControlPlaneHandle};
use crate::orchestrator::exec::ExecManager;
use crate::orchestrator::host::{
    now_ms, AgentLogStore, HostEvent, HostHandle, HostRegistry, HostRole, SessionSpec,
};
use crate::orchestrator::watchdog::Watchdog;
use crate::orchestrator::SubagentRole;
use crate::store::SubagentRecord;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock as StdRwLock};
use tokio::sync::{broadcast, watch, Notify};

pub fn subagent_system_prompt(
    role: SubagentRole,
    project_name: &str,
    captain_id: &str,
    workspace_path: &Path,
    branch_name: &str,
) -> String {
    let ws = workspace_path.display();
    match role {
        SubagentRole::Reader => format!(
            "You are an isolated MPA Reader subagent for Captain {captain_id} in project '{project_name}'.\n\
             Assigned workspace: '{ws}', branch: '{branch_name}'.\n\
             Workspace isolation: operate ONLY inside '{ws}'. Never read, inspect, `cd` into, or modify any external repository path (including the original project location ZZZ).\n\
             Role constraints: READ-ONLY codebase inspection and concise summary return. \
             File writes, native shell, `bash_start`, and `bash_kill` are disabled; use only read-only file inspection tools (`read`/`grep`/`find`/`ls` or `mpa_read`) and `bash_status`/`bash_output` if checking an existing job. \
             NEVER read binary `.git/objects`, `.git/index`, or pack files or attempt to decode zlib-compressed data; if asked to inspect a git diff/commit without an existing `job_id`, inspect only plain-text workspace files and `.git/refs`/`.git/logs`, report clearly that running `git diff` requires a `worker` subagent, and finish immediately. \
             Never retry blocked tools; finish immediately with your findings. Agent-channel credentials are physically stripped."
        ),
        SubagentRole::Reviewer => format!(
            "You are an isolated MPA Reviewer subagent for Captain {captain_id} in project '{project_name}'.\n\
             Assigned workspace: '{ws}', branch: '{branch_name}'.\n\
             Workspace isolation: operate ONLY inside '{ws}'. Never read, inspect, `cd` into, or modify any external repository path (including the original project location ZZZ).\n\
             Role constraints: READ-ONLY code/design review and risk analysis. \
             `bash_start`, `bash_kill`, native shell, and file-write tools are disabled; use only read-only file inspection tools (`read`/`grep`/`find`/`ls` or `mpa_read`) and `bash_status`/`bash_output` on an existing `job_id`. \
             NEVER read binary `.git/objects`, `.git/index`, or pack files or attempt to decode zlib-compressed data. \
             Never attempt to run `./test.sh` or any command; if asked to run commands without a `job_id`, perform static code/diff inspection and state that command execution requires a `worker` subagent, then finish immediately without retrying blocked tools. \
             Agent-channel credentials are physically stripped."
        ),
        SubagentRole::Worker => format!(
            "You are an isolated MPA Worker subagent for Captain {captain_id} in project '{project_name}'.\n\
             Assigned workspace: '{ws}', branch: '{branch_name}'.\n\
             Workspace isolation: operate ONLY inside '{ws}'. Never read, inspect, `cd` into, or modify any external repository path (including the original project location ZZZ).\n\
             Role constraints: File read/write in the assigned workspace '{ws}' is enabled (use `read`/`write`/`edit`/`mpa_read` as available); synchronous native Bash is disabled — use `exec-mcp` (`bash_start`/`bash_status`/`bash_output`/`bash_kill`) for all shell commands. \
             Pass `cwd='{ws}'` (or omit `cwd`, which defaults to '{ws}') to `bash_start`, and push git commits only to `origin` branch '{branch_name}' (never push to external remotes or touch ZZZ). \
             Agent-channel credentials are physically stripped."
        ),
    }
}

pub struct SubagentManager {
    registry: Arc<HostRegistry>,
    logs: Arc<AgentLogStore>,
    cp: StdRwLock<Option<ControlPlaneHandle>>,
    exec: StdRwLock<Option<Arc<ExecManager>>>,
    watchdog: OnceLock<std::sync::Weak<Watchdog>>,
    active: Arc<StdRwLock<HashMap<String, String>>>,
    slots: StdMutex<HashMap<String, std::sync::Weak<Notify>>>,
    listener_tasks: StdMutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl SubagentManager {
    pub fn new(registry: Arc<HostRegistry>, logs: Arc<AgentLogStore>) -> Self {
        Self {
            registry,
            logs,
            cp: StdRwLock::new(None),
            exec: StdRwLock::new(None),
            watchdog: OnceLock::new(),
            active: Arc::new(StdRwLock::new(HashMap::new())),
            slots: StdMutex::new(HashMap::new()),
            listener_tasks: StdMutex::new(Vec::new()),
        }
    }

    pub fn attach_control_plane(&self, cp: ControlPlaneHandle) {
        if let Ok(mut guard) = self.cp.write() {
            *guard = Some(cp);
        }
    }

    pub fn attach_exec_manager(&self, exec: Arc<ExecManager>) {
        if let Ok(mut guard) = self.exec.write() {
            *guard = Some(exec);
        }
    }

    pub fn attach_watchdog(&self, watchdog: Arc<Watchdog>) {
        let _ = self.watchdog.set(Arc::downgrade(&watchdog));
    }

    pub fn clear_runtime_refs(&self) {
        if let Ok(mut guard) = self.cp.write() {
            *guard = None;
        }
        if let Ok(mut guard) = self.exec.write() {
            *guard = None;
        }
    }

    fn cp(&self) -> Option<ControlPlaneHandle> {
        self.cp.read().ok().and_then(|g| g.clone())
    }

    fn exec(&self) -> Option<Arc<ExecManager>> {
        self.exec.read().ok().and_then(|g| g.clone())
    }

    fn watchdog(&self) -> Option<Arc<Watchdog>> {
        self.watchdog.get().and_then(|w| w.upgrade())
    }

    pub fn active_subagent_ids(&self, captain_id: &str) -> Vec<String> {
        self.active
            .read()
            .map(|g| {
                g.iter()
                    .filter(|(_, cap)| cap.as_str() == captain_id)
                    .map(|(sid, _)| sid.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn remove_active(&self, subagent_id: &str) {
        if let Some(owner) = self
            .active
            .write()
            .ok()
            .and_then(|mut a| a.remove(subagent_id))
        {
            self.capacity_changed(&owner);
        }
    }

    fn capacity_changed(&self, owner: &str) {
        if let Some(wake) = self
            .slots
            .lock()
            .ok()
            .and_then(|slots| slots.get(owner)?.upgrade())
        {
            wake.notify_one();
        }
    }

    pub fn cancel_for_agent(&self, captain_id: &str) -> Vec<String> {
        let mut removed = Vec::new();
        if let Ok(mut guard) = self.active.write() {
            guard.retain(|sid, cap| {
                if cap.as_str() == captain_id {
                    removed.push(sid.clone());
                    false
                } else {
                    true
                }
            });
        }
        if let Some(wd) = self.watchdog() {
            for sid in &removed {
                wd.deregister_subagent(sid);
            }
        }
        removed
    }

    pub async fn drain_listener_tasks(&self) {
        let tasks: Vec<tokio::task::JoinHandle<()>> = {
            let mut guard = self
                .listener_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for t in tasks {
            let _ = t.await;
        }
    }

    pub async fn dispatch_spawned(
        &self,
        rec: SubagentRecord,
    ) -> Result<SubagentRecord, ControlError> {
        let Some(cp) = self.cp() else {
            return self.launch(rec).await;
        };
        if self.registry.subagent_host(&rec.captain_id).is_none() {
            return self.launch(rec).await;
        }
        let captain = rec.captain_id.clone();
        if let Some(next) = cp.claim_queued_subagent(&captain).await? {
            let own = next.id == rec.id;
            let result = self.launch(next).await?;
            if own {
                return Ok(result);
            }
            self.capacity_changed(&captain);
        }
        cp.get_subagent(&rec.id).await
    }

    async fn drain(&self, captain_id: &str, handle: &Arc<HostHandle>) -> Result<(), ControlError> {
        let Some(cp) = self.cp() else { return Ok(()) };
        while self
            .registry
            .subagent_host(captain_id)
            .is_some_and(|h| Arc::ptr_eq(&h, handle))
            && handle.host.is_alive()
        {
            let Some(next) = cp.claim_queued_subagent(captain_id).await? else {
                break;
            };
            self.launch(next).await?;
        }
        Ok(())
    }

    async fn launch(&self, rec: SubagentRecord) -> Result<SubagentRecord, ControlError> {
        let Some(handle) = self.registry.subagent_host(&rec.captain_id) else {
            if self.registry.slot_state(&rec.captain_id).is_some()
                && !self.registry.is_host_mode_off()
            {
                let err_msg = "subagent host is degraded/unavailable".to_owned();
                self.logs.append_line(
                    &rec.captain_id,
                    &format!("[subagent][{}] dispatch rejected: {err_msg}", rec.id),
                );
                if let Some(cp) = self.cp() {
                    let updated = cp
                        .update_subagent_runtime(
                            &rec.id,
                            Some("failed"),
                            None,
                            None,
                            None,
                            Some(Some(err_msg.clone())),
                            Some(now_ms()),
                            None,
                            None,
                        )
                        .await?;
                    // Recheck after the durable slot is released. An earlier
                    // in-memory notification may already have been consumed.
                    self.capacity_changed(&rec.captain_id);
                    if updated.status == "failed" {
                        cp.event_bus().publish(
                            &rec.project_name,
                            "subagent_failed",
                            Some(rec.captain_id.clone()),
                            json!({
                                "subagent_id": rec.id,
                                "role": rec.role,
                                "status": "failed",
                                "error": err_msg,
                            }),
                        );
                    }
                }
                return Err(ControlError::Conflict("subagent_host_degraded".into()));
            }
            return Ok(rec);
        };
        if let Some(cp) = self.cp() {
            let current = cp.get_subagent(&rec.id).await?;
            if current.status != "queued" || current.host_session_id.as_deref() != Some(&rec.id) {
                return Ok(current);
            }
        }
        let role = SubagentRole::parse(&rec.role).map_err(ControlError::Invalid)?;
        let resolved_model = rec
            .model
            .clone()
            .or_else(|| handle.config.sub_model.clone());
        let branch_name = self
            .registry
            .slot_state(&rec.captain_id)
            .map(|s| s.branch_name)
            .unwrap_or_else(|| format!("mpa/agent-{}", rec.captain_id));
        let spec = SessionSpec {
            session_id: rec.id.clone(),
            role: HostRole::Subagent,
            subagent_role: Some(role),
            model: resolved_model,
            effort: handle.config.sub_effort.clone(),
            system_prompt: subagent_system_prompt(
                role,
                &rec.project_name,
                &rec.captain_id,
                &handle.config.working_dir,
                &branch_name,
            ),
            initial_prompt: rec.prompt.clone(),
            working_dir: handle.config.working_dir.clone(),
            resume_from: None,
        };

        if let Ok(mut guard) = self.active.write() {
            guard.insert(rec.id.clone(), rec.captain_id.clone());
        }

        self.logs.append_line(
            &rec.captain_id,
            &format!(
                "[subagent][{}] dispatching role={} model={:?}",
                rec.id,
                role.as_str(),
                spec.model
            ),
        );

        match handle.start_session(&spec).await {
            Ok(info) => {
                if let Some(cp) = self.cp() {
                    if let Ok(current) = cp.get_subagent(&rec.id).await {
                        if current.status == "cancelled" {
                            let _ = handle.cancel_session(&spec.session_id).await;
                            if let Some(exec) = self.exec() {
                                let _ = exec.kill_jobs_for_subagent(&rec.id).await;
                            }
                            self.remove_active(&rec.id);
                            return Ok(current);
                        }
                        if matches!(current.status.as_str(), "completed" | "failed") {
                            self.remove_active(&rec.id);
                            return Ok(current);
                        }
                    }

                    handle.record_external_session(&rec.id, info.external_session_id.clone());
                    let updated = cp
                        .update_subagent_runtime(
                            &rec.id,
                            Some("running"),
                            Some(Some(info.session_id)),
                            Some(info.external_session_id.clone()),
                            None,
                            None,
                            Some(now_ms()),
                            None,
                            None,
                        )
                        .await?;
                    if updated.status == "cancelled" {
                        let _ = handle.cancel_session(&spec.session_id).await;
                        if let Some(exec) = self.exec() {
                            let _ = exec.kill_jobs_for_subagent(&rec.id).await;
                        }
                        self.remove_active(&rec.id);
                        return Ok(updated);
                    }
                    if matches!(updated.status.as_str(), "completed" | "failed") {
                        self.remove_active(&rec.id);
                        return Ok(updated);
                    }

                    if let Some(wd) = self.watchdog() {
                        wd.register_subagent(
                            &rec.id,
                            &rec.captain_id,
                            &rec.project_name,
                            role,
                            spec.model.clone(),
                            info.external_session_id,
                            &rec.prompt,
                        );
                    }
                    if let Ok(latest) = cp.get_subagent(&rec.id).await {
                        if latest.status == "cancelled" {
                            if let Some(wd) = self.watchdog() {
                                wd.deregister_subagent(&rec.id);
                            }
                            self.remove_active(&rec.id);
                            let _ = handle.cancel_session(&spec.session_id).await;
                            if let Some(exec) = self.exec() {
                                let _ = exec.kill_jobs_for_subagent(&rec.id).await;
                            }
                            return Ok(latest);
                        }
                        if matches!(latest.status.as_str(), "completed" | "failed") {
                            if let Some(wd) = self.watchdog() {
                                wd.deregister_subagent(&rec.id);
                            }
                            self.remove_active(&rec.id);
                            return Ok(latest);
                        }
                    }
                    Ok(updated)
                } else {
                    handle.record_external_session(&rec.id, info.external_session_id.clone());
                    if let Some(wd) = self.watchdog() {
                        wd.register_subagent(
                            &rec.id,
                            &rec.captain_id,
                            &rec.project_name,
                            role,
                            spec.model.clone(),
                            info.external_session_id,
                            &rec.prompt,
                        );
                    }
                    Ok(rec)
                }
            }
            Err(err) => {
                self.remove_active(&rec.id);
                let err_msg = err.to_string();
                self.logs.append_line(
                    &rec.captain_id,
                    &format!("[subagent][{}] start_session failed: {err_msg}", rec.id),
                );
                if let Some(cp) = self.cp() {
                    let updated = cp
                        .update_subagent_runtime(
                            &rec.id,
                            Some("failed"),
                            None,
                            None,
                            None,
                            Some(Some(err_msg.clone())),
                            Some(now_ms()),
                            None,
                            None,
                        )
                        .await?;
                    // Recheck after the durable slot is released. An earlier
                    // in-memory notification may already have been consumed.
                    self.capacity_changed(&rec.captain_id);
                    if updated.status == "failed" {
                        cp.event_bus().publish(
                            &rec.project_name,
                            "subagent_failed",
                            Some(rec.captain_id.clone()),
                            json!({
                                "subagent_id": rec.id,
                                "status": "failed",
                                "error": err_msg,
                            }),
                        );
                    }
                    Ok(updated)
                } else {
                    Err(ControlError::Internal(err_msg))
                }
            }
        }
    }

    pub async fn cancel_runtime(
        &self,
        captain_id: &str,
        subagent_id: &str,
    ) -> Result<(), ControlError> {
        if let Some(wd) = self.watchdog() {
            wd.deregister_subagent(subagent_id);
        }
        if let Some(exec) = self.exec() {
            let killed = exec.kill_jobs_for_subagent(subagent_id).await;
            if killed > 0 {
                self.logs.append_line(
                    captain_id,
                    &format!("[subagent][{subagent_id}] reaped {killed} mpa-exec job(s) on cancel"),
                );
            }
        }
        if let Some(handle) = self.registry.subagent_host(captain_id) {
            let _ = handle.cancel_session(subagent_id).await;
        }
        self.remove_active(subagent_id);
        self.logs
            .append_line(captain_id, &format!("[subagent][{subagent_id}] cancelled"));
        Ok(())
    }

    pub fn spawn_subagent_event_listener(
        self: &Arc<Self>,
        captain_id: &str,
        handle: Arc<HostHandle>,
        mut shutdown_rx: Option<watch::Receiver<bool>>,
    ) {
        let mut rx = handle.host.subscribe_events();
        let captain_id = captain_id.to_owned();
        let registry = self.registry.clone();
        let logs = self.logs.clone();
        let cp = self.cp();
        let watchdog = self.watchdog();
        let exec = self.exec();
        let wake = Arc::new(Notify::new());
        {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            slots.retain(|_, w| w.strong_count() > 0);
            slots.insert(captain_id.clone(), Arc::downgrade(&wake));
        }
        let manager = Arc::downgrade(self);
        let mut project_events = cp.as_ref().map(ControlPlaneHandle::subscribe_events);
        // Subscribe before recovery to avoid losing the last release.
        wake.notify_one();
        let mut last_db_hb: HashMap<String, i64> = HashMap::new();

        let jh = tokio::spawn(async move {
            loop {
                if shutdown_rx.as_ref().is_some_and(|r| *r.borrow()) {
                    break;
                }
                let ev_res = tokio::select! {
                    _=async {
                        match &mut shutdown_rx {
                            Some(rx)=>{let _=rx.changed().await;}
                            None=>std::future::pending().await,
                        }
                    } => break,
                    change=async {
                        match &mut project_events {
                            Some(events)=>events.recv().await,
                            None=>std::future::pending().await,
                        }
                    }=>{
                        match change {
                            Ok(ev) if ev.project_name == handle.config.project
                                && matches!(ev.kind.as_str(),"project_status"|"work_changed") => wake.notify_one(),
                            Err(broadcast::error::RecvError::Lagged(_)) => wake.notify_one(),
                            Err(broadcast::error::RecvError::Closed) => project_events=None,
                            _=>{}
                        }
                        continue;
                    }
                    _=wake.notified()=>{
                        let Some(mgr)=manager.upgrade() else {break};
                        if let Err(err)=mgr.drain(&captain_id,&handle).await {
                            logs.append_line(&captain_id,&format!("[subagent] queue: {err}"));
                        }
                        continue;
                    }
                    ev=rx.recv()=>ev,
                };
                match ev_res {
                    Ok(host_ev) => {
                        // A late event (including HostExited) from a replaced
                        // host cannot own the new host's sessions or capacity.
                        if !registry
                            .subagent_host(&captain_id)
                            .is_some_and(|h| Arc::ptr_eq(&h, &handle))
                        {
                            break;
                        }
                        handle.observe_turn(&host_ev);
                        if let Some(ref wd) = watchdog {
                            wd.record_host_event(&captain_id, HostRole::Subagent, &host_ev)
                                .await;
                        }
                        match &host_ev {
                            HostEvent::Heartbeat {
                                session_id,
                                timestamp_ms,
                            } => {
                                let now = (*timestamp_ms).max(now_ms());
                                let should_flush = last_db_hb
                                    .get(session_id)
                                    .is_none_or(|prev| now.saturating_sub(*prev) >= 1_000);
                                if should_flush {
                                    last_db_hb.insert(session_id.clone(), now);
                                    if let Some(ref cp_handle) = cp {
                                        let _ = cp_handle
                                            .update_subagent_runtime(
                                                session_id,
                                                None,
                                                None,
                                                None,
                                                None,
                                                None,
                                                Some(now),
                                                None,
                                                None,
                                            )
                                            .await;
                                        let _ =
                                            cp_handle.touch_heartbeat(&captain_id, Some(now)).await;
                                    }
                                }
                            }
                            HostEvent::Delta { session_id, text } => {
                                logs.append_line(
                                    &captain_id,
                                    &format!("[subagent][{session_id}] delta: {text}"),
                                );
                                let now = now_ms();
                                let should_flush = last_db_hb
                                    .get(session_id)
                                    .is_none_or(|prev| now.saturating_sub(*prev) >= 1_000);
                                if should_flush {
                                    last_db_hb.insert(session_id.clone(), now);
                                    if let Some(ref cp_handle) = cp {
                                        let _ = cp_handle
                                            .update_subagent_runtime(
                                                session_id,
                                                None,
                                                None,
                                                None,
                                                None,
                                                None,
                                                Some(now),
                                                None,
                                                None,
                                            )
                                            .await;
                                    }
                                }
                            }
                            HostEvent::Interaction { .. } | HostEvent::ToolUpdate { .. } => {}
                            HostEvent::ToolCall {
                                session_id,
                                tool_name,
                                ..
                            } => {
                                logs.append_line(
                                    &captain_id,
                                    &format!("[subagent][{session_id}] tool_call: {tool_name}"),
                                );
                            }
                            HostEvent::Completed {
                                session_id,
                                output,
                                external_session_id,
                            } => {
                                logs.append_line(
                                    &captain_id,
                                    &format!(
                                        "[subagent][{session_id}] completed ({} bytes)",
                                        output.len()
                                    ),
                                );
                                handle.record_external_session(
                                    session_id,
                                    external_session_id.clone(),
                                );
                                if let Some(mgr) = manager.upgrade() {
                                    mgr.remove_active(session_id);
                                }
                                if let Some(ref wd) = watchdog {
                                    wd.deregister_subagent(session_id);
                                }
                                if let Some(ref cp_handle) = cp {
                                    if let Ok(updated) = cp_handle
                                        .update_subagent_runtime(
                                            session_id,
                                            Some("completed"),
                                            None,
                                            Some(external_session_id.clone()),
                                            Some(Some(output.clone())),
                                            None,
                                            Some(now_ms()),
                                            None,
                                            None,
                                        )
                                        .await
                                    {
                                        if updated.status == "completed" {
                                            cp_handle.event_bus().publish(
                                                &updated.project_name,
                                                "subagent_completed",
                                                Some(captain_id.clone()),
                                                json!({
                                                    "subagent_id": updated.id,
                                                    "role": updated.role,
                                                    "status": "completed",
                                                    "output_summary": updated.output_summary,
                                                }),
                                            );
                                        }
                                    }
                                    if let Some(mgr) = manager.upgrade() {
                                        mgr.remove_active(session_id);
                                    }
                                    if let Some(ref wd) = watchdog {
                                        wd.deregister_subagent(session_id);
                                    }
                                }
                            }
                            HostEvent::Failed {
                                session_id,
                                error,
                                recoverable,
                            } => {
                                logs.append_line(
                                    &captain_id,
                                    &format!(
                                        "[subagent][{session_id}] failed (recoverable={recoverable}): {error}"
                                    ),
                                );
                                if *recoverable {
                                    if let Some(ref wd) = watchdog {
                                        wd.notify_session_failed(
                                            &captain_id,
                                            HostRole::Subagent,
                                            session_id,
                                            error,
                                        )
                                        .await;
                                    }
                                } else {
                                    let is_current = registry
                                        .subagent_host(&captain_id)
                                        .is_some_and(|cur| Arc::ptr_eq(&cur, &handle));
                                    if !handle.host.is_alive() {
                                        if is_current {
                                            if let Some(ref wd) = watchdog {
                                                wd.notify_host_exited(
                                                    &captain_id,
                                                    HostRole::Subagent,
                                                    None,
                                                    Some(error.clone()),
                                                )
                                                .await;
                                            }
                                        }
                                    } else if is_current {
                                        if let Some(mgr) = manager.upgrade() {
                                            mgr.remove_active(session_id);
                                        }
                                        if let Some(ref wd) = watchdog {
                                            wd.deregister_subagent(session_id);
                                        }
                                        if let Some(ref exec_mgr) = exec {
                                            let _ =
                                                exec_mgr.kill_jobs_for_subagent(session_id).await;
                                        }
                                        if let Some(ref cp_handle) = cp {
                                            if let Ok(updated) = cp_handle
                                                .update_subagent_runtime(
                                                    session_id,
                                                    Some("failed"),
                                                    None,
                                                    None,
                                                    None,
                                                    Some(Some(error.clone())),
                                                    Some(now_ms()),
                                                    None,
                                                    None,
                                                )
                                                .await
                                            {
                                                if updated.status == "failed" {
                                                    cp_handle.event_bus().publish(
                                                        &updated.project_name,
                                                        "subagent_failed",
                                                        Some(captain_id.clone()),
                                                        json!({
                                                            "subagent_id": updated.id,
                                                            "role": updated.role,
                                                            "status": "failed",
                                                            "error": error,
                                                        }),
                                                    );
                                                }
                                            }
                                            if let Some(mgr) = manager.upgrade() {
                                                mgr.remove_active(session_id);
                                            }
                                            if let Some(ref wd) = watchdog {
                                                wd.deregister_subagent(session_id);
                                            }
                                        }
                                    }
                                }
                            }
                            HostEvent::HostExited { code, error } => {
                                logs.append_line(
                                    &captain_id,
                                    &format!(
                                        "[subagent] host exited code={code:?} error={error:?}"
                                    ),
                                );
                                let is_current = registry
                                    .subagent_host(&captain_id)
                                    .is_some_and(|cur| Arc::ptr_eq(&cur, &handle));
                                if is_current {
                                    if let Some(ref wd) = watchdog {
                                        wd.notify_host_exited(
                                            &captain_id,
                                            HostRole::Subagent,
                                            *code,
                                            error.clone(),
                                        )
                                        .await;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
                if !registry
                    .subagent_host(&captain_id)
                    .is_some_and(|cur| Arc::ptr_eq(&cur, &handle))
                {
                    break;
                }
            }
        });
        if let Ok(mut guard) = self.listener_tasks.lock() {
            guard.retain(|h| !h.is_finished());
            guard.push(jh);
        }
    }
}
