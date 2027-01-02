//! The original permit authorizes at most one particular Leader to see
//! the ordered flags. Neither the ordinary child list nor a prior preview
//! counts as that Leader personally opening this delivery.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parent {
    id: String,
    version: u64,
    state: String,
    run: Option<String>,
    leader: String,
    assignment: String,
}

fn assignment(b: &Board, o: &Order) -> String {
    let inputs: Vec<_> = o
        .depends_on
        .iter()
        .filter_map(|id| b.orders.iter().find(|dep| &dep.id == id))
        .map(composition::reviewed)
        .collect();
    sha256_hex(
        &json!([
            o.id,
            o.owner,
            b.owner_identity(o),
            b.appointments.get(&o.owner),
            b.seats.get(&o.owner),
            meetings::requirement(o)["revision"],
            o.initial_requirement,
            o.dispatch_scope,
            inputs,
            o.integration,
            o.read_only,
            o.require_independent,
            b.input_pin(o)
        ])
        .to_string(),
    )
}

// Before delivery every cut requires a reviewable parent. During a later
// inspection Pin::bind has already checked the live assignment. Reuse the
// sealed parent only to reproduce the exact original authorization digest.
pub(in crate::store::work::relation::evidence::joint::access) fn scope(
    b: &Board,
    step: &str,
    leader: &str,
    pin: Option<&Pin>,
) -> Result<Value> {
    if let Some(inspection) = pin.and_then(|p| p.inspection.as_ref()) {
        return Ok(json!(inspection.parent));
    }
    let child = &b.orders[b.index(step)?];
    let root = &b.orders[b.index(child.parent.as_deref().ok_or_else(unavailable)?)?];
    if !b.leader(&root.owner)
        || leader != root.owner
        || root.parent.is_some()
        || !root.read_only
        || !root.write_paths.is_empty()
        || !b.blockers_for_status(root, "active").is_empty()
        || root.pending
        || !matches!(root.state.as_str(), "WAITING" | "READY" | "RUNNING")
        || (root.state == "RUNNING") != root.run.is_some()
        || root.state == "WAITING" && root.reportable_question().is_some()
    {
        return Err(unavailable());
    }
    runtime(b, &root.owner)?;
    Ok(json!(Parent {
        id: root.id.clone(),
        version: root.version,
        state: root.state.clone(),
        run: root.run.clone(),
        leader: root.owner.clone(),
        assignment: assignment(b, root),
    }))
}

// Read the persisted parent before Board::complete submits the child and
// wakes its parent. All these writes share the same completion savepoint.
pub(super) fn freeze(b: &Board, g: &Grant) -> Result<Value> {
    if g.request["review_by_leader"] != true {
        return Ok(Value::Null);
    }
    scope(
        b,
        &g.pin.step,
        field(&g.request["required_verifier"], "leader")?,
        None,
    )
}

pub(super) struct Inspection {
    parent: Parent,
    run: String,
    output: String,
}

impl Inspection {
    // The snapshot and host claims agree with the actual attempt's input
    // version. Notifications can advance the live root while it is running.
    // Only the Run already active at delivery may lack this child in its
    // claim. Every later Run, including recovery, must have claimed it.
    fn check_claim(&self, root: &Order, child: &Order, claim: &Value) -> Result<()> {
        let p = &self.parent;
        let version = claim["order_version"].as_u64().ok_or_else(unavailable)?;
        let seen = claim["reviews"]
            .as_object()
            .ok_or_else(unavailable)?
            .get(&child.id);
        if root.version < version || root.version != version && !root.pending {
            return Err(unavailable());
        }
        let delta = match p.state.as_str() {
            "WAITING" if p.run.is_none() => 2, // wake, then claim
            "READY" if p.run.is_none() => 1,   // claim
            "RUNNING" if p.run.as_ref() == Some(&self.run) => {
                if !root.pending
                    || root.version <= version
                    || version != p.version
                    || seen.is_some()
                {
                    return Err(unavailable());
                }
                return Ok(());
            }
            "RUNNING" if p.run.is_some() => 3, // notify, finish, then reclaim
            _ => return Err(unavailable()),
        };
        if version < p.version.checked_add(delta).ok_or_else(unavailable)?
            || seen != Some(&composition::reviewed(child))
        {
            return Err(unavailable());
        }
        Ok(())
    }

    pub(super) fn bind(&self, pin: &Pin, uid: &str, b: &mut Board) -> Result<()> {
        let p = &self.parent;
        let i = b.index(&pin.step)?;
        let j = b.index(&p.id)?;
        let child = &b.orders[i];
        let root = &b.orders[j];
        if pin.uid != uid
            || child.parent.as_ref() != Some(&p.id)
            || child.version.checked_sub(2) != Some(pin.version)
            || child.state != "SUBMITTED"
            || child.run.is_some()
            || child.delivery_run.as_ref() != Some(&pin.run)
            || child.snapshot_id.as_ref() != Some(&self.output)
            || child.artifact_id.is_some()
            || child.commit.is_some()
            || !child.owned_by(&pin.actor)
            || !child.read_only
            || !child.write_paths.is_empty()
            || child.integration_check.is_some()
            || root.parent.is_some()
            || !root.owned_by(&p.leader)
            || !b.leader(&p.leader)
            || p.leader == pin.actor
            || root.run.as_ref() != Some(&self.run)
            || root.state != "RUNNING"
            || assignment(b, root) != p.assignment
        {
            return Err(unavailable());
        }
        // Only this private copy is used to recompute the original approval.
        // All live permissions, identities, model bindings and inputs remain.
        b.orders[i].state = "READY".into();
        b.orders[i].version = pin.version;
        b.orders[j].version = p.version;
        Ok(())
    }
}

