//! Execution authority is a scheduler input. It never sets the project
//! switch, issues a delivery capability, or follows a project name on reuse.
use super::*;
mod api;
pub(in crate::store::work) use api::request;

pub(in crate::store) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "goal_grants")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE goal_grants(
        uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
        id TEXT PRIMARY KEY,goal TEXT NOT NULL,state TEXT NOT NULL,expires_ms INTEGER NOT NULL,
        body TEXT NOT NULL,created_ms INTEGER NOT NULL);
        CREATE UNIQUE INDEX one_active_goal ON goal_grants(uid) WHERE state='active';
        CREATE INDEX goal_grants_history ON goal_grants(uid,created_ms);
        CREATE INDEX goal_grants_expiry ON goal_grants(expires_ms) WHERE state='active';",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
        [database::GRANTS_WRITER],
    )?;
    tx.commit()
}

#[derive(Serialize, Deserialize)]
struct Claim {
    id: String,
    kind: String,
    target: String,
    started_ms: i64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Grant {
    grant_id: String,
    grantor: String,
    request_id: String,
    instance: String,
    goal: String,
    leader: String,
    appointment: Option<String>,
    revision: String,
    write_paths: Vec<String>,
    baseline: Option<i64>,
    #[serde(skip)]
    changed_baseline: bool,
    children: String,
    approved: BTreeMap<String, String>,
    meetings: bool,
    deadline_ms: i64,
    max_calls: u32,
    remaining: u32,
    claims: Vec<Claim>,
    state: String,
    created_ms: i64,
    closed_ms: Option<i64>,
}

fn revision(o: &Order) -> String {
    meetings::requirement(o)["revision"]
        .as_str()
        .unwrap()
        .into()
}

impl Grant {
    fn open(db: &Connection, project: &str) -> Result<Option<Self>> {
        let row: Option<(String, Option<i64>)> = db
            .query_row(
                "SELECT g.body,s.revision FROM goal_grants g
            JOIN project_instances i ON i.uid=g.uid LEFT JOIN snapshot_projects s ON s.uid=i.uid
            WHERE i.project=? AND g.state='active'",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(body, baseline)| {
            let mut grant: Self = decode(body)?;
            grant.changed_baseline = baseline != grant.baseline;
            Ok(grant)
        })
        .transpose()
    }
    fn state<'a>(&'a self, b: &Board) -> &'a str {
        if self.state != "active" {
            return &self.state;
        }
        if self.changed_baseline {
            return "baseline_changed";
        }
        if self.deadline_ms <= now_ms() {
            return "expired";
        }
        if self.remaining == 0 {
            return "exhausted";
        }
        let Some(root) = b.orders.iter().find(|o| o.id == self.goal) else {
            return "cancelled";
        };
        if !b.enabled
            || root.parent.is_some()
            || root.owner != self.leader
            || !b.leader(&self.leader)
            || b.appointments.get(&self.leader) != self.appointment.as_ref()
        {
            return "reassigned";
        }
        if revision(root) != self.revision || root.write_paths != self.write_paths {
            return "revised";
        }
        match root.state.as_str() {
            "READY" | "RUNNING" | "WAITING" => "active",
            "FAILED" => "failed",
            "SUBMITTED" => "submitted",
            "ACCEPTED" => "accepted",
            _ => "cancelled",
        }
    }
    fn close(&mut self, state: &str) {
        self.state = state.into();
        self.closed_ms = Some(now_ms());
    }
    fn save(&self, db: &Connection) -> Result<()> {
        if db.execute(
            "UPDATE goal_grants SET state=?,body=? WHERE uid=? AND id=? AND state='active'",
            params![
                self.state,
                json!(self).to_string(),
                self.instance,
                self.grant_id
            ],
        )? != 1
        {
            return conflict("goal_grant_changed");
        }
        Ok(())
    }
    fn value(&self, db: &Connection, b: &Board) -> Result<Value> {
        let mut out = json!(self);
        out.as_object_mut().unwrap().remove("appointment");
        out["state"] = json!(self.state(b));
        let mut stmt = db.prepare(
            "SELECT r.id FROM work_runs r JOIN json_each(?1,'$.claims') c
              ON r.id=json_extract(c.value,'$.id') WHERE r.ended_ms IS NULL
            UNION SELECT s.id FROM snapshot_compositions s JOIN json_each(?1,'$.claims') c
              ON s.id=json_extract(c.value,'$.id') WHERE s.state='building'",
        )?;
        let ids = stmt
            .query_map([out.to_string()], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out["in_flight"] = json!(ids);
        Ok(out)
    }
    fn owns(&self, root: &Order, o: &Order) -> bool {
        if o.verifying.is_some() {
            return false;
        }
        if o.id == self.goal {
            // Combining multiple top-level dependencies would compose
            // outputs from other goals. A single accepted input is read-only.
            return o.parent.is_none() && (self.baseline.is_none() || o.depends_on.len() <= 1);
        }
        if o.parent.as_ref() != Some(&self.goal)
            || runs::validate_grants(&o.write_paths, Some(root)).is_err()
        {
            return false;
        }
        match self.children.as_str() {
            "scope" => true,
            "current" => self.approved.get(&o.id).is_some_and(|r| r == &revision(o)),
            _ => false,
        }
    }

    // No cross-goal dependency is made runnable by this grant. An already
    // accepted root dependency may be read under the normal input rules.
    fn allows(&self, b: &Board, o: &Order) -> bool {
        let Some(root) = b.orders.iter().find(|x| x.id == self.goal) else {
            return false;
        };
        self.owns(root, o)
            && o.depends_on.iter().all(|id| {
                b.orders.iter().any(|dep| {
                    dep.id == *id
                        && if o.parent.is_none() {
                            dep.parent.is_none() && dep.state == "ACCEPTED"
                        } else {
                            self.owns(root, dep)
                        }
                })
            })
    }
}

