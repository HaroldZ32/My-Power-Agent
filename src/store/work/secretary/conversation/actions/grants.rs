//! Keep the first policy version of each uninterrupted work grant. A current
//! snapshot alone cannot distinguish a continuing grant from revoke + regrant.
use super::*;

impl Service {
    fn grant_floor(&self, entry: &Value) -> i64 {
        self.known_grant_floor(entry).unwrap_or(self.version)
    }

    fn known_grant_floor(&self, entry: &Value) -> Option<i64> {
        // Old databases have no history. Start from the last known policy,
        // never infer a grant across a gap (including a previous writer).
        if self.bindings["work_grants"]["version"] == self.version {
            if let Some(v) = entry.as_i64().filter(|v| (0..=self.version).contains(v)) {
                return Some(v);
            }
        }
        None
    }

    pub(super) fn work_since(&self, project: &str, action: &str) -> i64 {
        self.grant_floor(&self.bindings["work_grants"]["projects"][project][action])
    }

    pub(super) fn manager_since(&self) -> i64 {
        self.grant_floor(&self.bindings["work_grants"]["manager"])
    }

    // Only an isolated access write for *another* project can preserve a
    // reserved assignment. Missing history (including an earlier writer)
    // must not backdate this stricter guarantee to an existing API grant.
    fn assignment_since(&self, project: &str) -> Option<i64> {
        let grants = &self.bindings["work_grants"];
        let entry = &grants["projects"][project];
        Some(
            self.known_grant_floor(&entry["assignment"])
                .filter(|v| *v > 0)?
                .max(self.known_grant_floor(&entry["create"])?)
                .max(self.known_grant_floor(&grants["manager"])?),
        )
    }

    pub(in crate::store::work) fn preserves_assignment(
        &self,
        project: &str,
        uid: &str,
        version: i64,
    ) -> bool {
        self.can_create(project, uid)
            && self.policy.manager.is_some()
            && self
                .assignment_since(project)
                .is_some_and(|first| (first..self.version).contains(&version))
    }

    pub(in crate::store::work::secretary) fn record_work_grants(
        &mut self,
        previous: &Service,
        access: Option<&str>,
    ) {
        let mut projects = json!({});
        for (name, path) in &self.policy.roots {
            let uid = &self.bindings["instances"][name];
            if !uid.is_string() {
                continue;
            }
            let same = previous.policy.roots.get(name) == Some(path)
                && previous.bindings["instances"][name] == *uid;
            for action in ["create", "answer", "move", "rework", "automatic"] {
                if !self.policy.allow.contains(action) {
                    continue;
                }
                let unchanged = same
                    && previous.policy.allow.contains(action)
                    && (action != "create"
                        || json!(previous.policy.snapshots.get(name))
                            == json!(self.policy.snapshots.get(name)));
                projects[name][action] = json!(if unchanged {
                    previous.work_since(name, action)
                } else {
                    self.version
                });
                if action == "create" {
                    let preserve = unchanged
                        && access.is_some_and(|changed| changed != name.as_str())
                        && previous.policy.allow == self.policy.allow
                        && previous.version.checked_add(1) == Some(self.version);
                    projects[name]["assignment"] = json!(if preserve {
                        previous.assignment_since(name).unwrap_or(self.version)
                    } else {
                        self.version
                    });
                }
            }
        }
        // A missing model can be provisioned once. Removing or replacing a
        // configured model invalidates its pending transfers, even if restored.
        let manager = if previous.policy.manager.is_some()
            && json!(previous.policy.manager) != json!(self.policy.manager)
        {
            self.version
        } else {
            previous.manager_since()
        };
        self.bindings["work_grants"] =
            json!({"version":self.version,"projects":projects,"manager":manager});
    }
}

pub(super) fn device_grant(id: &str, expires: i64, permissions: &BTreeSet<String>) -> String {
    sha256_hex(&json!([id, expires, permissions]).to_string())
}

// This check also covers the children of an issued API root. It deliberately
// does not require a manager session to remain available after issuance.
pub(in crate::store::work) fn blocked_orders(
    db: &Connection,
    project: &str,
    uid: &str,
    execution: bool,
) -> Result<BTreeSet<String>> {
    let mut stmt = db.prepare_cached(
        "SELECT d.order_id,a.input->>'expected_policy_version',d.constraints_json->>'device_grant',
            a.input->>'_device',c.permissions,c.expires_ms,
            d.constraints_json->>'dispatch_protocol' IS 2 AND d.constraints_json->>'project' IS ?2
            AND a.input->>'expected_instance' IS ?1 AND a.input->>'project' IS ?2
            AND a.input->>'expected_policy_version' IS d.constraints_json->>'policy_version'
            AND a.input->>'action' IS 'work.submit' AND a.input->>'$.operation.kind' IS 'create'
            AND a.input IS s.original AND s.sealed IS 1 AND s.issuer IS '0'
            AND a.body->>'source_id' IS s.id AND a.body->>'operation_id' IS m.operation_id
            AND s.device IS coalesce(a.input->>'_device','local-admin')
            AND s.request IS a.input->>'request_id' AND s.audience IS ?1 AND s.session IS ?1
         FROM order_dispatch d
         JOIN dispatch_call_items m ON m.source_id=d.source AND m.item=d.slot+1 AND m.op_kind='root'
         LEFT JOIN secretary_requests a ON a.op=m.api_ref AND a.op=m.operation_id
         LEFT JOIN dispatch_sources s ON s.id=m.source_id
         LEFT JOIN conversation_devices c ON c.id=a.input->>'_device' AND c.uid=?1 AND c.expires_ms>?3
         WHERE d.uid=?1 AND m.api_ref IS NOT NULL")?;
    let mut rows = stmt.query(params![uid, project, now_ms()])?;
    let mut blocked = BTreeSet::new();
    let Some(mut row) = rows.next()? else {
        return Ok(blocked);
    };
    let service = Service::load(db)?;
    let active = execution
        && service.bindings["instances"][project] == uid
        && service.policy.allow.contains("create")
        && Store::query_project(db, project)?.is_some_and(|p| {
            service
                .policy
                .roots
                .get(project)
                .is_some_and(|path| path == Path::new(&p.location))
        });
    let allowed = service.work_since(project, "create")..=service.version;
    loop {
        let version = row.get::<_, Option<i64>>(1)?;
        let grant = row.get::<_, Option<String>>(2)?;
        let device = match row.get::<_, Option<String>>(3)? {
            None => grant.is_none(),
            Some(id) => match row.get::<_, Option<i64>>(5)? {
                None => false,
                Some(expires) => {
                    let permissions: BTreeSet<String> = decode(row.get(4)?)?;
                    permissions.contains("read")
                        && permissions.contains("create")
                        && grant == Some(device_grant(&id, expires, &permissions))
                }
            },
        };
        if !active
            || !row.get::<_, bool>(6)?
            || !version.is_some_and(|v| allowed.contains(&v))
            || !device
        {
            blocked.insert(row.get(0)?);
        }
        let Some(next) = rows.next()? else { break };
        row = next;
    }
    Ok(blocked)
}
