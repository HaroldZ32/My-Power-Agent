//! Review and deliver one exact hub commit. The worktree, its index, the
//! current branch and FETCH_HEAD are never inputs to a merge or write targets.
use super::local as process;
use super::validate_git_branch_name;
use crate::store::{mint_random_hex, ProjectRecord};
use process::Repo;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    CreateBranch,
    Merge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub operation: Operation,
    pub branch: String,
    pub target_ref: String,
}

impl Intent {
    pub fn validate(&self) -> Result<()> {
        validate_git_branch_name(&self.branch).map_err(|_| "git_invalid_source_branch")?;
        branch(&self.target_ref)?;
        Ok(())
    }
    fn source(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    #[serde(flatten)]
    pub intent: Intent,
    pub project_uid: String,
    pub repository: String,
    pub repository_id: String,
    pub hub_id: String,
    pub source_commit: String,
    pub expected_old: Option<String>,
    pub checkout: String,
    pub checkout_commit: String,
}

fn branch(full: &str) -> Result<&str> {
    let short = full
        .strip_prefix("refs/heads/")
        .ok_or("git_invalid_target_ref")?;
    validate_git_branch_name(short).map_err(|_| "git_invalid_target_ref")?;
    Ok(short)
}

fn oid(text: &str) -> Result<&str> {
    if !matches!(text.len(), 40 | 64) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("git_invalid_commit");
    }
    Ok(text)
}

fn original(p: &ProjectRecord) -> Result<Repo> {
    let path = Path::new(&p.location).join(".git");
    let repo = Repo::open(&path)?;
    if Path::new(repo.path()?) != path || path.join("commondir").exists() {
        return Err("git_repository_changed");
    }
    Ok(repo)
}

pub(crate) fn no_linked_checkouts(repo: &Repo) -> Result<()> {
    let worktrees = Path::new(repo.path()?).join("worktrees");
    match fs::read_dir(worktrees) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(mut entries) => {
            if entries.next().is_none() {
                Ok(())
            } else {
                Err("git_linked_worktrees_unsupported")
            }
        }
        _ => Err("git_linked_worktrees_unsupported"),
    }
}

pub(crate) async fn symref(repo: &Repo, name: &str) -> Result<Option<String>> {
    let out = repo
        .run(&["symbolic-ref", "--quiet", "--no-recurse", name])
        .await?;
    match out.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8(out.stdout)
                .map_err(|_| "git_invalid_ref")?
                .trim_end_matches('\n')
                .into(),
        )),
        Some(1) => Ok(None),
        _ => Err("git_invalid_ref"),
    }
}

// show-ref --verify never falls back to shorthand, tags or a revision expression.
pub(crate) async fn commit(repo: &Repo, name: &str) -> Result<Option<String>> {
    if symref(repo, name).await?.is_some() {
        return Err("git_symbolic_branch");
    }
    let exists = repo.run(&["show-ref", "--verify", "--quiet", name]).await?;
    match exists.status.code() {
        Some(1) => return Ok(None),
        Some(0) => {}
        _ => return Err("git_ref_verification_unavailable"),
    }
    let hash = repo.git(&["show-ref", "--verify", "--hash", name]).await?;
    if repo.git(&["cat-file", "-t", oid(&hash)?]).await? != "commit" {
        return Err("git_invalid_commit");
    }
    Ok(Some(hash))
}

struct Pair {
    origin: Repo,
    hub: Repo,
}
impl Pair {
    fn open(p: &ProjectRecord) -> Result<Self> {
        if p.snapshot_id.is_some() || p.hub_git_path.is_empty() {
            return Err("snapshot_requires_version_delivery");
        }
        let origin = original(p)?;
        let hub = Repo::open(Path::new(&p.hub_git_path))?;
        if hub.id == origin.id {
            return Err("git_invalid_hub");
        }
        Ok(Self { origin, hub })
    }

