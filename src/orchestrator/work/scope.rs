//! Validate the whole proposed Git history against a pinned input both before
//! publishing and at delivery. The hub fetch names the exact inspected object.
use super::*;
use crate::snapshot::writable_path;
use crate::store::action::EffectiveScope;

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
        verify(job, repo, base, &head, &grants(job)?).await?;
    }
    Ok(head)
}

fn grants(job: &Value) -> Result<EffectiveScope, String> {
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
    let exclude: Vec<String> = match job["order"].get("dispatch_scope") {
        Some(scope) => {
            serde_json::from_value(scope["exclude"].clone()).map_err(|_| "invalid_write_paths")?
        }
        None => vec![],
    };
    Ok(EffectiveScope {
        allow: paths,
        exclude,
    })
}

const LIMIT: usize = 2 * 1024 * 1024;

#[derive(PartialOrd, Ord, PartialEq, Eq)]
struct Change {
    path: String,
    mode: String,
    object: String,
}

fn raw(bytes: &[u8]) -> Result<Vec<Change>, String> {
    let mut entries = bytes.split(|c| *c == 0).filter(|v| !v.is_empty());
    let mut changes = Vec::new();
    while let Some(header) = entries.next() {
        let header = std::str::from_utf8(header)
            .map_err(|_| "invalid_work_files")?
            .trim_start();
        let fields: Vec<_> = header.split(' ').collect();
        let [before, mode, _, object, _] = fields.as_slice() else {
            return Err("invalid_work_files".into());
        };
        let path = std::str::from_utf8(entries.next().ok_or("invalid_work_files")?)
            .map_err(|_| "invalid_work_files")?;
        if !matches!(*before, ":100644" | ":100755" | ":000000")
            || !candidate::oid(object)
            || !matches!(*mode, "100644" | "100755" | "000000")
            || !writable_path(path)
        {
            return Err("outside_write_paths".into());
        }
        changes.push(Change {
            path: path.into(),
            mode: (*mode).into(),
            object: (*object).into(),
        });
    }
    Ok(changes)
}

async fn diff(repo: &Path, base: &str, head: &str) -> Result<Vec<Change>, String> {
    raw(&candidate::git(
        repo,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            base,
            head,
            "--",
        ],
        LIMIT,
    )
    .await?)
}

#[derive(Default)]
struct Inputs {
    excluded: Vec<String>,
    files: std::collections::BTreeSet<Change>,
}

impl Inputs {
    async fn load(job: &Value, repo: &Path, base: &str, head: &str) -> Result<Self, String> {
        let mut inputs = Self::default();
        for dep in job["dependencies"].as_array().into_iter().flatten() {
            let Some(pin) = dep["commit"]
                .as_str()
                .filter(|id| dep["state"] == "ACCEPTED" && candidate::oid(id))
            else {
                continue;
            };
            // Only the exact accepted commit in this Run's claim can provide
            // input. Ignore unrelated branches, even if a path happens to match.
            if candidate::git(repo, &["merge-base", "--is-ancestor", pin, head], 128)
                .await
                .is_err()
            {
                continue;
            }
            let ancestor = candidate::git(repo, &["merge-base", "--all", base, pin], 256).await?;
            let ancestor = std::str::from_utf8(&ancestor)
                .map_err(|_| "invalid_work_files")?
                .trim();
            if !candidate::oid(ancestor) {
                return Err("ambiguous_dependency_base".into());
            }
            if ancestor == pin {
                continue;
            }
            inputs.files.extend(diff(repo, ancestor, pin).await?);
            inputs.excluded.push(format!("^{pin}"));
        }
        Ok(inputs)
    }

    fn own(&self, file: &Change, paths: &EffectiveScope) -> Result<bool, String> {
        if self.files.contains(file) {
            return Ok(false);
        }
        if !paths.allows(&file.path) {
            return Err("outside_write_paths".into());
        }
        Ok(true)
    }
}

async fn verify(
    job: &Value,
    repo: &Path,
    base: &str,
    commit: &str,
    paths: &EffectiveScope,
) -> Result<Value, String> {
    if !candidate::oid(base) || !candidate::oid(commit) {
        return Err("missing_work_baseline".into());
    }
    candidate::git(repo, &["merge-base", "--is-ancestor", base, commit], 128)
        .await
        .map_err(|_| "work_baseline_changed")?;
    let inputs = Inputs::load(job, repo, base, commit).await?;
    let range = format!("{base}..{commit}");
    // Check every ordinary member commit, including files later removed or
    // restored. Pinned dependencies only justify inherited entries on merges.
    for merges in [false, true] {
        let mut args = vec![
            "log",
            "--format=",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
        ];
        if merges {
            args.extend(["--merges", "--diff-merges=first-parent", "--raw"])
        } else {
            args.extend(["--no-merges", "--raw"])
        }
        args.push(&range);
        args.extend(inputs.excluded.iter().map(String::as_str));
        args.push("--");
        let history = candidate::git(repo, &args, LIMIT).await?;
        for file in raw(&history)? {
            if merges {
                inputs.own(&file, paths)?;
            } else if !paths.allows(&file.path) {
                return Err("outside_write_paths".into());
            }
        }
    }
    let mut names = Vec::new();
    for file in diff(repo, base, commit).await? {
        if inputs.own(&file, paths)? {
            names.push(file.path)
        }
    }
    Ok(json!(names))
}

async fn commit_selected(
    job: &Value,
    workspace: &Path,
    branch: &str,
    paths: &EffectiveScope,
    files: &Value,
) -> Result<String, String> {
    if files.as_array().is_none_or(|a| {
        a.iter()
            .any(|f| !f.as_str().is_some_and(|s| paths.allows(s)))
    }) {
        return Err("outside_write_paths".into());
    }
    Ok(commit_work_files(
        workspace,
        branch,
        job["order_id"].as_str().ok_or("invalid_order")?,
        files,
    )
    .await?)
}

pub(super) async fn resident_head(
    job: &Value,
    workspace: &Path,
    hub: &Path,
    branch: &str,
    files: Option<&Value>,
) -> Result<(String, String), String> {
    let paths = grants(job)?;
    if job.get("branch").is_some_and(|assigned| assigned != branch) {
        return Err("order_branch_only".into());
    }
    let base = trusted(hub, branch)?;
    let repo = workspace.join(".git");
    let assigned = format!("refs/heads/{branch}");
    let current = candidate::git(&repo, &["symbolic-ref", "HEAD"], 1024).await?;
    if current.strip_suffix(b"\n") != Some(assigned.as_bytes()) {
        return Err("order_branch_only".into());
    }
    let sha = branch_head(&repo, &assigned).await?;
    verify(job, &repo, &base, &sha, &paths).await?;
    if let Some(files) = files {
        // Check the existing history before touching the index and verify
        // the exact resulting object before the publication checkpoint.
        let committed = commit_selected(job, workspace, branch, &paths, files).await?;
        verify(job, &repo, &base, &committed, &paths).await?;
        return Ok((base, committed));
    }
    Ok((base, sha))
}

async fn branch_head(repo: &Path, reference: &str) -> Result<String, String> {
    let bytes = candidate::git(repo, &["rev-parse", "--verify", reference], 128).await?;
    Ok(String::from_utf8(bytes)
        .map_err(|_| "invalid_commit")?
        .trim()
        .to_owned())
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
        commit_selected(job, workspace, branch, &paths, files).await?
    } else {
        branch_head(&repo, &reference).await?
    };
    verify(job, &repo, base, &sha, &paths).await?;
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
    verify(job, hub, base, sha, &grants(job)?).await
}

#[cfg(test)]
mod tests;
