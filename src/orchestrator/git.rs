pub mod delivery;
pub(crate) mod import;
pub(crate) mod local;
use crate::memory::config::ensure_private_dir;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitWorkspaceStatus {
    pub is_git_repo: bool,
    pub has_head: bool,
    pub dirty_files: Vec<String>,
    pub unpushed_commits: usize,
    pub unmerged_to_hub: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitDetailedStatus {
    pub is_git_repo: bool,
    pub has_head: bool,
    pub current_branch: Option<String>,
    pub head_sha: Option<String>,
    pub origin_url: Option<String>,
    pub origin_matches_hub: bool,
    pub integration_branch: Option<String>,
    pub dirty_files: Vec<String>,
    pub unpushed_commits: usize,
    pub unmerged_to_hub: usize,
    pub behind_hub: usize,
    pub hub_branches: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitSyncAction {
    Fetch,
    Push,
    Merge,
}

impl GitSyncAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fetch => "fetch",
            Self::Push => "push",
            Self::Merge => "merge",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fetch" => Ok(Self::Fetch),
            "push" => Ok(Self::Push),
            "merge" => Ok(Self::Merge),
            other => Err(format!(
                "invalid git sync action '{other}'; expected one of: fetch, push, merge"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitSyncResult {
    pub action: String,
    pub branch: Option<String>,
    pub head_sha: Option<String>,
    pub updated: bool,
    pub message: String,
}

pub(crate) fn run_git(args: &[&str], dir: Option<&Path>) -> Result<Output, String> {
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
    let mut args: Vec<&str> = vec![
        "--git-dir=.git",
        "--work-tree=.",
        "-c",
        "commit.gpgsign=false",
    ];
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

fn has_merge_head(repo: &Path) -> Result<bool, String> {
    let out = run_git(&["rev-parse", "-q", "--verify", "MERGE_HEAD"], Some(repo))?;
    Ok(out.status.success())
}

fn abort_merge_if_active(repo: &Path) -> Result<(), String> {
    if has_merge_head(repo)? {
        let abort = run_git(&["merge", "--abort"], Some(repo))?;
        if !abort.status.success() {
            return Err(String::from_utf8_lossy(&abort.stderr).trim().to_owned());
        }
    }
    Ok(())
}

fn canonicalize_local_git_remote(remote_url: &str, workspace: &Path) -> Result<PathBuf, String> {
    let trimmed = remote_url.trim();
    if trimmed.is_empty() {
        return Err("empty git remote URL".into());
    }
    let path_part = if let Some(stripped) = trimmed.strip_prefix("file://") {
        stripped
    } else if trimmed.contains("://") {
        return Err(format!("external git remote URL '{trimmed}' is forbidden"));
    } else {
        trimmed
    };
    let raw_path = Path::new(path_part);
    let joined = if raw_path.is_relative() {
        workspace.join(raw_path)
    } else {
        raw_path.to_path_buf()
    };
    std::fs::canonicalize(&joined).map_err(|e| {
        format!(
            "failed to canonicalize git remote '{}' (resolved '{}'): {e}",
            trimmed,
            joined.display()
        )
    })
}

pub(super) fn verify_origin_matches_hub(
    workspace: &Path,
    hub_git: &Path,
) -> Result<PathBuf, String> {
    let canon_hub = std::fs::canonicalize(hub_git).map_err(|e| {
        format!(
            "failed to canonicalize hub.git path '{}': {e}",
            hub_git.display()
        )
    })?;
    let origin_url = git_stdout_trimmed(&["remote", "get-url", "origin"], Some(workspace))
        .map_err(|e| format!("workspace missing 'origin' remote: {e}"))?;
    let canon_origin = canonicalize_local_git_remote(&origin_url, workspace)?;
    if canon_origin != canon_hub {
        return Err(format!(
            "origin_remote_mismatch: workspace origin '{}' does not match hub '{}'",
            canon_origin.display(),
            canon_hub.display()
        ));
    }
    Ok(canon_hub)
}

fn resolve_integration_branch(
    workspace: &Path,
    hub_git: Option<&Path>,
) -> Result<Option<String>, String> {
    if let Some(hub) = hub_git {
        if hub.exists() {
            if let Ok(hub_branch) =
                git_stdout_trimmed(&["symbolic-ref", "--short", "HEAD"], Some(hub))
            {
                if !hub_branch.is_empty() && validate_git_branch_name(&hub_branch).is_ok() {
                    let candidate = format!("origin/{hub_branch}");
                    if run_git(&["rev-parse", "--verify", &candidate], Some(workspace))?
                        .status
                        .success()
                    {
                        return Ok(Some(candidate));
                    }
                }
            }
        }
    }
    for base_ref in ["origin/HEAD", "origin/main", "origin/master"] {
        if run_git(&["rev-parse", "--verify", base_ref], Some(workspace))?
            .status
            .success()
        {
            return Ok(Some(base_ref.to_owned()));
        }
    }
    Ok(None)
}

fn inspect_git_workspace_inner(
    workspace: &Path,
    hub_git: Option<&Path>,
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
        let mut local_revs: Vec<String> = vec!["HEAD".to_owned()];
        let mut remote_branch_ref: Option<String> = None;
        if let Some(b) = branch {
            if b != "HEAD"
                && run_git(&["rev-parse", "--verify", b], Some(workspace))?
                    .status
                    .success()
            {
                local_revs.push(b.to_owned());
            }
            let rref = format!("refs/remotes/origin/{b}");
            if run_git(&["rev-parse", "--verify", &rref], Some(workspace))?
                .status
                .success()
            {
                remote_branch_ref = Some(rref);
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
            for rev in &local_revs {
                if let Ok(cnt) = git_stdout_trimmed(
                    &["rev-list", "--count", rev, "--not", "--remotes=origin"],
                    Some(workspace),
                ) {
                    unpushed_commits = unpushed_commits.max(cnt.parse().unwrap_or(0));
                }
            }
        }

        if let Some(base_ref) = resolve_integration_branch(workspace, hub_git)? {
            for rev in local_revs.iter().chain(remote_branch_ref.iter()) {
                if let Ok(cnt) = git_stdout_trimmed(
                    &["rev-list", "--count", &format!("{base_ref}..{rev}")],
                    Some(workspace),
                ) {
                    unmerged_to_hub = unmerged_to_hub.max(cnt.parse().unwrap_or(0));
                }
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

pub fn inspect_git_workspace(
    workspace: &Path,
    branch: Option<&str>,
) -> Result<GitWorkspaceStatus, String> {
    inspect_git_workspace_inner(workspace, None, branch)
}

pub fn check_agent_fire_git_safety(
    workspace: &Path,
    hub_git: Option<&Path>,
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

    if let Some(hub) = hub_git {
        if hub.exists() {
            verify_origin_matches_hub(workspace, hub)?;
            let _ = run_git(&["fetch", "--prune", "origin"], Some(workspace));
        }
    }

    let status = inspect_git_workspace_inner(workspace, hub_git, branch)?;
    if !status.dirty_files.is_empty() || status.unpushed_commits > 0 || status.unmerged_to_hub > 0 {
        return Err(format!(
            "git_workspace_not_clean:dirty={},unpushed={},unmerged={}",
            status.dirty_files.len(),
            status.unpushed_commits,
            status.unmerged_to_hub
        ));
    }
    Ok(status)
}

pub fn git_workspace_status(
    workspace: &Path,
    hub_git: Option<&Path>,
    assigned_branch: Option<&str>,
) -> Result<GitDetailedStatus, String> {
    if let Some(b) = assigned_branch {
        validate_git_branch_name(b)?;
    }
    if !workspace.exists() {
        return Ok(GitDetailedStatus::default());
    }
    let inside = run_git(&["rev-parse", "--is-inside-work-tree"], Some(workspace))?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return Ok(GitDetailedStatus::default());
    }

    let origin_url = git_stdout_trimmed(&["remote", "get-url", "origin"], Some(workspace)).ok();
    let origin_matches_hub = match hub_git {
        Some(hub) if hub.exists() => verify_origin_matches_hub(workspace, hub).is_ok(),
        _ => false,
    };

    if origin_matches_hub {
        let _ = run_git(&["fetch", "--prune", "origin"], Some(workspace));
    }

    let base = inspect_git_workspace_inner(workspace, hub_git, assigned_branch)?;
    let current_branch =
        git_stdout_trimmed(&["symbolic-ref", "--short", "HEAD"], Some(workspace)).ok();
    let head_sha = if base.has_head {
        git_stdout_trimmed(&["rev-parse", "HEAD"], Some(workspace)).ok()
    } else {
        None
    };

    let integration_branch = resolve_integration_branch(workspace, hub_git)?;
    let behind_hub = if base.has_head {
        if let Some(ref base_ref) = integration_branch {
            git_stdout_trimmed(
                &["rev-list", "--count", &format!("HEAD..{base_ref}")],
                Some(workspace),
            )
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
        } else {
            0
        }
    } else {
        0
    };

    let hub_branches = match hub_git {
        Some(hub) if hub.exists() => git_stdout_trimmed(
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
            Some(hub),
        )
        .map(|out| {
            out.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default(),
        _ => git_stdout_trimmed(
            &[
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/remotes/origin",
            ],
            Some(workspace),
        )
        .map(|out| {
            out.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "origin/HEAD")
                .map(|s| s.strip_prefix("origin/").unwrap_or(s).to_owned())
                .collect()
        })
        .unwrap_or_default(),
    };

    Ok(GitDetailedStatus {
        is_git_repo: base.is_git_repo,
        has_head: base.has_head,
        current_branch,
        head_sha,
        origin_url,
        origin_matches_hub,
        integration_branch,
        dirty_files: base.dirty_files,
        unpushed_commits: base.unpushed_commits,
        unmerged_to_hub: base.unmerged_to_hub,
        behind_hub,
        hub_branches,
    })
}

pub fn ensure_project_git_ready(location: &Path, snapshot: bool) -> Result<(), String> {
    if !location.is_dir() {
        return Err(format!(
            "project location '{}' is not an existing directory",
            location.display()
        ));
    }
    // Git normally walks up from -C. Even "git add -A" from an empty
    // child would then stage the entire parent, including unrelated files.
    if [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
    {
        return Err("unset Git workspace variables before importing a project".into());
    }
    let prefix = run_git(&["rev-parse", "--show-prefix"], Some(location))?;
    if prefix.status.success() && (prefix.stdout != b"\n" || !location.join(".git").exists()) {
        return Err("project_import_requires_repository_root".into());
    }
    let status = inspect_git_workspace(location, None)?;
    if !status.is_git_repo
        && (prefix.status.success() || location.join(".git").symlink_metadata().is_ok())
    {
        return Err("project_import_requires_repository_root".into());
    }
    if !status.is_git_repo {
        let init = run_git(&["init"], Some(location))?;
        if !init.status.success() {
            return Err(format!(
                "git init failed: {}",
                String::from_utf8_lossy(&init.stderr).trim()
            ));
        }
        let add = run_git(
            &["--git-dir=.git", "--work-tree=.", "add", "-A"],
            Some(location),
        )?;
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
        let add = run_git(
            &["--git-dir=.git", "--work-tree=.", "add", "-A"],
            Some(location),
        )?;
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
        let add = run_git(
            &["--git-dir=.git", "--work-tree=.", "add", "-A"],
            Some(location),
        )?;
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
    clone_hub(location, hub_git, false)
}

pub(crate) fn clone_hub(location: &Path, hub_git: &Path, head_only: bool) -> Result<(), String> {
    if let Some(parent) = hub_git.parent() {
        ensure_private_dir(parent).map_err(|e| format!("failed to create hub parent dir: {e}"))?;
    }
    if hub_git.exists() {
        if head_only {
            return Err(format!(
                "existing hub at {} cannot be reused for a new HEAD import",
                hub_git.display()
            ));
        }
        let check = run_git(&["rev-parse", "--is-bare-repository"], Some(hub_git))?;
        if check.status.success() && String::from_utf8_lossy(&check.stdout).trim() == "true" {
            let _ = run_git(&["remote", "remove", "origin"], Some(hub_git));
            return Ok(());
        }
        return Err(format!(
            "hub path '{}' already exists and is not a bare repository",
            hub_git.display()
        ));
    }
    let mut cmd = Command::new("git");
    cmd.args(["clone", "--bare"]);
    if head_only {
        // Local hardlink clones would also copy unreferenced (e.g. staged) blobs.
        cmd.args(["--no-local", "--single-branch", "--no-tags"]);
    }
    let out = cmd
        .arg("--")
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
    if head_only
        && !run_git(&["symbolic-ref", "-q", "HEAD"], Some(hub_git))?
            .status
            .success()
    {
        // A detached source HEAD needs a named branch for fresh worker clones.
        git_stdout_trimmed(&["branch", "main", "HEAD"], Some(hub_git))?;
        git_stdout_trimmed(&["symbolic-ref", "HEAD", "refs/heads/main"], Some(hub_git))?;
    }
    // Strip origin inside hub.git so the managed hub holds no external/origin remote references.
    let _ = run_git(&["remote", "remove", "origin"], Some(hub_git));
    Ok(())
}

// A member sandbox can write files but may not be able to update .git.
// Paths are literal existing files; do not include unrelated staged changes.
pub(super) async fn commit_work_files(
    workspace: &Path,
    branch: &str,
    order: &str,
    paths: &Value,
) -> Result<String, &'static str> {
    let requested = paths
        .as_array()
        .filter(|p| !p.is_empty() && p.len() <= 32)
        .ok_or("invalid_work_files")?;
    let mut files = Vec::new();
    for file in requested {
        let path = file.as_str().ok_or("invalid_work_files")?;
        let (_, target, normalized) =
            resolve_scoped_repo_path(workspace, Some(path)).map_err(|_| "invalid_work_files")?;
        if !target.is_file() || normalized.as_deref() != Some(path) {
            return Err("invalid_work_files");
        }
        files.push(path);
    }
    let git = |args: Vec<&str>| {
        let mut command = tokio::process::Command::new("git");
        command
            .current_dir(workspace)
            .args([
                "--literal-pathspecs",
                "-c",
                "user.name=MPA Agent",
                "-c",
                "user.email=mpa@local",
            ])
            .args(args)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        async move {
            let out = tokio::time::timeout(std::time::Duration::from_secs(10), command.output())
                .await
                .map_err(|_| "git_timeout")?
                .map_err(|_| "git_failed")?;
            if !out.status.success() {
                return Err("git_failed");
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        }
    };
    if git(vec!["branch", "--show-current"]).await? != branch {
        return Err("wrong_branch");
    }
    let mut add = vec!["add", "--intent-to-add", "--"];
    add.extend_from_slice(&files);
    git(add).await?;
    let subject = format!("work: deliver {order}");
    let mut commit = vec!["commit", "--only", "-m", &subject, "--"];
    commit.extend(files);
    git(commit).await?;
    git(vec!["rev-parse", "HEAD"]).await
}

// The isolated member may not be able to see the bare hub. Fetch into the
// exact server-selected ref from the host side. Never follow a workspace's
// configured push URL, force a ref update, update tags or touch the original.
pub(super) async fn publish_work_branch(
    workspace: &Path,
    hub: &Path,
    branch: &str,
    inspected: Option<&str>,
) -> Result<(), &'static str> {
    let source = std::path::absolute(workspace).map_err(|_| "workspace_missing")?;
    let reference = format!("refs/heads/{branch}");
    let mut git = tokio::process::Command::new("git");
    git.current_dir(hub)
        .args([
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--",
        ])
        .arg(source)
        .arg(format!("{}:{reference}", inspected.unwrap_or(&reference)))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let status = tokio::time::timeout(std::time::Duration::from_secs(15), git.status())
        .await
        .map_err(|_| "hub_push_timeout")?
        .map_err(|_| "hub_push_failed")?;
    if !status.success() {
        return Err("hub_push_failed");
    }
    Ok(())
}

pub(super) fn prepare_work_workspace(
    hub: &Path,
    workspace: &Path,
    branch: &str,
) -> Result<(), String> {
    if !workspace.exists() {
        return clone_agent_workspace(hub, workspace, branch);
    }
    verify_origin_matches_hub(workspace, hub)?;
    let current = run_git(&["branch", "--show-current"], Some(workspace))?;
    if !current.status.success() || String::from_utf8_lossy(&current.stdout).trim() != branch {
        return Err("unexpected work branch".into());
    }
    let fetched = run_git(&["fetch", "origin"], Some(workspace))?;
    if !fetched.status.success() {
        return Err("could not fetch work hub".into());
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
    } else {
        let inside = run_git(&["rev-parse", "--is-inside-work-tree"], Some(workspace))?;
        if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
            return Err(format!(
                "existing workspace '{}' is not a git repository",
                workspace.display()
            ));
        }
        verify_origin_matches_hub(workspace, hub_git)?;
        let fetch = run_git(&["fetch", "--prune", "origin"], Some(workspace))?;
        if !fetch.status.success() {
            return Err(format!(
                "git fetch --prune origin failed: {}",
                String::from_utf8_lossy(&fetch.stderr).trim()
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

pub fn sync_agent_with_hub(
    workspace: &Path,
    hub_git: &Path,
    assigned_branch: &str,
    action: GitSyncAction,
    target_branch: Option<&str>,
) -> Result<GitSyncResult, String> {
    validate_git_branch_name(assigned_branch)?;
    if let Some(tb) = target_branch {
        validate_git_branch_name(tb)?;
    }
    if !workspace.exists() {
        return Err(format!(
            "workspace '{}' does not exist",
            workspace.display()
        ));
    }
    let inside = run_git(&["rev-parse", "--is-inside-work-tree"], Some(workspace))?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return Err(format!(
            "workspace '{}' is not a git repository",
            workspace.display()
        ));
    }
    let bare = run_git(&["rev-parse", "--is-bare-repository"], Some(hub_git))?;
    if !bare.status.success() || String::from_utf8_lossy(&bare.stdout).trim() != "true" {
        return Err(format!(
            "hub path '{}' is not a bare git repository",
            hub_git.display()
        ));
    }

    verify_origin_matches_hub(workspace, hub_git)?;

    match action {
        GitSyncAction::Fetch => {
            let out = if let Some(tb) = target_branch {
                let refspec = format!("+refs/heads/{tb}:refs/remotes/origin/{tb}");
                run_git(&["fetch", "--prune", "origin", &refspec], Some(workspace))?
            } else {
                run_git(&["fetch", "--prune", "origin"], Some(workspace))?
            };
            if !out.status.success() {
                return Err(format!(
                    "git fetch failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let head_sha = git_stdout_trimmed(&["rev-parse", "HEAD"], Some(workspace)).ok();
            Ok(GitSyncResult {
                action: action.as_str().to_owned(),
                branch: target_branch.map(str::to_owned),
                head_sha,
                updated: true,
                message: match target_branch {
                    Some(tb) => format!("fetched branch '{tb}' from hub"),
                    None => "fetched all branches from hub".to_owned(),
                },
            })
        }
        GitSyncAction::Push => {
            let branch = target_branch.unwrap_or(assigned_branch);
            validate_git_branch_name(branch)?;
            let out = run_git(&["push", "-u", "--", "origin", branch], Some(workspace))?;
            if !out.status.success() {
                return Err(format!(
                    "git push origin {branch} failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let head_sha = git_stdout_trimmed(&["rev-parse", branch], Some(workspace))
                .or_else(|_| git_stdout_trimmed(&["rev-parse", "HEAD"], Some(workspace)))
                .ok();
            Ok(GitSyncResult {
                action: action.as_str().to_owned(),
                branch: Some(branch.to_owned()),
                head_sha,
                updated: true,
                message: format!("pushed '{branch}' to hub"),
            })
        }
        GitSyncAction::Merge => {
            let status =
                inspect_git_workspace_inner(workspace, Some(hub_git), Some(assigned_branch))?;
            if has_merge_head(workspace)? {
                return Err(
                    "workspace already has an in-progress merge (MERGE_HEAD present)".into(),
                );
            }
            if !status.dirty_files.is_empty() {
                return Err(
                    "workspace has uncommitted changes; commit or stash before merging".into(),
                );
            }
            let target = match target_branch {
                Some(tb) => tb.to_owned(),
                None => git_stdout_trimmed(&["symbolic-ref", "--short", "HEAD"], Some(hub_git))
                    .map_err(|_| {
                        "target_branch is required when hub HEAD branch is unavailable".to_owned()
                    })?,
            };
            validate_git_branch_name(&target)?;
            let before_sha = git_stdout_trimmed(&["rev-parse", "HEAD"], Some(workspace)).ok();
            let refspec = format!("+refs/heads/{target}:refs/remotes/origin/{target}");
            let fetch = run_git(&["fetch", "origin", &refspec], Some(workspace))?;
            if !fetch.status.success() {
                return Err(format!(
                    "git fetch origin {target} failed: {}",
                    String::from_utf8_lossy(&fetch.stderr).trim()
                ));
            }

            let mut merge_args = vec!["-c", "commit.gpgsign=false"];
            if git_identity_missing(workspace) {
                merge_args.extend([
                    "-c",
                    "user.name=My-Power-Agent",
                    "-c",
                    "user.email=mpa@local",
                ]);
            }
            merge_args.extend(["merge", "--no-edit", "FETCH_HEAD"]);
            let merge = run_git(&merge_args, Some(workspace))?;
            if !merge.status.success() {
                let merge_stdout = String::from_utf8_lossy(&merge.stdout).trim().to_owned();
                let merge_stderr = String::from_utf8_lossy(&merge.stderr).trim().to_owned();
                if let Err(abort_err) = abort_merge_if_active(workspace) {
                    return Err(format!(
                        "git merge FETCH_HEAD failed ({merge_stderr}; {merge_stdout}) and git merge --abort failed: {abort_err}"
                    ));
                }
                let detail = match (merge_stderr.is_empty(), merge_stdout.is_empty()) {
                    (false, false) => format!("{merge_stderr}; {merge_stdout}"),
                    (false, true) => merge_stderr,
                    (true, false) => merge_stdout,
                    (true, true) => "merge conflict or failure".to_owned(),
                };
                return Err(format!("git merge FETCH_HEAD failed (aborted): {detail}"));
            }
            let after_sha = git_stdout_trimmed(&["rev-parse", "HEAD"], Some(workspace)).ok();
            let updated = before_sha != after_sha;
            Ok(GitSyncResult {
                action: action.as_str().to_owned(),
                branch: Some(target.clone()),
                head_sha: after_sha,
                updated,
                message: format!("merged '{target}' from hub"),
            })
        }
    }
}

pub const GIT_APPLY_TARGET_REQUIRED: &str = "git_apply_target_required";
pub const GIT_APPLY_GUIDANCE: &str = "git_apply_target_required: legacy apply lacks an approved source commit, target repository, ref and expected old commit. Use mpa_project status --name PROJECT to locate the hub, review the exact commit in a separate clone and prepare a new delivery branch with --target-ref refs/heads/delivery/NAME --request-id ID. Confirm the new digest before execution.";

/// Legacy callers supply only a moving source branch. Never infer an authorized
/// destination from the user's checkout, even when it matches the hub's HEAD.
pub fn apply_hub_branch_to_origin(
    _hub_git: &Path,
    _origin_repo: &Path,
    branch: &str,
) -> Result<(), String> {
    validate_git_branch_name(branch)?;
    Err(GIT_APPLY_GUIDANCE.into())
}

const MAX_REPO_STATUS_ENTRIES: usize = 500;
const DEFAULT_REPO_LOG_LIMIT: usize = 10;
const MAX_REPO_LOG_LIMIT: usize = 50;
const DEFAULT_REPO_TREE_DEPTH: usize = 3;
const MAX_REPO_TREE_DEPTH: usize = 8;
const DEFAULT_REPO_TREE_ENTRIES: usize = 200;
const MAX_REPO_TREE_ENTRIES: usize = 500;

fn resolve_scoped_repo_path(
    workspace_root: &Path,
    rel_path: Option<&str>,
) -> Result<(PathBuf, PathBuf, Option<String>), String> {
    let canon_root = std::fs::canonicalize(workspace_root)
        .map_err(|e| format!("invalid workspace root '{}': {e}", workspace_root.display()))?;
    if !canon_root.is_dir() {
        return Err(format!(
            "workspace root '{}' is not a directory",
            canon_root.display()
        ));
    }
    let Some(raw) = rel_path
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ".")
    else {
        return Ok((canon_root.clone(), canon_root, None));
    };
    if raw.len() > 4096 || raw.contains('\0') {
        return Err("invalid_repo_path".into());
    }
    if raw.starts_with('-') || Path::new(raw).is_absolute() {
        return Err("invalid_repo_path: absolute or flag-like paths are forbidden".into());
    }

    let mut cur = canon_root.clone();
    let mut norm_parts = Vec::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("invalid_repo_path: path traversal is forbidden".into());
            }
            Component::Normal(seg) => {
                let seg_str = seg
                    .to_str()
                    .ok_or_else(|| "invalid_repo_path: non-UTF8 path segment".to_owned())?;
                if seg_str == ".git" || (norm_parts.is_empty() && seg_str.starts_with('-')) {
                    return Err("invalid_repo_path: forbidden path segment".into());
                }
                cur.push(seg);
                let meta = std::fs::symlink_metadata(&cur)
                    .map_err(|e| format!("invalid_repo_path '{}': {e}", raw))?;
                if meta.file_type().is_symlink() {
                    return Err("invalid_repo_path: symlinks are forbidden".into());
                }
                norm_parts.push(seg_str.to_owned());
            }
        }
    }
    if norm_parts.is_empty() {
        return Ok((canon_root.clone(), canon_root, None));
    }
    let canon_target =
        std::fs::canonicalize(&cur).map_err(|e| format!("invalid_repo_path '{}': {e}", raw))?;
    if !canon_target.starts_with(&canon_root) {
        return Err("invalid_repo_path: path escapes workspace root".into());
    }
    Ok((canon_root, canon_target, Some(norm_parts.join("/"))))
}

fn ensure_git_work_tree(canon_root: &Path) -> Result<(), String> {
    let inside = run_git(&["rev-parse", "--is-inside-work-tree"], Some(canon_root))?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return Err(format!(
            "workspace '{}' is not a git work tree",
            canon_root.display()
        ));
    }
    Ok(())
}

pub fn repo_git_status(workspace: &Path, rel_path: Option<&str>) -> Result<Value, String> {
    let (canon_root, _, norm_rel) = resolve_scoped_repo_path(workspace, rel_path)?;
    ensure_git_work_tree(&canon_root)?;
    let mut args = vec!["status", "--porcelain=v1", "-b"];
    if let Some(ref rel) = norm_rel {
        args.push("--");
        args.push(rel.as_str());
    }
    let out = run_git(&args, Some(&canon_root))?;
    if !out.status.success() {
        return Err(format!(
            "git status failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut lines = raw.lines();
    let branch_header = lines
        .next()
        .and_then(|l| l.strip_prefix("## "))
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let current_branch =
        git_stdout_trimmed(&["symbolic-ref", "--short", "HEAD"], Some(&canon_root)).ok();

    let mut entries = Vec::new();
    let mut total_entries = 0usize;
    let mut truncated = false;
    for line in lines {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        total_entries += 1;
        if entries.len() < MAX_REPO_STATUS_ENTRIES {
            let status_code = trimmed.get(0..2).unwrap_or("").trim().to_owned();
            let path_part = trimmed.get(3..).unwrap_or(trimmed).trim().to_owned();
            entries.push(json!({
                "code": status_code,
                "path": path_part,
                "raw": trimmed,
            }));
        } else {
            truncated = true;
        }
    }

    Ok(json!({
        "is_git_repo": true,
        "path": norm_rel,
        "branch": current_branch,
        "branch_header": branch_header,
        "clean": total_entries == 0,
        "entries": entries,
        "total_entries": total_entries,
        "truncated": truncated,
    }))
}

pub fn repo_git_log(
    workspace: &Path,
    limit: Option<usize>,
    branch: Option<&str>,
    rel_path: Option<&str>,
) -> Result<Value, String> {
    let limit = limit.unwrap_or(DEFAULT_REPO_LOG_LIMIT);
    if limit == 0 || limit > MAX_REPO_LOG_LIMIT {
        return Err(format!(
            "invalid_limit: limit must be between 1 and {MAX_REPO_LOG_LIMIT}"
        ));
    }
    let branch_clean = match branch.map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => {
            validate_git_branch_name(b)?;
            Some(b.to_owned())
        }
        None => None,
    };
    let (canon_root, _, norm_rel) = resolve_scoped_repo_path(workspace, rel_path)?;
    ensure_git_work_tree(&canon_root)?;

    if branch_clean.is_none()
        && !run_git(&["rev-parse", "--verify", "HEAD"], Some(&canon_root))?
            .status
            .success()
    {
        return Ok(json!({
            "is_git_repo": true,
            "has_head": false,
            "branch": Value::Null,
            "path": norm_rel,
            "commits": [],
            "count": 0,
        }));
    }

    let limit_str = limit.to_string();
    let mut args = vec![
        "log",
        "-n",
        limit_str.as_str(),
        "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s",
    ];
    if let Some(ref b) = branch_clean {
        args.push(b.as_str());
    }
    if branch_clean.is_some() || norm_rel.is_some() {
        args.push("--");
    }
    if let Some(ref rel) = norm_rel {
        args.push(rel.as_str());
    }
    let out = run_git(&args, Some(&canon_root))?;
    if !out.status.success() {
        return Err(format!(
            "git log failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let mut commits = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(6, '\x1f');
        let sha = parts.next().unwrap_or("");
        let short_sha = parts.next().unwrap_or("");
        let author_name = parts.next().unwrap_or("");
        let author_email = parts.next().unwrap_or("");
        let authored_at = parts.next().unwrap_or("");
        let subject = parts.next().unwrap_or("");
        commits.push(json!({
            "sha": sha,
            "short_sha": short_sha,
            "author_name": author_name,
            "author_email": author_email,
            "authored_at": authored_at,
            "subject": subject,
        }));
    }

    Ok(json!({
        "is_git_repo": true,
        "has_head": true,
        "branch": branch_clean,
        "path": norm_rel,
        "commits": commits,
        "count": commits.len(),
    }))
}

pub fn repo_tree(
    workspace: &Path,
    rel_path: Option<&str>,
    max_depth: Option<usize>,
    max_entries: Option<usize>,
) -> Result<Value, String> {
    let max_depth = max_depth.unwrap_or(DEFAULT_REPO_TREE_DEPTH);
    if max_depth == 0 || max_depth > MAX_REPO_TREE_DEPTH {
        return Err(format!(
            "invalid_max_depth: max_depth must be between 1 and {MAX_REPO_TREE_DEPTH}"
        ));
    }
    let max_entries = max_entries.unwrap_or(DEFAULT_REPO_TREE_ENTRIES);
    if max_entries == 0 || max_entries > MAX_REPO_TREE_ENTRIES {
        return Err(format!(
            "invalid_max_entries: max_entries must be between 1 and {MAX_REPO_TREE_ENTRIES}"
        ));
    }
    let (canon_root, canon_target, norm_rel) = resolve_scoped_repo_path(workspace, rel_path)?;
    if !canon_target.is_dir() {
        return Err("invalid_repo_path: repo_tree path must be a directory".into());
    }

    let mut entries = Vec::new();
    let mut truncated = false;
    let mut queue = VecDeque::new();
    queue.push_back((canon_target, 0usize));

    while let Some((dir, depth)) = queue.pop_front() {
        let read_dir = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed to read directory '{}': {e}", dir.display()))?;
        let mut children = Vec::new();
        for item in read_dir {
            let item = item.map_err(|e| format!("failed to read directory entry: {e}"))?;
            let name = item.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            children.push((name, item.path()));
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));

        for (name, child_path) in children {
            if entries.len() >= max_entries {
                truncated = true;
                break;
            }
            let meta = std::fs::symlink_metadata(&child_path)
                .map_err(|e| format!("failed to inspect '{}': {e}", child_path.display()))?;
            let ft = meta.file_type();
            let kind = if ft.is_symlink() {
                "symlink"
            } else if ft.is_dir() {
                "dir"
            } else if ft.is_file() {
                "file"
            } else {
                "other"
            };
            let rel = child_path
                .strip_prefix(&canon_root)
                .unwrap_or(&child_path)
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            let size_bytes = if kind == "file" {
                Some(meta.len())
            } else {
                None
            };
            entries.push(json!({
                "path": rel,
                "name": name,
                "kind": kind,
                "depth": depth + 1,
                "size_bytes": size_bytes,
            }));
            if kind == "dir" && depth + 1 < max_depth {
                queue.push_back((child_path, depth + 1));
            }
        }
        if truncated {
            break;
        }
    }

    Ok(json!({
        "root": norm_rel.unwrap_or_else(|| ".".to_owned()),
        "max_depth": max_depth,
        "max_entries": max_entries,
        "count": entries.len(),
        "truncated": truncated,
        "entries": entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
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
                "mpa-git-{label}-{}-{nanos:x}-{seq:x}",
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
    fn snapshot_does_not_stage_or_commit_in_an_enclosing_project() {
        let root = TempDir::new("parent");
        ensure_project_git_ready(&root.0, false).unwrap();
        let child = root.0.join("nested");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(child.join("input"), "snapshot candidate").unwrap();
        std::fs::write(root.0.join("private"), "keep outside snapshot").unwrap();
        let git = |args: &[&str]| git_stdout_trimmed(args, Some(&root.0)).unwrap();
        let head = git(&["rev-parse", "HEAD"]);
        for snapshot in [true, false] {
            let result = ensure_project_git_ready(&child, snapshot);
            assert_eq!(git(&["rev-parse", "HEAD"]), head);
            assert_eq!(git(&["diff", "--cached", "--name-only"]), "");
            assert!(!child.join(".git").exists());
            assert_eq!(
                result.unwrap_err(),
                "project_import_requires_repository_root"
            );
        }
    }

    #[test]
    fn legacy_apply_rejects_switched_checkout_after_hub_push() {
        let root = TempDir::new("roundtrip");
        let origin = root.0.join("origin");
        let hub = root.0.join("workspaces/proj/hub.git");
        let ws = root.0.join("workspaces/proj/agents/1");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(origin.join("README.md"), "hello\n").unwrap();

        ensure_project_git_ready(&origin, false).unwrap();
        git_stdout_trimmed(&["branch", "-M", "develop"], Some(&origin)).unwrap();
        init_bare_hub(&origin, &hub).unwrap();
        // Bare hub must not retain an external origin remote.
        assert!(!run_git(&["remote", "get-url", "origin"], Some(&hub))
            .unwrap()
            .status
            .success());

        clone_agent_workspace(&hub, &ws, "mpa/agent-1").unwrap();

        let clean = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert!(clean.is_git_repo);
        assert!(clean.has_head);
        assert!(clean.dirty_files.is_empty());
        assert_eq!(clean.unpushed_commits, 0);
        check_agent_fire_git_safety(&ws, Some(&hub), Some("mpa/agent-1")).unwrap();

        std::fs::write(ws.join("feature.txt"), "work\n").unwrap();
        let dirty = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert_eq!(dirty.dirty_files.len(), 1);
        let dirty_err =
            check_agent_fire_git_safety(&ws, Some(&hub), Some("mpa/agent-1")).unwrap_err();
        assert!(dirty_err.contains("git_workspace_not_clean:dirty=1"));

        run_git(&["add", "feature.txt"], Some(&ws)).unwrap();
        git_commit_with_fallback(&ws, "feat: add feature", false).unwrap();
        let unpushed = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert!(unpushed.dirty_files.is_empty());
        assert_eq!(unpushed.unpushed_commits, 1);
        let unpushed_err =
            check_agent_fire_git_safety(&ws, Some(&hub), Some("mpa/agent-1")).unwrap_err();
        assert!(unpushed_err.contains("unpushed=1"));

        sync_agent_with_hub(&ws, &hub, "mpa/agent-1", GitSyncAction::Push, None).unwrap();
        let pushed = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert_eq!(pushed.unpushed_commits, 0);
        assert_eq!(pushed.unmerged_to_hub, 1);
        let unmerged_err =
            check_agent_fire_git_safety(&ws, Some(&hub), Some("mpa/agent-1")).unwrap_err();
        assert!(unmerged_err.contains("unmerged=1"));

        let git = |args: &[&str]| git_stdout_trimmed(args, Some(&origin)).unwrap();
        let base = git(&["rev-parse", "refs/heads/develop"]);
        git(&["checkout", "-b", "unrelated"]);
        let result = apply_hub_branch_to_origin(&hub, &origin, "mpa/agent-1");
        assert_eq!(git(&["rev-parse", "refs/heads/unrelated"]), base);
        assert_eq!(git(&["rev-parse", "refs/heads/develop"]), base);
        assert_eq!(git(&["symbolic-ref", "HEAD"]), "refs/heads/unrelated");
        assert!(!origin.join("feature.txt").exists());
        assert!(!origin.join(".git/FETCH_HEAD").exists());
        assert!(result.unwrap_err().contains("git_apply_target_required"));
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

        let inject_err =
            apply_hub_branch_to_origin(&hub, &origin, "--upload-pack=/bin/false").unwrap_err();
        assert!(
            inject_err.contains("invalid git branch name"),
            "{inject_err}"
        );

        let detach = run_git(&["checkout", "--detach", "HEAD"], Some(&ws)).unwrap();
        assert!(detach.status.success());
        std::fs::write(ws.join("orphan.txt"), "detached\n").unwrap();
        run_git(&["add", "orphan.txt"], Some(&ws)).unwrap();
        git_commit_with_fallback(&ws, "feat: detached commit", false).unwrap();

        let status = inspect_git_workspace(&ws, Some("mpa/agent-1")).unwrap();
        assert!(status.unpushed_commits >= 1, "{status:?}");
        assert!(status.unmerged_to_hub >= 1, "{status:?}");
    }

    #[tokio::test]
    async fn work_commit_limits_paths_and_preserves_other_staged_changes() {
        let root = TempDir::new("work-files");
        let ws = &root.0;
        std::fs::create_dir_all(ws).unwrap();
        std::fs::write(ws.join("base"), "base").unwrap();
        ensure_project_git_ready(ws, false).unwrap();
        let branch = git_stdout_trimmed(&["branch", "--show-current"], Some(ws)).unwrap();
        std::fs::write(ws.join("other"), "keep staged").unwrap();
        run_git(&["add", "other"], Some(ws)).unwrap();
        std::fs::write(ws.join("result"), "ok").unwrap();
        std::os::unix::fs::symlink(ws.join("base"), ws.join("link")).unwrap();
        for invalid in [".", "*", "link", "../base", ".git/config", "missing"] {
            assert!(commit_work_files(ws, &branch, "WO-1", &json!([invalid]))
                .await
                .is_err());
        }
        assert!(commit_work_files(ws, "wrong", "WO-1", &json!(["result"]))
            .await
            .is_err());
        let sha = commit_work_files(ws, &branch, "WO-1", &json!(["result"]))
            .await
            .unwrap();
        assert_eq!(
            sha,
            git_stdout_trimmed(&["rev-parse", "HEAD"], Some(ws)).unwrap()
        );
        assert_eq!(
            git_stdout_trimmed(&["diff", "--cached", "--name-only"], Some(ws)).unwrap(),
            "other"
        );
        assert_eq!(
            git_stdout_trimmed(&["diff", "--name-only", "HEAD^", "HEAD"], Some(ws)).unwrap(),
            "result"
        );
    }

    #[tokio::test]
    async fn isolated_work_publish_only_advances_the_assigned_local_branch() {
        let root = TempDir::new("publish");
        let origin = root.0.join("origin");
        let hub = root.0.join("workspaces/proj/hub.git");
        let ws = root.0.join("workspaces/proj/agents/1");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(origin.join("README.md"), "base").unwrap();
        ensure_project_git_ready(&origin, false).unwrap();
        init_bare_hub(&origin, &hub).unwrap();
        let branch = "mpa/agent-1";
        clone_agent_workspace(&hub, &ws, branch).unwrap();
        let head = git_stdout_trimmed(&["rev-parse", "HEAD"], Some(&origin)).unwrap();
        std::fs::write(ws.join("result"), "ok").unwrap();
        run_git(&["add", "result"], Some(&ws)).unwrap();
        git_commit_with_fallback(&ws, "work", false).unwrap();
        publish_work_branch(&ws, &hub, branch, None).await.unwrap();
        publish_work_branch(&ws, &hub, branch, None).await.unwrap();
        let new = git_stdout_trimmed(&["rev-parse", "HEAD"], Some(&ws)).unwrap();
        assert_ne!(new, head);
        assert_eq!(
            git_stdout_trimmed(&["rev-parse", branch], Some(&hub)).unwrap(),
            new
        );
        assert_eq!(
            git_stdout_trimmed(&["rev-parse", "HEAD"], Some(&origin)).unwrap(),
            head
        );
        assert!(run_git(
            &["update-ref", &format!("refs/heads/{branch}"), &head],
            Some(&ws)
        )
        .unwrap()
        .status
        .success());
        assert!(publish_work_branch(&ws, &hub, branch, None).await.is_err());
        assert_eq!(
            git_stdout_trimmed(&["rev-parse", branch], Some(&hub)).unwrap(),
            new
        );
    }

    #[test]
    fn legacy_apply_never_starts_or_aborts_a_user_merge() {
        let root = TempDir::new("conflict-abort");
        let origin = root.0.join("origin");
        let hub = root.0.join("workspaces/proj/hub.git");
        let ws = root.0.join("workspaces/proj/agents/1");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(origin.join("README.md"), "base\n").unwrap();

        ensure_project_git_ready(&origin, false).unwrap();
        init_bare_hub(&origin, &hub).unwrap();
        clone_agent_workspace(&hub, &ws, "mpa/agent-1").unwrap();

        // Agent 1 edits README.md and pushes mpa/agent-1
        std::fs::write(ws.join("README.md"), "agent1 change\n").unwrap();
        run_git(&["add", "README.md"], Some(&ws)).unwrap();
        git_commit_with_fallback(&ws, "feat: agent1 readme", false).unwrap();
        sync_agent_with_hub(&ws, &hub, "mpa/agent-1", GitSyncAction::Push, None).unwrap();

        // Origin also edits README.md -> conflict
        std::fs::write(origin.join("README.md"), "origin change\n").unwrap();
        run_git(&["add", "README.md"], Some(&origin)).unwrap();
        git_commit_with_fallback(&origin, "feat: origin readme", false).unwrap();
        let origin_head_before = git_stdout_trimmed(&["rev-parse", "HEAD"], Some(&origin)).unwrap();

        let err = apply_hub_branch_to_origin(&hub, &origin, "mpa/agent-1").unwrap_err();
        assert_eq!(err, GIT_APPLY_GUIDANCE);

        // MERGE_HEAD must be absent, porcelain clean, HEAD & README intact
        assert!(!has_merge_head(&origin).unwrap());
        let porcelain = git_stdout_trimmed(&["status", "--porcelain"], Some(&origin)).unwrap();
        assert!(
            porcelain.is_empty(),
            "dirty after rejected apply: {porcelain}"
        );
        let origin_head_after = git_stdout_trimmed(&["rev-parse", "HEAD"], Some(&origin)).unwrap();
        assert_eq!(origin_head_before, origin_head_after);
        assert_eq!(
            std::fs::read_to_string(origin.join("README.md")).unwrap(),
            "origin change\n"
        );

        let marker = origin.join(".git/MERGE_HEAD");
        std::fs::write(&marker, &origin_head_before).unwrap();
        assert!(apply_hub_branch_to_origin(&hub, &origin, "mpa/agent-1").is_err());
        assert_eq!(std::fs::read_to_string(marker).unwrap(), origin_head_before);
    }

    #[test]
    fn peer_sync_fetch_push_merge_and_tampered_origin_rejected() {
        let root = TempDir::new("peer-sync");
        let origin = root.0.join("origin");
        let hub = root.0.join("workspaces/proj/hub.git");
        let ws1 = root.0.join("workspaces/proj/agents/1");
        let ws2 = root.0.join("workspaces/proj/agents/2");
        let evil = root.0.join("evil.git");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(origin.join("README.md"), "base\n").unwrap();

        ensure_project_git_ready(&origin, false).unwrap();
        init_bare_hub(&origin, &hub).unwrap();
        run_git(&["init", "--bare", evil.to_str().unwrap()], None).unwrap();

        clone_agent_workspace(&hub, &ws1, "mpa/agent-1").unwrap();
        clone_agent_workspace(&hub, &ws2, "mpa/agent-2").unwrap();

        // Agent 1 commits & pushes
        std::fs::write(ws1.join("peer1.txt"), "from peer 1\n").unwrap();
        run_git(&["add", "peer1.txt"], Some(&ws1)).unwrap();
        git_commit_with_fallback(&ws1, "feat: peer1", false).unwrap();
        sync_agent_with_hub(&ws1, &hub, "mpa/agent-1", GitSyncAction::Push, None).unwrap();

        // Agent 2 inspects detailed status, fetches & merges mpa/agent-1
        let st2_before = git_workspace_status(&ws2, Some(&hub), Some("mpa/agent-2")).unwrap();
        assert!(st2_before.origin_matches_hub);
        assert!(st2_before.hub_branches.iter().any(|b| b == "mpa/agent-1"));

        let fetched = sync_agent_with_hub(
            &ws2,
            &hub,
            "mpa/agent-2",
            GitSyncAction::Fetch,
            Some("mpa/agent-1"),
        )
        .unwrap();
        assert!(fetched.updated);

        let merged = sync_agent_with_hub(
            &ws2,
            &hub,
            "mpa/agent-2",
            GitSyncAction::Merge,
            Some("mpa/agent-1"),
        )
        .unwrap();
        assert!(merged.updated);
        assert_eq!(
            std::fs::read_to_string(ws2.join("peer1.txt")).unwrap(),
            "from peer 1\n"
        );

        // Agent 1 pushes to hub's default branch so fire safety passes after refresh
        let hub_head =
            git_stdout_trimmed(&["symbolic-ref", "--short", "HEAD"], Some(&hub)).unwrap();
        assert!(run_git(
            &["push", "origin", &format!("mpa/agent-1:{hub_head}")],
            Some(&ws1)
        )
        .unwrap()
        .status
        .success());
        // Agent 1 fire check refreshes origin/<hub_head> and sees mpa/agent-1 is merged!
        check_agent_fire_git_safety(&ws1, Some(&hub), Some("mpa/agent-1")).unwrap();

        // Tampering origin remote to external repo must be rejected
        assert!(run_git(
            &["remote", "set-url", "origin", evil.to_str().unwrap()],
            Some(&ws2)
        )
        .unwrap()
        .status
        .success());
        let tamper_sync =
            sync_agent_with_hub(&ws2, &hub, "mpa/agent-2", GitSyncAction::Fetch, None).unwrap_err();
        assert!(
            tamper_sync.contains("origin_remote_mismatch"),
            "{tamper_sync}"
        );

        let tamper_fire =
            check_agent_fire_git_safety(&ws2, Some(&hub), Some("mpa/agent-2")).unwrap_err();
        assert!(
            tamper_fire.contains("origin_remote_mismatch"),
            "{tamper_fire}"
        );

        let tamper_clone = clone_agent_workspace(&hub, &ws2, "mpa/agent-2").unwrap_err();
        assert!(
            tamper_clone.contains("origin_remote_mismatch"),
            "{tamper_clone}"
        );
    }

    #[test]
    fn repo_readonly_metadata_tools_enforce_scope_and_bounds() {
        let root = TempDir::new("repo-meta");
        let origin = root.0.join("origin");
        let outside = root.0.join("outside.txt");
        std::fs::create_dir_all(origin.join("src")).unwrap();
        std::fs::write(origin.join("README.md"), "# repo\n").unwrap();
        std::fs::write(origin.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(&outside, "secret\n").unwrap();

        ensure_project_git_ready(&origin, false).unwrap();

        // Symlink inside repo pointing outside must never be followed or traversed
        std::os::unix::fs::symlink(&outside, origin.join("escape_link")).unwrap();
        std::os::unix::fs::symlink(root.0.as_path(), origin.join("dir_link")).unwrap();

        let status = repo_git_status(&origin, None).unwrap();
        assert_eq!(status["is_git_repo"], true);
        assert_eq!(status["clean"], false);

        let log = repo_git_log(&origin, Some(5), None, Some("src")).unwrap();
        assert_eq!(log["count"], 1);
        assert!(log["commits"][0]["sha"].as_str().is_some());

        let tree = repo_tree(&origin, None, Some(2), Some(50)).unwrap();
        let entries = tree["entries"].as_array().unwrap();
        assert!(entries.iter().all(|e| e["name"] != ".git"));
        let link_entry = entries
            .iter()
            .find(|e| e["name"] == "dir_link")
            .expect("symlink entry present as metadata");
        assert_eq!(link_entry["kind"], "symlink");
        assert!(!entries
            .iter()
            .any(|e| e["path"].as_str().unwrap_or("").starts_with("dir_link/")));

        // Traversal, absolute, flag-injection, .git, and symlink traversal must be rejected
        for bad in [
            "../outside.txt",
            "/etc/passwd",
            "-p",
            "--exec=sh",
            ".git",
            ".git/config",
            "escape_link",
            "dir_link/outside.txt",
        ] {
            assert!(
                repo_git_status(&origin, Some(bad)).is_err(),
                "expected repo_git_status({bad:?}) to fail"
            );
            assert!(
                repo_git_log(&origin, Some(5), None, Some(bad)).is_err(),
                "expected repo_git_log({bad:?}) to fail"
            );
            assert!(
                repo_tree(&origin, Some(bad), Some(2), Some(20)).is_err(),
                "expected repo_tree({bad:?}) to fail"
            );
        }
        assert!(repo_git_log(&origin, Some(5), Some("--all"), None).is_err());
        assert!(repo_git_log(&origin, Some(0), None, None).is_err());
        assert!(repo_git_log(&origin, Some(51), None, None).is_err());
        assert!(repo_tree(&origin, None, Some(0), Some(10)).is_err());
        assert!(repo_tree(&origin, None, Some(9), Some(10)).is_err());
        assert!(repo_tree(&origin, None, Some(2), Some(0)).is_err());
        assert!(repo_tree(&origin, None, Some(2), Some(501)).is_err());
    }
}