    async fn inspect(&self, intent: Intent, uid: String) -> Result<Binding> {
        intent.validate()?;
        self.hub.still_here()?;
        self.origin.still_here()?;
        self.hub.local_paths(&intent.source())?;
        self.origin.local_paths(&intent.target_ref)?;
        no_linked_checkouts(&self.origin)?;
        let checkout = symref(&self.origin, "HEAD")
            .await?
            .ok_or("git_checkout_detached")?;
        branch(&checkout)?;
        self.origin.local_paths(&checkout)?;
        if checkout.eq_ignore_ascii_case(&intent.target_ref) {
            return Err("git_target_checked_out");
        }
        let checkout_commit = commit(&self.origin, &checkout)
            .await?
            .ok_or("git_checkout_unborn")?;
        let expected_old = commit(&self.origin, &intent.target_ref).await?;
        let source_commit = commit(&self.hub, &intent.source())
            .await?
            .ok_or("git_source_changed")?;
        if source_commit.len() != checkout_commit.len() {
            return Err("git_object_format_mismatch");
        }
        Ok(Binding {
            intent,
            project_uid: uid,
            repository: self.origin.path()?.into(),
            repository_id: self.origin.id.clone(),
            hub_id: self.hub.id.clone(),
            source_commit,
            expected_old,
            checkout,
            checkout_commit,
        })
    }

    async fn recheck(&self, b: &Binding) -> Result<()> {
        if self.origin.id != b.repository_id || self.origin.path()? != b.repository {
            return Err("git_repository_changed");
        }
        if self.hub.id != b.hub_id {
            return Err("git_hub_changed");
        }
        let now = self
            .inspect(b.intent.clone(), b.project_uid.clone())
            .await?;
        if now.checkout != b.checkout || now.checkout_commit != b.checkout_commit {
            return Err("git_checkout_changed");
        }
        if now.source_commit != b.source_commit {
            return Err("git_source_changed");
        }
        if now.expected_old != b.expected_old {
            return Err("git_target_changed");
        }
        Ok(())
    }
}

