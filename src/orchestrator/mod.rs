pub mod agy;
pub mod codex;
mod commands;
pub(crate) mod discovery;
pub mod dsh;
pub mod environment;
pub mod exec;
pub mod git;
pub mod host;
pub(crate) mod liveness;
pub mod pi;
pub mod sources;
pub mod subagent;
mod turn_memory;
pub mod watchdog;
mod work;

pub use agy::AgyHost;
pub use codex::CodexHost;
pub use dsh::DshHost;
pub use git::*;
pub use host::*;
pub use pi::PiHost;
pub use subagent::SubagentManager;
pub use watchdog::{RecoverySnapshot, Watchdog, WatchdogConfig};

use crate::control_plane::ControlPlaneHandle;
use crate::memory::config::validate_ai_agent_id;
use crate::orchestrator::exec::ExecManager;
use crate::store::SubagentRecord;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};

// Limit concurrent sessions on one resident host. Additional requests stay in
// the mailbox FIFO and start when the host releases a session.
pub(crate) const SUBAGENT_HOST_CAPACITY: i64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HarnessKind {
    Codex,
    Dsh,
    Agy,
    Pi,
}

impl HarnessKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Dsh => "dsh",
            Self::Agy => "agy",
            Self::Pi => "pi",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "codex" => Ok(Self::Codex),
            "dsh" => Ok(Self::Dsh),
            "agy" => Ok(Self::Agy),
            "pi" => Ok(Self::Pi),
            other => Err(format!(
                "invalid harness '{other}'; expected one of: codex, dsh, agy, pi"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentLifecycleStatus {
    Idle,
    Starting,
    Running,
    Paused,
    Degraded,
    Failed,
    Stopped,
}

impl AgentLifecycleStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "idle" => Ok(Self::Idle),
            "starting" => Ok(Self::Starting),
            "running" => Ok(Self::Running),
            "paused" => Ok(Self::Paused),
            "degraded" => Ok(Self::Degraded),
            "failed" => Ok(Self::Failed),
            "stopped" => Ok(Self::Stopped),
            other => Err(format!("invalid lifecycle status '{other}'")),
        }
    }

    pub fn is_busy(self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentRole {
    Reader,
    Reviewer,
    Worker,
}

impl SubagentRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reader => "reader",
            Self::Reviewer => "reviewer",
            Self::Worker => "worker",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "reader" => Ok(Self::Reader),
            "reviewer" => Ok(Self::Reviewer),
            "worker" => Ok(Self::Worker),
            other => Err(format!(
                "invalid subagent role '{other}'; expected reader, reviewer, or worker"
            )),
        }
    }
}

