//! Only stopped, token-free workspaces can be sealed. After a crash the
//! durable seal, never an unverified rescan, determines the bytes to publish.
use super::*;
use crate::snapshot::{includes, RunOp};
use std::{fs, path::Path};

fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(invalid)
}

fn identity(path: &Path) -> io::Result<String> {
    let m = path.symlink_metadata()?;
    if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(io::Error::other("unowned_run_directory"));
    }
    Ok(format!("{}:{}", m.dev(), m.ino()))
}

struct Files {
    contents: Archive,
    artifact: Option<Archive>,
    artifact_excluded: bool,
}

impl Files {
    fn scan(path: &Path, dir: &Path, expected: &str) -> io::Result<Self> {
        Self::scan_mode(path, dir, expected, true)
    }

    fn scan_mode(
        path: &Path,
        dir: &Path,
        expected: &str,
        include_artifact: bool,
    ) -> io::Result<Self> {
        if identity(path)? != expected {
            return Err(io::Error::other("run_directory_replaced"));
        }
        let data = tree::scan_run(path, dir)?;
        if !data.issues.is_empty() || data.excluded.iter().any(|p| p != "target") {
            return Err(io::Error::other("unsupported_or_excluded_run_file"));
        }
        // The only implicit build output is an independent, restricted tree.
        let artifact_excluded = !data.excluded.is_empty();
        let artifact = if include_artifact && artifact_excluded {
            let target = path.join("target");
            let m = target.symlink_metadata()?;
            if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() {
                return Err(io::Error::other("invalid_build_directory"));
            }
            let build = tree::scan_run(&target, dir)?;
            if !build.excluded.is_empty() || !build.issues.is_empty() {
                return Err(io::Error::other("invalid_artifact"));
            }
            Some(build.archive)
        } else {
            None
        };
        if identity(path)? != expected {
            return Err(io::Error::other("run_directory_replaced"));
        }
        Ok(Self {
            contents: data.archive,
            artifact,
            artifact_excluded,
        })
    }

    fn roots(&self) -> io::Result<(String, Option<String>)> {
        Ok((
            self.contents.root()?,
            self.artifact.as_ref().map(Archive::root).transpose()?,
        ))
    }

    fn verify(&self, seal: &Value) -> io::Result<()> {
        let (root, artifact) = self.roots()?;
        if seal["root"] != root || seal["artifact"] != json!(artifact) {
            return Err(io::Error::other("run_changed_after_seal"));
        }
        Ok(())
    }
}

impl<'a> SnapshotStore<'a> {
    async fn for_job(cp: &'a ControlPlaneHandle, job: &Value) -> Result<Self> {
        let store = Self::open(cp, text(&job["project"])?.into()).await?;
        store.authorize(text(&job["snapshot"]["uid"])?)?;
        if !tree::is_hex(text(&job["run"])?, 32) {
            return Err(invalid());
        }
        Ok(store)
    }

    fn workspace(&self, run: &str) -> Result<PathBuf> {
        let runs = self.dir.join("runs");
        private(&runs).map_err(io_err)?;
        let base = runs.join(&self.uid);
        private(&base).map_err(io_err)?;
        Ok(base.join(run))
    }

    async fn phase(&self, run: &str, action: RunOp) -> Result<Value> {
        self.op(Op::Run(run.into(), action)).await
    }

    // A retained workspace is only a witness. Never copy bytes from it.
    // Apply the current scope to its source tree, verify the exact diff,
    // then load the sealed archive independently from the private store.
    async fn resume_archive(&self, claim: &Value, candidate: &Value) -> Result<Archive> {
        let previous = text(&candidate["from_run"])?;
        if !tree::is_hex(previous, 32) {
            return Err(invalid());
        }
        let row = json!({"run":previous, "claim":claim,"identity":candidate["identity"]});
        let file = &candidate["file"];
        let (scan, _, changes) = self.scan_run(&row, &Value::Null, false).await?;
        if changes.is_empty()
            || scan["root"] != file["root"]
            || file["changed"] != changes.len()
            || file["manifest"] != sha256_hex(&json!(changes).to_string())
        {
            return Err(invalid());
        }
        let draft = self.read(text(&file["draft"])?).await?;
        if file["root"] != draft.root().map_err(io_err)? {
            return Err(invalid());
        }
        Ok(draft)
    }

