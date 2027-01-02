//! A local, request-scoped selection. Neither membership nor joint checks
//! imply a stored arrangement, a grant to its verifier or joint acceptance.
use super::*;
pub(super) mod journal;

const LIMIT: usize = 16;

struct Member<'a> {
    id: &'a str,
    operation: &'a str,
    revision: i64,
    required: bool,
}

pub(super) struct Preview<'a> {
    members: Vec<Member<'a>>,
    checks: &'a [Value],
}

fn reference(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
}

fn unavailable(err: Error) -> Error {
    match err {
        Error::Storage(_) => err,
        _ => Error::Conflict("arrangement_unavailable".into()),
    }
}

// Check the original protocol-3 source, slot and operation even before
// issuance. A creation receipt also needs its current instance proof.
fn check_binding(db: &Connection, r: &Record) -> Result<()> {
    if (r.order.is_none() && !live_project(db, r)?) || (r.creation.is_some() && !r.bound_creation())
    {
        return conflict("arrangement_unavailable");
    }
    issuance::binding(db, r).map(drop).map_err(unavailable)
}

impl<'a> Preview<'a> {
    pub(super) fn parse(anchor: &Value, spec: &'a Value) -> Result<Self> {
        Self::validate(anchor, spec)
            .ok_or_else(|| Error::Request("invalid_arrangement_preview".into()))
    }

    // Validate only the request shape here. No existence checks or
    // distinctions between hidden, stale and missing members.
    fn validate(anchor: &Value, spec: &'a Value) -> Option<Self> {
        models::check_fields(spec, &["members", "joint_checks"]).ok()?;
        let selected = spec["members"].as_array()?;
        if !(2..=LIMIT).contains(&selected.len()) {
            return None;
        }
        let mut members = Vec::with_capacity(selected.len());
        let mut ids = BTreeSet::new();
        for item in selected {
            models::check_fields(
                item,
                &["assignment_ref", "operation_id", "revision", "required"],
            )
            .ok()?;
            let member = Member {
                id: reference(&item["assignment_ref"])?,
                operation: reference(&item["operation_id"])?,
                revision: item["revision"].as_i64().filter(|v| *v > 0)?,
                required: item["required"].as_bool()?,
            };
            if !ids.insert(member.id) {
                return None;
            }
            members.push(member);
        }
        if !members.iter().any(|m| {
            m.required
                && anchor["assignment_ref"] == m.id
                && anchor["revision"] == m.revision
                && anchor["operation_id"] == m.operation
        }) {
            return None;
        }
        let checks = match spec.get("joint_checks") {
            Some(v) => v.as_array()?.as_slice(),
            None => &[],
        };
        if checks.len() > LIMIT {
            return None;
        }
        let mut groups = BTreeSet::new();
        for check in checks {
            models::check_fields(check, &["inputs", "verifier_ref"]).ok()?;
            let inputs = check["inputs"].as_array()?;
            if !(2..=members.len()).contains(&inputs.len()) {
                return None;
            }
            let group: BTreeSet<_> = inputs.iter().map(Value::as_str).collect::<Option<_>>()?;
            if group.len() != inputs.len() || !group.is_subset(&ids) || !groups.insert(group) {
                return None;
            }
            if let Some(verifier) = check.get("verifier_ref") {
                if !ids.contains(verifier.as_str()?) {
                    return None;
                }
            }
        }
        Some(Self { members, checks })
    }

    pub(super) fn resolve(
        self,
        db: &Connection,
        audience: &str,
        anchor: &Matter,
        cache: &mut execution::Page,
    ) -> Result<Value> {
        self.resolve_with(db, audience, anchor, cache, |_| Ok(()))
    }

    fn resolve_with(
        self,
        db: &Connection,
        audience: &str,
        anchor: &Matter,
        cache: &mut execution::Page,
        mut inspect: impl FnMut(&Record) -> Result<()>,
    ) -> Result<Value> {
        check_binding(db, &anchor.record)?;
        let mut members = Vec::with_capacity(self.members.len());
        for member in self.members {
            let other;
            let matter = if anchor.record.id == member.id {
                anchor
            } else {
                other = one(db, audience, member.id, cache).map_err(unavailable)?;
                check_binding(db, &other.record)?;
                &other
            };
            let row = &matter.item;
            if row["revision"] != member.revision || row["operation_id"] != member.operation {
                return conflict("arrangement_unavailable");
            }
            inspect(&matter.record)?;
            // Keep the same local phase and uncertainty, without copying
            // briefs, people, order destinations, notices or pending actions.
            members.push(json!({
                "assignment_ref":row["assignment_ref"], "operation_id":row["operation_id"],
                "revision":row["revision"], "required":member.required,
                "project":row["project"], "handler":row["handler"],
                "state":row["state"], "reason":row["reason"],
                "needs_reconciliation":matter.unknown
                    || row["execution"]["needs_reconciliation"] == true
                    || row["state"] == "reconcile"
                    || matches!(row["reason"].as_str(), Some("reconcile" | "manager_reply_unknown"))
            }));
        }
        Ok(json!({"state":"preview","members":members,"joint_checks":self.checks}))
    }
}