pub fn validate_project_segment(project: &str) -> Result<(), String> {
    if project.is_empty()
        || project.len() > 64
        || project == "."
        || project == ".."
        || project.starts_with('-')
        || !project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(
            "project name must be 1..=64 ASCII alphanumeric, '-', or '_' characters (cannot start with '-')".into(),
        );
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ManagedPaths {
    pub data_root: PathBuf,
}

impl ManagedPaths {
    pub fn resolve(state_dir: &Path, override_dir: Option<&Path>) -> Self {
        if let Some(dir) = override_dir {
            return Self {
                data_root: dir.to_path_buf(),
            };
        }
        if let Some(env_dir) = std::env::var_os("MPA_DATA_DIR").filter(|p| !p.is_empty()) {
            return Self {
                data_root: PathBuf::from(env_dir),
            };
        }
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|p| !p.is_empty()) {
            return Self {
                data_root: PathBuf::from(xdg).join("my-power-agent"),
            };
        }
        if let Some(home) = std::env::var_os("HOME").filter(|p| !p.is_empty()) {
            return Self {
                data_root: PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("my-power-agent"),
            };
        }
        Self {
            data_root: state_dir.join("mpa-data"),
        }
    }

    pub fn project_workspace_root(&self, project: &str) -> Result<PathBuf, String> {
        validate_project_segment(project)?;
        Ok(self.data_root.join("workspaces").join(project))
    }

    pub fn hub_git_dir(&self, project: &str) -> Result<PathBuf, String> {
        validate_project_segment(project)?;
        Ok(self
            .data_root
            .join("workspaces")
            .join(project)
            .join("hub.git"))
    }

    pub fn agent_workspace_dir(&self, project: &str, agent_id: &str) -> Result<PathBuf, String> {
        validate_project_segment(project)?;
        validate_ai_agent_id(agent_id)?;
        Ok(self
            .data_root
            .join("workspaces")
            .join(project)
            .join("agents")
            .join(agent_id))
    }

    pub fn agent_branch_name(agent_id: &str) -> String {
        format!("mpa/agent-{agent_id}")
    }

    pub fn agent_log_path(&self, agent_id: &str) -> Result<PathBuf, String> {
        validate_ai_agent_id(agent_id)?;
        Ok(self
            .data_root
            .join("logs")
            .join(format!("agent-{agent_id}.log")))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HireLaunchContext {
    pub agent_id: String,
    pub project_name: String,
    pub harness: HarnessKind,
    pub is_leader: bool,
    pub role: String,
    pub model: Option<String>,
    pub sub_model: Option<String>,
    pub workspace_path: PathBuf,
    pub branch_name: String,
    pub session_nonce: String,
    pub credentials_path: PathBuf,
    pub memory_context_summary: Value,
}

pub type HookFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// Only a validated captain observation from this launch may accompany its
/// result. A switch can fail after the host has already reported a mismatch.
#[derive(Debug, Clone, Default)]
pub struct ResidentObservation(pub(crate) Option<Value>);

pub trait OrchestratorHooks: Send + Sync {
    fn attach_control_plane(&self, _cp: ControlPlaneHandle) {}
    fn attach_exec_manager(&self, _exec: Arc<ExecManager>) {}
    fn start_runtime(&self, _shutdown_rx: tokio::sync::watch::Receiver<bool>) {}
    fn shutdown_runtime<'a>(&'a self) -> HookFuture<'a, ()> {
        Box::pin(async move { Ok(()) })
    }
    fn on_agent_hired<'a>(&'a self, ctx: HireLaunchContext) -> HookFuture<'a, ()>;
    fn on_agent_switched<'a>(
        &'a self,
        agent_id: &'a str,
        harness: HarnessKind,
        model: Option<&'a str>,
        sub_model: Option<&'a str>,
    ) -> HookFuture<'a, ()>;
    fn on_agent_switched_with_recovery<'a>(
        &'a self,
        agent_id: &'a str,
        harness: HarnessKind,
        model: Option<&'a str>,
        sub_model: Option<&'a str>,
        _was_degraded_or_failed: bool,
    ) -> HookFuture<'a, ()> {
        self.on_agent_switched(agent_id, harness, model, sub_model)
    }
    fn on_agent_switched_with_observation<'a>(
        &'a self,
        agent_id: &'a str,
        harness: HarnessKind,
        model: Option<&'a str>,
        sub_model: Option<&'a str>,
        was_degraded_or_failed: bool,
        _observation: &'a mut ResidentObservation,
    ) -> HookFuture<'a, ()> {
        self.on_agent_switched_with_recovery(
            agent_id,
            harness,
            model,
            sub_model,
            was_degraded_or_failed,
        )
    }
    fn on_agent_fired<'a>(&'a self, agent_id: &'a str, project_name: &'a str)
        -> HookFuture<'a, ()>;
    fn on_agent_stopped<'a>(
        &'a self,
        agent_id: &'a str,
        project_name: &'a str,
    ) -> HookFuture<'a, ()> {
        self.on_agent_fired(agent_id, project_name)
    }
    /// Pin a live registry entry across the control plane's asynchronous checks.
    /// Backends without an atomic checked detach must reject a reviewed stop.
    fn review_host_stop(
        &self,
        _agent_id: &str,
        _project: &str,
        _session: &str,
        _pid: i64,
    ) -> Option<ReviewedHostStop> {
        None
    }
    /// Remove the pinned entry synchronously. Only the returned cleanup may
    /// run after nonce revocation, and it must never look up a host by ID.
    fn detach_reviewed_stop<'a>(
        &'a self,
        _agent_id: &'a str,
        _project: &'a str,
        _review: ReviewedHostStop,
    ) -> Option<HookFuture<'a, ()>> {
        None
    }
    fn on_agent_restarted<'a>(&'a self, agent_id: &'a str) -> HookFuture<'a, ()>;
    fn on_project_paused(&self, project_name: &str) -> Result<(), String>;
    fn on_project_resumed(&self, project_name: &str) -> Result<(), String>;
    fn on_project_aborted(&self, project_name: &str) -> Result<(), String>;
    fn prepare_promotion<'a>(&'a self, _agent_id: &'a str) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn on_leader_changed(&self, _project_name: &str, _new_leader_id: &str) -> Result<(), String> {
        Ok(())
    }
    fn is_host_running(&self, agent_id: &str) -> bool;
    fn is_subagent_host_running(&self, _agent_id: &str) -> bool {
        false
    }
    fn captain_host_pid(&self, _agent_id: &str) -> Option<u32> {
        None
    }
    fn subagent_host_pid(&self, _agent_id: &str) -> Option<u32> {
        None
    }
    fn captain_turn_active(&self, _agent_id: &str) -> bool {
        false
    }
    fn captain_wakeup_queue_len(&self, _agent_id: &str) -> usize {
        0
    }
    fn has_host_override(&self, _harness: HarnessKind) -> bool {
        false
    }
    fn dispatch_subagent<'a>(&'a self, rec: SubagentRecord) -> HookFuture<'a, SubagentRecord> {
        Box::pin(async move { Ok(rec) })
    }
    fn cancel_subagent<'a>(
        &'a self,
        _captain_id: &'a str,
        _subagent_id: &'a str,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move { Ok(()) })
    }
    fn read_agent_logs(&self, agent_id: &str, tail_lines: usize) -> Result<Vec<String>, String>;
}

