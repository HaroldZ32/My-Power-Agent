//! Materialize to a fresh directory. Database sidecars have already been
//! checkpointed. Links are installed last, never traversed during extraction.
use super::*;
use crate::orchestrator::git::local::Repo;
use std::os::unix::fs::{symlink, FileExt};

// Concurrent writers read disjoint ranges of the verified descriptor. A
// cloned File would share the seek position with every other worker.
struct Payload<'a>(&'a File, u64);

impl io::Read for Payload<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read_at(buf, self.1)?;
        self.1 += n as u64;
        Ok(n)
    }
}

impl Session {
    pub(super) async fn assemble(&mut self, package: &mut Package, dest: &Path) -> Result<()> {
        let stage = private_stage(&self.dir, ".mpa-copy-")?;
        let roots = layout(stage.path());
        for root in Root::ALL {
            private_dir(root.path(&roots))?;
        }
        // Block independent memory and workspace writers even while copying.
        private_dir(&roots.data.join("workspaces"))?;
        Pause::protect_at(&roots, &self.record.id)?;
        let steps = StorageGuard::state_file(&self.dir.join("steps"))?;
        let mut migrated = BTreeMap::new();
        for step in &self.record.steps {
            let (root, rel) = migration::binding(&step.from, &self.record.source)?;
            migrated.insert((root, rel.to_owned()), Some(step));
            migrated.insert((root, format!("{rel}-wal")), None);
        }
        let mut offset = 0;
        let mut dirs = vec![];
        let mut links = vec![];
        let mut origins = vec![];
        let mut pending = Vec::new();
        for entry in &package.manifest.entries {
            let path = entry.root.path(&roots).join(&entry.path);
            match &entry.node {
                Node::Directory => {
                    if entry.root != Root::Data || entry.path != "workspaces" {
                        private_dir(&path)?;
                    }
                    dirs.push(path);
                }
                Node::Link { target } => links.push((path, target)),
                Node::File { size, sha256 } => {
                    let start = offset;
                    offset += size;
                    if let Some(migrated) = migrated.get(&(entry.root, entry.path.clone())) {
                        if let Some(step) = migrated {
                            let mut file = backup::private_file(&steps, &step.sha256, step.bytes)?;
                            let mut out = backup::new_file(&path)?;
                            files::unpack(
                                &mut file,
                                &mut out,
                                step.bytes,
                                &step.sha256,
                                &entry.path,
                            )?;
                            out.sync_all()?;
                        }
                        continue;
                    }
                    if entry.root == Root::Data {
                        if let ["workspaces", project, "agents", _, ".git", "config"] =
                            entry.path.split('/').collect::<Vec<_>>().as_slice()
                        {
                            origins.push((path.parent().unwrap().to_owned(), *project));
                        }
                    }
                    pending.push((path, entry, start, *size, sha256));
                }
            }
        }
        crate::snapshot::tree::write_files(&mut pending, |(path, entry, start, size, sha256)| {
            let convert = |e: Box<dyn std::error::Error>| io::Error::other(e.to_string());
            let mut out = backup::new_file(path).map_err(convert)?;
            files::unpack(
                &mut Payload(&package.payload, *start),
                &mut out,
                *size,
                sha256,
                &entry.path,
            )
            .map_err(convert)?;
            if entry.root != Root::State || entry.path != "memory-config.json" {
                out.set_permissions(fs::Permissions::from_mode(entry.mode & 0o700))?;
            }
            out.sync_all()
        })?;
        self.record.config(&roots)?;
        for (path, target) in links {
            symlink(target, path)?;
        }
        // Apply the same no-external-storage Git checks before invoking Git.
        files::capture(&roots, &mut io::sink(), &mut Facts::default())?;
        for (git, project) in origins {
            self.record.origin(&git, project).await?;
        }
        for dir in dirs.iter().rev() {
            File::open(dir)?.sync_all()?;
        }
        for root in Root::ALL {
            File::open(root.path(&roots))?.sync_all()?;
        }
        let digest = checksum(&roots, &mut Facts::default())?;
        if self
            .record
            .copy_sha256
            .as_ref()
            .is_some_and(|old| old != &digest)
        {
            return Err("restore_copy_changed".into());
        }
        self.record.copy_sha256 = Some(digest);
        self.record.phase = Phase::Verifying;
        self.save()?;
        backup::publish(stage.path(), dest)
    }
}

