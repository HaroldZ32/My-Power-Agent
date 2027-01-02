use super::git::{private, BareGit};
mod composition;
mod import;
mod joint;
mod migration;
mod runs;
use super::tree::{self, Archive, Scan};
use super::{External, Ledger, Op, Snapshot, Source, FORMAT};
use crate::control_plane::{ControlError as Error, ControlPlaneHandle};
use crate::store::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use tokio::task::spawn_blocking;

type Result<T> = std::result::Result<T, Error>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedView {
    instance: String,
    root: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Preview,
    Capture {
        uid: String,
        expected_root: String,
        request_id: String,
        #[serde(default)]
        parents: Vec<String>,
    },
    Verify {
        id: String,
    },
    Diff {
        from: String,
        to: String,
    },
    Restore {
        id: String,
        request_id: String,
        expected: Option<ExpectedView>,
    },
    Merge {
        uid: String,
        base: String,
        left: String,
        right: String,
        request_id: String,
    },
    List {
        #[serde(default)]
        after: String,
    },
    Retain {
        id: String,
    },
    Release {
        id: String,
    },
    PreviewGc,
    Gc {
        uid: String,
        token: String,
    },
    Reconcile,
}

fn io_err(err: io::Error) -> Error {
    Error::Conflict(format!("snapshot_io: {err}"))
}

fn invalid() -> Error {
    Error::Invalid("invalid_snapshot_request".into())
}

fn key(request_id: &str) -> Result<String> {
    if request_id.trim().is_empty() || request_id.len() > 128 || request_id.contains('\0') {
        return Err(invalid());
    }
    Ok(format!("user:{request_id}"))
}

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|_| Error::Internal("invalid_snapshot_record".into()))
}

async fn ledger(cp: &ControlPlaneHandle, project: &str, uid: &str, op: Op) -> Result<Value> {
    cp.snapshot_ledger(Ledger {
        project: project.into(),
        uid: uid.into(),
        op,
    })
    .await
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T> {
    spawn_blocking(f)
        .await
        .map_err(|_| Error::Internal("snapshot_worker".into()))?
        .map_err(io_err)
}

/// Access is scoped to one live project incarnation. Callers hold the
/// snapshot read lock for reads and the write lock for all ref changes.
struct SnapshotStore<'a> {
    cp: &'a ControlPlaneHandle,
    project: String,
    uid: String,
    location: PathBuf,
    dir: PathBuf,
}

impl<'a> SnapshotStore<'a> {
    async fn open(cp: &'a ControlPlaneHandle, project: String) -> Result<Self> {
        let scope = ledger(cp, &project, "", Op::Scope).await?;
        let uid: String = parse(scope["uid"].clone())?;
        if !tree::is_hex(&uid, 32) {
            return Err(invalid());
        }
        let location: PathBuf = parse(scope["path"].clone())?;
        let dir = cp
            .orchestrator()
            .paths
            .data_root
            .canonicalize()
            .map_err(io_err)?
            .join("snapshots");
        if location
            .canonicalize()
            .is_ok_and(|path| dir.starts_with(path))
        {
            return Err(Error::Conflict("snapshot_protected_source".into()));
        }
        private(&dir).map_err(io_err)?;
        Ok(Self {
            cp,
            project,
            uid,
            location,
            dir,
        })
    }

    fn authorize(&self, uid: &str) -> Result<()> {
        if self.uid != uid {
            return Err(Error::Conflict("snapshot_project_changed".into()));
        }
        Ok(())
    }

    async fn op(&self, op: Op) -> Result<Value> {
        ledger(self.cp, &self.project, &self.uid, op).await
    }

    async fn repo(&self, create: bool) -> Result<BareGit> {
        BareGit::open(&self.dir, &self.uid, create)
            .await
            .map_err(io_err)
    }

    async fn record(&self, id: &str) -> Result<Snapshot> {
        parse(self.op(Op::Record(id.into())).await?)
    }

    async fn read(&self, id: &str) -> Result<Archive> {
        let snap = self.record(id).await?;
        self.repo(false).await?.read(&snap).await.map_err(io_err)
    }

    async fn verify(&self, id: &str) -> Result<Value> {
        let snap = self.record(id).await?;
        self.repo(false).await?.read(&snap).await.map_err(io_err)?;
        Ok(json!(snap))
    }

