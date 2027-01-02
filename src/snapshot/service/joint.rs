//! Only the mailbox authorizer supplies the provider, object and selection.
//! A digest publication or a caller's snapshot ID is never a read permit.
use super::*;
mod compare;
use crate::orchestrator::{host::now_ms, validate_project_segment};
use crate::snapshot::material::{self, Bundle, ReadPlan};

fn unavailable() -> Error {
    Error::Conflict("snapshot_material_unavailable".into())
}

impl ReadPlan {
    fn validate(&self) -> Result<()> {
        if validate_project_segment(&self.project).is_err()
            || !tree::is_hex(&self.uid, 32)
            || !self
                .order_id
                .strip_prefix("WO-")
                .is_some_and(|s| tree::is_hex(s, 20))
            || self.integration_version == 0
            || self.order_version < self.integration_version
            || i64::try_from(self.order_version).is_err()
            || self.revision <= 0
            || !tree::is_hex(&self.integration_id, 32)
            || !tree::is_hex(&self.snapshot_id, 32)
            || !tree::is_hex(&self.root, 64)
            || !tree::is_hex(&self.authorization_digest, 64)
            || self.expires_ms <= now_ms()
        {
            return Err(unavailable());
        }
        material::validate(&self.selections).map_err(|_| unavailable())
    }

    fn check_record(&self, snapshot: &Snapshot) -> Result<()> {
        let source = &snapshot.source;
        let proof = &source.evidence;
        let is_parent = |input: &Value| {
            input["snapshot_id"]
                .as_str()
                .is_some_and(|id| tree::is_hex(id, 32) && snapshot.parents.iter().any(|p| p == id))
        };
        if snapshot.uid != self.uid
            || snapshot.id != self.snapshot_id
            || snapshot.root != self.root
            || snapshot.format != FORMAT
            || snapshot.purpose != "integration"
            || source.run.is_some()
            || source.external.is_some()
            || source.order_id.as_ref() != Some(&self.order_id)
            || source.order_version != Some(self.integration_version)
            || proof["composition"] != self.integration_id
            || !proof["step"].is_u64()
            || !is_parent(&proof["member"])
            || proof.get("resolution").is_some_and(|v| !is_parent(v))
            || proof.as_object().is_none_or(|m| {
                m.keys().any(|k| {
                    !matches!(k.as_str(), "composition" | "step" | "member" | "resolution")
                })
            })
        {
            return Err(unavailable());
        }
        Ok(())
    }
}

async fn checked<F: std::future::Future<Output = Result<ReadPlan>>>(
    authorize: impl Fn() -> F,
    read: impl AsyncFnOnce(&ReadPlan) -> Result<Bundle>,
) -> Result<Bundle> {
    let plan = authorize().await?;
    plan.validate()?;
    // Never surface private repository paths or details of rejected files.
    let bundle = read(&plan).await.map_err(|_| unavailable())?;
    if authorize().await? != plan || plan.expires_ms <= now_ms() {
        return Err(unavailable());
    }
    Ok(bundle)
}

impl ControlPlaneHandle {
    /// Both calls must resolve the same authenticated operation against live
    /// mailbox state. Do not cache the decision or take selections from a tool.
    /// Returning the bundle permits neither persistence nor model disclosure.
    pub(crate) async fn joint_material<F: std::future::Future<Output = Result<ReadPlan>>>(
        &self,
        authorize: impl Fn() -> F,
    ) -> Result<Bundle> {
        checked(authorize, async |plan| {
            let archive = {
                let _lock = self.snapshot_lock.read().await;
                let store = SnapshotStore::open(self, plan.project.clone()).await?;
                store.authorize(&plan.uid)?;
                let snapshot = store.record(&plan.snapshot_id).await?;
                plan.check_record(&snapshot)?;
                store
                    .repo(false)
                    .await?
                    .read(&snapshot)
                    .await
                    .map_err(io_err)?
            };
            // Archive owns the unlinked spool. Drop it on the blocking worker,
            // before the second authorization check, without restoring any tree.
            let selections = plan.selections.clone();
            let root = plan.root.clone();
            blocking(move || material::select(&archive, &root, &selections)).await
        })
        .await
    }
}

#[cfg(test)]
mod tests;
