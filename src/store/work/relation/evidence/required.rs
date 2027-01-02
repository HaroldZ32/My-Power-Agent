//! An explicit, local prerequisite on an ordinary managed Git order. Only
//! already-published knowledge can qualify. No provider task is awaited and
//! no publication is copied to a Run, board view, or operation receipt.
use super::*;
mod chain;
pub(in crate::store::work::relation) use chain::origin_current;
#[cfg(test)]
mod tests;

pub(in crate::store::work) const BLOCKED: &str = "required_input_review";

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::store::work) struct Input {
    id: String,
    receipt: String,
    step: String,
    proof: String,
    expires_ms: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    retired: bool,
    #[serde(skip)]
    verified_until: i64,
}

// The original binding pins the version at review. A claim, a sibling's
// completion or submission changes counters, not the work being reviewed.
fn step(b: &Board, o: &Order) -> String {
    sha256_hex(
        &json!([
            o.id,
            o.owner,
            b.owner_identity(o),
            b.appointments.get(&o.owner),
            b.seats.get(&o.owner),
            o.parent,
            o.scope,
            o.outcome,
            o.acceptance,
            o.input_baseline,
            o.depends_on,
            o.planning,
            o.read_only,
            o.write_paths,
            o.dispatch_scope,
            o.bound_to_policy,
            o.require_independent
        ])
        .to_string(),
    )
}

fn proof(scope: &str, id: &str, saved: &Value, link: &Value) -> String {
    // Include the direction, app scope, permissions and validity window.
    sha256_hex(&json!([scope, id, saved, link]).to_string())
}

// Project pauses and temporary work holds leave an existing review intact.
// Losing the appointment, identity or permission to write this step does not.
fn authorized(b: &Board, o: &Order) -> bool {
    b.enabled && o.owner_verified && b.leader(&o.owner) && b.dispatch.permits(o)
}

impl Input {
    fn same_step(&self, b: &Board, o: &Order) -> bool {
        authorized(b, o) && self.step == step(b, o)
    }

    fn matches(&self, b: &Board, o: &Order) -> bool {
        !self.retired && self.expires_ms > now_ms() && self.same_step(b, o)
    }

    fn deadline(&self, db: &Connection, scope: &str, order: &str) -> Result<i64> {
        chain::deadline(db, &self.source(db, scope, order)?)
    }

    fn source(&self, db: &Connection, scope: &str, order: &str) -> Result<Value> {
        let saved = binding::saved(db, scope, &self.id)?;
        if self.retired
            || saved["kind"] != "knowledge"
            || saved["order_id"] != order
            || saved["expires_ms"] != self.expires_ms
        {
            return Err(unavailable());
        }
        let purpose = field(&saved, "purpose")?;
        let link = adoption::authorized(db, scope, field(&saved, "relation")?, purpose)?;
        if link["to"] != saved["provider"]
            || link["expires_ms"] != self.expires_ms
            || proof(scope, &self.id, &saved, &link) != self.proof
        {
            return Err(unavailable());
        }
        // The reviewed publication is immutable. Writer 67 retires a binding
        // on update/deletion. Neither a board load nor a claim reads x.body.
        if !db
            .prepare_cached(
                "SELECT 1 FROM project_exports x JOIN project_knowledge k
             ON k.uid=? AND k.id=x.entry AND k.revision=x.revision AND k.state='ACTIVE'
             WHERE x.link=? AND x.entry=? AND x.revision=?",
            )?
            .exists(params![
                link["to"].as_str(),
                link["id"].as_str(),
                saved["entry"].as_str(),
                saved["revision"].as_i64()
            ])?
        {
            return Err(unavailable());
        }
        Ok(saved)
    }
}

impl Board {
    // A second edit can restore the original text, assignee or permissions.
    // Retire on the first committed change, while keeping the release handle.
    pub(in crate::store::work) fn retire_changed_inputs(&mut self) -> bool {
        if self.required_inputs.is_empty() {
            return false;
        }
        let mut changed = false;
        for o in &self.orders {
            if self
                .required_inputs
                .get(&o.id)
                .is_some_and(|i| !i.retired && !i.same_step(self, o))
            {
                if let Some(input) = self.required_inputs.get_mut(&o.id) {
                    input.retired = true;
                    changed = true;
                }
            }
        }
        changed
    }

    pub(super) fn reviewed_binding(&self, o: &Order, id: &str) -> Result<bool> {
        if self.required_inputs.get(&o.id).is_none_or(|v| v.id != id) {
            return Ok(false);
        }
        if self.input_blocked(o) {
            return Err(unavailable());
        }
        Ok(true)
    }

