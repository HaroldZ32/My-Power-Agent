mod home_views;
pub use home_views::HomeViews;
mod git_operations;
mod project_imports;
pub use git_operations::GitCommand;
pub use project_imports::{ImportCommand, ImportRequest};
pub mod dispatch;
mod people;
mod plan;
mod work;
pub use work::action;
pub(crate) use work::active_manager_term;
pub use work::assignment::{assignment_tools, configure_coordinated_tools, is_assignment_tool};
pub(crate) use work::personal::catalog::manager as manager_tools;
pub(crate) use work::snapshot_record;
pub use work::WORK_EVIDENCE_CHARS;
pub use work::{
    is_personal_chat_tool, is_personal_plan_tool, personal_chat_tools, ActorScope,
    ExcludedSurfaceSpec, HomeRoute, UserActionSpec, WorkCommand, EXCLUDED_NON_USER0_SURFACES,
    USER0_WORK_TX_ACTIONS, USER_ACTION_CATALOG,
};
mod queue;
use crate::storage::database::{self, Kind};
pub use queue::{WorkOrder, WorkQueue, WorkStatus};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug)]
pub enum Error {
    Request(String),
    Conflict(String),
    NotFound(String),
    Storage(rusqlite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(code) | Self::Conflict(code) | Self::NotFound(code) => {
                write!(f, "{code}")
            }
            Self::Storage(err) => write!(f, "storage error: {err}"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub fn code(&self) -> &str {
        match self {
            Self::Request(code) | Self::Conflict(code) | Self::NotFound(code) => code,
            Self::Storage(_) => "storage_error",
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn invalid<T>(code: &str) -> Result<T> {
    Err(Error::Request(code.into()))
}

pub fn conflict<T>(code: &str) -> Result<T> {
    Err(Error::Conflict(code.into()))
}

pub fn not_found<T>(code: &str) -> Result<T> {
    Err(Error::NotFound(code.into()))
}

pub fn validate_ai_agent_id(id: &str) -> Result<()> {
    if id == "0" || (!id.is_empty() && id.bytes().all(|b| b == b'0')) {
        return invalid("reserved_human_id");
    }
    if crate::memory::config::validate_ai_agent_id(id).is_err() {
        return invalid("invalid_agent_id");
    }
    Ok(())
}

/// Shared by CLI, local intake forms and reviewed private chat.
pub fn project_name(root: &Path, projects: &[ProjectRecord]) -> String {
    let slug: String = root
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(50)
        .collect();
    let slug = slug.trim_matches('-');
    if !slug.is_empty() && !projects.iter().any(|p| p.name == slug) {
        return slug.into();
    }
    format!(
        "{}-{}",
        if slug.is_empty() { "project" } else { slug },
        &sha256_hex(&root.to_string_lossy())[..10]
    )
}

pub fn validate_project_name(name: &str) -> Result<()> {
    if crate::orchestrator::validate_project_segment(name).is_err() {
        return invalid("invalid_project_name");
    }
    Ok(())
}

// Existing work orders and proposals compare their JSON, while bound
// operations persist a digest of the normalized parameters.
fn check_request_match<T: PartialEq + ?Sized>(saved: &T, request: &T) -> Result<()> {
    if saved != request {
        return conflict("request_id_conflict");
    }
    Ok(())
}

pub(crate) fn validate_request_id(request: &str) -> Result<()> {
    if request.trim().is_empty() || request.len() > 128 || request.chars().any(char::is_control) {
        return invalid("invalid_request_id");
    }
    Ok(())
}

pub fn validate_git_branch(branch: &str) -> Result<()> {
    if crate::orchestrator::validate_git_branch_name(branch).is_err() {
        return invalid("invalid_branch_name");
    }
    Ok(())
}

pub fn sha256_bytes(raw: &str) -> [u8; 32] {
    let digest = Sha256::digest(raw.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn sha256_hex(raw: &str) -> String {
    hex::encode(sha256_bytes(raw))
}

pub fn mint_random_hex(num_bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf).map_err(|_| Error::Request("csprng_unavailable".into()))?;
    Ok(hex::encode(buf))
}

pub fn integer(value: Option<&Value>, min: i64, max: i64, error: &str) -> Result<i64> {
    match value.and_then(Value::as_i64) {
        Some(n) if (min..=max).contains(&n) => Ok(n),
        _ => invalid(error),
    }
}

pub fn name<'a>(value: Option<&'a Value>, error: &str) -> Result<&'a str> {
    match value.and_then(Value::as_str) {
        Some(s) if !s.is_empty() && s.len() <= 128 => Ok(s),
        _ => invalid(error),
    }
}

#[cfg(test)]
pub(crate) mod test_clock;

fn now_ms() -> i64 {
    #[cfg(test)]
    if let Some(now) = test_clock::current() {
        return now;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn payload(value: Option<&Value>) -> Result<String> {
    match value.map(Value::to_string) {
        Some(s) if s.len() <= 32 * 1024 => Ok(s),
        _ => invalid("invalid_payload"),
    }
}

fn stored_json(s: String) -> rusqlite::Result<Value> {
    serde_json::from_str(&s).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRecord {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub identity: String,
    #[serde(default)]
    pub name_revision: i64,
    pub id: String,
    pub name: String,
    pub credentials_path: String,
    pub lifecycle_status: String,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub sub_model: Option<String>,
    pub pid: Option<i64>,
    #[serde(default)]
    pub subagent_pid: Option<i64>,
    pub host_session_id: Option<String>,
    pub last_heartbeat_ms: Option<i64>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub recovery_attempts: i64,
    #[serde(default)]
    pub recovery_snapshot_json: Option<String>,
    pub project_name: Option<String>,
    pub is_leader: bool,
    pub role: Option<String>,
    pub workspace_path: Option<String>,
    pub branch_name: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMemberRecord {
    pub agent_id: String,
    pub agent_name: String,
    pub project_name: String,
    pub role: String,
    pub is_leader: bool,
    pub harness: String,
    pub model: Option<String>,
    pub sub_model: Option<String>,
    pub lifecycle_status: String,
    pub last_heartbeat_ms: Option<i64>,
    pub workspace_path: String,
    pub branch_name: String,
    pub hired_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub name: String,
    pub location: String,
    pub hub_git_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    pub status: String,
    pub leader_id: Option<String>,
    pub members: Vec<ProjectMemberRecord>,
    pub pending_questions: i64,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HumanQuestionRecord {
    pub id: String,
    pub project_name: String,
    pub asked_by: String,
    pub kind: String,
    pub prompt: String,
    pub options: Option<Value>,
    pub metadata: Option<Value>,
    pub status: String,
    pub answer_text: Option<String>,
    pub answered_by: Option<String>,
    pub submission_id: Option<i64>,
    pub created_ms: i64,
    pub answered_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitGrantRecord {
    pub id: String,
    pub project_name: String,
    pub scope: String,
    pub branch: Option<String>,
    pub operation: String,
    pub granted_by: String,
    pub question_id: Option<String>,
    pub used: bool,
    pub revoked: bool,
    pub created_ms: i64,
    pub used_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentRecord {
    pub id: String,
    pub captain_id: String,
    pub project_name: String,
    pub role: String,
    pub model: Option<String>,
    pub prompt: String,
    pub status: String,
    pub host_session_id: Option<String>,
    #[serde(default)]
    pub external_session_id: Option<String>,
    pub output_summary: Option<String>,
    pub error_text: Option<String>,
    pub last_heartbeat_ms: i64,
    #[serde(default)]
    pub recovery_attempts: i64,
    #[serde(default)]
    pub recovery_snapshot_json: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecJobRecord {
    pub id: String,
    pub owner_agent_id: String,
    pub subagent_id: Option<String>,
    pub project_name: Option<String>,
    pub pgid: Option<i64>,
    pub pid: Option<i64>,
    pub command: String,
    pub cwd: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub log_path: Option<String>,
    pub last_output_ms: i64,
    pub timeout_sec: i64,
    pub created_ms: i64,
    pub finished_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FireGuardStatus {
    pub agent_id: String,
    pub project_name: Option<String>,
    pub workspace_path: Option<String>,
    pub branch_name: Option<String>,
    pub lifecycle_status: String,
    pub active_subagents: i64,
    pub active_exec_jobs: i64,
    pub busy_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreEvent {
    pub project_name: String,
    pub kind: String,
    pub agent_id: Option<String>,
    pub payload: Value,
}

#[derive(Debug, Clone)]
pub struct ControlOutcome {
    pub value: Value,
    pub wake: Option<(Wake, Vec<String>)>,
    pub events: Vec<StoreEvent>,
}

impl ControlOutcome {
    fn plain(value: Value) -> Self {
        Self {
            value,
            wake: None,
            events: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HireAgentCheckedArgs {
    pub agent_id: String,
    pub project_name: String,
    pub harness: String,
    pub is_leader: bool,
    pub role: String,
    pub model: Option<String>,
    pub sub_model: Option<String>,
    pub seat_preference: Option<Value>,
    pub workspace_path: String,
    pub branch_name: String,
    pub expected_instance: Option<String>,
    pub expected_status: Option<String>,
    pub expected_members_count: Option<usize>,
    pub chat_request_id: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ControlCommand {
    AdvanceAssignment,
    ProjectImport(ImportCommand),
    GitOperation {
        project: String,
        command: GitCommand,
    },
    SpawnAgent {
        id: String,
        name: String,
        token_hash: String,
        credentials_path: String,
    },
    GetAgent {
        id: String,
    },
    ListAgents,
    People(Value),
    CheckedAvailability {
        request: Value,
        installed: Vec<&'static str>,
    },
    UpdateAgentRuntime {
        id: String,
        lifecycle_status: Option<String>,
        pid: Option<Option<i64>>,
        host_session_id: Option<Option<String>>,
        last_error: Option<Option<String>>,
    },
    UpdateAgentHostRuntime {
        id: String,
        lifecycle_status: Option<String>,
        pid: Option<Option<i64>>,
        subagent_pid: Option<Option<i64>>,
        host_session_id: Option<Option<String>>,
        last_error: Option<Option<String>>,
        recovery_attempts: Option<i64>,
        recovery_snapshot_json: Option<Option<String>>,
        last_heartbeat_ms: Option<i64>,
        preserve_inactive_status: bool,
        expected_project_name: Option<String>,
        require_paused_status: bool,
    },
    TouchHeartbeat {
        id: String,
        timestamp_ms: Option<i64>,
    },
    CheckFireGuards {
        id: String,
    },
    FireAgent {
        id: String,
    },
    FireAgentChecked {
        id: String,
        expected_project: Option<String>,
        expected_instance: Option<String>,
        force: bool,
        chat_request_id: Option<String>,
    },
    StopAgentChecked {
        id: String,
        expected_project: Option<String>,
        expected_instance: Option<String>,
        chat_request_id: Option<String>,
    },
    KillAgent {
        id: String,
        confirm_id: String,
    },
    KillAgentChecked {
        id: String,
        confirm_id: String,
        expected_identity: Option<String>,
        expected_revision: Option<i64>,
        chat_request_id: Option<String>,
    },
    CreateProject {
        name: String,
        location: String,
        hub_git_path: String,
    },
    CreateProjectChecked {
        name: String,
        location: String,
        hub_git_path: String,
        workspace_mode: String,
        pending_staffing: Option<Value>,
        chat_request_id: String,
    },
    GetProject {
        name: String,
    },
    Work(WorkCommand),
    GetWorkQueue {
        name: String,
    },
    ListProjects,
    SetProjectLeader {
        project_name: String,
        agent_id: String,
    },
    SetProjectLeaderChecked {
        project_name: String,
        agent_id: String,
        expected_instance: Option<String>,
        expected_leader: Option<Option<String>>,
        chat_request_id: Option<String>,
    },
    SetProjectStatus {
        project_name: String,
        status: String,
    },
    SetProjectStatusChecked {
        project_name: String,
        status: String,
        expected_instance: Option<String>,
        expected_status: Option<String>,
        expected_board_version: Option<u64>,
        expected_residents: Option<usize>,
        expected_active_runs: Option<usize>,
        chat_request_id: Option<String>,
    },
    DeleteProject {
        project_name: String,
        force: bool,
    },
    DeleteProjectChecked {
        project_name: String,
        force: bool,
        expected_instance: Option<String>,
        expected_status: Option<String>,
        expected_board_version: Option<u64>,
        expected_residents: Option<usize>,
        chat_request_id: Option<String>,
    },
    HireAgent {
        agent_id: String,
        project_name: String,
        harness: String,
        is_leader: bool,
        role: String,
        model: Option<String>,
        sub_model: Option<String>,
        workspace_path: String,
        branch_name: String,
    },
    HireAgentChecked(Box<HireAgentCheckedArgs>),
    RollbackHire {
        agent_id: String,
        project_name: String,
        restored_leader_id: Option<String>,
        chat_request_id: Option<String>,
    },
    SwitchAgent {
        agent_id: String,
        harness: Option<String>,
        model: Option<Option<String>>,
        sub_model: Option<Option<String>>,
    },
    SendHumanMessage {
        project_name: String,
        request_id: String,
        payload: Value,
    },
    ListQuestions {
        project_name: String,
        status: Option<String>,
    },
    AnswerQuestion {
        project_name: String,
        expected_instance: Option<String>,
        question_id: String,
        answer_text: String,
        grant_git_once: Option<(String, Option<String>)>,
        grant_git_branch: Option<(String, String)>,
    },
    CreateGitGrant {
        id: String,
        project_name: String,
        scope: String,
        branch: Option<String>,
        operation: String,
        question_id: Option<String>,
    },
    CheckGitGrant {
        project_name: String,
        operation: String,
        branch: Option<String>,
    },
    ConsumeGitGrant {
        project_name: String,
        operation: String,
        branch: Option<String>,
    },
    RevokeGitGrant {
        project_name: String,
        grant_id: String,
    },
    ListGitGrants {
        project_name: String,
    },
    RequestGitMerge {
        agent_id: String,
        branch: Option<String>,
        summary: String,
        blocking: bool,
        request_id: Option<String>,
        question_id: Option<String>,
    },
    UpsertSubagent {
        id: String,
        captain_id: String,
        project_name: String,
        role: String,
        model: Option<String>,
        prompt: String,
        status: String,
        host_session_id: Option<String>,
    },
    UpdateSubagentStatus {
        id: String,
        status: String,
        host_session_id: Option<String>,
        output_summary: Option<String>,
        error_text: Option<String>,
    },
    UpdateSubagentRuntime {
        id: String,
        status: Option<String>,
        host_session_id: Option<Option<String>>,
        external_session_id: Option<Option<String>>,
        output_summary: Option<Option<String>>,
        error_text: Option<Option<String>>,
        last_heartbeat_ms: Option<i64>,
        recovery_attempts: Option<i64>,
        recovery_snapshot_json: Option<Option<String>>,
    },
    SubagentSpawn {
        captain_id: String,
        role: String,
        prompt: String,
        model: Option<String>,
    },
    SubagentStatus {
        captain_id: String,
        subagent_id: Option<String>,
        status: Option<String>,
    },
    SubagentOutput {
        captain_id: String,
        subagent_id: String,
    },
    SubagentCancel {
        captain_id: String,
        subagent_id: String,
    },
    CancelAgentSubagents {
        captain_id: String,
        reason: Option<String>,
    },
    GetSubagent {
        id: String,
    },
    RecordHumanAlert {
        project_name: String,
        asked_by: String,
        prompt: String,
        metadata: Option<Value>,
    },
    ClaimQueuedSubagent {
        captain_id: String,
    },
    ListSubagents {
        captain_id: Option<String>,
        project_name: Option<String>,
        status: Option<String>,
    },
    UpsertExecJob {
        id: String,
        owner_agent_id: String,
        subagent_id: Option<String>,
        project_name: Option<String>,
        pgid: Option<i64>,
        pid: Option<i64>,
        command: String,
        cwd: String,
        timeout_sec: i64,
        log_path: Option<String>,
    },
    UpdateExecJob {
        id: String,
        status: String,
        exit_code: Option<i64>,
        last_output_ms: Option<i64>,
    },
    ListExecJobs {
        owner_agent_id: Option<String>,
        project_name: Option<String>,
        status: Option<String>,
    },
    ReconcileStaleExecJobs,
    MintSessionNonce {
        agent_id: String,
        project_name: String,
        role: String,
        harness: String,
        ttl_ms: i64,
    },
    VerifyAndConsumeNonce {
        nonce: String,
        agent_id: Option<String>,
        project_name: Option<String>,
        role: Option<String>,
        harness: Option<String>,
    },
    RevokeSessionNonces {
        agent_id: String,
    },
    RevokeSessionNonce {
        agent_id: String,
        nonce: String,
    },
    ResolveAgentWorkspace {
        id: String,
    },
    ChatPlanStep {
        request_id: String,
        step: String,
        write: Option<Value>,
        delete: bool,
    },
}

pub struct Store {
    db: Connection,
    capacity: i64,
    roster: BTreeSet<String>,
    schedule_replay: Option<work::replay::History>,
    move_once: bool,
    cross_priority: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Mail,
    Exchange,
    Complete,
    Direct,
}

pub type Outcome = (Value, Option<(Wake, Vec<String>)>);
pub type EventOutcome = (Value, Option<(Wake, Vec<String>)>, Vec<StoreEvent>);

enum SenderScope {
    LegacyRoster,
    ManagedProject {
        project_name: String,
        is_leader: bool,
    },
}

fn table_has_column(db: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cols.iter().any(|c| c == column))
}

impl Store {
    pub fn open(path: &Path, capacity: i64, roster: BTreeSet<String>) -> rusqlite::Result<Self> {
        let mut store = Self::open_schema(path, capacity, roster)?;
        work::assignment::install(&store.db, path)?;
        work::reconcile_online(&mut store.db)?;
        Ok(store)
    }

    // Offline upgrades and isolated restores verify the original business
    // rows before a live mailbox can reconcile them. Never expose the
    // unreconciled Store to a caller.
    pub(crate) fn migrate_offline(path: &Path) -> rusqlite::Result<()> {
        Self::open_schema(path, 256, BTreeSet::new()).map(drop)
    }

    fn open_schema(
        path: &Path,
        capacity: i64,
        mut roster: BTreeSet<String>,
    ) -> rusqlite::Result<Self> {
        let mut db = Connection::open(path)?;
        database::before_write(&db, Kind::Mailbox)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS submissions (
                 id INTEGER PRIMARY KEY, sender TEXT NOT NULL, request_id TEXT NOT NULL,
                 destination TEXT NOT NULL, payload TEXT NOT NULL, reply_to INTEGER,
                 thread_id INTEGER, created_ms INTEGER NOT NULL, UNIQUE(sender, request_id)
             );
             CREATE TABLE IF NOT EXISTS messages (
                 id INTEGER PRIMARY KEY, submission INTEGER NOT NULL REFERENCES submissions(id),
                 recipient TEXT NOT NULL, read_ms INTEGER
             );
             CREATE INDEX IF NOT EXISTS pending ON messages(recipient, id) WHERE read_ms IS NULL;
             CREATE INDEX IF NOT EXISTS submitted ON messages(submission, id);
             CREATE TABLE IF NOT EXISTS meetings (
                 id TEXT PRIMARY KEY, creator TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 1
             );
             CREATE TABLE IF NOT EXISTS attendees (
                 meeting TEXT NOT NULL REFERENCES meetings(id), agent TEXT NOT NULL,
                 ready INTEGER NOT NULL DEFAULT 0, summary TEXT,
                 PRIMARY KEY(meeting, agent)
             );
             CREATE INDEX IF NOT EXISTS meeting_unready ON attendees(meeting) WHERE ready=0;
             CREATE INDEX IF NOT EXISTS meeting_unsubmitted ON attendees(meeting) WHERE summary IS NULL;",
        )?;

        if !table_has_column(&db, "submissions", "project_name")? {
            db.execute_batch("ALTER TABLE submissions ADD COLUMN project_name TEXT;")?;
        }
        if !table_has_column(&db, "meetings", "project_name")? {
            db.execute_batch("ALTER TABLE meetings ADD COLUMN project_name TEXT;")?;
        }

        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_submissions_project ON submissions(project_name, id);
             CREATE INDEX IF NOT EXISTS idx_meetings_project ON meetings(project_name);

             CREATE TABLE IF NOT EXISTS agents (
                 id TEXT PRIMARY KEY CHECK(
                     length(id) BETWEEN 1 AND 18
                     AND substr(id, 1, 1) BETWEEN '1' AND '9'
                     AND id NOT GLOB '*[^0-9]*'
                 ),
                 name TEXT NOT NULL,
                 token_hash TEXT NOT NULL UNIQUE,
                 credentials_path TEXT NOT NULL,
                 lifecycle_status TEXT NOT NULL DEFAULT 'idle' CHECK(
                     lifecycle_status IN ('idle', 'starting', 'running', 'paused', 'degraded', 'failed', 'stopped')
                 ),
                 harness TEXT CHECK(harness IS NULL OR harness IN ('codex', 'dsh', 'agy', 'pi')),
                 model TEXT,
                 sub_model TEXT,
                 pid INTEGER,
                 host_session_id TEXT,
                 last_heartbeat_ms INTEGER,
                 last_error TEXT,
                 created_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS projects (
                 name TEXT PRIMARY KEY,
                 location TEXT NOT NULL,
                 hub_git_path TEXT NOT NULL,
                 status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active', 'paused', 'aborted', 'deleted')),
                 leader_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
                 created_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS project_plans (
                 project_name TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,
                 plan TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS project_members (
                 agent_id TEXT PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
                 project_name TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
                 role TEXT NOT NULL DEFAULT '',
                 is_leader INTEGER NOT NULL DEFAULT 0 CHECK(is_leader IN (0, 1)),
                 harness TEXT NOT NULL CHECK(harness IN ('codex', 'dsh', 'agy', 'pi')),
                 model TEXT,
                 sub_model TEXT,
                 workspace_path TEXT NOT NULL,
                 branch_name TEXT NOT NULL,
                 hired_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_project_members_project ON project_members(project_name);
             CREATE UNIQUE INDEX IF NOT EXISTS idx_project_single_leader ON project_members(project_name) WHERE is_leader = 1;

             CREATE TABLE IF NOT EXISTS human_questions (
                 id TEXT PRIMARY KEY,
                 project_name TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
                 asked_by TEXT NOT NULL,
                 kind TEXT NOT NULL DEFAULT 'clarification' CHECK(kind IN ('clarification', 'decision', 'git_merge', 'git_push', 'alert')),
                 prompt TEXT NOT NULL,
                 options_json TEXT,
                 metadata_json TEXT,
                 status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending', 'answered', 'cancelled')),
                 answer_text TEXT,
                 answered_by TEXT,
                 submission_id INTEGER REFERENCES submissions(id),
                 created_ms INTEGER NOT NULL,
                 answered_ms INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_human_questions_project_status ON human_questions(project_name, status, created_ms);

             CREATE TABLE IF NOT EXISTS git_grants (
                 id TEXT PRIMARY KEY,
                 project_name TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
                 scope TEXT NOT NULL CHECK(scope IN ('once', 'branch')),
                 branch TEXT,
                 operation TEXT NOT NULL DEFAULT 'merge_to_origin' CHECK(operation IN ('merge_to_origin', 'push_remote', 'all')),
                 granted_by TEXT NOT NULL DEFAULT '0',
                 question_id TEXT REFERENCES human_questions(id) ON DELETE SET NULL,
                 used INTEGER NOT NULL DEFAULT 0 CHECK(used IN (0, 1)),
                 revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0, 1)),
                 created_ms INTEGER NOT NULL,
                 used_ms INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_git_grants_project ON git_grants(project_name, revoked, used);

             CREATE TABLE IF NOT EXISTS subagents (
                 id TEXT PRIMARY KEY,
                 captain_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
                 project_name TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
                 role TEXT NOT NULL CHECK(role IN ('reader', 'reviewer', 'worker')),
                 model TEXT,
                 prompt TEXT NOT NULL,
                 status TEXT NOT NULL DEFAULT 'queued' CHECK(status IN ('queued', 'running', 'completed', 'failed', 'cancelled')),
                 host_session_id TEXT,
                 output_summary TEXT,
                 error_text TEXT,
                 last_heartbeat_ms INTEGER NOT NULL,
                 created_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_subagents_captain_status ON subagents(captain_id, status);

             CREATE TABLE IF NOT EXISTS exec_jobs (
                 id TEXT PRIMARY KEY,
                 owner_agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
                 subagent_id TEXT REFERENCES subagents(id) ON DELETE SET NULL,
                 project_name TEXT REFERENCES projects(name) ON DELETE CASCADE,
                 pgid INTEGER,
                 pid INTEGER,
                 command TEXT NOT NULL,
                 cwd TEXT NOT NULL,
                 status TEXT NOT NULL DEFAULT 'running' CHECK(status IN ('running', 'completed', 'failed', 'killed', 'timed_out')),
                 exit_code INTEGER,
                 log_path TEXT,
                 last_output_ms INTEGER NOT NULL,
                 timeout_sec INTEGER NOT NULL,
                 created_ms INTEGER NOT NULL,
                 finished_ms INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_exec_jobs_owner_status ON exec_jobs(owner_agent_id, status);

             CREATE TABLE IF NOT EXISTS session_nonces (
                 nonce_hash TEXT PRIMARY KEY,
                 agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
                 project_name TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
                 role TEXT NOT NULL DEFAULT 'captain' CHECK(role IN ('captain', 'subagent')),
                 harness TEXT NOT NULL CHECK(harness IN ('codex', 'dsh', 'agy', 'pi')),
                 issued_ms INTEGER NOT NULL,
                 expires_ms INTEGER NOT NULL,
                 consumed_ms INTEGER,
                 revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0, 1))
             );
             CREATE INDEX IF NOT EXISTS idx_session_nonces_agent ON session_nonces(agent_id, revoked);",
        )?;

        let hq_sql: Option<String> = db
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='human_questions'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if hq_sql
            .as_deref()
            .is_some_and(|s| s.contains("REFERENCES agents(id)"))
        {
            db.execute_batch(
                "PRAGMA foreign_keys=OFF;
                 BEGIN;
                 CREATE TABLE human_questions_new (
                     id TEXT PRIMARY KEY,
                     project_name TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
                     asked_by TEXT NOT NULL,
                     kind TEXT NOT NULL DEFAULT 'clarification' CHECK(kind IN ('clarification', 'decision', 'git_merge', 'git_push', 'alert')),
                     prompt TEXT NOT NULL,
                     options_json TEXT,
                     metadata_json TEXT,
                     status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending', 'answered', 'cancelled')),
                     answer_text TEXT,
                     answered_by TEXT,
                     submission_id INTEGER REFERENCES submissions(id),
                     created_ms INTEGER NOT NULL,
                     answered_ms INTEGER
                 );
                 INSERT INTO human_questions_new
                 SELECT id, project_name, asked_by, kind, prompt, options_json, metadata_json,
                        status, answer_text, answered_by, submission_id, created_ms, answered_ms
                 FROM human_questions;
                 DROP TABLE human_questions;
                 ALTER TABLE human_questions_new RENAME TO human_questions;
                 CREATE INDEX IF NOT EXISTS idx_human_questions_project_status ON human_questions(project_name, status, created_ms);
                 COMMIT;
                 PRAGMA foreign_keys=ON;",
            )?;
        }

        let gg_sql: Option<String> = db
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='git_grants'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if gg_sql.as_deref().is_some_and(|s| {
            s.contains("REFERENCES human_questions(id)") && !s.contains("ON DELETE SET NULL")
        }) {
            db.execute_batch(
                "PRAGMA foreign_keys=OFF;
                 BEGIN;
                 CREATE TABLE git_grants_new (
                     id TEXT PRIMARY KEY,
                     project_name TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
                     scope TEXT NOT NULL CHECK(scope IN ('once', 'branch')),
                     branch TEXT,
                     operation TEXT NOT NULL DEFAULT 'merge_to_origin' CHECK(operation IN ('merge_to_origin', 'push_remote', 'all')),
                     granted_by TEXT NOT NULL DEFAULT '0',
                     question_id TEXT REFERENCES human_questions(id) ON DELETE SET NULL,
                     used INTEGER NOT NULL DEFAULT 0 CHECK(used IN (0, 1)),
                     revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0, 1)),
                     created_ms INTEGER NOT NULL,
                     used_ms INTEGER
                 );
                 INSERT INTO git_grants_new
                 SELECT id, project_name, scope, branch, operation, granted_by, question_id,
                        used, revoked, created_ms, used_ms
                 FROM git_grants;
                 DROP TABLE git_grants;
                 ALTER TABLE git_grants_new RENAME TO git_grants;
                 CREATE INDEX IF NOT EXISTS idx_git_grants_project ON git_grants(project_name, revoked, used);
                 COMMIT;
                 PRAGMA foreign_keys=ON;",
            )?;
        }

        if !table_has_column(&db, "agents", "subagent_pid")? {
            db.execute_batch("ALTER TABLE agents ADD COLUMN subagent_pid INTEGER;")?;
        }
        if !table_has_column(&db, "agents", "recovery_attempts")? {
            db.execute_batch(
                "ALTER TABLE agents ADD COLUMN recovery_attempts INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        if !table_has_column(&db, "agents", "recovery_snapshot_json")? {
            db.execute_batch("ALTER TABLE agents ADD COLUMN recovery_snapshot_json TEXT;")?;
        }
        if !table_has_column(&db, "subagents", "external_session_id")? {
            db.execute_batch("ALTER TABLE subagents ADD COLUMN external_session_id TEXT;")?;
        }
        if !table_has_column(&db, "subagents", "recovery_attempts")? {
            db.execute_batch(
                "ALTER TABLE subagents ADD COLUMN recovery_attempts INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        if !table_has_column(&db, "subagents", "recovery_snapshot_json")? {
            db.execute_batch("ALTER TABLE subagents ADD COLUMN recovery_snapshot_json TEXT;")?;
        }

        {
            let mut stmt = db.prepare("SELECT id FROM agents ORDER BY id")?;
            let persisted = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in persisted {
                roster.insert(id);
            }
        }

        work::initialize(&db)?;
        queue::initialize(&mut db)?;
        database::finish(&db, Kind::Mailbox)?;
        git_operations::initialize(&mut db)?;
        project_imports::initialize(&mut db)?;
        work::initialize_secretary(&mut db, &roster)?;
        work::initialize_snapshots(&mut db)?;
        work::initialize_baselines(&mut db)?;
        work::initialize_migrations(&mut db)?;
        work::initialize_runs(&mut db)?;
        work::initialize_compositions(&mut db)?;
        work::initialize_resolutions(&mut db)?;
        work::initialize_versions(&mut db)?;
        work::initialize_deliveries(&mut db)?;
        crate::storage::maintenance::initialize(&mut db)?;
        crate::storage::restore::handover::initialize(&mut db)?;
        work::initialize_environments(&mut db)?;
        work::initialize_secretary_goals(&mut db)?;
        work::initialize_followups(&mut db)?;
        work::initialize_delivery_plans(&mut db)?;
        work::initialize_models(&mut db)?;
        work::roles::initialize_roles(&mut db)?;
        work::initialize_meetings(&mut db)?;
        people::initialize(&mut db)?;
        // The roster file, unlike the managed catalogue, is supplied anew on
        // each launch. Do not persist removed contacts or invent agent rows.
        db.execute_batch(
            "CREATE TEMP TABLE roster_contacts(
                agent TEXT PRIMARY KEY,identity TEXT NOT NULL,display_name TEXT NOT NULL);
             CREATE TEMP VIEW contact_directory AS
                SELECT agent,identity,display_name FROM main.person_profiles
                UNION ALL SELECT agent,identity,display_name FROM roster_contacts;",
        )?;
        work::initialize_drafts(&mut db)?;
        work::initialize_staffing(&mut db)?;
        work::shortages::initialize(&mut db)?;
        work::grants::initialize(&mut db)?;
        work::initialize_delegation(&mut db)?;
        work::initialize_proposals(&mut db)?;
        work::roles::initialize_effort(&mut db)?;
        work::groups::initialize_groups(&mut db)?;
        db.execute(
            "UPDATE mpa_format SET min_writer=?1 WHERE slot=1 AND min_writer<?1",
            [database::REVIEW_WRITER],
        )?;
        plan::delivery::initialize(&mut db)?;
        work::direct::initialize(&mut db)?;
        work::direct::dialogue::initialize(&mut db)?;
        work::interaction::initialize(&mut db)?;
        work::continuation::initialize(&mut db)?;
        work::initialize_briefing(&mut db)?;
        work::initialize_presence(&mut db)?;
        work::initialize_manager_reviews(&mut db)?;
        work::personal::initialize(&mut db)?;
        database::dispatch::initialize(&mut db)?;
        work::direct::dialogue::initialize_reply_scopes(&mut db)?;
        work::migration::initialize(&mut db).map_err(|err| match err {
            Error::Storage(db) => db,
            other => rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(other),
            ),
        })?;
        work::initialize_overview(&db)?;
        work::initialize_resident_inbox(&mut db)?;
        let cross_priority = std::env::var("MPA_CROSS_PRIORITY").as_deref() == Ok("on");
        if cross_priority {
            work::initialize_cross_priority(&db)?;
        }
        Ok(Self {
            db,
            capacity,
            roster,
            schedule_replay: work::replay::History::configured(),
            move_once: std::env::var("MPA_MOVE_ONCE").as_deref() == Ok("on"),
            cross_priority,
        })
    }

    pub fn bind_static_contacts(&mut self, roster: &BTreeMap<String, [u8; 32]>) -> Result<()> {
        let managed = self.load_agent_auth()?;
        let tx = self.db.transaction()?;
        let service = work::secretary_id(&tx)?;
        for (id, digest) in roster {
            if let Some(existing) = managed.get(id) {
                if existing != digest {
                    return conflict("roster_identity_collision");
                }
                continue;
            }
            // Scope this public identifier to one installation, ID and
            // credential binding. Never expose the login token or its digest.
            let alias = sha256_hex(&format!(
                "mpa/contact/v1/{service}/{id}/{}",
                hex::encode(digest)
            ));
            tx.execute(
                "INSERT INTO roster_contacts VALUES(?,?,?)",
                params![id, format!("roster-{alias}"), format!("Agent #{id}")],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_agent_auth(&self) -> rusqlite::Result<BTreeMap<String, [u8; 32]>> {
        let mut stmt = self
            .db
            .prepare("SELECT id, token_hash FROM agents ORDER BY id")?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = BTreeMap::new();
        for (id, hash_hex) in rows {
            if let Ok(bytes) = hex::decode(&hash_hex) {
                if bytes.len() == 32 {
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(&bytes);
                    out.insert(id, arr);
                }
            }
        }
        Ok(out)
    }

    pub fn execute(&mut self, agent: &str, req: &Value) -> Result<Outcome> {
        let (val, wake, _) = self.execute_with_events(agent, req)?;
        Ok((val, wake))
    }

    pub fn execute_with_events(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let mut out = self.channel_action(agent, req)?;
        if matches!(
            req["op"].as_str(),
            Some(
                "whoami" | "project_plan" | "project_info" | "project_peers" | "receive" | "inbox"
            )
        ) {
            work::direct::remind(&self.db, agent, &mut out.0)?;
        }
        Ok(out)
    }

    fn channel_action(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        match req["op"].as_str() {
            Some("whoami") => Ok((json!({"agent_id":agent}), None, Vec::new())),
            Some("send")
                if req["payload"]["kind"] == "project_assignment"
                    && matches!(
                        Self::sender_scope(&self.db, agent)?,
                        SenderScope::ManagedProject { .. }
                    ) =>
            {
                invalid("use_project_assign")
            }
            Some("contacts") => Ok((
                work::address::directory(&self.db, agent, &req["request"])?,
                None,
                Vec::new(),
            )),
            Some("direct") => {
                let result = self.direct_messages(agent, &req["request"])?;
                Ok((result.value, result.wake, result.events))
            }
            Some("send") => self.send(agent, req),
            Some("receive") => Ok((self.receive(agent, req)?, None, Vec::new())),
            Some("inbox") => {
                let pending: i64 = self.db.query_row(
                    "SELECT count(*) FROM messages WHERE recipient=? AND read_ms IS NULL",
                    [agent],
                    |row| row.get(0),
                )?;
                Ok((
                    json!({"agent_id": agent, "pending": pending, "capacity": self.capacity}),
                    None,
                    Vec::new(),
                ))
            }
            Some("ack") => Ok((self.ack(agent, req)?, None, Vec::new())),
            Some(
                "meeting_create" | "meeting_ready" | "meeting_summary" | "meeting_status"
                | "meeting_summaries",
            ) => self.meeting(agent, req),
            Some(
                "requirement_meeting_capability"
                | "requirement_meeting_get"
                | "requirement_meeting_submit",
            ) => self.requirement_meeting(agent, req),
            Some("project_plan" | "project_assign") => self.project_plan(agent, req),
            Some("project_info") => Ok((self.op_project_info(agent)?, None, Vec::new())),
            Some("project_peers") => Ok((self.op_project_peers(agent)?, None, Vec::new())),
            Some("ask_human") => self.op_ask_human(agent, req),
            Some("question_status") => Ok((self.op_question_status(agent, req)?, None, Vec::new())),
            Some("mpa_git_grants") => Ok((self.op_mpa_git_grants(agent)?, None, Vec::new())),
            Some("mpa_git_check") => Ok((self.op_mpa_git_check(agent, req)?, None, Vec::new())),
            Some("mpa_git_consume") => self.op_mpa_git_consume(agent, req),
            Some("mpa_git_request") => self.op_mpa_git_request(agent, req),
            Some("mpa_git_request_merge") => self.op_mpa_git_request_merge(agent, req),
            Some("subagent_spawn") => self.op_subagent_spawn(agent, req),
            Some("subagent_status") => Ok((self.op_subagent_status(agent, req)?, None, Vec::new())),
            Some("subagent_output") => Ok((self.op_subagent_output(agent, req)?, None, Vec::new())),
            Some("subagent_cancel") => self.op_subagent_cancel(agent, req),
            _ => invalid("unknown_operation"),
        }
    }

    fn is_project_leader_degraded(conn: &Connection, project_name: &str) -> Result<bool> {
        conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM projects p
                 JOIN agents a ON a.id = p.leader_id
                 WHERE p.name = ?1 AND a.lifecycle_status IN ('degraded', 'failed')
             )",
            [project_name],
            |r| r.get(0),
        )
        .map_err(Into::into)
    }

    fn sender_scope(conn: &Connection, agent: &str) -> Result<SenderScope> {
        let member = conn
            .query_row(
                "SELECT project_name, is_leader FROM project_members WHERE agent_id = ?1",
                [agent],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        if let Some((project_name, is_leader)) = member {
            return Ok(SenderScope::ManagedProject {
                project_name,
                is_leader,
            });
        }
        let is_managed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents) OR EXISTS(SELECT 1 FROM projects)",
            [],
            |row| row.get(0),
        )?;
        if is_managed {
            return invalid("agent_not_in_project");
        }
        Ok(SenderScope::LegacyRoster)
    }

    fn mail_receipt(db: &Connection, id: i64, thread: i64) -> Result<EventOutcome> {
        let mut query =
            db.prepare_cached("SELECT id, recipient FROM messages WHERE submission=? ORDER BY id")?;
        let rows = query
            .query_map([id], |r| {
                Ok(json!({"id": r.get::<_, i64>(0)?, "recipient": r.get::<_, String>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((
            json!({"thread_id": thread, "messages": rows}),
            None,
            Vec::new(),
        ))
    }

    fn send(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let destination = name(req.get("to"), "unknown_recipient")?;
        let key = name(req.get("request_id"), "invalid_request_id")?;
        let content = payload(req.get("payload"))?;
        let reply = req
            .get("reply_to")
            .map(|value| integer(Some(value), 1, i64::MAX, "invalid_reply_to"))
            .transpose()?;
        let tx = self.db.transaction()?;
        let prior = tx
            .query_row(
                "SELECT id, destination, payload, reply_to, coalesce(thread_id, id)
             FROM submissions WHERE sender=? AND request_id=?",
                params![agent, key],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        if let Some((id, previous_to, previous_content, previous_reply, thread)) = prior {
            if (destination, &content, reply)
                != (previous_to.as_str(), &previous_content, previous_reply)
            {
                return invalid("request_id_conflict");
            }
            return Self::mail_receipt(&tx, id, thread);
        }

        let scope = Self::sender_scope(&tx, agent)?;
        let (targets, project_name): (Vec<String>, Option<String>) = match &scope {
            SenderScope::LegacyRoster => {
                let list = if destination == "*" {
                    self.roster
                        .iter()
                        .filter(|id| id.as_str() != agent)
                        .cloned()
                        .collect()
                } else if destination != agent && self.roster.contains(destination) {
                    vec![destination.into()]
                } else {
                    vec![]
                };
                (list, None)
            }
            SenderScope::ManagedProject {
                project_name,
                is_leader,
            } => {
                if destination == "0" {
                    if Self::is_project_leader_degraded(&tx, project_name)? {
                        return conflict("leader_degraded");
                    }
                    if !*is_leader {
                        return invalid("only_leader_can_message_human");
                    }
                    (vec!["0".into()], Some(project_name.clone()))
                } else if destination == "*" {
                    let mut stmt = tx.prepare_cached(
                        "SELECT agent_id FROM project_members
                         WHERE project_name = ?1 AND agent_id != ?2
                         ORDER BY agent_id",
                    )?;
                    let list = stmt
                        .query_map(params![project_name, agent], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    (list, Some(project_name.clone()))
                } else if destination == agent {
                    (vec![], Some(project_name.clone()))
                } else {
                    let exists: bool = tx.query_row(
                        "SELECT EXISTS(
                             SELECT 1 FROM project_members
                             WHERE project_name = ?1 AND agent_id = ?2
                         )",
                        params![project_name, destination],
                        |r| r.get(0),
                    )?;
                    if exists {
                        (vec![destination.into()], Some(project_name.clone()))
                    } else {
                        (vec![], Some(project_name.clone()))
                    }
                }
            }
        };

        if targets.is_empty() {
            return invalid("unknown_recipient");
        }
        let thread: Option<i64> = match reply {
            Some(id) if destination != "*" => {
                let thread = tx.query_row(
                    "SELECT coalesce(s.thread_id, s.id) FROM messages m JOIN submissions s ON s.id=m.submission
                     WHERE m.id=? AND m.recipient=? AND s.sender=?", params![id, agent, destination],
                    |row| row.get(0),
                ).optional()?;
                if thread.is_none() {
                    return invalid("invalid_reply_to");
                }
                thread
            }
            Some(_) => return invalid("invalid_reply_to"),
            None => None,
        };
        {
            let mut check = tx.prepare_cached(
                "SELECT 1 FROM messages WHERE recipient=? AND read_ms IS NULL LIMIT 1 OFFSET ?",
            )?;
            for target in &targets {
                // Human ID "0" is consumed via REST/SSE/CLI and must never block Leader sends on capacity.
                if target == "0" {
                    continue;
                }
                if check.exists(params![target, self.capacity - 1])? {
                    return invalid(&format!("inbox_full:{target}"));
                }
            }
        }
        let ts = now_ms();
        tx.execute(
            "INSERT INTO submissions(sender, request_id, destination, payload, reply_to, thread_id, created_ms, project_name)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![agent, key, destination, content, reply, thread, ts, project_name],
        )?;
        let id = tx.last_insert_rowid();
        if req["payload"]["kind"] == "project_assignment" {
            if let Some(project) = &project_name {
                plan::delivery::bind(&tx, project, id, &req["payload"])?;
            }
        }
        if destination == "0" && project_name.is_some() {
            people::sign_work_report(&tx, id)?;
        }
        let mut messages = Vec::with_capacity(targets.len());
        {
            let mut insert =
                tx.prepare_cached("INSERT INTO messages(submission, recipient) VALUES (?, ?)")?;
            for target in &targets {
                insert.execute(params![id, target])?;
                messages.push(json!({"id": tx.last_insert_rowid(), "recipient": target}));
            }
        }
        tx.commit()?;

        let mut events = Vec::new();
        if let Some(proj) = project_name {
            let kind = if destination == "0" {
                "agent_message_to_human"
            } else {
                "agent_message"
            };
            events.push(StoreEvent {
                project_name: proj,
                kind: kind.into(),
                agent_id: Some(agent.to_owned()),
                payload: json!({
                    "submission_id": id,
                    "thread_id": thread.unwrap_or(id),
                    "sender": agent,
                    "to": destination,
                    "targets": targets,
                    "payload": serde_json::from_str::<Value>(&content).unwrap_or(Value::String(content)),
                }),
            });
        }
        Ok((
            json!({"thread_id": thread.unwrap_or(id), "messages": messages}),
            Some((Wake::Mail, targets)),
            events,
        ))
    }

    fn receive(&self, agent: &str, req: &Value) -> Result<Value> {
        let limit = integer(
            Some(req.get("limit").unwrap_or(&json!(16))),
            1,
            32,
            "invalid_limit",
        )?;
        let after = match req.get("after_id") {
            Some(value) => integer(Some(value), 0, i64::MAX, "invalid_after_id")?,
            None => 0,
        };
        let mut query = self.db.prepare_cached(
            "SELECT m.id, s.sender, coalesce(s.thread_id, s.id), s.reply_to, s.payload, s.created_ms
             FROM messages m JOIN submissions s ON s.id=m.submission
             WHERE m.recipient=? AND m.id>? AND m.read_ms IS NULL ORDER BY m.id LIMIT ?",
        )?;
        let rows = query.query_map(params![agent, after, limit], |r| {
            Ok(json!({"id":r.get::<_, i64>(0)?, "sender":r.get::<_, String>(1)?, "recipient":agent,
                "thread_id":r.get::<_, i64>(2)?, "reply_to":r.get::<_, Option<i64>>(3)?,
                "payload":stored_json(r.get(4)?)?, "created_ms":r.get::<_, i64>(5)?}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"messages": rows}))
    }

    fn ack(&mut self, agent: &str, req: &Value) -> Result<Value> {
        let Some(ids) = req["ids"]
            .as_array()
            .filter(|ids| (1..=32).contains(&ids.len()))
        else {
            return invalid("invalid_ids");
        };
        let tx = self.db.transaction()?;
        let now = now_ms();
        {
            let mut update = tx.prepare_cached(
                "UPDATE messages SET read_ms=coalesce(read_ms, ?) WHERE id=? AND recipient=?",
            )?;
            for item in ids {
                let id = integer(Some(item), 1, i64::MAX, "invalid_ids")?;
                if update.execute(params![now, id, agent])? == 0 {
                    return invalid("unknown_message");
                }
            }
        }
        tx.commit()?;
        Ok(json!({"acked": ids}))
    }

    fn meeting(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let id = name(req.get("meeting_id"), "invalid_meeting_id")?;
        let op = req["op"].as_str().unwrap();
        let mut meeting_project: Option<String> = None;
        let members = if op == "meeting_create" {
            let (m, proj) = self.participants(agent, req.get("participants"))?;
            meeting_project = proj;
            Some(m)
        } else {
            None
        };
        let tx = self.db.transaction()?;
        let existing = tx
            .query_row(
                "SELECT creator, revision, project_name FROM meetings WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        if existing.is_none()
            && id
                .strip_prefix("RM-")
                .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return invalid("reserved_meeting_id");
        }
        let mut wake = None;
        let mut revision;
        let mut events = Vec::new();
        if let Some(members) = members {
            if let Some((owner, previous, prev_proj)) = existing {
                let mut query = tx.prepare_cached("SELECT agent FROM attendees WHERE meeting=?")?;
                let current = query
                    .query_map([id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<BTreeSet<_>>>()?;
                if owner != agent || current != members || prev_proj != meeting_project {
                    return invalid("meeting_id_conflict");
                }
                revision = previous;
            } else {
                tx.execute(
                    "INSERT INTO meetings(id, creator, project_name) VALUES (?, ?, ?)",
                    params![id, agent, meeting_project],
                )?;
                let mut insert =
                    tx.prepare_cached("INSERT INTO attendees(meeting, agent) VALUES (?, ?)")?;
                for member in &members {
                    insert.execute(params![id, member])?;
                }
                revision = 1;
                if let Some(ref proj) = meeting_project {
                    events.push(StoreEvent {
                        project_name: proj.clone(),
                        kind: "meeting_created".into(),
                        agent_id: Some(agent.to_owned()),
                        payload: json!({
                            "meeting_id": id,
                            "creator": agent,
                            "participants": members,
                        }),
                    });
                }
            }
        } else {
            let Some((_, previous, existing_proj)) = existing else {
                return invalid("unknown_meeting");
            };
            meeting_project = existing_proj;
            revision = previous;
            let member = tx
                .query_row(
                    "SELECT ready, CASE WHEN ?3 THEN summary END FROM attendees
                     WHERE meeting=?1 AND agent=?2",
                    params![id, agent, op == "meeting_summary"],
                    |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            let Some((ready, previous_summary)) = member else {
                return invalid("unknown_meeting");
            };
            if op == "meeting_ready" && !ready {
                tx.execute(
                    "UPDATE attendees SET ready=1 WHERE meeting=? AND agent=?",
                    params![id, agent],
                )?;
                revision += 1;
                if meeting_phase(&tx, id)? == "exchange" {
                    wake = Some(Wake::Exchange);
                }
            }
            if op == "meeting_summary" {
                let content = payload(req.get("payload"))?;
                if meeting_phase(&tx, id)? == "preparing" {
                    return invalid("meeting_not_ready");
                }
                match previous_summary {
                    Some(previous) if previous != content => return invalid("summary_conflict"),
                    Some(_) => {}
                    None => {
                        tx.execute(
                            "UPDATE attendees SET summary=? WHERE meeting=? AND agent=?",
                            params![content, id, agent],
                        )?;
                        revision += 1;
                        if meeting_phase(&tx, id)? == "complete" {
                            wake = Some(Wake::Complete);
                        }
                    }
                }
            }
            if revision != previous {
                tx.execute(
                    "UPDATE meetings SET revision=? WHERE id=?",
                    params![revision, id],
                )?;
            }
        }
        let phase = meeting_phase(&tx, id)?;
        let mut result = json!({"meeting_id": id, "revision": revision, "phase": phase});
        if op == "meeting_status" && req.get("until").is_none() {
            let mut query = tx.prepare_cached(
                "SELECT agent, ready, summary IS NOT NULL FROM attendees WHERE meeting=? ORDER BY agent",
            )?;
            let participants = query
                .query_map([id], |r| {
                    Ok(
                        json!({"agent_id":r.get::<_, String>(0)?, "ready":r.get::<_, bool>(1)?,
                    "submitted":r.get::<_, bool>(2)?}),
                    )
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            result["participants"] = participants.into();
        }
        if op == "meeting_summaries" {
            let after = req
                .get("after_agent_id")
                .map(|v| name(Some(v), "invalid_after_agent_id"))
                .transpose()?
                .unwrap_or("");
            let limit = match req.get("limit") {
                Some(value) => integer(Some(value), 1, 32, "invalid_limit")?,
                None => 16,
            };
            let mut query = tx.prepare_cached(
                "SELECT agent, summary FROM attendees
                 WHERE meeting=? AND agent>? AND summary IS NOT NULL ORDER BY agent LIMIT ?",
            )?;
            let mut summaries = query.query_map(params![id, after, limit + 1], |r| {
                Ok(json!({"agent_id":r.get::<_, String>(0)?, "payload":stored_json(r.get(1)?)?}))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            if summaries.len() > limit as usize {
                summaries.pop();
                result["next_after_agent_id"] = summaries.last().unwrap()["agent_id"].clone();
            } else {
                result["next_after_agent_id"] = Value::Null;
            }
            result["summaries"] = summaries.into();
        }
        let targets = if let Some(event) = wake {
            let mut query = tx.prepare_cached("SELECT agent FROM attendees WHERE meeting=?")?;
            let agents = query
                .query_map([id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if let Some(proj) = meeting_project {
                events.push(StoreEvent {
                    project_name: proj,
                    kind: "meeting_phase_changed".into(),
                    agent_id: Some(agent.to_owned()),
                    payload: json!({
                        "meeting_id": id,
                        "phase": phase,
                        "revision": revision,
                        "participants": agents,
                    }),
                });
            }
            Some((event, agents))
        } else {
            None
        };
        tx.commit()?;
        Ok((result, targets, events))
    }

    fn participants(
        &self,
        agent: &str,
        input: Option<&Value>,
    ) -> Result<(BTreeSet<String>, Option<String>)> {
        let scope = Self::sender_scope(&self.db, agent)?;
        let (pool, project_name): (BTreeSet<String>, Option<String>) = match scope {
            SenderScope::LegacyRoster => (self.roster.clone(), None),
            SenderScope::ManagedProject { project_name, .. } => {
                let mut stmt = self.db.prepare_cached(
                    "SELECT agent_id FROM project_members WHERE project_name = ?1 ORDER BY agent_id",
                )?;
                let members = stmt
                    .query_map([&project_name], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<BTreeSet<_>>>()?;
                (members, Some(project_name))
            }
        };

        let Some(input) = input else {
            if pool.len() < 2 {
                return invalid("invalid_participants");
            }
            return Ok((pool, project_name));
        };
        let Some(ids) = input
            .as_array()
            .filter(|ids| (2..=pool.len()).contains(&ids.len()))
        else {
            return invalid("invalid_participants");
        };
        let mut members = BTreeSet::new();
        for value in ids {
            match value.as_str() {
                Some(id) if id != "0" && pool.contains(id) && members.insert(id.to_owned()) => {}
                _ => return invalid("invalid_participants"),
            }
        }
        if !members.contains(agent) {
            return invalid("invalid_participants");
        }
        Ok((members, project_name))
    }

    fn op_project_info(&self, agent: &str) -> Result<Value> {
        let SenderScope::ManagedProject {
            project_name,
            is_leader,
        } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        let row = self.db.query_row(
            "SELECT p.location, p.hub_git_path, p.status, p.leader_id,
                    pm.role, pm.harness, pm.model, pm.sub_model, pm.workspace_path, pm.branch_name,
                    (SELECT count(*) FROM project_members WHERE project_name = p.name)
             FROM projects p
             JOIN project_members pm ON pm.project_name = p.name AND pm.agent_id = ?1
             WHERE p.name = ?2",
            params![agent, project_name],
            |r| {
                Ok(json!({
                    "project_name": project_name,
                    "location": r.get::<_, String>(0)?,
                    "hub_git_path": r.get::<_, String>(1)?,
                    "status": r.get::<_, String>(2)?,
                    "leader_id": r.get::<_, Option<String>>(3)?,
                    "is_leader": is_leader,
                    "role": r.get::<_, String>(4)?,
                    "harness": r.get::<_, String>(5)?,
                    "model": r.get::<_, Option<String>>(6)?,
                    "sub_model": r.get::<_, Option<String>>(7)?,
                    "workspace_path": r.get::<_, String>(8)?,
                    "branch_name": r.get::<_, String>(9)?,
                    "member_count": r.get::<_, i64>(10)?,
                }))
            },
        )?;
        Ok(row)
    }

    fn op_project_peers(&self, agent: &str) -> Result<Value> {
        let SenderScope::ManagedProject { project_name, .. } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        let leader_id: Option<String> = self
            .db
            .query_row(
                "SELECT leader_id FROM projects WHERE name = ?1",
                [&project_name],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let mut stmt = self.db.prepare_cached(
            "SELECT pm.agent_id, n.display_name, pm.role, pm.is_leader, pm.harness,
                    a.lifecycle_status, a.last_heartbeat_ms, pm.branch_name
             FROM project_members pm
             JOIN agents a ON a.id = pm.agent_id
             JOIN person_profiles n ON n.agent=a.id
             WHERE pm.project_name = ?1
             ORDER BY pm.agent_id",
        )?;
        let peers = stmt
            .query_map([&project_name], |r| {
                Ok(json!({
                    "agent_id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "role": r.get::<_, String>(2)?,
                    "is_leader": r.get::<_, i64>(3)? != 0,
                    "harness": r.get::<_, String>(4)?,
                    "lifecycle_status": r.get::<_, String>(5)?,
                    "last_heartbeat_ms": r.get::<_, Option<i64>>(6)?,
                    "branch_name": r.get::<_, String>(7)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({
            "project_name": project_name,
            "leader_id": leader_id,
            "peers": peers,
        }))
    }

    fn parse_optional_branch(req: &Value) -> Result<Option<&str>> {
        match req.get("branch") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => {
                validate_git_branch(s)?;
                Ok(Some(s.as_str()))
            }
            Some(_) => invalid("invalid_branch_name"),
        }
    }

    fn op_ask_human(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let SenderScope::ManagedProject {
            project_name,
            is_leader,
        } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        if Self::is_project_leader_degraded(&self.db, &project_name)? {
            return conflict("leader_degraded");
        }
        if !is_leader {
            return invalid("only_leader_can_ask_human");
        }
        let prompt = req
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 16 * 1024)
            .ok_or_else(|| Error::Request("invalid_prompt".into()))?;
        let kind = req
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("clarification");
        if !matches!(
            kind,
            "clarification" | "decision" | "git_merge" | "git_push" | "alert"
        ) {
            return invalid("invalid_question_kind");
        }
        let options_json = req
            .get("options")
            .filter(|v| !v.is_null())
            .map(Value::to_string);
        let metadata_json = req
            .get("metadata")
            .filter(|v| !v.is_null())
            .map(Value::to_string);
        let explicit_qid = match req.get("question_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() && s.len() <= 128 => Some(s.clone()),
            Some(_) => return invalid("invalid_question_id"),
        };
        let explicit_req_id = match req.get("request_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() && s.len() <= 128 => Some(s.clone()),
            Some(_) => return invalid("invalid_request_id"),
        };
        let qid = match explicit_qid.as_ref() {
            Some(s) => s.clone(),
            None => format!("q-{}-{}", now_ms(), mint_random_hex(4)?),
        };
        let req_id = explicit_req_id.unwrap_or_else(|| format!("ask-human:{qid}"));

        let tx = self.db.transaction()?;
        let prior = tx
            .query_row(
                "SELECT id, destination, project_name FROM submissions WHERE sender = ?1 AND request_id = ?2",
                params![agent, req_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((sub_id, prev_dest, prev_proj)) = prior {
            if prev_dest != "0" || prev_proj.as_deref() != Some(project_name.as_str()) {
                return conflict("request_id_conflict");
            }
            let existing_q = tx
                .query_row(
                    "SELECT id, project_name, kind, prompt, options_json, metadata_json, status
                     FROM human_questions WHERE submission_id = ?1",
                    [sub_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, String>(6)?,
                        ))
                    },
                )
                .optional()?;
            let Some((eq_id, eq_proj, eq_kind, eq_prompt, eq_opts, eq_meta, eq_status)) =
                existing_q
            else {
                return conflict("request_id_conflict");
            };
            if explicit_qid.as_deref().is_some_and(|q| q != eq_id)
                || eq_proj != project_name
                || eq_kind != kind
                || eq_prompt != prompt
                || eq_opts != options_json
                || eq_meta != metadata_json
            {
                return conflict("request_id_conflict");
            }
            return Ok((
                json!({
                    "question_id": eq_id,
                    "project_name": eq_proj,
                    "status": eq_status,
                    "submission_id": sub_id,
                }),
                None,
                Vec::new(),
            ));
        }

        if kind == "git_push" {
            Self::check_git_delivery(&tx, &project_name, "push_remote")?;
        }
        if explicit_qid.is_some() {
            let qid_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM human_questions WHERE id = ?1)",
                [&qid],
                |r| r.get(0),
            )?;
            if qid_exists {
                return conflict("question_id_conflict");
            }
        }

        let msg_payload = json!({
            "type": "ask_human",
            "question_id": qid,
            "project_name": project_name,
            "kind": kind,
            "prompt": prompt,
            "options": req.get("options").cloned().unwrap_or(Value::Null),
            "metadata": req.get("metadata").cloned().unwrap_or(Value::Null),
        })
        .to_string();

        let now = now_ms();
        tx.execute(
            "INSERT INTO submissions(sender, request_id, destination, payload, reply_to, thread_id, created_ms, project_name)
             VALUES (?1, ?2, '0', ?3, NULL, NULL, ?4, ?5)",
            params![agent, req_id, msg_payload, now, project_name],
        )?;
        let submission_id = tx.last_insert_rowid();
        people::sign_work_report(&tx, submission_id)?;
        tx.execute(
            "INSERT INTO messages(submission, recipient) VALUES (?1, '0')",
            [submission_id],
        )?;
        tx.execute(
            "INSERT INTO human_questions(id, project_name, asked_by, kind, prompt, options_json, metadata_json, status, submission_id, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
            params![
                qid,
                project_name,
                agent,
                kind,
                prompt,
                options_json,
                metadata_json,
                submission_id,
                now
            ],
        )?;
        tx.commit()?;

        let event = StoreEvent {
            project_name: project_name.clone(),
            kind: "human_question_created".into(),
            agent_id: Some(agent.to_owned()),
            payload: json!({
                "question_id": qid,
                "asked_by": agent,
                "kind": kind,
                "prompt": prompt,
                "submission_id": submission_id,
            }),
        };
        Ok((
            json!({
                "question_id": qid,
                "project_name": project_name,
                "status": "pending",
                "submission_id": submission_id,
            }),
            None,
            vec![event],
        ))
    }

    fn op_question_status(&self, agent: &str, req: &Value) -> Result<Value> {
        let SenderScope::ManagedProject { project_name, .. } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        if let Some(qid) = req.get("question_id").and_then(Value::as_str) {
            let record = Self::query_question(&self.db, &project_name, qid)?
                .ok_or_else(|| Error::NotFound("unknown_question".into()))?;
            return Ok(json!({ "question": record }));
        }
        let status_filter = req.get("status").and_then(Value::as_str);
        let questions = Self::query_questions(&self.db, &project_name, status_filter)?;
        Ok(json!({ "project_name": project_name, "questions": questions }))
    }

    fn op_mpa_git_grants(&self, agent: &str) -> Result<Value> {
        let SenderScope::ManagedProject { project_name, .. } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        let grants = Self::query_git_grants(&self.db, &project_name)?;
        Ok(json!({ "project_name": project_name, "grants": grants }))
    }

    fn op_mpa_git_check(&self, agent: &str, req: &Value) -> Result<Value> {
        let SenderScope::ManagedProject { project_name, .. } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        let raw_operation = req
            .get("operation")
            .and_then(Value::as_str)
            .unwrap_or("merge_to_origin");
        let operation = Self::normalize_git_grant_operation(raw_operation)?;
        let branch = Self::parse_optional_branch(req)?;
        let found = Self::find_matching_git_grant(&self.db, &project_name, operation, branch)?;
        Ok(json!({
            "project_name": project_name,
            "allowed": found.is_some(),
            "grant": found,
        }))
    }

    fn op_mpa_git_consume(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let SenderScope::ManagedProject {
            project_name,
            is_leader,
        } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        if !is_leader {
            return invalid("only_leader_can_consume_git_grant");
        }
        let raw_operation = req
            .get("operation")
            .and_then(Value::as_str)
            .unwrap_or("merge_to_origin");
        let operation = Self::normalize_git_grant_operation(raw_operation)?;
        let branch = Self::parse_optional_branch(req)?;
        let grant =
            Self::consume_matching_git_grant(&mut self.db, &project_name, operation, branch)?;
        let Some(grant) = grant else {
            return invalid("git_grant_required");
        };
        Ok((
            json!({ "project_name": project_name, "consumed": true, "grant": grant }),
            None,
            vec![StoreEvent {
                project_name,
                kind: "git_grant_consumed".into(),
                agent_id: Some(agent.to_owned()),
                payload: json!({ "grant_id": grant.id, "scope": grant.scope, "operation": operation, "branch": branch }),
            }],
        ))
    }

    fn op_mpa_git_request(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let raw_operation = req
            .get("operation")
            .and_then(Value::as_str)
            .unwrap_or("merge_to_origin");
        let (operation, kind) = match raw_operation {
            "merge_to_origin" | "apply" => ("merge_to_origin", "git_merge"),
            "push_remote" => ("push_remote", "git_push"),
            _ => return invalid("invalid_git_operation"),
        };
        let branch = Self::parse_optional_branch(req)?.unwrap_or("unknown");
        let reason = req
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("Requesting permission to apply/push branch changes");
        let wrapped = json!({
            "op": "ask_human",
            "kind": kind,
            "prompt": format!("Git permission requested ({operation}) for branch '{branch}': {reason}"),
            "metadata": {
                "operation": operation,
                "branch": branch,
                "reason": reason,
            },
            "question_id": req.get("question_id").cloned().unwrap_or(Value::Null),
            "request_id": req.get("request_id").cloned().unwrap_or(Value::Null),
        });
        self.op_ask_human(agent, &wrapped)
    }

    fn request_git_merge_impl(
        &mut self,
        agent: &str,
        branch: Option<&str>,
        summary: &str,
        blocking: bool,
        request_id: Option<&str>,
        question_id: Option<&str>,
    ) -> Result<EventOutcome> {
        let SenderScope::ManagedProject {
            project_name,
            is_leader,
        } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        if Self::is_project_leader_degraded(&self.db, &project_name)? {
            return conflict("leader_degraded");
        }
        if !is_leader {
            return invalid("only_leader_can_ask_human");
        }
        let summary_trimmed = summary.trim();
        if summary_trimmed.is_empty() || summary_trimmed.len() > 16 * 1024 {
            return invalid("invalid_summary");
        }
        let resolved_branch = match branch {
            Some(b) => {
                let b_trimmed = b.trim();
                validate_git_branch(b_trimmed)?;
                b_trimmed.to_owned()
            }
            None => {
                let assigned: Option<String> = self
                    .db
                    .query_row(
                        "SELECT branch_name FROM project_members WHERE agent_id = ?1 AND project_name = ?2",
                        params![agent, project_name],
                        |r| r.get(0),
                    )
                    .optional()?;
                let assigned =
                    assigned.ok_or_else(|| Error::Request("agent_not_in_project".into()))?;
                validate_git_branch(&assigned)?;
                assigned
            }
        };
        let wrapped = json!({
            "op": "ask_human",
            "kind": "git_merge",
            "prompt": format!("Git merge approval requested for branch '{resolved_branch}': {summary_trimmed}"),
            "metadata": {
                "operation": "merge_to_origin",
                "branch": resolved_branch,
                "summary": summary_trimmed,
                "blocking": blocking,
            },
            "question_id": question_id,
            "request_id": request_id,
        });
        let (mut val, wake, events) = self.op_ask_human(agent, &wrapped)?;
        val["branch"] = json!(resolved_branch);
        val["blocking"] = json!(blocking);
        Ok((val, wake, events))
    }

    fn op_mpa_git_request_merge(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let branch = Self::parse_optional_branch(req)?;
        let summary = match req.get("summary") {
            Some(Value::String(s)) => s.as_str(),
            Some(_) => return invalid("invalid_summary"),
            None => match req.get("reason") {
                Some(Value::String(s)) => s.as_str(),
                _ => return invalid("invalid_summary"),
            },
        };
        let blocking = match req.get("blocking") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return invalid("invalid_blocking"),
        };
        let request_id = match req.get("request_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return invalid("invalid_request_id"),
        };
        let question_id = match req.get("question_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return invalid("invalid_question_id"),
        };
        self.request_git_merge_impl(agent, branch, summary, blocking, request_id, question_id)
    }

    fn parse_subagent_id_arg(req: &Value, required: bool) -> Result<Option<String>> {
        match req.get("subagent_id").or_else(|| req.get("id")) {
            None | Some(Value::Null) => {
                if required {
                    invalid("invalid_subagent_id")
                } else {
                    Ok(None)
                }
            }
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if trimmed.is_empty() || trimmed.len() > 128 || trimmed.contains('\0') {
                    return invalid("invalid_subagent_id");
                }
                Ok(Some(trimmed.to_owned()))
            }
            Some(_) => invalid("invalid_subagent_id"),
        }
    }

    fn op_subagent_spawn(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let role_str = req
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Request("invalid_subagent_role".into()))?;
        let role = crate::orchestrator::SubagentRole::parse(role_str)
            .map_err(|_| Error::Request("invalid_subagent_role".into()))?;
        let prompt = req
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 32 * 1024 && !s.contains('\0'))
            .ok_or_else(|| Error::Request("invalid_prompt".into()))?
            .to_owned();
        let explicit_model = match req.get("model") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if trimmed.is_empty() || trimmed.len() > 128 || trimmed.contains('\0') {
                    return invalid("invalid_model");
                }
                Some(trimmed.to_owned())
            }
            Some(_) => return invalid("invalid_model"),
        };

        let tx = self.db.transaction()?;
        let SenderScope::ManagedProject {
            project_name,
            is_leader,
        } = Self::sender_scope(&tx, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        if is_leader && role == crate::orchestrator::SubagentRole::Worker {
            return invalid("leader_cannot_spawn_worker");
        }
        let (proj_status, member_sub_model): (String, Option<String>) = tx.query_row(
            "SELECT p.status, pm.sub_model
             FROM projects p
             JOIN project_members pm ON pm.project_name = p.name AND pm.agent_id = ?1
             WHERE p.name = ?2",
            params![agent, project_name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if proj_status != "active" {
            return conflict("project_not_active");
        }
        if member_sub_model.is_none() {
            return invalid("managed_subagents_disabled");
        }
        if role == crate::orchestrator::SubagentRole::Worker
            && work::restricted_worker(&tx, &project_name, agent)?
        {
            return conflict("worker_requires_writable_workspace");
        }
        let now = now_ms();
        let sid = format!("sub-{}-{}", now, mint_random_hex(4)?);
        let resolved_model = explicit_model.or(member_sub_model);
        tx.execute(
            "INSERT INTO subagents(
                 id, captain_id, project_name, role, model, prompt, status,
                 last_heartbeat_ms, created_ms, updated_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7, ?7, ?7)",
            params![
                sid,
                agent,
                project_name,
                role.as_str(),
                resolved_model,
                prompt,
                now
            ],
        )?;
        let rec = Self::query_subagent(&tx, &sid)?
            .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
        tx.commit()?;

        let event = StoreEvent {
            project_name: rec.project_name.clone(),
            kind: "subagent_spawned".into(),
            agent_id: Some(agent.to_owned()),
            payload: json!({
                "subagent_id": rec.id,
                "role": rec.role,
                "model": rec.model,
                "status": rec.status,
            }),
        };
        Ok((
            json!({
                "subagent_id": rec.id,
                "id": rec.id,
                "status": rec.status,
                "role": rec.role,
                "model": rec.model,
                "project_name": rec.project_name,
                "subagent": rec,
            }),
            None,
            vec![event],
        ))
    }

    fn op_subagent_status(&self, agent: &str, req: &Value) -> Result<Value> {
        let SenderScope::ManagedProject { project_name, .. } = Self::sender_scope(&self.db, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        if let Some(sid) = Self::parse_subagent_id_arg(req, false)? {
            let rec = Self::query_owned_subagent(&self.db, &sid, agent)?
                .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
            return Ok(json!({
                "subagent_id": rec.id,
                "id": rec.id,
                "status": rec.status,
                "role": rec.role,
                "model": rec.model,
                "project_name": rec.project_name,
                "captain_id": rec.captain_id,
                "host_session_id": rec.host_session_id,
                "output_summary": rec.output_summary,
                "error_text": rec.error_text,
                "last_heartbeat_ms": rec.last_heartbeat_ms,
                "created_ms": rec.created_ms,
                "updated_ms": rec.updated_ms,
                "subagent": rec,
            }));
        }
        let status_filter = match req.get("status") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if !matches!(
                    trimmed,
                    "queued" | "running" | "completed" | "failed" | "cancelled"
                ) {
                    return invalid("invalid_subagent_status");
                }
                Some(trimmed.to_owned())
            }
            Some(_) => return invalid("invalid_subagent_status"),
        };
        let mut stmt = self.db.prepare(
            "SELECT id, captain_id, project_name, role, model, prompt, status, host_session_id,
                    external_session_id, output_summary, error_text, last_heartbeat_ms,
                    recovery_attempts, recovery_snapshot_json, created_ms, updated_ms
             FROM subagents
             WHERE captain_id = ?1
               AND (?2 IS NULL OR status = ?2)
             ORDER BY created_ms DESC",
        )?;
        let list = stmt
            .query_map(params![agent, status_filter], row_to_subagent)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let active_count: i64 = self.db.query_row(
            "SELECT count(*) FROM subagents
             WHERE captain_id = ?1 AND status IN ('queued', 'running')",
            [agent],
            |r| r.get(0),
        )?;
        Ok(json!({
            "captain_id": agent,
            "project_name": project_name,
            "active_count": active_count,
            "subagents": list,
        }))
    }

    fn op_subagent_output(&self, agent: &str, req: &Value) -> Result<Value> {
        let SenderScope::ManagedProject { .. } = Self::sender_scope(&self.db, agent)? else {
            return invalid("agent_not_in_project");
        };
        let sid = Self::parse_subagent_id_arg(req, true)?
            .ok_or_else(|| Error::Request("invalid_subagent_id".into()))?;
        let rec = Self::query_owned_subagent(&self.db, &sid, agent)?
            .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
        Ok(json!({
            "subagent_id": rec.id,
            "id": rec.id,
            "status": rec.status,
            "role": rec.role,
            "host_session_id": rec.host_session_id,
            "output_summary": rec.output_summary,
            "error_text": rec.error_text,
            "last_heartbeat_ms": rec.last_heartbeat_ms,
            "created_ms": rec.created_ms,
            "updated_ms": rec.updated_ms,
            "subagent": rec,
        }))
    }

    fn op_subagent_cancel(&mut self, agent: &str, req: &Value) -> Result<EventOutcome> {
        let sid = Self::parse_subagent_id_arg(req, true)?
            .ok_or_else(|| Error::Request("invalid_subagent_id".into()))?;
        let tx = self.db.transaction()?;
        let SenderScope::ManagedProject { project_name, .. } = Self::sender_scope(&tx, agent)?
        else {
            return invalid("agent_not_in_project");
        };
        let rec = Self::query_owned_subagent(&tx, &sid, agent)?
            .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
        if !matches!(rec.status.as_str(), "queued" | "running") {
            return conflict("subagent_already_terminal");
        }
        let now = now_ms();
        let changed = tx.execute(
            "UPDATE subagents
             SET status = 'cancelled', updated_ms = ?1
             WHERE id = ?2 AND captain_id = ?3 AND status IN ('queued', 'running')",
            params![now, sid, agent],
        )?;
        if changed == 0 {
            return conflict("subagent_already_terminal");
        }
        let updated = Self::query_owned_subagent(&tx, &sid, agent)?
            .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
        tx.commit()?;
        let event = StoreEvent {
            project_name,
            kind: "subagent_cancelled".into(),
            agent_id: Some(agent.to_owned()),
            payload: json!({
                "subagent_id": updated.id,
                "status": updated.status,
            }),
        };
        Ok((
            json!({
                "subagent_id": updated.id,
                "id": updated.id,
                "status": updated.status,
                "cancelled": true,
                "subagent": updated,
            }),
            None,
            vec![event],
        ))
    }

    fn check_new_agent(tx: &Connection, id: &str, name: &str) -> Result<()> {
        validate_ai_agent_id(id)?;
        if work::secretary_id(tx)? == id {
            return conflict("reserved_secretary_identity");
        }
        if name.trim().is_empty() || name.len() > 128 {
            return invalid("invalid_agent_name");
        }

        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id = ?1)
             OR EXISTS(SELECT 1 FROM roster_contacts WHERE agent = ?1)",
            [id],
            |r| r.get(0),
        )?;
        if exists {
            return conflict("agent_id_already_exists");
        }
        Ok(())
    }

    fn insert_agent_record(
        tx: &Connection,
        id: &str,
        name: &str,
        token_hash: &str,
        credentials_path: &str,
    ) -> Result<AgentRecord> {
        Self::check_new_agent(tx, id, name)?;
        let now = now_ms();
        tx.execute(
            "INSERT INTO agents(id, name, token_hash, credentials_path, lifecycle_status, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, 'idle', ?5, ?5)",
            params![id, name.trim(), token_hash, credentials_path, now],
        )?;
        people::insert(tx, id, name.trim())?;
        let rec =
            Self::query_agent(tx, id)?.ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
        Ok(rec)
    }

    pub fn execute_control(&mut self, cmd: ControlCommand) -> Result<ControlOutcome> {
        match cmd {
            ControlCommand::AdvanceAssignment => {
                work::assignment::consume(&mut self.db, now_ms()).map(ControlOutcome::plain)
            }
            ControlCommand::ProjectImport(command) => {
                project_imports::execute(&mut self.db, command)
            }
            ControlCommand::GitOperation { project, command } => {
                git_operations::execute(&mut self.db, project, command)
            }
            ControlCommand::SpawnAgent {
                id,
                name,
                token_hash,
                credentials_path,
            } => {
                let tx = self.db.transaction()?;
                let rec =
                    Self::insert_agent_record(&tx, &id, &name, &token_hash, &credentials_path)?;
                tx.commit()?;
                self.roster.insert(id.clone());
                Ok(ControlOutcome {
                    value: serde_json::to_value(&rec).unwrap_or(Value::Null),
                    wake: None,
                    events: vec![],
                })
            }
            ControlCommand::GetAgent { id } => {
                validate_ai_agent_id(&id)?;
                let rec = Self::query_agent(&self.db, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::People(req) => people::execute(&mut self.db, req, None),
            ControlCommand::CheckedAvailability { request, installed } => {
                people::execute(&mut self.db, request, Some(&installed))
            }
            ControlCommand::ListAgents => {
                let list = Self::query_all_agents(&self.db)?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(list).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::UpdateAgentRuntime {
                id,
                lifecycle_status,
                pid,
                host_session_id,
                last_error,
            } => {
                validate_ai_agent_id(&id)?;
                let now = now_ms();
                let tx = self.db.transaction()?;
                let existing = Self::query_agent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                let next_status = lifecycle_status.unwrap_or(existing.lifecycle_status);
                if crate::orchestrator::AgentLifecycleStatus::parse(&next_status).is_err() {
                    return invalid("invalid_lifecycle_status");
                }
                let next_pid = pid.unwrap_or(existing.pid);
                let next_sess = host_session_id.unwrap_or(existing.host_session_id);
                let next_err = last_error.unwrap_or(existing.last_error);
                tx.execute(
                    "UPDATE agents SET lifecycle_status=?1, pid=?2, host_session_id=?3, last_error=?4, updated_ms=?5
                     WHERE id=?6",
                    params![next_status, next_pid, next_sess, next_err, now, id],
                )?;
                let updated = Self::query_agent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                tx.commit()?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(updated).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::UpdateAgentHostRuntime {
                id,
                lifecycle_status,
                pid,
                subagent_pid,
                host_session_id,
                last_error,
                recovery_attempts,
                recovery_snapshot_json,
                last_heartbeat_ms,
                preserve_inactive_status,
                expected_project_name,
                require_paused_status,
            } => {
                validate_ai_agent_id(&id)?;
                let now = now_ms();
                let tx = self.db.transaction()?;
                let existing = Self::query_agent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                if expected_project_name
                    .as_deref()
                    .is_some_and(|proj| existing.project_name.as_deref() != Some(proj))
                    || (require_paused_status && existing.lifecycle_status != "paused")
                {
                    tx.commit()?;
                    return Ok(ControlOutcome::plain(
                        serde_json::to_value(existing).unwrap_or(Value::Null),
                    ));
                }
                let existing_is_inactive = existing.project_name.is_none()
                    || matches!(
                        existing.lifecycle_status.as_str(),
                        "degraded" | "failed" | "stopped" | "paused"
                    );
                let requested_active = lifecycle_status
                    .as_deref()
                    .is_some_and(|st| matches!(st, "running" | "idle" | "starting"))
                    || pid.as_ref().is_some_and(Option::is_some)
                    || subagent_pid.as_ref().is_some_and(Option::is_some)
                    || host_session_id.as_ref().is_some_and(Option::is_some);
                let block_resurrection =
                    preserve_inactive_status && existing_is_inactive && requested_active;
                let next_status = if block_resurrection {
                    existing.lifecycle_status.clone()
                } else {
                    lifecycle_status.unwrap_or(existing.lifecycle_status)
                };
                if crate::orchestrator::AgentLifecycleStatus::parse(&next_status).is_err() {
                    return invalid("invalid_lifecycle_status");
                }
                let next_pid = if block_resurrection {
                    existing.pid
                } else {
                    pid.unwrap_or(existing.pid)
                };
                let next_sub_pid = if block_resurrection {
                    existing.subagent_pid
                } else {
                    subagent_pid.unwrap_or(existing.subagent_pid)
                };
                let next_sess = if block_resurrection {
                    existing.host_session_id
                } else {
                    host_session_id.unwrap_or(existing.host_session_id)
                };
                let next_err = if block_resurrection {
                    existing.last_error
                } else {
                    last_error.unwrap_or(existing.last_error)
                };
                let next_attempts = if block_resurrection {
                    existing.recovery_attempts
                } else {
                    recovery_attempts.unwrap_or(existing.recovery_attempts)
                };
                let next_snapshot = if block_resurrection {
                    existing.recovery_snapshot_json
                } else {
                    recovery_snapshot_json.unwrap_or(existing.recovery_snapshot_json)
                };
                let next_hb = match last_heartbeat_ms {
                    Some(ts) => Some(existing.last_heartbeat_ms.map_or(ts, |prev| prev.max(ts))),
                    None => existing.last_heartbeat_ms,
                };
                tx.execute(
                    "UPDATE agents
                     SET lifecycle_status=?1, pid=?2, subagent_pid=?3, host_session_id=?4,
                         last_error=?5, recovery_attempts=?6, recovery_snapshot_json=?7,
                         last_heartbeat_ms=?8, updated_ms=?9
                     WHERE id=?10",
                    params![
                        next_status,
                        next_pid,
                        next_sub_pid,
                        next_sess,
                        next_err,
                        next_attempts,
                        next_snapshot,
                        next_hb,
                        now,
                        id
                    ],
                )?;
                let updated = Self::query_agent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                tx.commit()?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(updated).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::TouchHeartbeat { id, timestamp_ms } => {
                validate_ai_agent_id(&id)?;
                let ts = timestamp_ms.unwrap_or_else(now_ms);
                let changed = self.db.execute(
                    "UPDATE agents
                     SET last_heartbeat_ms = max(coalesce(last_heartbeat_ms, 0), ?1),
                         updated_ms = max(updated_ms, ?1)
                     WHERE id = ?2",
                    params![ts, id],
                )?;
                if changed == 0 {
                    return not_found("agent_not_found");
                }
                let persisted: i64 = self.db.query_row(
                    "SELECT coalesce(last_heartbeat_ms, ?1) FROM agents WHERE id = ?2",
                    params![ts, id],
                    |r| r.get(0),
                )?;
                Ok(ControlOutcome::plain(
                    json!({"id": id, "last_heartbeat_ms": persisted}),
                ))
            }
            ControlCommand::CheckFireGuards { id } => {
                validate_ai_agent_id(&id)?;
                let guard = Self::compute_fire_guards(&self.db, &id)?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(guard).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::FireAgent { id } => {
                self.execute_control(ControlCommand::FireAgentChecked {
                    id,
                    expected_project: None,
                    expected_instance: None,
                    force: false,
                    chat_request_id: None,
                })
            }
            ControlCommand::FireAgentChecked {
                id,
                expected_project,
                expected_instance,
                force,
                chat_request_id,
            } => {
                validate_ai_agent_id(&id)?;
                let tx = self.db.transaction()?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::verify_executing_chat_plan(&tx, req_id)?;
                }
                let guard = Self::compute_fire_guards(&tx, &id)?;
                let Some(project_name) = guard.project_name.clone() else {
                    return conflict("agent_not_hired");
                };
                if let Some(ref want_proj) = expected_project {
                    if project_name != *want_proj {
                        return conflict("agent_project_changed");
                    }
                }
                let cur_uid: Option<String> = tx
                    .query_row(
                        "SELECT uid FROM project_instances WHERE project = ?1",
                        [&project_name],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(ref want_uid) = expected_instance {
                    if cur_uid.as_deref() != Some(want_uid.as_str()) {
                        return conflict("stale_project_instance");
                    }
                }
                if !guard.busy_reasons.is_empty() {
                    return conflict(&guard.busy_reasons.join(","));
                }
                let now = now_ms();
                tx.execute(
                    "UPDATE projects SET leader_id = NULL, updated_ms = ?1
                     WHERE name = ?2 AND leader_id = ?3",
                    params![now, project_name, id],
                )?;
                tx.execute("DELETE FROM project_members WHERE agent_id = ?1", [&id])?;
                tx.execute(
                    "UPDATE session_nonces SET revoked = 1 WHERE agent_id = ?1 AND revoked = 0",
                    [&id],
                )?;
                tx.execute(
                    "UPDATE agents
                     SET lifecycle_status = 'idle',
                         pid = NULL,
                         subagent_pid = NULL,
                         host_session_id = NULL,
                         recovery_attempts = 0,
                         recovery_snapshot_json = NULL,
                         updated_ms = ?1
                     WHERE id = ?2",
                    params![now, id],
                )?;
                let rec = Self::query_agent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                if let Some(ref req_id) = chat_request_id {
                    let step_val = json!({
                        "kind": "person",
                        "action": "resident_fire",
                        "agent": rec.id,
                        "identity": rec.identity,
                        "name": rec.display_name,
                        "project": project_name,
                        "instance": cur_uid,
                        "status": rec.lifecycle_status,
                        "force": force,
                        "preserves_identity": true,
                        "preserves_history": true,
                    });
                    work::personal::record_chat_plan_step(&tx, req_id, "person", &step_val)?;
                }
                tx.commit()?;
                Ok(ControlOutcome {
                    value: json!({
                        "fired": true,
                        "agent": rec,
                        "project_name": project_name,
                    }),
                    wake: None,
                    events: vec![StoreEvent {
                        project_name,
                        kind: "agent_fired".into(),
                        agent_id: Some(id),
                        payload: json!({ "status": "idle" }),
                    }],
                })
            }
            ControlCommand::StopAgentChecked {
                id,
                expected_project,
                expected_instance,
                chat_request_id,
            } => {
                validate_ai_agent_id(&id)?;
                let tx = self.db.transaction()?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::verify_executing_chat_plan(&tx, req_id)?;
                }
                let before = Self::query_agent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                let Some(project_name) = before.project_name.clone() else {
                    return conflict("agent_not_hired");
                };
                if let Some(ref want_proj) = expected_project {
                    if project_name != *want_proj {
                        return conflict("agent_project_changed");
                    }
                }
                let proj = Self::query_project(&tx, &project_name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                if proj.status == "deleted" {
                    return conflict("project_deleted");
                }
                let cur_uid: String = tx.query_row(
                    "SELECT uid FROM project_instances WHERE project = ?1",
                    [&project_name],
                    |r| r.get(0),
                )?;
                if let Some(ref want_uid) = expected_instance {
                    if cur_uid != *want_uid {
                        return conflict("stale_project_instance");
                    }
                }
                let now = now_ms();
                tx.execute(
                    "UPDATE session_nonces SET revoked = 1 WHERE agent_id = ?1 AND revoked = 0",
                    [&id],
                )?;
                tx.execute(
                    "UPDATE subagents
                     SET status = 'cancelled', updated_ms = ?1
                     WHERE captain_id = ?2 AND status IN ('queued', 'running')",
                    params![now, id],
                )?;
                tx.execute(
                    "UPDATE exec_jobs
                     SET status = 'killed', finished_ms = ?1
                     WHERE owner_agent_id = ?2 AND status = 'running'",
                    params![now, id],
                )?;
                tx.execute(
                    "UPDATE agents
                     SET lifecycle_status = 'stopped',
                         recovery_snapshot_json = CASE
                             WHEN json_extract(CASE WHEN json_valid(recovery_snapshot_json)
                                    THEN recovery_snapshot_json END, '$.deferred_resident_start') IS NOT NULL
                             THEN NULL ELSE recovery_snapshot_json END,
                         pid = NULL,
                         subagent_pid = NULL,
                         host_session_id = NULL,
                         updated_ms = ?1
                     WHERE id = ?2",
                    params![now, id],
                )?;
                let rec = Self::query_agent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                if let Some(ref req_id) = chat_request_id {
                    let step_val = json!({
                        "kind": "person",
                        "action": "resident_stop",
                        "agent": rec.id,
                        "identity": rec.identity,
                        "name": rec.display_name,
                        "project": project_name,
                        "instance": cur_uid,
                        "before_status": before.lifecycle_status,
                        "status": rec.lifecycle_status,
                        "keeps_project_assignment": true,
                        "preserves_identity": true,
                        "preserves_history": true,
                    });
                    work::personal::record_chat_plan_step(&tx, req_id, "person", &step_val)?;
                }
                tx.commit()?;
                Ok(ControlOutcome {
                    value: serde_json::to_value(&rec).unwrap_or(Value::Null),
                    wake: None,
                    events: vec![StoreEvent {
                        project_name,
                        kind: "agent_stopped".into(),
                        agent_id: Some(id),
                        payload: json!({ "status": "stopped" }),
                    }],
                })
            }
            ControlCommand::KillAgent { id, confirm_id } => {
                self.execute_control(ControlCommand::KillAgentChecked {
                    id,
                    confirm_id,
                    expected_identity: None,
                    expected_revision: None,
                    chat_request_id: None,
                })
            }
            ControlCommand::KillAgentChecked {
                id,
                confirm_id,
                expected_identity,
                expected_revision,
                chat_request_id,
            } => {
                validate_ai_agent_id(&id)?;
                if id != confirm_id {
                    return invalid("confirm_id_mismatch");
                }
                let tx = self.db.transaction()?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::verify_executing_chat_plan(&tx, req_id)?;
                    if let Some(saved_db) =
                        work::personal::read_chat_plan_step(&tx, req_id, "person_kill_db")?
                    {
                        if Self::query_agent(&tx, &id)?.is_none() {
                            tx.commit()?;
                            self.roster.remove(&id);
                            return Ok(ControlOutcome::plain(json!({
                                "killed": true,
                                "agent_id": id,
                                "credentials_path": saved_db["credentials_path"],
                                "identity": saved_db["identity"],
                                "name": saved_db["name"],
                            })));
                        }
                    }
                }
                let agent = Self::query_agent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                if work::secretary_id(&tx)? == id {
                    return conflict("reserved_secretary_identity");
                }
                if let Some(ref want_ident) = expected_identity {
                    if agent.identity != *want_ident {
                        return conflict("stale_person_identity");
                    }
                }
                if let Some(want_rev) = expected_revision {
                    if agent.name_revision != want_rev {
                        return conflict("stale_person_revision");
                    }
                }
                if let Some(proj) = agent.project_name {
                    return conflict(&format!("agent_still_hired:{proj}"));
                }
                if work::has_seat(&tx, &id)? {
                    return conflict("agent_has_work_seat");
                }
                let creds_path = agent.credentials_path.clone();
                let ident = agent.identity.clone();
                let disp_name = agent.display_name.clone();
                tx.execute("DELETE FROM session_nonces WHERE agent_id = ?1", [&id])?;
                tx.execute("DELETE FROM person_profiles WHERE agent=?1", [&id])?;
                tx.execute("DELETE FROM agents WHERE id = ?1", [&id])?;
                if let Some(ref req_id) = chat_request_id {
                    let db_step = json!({
                        "agent": id,
                        "identity": ident,
                        "name": disp_name,
                        "credentials_path": creds_path,
                    });
                    work::personal::record_chat_plan_step(&tx, req_id, "person_kill_db", &db_step)?;
                }
                tx.commit()?;
                self.roster.remove(&id);
                Ok(ControlOutcome::plain(json!({
                    "killed": true,
                    "agent_id": id,
                    "credentials_path": creds_path,
                    "identity": ident,
                    "name": disp_name,
                })))
            }
            ControlCommand::CreateProject {
                name,
                location,
                hub_git_path,
            } => {
                let tx = self.db.transaction()?;
                project_imports::available(&tx, &name, &location)?;
                let out = project_imports::insert_project(&tx, &name, &location, &hub_git_path)?;
                tx.commit()?;
                Ok(out)
            }
            ControlCommand::CreateProjectChecked {
                name,
                location,
                hub_git_path,
                workspace_mode,
                pending_staffing,
                chat_request_id,
            } => {
                let tx = self.db.transaction()?;
                work::personal::verify_executing_chat_plan(&tx, &chat_request_id)?;
                project_imports::available(&tx, &name, &location)?;
                let out = project_imports::insert_project(&tx, &name, &location, &hub_git_path)?;
                let proj = Self::query_project(&tx, &name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let uid: String = tx.query_row(
                    "SELECT uid FROM project_instances WHERE project = ?1",
                    [&name],
                    |r| r.get(0),
                )?;
                let board = work::Board::load(&tx, &proj)?;
                let mut step_val = json!({
                    "kind": "project",
                    "action": "create",
                    "project": proj.name,
                    "instance": uid,
                    "status": proj.status,
                    "workspace_mode": workspace_mode,
                    "automatic": false,
                    "board_version": board.version,
                });
                if let Some(mut carried) = pending_staffing.filter(Value::is_object) {
                    carried["project"] = json!(name);
                    step_val["pending_staffing"] = carried;
                }
                work::personal::record_project_plan_step(&tx, &chat_request_id, &step_val)?;
                tx.commit()?;
                Ok(out)
            }
            ControlCommand::GetProject { name } => {
                validate_project_name(&name)?;
                let proj = Self::query_project(&self.db, &name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(proj).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::Work(command) => self.work_control(command),
            ControlCommand::GetWorkQueue { name } => {
                Ok(ControlOutcome::plain(self.work_queue(&name, None)?))
            }
            ControlCommand::ListProjects => {
                let projects = Self::query_all_projects(&self.db)?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(projects).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::SetProjectLeader {
                project_name,
                agent_id,
            } => self.execute_control(ControlCommand::SetProjectLeaderChecked {
                project_name,
                agent_id,
                expected_instance: None,
                expected_leader: None,
                chat_request_id: None,
            }),
            ControlCommand::SetProjectLeaderChecked {
                project_name,
                agent_id,
                expected_instance,
                expected_leader,
                chat_request_id,
            } => {
                validate_project_name(&project_name)?;
                validate_ai_agent_id(&agent_id)?;
                let now = now_ms();
                let tx = self.db.transaction()?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::verify_executing_chat_plan(&tx, req_id)?;
                }
                let proj = Self::query_project(&tx, &project_name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                if proj.status == "deleted" {
                    return conflict("project_deleted");
                }
                if proj.status == "aborted" {
                    return conflict("project_aborted");
                }
                let cur_uid: String = tx.query_row(
                    "SELECT uid FROM project_instances WHERE project = ?1",
                    [&project_name],
                    |r| r.get(0),
                )?;
                if let Some(ref want_uid) = expected_instance {
                    if cur_uid != *want_uid {
                        return conflict("stale_project_instance");
                    }
                }
                if let Some(ref want_leader) = expected_leader {
                    if proj.leader_id != *want_leader {
                        return conflict("leader_changed");
                    }
                }
                let in_proj: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_members WHERE project_name = ?1 AND agent_id = ?2)",
                    params![project_name, agent_id],
                    |r| r.get(0),
                )?;
                if !in_proj {
                    return invalid("agent_not_in_project");
                }
                let target_agent = Self::query_agent(&tx, &agent_id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                if matches!(
                    target_agent.lifecycle_status.as_str(),
                    "degraded" | "failed"
                ) {
                    return conflict("agent_degraded");
                }
                tx.execute(
                    "UPDATE project_members SET is_leader = 0 WHERE project_name = ?1 AND is_leader = 1",
                    [&project_name],
                )?;
                tx.execute(
                    "UPDATE project_members SET is_leader = 1 WHERE project_name = ?1 AND agent_id = ?2",
                    params![project_name, agent_id],
                )?;
                tx.execute(
                    "UPDATE projects SET leader_id = ?1, updated_ms = MAX(updated_ms + 1, ?2) WHERE name = ?3",
                    params![agent_id, now, project_name],
                )?;
                let updated = Self::query_project(&tx, &project_name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let mut events = work::Board::on_status(&tx, &updated)?;
                if let Some(ref req_id) = chat_request_id {
                    let step_val = json!({
                        "kind": "assignment",
                        "action": "leader",
                        "resident_mode": true,
                        "agent": agent_id,
                        "project": project_name,
                        "instance": cur_uid,
                        "previous_leader": proj.leader_id,
                        "count": 0,
                        "created_profiles": 0,
                        "after_run": 0,
                    });
                    work::personal::record_chat_plan_step(&tx, req_id, "assignment", &step_val)?;
                }
                tx.commit()?;
                events.insert(
                    0,
                    StoreEvent {
                        project_name,
                        kind: "leader_changed".into(),
                        agent_id: Some(agent_id.clone()),
                        payload: json!({ "leader_id": agent_id }),
                    },
                );
                Ok(ControlOutcome {
                    value: serde_json::to_value(&updated).unwrap_or(Value::Null),
                    wake: None,
                    events,
                })
            }
            ControlCommand::SetProjectStatus {
                project_name,
                status,
            } => self.execute_control(ControlCommand::SetProjectStatusChecked {
                project_name,
                status,
                expected_instance: None,
                expected_status: None,
                expected_board_version: None,
                expected_residents: None,
                expected_active_runs: None,
                chat_request_id: None,
            }),
            ControlCommand::SetProjectStatusChecked {
                project_name,
                status,
                expected_instance,
                expected_status,
                expected_board_version,
                expected_residents,
                expected_active_runs,
                chat_request_id,
            } => {
                validate_project_name(&project_name)?;
                if !matches!(status.as_str(), "active" | "paused" | "aborted" | "deleted") {
                    return invalid("invalid_project_status");
                }
                let now = now_ms();
                let tx = self.db.transaction()?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::verify_executing_chat_plan(&tx, req_id)?;
                }
                let before_proj = Self::query_project(&tx, &project_name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let cur_uid: String = tx.query_row(
                    "SELECT uid FROM project_instances WHERE project = ?1",
                    [&project_name],
                    |r| r.get(0),
                )?;
                if let Some(ref want_uid) = expected_instance {
                    if cur_uid != *want_uid {
                        return conflict("stale_project_instance");
                    }
                }
                if let Some(ref want_status) = expected_status {
                    if before_proj.status != *want_status {
                        return conflict("project_status_changed");
                    }
                }
                if let Some(want_ver) = expected_board_version {
                    let before_board = work::Board::load(&tx, &before_proj)?;
                    if before_board.version != want_ver {
                        return conflict("stale_work_version");
                    }
                }
                if let Some(want_res) = expected_residents {
                    if before_proj.members.len() != want_res {
                        return conflict("project_members_changed");
                    }
                }
                if let Some(want_runs) = expected_active_runs {
                    let live_runs: i64 = tx.query_row(
                        "SELECT count(*) FROM work_runs WHERE project = ?1 AND ended_ms IS NULL",
                        [&project_name],
                        |r| r.get(0),
                    )?;
                    if live_runs.max(0) as usize != want_runs {
                        return conflict("active_work_run_changed");
                    }
                }
                let before_status_str = before_proj.status.clone();
                let changed = tx.execute(
                    "UPDATE projects SET status = ?1, updated_ms = ?2 WHERE name = ?3",
                    params![status, now, project_name],
                )?;
                if changed == 0 {
                    return not_found("project_not_found");
                }
                match status.as_str() {
                    "paused" => {
                        tx.execute(
                            "UPDATE agents
                             SET lifecycle_status = 'paused', updated_ms = ?1
                             WHERE id IN (SELECT agent_id FROM project_members WHERE project_name = ?2)
                               AND lifecycle_status IN ('idle', 'starting', 'running')",
                            params![now, project_name],
                        )?;
                    }
                    "active" => {
                        tx.execute(
                            "UPDATE agents
                             SET lifecycle_status = 'idle',
                                 last_heartbeat_ms = max(coalesce(last_heartbeat_ms, 0), ?1),
                                 updated_ms = ?1
                             WHERE id IN (SELECT agent_id FROM project_members WHERE project_name = ?2)
                               AND lifecycle_status = 'paused'",
                            params![now, project_name],
                        )?;
                    }
                    "aborted" => {
                        tx.execute(
                            "UPDATE session_nonces
                             SET revoked = 1
                             WHERE revoked = 0
                               AND agent_id IN (SELECT agent_id FROM project_members WHERE project_name = ?1)",
                            [&project_name],
                        )?;
                        tx.execute(
                            "UPDATE subagents
                             SET status = 'cancelled', updated_ms = ?1
                             WHERE project_name = ?2 AND status IN ('queued', 'running')",
                            params![now, project_name],
                        )?;
                        tx.execute(
                            "UPDATE agents
                             SET lifecycle_status = 'stopped',
                                 pid = NULL,
                                 subagent_pid = NULL,
                                 host_session_id = NULL,
                                 updated_ms = ?1
                             WHERE id IN (SELECT agent_id FROM project_members WHERE project_name = ?2)",
                            params![now, project_name],
                        )?;
                    }
                    _ => {}
                }
                let proj = Self::query_project(&tx, &project_name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let mut events = work::Board::on_status(&tx, &proj)?;
                if let Some(ref req_id) = chat_request_id {
                    let after_board = work::Board::load(&tx, &proj)?;
                    let action_name = match status.as_str() {
                        "paused" => "pause",
                        "active" => "resume",
                        "aborted" => "abort",
                        other => other,
                    };
                    let step_val = json!({
                        "kind": "project",
                        "action": action_name,
                        "project": proj.name,
                        "instance": cur_uid,
                        "before_status": before_status_str,
                        "status": proj.status,
                        "board_version": after_board.version,
                    });
                    work::personal::record_project_plan_step(&tx, req_id, &step_val)?;
                }
                tx.commit()?;
                events.insert(
                    0,
                    StoreEvent {
                        project_name,
                        kind: "project_status".into(),
                        agent_id: None,
                        payload: json!({ "status": status }),
                    },
                );
                Ok(ControlOutcome {
                    value: serde_json::to_value(&proj).unwrap_or(Value::Null),
                    wake: None,
                    events,
                })
            }
            ControlCommand::DeleteProject {
                project_name,
                force,
            } => self.execute_control(ControlCommand::DeleteProjectChecked {
                project_name,
                force,
                expected_instance: None,
                expected_status: None,
                expected_board_version: None,
                expected_residents: None,
                chat_request_id: None,
            }),
            ControlCommand::DeleteProjectChecked {
                project_name,
                force,
                expected_instance,
                expected_status,
                expected_board_version,
                expected_residents,
                chat_request_id,
            } => {
                validate_project_name(&project_name)?;
                let tx = self.db.transaction()?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::verify_executing_chat_plan(&tx, req_id)?;
                }
                let proj = Self::query_project(&tx, &project_name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let cur_uid: String = tx.query_row(
                    "SELECT uid FROM project_instances WHERE project = ?1",
                    [&project_name],
                    |r| r.get(0),
                )?;
                if let Some(ref want_uid) = expected_instance {
                    if cur_uid != *want_uid {
                        return conflict("stale_project_instance");
                    }
                }
                if let Some(ref want_status) = expected_status {
                    if proj.status != *want_status {
                        return conflict("project_status_changed");
                    }
                }
                if let Some(want_ver) = expected_board_version {
                    let cur_board = work::Board::load(&tx, &proj)?;
                    if cur_board.version != want_ver {
                        return conflict("stale_work_version");
                    }
                }
                if let Some(want_res) = expected_residents {
                    if proj.members.len() != want_res {
                        return conflict("project_members_changed");
                    }
                }
                git_operations::check_deletion(&tx, &project_name)?;
                work::prepare_delivery_deletion(&tx, &proj)?;
                work::prepare_meeting_deletion(&tx, &proj)?;
                if tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM work_runs WHERE project=? AND ended_ms IS NULL)",
                    [&project_name],
                    |r| r.get::<_, bool>(0),
                )? {
                    return conflict("active_work_run");
                }
                if !force && tx.query_row("SELECT EXISTS(SELECT 1 FROM work_boards WHERE project=? AND json_extract(body,'$.enabled'))",[&project_name],|r|r.get::<_,bool>(0))? {
                    return conflict("project_has_work_board");
                }
                if !proj.members.is_empty() && !force {
                    return conflict("project_has_active_members");
                }
                let now = now_ms();
                if !proj.members.is_empty() {
                    tx.execute(
                        "UPDATE agents
                         SET lifecycle_status = 'idle',
                             pid = NULL,
                             subagent_pid = NULL,
                             host_session_id = NULL,
                             recovery_attempts = 0,
                             recovery_snapshot_json = NULL,
                             updated_ms = ?1
                         WHERE id IN (SELECT agent_id FROM project_members WHERE project_name = ?2)",
                        params![now, project_name],
                    )?;
                }
                tx.execute("DELETE FROM projects WHERE name = ?1", [&project_name])?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::invalidate_deleted_project_records(
                        &tx,
                        &project_name,
                        &cur_uid,
                        req_id,
                    )?;
                    let step_val = json!({
                        "kind": "project",
                        "action": "delete",
                        "project": project_name,
                        "instance": cur_uid,
                        "deleted": true,
                        "status": "deleted",
                        "force": force,
                    });
                    work::personal::record_project_plan_step(&tx, req_id, &step_val)?;
                }
                tx.commit()?;
                work::flush_index(&self.db);
                Ok(ControlOutcome {
                    value: json!({ "deleted": true, "project_name": project_name }),
                    wake: None,
                    events: vec![StoreEvent {
                        project_name,
                        kind: "project_deleted".into(),
                        agent_id: None,
                        payload: json!({ "force": force }),
                    }],
                })
            }
            ControlCommand::HireAgent {
                agent_id,
                project_name,
                harness,
                is_leader,
                role,
                model,
                sub_model,
                workspace_path,
                branch_name,
            } => self.execute_control(ControlCommand::HireAgentChecked(Box::new(
                HireAgentCheckedArgs {
                    agent_id,
                    project_name,
                    harness,
                    is_leader,
                    role,
                    model,
                    sub_model,
                    seat_preference: None,
                    workspace_path,
                    branch_name,
                    expected_instance: None,
                    expected_status: None,
                    expected_members_count: None,
                    chat_request_id: None,
                },
            ))),
            ControlCommand::HireAgentChecked(args) => {
                let HireAgentCheckedArgs {
                    agent_id,
                    project_name,
                    harness,
                    is_leader,
                    role,
                    model,
                    sub_model,
                    seat_preference,
                    workspace_path,
                    branch_name,
                    expected_instance,
                    expected_status,
                    expected_members_count,
                    chat_request_id,
                } = *args;
                validate_ai_agent_id(&agent_id)?;
                validate_project_name(&project_name)?;
                if crate::orchestrator::HarnessKind::parse(&harness).is_err() {
                    return invalid("invalid_harness");
                }
                let now = now_ms();
                let tx = self.db.transaction()?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::verify_executing_chat_plan(&tx, req_id)?;
                    if work::personal::read_chat_plan_step(&tx, req_id, "person_hire_db")?.is_some()
                    {
                        if let Some(existing) = Self::query_agent(&tx, &agent_id)? {
                            if existing.project_name.as_deref() == Some(project_name.as_str()) {
                                tx.commit()?;
                                return Ok(ControlOutcome::plain(
                                    serde_json::to_value(&existing).unwrap_or(Value::Null),
                                ));
                            }
                        }
                    }
                }
                let agent = Self::query_agent(&tx, &agent_id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                if work::secretary_id(&tx)? == agent_id {
                    return conflict("reserved_secretary_identity");
                }
                work::check_resident(&tx, &agent_id, &project_name)?;
                if let Some(existing_proj) = agent.project_name {
                    return conflict(&format!("agent_already_hired:{existing_proj}"));
                }
                let proj = Self::query_project(&tx, &project_name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                if proj.status == "deleted" || proj.status == "aborted" {
                    return conflict("project_not_hireable");
                }
                let cur_uid: String = tx.query_row(
                    "SELECT uid FROM project_instances WHERE project = ?1",
                    [&project_name],
                    |r| r.get(0),
                )?;
                if let Some(ref want_uid) = expected_instance {
                    if cur_uid != *want_uid {
                        return conflict("stale_project_instance");
                    }
                }
                if let Some(ref want_status) = expected_status {
                    if proj.status != *want_status {
                        return conflict("project_status_changed");
                    }
                }
                if let Some(want_cnt) = expected_members_count {
                    if proj.members.len() != want_cnt {
                        return conflict("project_members_changed");
                    }
                }
                if is_leader && proj.leader_id.is_some() {
                    return conflict("project_already_has_leader");
                }
                tx.execute(
                    "INSERT INTO project_members(agent_id, project_name, role, is_leader, harness, model, sub_model, workspace_path, branch_name, hired_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        agent_id,
                        project_name,
                        role,
                        if is_leader { 1 } else { 0 },
                        harness,
                        model,
                        sub_model,
                        workspace_path,
                        branch_name,
                        now
                    ],
                )?;
                if let Some(ref seat_val) = seat_preference {
                    work::roles::bind_hired_seat(
                        &tx,
                        &cur_uid,
                        &agent_id,
                        seat_val,
                        sub_model.as_deref(),
                    )?;
                }
                if is_leader {
                    tx.execute(
                        "UPDATE projects SET leader_id = ?1, updated_ms = ?2 WHERE name = ?3",
                        params![agent_id, now, project_name],
                    )?;
                }
                tx.execute(
                    "UPDATE agents SET lifecycle_status = 'starting', harness = ?1, model = ?2, sub_model = ?3, updated_ms = ?4
                     WHERE id = ?5",
                    params![harness, model, sub_model, now, agent_id],
                )?;
                let updated = Self::query_agent(&tx, &agent_id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                if let Some(ref req_id) = chat_request_id {
                    let db_step = json!({
                        "agent": updated.id,
                        "identity": updated.identity,
                        "name": updated.display_name,
                        "project": project_name,
                        "instance": cur_uid,
                        "role": role,
                        "is_leader": is_leader,
                    });
                    work::personal::record_chat_plan_step(&tx, req_id, "person_hire_db", &db_step)?;
                }
                tx.commit()?;
                Ok(ControlOutcome {
                    value: serde_json::to_value(&updated).unwrap_or(Value::Null),
                    wake: None,
                    events: vec![StoreEvent {
                        project_name,
                        kind: "agent_hired".into(),
                        agent_id: Some(agent_id),
                        payload: json!({
                            "harness": harness,
                            "is_leader": is_leader,
                            "role": role,
                            "branch_name": branch_name,
                        }),
                    }],
                })
            }
            ControlCommand::RollbackHire {
                agent_id,
                project_name,
                restored_leader_id,
                chat_request_id,
            } => {
                validate_ai_agent_id(&agent_id)?;
                validate_project_name(&project_name)?;
                let now = now_ms();
                let tx = self.db.transaction()?;
                if let Some(ref req_id) = chat_request_id {
                    work::personal::delete_chat_plan_step(&tx, req_id, "person_hire_db")?;
                }
                tx.execute(
                    "DELETE FROM project_members WHERE agent_id = ?1 AND project_name = ?2",
                    params![agent_id, project_name],
                )?;
                tx.execute(
                    "UPDATE projects SET leader_id = ?1, updated_ms = ?2 WHERE name = ?3 AND leader_id = ?4",
                    params![restored_leader_id, now, project_name, agent_id],
                )?;
                tx.execute(
                    "UPDATE session_nonces SET revoked = 1 WHERE agent_id = ?1 AND revoked = 0",
                    [&agent_id],
                )?;
                tx.execute(
                    "UPDATE agents
                     SET lifecycle_status = 'idle',
                         harness = NULL,
                         model = NULL,
                         sub_model = NULL,
                         pid = NULL,
                         subagent_pid = NULL,
                         host_session_id = NULL,
                         recovery_attempts = 0,
                         recovery_snapshot_json = NULL,
                         updated_ms = ?1
                     WHERE id = ?2",
                    params![now, agent_id],
                )?;
                let rec = Self::query_agent(&tx, &agent_id)?
                    .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
                tx.commit()?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::SwitchAgent {
                agent_id,
                harness,
                model,
                sub_model,
            } => {
                let tx = self.db.transaction()?;
                let switched = Self::switch_tx(&tx, agent_id, harness, model, sub_model)?;
                tx.commit()?;
                Ok(switched)
            }
            ControlCommand::SendHumanMessage {
                project_name,
                request_id,
                payload,
            } => {
                let tx = self.db.transaction()?;
                let out = Self::send_human_message_tx(
                    &tx,
                    self.capacity,
                    &project_name,
                    None,
                    &request_id,
                    &payload,
                )?;
                tx.commit()?;
                Ok(out)
            }
            ControlCommand::ListQuestions {
                project_name,
                status,
            } => {
                validate_project_name(&project_name)?;
                let _ = Self::query_project(&self.db, &project_name)?
                    .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
                let list = Self::query_questions(&self.db, &project_name, status.as_deref())?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(list).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::AnswerQuestion {
                project_name,
                expected_instance,
                question_id,
                answer_text,
                grant_git_once,
                grant_git_branch,
            } => {
                let tx = self.db.transaction()?;
                if let Some(uid) = expected_instance {
                    Self::require_current_project(&tx, &project_name, &uid)?;
                }
                let result = Self::answer_question_tx(
                    &tx,
                    project_name,
                    question_id,
                    answer_text,
                    grant_git_once,
                    grant_git_branch,
                )?;
                tx.commit()?;
                Ok(result)
            }
            ControlCommand::CreateGitGrant {
                id,
                project_name,
                scope,
                branch,
                operation,
                question_id,
            } => {
                validate_project_name(&project_name)?;
                let now = now_ms();
                let tx = self.db.transaction()?;
                Self::insert_git_grant(
                    &tx,
                    &id,
                    &project_name,
                    &scope,
                    branch.as_deref(),
                    &operation,
                    question_id.as_deref(),
                    now,
                )?;
                let rec = Self::query_git_grant(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("grant_not_found".into()))?;
                tx.commit()?;
                Ok(ControlOutcome {
                    value: serde_json::to_value(&rec).unwrap_or(Value::Null),
                    wake: None,
                    events: vec![StoreEvent {
                        project_name,
                        kind: "git_grant_created".into(),
                        agent_id: None,
                        payload: serde_json::to_value(&rec).unwrap_or(Value::Null),
                    }],
                })
            }
            ControlCommand::CheckGitGrant {
                project_name,
                operation,
                branch,
            } => {
                validate_project_name(&project_name)?;
                if let Some(ref b) = branch {
                    validate_git_branch(b)?;
                }
                let found = Self::find_matching_git_grant(
                    &self.db,
                    &project_name,
                    &operation,
                    branch.as_deref(),
                )?;
                Ok(ControlOutcome::plain(json!({
                    "allowed": found.is_some(),
                    "grant": found,
                })))
            }
            ControlCommand::ConsumeGitGrant {
                project_name,
                operation,
                branch,
            } => {
                validate_project_name(&project_name)?;
                if let Some(ref b) = branch {
                    validate_git_branch(b)?;
                }
                let grant = Self::consume_matching_git_grant(
                    &mut self.db,
                    &project_name,
                    &operation,
                    branch.as_deref(),
                )?;
                let Some(grant) = grant else {
                    return invalid("git_grant_required");
                };
                Ok(ControlOutcome {
                    value: json!({ "consumed": true, "grant": grant }),
                    wake: None,
                    events: vec![StoreEvent {
                        project_name,
                        kind: "git_grant_consumed".into(),
                        agent_id: None,
                        payload: serde_json::to_value(&grant).unwrap_or(Value::Null),
                    }],
                })
            }
            ControlCommand::RevokeGitGrant {
                project_name,
                grant_id,
            } => {
                validate_project_name(&project_name)?;
                let changed = self.db.execute(
                    "UPDATE git_grants SET revoked = 1 WHERE id = ?1 AND project_name = ?2",
                    params![grant_id, project_name],
                )?;
                if changed == 0 {
                    return not_found("grant_not_found");
                }
                Ok(ControlOutcome::plain(
                    json!({ "revoked": true, "id": grant_id }),
                ))
            }
            ControlCommand::ListGitGrants { project_name } => {
                validate_project_name(&project_name)?;
                let grants = Self::query_git_grants(&self.db, &project_name)?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(grants).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::RequestGitMerge {
                agent_id,
                branch,
                summary,
                blocking,
                request_id,
                question_id,
            } => {
                validate_ai_agent_id(&agent_id)?;
                if Self::query_agent(&self.db, &agent_id)?.is_none() {
                    return not_found("agent_not_found");
                }
                let (value, wake, events) = self.request_git_merge_impl(
                    &agent_id,
                    branch.as_deref(),
                    &summary,
                    blocking,
                    request_id.as_deref(),
                    question_id.as_deref(),
                )?;
                Ok(ControlOutcome {
                    value,
                    wake,
                    events,
                })
            }
            ControlCommand::UpsertSubagent {
                id,
                captain_id,
                project_name,
                role,
                model,
                prompt,
                status,
                host_session_id,
            } => {
                validate_ai_agent_id(&captain_id)?;
                validate_project_name(&project_name)?;
                if crate::orchestrator::SubagentRole::parse(&role).is_err() {
                    return invalid("invalid_subagent_role");
                }
                if !matches!(
                    status.as_str(),
                    "queued" | "running" | "completed" | "failed" | "cancelled"
                ) {
                    return invalid("invalid_subagent_status");
                }
                let now = now_ms();
                self.db.execute(
                    "INSERT INTO subagents(id, captain_id, project_name, role, model, prompt, status, host_session_id, last_heartbeat_ms, created_ms, updated_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?9)
                     ON CONFLICT(id) DO UPDATE SET
                        status = excluded.status,
                        host_session_id = coalesce(excluded.host_session_id, subagents.host_session_id),
                        last_heartbeat_ms = excluded.last_heartbeat_ms,
                        updated_ms = excluded.updated_ms",
                    params![id, captain_id, project_name, role, model, prompt, status, host_session_id, now],
                )?;
                let rec = Self::query_subagent(&self.db, &id)?
                    .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::UpdateSubagentStatus {
                id,
                status,
                host_session_id,
                output_summary,
                error_text,
            } => {
                if !matches!(
                    status.as_str(),
                    "queued" | "running" | "completed" | "failed" | "cancelled"
                ) {
                    return invalid("invalid_subagent_status");
                }
                let now = now_ms();
                let tx = self.db.transaction()?;
                let existing = Self::query_subagent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
                let is_terminal = matches!(
                    existing.status.as_str(),
                    "completed" | "failed" | "cancelled"
                );
                let next_status = if is_terminal { existing.status } else { status };
                let next_host_sid = if is_terminal {
                    existing.host_session_id
                } else {
                    host_session_id.or(existing.host_session_id)
                };
                let next_out = if is_terminal {
                    existing.output_summary
                } else {
                    output_summary.or(existing.output_summary)
                };
                let next_err = if is_terminal {
                    existing.error_text
                } else {
                    error_text.or(existing.error_text)
                };
                let next_hb = existing.last_heartbeat_ms.max(now);
                tx.execute(
                    "UPDATE subagents
                     SET status = ?1,
                         host_session_id = ?2,
                         output_summary = ?3,
                         error_text = ?4,
                         last_heartbeat_ms = ?5,
                         updated_ms = ?6
                     WHERE id = ?7",
                    params![
                        next_status,
                        next_host_sid,
                        next_out,
                        next_err,
                        next_hb,
                        now,
                        id
                    ],
                )?;
                let rec = Self::query_subagent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
                tx.commit()?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::UpdateSubagentRuntime {
                id,
                status,
                host_session_id,
                external_session_id,
                output_summary,
                error_text,
                last_heartbeat_ms,
                recovery_attempts,
                recovery_snapshot_json,
            } => {
                if let Some(ref st) = status {
                    if !matches!(
                        st.as_str(),
                        "queued" | "running" | "completed" | "failed" | "cancelled"
                    ) {
                        return invalid("invalid_subagent_status");
                    }
                }
                let now = now_ms();
                let tx = self.db.transaction()?;
                let existing = Self::query_subagent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
                let is_terminal = matches!(
                    existing.status.as_str(),
                    "completed" | "failed" | "cancelled"
                );
                let transition_allowed = status.as_ref().is_none_or(|_| !is_terminal);
                let next_status = match status {
                    Some(st) if !is_terminal => st,
                    _ => existing.status,
                };
                let next_host_sid = if transition_allowed {
                    host_session_id.unwrap_or(existing.host_session_id)
                } else {
                    existing.host_session_id
                };
                let next_ext_sid = if transition_allowed {
                    external_session_id.unwrap_or(existing.external_session_id)
                } else {
                    existing.external_session_id
                };
                let next_out = if transition_allowed {
                    output_summary.unwrap_or(existing.output_summary)
                } else {
                    existing.output_summary
                };
                let next_err = if transition_allowed {
                    error_text.unwrap_or(existing.error_text)
                } else {
                    existing.error_text
                };
                let next_hb = last_heartbeat_ms.map_or(existing.last_heartbeat_ms, |ts| {
                    existing.last_heartbeat_ms.max(ts)
                });
                let next_attempts = recovery_attempts.unwrap_or(existing.recovery_attempts);
                let next_snap = recovery_snapshot_json.unwrap_or(existing.recovery_snapshot_json);
                tx.execute(
                    "UPDATE subagents
                     SET status = ?1,
                         host_session_id = ?2,
                         external_session_id = ?3,
                         output_summary = ?4,
                         error_text = ?5,
                         last_heartbeat_ms = ?6,
                         recovery_attempts = ?7,
                         recovery_snapshot_json = ?8,
                         updated_ms = ?9
                     WHERE id = ?10",
                    params![
                        next_status,
                        next_host_sid,
                        next_ext_sid,
                        next_out,
                        next_err,
                        next_hb,
                        next_attempts,
                        next_snap,
                        now,
                        id
                    ],
                )?;
                let rec = Self::query_subagent(&tx, &id)?
                    .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
                tx.commit()?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::SubagentSpawn {
                captain_id,
                role,
                prompt,
                model,
            } => {
                validate_ai_agent_id(&captain_id)?;
                let req = json!({
                    "op": "subagent_spawn",
                    "role": role,
                    "prompt": prompt,
                    "model": model,
                });
                let (value, wake, events) = self.op_subagent_spawn(&captain_id, &req)?;
                Ok(ControlOutcome {
                    value,
                    wake,
                    events,
                })
            }
            ControlCommand::SubagentStatus {
                captain_id,
                subagent_id,
                status,
            } => {
                validate_ai_agent_id(&captain_id)?;
                let req = json!({
                    "op": "subagent_status",
                    "subagent_id": subagent_id,
                    "status": status,
                });
                let value = self.op_subagent_status(&captain_id, &req)?;
                Ok(ControlOutcome::plain(value))
            }
            ControlCommand::SubagentOutput {
                captain_id,
                subagent_id,
            } => {
                validate_ai_agent_id(&captain_id)?;
                let req = json!({
                    "op": "subagent_output",
                    "subagent_id": subagent_id,
                });
                let value = self.op_subagent_output(&captain_id, &req)?;
                Ok(ControlOutcome::plain(value))
            }
            ControlCommand::SubagentCancel {
                captain_id,
                subagent_id,
            } => {
                validate_ai_agent_id(&captain_id)?;
                let req = json!({
                    "op": "subagent_cancel",
                    "subagent_id": subagent_id,
                });
                let (value, wake, events) = self.op_subagent_cancel(&captain_id, &req)?;
                Ok(ControlOutcome {
                    value,
                    wake,
                    events,
                })
            }
            ControlCommand::CancelAgentSubagents { captain_id, reason } => {
                validate_ai_agent_id(&captain_id)?;
                let now = now_ms();
                let tx = self.db.transaction()?;
                let mut stmt = tx.prepare(
                    "SELECT id, captain_id, project_name, role, model, prompt, status, host_session_id,
                            external_session_id, output_summary, error_text, last_heartbeat_ms,
                            recovery_attempts, recovery_snapshot_json, created_ms, updated_ms
                     FROM subagents
                     WHERE captain_id = ?1 AND status IN ('queued', 'running')
                     ORDER BY created_ms ASC",
                )?;
                let active_list = stmt
                    .query_map([&captain_id], row_to_subagent)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                tx.execute(
                    "UPDATE subagents
                     SET status = 'cancelled',
                         error_text = coalesce(error_text, ?1),
                         updated_ms = ?2
                     WHERE captain_id = ?3 AND status IN ('queued', 'running')",
                    params![reason, now, captain_id],
                )?;
                let mut cancelled = Vec::with_capacity(active_list.len());
                let mut events = Vec::with_capacity(active_list.len());
                for sub in active_list {
                    let rec = Self::query_subagent(&tx, &sub.id)?.unwrap_or(sub);
                    events.push(StoreEvent {
                        project_name: rec.project_name.clone(),
                        kind: "subagent_cancelled".into(),
                        agent_id: Some(captain_id.clone()),
                        payload: json!({
                            "subagent_id": rec.id,
                            "status": rec.status,
                        }),
                    });
                    cancelled.push(rec);
                }
                tx.commit()?;
                Ok(ControlOutcome {
                    value: serde_json::to_value(&cancelled).unwrap_or(Value::Null),
                    wake: None,
                    events,
                })
            }
            ControlCommand::GetSubagent { id } => {
                let rec = Self::query_subagent(&self.db, &id)?
                    .ok_or_else(|| Error::NotFound("subagent_not_found".into()))?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::RecordHumanAlert {
                project_name,
                asked_by,
                prompt,
                metadata,
            } => {
                validate_project_name(&project_name)?;
                let now = now_ms();
                let qid = format!("alert-{}-{}", now, mint_random_hex(4)?);
                let metadata_json = metadata.as_ref().map(Value::to_string);
                let tx = self.db.transaction()?;
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE name = ?1)",
                    [&project_name],
                    |r| r.get(0),
                )?;
                if !exists {
                    return not_found("project_not_found");
                }
                tx.execute(
                    "INSERT INTO human_questions(id, project_name, asked_by, kind, prompt, options_json, metadata_json, status, submission_id, created_ms)
                     VALUES (?1, ?2, ?3, 'alert', ?4, NULL, ?5, 'pending', NULL, ?6)",
                    params![qid, project_name, asked_by, prompt, metadata_json, now],
                )?;
                let rec = Self::query_question(&tx, &project_name, &qid)?
                    .ok_or_else(|| Error::NotFound("question_not_found".into()))?;
                tx.commit()?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::ClaimQueuedSubagent { captain_id } => {
                // One transaction checks capacity, current membership and project state
                // and pins the session id *before* handing a prompt to the host.
                // Queued records with a session already pinned need reconciliation.
                let tx = self.db.transaction()?;
                let project: Option<String> = tx
                    .query_row(
                        "SELECT project_name FROM project_members WHERE agent_id=?",
                        [&captain_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(project) = project else {
                    return Ok(ControlOutcome::plain(Value::Null));
                };
                let restricted = work::restricted_worker(&tx, &project, &captain_id)?;
                let id: Option<String>=tx.query_row(
                    "UPDATE subagents SET host_session_id=id, updated_ms=?2
                     WHERE rowid=(
                        SELECT s.rowid FROM subagents s
                        JOIN project_members pm ON pm.agent_id=s.captain_id AND pm.project_name=s.project_name
                        JOIN projects p ON p.name=s.project_name
                        JOIN project_instances i ON i.project=s.project_name
                        WHERE s.captain_id=?1 AND s.status='queued' AND s.host_session_id IS NULL
                        AND p.status='active' AND pm.sub_model IS NOT NULL
                        AND ((p.leader_id IS NOT s.captain_id AND NOT ?4) OR s.role!='worker')
                        AND NOT EXISTS(SELECT 1 FROM project_pauses WHERE uid=i.uid)
                        ORDER BY s.created_ms,s.rowid LIMIT 1)
                     AND (SELECT count(*) FROM subagents WHERE captain_id=?1
                        AND (status='running' OR (status='queued' AND host_session_id IS NOT NULL))) < ?3
                     RETURNING id",params![captain_id,now_ms(),crate::orchestrator::SUBAGENT_HOST_CAPACITY,restricted],
                    |r|r.get(0)).optional()?;
                let row = id
                    .as_deref()
                    .map(|id| Self::query_subagent(&tx, id))
                    .transpose()?
                    .flatten();
                tx.commit()?;
                Ok(ControlOutcome::plain(json!(row)))
            }
            ControlCommand::ListSubagents {
                captain_id,
                project_name,
                status,
            } => {
                let mut stmt = self.db.prepare(
                    "SELECT id, captain_id, project_name, role, model, prompt, status, host_session_id,
                            external_session_id, output_summary, error_text, last_heartbeat_ms,
                            recovery_attempts, recovery_snapshot_json, created_ms, updated_ms
                     FROM subagents
                     WHERE (?1 IS NULL OR captain_id = ?1)
                       AND (?2 IS NULL OR project_name = ?2)
                       AND (?3 IS NULL OR status = ?3)
                     ORDER BY created_ms DESC",
                )?;
                let list = stmt
                    .query_map(params![captain_id, project_name, status], row_to_subagent)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(list).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::UpsertExecJob {
                id,
                owner_agent_id,
                subagent_id,
                project_name,
                pgid,
                pid,
                command,
                cwd,
                timeout_sec,
                log_path,
            } => {
                validate_ai_agent_id(&owner_agent_id)?;
                if let Some(ref p) = project_name {
                    validate_project_name(p)?;
                }
                let now = now_ms();
                self.db.execute(
                    "INSERT INTO exec_jobs(id, owner_agent_id, subagent_id, project_name, pgid, pid, command, cwd, status, log_path, last_output_ms, timeout_sec, created_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'running', ?9, ?10, ?11, ?10)
                     ON CONFLICT(id) DO UPDATE SET
                        pgid = coalesce(excluded.pgid, exec_jobs.pgid),
                        pid = coalesce(excluded.pid, exec_jobs.pid),
                        last_output_ms = excluded.last_output_ms",
                    params![
                        id,
                        owner_agent_id,
                        subagent_id,
                        project_name,
                        pgid,
                        pid,
                        command,
                        cwd,
                        log_path,
                        now,
                        timeout_sec
                    ],
                )?;
                let rec = Self::query_exec_job(&self.db, &id)?
                    .ok_or_else(|| Error::NotFound("exec_job_not_found".into()))?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::UpdateExecJob {
                id,
                status,
                exit_code,
                last_output_ms,
            } => {
                if !matches!(
                    status.as_str(),
                    "running" | "completed" | "failed" | "killed" | "timed_out"
                ) {
                    return invalid("invalid_exec_job_status");
                }
                let now = now_ms();
                let finished_ms = if status == "running" { None } else { Some(now) };
                let out_ms = last_output_ms.unwrap_or(now);
                let changed = self.db.execute(
                    "UPDATE exec_jobs
                     SET status = CASE WHEN status = 'running' THEN ?1 ELSE status END,
                         exit_code = coalesce(?2, exit_code),
                         last_output_ms = max(last_output_ms, ?3),
                         finished_ms = coalesce(?4, finished_ms)
                     WHERE id = ?5",
                    params![status, exit_code, out_ms, finished_ms, id],
                )?;
                if changed == 0 {
                    return not_found("exec_job_not_found");
                }
                let rec = Self::query_exec_job(&self.db, &id)?
                    .ok_or_else(|| Error::NotFound("exec_job_not_found".into()))?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(rec).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::ListExecJobs {
                owner_agent_id,
                project_name,
                status,
            } => {
                let mut stmt = self.db.prepare(
                    "SELECT id, owner_agent_id, subagent_id, project_name, pgid, pid, command, cwd,
                            status, exit_code, log_path, last_output_ms, timeout_sec, created_ms, finished_ms
                     FROM exec_jobs
                     WHERE (?1 IS NULL OR owner_agent_id = ?1)
                       AND (?2 IS NULL OR project_name = ?2)
                       AND (?3 IS NULL OR status = ?3)
                     ORDER BY created_ms DESC",
                )?;
                let list = stmt
                    .query_map(
                        params![owner_agent_id, project_name, status],
                        row_to_exec_job,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(ControlOutcome::plain(
                    serde_json::to_value(list).unwrap_or(Value::Null),
                ))
            }
            ControlCommand::ReconcileStaleExecJobs => {
                let now = now_ms();
                let reconciled = self.db.execute(
                    "UPDATE exec_jobs
                     SET status = 'killed',
                         finished_ms = coalesce(finished_ms, ?1)
                     WHERE status = 'running'",
                    params![now],
                )? as u64;
                Ok(ControlOutcome::plain(json!({
                    "reconciled": reconciled,
                    "finished_ms": now,
                })))
            }
            ControlCommand::MintSessionNonce {
                agent_id,
                project_name,
                role,
                harness,
                ttl_ms,
            } => {
                validate_ai_agent_id(&agent_id)?;
                validate_project_name(&project_name)?;
                if !matches!(role.as_str(), "captain" | "subagent") {
                    return invalid("invalid_nonce_role");
                }
                if crate::orchestrator::HarnessKind::parse(&harness).is_err() {
                    return invalid("invalid_harness");
                }
                let raw_nonce = mint_random_hex(32)?;
                let nonce_hash = sha256_hex(&raw_nonce);
                let now = now_ms();
                let expires_ms = now.saturating_add(ttl_ms.max(1_000));
                self.db.execute(
                    "INSERT INTO session_nonces(nonce_hash, agent_id, project_name, role, harness, issued_ms, expires_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![nonce_hash, agent_id, project_name, role, harness, now, expires_ms],
                )?;
                Ok(ControlOutcome::plain(json!({
                    "nonce": raw_nonce,
                    "agent_id": agent_id,
                    "project_name": project_name,
                    "role": role,
                    "harness": harness,
                    "issued_ms": now,
                    "expires_ms": expires_ms,
                })))
            }
            ControlCommand::VerifyAndConsumeNonce {
                nonce,
                agent_id,
                project_name,
                role,
                harness,
            } => {
                if let Some(ref aid) = agent_id {
                    validate_ai_agent_id(aid)?;
                }
                let nonce_hash = sha256_hex(&nonce);
                let now = now_ms();
                let tx = self.db.transaction()?;
                struct NonceRow {
                    agent_id: String,
                    project_name: String,
                    role: String,
                    harness: String,
                    expires_ms: i64,
                    consumed_ms: Option<i64>,
                    revoked: i64,
                }
                let row = tx
                    .query_row(
                        "SELECT agent_id, project_name, role, harness, expires_ms, consumed_ms, revoked
                         FROM session_nonces WHERE nonce_hash = ?1",
                        [&nonce_hash],
                        |r| {
                            Ok(NonceRow {
                                agent_id: r.get(0)?,
                                project_name: r.get(1)?,
                                role: r.get(2)?,
                                harness: r.get(3)?,
                                expires_ms: r.get(4)?,
                                consumed_ms: r.get(5)?,
                                revoked: r.get(6)?,
                            })
                        },
                    )
                    .optional()?;
                let Some(NonceRow {
                    agent_id: stored_agent,
                    project_name: stored_project,
                    role: stored_role,
                    harness: stored_harness,
                    expires_ms,
                    consumed_ms,
                    revoked,
                }) = row
                else {
                    return invalid("invalid_session_nonce");
                };
                if revoked != 0
                    || consumed_ms.is_some()
                    || now > expires_ms
                    || agent_id.as_deref().is_some_and(|a| a != stored_agent)
                    || project_name.as_deref().is_some_and(|p| p != stored_project)
                    || role.as_deref().is_some_and(|r| r != stored_role)
                    || harness
                        .as_deref()
                        .is_some_and(|h| !h.eq_ignore_ascii_case(&stored_harness))
                {
                    return invalid("invalid_session_nonce");
                }
                tx.execute(
                    "UPDATE session_nonces SET consumed_ms = ?1 WHERE nonce_hash = ?2",
                    params![now, nonce_hash],
                )?;
                tx.commit()?;
                Ok(ControlOutcome::plain(json!({
                    "valid": true,
                    "agent_id": stored_agent,
                    "project_name": stored_project,
                    "role": stored_role,
                    "harness": stored_harness,
                    "consumed_ms": now,
                })))
            }
            ControlCommand::RevokeSessionNonces { agent_id } => {
                validate_ai_agent_id(&agent_id)?;
                let count = self.db.execute(
                    "UPDATE session_nonces SET revoked = 1 WHERE agent_id = ?1 AND revoked = 0",
                    [&agent_id],
                )?;
                Ok(ControlOutcome::plain(json!({
                    "agent_id": agent_id,
                    "revoked_count": count,
                })))
            }
            ControlCommand::RevokeSessionNonce { agent_id, nonce } => {
                validate_ai_agent_id(&agent_id)?;
                let nonce_hash = sha256_hex(&nonce);
                let count = self.db.execute(
                    "UPDATE session_nonces SET revoked = 1 WHERE agent_id = ?1 AND nonce_hash = ?2 AND revoked = 0",
                    params![agent_id, nonce_hash],
                )?;
                Ok(ControlOutcome::plain(json!({
                    "agent_id": agent_id,
                    "revoked_count": count,
                })))
            }
            ControlCommand::ResolveAgentWorkspace { id } => {
                validate_ai_agent_id(&id)?;
                match Self::sender_scope(&self.db, &id)? {
                    SenderScope::ManagedProject { project_name, .. } => {
                        let workspace_path: Option<String> = self
                            .db
                            .query_row(
                                "SELECT workspace_path FROM project_members WHERE agent_id = ?1",
                                [&id],
                                |r| r.get(0),
                            )
                            .optional()?;
                        let Some(ws) = workspace_path else {
                            return invalid("agent_not_in_project");
                        };
                        Ok(ControlOutcome::plain(json!({
                            "mode": "managed",
                            "project_name": project_name,
                            "workspace_path": ws,
                        })))
                    }
                    SenderScope::LegacyRoster => Ok(ControlOutcome::plain(json!({
                        "mode": "legacy",
                        "project_name": null,
                        "workspace_path": null,
                    }))),
                }
            }
            ControlCommand::ChatPlanStep {
                request_id,
                step,
                write,
                delete,
            } => {
                let tx = self.db.transaction()?;
                if delete {
                    work::personal::delete_chat_plan_step(&tx, &request_id, &step)?;
                    tx.commit()?;
                    return Ok(ControlOutcome::plain(json!({"deleted": true})));
                }
                if let Some(ref body) = write {
                    work::personal::verify_executing_chat_plan(&tx, &request_id)?;
                    work::personal::record_chat_plan_step(&tx, &request_id, &step, body)?;
                    tx.commit()?;
                    return Ok(ControlOutcome::plain(json!({"saved": true})));
                }
                let val = work::personal::read_chat_plan_step(&tx, &request_id, &step)?;
                tx.commit()?;
                Ok(ControlOutcome::plain(json!({"step": val})))
            }
        }
    }

    pub(in crate::store) fn send_human_message_tx(
        tx: &rusqlite::Transaction<'_>,
        capacity: i64,
        project_name: &str,
        expected_instance: Option<&str>,
        request_id: &str,
        payload: &Value,
    ) -> Result<ControlOutcome> {
        validate_project_name(project_name)?;
        if request_id.is_empty() || request_id.len() > 128 {
            return invalid("invalid_request_id");
        }
        let content = payload.to_string();
        if content.len() > 32 * 1024 {
            return invalid("invalid_payload");
        }
        let proj = Self::query_project(tx, project_name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if proj.status == "deleted" {
            return conflict("project_deleted");
        }
        if proj.status == "aborted" {
            return conflict("project_aborted");
        }
        if let Some(want_uid) = expected_instance {
            Self::require_current_project(tx, project_name, want_uid)?;
        }
        let Some(leader_id) = proj.leader_id.clone() else {
            return conflict("no_active_leader");
        };
        let prior = tx
            .query_row(
                "SELECT s.id, s.destination, s.payload, s.project_name,
                        (SELECT m.id FROM messages m WHERE m.submission = s.id AND m.recipient = s.destination ORDER BY m.id LIMIT 1)
                 FROM submissions s
                 WHERE s.sender = '0' AND s.request_id = ?1",
                [request_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                    ))
                },
            )
            .optional()?;
        if let Some((sub_id, prev_dest, prev_payload, prev_proj, prev_msg_id)) = prior {
            if prev_proj.as_deref() != Some(project_name)
                || prev_dest != leader_id
                || prev_payload != content
            {
                return conflict("request_id_conflict");
            }
            return Ok(ControlOutcome::plain(json!({
                "submission_id": sub_id,
                "message_id": prev_msg_id,
                "sender": "0",
                "recipient": prev_dest,
                "project_name": project_name,
            })));
        }
        let full: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE recipient=?1 AND read_ms IS NULL LIMIT 1 OFFSET ?2)",
            params![leader_id, capacity - 1],
            |r| r.get(0),
        )?;
        if full {
            return conflict(&format!("inbox_full:{leader_id}"));
        }
        let now = now_ms();
        tx.execute(
            "INSERT INTO submissions(sender, request_id, destination, payload, reply_to, thread_id, created_ms, project_name)
             VALUES ('0', ?1, ?2, ?3, NULL, NULL, ?4, ?5)",
            params![request_id, leader_id, content, now, project_name],
        )?;
        let submission_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO messages(submission, recipient) VALUES (?1, ?2)",
            params![submission_id, leader_id],
        )?;
        let msg_id = tx.last_insert_rowid();
        Ok(ControlOutcome {
            value: json!({
                "submission_id": submission_id,
                "message_id": msg_id,
                "sender": "0",
                "recipient": leader_id,
                "project_name": project_name,
            }),
            wake: Some((Wake::Mail, vec![leader_id.clone()])),
            events: vec![StoreEvent {
                project_name: project_name.to_owned(),
                kind: "human_message".into(),
                agent_id: Some(leader_id),
                payload: json!({
                    "submission_id": submission_id,
                    "message_id": msg_id,
                    "sender": "0",
                    "payload": payload,
                }),
            }],
        })
    }

    fn query_agent(conn: &Connection, id: &str) -> Result<Option<AgentRecord>> {
        conn.query_row(
            "SELECT a.id, a.name, a.credentials_path, a.lifecycle_status, a.harness,
                    a.model, a.sub_model, a.pid, a.subagent_pid, a.host_session_id,
                    a.last_heartbeat_ms, a.last_error, a.recovery_attempts,
                    a.recovery_snapshot_json, pm.project_name, coalesce(pm.is_leader, 0),
                    pm.role, pm.workspace_path, pm.branch_name, a.created_ms, a.updated_ms,
                    n.display_name,n.identity,n.revision
             FROM agents a JOIN person_profiles n ON n.agent=a.id
             LEFT JOIN project_members pm ON pm.agent_id = a.id
             WHERE a.id = ?1",
            [id],
            row_to_agent,
        )
        .optional()
        .map_err(Into::into)
    }

    fn query_all_agents(conn: &Connection) -> Result<Vec<AgentRecord>> {
        let mut stmt = conn.prepare(
            "SELECT a.id, a.name, a.credentials_path, a.lifecycle_status, a.harness,
                    a.model, a.sub_model, a.pid, a.subagent_pid, a.host_session_id,
                    a.last_heartbeat_ms, a.last_error, a.recovery_attempts,
                    a.recovery_snapshot_json, pm.project_name, coalesce(pm.is_leader, 0),
                    pm.role, pm.workspace_path, pm.branch_name, a.created_ms, a.updated_ms,
                    n.display_name,n.identity,n.revision
             FROM agents a JOIN person_profiles n ON n.agent=a.id
             LEFT JOIN project_members pm ON pm.agent_id = a.id
             ORDER BY CAST(a.id AS INTEGER), a.id",
        )?;
        let rows = stmt
            .query_map([], row_to_agent)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn query_project(conn: &Connection, name: &str) -> Result<Option<ProjectRecord>> {
        let header = conn
            .query_row(
                "SELECT name, location, hub_git_path, status, leader_id, created_ms, updated_ms,
                        (SELECT count(*) FROM human_questions WHERE project_name = projects.name AND status = 'pending')
                 FROM projects WHERE name = ?1",
                [name],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            name,
            location,
            hub_git_path,
            status,
            leader_id,
            created_ms,
            updated_ms,
            pending_questions,
        )) = header
        else {
            return Ok(None);
        };
        let mut stmt = conn.prepare(
            "SELECT pm.agent_id, n.display_name, pm.project_name, pm.role, pm.is_leader, pm.harness,
                    pm.model, pm.sub_model, a.lifecycle_status, a.last_heartbeat_ms,
                    pm.workspace_path, pm.branch_name, pm.hired_ms
             FROM project_members pm
             JOIN agents a ON a.id = pm.agent_id
             JOIN person_profiles n ON n.agent=a.id
             WHERE pm.project_name = ?1
             ORDER BY CAST(pm.agent_id AS INTEGER), pm.agent_id",
        )?;
        let members = stmt
            .query_map([&name], |r| {
                Ok(ProjectMemberRecord {
                    agent_id: r.get(0)?,
                    agent_name: r.get(1)?,
                    project_name: r.get(2)?,
                    role: r.get(3)?,
                    is_leader: r.get::<_, i64>(4)? != 0,
                    harness: r.get(5)?,
                    model: r.get(6)?,
                    sub_model: r.get(7)?,
                    lifecycle_status: r.get(8)?,
                    last_heartbeat_ms: r.get(9)?,
                    workspace_path: r.get(10)?,
                    branch_name: r.get(11)?,
                    hired_ms: r.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let snapshot_id=conn.query_row("SELECT s.head FROM snapshot_projects s JOIN project_instances i USING(uid) WHERE i.project=?",
            [&name],|r|r.get::<_,String>(0)).optional()?;
        Ok(Some(ProjectRecord {
            name,
            location,
            hub_git_path,
            snapshot_id,
            status,
            leader_id,
            members,
            pending_questions,
            created_ms,
            updated_ms,
        }))
    }

    fn query_all_projects(conn: &Connection) -> Result<Vec<ProjectRecord>> {
        let mut stmt =
            conn.prepare("SELECT name FROM projects ORDER BY created_ms ASC, name ASC")?;
        let names = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            if let Some(p) = Self::query_project(conn, &name)? {
                out.push(p);
            }
        }
        Ok(out)
    }

    pub(in crate::store) fn compute_fire_guards(
        conn: &Connection,
        id: &str,
    ) -> Result<FireGuardStatus> {
        let agent = Self::query_agent(conn, id)?
            .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
        let active_subagents: i64 = conn.query_row(
            "SELECT count(*) FROM subagents WHERE captain_id = ?1 AND status IN ('queued', 'running')",
            [id],
            |r| r.get(0),
        )?;
        let active_exec_jobs: i64 = conn.query_row(
            "SELECT count(*) FROM exec_jobs WHERE owner_agent_id = ?1 AND status = 'running'",
            [id],
            |r| r.get(0),
        )?;
        let mut busy_reasons = Vec::new();
        if matches!(agent.lifecycle_status.as_str(), "starting" | "running") {
            busy_reasons.push(format!("agent_lifecycle_{}", agent.lifecycle_status));
        }
        if active_subagents > 0 {
            busy_reasons.push(format!("active_subagents:{active_subagents}"));
        }
        if active_exec_jobs > 0 {
            busy_reasons.push(format!("active_exec_jobs:{active_exec_jobs}"));
        }
        Ok(FireGuardStatus {
            agent_id: agent.id,
            project_name: agent.project_name,
            workspace_path: agent.workspace_path,
            branch_name: agent.branch_name,
            lifecycle_status: agent.lifecycle_status,
            active_subagents,
            active_exec_jobs,
            busy_reasons,
        })
    }

    // A question ID may be chosen by a project leader and reused after
    // deletion. Validate the instance in the transaction that consumes it.
    fn require_current_project(db: &Connection, project: &str, uid: &str) -> Result<()> {
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_instances i JOIN projects p ON p.name=i.project
             WHERE i.project=? AND i.uid=? AND p.status IN ('active','paused'))",
            params![project, uid],
            |row| row.get::<_, bool>(0),
        )? {
            return conflict("stale_project_instance");
        }
        Ok(())
    }

    fn answer_question_tx(
        tx: &Connection,
        project_name: String,
        question_id: String,
        answer_text: String,
        grant_git_once: Option<(String, Option<String>)>,
        grant_git_branch: Option<(String, String)>,
    ) -> Result<ControlOutcome> {
        validate_project_name(&project_name)?;
        if answer_text.trim().is_empty() {
            return invalid("empty_answer");
        }

        let q = Self::query_question(tx, &project_name, &question_id)?
            .ok_or_else(|| Error::NotFound("question_not_found".into()))?;
        if q.status != "pending" {
            return conflict("question_already_answered");
        }
        let proj = Self::query_project(tx, &project_name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        let target_leader = proj.leader_id.clone().unwrap_or_else(|| q.asked_by.clone());
        let now = now_ms();

        let mut grant_created: Option<GitGrantRecord> = None;
        if let Some((op, branch)) = grant_git_once {
            let gid = format!("grant-{}-{}", now, mint_random_hex(4)?);
            Self::insert_git_grant(
                tx,
                &gid,
                &project_name,
                "once",
                branch.as_deref(),
                &op,
                Some(&question_id),
                now,
            )?;
            grant_created = Self::query_git_grant(tx, &gid)?;
        } else if let Some((op, branch)) = grant_git_branch {
            let gid = format!("grant-{}-{}", now, mint_random_hex(4)?);
            Self::insert_git_grant(
                tx,
                &gid,
                &project_name,
                "branch",
                Some(&branch),
                &op,
                Some(&question_id),
                now,
            )?;
            grant_created = Self::query_git_grant(tx, &gid)?;
        }

        let delivery_payload = json!({
            "type": "human_answer",
            "question_id": question_id,
            "answer": answer_text,
            "git_grant": grant_created,
        })
        .to_string();
        let req_id = format!("answer:{question_id}:{now}");
        tx.execute(
                    "INSERT INTO submissions(sender, request_id, destination, payload, reply_to, thread_id, created_ms, project_name)
                     VALUES ('0', ?1, ?2, ?3, NULL, NULL, ?4, ?5)",
                    params![req_id, target_leader, delivery_payload, now, project_name],
                )?;
        let sub_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO messages(submission, recipient) VALUES (?1, ?2)",
            params![sub_id, target_leader],
        )?;
        tx.execute(
            "UPDATE human_questions
                     SET status = 'answered', answer_text = ?1, answered_by = '0', answered_ms = ?2
                     WHERE id = ?3 AND project_name = ?4",
            params![answer_text, now, question_id, project_name],
        )?;
        let updated = Self::query_question(tx, &project_name, &question_id)?
            .ok_or_else(|| Error::NotFound("question_not_found".into()))?;

        Ok(ControlOutcome {
            value: json!({
                "question": updated,
                "git_grant": grant_created,
                "delivered_to": target_leader,
                "submission_id": sub_id,
            }),
            wake: Some((Wake::Mail, vec![target_leader.clone()])),
            events: vec![StoreEvent {
                project_name,
                kind: "question_answered".into(),
                agent_id: Some(target_leader),
                payload: json!({
                    "question_id": question_id,
                    "answered_by": "0",
                    "git_grant": grant_created,
                }),
            }],
        })
    }

    fn query_question(
        conn: &Connection,
        project_name: &str,
        qid: &str,
    ) -> Result<Option<HumanQuestionRecord>> {
        conn.query_row(
            "SELECT id, project_name, asked_by, kind, prompt, options_json, metadata_json,
                    status, answer_text, answered_by, submission_id, created_ms, answered_ms
             FROM human_questions WHERE project_name = ?1 AND id = ?2",
            params![project_name, qid],
            row_to_question,
        )
        .optional()
        .map_err(Into::into)
    }

    fn query_questions(
        conn: &Connection,
        project_name: &str,
        status: Option<&str>,
    ) -> Result<Vec<HumanQuestionRecord>> {
        let status = status
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
        let mut stmt = conn.prepare(
            "SELECT id, project_name, asked_by, kind, prompt, options_json, metadata_json,
                    status, answer_text, answered_by, submission_id, created_ms, answered_ms
             FROM human_questions
             WHERE project_name = ?1 AND (?2 IS NULL OR status = ?2)
             ORDER BY created_ms ASC",
        )?;
        let rows = stmt
            .query_map(params![project_name, status], row_to_question)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn normalize_git_grant_operation(operation: &str) -> Result<&'static str> {
        match operation {
            "merge_to_origin" | "apply" => Ok("merge_to_origin"),
            "push_remote" => Ok("push_remote"),
            "all" => Ok("all"),
            _ => invalid("invalid_grant_operation"),
        }
    }

    // Legacy branch grants name no order or verified artifact. They cannot
    // prove a remote push excludes local-only work from this instance.
    fn check_git_delivery(conn: &Connection, project: &str, operation: &str) -> Result<()> {
        if matches!(operation, "push_remote" | "all")
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_instances i JOIN order_dispatch d USING(uid)
                    WHERE i.project=? AND d.constraints_json->>'$.create.delivery'='local_only')",
                [project],
                |r| r.get::<_, bool>(0),
            )?
        {
            return conflict("local_delivery_only");
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_git_grant(
        conn: &Connection,
        id: &str,
        project_name: &str,
        scope: &str,
        branch: Option<&str>,
        operation: &str,
        question_id: Option<&str>,
        now: i64,
    ) -> Result<()> {
        if !matches!(scope, "once" | "branch") {
            return invalid("invalid_grant_scope");
        }
        let operation = Self::normalize_git_grant_operation(operation)?;
        Self::check_git_delivery(conn, project_name, operation)?;
        if scope == "branch" && branch.is_none_or(str::is_empty) {
            return invalid("branch_required_for_branch_grant");
        }
        if let Some(b) = branch {
            validate_git_branch(b)?;
        }
        conn.execute(
            "INSERT INTO git_grants(id, project_name, scope, branch, operation, granted_by, question_id, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, '0', ?6, ?7)",
            params![id, project_name, scope, branch, operation, question_id, now],
        )?;
        Ok(())
    }

    fn query_git_grant(conn: &Connection, id: &str) -> Result<Option<GitGrantRecord>> {
        conn.query_row(
            "SELECT id, project_name, scope, branch, operation, granted_by, question_id, used, revoked, created_ms, used_ms
             FROM git_grants WHERE id = ?1",
            [id],
            row_to_git_grant,
        )
        .optional()
        .map_err(Into::into)
    }

    fn query_git_grants(conn: &Connection, project_name: &str) -> Result<Vec<GitGrantRecord>> {
        let mut stmt = conn.prepare(
            "SELECT id, project_name, scope, branch, operation, granted_by, question_id, used, revoked, created_ms, used_ms
             FROM git_grants WHERE project_name = ?1 ORDER BY created_ms DESC",
        )?;
        let rows = stmt
            .query_map([project_name], row_to_git_grant)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn find_matching_git_grant(
        conn: &Connection,
        project_name: &str,
        operation: &str,
        branch: Option<&str>,
    ) -> Result<Option<GitGrantRecord>> {
        let operation = Self::normalize_git_grant_operation(operation)?;
        Self::check_git_delivery(conn, project_name, operation)?;
        conn.query_row(
            "SELECT id, project_name, scope, branch, operation, granted_by, question_id, used, revoked, created_ms, used_ms
             FROM git_grants
             WHERE project_name = ?1
               AND revoked = 0
               AND (scope = 'branch' OR used = 0)
               AND (operation = ?2 OR operation = 'all')
               AND (branch IS NULL OR branch = ?3)
             ORDER BY CASE WHEN scope = 'once' THEN 0 ELSE 1 END,
                      CASE WHEN branch IS NOT NULL THEN 0 ELSE 1 END,
                      created_ms ASC
             LIMIT 1",
            params![project_name, operation, branch],
            row_to_git_grant,
        )
        .optional()
        .map_err(Into::into)
    }

    fn consume_matching_git_grant(
        conn: &mut Connection,
        project_name: &str,
        operation: &str,
        branch: Option<&str>,
    ) -> Result<Option<GitGrantRecord>> {
        let operation = Self::normalize_git_grant_operation(operation)?;
        let tx = conn.transaction()?;
        let Some(mut grant) = Self::find_matching_git_grant(&tx, project_name, operation, branch)?
        else {
            return Ok(None);
        };
        if grant.scope == "once" {
            let now = now_ms();
            let updated = tx.execute(
                "UPDATE git_grants SET used = 1, used_ms = ?1 WHERE id = ?2 AND used = 0 AND revoked = 0",
                params![now, grant.id],
            )?;
            if updated == 0 {
                return Ok(None);
            }
            grant.used = true;
            grant.used_ms = Some(now);
        }
        tx.commit()?;
        Ok(Some(grant))
    }

    fn query_subagent(conn: &Connection, id: &str) -> Result<Option<SubagentRecord>> {
        conn.query_row(
            "SELECT id, captain_id, project_name, role, model, prompt, status, host_session_id,
                    external_session_id, output_summary, error_text, last_heartbeat_ms,
                    recovery_attempts, recovery_snapshot_json, created_ms, updated_ms
             FROM subagents WHERE id = ?1",
            [id],
            row_to_subagent,
        )
        .optional()
        .map_err(Into::into)
    }

    fn query_owned_subagent(
        conn: &Connection,
        id: &str,
        captain_id: &str,
    ) -> Result<Option<SubagentRecord>> {
        conn.query_row(
            "SELECT id, captain_id, project_name, role, model, prompt, status, host_session_id,
                    external_session_id, output_summary, error_text, last_heartbeat_ms,
                    recovery_attempts, recovery_snapshot_json, created_ms, updated_ms
             FROM subagents WHERE id = ?1 AND captain_id = ?2",
            params![id, captain_id],
            row_to_subagent,
        )
        .optional()
        .map_err(Into::into)
    }

    fn query_exec_job(conn: &Connection, id: &str) -> Result<Option<ExecJobRecord>> {
        conn.query_row(
            "SELECT id, owner_agent_id, subagent_id, project_name, pgid, pid, command, cwd,
                    status, exit_code, log_path, last_output_ms, timeout_sec, created_ms, finished_ms
             FROM exec_jobs WHERE id = ?1",
            [id],
            row_to_exec_job,
        )
        .optional()
        .map_err(Into::into)
    }
}

fn row_to_agent(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentRecord> {
    Ok(AgentRecord {
        display_name: r.get(21)?,
        identity: r.get(22)?,
        name_revision: r.get(23)?,
        id: r.get(0)?,
        name: r.get(1)?,
        credentials_path: r.get(2)?,
        lifecycle_status: r.get(3)?,
        harness: r.get(4)?,
        model: r.get(5)?,
        sub_model: r.get(6)?,
        pid: r.get(7)?,
        subagent_pid: r.get(8)?,
        host_session_id: r.get(9)?,
        last_heartbeat_ms: r.get(10)?,
        last_error: r.get(11)?,
        recovery_attempts: r.get(12)?,
        recovery_snapshot_json: r.get(13)?,
        project_name: r.get(14)?,
        is_leader: r.get::<_, i64>(15)? != 0,
        role: r.get(16)?,
        workspace_path: r.get(17)?,
        branch_name: r.get(18)?,
        created_ms: r.get(19)?,
        updated_ms: r.get(20)?,
    })
}

fn row_to_question(r: &rusqlite::Row<'_>) -> rusqlite::Result<HumanQuestionRecord> {
    let opts_raw: Option<String> = r.get(5)?;
    let meta_raw: Option<String> = r.get(6)?;
    Ok(HumanQuestionRecord {
        id: r.get(0)?,
        project_name: r.get(1)?,
        asked_by: r.get(2)?,
        kind: r.get(3)?,
        prompt: r.get(4)?,
        options: opts_raw.and_then(|s| serde_json::from_str(&s).ok()),
        metadata: meta_raw.and_then(|s| serde_json::from_str(&s).ok()),
        status: r.get(7)?,
        answer_text: r.get(8)?,
        answered_by: r.get(9)?,
        submission_id: r.get(10)?,
        created_ms: r.get(11)?,
        answered_ms: r.get(12)?,
    })
}

fn row_to_git_grant(r: &rusqlite::Row<'_>) -> rusqlite::Result<GitGrantRecord> {
    Ok(GitGrantRecord {
        id: r.get(0)?,
        project_name: r.get(1)?,
        scope: r.get(2)?,
        branch: r.get(3)?,
        operation: r.get(4)?,
        granted_by: r.get(5)?,
        question_id: r.get(6)?,
        used: r.get::<_, i64>(7)? != 0,
        revoked: r.get::<_, i64>(8)? != 0,
        created_ms: r.get(9)?,
        used_ms: r.get(10)?,
    })
}

fn row_to_subagent(r: &rusqlite::Row<'_>) -> rusqlite::Result<SubagentRecord> {
    Ok(SubagentRecord {
        id: r.get(0)?,
        captain_id: r.get(1)?,
        project_name: r.get(2)?,
        role: r.get(3)?,
        model: r.get(4)?,
        prompt: r.get(5)?,
        status: r.get(6)?,
        host_session_id: r.get(7)?,
        external_session_id: r.get(8)?,
        output_summary: r.get(9)?,
        error_text: r.get(10)?,
        last_heartbeat_ms: r.get(11)?,
        recovery_attempts: r.get(12)?,
        recovery_snapshot_json: r.get(13)?,
        created_ms: r.get(14)?,
        updated_ms: r.get(15)?,
    })
}

fn row_to_exec_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<ExecJobRecord> {
    Ok(ExecJobRecord {
        id: r.get(0)?,
        owner_agent_id: r.get(1)?,
        subagent_id: r.get(2)?,
        project_name: r.get(3)?,
        pgid: r.get(4)?,
        pid: r.get(5)?,
        command: r.get(6)?,
        cwd: r.get(7)?,
        status: r.get(8)?,
        exit_code: r.get(9)?,
        log_path: r.get(10)?,
        last_output_ms: r.get(11)?,
        timeout_sec: r.get(12)?,
        created_ms: r.get(13)?,
        finished_ms: r.get(14)?,
    })
}

fn meeting_phase(db: &Connection, id: &str) -> Result<&'static str> {
    let mut flags = db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM attendees WHERE meeting=?1 AND ready=0),
                EXISTS(SELECT 1 FROM attendees WHERE meeting=?1 AND summary IS NULL)",
    )?;
    let (unready, unsubmitted): (bool, bool) =
        flags.query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(match (unready, unsubmitted) {
        (true, _) => "preparing",
        (false, true) => "exchange",
        (false, false) => "complete",
    })
}

impl Store {
    fn switch_tx(
        tx: &Connection,
        agent_id: String,
        harness: Option<String>,
        model: Option<Option<String>>,
        sub_model: Option<Option<String>>,
    ) -> Result<ControlOutcome> {
        validate_ai_agent_id(&agent_id)?;
        if let Some(ref h) = harness {
            if crate::orchestrator::HarnessKind::parse(h).is_err() {
                return invalid("invalid_harness");
            }
        }
        let now = now_ms();
        let existing = Self::query_agent(tx, &agent_id)?
            .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
        let Some(ref proj_name) = existing.project_name else {
            return conflict("agent_not_hired");
        };
        let proj = Self::query_project(tx, proj_name)?
            .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
        if proj.status == "deleted" {
            return conflict("project_deleted");
        }
        if proj.status == "aborted" {
            return conflict("project_aborted");
        }
        let explicit = model.is_some()
            || harness
                .as_ref()
                .is_some_and(|h| Some(h) != existing.harness.as_ref());
        let next_harness = harness.or(existing.harness.clone());
        let next_model = model.unwrap_or(existing.model.clone());
        let next_sub_model = sub_model.unwrap_or(existing.sub_model.clone());
        if let Some(h) = &next_harness {
            work::roles::sync_switch(
                tx,
                &existing,
                h,
                next_model.clone(),
                explicit,
                next_sub_model.as_deref(),
            )?;
        }
        let was_degraded_or_failed =
            matches!(existing.lifecycle_status.as_str(), "degraded" | "failed");
        let was_stopped = existing.lifecycle_status == "stopped";
        // Changing model configuration must not turn a manual stop into
        // permission for a later project resume to start a host.
        let next_status = if was_degraded_or_failed {
            if proj.status == "paused" {
                "paused"
            } else {
                "idle"
            }
            .to_owned()
        } else {
            existing.lifecycle_status.clone()
        };
        let next_err = if was_degraded_or_failed {
            None
        } else {
            existing.last_error.clone()
        };
        let next_attempts = if was_degraded_or_failed {
            0
        } else {
            existing.recovery_attempts
        };
        tx.execute(
            "UPDATE session_nonces SET revoked = 1 WHERE agent_id = ?1 AND revoked = 0",
            [&agent_id],
        )?;
        if was_degraded_or_failed {
            tx.execute(
                "UPDATE agents
                         SET harness = ?1, model = ?2, sub_model = ?3, lifecycle_status = ?4,
                             last_error = ?5, recovery_attempts = ?6,
                             recovery_snapshot_json = NULL,
                             pid = NULL, subagent_pid = NULL, host_session_id = NULL,
                             updated_ms = ?7
                         WHERE id = ?8",
                params![
                    next_harness,
                    next_model,
                    next_sub_model,
                    next_status,
                    next_err,
                    next_attempts,
                    now,
                    agent_id
                ],
            )?;
        } else if was_stopped {
            tx.execute(
                "UPDATE agents
                         SET harness = ?1, model = ?2, sub_model = ?3, lifecycle_status = ?4,
                             last_error = ?5, recovery_attempts = ?6,
                             pid = NULL, subagent_pid = NULL, host_session_id = NULL,
                             updated_ms = ?7
                         WHERE id = ?8",
                params![
                    next_harness,
                    next_model,
                    next_sub_model,
                    next_status,
                    next_err,
                    next_attempts,
                    now,
                    agent_id
                ],
            )?;
        } else {
            tx.execute(
                "UPDATE agents
                         SET harness = ?1, model = ?2, sub_model = ?3, lifecycle_status = ?4,
                             last_error = ?5, recovery_attempts = ?6, updated_ms = ?7
                         WHERE id = ?8",
                params![
                    next_harness,
                    next_model,
                    next_sub_model,
                    next_status,
                    next_err,
                    next_attempts,
                    now,
                    agent_id
                ],
            )?;
        }
        if existing.project_name.is_some() {
            if let Some(ref h) = next_harness {
                tx.execute(
                            "UPDATE project_members SET harness = ?1, model = ?2, sub_model = ?3 WHERE agent_id = ?4",
                            params![h, next_model, next_sub_model, agent_id],
                        )?;
            }
        }
        let updated = Self::query_agent(tx, &agent_id)?
            .ok_or_else(|| Error::NotFound("agent_not_found".into()))?;
        let mut events = Vec::new();
        if let Some(proj) = updated.project_name.clone() {
            events.push(StoreEvent {
                project_name: proj,
                kind: "agent_switched".into(),
                agent_id: Some(agent_id),
                payload: json!({
                    "harness": updated.harness,
                    "model": updated.model,
                    "sub_model": updated.sub_model,
                    "was_degraded_or_failed": was_degraded_or_failed,
                }),
            });
        }
        Ok(ControlOutcome {
            value: json!({
                "agent": updated,
                "was_degraded_or_failed": was_degraded_or_failed,
            }),
            wake: None,
            events,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir()
                .join(format!("mpa-store-{label}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn migrates_pre_m2_schema_and_reloads_agents() {
        let dir = TempDir::new("migrate");
        let db_path = dir.0.join("mailbox.sqlite3");

        // Create pre-M2.1 4-table database without project_name
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE submissions (
                     id INTEGER PRIMARY KEY, sender TEXT NOT NULL, request_id TEXT NOT NULL,
                     destination TEXT NOT NULL, payload TEXT NOT NULL, reply_to INTEGER,
                     thread_id INTEGER, created_ms INTEGER NOT NULL, UNIQUE(sender, request_id)
                 );
                 CREATE TABLE messages (
                     id INTEGER PRIMARY KEY, submission INTEGER NOT NULL REFERENCES submissions(id),
                     recipient TEXT NOT NULL, read_ms INTEGER
                 );
                 CREATE TABLE meetings (
                     id TEXT PRIMARY KEY, creator TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 1
                 );
                 CREATE TABLE attendees (
                     meeting TEXT NOT NULL REFERENCES meetings(id), agent TEXT NOT NULL,
                     ready INTEGER NOT NULL DEFAULT 0, summary TEXT,
                     PRIMARY KEY(meeting, agent)
                 );",
            )
            .unwrap();
        }

        {
            let mut store = Store::open(&db_path, 64, BTreeSet::new()).unwrap();
            let tok = sha256_hex("secret-token-1");
            store
                .execute_control(ControlCommand::SpawnAgent {
                    id: "1".into(),
                    name: "Alice".into(),
                    token_hash: tok,
                    credentials_path: "/tmp/creds-1.json".into(),
                })
                .unwrap();
        }

        // Reopen and verify persisted agent auth and roster reload
        let store = Store::open(&db_path, 64, BTreeSet::new()).unwrap();
        let auth = store.load_agent_auth().unwrap();
        assert_eq!(auth.get("1"), Some(&sha256_bytes("secret-token-1")));
    }

    #[test]
    fn update_exec_job_is_monotonic_and_never_reverts_terminal_status() {
        let dir = TempDir::new("exec-job-mono");
        let db_path = dir.0.join("mailbox.sqlite3");
        let mut store = Store::open(&db_path, 64, BTreeSet::new()).unwrap();

        let tok = sha256_hex("secret-token-1");
        store
            .execute_control(ControlCommand::SpawnAgent {
                id: "1".into(),
                name: "Alice".into(),
                token_hash: tok,
                credentials_path: "/tmp/creds-1.json".into(),
            })
            .unwrap();

        store
            .execute_control(ControlCommand::UpsertExecJob {
                id: "job-mono".into(),
                owner_agent_id: "1".into(),
                subagent_id: None,
                project_name: None,
                pgid: Some(1234),
                pid: Some(1234),
                command: "echo hi".into(),
                cwd: "/tmp".into(),
                timeout_sec: 30,
                log_path: None,
            })
            .unwrap();

        let out_running = store
            .execute_control(ControlCommand::UpdateExecJob {
                id: "job-mono".into(),
                status: "running".into(),
                exit_code: None,
                last_output_ms: Some(5_000_000_000_000),
            })
            .unwrap();
        let rec_running: ExecJobRecord = serde_json::from_value(out_running.value).unwrap();
        assert_eq!(rec_running.status, "running");
        assert_eq!(rec_running.last_output_ms, 5_000_000_000_000);

        let out_done = store
            .execute_control(ControlCommand::UpdateExecJob {
                id: "job-mono".into(),
                status: "completed".into(),
                exit_code: Some(0),
                last_output_ms: Some(5_000_000_000_100),
            })
            .unwrap();
        let rec_done: ExecJobRecord = serde_json::from_value(out_done.value).unwrap();
        assert_eq!(rec_done.status, "completed");
        assert_eq!(rec_done.exit_code, Some(0));
        assert!(rec_done.finished_ms.is_some());

        // Late 'running' update with older last_output_ms must NOT revert status or regress timestamp
        let out_late_old = store
            .execute_control(ControlCommand::UpdateExecJob {
                id: "job-mono".into(),
                status: "running".into(),
                exit_code: None,
                last_output_ms: Some(4_999_999_999_000),
            })
            .unwrap();
        let rec_late_old: ExecJobRecord = serde_json::from_value(out_late_old.value).unwrap();
        assert_eq!(rec_late_old.status, "completed");
        assert_eq!(rec_late_old.exit_code, Some(0));
        assert_eq!(rec_late_old.last_output_ms, 5_000_000_000_100);
        assert_eq!(rec_late_old.finished_ms, rec_done.finished_ms);

        // Late 'running' update with newer timestamp still must NOT revert terminal status
        let out_late_new = store
            .execute_control(ControlCommand::UpdateExecJob {
                id: "job-mono".into(),
                status: "running".into(),
                exit_code: None,
                last_output_ms: Some(5_000_000_000_200),
            })
            .unwrap();
        let rec_late_new: ExecJobRecord = serde_json::from_value(out_late_new.value).unwrap();
        assert_eq!(rec_late_new.status, "completed");
        assert_eq!(rec_late_new.last_output_ms, 5_000_000_000_200);
    }
}
