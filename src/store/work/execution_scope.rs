//! Keep the immutable user ceiling separate from the technical plan. Rebuild
//! the live grant on board load, including for attempts resumed after restart.
use super::*;
use crate::snapshot::includes;
use action::{Create, Delivery, EffectiveScope, WorkKind, WriteLimits};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Bound {
    pub exclude: Vec<String>,
    pub local_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(skip)]
    ceiling: Vec<String>,
    #[serde(skip)]
    denied: Option<&'static str>,
}

impl Bound {
    pub(super) fn load(
        spec: &Create,
        inbound: &[String],
        p: &ProjectRecord,
        b: &Board,
    ) -> Result<Self> {
        let any = [".".to_string()];
        let grant = spec.effective_scope(WriteLimits {
            inbound,
            current: b.dispatch.allowed.as_deref().unwrap_or(&any),
            parent: None,
            plan: None,
        });
        let (ceiling, exclude, denied) = match grant {
            Ok(grant) => (grant.allow, grant.exclude, None),
            Err(Error::Conflict(s)) if s == "empty_write_scope" => (
                vec![],
                spec.write_scope.exclude.clone(),
                Some("empty_write_scope"),
            ),
            Err(e) => return Err(e),
        };
        let mut result = Self {
            ceiling,
            exclude,
            assignee: None,
            local_only: spec.delivery == Delivery::LocalOnly,
            denied,
        };
        if spec.work_kind == WorkKind::Change && result.denied.is_none() {
            if p.snapshot_id.is_none() && p.hub_git_path.is_empty() {
                result.denied = Some("missing_work_baseline");
            } else if !b.seats.keys().any(|id| !b.leader(id)) {
                result.denied = Some("missing_implementation_member");
            }
        }
        Ok(result)
    }

    pub(super) fn initial_blocker(&self) -> Option<&'static str> {
        self.denied
    }

    fn check(&self, paths: &[String]) -> Result<()> {
        if let Some(reason) = self.denied {
            return conflict(reason);
        }
        if paths
            .iter()
            .any(|path| !includes(&self.ceiling, path) || includes(&self.exclude, path))
        {
            return conflict("outside_dispatch_write_scope");
        }
        Ok(())
    }
}

pub(super) fn hydrate(db: &Connection, p: &ProjectRecord, b: &mut Board) -> Result<()> {
    if b.orders.is_empty() || !database::has_table(db, "order_dispatch")? {
        return Ok(());
    }
    let uid = knowledge::uid(db, &p.name)?;
    let mut stmt = db.prepare_cached(
        "SELECT order_id,constraints_json FROM order_dispatch
        WHERE uid=? AND constraints_json->>'dispatch_protocol' IN (2,3)",
    )?;
    let mut rows = stmt.query([&uid])?;
    let mut grants = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let raw = stored_json(row.get(1)?)?;
        let spec: Create = decode(raw["create"].to_string())?;
        if spec.project_ref.as_deref() != Some(&uid) || raw["project"] != p.name {
            return conflict("stale_project_instance");
        }
        let inbound: Vec<String> = decode(raw["inbound"].to_string())?;
        let mut grant = Bound::load(&spec, &inbound, p, b)?;
        if spec.assignee_ref.is_some() {
            let requested = &raw["resolved_assignee"];
            let agent = field(requested, "agent")?;
            let appointment = if b.enabled {
                json!(b.appointments.get(agent))
            } else {
                json!(p
                    .members
                    .iter()
                    .find(|m| m.agent_id == agent && !m.is_leader)
                    .map(|m| m.hired_ms))
            };
            if appointment.is_null()
                || appointment != requested["appointment"]
                || b.leader(agent)
                || !b.seats.contains_key(agent)
                || Store::query_agent(db, agent)?
                    .is_none_or(|a| a.identity != requested["identity"])
            {
                grant.denied = Some("stale_dispatch_assignee");
            }
            grant.assignee = Some(agent.into());
        }
        grants.insert(id, grant);
    }
    for o in &mut b.orders {
        let root = o.parent.as_ref().unwrap_or(&o.id);
        if let Some(grant) = grants.get(root) {
            let mut bound = grant.clone();
            if o.parent.is_some()
                && !o.has_bound_verifier()
                && o.verifying.is_none()
                && bound
                    .assignee
                    .as_ref()
                    .is_some_and(|agent| agent != &o.owner)
            {
                bound.denied = Some("dispatch_assignee_required");
            }
            o.dispatch_scope = Some(bound);
        } else if o.dispatch_scope.is_some() {
            return conflict("missing_dispatch_constraints");
        }
    }
    Ok(())
}