    async fn scan(&self) -> Result<(Scan, External)> {
        let scratch = self.dir.clone();
        let location = self.location.clone();
        let memory = self.cp.memory().resolved_memory_dir().await;
        let state = self.cp.state_dir().to_owned();
        blocking(move || {
            let source = location.canonicalize()?;
            if location.symlink_metadata()?.file_type().is_symlink() {
                return Err(io::Error::other("snapshot_source_changed"));
            }
            for protected in [scratch.parent().unwrap(), &state, &memory] {
                let path = protected
                    .canonicalize()
                    .or_else(|_| std::path::absolute(protected))?;
                if path.starts_with(&source) || source.starts_with(&path) {
                    return Err(io::Error::other("snapshot_protected_source"));
                }
            }
            let meta = source.metadata()?;
            super::source::check_location(&source)?;
            let scan = tree::scan_source(&source, &scratch)?;
            let mapping = External {
                kind: "directory".into(),
                identity: format!("{}:{}", meta.dev(), meta.ino()),
                path: source
                    .to_str()
                    .ok_or_else(|| io::Error::other("invalid_source_path"))?
                    .into(),
                version: String::new(),
            };
            Ok((scan, mapping))
        })
        .await
    }

    async fn restore(
        &self,
        id: &str,
        request_id: &str,
        expected: Option<ExpectedView>,
    ) -> Result<Value> {
        let key = key(request_id)?;
        if let Some(e) = &expected {
            self.authorize(&e.instance)?;
        }
        let snapshot = self.record(id).await?;
        if expected.is_some_and(|e| e.root != snapshot.root) {
            return Err(Error::Conflict("snapshot_view_changed".into()));
        }
        let archive = self
            .repo(false)
            .await?
            .read(&snapshot)
            .await
            .map_err(io_err)?;
        let scratch = self.dir.clone();
        let views = scratch.join("views");
        let home = views.join(&self.uid);
        let dest = home.join(sha256_hex(&format!("{id}:{key}")));
        blocking(move || {
            private(&views)?;
            private(&home)?;
            // Another reader may win the no-replace rename after this
            // lookup. Accept its result only after checking the entire view.
            let existing = if dest.try_exists()? {
                true
            } else {
                match archive.restore(&dest, &scratch) {
                    Ok(()) => false,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => true,
                    Err(e) => return Err(e),
                }
            };
            if existing {
                let current = tree::scan(&dest, &scratch)?;
                if !current.excluded.is_empty()
                    || !current.issues.is_empty()
                    || current.archive.root()? != snapshot.root
                {
                    return Err(io::Error::other("snapshot_view_changed"));
                }
            }
            Ok(json!({"id":snapshot.id,"root":snapshot.root,"path":dest}))
        })
        .await
    }

    async fn reconcile(&self, snap: &Snapshot) -> Result<Value> {
        self.authorize(&snap.uid)?;
        // A draft is committed with its exact interaction receipt. A
        // crash between staging bytes and that transaction grants nothing.
        if snap.purpose == "checkpoint" {
            self.op(Op::Quarantine(snap.id.clone())).await?;
            return Ok(Value::Null);
        }
        let stored = self.repo(false).await;
        let check = match stored {
            Ok(repo) => {
                repo.sync().await.map_err(io_err)?;
                repo.read(snap).await.map_err(io_err)
            }
            Err(e) => Err(e),
        };
        if let Err(err) = check {
            self.op(Op::Quarantine(snap.id.clone())).await?;
            return Err(err);
        }
        self.op(Op::Publish(snap.id.clone())).await
    }

    async fn publish(&self, snap: &Snapshot, archive: Archive) -> Result<Value> {
        let repo = self.repo(true).await?;
        repo.store(snap, archive).await.map_err(io_err)?;
        self.reconcile(snap).await
    }