impl Progress {
    fn config(&self, roots: &Roots) -> Result<()> {
        let path = roots.state.join("memory-config.json");
        if !path.try_exists()? {
            backup::write_private(&path, &serde_json::to_vec(&MemoryConfig::default())?)?;
        }
        let clean = Facts::default().config(File::open(&path)?)?;
        let mut config: MemoryConfig = serde_json::from_slice(&clean)?;
        config.storage.data_dir = self.target.memory.to_str().ok_or("restore_path")?.into();
        config.validate()?;
        let mut file = OpenOptions::new()
            .custom_flags(libc::O_NOFOLLOW)
            .write(true)
            .truncate(true)
            .open(path)?;
        serde_json::to_writer_pretty(&mut file, &config)?;
        file.sync_all()?;
        Ok(())
    }

    async fn origin(&self, git: &Path, project: &str) -> Result<()> {
        let repo = Repo::open(git)?;
        // A separate push target, URL rewrite, or external work tree could
        // direct later operations outside the restored workspace.
        if repo
            .run(&[
                "config",
                "--no-includes",
                "--file",
                "config",
                "--get-regexp",
                r"^(remote\.origin\.pushurl|url\..*\.(insteadof|pushinsteadof)|core\.worktree)$",
            ])
            .await?
            .status
            .code()
            != Some(1)
        {
            return Err("restore_origin_mismatch".into());
        }
        let out = repo
            .run(&[
                "config",
                "--no-includes",
                "--file",
                "config",
                "--get-all",
                "remote.origin.url",
            ])
            .await?;
        if out.status.code() == Some(1) {
            return Ok(());
        }
        let hub = |roots: &Roots| {
            ManagedPaths {
                data_root: roots.data.clone(),
            }
            .hub_git_dir(project)
        };
        let old = hub(&self.source)?;
        let url = std::str::from_utf8(&out.stdout)?
            .strip_suffix('\n')
            .ok_or("restore_origin")?;
        let path = Path::new(url.strip_prefix("file://").unwrap_or(url));
        if !out.status.success()
            || (path != old && self.hub_aliases.get(project).map(PathBuf::as_path) != Some(path))
        {
            return Err("restore_origin_mismatch".into());
        }
        repo.git(&[
            "config",
            "--no-includes",
            "--file",
            "config",
            "remote.origin.url",
            hub(&self.target)?.to_str().ok_or("restore_path")?,
        ])
        .await?;
        File::open(git.join("config"))?.sync_all()?;
        Ok(())
    }
}

pub(super) fn checksum(roots: &Roots, facts: &mut Facts) -> Result<String> {
    digest(roots, facts, false)
}

// Only the mailbox and the newly bound credentials may change while a
// transfer is installing. Keep the remaining managed tree under audit.
pub(super) fn unchanged(roots: &Roots) -> Result<String> {
    digest(roots, &mut Facts::default(), true)
}

fn digest(roots: &Roots, facts: &mut Facts, installing: bool) -> Result<String> {
    let mut entries = files::capture(roots, &mut io::sink(), facts)?;
    if installing {
        entries.retain(|e| {
            e.root != Root::State
                || !matches!(e.path.as_str(), "mailbox.sqlite3" | "mailbox.sqlite3-wal")
        });
    }
    facts.check_refs(&entries)?;
    // Capture intentionally redacts credentials. Detect injection into the
    // raw config too, before a handover can ever use this report.
    let state = StorageGuard::state_file(&roots.state)?;
    let mut config = backup::private_file(&state, "memory-config.json", u64::MAX)?;
    let (_, raw) = files::transfer(&mut config, &mut io::sink())?;
    for name in ["credentials", "admin.token", "credentials.github.json"] {
        if installing && name == "credentials" {
            continue;
        }
        match roots.state.join(name).symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err("restore_unexpected_credentials".into()),
        }
    }
    hash(&(entries, raw))
}
