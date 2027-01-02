//! Local diagnostics for the current proposal only. A check is neither a
//! dependency nor a receipt. Missing facts leave every other group usable.
use super::*;
use relation::evidence::joint::{Access, Contributors, Root};

#[cfg(test)]
mod tests;

fn root<'a>(db: &Connection, cache: &'a execution::Page, item: &Value) -> Result<Option<Root<'a>>> {
    if item["owner_status"] != "verified" || item["needs_reconciliation"] != false {
        return Ok(None);
    }
    let Some((uid, project, board, order)) = cache.root(field(item, "assignment_ref")?) else {
        return Ok(None);
    };
    if project.status != "active"
        || !board.enabled
        || board.dispatch.paused()
        || item["order_version"] != order.version
        || !order.owner_verified
        || !board.leader(&order.owner)
        || board.owner_identity(order).is_none()
        || item["owner"]["agent"] != order.owner
        || order.merged_into.is_some()
        || order.reconciliation.is_some()
        || migration_pending(db, &project.name)?
    {
        return Ok(None);
    }
    Ok(Some(Root { uid, board, order }))
}

fn eligible(db: &Connection, target: Root<'_>, authors: &Contributors) -> Result<BTreeSet<String>> {
    let b = target.board;
    let mut stmt = db.prepare_cached(
        "SELECT agent,identity FROM person_profiles WHERE agent IN (SELECT key FROM json_each(?))",
    )?;
    let mut rows = stmt.query([json!(b.appointments).to_string()])?;
    let mut allowed = BTreeSet::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let identity: String = row.get(1)?;
        if id != "0"
            && !identity.is_empty()
            && b.seats.contains_key(&id)
            && b.appointments.get(&id).is_some_and(|term| !term.is_empty())
            && !b.runtime_errors.contains_key(&id)
            && !b.pending_runtimes.contains_key(&id)
            && !authors.excludes(&id, &identity)
        {
            allowed.insert(id);
        }
    }
    Ok(allowed)
}

// No fallback to an arbitrary sibling. A local composition must use its
// own bound check, and a separate verifier needs a unique read-only step.
fn recipient(
    db: &Connection,
    target: Root<'_>,
    local_input: bool,
    authors: &Contributors,
    view: &mut Value,
) -> Result<Option<String>> {
    let mut members = eligible(db, target, authors)?;
    let review = members.remove(&target.order.owner);
    view["reviewer"] = json!(if review { "eligible" } else { "unavailable" });
    view["eligible_members"] = json!(members.len());
    if members.is_empty() {
        view["recipient"] = json!("no_independent_member");
        return Ok(None);
    }
    let mut step = None;
    for child in target
        .board
        .orders
        .iter()
        .filter(|o| o.parent.as_ref() == Some(&target.order.id) && members.contains(&o.owner))
    {
        if local_input {
            if target
                .order
                .integration
                .as_ref()
                .is_none_or(|g| g["check_id"] != child.id)
                || child.integration_check.as_ref().is_none_or(|c| {
                    c["target"] != target.order.id
                        || c["independent"] != true
                        || c["verifier"] != child.owner
                })
            {
                continue;
            }
        } else if child.integration_check.is_some() {
            continue;
        }
        if let Some(digest) = target.recipient(db, child)? {
            if step.is_some() {
                view["recipient"] = json!("ambiguous_step");
                return Ok(None);
            }
            step = Some(digest);
        }
    }
    view["recipient"] = json!(if step.is_some() {
        "eligible_step"
    } else {
        "read_only_step_required"
    });
    Ok(step)
}

fn access(view: &mut Value, access: Access, environments: &mut BTreeSet<String>) {
    let status = match access {
        Access::Relation => "development_required",
        Access::Recipient => "recipient_required",
        Access::Grant => "candidate_grant_required",
        Access::Adoption { expires } => {
            view["expires_ms"] = json!(expires);
            "adoption_required"
        }
        Access::Ambiguous => "scope_unverified",
        Access::Bound {
            environment,
            expires,
        } => {
            environments.insert(environment);
            view["expires_ms"] = json!(expires);
            "bound"
        }
    };
    view["status"] = json!(status);
}

