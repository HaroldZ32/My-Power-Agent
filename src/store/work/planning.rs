//! A user's work kind and scope are ceilings. A Leader can supply missing
//! technical detail and narrow the scope, never widen that ceiling.
use super::*;
use crate::snapshot::includes;

pub(super) fn details<'a>(r: &'a Value, key: &str, planning: bool) -> Result<&'a str> {
    if planning && r.get(key).is_none() {
        Ok("")
    } else {
        field(r, key)
    }
}

pub(super) fn validate_create(
    r: &Value,
    root: Option<&Order>,
    paths: &[String],
) -> Result<(bool, bool)> {
    let planning = flag(r, "planning")?;
    let read_only = match r.get("work_kind").map(Value::as_str) {
        Some(Some("read_only")) => true,
        Some(Some("change")) => false,
        None if !planning => false,
        _ => return invalid("invalid_goal_work_kind"),
    };
    if read_only && !paths.is_empty() {
        return invalid("read_only_goal_has_writes");
    }
    if let Some(parent) = root {
        // A child may explicitly narrow an inherited grant to read-only.
        if planning || (!read_only && r.get("work_kind").is_some()) {
            return invalid("child_inherits_work_kind");
        }
        if !paths.is_empty() && (parent.planning || parent.read_only) {
            return conflict("technical_plan_required");
        }
        return Ok((false, read_only || parent.read_only));
    }
    Ok((planning, read_only))
}

pub(super) fn project_paths(db: &Connection, project: &str) -> Result<Option<Vec<String>>> {
    let policy = db
        .query_row(
            "SELECT policy FROM secretary_service WHERE slot=1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let Some(raw) = policy else { return Ok(None) };
    let policy: Value = decode(raw)?;
    let Some(authorization) = policy["snapshots"].get(project) else {
        return Ok(None);
    };
    serde_json::from_value(
        authorization
            .get("write_paths")
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .map(Some)
    .map_err(|_| Error::Conflict("invalid_project_write_scope".into()))
}

fn permitted(db: &Connection, p: &ProjectRecord, o: &Order, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    if o.read_only || (p.snapshot_id.is_none() && p.hub_git_path.is_empty()) {
        return conflict("read_only_assignment");
    }
    // An empty user selection for an explicitly requested change is pending
    // planning. An empty configured project permission still means read-only.
    if o.bound_to_policy || !o.write_paths.is_empty() {
        runs::validate_grants(paths, Some(o))?;
    }
    let current = project_paths(db, &p.name)?;
    if (o.bound_to_policy && current.is_none())
        || current
            .as_ref()
            .is_some_and(|bound| paths.iter().any(|path| !includes(bound, path)))
    {
        return conflict("outside_project_write_scope");
    }
    Ok(())
}

impl Board {
    pub(super) fn plan(
        &mut self,
        db: &Connection,
        p: &ProjectRecord,
        actor: &str,
        id: &str,
        r: &Value,
    ) -> Result<()> {
        let i = self.index(id)?;
        let root = &self.orders[i];
        let Some(plan) = r.get("plan") else {
            if root.planning && r["action"] == "submit" {
                return conflict("technical_plan_required");
            }
            return Ok(());
        };
        if !root.planning || root.parent.is_some() || !self.leader(actor) || !root.owned_by(actor) {
            return invalid("unexpected_technical_plan");
        }
        models::check_fields(
            plan,
            &["scope", "acceptance", "verification", "write_paths"],
        )?;
        let scope = field(plan, "scope")?;
        let acceptance = field(plan, "acceptance")?;
        let verification = field(plan, "verification")?;
        let paths = runs::grants(plan, None)?;
        if root.meeting_first || !root.meeting_waits.is_empty() {
            return conflict("meeting_required");
        }
        let paths = execution_scope::planned(root, paths)?;
        permitted(db, p, root, &paths)?;
        if !root.read_only && paths.is_empty() {
            return invalid("missing_planned_paths");
        }
        let root = &mut self.orders[i];
        root.planning = false;
        root.write_paths = paths;
        if root.scope.is_empty() {
            root.scope = scope.into();
        } else if root.scope != scope {
            root.scope.push_str(&format!("\n{scope}"));
        }
        if !root.acceptance.is_empty() {
            root.acceptance.push('\n');
        }
        root.acceptance.push_str(&format!(
            "{acceptance}\nVerification · 验证  {verification}"
        ));
        Ok(())
    }
}
