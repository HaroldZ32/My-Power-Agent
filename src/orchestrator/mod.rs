pub mod exec;

use crate::memory::config::{ensure_private_dir, validate_ai_agent_id};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, RwLock};

pub const MAX_SUBAGENTS_PER_CAPTAIN: usize = 8;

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

pub fn validate_git_branch_name(branch: &str) -> Result<(), String> {
    if branch.is_empty() || branch.len() > 256 {
        return Err("git branch name must be 1..=256 characters".into());
    }
    if branch == "@"
        || branch.starts_with('-')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.ends_with(".lock")
        || branch.contains("..")
        || branch.contains("@{")
    {
        return Err(format!("invalid git branch name '{branch}'"));
    }
    if branch.chars().any(|c| {
        c.is_whitespace()
            || (c as u32) < 0x20
            || c == '\x7f'
            || matches!(c, '~' | '^' | ':' | '\\' | '*' | '?' | '[')
    }) {
        return Err(format!("invalid git branch name '{branch}'"));
    }
    if branch
        .split('/')
        .any(|seg| seg.is_empty() || seg.starts_with('.') || seg.ends_with(".lock"))
    {
        return Err(format!("invalid git branch name '{branch}'"));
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

pub trait OrchestratorHooks: Send + Sync {
    fn on_agent_hired<'a>(&'a self, ctx: HireLaunchContext) -> HookFuture<'a, ()>;
    fn on_agent_switched<'a>(
        &'a self,
        agent_id: &'a str,
        harness: HarnessKind,
        model: Option<&'a str>,
        sub_model: Option<&'a str>,
    ) -> HookFuture<'a, ()>;
    fn on_agent_fired<'a>(&'a self, agent_id: &'a str, project_name: &'a str)
        -> HookFuture<'a, ()>;
    fn on_agent_restarted<'a>(&'a self, agent_id: &'a str) -> HookFuture<'a, ()>;
    fn on_project_paused(&self, project_name: &str) -> Result<(), String>;
    fn on_project_resumed(&self, project_name: &str) -> Result<(), String>;
    fn on_project_aborted(&self, project_name: &str) -> Result<(), String>;
    fn is_host_running(&self, agent_id: &str) -> bool;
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
    pub paths: ManagedPaths,
    hooks: Arc<dyn OrchestratorHooks>,
}

impl OrchestratorState {
    pub fn new(paths: ManagedPaths) -> Self {
        Self {
            paths,
            hooks: Arc::new(SkeletonOrchestratorHooks::new()),
        }
    }

    pub fn with_hooks(paths: ManagedPaths, hooks: Arc<dyn OrchestratorHooks>) -> Self {
        Self { paths, hooks }
    }

    pub fn hooks(&self) -> &Arc<dyn OrchestratorHooks> {
        &self.hooks
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitWorkspaceStatus {
    pub is_git_repo: bool,
    pub has_head: bool,
    pub dirty_files: Vec<String>,
    pub unpushed_commits: usize,
    pub unmerged_to_hub: usize,
}

fn run_git(args: &[&str], dir: Option<&Path>) -> Result<std::process::Output, String> {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    cmd.args(args);
    cmd.output()
        .map_err(|err| format!("failed to execute git {}: {err}", args.join(" ")))
}

fn git_stdout_trimmed(args: &[&str], dir: Option<&Path>) -> Result<String, String> {
    let out = run_git(args, dir)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {} failed: {}", args.join(" "), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn git_identity_missing(repo: &Path) -> bool {
    let name_ok = run_git(&["config", "--get", "user.name"], Some(repo))
        .map(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false);
    let email_ok = run_git(&["config", "--get", "user.email"], Some(repo))
        .map(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false);
    !(name_ok && email_ok)
}

fn git_commit_with_fallback(repo: &Path, message: &str, allow_empty: bool) -> Result<(), String> {
    let mut args: Vec<&str> = Vec::new();
    if git_identity_missing(repo) {
        args.extend([
            "-c",
            "user.name=My-Power-Agent",
            "-c",
            "user.email=mpa@local",
        ]);
    }
    args.push("commit");
    if allow_empty {
        args.push("--allow-empty");
    }
    args.extend(["-m", message]);
    let out = run_git(&args, Some(repo))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git commit failed: {}", stderr.trim()));
    }
    Ok(())
}

pub fn inspect_git_workspace(
    workspace: &Path,
    branch: Option<&str>,
) -> Result<GitWorkspaceStatus, String> {
    if let Some(b) = branch {
        validate_git_branch_name(b)?;
    }
    if !workspace.exists() {
        return Ok(GitWorkspaceStatus::default());
    }
    let inside = run_git(&["rev-parse", "--is-inside-work-tree"], Some(workspace))?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return Ok(GitWorkspaceStatus::default());
    }

