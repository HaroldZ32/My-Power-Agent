//! The preview binds a canonical source identity, exact content, exclusions,
//! and project name. A completed request can be replayed even after moving
//! the source directory.
use super::*;
use crate::orchestrator::git::local::Repo;
use crate::snapshot::{source, Import};
use std::path::Path;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Create {
    PreviewImport {
        location: PathBuf,
        commit: Option<String>,
    },
    Import {
        location: PathBuf,
        commit: Option<String>,
        digest: String,
        request_id: String,
    },
    PendingImports,
    CancelImport {
        id: String,
    },
}

async fn step(cp: &ControlPlaneHandle, project: &str, req: Import) -> Result<Value> {
    ledger(cp, project, "", Op::Import(Box::new(req))).await
}

struct Preview {
    source: External,
    scan: Scan,
    working_changes: Vec<String>,
    working_issues: Vec<String>,
    root: Option<String>,
}

impl Preview {
    fn digest(&self, project: &str) -> Option<String> {
        self.root.as_ref().map(|root| {
            sha256_hex(&json!([FORMAT, project, self.source, root, self.scan.excluded]).to_string())
        })
    }
    fn view(&self, project: &str) -> Value {
        json!({"project":project,"source":self.source,"root":self.root,"format":FORMAT,"digest":self.digest(project),
            "paths":self.scan.archive.tree.keys().collect::<Vec<_>>(),
            "excluded":self.scan.excluded,"issues":self.scan.issues,
            "working_changes":self.working_changes,"working_issues":self.working_issues})
    }
}

fn data_root(cp: &ControlPlaneHandle) -> Result<PathBuf> {
    crate::storage::resolve(&cp.orchestrator().paths.data_root)
        .map_err(|_| Error::Conflict("invalid_snapshot_data".into()))
}

async fn preview(
    cp: &ControlPlaneHandle,
    location: &Path,
    commit: Option<&str>,
) -> Result<Preview> {
    if !location.is_absolute() || !location.symlink_metadata().map_err(io_err)?.is_dir() {
        return Err(Error::Invalid(
            "snapshot_absolute_directory_required".into(),
        ));
    }
    let path = location.canonicalize().map_err(io_err)?;
    cp.check_snapshot_location(&path).await?;
    let opened = Repo::open(&path).map_err(|e| Error::Conflict(e.into()))?;
    let mut external = External {
        kind: "directory".into(),
        path: path.to_str().ok_or_else(invalid)?.into(),
        identity: opened.id.clone(),
        version: String::new(),
    };
    let bare = source::is_bare(&path);
    if bare && commit.is_none() {
        return Err(Error::Invalid("snapshot_bare_requires_commit".into()));
    }
    let mut working_changes = Vec::new();
    let mut working_issues = Vec::new();
    let scratch = cp.state_dir().to_owned();
    let working = || {
        let path = path.clone();
        let scratch = scratch.clone();
        blocking(move || tree::scan_source(&path, &scratch))
    };
    let scan = if let Some(commit) = commit {
        let git_path = if bare {
            path.clone()
        } else {
            path.join(".git")
        };
        let git = source::repository(&git_path).map_err(io_err)?;
        external.identity = format!("{}/{}", opened.id, git.id);
        external.kind = "git".into();
        external.version = commit.into();
        let scan = source::commit(&git, commit, &scratch)
            .await
            .map_err(io_err)?;
        if !bare {
            // Compare bytes without asking Git to run worktree filters.
            match working().await {
                Ok(current) => {
                    working_issues = current.issues;
                    working_changes = scan.archive.diff(&current.archive);
                }
                Err(e) => working_issues.push(e.to_string()),
            }
        }
        git.still_here().map_err(|e| Error::Conflict(e.into()))?;
        scan
    } else {
        working().await?
    };
    opened.still_here().map_err(|e| Error::Conflict(e.into()))?;
    let root = if scan.issues.is_empty() {
        Some(scan.archive.root().map_err(io_err)?)
    } else {
        None
    };
    if commit.is_none() {
        external.version = root.clone().unwrap_or_default()
    }
    Ok(Preview {
        source: external,
        scan,
        working_changes,
        working_issues,
        root,
    })
}

fn private_storage(cp: &ControlPlaneHandle, data: &str) -> Result<PathBuf> {
    if data_root(cp)? != Path::new(data) {
        return Err(Error::Conflict("snapshot_data_changed".into()));
    }
    cp.orchestrator()
        .claim_workspaces()
        .map_err(Error::Conflict)?;
    let dir = Path::new(data).join("snapshots");
    private(&dir).map_err(io_err)?;
    Ok(dir)
}

async fn finish(
    cp: &ControlPlaneHandle,
    project: &str,
    snap: &Snapshot,
    data: &str,
) -> Result<Value> {
    let dir = private_storage(cp, data)?;
    let repo = BareGit::open(&dir, &snap.uid, false)
        .await
        .map_err(io_err)?;
    repo.sync().await.map_err(io_err)?;
    let archive = repo.read(snap).await.map_err(io_err)?;
    verify_restore(archive, dir).await?;
    step(
        cp,
        project,
        Import::Publish {
            id: snap.id.clone(),
        },
    )
    .await
}

pub(super) async fn verify_restore(archive: Archive, dir: PathBuf) -> Result<()> {
    blocking(move || {
        let temp = tempfile::Builder::new()
            .prefix(".check-")
            .tempdir_in(&dir)?;
        archive.restore(&temp.path().join("source"), &dir)
    })
    .await
}

