//! Only the first attempt may initialize the source. A commit marker and an
//! atomic directory rename bridge the two gaps before SQLite can bind the UID.
use super::local::Repo;
use crate::memory::config::ensure_private_dir;
use crate::store::mint_random_hex;
use std::fs;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, &'static str>;
const UNKNOWN: &str = "project_import_needs_reconciliation";
const CHANGED: &str = "project_import_source_changed";

pub(crate) struct Source(Repo);

impl Source {
    pub fn open(path: &Path) -> Result<Self> {
        let repo = Repo::open(path)?;
        if path != Path::new(repo.path()?) {
            return Err(CHANGED);
        }
        Ok(Self(repo))
    }

    pub fn directory_id(&self) -> &str {
        &self.0.id
    }

    pub fn identity(&self) -> Result<String> {
        self.0.still_here()?;
        if !self.has_repository()? {
            return Ok(self.0.id.clone());
        }
        let git = Repo::open(&Path::new(self.0.path()?).join(".git"))?;
        git.local_paths("index")?;
        Ok(format!("{}/{}", self.0.id, git.id))
    }

    fn has_repository(&self) -> Result<bool> {
        match fs::symlink_metadata(Path::new(self.0.path()?).join(".git")) {
            Ok(meta) if meta.is_dir() => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            _ => Err("project_import_requires_repository_root"),
        }
    }

    async fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = self.0.worktree(args).await?;
        if !out.status.success() {
            return Err("git_import_command_failed");
        }
        Ok(out.stdout)
    }

    pub(crate) async fn head(&self) -> Result<Option<String>> {
        let result = self
            .0
            .worktree(&[
                "--git-dir=.git",
                "rev-parse",
                "--verify",
                "--quiet",
                "HEAD^{commit}",
            ])
            .await?;
        if result.status.code() == Some(1) {
            return Ok(None);
        }
        if !result.status.success() {
            return Err("invalid_project_source");
        }
        Ok(Some(
            String::from_utf8(result.stdout)
                .map_err(|_| CHANGED)?
                .trim()
                .to_owned(),
        ))
    }

    /// A clean repository needs no potentially mutating source step.
    pub async fn inspect(&self, snapshot: bool) -> Result<Option<String>> {
        if !self.has_repository()? {
            if self
                .0
                .worktree(&["rev-parse", "--git-dir"])
                .await?
                .status
                .success()
            {
                return Err("project_import_requires_repository_root");
            }
            return Ok(None);
        }
        let status = self
            .git(&[
                "--git-dir=.git",
                "--work-tree=.",
                "status",
                "--porcelain",
                "-z",
            ])
            .await?;
        if !status.is_empty() {
            if !snapshot {
                return Err(
                    "working tree has uncommitted changes; commit/stash first or pass --snapshot",
                );
            }
            return Ok(None);
        }
        self.head().await
    }

    pub async fn initialize(&self, id: &str, fresh: bool, snapshot: bool) -> Result<String> {
        let marker = format!("MPA-Import: {id}");
        if fresh {
            let plain = !self.has_repository()?;
            if plain {
                self.git(&["init", "--quiet", "--template="]).await?;
            } else if !snapshot && self.inspect(false).await?.is_some() {
                return Err(CHANGED);
            }
            self.git(&["--git-dir=.git", "--work-tree=.", "add", "-A"])
                .await?;
            self.git(&[
                "--git-dir=.git",
                "--work-tree=.",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "chore: mpa project snapshot",
                "-m",
                &marker,
            ])
            .await?;
        }
        if !self.has_repository()? {
            return Err(UNKNOWN);
        }
        let commit = self.head().await?.ok_or(UNKNOWN)?;
        let message = self
            .git(&["--git-dir=.git", "log", "-1", "--format=%B", &commit, "--"])
            .await?;
        if !String::from_utf8_lossy(&message)
            .lines()
            .any(|line| line == marker)
        {
            return Err(UNKNOWN);
        }
        Ok(commit)
    }

    pub async fn publish(&self, hub: &Path, id: &str, expected: &str) -> Result<()> {
        if fs::symlink_metadata(hub).is_ok() {
            return verify_hub(hub, id, expected).await;
        }
        if self.head().await?.as_deref() != Some(expected) {
            return Err(CHANGED);
        }
        let parent = hub.parent().ok_or(UNKNOWN)?;
        ensure_private_dir(parent).map_err(|_| "invalid_project_workspace")?;
        let stage = parent.join(format!(
            "import-{}",
            mint_random_hex(16).map_err(|_| UNKNOWN)?
        ));
        fs::create_dir(&stage).map_err(|_| "project_import_staging_failed")?;
        let scratch = Scratch(stage);
        let path = scratch.0.to_str().ok_or(UNKNOWN)?;
        self.git(&[
            "clone",
            "--bare",
            "--no-local",
            "--template=",
            "--",
            ".",
            path,
        ])
        .await?;
        let repo = Repo::open(&scratch.0)?;
        repo.git(&["remote", "remove", "origin"]).await?;
        fs::write(scratch.0.join("mpa-import-id"), id).map_err(|_| UNKNOWN)?;
        verify_hub(&scratch.0, id, expected).await?;
        self.0.still_here()?;
        if fs::symlink_metadata(hub).is_ok() {
            return Err("unclaimed_project_hub");
        }
        fs::rename(&scratch.0, hub).map_err(|_| "project_import_publish_failed")?;
        verify_hub(hub, id, expected).await
    }
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn verify_hub(hub: &Path, id: &str, expected: &str) -> Result<()> {
    let repo = Repo::open(hub)?;
    if !fs::symlink_metadata(hub).is_ok_and(|m| m.is_dir())
        || fs::read_to_string(hub.join("mpa-import-id"))
            .ok()
            .as_deref()
            != Some(id)
        || repo.git(&["rev-parse", "--is-bare-repository"]).await? != "true"
        || repo
            .git(&["rev-parse", "--verify", "HEAD^{commit}"])
            .await?
            != expected
        || !repo.git(&["remote"]).await?.is_empty()
    {
        return Err(UNKNOWN);
    }
    Ok(())
}
