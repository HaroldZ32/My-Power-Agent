//! Local human review of one exact group. Only the internal authenticated
//! mailbox command may call this module. Digests bind the preview to that
//! command and confer no authority on a bearer, project, or Run.
use super::*;
use crate::snapshot::{
    material::{self as projection, Selection},
    tree,
};

pub(in crate::store::work) mod member;
#[cfg(test)]
mod tests;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    assignment_ref: String,
    selections: Vec<Selection>,
    expected_digest: String,
}

// An optional restriction on a local comparison. These references can only
// narrow the unique recipient already resolved from the original arrangement.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RequiredVerifier {
    step_id: String,
    step_version: u64,
    member: String,
    leader: String,
}

impl RequiredVerifier {
    fn scope(
        &self,
        db: &Connection,
        c: &assignment::joint::Context,
        pin: Option<&member::Pin>,
        review_by_leader: bool,
    ) -> Result<Value> {
        // Only the live, enabled manager resolver can supply this selection.
        // The regular resolver already checks both read-only orders, the two
        // appointments and independence from all contributing people.
        let selection = c.manager_selection.as_ref().ok_or_else(unavailable)?;
        if self.step_id != c.step_id
            || self.step_version != c.step_version
            || self.member != c.member.id
            || self.leader != c.leader.id
        {
            return Err(unavailable());
        }
        // Local observations can ordinarily cover running or waiting steps.
        // This narrower check is only for a ready step before its claim.
        let (project, mut board) = active(db, &c.uid)?;
        if let Some(pin) = pin {
            pin.bind(&c.uid, &mut board)?;
        }
        let step = &board.orders[board.index(&c.step_id)?];
        if pin.is_none() && (step.state != "READY"
            || step.run.is_some()
            || step.delivery_run.is_some()
            || db
                .prepare_cached(
                    "SELECT 1 FROM work_runs WHERE project=? AND order_id=? AND ended_ms IS NULL",
                )?
                .exists(params![project.name, step.id])?)
        {
            return Err(unavailable());
        }
        // The step digest pins the member's runtime. Also invalidate this
        // preview if the named reviewer's configured runtime changes.
        let reviewer = board.seats.get(&c.leader.id).ok_or_else(unavailable)?;
        let scope = json!(["joint-verifier-v1", c.digest, selection, reviewer]);
        if review_by_leader {
            // Gate preview, grant, claim, each observation and submission
            // on the same parent that will be sealed with the delivery.
            let parent = member::review::scope(&board, &self.step_id, &self.leader, pin)?;
            return Ok(json!(["joint-leader-v1", scope, parent]));
        }
        Ok(scope)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Effect {
    assignment_ref: String,
    revision: i64,
    operation_id: String,
    arrangement_revision: i64,
    check_index: usize,
    expected_instance: String,
    expires_ms: i64,
    inputs: Vec<Input>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required_verifier: Option<RequiredVerifier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_by_leader: Option<bool>,
}

fn malformed() -> Error {
    Error::Request("invalid_joint_request".into())
}

const APPROVALS: [&str; 3] = [
    "authorization_digest",
    "provider_approvals",
    "recipient_approval",
];

fn parse(request: &Value) -> Result<(Effect, bool)> {
    let mut body = request.clone();
    let fields = body.as_object_mut().ok_or_else(malformed)?;
    let compare = match fields.remove("action").as_ref().and_then(Value::as_str) {
        Some("relation.joint.preview") => false,
        Some("relation.joint.compare") => true,
        _ => return Err(malformed()),
    };
    if compare {
        for name in APPROVALS {
            fields.remove(name).ok_or_else(malformed)?;
        }
    }
    let effect = Effect::deserialize(&body).map_err(|_| malformed())?;
    let now = now_ms();
    let mut seen = BTreeSet::new();
    // Reject alternate encodings (including positional structs) throughout
    // the selection. The only variation between phases is the approval fields.
    if json!(effect) != body
        || !(2..=16).contains(&effect.inputs.len())
        || effect.expires_ms <= now
        || effect.expires_ms > now.saturating_add(15 * 60 * 1000)
        || effect.inputs.iter().any(|i| {
            !seen.insert(&i.assignment_ref)
                || !tree::is_hex(&i.expected_digest, 64)
                || projection::validate(&i.selections).is_err()
        })
    {
        return Err(malformed());
    }
    Ok((effect, compare))
}

pub(in crate::store::work) fn approve(
    db: &Connection,
    project: &str,
    request: &Value,
) -> Result<Value> {
    authorize(db, project, request, false, None)
}

fn authorize(
    db: &Connection,
    project: &str,
    request: &Value,
    member_access: bool,
    pin: Option<&member::Pin>,
) -> Result<Value> {
    if db.is_autocommit() {
        return Err(unavailable());
    }
    let (effect, compare) = parse(request)?;
    if !db
        .prepare_cached("SELECT 1 FROM project_instances WHERE project=? AND uid=?")?
        .exists(params![project, effect.expected_instance])?
    {
        return Err(unavailable());
    }
    let c = if let Some(pin) = pin {
        let anchor = json!({"assignment_ref":effect.assignment_ref,
                "revision":effect.revision,"operation_id":effect.operation_id});
        assignment::joint::for_claim(
            db,
            &anchor,
            effect.arrangement_revision,
            effect.check_index,
            pin,
        )
    } else {
        assignment::joint::resolve(
            db,
            &effect.assignment_ref,
            effect.revision,
            &effect.operation_id,
            effect.arrangement_revision,
            effect.check_index,
        )
    }
    .map_err(hidden)?;
    if c.uid != effect.expected_instance
        || c.providers.len() != effect.inputs.len()
        || effect.expires_ms > c.expires_ms
    {
        return Err(unavailable());
    }
    // Both phases independently derive the complete check and review scope.
    // No preview data or plan supplied by the client is trusted on replay.
    let purpose = if member_access {
        if effect.required_verifier.is_none() {
            return Err(unavailable());
        }
        match effect.review_by_leader {
            Some(true) => "member_digest_comparison_and_leader_review",
            Some(false) => return Err(malformed()),
            None => "member_digest_comparison",
        }
    } else {
        if effect.review_by_leader.is_some() {
            return Err(malformed());
        }
        "local_digest_comparison"
    };
    let scope = match &effect.required_verifier {
        Some(required) => required
            .scope(db, &c, pin, effect.review_by_leader == Some(true))
            .map_err(hidden)?,
        // Preserve the original digest and request shape for existing clients.
        None => json!(c.digest),
    };
    let authorization_digest = sha256_hex(
        &json!([
            "joint-compare-v1",
            "0",
            "local",
            purpose,
            projection::FORMAT,
            project,
            scope,
            effect
        ])
        .to_string(),
    );
    let mut plans = Vec::new();
    let mut providers = Vec::new();
    let mut provider_approvals = Vec::new();
    for input in &effect.inputs {
        let p = c
            .providers
            .iter()
            .find(|p| p.assignment_ref == input.assignment_ref)
            .ok_or_else(unavailable)?;
        let read = material::ApprovedRead {
            provider_uid: &p.uid,
            consumer_uid: &c.uid,
            relation_id: &p.relation_id,
            grant_id: &p.grant_id,
            adoption_id: &p.adoption_id,
            order_id: &p.root_id,
            order_version: p.root_version,
            revision: p.revision,
            snapshot_id: &p.snapshot_id,
            step_id: &c.step_id,
            step_version: c.step_version,
            environment: &c.environment,
            input_digest: &p.input_digest,
            selections: &input.selections,
            expires_ms: effect.expires_ms,
            authorization_digest: &authorization_digest,
        };
        let plan = match pin {
            Some(pin) => material::for_claim(db, &read, pin)?,
            None => material::read_plan(db, &read)?,
        };
        let approval = sha256_hex(
            &json!([
                "joint-provider-v1",
                authorization_digest,
                p.assignment_ref,
                plan
            ])
            .to_string(),
        );
        provider_approvals.push(json!({
            "assignment_ref":p.assignment_ref,"approval_digest":approval
        }));
        if !compare {
            providers.push(json!({
                "assignment_ref":p.assignment_ref,"project":plan.project,"uid":p.uid,
                "order_id":p.root_id,"order_version":p.root_version,"revision":p.revision,
                "snapshot_id":p.snapshot_id,"input_digest":p.input_digest,
                "integration_id":plan.integration_id,"integration_version":plan.integration_version
            }));
        }
        plans.push(json!({
            "assignment_ref":p.assignment_ref,
            "expected_digest":input.expected_digest,
            "read":plan
        }));
    }
    let recipient_approval = sha256_hex(
        &json!([
            "joint-recipient-v1",
            authorization_digest,
            provider_approvals
        ])
        .to_string(),
    );
    if effect.expires_ms <= now_ms() {
        return Err(unavailable());
    }
    if compare {
        if request["authorization_digest"] != authorization_digest
            || request["provider_approvals"] != json!(provider_approvals)
            || request["recipient_approval"] != recipient_approval
        {
            return Err(unavailable());
        }
        return Ok(json!({
            "authorization_digest":authorization_digest,"expires_ms":effect.expires_ms,"plans":plans
        }));
    }
    let mut preview = json!(effect);
    preview["state"] = json!("preview");
    preview["purpose"] = json!(purpose);
    if personal::manager_queue::verification::enabled() {
        preview["manager_recommended"] = json!(c.manager_selection.is_some());
    }
    preview["format"] = json!(projection::FORMAT);
    preview["environment"] = json!(c.environment);
    preview["providers"] = Value::Array(providers);
    preview["recipient"] = json!({
        "verifier_ref":c.verifier_ref,"project":project,"uid":c.uid,
        "order_id":c.root_id,"order_version":c.root_version,
        "step_id":c.step_id,"step_version":c.step_version,
        "member":c.member.id,"leader":c.leader.id
    });
    preview["authorization_digest"] = json!(authorization_digest);
    preview["provider_approvals"] = Value::Array(provider_approvals);
    preview["recipient_approval"] = json!(recipient_approval);
    Ok(preview)
}