    async fn capture(&self, request: Request) -> Result<Value> {
        let (uid, request_id) = match &request {
            Request::Capture {
                uid, request_id, ..
            }
            | Request::Merge {
                uid, request_id, ..
            } => (uid, request_id),
            _ => return Err(invalid()),
        };
        self.authorize(uid)?;
        let key = key(request_id)?;
        let input = sha256_hex(&json!(request).to_string());
        let saved = self
            .op(Op::Recall {
                key: key.clone(),
                input: input.clone(),
            })
            .await?;
        let retry = if saved.is_null() {
            None
        } else {
            let snap: Snapshot = parse(saved["snapshot"].clone())?;
            if saved["state"] == "available" {
                return self.verify(&snap.id).await;
            }
            if let Ok(repo) = self.repo(false).await {
                if repo.read(&snap).await.is_ok() {
                    repo.sync().await.map_err(io_err)?;
                    return self.op(Op::Publish(snap.id)).await;
                }
            }
            Some(snap)
        };
        let (archive, purpose, parents, source, root) = match request {
            Request::Capture {
                expected_root,
                parents,
                ..
            } => {
                if parents.len() > 128 {
                    return Err(invalid());
                }
                for id in &parents {
                    self.verify(id).await?;
                }
                let (scan, mut external) = self.scan().await?;
                if !scan.issues.is_empty() {
                    return Err(Error::Conflict("snapshot_preview_issues".into()));
                }
                let root = scan.archive.root().map_err(io_err)?;
                if expected_root != root {
                    return Err(Error::Conflict("snapshot_preview_changed".into()));
                }
                external.version = root.clone();
                (
                    scan.archive,
                    "manual",
                    parents,
                    Source {
                        external: Some(external),
                        ..Source::default()
                    },
                    root,
                )
            }
            Request::Merge {
                base, left, right, ..
            } => {
                let common = self.read(&base).await?;
                let a = self.read(&left).await?;
                let b = self.read(&right).await?;
                let archive = match common.merge(&a, &b) {
                    Ok(archive) => archive,
                    Err(conflicts) => return Ok(json!({"conflicts":conflicts})),
                };
                let root = archive.root().map_err(io_err)?;
                let mut parents = vec![left, right];
                parents.dedup();
                (
                    archive,
                    "merge",
                    parents,
                    Source {
                        evidence: json!({"base":base}),
                        ..Source::default()
                    },
                    root,
                )
            }
            _ => return Err(invalid()),
        };
        let snap = if let Some(old) = retry {
            if old.root != root || old.source != source {
                return Err(Error::Conflict("snapshot_source_changed".into()));
            }
            old
        } else {
            let snapshot = Snapshot {
                id: String::new(),
                uid: self.uid.clone(),
                format: FORMAT.into(),
                root,
                parents,
                purpose: purpose.into(),
                source,
                created_ms: 0,
            };
            parse(
                self.op(Op::Reserve {
                    key,
                    input,
                    snapshot: Box::new(snapshot),
                })
                .await?,
            )?
        };
        self.publish(&snap, archive).await
    }

    async fn retain(&self, id: String, retain: bool) -> Result<Value> {
        if retain {
            self.verify(&id).await?;
        }
        self.op(Op::Pin { id, retain }).await
    }

    async fn collect(&self, ids: Vec<String>) -> Result<Value> {
        if !ids.is_empty() {
            let repo = self.repo(false).await?;
            // A damaged retained ref must never become unreachable as a side
            // effect of pruning other snapshots. Recheck on crash recovery.
            let mut after = String::new();
            loop {
                let page = self.op(Op::List { after }).await?;
                for item in page["items"].as_array().unwrap() {
                    if item["state"] == "available" {
                        let snap: Snapshot = parse(item["snapshot"].clone())?;
                        repo.read(&snap).await.map_err(io_err)?;
                    }
                }
                let Some(cursor) = page["next"].as_str() else {
                    break;
                };
                after = cursor.to_owned();
            }
            repo.remove(&ids).await.map_err(io_err)?;
        }
        self.op(Op::Collected(ids)).await
    }

    async fn execute(&self, req: Request) -> Result<Value> {
        match req {
            Request::Preview => {
                let (scan, source) = self.scan().await?;
                let root = if scan.issues.is_empty() {
                    Some(scan.archive.root().map_err(io_err)?)
                } else {
                    None
                };
                Ok(
                    json!({"uid":self.uid,"format":FORMAT,"root":root,"source":source,
                    "paths":scan.archive.tree.keys().collect::<Vec<_>>(),"excluded":scan.excluded,"issues":scan.issues}),
                )
            }
            Request::Verify { id } => self.verify(&id).await,
            Request::List { after } => self.op(Op::List { after }).await,
            Request::Capture { .. } | Request::Merge { .. } => self.capture(req).await,
            Request::Diff { from, to } => {
                let changes = self.read(&from).await?.diff(&self.read(&to).await?);
                Ok(json!({"from":from,"to":to,"changes":changes}))
            }
            Request::Restore {
                id,
                request_id,
                expected,
            } => self.restore(&id, &request_id, expected).await,
            Request::Retain { id } => self.retain(id, true).await,
            Request::Release { id } => self.retain(id, false).await,
            Request::PreviewGc => self.op(Op::PreviewGc).await,
            Request::Gc { uid, token } => {
                self.authorize(&uid)?;
                let plan = self.op(Op::Collect(token)).await?;
                self.collect(parse(plan["ids"].clone())?).await
            }
            Request::Reconcile => self.cp.reconcile_snapshots(Some(&self.project)).await,
        }
    }
}