    async fn scan_run(
        &self,
        row: &Value,
        reply: &Value,
        include_artifact: bool,
    ) -> Result<(Value, Files, Vec<String>)> {
        let claim = &row["claim"];
        let original = self.read(text(&claim["input"])?).await?;
        let base = if claim["base"] == claim["input"] {
            original.clone()
        } else {
            self.read(text(&claim["base"])?).await?
        };
        let writes: Vec<String> = parse(claim["write_paths"].clone())?;
        let exclude: Vec<String> = match claim.get("dispatch_scope") {
            Some(bound) => parse(bound["exclude"].clone())?,
            None => vec![],
        };
        let path = self.workspace(text(&row["run"])?)?;
        let dir = self.dir.clone();
        let id = text(&row["identity"])?.to_owned();
        let (mut seal, data, changes) = blocking(move || {
            let files = Files::scan_mode(&path, &dir, &id, include_artifact)?;
            let changed = original.diff(&files.contents);
            for path in &changed {
                // A newly created directory can be an implicit parent of
                // a granted path. Replacing an existing node never is.
                let parent = !original.tree.contains_key(path)
                    && files.contents.tree.get(path).is_some_and(|e| e.0 == 'd')
                    && writes.iter().any(|w| {
                        w.strip_prefix(path)
                            .is_some_and(|rest| rest.starts_with('/'))
                    });
                if includes(&exclude, path) || (!parent && !includes(&writes, path)) {
                    return Err(io::Error::other("run_path_not_authorized"));
                }
            }
            let (root, artifact) = files.roots()?;
            let paths = base.diff(&files.contents);
            Ok((
                json!({"root":root,"identity":id,"paths":paths,"artifact":artifact}),
                files,
                changed,
            ))
        })
        .await?;
        seal["evidence_digest"] = json!(sha256_hex(
            &json!([reply["evidence"], reply["note"]]).to_string()
        ));
        Ok((seal, data, changes))
    }

    async fn seal(&self, row: &Value, reply: &Value) -> Result<(Value, Files)> {
        let (seal, data, _) = self.scan_run(row, reply, true).await?;
        let decision = self
            .cp
            .work(crate::store::WorkCommand::InteractionDecision {
                run: text(&row["run"])?.into(),
            })
            .await?;
        if decision["confirmed"] == true && decision["seal"] != sha256_hex(&seal.to_string()) {
            return Err(Error::Conflict("submission_changed_after_accept".into()));
        }
        let row = self.phase(text(&row["run"])?, RunOp::Seal(seal)).await?;
        Ok((row, data))
    }

    // Reconcile an existing ref before asking for bytes. A crash after
    // publication can be recovered even if the workspace is no longer there.
    async fn save_output(
        &self,
        row: &Value,
        kind: &str,
        files: &mut Option<Files>,
    ) -> Result<String> {
        let run = text(&row["run"])?;
        let claim = &row["claim"];
        let seal = &row["seal"];
        let root = text(if kind == "artifact" {
            &seal["artifact"]
        } else {
            &seal["root"]
        })?;
        let key = format!("run:{run}:{kind}");
        let input = sha256_hex(&json!([claim, seal, kind]).to_string());
        let old = self
            .op(Op::Recall {
                key: key.clone(),
                input: input.clone(),
            })
            .await?;
        let snap: Snapshot = if old.is_null() {
            let snapshot = Snapshot {
                id: String::new(),
                uid: self.uid.clone(),
                format: FORMAT.into(),
                created_ms: 0,
                root: root.into(),
                purpose: kind.into(),
                parents: vec![text(&claim["input"])?.into()],
                source: Source {
                    run: Some(run.into()),
                    order_id: Some(text(&claim["order_id"])?.into()),
                    order_version: claim["order_version"].as_u64(),
                    evidence: json!({"digest":seal["evidence_digest"]}),
                    external: None,
                },
            };
            parse(
                self.op(Op::Reserve {
                    key,
                    input,
                    snapshot: Box::new(snapshot),
                })
                .await?,
            )?
        } else {
            let snap: Snapshot = parse(old["snapshot"].clone())?;
            if old["state"] == "available" {
                return Ok(snap.id);
            }
            if self.repo(false).await?.read(&snap).await.is_ok() {
                self.reconcile(&snap).await?;
                return Ok(snap.id);
            }
            snap
        };
        if files.is_none() {
            let path = self.workspace(run)?;
            let dir = self.dir.clone();
            let seal = seal.clone();
            let id = text(&row["identity"])?.to_owned();
            *files = Some(
                blocking(move || {
                    let data = Files::scan(&path, &dir, &id)?;
                    data.verify(&seal)?;
                    Ok(data)
                })
                .await?,
            );
        }
        let data = files.as_ref().ok_or_else(invalid)?;
        let archive = if kind == "artifact" {
            data.artifact.as_ref().ok_or_else(invalid)?
        } else {
            &data.contents
        };
        self.publish(&snap, archive.clone()).await?;
        Ok(snap.id)
    }

