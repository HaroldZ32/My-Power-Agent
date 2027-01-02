//! Read-only comparison on the local owner's explicit request. A successful
//! observation is not a member's submission, a review, or a release decision.
use super::*;

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct InputPlan {
    assignment_ref: String,
    expected_digest: String,
    read: ReadPlan,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Plans {
    authorization_digest: String,
    expires_ms: i64,
    plans: Vec<InputPlan>,
}

impl Plans {
    fn decode(value: Value, req: &Value) -> Result<Self> {
        let group: Self = serde_json::from_value(value).map_err(|_| unavailable())?;
        let inputs = req["inputs"].as_array().ok_or_else(unavailable)?;
        if req["action"] != "relation.joint.compare"
            || req["authorization_digest"] != group.authorization_digest
            || req["expires_ms"] != group.expires_ms
            || group.expires_ms <= now_ms()
            || group.plans.len() != inputs.len()
            || !(2..=16).contains(&inputs.len())
        {
            return Err(unavailable());
        }
        let mut seen = std::collections::BTreeSet::new();
        for (input, binding) in inputs.iter().zip(&group.plans) {
            let plan = &binding.read;
            plan.validate()?;
            if plan.authorization_digest != group.authorization_digest
                || plan.expires_ms != group.expires_ms
                || !seen.insert(&binding.assignment_ref)
                || input["assignment_ref"] != binding.assignment_ref
                || input["expected_digest"] != binding.expected_digest
                || !tree::is_hex(&binding.expected_digest, 64)
                || input["selections"] != json!(plan.selections)
            {
                return Err(unavailable());
            }
        }
        Ok(group)
    }
}

// Do not expose the per-file digests, private paths, archive or selected
// contents. A missing source fails the entire observation, including siblings
// already read successfully. A mismatch in an authorized value is reportable.
fn observe(input: &Value, plan: &ReadPlan, bundle: Bundle) -> Result<Value> {
    if bundle.format != material::FORMAT
        || !tree::is_hex(&bundle.digest, 64)
        || bundle.files.len() != plan.selections.len()
        || bundle
            .files
            .iter()
            .zip(&plan.selections)
            .any(|(f, s)| f.path != s.path || tree::digest(f.content.as_bytes()) != f.digest)
    {
        return Err(unavailable());
    }
    Ok(json!({
        "assignment_ref": input["assignment_ref"],
        "order_version":plan.order_version,
        "matches":input["expected_digest"] == bundle.digest,
        "observed_digest":bundle.digest
    }))
}

impl ControlPlaneHandle {
    pub(crate) async fn compare_material(&self, project: &str, req: &Value) -> Result<Value> {
        let first = self.joint_authorization(project, req).await?;
        if req["action"] == "relation.joint.preview" {
            if first["state"] != "preview" || first.get("plans").is_some() {
                return Err(unavailable());
            }
            return Ok(first);
        }
        let group = Plans::decode(first, req)?;
        let current = || async {
            let fresh = Plans::decode(self.joint_authorization(project, req).await?, req)?;
            if fresh != group {
                return Err(unavailable());
            }
            Ok(fresh)
        };
        let mut observations = Vec::with_capacity(group.plans.len());
        for (index, binding) in group.plans.iter().enumerate() {
            // Re-resolve every provider and the recipient in one mailbox
            // transaction on both sides of each read. No lock spans the IO.
            let bundle = self
                .joint_material(|| async {
                    current()
                        .await?
                        .plans
                        .into_iter()
                        .nth(index)
                        .map(|v| v.read)
                        .ok_or_else(unavailable)
                })
                .await?;
            observations.push(observe(&req["inputs"][index], &binding.read, bundle)?);
        }
        current().await?;
        Ok(json!({
            "state":"observed", "format":material::FORMAT,
            "authorization_digest":group.authorization_digest, "expires_ms":group.expires_ms,
            "matches":observations.iter().all(|v| v["matches"] == true),
            "inputs":observations,
            "reviewed":false, "accepted":false
        }))
    }
}
