//! A running member can compare only the group bound to that Run by the
//! mailbox. Neither the approval nor any projected bytes leave the service.
use super::*;
use crate::store::WorkCommand;
use std::collections::BTreeSet;

#[derive(PartialEq, Eq)]
struct Permit {
    id: String,
    group: Plans,
}

impl Permit {
    fn decode(mut value: Value) -> Result<Self> {
        let Some(Value::String(id)) = value.as_object_mut().and_then(|m| m.remove("permit_id"))
        else {
            return Err(unavailable());
        };
        let group = Plans::deserialize(&value).map_err(|_| unavailable())?;
        group.validate()?;
        // Serde also accepts positional structs. Require the canonical
        // named fields throughout the plan, including each selection.
        if !tree::is_hex(&id, 32)
            || group.expires_ms > now_ms().saturating_add(15 * 60_000)
            || json!(group) != value
        {
            return Err(unavailable());
        }
        let mut orders = BTreeSet::new();
        let mut archives = BTreeSet::new();
        for binding in &group.plans {
            let read = &binding.read;
            if !tree::is_hex(&binding.assignment_ref, 32)
                || !orders.insert((&read.uid, &read.order_id))
                || !archives.insert((&read.uid, &read.snapshot_id))
            {
                return Err(unavailable());
            }
        }
        Ok(Self { id, group })
    }

    // A valid disagreement is reportable. A malformed or inconsistent
    // receipt fails as a whole, even if only one extra field was supplied.
    fn receipt(&self, observed: &[String], receipt: Value) -> Result<Value> {
        let reference = receipt["verification_ref"]
            .as_str()
            .filter(|s| tree::is_hex(s, 32))
            .ok_or_else(unavailable)?;
        let checks: Vec<_> = self.group.plans.iter().zip(observed).enumerate()
            .map(|(index, (binding, digest))| {
                json!({"index":index,"matches":binding.expected_digest == *digest})
            })
            .collect();
        if observed.len() != self.group.plans.len()
            || receipt
                != json!({
                    "state":"observed","matches":checks.iter().all(|check| check["matches"] == true),
                    "checks":checks,"verification_ref":reference,"reviewed":false,"accepted":false
                })
        {
            return Err(unavailable());
        }
        Ok(receipt)
    }
}

impl ControlPlaneHandle {
    pub(crate) async fn compare_joint_member(&self, run: &str, actor: &str) -> Result<Value> {
        let member = |observed| async move {
            self.work(WorkCommand::JointMember {
                run: run.into(),
                actor: actor.into(),
                observed,
            })
            .await
            .map_err(|_| unavailable())
        };
        let permit = Permit::decode(member(None).await?)?;
        let current = || async {
            let fresh = Permit::decode(member(None).await?)?;
            if fresh != permit {
                return Err(unavailable());
            }
            Ok(fresh.group)
        };
        let mut observed = Vec::with_capacity(permit.group.plans.len());
        for (index, binding) in permit.group.plans.iter().enumerate() {
            // joint_material calls this on both sides of the archive read.
            // Each call must still authorize every sibling and the member.
            let bundle = self
                .joint_material(|| async { current().await?.into_read(index) })
                .await?;
            observed.push(observed_digest(&binding.read, bundle)?);
        }
        current().await?;
        let receipt = member(Some(json!({
            "permit_id":permit.id,
            "authorization_digest":permit.group.authorization_digest,
            "observed_digests":observed
        })))
        .await?;
        permit.receipt(&observed, receipt)
    }
}