struct Page<'a> {
    roots: BTreeMap<&'a str, Root<'a>>,
    authors: BTreeMap<&'a str, Option<Contributors>>,
}

impl<'a> Page<'a> {
    fn check(&mut self, db: &Connection, check: &'a Value) -> Result<Value> {
        let verifier = field(check, "verifier_ref")?;
        let ids = check["inputs"].as_array().ok_or_else(malformed)?;
        let mut inputs: Vec<_> = ids
            .iter()
            .map(|id| json!({"assignment_ref":id,"status":"unverified"}))
            .collect();
        let mut view = json!({"state":"gaps","verifier_ref":verifier,"reviewer":"unknown",
             "eligible_members":null,"recipient":"unknown"});
        let Some(&target) = self.roots.get(verifier) else {
            view["recipient"] = json!("verifier_unverified");
            view["inputs"] = json!(inputs);
            return Ok(view);
        };
        let mut authors = Contributors::default();
        let mut known = true;
        let mut remote = Vec::new();
        let mut local = false;
        for (i, id) in ids.iter().enumerate() {
            let id = id.as_str().ok_or_else(malformed)?;
            let Some(&source) = self.roots.get(id) else {
                known = false;
                continue;
            };
            let input = &mut inputs[i];
            input["order_version"] = json!(source.order.version);
            if source.order.state == "ACCEPTED" {
                input["status"] = json!("release_unverified");
                known = false;
                continue;
            }
            if source.uid != target.uid {
                input["purpose"] = json!("development");
                input["fields"] = json!(["digest"]);
                let status = target.access(db, source, None)?;
                if !matches!(status, Access::Recipient) {
                    access(input, status, &mut BTreeSet::new());
                    known = false;
                    continue;
                }
                remote.push((i, source));
                input["status"] = json!("recipient_required");
            } else if id == verifier {
                local = true;
                input["status"] = json!("local_check_required");
            } else {
                // Same project, different root: no implicit sibling access.
                input["status"] = json!("local_scope_unverified");
                known = false;
                continue;
            }
            let proof = match self.authors.entry(id) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => e.insert(source.contributors(db)?),
            };
            if let Some(proof) = proof {
                authors.include(proof);
            } else {
                input["status"] = json!("candidate_unverified");
                known = false;
            }
        }
        if known {
            if let Some(step) = recipient(db, target, local, &authors, &mut view)? {
                let mut environments = BTreeSet::new();
                for (i, source) in remote {
                    access(
                        &mut inputs[i],
                        target.access(db, source, Some(&step))?,
                        &mut environments,
                    );
                }
                for input in &mut inputs {
                    if input["status"] == "local_check_required" {
                        input["status"] = json!("local_check");
                    }
                }
                if environments.len() > 1 {
                    view["state"] = json!("environment_mismatch");
                } else if view["reviewer"] == "eligible"
                    && inputs.iter().all(|i| {
                        i["status"] == "local_check"
                            || i["status"] == "bound"
                                && i["expires_ms"].as_i64().is_some_and(|t| t > now_ms())
                    })
                {
                    view["state"] = json!("preflight_only");
                }
            }
        }
        view["inputs"] = json!(inputs);
        Ok(view)
    }
}

pub(super) fn project(db: &Connection, cache: &execution::Page, view: &Value) -> Result<Value> {
    let mut page = Page {
        roots: BTreeMap::new(),
        authors: BTreeMap::new(),
    };
    for item in view["members"].as_array().ok_or_else(malformed)? {
        if let Some(root) = root(db, cache, item)? {
            page.roots.insert(field(item, "assignment_ref")?, root);
        }
    }
    let mut groups = Vec::new();
    for check in view["joint_checks"].as_array().ok_or_else(malformed)? {
        groups.push(page.check(db, check)?);
    }
    Ok(Value::Array(groups))
}
