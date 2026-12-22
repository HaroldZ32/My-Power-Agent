//! Read-only Work Queue over the current PLAN. A task keeps its ID across
//! revisions. Dispatch receipts stay in the mailbox, never in a second log.
use super::plan::{Plan, Task};
use super::*;

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkQueue {
    pub project_name: String,
    pub revision: i64,
    pub orders: Vec<WorkOrder>,
    #[serde(default)]
    pub workflow: Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkOrder {
    pub work_order_id: String,
    pub position: i64,
    pub task_id: String,
    pub owner: String,
    pub outcome: String,
    pub scope: String,
    pub acceptance: String,
    pub depends_on: Vec<String>,
    pub pending_dependencies: Vec<String>,
    pub blockers: Vec<String>,
    pub status: WorkStatus,
    pub evidence: Option<String>,
    pub assigned_by: Option<String>,
    pub submission_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkStatus {
    Accepted,
    NeedsReview,
    Locked,
    Ready,
}

impl WorkStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Accepted => "ACCEPTED",
            Self::NeedsReview => "NEEDS_REVIEW",
            Self::Locked => "LOCKED",
            Self::Ready => "READY",
        }
    }
}

pub(super) fn initialize(db: &mut Connection) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS work_orders (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            project_name TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
            task_id TEXT NOT NULL,
            UNIQUE(project_name, task_id)
         );
         CREATE TABLE IF NOT EXISTS work_order_versions (
            order_id INTEGER NOT NULL REFERENCES work_orders(id) ON DELETE CASCADE,
            revision INTEGER NOT NULL,
            position INTEGER NOT NULL,
            task_json TEXT NOT NULL,
            evidence TEXT,
            PRIMARY KEY(order_id, revision)
         );
         CREATE INDEX IF NOT EXISTS idx_plan_receipts ON submissions(project_name, request_id);",
    )?;
    // An older binary can accept tasks without incrementing the revision.
    // Reconcile its current PLAN on startup, never replay dispatch or wakeups.
    {
        let mut plans = tx.prepare("SELECT project_name, plan FROM project_plans")?;
        let mut rows = plans.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let Ok(plan) = serde_json::from_str::<Plan>(&row.get::<_, String>(1)?) else {
                // The existing PLAN reader reports invalid_stored_plan for this
                // project. Keep the mailbox and other projects available.
                eprintln!("skipping invalid stored PLAN for {name}");
                continue;
            };
            plan.record_revision(&tx, &name)?;
        }
    }
    tx.commit()
}

impl Plan {
    pub(super) fn record_revision(
        &self,
        tx: &rusqlite::Transaction<'_>,
        project: &str,
    ) -> rusqlite::Result<()> {
        let mut identity = tx.prepare_cached(
            "INSERT INTO work_orders(project_name,task_id)
             SELECT ?1,?2 WHERE NOT EXISTS (
                SELECT 1 FROM work_orders WHERE project_name=?1 AND task_id=?2
             )",
        )?;
        let mut version = tx.prepare_cached(
            "INSERT INTO work_order_versions(order_id,revision,position,task_json,evidence)
             SELECT id,?1,?2,?3,?4 FROM work_orders WHERE project_name=?5 AND task_id=?6
             ON CONFLICT(order_id,revision) DO UPDATE SET evidence=excluded.evidence
             WHERE work_order_versions.evidence IS NOT excluded.evidence",
        )?;
        for (index, task) in self.tasks.iter().enumerate() {
            identity.execute(params![project, task.id])?;
            version.execute(params![
                self.revision,
                index as i64 + 1,
                json!(task).to_string(),
                self.accepted.get(&task.id),
                project,
                task.id
            ])?;
        }
        Ok(())
    }
}

impl Task {
    pub(super) fn assignment(&self, project: &ProjectRecord, revision: i64) -> (String, Value) {
        let key = json!([project.name, project.created_ms, revision, self.id]);
        (
            format!("plan-{}", sha256_hex(&key.to_string())),
            json!({"kind":"project_assignment","revision":revision,"task":self}),
        )
    }
}