    let status_out = run_git(&["status", "--porcelain"], Some(workspace))?;
    if !status_out.status.success() {
        return Err(format!(
            "git status failed: {}",
            String::from_utf8_lossy(&status_out.stderr).trim()
        ));
    }
    let dirty_files: Vec<String> = String::from_utf8_lossy(&status_out.stdout)
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();

    let has_head = run_git(&["rev-parse", "--verify", "HEAD"], Some(workspace))?
        .status
        .success();

    let mut unpushed_commits = 0usize;
    let mut unmerged_to_hub = 0usize;

    if has_head {
        let mut revs_to_check: Vec<&str> = vec!["HEAD"];
        if let Some(b) = branch {
            if b != "HEAD"
                && run_git(&["rev-parse", "--verify", b], Some(workspace))?
                    .status
                    .success()
            {
                revs_to_check.push(b);
            }
        }

        let has_upstream = run_git(
            &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
            Some(workspace),
        )?
        .status
        .success();
        if has_upstream {
            if let Ok(cnt) =
                git_stdout_trimmed(&["rev-list", "--count", "@{u}..HEAD"], Some(workspace))
            {
                unpushed_commits = unpushed_commits.max(cnt.parse().unwrap_or(0));
            }
        }
        if run_git(&["remote", "get-url", "origin"], Some(workspace))?
            .status
            .success()
        {
            for rev in &revs_to_check {
                if let Ok(cnt) = git_stdout_trimmed(
                    &["rev-list", "--count", rev, "--not", "--remotes=origin"],
                    Some(workspace),
                ) {
                    unpushed_commits = unpushed_commits.max(cnt.parse().unwrap_or(0));
                }
            }
        }

        for base_ref in ["origin/HEAD", "origin/main", "origin/master"] {
            if run_git(&["rev-parse", "--verify", base_ref], Some(workspace))?
                .status
                .success()
            {
                for rev in &revs_to_check {
                    if let Ok(cnt) = git_stdout_trimmed(
                        &["rev-list", "--count", &format!("{base_ref}..{rev}")],
                        Some(workspace),
                    ) {
                        unmerged_to_hub = unmerged_to_hub.max(cnt.parse().unwrap_or(0));
                    }
                }
                break;
            }
        }
    }

    Ok(GitWorkspaceStatus {
        is_git_repo: true,
        has_head,
        dirty_files,
        unpushed_commits,
        unmerged_to_hub,
    })
}

