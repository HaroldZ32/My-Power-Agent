//! Durable work orders. All decisions run on the mailbox actor.
//! The caller identity is supplied by the transport, never taken from JSON.
use super::*;
pub mod action;
pub(super) mod address;
mod admission;
pub(super) mod assignment;
pub(super) mod availability;
mod checkpoint;
mod composition;
pub(super) mod continuation;
mod delivery;
pub(super) mod direct;
mod effective_waits;
mod environment;
mod execution_scope;
pub(in crate::store) mod grants;
pub(super) mod groups;
pub(super) mod interaction;
mod liveness;
mod meetings;
pub(in crate::store) mod migration;
mod models;
pub(super) mod personal;
mod planning;
pub use personal::catalog::{
    is_personal_chat_tool, is_personal_plan_tool, personal_chat_tools, ActorScope,
    ExcludedSurfaceSpec, HomeRoute, UserActionSpec, EXCLUDED_NON_USER0_SURFACES,
    USER0_WORK_TX_ACTIONS, USER_ACTION_CATALOG,
};
mod workspace;
pub(super) use meetings::{initialize as initialize_meetings, prepare_meeting_deletion};
pub(super) mod roles;
pub(super) use environment::initialize_environments;
pub(super) use models::initialize_models;
mod history;
mod promotion;
mod protocol;
mod questions;
pub(super) mod replay;
mod resident;
mod retries;
mod revision;
pub(super) use resident::initialize_resident_inbox;
mod resolution;
pub(super) use composition::initialize_compositions;
pub(super) use delivery::plan::initialize_delivery_plans;
pub(super) use delivery::{initialize_deliveries, prepare_delivery_deletion};
pub(super) use promotion::initialize_versions;
pub(super) use resolution::initialize_resolutions;
mod director;
pub(crate) use director::authority::in_term as active_manager_term;
pub(super) use director::coordination::initialize as initialize_manager_reviews;
pub(super) use director::coordination::priority::initialize as initialize_cross_priority;
mod inspection;
mod issuance;
mod issue;
mod knowledge;
mod leadership;
pub(super) use knowledge::flush_index;
mod relation;
use relation::evidence::joint::access::member as joint_member;
mod runs;
mod scope;
mod text_acceptance;
pub(super) use runs::initialize_runs;
mod secretary;
pub(in crate::store) mod shortages;
mod snapshots;
pub(super) use secretary::briefing::initialize as initialize_briefing;
pub(super) use secretary::briefing::presence::initialize as initialize_presence;
pub(super) use secretary::{
    initialize_delegation, initialize_drafts, initialize_followups, initialize_overview,
    initialize_proposals, initialize_secretary, initialize_secretary_goals, initialize_staffing,
    secretary_id,
};
pub(crate) use snapshots::record as snapshot_record;
pub(super) use snapshots::{
    initialize_baselines, initialize_migrations, initialize_snapshots, migration_pending,
};

#[derive(Debug, Clone)]
pub enum WorkCommand {
    // Constructed only by the local admin comparison. Neither WorkCommand::User
    // nor a Run or an MCP tool may request this internal list of read plans.
    #[non_exhaustive]
    JointAuthorization {
        project: String,
        request: Value,
    },
    #[non_exhaustive]
    JointMember {
        run: String,
        actor: String,
        observed: Option<Value>,
    },
    DirectRun {
        run: String,
        actor: String,
        op: String,
        request: Value,
    },
    DirectStarted {
        run: String,
        group: u32,
    },
    DirectStopped {
        run: String,
    },
    DirectFinish {
        run: String,
        result: Value,
    },
    Direct {
        request: Value,
    },
    Contacts {
        request: Value,
    },
    RoleModels {
        request: Value,
        installed: Vec<&'static str>,
    },
    RoleObserved {
        project: Option<String>,
        owner: String,
        version: Option<i64>,
        appointment: Option<Value>,
        session: String,
        report: crate::orchestrator::environment::SessionReport,
    },
    ResidentLaunchFailed {
        project: String,
        owner: String,
        nonce_hash: String,
        session: String,
        report: crate::orchestrator::environment::SessionReport,
    },
    RoleLaunch {
        project: Option<String>,
        owner: String,
        version: Option<i64>,
    },
    RoleResult {
        instance: String,
        key: String,
        agent: String,
        status: String,
        reason: Option<String>,
        observation: crate::orchestrator::ResidentObservation,
    },
    CheckedRuntime {
        project: String,
        request: Value,
        installed: Vec<&'static str>,
    },
    Models {
        request: Value,
    },
    Pause(Box<crate::storage::maintenance::Pause>),
    Snapshot(Box<crate::snapshot::Ledger>),
    Secretary {
        request: Value,
    },
    Conversation {
        request: Value,
        device: Option<String>,
    },
    CheckResident {
        agent: String,
        project: String,
    },
    ResidentPublication {
        published: bool,
        project: String,
        job: Box<Value>,
        base: String,
        commit: String,
    },
    ResidentScope {
        agent: String,
        project: String,
    },
    ResidentPending {
        agent: String,
        project: String,
    },
    // Only Run and order IDs cross back to the mailbox during automatic recall.
    RecallWork {
        run: String,
        candidates: Vec<(String, String)>,
    },
    // Internal lookup only. The memory directory key never comes from a client.
    WorkMemory {
        project: String,
        instance: String,
        agent: String,
        runs: Vec<(String, String)>,
    },
    Director {
        request: Value,
        generated: Option<Value>,
        device: Option<String>,
    },

    User {
        project: String,
        request: Value,
    },
    FinalizeWork {
        run: String,
        capture: bool,
    },
    CaptureNext,
    CaptureFinish {
        run: String,
        attempt: i64,
        outcome: String,
    },
    Interact {
        run: String,
        actor: String,
        request: Value,
        observed: Value,
    },
    InteractionDecision {
        run: String,
    },
    InspectCandidate {
        run: String,
        actor: String,
        order: Option<String>,
        direct: bool,
        opened: Option<Value>,
    },
    Knowledge {
        run: String,
        actor: String,
        request: Value,
    },
    MeetingDeadline,
    RetryDeadline,
    MeetingExpire,
    Next,
    Schedule {
        installed: Vec<&'static str>,
        deferred: Vec<String>,
        reserved: Option<String>,
        git_input: Option<Value>,
    },
    ObserveRun {
        run: String,
        update: crate::orchestrator::environment::RunUpdate,
    },
    Stage {
        run: String,
        result: Value,
    },
    Finish {
        run: String,
    },
    Recover,
    LocalReceipts {
        after: i64,
        through: Option<i64>,
    },
    Active {
        run: String,
    },
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Board {
    #[serde(default)]
    priority: i64,
    pub(super) version: u64,
    automatic: bool,
    #[serde(skip)]
    dispatch: admission::Gate,
    #[serde(skip)]
    meeting_wake: BTreeSet<String>,
    enabled: bool,
    leader: Option<String>,
    seats: BTreeMap<String, Seat>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    appointments: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    assignments: BTreeMap<String, workspace::Assignment>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    required_inputs: BTreeMap<String, relation::required::Input>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_runtimes: BTreeMap<String, Seat>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_after: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    preferences: BTreeMap<String, BTreeMap<String, Seat>>,
    #[serde(skip)]
    runtime_errors: BTreeMap<String, String>,
    #[serde(skip)]
    legacy_owners: BTreeMap<String, (String, i64)>,
    orders: Vec<Order>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Seat {
    harness: String,
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(flatten)]
    profile: Option<models::Binding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_ref: Option<crate::orchestrator::sources::SourceRef>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Order {
    id: String,
    issuer: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    planning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reconciliation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merged_into: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    read_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    bound_to_policy: bool,
    owner: String,
    #[serde(skip)]
    owner_verified: bool,
    parent: Option<String>,
    outcome: String,
    scope: String,
    acceptance: String,
    depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    meeting_waits: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    staffing_waits: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staffing_result: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    decisions: Vec<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    meeting_first: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    meeting_after: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    meeting_decision: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    meeting_proposal: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    meeting_review: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    require_independent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    feedback: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git_check: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    prior_authors: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_baseline: Option<String>,
    // Writer 63 could leave a definitely-unsent Run with no input key.
    // Keep the pre-edit requirement so a later return to it is recognizable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial_requirement: Option<String>,
    hold: bool,
    approval: bool,
    state: String,
    note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    question_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    questions: Vec<questions::Question>,
    result: Option<String>,
    commit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    write_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dispatch_scope: Option<execution_scope::Bound>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    scope_request: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    integration: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resolution: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    integration_check: Option<Value>,
    #[serde(skip)]
    snapshot_blockers: Vec<String>,
    version: u64,
    run: Option<String>,
    #[serde(default)]
    pending: bool,
    #[serde(default)]
    delivery_run: Option<String>,
    // Handover changes the order version without a new submission,
    // failure or unknown receipt. A new execution clears this binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    report_version: Option<u64>,
    #[serde(default)]
    handover: Option<Value>,
    #[serde(default)]
    issues: BTreeSet<String>,
    #[serde(default)]
    issue_wait: bool,
    #[serde(default)]
    verifying: Option<Value>,
    #[serde(default)]
    observed: Value,
    #[serde(skip)]
    verification_blocked: bool,
}

impl Order {
    fn implementation_assignment(&self) -> bool {
        self.dispatch_scope.is_some() && self.parent.is_none() && !self.read_only
    }

    pub(in crate::store::work) fn has_bound_verifier(&self) -> bool {
        self.git_check.is_some() || self.integration_check.is_some()
    }

    fn resuming_scope(&self) -> bool {
        self.scope_request["status"] == "approved" && self.scope_request["resumed"].is_null()
    }

    fn capture_report_version(&mut self) {
        if matches!(self.state.as_str(), "SUBMITTED" | "FAILED")
            || (self.state == "WAITING" && self.reconciliation.is_some())
        {
            self.report_version.get_or_insert(self.version);
        } else {
            self.report_version = None;
        }
    }

    fn owned_by(&self, actor: &str) -> bool {
        self.owner_verified && self.owner == actor
    }
}

// Run only when opening a live mailbox. Each reconciliation must tolerate
// a restart, including a failed launch before the first request.
pub(super) fn reconcile_online(db: &mut Connection) -> rusqlite::Result<()> {
    meetings::migrate(db)
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    director::initialize(db)?;
    knowledge::initialize(db)?;
    relation::initialize(db)?;
    issue::initialize(db)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS work_boards(
            project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,
            body TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS work_log(
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
            actor TEXT NOT NULL, request_id TEXT NOT NULL, request TEXT NOT NULL,
            response TEXT NOT NULL, created_ms INTEGER NOT NULL,
            UNIQUE(project,actor,request_id));
         CREATE TABLE IF NOT EXISTS work_runs(
            id TEXT PRIMARY KEY, project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
            owner TEXT NOT NULL, order_id TEXT NOT NULL, started_ms INTEGER NOT NULL,
            result TEXT, ended_ms INTEGER);
         CREATE UNIQUE INDEX IF NOT EXISTS work_active ON work_runs(owner) WHERE ended_ms IS NULL;
         CREATE INDEX IF NOT EXISTS work_history ON work_log(project,seq);
         CREATE INDEX IF NOT EXISTS work_rotation ON work_runs(owner,project,started_ms);
         CREATE INDEX IF NOT EXISTS work_order_attempts ON work_runs(project,order_id);
         CREATE TRIGGER IF NOT EXISTS preserve_issue_locks BEFORE UPDATE ON work_boards
         WHEN EXISTS(SELECT 1 FROM json_each(old.body,'$.orders') o, json_each(o.value,'$.issues') i
             JOIN project_issues v ON v.id=i.value
             WHERE json_extract(v.body,'$.state') NOT IN ('RESOLVED','RISK_ACCEPTED')
             AND NOT EXISTS(SELECT 1 FROM json_each(new.body,'$.orders') n,json_each(n.value,'$.issues') j
                 WHERE json_extract(n.value,'$.id')=json_extract(o.value,'$.id') AND j.value=i.value))
         BEGIN SELECT RAISE(ABORT,'unresolved_issue_lock'); END;",
    )
}

/// Unicode scalar values, matching the JSON Schema limit on a work report.
pub const WORK_EVIDENCE_CHARS: usize = 4096;

fn work_evidence(r: &Value) -> Result<&str> {
    let Some(value) = r["evidence"].as_str() else {
        return invalid("invalid_evidence");
    };
    if value.len() > WORK_EVIDENCE_CHARS && value.chars().nth(WORK_EVIDENCE_CHARS).is_some() {
        return invalid("evidence_too_long");
    }
    if value.trim().is_empty() || value.contains('\0') {
        return invalid("invalid_evidence");
    }
    Ok(value)
}

fn field<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= 4096 && !v.contains('\0'))
        .ok_or_else(|| Error::Request(format!("invalid_{k}")))
}
fn flag(r: &Value, k: &str) -> Result<bool> {
    match r.get(k) {
        None => Ok(false),
        Some(Value::Bool(v)) => Ok(*v),
        _ => invalid("invalid_flag"),
    }
}
fn decode<T: serde::de::DeserializeOwned>(text: String) -> Result<T> {
    serde_json::from_str(&text).map_err(|_| Error::Request("invalid_work_record".into()))
}

fn mailbox_state(db: &Connection) -> Option<&Path> {
    db.path().and_then(|p| Path::new(p).parent())
}

impl Board {
    pub(super) fn load(db: &Connection, project: &ProjectRecord) -> Result<Self> {
        Self::load_with_hosts(db, project, None)
    }

    // A review can have fresher discovery than the last scheduling pass.
    // Use it for this board only, without publishing it to other readers.
    fn load_with_hosts(
        db: &Connection,
        project: &ProjectRecord,
        installed: Option<&[&str]>,
    ) -> Result<Self> {
        let mut board: Self = db
            .query_row(
                "SELECT body FROM work_boards WHERE project=?",
                [&project.name],
                |r| r.get(0),
            )
            .optional()?
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        board.dispatch = admission::Gate::load(db, &project.name, &board)?;
        board.hydrate_blockers(db, project, mailbox_state(db), installed)?;
        execution_scope::hydrate(db, project, &mut board)?;
        Ok(board)
    }

    // The live board and the read-only upgrade preview share these checks.
    // Their dispatch gates differ until the legacy intents have been migrated.
    fn hydrate_blockers(
        &mut self,
        db: &Connection,
        project: &ProjectRecord,
        state: Option<&Path>,
        installed: Option<&[&str]>,
    ) -> Result<()> {
        if !self.enabled {
            self.leader = project.leader_id.clone();
            self.seats = project
                .members
                .iter()
                .map(|m| {
                    (
                        m.agent_id.clone(),
                        Seat::native(&m.harness, m.model.clone()),
                    )
                })
                .collect();
        }
        self.hydrate_runtimes(db, &project.name, state, installed)?;
        self.hydrate_orders(db, &project.name, project.snapshot_id.as_deref())?;
        Self::verify_stored_owners(db, std::iter::once(&mut *self))?;
        self.hydrate_inputs(db, &project.name)
    }