impl Store {
    // Only project_assign can emit this exact payload into a managed project.
    // A successor Leader may review the original receipt, without impersonating
    // its sender or changing the recipient's acknowledgement.
    pub(super) fn plan_receipt(
        &self,
        project: &str,
        owner: &str,
        key: &str,
        assignment: &Value,
    ) -> Result<Option<(i64, String)>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT id,sender FROM submissions
             WHERE project_name=? AND request_id=? AND destination=? AND payload=?
             AND sender!='0' AND reply_to IS NULL ORDER BY id LIMIT 1",
            )?
            .query_row(params![project, key, owner, assignment.to_string()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
    }

    pub(super) fn work_queue(&self, name: &str, owner: Option<&str>) -> Result<Value> {
        validate_project_name(name)?;
        let project = Self::query_project(&self.db, name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let plan = self.load_plan(name)?;
        let mut blockers = Vec::new();
        if project.status != "active" {
            blockers.push(format!("project_{}", project.status));
        }
        if project.leader_id.is_none() {
            blockers.push("missing_leader".to_owned());
        } else if Self::is_project_leader_degraded(&self.db, name)? {
            blockers.push("leader_degraded".to_owned());
        }
        let members: BTreeSet<_> = project
            .members
            .iter()
            .filter(|m| !m.is_leader)
            .map(|m| m.agent_id.as_str())
            .collect();
        let mut stmt = self.db.prepare(
            "SELECT w.id, v.position, v.task_json, v.evidence
             FROM work_orders w JOIN work_order_versions v ON v.order_id=w.id
             WHERE w.project_name=? AND v.revision=? ORDER BY v.position",
        )?;
        let mut rows = stmt.query(params![name, plan.revision])?;
        let mut orders = Vec::new();
        while let Some(row) = rows.next()? {
            let task: Task = serde_json::from_str(&row.get::<_, String>(2)?)
                .map_err(|_| Error::Request("invalid_stored_task".into()))?;
            if owner.is_some_and(|id| id != task.owner) {
                continue;
            }
            let evidence: Option<String> = row.get(3)?;
            let (key, assignment) = task.assignment(&project, plan.revision);
            let receipt = self.plan_receipt(name, &task.owner, &key, &assignment)?;
            let pending_dependencies: Vec<_> = task
                .depends_on
                .iter()
                .filter(|id| !plan.accepted.contains_key(*id))
                .cloned()
                .collect();
            let mut reasons = Vec::new();
            if evidence.is_none() {
                reasons.clone_from(&blockers);
                if !members.contains(task.owner.as_str()) {
                    reasons.push("owner_not_member".into());
                }
                if !pending_dependencies.is_empty() {
                    reasons.push("dependencies_pending".into());
                }
            }
            let mut delivery = None;
            if let Some((dispatch, _)) = &receipt {
                use super::plan::delivery::{status, Status};
                match status(&self.db, *dispatch)? {
                    Status::Submitted(value) => delivery = Some(value),
                    Status::Legacy if evidence.is_none() => {
                        reasons.push("confirm_assignment".into())
                    }
                    Status::Stale if evidence.is_none() => reasons.push("revise_assignment".into()),
                    Status::Awaiting if evidence.is_none() => {
                        reasons.push("awaiting_delivery".into())
                    }
                    _ => {}
                }
            }
            let status = if evidence.is_some() {
                WorkStatus::Accepted
            } else if delivery.is_some() {
                WorkStatus::NeedsReview
            } else if reasons.is_empty() {
                WorkStatus::Ready
            } else {
                WorkStatus::Locked
            };
            let (submission_id, assigned_by) = receipt.unzip();
            orders.push(WorkOrder {
                work_order_id: format!("WO-{}", row.get::<_, i64>(0)?),
                position: row.get(1)?,
                task_id: task.id,
                owner: task.owner,
                outcome: task.outcome,
                scope: task.scope,
                acceptance: task.acceptance,
                depends_on: task.depends_on,
                pending_dependencies,
                blockers: reasons,
                status,
                evidence,
                assigned_by,
                submission_id,
                delivery,
            });
        }
        let workflow =
            super::work::Board::load(&self.db, &project)?.view(&project, owner.unwrap_or("0"));
        Ok(json!(WorkQueue {
            workflow,
            project_name: name.to_owned(),
            revision: plan.revision,
            orders
        }))
    }
}
