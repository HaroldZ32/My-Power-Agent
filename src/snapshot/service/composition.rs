//! Apply one accepted delta at a time. A per-step key survives interruption
//! between publishing a private ref and advancing the SQLite cursor.
use super::*;
use crate::snapshot::CompositionResult;

fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(invalid)
}

impl SnapshotStore<'_> {
    async fn compose(&self, row: &Value, step: usize) -> Result<CompositionResult> {
        let plan = &row["plan"];
        let member = &plan["members"][step];
        let id = text(&row["id"])?;
        let base = self.read(text(&member["base"])?).await?;
        let left_id = text(&row["output"])?;
        let right_id = text(&member["snapshot_id"])?;
        let left = self.read(left_id).await?;
        let right = self.read(right_id).await?;
        let merged = blocking(move || Ok(base.merge(&left, &right))).await?;
        let archive = match merged {
            Ok(archive) => archive,
            Err(paths) => return Ok(CompositionResult::Conflict(paths)),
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
            parents: crate::snapshot::composition_parents(left_id, right_id),
            purpose: "integration".into(),
            created_ms: 0,
            source: Source {
                order_id: Some(text(&plan["target"])?.into()),
                order_version: plan["version"].as_u64(),
                evidence: json!({"composition":id,"step":step,"member":member}),
                ..Default::default()
            },
        };
        let key = format!("composition:{id}:{step}");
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
        if plan["members"][step + 1].is_null() {
            import::verify_restore(self.read(&saved.id).await?, self.dir.clone()).await?;
        }
        Ok(CompositionResult::Saved(saved.id))
    }
}

impl ControlPlaneHandle {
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