#[derive(Debug, Default)]
pub struct SkeletonOrchestratorHooks {
    running_hosts: RwLock<HashMap<String, HireLaunchContext>>,
    logs: RwLock<HashMap<String, Vec<String>>>,
}

impl SkeletonOrchestratorHooks {
    pub fn new() -> Self {
        Self::default()
    }

    fn append_log(&self, agent_id: &str, entry: String) {
        if let Ok(mut guard) = self.logs.write() {
            guard.entry(agent_id.to_owned()).or_default().push(entry);
        }
    }
}

impl OrchestratorHooks for SkeletonOrchestratorHooks {
    fn on_agent_hired<'a>(&'a self, ctx: HireLaunchContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let aid = ctx.agent_id.clone();
            let proj = ctx.project_name.clone();
            let harness = ctx.harness.as_str();
            self.append_log(
                &aid,
                format!("hired agent {aid} into project {proj} (harness={harness})"),
            );
            if let Ok(mut guard) = self.running_hosts.write() {
                guard.insert(aid, ctx);
            }
            Ok(())
        })
    }

    fn on_agent_switched<'a>(
        &'a self,
        agent_id: &'a str,
        harness: HarnessKind,
        model: Option<&'a str>,
        sub_model: Option<&'a str>,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.append_log(
                agent_id,
                format!(
                    "switched agent {agent_id} to harness={} model={:?} sub_model={:?}",
                    harness.as_str(),
                    model,
                    sub_model
                ),
            );
            if let Ok(mut guard) = self.running_hosts.write() {
                if let Some(ctx) = guard.get_mut(agent_id) {
                    ctx.harness = harness;
                    ctx.model = model.map(str::to_owned);
                    ctx.sub_model = sub_model.map(str::to_owned);
                }
            }
            Ok(())
        })
    }

    fn on_agent_fired<'a>(
        &'a self,
        agent_id: &'a str,
        project_name: &'a str,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(mut guard) = self.running_hosts.write() {
                guard.remove(agent_id);
            }
            self.append_log(
                agent_id,
                format!("fired agent {agent_id} from project {project_name}"),
            );
            Ok(())
        })
    }

    fn on_agent_stopped<'a>(
        &'a self,
        agent_id: &'a str,
        project_name: &'a str,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(mut guard) = self.running_hosts.write() {
                guard.remove(agent_id);
            }
            self.append_log(
                agent_id,
                format!("stopped agent {agent_id} on project {project_name}"),
            );
            Ok(())
        })
    }

    fn on_agent_restarted<'a>(&'a self, agent_id: &'a str) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.append_log(agent_id, format!("restarted agent {agent_id}"));
            Ok(())
        })
    }

    fn on_project_paused(&self, _project_name: &str) -> Result<(), String> {
        Ok(())
    }

    fn on_project_resumed(&self, _project_name: &str) -> Result<(), String> {
        Ok(())
    }

    fn on_project_aborted(&self, project_name: &str) -> Result<(), String> {
        if let Ok(mut guard) = self.running_hosts.write() {
            guard.retain(|_, ctx| ctx.project_name != project_name);
        }
        Ok(())
    }

    fn is_host_running(&self, _agent_id: &str) -> bool {
        // Skeleton hooks do not spawn real OS host processes (M4+ HarnessHost implements live hosts).
        false
    }

    fn read_agent_logs(&self, agent_id: &str, tail_lines: usize) -> Result<Vec<String>, String> {
        validate_ai_agent_id(agent_id)?;
        let guard = self
            .logs
            .read()
            .map_err(|_| "orchestrator logs lock poisoned".to_owned())?;
        let lines = guard.get(agent_id).cloned().unwrap_or_default();
        if tail_lines == 0 || lines.len() <= tail_lines {
            return Ok(lines);
        }
        Ok(lines[lines.len() - tail_lines..].to_vec())
    }
}