impl ControlPlaneHandle {
    /// Only a reviewed home-screen plan can create a baseline without a source.
    /// Use the standard reservation, read-back, restore and publication pipeline.
    pub(crate) async fn create_empty_snapshot_locked(
        &self,
        project: &str,
        review: &str,
    ) -> Result<Value> {
        let _writer = self.snapshot_lock.write().await;
        let location = self
            .orchestrator()
            .paths
            .project_workspace_root(project)
            .map_err(Error::Invalid)?
            .join("origin");
        let scan = Scan::default();
        let root = scan.archive.root().map_err(io_err)?;
        // The managed location is a reservation only. Never scan or create it.
        let empty = Preview {
            source: External {
                kind: "managed_empty".into(),
                path: location.to_str().ok_or_else(invalid)?.into(),
                version: root.clone(),
                identity: review.to_owned(),
            },
            scan,
            root: Some(root),
            working_changes: vec![],
            working_issues: vec![],
        };
        let digest = empty.digest(project).ok_or_else(invalid)?;
        create(
            self,
            project,
            location,
            None,
            digest,
            format!("internal:secretary:empty:{review}"),
            Some(empty),
        )
        .await
    }
}

async fn create(
    cp: &ControlPlaneHandle,
    project: &str,
    location: PathBuf,
    commit: Option<String>,
    digest: String,
    key: String,
    empty: Option<Preview>,
) -> Result<Value> {
    if !tree::is_hex(&digest, 64) {
        return Err(invalid());
    }
    let input = crate::snapshot::import_input(project, &location, commit.as_deref(), &digest);
    let saved = step(
        cp,
        project,
        Import::Lookup {
            key: key.clone(),
            input: input.clone(),
        },
    )
    .await?;
    if saved["state"] == "created" {
        SnapshotStore::open(cp, project.to_owned())
            .await?
            .verify(saved["snapshot"]["id"].as_str().ok_or_else(invalid)?)
            .await?;
        return Ok(saved);
    }
    let retry = if saved.is_null() {
        None
    } else {
        let snap: Snapshot = parse(saved["snapshot"].clone())?;
        let data = saved["data"].as_str().ok_or_else(invalid)?;
        let dir = private_storage(cp, data)?;
        if let Ok(repo) = BareGit::open(&dir, &snap.uid, false).await {
            if repo.read(&snap).await.is_ok() {
                return finish(cp, project, &snap, data).await;
            }
        }
        Some(snap)
    };
    let selected = match empty {
        Some(empty) => empty,
        None => preview(cp, &location, commit.as_deref()).await?,
    };
    if selected.digest(project).as_deref() != Some(&digest) {
        return Err(Error::Conflict("snapshot_preview_changed".into()));
    }
    let data = data_root(cp)?;
    let data = data.to_str().ok_or_else(invalid)?;
    let dir = private_storage(cp, data)?;
    let snap = match retry {
        Some(old) => old,
        None => {
            match cp
                .orchestrator()
                .paths
                .project_workspace_root(project)
                .map_err(Error::Invalid)?
                .symlink_metadata()
            {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_err(e)),
                Ok(_) => return Err(Error::Conflict("unclaimed_project_workspace".into())),
            }
            let snapshot = Snapshot {
                id: String::new(),
                uid: String::new(),
                purpose: "baseline".into(),
                format: FORMAT.into(),
                root: selected.root.ok_or_else(invalid)?,
                parents: vec![],
                created_ms: 0,
                source: Source {
                    external: Some(selected.source),
                    ..Source::default()
                },
            };
            let op = step(
                cp,
                project,
                Import::Begin {
                    key,
                    input,
                    snapshot: Box::new(snapshot),
                    data: data.into(),
                },
            )
            .await?;
            parse(op["snapshot"].clone())?
        }
    };
    let repo = BareGit::open(&dir, &snap.uid, true).await.map_err(io_err)?;
    repo.store(&snap, selected.scan.archive)
        .await
        .map_err(io_err)?;
    finish(cp, project, &snap, data).await
}

pub(super) async fn run(cp: &ControlPlaneHandle, project: &str, request: Value) -> Result<Value> {
    crate::store::validate_project_name(project)?;
    let request: Create = serde_json::from_value(request).map_err(|_| invalid())?;
    match request {
        Create::PreviewImport { location, commit } => Ok(preview(cp, &location, commit.as_deref())
            .await?
            .view(project)),
        Create::Import {
            location,
            commit,
            digest,
            request_id,
        } => create(cp, project, location, commit, digest, request_id, None).await,
        Create::PendingImports => step(cp, project, Import::Pending).await,
        Create::CancelImport { id } => step(cp, project, Import::Cancel { id }).await,
    }
}

pub(super) async fn recover(cp: &ControlPlaneHandle) -> Result<usize> {
    let items = step(cp, "", Import::Pending).await?;
    let mut blocked = 0;
    for row in items["imports"].as_array().ok_or_else(invalid)? {
        let snap: Snapshot = parse(row["snapshot"].clone())?;
        let data = row["data"].as_str().ok_or_else(invalid)?;
        let name = row["project"].as_str().ok_or_else(invalid)?;
        if finish(cp, name, &snap, data).await.is_err() {
            blocked += 1;
        }
    }
    Ok(blocked)
}

impl ControlPlaneHandle {
    pub(crate) async fn check_snapshot_location(&self, path: &Path) -> Result<()> {
        let memory = self.memory().resolved_memory_dir().await;
        for protected in [data_root(self)?, self.state_dir().to_owned(), memory] {
            let protected = crate::storage::resolve(&protected)
                .map_err(|_| Error::Conflict("invalid_snapshot_data".into()))?;
            if protected.starts_with(path) || path.starts_with(protected) {
                return Err(Error::Conflict("snapshot_protected_source".into()));
            }
        }
        source::check_location(path).map_err(io_err)?;

        Ok(())
    }
}