/// Load once for the candidate scan. Claiming always checks again in the
/// transaction that inserts the Run, including after the final unit is spent.
#[derive(Default)]
pub(super) enum Gate {
    #[default]
    Off,
    Project,
    Goal(Box<Grant>),
}
impl Gate {
    pub(super) fn load(db: &Connection, project: &str, b: &Board) -> Result<Self> {
        if !b.enabled {
            return Ok(Self::Off);
        }
        if b.automatic {
            return Ok(Self::Project);
        }
        Ok(match Grant::open(db, project)? {
            Some(g) if g.state(b) == "active" => Self::Goal(Box::new(g)),
            _ => Self::Off,
        })
    }
    pub(super) fn summary(&self) -> Option<Value> {
        match self {
            Self::Goal(g) => Some(
                json!({"goal":g.goal,"remaining":g.remaining,"deadline_ms":g.deadline_ms,"meetings":g.meetings}),
            ),
            _ => None,
        }
    }

    pub(super) fn order(&self, b: &Board, o: &Order) -> bool {
        match self {
            Self::Off => false,
            Self::Project => true,
            Self::Goal(g) => g.allows(b, o),
        }
    }
    pub(super) fn meeting<'a>(
        &self,
        b: &Board,
        goal: &str,
        mut targets: impl Iterator<Item = &'a String>,
    ) -> bool {
        match self {
            Self::Project => true,
            Self::Off => false,
            Self::Goal(g) => {
                g.meetings
                    && goal == g.goal
                    && targets.all(|id| {
                        b.orders.iter().any(|o| {
                            &o.id == id
                                && g.allows(b, o)
                                && !o.hold
                                && !o.approval
                                && o.issues.is_empty()
                                && o.state != "DRAFT"
                                && o.depends_on.iter().all(|dep| {
                                    b.orders
                                        .iter()
                                        .any(|d| &d.id == dep && d.state == "ACCEPTED")
                                })
                        })
                    })
            }
        }
    }
    pub(super) fn composition(&self, b: &Board, plan: &Value) -> bool {
        match self {
            Self::Off => false,
            Self::Project => true,
            Self::Goal(g) => {
                let Some(o) = b.orders.iter().find(|o| o.id == plan["target"]) else {
                    return false;
                };
                let allowed = |o: &Order| {
                    g.allows(b, o)
                        && !o.hold
                        && !o.approval
                        && o.issues.is_empty()
                        && o.staffing_waits.is_empty()
                        && o.meeting_waits.is_empty()
                };
                if !allowed(o) || !b.orders.iter().any(|o| o.id == g.goal && allowed(o)) {
                    return false;
                }
                ["members", "inherited"].iter().all(|key| {
                    plan[*key].as_array().is_none_or(|items| {
                        items.iter().all(|m| {
                            m.get("external").is_none()
                                && b.orders.iter().any(|source| {
                                    source.id == m["order_id"]
                                        && allowed(source)
                                        && source.state == "ACCEPTED"
                                })
                        })
                    })
                })
            }
        }
    }
    // Composing a frozen set of files uses no model calls. Still bind each
    // composition to its authorizing grant and check it again at each step.
    pub(super) fn record(
        self,
        db: &Connection,
        job: &mut Value,
        kind: &str,
        target: &str,
    ) -> Result<()> {
        let mut grant = match self {
            Self::Project => return Ok(()),
            Self::Off => return conflict("execution_not_authorized"),
            Self::Goal(g) => g,
        };
        if grant.deadline_ms <= now_ms() || grant.remaining == 0 {
            return conflict("goal_grant_expired");
        }
        let id = if kind == "composition" {
            field(&job["composition"], "id")?
        } else {
            field(job, "run")?
        };
        if !grant.claims.iter().any(|c| c.id == id) {
            grant.claims.push(Claim {
                id: id.into(),
                kind: kind.into(),
                target: target.into(),
                started_ms: now_ms(),
            });
            if kind != "composition" {
                grant.remaining -= 1;
                if grant.remaining == 0 {
                    grant.close("exhausted");
                }
            }
            grant.save(db)?;
        }
        job["grant_id"] = json!(grant.grant_id);
        Ok(())
    }
}

