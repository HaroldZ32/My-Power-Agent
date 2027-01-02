//! Separate opt-in permission for one exact read-only child. The only
//! projection disclosed to its model is an ordered vector of pass/fail
//! flags. A local comparison never enters the grant ledger.
use super::*;

mod proof;
pub(in crate::store::work) mod result;
pub(in crate::store::work) mod review;

#[cfg(test)]
thread_local! {static TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };}

#[cfg(test)]
pub(super) fn testing() -> impl Drop {
    test_mode(true)
}

#[cfg(test)]
pub(super) fn test_mode(on: bool) -> impl Drop {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST.set(self.0);
        }
    }
    Reset(TEST.replace(Some(on)))
}

pub(in crate::store::work) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST.get() {
        return on && personal::manager_queue::verification::enabled();
    }
    std::env::var("MPA_JOINT_MEMBER").as_deref() == Ok("on")
        && personal::readiness_enabled()
        && personal::manager_queue::verification::enabled()
        && std::env::var("MPA_JOINT_MATERIAL").as_deref() == Ok("on")
}

// The run remains private even if it can no longer use the grant.
// Never use enabled() or a live permission lookup for disclosure checks.
pub(in crate::store::work) fn bound(db: &Connection, run: &str) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT 1 FROM joint_member_grants WHERE run=?")?
        .exists([run])?)
}

// Only the mailbox can make a Pin from the recorded grant and the
// corresponding live run. Bind a private copy for recomputing the original
// digest. Nothing is written to the actual board or a public view.
pub(in crate::store::work) struct Pin {
    uid: String,
    step: String,
    version: u64,
    run: String,
    actor: String,
    inspection: Option<review::Inspection>,
}

impl Pin {
    pub(in crate::store::work) fn bind(&self, uid: &str, b: &mut Board) -> Result<()> {
        if let Some(inspection) = &self.inspection {
            return inspection.bind(self, uid, b);
        }
        let i = b.index(&self.step)?;
        let o = &mut b.orders[i];
        if self.uid != uid
            || o.version.checked_sub(1) != Some(self.version)
            || o.run.as_deref() != Some(self.run.as_str())
            || o.owner != self.actor
            || o.state != "RUNNING"
            || o.delivery_run.is_some()
            || !o.read_only
            || o.integration_check.is_some()
            || !o.write_paths.is_empty()
        {
            return Err(unavailable());
        }
        // The READY -> RUNNING increment is made by Store::next_work
        // under the same transaction as the unique grant/run binding.
        o.version = self.version;
        Ok(())
    }
}

fn translated(request: &Value, preview: bool) -> Value {
    let mut r = request.clone();
    r["action"] = json!(if preview {
        "relation.joint.preview"
    } else {
        "relation.joint.compare"
    });
    r
}

fn check_scope(db: &Connection, project: &str, uid: &str) -> Result<()> {
    if db.is_autocommit()
        || !db
            .prepare_cached("SELECT 1 FROM project_instances WHERE project=? AND uid=?")?
            .exists(params![project, uid])?
    {
        return Err(unavailable());
    }
    Ok(())
}

fn runtime(b: &Board, id: &str) -> Result<Value> {
    let seat = b.seats.get(id).ok_or_else(unavailable)?;
    let model = seat
        .model
        .as_deref()
        .and_then(crate::orchestrator::environment::model)
        .ok_or_else(unavailable)?;
    Ok(json!({"harness":seat.harness,"model":model,"effort":seat.effort}))
}