pub fn ensure_project_git_ready(location: &Path, snapshot: bool) -> Result<(), String> {
    if !location.is_dir() {
        return Err(format!(
            "project location '{}' is not an existing directory",
            location.display()
        ));
    }
    let status = inspect_git_workspace(location, None)?;
    if !status.is_git_repo {
        let init = run_git(&["init"], Some(location))?;
        if !init.status.success() {
            return Err(format!(
                "git init failed: {}",
                String::from_utf8_lossy(&init.stderr).trim()
            ));
        }
        let add = run_git(&["add", "-A"], Some(location))?;
        if !add.status.success() {
            return Err(format!(
                "git add failed: {}",
                String::from_utf8_lossy(&add.stderr).trim()
            ));
        }
        git_commit_with_fallback(location, "chore: initial mpa project snapshot", true)?;
        return Ok(());
    }

    if !status.has_head {
        if !status.dirty_files.is_empty() && !snapshot {
            return Err(
                "working tree has uncommitted changes; commit/stash first or pass --snapshot"
                    .into(),
            );
        }
        let add = run_git(&["add", "-A"], Some(location))?;
        if !add.status.success() {
            return Err(format!(
                "git add failed: {}",
                String::from_utf8_lossy(&add.stderr).trim()
            ));
        }
        git_commit_with_fallback(location, "chore: initial mpa project snapshot", true)?;
        return Ok(());
    }

    if !status.dirty_files.is_empty() {
        if !snapshot {
            return Err(
                "working tree has uncommitted changes; commit/stash first or pass --snapshot"
                    .into(),
            );
        }
        let add = run_git(&["add", "-A"], Some(location))?;
        if !add.status.success() {
            return Err(format!(
                "git add failed: {}",
                String::from_utf8_lossy(&add.stderr).trim()
            ));
        }
        git_commit_with_fallback(location, "chore: mpa project snapshot", false)?;
    }
    Ok(())
}