    async fn restorable(&self, output: &str, artifact: Option<&str>) -> Result<()> {
        for id in [Some(output), artifact].into_iter().flatten() {
            import::verify_restore(self.read(id).await?, self.dir.clone()).await?;
        }
        Ok(())
    }
}

impl ControlPlaneHandle {
    pub(crate) async fn preview_snapshot_run(&self, job: &Value, reply: &Value) -> Result<Value> {
        let _reader = self.snapshot_lock.read().await;
        let store = SnapshotStore::for_job(self, job).await?;
        let row = store.phase(text(&job["run"])?, RunOp::Inspect).await?;
        if row["phase"] != "prepared" || row["claim"] != job["snapshot"] {
            return Err(invalid());
        }
        let (seal, _, _) = store.scan_run(&row, reply, true).await?;
        Ok(
            json!({"seal":sha256_hex(&seal.to_string()),"changed":seal["paths"].as_array().map(Vec::len)}),
        )
    }

    // Read an immutable copy of the authorized files while the host is
    // running. Do not seal the Run, stage a work result or move any order.
    pub(crate) async fn stage_checkpoint(&self, job: &Value) -> Result<Value> {
        let store = SnapshotStore::for_job(self, job).await?;
        let run = text(&job["run"])?;
        let claim = &job["snapshot"];
        let row = store.phase(run, RunOp::Inspect).await?;
        if row["phase"] != "prepared"
            || row["claim"] != *claim
            || job["leader"] != false
            || job["order"]["integration_check"].is_object()
        {
            return Err(invalid());
        }
        let (scan, files, changes) = store.scan_run(&row, &Value::Null, false).await?;
        if changes.is_empty() {
            return Err(Error::Conflict("checkpoint_unchanged".into()));
        }
        let root = text(&scan["root"])?;
        let evidence = json!({"claim":sha256_hex(&claim.to_string()),
            "paths":changes.len(),"manifest":sha256_hex(&json!(changes).to_string())});
        let key = format!("run:{run}:checkpoint:{root}");
        let input = sha256_hex(&json!([root, evidence]).to_string());
        let old = store
            .op(Op::Recall {
                key: key.clone(),
                input: input.clone(),
            })
            .await?;
        let snapshot: Snapshot = if old.is_null() {
            let draft = Snapshot {
                id: String::new(),
                uid: store.uid.clone(),
                format: FORMAT.into(),
                root: root.into(),
                purpose: "checkpoint".into(),
                parents: vec![text(&claim["input"])?.into()],
                created_ms: 0,
                source: Source {
                    run: Some(run.into()),
                    order_id: Some(text(&claim["order_id"])?.into()),
                    order_version: claim["order_version"].as_u64(),
                    evidence,
                    external: None,
                },
            };
            parse(
                store
                    .op(Op::Reserve {
                        key,
                        input,
                        snapshot: Box::new(draft),
                    })
                    .await?,
            )?
        } else {
            parse(old["snapshot"].clone())?
        };
        let repo = store.repo(true).await?;
        let needs_ref = match old["state"].as_str() {
            None if old.is_null() => true,
            Some("available") => false,
            Some("writing" | "quarantined") => repo.read(&snapshot).await.is_err(),
            _ => return Err(Error::Conflict("snapshot_collected".into())),
        };
        if needs_ref {
            repo.store(&snapshot, files.contents)
                .await
                .map_err(io_err)?;
        }
        repo.sync().await.map_err(io_err)?;
        repo.read(&snapshot).await.map_err(io_err)?;
        Ok(json!({"draft":snapshot.id,"uid":snapshot.uid,"root":root,
            "artifact_excluded":files.artifact_excluded}))
    }