pub(super) fn reconcile(db: &Connection, project: &str, b: &Board) -> Result<bool> {
    let mut closed = false;
    if let Some(mut grant) = Grant::open(db, project)? {
        let state = grant.state(b).to_owned();
        if state != "active" {
            grant.close(&state);
            grant.save(db)?;
            closed = true;
        } else if b.automatic {
            return conflict("stop_goal_grant_before_automatic");
        }
    }
    // Expiry stops new claims. Already claimed runs and local compositions
    // can outlive a grant, including one closed in this transaction.
    if b.automatic && db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM work_runs w JOIN run_environments e ON e.run=w.id
            WHERE w.project=?1 AND w.ended_ms IS NULL AND json_extract(e.claim,'$.grant_id') IS NOT NULL
            UNION ALL
            SELECT 1 FROM snapshot_compositions s JOIN project_instances i ON i.uid=s.uid
            WHERE i.project=?1 AND s.state='building' AND EXISTS(
                SELECT 1 FROM goal_grants g, json_each(g.body,'$.claims') c
                WHERE g.uid=s.uid AND json_extract(c.value,'$.id')=s.id
                  AND json_extract(c.value,'$.kind')='composition'))",
        [project],|r|r.get::<_,bool>(0))? {
        return conflict("wait_for_goal_runs_to_finish");
    }
    Ok(closed)
}

pub(super) fn failed(db: &Connection, project: &str, id: &str) -> Result<()> {
    if let Some(mut g) = Grant::open(db, project)? {
        if g.claims.iter().any(|c| c.id == id) {
            g.close("failed");
            g.save(db)?;
        }
    }
    Ok(())
}

pub(super) fn locks_child(db: &Connection, run: &str, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM goal_grants g JOIN run_environments e
        ON g.id=e.claim->>'grant_id' WHERE e.run=?1 AND g.body->>'children'='current'
        AND EXISTS(SELECT 1 FROM json_each(g.body,'$.approved') WHERE key=?2))",
        params![run, id],
        |r| r.get(0),
    )?)
}
pub(super) fn current_children_only(db: &Connection, project: &str, parent: &str) -> Result<bool> {
    Ok(Grant::open(db, project)?.is_some_and(|g| g.goal == parent && g.children == "current"))
}

pub(super) fn validate_reply(db: &Connection, b: &Board, run: &str, reply: &Value) -> Result<()> {
    let raw: Option<String> = db
        .query_row(
            "SELECT g.body FROM goal_grants g JOIN run_environments e
        ON g.id=json_extract(e.claim,'$.grant_id') WHERE e.run=?",
            [run],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else { return Ok(()) };
    let g: Grant = decode(raw)?;
    for a in reply["actions"].as_array().into_iter().flatten() {
        let op = field(a, "action")?;
        if op.starts_with("delivery.") || op.starts_with("issue.") || op.starts_with("relation.") {
            return conflict("outside_goal_grant");
        }
        if matches!(
            op,
            "accept"
                | "rework"
                | "revise"
                | "answer"
                | "scope.decide"
                | "hold"
                | "release"
                | "cancel"
                | "reassign"
        ) {
            let child = &b.orders[b.index(field(a, "id")?)?];
            if !g.allows(b, child) {
                return conflict("outside_goal_grant");
            }
        }
    }
    Ok(())
}
