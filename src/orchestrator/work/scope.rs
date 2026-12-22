//! Validate the whole proposed Git history against a pinned input both before
//! publishing and at delivery. The hub fetch names the exact inspected object.
use super::*;
use crate::snapshot::{includes, writable_path};

// A failed publication can leave local commits behind. The next run
// must check those commits too, even when its own diff would be empty.
pub(super) fn trusted(hub: &Path, branch: &str) -> Result<String, String> {
    let name = format!("refs/heads/{branch}^{{commit}}");
    for rev in [name.as_str(), "HEAD^{commit}"] {
        let out = run_git(&["rev-parse", "--verify", "--quiet", rev], Some(hub))?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if out.status.success() && candidate::oid(&id) {
            return Ok(id);
        }
    }
    Err("missing_work_baseline".into())
}

pub(super) async fn checkpoint(job: &Value, repo: &Path, base: &str) -> Result<String, String> {
    let head = String::from_utf8(
        candidate::git(repo, &["rev-parse", "--verify", "HEAD^{commit}"], 128).await?,
    )
    .map_err(|_| "invalid_commit")?
    .trim()
    .to_owned();
    if head != base {
        verify(repo, base, &head, &grants(job)?).await?;
    }
    Ok(head)
}

fn grants(job: &Value) -> Result<Vec<String>, String> {
    let paths: Vec<String> = serde_json::from_value(
        job["order"]
            .get("write_paths")
            .cloned()
            .unwrap_or(json!([])),
    )
    .map_err(|_| "invalid_write_paths")?;
    if paths.is_empty() {
        return Err("read_only_assignment".into());
    }
    Ok(paths)
}

fn allowed(paths: &[String], name: &str) -> bool {
    name != "." && writable_path(name) && includes(paths, name)
}

pub(super) async fn verify(
    repo: &Path,
    base: &str,
    commit: &str,
    paths: &[String],
) -> Result<Value, String> {
    if !candidate::oid(base) || !candidate::oid(commit) {
        return Err("missing_work_baseline".into());
    }
    candidate::git(repo, &["merge-base", "--is-ancestor", base, commit], 128)
        .await
        .map_err(|_| "work_baseline_changed")?;
    // Check intermediate commits too, including files deleted by a later commit.
    let range = format!("{base}..{commit}");
    let history = candidate::git(
        repo,
        &[
            "log",
            "--format=",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--diff-merges=first-parent",
            "--name-only",
            "-z",
            &range,
            "--",
        ],
        2 * 1024 * 1024,
    )
    .await?;
    for entry in history.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        if !allowed(
            paths,
            std::str::from_utf8(entry).map_err(|_| "invalid_work_files")?,
        ) {
            return Err("outside_write_paths".into());
        }
    }
    let bytes = candidate::git(
        repo,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            base,
            commit,
            "--",
        ],
        2 * 1024 * 1024,
    )
    .await?;
    let mut changes = bytes.split(|c| *c == 0).filter(|v| !v.is_empty());
    let mut names = Vec::new();
    while let Some(raw) = changes.next() {
        let mode = std::str::from_utf8(raw)
            .map_err(|_| "invalid_work_files")?
            .split(' ')
            .nth(1);
        let name = std::str::from_utf8(changes.next().ok_or("invalid_work_files")?)
            .map_err(|_| "invalid_work_files")?;
        if !matches!(mode, Some("100644" | "100755" | "000000")) || !allowed(paths, name) {
            return Err("outside_write_paths".into());
        }
        names.push(name);
    }
    Ok(json!(names))
}

pub(super) async fn push(
    job: &Value,
    req: &Value,
    workspace: &Path,
    hub: &Path,
    branch: &str,
) -> Result<Value, String> {
    let paths = grants(job)?;
    let base = job["workspace_commit"]
        .as_str()
        .ok_or("missing_work_baseline")?;
    let reference = format!("refs/heads/{branch}");
    let repo = workspace.join(".git");
    let sha = if let Some(files) = req.get("paths") {
        if files.as_array().is_none_or(|a| {
            a.iter()
                .any(|f| !f.as_str().is_some_and(|s| allowed(&paths, s)))
        }) {
            return Err("outside_write_paths".into());
        }
        commit_work_files(
            workspace,
            branch,
            job["order_id"].as_str().ok_or("invalid_order")?,
            files,
        )
        .await?
    } else {
        let bytes = candidate::git(&repo, &["rev-parse", "--verify", &reference], 128).await?;
        String::from_utf8(bytes)
            .map_err(|_| "invalid_commit")?
            .trim()
            .to_owned()
    };
    verify(&repo, base, &sha, &paths).await?;
    publish_work_branch(workspace, hub, branch, Some(&sha)).await?;
    Ok(json!({"branch":branch,"action":"push","updated":true,"commit":sha}))
}

pub(super) async fn delivered(
    job: &Value,
    hub: &Path,
    base: &str,
    sha: &str,
    branch: &str,
) -> Result<Value, String> {
    if !candidate::oid(sha) {
        return Err("invalid commit".into());
    }
    let reference = format!("refs/heads/{branch}");
    candidate::git(hub, &["merge-base", "--is-ancestor", sha, &reference], 128)
        .await
        .map_err(|_| "commit not found on assigned hub branch")?;
    verify(hub, base, sha, &grants(job)?).await
}