pub(super) fn blocker(o: &Order) -> Option<&'static str> {
    let grant = o.dispatch_scope.as_ref()?;
    grant.initial_blocker().or_else(|| {
        (!o.planning && grant.check(&o.write_paths).is_err())
            .then_some("outside_dispatch_write_scope")
    })
}

pub(super) fn check_owner(o: &Order, owner: &str) -> Result<()> {
    if let Some(grant) = &o.dispatch_scope {
        if let Some(reason) = grant.denied {
            return conflict(reason);
        }
        if grant.assignee.as_ref().is_some_and(|id| id != owner) {
            return conflict("dispatch_assignee_required");
        }
    }
    Ok(())
}

pub(super) fn planned(root: &Order, paths: Vec<String>) -> Result<Vec<String>> {
    let Some(grant) = &root.dispatch_scope else {
        return Ok(paths);
    };
    if root.read_only || paths.is_empty() {
        return Ok(paths);
    }
    if let Some(reason) = grant.denied {
        return conflict(reason);
    }
    // A change awaiting its first plan has no technical paths yet. An
    // explicitly empty project policy remains an empty ceiling.
    let ceiling = EffectiveScope {
        allow: if root.planning && !root.bound_to_policy && root.write_paths.is_empty() {
            grant.ceiling.clone()
        } else {
            root.write_paths.clone()
        },
        exclude: grant.exclude.clone(),
    };
    let scope = action::WriteScope::default().resolve(
        WorkKind::Change,
        WriteLimits {
            inbound: &grant.ceiling,
            current: &grant.ceiling,
            parent: Some(&ceiling),
            plan: Some(&paths),
        },
    )?;
    Ok(scope.allow)
}

pub(super) fn check_plan(root: &Order, paths: &[String]) -> Result<()> {
    if let Some(grant) = &root.dispatch_scope {
        grant.check(paths)?;
    }
    Ok(())
}

/// Validate the promotion diff separately from checks on each isolated tree.
/// An implicit parent directory is allowed only when there is also a change
/// under an authorized descendant. Snapshot sealing verifies directory types.
pub(super) fn check_diff(root: &Order, paths: &[String]) -> Result<()> {
    let Some(grant) = &root.dispatch_scope else {
        return Ok(());
    };
    grant.check(&root.write_paths)?;
    let scope = EffectiveScope {
        allow: root.write_paths.clone(),
        exclude: grant.exclude.clone(),
    };
    for path in paths {
        let parent = scope
            .allow
            .iter()
            .any(|dir| dir.strip_prefix(path).is_some_and(|s| s.starts_with('/')))
            && paths.iter().any(|file| {
                file.strip_prefix(path).is_some_and(|s| s.starts_with('/')) && scope.allows(file)
            });
        if !parent && !scope.allows(path) {
            return conflict("outside_dispatch_write_scope");
        }
    }
    Ok(())
}

pub(super) fn check_delivery(db: &Connection, uid: &str, order: &str) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM order_dispatch WHERE uid=? AND order_id=? AND
            constraints_json->>'$.create.delivery'='local_only')",
        params![uid, order],
        |r| r.get::<_, bool>(0),
    )? {
        return conflict("local_delivery_only");
    }
    Ok(())
}

pub(super) fn check_version(db: &Connection, uid: &str, version: &Value) -> Result<()> {
    if version["local_only"] == true {
        return conflict("local_delivery_only");
    }
    check_delivery(db, uid, field(version, "order_id")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v10_version_or_live_order_can_revoke_delivery_without_granting_it() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE order_dispatch(uid TEXT,order_id TEXT,constraints_json TEXT)",
        )
        .unwrap();
        db.execute(
            "INSERT INTO order_dispatch VALUES('u','o',?)",
            [json!({"create":{"delivery":"local_only"}}).to_string()],
        )
        .unwrap();
        let v = json!({"order_id":"o"});
        check_version(&db, "other", &v).unwrap();
        assert_eq!(
            check_version(&db, "u", &v).unwrap_err().code(),
            "local_delivery_only"
        );
        db.execute("UPDATE order_dispatch SET constraints_json='{}'", [])
            .unwrap();
        check_version(&db, "u", &v).unwrap();
        assert_eq!(
            check_version(&db, "u", &json!({"order_id":"o","local_only":true}))
                .unwrap_err()
                .code(),
            "local_delivery_only"
        );
    }
}