struct Review {
    grant: String,
    projection: Value,
    digest: String,
    leader: proof::Proof,
}

// A missing or substituted delivery Run cannot turn a protected snapshot
// back into an ordinary review, including after expiry or revocation.
fn grant(db: &Connection, p: &ProjectRecord, child: &Order) -> Result<Option<Grant>> {
    if let Some(run) = &child.delivery_run {
        if let Some(g) = Grant::load(db, run, &child.owner)? {
            return Ok(Some(g));
        }
    }
    if db
        .prepare_cached(
            "SELECT 1 FROM joint_member_grants g JOIN project_instances i ON i.uid=g.consumer
         WHERE i.project=?1 AND g.step=?2 AND g.run IS NOT NULL
           AND (g.step_version+2=?3 OR g.delivery->>'output'=?4 OR g.delivery->>'run'=?5)
         UNION ALL SELECT 1 FROM work_runs WHERE id=?5 AND result->>'verification_ref' IS NOT NULL",
        )?
        .exists(params![
            p.name,
            child.id,
            i64::try_from(child.version).map_err(|_| unavailable())?,
            child.snapshot_id,
            child.delivery_run
        ])?
    {
        return Err(unavailable());
    }
    Ok(None)
}

fn checked(
    db: &Connection,
    p: &ProjectRecord,
    run: &str,
    child: &Order,
    direct: bool,
    phase: proof::Phase,
) -> Result<Option<Review>> {
    let Some(mut g) = grant(db, p, child)? else {
        return Ok(None);
    };
    if !direct
        || g.request["review_by_leader"] != true
        || p.snapshot_id.is_none()
        || g.pin.step != child.id
        || child.delivery_run.as_ref() != Some(&g.pin.run)
    {
        return Err(unavailable());
    }
    check_scope(db, &p.name, &g.pin.uid)?;
    let delivery = g.delivery.as_ref().ok_or_else(unavailable)?;
    let parent = &delivery["parent"];
    let inspection = Inspection {
        parent: Parent::deserialize(parent).map_err(|_| unavailable())?,
        run: run.into(),
        output: field(delivery, "output")?.into(),
    };
    let (_, board) = active(db, &g.pin.uid)?;
    let root = &board.orders[board.index(&inspection.parent.id)?];
    let step = &board.orders[board.index(&g.pin.step)?];
    if g.request["required_verifier"]["leader"] != root.owner
        || composition::reviewed(step) != composition::reviewed(child)
        || step.parent != child.parent
        || step.result != child.result
    {
        return Err(unavailable());
    }
    let member = proof::member(db, &board, &g.pin, proof::Phase::Finished)?;
    let leader = proof::load(db, &board, &g.pin.uid, root, run, phase)?;
    inspection.check_claim(root, step, &leader.row["claim"])?;
    g.pin.inspection = Some(inspection);
    let reviewed = composition::reviewed(step);
    // delivery_is_current persists the derived base on every submission.
    if step.result.is_some() || member.row["claim"]["base"] != json!(step.snapshot_base) {
        return Err(unavailable());
    }
    let receipt = g.observed(db, &p.name, &member)?;
    if result::delivery(db, &g, &member, &receipt, parent)? != *delivery
        || positive(&g.request, "expires_ms")? <= now_ms()
    {
        return Err(unavailable());
    }
    let projection = json!({"matches":receipt["matches"],"checks":receipt["checks"]});
    let digest = sha256_hex(
        &json!([
            "joint-review-v1",
            g.id,
            g.hash,
            delivery,
            reviewed,
            root.id,
            // Sibling notifications advance the live parent after inspection.
            // check_claim has validated this run's immutable input version.
            leader.row["claim"]["order_version"],
            run,
            leader.digest,
            projection
        ])
        .to_string(),
    );
    Ok(Some(Review {
        grant: g.id,
        projection,
        digest,
        leader,
    }))
}

pub(in crate::store::work) fn open(
    db: &Connection,
    p: &ProjectRecord,
    run: &str,
    child: &Order,
    direct: bool,
) -> Result<Option<(Value, String)>> {
    let review = checked(db, p, run, child, direct, proof::Phase::Prepared).map_err(hidden)?;
    Ok(review.map(|r| (r.projection, r.digest)))
}

pub(in crate::store::work) fn validate(
    db: &Connection,
    p: &ProjectRecord,
    b: &Board,
    id: &str,
    completion: Completion<'_>,
    reply: &Value,
) -> Result<()> {
    let run = completion.run();
    for action in reply["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["action"] == "accept")
    {
        let child = &b.orders[b.index(field(action, "id")?)?];
        let Some(review) = checked(db, p, run, child, true, completion.into()).map_err(hidden)?
        else {
            continue;
        };
        let reference = &action["review_ref"];
        if child.parent.as_deref() != Some(id)
            || review.projection["matches"] != true
            || reply["review_refs"].get(&child.id).is_some()
        {
            return Err(unavailable());
        }
        inspection::validate_joint(db, p, run, child, reference, &review.digest)?;
        if let Completion::Final(_) = completion {
            review.leader.sealed(db, reply)?;
            let root = &b.orders[b.index(id)?];
            let record = json!({"run":run,"leader":root.owner,"order_id":id,
                "version":root.version,"delivery":composition::reviewed(child),
                "review_ref":reference,"joint_digest":review.digest,
                "result_digest":sha256_hex(&reply.to_string()),"reviewed_ms":now_ms()});
            if db.execute(
                "UPDATE joint_member_grants SET review=? WHERE id=? AND run=?
                 AND delivery IS NOT NULL AND review IS NULL AND revoked_ms IS NULL AND expires_ms>?",
                params![record.to_string(),review.grant,child.delivery_run,now_ms()],
            )? != 1 {
                return Err(unavailable());
            }
        }
    }
    Ok(())
}