impl ControlPlaneHandle {
    pub(crate) async fn delivery_snapshot(
        &self,
        project: &str,
        uid: &str,
        id: &str,
    ) -> Result<(Archive, PathBuf)> {
        let _read = self.snapshot_lock.read().await;
        let store = SnapshotStore::open(self, project.into()).await?;
        store.authorize(uid)?;
        Ok((store.read(id).await?, store.dir))
    }

    // The secretary holds the lifecycle lock across grant verification,
    // publication and recording the exact import receipt.
    pub(crate) async fn import_snapshot_locked(
        &self,
        project: &str,
        request: Value,
    ) -> Result<Value> {
        let _writer = self.snapshot_lock.write().await;
        import::run(self, project, request).await
    }

    pub async fn snapshot_request(&self, mut request: Value) -> Result<Value> {
        let object = request.as_object_mut().ok_or_else(invalid)?;
        let project = object.remove("project").ok_or_else(invalid)?;
        let project = project.as_str().ok_or_else(invalid)?.to_owned();
        if matches!(
            request["action"].as_str(),
            Some(
                "migration_status"
                    | "pause_migration"
                    | "preview_migration"
                    | "cancel_migration"
                    | "import_migration"
                    | "activate_migration"
                    | "preview_rollback"
                    | "rollback_migration"
            )
        ) {
            let cp = self.clone();
            return tokio::spawn(async move {
                let _lifecycle = cp.lifecycle_lock.lock().await;
                let _writer = cp.snapshot_lock.write().await;
                let store = SnapshotStore::open(&cp, project).await?;
                migration::run(&store, request).await
            })
            .await
            .map_err(|_| Error::Internal("migration_worker".into()))?;
        }
        if matches!(
            request["action"].as_str(),
            Some("preview_import" | "import" | "pending_imports" | "cancel_import")
        ) {
            if request["request_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("internal:secretary:"))
            {
                return Err(invalid());
            }
            let cp = self.clone();
            return tokio::spawn(async move {
                let _lifecycle = cp.lifecycle_lock.lock().await;
                cp.import_snapshot_locked(&project, request).await
            })
            .await
            .map_err(|_| Error::Internal("snapshot_import_worker".into()))?;
        }
        let request: Request = serde_json::from_value(request).map_err(|_| invalid())?;
        let cp = self.clone();
        // Finish the journaled operation even if the client disconnects.
        tokio::spawn(async move {
            if matches!(
                request,
                Request::Preview
                    | Request::Verify { .. }
                    | Request::List { .. }
                    | Request::Diff { .. }
                    | Request::Restore { .. }
                    | Request::PreviewGc
            ) {
                let _reader = cp.snapshot_lock.read().await;
                SnapshotStore::open(&cp, project)
                    .await?
                    .execute(request)
                    .await
            } else {
                let _writer = cp.snapshot_lock.write().await;
                SnapshotStore::open(&cp, project)
                    .await?
                    .execute(request)
                    .await
            }
        })
        .await
        .map_err(|_| Error::Internal("snapshot_worker".into()))?
    }

    async fn reconcile_snapshots(&self, only: Option<&str>) -> Result<Value> {
        let pending = ledger(self, "", "", Op::Unfinished).await?;
        let mut completed = Vec::new();
        let mut blocked = Vec::new();
        for row in pending.as_array().unwrap() {
            let project = row["project"].as_str().ok_or_else(invalid)?;
            if only.is_some_and(|p| p != project) {
                continue;
            }
            let snap: Snapshot = serde_json::from_str(row["intent"].as_str().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            let result = async {
                let store = SnapshotStore::open(self, project.to_owned()).await?;
                store.authorize(&snap.uid)?;
                if row["state"] == "writing" {
                    store.reconcile(&snap).await
                } else {
                    store.collect(vec![snap.id.clone()]).await
                }
            }
            .await;
            match result {
                Ok(_) => completed.push(snap.id),
                Err(_) => blocked.push(snap.id),
            }
        }
        Ok(json!({"completed":completed,"blocked":blocked}))
    }

    pub async fn recover_snapshots(&self) -> Result<usize> {
        let _writer = self.snapshot_lock.write().await;
        let pending = import::recover(self).await?;
        let report = self.reconcile_snapshots(None).await?;
        Ok(pending + report["blocked"].as_array().unwrap().len())
    }
}
