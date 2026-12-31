//! Apply one accepted delta at a time. A per-step key survives interruption
//! between publishing a private ref and advancing the SQLite cursor.
use super::*;
use crate::snapshot::CompositionResult;

fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(invalid)
}

impl SnapshotStore<'_> {
    // Recover a private ref that was published before the SQLite cursor
    // advanced. A retry must present exactly the same immutable input.
    async fn store_input(
        &self,
        key: String,
        snapshot: Snapshot,
        archive: Archive,
    ) -> Result<Snapshot> {
        let input = sha256_hex(&json!(snapshot).to_string());
        let old = self
            .op(Op::Recall {
                key: key.clone(),
                input: input.clone(),
            })
            .await?;
        let saved: Snapshot = if old.is_null() {
            parse(
                self.op(Op::Reserve {
                    key,
                    input,
                    snapshot: Box::new(snapshot),
                })
                .await?,
            )?
        } else {
            parse(old["snapshot"].clone())?
        };
        if old["state"] != "available" {
            if !old.is_null() && self.repo(false).await?.read(&saved).await.is_ok() {
                self.reconcile(&saved).await?;
            } else {
                self.publish(&saved, archive).await?;
            }
        }
        Ok(saved)
    }

    async fn compose(&self, row: &Value, step: usize) -> Result<CompositionResult> {
        let plan = &row["plan"];
        let member = &plan["members"][step];
        let id = text(&row["id"])?;
        let base = self.read(text(&member["base"])?).await?;
        let left_id = text(&row["output"])?;
        let right_id = text(&member["snapshot_id"])?;
        let left = self.read(left_id).await?;
        let right = self.read(right_id).await?;
        let mut evidence = json!({"composition":id,"step":step,"member":member});
        let mut parents = crate::snapshot::composition_parents(left_id, right_id);
        let (archive, paths) = if let Some(resolution) = crate::snapshot::resolution(row, step) {
            let chosen = text(&resolution["snapshot_id"])?;
            if resolution["left_root"] != self.record(left_id).await?.root {
                return Err(Error::Conflict("stale_conflict_input".into()));
            }
            parents.push(chosen.into());
            evidence["resolution"] = resolution.clone();
            (self.read(chosen).await?, vec![])
        } else {
            let dir = self.dir.clone();
            blocking(move || base.combine(&left, &right, &dir)).await?
        };
        let purpose = if paths.is_empty() {
            "integration"
        } else {
            "conflict"
        };
        let (archive, root) = blocking(move || {
            let root = archive.root()?;
            Ok((archive, root))
        })
        .await?;
        let snapshot = Snapshot {
            id: String::new(),
            uid: self.uid.clone(),
            format: FORMAT.into(),
            root,
            parents,
            purpose: purpose.into(),
            created_ms: 0,
            source: Source {
                order_id: Some(text(&plan["target"])?.into()),
                order_version: plan["version"].as_u64(),
                evidence,
                ..Default::default()
            },
        };
        let key = if paths.is_empty() {
            format!("composition:{id}:{step}")
        } else {
            format!("conflict:{id}:{step}")
        };
        let saved = self.store_input(key, snapshot, archive).await?;
        if plan["members"][step + 1].is_null() || !paths.is_empty() {
            import::verify_restore(self.read(&saved.id).await?, self.dir.clone()).await?;
        }
        if !paths.is_empty() {
            return Ok(CompositionResult::Conflict {
                input: saved.id,
                paths,
            });
        }
        Ok(CompositionResult::Saved(saved.id))
    }
}

impl ControlPlaneHandle {
    pub(crate) async fn save_external_input(
        &self,
        project: &str,
        snapshot: Snapshot,
        archive: Archive,
    ) -> Result<String> {
        let _writer = self.snapshot_lock.write().await;
        let store = SnapshotStore::open(self, project.into()).await?;
        store.authorize(&snapshot.uid)?;
        let key = format!("external:{}", sha256_hex(&json!(snapshot).to_string()));
        let saved = store.store_input(key, snapshot, archive).await?;
        import::verify_restore(store.read(&saved.id).await?, store.dir.clone()).await?;
        Ok(saved.id)
    }