    pub(crate) async fn prepare_snapshot_run(&self, job: &Value) -> Result<(PathBuf, bool)> {
        let _reader = self.snapshot_lock.read().await;
        let store = SnapshotStore::for_job(self, job).await?;
        let run = text(&job["run"])?;
        let path = store.workspace(run)?;
        let candidate = store.phase(run, RunOp::Resume).await?;
        let draft = if candidate["file"].is_object() {
            store
                .resume_archive(&job["snapshot"], &candidate)
                .await
                .ok()
        } else {
            None
        };
        let restored = draft.is_some();
        let input = match draft {
            Some(verified) => verified,
            None => store
                .read(text(&job["snapshot"]["input"])?)
                .await
                .map_err(|_| Error::Conflict("snapshot_input_unavailable".into()))?,
        };
        let dir = store.dir.clone();
        let review = job["order"]["integration_check"].is_object();
        let (path, id) = blocking(move || {
            input.restore(&path, &dir)?;
            if review {
                input.review_permissions(&path, true)?;
            }
            let id = identity(&path)?;
            Ok((path, id))
        })
        .await?;
        store
            .phase(
                run,
                RunOp::Prepared {
                    identity: id,
                    candidate,
                    restored,
                },
            )
            .await?;
        Ok((path, restored))
    }

    pub(crate) async fn collect_snapshot_run(
        &self,
        job: &Value,
        reply: &Value,
        stopped: bool,
    ) -> Result<Value> {
        let _writer = self.snapshot_lock.write().await;
        let store = SnapshotStore::for_job(self, job).await?;
        let run = text(&job["run"])?;
        let mut row = store.phase(run, RunOp::Inspect).await?;
        if row["claim"] != job["snapshot"] {
            return Err(invalid());
        }
        if row["phase"] == "retained" {
            return Ok(json!({"error":row["reason"]}));
        }
        if row["phase"] == "blocked" {
            return Ok(reply.clone());
        }
        if row["phase"] == "claimed" && reply["error"] == "snapshot_input_unavailable" {
            return store.phase(run, RunOp::Unavailable).await;
        }
        let mut files = None;
        if matches!(row["phase"].as_str(), Some("claimed" | "prepared")) {
            let result = if !stopped || row["phase"] != "prepared" || reply["error"].is_string() {
                Err(Error::Conflict(
                    reply["error"]
                        .as_str()
                        .unwrap_or("run_shutdown_not_confirmed")
                        .into(),
                ))
            } else {
                store.seal(&row, reply).await
            };
            match result {
                Ok((sealed, data)) => {
                    row = sealed;
                    files = Some(data);
                }
                Err(e) => {
                    let reason = e.to_string();
                    store.phase(run, RunOp::Keep(reason.clone())).await?;
                    return Ok(json!({"error":reason}));
                }
            }
        }
        if row["phase"] == "sealed" {
            let kind = if matches!(
                reply["action"].as_str(),
                Some(
                    "wait"
                        | "scope.request"
                        | "meeting.open"
                        | "meeting.propose"
                        | "staffing.request"
                )
            ) {
                "working"
            } else {
                "candidate"
            };
            let output = store.save_output(&row, kind, &mut files).await?;
            let artifact = if row["seal"]["artifact"].is_string() {
                Some(store.save_output(&row, "artifact", &mut files).await?)
            } else {
                None
            };
            store.restorable(&output, artifact.as_deref()).await?;
            row = store.phase(run, RunOp::Attach { output, artifact }).await?;
        } else if row["phase"] == "captured" {
            store
                .restorable(text(&row["output"])?, row["artifact"].as_str())
                .await?;
        } else {
            return Err(invalid());
        }
        let mut saved = reply.clone();
        saved["snapshot_id"] = row["output"].clone();
        saved["artifact_id"] = row["artifact"].clone();
        Ok(saved)
    }