pub(in crate::store::work) fn owner(
    db: &Connection,
    project: &str,
    request: &Value,
) -> Result<Value> {
    let uid = field(request, "expected_instance")?;
    check_scope(db, project, uid)?;
    let action = field(request, "action")?;
    // Turning off the experiment must not take away the ability to revoke.
    if action == "relation.joint.member.revoke" {
        only(request, &["action", "expected_instance", "permit_id"])?;
        let id = field(request, "permit_id")?;
        if db.execute(
            "UPDATE joint_member_grants SET revoked_ms=coalesce(revoked_ms,?)
            WHERE consumer=? AND id=?",
            params![now_ms(), uid, id],
        )? != 1
        {
            return Err(unavailable());
        }
        return Ok(json!({"state":"revoked","permit_id":id}));
    }
    if !enabled() {
        return invalid("joint_member_disabled");
    }
    let preview = match action {
        "relation.joint.member.preview" => true,
        "relation.joint.member.grant" => false,
        _ => return Err(malformed()),
    };
    let r = translated(request, preview);
    let mut observed = authorize(db, project, &r, true, None)?;
    let (effect, _) = parse(&r)?;
    let required = effect.required_verifier.as_ref().ok_or_else(unavailable)?;
    let (p, b) = active(db, uid)?;
    let member = runtime(&b, &required.member)?;
    if effect.review_by_leader == Some(true) {
        let leader = runtime(&b, &required.leader)?;
        if preview {
            observed["review_scope"] = json!({"leader":required.leader,"runtime":leader,
                "disclosure":["index","matches"],"acceptance":"explicit_child_review"});
        }
    }
    if p.snapshot_id.is_none() {
        return Err(unavailable());
    }
    if preview {
        observed["runtime"] = member;
        observed["disclosure"] = json!(["index", "matches"]);
        observed["authority"] = json!("one_read_only_member_run");
        return Ok(observed);
    }
    let hash = field(&observed, "authorization_digest")?;
    let now = now_ms();
    if effect.expires_ms <= now {
        return Err(unavailable());
    }
    // Retransmission can only return the same still-live grant. A revoked
    // approval is never a fresh request, even after a daemon restart.
    let saved: Option<(String, bool)> = db
        .query_row(
            "SELECT id,revoked_ms IS NULL AND expires_ms>? AND request=? FROM joint_member_grants
         WHERE consumer=? AND authorization_digest=?",
            params![now, request.to_string(), uid, hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let id = match saved {
        Some((id, true)) => id,
        Some(_) => return Err(unavailable()),
        None => {
            db.execute(
                "UPDATE joint_member_grants SET revoked_ms=? WHERE consumer=? AND step=?
                       AND revoked_ms IS NULL AND expires_ms<=?",
                params![now, uid, required.step_id, now],
            )?;
            let id = mint_random_hex(16)?;
            if db.execute(
                "INSERT INTO joint_member_grants(id,consumer,step,step_version,
              authorization_digest,request,created_ms,expires_ms) VALUES(?,?,?,?,?,?,?,?)
              ON CONFLICT DO NOTHING",
                params![
                    id,
                    uid,
                    required.step_id,
                    i64::try_from(required.step_version).map_err(|_| unavailable())?,
                    hash,
                    request.to_string(),
                    now,
                    effect.expires_ms
                ],
            )? != 1
            {
                return conflict("joint_member_already_granted");
            }
            id
        }
    };
    Ok(
        json!({"state":"granted","permit_id":id,"expires_ms":effect.expires_ms,
               "reviewed":false,"accepted":false}),
    )
}

pub(in crate::store::work) fn select(
    db: &Connection,
    p: &ProjectRecord,
    step: &Order,
) -> Result<Option<String>> {
    if !enabled()
        || p.snapshot_id.is_none()
        || step.parent.is_none()
        || step.state != "READY"
        || !step.read_only
        || step.integration_check.is_some()
        || step.run.is_some()
        || step.delivery_run.is_some()
        || !step.write_paths.is_empty()
    {
        return Ok(None);
    }
    let row: Option<(String, Value, String)> = db
        .query_row(
            "SELECT g.id,g.request,g.authorization_digest
        FROM joint_member_grants g JOIN project_instances i ON i.uid=g.consumer
        WHERE i.project=? AND g.step=? AND g.step_version=? AND g.run IS NULL
        AND g.revoked_ms IS NULL AND g.expires_ms>?",
            params![
                p.name,
                step.id,
                i64::try_from(step.version).map_err(|_| unavailable())?,
                now_ms()
            ],
            |row| Ok((row.get(0)?, stored_json(row.get(1)?)?, row.get(2)?)),
        )
        .optional()?;
    let Some((permit, request, digest)) = row else {
        return Ok(None);
    };
    // This permission is separate from ordinary project work. A stale grant
    // cannot confer material access or stop an unrelated claim.
    let valid = authorize(db, &p.name, &translated(&request, false), true, None);
    match valid {
        Ok(v)
            if v["authorization_digest"] == digest
                && request["required_verifier"]["step_id"] == step.id
                && request["required_verifier"]["step_version"] == step.version =>
        {
            Ok(Some(permit))
        }
        Err(e @ Error::Storage(_)) => Err(e),
        _ => Ok(None),
    }
}

pub(in crate::store::work) fn claim(db: &Connection, id: &str, run: &str) -> Result<()> {
    if !enabled()
        || db.execute(
            "UPDATE joint_member_grants SET run=? WHERE id=?
            AND revoked_ms IS NULL AND run IS NULL AND expires_ms>?",
            params![run, id, now_ms()],
        )? != 1
    {
        return Err(unavailable());
    }
    Ok(())
}

struct Grant {
    id: String,
    pin: Pin,
    request: Value,
    hash: String,
    prior: Option<Value>,
    delivery: Option<Value>,
}

impl Grant {
    fn load(db: &Connection, run: &str, actor: &str) -> Result<Option<Self>> {
        db.query_row(
            "SELECT id,consumer,step,step_version,request,authorization_digest,observation,
             revoked_ms IS NULL AND expires_ms>? AND expires_ms IS request->>'expires_ms'
             AND review IS NULL,delivery
             FROM joint_member_grants WHERE run=?",
            params![now_ms(), run],
            |row| {
                let valid: bool = row.get(7)?;
                Ok((
                    Self {
                        id: row.get(0)?,
                        pin: Pin {
                            uid: row.get(1)?,
                            step: row.get(2)?,
                            version: {
                                let v = row.get::<_, i64>(3)?;
                                u64::try_from(v)
                                    .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(3, v))?
                            },
                            actor: actor.into(),
                            run: run.into(),
                            inspection: None,
                        },
                        request: stored_json(row.get(4)?)?,
                        hash: row.get(5)?,
                        prior: row
                            .get::<_, Option<String>>(6)?
                            .map(stored_json)
                            .transpose()?,
                        delivery: row
                            .get::<_, Option<String>>(8)?
                            .map(stored_json)
                            .transpose()?,
                    },
                    valid,
                ))
            },
        )
        .optional()?
        .map(|(g, live)| {
            if live && enabled() {
                Ok(g)
            } else {
                Err(unavailable())
            }
        })
        .transpose()
    }

    fn current(&self, db: &Connection, project: &str) -> Result<Value> {
        let r = &self.request;
        if r["expected_instance"] != self.pin.uid
            || r["required_verifier"]["step_id"] != self.pin.step
            || r["required_verifier"]["step_version"] != self.pin.version
            || r["required_verifier"]["member"] != self.pin.actor
            || r["action"] != "relation.joint.member.grant"
            || r["authorization_digest"] != self.hash
        {
            return Err(unavailable());
        }
        let mut plans = authorize(db, project, &translated(r, false), true, Some(&self.pin))?;
        plans["permit_id"] = json!(self.id);
        Ok(plans)
    }

    // Recompute the ordered flags from the original observations, including
    // at submission and review. Never project fields from stored JSON directly.
    fn receipt(&self, group: &Value, data: &Value, runtime_digest: &str) -> Result<Value> {
        only(
            data,
            &["permit_id", "authorization_digest", "observed_digests"],
        )?;
        let actual = data["observed_digests"]
            .as_array()
            .ok_or_else(unavailable)?;
        let plans = group["plans"].as_array().ok_or_else(unavailable)?;
        if data["permit_id"] != self.id
            || data["authorization_digest"] != self.hash
            || actual.len() != plans.len()
            || !actual
                .iter()
                .all(|d| d.as_str().is_some_and(|v| tree::is_hex(v, 64)))
        {
            return Err(unavailable());
        }
        let checks:Vec<_>=actual.iter().zip(plans).enumerate()
            .map(|(index,(digest,plan))|json!({"index":index,"matches":*digest==plan["expected_digest"]})).collect();
        let token = match &self.prior {
            Some(prior) => field(&prior["receipt"], "verification_ref")?.to_owned(),
            None => mint_random_hex(16)?,
        };
        let receipt = json!({"state":"observed","verification_ref":token,
            "matches":checks.iter().all(|x|x["matches"]==true),"checks":checks,
            "reviewed":false,"accepted":false});
        if !tree::is_hex(&token, 32)
            || self.prior.as_ref().is_some_and(|prior| {
                prior["data"] != *data
                    || prior["receipt"] != receipt
                    || prior["runtime_digest"] != runtime_digest
            })
            || positive(group, "expires_ms")? <= now_ms()
        {
            return Err(unavailable());
        }
        Ok(receipt)
    }

    fn observed(&self, db: &Connection, project: &str, proof: &proof::Proof) -> Result<Value> {
        let data = &self.prior.as_ref().ok_or_else(unavailable)?["data"];
        self.receipt(&self.current(db, project)?, data, &proof.digest)
    }
}