pub(crate) async fn review(
    project: &ProjectRecord,
    intent: Intent,
    uid: String,
) -> Result<Binding> {
    let pair = Pair::open(project)?;
    let b = pair.inspect(intent, uid).await?;
    match (b.intent.operation, b.expected_old.is_some()) {
        (Operation::CreateBranch, true) => Err("git_target_exists"),
        (Operation::Merge, false) => Err("git_target_missing"),
        (Operation::Merge, true) if b.expected_old.as_ref() == Some(&b.source_commit) => {
            Err("git_already_integrated")
        }
        _ => Ok(b),
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new(state: &Path) -> Result<Self> {
        let dir = state.join(format!(
            "git-stage-{}",
            mint_random_hex(16).map_err(|_| "git_stage_failed")?
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|_| "git_stage_failed")?;
        Ok(Self(dir))
    }
    async fn pack(&self, repo: &Repo, revisions: &str) -> Result<File> {
        let path = self.0.join("transfer.pack");
        repo.pack(
            revisions,
            File::create(&path).map_err(|_| "git_stage_failed")?,
        )
        .await?;
        File::open(path).map_err(|_| "git_stage_failed")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// index-pack checks links from the incoming pack. Also walk through existing
// trees, since a missing blob deeper in a reused tree is not a link in the pack.
// --quiet keeps this check bounded in memory even for large trees.
pub(crate) async fn require_history(repo: &Repo, tip: &str) -> Result<()> {
    if !repo
        .run(&[
            "rev-list",
            "--objects",
            "--quiet",
            "--missing=error",
            oid(tip)?,
        ])
        .await?
        .status
        .success()
    {
        return Err("git_incomplete_history");
    }
    Ok(())
}

pub(crate) struct Candidate {
    pair: Pair,
    pub commit: String,
    pack: File,
}

impl Candidate {
    /// All preparation, including merge conflicts and Git feature detection,
    /// finishes before reserving a grant or installing any original objects.
    pub(crate) async fn stage(state: &Path, p: &ProjectRecord, b: &Binding) -> Result<Self> {
        let pair = Pair::open(p)?;
        pair.recheck(b).await?;
        let scratch = Scratch::new(state)?;
        let isolated = Repo::open(&scratch.0)?;
        let format = match b.source_commit.len() {
            40 => "--object-format=sha1",
            64 => "--object-format=sha256",
            _ => return Err("git_invalid_commit"),
        };
        isolated
            .git(&[
                "init",
                "--bare",
                "--template=",
                "--initial-branch=preflight",
                format,
            ])
            .await?;
        let source = &b.source_commit;
        isolated
            .install(scratch.pack(&pair.hub, &format!("{source}\n")).await?)
            .await?;
        isolated
            .git(&["update-ref", "refs/heads/preflight", source])
            .await?;
        let probe = isolated
            .lock(&format!("verify HEAD {source}\n"), "probe")
            .await
            .map_err(|_| "git_ref_verification_unavailable")?;
        probe.abort().await?;
        let (commit, exclude) = match (&b.intent.operation, &b.expected_old) {
            (Operation::CreateBranch, None) => {
                // Only omit history present on both sides. A divergent checkout
                // can be absent from the isolated copy. Shallow history is not
                // proof that all ancestors exist at the destination.
                let base = &b.checkout_commit;
                let exclude = if isolated
                    .run(&["cat-file", "-e", base])
                    .await?
                    .status
                    .success()
                    && pair
                        .origin
                        .git(&["rev-parse", "--is-shallow-repository"])
                        .await?
                        == "false"
                {
                    require_history(&pair.origin, base).await?;
                    format!("^{base}\n")
                } else {
                    String::new()
                };
                (source.clone(), exclude)
            }
            (Operation::Merge, Some(old)) => {
                isolated
                    .install(scratch.pack(&pair.origin, &format!("{old}\n")).await?)
                    .await?;
                let merged = isolated
                    .run(&["merge-tree", "--write-tree", old, source])
                    .await?;
                match merged.status.code() {
                    Some(1) => return Err("git_merge_conflict"),
                    Some(0) => {}
                    _ => return Err("git_merge_unavailable"),
                }
                let tree = String::from_utf8(merged.stdout).map_err(|_| "git_merge_unavailable")?;
                let hash = isolated
                    .git(&[
                        "commit-tree",
                        oid(tree.trim())?,
                        "-p",
                        old,
                        "-p",
                        source,
                        "-m",
                        "Merge approved MPA delivery",
                    ])
                    .await?;
                (hash, format!("^{old}\n"))
            }
            _ => return Err("git_invalid_binding"),
        };
        isolated
            .git(&[
                "fsck",
                "--connectivity-only",
                "--no-dangling",
                oid(&commit)?,
            ])
            .await?;
        let pack = scratch
            .pack(&isolated, &format!("{commit}\n{exclude}"))
            .await?;
        pair.recheck(b).await?;
        Ok(Self { pair, commit, pack })
    }

    /// The caller must durably mark the grant issued before this method.
    /// No ref write has been sent until Ready::commit is called.
    pub(crate) async fn ready(self, b: &Binding, id: &str) -> Result<Ready> {
        let pair = self.pair;
        pair.recheck(b).await?;
        let source = pair
            .hub
            .lock(
                &format!("verify {} {}\n", b.intent.source(), b.source_commit),
                "verify",
            )
            .await?;
        pair.origin.still_here()?;
        pair.origin.local_paths(&b.intent.target_ref)?;
        pair.origin.install(self.pack).await?;
        require_history(&pair.origin, &self.commit).await?;
        pair.origin.local_paths(&b.intent.target_ref)?;
        let target = &b.intent.target_ref;
        let change = match &b.expected_old {
            Some(old) => format!("update {target} {} {old}", self.commit),
            None => format!("create {target} {}", self.commit),
        };
        // --no-deref keeps HEAD itself locked. Check its symbolic target
        // again under that lock in case two branches share the same tip.
        let cas = pair
            .origin
            .lock(
                &format!("verify HEAD {}\n{change}\n", b.checkout_commit),
                &format!("mpa:{id}"),
            )
            .await?;
        pair.recheck(b).await?;
        Ok(Ready { cas, source })
    }
}

pub(crate) struct Ready {
    cas: process::Transaction,
    source: process::Transaction,
}
impl Ready {
    pub(crate) async fn commit(self) -> Result<()> {
        let outcome = self.cas.commit().await;
        // A late failure to release the read-only source lock cannot undo
        // a confirmed destination commit.
        let _ = self.source.abort().await;
        outcome
    }
}

/// A matching SHA alone is insufficient. A manual update might have written
/// that same commit. Missing or expired evidence leaves the grant quarantined.
pub(crate) async fn confirmed(
    p: &ProjectRecord,
    b: &Binding,
    id: &str,
    candidate: &str,
) -> Result<bool> {
    let repo = original(p)?;
    if repo.id != b.repository_id || repo.path()? != b.repository {
        return Err("git_repository_changed");
    }
    let target = &b.intent.target_ref;
    branch(target)?;
    repo.local_paths(target)?;
    if commit(&repo, target).await?.as_deref() != Some(oid(candidate)?) {
        return Ok(false);
    }
    let proof = repo
        .git(&[
            "reflog",
            "show",
            "-n",
            "1",
            "--format=%H%x00%gs",
            target,
            "--",
        ])
        .await?;
    Ok(proof == format!("{candidate}\0mpa:{id}"))
}