    pub(crate) async fn cleanup_snapshot_run(&self, job: &Value) -> Result<()> {
        let _reader = self.snapshot_lock.read().await;
        let store = SnapshotStore::for_job(self, job).await?;
        let run = text(&job["run"])?;
        let row = store.phase(run, RunOp::Inspect).await?;
        if row["phase"] != "finished" {
            return Ok(());
        }
        let path = store.workspace(run)?;
        let dir = store.dir.clone();
        let trash = path.with_file_name(format!(".cleanup-{run}"));
        store
            .restorable(text(&row["output"])?, row["artifact"].as_str())
            .await?;
        let expected = text(&row["identity"])?.to_owned();
        blocking(move || {
            let exists = |p: &Path| match p.symlink_metadata() {
                Ok(_) => Ok(true),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(err) => Err(err),
            };
            if exists(&path)? {
                Files::scan(&path, &dir, &expected)?.verify(&row["seal"])?;
                tree::install_new(&path, &trash)?;
            }
            if exists(&trash)? {
                let files = Files::scan(&trash, &dir, &expected)?;
                files.verify(&row["seal"])?;
                files.contents.review_permissions(&trash, false)?;
                fs::remove_dir_all(&trash)?;
                fs::File::open(trash.parent().unwrap())?.sync_all()?;
            }
            Ok(())
        })
        .await?;
        store.phase(run, RunOp::Clean).await?;
        Ok(())
    }
}

impl ControlPlaneHandle {
    /// Only the frozen briefing authorizes inspection. No ambient project ID,
    /// source path, unfiltered evidence, private handoff or mutable branch.
    pub(crate) async fn read_candidate_archive(&self, job: &Value, id: &str) -> Result<Archive> {
        let _reader = self.snapshot_lock.read().await;
        SnapshotStore::for_job(self, job).await?.read(id).await
    }

    pub(crate) async fn snapshot_run_query(&self, job: &Value, req: &Value) -> Result<Value> {
        let _reader = self.snapshot_lock.read().await;
        let store = SnapshotStore::for_job(self, job).await?;
        let claim = &job["snapshot"];
        let authorized = |id: &str| {
            ["baseline", "base", "input"]
                .iter()
                .any(|key| claim[key] == id)
                || claim["dependencies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|d| d["snapshot_id"] == id)
                || job["leader"] == true
                    && job["board"]["orders"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|o| o["parent"] == job["order_id"] && o["snapshot_id"] == id)
        };
        let select = |key: &str, default: &str| -> Result<String> {
            let id = text(req.get(key).unwrap_or(&claim[default]))?;
            if !authorized(id) {
                return Err(Error::Invalid("snapshot_not_in_run".into()));
            }
            Ok(id.into())
        };
        match text(&req["action"])? {
            "conflict" => {
                store
                    .inspect_conflict(&job["order"]["resolution"], req)
                    .await
            }
            "diff" => {
                let from = select("from", "baseline")?;
                let to = select("to", "input")?;
                let a = store.read(&from).await?;
                let b = store.read(&to).await?;
                let diff = blocking(move || Ok(a.diff(&b))).await?;
                let offset = req["offset"].as_u64().unwrap_or(0) as usize;
                let total = diff.len();
                Ok(
                    json!({"from":from,"to":to,"total":total,"offset":offset,"paths":diff.into_iter().skip(offset).take(32).collect::<Vec<_>>()}),
                )
            }
            op @ ("source" | "history") => {
                let mut id = select("id", "input")?;
                let mut items = vec![];
                for _ in 0..16 {
                    let snap = store.record(&id).await?;
                    items.push(json!({"id":id,"root":snap.root,"purpose":snap.purpose,"created_ms":snap.created_ms,
                        "order_id":snap.source.order_id,"order_version":snap.source.order_version,"run":snap.source.run,
                        "external":snap.source.external.map(|v|json!({"kind":v.kind,"version":v.version}))}));
                    if op == "source" || snap.parents.is_empty() {
                        break;
                    }
                    id = snap.parents[0].clone();
                }
                Ok(json!({"items":items}))
            }
            _ => Err(invalid()),
        }
    }
}