    // Derived blockers are deliberately absent from the serialized board.
    // All readers must use the current appointments and the same checks.
    fn hydrate_orders(&mut self, db: &Connection, project: &str, head: Option<&str>) -> Result<()> {
        self.restore_question_intent(db, project)?;
        for o in &mut self.orders {
            // Bind results from older boards before the first mutation.
            o.capture_report_version();
            o.reconcile_question(true);
            if o.verifying.is_some() && !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED") {
                o.verification_blocked = issue::verification(db, project, o)?.is_none();
            }
            if o.parent.is_none()
                && o.merged_into.is_none()
                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
            {
                o.owner = self.leader.clone().unwrap_or_default();
            }
        }
        if let Some(head) = head {
            runs::hydrate(db, project, head, self)?;
        }
        self.hydrate_legacy_owners(db, project)
    }

    pub(super) fn on_status(
        db: &rusqlite::Transaction<'_>,
        p: &ProjectRecord,
    ) -> Result<Vec<StoreEvent>> {
        let mut pending = ControlOutcome::plain(Value::Null);
        if p.status == "active" {
            secretary::api_dispatch::advance(db, &mut pending)?;
        }
        let mut board = Self::load(db, p)?;
        if board.orders.is_empty() && !board.enabled {
            return Ok(pending.events);
        }
        if matches!(p.status.as_str(), "aborted" | "deleted") {
            delivery::invalidate(db, p, None)?;
            board.automatic = false;
            for order in &mut board.orders {
                if order.run.is_none()
                    && order.merged_into.is_none()
                    && !matches!(order.state.as_str(), "ACCEPTED" | "CANCELLED")
                {
                    order.state = "CANCELLED".into();
                    order.version += 1;
                }
            }
        }
        board.version += 1;
        board.save(db, &p.name)?;
        // Leadership changes may reopen an active round with a new roster.
        // Keep every notice pending until the outer status transaction commits.
        pending.events.extend(
            board
                .meeting_wake
                .into_iter()
                .map(|id| Self::inbox_event(p, id)),
        );
        Ok(pending.events)
    }

    fn inbox_event(p: &ProjectRecord, id: String) -> StoreEvent {
        StoreEvent {
            project_name: p.name.clone(),
            agent_id: Some(id),
            kind: "work_inbox".into(),
            payload: json!({}),
        }
    }

    fn save(&mut self, db: &Connection, project: &str) -> Result<()> {
        self.reconcile_waits(db, project)?;
        self.save_reconciled(db, project)
    }

    // A retired member referral can wake a waiting root. Resolve changes to
    // the waits before settling an attempt or describing its final state.
    fn reconcile_waits(&mut self, db: &Connection, project: &str) -> Result<()> {
        if self.orders.iter().any(|o| !o.meeting_waits.is_empty()) {
            let p = Store::query_project(db, project)?
                .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
            meetings::reconcile(db, &p, self)?;
        }
        if self.orders.iter().any(|o| !o.staffing_waits.is_empty()) {
            shortages::reconcile(db, project, self)?;
        }
        self.dispatch.save(db, project)?;
        personal::reports::members::retire(db, project, self)
    }

    fn save_reconciled(&mut self, db: &Connection, project: &str) -> Result<()> {
        if effective_waits::enabled() && effective_waits::board_cycle(db, project, self)? {
            return conflict("circular_wait");
        }
        for o in &mut self.orders {
            o.capture_report_version();
        }
        self.reconcile_questions(db, project)?;
        self.record_assignments(db)?;
        self.retire_changed_inputs();
        resident::sync(db, project, self)?;
        if !self.enabled && !self.orders.is_empty() {
            self.meeting_wake = meetings::resident::sync(db, project, self)?;
        }
        secretary::board_changes(db, project, self)?;
        db.execute("INSERT INTO work_boards VALUES(?,?) ON CONFLICT(project) DO UPDATE SET body=excluded.body",
            params![project,json!(self).to_string()])?;
        Ok(())
    }

    fn index(&self, id: &str) -> Result<usize> {
        self.orders
            .iter()
            .position(|o| o.id == id)
            .ok_or_else(|| Error::NotFound("unknown_work_order".into()))
    }
    fn leader(&self, actor: &str) -> bool {
        self.leader.as_deref() == Some(actor)
    }
    fn blockers(&self, o: &Order, project: &ProjectRecord) -> Vec<String> {
        self.blockers_for_status(o, &project.status)
    }
    // The on-demand scheduler can compose dependencies itself. A resident
    // inbox still requires a ready snapshot, and every other lock still wins.
    fn dispatch_blocker(&self, o: &Order, project: &ProjectRecord) -> Option<String> {
        self.blockers(o, project)
            .into_iter()
            .find(|reason| !self.enabled || reason != "requires_integration")
    }
    fn blockers_for_status(&self, o: &Order, status: &str) -> Vec<String> {
        let mut b: Vec<_> = o.issues.iter().map(|id| format!("issue:{id}")).collect();
        b.extend(o.meeting_waits.iter().map(|id| format!("meeting:{id}")));
        b.extend(o.staffing_waits.iter().map(|id| format!("staffing:{id}")));
        if o.verification_blocked {
            b.push("verification_requires_coordination".into());
        }
        if self.input_blocked(o) {
            b.push(relation::required::BLOCKED.into());
        }
        if status != "active" {
            b.push(format!("project_{status}"));
        }
        if let Some(reason) = self.runtime_errors.get(&o.owner) {
            b.push(reason.clone());
        }
        if self.leader.is_none() {
            b.push("missing_leader".into());
        }
        let unassigned = o.parent.is_none() && self.leader.is_none() && o.owner.is_empty();
        if self.needs_transfer(o) {
            b.push("needs_reassignment".into());
        } else if !unassigned
            && (!o.owner_verified
                || !self.seats.contains_key(&o.owner)
                || (o.parent.is_some() && self.leader(&o.owner)))
        {
            b.push("invalid_owner".into());
        }
        if o.parent.as_deref().is_some_and(|pid| {
            self.orders.iter().any(|root| {
                root.id == pid
                    && (root.meeting_first
                        || root.hold
                        || root.approval
                        || root.state == "DRAFT"
                        || root.reconciliation.is_some())
            })
        }) {
            b.push("parent_locked".into());
        }
        if o.hold {
            b.push("manual".into());
        }
        if o.approval {
            b.push("approval".into());
        }
        for id in &o.depends_on {
            if !self
                .orders
                .iter()
                .any(|d| &d.id == id && d.state == "ACCEPTED")
            {
                b.push(format!("dependency:{id}"));
            }
        }
        if o.parent.is_some()
            && !o.write_paths.is_empty()
            && self.orders.iter().any(|a| {
                a.id != o.id
                    && a.state == "RUNNING"
                    && a.parent.is_some()
                    && (a
                        .write_paths
                        .iter()
                        .any(|path| crate::snapshot::includes(&o.write_paths, path))
                        || o.write_paths
                            .iter()
                            .any(|path| crate::snapshot::includes(&a.write_paths, path)))
            })
        {
            b.push("write_conflict".into());
        }
        b.extend(o.snapshot_blockers.clone());
        b
    }
    // Resident Captains need a hint only when something becomes actionable.
    // The hint carries no task or authority. The recipient must read the board.
    fn resident_targets(&self, p: &ProjectRecord) -> BTreeMap<String, String> {
        let mut targets = BTreeMap::new();
        if self.enabled || p.status != "active" {
            return targets;
        }
        for o in &self.orders {
            if self.dispatch.reason(o).is_some() {
                continue;
            }
            if o.state == "READY" && self.blockers(o, p).is_empty() {
                targets.insert(o.id.clone(), o.owner.clone());
            } else if o.parent.is_some()
                && matches!(o.state.as_str(), "WAITING" | "SUBMITTED" | "FAILED")
            {
                if let Some(leader) = &self.leader {
                    targets.insert(o.id.clone(), leader.clone());
                }
            }
        }
        targets
    }

    fn notify(
        &self,
        p: &ProjectRecord,
        before: BTreeMap<String, String>,
        result: Value,
    ) -> ControlOutcome {
        let mut out = changed(&p.name, result);
        let targets: BTreeSet<_> = self
            .resident_targets(p)
            .into_iter()
            .filter(|(id, owner)| before.get(id) != Some(owner))
            .map(|(_, owner)| owner)
            .chain(self.meeting_wake.iter().cloned())
            .collect();
        out.events
            .extend(targets.into_iter().map(|id| Self::inbox_event(p, id)));
        out
    }

    // A console mention is scoped to the board snapshot, immutable person,
    // displayed profile and appointment. No identity or roster goes to a model.
    fn member_ref(&self, uid: &str, id: &str, identity: &str, revision: i64) -> Option<Value> {
        if !self.enabled || !self.seats.contains_key(id) {
            return None;
        }
        let appointment = self.appointments.get(id)?;
        let proof = sha256_hex(
            &json!([uid, self.version, id, identity, revision, appointment]).to_string(),
        );
        Some(json!({"agent_id":id,"member_ref":proof}))
    }

    fn user_view(
        &self,
        db: &Connection,
        p: &ProjectRecord,
        include_mentions: bool,
    ) -> Result<Value> {
        let mut view = self.view(p, "0");
        let mut stmt=db.prepare("SELECT id,order_id,owner,started_ms,result IS NOT NULL FROM work_runs WHERE project=? AND ended_ms IS NULL")?;
        let runs = stmt
            .query_map([&p.name], |r| {
                Ok(json!({
                    "id":r.get::<_,String>(0)?,"order_id":r.get::<_,String>(1)?,
                    "owner":r.get::<_,String>(2)?,"started_ms":r.get::<_,i64>(3)?,
                    "closing":r.get::<_,bool>(4)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let scope = knowledge::uid(db, &p.name)?;
        view["instance"] = json!(scope);
        if p.snapshot_id.is_some() {
            view["project_version"] = promotion::head(db, &scope)?;
            view["deliveries"] = delivery::brief(db, &scope)?;
            secretary::followups::annotate(db, &scope, &mut view)?;
            delivery::plan::annotate(db, &scope, view["orders"].as_array_mut().unwrap())?;
        }
        if migration_pending(db, &p.name)? {
            view["migration_paused"] = json!(true);
        }
        if self.enabled {
            view["staffing_needs"] = json!(shortages::list(db, &scope)?);
            view["issues"] = json!(issue::list(db, &scope)?);
            view["relations"] = json!(relation::list(db, &scope)?);
        }
        view["active_runs"] = json!(runs);
        view["runtime_defaults"] = models::defaults_preview(db, &scope)?;
        view["runtime_observations"] = environment::observations(db, p, self)?;
        if self.enabled {
            view["capabilities"] = json!([
                "runtime.batch.v1",
                "models.v1",
                "meetings.v1",
                "staffing.requests.v1",
                "leader.handover.v1",
                "meetings.receipts.v1",
                "order.dispatch.v1"
            ]);
            view["preferences"] = json!(self.preferences);
            view["runtime_errors"] = json!(self.runtime_errors);
        } else if !p.members.is_empty() {
            view["capabilities"] = json!([
                "meetings.v1",
                "meetings.receipts.v1",
                "meetings.resident.v1"
            ]);
            let roles = roles::residents(db, p, &scope)?;
            for field in [
                "seats",
                "preferences",
                "runtime_errors",
                "runtime_observations",
                "sub_models",
                "sub_efforts",
                "sub_preferences",
            ] {
                view[field] = roles[field].clone();
            }
        }
        if !self.pending_runtimes.is_empty() {
            view["pending_runtimes"] = json!(self.pending_runtimes);
            view["pending_after"] = json!(self.pending_after);
        }
        if let Some(seats) = view["seats"].as_object() {
            let mut names = BTreeMap::new();
            let mut refs = BTreeMap::new();
            let mut stmt = db.prepare_cached(
                "SELECT display_name,identity,revision FROM person_profiles WHERE agent=?",
            )?;
            for id in seats.keys() {
                if let Some((display, identity, revision)) = stmt
                    .query_row([id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    })
                    .optional()?
                {
                    names.insert(id.clone(), display);
                    if include_mentions {
                        if let Some(reference) = self.member_ref(&scope, id, &identity, revision) {
                            refs.insert(id.clone(), reference);
                        }
                    }
                }
            }
            if !refs.is_empty() {
                view["member_refs"] = json!(refs);
            }
            view["display_names"] = json!(names);
        }
        Ok(view)
    }

    // Proposals can leave the admin console and secretary replies are saved
    // for replay. Neither should carry a live owner check or private meetings.
    fn shared_view(&self, db: &Connection, p: &ProjectRecord) -> Result<Value> {
        let mut view = self.user_view(db, p, false)?;
        for order in view["orders"].as_array_mut().unwrap() {
            composition::single_review::redact(order);
            order.as_object_mut().unwrap().remove("owner_verified");
        }
        meetings::hide(view.as_object_mut().unwrap());
        Ok(view)
    }

    pub(super) fn view(&self, p: &ProjectRecord, actor: &str) -> Value {
        let all = actor == "0" || self.leader(actor);
        let orders: Vec<_> = self
            .orders
            .iter()
            .filter(|o| all || o.owned_by(actor))
            .map(|o| {
                let mut value = json!(o);
                value["dispatch_intent"] = json!(self.dispatch.intent(o));
                if let Some(reason) = self.dispatch.reason(o) {
                    value["dispatch_blocker"] = json!(reason);
                }
                if all && self.needs_transfer(o) {
                    value["assignment_required"] = self.transfer_task(o, &o.owner);
                }
                if actor == "0" {
                    value["owner_verified"] = json!(o.owner_verified);
                } else if !o.owned_by(actor) {
                    value.as_object_mut().unwrap().remove("decisions");
                }
                let blockers = if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                    || (o.state == "SUBMITTED"
                        && o.meeting_waits.is_empty()
                        && !self.input_blocked(o))
                {
                    vec![]
                } else {
                    self.blockers(o, p)
                };
                if !blockers.is_empty() && o.state == "READY" {
                    value["state"] = json!("LOCKED");
                }
                value["blockers"] = json!(blockers);
                value
            })
            .collect();
        let mut seats = json!(self.seats);
        if actor != "0" {
            for seat in seats.as_object_mut().unwrap().values_mut() {
                seat.as_object_mut().unwrap().remove("source_ref");
            }
        }
        json!({"project":p.name,"status":p.status,"priority":self.priority,"version":self.version,"enabled":self.enabled,"automatic":self.automatic,"stopped":self.dispatch.paused(),
               "leader":self.leader,"seats":seats,"orders":orders})
    }

    // Agent prompts and tool results carry a bounded page, not a lifetime
    // cap. Page the already authorized view so a cursor cannot reveal a
    // different member's work. A changed board requires a fresh first page.
    fn agent_page(&self, p: &ProjectRecord, actor: &str, request: &Value) -> Result<Value> {
        let mut view = self.view(p, actor);
        let mut orders = std::mem::take(&mut view["orders"]);
        let list = orders.as_array_mut().unwrap();
        let total = list.len();
        if total > 64 {
            list.sort_by_key(|item| {
                matches!(item["state"].as_str(), Some("ACCEPTED" | "CANCELLED"))
            });
        }
        let start = if let Some(cursor) = request.get("after") {
            let Some((v, id)) = cursor.as_str().and_then(|s| s.split_once(':')) else {
                return invalid("invalid_order_cursor");
            };
            if v != self.version.to_string() {
                return conflict("stale_order_cursor");
            }
            list.iter()
                .position(|o| o["id"] == id)
                .ok_or_else(|| Error::Conflict("stale_order_cursor".into()))?
                + 1
        } else {
            0
        };
        let mut size = 0;
        let mut len = 0;
        for o in list.iter().skip(start).take(64) {
            size += o.to_string().len();
            if size > 48 * 1024 && len > 0 {
                break;
            }
            len += 1;
        }
        if start + len < total {
            view["next_after"] = json!(format!(
                "{}:{}",
                self.version,
                field(&list[start + len - 1], "id")?
            ));
        }
        view["total_orders"] = json!(total);
        view["orders"] = Value::Array(list.drain(start..start + len).collect());
        Ok(view)
    }

    fn create(&mut self, actor: &str, r: &Value) -> Result<String> {
        if r.get("technical_meeting").is_some() {
            return invalid("retired_meeting_settings_upgrade_client");
        }
        if ["meeting_decision", "reserve_decision", "meeting_when"]
            .iter()
            .any(|k| r.get(*k).is_some())
            && (actor != "0" || r.get("parent").is_some())
        {
            return invalid("requires_user");
        }
        if r.get("assistant_limit").is_some() {
            return invalid("assistant_limit_retired_upgrade_client");
        }
        if r.get("parent").is_none() {
            protocol::check_create(r)?;
        }
        // An explicit root may wait for a real appointment. Never bind it
        // to the user or to whichever member happens to be available.
        let leader = match &self.leader {
            Some(id) => id.clone(),
            None if self.enabled
                && r.get("parent").is_none()
                && r.get("dispatch_intent").is_some() =>
            {
                String::new()
            }
            None => return conflict("missing_leader"),
        };
        let (owner, parent) = if r.get("parent").is_some() {
            if actor != leader && actor != "0" {
                return invalid("only_leader_can_delegate");
            }
            let pid = field(r, "parent")?;
            let root = &self.orders[self.index(pid)?];
            if root.merged_into.is_some() {
                return conflict("historical_order_merged");
            }
            if root.meeting_first || !root.meeting_waits.is_empty() {
                return conflict("meeting_required");
            }
            if root.parent.is_some()
                || !matches!(root.state.as_str(), "RUNNING" | "WAITING" | "READY")
            {
                return conflict("inactive_parent");
            }
            let owner = field(r, "owner")?;
            if owner == leader || !self.seats.contains_key(owner) {
                return invalid("invalid_member");
            }
            (owner.to_owned(), Some(pid.to_owned()))
        } else {
            if (actor != "0" && !actor.starts_with("manager:")) || r.get("owner").is_some() {
                return invalid("only_user_can_issue_goal");
            }
            (leader, None)
        };
        let deps: Vec<String> =
            serde_json::from_value(r.get("depends_on").cloned().unwrap_or(json!([])))
                .map_err(|_| Error::Request("invalid_dependencies".into()))?;
        let mut ancestors = BTreeSet::new();
        for d in &deps {
            let dep = &self.orders[self.index(d)?];
            if dep.state == "CANCELLED"
                || dep.merged_into.is_some()
                || dep.resolution.is_some()
                || dep.integration_check.is_some()
                || dep.parent != parent
                || !ancestors.insert(d.clone())
            {
                return invalid("invalid_dependencies");
            }
        }
        // Dependencies are immutable and refer only to earlier creations.
        for _ in 0..self.orders.len() {
            let size = ancestors.len();
            for prev in &self.orders {
                if ancestors.contains(&prev.id) {
                    ancestors.extend(prev.depends_on.iter().cloned());
                }
            }
            if ancestors.len() == size {
                break;
            }
        }
        let root = parent
            .as_deref()
            .and_then(|id| self.orders.iter().find(|o| o.id == id));
        if r.get("write_scope").is_some() || r.get("dispatch_scope").is_some() {
            return invalid("invalid_work_scope_fields");
        }
        let mut write_paths = runs::grants(r, root)?;
        if let Some(parent) = root {
            execution_scope::check_plan(parent, &write_paths)?;
        }
        let dispatch_scope = root.and_then(|parent| parent.dispatch_scope.clone());
        let (planning, read_only) = planning::validate_create(r, root, &write_paths)?;
        let bound_to_policy = root.map_or_else(
            || {
                !read_only
                    && self.dispatch.allowed.is_some()
                    && (planning || !write_paths.is_empty())
            },
            // A child without an initial grant can later request paths unless
            // explicitly read-only. Keep the parent's policy binding on all children.
            |parent| parent.bound_to_policy,
        );
        if bound_to_policy && planning && write_paths.is_empty() {
            // A later project expansion cannot retroactively extend a
            // delegation made while the project permission was narrower.
            write_paths = self.dispatch.allowed.clone().unwrap_or_default();
        }
        let scope = planning::details(r, "scope", planning)?;
        if parent.is_some()
            && self.orders.iter().any(|o| {
                o.parent == parent
                    && o.scope == scope
                    && !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED")
                    && !ancestors.contains(&o.id)
            })
        {
            return conflict("unordered_task_scope");
        }
        let id = format!("WO-{}", mint_random_hex(10)?);
        let git_check = self.git_check(r, &owner, parent.as_deref(), &write_paths)?;
        let require_independent = flag(r, "require_independent")?;
        if require_independent && (parent.is_some() || !self.enabled) {
            return invalid("independent_check_requires_managed_goal");
        }
        let meeting_decision = meetings::reservation(r)?.unwrap_or(false);
        let meeting_first = actor == "0" && parent.is_none() && meetings::requested(r)?;
        let meeting_after = r["meeting_when"] == "after_work";
        if parent.is_none() {
            self.dispatch
                .register(&id, r, self.enabled, self.automatic)?;
        } else if r.get("dispatch_intent").is_some() {
            return invalid("child_inherits_dispatch");
        }
        self.orders.push(Order {
            meeting_waits: BTreeSet::new(),
            staffing_waits: BTreeSet::new(),
            staffing_result: None,
            decisions: Vec::new(),
            input_baseline: r
                .get("input_baseline")
                .map(|_| field(r, "input_baseline").map(str::to_owned))
                .transpose()?,
            initial_requirement: None,
            prior_authors: BTreeSet::new(),
            require_independent,
            feedback: vec![],
            git_check,
            meeting_decision,
            meeting_after,
            meeting_proposal: None,
            meeting_review: None,
            meeting_first,
            id: id.clone(),
            owner_verified: !owner.is_empty(),
            owner,
            parent,
            issuer: actor.into(),
            planning,
            reconciliation: None,
            merged_into: None,
            read_only,
            bound_to_policy,
            scope: scope.into(),
            outcome: field(r, "outcome")?.into(),
            acceptance: planning::details(r, "acceptance", planning)?.into(),
            depends_on: deps,
            hold: flag(r, "hold")? || r["dispatch_intent"] == "hold",
            approval: flag(r, "approval")?,
            state: if flag(r, "draft")? || r["dispatch_intent"] == "draft" {
                "DRAFT"
            } else {
                "READY"
            }
            .into(),
            note: String::new(),
            question_id: None,
            questions: vec![],
            result: None,
            commit: None,
            write_paths,
            dispatch_scope,
            scope_request: Value::Null,
            snapshot_id: None,
            snapshot_base: None,
            artifact_id: None,
            integration: None,
            resolution: None,
            integration_check: None,
            snapshot_blockers: vec![],
            version: 1,
            run: None,
            pending: false,
            delivery_run: None,
            report_version: None,
            handover: None,
            issues: BTreeSet::new(),
            issue_wait: false,
            verifying: None,
            observed: Value::Null,
            verification_blocked: false,
        });
        self.assignments.entry(id.clone()).or_default();
        Ok(id)
    }
    // Reopen only the changed delivery and its downstream dependents.
    // Historical submissions remain in work_log, including after rework.
    fn revise(&mut self, index: usize, actor: &str, r: &Value) -> Result<Value> {
        let target = &self.orders[index];
        let id = target.id.clone();
        let mut affected = BTreeSet::from([id.clone()]);
        if target.state == "CANCELLED" {
            return conflict("closed_work_order");
        }
        while let Some(o) = self.orders.iter().find(|o| {
            o.state != "CANCELLED"
                && !affected.contains(&o.id)
                && o.depends_on.iter().any(|d| affected.contains(d))
        }) {
            affected.insert(o.id.clone());
        }
        if let Some(parent) = &target.parent {
            let root = &self.orders[self.index(parent)?];
            if matches!(root.state.as_str(), "SUBMITTED" | "ACCEPTED" | "CANCELLED") {
                return conflict("inactive_parent");
            }
        }
        for order in self.orders.iter().filter(|o| {
            affected.contains(&o.id) || o.parent.as_ref().is_some_and(|p| affected.contains(p))
        }) {
            if order.state == "RUNNING" {
                return conflict("active_work_run");
            }
            // Reopening an upstream delivery must not turn an unanswered
            // receipt back into READY or change the work it refers to.
            if order.state != "CANCELLED" && order.reconciliation.is_some() {
                return conflict("work_receipt_requires_reconciliation");
            }
        }
        let target = &mut self.orders[index];
        let prior = meetings::requirement(target);
        if r.get("meeting_first").is_some() || r.get("meeting_when").is_some() {
            if actor != "0" || target.parent.is_some() {
                return invalid("requires_user");
            }
            target.meeting_first = meetings::requested(r)?;
            if r.get("meeting_when").is_some() {
                target.meeting_after = r["meeting_when"] == "after_work";
            }
        }
        target.outcome = field(r, "outcome")?.into();
        target.acceptance = field(r, "acceptance")?.into();
        if r.get("input_baseline").is_some() {
            target.input_baseline = Some(field(r, "input_baseline")?.into());
        }
        if r.get("technical_meeting").is_some() {
            return invalid("retired_meeting_settings_upgrade_client");
        }
        if let Some(reserved) = meetings::reservation(r)? {
            if actor != "0" || target.parent.is_some() {
                return invalid("requires_user");
            }
            target.meeting_decision = reserved;
        }
        if prior != meetings::requirement(target) {
            if target.initial_requirement.is_none() {
                target.initial_requirement = Some(field(&prior, "revision")?.into());
            }
            target.decisions.clear();
        }
        for o in &mut self.orders {
            if affected.contains(&o.id) {
                if o.state != "DRAFT" {
                    o.state = "READY".into();
                }
                o.result = None;
                o.commit = None;
                if o.snapshot_id.is_some() {
                    o.handover = None;
                }
                o.snapshot_id = None;
                o.snapshot_base = None;
                o.artifact_id = None;
                if let Some(group) = &mut o.integration {
                    group["state"] = json!("stale");
                }
                o.note.clear();
                o.scope_request = Value::Null;
                o.version += 1;
            }
        }
        Ok(json!({"id":id,"affected":affected}))
    }

    fn wake_parent(&mut self, parent: &str) {
        if let Some(o) = self.orders.iter_mut().find(|o| {
            o.id == parent
                && o.reconciliation.is_none()
                && matches!(o.state.as_str(), "WAITING" | "RUNNING")
        }) {
            if o.state == "RUNNING" {
                o.pending = true;
            } else if o.parent.is_none() && o.reportable_question().is_some() {
                // A child can release an internal wait. A user decision keeps
                // its original version and receipt until the user answers.
                return;
            } else {
                o.state = "READY".into();
            }
            o.version += 1;
        }
    }

    fn after_action(
        &self,
        db: &Connection,
        p: &ProjectRecord,
        actor: &str,
        r: &Value,
    ) -> Result<()> {
        if r.get("id").is_some()
            && matches!(
                r["action"].as_str(),
                Some("answer" | "reassign" | "start" | "retry" | "revise" | "release")
            )
        {
            let o = &self.orders[self.index(field(r, "id")?)?];
            if o.reconciliation.is_some() {
                return conflict("work_receipt_requires_reconciliation");
            }
        }
        delivery::plan::guard(db, p, r)?;
        if r["action"] == "cancel" && actor == "0" {
            let order = &self.orders[self.index(field(r, "id")?)?];
            if let Some(run) = &order.run {
                // Revoke this attempt now. The worker retains the resource
                // slot until its host has actually stopped and sealed.
                dispatch::end(db, run, "cancelled")?;
                retries::settle(db, run, retries::Outcome::Unknown)?;
            }
        }
        if r["action"] == "accept" {
            issue::review(db, p, &self.orders[self.index(field(r, "id")?)?], actor)?;
        }
        knowledge::after_action(db, p, self, r)
    }

    fn apply(&mut self, p: &ProjectRecord, actor: &str, r: &Value) -> Result<Value> {
        self.apply_reviewed(p, actor, r, None)
    }

    fn apply_reviewed(
        &mut self,
        p: &ProjectRecord,
        actor: &str,
        r: &Value,
        text: Option<text_acceptance::Review>,
    ) -> Result<Value> {
        let op = field(r, "action")?;
        let user = actor == "0";
        if p.status != "active" && !(op == "leave" && user && p.status == "aborted") {
            return conflict("project_not_active");
        }
        if !user && !self.seats.contains_key(actor) {
            return invalid("agent_not_in_project");
        }
        if user {
            match op {
                "enable" => {
                    if !p.members.is_empty()
                        || self.enabled
                        || self.orders.iter().any(|o| o.state == "RUNNING")
                    {
                        return conflict("requires_idle_project_without_residents");
                    }
                    self.enabled = true;
                    return Ok(json!({}));
                }
                "join" | "leave" | "leader" if self.enabled => {
                    let id = field(r, "agent")?;
                    validate_ai_agent_id(id)?;
                    if self.orders.iter().any(|o| o.run.is_some()) {
                        return conflict("active_work_run");
                    }
                    if op == "join" {
                        let harness = field(r, "harness")?;
                        crate::orchestrator::HarnessKind::parse(harness).map_err(Error::Request)?;
                        if !self.seats.contains_key(id) {
                            self.appointments.insert(id.into(), mint_random_hex(12)?);
                        }
                        self.activate(
                            id,
                            Seat::native(harness, r["model"].as_str().map(String::from)),
                        );
                    } else if !self.seats.contains_key(id) {
                        return invalid("agent_not_in_project");
                    } else if op == "leave" {
                        if self.leader(id) {
                            if p.status != "aborted" {
                                return conflict("transfer_leadership_first");
                            }
                            self.leader = None;
                        }
                        self.seats.remove(id);
                        self.appointments.remove(id);
                        for o in &mut self.orders {
                            if o.owner == id {
                                o.decisions.clear();
                            }
                        }
                        self.preferences.remove(id);
                        self.pending_runtimes.remove(id);
                        self.pending_after.remove(id);
                        let mut roots = BTreeSet::new();
                        for o in &self.orders {
                            if o.owner == id
                                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                            {
                                roots.extend(o.parent.clone());
                            }
                        }
                        for root in roots {
                            self.wake_parent(&root);
                        }
                    } else {
                        self.leader = Some(id.into());
                        for o in &mut self.orders {
                            if o.parent.is_none()
                                && o.merged_into.is_none()
                                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED")
                            {
                                if !o.owned_by(id) {
                                    o.decisions.clear();
                                }
                                self.assignments.entry(o.id.clone()).or_default().rebind();
                                o.owner = id.into();
                                o.owner_verified = true;
                                o.version += 1;
                            }
                        }
                        return self.transfer_children(p, id, r);
                    }
                    return Ok(json!({}));
                }
                "priority" if self.enabled => {
                    self.priority = integer(r.get("priority"), 0, 100, "invalid_priority")?;
                    return Ok(json!({}));
                }
                "automatic" => {
                    self.automatic = r["on"]
                        .as_bool()
                        .ok_or_else(|| Error::Request("invalid_flag".into()))?;
                    self.dispatch.project(self.automatic);
                    return Ok(json!({}));
                }
                _ => {}
            }
        }
        if op == "create" {
            if let Some(pid) = r["parent"].as_str() {
                let parent = &self.orders[self.index(pid)?];
                if parent.dispatch_scope.is_some() {
                    if r["parent_version"] != parent.version {
                        return conflict("stale_parent_version");
                    }
                    if r.get("verify_order").is_none() {
                        execution_scope::check_owner(parent, field(r, "owner")?)?;
                    }
                }
                if !self.blockers(parent, p).is_empty() {
                    return conflict("work_order_locked");
                }
            }
            return Ok(json!({"id":self.create(actor,r)?}));
        }
        let id = field(r, "id")?;
        let i = self.index(id)?;
        let o = &self.orders[i];
        if o.merged_into.is_some() {
            return conflict("historical_order_merged");
        }
        let manager = user || (o.parent.is_some() && self.leader(actor));
        let owner = o.owned_by(actor);
        if o.run.is_some() && !(user && op == "cancel") {
            return conflict("active_work_run");
        }
        if matches!(op, "start" | "submit" | "accept") {
            self.require_input(o)?;
        }
        if !o.meeting_waits.is_empty()
            && matches!(
                op,
                "start" | "accept" | "submit" | "answer" | "wait" | "rework" | "publish"
            )
        {
            return conflict("meeting_required");
        }
        if !o.staffing_waits.is_empty() && matches!(op, "start" | "accept" | "answer") {
            return conflict("staffing_required");
        }
        if matches!(op, "publish" | "submit" | "accept" | "start")
            && o.parent.as_ref().is_some_and(|parent| {
                self.orders
                    .iter()
                    .any(|root| root.id == *parent && root.meeting_first)
            })
        {
            return conflict("meeting_required");
        }
        if o.meeting_first && matches!(op, "accept" | "submit") {
            return conflict("meeting_required");
        }
        if !o.issues.is_empty() && matches!(op, "accept" | "answer") {
            return conflict("issue_locked");
        }
        if o.scope_request["status"] == "pending" && !matches!(op, "cancel" | "reassign" | "revise")
        {
            return conflict("scope_decision_required");
        }
        // The Git proof and snapshot composition both bind the verifier.
        // A new owner needs a fresh check against the selected authors.
        if op == "reassign" && o.has_bound_verifier() {
            return conflict("reissue_verification_required");
        }
        if op == "accept"
            && (o.integration.as_ref().is_some_and(|g| g["kind"] == "goal")
                || p.snapshot_id.is_some() && o.implementation_assignment())
        {
            return conflict("integration_verification_required");
        }
        if op == "revise" && manager {
            if o.resolution.is_some() || o.has_bound_verifier() {
                return conflict("revise_integration_source");
            }
            return self.revise(i, actor, r);
        }
        if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
            return conflict("closed_work_order");
        }
        if op == "move" && manager {
            let n = integer(
                r.get("position"),
                1,
                self.orders.len() as i64,
                "invalid_position",
            )? as usize;
            let item = self.orders.remove(i);
            self.orders.insert(n - 1, item);
            return Ok(json!({"id":id}));
        }
        if op == "start"
            && self
                .orders
                .iter()
                .any(|active| active.owned_by(actor) && active.state == "RUNNING")
        {
            return conflict("agent_already_running");
        }
        if op == "start" && self.dispatch.reason(o).is_some() {
            return conflict("work_dispatch_stopped");
        }
        if op == "start" && owner && o.state == "READY" && !self.blockers(o, p).is_empty() {
            return conflict("work_order_locked");
        }
        if op == "submit"
            && o.implementation_assignment()
            && !self.orders.iter().any(|child| {
                child.parent.as_deref() == Some(id)
                    && child.state == "ACCEPTED"
                    && !child.write_paths.is_empty()
            })
        {
            return conflict("implementation_delivery_required");
        }
        if matches!(op, "submit" | "cancel")
            && self.orders.iter().any(|c| {
                c.parent.as_deref() == Some(id)
                    && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
            })
        {
            return conflict("unfinished_children");
        }
        if op == "reassign" && manager && o.parent.is_some() {
            let new_owner = field(r, "owner")?;
            execution_scope::check_owner(o, new_owner)?;
            if !self.seats.contains_key(new_owner) || self.leader(new_owner) {
                return invalid("invalid_member");
            }
        }
        let o = &mut self.orders[i];
        let mut wake = None;
        match op {
            "publish" if manager && o.state == "DRAFT" => o.state = "READY".into(),
            "hold" | "release" if manager && o.state == "READY" => o.hold = op == "hold",
            "approve" if user && o.state == "READY" => o.approval = false,
            "start" if owner && o.state == "READY" => o.state = "RUNNING".into(),
            "submit" if owner && o.state == "RUNNING" => {
                if o.git_check.is_some() && r.get("commit").is_some() {
                    return invalid("verification_is_read_only");
                }
                if let Some(check) = o.integration_check.as_mut().or(o.git_check.as_mut()) {
                    if !r["passed"].is_boolean() {
                        return invalid("verification_result_required");
                    }
                    check["passed"] = r["passed"].clone();
                }
                if o.verifying.is_some() {
                    let v = &r["observed"];
                    field(v, "version")?;
                    field(v, "digest")?;
                    if !v["passed"].is_boolean() {
                        return invalid("verification_result_required");
                    }
                    o.observed =
                        json!({"version":v["version"],"digest":v["digest"],"passed":v["passed"]});
                }
                o.state = if o.issues.is_empty() {
                    "SUBMITTED"
                } else {
                    "READY"
                }
                .into();
                o.result = Some(work_evidence(r)?.into());
                o.commit = match r.get("commit") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(sha))
                        if matches!(sha.len(), 40 | 64)
                            && sha.bytes().all(|b| b.is_ascii_hexdigit()) =>
                    {
                        Some(sha.clone())
                    }
                    _ => return invalid("invalid_commit"),
                };
                wake = o.parent.clone();
            }
            "wait" if owner && o.state == "RUNNING" => {
                // Explicit options (including [] for free text) distinguish
                // a user question from yielding until a child reports back.
                let question = o.parent.is_none() && r.get("options").is_some();
                o.state = if o.pending && !question {
                    "READY"
                } else {
                    "WAITING"
                }
                .into();
                o.pending = false;
                o.note = field(r, "note")?.into();
                wake = o.parent.clone();
            }
            "answer" if user && o.state == "WAITING" && o.meeting_review.is_some() => {
                // This is optional new evidence supplied on the original
                // order. It is not an invitation and cannot cast a vote.
                if r.get("question_id").is_some() || r.get("choices").is_some() {
                    return conflict("stale_child_question");
                }
                let note = field(r, "note")?;
                if note.trim().is_empty() || note == o.note {
                    return invalid("meeting_evidence_required");
                }
                o.meeting_review = None;
                o.note = note.into();
                o.state = "READY".into();
            }
            "answer" if manager && o.state == "WAITING" => {
                o.answer_question(actor, r)?;
                o.meeting_proposal = None;
            }
            "accept" | "rework" if manager && !owner && o.state == "SUBMITTED" => {
                if op == "accept"
                    && o.integration_check
                        .as_ref()
                        .or(o.git_check.as_ref())
                        .is_some_and(|c| c["passed"] != true)
                {
                    return conflict("integration_checks_failed");
                }
                if op == "rework" {
                    o.feedback.push(json!({"note":field(r,"note")?,"by":actor,"at_ms":now_ms(),
                      "delivery_run":o.delivery_run,"version":o.version,"commit":o.commit,"snapshot":o.snapshot_id}));
                    if o.feedback.len() > 12 {
                        o.feedback.remove(0);
                    }
                    if let Some(g) = o.integration.as_mut().filter(|g| g["kind"] == "goal") {
                        g["state"] = json!("stale");
                    }
                    if let Some(check) = o.integration_check.as_mut().or(o.git_check.as_mut()) {
                        check["passed"] = Value::Null;
                    }
                }
                if user {
                    wake = o.parent.clone();
                }
                o.note = if op == "accept" && text.is_some() {
                    String::new()
                } else {
                    field(r, "note")?.into()
                };
                o.state = if op == "accept" { "ACCEPTED" } else { "READY" }.into();
            }
            "retry" if manager && o.state == "FAILED" => o.state = "READY".into(),
            "cancel" if manager => {
                o.state = "CANCELLED".into();
                if user {
                    wake = o.parent.clone();
                }
            }
            "reassign"
                if manager && o.parent.is_some() && (o.state != "RUNNING" || !o.owner_verified) =>
            {
                knowledge::prepare_handover(o);
                if !o.owned_by(field(r, "owner")?) {
                    if o.delivery_run.is_some() || o.snapshot_id.is_some() || o.commit.is_some() {
                        o.prior_authors.insert(o.owner.clone());
                    }
                    o.decisions.clear();
                    o.questions.clear();
                    o.question_id = None;
                    o.feedback.clear();
                    o.note.clear();
                }
                self.assignments.entry(o.id.clone()).or_default().rebind();
                o.scope_request = Value::Null;
                o.owner = field(r, "owner")?.into();
                o.owner_verified = true;
                o.state = "READY".into();
                o.result = None;
                o.commit = None;
            }
            _ => return invalid("forbidden_or_invalid_transition"),
        }
        o.version += 1;
        if user && o.parent.is_none() {
            self.dispatch.release(&o.id, op);
        }
        if op == "wait" {
            o.attach_options(r)?;
        }
        if let Some(parent) = wake {
            self.wake_parent(&parent);
        }
        Ok(json!({"id":id}))
    }

    pub(in crate::store::work) fn cancel_batch(
        &mut self,
        tx: &Connection,
        p: &ProjectRecord,
        actor: &str,
        r: &Value,
    ) -> Result<Value> {
        if actor != "0" {
            return invalid("forbidden_or_invalid_transition");
        }
        if p.status != "active" {
            return conflict("project_not_active");
        }
        models::check_fields(
            r,
            &[
                "action",
                "version",
                "expected_instance",
                "request_id",
                "orders",
            ],
        )?;
        let entries = r["orders"]
            .as_array()
            .ok_or_else(|| Error::Request("missing_orders".into()))?;
        if entries.is_empty() || entries.len() > 64 {
            return invalid("invalid_batch_size");
        }
        let live_runs: BTreeSet<String> = {
            let mut st = tx.prepare(
                "SELECT DISTINCT order_id FROM work_runs WHERE project=?1 AND ended_ms IS NULL",
            )?;
            let rows = st.query_map([&p.name], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
        };

        let mut seen = BTreeSet::new();
        let mut initial_snapshots = BTreeMap::new();
        let mut children_first = Vec::new();
        let mut roots_after = Vec::new();
        for item in entries {
            models::check_fields(item, &["id", "version"])?;
            let oid = field(item, "id")?;
            let expected_ver = item["version"]
                .as_u64()
                .ok_or_else(|| Error::Request("missing_order_version".into()))?;
            if !seen.insert(oid.to_owned()) {
                return invalid("duplicate_order_id");
            }
            let idx = self.index(oid)?;
            let o = &self.orders[idx];
            if o.version != expected_ver {
                return conflict("stale_work_version");
            }
            if matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED") {
                return conflict("closed_work_order");
            }
            if live_runs.contains(oid) && o.run.is_none() {
                return conflict("active_work_run");
            }
            initial_snapshots.insert(oid.to_owned(), (o.state.clone(), o.version));
            if o.parent.is_some() {
                children_first.push((idx, oid.to_owned()));
            } else {
                roots_after.push((idx, oid.to_owned()));
            }
        }
        // Sort each tier by stable board index so queue order is preserved.
        children_first.sort_by_key(|(idx, _)| *idx);
        roots_after.sort_by_key(|(idx, _)| *idx);

        // Verify parent-child closure: any root target with open children must include
        // all of its open children in the same atomic batch.
        for (_, root_id) in &roots_after {
            let has_external_open_child = self.orders.iter().any(|c| {
                c.parent.as_deref() == Some(root_id.as_str())
                    && !matches!(c.state.as_str(), "ACCEPTED" | "CANCELLED")
                    && !seen.contains(c.id.as_str())
            });
            if has_external_open_child {
                return conflict("unfinished_children");
            }
        }

        let ordered_ids: Vec<String> = children_first
            .into_iter()
            .chain(roots_after)
            .map(|(_, oid)| oid)
            .collect();

        let board_snapshot = self.clone();
        tx.execute_batch("SAVEPOINT cancel_batch")?;
        let batch_outcome = (|| -> Result<Vec<Value>> {
            let mut cancelled = Vec::with_capacity(ordered_ids.len());
            for oid in &ordered_ids {
                let idx = self.index(oid)?;
                let (before_state, before_ver) = initial_snapshots
                    .get(oid)
                    .cloned()
                    .unwrap_or_else(|| (self.orders[idx].state.clone(), self.orders[idx].version));
                let order_kind = if self.orders[idx].parent.is_some() {
                    "subtask"
                } else {
                    "goal"
                };
                let op_req = json!({"action": "cancel", "id": oid});
                self.apply(p, "0", &op_req)?;
                self.after_action(tx, p, "0", &op_req)?;
                let after_idx = self.index(oid)?;
                cancelled.push(json!({
                    "id": oid,
                    "kind": order_kind,
                    "before_state": before_state,
                    "before_version": before_ver,
                    "state": self.orders[after_idx].state,
                    "order_version": self.orders[after_idx].version,
                }));
            }
            Ok(cancelled)
        })();

        let cancelled = match batch_outcome {
            Ok(items) => {
                tx.execute_batch("RELEASE cancel_batch")?;
                items
            }
            Err(err) => {
                *self = board_snapshot;
                let _ = tx.execute_batch("ROLLBACK TO cancel_batch; RELEASE cancel_batch");
                return Err(err);
            }
        };

        Ok(json!({
            "cancelled": cancelled,
            "cancelled_count": cancelled.len(),
        }))
    }
}

fn log(
    db: &Connection,
    project: &str,
    actor: &str,
    key: &str,
    req: &Value,
    res: &Value,
) -> Result<()> {
    db.execute("INSERT INTO work_log(project,actor,request_id,request,response,created_ms) VALUES(?,?,?,?,?,?)",
        params![project,actor,key,req.to_string(),res.to_string(),now_ms()])?;
    Ok(())
}
fn replay(
    db: &Connection,
    project: &str,
    actor: &str,
    key: &str,
    req: &Value,
) -> Result<Option<Value>> {
    // A reassignment can make the same number a valid owner again.
    // Verify the author of the original request, independent of today's order.
    let prior: Option<(String, String, bool)> = db
        .query_row(
            "SELECT l.request,l.response,l.actor='0' OR EXISTS(
                SELECT 1 FROM person_profiles p
                JOIN project_instances i ON i.project=l.project
                JOIN person_signatures s ON s.kind='work-receipt:'||p.identity||':'||i.uid
                    AND s.seq=l.seq AND s.agent=l.actor
                WHERE p.agent=l.actor)
             FROM work_log l WHERE l.project=? AND l.actor=? AND l.request_id=?",
            params![project, actor, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((before, response, verified)) = prior else {
        return Ok(None);
    };
    if !verified {
        // An unsigned legacy entry still reserves the key. Never run it again.
        return conflict("request_id_conflict");
    }
    check_request_match(&decode::<Value>(before)?, req)?;
    decode(response).map(Some)
}

/// Append the public receipt inside the operation's transaction. It is an
/// audit entry only: no approval, order state, or board version is changed.
pub(super) fn record_receipt(
    db: &Connection,
    project: &str,
    action: &str,
    request_id: &str,
    mut receipt: Value,
) -> Result<Value> {
    let id = field(&receipt, "operation_id")?;
    let key = format!("internal:receipt-{id}");
    let request = json!({"action":action,"request_id":request_id,"operation_id":id,
        "digest":receipt["digest"],"project_uid":receipt["project_uid"],
        "source_commit":receipt["source_commit"],"commit":receipt["commit"]});
    if let Some(previous) = replay(db, project, "0", &key, &request)? {
        return Ok(previous);
    }
    if action == "git.apply" {
        // Matching commits provide context only. Approval and acceptance
        // remain independent. Never copy private Run output.
        let mut stmt = db.prepare(
            "SELECT id,order_id FROM work_runs
             WHERE project=? AND ended_ms IS NOT NULL
             AND CASE WHEN json_valid(result) THEN json_extract(result,'$.commit') END = ?
             ORDER BY ended_ms DESC,id LIMIT 51",
        )?;
        let mut matches = stmt
            .query_map(params![project, field(&receipt, "source_commit")?], |row| {
                Ok(json!({"run":row.get::<_,String>(0)?,"order_id":row.get::<_,String>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        receipt["matching_runs_truncated"] = json!(matches.len() > 50);
        matches.truncate(50);
        receipt["matching_runs"] = json!(matches);
    }
    receipt["recorded_ms"] = json!(now_ms());
    log(db, project, "0", &key, &request, &receipt)?;
    Ok(receipt)
}

fn changed(project: &str, value: Value) -> ControlOutcome {
    let mut out = ControlOutcome::plain(value);
    out.events.push(StoreEvent {
        project_name: project.into(),
        kind: "work_changed".into(),
        agent_id: None,
        payload: json!({}),
    });
    out
}

enum HistoryView {
    Admin,
    ProposalDevice,
}

fn history(db: &Connection, project: &str, req: &Value, view: HistoryView) -> Result<Value> {
    // Runs may include nested actions, including private delivery targets.
    // Project the event header at the database boundary for proposal devices.
    let sql = match view {
        HistoryView::Admin => {
            "SELECT seq,actor,created_ms,request,response
            FROM work_log WHERE project=? AND seq>? ORDER BY seq LIMIT 50"
        }
        HistoryView::ProposalDevice => {
            "SELECT seq,actor,created_ms,
            json_object('action',CASE WHEN json_type(request,'$.action')='text'
                THEN json_extract(request,'$.action') END),NULL
            FROM work_log WHERE project=? AND seq>? ORDER BY seq LIMIT 50"
        }
    };
    let mut stmt = db.prepare(sql)?;
    let after = req["after"].as_i64().unwrap_or(0);
    let rows = stmt
        .query_map(params![project, after], |r| {
            let mut event = json!({
                "seq": r.get::<_, i64>(0)?,
                "actor": r.get::<_, String>(1)?,
                "created_ms": r.get::<_, i64>(2)?,
                "request": stored_json(r.get(3)?)?
            });
            if let Some(response) = r.get::<_, Option<String>>(4)? {
                event["response"] = stored_json(response)?;
            }
            Ok(event)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"events":rows,"cursor":rows.last().map(|r|&r["seq"])}))
}
struct Schedule<'a> {
    deferred: &'a [String],
    reserved: Option<&'a str>,
    git_input: Option<Value>,
}

type Selection = (ProjectRecord, Board, usize);

// Board::load hydrates dispatch from admission::Gate in this transaction.
// Both the ordinary head and a one-time alternative must pass that gate.
fn queue_ready(
    db: &Connection,
    uid: &str,
    p: &ProjectRecord,
    b: &Board,
    o: &Order,
) -> Result<bool> {
    if o.state != "READY"
        || !b.dispatch.order(b, o)
        || composition::single_review::defer(b, o, p)
        || !liveness::due(db, uid, &o.id)?
        || b.dispatch_blocker(o, p).is_some()
    {
        return Ok(false);
    }
    Ok(!db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_runs WHERE owner=?1 AND ended_ms IS NULL)
            OR EXISTS(SELECT 1 FROM order_attempts WHERE owner=?1 AND ended_ms IS NULL)
            OR EXISTS(SELECT 1 FROM personal_turns WHERE status='generating' AND body->>'$.to.id'=?1)
            OR EXISTS(SELECT 1 FROM direct_turns WHERE status='running' AND body->>'owner'=?1)",
        [&o.owner], |r|r.get::<_,bool>(0))?)
}

impl Store {
    pub(super) fn work_request(
        &mut self,
        project: &str,
        actor: &str,
        req: &Value,
    ) -> Result<ControlOutcome> {
        self.checked_work_request(project, actor, req, None)
    }

    fn checked_work_request(
        &mut self,
        project: &str,
        actor: &str,
        req: &Value,
        installed: Option<&[&str]>,
    ) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        let mut out = Self::work_tx(&tx, project, actor, req, installed)?;
        if matches!(
            req["action"].as_str(),
            Some("submit" | "accept" | "verify" | "review")
        ) {
            personal::advance_dependencies(&tx, &mut out)?;
            secretary::api_dispatch::advance(&tx, &mut out)?;
        }
        if req["action"] == "automatic" && req["on"] == true {
            secretary::api_dispatch::advance(&tx, &mut out)?;
        }
        tx.commit()?;
        if matches!(
            req["action"].as_str(),
            Some("knowledge.seed" | "knowledge.reindex")
        ) {
            flush_index(&self.db);
        }
        Ok(out)
    }

    // A reviewed chat plan commits its ordinary work action and receipt together.
    fn work_tx(
        tx: &rusqlite::Transaction<'_>,
        project: &str,
        actor: &str,
        req: &Value,
        installed: Option<&[&str]>,
    ) -> Result<ControlOutcome> {
        validate_project_name(project)?;
        let p = Self::query_project(tx, project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        // A local status subscription follows one durable adoption. Loading
        // the whole board here would check unrelated upstream prerequisites.
        if req["action"] == "relation.adoption.status" {
            return relation::evidence::status(tx, &p, actor, req);
        }
        let mut b = Board::load(tx, &p)?;
        if actor != "0" && !b.seats.contains_key(actor) {
            return invalid("agent_not_in_project");
        }
        let action = field(req, "action")?;
        if action.starts_with("grant.") {
            if actor != "0" {
                return invalid("requires_local_user");
            }
            return grants::request(tx, &p, &mut b, req);
        }
        let resident_open = action == "meeting.open" && !b.enabled && actor != "0";
        if action.starts_with("meeting.") && !resident_open {
            if actor != "0" {
                return invalid("requires_user");
            }
            return meetings::request(tx, &p, &mut b, actor, req, installed);
        }
        if action.starts_with("delivery.") {
            if p.snapshot_id.is_none() || !b.enabled {
                return invalid("requires_snapshot_project");
            }
            if actor != "0" {
                return invalid("requires_user");
            }
            if matches!(
                action,
                "delivery.get"
                    | "delivery.list"
                    | "delivery.history"
                    | "delivery.steps"
                    | "delivery.baselines"
            ) {
                return Ok(ControlOutcome::plain(delivery::read(
                    tx,
                    &knowledge::uid(tx, project)?,
                    req,
                )?));
            }
            if field(req, "expected_instance")? != knowledge::uid(tx, project)? {
                return conflict("stale_project_instance");
            }
        }
        if action.starts_with("issue.") || action.starts_with("relation.") {
            if actor != "0" || !b.enabled {
                return invalid("requires_work_project");
            }
            let scope = knowledge::uid(tx, project)?;
            if action == "issue.history" {
                return Ok(ControlOutcome::plain(issue::history(tx, &scope, req)?));
            }
            if action == "issue.list" {
                return Ok(ControlOutcome::plain(
                    json!({"items":issue::list(tx,&scope)?,"version":b.version}),
                ));
            }
            if action == "relation.list" {
                return Ok(ControlOutcome::plain(
                    json!({"items":relation::list(tx,&scope)?,"version":b.version}),
                ));
            }
            if p.status != "active"
                && !matches!(
                    action,
                    "issue.cancel"
                        | "issue.risk"
                        | "relation.revoke"
                        | "relation.version.revoke"
                        | "relation.adoption.cancel"
                        | "relation.input.get"
                        | "relation.input.release"
                )
            {
                return conflict("project_not_active");
            }
            if action.starts_with("relation.input.") {
                return relation::required::request(tx, &p, &scope, &mut b, req);
            }
            if matches!(action, "relation.sources" | "relation.adoption.preview") {
                return Ok(ControlOutcome::plain(relation::adoption::inspect(
                    tx, &scope, &b, req,
                )?));
            }
            if action.starts_with("relation.version.") || action.starts_with("relation.adoption.") {
                return Ok(ControlOutcome::plain(relation::evidence::request(
                    tx, &p, &scope, &b, req,
                )?));
            }
        }
        if action.starts_with("knowledge.") {
            if actor != "0" || !b.enabled {
                return invalid("requires_work_project");
            }
            if matches!(
                action,
                "knowledge.search" | "knowledge.get" | "knowledge.history"
            ) {
                return Ok(ControlOutcome::plain(knowledge::read(
                    tx, &p, &b, actor, req,
                )?));
            }
            if action == "knowledge.preview" {
                let o = &b.orders[b.index(field(req, "id")?)?];
                return Ok(ControlOutcome::plain(knowledge::briefing(
                    tx, &p, &b, o, false,
                )?));
            }
        }
        if action == "list" {
            let mut view = if actor == "0" {
                b.user_view(tx, &p, false)?
            } else {
                b.agent_page(&p, actor, req)?
            };
            if actor != "0" && !b.enabled {
                view["instance"] = json!(knowledge::uid(tx, project)?);
                view["meeting_inbox"] = json!(meetings::resident::pending(tx, &p, &b, actor)?);
            }
            interaction::progress(tx, &mut view)?;
            return Ok(ControlOutcome::plain(view));
        }
        if action == "run.capture" && actor == "0" {
            return continuation::status(tx, project, field(req, "run")?)
                .map(ControlOutcome::plain);
        }
        if action == "run.receipt" && actor == "0" {
            return interaction::lookup(tx, project, actor, field(req, "ticket")?)
                .map(ControlOutcome::plain);
        }
        if action == "history" && actor == "0" {
            return Ok(ControlOutcome::plain(history(
                tx,
                project,
                req,
                HistoryView::Admin,
            )?));
        }
        if action == "run.history" || action.starts_with("runtime.") {
            if actor != "0" {
                return invalid("requires_user");
            }
            if action == "run.history" {
                return Ok(ControlOutcome::plain(environment::history(tx, &p, req)?));
            }
            if req["expected_instance"] != knowledge::uid(tx, project)? {
                return conflict("stale_project_instance");
            }
        }
        if action == "runtime.preview" {
            return Ok(ControlOutcome::plain(
                b.runtime_batch(tx, &p, req, false, installed)?,
            ));
        }
        if action == "leader.preview" && actor == "0" {
            let uid = knowledge::uid(tx, project)?;
            if req["expected_instance"] != uid {
                return conflict("stale_project_instance");
            }
            let mut preview = b.leadership_preview(field(req, "agent")?)?;
            preview["instance"] = json!(uid);
            return Ok(ControlOutcome::plain(preview));
        }
        if action == "snapshot.run" && actor == "0" {
            return Ok(ControlOutcome::plain(runs::inspect(
                tx,
                &knowledge::uid(tx, project)?,
                field(req, "run")?,
            )?));
        }
        if action == "integration.get" && actor == "0" {
            return Ok(ControlOutcome::plain(composition::inspect(
                tx,
                &knowledge::uid(tx, project)?,
                field(req, "id")?,
            )?));
        }
        if action.starts_with("version.") {
            if actor != "0" || p.snapshot_id.is_none() {
                return invalid("requires_snapshot_admin");
            }
            return Ok(ControlOutcome::plain(promotion::read(
                tx,
                &knowledge::uid(tx, project)?,
                req,
            )?));
        }
        if req.to_string().len() > 65536 {
            return invalid("request_too_large");
        }
        let key = name(req.get("request_id"), "missing_request_id")?;
        if let Some(instance) = req.get("expected_instance") {
            if *instance != knowledge::uid(tx, project)? {
                return conflict("stale_project_instance");
            }
        }
        if key.starts_with("internal:") {
            return invalid("reserved_request_id");
        }
        if let Some(response) = replay(tx, project, actor, key, req)? {
            return Ok(ControlOutcome::plain(response));
        }
        if matches!(action, "resume" | "merge_history")
            && (actor != "0"
                || req.get("_device").is_some()
                || req["expected_instance"] != knowledge::uid(tx, project)?)
        {
            return conflict("resume_requires_local_instance");
        }
        if action == "start" && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM direct_turns WHERE status='running' AND body->>'owner'=?1)
              OR EXISTS(SELECT 1 FROM personal_turns WHERE status='generating' AND body->>'$.to.id'=?1)",
            [actor], |r|r.get::<_,bool>(0))? {
            return conflict("private_turn_active");
        }
        if matches!(action, "automatic" | "start" | "enable") && migration_pending(tx, project)? {
            return conflict("migration_paused");
        }
        if req["version"].as_u64() != Some(b.version) {
            return conflict("stale_work_version");
        }
        if action == "answer" && req.get("order_report").is_some() {
            personal::reports::check_answer(tx, project, actor, req)?;
        }
        if matches!(action, "join" | "leave" | "leader")
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_runs w WHERE project=? AND ended_ms IS NULL
                    AND (? OR NOT EXISTS(SELECT 1 FROM meeting_runs m WHERE m.run=w.id)))",
                params![project, action == "join"],
                |row| row.get::<_, bool>(0),
            )?
        {
            return conflict("active_work_run");
        }
        if action == "join" {
            let id = field(req, "agent")?;
            if let Some(review) = req.get("person_review") {
                availability::recheck(tx, project, req, review, installed)?;
            }
            let agent = Self::query_agent(tx, id)?
                .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
            if agent.project_name.is_some()
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM director_manager WHERE agent=?)",
                    [id],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return conflict("agent_has_resident_host");
            }
        }
        let before = b.resident_targets(&p);
        let mut attempt = None;
        if action == "create" && !b.enabled && actor != "0" {
            if let Some(id) = req["parent"].as_str() {
                let parent = &b.orders[b.index(id)?];
                if parent.dispatch_scope.is_some() {
                    if parent.state != "RUNNING"
                        || !parent.owned_by(actor)
                        || !b.leader(actor)
                        || b.dispatch.reason(parent).is_some()
                    {
                        return conflict("stale_order_attempt");
                    }
                    resident::verify(tx, &p, actor, parent, req)?;
                }
            }
        }
        if action == "start" {
            let o = &b.orders[b.index(field(req, "id")?)?];
            attempt = Some(resident::claim(tx, &p, &b, actor, o)?);
        } else if !b.enabled && actor != "0" && matches!(action, "submit" | "wait" | "plan") {
            let id = field(req, "id")?;
            let o = &b.orders[b.index(id)?];
            resident::verify(tx, &p, actor, o, req)?;
            if o.dispatch_scope.is_some()
                && (b.dispatch.reason(o).is_some() || !b.blockers(o, &p).is_empty())
            {
                return conflict("work_order_locked");
            }
            if !b.dispatch.permits(o) {
                return conflict("write_permission_changed");
            }
            if req.get("commit").is_some_and(|v| !v.is_null())
                && (o.read_only || o.planning || o.write_paths.is_empty())
            {
                return conflict("read_only_assignment");
            }
            b.plan(tx, &p, actor, id, req)?;
        }
        let mut result = if resident_open {
            meetings::resident::open(tx, &p, &mut b, actor, req)?
        } else if action == "plan" && actor != "0" && !b.enabled {
            if req.get("plan").is_none() {
                return invalid("technical_plan_required");
            }
            let id = field(req, "id")?;
            let i = b.index(id)?;
            b.orders[i].version += 1;
            json!({"id":id,"planned":true})
        } else if action == "runtime.set" {
            b.set_runtime(tx, &p, req)?
        } else if action == "runtime.batch" {
            b.runtime_batch(tx, &p, req, true, installed)?
        } else if action == "runtime.forget" {
            workspace::check_appointment(
                tx,
                req,
                Some(("on_demand", field(req, "expected_instance")?)),
            )?;
            b.forget_runtime(req)?
        } else if action == "join" && actor == "0" {
            b.join_runtime(tx, &p, req)?
        } else if action == "delivery.plan" {
            delivery::plan::prepare(tx, &p, &mut b, req)?
        } else if action == "delivery.integrate" {
            delivery::drift::integrate(tx, &p, &mut b, req)?
        } else if action.starts_with("delivery.") {
            delivery::edit(tx, &p, &b, actor, req)?
        } else if action == "scope.decide" && actor == "0" {
            if field(req, "expected_instance")? != knowledge::uid(tx, project)? {
                return conflict("stale_project_instance");
            }
            scope::decide(tx, &p, &mut b, actor, req)?
        } else if action == "integration.retry" && actor == "0" {
            composition::retry(tx, &p, &mut b, field(req, "id")?)?
        } else if action == "run.reconcile" && actor == "0" {
            liveness::reconcile(tx, &p, &mut b, req)?
        } else if action == "run.retry_limit" && actor == "0" && req.get("_device").is_none() {
            retries::limit(tx, &p, &b, req)?
        } else if action.starts_with("knowledge.") {
            knowledge::edit(tx, &p, &b, actor, req)?
        } else if action.starts_with("relation.") {
            relation::edit(tx, &p, actor, req)?
        } else if action == "issue." || action.starts_with("issue.") {
            issue::edit(tx, &p, &mut b, actor, req, None)?
        } else if matches!(action, "resume" | "merge_history") {
            history::decide(tx, &p, &mut b, req)?
        } else if action == "cancel.batch" {
            b.cancel_batch(tx, &p, actor, req)?
        } else if action == "accept" && req.get("text_acceptance").is_some() {
            let review = text_acceptance::check(tx, &p, &b, actor, req)?;
            let mut receipt = b.apply_reviewed(&p, actor, req, Some(review))?;
            receipt["state"] = json!(b.orders[b.index(field(req, "id")?)?].state);
            receipt["text_acceptance"] = req["text_acceptance"].clone();
            receipt
        } else {
            b.apply(&p, actor, req)?
        };
        if matches!(action, "plan" | "start") && actor != "0" && !b.enabled {
            let order = &b.orders[b.index(field(req, "id")?)?];
            result["order_version"] = json!(order.version);
            result["write_paths"] = if action == "plan" || order.parent.is_some() {
                json!(order.write_paths)
            } else {
                json!([])
            };
            result["dispatch_scope"] = json!(order.dispatch_scope);
        }
        if let Some(id) = attempt {
            result["attempt"] = json!(id);
        }
        if action == "submit" && !b.enabled {
            meetings::after_submit(tx, &p, &mut b, actor, req)?;
        }
        if action != "cancel.batch" {
            b.after_action(tx, &p, actor, req)?;
        }
        resolution::review(tx, &p, &mut b)?;
        if matches!(
            action,
            "revise"
                | "rework"
                | "leader"
                | "leave"
                | "reassign"
                | "cancel"
                | "cancel.batch"
                | "hold"
                | "release"
                | "approve"
        ) {
            composition::invalidate(tx, &p, &mut b)?;
        }
        if action == "revise" && issue::cyclic(tx, &p, &b)? {
            return conflict("circular_wait");
        }
        if matches!(action, "leave" | "leader") {
            let uid = knowledge::uid(tx, project)?;
            secretary::reconcile_delegation(tx, &uid, &b)?;
            delivery::invalidate(tx, &p, Some(&b))?;
            tx.execute(
                "DELETE FROM kb_seen WHERE uid=? AND owner=?",
                params![uid, field(req, "agent")?],
            )?;
        }
        b.version += 1;
        result["version"] = json!(b.version);
        b.save(tx, project)?;
        if action == "enable" {
            let uid = knowledge::uid(tx, project)?;
            assignment::invalidate(
                tx,
                assignment::Scope::Project {
                    uid,
                    change: mint_random_hex(16)?,
                },
            )?;
        }
        log(tx, project, actor, key, req, &result)?;
        if actor != "0" {
            // Keep the binding private and atomic with the original audit entry.
            let signed = tx.execute(
                "INSERT INTO person_signatures(kind,seq,agent,display_name)
                 SELECT 'work-receipt:'||p.identity||':'||i.uid,l.seq,p.agent,p.display_name
                 FROM work_log l JOIN project_instances i ON i.project=l.project
                 JOIN person_profiles p ON p.agent=l.actor
                 WHERE l.project=? AND l.actor=? AND l.request_id=?",
                params![project, actor, key],
            )?;
            if signed != 1 {
                return conflict("unverified_work_actor");
            }
        }
        Ok(b.notify(&p, before, result))
    }

    fn next_work(&mut self, schedule: Option<Schedule<'_>>) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        if crate::storage::maintenance::blocked(&tx)? {
            return Ok(ControlOutcome::plain(Value::Null));
        }
        if let Some(job) = delivery::next(&tx)? {
            tx.commit()?;
            return Ok(job);
        }
        if let Some(job) = composition::next(&tx)? {
            tx.commit()?;
            return Ok(ControlOutcome::plain(job));
        }
        let mut selected = None;
        let mut meeting = None;
        // A cross-project choice can exchange the two ordinary heads only.
        // Any third head or ready meeting keeps the original arbitration.
        let mut pair = self.cross_priority && schedule.is_some();
        let mut alternate = None;
        let mut best = (i64::MAX, i64::MAX);
        let mut sample = self.schedule_replay.as_ref().map(|_| replay::Sample::new());
        {
            let mut stmt = tx.prepare(
                "SELECT work_boards.project FROM work_boards JOIN projects ON name=work_boards.project
                JOIN project_instances i ON i.project=work_boards.project
                WHERE status='active' AND json_extract(body,'$.enabled')
                AND NOT EXISTS(SELECT 1 FROM project_pauses z WHERE z.uid=i.uid)
                AND (hub_git_path!='' OR EXISTS(SELECT 1 FROM snapshot_projects s WHERE s.uid=i.uid))
                AND NOT EXISTS(SELECT 1 FROM snapshot_migrations m WHERE m.uid=i.uid
                    AND m.state IN ('paused','prepared')) ORDER BY work_boards.project",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let project: String = row.get(0)?;
                let p = Self::query_project(&tx, &project)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let board = Board::load(&tx, &p)?;
                let uid = knowledge::uid(&tx, &project)?;
                let gate = &board.dispatch;
                // Each project priority point advances a candidate by one
                // completed turn. The lead is bounded, unlike strict priority.
                let rank_for = |last: i64| (last.saturating_sub(board.priority), last);
                let attendance = meetings::candidate(&tx, &p, &board, gate)?;
                if attendance.is_some() {
                    pair = false;
                }
                if let Some((task, last)) = attendance.filter(|(_, last)| rank_for(*last) < best) {
                    best = rank_for(last);
                    meeting = Some((p.clone(), board.clone(), task));
                }
                for (idx, o) in board.orders.iter().enumerate() {
                    if !queue_ready(&tx, &uid, &p, &board, o)? {
                        continue;
                    }
                    let last = tx.query_row(
                        "SELECT coalesce(max(rowid),0) FROM work_runs WHERE owner=? AND project=?",
                        params![o.owner, project],
                        |r| r.get::<_, i64>(0),
                    )?;
                    // A nonzero rowid identifies a single owner and project.
                    // On that exact tie alternate ordinary work and attendance,
                    // so a Leader can finish an independent order mid-round.
                    let rank = rank_for(last);
                    if let Some(frame) = &mut sample {
                        frame.head(&tx, &uid, &p, &board, o, rank);
                    }
                    let ordinary_turn = meeting.is_some() && rank == best && last > 0
                        && tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM work_runs w JOIN meeting_runs m ON m.run=w.id WHERE w.rowid=?)",
                            [last], |r|r.get::<_,bool>(0))?;
                    if alternate.is_some() {
                        pair = false;
                    }
                    if rank < best || ordinary_turn {
                        best = rank;
                        meeting = None;
                        if pair {
                            alternate = selected.take();
                        }
                        selected = Some((p, board, idx));
                    } else if pair {
                        alternate = Some((p, board, idx));
                    }
                    // Keep the user's queue order within this project. Fair
                    // turns arbitrate between projects and meetings.
                    break;
                }
            }
        }
        if let Some((p, mut b, task)) = meeting {
            let job = meetings::claim(&tx, &p, &mut b, task)?;
            tx.commit()?;
            return Ok(job);
        }
        let Some(mut selection) = selected else {
            let next = direct::dialogue::next(&tx, schedule.map(|s| (s.deferred, s.reserved)))?;
            tx.commit()?;
            return Ok(ControlOutcome::plain(next));
        };
        // Preserve the project and meeting arbitration above. A manager
        // preference can replace just this project's head for one claim.
        let (mut shift, mut retired) = if self.move_once {
            director::coordination::once::inspect(&tx, &selection)?
        } else {
            (None, false)
        };
        if let (Some(frame), Some(s)) = (&mut sample, &shift) {
            let (p, b, _) = &selection;
            frame.move_once(&tx, &s.uid, p, b, &b.orders[s.index], best);
        }
        if pair && shift.is_none() {
            if let Some(other) = alternate {
                let (cross, stale) =
                    director::coordination::priority::take(&tx, &selection, &other)?;
                retired |= stale;
                if cross.is_some() {
                    shift = cross;
                    selection = other;
                }
            }
        }
        let (p, mut b, idx) = selection;
        let idx = shift.as_ref().map_or(idx, |s| s.index);
        if !b.dispatch.order(&b, &b.orders[idx])
            || b.input_blocked(&b.orders[idx])
            || composition::single_review::defer(&b, &b.orders[idx], &p)
        {
            // Keep retirement durable even if a future selection path
            // reaches this final guard without going through queue_ready.
            if let Some(s) = shift {
                s.retire(&tx, "admission")?;
                tx.commit()?;
            } else if retired {
                tx.commit()?;
            }
            return Ok(ControlOutcome::plain(Value::Null));
        }
        if !composition::single_review::admit(&tx, &p, &mut b, idx)? {
            b.version += 1;
            b.save(&tx, &p.name)?;
            tx.commit()?;
            return Ok(changed(&p.name, json!({"stale":true})));
        }
        if let Some(job) = composition::single_review::prepare(&tx, &p, &mut b, idx)? {
            b.version += 1;
            b.save(&tx, &p.name)?;
            tx.commit()?;
            return Ok(changed(&p.name, job));
        }
        if b.orders[idx].integration.is_some()
            && !composition::single_review::pending(&b.orders[idx])
        {
            let uid = knowledge::uid(&tx, &p.name)?;
            if let Err(err) = composition::check_input(&tx, &uid, &b, &b.orders[idx]) {
                if matches!(err, Error::Storage(_)) {
                    return Err(err);
                }
                composition::detach(&tx, &uid, &mut b.orders[idx])?;
                resolution::retire(&mut b)?;
                b.version += 1;
                b.save(&tx, &p.name)?;
                tx.commit()?;
                return Ok(changed(&p.name, json!({"stale":true})));
            }
        }
        if p.snapshot_id.is_some()
            && b.orders[idx].depends_on.len() > 1
            && b.orders[idx].integration.is_none()
        {
            let job = composition::dependencies(&tx, &p, &mut b, idx)?;
            b.version += 1;
            b.save(&tx, &p.name)?;
            tx.commit()?;
            return Ok(changed(&p.name, job));
        }
        let run = mint_random_hex(16)?;
        let resuming = b.orders[idx].resuming_scope();
        if resuming && !scope::current(&tx, &p, &b, &b.orders[idx])? {
            let o = &mut b.orders[idx];
            o.state = "WAITING".into();
            o.note = "scope_baseline_changed".into();
            o.scope_request["status"] = json!("stale");
            o.write_paths = decode(o.scope_request["previous"].to_string())?;
            o.version += 1;
            b.version += 1;
            b.save(&tx, &p.name)?;
            tx.commit()?;
            return Ok(changed(&p.name, json!({"stale":true})));
        }
        // Resolve managed Git objects outside this transaction. Selecting a
        // different job, project instance or revision invalidates the probe.
        let git_input = if schedule.is_some()
            && p.snapshot_id.is_none()
            && b.orders[idx]
                .git_check
                .as_ref()
                .is_none_or(|check| !check["commit"].is_string())
        {
            let order = &b.orders[idx];
            let target = json!({"project":p.name, "uid":knowledge::uid(&tx,&p.name)?,
                "order":order.id,"version":order.version,"owner":order.owner,
                "leader":b.leader(&order.owner),"appointment":b.appointments.get(&order.owner)});
            let Some(observed) = schedule
                .and_then(|s| s.git_input)
                .filter(|v| v["target"] == target)
            else {
                // A transient disqualification must survive the probe.
                // Valid preferences stay armed until the actual claim.
                if retired {
                    tx.commit()?;
                }
                return Ok(ControlOutcome::plain(json!({"probe_git":target})));
            };
            Some(observed["input"].clone())
        } else {
            None
        };
        // The verified input and runtime become known during claim. On
        // exhaustion discard every provisional effect, including any pins.
        if let Some(frame) = &mut sample {
            frame.observe_load(&tx);
        }
        tx.execute_batch("SAVEPOINT prepare_attempt")?;
        let joint = joint_member::select(&tx, &p, &b.orders[idx])?;
        let o = &mut b.orders[idx];
        if resuming {
            o.scope_request["resumed"] = json!(run);
        }
        o.state = "RUNNING".into();
        o.run = Some(run.clone());
        o.version += 1;
        b.version += 1;
        tx.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms) VALUES(?,?,?,?,?)",
            params![run, p.name, o.owner, o.id, now_ms()],
        )?;
        let o = &b.orders[idx];
        let dependencies: Vec<_> = b
            .orders
            .iter()
            .filter(|d| o.depends_on.contains(&d.id))
            .map(|d| {
                let mut v = json!(d);
                v.as_object_mut().unwrap().remove("decisions");
                v
            })
            .collect();
        let skills = {
            let mut st = tx.prepare(
                "SELECT slug,content FROM work_skills WHERE agent=? ORDER BY slug LIMIT 8",
            )?;
            let rows = st
                .query_map([&o.owner], |r| {
                    Ok(json!({"slug":r.get::<_,String>(0)?,"content":r.get::<_,String>(1)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let knowledge = knowledge::briefing(&tx, &p, &b, o, true)?;
        let mut result = json!({"knowledge":knowledge,"memory_key":knowledge::memory_key(&tx,&p.name)?,"order_id":o.id,"skills":skills,"created_ms":p.created_ms,"run":run,"project":p.name,"owner":o.owner,
            "seat":b.seats[&o.owner],"leader":b.leader(&o.owner),"order":o,"dependencies":dependencies,
            "board":b.agent_page(&p,&o.owner,&Value::Null)?});
        if o.verifying.is_some() {
            result["order"]["verifying"] = issue::verification(&tx, &p.name, o)?
                .ok_or_else(|| Error::Conflict("verification_requires_coordination".into()))?;
        }
        if p.snapshot_id.is_some() {
            result["snapshot"] = runs::claim(&tx, &p, &b, o, &run)?;
            if b.leader(&o.owner) {
                let uid = knowledge::uid(&tx, &p.name)?;
                result["versions"] =
                    promotion::read(&tx, &uid, &json!({"action":"version.list"}))?["items"].clone();
                result["deliveries"] = delivery::brief(&tx, &uid)?;
                if composition::single_review::offer(&tx, &uid, &b, o)? {
                    result["order"]["single_review_available"] = json!(true);
                }
                secretary::followups::brief(&tx, &uid, &o.id, &mut result["order"])?;
                delivery::plan::annotate(&tx, &uid, std::slice::from_mut(&mut result["order"]))?;
            }
        }
        if o.parent.is_none() {
            if b.leader(&o.owner) {
                let uid = knowledge::uid(&tx, &p.name)?;
                if let Some(team) = assignment::team::brief(&tx, &uid, &o.id, &o.owner)? {
                    result["order"]["approved_team"] = team;
                }
            }
            result["questions"] = questions::claim(&b, o);
            if b.leader(&o.owner) && personal::reports::answers::enabled() {
                personal::reports::members::offer(&tx, &p, &b, o, &mut result)?;
            }
            result["reviews"] = if p.snapshot_id.is_some() {
                result["snapshot"]["reviews"].clone()
            } else {
                composition::reviews(&b, o)
            };
        }
        result["appointment"] = json!(b.appointments.get(&o.owner));
        if let Some(git) = git_input {
            result["git_input"] = git;
        }
        result["receipts"] = interaction::history(&tx, &p.name, &o.id, &o.owner)?;
        result["continuation"] = continuation::context(&tx, &p, &b, o)?;
        if let Some(pin) = b.input_pin(o) {
            result["required_input_pin"] = json!(pin);
        }
        environment::claim(&tx, &p, &result)?;
        if let Some(permit) = joint {
            joint_member::claim(&tx, &permit, &run)?;
            result["joint_member"] = json!(true);
        }
        result.as_object_mut().unwrap().remove("required_input_pin");
        admission::begin(&tx, &p, o, &run)?;
        if let Some(reason) = retries::reserve(&tx, &p, o, &result)? {
            tx.execute_batch("ROLLBACK TO prepare_attempt; RELEASE prepare_attempt;")?;
            if let Some(s) = shift {
                // An unavailable alternate is not an instruction to pause
                // its order. Fall back to the ordinary queue on the next turn.
                s.retire(&tx, reason)?;
                tx.commit()?;
                return Ok(ControlOutcome::plain(json!({"stale":true,"reason":reason})));
            }
            let mut board = Board::load(&tx, &p)?;
            let i = board.index(&o.id)?;
            let paused = &mut board.orders[i];
            paused.state = "WAITING".into();
            paused.note = reason.into();
            paused.version += 1;
            paused.attach_options(&json!({"options":[]}))?;
            if let Some(parent) = paused.parent.clone() {
                board.wake_parent(&parent);
            }
            board.version += 1;
            board.save(&tx, &p.name)?;
            tx.commit()?;
            return Ok(changed(&p.name, json!({"stale":true,"reason":reason})));
        }
        tx.execute_batch("RELEASE prepare_attempt")?;
        if b.input_blocked(o) {
            // Expired during preparation. Dropping the transaction also
            // discards the provisional run and retry reservation.
            return Ok(ControlOutcome::plain(Value::Null));
        }
        result.as_object_mut().unwrap().remove("reviews");
        result.as_object_mut().unwrap().remove("questions");
        result
            .as_object_mut()
            .unwrap()
            .remove("member_question_refs");
        log(
            &tx,
            &p.name,
            &o.owner,
            &format!("internal:start-{run}"),
            &json!({"action":"start","id":o.id}),
            &json!({"run":run,"version":b.version,"snapshot":result["snapshot"]}),
        )?;
        b.save(&tx, &p.name)?;
        if let Some(s) = shift {
            if !s.applied(&tx, &run, b.version)? {
                // Eligibility expired while preparing this claim. Roll
                // back all pins and give the scheduler a fresh turn.
                return Ok(ControlOutcome::plain(json!({"stale":true})));
            }
        }
        tx.commit()?;
        if let (Some(history), Some(sample)) = (&mut self.schedule_replay, sample) {
            history.record(sample, &p.name, &b.orders[idx].id, &run);
        }
        Ok(ControlOutcome::plain(result))
    }

    fn finish_work(&mut self, run: &str, capture: bool) -> Result<ControlOutcome> {
        let tx = self.db.transaction()?;
        if let Some(out) = meetings::finish(&tx, run)? {
            tx.commit()?;
            return Ok(out);
        }
        let (project,actor,id,raw):(String,String,String,String)=tx.query_row(
            "SELECT project,owner,order_id,result FROM work_runs WHERE id=? AND ended_ms IS NULL AND result IS NOT NULL",
            [run],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?.ok_or_else(||Error::Conflict("stale_run".into()))?;
        let p = Self::query_project(&tx, &project)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let mut b = Board::load(&tx, &p)?;
        let i = b.index(&id)?;
        if b.orders[i].run.as_deref() != Some(run) {
            return conflict("stale_run");
        }
        b.orders[i].run = None;
        if b.orders[i].state == "CANCELLED" {
            // The staged result may have raced the cancellation. Do not
            // import artifacts, commit actions or capture the stale text.
            b.version += 1;
            let mut res =
                json!({"id":id,"state":"CANCELLED","version":b.version,"error":"work_cancelled"});
            b.promote_runtime(&actor, run, &mut res);
            if p.snapshot_id.is_some() {
                runs::finish(&tx, run, &mut res)?;
            }
            tx.execute(
                "UPDATE work_runs SET ended_ms=? WHERE id=?",
                params![now_ms(), run],
            )?;
            interaction::finalize(&tx, run, &res, &b.orders[i])?;
            b.save(&tx, &project)?;
            log(
                &tx,
                &project,
                &actor,
                &format!("internal:finish-{run}"),
                &json!({"action":"cancelled"}),
                &res,
            )?;
            tx.commit()?;
            return Ok(changed(&project, res));
        }
        let reply: Value = decode(raw)?;
        let joint = joint_member::bound(&tx, run)?;
        let mut candidate = b.clone();
        let retired = resolution::superseded(&b, &b.orders[i])?;
        let detached = b.orders[i]
            .integration
            .as_ref()
            .is_some_and(|g| g["state"] == "stale");
        let current = p.snapshot_id.is_none()
            || runs::delivery_is_current(&tx, &p, &mut candidate.orders[i], run, &reply)?;
        // Pausing prevents new claims but preserves in-flight deliveries.
        let mut completion_project = p.clone();
        if p.status == "paused" {
            completion_project.status = "active".into();
        }
        tx.execute_batch("SAVEPOINT completion")?;
        let decision = if !b.dispatch.permits(&b.orders[i]) {
            conflict("write_permission_changed")
        } else if detached {
            conflict("stale_integration")
        } else if retired && b.orders[i].integration_check.is_some() {
            conflict("superseded_integration_check")
        } else if retired {
            conflict("superseded_conflict_order")
        } else if current {
            candidate
                .complete(
                    &tx,
                    &completion_project,
                    &actor,
                    &id,
                    Completion::Final(run),
                    &reply,
                )
                .and_then(|input| {
                    knowledge::capture(&tx, &p, &mut candidate.orders[i], run, &reply)?;
                    Ok(input)
                })
        } else {
            conflict("snapshot_order_changed")
        };
        if let Err(e @ Error::Storage(_)) = decision {
            return Err(e);
        }
        if decision.is_err() {
            tx.execute_batch("ROLLBACK TO completion")?;
        }
        tx.execute_batch("RELEASE completion")?;
        let mut res = match decision {
            Ok(input) => {
                b = candidate;
                let mut result = json!({"id":id});
                if let Some(input) = input {
                    result["revision_input"] = input;
                }
                result
            }
            Err(err) => {
                if detached {
                    composition::detach(&tx, &knowledge::uid(&tx, &project)?, &mut b.orders[i])?;
                }
                if b.input_blocked(&b.orders[i]) {
                    // An authority failure also prevents later host probes.
                    // Losing that observation is not proof of no effect.
                    liveness::preserve_sent(&tx, run)?;
                }
                let o = &mut b.orders[i];
                o.state = if retired || matches!(p.status.as_str(), "aborted" | "deleted") {
                    "CANCELLED"
                } else if detached
                    || matches!(err.code(), "stale_child_review" | "stale_child_question")
                {
                    // A stale review needs a new claim with fresh inputs.
                    o.pending = false;
                    "READY"
                } else {
                    "FAILED"
                }
                .into();
                // A failed run can supply free text in error as well.
                o.note = if joint {
                    err.code().to_owned()
                } else {
                    reply["error"]
                        .as_str()
                        .unwrap_or(err.code())
                        .chars()
                        .take(1024)
                        .collect()
                };
                o.version += 1;
                json!({"id":id,"error":err.code()})
            }
        };
        b.reconcile_waits(&tx, &project)?;
        liveness::finish(&tx, run, &reply, &mut b.orders[i])?;
        res["state"] = json!(b.orders[i].state);
        if res["error"].is_string()
            && res["state"] != "READY"
            && b.orders[i].reconciliation.is_none()
        {
            if let Some(parent) = b.orders[i].parent.clone() {
                b.wake_parent(&parent);
            }
        }
        b.promote_runtime(&actor, run, &mut res);
        b.version += 1;
        res["version"] = json!(b.version);
        if p.snapshot_id.is_some() {
            runs::finish(&tx, run, &mut res)?;
        }
        b.save_reconciled(&tx, &project)?;
        tx.execute(
            "UPDATE work_runs SET ended_ms=? WHERE id=?",
            params![now_ms(), run],
        )?;
        interaction::finalize(&tx, run, &res, &b.orders[i])?;
        continuation::enqueue(&tx, run, &b.orders[i], &reply, &res, capture, joint)?;
        let mut audit = if joint {
            json!({"action":match reply["action"].as_str() {
                Some("wait") => "wait",
                Some("submit") => "submit",
                _ => "failed",
            }})
        } else {
            reply.clone()
        };
        if let Some(fields) = audit.as_object_mut() {
            fields.remove("handoff");
        }
        log(
            &tx,
            &project,
            &actor,
            &format!("internal:finish-{run}"),
            &audit,
            &res,
        )?;
        // Managed runs bypass checked_work_request. Only the final persisted
        // root state can release a receipt dependency, never Stage or preflight.
        let mut out = changed(&project, res);
        if b.orders[i].parent.is_none()
            && matches!(b.orders[i].state.as_str(), "SUBMITTED" | "ACCEPTED")
        {
            personal::advance_dependencies(&tx, &mut out)?;
            secretary::api_dispatch::advance(&tx, &mut out)?;
        }
        tx.commit()?;
        if reply.get("knowledge").is_some() {
            flush_index(&self.db);
        }
        Ok(out)
    }

    pub(super) fn work_control(&mut self, command: WorkCommand) -> Result<ControlOutcome> {
        match command {
            WorkCommand::JointAuthorization { project, request } => {
                if matches!(
                    request["action"].as_str(),
                    Some(
                        "relation.joint.member.preview"
                            | "relation.joint.member.grant"
                            | "relation.joint.member.revoke"
                    )
                ) {
                    let tx = self.db.transaction()?;
                    let value = joint_member::owner(&tx, &project, &request)?;
                    tx.commit()?;
                    return Ok(ControlOutcome::plain(value));
                }
                if !personal::readiness_enabled()
                    || std::env::var("MPA_JOINT_MATERIAL").as_deref() != Ok("on")
                {
                    return invalid("joint_material_disabled");
                }
                let tx = self.db.transaction()?;
                let result = relation::evidence::joint::access::approve(&tx, &project, &request)?;
                tx.commit()?;
                Ok(ControlOutcome::plain(result))
            }
            WorkCommand::JointMember {
                run,
                actor,
                observed,
            } => {
                let tx = self.db.transaction()?;
                let result = joint_member::inspect(&tx, &run, &actor, observed.as_ref())?;
                tx.commit()?;
                Ok(ControlOutcome::plain(result))
            }
            WorkCommand::Models { request } => self.models(&request),
            WorkCommand::RoleModels { request, installed } => {
                roles::request(&mut self.db, &request, &installed)
            }
            WorkCommand::RoleObserved {
                project,
                owner,
                version,
                appointment,
                session,
                report,
            } => roles::observe(
                &mut self.db,
                project.as_deref(),
                &owner,
                version,
                appointment.as_ref(),
                &session,
                &report,
            ),
            WorkCommand::ResidentLaunchFailed {
                project,
                owner,
                nonce_hash,
                session,
                report,
            } => roles::observe_failed_launch(
                &self.db,
                &project,
                &owner,
                &nonce_hash,
                &session,
                &report,
            ),
            WorkCommand::RoleLaunch {
                project,
                owner,
                version,
            } => roles::launch(&self.db, project.as_deref(), &owner, version),
            WorkCommand::RoleResult {
                instance,
                key,
                agent,
                status,
                reason,
                observation,
            } => roles::finish(
                &mut self.db,
                &instance,
                &key,
                &agent,
                &status,
                reason.as_deref(),
                observation,
            ),
            WorkCommand::CheckedRuntime {
                project,
                request,
                installed,
            } => self.checked_work_request(&project, "0", &request, Some(&installed)),
            WorkCommand::Snapshot(cmd) => self.snapshot_command(*cmd),
            WorkCommand::DirectRun {
                run,
                actor,
                op,
                request,
            } => self.direct_run(&run, &actor, &op, &request),
            WorkCommand::DirectStarted { run, group } => {
                direct::dialogue::started(&self.db, &run, group)
            }
            WorkCommand::DirectStopped { run } => direct::dialogue::stopped(&self.db, &run),
            WorkCommand::DirectFinish { run, result } => self.finish_dialogue(&run, &result),
            WorkCommand::Direct { request } => self.direct_messages("0", &request),
            WorkCommand::Contacts { request } => Ok(ControlOutcome::plain(address::directory(
                &self.db, "0", &request,
            )?)),
            WorkCommand::Secretary { request } => self.secretary(&request),
            WorkCommand::Conversation { request, device } => {
                self.conversation(request, device.as_deref())
            }
            WorkCommand::CheckResident { agent, project } => {
                check_resident(&self.db, &agent, &project)?;
                Ok(ControlOutcome::plain(json!({})))
            }
            WorkCommand::ResidentPublication {
                project,
                job,
                base,
                commit,
                published,
            } => {
                let tx = self.db.transaction()?;
                resident::publication(&tx, &project, &job, &base, &commit, published)?;
                tx.commit()?;
                Ok(ControlOutcome::plain(json!({})))
            }
            WorkCommand::ResidentScope { agent, project } => Ok(ControlOutcome::plain(
                resident::scope(&self.db, &project, &agent)?,
            )),
            WorkCommand::ResidentPending { agent, project } => {
                validate_project_name(&project)?;
                validate_ai_agent_id(&agent)?;
                let db = &self.db;
                let p = Self::query_project(db, &project)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                if p.status != "active"
                    || !p.members.iter().any(|m| m.agent_id == agent)
                    || migration_pending(db, &project)?
                {
                    return Ok(ControlOutcome::plain(json!({})));
                }
                let board = Board::load(db, &p)?;
                // A crash while working does not put a resident order back
                // into READY. Its owner must resume without a second start.
                let pending = resident::pending(db, &p, &board, &agent)?;
                let plan = if !board.enabled {
                    let leader = p.leader_id.as_ref() == Some(&agent);
                    let queue = self.work_queue(&project, (!leader).then_some(agent.as_str()))?;
                    queue["orders"].as_array().is_some_and(|orders| {
                        orders.iter().any(|o| {
                            if leader {
                                o["status"] == "NEEDS_REVIEW"
                                    || o["blockers"].as_array().is_some_and(|list| {
                                        list.iter().any(|s| {
                                            s == "confirm_assignment" || s == "revise_assignment"
                                        })
                                    })
                            } else {
                                o["blockers"].as_array().is_some_and(|list| {
                                    list.iter().any(|s| s == "awaiting_delivery")
                                })
                            }
                        })
                    })
                } else {
                    false
                };
                let meetings = meetings::resident::pending(db, &p, &board, &agent)?;
                Ok(ControlOutcome::plain(
                    json!({"work":pending,"plan":plan,"meetings":meetings,
                        "restore":pending || !meetings.is_empty()}),
                ))
            }
            WorkCommand::RecallWork { run, candidates } => {
                environment::recall(&self.db, &run, &candidates)
            }
            WorkCommand::WorkMemory {
                project,
                instance,
                agent,
                runs,
            } => {
                validate_project_name(&project)?;
                validate_ai_agent_id(&agent)?;
                let db = &self.db;
                let p = Self::query_project(db, &project)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                if knowledge::uid(db, &project)? != instance {
                    return conflict("stale_project_instance");
                }
                let b = Board::load(db, &p)?;
                if !b.enabled
                    || !matches!(p.status.as_str(), "active" | "paused")
                    || !b.seats.contains_key(&agent)
                {
                    return invalid("requires_current_work_seat");
                }
                let Some(verified) = environment::verified_captures(db, &project, &agent, &runs)?
                    .into_iter()
                    .collect::<Option<Vec<_>>>()
                else {
                    return conflict("work_memory_run_mismatch");
                };
                Ok(ControlOutcome::plain(
                    json!({"version":b.version, "memory_key":knowledge::memory_key(db,&project)?, "verified":verified}),
                ))
            }
            WorkCommand::Director {
                request,
                generated,
                device,
            } => self.director(&request, generated, device.as_deref()),
            WorkCommand::User { project, request } => self.work_request(&project, "0", &request),
            WorkCommand::Interact {
                run,
                actor,
                request,
                observed,
            } => interaction::handle(&mut self.db, &run, &actor, &request, &observed),
            WorkCommand::InteractionDecision { run } => {
                interaction::decision(&self.db, &run).map(ControlOutcome::plain)
            }
            WorkCommand::InspectCandidate {
                run,
                actor,
                order,
                direct,
                opened,
            } => inspection::inspect(
                &mut self.db,
                &run,
                &actor,
                order.as_deref(),
                direct,
                opened.as_ref(),
            ),
            WorkCommand::Knowledge {
                run,
                actor,
                request,
            } => {
                let (project,order):(String,String)=self.db.query_row("SELECT project,order_id FROM work_runs WHERE id=? AND owner=? AND result IS NULL AND ended_ms IS NULL
                        AND NOT EXISTS(SELECT 1 FROM meeting_runs m WHERE m.run=work_runs.id)",
                    params![run,actor],|row|Ok((row.get(0)?,row.get(1)?))).optional()?.ok_or_else(||Error::Conflict("stale_run".into()))?;
                let p = Self::query_project(&self.db, &project)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let b = Board::load(&self.db, &p)?;
                if !b.enabled
                    || !b.seats.contains_key(&actor)
                    || !matches!(p.status.as_str(), "active" | "paused")
                {
                    return conflict("stale_run");
                }
                if b.required_inputs.contains_key(&order) {
                    b.require_input(&b.orders[b.index(&order)?])?;
                }
                let mut r = request;
                r["action"] = match field(&r, "op")? {
                    "project_kb_search" => json!("knowledge.search"),
                    "project_kb_get" => json!("knowledge.get"),
                    "project_kb_history" => json!("knowledge.history"),
                    _ => return invalid("run_operation_denied"),
                };
                Ok(ControlOutcome::plain(knowledge::read(
                    &self.db, &p, &b, &actor, &r,
                )?))
            }
            WorkCommand::Pause(pause) => {
                crate::storage::maintenance::begin(&mut self.db, *pause)?;
                Ok(ControlOutcome::plain(Value::Null))
            }
            WorkCommand::RetryDeadline => liveness::deadline(&self.db),
            WorkCommand::MeetingDeadline => meetings::deadline(&self.db),
            WorkCommand::MeetingExpire => meetings::expire(&mut self.db),
            WorkCommand::Next => self.next_work(None),
            WorkCommand::Schedule {
                deferred,
                reserved,
                installed,
                git_input,
            } => {
                environment::observe_installed(&self.db, &installed)?;
                self.next_work(Some(Schedule {
                    deferred: &deferred,
                    reserved: reserved.as_deref(),
                    git_input,
                }))
            }
            WorkCommand::ObserveRun { run, update } => environment::observe(&self.db, &run, update),
            WorkCommand::Active { run } if run.starts_with("DM-") => Ok(ControlOutcome::plain(
                json!(direct::dialogue::active(&self.db, &run)?.is_some()),
            )),
            WorkCommand::Active { run } => {
                if let Some(active) = meetings::active(&self.db, &run)? {
                    return Ok(ControlOutcome::plain(json!(active)));
                }
                let active = admission::active(&self.db, &run)?;
                Ok(ControlOutcome::plain(json!(active)))
            }
            WorkCommand::Stage { run, mut result } => {
                if let Some(out) = meetings::stage(&self.db, &run, &result)? {
                    return Ok(out);
                }
                if self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM order_attempts WHERE run=? AND state='cancelled')",
                    [&run],
                    |row| row.get::<_, bool>(0),
                )? {
                    result = json!({"error":"work_cancelled"});
                }
                runs::sanitize(&self.db, &run, &mut result)?;
                let project: Option<String> = self.db.query_row(
                    "UPDATE work_runs SET result=? WHERE id=? AND result IS NULL AND ended_ms IS NULL RETURNING project",
                    params![result.to_string(),run],|r| r.get(0)).optional()?;
                let Some(project) = project else {
                    return conflict("stale_run");
                };
                Ok(changed(&project, json!({})))
            }
            WorkCommand::Finish { run } => self.finish_work(&run, true),
            WorkCommand::FinalizeWork { run, capture } => self.finish_work(&run, capture),
            WorkCommand::CaptureNext => continuation::claim(&mut self.db),
            WorkCommand::CaptureFinish {
                run,
                attempt,
                outcome,
            } => continuation::finish(&self.db, &run, attempt, &outcome),
            WorkCommand::LocalReceipts { after, through } => {
                delivery::local_receipts(&self.db, after, through)
            }
            WorkCommand::Recover => {
                let draining = direct::dialogue::interrupt(&self.db)?;
                continuation::recover(&self.db)?;
                roles::recover(&mut self.db)?;
                meetings::recover(&mut self.db)?;
                delivery::recover(&mut self.db)?;
                liveness::recover(&self.db)?;
                runs::interrupt(&mut self.db)?;
                self.db.execute(
                    "UPDATE snapshot_compositions SET state='queued' WHERE state='building'",
                    [],
                )?;
                self.db.execute(
                    "UPDATE work_runs SET result=? WHERE ended_ms IS NULL AND result IS NULL",
                    [json!({"error":"interrupted; inspect workspace before retry"}).to_string()],
                )?;
                let mut stmt = self.db.prepare(
                    "SELECT w.id,w.owner,w.project,w.result,p.created_ms,w.order_id,i.memory_key,
                            COALESCE(i.uid=e.claim->>'instance' AND a.identity=e.claim->>'owner_identity',0)
                     FROM work_runs w
                     JOIN projects p ON p.name=w.project
                     JOIN project_instances i ON i.project=w.project
                     LEFT JOIN run_environments e ON e.run=w.id
                     LEFT JOIN person_profiles a ON a.agent=w.owner
                     WHERE w.ended_ms IS NULL",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(
                            json!({"run":r.get::<_,String>(0)?,"owner":r.get::<_,String>(1)?,
                    "project":r.get::<_,String>(2)?,"reply":stored_json(r.get(3)?)?,"created_ms":r.get::<_,i64>(4)?,"order_id":r.get::<_,String>(5)?,"memory_key":r.get::<_,String>(6)?,
                    "memory_owner_verified":r.get::<_,bool>(7)?}),
                        )
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                let mut pending = rows;
                pending.extend(draining);
                // Reconcile receipts committed before managed completions
                // woke their dependents. Staged replies are still uncommitted.
                let tx = self.db.transaction()?;
                let mut out = ControlOutcome::plain(runs::pending(&tx, pending)?);
                personal::advance_dependencies(&tx, &mut out)?;
                secretary::api_dispatch::advance(&tx, &mut out)?;
                tx.commit()?;
                Ok(out)
            }
        }
    }
}

// Preflight runs inside a rolled-back savepoint while the host is active.
// Only Final can consume a captured output and commit the board.
#[derive(Clone, Copy)]
enum Completion<'a> {
    Preflight(&'a str),
    Final(&'a str),
}

impl<'a> Completion<'a> {
    fn run(self) -> &'a str {
        match self {
            Self::Preflight(run) | Self::Final(run) => run,
        }
    }
}

impl Board {
    // The host can act only on this Run and its own children. Reject the
    // entire batch on any invalid operation, including attempts to self-review.
    fn complete(
        &mut self,
        db: &Connection,
        p: &ProjectRecord,
        actor: &str,
        id: &str,
        completion: Completion<'_>,
        reply: &Value,
    ) -> Result<Option<Value>> {
        let run = completion.run();
        let index = self.index(id)?;
        self.require_input(&self.orders[index])?;
        admission::validate_reply(db, run, &self.orders[index], reply)?;
        let joint = joint_member::result::validate(db, p, actor, id, completion, reply)?;
        // Project the status before *any* shared transition, including a
        // concurrent meeting hold which creates its own handover.
        let public;
        let reply = if joint {
            public = if reply["action"] == "wait" {
                json!({"action":"wait","note":"Joint comparison paused."})
            } else {
                json!({"action":"submit","evidence":"Joint comparison submitted."})
            };
            &public
        } else {
            reply
        };
        if !self.dispatch.permits(&self.orders[index]) {
            return conflict("write_permission_changed");
        }
        // order.integration is read-only. Silently dropping it from a leader's
        // result could commit child reviews and turn the wait into a question.
        // Reject the whole batch in both preflight and final completion.
        if p.snapshot_id.is_some()
            && self.leader(actor)
            && self.orders[index].parent.is_none()
            && matches!(reply["action"].as_str(), Some("wait" | "submit"))
            && reply.get("integration").is_some()
        {
            return invalid("misplaced_integration_field");
        }
        let continuing = flag(reply, "continue")?;
        if continuing
            && (!self.leader(actor)
                || reply["action"] != "wait"
                || reply.get("integrate").is_some()
                || reply.get("options").is_some())
        {
            return invalid("invalid_batch_continuation");
        }
        if reply["_scope_stale"] == true && reply["action"] == "wait" {
            let o = &mut self.orders[index];
            if o.scope_request["resumed"] == run && o.scope_request["status"] == "approved" {
                o.scope_request["status"] = json!("stale");
                o.write_paths = decode(o.scope_request["previous"].to_string())?;
            }
        }
        if meetings::preserve_held_reply(&mut self.orders[index], actor, run, reply)? {
            return Ok(None);
        }
        let discarded =
            composition::single_review::discard_before_actions(db, p, self, index, reply)?;
        let prior_len = self.orders.len();
        self.plan(db, p, actor, id, reply)?;
        if reply["action"] == "scope.request" {
            return scope::request(db, p, self, actor, id, run, reply).map(|()| None);
        }
        if reply["action"] == "staffing.request" {
            return shortages::request(db, p, self, actor, id, run, reply).map(|()| None);
        }
        if meetings::leader_open(db, p, self, actor, id, run, reply)? {
            return Ok(None);
        }
        let mut revision_input = None;
        if self.leader(actor) {
            questions::validate(db, p, self, id, run, reply)?;
            composition::validate_reviews(db, p, self, id, run, reply)?;
            joint_member::review::validate(db, p, self, id, completion, reply)?;
            composition::single_review::review(db, p, self, index, reply)?;
        }
        if reply.get("actions").is_some_and(|a| !a.is_array()) {
            return invalid("invalid_leader_actions");
        }
        let planned = p.snapshot_id.is_some()
            && self.leader(actor)
            && delivery::plan::complete(db, p, self, actor, id, reply)?;
        if let Some(actions) = reply["actions"].as_array().filter(|_| !planned) {
            if !self.leader(actor)
                && actions.iter().any(|a| {
                    !matches!(
                        a["action"].as_str(),
                        Some("knowledge.submit" | "knowledge.flag")
                    )
                })
            {
                return invalid("invalid_leader_actions");
            }
            let mut refs = BTreeMap::new();
            for a in actions {
                let mut a = a.clone();
                let op = field(&a, "action")?.to_owned();
                if op == "delivery.create" && self.leader(actor) {
                    delivery::edit(db, p, self, actor, &a)?;
                    continue;
                }
                if op.starts_with("issue.") {
                    if let Some(target) = a["order"].as_str().and_then(|k| refs.get(k)) {
                        a["order"] = Value::clone(target);
                    }
                    issue::edit(db, p, self, actor, &a, Some(id))?;
                    continue;
                }
                if op == "relation.publish" {
                    relation::edit(db, p, actor, &a)?;
                    continue;
                }
                if op.starts_with("knowledge.") {
                    knowledge::edit(db, p, self, actor, &a)?;
                    continue;
                }
                if op == "create" {
                    a["parent"] = json!(id);
                    if actions.len() == 1 && reply["action"] == "wait" {
                        revision_input =
                            revision::bind(db, p, self, &self.orders[index], run, &mut a)?;
                    }
                    // A managed batch is already bound to this running parent.
                    if a.get("parent_version").is_none() {
                        a["parent_version"] = json!(self.orders[self.index(id)?].version);
                    }
                    if let Some(deps) = a.get_mut("depends_on").and_then(Value::as_array_mut) {
                        for dep in deps {
                            if let Some(resolved) = dep.as_str().and_then(|k| refs.get(k)) {
                                *dep = Value::clone(resolved);
                            }
                        }
                    }
                } else {
                    let child = &self.orders[self.index(field(&a, "id")?)?];
                    if child.parent.as_deref() != Some(id)
                        || !matches!(
                            op.as_str(),
                            "accept"
                                | "scope.decide"
                                | "rework"
                                | "revise"
                                | "release"
                                | "hold"
                                | "answer"
                                | "raise_question"
                                | "withdraw_question"
                                | "publish"
                                | "retry"
                                | "cancel"
                                | "reassign"
                        )
                    {
                        return invalid("wrong_parent");
                    }
                }
                if matches!(op.as_str(), "raise_question" | "withdraw_question") {
                    personal::reports::members::apply(
                        db,
                        p,
                        self,
                        run,
                        reply,
                        &a,
                        personal::reports::answers::enabled(),
                    )?;
                    continue;
                }
                let res = if op == "scope.decide" {
                    scope::decide(db, p, self, actor, &a)?
                } else {
                    self.apply(p, actor, &a)?
                };
                self.after_action(db, p, actor, &a)?;
                if op == "revise" && issue::cyclic(db, p, self)? {
                    return conflict("circular_wait");
                }
                if let Some(k) = a["ref"].as_str() {
                    if k.starts_with("WO-")
                        || refs.insert(k.to_owned(), res["id"].clone()).is_some()
                    {
                        return invalid("invalid_ref");
                    }
                }
            }
        }
        let op = field(reply, "action")?;
        if !matches!(op, "submit" | "wait") {
            return invalid("expected_submit_or_wait");
        }
        if self.leader(actor) && op == "submit" {
            let root = &self.orders[self.index(id)?];
            if root.require_independent {
                if p.snapshot_id.is_some() {
                    if !root
                        .integration
                        .as_ref()
                        .is_some_and(|g| g["check_id"].is_string())
                    {
                        return conflict("independent_verification_required");
                    }
                } else if !self.has_git_check(id, reply) {
                    return conflict("independent_verification_required");
                }
            }
            if let Some(sha) = reply["commit"].as_str() {
                if !self.orders.iter().any(|child| {
                    child.parent.as_deref() == Some(id)
                        && child.state == "ACCEPTED"
                        && child
                            .commit
                            .as_deref()
                            .is_some_and(|s| s.eq_ignore_ascii_case(sha))
                }) {
                    return conflict("commit_not_from_accepted_child");
                }
            }
        }
        // A first technical plan can consume the entire planning turn. If
        // there is no child to wake the leader, give the same order its
        // execution turn. Explicit questions and requested holds stay put.
        // plan() has validated and consumed the one-shot planning flag.
        let initial_plan_only = op == "wait"
            && reply.get("plan").is_some()
            && !self.orders[index].read_only
            && !planned
            && reply.get("continue").is_none()
            && reply.get("options").is_none()
            && reply.get("integrate").is_none()
            && reply["actions"].as_array().is_none_or(Vec::is_empty)
            && !self.orders.iter().any(|o| o.parent.as_deref() == Some(id));
        if continuing || initial_plan_only {
            // A repeated prompt, note or no-op may never wake its own Run.
            // Each accepted batch must add a real assignment or finish the
            // previously missing technical plan.
            if self.orders.len() == prior_len && reply.get("plan").is_none() {
                return conflict("continuation_requires_new_work");
            }
            let index = self.index(id)?;
            self.orders[index].pending = true;
        } else if !planned
            && op == "wait"
            && self.leader(actor)
            && composition::finished_review(self, p, &self.orders[index], reply)
        {
            // The Leader just consumed the last possible child wake. Give it
            // one turn to resolve any failed work and decide on submission.
            self.orders[index].pending = true;
        }
        composition::single_review::settle(db, p, self, index, reply, discarded)?;
        let mut r = reply.clone();
        if r["options"].is_null()
            && reply["actions"].as_array().is_some_and(|actions| {
                actions.iter().any(|a| {
                    matches!(
                        a["action"].as_str(),
                        Some("raise_question" | "withdraw_question")
                    )
                })
            })
        {
            // An omitted or explicitly null options field does not create
            // a second question on the root when referring a child's one.
            r.as_object_mut().unwrap().remove("options");
        }
        r["id"] = json!(id);
        self.apply(p, actor, &r)?;
        if joint {
            // The member saw scoped outcomes. Keep the original evidence in
            // the sealed run, out of shared boards and downstream handovers.
            self.orders[index].result = None;
        }
        resolution::review(db, p, self)?;
        if reply["actions"].as_array().is_some_and(|actions| {
            actions.iter().any(|a| {
                matches!(
                    a["action"].as_str(),
                    Some("revise" | "reassign" | "cancel" | "hold" | "release")
                )
            })
        }) {
            composition::invalidate(db, p, self)?;
        }
        composition::complete(db, p, self, actor, id, completion, reply)?;
        if op == "submit" {
            meetings::after_submit(db, p, self, actor, &r)?;
        }
        Ok(revision_input)
    }
}

pub(super) fn restricted_worker(db: &Connection, project: &str, agent: &str) -> Result<bool> {
    let scope = resident::scope(db, project, agent)?;
    Ok(!scope.is_null()
        && !scope["order"]["write_paths"]
            .as_array()
            .is_some_and(|paths| paths.iter().any(|path| path == ".")))
}

pub(super) fn check_resident(db: &Connection, agent: &str, project: &str) -> Result<()> {
    if migration_pending(db, project)? {
        return conflict("migration_paused");
    }
    if has_seat(db,agent)? || db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_boards WHERE project=? AND json_extract(body,'$.enabled'))",
        [project], |r|r.get::<_,bool>(0))? {
        return conflict("use_work_seats");
    }
    Ok(())
}

pub(super) fn has_seat(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_boards b, json_each(b.body,'$.seats') s
        WHERE json_extract(b.body,'$.enabled') AND s.key=?1) OR EXISTS(SELECT 1 FROM director_manager WHERE agent=?1)",
        [id],
        |row| row.get(0),
    )?)
}