pub(in crate::store::work) fn inspect(
    db: &Connection,
    run: &str,
    actor: &str,
    observed: Option<&Value>,
) -> Result<Value> {
    if !enabled() || db.is_autocommit() {
        return Err(unavailable());
    }
    let (project, board, id, _) = interaction::assignment(db, run, actor).map_err(hidden)?;
    let g = Grant::load(db, run, actor)?.ok_or_else(unavailable)?;
    if project.snapshot_id.is_none()
        || id != g.pin.step
        || g.delivery.is_some()
        || db
            .prepare_cached("SELECT 1 FROM work_interactions WHERE run=? AND kind='confirm'")?
            .exists([run])?
    {
        return Err(unavailable());
    }
    let runtime = proof::member(db, &board, &g.pin, proof::Phase::Prepared)?;
    let group = g.current(db, &project.name)?;
    let Some(data) = observed else {
        return Ok(group);
    };
    let receipt = g.receipt(&group, data, &runtime.digest)?;
    if g.prior.is_none()
        && db.execute(
            "UPDATE joint_member_grants SET observation=? WHERE id=? AND run=? AND
        observation IS NULL AND revoked_ms IS NULL AND expires_ms>?",
            params![
                json!({"data":data,"receipt":receipt,"runtime_digest":runtime.digest}).to_string(),
                g.id,
                run,
                now_ms()
            ],
        )? != 1
    {
        return Err(unavailable());
    }
    Ok(receipt)
}