pub fn init_bare_hub(location: &Path, hub_git: &Path) -> Result<(), String> {
    if let Some(parent) = hub_git.parent() {
        ensure_private_dir(parent).map_err(|e| format!("failed to create hub parent dir: {e}"))?;
    }
    if hub_git.exists() {
        let check = run_git(&["rev-parse", "--is-bare-repository"], Some(hub_git))?;
        if check.status.success() && String::from_utf8_lossy(&check.stdout).trim() == "true" {
            return Ok(());
        }
        return Err(format!(
            "hub path '{}' already exists and is not a bare repository",
            hub_git.display()
        ));
    }
    let out = Command::new("git")
        .arg("clone")
        .arg("--bare")
        .arg(location)
        .arg(hub_git)
        .output()
        .map_err(|e| format!("failed to run git clone --bare: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git clone --bare failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

pub fn clone_agent_workspace(hub_git: &Path, workspace: &Path, branch: &str) -> Result<(), String> {
    validate_git_branch_name(branch)?;
    if let Some(parent) = workspace.parent() {
        ensure_private_dir(parent)
            .map_err(|e| format!("failed to create workspace parent dir: {e}"))?;
    }
    if !workspace.exists() {
        let out = Command::new("git")
            .arg("clone")
            .arg("--local")
            .arg(hub_git)
            .arg(workspace)
            .output()
            .map_err(|e| format!("failed to run git clone --local: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git clone --local failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    let checkout = run_git(&["checkout", "-B", branch], Some(workspace))?;
    if !checkout.status.success() {
        return Err(format!(
            "git checkout -B {branch} failed: {}",
            String::from_utf8_lossy(&checkout.stderr).trim()
        ));
    }
    Ok(())
}

pub fn apply_hub_branch_to_origin(
    hub_git: &Path,
    origin_repo: &Path,
    branch: &str,
) -> Result<(), String> {
    validate_git_branch_name(branch)?;
    let status = inspect_git_workspace(origin_repo, None)?;
    if !status.is_git_repo {
        return Err(format!(
            "origin repository '{}' is not a git repo",
            origin_repo.display()
        ));
    }
    if !status.dirty_files.is_empty() {
        return Err(
            "origin repository has uncommitted changes; commit or stash before applying".into(),
        );
    }
    let hub_str = hub_git.to_string_lossy().to_string();
    let fetch = run_git(&["fetch", "--", &hub_str, branch], Some(origin_repo))?;
    if !fetch.status.success() {
        return Err(format!(
            "git fetch from hub failed: {}",
            String::from_utf8_lossy(&fetch.stderr).trim()
        ));
    }
    let mut merge_args = Vec::new();
    if git_identity_missing(origin_repo) {
        merge_args.extend([
            "-c",
            "user.name=My-Power-Agent",
            "-c",
            "user.email=mpa@local",
        ]);
    }
    merge_args.extend(["merge", "--no-edit", "FETCH_HEAD"]);
    let merge = run_git(&merge_args, Some(origin_repo))?;
    if !merge.status.success() {
        return Err(format!(
            "git merge FETCH_HEAD failed: {}",
            String::from_utf8_lossy(&merge.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir()
                .join(format!("mpa-orch-{label}-{}-{nanos}", std::process::id()));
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
    fn git_project_hub_clone_and_apply_roundtrip() {
        let root = TempDir::new("roundtrip");
        let origin = root.0.join("origin");
        let hub = root.0.join("workspaces/proj/hub.git");
        let ws = root.0.join("workspaces/proj/agents/1");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(origin.join("README.md"), "hello\n").unwrap();

        ensure_project_git_ready(&origin, false).unwrap();
        init_bare_hub(&origin, &hub).unwrap();
        clone_agent_workspace(&hub, &ws, "mpa/agent-1").unwrap();

        let clean = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert!(clean.is_git_repo);
        assert!(clean.has_head);
        assert!(clean.dirty_files.is_empty());
        assert_eq!(clean.unpushed_commits, 0);

        std::fs::write(ws.join("feature.txt"), "work\n").unwrap();
        let dirty = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert_eq!(dirty.dirty_files.len(), 1);

        run_git(&["add", "feature.txt"], Some(&ws)).unwrap();
        git_commit_with_fallback(&ws, "feat: add feature", false).unwrap();
        let unpushed = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert!(unpushed.dirty_files.is_empty());
        assert_eq!(unpushed.unpushed_commits, 1);

        run_git(&["push", "origin", "mpa/agent-1"], Some(&ws)).unwrap();
        let pushed = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert_eq!(pushed.unpushed_commits, 0);
        assert_eq!(pushed.unmerged_to_hub, 1);

        apply_hub_branch_to_origin(&hub, &origin, "mpa/agent-1").unwrap();
        assert_eq!(
            std::fs::read_to_string(origin.join("feature.txt")).unwrap(),
            "work\n"
        );
    }

    #[test]
    fn validates_git_branch_names_and_detects_detached_head_commits() {
        for bad in [
            "",
            "-foo",
            "--upload-pack=/bin/false",
            "/leading",
            "trailing/",
            "a//b",
            "a..b",
            "a@{0}",
            "a b",
            "a\nb",
            "a~1",
            "a^2",
            "a:b",
            "a\\b",
            "a*b",
            "a?b",
            "a[0]",
            "a.",
            "a.lock",
            "a/.hidden",
            "a.lock/b",
            "@",
        ] {
            assert!(
                validate_git_branch_name(bad).is_err(),
                "expected branch {bad:?} to be rejected"
            );
        }
        for good in ["main", "develop", "mpa/agent-1", "feat/v1.2_3"] {
            assert!(
                validate_git_branch_name(good).is_ok(),
                "expected branch {good:?} to be accepted"
            );
        }

        let root = TempDir::new("detached");
        let origin = root.0.join("origin");
        let hub = root.0.join("workspaces/proj/hub.git");
        let ws = root.0.join("workspaces/proj/agents/1");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(origin.join("README.md"), "hello\n").unwrap();
        ensure_project_git_ready(&origin, false).unwrap();
        init_bare_hub(&origin, &hub).unwrap();
        clone_agent_workspace(&hub, &ws, "mpa/agent-1").unwrap();

        // Rejects --upload-pack before invoking git even on dirty/non-repo paths
        let inject_err =
            apply_hub_branch_to_origin(&hub, &origin, "--upload-pack=/bin/false").unwrap_err();
        assert!(
            inject_err.contains("invalid git branch name"),
            "{inject_err}"
        );

        // Detached HEAD with local commit must report unpushed and unmerged
        let detach = run_git(&["checkout", "--detach", "HEAD"], Some(&ws)).unwrap();
        assert!(detach.status.success());
        std::fs::write(ws.join("orphan.txt"), "detached\n").unwrap();
        run_git(&["add", "orphan.txt"], Some(&ws)).unwrap();
        git_commit_with_fallback(&ws, "feat: detached commit", false).unwrap();

        let status = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert!(status.unpushed_commits >= 1, "{status:?}");
        assert!(status.unmerged_to_hub >= 1, "{status:?}");
    }
}