    pub(in crate::store::work) fn hydrate_inputs(
        &mut self,
        db: &Connection,
        project: &str,
    ) -> Result<()> {
        if self.required_inputs.is_empty() {
            return Ok(());
        }
        let scope = knowledge::uid(db, project)?;
        // A Git review cannot cover a different workspace mode, even when
        // restoring a board midway through cutover. Keep the release handle.
        if db
            .prepare_cached(
                "SELECT 1 FROM snapshot_projects WHERE uid=?1
                 UNION ALL SELECT 1 FROM snapshot_migrations
                    WHERE uid=?1 AND state IN ('paused','prepared','active')",
            )?
            .exists([&scope])?
        {
            for input in self.required_inputs.values_mut() {
                input.verified_until = 0;
            }
            return Ok(());
        }
        // Verify the recipient and step before consulting even an authorized
        // export. Hold no published field on the deserialized board.
        let mut verified = BTreeMap::new();
        for o in &self.orders {
            let Some(input) = self
                .required_inputs
                .get(&o.id)
                .filter(|i| i.matches(self, o))
            else {
                continue;
            };
            match input.deadline(db, &scope, &o.id) {
                Ok(until) => {
                    verified.insert(o.id.as_str(), until);
                }
                Err(e @ Error::Storage(_)) => return Err(e),
                // A missing or expired source blocks only its explicit user.
                Err(_) => (),
            }
        }
        for (id, input) in &mut self.required_inputs {
            input.verified_until = verified.get(id.as_str()).copied().unwrap_or_default();
        }
        Ok(())
    }

    pub(in crate::store::work) fn input_blocked(&self, o: &Order) -> bool {
        self.required_inputs
            .get(&o.id)
            .is_some_and(|input| input.verified_until <= now_ms() || !input.matches(self, o))
    }

    pub(in crate::store::work) fn require_input(&self, o: &Order) -> Result<()> {
        if self.input_blocked(o) {
            return conflict(BLOCKED);
        }
        Ok(())
    }

    pub(in crate::store::work) fn input_pin(&self, o: &Order) -> Option<&str> {
        self.required_inputs.get(&o.id).map(|i| i.proof.as_str())
    }

    pub(in crate::store::work) fn run_input_current(&self, run: &str, pin: &str) -> bool {
        self.orders.iter().any(|o| {
            o.run.as_deref() == Some(run)
                && o.state == "RUNNING"
                && self.input_pin(o) == Some(pin)
                && !self.input_blocked(o)
        })
    }
}

// Settings can be changed twice without any intervening work request.
// Persist a lost write grant in the transaction that changed the policy.
pub(in crate::store::work) fn policy_changed(
    db: &Connection,
    before: &crate::secretary::Policy,
    after: &crate::secretary::Policy,
) -> Result<()> {
    let projects = before
        .snapshots
        .keys()
        .chain(after.snapshots.keys())
        .collect::<BTreeSet<_>>();
    for project in projects {
        if before.snapshots.get(project).map(|g| &g.write_paths)
            == after.snapshots.get(project).map(|g| &g.write_paths)
            || !db
                .prepare_cached(
                    "SELECT 1 FROM work_boards WHERE project=?
                     AND json_type(body,'$.required_inputs')='object'",
                )?
                .exists([project])?
        {
            continue;
        }
        let p = Store::query_project(db, project)?.ok_or_else(unavailable)?;
        let mut b = Board::load(db, &p)?;
        if b.retire_changed_inputs() {
            b.version += 1;
            b.save(db, project)?;
        }
    }
    Ok(())
}

pub(in crate::store::work) fn run_current(
    db: &Connection,
    project: &str,
    run: &str,
    pin: &str,
) -> Result<bool> {
    let Some(p) = Store::query_project(db, project)? else {
        return Ok(false);
    };
    Ok(Board::load(db, &p)?.run_input_current(run, pin))
}

// One preview shows the effect, exact step and actual approved projection.
// The writer recomputes it under the same transaction as the board write.
fn review(
    db: &Connection,
    p: &ProjectRecord,
    scope: &str,
    b: &Board,
    r: &Value,
) -> Result<(Value, Input)> {
    let id = field(r, "id")?;
    let o = &b.orders[b.index(field(r, "order_id")?).map_err(hidden)?];
    if p.snapshot_id.is_some()
        || migration_pending(db, &p.name)?
        || !authorized(b, o)
        || o.parent.is_some()
        || o.state != "READY"
        || o.run.is_some()
        || o.reconciliation.is_some()
        || o.dispatch_scope.is_some()
        || o.verifying.is_some()
        || o.git_check.is_some()
        || o.integration.is_some()
    {
        return Err(unavailable());
    }
    let saved = binding::saved(db, scope, id)?;
    if saved["kind"] != "knowledge"
        || saved["order_id"] != o.id
        || saved["order_version"] != o.version
    {
        return Err(unavailable());
    }
    let checked = binding::check(db, scope, b, &json!({"id":id}))?;
    let link = adoption::authorized(
        db,
        scope,
        field(&saved, "relation")?,
        field(&saved, "purpose")?,
    )?;
    let target = adoption::step(
        db,
        scope,
        b,
        &json!({"expected_instance":scope,
        "version":b.version,"order_id":o.id,"order_version":o.version,"owner":o.owner}),
    )?;
    let input = Input {
        id: id.into(),
        receipt: String::new(),
        step: step(b, o),
        proof: proof(scope, id, &saved, &link),
        expires_ms: positive(&saved, "expires_ms")?,
        retired: false,
        verified_until: chain::deadline(db, &saved)?,
    };
    let previous = b.required_inputs.get(&o.id);
    let mut view = json!({"effect":"relation.input.set","expected_instance":scope,
        "version":b.version,"order_id":o.id,"replaces":previous.map(|v|&v.id),
        "step":target,"id":id,"provider_instance":saved["provider"],
        "source":binding::knowledge_source(&saved),"entry":checked["entry"],"expires_ms":input.expires_ms});
    let digest = sha256_hex(&json!([view, previous, input]).to_string());
    view["review_id"] = json!(digest);
    Ok((view, input))
}