    pub(crate) async fn execute_composition(&self, job: &Value) -> Result<()> {
        let _writer = self.snapshot_lock.write().await;
        let project = text(&job["project"])?;
        let row = &job["composition"];
        let uid = text(&row["uid"])?;
        let id = text(&row["id"])?.into();
        let step = parse(row["step"].clone())?;
        let attempt = async {
            let store = SnapshotStore::open(self, project.into()).await?;
            store.authorize(uid)?;
            store.compose(row, step).await
        }
        .await;
        let result = attempt.unwrap_or_else(|err| {
            CompositionResult::Failed(err.to_string().chars().take(512).collect())
        });
        ledger(self, project, uid, Op::Compose { id, step, result }).await?;
        Ok(())
    }
}

impl SnapshotStore<'_> {
    async fn variant(&self, id: &str, path: &str, offset: u64) -> Result<Value> {
        let archive = self.read(id).await?;
        let Some(entry) = archive.tree.get(path) else {
            return Ok(json!({"kind":"absent"}));
        };
        match entry.0 {
            'l' => Ok(json!({"kind":"link","target":entry.1})),
            'd' => Ok(json!({"kind":"directory"})),
            'f' | 'x' => {
                let blob = archive.blobs.get(&entry.1).ok_or_else(invalid)?.clone();
                let size = blob.size;
                let bytes = blocking(move || blob.range(offset, 8192)).await?;
                let body = std::str::from_utf8(&bytes)
                    .ok()
                    .filter(|_| !bytes.contains(&0));
                Ok(
                    json!({"kind":"file","executable":entry.0=='x',"size":size,"sha256":entry.1,
                    "text":body,"hex":hex::encode(&bytes),"offset":offset,"more":offset.saturating_add(bytes.len() as u64)<size}),
                )
            }
            _ => Err(invalid()),
        }
    }

    pub(super) async fn inspect_conflict(&self, ctx: &Value, req: &Value) -> Result<Value> {
        let path = text(&req["path"])?;
        if !ctx["paths"]
            .as_array()
            .is_some_and(|paths| paths.iter().any(|p| p == path))
        {
            return Err(Error::Invalid("path_not_in_conflict".into()));
        }
        let offset = req["offset"].as_u64().unwrap_or(0);
        let mut result = json!({"path":path});
        for (side, id) in [
            ("base", &ctx["base"]),
            ("left", &ctx["left"]["snapshot_id"]),
            ("right", &ctx["right"]["snapshot_id"]),
        ] {
            result[side] = self.variant(text(id)?, path, offset).await?;
        }
        Ok(result)
    }
}

impl ControlPlaneHandle {
    /// Verify bytes away from the mailbox worker. The final operation repeats
    /// authorization, selection and baseline checks in the write transaction.
    pub(crate) async fn update_version(&self, project: &str, request: &Value) -> Result<Value> {
        let _reader = self.snapshot_lock.read().await;
        let store = SnapshotStore::open(self, project.into()).await?;
        let op = |proof| Op::Version {
            request: request.clone(),
            proof,
        };
        let plan = store.op(op(None)).await?;
        if let Some(receipt) = plan.get("replay") {
            return Ok(receipt.clone());
        }
        let proof = store.version_proof(&plan).await?;
        store.op(op(Some(Box::new(proof)))).await
    }

    pub(crate) async fn approve_submission(&self, decision: Value, plan: &Value) -> Result<Value> {
        let _reader = self.snapshot_lock.read().await;
        let store = SnapshotStore::open(self, text(&plan["project"])?.into()).await?;
        store.authorize(text(&plan["instance"])?)?;
        let proof = store.version_proof(plan).await?;
        store
            .op(Op::ReviewVersion {
                decision,
                proof: Box::new(proof),
            })
            .await
    }
}

impl SnapshotStore<'_> {
    async fn version_proof(&self, plan: &Value) -> Result<crate::snapshot::VersionProof> {
        let from = text(&plan["from"])?.to_owned();
        let to = text(&plan["to"])?.to_owned();
        let old = self.read(&from).await?;
        let new = self.read(&to).await?;
        let (proof, archive) = blocking(move || {
            let proof = crate::snapshot::VersionProof {
                from,
                to,
                from_root: old.root()?,
                to_root: new.root()?,
                paths: old.diff(&new),
            };
            Ok((proof, new))
        })
        .await?;
        import::verify_restore(archive, self.dir.clone()).await?;
        Ok(proof)
    }
}