pub struct OrchestratorState {
    workspaces: crate::storage::WorkspaceLease,
    pub paths: ManagedPaths,
    hooks: Arc<dyn OrchestratorHooks>,
}

impl OrchestratorState {
    pub fn for_daemon(storage: &crate::storage::StorageGuard) -> Self {
        Self {
            workspaces: storage.workspaces.clone(),
            ..Self::new(storage.managed_paths())
        }
    }

    pub(crate) fn claim_workspaces(&self) -> Result<(), String> {
        self.workspaces
            .claim(&self.paths.data_root, true)
            .map_err(|e| e.to_string())
    }

    pub fn new(paths: ManagedPaths) -> Self {
        let hooks = LiveOrchestratorHooks::new(paths.clone());
        Self {
            paths,
            hooks,
            workspaces: Default::default(),
        }
    }

    pub fn with_hooks(paths: ManagedPaths, hooks: Arc<dyn OrchestratorHooks>) -> Self {
        Self {
            paths,
            hooks,
            workspaces: Default::default(),
        }
    }

    pub fn hooks(&self) -> &Arc<dyn OrchestratorHooks> {
        &self.hooks
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        if (meta.permissions().mode() & 0o111) == 0 {
            return false;
        }
        let Ok(cstr) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        unsafe { libc::access(cstr.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_harness_binary_in_path(
    harness: HarnessKind,
    path_var: Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    let binary_name = harness.as_str();
    let Some(path_var) = path_var.filter(|v| !v.is_empty()) else {
        return Err(format!(
            "harness binary '{binary_name}' not found (PATH is unset or empty)"
        ));
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Ok(candidate);
        }
    }
    Err(format!(
        "harness binary '{binary_name}' not found or not executable on PATH"
    ))
}

fn parse_nvm_node_semver(dir_name: &str) -> Option<(u64, u64, u64)> {
    let trimmed = dir_name.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn find_nvm_dsh_candidate(home_dir: &Path) -> Option<PathBuf> {
    struct NvmNodeDir {
        semver: Option<(u64, u64, u64)>,
        name: String,
        path: PathBuf,
    }
    let nvm_root = home_dir.join(".nvm/versions/node");
    let entries = std::fs::read_dir(&nvm_root).ok()?;
    let mut dirs: Vec<NvmNodeDir> = entries
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .filter(|p| p.is_dir())
        .map(|path| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let semver = parse_nvm_node_semver(&name);
            NvmNodeDir { semver, name, path }
        })
        .collect();
    // Prefer highest numeric semver (major, minor, patch) descending.
    dirs.sort_by(|a, b| (b.semver, &b.name).cmp(&(a.semver, &a.name)));
    for entry in dirs {
        let candidate = entry.path.join("bin/dsh");
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn find_harness_binary_with_overrides(
    harness: HarnessKind,
    path_var: Option<std::ffi::OsString>,
    home_var: Option<std::ffi::OsString>,
    pi_bin_override: Option<std::ffi::OsString>,
    codex_bin_override: Option<std::ffi::OsString>,
    agy_bin_override: Option<std::ffi::OsString>,
    dsh_bin_override: Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    if harness == HarnessKind::Pi {
        if let Some(p) = pi_bin_override.filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if is_executable_file(&pb) {
                return Ok(pb);
            }
            return Err(format!(
                "harness binary 'pi' from MPA_PI_BIN ('{}') not found or not executable",
                pb.display()
            ));
        }
    }
    if harness == HarnessKind::Codex {
        if let Some(p) = codex_bin_override.filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if is_executable_file(&pb) {
                return Ok(pb);
            }
            return Err(format!(
                "harness binary 'codex' from MPA_CODEX_BIN ('{}') not found or not executable",
                pb.display()
            ));
        }
    }
    if harness == HarnessKind::Agy {
        if let Some(p) = agy_bin_override.filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if is_executable_file(&pb) {
                return Ok(pb);
            }
            return Err(format!(
                "harness binary 'agy' from MPA_AGY_BIN ('{}') not found or not executable",
                pb.display()
            ));
        }
    }
    if harness == HarnessKind::Dsh {
        if let Some(p) = dsh_bin_override.filter(|v| !v.is_empty()) {
            let pb = PathBuf::from(p);
            if is_executable_file(&pb) {
                return Ok(pb);
            }
            return Err(format!(
                "harness binary 'dsh' from MPA_DSH_BIN ('{}') not found or not executable",
                pb.display()
            ));
        }
    }
    if let Ok(found) = find_harness_binary_in_path(harness, path_var) {
        return Ok(found);
    }
    if harness == HarnessKind::Pi {
        if let Some(home) = home_var.as_ref().filter(|v| !v.is_empty()) {
            let home_dir = PathBuf::from(home);
            for candidate in [
                home_dir.join(".local/bin/pi"),
                home_dir.join(".pi/agent/bin/pi"),
            ] {
                if is_executable_file(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    if harness == HarnessKind::Codex {
        if let Some(home) = home_var.as_ref().filter(|v| !v.is_empty()) {
            let home_dir = PathBuf::from(home);
            for candidate in [
                home_dir.join(".local/bin/codex"),
                home_dir.join(".npm-global/bin/codex"),
            ] {
                if is_executable_file(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    if harness == HarnessKind::Agy {
        if let Some(home) = home_var.as_ref().filter(|v| !v.is_empty()) {
            let home_dir = PathBuf::from(home);
            for candidate in [
                home_dir.join(".local/bin/agy"),
                home_dir.join(".npm-global/bin/agy"),
            ] {
                if is_executable_file(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    if harness == HarnessKind::Dsh {
        if let Some(home) = home_var.as_ref().filter(|v| !v.is_empty()) {
            let home_dir = PathBuf::from(home);
            for candidate in [
                home_dir.join(".local/bin/dsh"),
                home_dir.join(".dsh/bin/dsh"),
                home_dir.join(".npm-global/bin/dsh"),
            ] {
                if is_executable_file(&candidate) {
                    return Ok(candidate);
                }
            }
            if let Some(nvm_dsh) = find_nvm_dsh_candidate(&home_dir) {
                return Ok(nvm_dsh);
            }
        }
    }
    Err(format!(
        "harness binary '{}' not found or not executable on PATH",
        harness.as_str()
    ))
}

#[cfg_attr(not(test), allow(dead_code))]
fn find_harness_binary(
    harness: HarnessKind,
    path_var: Option<std::ffi::OsString>,
    home_var: Option<std::ffi::OsString>,
    pi_bin_override: Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    find_harness_binary_with_overrides(
        harness,
        path_var,
        home_var,
        pi_bin_override,
        None,
        None,
        None,
    )
}

pub fn ensure_harness_binary_available(harness: HarnessKind) -> Result<PathBuf, String> {
    find_harness_binary_with_overrides(
        harness,
        std::env::var_os("PATH"),
        std::env::var_os("HOME"),
        std::env::var_os("MPA_PI_BIN"),
        std::env::var_os("MPA_CODEX_BIN"),
        std::env::var_os("MPA_AGY_BIN"),
        std::env::var_os("MPA_DSH_BIN"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU32 = AtomicU32::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "mpa-orch-mod-{label}-{}-{nanos:x}-{seq:x}",
                std::process::id()
            ));
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn harness_binary_probe_checks_executable_and_rejects_dangling_symlinks() {
        let dir = TempDir::new("bin-probe");
        let bin_dir = dir.0.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();

        // Missing binary fails even when PATH is set.
        let path_val = Some(bin_dir.clone().into_os_string());
        assert!(find_harness_binary_in_path(HarnessKind::Codex, path_val.clone()).is_err());
        assert!(find_harness_binary_in_path(HarnessKind::Codex, None).is_err());

        // Non-executable file fails.
        let codex = bin_dir.join("codex");
        std::fs::write(&codex, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&codex).unwrap().permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&codex, perms).unwrap();
        assert!(find_harness_binary_in_path(HarnessKind::Codex, path_val.clone()).is_err());

        // Executable file passes.
        let mut perms = std::fs::metadata(&codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&codex, perms).unwrap();
        assert_eq!(
            find_harness_binary_in_path(HarnessKind::Codex, path_val.clone()).unwrap(),
            codex
        );

        // Dangling symlink fails (T2-F17-05).
        let agy_link = bin_dir.join("agy");
        std::os::unix::fs::symlink("/nonexistent/missing-agy", &agy_link).unwrap();
        assert!(find_harness_binary_in_path(HarnessKind::Agy, path_val).is_err());
    }

    #[test]
    fn pi_binary_probe_falls_back_to_home_local_and_pi_agent_bin() {
        let dir = TempDir::new("pi-home-probe");
        let empty_path = Some(dir.0.join("empty-bin").into_os_string());
        std::fs::create_dir_all(dir.0.join("empty-bin")).unwrap();

        let home_dir = dir.0.join("home");
        let local_pi = home_dir.join(".local/bin/pi");
        std::fs::create_dir_all(local_pi.parent().unwrap()).unwrap();
        std::fs::write(&local_pi, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&local_pi).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&local_pi, perms).unwrap();

        assert_eq!(
            find_harness_binary(
                HarnessKind::Pi,
                empty_path.clone(),
                Some(home_dir.clone().into_os_string()),
                None,
            )
            .unwrap(),
            local_pi
        );

        // Remove ~/.local/bin/pi and verify ~/.pi/agent/bin/pi fallback
        std::fs::remove_file(&local_pi).unwrap();
        let agent_pi = home_dir.join(".pi/agent/bin/pi");
        std::fs::create_dir_all(agent_pi.parent().unwrap()).unwrap();
        std::fs::write(&agent_pi, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&agent_pi).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&agent_pi, perms).unwrap();

        assert_eq!(
            find_harness_binary(
                HarnessKind::Pi,
                empty_path,
                Some(home_dir.into_os_string()),
                None,
            )
            .unwrap(),
            agent_pi
        );
    }

    #[test]
    fn dsh_binary_probe_checks_override_and_nvm_fallback() {
        let dir = TempDir::new("dsh-nvm-probe");
        let empty_path = Some(dir.0.join("empty-bin").into_os_string());
        std::fs::create_dir_all(dir.0.join("empty-bin")).unwrap();

        let home_dir = dir.0.join("home");
        let nvm_v9 = home_dir.join(".nvm/versions/node/v9.11.2/bin/dsh");
        let nvm_old = home_dir.join(".nvm/versions/node/v20.10.0/bin/dsh");
        let nvm_v24_3 = home_dir.join(".nvm/versions/node/v24.3.0/bin/dsh");
        let nvm_new = home_dir.join(".nvm/versions/node/v24.21.0/bin/dsh");
        for p in [&nvm_v9, &nvm_old, &nvm_v24_3, &nvm_new] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "#!/bin/sh\nexit 0\n").unwrap();
            let mut perms = std::fs::metadata(p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(p, perms).unwrap();
        }

        // Prefers highest numeric semver nvm node version (v24.21.0 beats v9.11.2 and v24.3.0).
        assert_eq!(
            find_harness_binary_with_overrides(
                HarnessKind::Dsh,
                empty_path.clone(),
                Some(home_dir.clone().into_os_string()),
                None,
                None,
                None,
                None,
            )
            .unwrap(),
            nvm_new
        );

        // MPA_DSH_BIN override takes precedence.
        let override_dsh = dir.0.join("custom-dsh");
        std::fs::write(&override_dsh, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&override_dsh).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&override_dsh, perms).unwrap();
        assert_eq!(
            find_harness_binary_with_overrides(
                HarnessKind::Dsh,
                empty_path.clone(),
                Some(home_dir.clone().into_os_string()),
                None,
                None,
                None,
                Some(override_dsh.clone().into_os_string()),
            )
            .unwrap(),
            override_dsh
        );

        // Non-executable MPA_DSH_BIN fails closed.
        let bad_dsh = dir.0.join("bad-dsh");
        std::fs::write(&bad_dsh, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(find_harness_binary_with_overrides(
            HarnessKind::Dsh,
            empty_path,
            Some(home_dir.into_os_string()),
            None,
            None,
            None,
            Some(bad_dsh.into_os_string()),
        )
        .is_err());
    }
}