pub(in crate::store::work) fn request(
    db: &Connection,
    p: &ProjectRecord,
    scope: &str,
    b: &mut Board,
    r: &Value,
) -> Result<ControlOutcome> {
    if r["expected_instance"] != scope {
        return conflict("stale_project_instance");
    }
    if r.to_string().len() > 65536 {
        return invalid("request_too_large");
    }
    let action = field(r, "action")?;
    let mut args = vec!["action", "expected_instance", "order_id"];
    let order = field(r, "order_id")?;
    match action {
        "relation.input.get" => {
            only(r, &args)?;
            let o = &b.orders[b.index(order)?];
            let current = b.required_inputs.get(order);
            let state = if current.is_none() {
                "unbound"
            } else if b.input_blocked(o) {
                "requires_review"
            } else {
                "active"
            };
            return Ok(ControlOutcome::plain(
                json!({"order_id":order,"version":b.version,
                "state":state,"id":current.map(|v|&v.id),"order_state":o.state}),
            ));
        }
        "relation.input.review" => {
            args.push("id");
            only(r, &args)?;
            return Ok(ControlOutcome::plain(review(db, p, scope, b, r)?.0));
        }
        "relation.input.set" => args.push("review_id"),
        "relation.input.release" => (),
        _ => return invalid(INVALID),
    }
    args.extend(["version", "request_id", "id"]);
    only(r, &args)?;
    let key = name(r.get("request_id"), "missing_request_id")?;
    validate_request_id(key)?;
    if key.starts_with("internal:") {
        return invalid("reserved_request_id");
    }
    // Log a local operation fingerprint and order ID only. Never return old
    // content or mutate an already released input when a response was lost.
    let audit = json!({"action":action,"order_id":order,"digest":sha256_hex(&r.to_string())});
    if let Some(saved) = replay(db, &p.name, "0", key, &audit)? {
        return Ok(ControlOutcome::plain(saved));
    }
    if r["version"].as_u64() != Some(b.version) {
        return conflict("stale_work_version");
    }
    // Meeting calls own cells even when an order looks READY. Match the
    // goal and stored targets checked by Meeting::input_blocked.
    if db
        .prepare_cached(
            "SELECT 1 FROM requirement_meetings m WHERE m.uid=?1 AND (
                EXISTS(SELECT 1 FROM meeting_runs r
                    WHERE r.uid=m.uid AND r.meeting=m.id AND r.receipt IS NULL)
                OR (m.phase NOT IN ('CLOSED','CANCELLED')
                    AND json_array_length(m.body,'$.unconfirmed')>0))
             AND (m.goal=?2 OR EXISTS(
                SELECT 1 FROM json_each(m.body,'$.targets') t WHERE t.key=?2))",
        )?
        .exists(params![scope, order])?
    {
        return conflict("input_review_changed");
    }
    let bind = action == "relation.input.set";
    if bind {
        let (view, mut input) = review(db, p, scope, b, r)?;
        if r["review_id"] != view["review_id"] || input.verified_until <= now_ms() {
            return conflict("input_review_changed");
        }
        input.receipt = key.into();
        b.required_inputs.insert(order.into(), input);
    } else {
        let o = &b.orders[b.index(order)?];
        let prior = b.required_inputs.get(order).ok_or_else(unavailable)?;
        if r["id"] != prior.id
            || o.run.is_some()
            || o.reconciliation.is_some()
            || !matches!(o.state.as_str(), "READY" | "FAILED" | "WAITING")
        {
            return conflict("input_review_changed");
        }
        b.required_inputs.remove(order);
    }
    b.version += 1;
    b.save(db, &p.name)?;
    let result = json!({"recorded":true,"version":b.version,"order_id":order,"required":bind});
    log(db, &p.name, "0", key, &audit, &result)?;
    Ok(changed(&p.name, result))
}
